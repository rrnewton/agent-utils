from __future__ import annotations

import array
import csv
import fcntl
import json
import os
import re
import select
import shutil
import signal
import socket
import stat
import subprocess
import sys
import termios
import time
from collections.abc import Callable, Sequence
from pathlib import Path

import pytest


REPO_ROOT = Path(__file__).resolve().parents[2]
FETCHER_DIR = REPO_ROOT / "scripts" / "agent-log-archive"
KNOWN_SSH_BANNER = (
    "Meta authorized users only. Usage is subject to monitoring and recording."
)


def _install_archive(
    tmp_path: Path,
    machine_rows: str,
    root_rows: str,
) -> Path:
    archive = tmp_path / "archive"
    archive.mkdir(mode=0o700)
    shutil.copy2(FETCHER_DIR / "fetch_agent_logs.py", archive)
    shutil.copy2(FETCHER_DIR / "fetch_agent_logs.sh", archive)
    (archive / "machines.tsv").write_text(machine_rows, encoding="utf-8")
    (archive / "log_roots.tsv").write_text(root_rows, encoding="utf-8")
    return archive


def _local_machine_row(home: Path) -> tuple[str, str]:
    short_name = socket.gethostname().split(".", maxsplit=1)[0]
    return short_name, f"{short_name}\t{socket.getfqdn()}\t{home}\n"


def _run(
    archive: Path, *arguments: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    environment = dict(os.environ if env is None else env)
    # These subprocess tests exercise fetch behavior, not workstation agent discovery. A stale
    # forwarded socket in tmux otherwise adds the real 10-second liveness ceiling to every run.
    # Dedicated tests below cover dead, live, and tmux-discovered agent sockets explicitly.
    environment.pop("SSH_AUTH_SOCK", None)
    test_bin = archive.parent / "test-bin-no-forwarded-agent"
    test_bin.mkdir(exist_ok=True)
    fake_tmux = test_bin / "tmux"
    if not fake_tmux.exists():
        fake_tmux.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        fake_tmux.chmod(0o755)
    environment["PATH"] = f"{test_bin}{os.pathsep}{environment['PATH']}"
    return subprocess.run(
        [str(archive / "fetch_agent_logs.sh"), *arguments],
        cwd=archive,
        capture_output=True,
        text=True,
        check=False,
        env=environment,
    )


def _fake_ssh_environment(
    tmp_path: Path, *, manifest_stderr: str = "", manifest_exit: int = 0
) -> dict[str, str]:
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    fake_ssh = fake_bin / "ssh"
    fake_ssh.write_text(
        """#!/usr/bin/env python3
import os
import sys

arguments = sys.argv[1:]
index = 0
while index < len(arguments):
    if arguments[index] == "-n":
        index += 1
    elif arguments[index] == "-o":
        index += 2
    elif arguments[index] == "--":
        index += 1
        break
    else:
        break
index += 1
remaining = arguments[index:]
if len(remaining) == 1:
    remote_command = remaining[0]
    if "find . -printf" in remote_command:
        manifest_stderr = os.environ.get("FAKE_MANIFEST_STDERR", "")
        if manifest_stderr:
            print(manifest_stderr, file=sys.stderr)
        manifest_exit = int(os.environ.get("FAKE_MANIFEST_EXIT", "0"))
        if manifest_exit:
            raise SystemExit(manifest_exit)
    os.execl("/bin/sh", "sh", "-c", remote_command)
os.execvp(remaining[0], remaining)
""",
        encoding="utf-8",
    )
    fake_ssh.chmod(0o755)
    environment = dict(os.environ)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
    environment["FAKE_MANIFEST_STDERR"] = manifest_stderr
    environment["FAKE_MANIFEST_EXIT"] = str(manifest_exit)
    return environment


def _latest_receipt(archive: Path) -> Path:
    latest = archive / "_fetch_runs" / "latest"
    assert latest.is_symlink()
    return latest.resolve(strict=True)


def _read_tsv(path: Path) -> list[dict[str, str]]:
    with path.open("r", encoding="utf-8", newline="") as handle:
        reader = csv.DictReader(handle, delimiter="\t")
        rows: list[dict[str, str]] = []
        for row in reader:
            rows.append(
                {
                    key: value if value is not None else ""
                    for key, value in row.items()
                    if key is not None
                }
            )
        return rows


def _assert_tsv_rectangular(path: Path) -> None:
    with path.open("r", encoding="utf-8", newline="") as handle:
        rows = list(csv.reader(handle, delimiter="\t"))
    assert rows
    assert all(len(row) == len(rows[0]) for row in rows)


def _warning_codes(path: Path) -> set[str]:
    codes: set[str] = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        raw: object = json.loads(line)
        assert isinstance(raw, dict)
        code = raw.get("code")
        assert isinstance(code, str)
        codes.add(code)
    return codes


def _write_legacy_receipt(
    archive: Path, run_id: str, started: str, finished: str
) -> Path:
    run_dir = archive / "_fetch_runs" / run_id
    run_dir.mkdir(parents=True)
    (run_dir / "run.tsv").write_text(
        (
            f"run_id\t{run_id}\n"
            f"started_utc\t{started}\n"
            "mode\tfetch\n"
            "expected_operations\t1\n"
            f"finished_utc\t{finished}\n"
            "status\tcomplete\n"
            "exit_code\t0\n"
            "attempted_operations\t1\n"
        ),
        encoding="utf-8",
    )
    (run_dir / "results.tsv").write_text(
        (
            "machine\tarchive_name\trequirement\tstatus\texit_code\t"
            "started_utc\tfinished_utc\n"
            f"host\t.codex\trequired\tfetched\t0\t{started}\t{finished}\n"
        ),
        encoding="utf-8",
    )
    (run_dir / "run.tsv").chmod(0o600)
    (run_dir / "results.tsv").chmod(0o600)
    run_dir.chmod(0o700)
    return run_dir


def test_local_fetch_records_metrics_manifest_history_and_sqlite_warnings(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "transcript.jsonl").write_text('{"message":"new"}\n', encoding="utf-8")
    (source / "state.db").write_bytes(b"new database image")
    (source / "state.db-wal").write_bytes(b"live wal")

    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(
        tmp_path,
        machine_row,
        "*\tlogs\tlogs\trequired\n",
    )
    destination = archive / short_name / "logs"
    destination.mkdir(parents=True)
    old_transcript = destination / "transcript.jsonl"
    old_transcript.write_bytes(b"an older and substantially larger transcript\n")
    newer_timestamp = (source / "transcript.jsonl").stat().st_mtime + 60
    os.utime(old_transcript, (newer_timestamp, newer_timestamp))
    (destination / "stale.db-wal").write_bytes(b"stale wal")
    (destination / "old.db").write_bytes(b"retained old db")

    completed = _run(archive)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert (destination / "transcript.jsonl").read_text(encoding="utf-8") == (
        '{"message":"new"}\n'
    )
    assert (destination / "stale.db-wal").read_bytes() == b"stale wal"
    assert (destination / "old.db").read_bytes() == b"retained old db"

    receipt = _latest_receipt(archive)
    assert (receipt / "machines.tsv").read_bytes() == (archive / "machines.tsv").read_bytes()
    assert (receipt / "log_roots.tsv").read_bytes() == (
        archive / "log_roots.tsv"
    ).read_bytes()
    _assert_tsv_rectangular(receipt / "results.tsv")
    result_rows = _read_tsv(receipt / "results.tsv")
    assert len(result_rows) == 1
    assert result_rows[0]["status"] == "fetched"
    assert int(result_rows[0]["rsync_transferred_file_size"]) > 0
    assert int(result_rows[0]["rsync_literal_data"]) > 0
    assert int(result_rows[0]["rsync_bytes_received"]) > 0
    assert int(result_rows[0]["manifest_entries"]) >= 4
    assert result_rows[0]["stale_sqlite_sidecars"] == "1"
    assert result_rows[0]["retained_sqlite_databases"] == "1"
    assert int(result_rows[0]["rewrite_warnings"]) >= 2

    manifest_text = (receipt / "manifests" / short_name / "logs.jsonl").read_text(
        encoding="utf-8"
    )
    assert '"path": "transcript.jsonl"' in manifest_text
    assert '"path": "state.db"' in manifest_text
    assert '"path": "state.db-wal"' in manifest_text
    assert '"path": "stale.db-wal"' not in manifest_text
    assert '"path": "old.db"' not in manifest_text
    codes = _warning_codes(receipt / "warnings.jsonl")
    assert {
        "source_smaller_than_previous_destination",
        "source_older_than_previous_destination",
        "source_sqlite_sidecar_present",
        "stale_destination_sqlite_sidecar",
        "retained_destination_sqlite_database",
    }.issubset(codes)
    assert "--delete" not in (receipt / "fetch.log").read_text(encoding="utf-8")

    history = archive / "_fetch_runs" / "history.tsv"
    _assert_tsv_rectangular(history)
    history_before = history.read_bytes()
    history_rows = _read_tsv(history)
    assert len(history_rows) == 1
    assert history_rows[0]["status"] == "complete_with_warnings"
    assert history_rows[0]["expected_operations"] == "1"
    assert history_rows[0]["recorded_operations"] == "1"
    assert int(history_rows[0]["rsync_transferred_file_size"]) > 0
    assert int(history_rows[0]["rsync_literal_data"]) > 0
    assert history_rows[0]["rsync_metrics_complete_operations"] == "1"
    assert history_rows[0]["rsync_metrics_unknown_operations"] == "0"
    assert history_rows[0]["metrics_provenance"] == "rsync_stats_exact"
    assert stat.S_IMODE(receipt.stat().st_mode) == 0o500
    assert stat.S_IMODE((receipt / "run.tsv").stat().st_mode) == 0o400

    checked = _run(archive, "--check-sources")
    assert checked.returncode == 0, checked.stdout + checked.stderr
    history_after = history.read_bytes()
    assert history_after.startswith(history_before)
    final_history = _read_tsv(history)
    assert len(final_history) == 2
    assert final_history[1]["metrics_provenance"] == "not_applicable"


def test_check_sources_distinguishes_missing_kinds_and_counts_every_operation(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    (home / "present").mkdir(parents=True)
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(
        tmp_path,
        machine_row,
        (
            "*\tpresent\tpresent\trequired\n"
            "*\trequired-missing\trequired-missing\trequired\n"
            "*\toptional-missing\toptional-missing\toptional\n"
        ),
    )

    completed = _run(archive, "--check-sources")
    assert completed.returncode == 1, completed.stdout + completed.stderr
    rows = _read_tsv(_latest_receipt(archive) / "results.tsv")
    assert {row["status"] for row in rows} == {
        "present",
        "missing_required",
        "missing_optional",
    }
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")
    assert history[0]["expected_operations"] == "3"
    assert history[0]["recorded_operations"] == "3"
    assert history[0]["successful_operations"] == "2"
    assert history[0]["failed_operations"] == "1"


@pytest.mark.parametrize(
    ("machines", "roots", "message"),
    [
        (
            "one\texample.invalid\t/tmp/one\none\texample2.invalid\t/tmp/two\n",
            "*\tlogs\tlogs\trequired\n",
            "duplicate machine short name",
        ),
        (
            "one\texample.invalid\t/tmp/one\n",
            "*\tlogs\tlogs\trequired\none\tlogs\tother\trequired\n",
            "multiple root rows resolve to destination",
        ),
        (
            "one\texample.invalid\t/tmp/one\n",
            "missing\tlogs\tlogs\trequired\n",
            "unknown machine scope",
        ),
    ],
)
def test_list_rejects_ambiguous_configuration(
    tmp_path: Path, machines: str, roots: str, message: str
) -> None:
    archive = _install_archive(tmp_path, machines, roots)
    completed = _run(archive, "--list")
    assert completed.returncode == 2
    assert message in completed.stderr


def test_configuration_files_may_not_be_symlinks(tmp_path: Path) -> None:
    archive = _install_archive(
        tmp_path,
        "unused\tunused.invalid\t/tmp/unused\n",
        "*\tlogs\tlogs\toptional\n",
    )
    machines = archive / "machines.tsv"
    outside = tmp_path / "outside-machines.tsv"
    outside.write_bytes(machines.read_bytes())
    machines.unlink()
    machines.symlink_to(outside)

    completed = _run(archive, "--list")
    assert completed.returncode == 2
    assert "cannot safely open" in completed.stderr


def test_destination_symlink_escape_is_rejected_before_a_run(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "logs").mkdir(parents=True)
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    outside = tmp_path / "outside"
    outside.mkdir()
    (archive / short_name).symlink_to(outside, target_is_directory=True)

    completed = _run(archive, "--check-sources")
    assert completed.returncode == 2
    assert "contains a symlink" in completed.stderr
    assert list(outside.iterdir()) == []
    assert not (archive / "_fetch_runs").exists()


def test_source_root_symlink_may_not_escape_configured_home(tmp_path: Path) -> None:
    home = tmp_path / "home"
    home.mkdir()
    outside = tmp_path / "outside-source"
    outside.mkdir()
    (outside / "private.jsonl").write_text("{}\n", encoding="utf-8")
    (home / "logs").symlink_to(outside, target_is_directory=True)
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")

    completed = _run(archive, "--check-sources")
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "source_outside_home"
    assert not (archive / socket.gethostname().split(".", maxsplit=1)[0]).exists()


def test_local_source_may_not_overlap_archive(tmp_path: Path) -> None:
    short_name, machine_row = _local_machine_row(tmp_path)
    archive = _install_archive(
        tmp_path,
        machine_row,
        "*\tarchive\tarchive\trequired\n",
    )

    completed = _run(archive, "--check-sources")
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "source_overlaps_archive"
    assert not (archive / short_name / "archive").exists()


def test_local_short_name_with_remote_endpoint_is_rejected(tmp_path: Path) -> None:
    short_name = socket.gethostname().split(".", maxsplit=1)[0]
    archive = _install_archive(
        tmp_path,
        f"{short_name}\tremote.invalid\t/tmp/remote\n",
        "*\tlogs\tlogs\trequired\n",
    )

    completed = _run(archive, "--list")
    assert completed.returncode == 2
    assert "claims the local short name" in completed.stderr


def test_non_private_archive_is_rejected(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "logs").mkdir(parents=True)
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    archive.chmod(0o755)

    completed = _run(archive, "--check-sources")
    assert completed.returncode == 2
    assert "must be private" in completed.stderr
    assert not (archive / "_fetch_runs").exists()


def test_capacity_reserve_blocks_transfer_but_records_complete_result(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "event.jsonl").write_text("{}\n", encoding="utf-8")
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")

    completed = _run(archive, "--min-free-bytes", str(10**30))
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "capacity_blocked"
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")[0]
    assert history["recorded_operations"] == "1"
    assert history["rsync_attempted_operations"] == "0"
    assert not (archive / short_name / "logs").exists()


def test_capacity_estimate_counts_each_hard_link_path(tmp_path: Path) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    payload = source / "first.bin"
    payload.write_bytes(b"x" * (256 * 1024))
    os.link(payload, source / "second.bin")
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")

    completed = _run(archive, "--min-free-bytes", str(10**30))
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert int(row["source_estimated_bytes"]) >= 2 * payload.stat().st_size


def test_capacity_judges_growth_not_whole_source(tmp_path: Path) -> None:
    """#2079: a mostly archived root fits; real growth over headroom refuses."""
    fetcher = _fetcher_module()
    destination = tmp_path / "logs"
    destination.mkdir()
    (destination / "held.bin").write_bytes(b"x" * 900)
    existing = fetcher.scan_destination_tree(destination).regular_bytes  # type: ignore[attr-defined]
    assert existing == 900
    # Fake probe: 1000-byte source, 150 free, 100 reserve. Whole source
    # exceeds the 50 headroom; growth is 100, so this still refuses.
    refusal = fetcher._capacity_refusal(1000, existing, 150, 100)  # type: ignore[attr-defined]
    assert refusal is not None
    assert "1000" in refusal and "900 bytes already archived" in refusal
    assert "100 bytes of growth" in refusal
    # Same root with 200 free fits its 100 growth in 100 headroom.
    assert fetcher._capacity_refusal(1000, existing, 200, 100) is None  # type: ignore[attr-defined]
    # Already larger than the source floors at zero growth.
    assert fetcher._capacity_refusal(500, existing, 100, 100) is None  # type: ignore[attr-defined]
    # Refreshed check and breached reserve keep their named refusals.
    refreshed = fetcher._capacity_refusal(2000, existing, 200, 100, refreshed=True)  # type: ignore[attr-defined]
    assert refreshed is not None and "refreshed source size" in refreshed
    below = fetcher._capacity_refusal(1000, existing, 99, 100)  # type: ignore[attr-defined]
    assert below is not None and "below the 100 byte reserve" in below
    assert fetcher._capacity_refusal(10**12, 0, 0, 0) is None  # type: ignore[attr-defined]
    assert fetcher._capacity_refusal(None, 0, 100, 100) is None  # type: ignore[attr-defined]


def test_dry_run_records_planned_metrics_without_copying_source(tmp_path: Path) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "planned.jsonl").write_text('{"planned":true}\n', encoding="utf-8")
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")

    completed = _run(archive, "--dry-run")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    destination = archive / short_name / "logs"
    assert destination.is_dir()
    assert not (destination / "planned.jsonl").exists()
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "dry_run_complete"
    assert int(row["rsync_transferred_file_size"]) > 0
    assert int(row["manifest_entries"]) >= 2


@pytest.mark.parametrize(
    ("fake_mode", "expected_status"),
    [
        ("fail", "rsync_failed"),
        ("disappear", "source_disappeared_during_rsync"),
        ("success-without-copy", "postcheck_failed"),
    ],
)
def test_rsync_failure_disappearance_and_postcheck_are_distinct(
    tmp_path: Path, fake_mode: str, expected_status: str
) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "event.jsonl").write_text("{}\n", encoding="utf-8")
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fake_rsync = fake_bin / "rsync"
    fake_rsync.write_text(
        """#!/usr/bin/env python3
import os
import shutil
import sys

mode = os.environ["FAKE_RSYNC_MODE"]
source = os.environ["FAKE_RSYNC_SOURCE"]
print("Number of files: 2")
print("Number of regular files transferred: 1")
print("Total file size: 3 bytes")
print("Total transferred file size: 3 bytes")
if mode == "disappear":
    shutil.rmtree(source)
if mode in {"fail", "disappear"}:
    raise SystemExit(23)
raise SystemExit(0)
""",
        encoding="utf-8",
    )
    fake_rsync.chmod(0o755)
    environment = dict(os.environ)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
    environment["FAKE_RSYNC_MODE"] = fake_mode
    environment["FAKE_RSYNC_SOURCE"] = str(source)

    completed = _run(archive, env=environment)
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == expected_status
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")[0]
    assert history["expected_operations"] == "1"
    assert history["recorded_operations"] == "1"
    assert history["rsync_attempted_operations"] == "1"


def test_remote_fetch_ignores_known_ssh_banner_during_manifest(
    tmp_path: Path,
) -> None:
    home = tmp_path / "remote-home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "remote.jsonl").write_text('{"remote":true}\n', encoding="utf-8")
    archive = _install_archive(
        tmp_path,
        f"remote-test\tremote.invalid\t{home}\n",
        "*\tlogs\tlogs\trequired\n",
    )
    environment = _fake_ssh_environment(
        tmp_path, manifest_stderr=KNOWN_SSH_BANNER
    )

    completed = _run(archive, env=environment)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert (archive / "remote-test" / "logs" / "remote.jsonl").read_text(
        encoding="utf-8"
    ) == '{"remote":true}\n'
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "fetched"
    assert int(row["manifest_entries"]) >= 2
    assert "source_manifest_unstable" not in _warning_codes(
        _latest_receipt(archive) / "warnings.jsonl"
    )


def test_remote_manifest_keeps_non_banner_stderr_actionable(tmp_path: Path) -> None:
    home = tmp_path / "remote-home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "remote.jsonl").write_text('{"remote":true}\n', encoding="utf-8")
    archive = _install_archive(
        tmp_path,
        f"remote-test\tremote.invalid\t{home}\n",
        "*\tlogs\tlogs\trequired\n",
    )
    environment = _fake_ssh_environment(
        tmp_path,
        manifest_stderr=f"{KNOWN_SSH_BANNER}\nfind: traversal warning",
    )

    completed = _run(archive, env=environment)
    assert completed.returncode == 1, completed.stdout + completed.stderr
    receipt = _latest_receipt(archive)
    row = _read_tsv(receipt / "results.tsv")[0]
    assert row["status"] == "manifest_unstable"
    assert _warning_codes(receipt / "warnings.jsonl") >= {
        "source_manifest_unstable"
    }
    warnings = (receipt / "warnings.jsonl").read_text(encoding="utf-8")
    assert "remote find reported: find: traversal warning" in warnings
    assert KNOWN_SSH_BANNER not in warnings


def test_remote_manifest_nonzero_exit_still_fails_after_banner_filtering(
    tmp_path: Path,
) -> None:
    home = tmp_path / "remote-home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "remote.jsonl").write_text('{"remote":true}\n', encoding="utf-8")
    archive = _install_archive(
        tmp_path,
        f"remote-test\tremote.invalid\t{home}\n",
        "*\tlogs\tlogs\trequired\n",
    )
    environment = _fake_ssh_environment(
        tmp_path,
        manifest_stderr=f"{KNOWN_SSH_BANNER}\nfind: permission denied",
        manifest_exit=1,
    )

    completed = _run(archive, env=environment)
    assert completed.returncode == 1, completed.stdout + completed.stderr
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "manifest_failed"
    assert "find: permission denied" in row["detail"]
    assert KNOWN_SSH_BANNER not in row["detail"]


def test_partial_state_survives_failure_and_is_reused_on_next_run(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "resume.jsonl").write_text('{"resume":true}\n', encoding="utf-8")
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fake_rsync = fake_bin / "rsync"
    fake_rsync.write_text(
        """#!/usr/bin/env python3
import os
import pathlib
import sys

partial_arg = next(arg for arg in sys.argv[1:] if arg.startswith("--partial-dir="))
partial = pathlib.Path(partial_arg.split("=", 1)[1])
marker = partial / "retained-partial"
if os.environ["FAKE_RSYNC_PHASE"] == "fail":
    partial.mkdir(parents=True, exist_ok=True)
    marker.write_text("partial payload", encoding="utf-8")
    raise SystemExit(23)
if not marker.is_file():
    raise SystemExit(90)
real_rsync = os.environ["REAL_RSYNC"]
os.execv(real_rsync, [real_rsync, *sys.argv[1:]])
""",
        encoding="utf-8",
    )
    fake_rsync.chmod(0o755)
    real_rsync = shutil.which("rsync")
    assert real_rsync is not None
    environment = dict(os.environ)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
    environment["REAL_RSYNC"] = real_rsync
    environment["FAKE_RSYNC_PHASE"] = "fail"

    failed = _run(archive, env=environment)
    assert failed.returncode == 1, failed.stdout + failed.stderr
    assert _read_tsv(_latest_receipt(archive) / "results.tsv")[0]["status"] == (
        "rsync_failed"
    )
    partial = archive / "_fetch_state" / "partials" / short_name / "logs"
    assert (partial / "retained-partial").read_text(encoding="utf-8") == (
        "partial payload"
    )

    environment["FAKE_RSYNC_PHASE"] = "resume"
    resumed = _run(archive, env=environment)
    assert resumed.returncode == 0, resumed.stdout + resumed.stderr
    assert (archive / short_name / "logs" / "resume.jsonl").is_file()
    assert _read_tsv(_latest_receipt(archive) / "results.tsv")[0]["status"] == "fetched"
    assert len(_read_tsv(archive / "_fetch_runs" / "history.tsv")) == 2


def test_sigterm_stops_rsync_and_seals_an_interrupted_receipt(tmp_path: Path) -> None:
    home = tmp_path / "home"
    source = home / "logs"
    source.mkdir(parents=True)
    (source / "event.jsonl").write_text("{}\n", encoding="utf-8")
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    ready = tmp_path / "rsync-ready"
    fake_rsync = fake_bin / "rsync"
    fake_rsync.write_text(
        """#!/usr/bin/env python3
import os
import pathlib
import time

pathlib.Path(os.environ["RSYNC_READY"]).write_text(str(os.getpid()), encoding="utf-8")
time.sleep(60)
""",
        encoding="utf-8",
    )
    fake_rsync.chmod(0o755)
    environment = dict(os.environ)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
    environment["RSYNC_READY"] = str(ready)
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh")],
        cwd=archive,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=environment,
    )
    # 60s, not 10s. This waits for a locally spawned process to write one marker file, which
    # takes milliseconds when the machine is idle -- so the bound is not measuring anything, it is
    # only distinguishing "started" from "never will". It was 10s, and that was observed to fail
    # inside a full suite run while an unrelated archive rebuild saturated the machine: process
    # spawn plus interpreter startup does not fit in ten seconds on a box under real load.
    #
    # Raising it costs nothing when the marker appears (the loop exits on the file, not the
    # clock) and removes a flake from a gate somebody else is trying to land through.
    deadline = time.monotonic() + 60
    while not ready.exists() and time.monotonic() < deadline:
        time.sleep(0.05)
    assert ready.exists(), (
        "the fake rsync never started: it writes its marker immediately, so 60s without one "
        "means the process was never spawned rather than that it was slow"
    )
    child_pid = int(ready.read_text(encoding="utf-8"))
    process.terminate()
    stdout, stderr = process.communicate(timeout=10)
    assert process.returncode == 1, stdout + stderr
    child_stopped = False
    for _ in range(100):
        try:
            os.kill(child_pid, 0)
        except ProcessLookupError:
            child_stopped = True
            break
        time.sleep(0.02)
    assert child_stopped
    receipt = _latest_receipt(archive)
    row = _read_tsv(receipt / "results.tsv")[0]
    assert row["status"] == "interrupted"
    assert stat.S_IMODE(receipt.stat().st_mode) == 0o500
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")[0]
    assert history["rsync_attempted_operations"] == "1"
    assert history["rsync_metrics_unknown_operations"] == "1"
    assert history["metrics_provenance"] == "partial_rsync_stats"


def test_existing_lock_prevents_receipt_creation(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "logs").mkdir(parents=True)
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    state = archive / "_fetch_state"
    state.mkdir(mode=0o700)
    lock = (state / "fetch.lock").open("a+", encoding="utf-8")
    try:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        completed = _run(archive, "--check-sources")
    finally:
        fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
        lock.close()
    assert completed.returncode == 2
    assert "another fetch is already running" in completed.stderr
    runs = archive / "_fetch_runs"
    assert runs.is_dir()
    assert not any(path.name != "history.tsv" for path in runs.iterdir())


def test_history_command_idempotently_migrates_and_backfills_legacy_receipts(
    tmp_path: Path,
) -> None:
    archive = _install_archive(
        tmp_path,
        "unused\tunused.invalid\t/tmp/unused\n",
        "*\tlogs\tlogs\toptional\n",
    )
    first_run = "20260807T142602Z-2907142"
    second_run = "20260807T144544Z-3681718"
    first_start = "2026-08-07T14:26:02Z"
    first_finish = "2026-08-07T14:27:51Z"
    second_start = "2026-08-07T14:45:44Z"
    second_finish = "2026-08-07T14:47:06Z"
    _write_legacy_receipt(archive, first_run, first_start, first_finish)
    _write_legacy_receipt(archive, second_run, second_start, second_finish)
    history = archive / "_fetch_runs" / "history.tsv"
    history.write_text(
        (
            "run_id\tstarted_utc\tfinished_utc\tduration_seconds\tmode\tstatus\t"
            "exit_code\texpected_operations\tattempted_operations\t"
            "transferred_file_bytes_approx\n"
            f"{first_run}\t{first_start}\t{first_finish}\t109\tfetch\tcomplete\t"
            "0\t1\t1\t43844000000\n"
        ),
        encoding="utf-8",
    )

    viewed = _run(archive, "--history")
    assert viewed.returncode == 0
    assert "legacy history schema" in viewed.stderr
    assert second_run not in viewed.stdout

    migrated = _run(archive, "--backfill-history")
    assert migrated.returncode == 0, migrated.stdout + migrated.stderr
    assert "added 1 missing run(s); legacy migration=yes" in migrated.stderr
    rows = _read_tsv(history)
    assert [row["run_id"] for row in rows] == [first_run, second_run]
    first = rows[0]
    second = rows[1]
    assert first["legacy_transferred_file_bytes_approx"] == "43844000000"
    assert first["rsync_transferred_file_size"] == ""
    assert first["metrics_provenance"] == "legacy_approximate"
    assert second["rsync_transferred_file_size"] == ""
    assert second["metrics_provenance"] == "unknown"
    assert second["recorded_operations"] == "1"
    backups = list((archive / "_fetch_runs").glob("history.legacy-*.tsv"))
    assert len(backups) == 1
    assert stat.S_IMODE(backups[0].stat().st_mode) == 0o400
    assert stat.S_IMODE((archive / "_fetch_runs" / first_run).stat().st_mode) == 0o500
    assert stat.S_IMODE(
        (archive / "_fetch_runs" / second_run / "run.tsv").stat().st_mode
    ) == 0o400

    repeated = _run(archive, "--backfill-history")
    assert repeated.returncode == 0, repeated.stdout + repeated.stderr
    assert "added 0 missing run(s); legacy migration=no" in repeated.stderr
    assert len(_read_tsv(history)) == 2
    assert len(list((archive / "_fetch_runs").glob("history.legacy-*.tsv"))) == 1


@pytest.mark.parametrize("symlink_kind", ["runs_directory", "history_file"])
def test_history_rejects_symlinked_state_paths(
    tmp_path: Path, symlink_kind: str
) -> None:
    archive = _install_archive(
        tmp_path,
        "unused\tunused.invalid\t/tmp/unused\n",
        "*\tlogs\tlogs\toptional\n",
    )
    outside = tmp_path / "outside"
    if symlink_kind == "runs_directory":
        outside.mkdir()
        (archive / "_fetch_runs").symlink_to(outside, target_is_directory=True)
    else:
        runs = archive / "_fetch_runs"
        runs.mkdir(mode=0o700)
        outside.write_text("\t".join(("run_id", "unsafe")) + "\n", encoding="utf-8")
        (runs / "history.tsv").symlink_to(outside)

    viewed = _run(archive, "--history")
    assert viewed.returncode == 2
    assert "symlink" in viewed.stderr or "safe owned regular file" in viewed.stderr


# --- a fetch must FAIL, never hang -------------------------------------------------------------
#
# The defect these pin was observed, not imagined: a fetch ran for eight minutes, transferred
# nothing, printed one line ("Using forwarded SSH agent from the tmux environment"), and would
# have waited indefinitely. Three separate things had to be true for that, and each gets a test.


def _fetcher_module() -> object:
    """Import the fetcher as a module, so its internals can be exercised directly."""

    import importlib.util
    import sys

    name = "_fetcher_under_test"
    cached = sys.modules.get(name)
    if cached is not None:
        return cached
    path = FETCHER_DIR / "fetch_agent_logs.py"
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    # Registered BEFORE exec: the fetcher defines dataclasses, and `@dataclass` resolves the
    # defining module out of `sys.modules` while the class body is being built. Executing an
    # unregistered module makes that lookup return None and fail inside `dataclasses`, which
    # reports as an unrelated AttributeError.
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def test_a_socket_nothing_is_listening_on_is_not_an_ssh_agent(tmp_path: Path) -> None:
    """``S_ISSOCK`` is true for an abandoned agent socket, and that is the whole bug.

    A forwarded agent's socket outlives its session: the inode stays, the listener does not. The
    old check accepted it on existence alone, exported ``SSH_AUTH_SOCK``, announced that it had
    found an agent, and left every later ssh blocked in AUTHENTICATION -- past ``ConnectTimeout``,
    which a successful TCP connection had already satisfied.
    """

    module = _fetcher_module()
    dead = tmp_path / "dead.sock"
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(dead))
    listener.close()  # the socket FILE remains; nothing is behind it
    assert stat.S_ISSOCK(dead.stat().st_mode), "fixture must be a real socket file"

    assert module._agent_socket_answers(str(dead)) is False  # type: ignore[attr-defined]


def test_a_path_that_is_not_a_socket_is_rejected_without_probing(tmp_path: Path) -> None:
    module = _fetcher_module()
    ordinary = tmp_path / "not-a-socket"
    ordinary.write_text("", encoding="utf-8")
    assert module._agent_socket_answers(str(ordinary)) is False  # type: ignore[attr-defined]
    assert module._agent_socket_answers(str(tmp_path / "absent")) is False  # type: ignore[attr-defined]


def test_an_agent_holding_no_identities_still_counts_as_an_agent(tmp_path: Path) -> None:
    """Exit 1 from ``ssh-add -l`` means "no keys", not "no agent".

    Rejecting it would silently skip a perfectly usable agent over a condition ssh itself reports
    clearly, and would send the fetch down the no-agent path for the wrong reason.
    """

    module = _fetcher_module()
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    ssh_add = fake_bin / "ssh-add"
    ssh_add.write_text(
        "#!/bin/sh\necho 'The agent has no identities.'\nexit 1\n", encoding="utf-8"
    )
    ssh_add.chmod(0o755)
    live = tmp_path / "live.sock"
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(live))
    try:
        previous = os.environ["PATH"]
        os.environ["PATH"] = f"{fake_bin}{os.pathsep}{previous}"
        try:
            assert module._agent_socket_answers(str(live)) is True  # type: ignore[attr-defined]
        finally:
            os.environ["PATH"] = previous
    finally:
        listener.close()


def test_a_live_agent_from_tmux_is_discovered_and_adopted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Generic fetch tests suppress ambient tmux, so this pins discovery itself."""

    module = _fetcher_module()
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    live = tmp_path / "live.sock"
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(live))
    ssh_add = fake_bin / "ssh-add"
    ssh_add.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
    ssh_add.chmod(0o755)
    tmux = fake_bin / "tmux"
    tmux.write_text(
        f"#!/bin/sh\nprintf '%s\\n' 'SSH_AUTH_SOCK={live}'\n", encoding="utf-8"
    )
    tmux.chmod(0o755)

    class _Logger:
        def __init__(self) -> None:
            self.lines: list[str] = []

        def line(self, text: str) -> None:
            self.lines.append(text)

    monkeypatch.delenv("SSH_AUTH_SOCK", raising=False)
    monkeypatch.setenv("PATH", f"{fake_bin}{os.pathsep}{os.environ['PATH']}")
    logger = _Logger()
    try:
        module.discover_forwarded_ssh_agent(logger)  # type: ignore[attr-defined]
        assert os.environ["SSH_AUTH_SOCK"] == str(live)
        assert logger.lines == ["Using forwarded SSH agent from the tmux environment."]
    finally:
        listener.close()


def test_a_child_that_never_returns_becomes_a_failure_rather_than_a_hang() -> None:
    """``_run_bounded`` converts a stall into the failure path every caller already handles.

    Exit 124 matches :manpage:`timeout(1)` rather than being a number this tool invented, and the
    detail says "stall, not refusal" because that distinction is what points at the real cause.
    """

    module = _fetcher_module()
    started = time.monotonic()
    completed = module._run_bounded(["sleep", "30"], timeout_s=2.0)  # type: ignore[attr-defined]
    elapsed = time.monotonic() - started

    assert completed.returncode == 124
    assert elapsed < 20.0, f"the ceiling did not fire: took {elapsed:.1f}s"
    assert "timed out after 2s" in completed.stderr
    assert "stall rather than a refusal" in completed.stderr

    # The bytes-returning twin must behave identically; it exists only because the return type
    # differs, and a ceiling that fired on one but not the other would be worse than neither.
    raw = module._run_bounded_bytes(["sleep", "30"], timeout_s=2.0)  # type: ignore[attr-defined]
    assert raw.returncode == module.TIMED_OUT  # type: ignore[attr-defined]
    assert b"timed out after 2s" in raw.stderr


def test_every_remote_host_is_smoke_tested_once_before_any_source_is_probed(
    tmp_path: Path,
) -> None:
    """One question per HOST, not per source, and a failing host skips its sources.

    Twenty-four operations across a handful of hosts is the real configuration. Learning that a
    host cannot authenticate by probing each of its sources in turn costs one probe ceiling per
    source to establish a fact one ssh could have settled -- which is the difference between
    failing in seconds and failing in an hour and a half.

    A failed host is recorded and SKIPPED rather than aborting the run: a fetch spanning several
    machines should still collect from the ones that are up.
    """

    module = _fetcher_module()

    class _Machine:
        def __init__(self, host: str) -> None:
            self.host = host
            self.transport = "ssh"

    class _Operation:
        def __init__(self, host: str) -> None:
            self.machine = _Machine(host)
            self.local = False

    asked: list[list[str]] = []

    def _fake_run(
        command: Sequence[str], *, timeout_s: float, text: bool = True
    ) -> subprocess.CompletedProcess[str]:
        recorded = list(command)
        asked.append(recorded)
        ok = recorded[-2] != "down.example"
        return subprocess.CompletedProcess(
            recorded,
            0 if ok else 255,
            "",
            "" if ok else "Permission denied (publickey).",
        )

    class _Logger:
        def __init__(self) -> None:
            self.lines: list[str] = []

        def line(self, text: str) -> None:
            self.lines.append(text)

    module._run_bounded = _fake_run  # type: ignore[attr-defined]
    logger = _Logger()
    operations = [
        _Operation("up.example"),
        _Operation("up.example"),
        _Operation("down.example"),
        _Operation("down.example"),
        _Operation("down.example"),
    ]

    failures = module.preflight_hosts(operations, logger)  # type: ignore[attr-defined]

    assert set(failures) == {"down.example"}
    assert "Permission denied" in failures["down.example"]
    # Two hosts, five operations: asked once per host.
    assert len(asked) == 2, f"expected one probe per host, got {len(asked)}"
    assert any("did not answer" in line for line in logger.lines)


def test_a_source_on_an_unreachable_host_is_failed_without_being_probed() -> None:
    """The synthesised probe carries the preflight's reason, so the receipt says WHY."""

    module = _fetcher_module()
    probe = module._unreachable_probe("Permission denied (publickey).")  # type: ignore[attr-defined]

    assert probe.kind is module.ProbeKind.FAILED  # type: ignore[attr-defined]
    assert probe.exit_code == module.REMOTE_UNREACHABLE  # type: ignore[attr-defined]
    assert probe.duration_seconds == 0.0
    assert "did not answer preflight" in probe.detail
    assert "Permission denied" in probe.detail


# --- default excludes ------------------------------------------------------------------------
#
# Credentials must never leave their host, and SQLite databases are not transcripts: a harness
# rewrites them in place, so every fetch re-copied a >15 GB DB whole. The rsync exclude and the
# manifest filter must agree exactly, or a real fetch reports "destination is missing
# source-manifest member" for every excluded file.

_EXCLUDED_SOURCE_PATHS = (
    "auth.json",
    ".credentials.json",
    "mcp-needs-auth-cache.json",
    "sessions/0123.key",
    "daemon/control.key",
    "shell-snapshots/snapshot-bash-1.sh",
    "nested/shell-snapshots/snapshot-zsh-2.sh",
    "thread_history_1.sqlite",
    "thread_history_1.sqlite-wal",
    "thread_history_1.sqlite-shm",
    "nested/oauth.token",
    "nested/refresh_token.json",
)
_KEPT_SOURCE_PATHS = (
    "history.jsonl",
    "projects/demo/session.jsonl",
    "projects/demo/daemon/notes.txt",
    "plugins/theme/tokens.css",
    "plugins/docs/token-lifecycle.md",
    "orc/session.db",
    "muse/session.peer-history.sqlite3",
)


def _populate_exclude_tree(source: Path) -> None:
    for relative in (*_EXCLUDED_SOURCE_PATHS, *_KEPT_SOURCE_PATHS):
        path = source / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"{relative}\n", encoding="utf-8")


def _tree_paths(root: Path) -> set[str]:
    return {str(path.relative_to(root)) for path in root.rglob("*")}


def _assert_excludes_took_effect(archive: Path, destination: Path, manifest: Path) -> None:
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "fetched", row
    copied = _tree_paths(destination)
    manifest_paths = {
        json.loads(line)["path"]
        for line in manifest.read_text(encoding="utf-8").splitlines()
    }
    manifest_paths.discard(".")
    # rsync and the manifest agree entry for entry, so nothing is reported missing or retained.
    assert copied == manifest_paths
    for relative in _KEPT_SOURCE_PATHS:
        assert relative in copied
    for relative in _EXCLUDED_SOURCE_PATHS:
        assert relative not in copied
    assert "daemon" not in copied and "shell-snapshots" not in copied
    log = (_latest_receipt(archive) / "fetch.log").read_text(encoding="utf-8")
    assert "--exclude=*.sqlite" in log
    assert "--exclude=/daemon/" in log
    assert "excluded by default rules" in log


def test_default_excludes_apply_to_rsync_and_the_local_manifest(tmp_path: Path) -> None:
    home = tmp_path / "home"
    source = home / ".claude"
    _populate_exclude_tree(source)
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\t.claude\t.claude\trequired\n")

    completed = _run(archive)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    _assert_excludes_took_effect(
        archive,
        archive / short_name / ".claude",
        _latest_receipt(archive) / "manifests" / short_name / ".claude.jsonl",
    )


def test_default_excludes_apply_to_rsync_and_the_remote_manifest(tmp_path: Path) -> None:
    home = tmp_path / "remote-home"
    source = home / ".claude"
    _populate_exclude_tree(source)
    archive = _install_archive(
        tmp_path,
        f"remote-test\tremote.invalid\t{home}\n",
        "*\t.claude\t.claude\trequired\n",
    )

    completed = _run(archive, env=_fake_ssh_environment(tmp_path))
    assert completed.returncode == 0, completed.stdout + completed.stderr
    _assert_excludes_took_effect(
        archive,
        archive / "remote-test" / ".claude",
        _latest_receipt(archive) / "manifests" / "remote-test" / ".claude.jsonl",
    )


def test_excluding_a_path_never_deletes_its_archived_copy(tmp_path: Path) -> None:
    home = tmp_path / "home"
    source = home / ".codex"
    source.mkdir(parents=True)
    (source / "thread_history_1.sqlite").write_bytes(b"live database")
    (source / "session.jsonl").write_text("{}\n", encoding="utf-8")
    short_name, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\t.codex\t.codex\trequired\n")
    destination = archive / short_name / ".codex"
    destination.mkdir(parents=True)
    (destination / "thread_history_1.sqlite").write_bytes(b"archived copy")

    completed = _run(archive)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert (destination / "thread_history_1.sqlite").read_bytes() == b"archived copy"
    assert (destination / "session.jsonl").exists()
    row = _read_tsv(_latest_receipt(archive) / "results.tsv")[0]
    assert row["status"] == "fetched"
    assert row["retained_sqlite_databases"] == "1"


def test_daemon_exclude_is_anchored_to_the_claude_root_and_directories_only() -> None:
    module = _fetcher_module()
    kind = module.EntryKind  # type: ignore[attr-defined]
    claude = module.excludes_for(".claude")  # type: ignore[attr-defined]
    codex = module.excludes_for(".codex")  # type: ignore[attr-defined]
    is_excluded = module.is_excluded  # type: ignore[attr-defined]
    assert is_excluded("daemon", kind.DIRECTORY, claude)
    assert is_excluded("daemon/control.key", kind.FILE, claude)
    assert not is_excluded("daemon", kind.FILE, claude)
    assert not is_excluded("daemon", kind.SYMLINK, claude)
    assert not is_excluded("projects/daemon", kind.DIRECTORY, claude)
    assert not is_excluded("daemon", kind.DIRECTORY, codex)
    assert not is_excluded("history.jsonl", kind.FILE, claude)
    assert not is_excluded("tokens.css", kind.FILE, claude)
    assert not is_excluded(".", kind.DIRECTORY, claude)


def test_agentcloud_transport_parses_and_rejects_unknown(tmp_path: Path) -> None:
    """machines.tsv's optional 4th column selects the transport; ssh stays the default."""
    module = _fetcher_module()
    machines = tmp_path / "machines.tsv"
    roots = tmp_path / "log_roots.tsv"
    roots.write_text("*\tlogs\tlogs\trequired\n", encoding="utf-8")
    machines.write_text(
        "plain\tplain.example\t/home/example\n"
        "cloud\tcloud.example\t/home/example\tagentcloud\n",
        encoding="utf-8",
    )
    snapshot = module.load_configuration(machines, roots)  # type: ignore[attr-defined]
    by_name = {machine.short_name: machine for machine in snapshot.configuration.machines}
    assert by_name["plain"].transport == "ssh"
    assert by_name["cloud"].transport == "agentcloud"

    machines.write_text(
        "cloud\tcloud.example\t/home/example\tcarrier-pigeon\n", encoding="utf-8"
    )
    with pytest.raises(module.ConfigError, match="unknown transport"):  # type: ignore[attr-defined]
        module.load_configuration(machines, roots)  # type: ignore[attr-defined]


def test_agentcloud_command_shapes() -> None:
    """agentcloud execs argv, so remote commands are wrapped in sh -c; rsync uses it as rsh."""
    module = _fetcher_module()
    machine_type = module.Machine  # type: ignore[attr-defined]
    from pathlib import PurePosixPath

    cloud = machine_type(
        short_name="cloud", host="cloud.example",
        home=PurePosixPath("/home/example"), transport="agentcloud",
    )
    plain = machine_type(
        short_name="plain", host="plain.example", home=PurePosixPath("/home/example")
    )
    assert module._ssh_command(cloud, "true") == [  # type: ignore[attr-defined]
        "agentcloudctl", "node", "exec", "--node", "cloud.example", "--", "sh", "-c", "true",
    ]
    assert module._ssh_command(plain, "true")[-2:] == ["plain.example", "true"]  # type: ignore[attr-defined]


def test_agentcloud_remote_fetch_copies_like_ssh(tmp_path: Path) -> None:
    home = tmp_path / "remote-home"
    source = home / ".claude"
    source.mkdir(parents=True)
    (source / "history.jsonl").write_text("{}\n", encoding="utf-8")
    (source / "auth.json").write_text("{}\n", encoding="utf-8")
    archive = _install_archive(
        tmp_path,
        f"cloud-test\tcloud.invalid\t{home}\tagentcloud\n",
        "*\t.claude\t.claude\trequired\n",
    )
    fake_bin = tmp_path / "agent-bin"
    fake_bin.mkdir()
    fake = fake_bin / "agentcloudctl"
    fake.write_text(
        """#!/usr/bin/env python3
import os
import sys

arguments = sys.argv[1:]
assert arguments[:2] == ["node", "exec"], arguments
arguments = arguments[2:]
if arguments[0] == "--node":
    arguments = arguments[2:]
    if arguments and arguments[0] == "--":
        arguments = arguments[1:]
else:
    arguments = arguments[1:]
if len(arguments) >= 2 and arguments[0] == "sh" and arguments[1] == "-c":
    os.execl("/bin/sh", "sh", "-c", arguments[2])
os.execvp(arguments[0], arguments)
""",
        encoding="utf-8",
    )
    fake.chmod(0o755)
    environment = dict(os.environ)
    environment.pop("SSH_AUTH_SOCK", None)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"

    completed = _run(archive, env=environment)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    destination = archive / "cloud-test" / ".claude"
    assert (destination / "history.jsonl").exists()
    assert not (destination / "auth.json").exists()


def test_list_prints_the_default_excludes(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "logs").mkdir(parents=True)
    _, machine_row = _local_machine_row(home)
    archive = _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n")
    listed = _run(archive, "--list")
    assert listed.returncode == 0, listed.stdout + listed.stderr
    assert "DEFAULT EXCLUDES" in listed.stdout
    assert "*\t*.sqlite\t" in listed.stdout
    assert ".claude\t/daemon/\t" in listed.stdout


def _cli_archive(tmp_path: Path, *, present: bool = True) -> tuple[Path, str]:
    home = tmp_path / "home"
    if present:
        (home / "logs").mkdir(parents=True)
        (home / "logs" / "event.jsonl").write_text("{}\n", encoding="utf-8")
    else:
        home.mkdir()
    short_name, machine_row = _local_machine_row(home)
    return _install_archive(tmp_path, machine_row, "*\tlogs\tlogs\trequired\n"), short_name


@pytest.mark.parametrize(
    "arguments",
    [
        ("--help", "--bogus"),
        ("--bogus", "--help"),
        ("--history", "--min-free-bytes", "0"),
        ("--history", "--backfill-history"),
        ("--list", "--dry-run"),
        ("--list", "--min-free-bytes", "0"),
        ("--check-sources", "--min-free-bytes", "0"),
        ("--dry-run", "--check-sources"),
        ("--list", "--list"),
        ("--json", "--json", "--list"),
        ("-h", "--help"),
        ("--min-free-bytes", "1", "--min-free-bytes", "2"),
        ("--min-free-bytes", "1_0"),
        ("--min-free-bytes", "+5"),
        ("--min-free-bytes", " 5"),
        ("--min-free-bytes", "-1"),
        ("--min-free-bytes", ""),
        ("--machine", ""),
        ("--machine",),
        ("positional",),
        ("--", "--list"),
        ("--machine=host",),
    ],
)
def test_a_bad_line_does_no_work(tmp_path: Path, arguments: tuple[str, ...]) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, *arguments)
    assert completed.returncode == 2, completed.stdout + completed.stderr
    if "--json" in arguments:
        assert json.loads(completed.stdout)["schema"] == "log-archive-error/v1"
    else:
        assert completed.stdout == ""
    assert completed.stderr.startswith("error: ")
    assert not (archive / "_fetch_runs").exists()
    assert not (archive / "_fetch_state").exists()


def test_duplicate_selectors_refuse(tmp_path: Path) -> None:
    archive, short_name = _cli_archive(tmp_path)
    for arguments in (
        ("--list", "--machine", short_name, "--machine", short_name),
        ("--list", "--root", "logs", "--root", "logs"),
    ):
        completed = _run(archive, *arguments)
        assert completed.returncode == 2
        assert "may be selected only once" in completed.stderr


def test_help_survives_a_valid_line_and_names_the_exits(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, "--list", "--help")
    assert completed.returncode == 0
    assert completed.stdout.startswith("Usage: fetch_agent_logs.py [--json]")
    assert "Exit 1" in completed.stdout and "130" in completed.stdout
    assert not (archive / "_fetch_runs").exists()

    documented = _run(archive, "--json", "--help")
    assert documented.returncode == 0
    document = json.loads(documented.stdout)
    assert document["schema"] == "log-archive/v1"
    assert document["command"] == "help"
    assert document["usage"] == completed.stdout


def test_json_refusals_carry_the_stderr_words(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, "--json", "--bogus")
    assert completed.returncode == 2
    document = json.loads(completed.stdout)
    assert document == {
        "schema": "log-archive-error/v1",
        "kind": "usage",
        "error": "unknown option: --bogus",
        "exit_code": 2,
    }
    assert completed.stderr == "error: unknown option: --bogus\n"

    unknown = _run(archive, "--json", "--list", "--machine", "nope")
    assert unknown.returncode == 2
    assert json.loads(unknown.stdout)["kind"] == "config"
    assert not (archive / "_fetch_runs").exists()


def test_json_as_a_selector_value_is_not_the_flag(tmp_path: Path) -> None:
    archive = _install_archive(
        tmp_path,
        "--json\tunused.invalid\t/tmp/unused\n",
        "*\tlogs\tlogs\toptional\n",
    )
    completed = _run(archive, "--list", "--machine", "--json")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert completed.stdout.startswith("MACHINES\n")


def test_list_json_names_the_matrix_and_transports(tmp_path: Path) -> None:
    archive, short_name = _cli_archive(tmp_path)
    completed = _run(archive, "--json", "--list")
    assert completed.returncode == 0, completed.stderr
    assert completed.stderr == ""
    document = json.loads(completed.stdout)
    assert document["schema"] == "log-archive/v1"
    assert document["command"] == "list"
    assert document["machines"][0]["short_name"] == short_name
    assert document["machines"][0]["transport"] == "ssh"
    (operation,) = document["operations"]
    assert operation["machine"] == short_name
    assert operation["transport"] == "local"
    assert operation["local"] is True
    assert operation["destination"] == str(archive / short_name / "logs")
    assert any(rule["pattern"] == "*.sqlite" for rule in document["default_excludes"])
    assert not (archive / "_fetch_runs").exists()


def test_list_judges_the_archive_and_destinations(tmp_path: Path) -> None:
    """The inspection step shouldn't approve what the run then refuses."""
    archive, short_name = _cli_archive(tmp_path)
    archive.chmod(0o755)
    listed = _run(archive, "--list")
    assert listed.returncode == 2
    assert "must be private" in listed.stderr
    assert listed.stdout == ""
    archive.chmod(0o700)

    outside = tmp_path / "outside"
    outside.mkdir()
    (archive / short_name).symlink_to(outside, target_is_directory=True)
    listed = _run(archive, "--json", "--list")
    assert listed.returncode == 2
    assert json.loads(listed.stdout)["kind"] == "safety"
    assert "contains a symlink" in listed.stderr
    assert list(outside.iterdir()) == []
    assert not (archive / "_fetch_runs").exists()


def test_history_json_keeps_tsv_spellings(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    missing = _run(archive, "--json", "--history")
    assert missing.returncode == 0
    document = json.loads(missing.stdout)
    assert document["present"] is False
    assert document["legacy"] is False
    assert document["rows"] == []
    assert document["columns"][0] == "run_id"

    assert _run(archive, "--check-sources").returncode == 0
    viewed = _run(archive, "--json", "--history")
    document = json.loads(viewed.stdout)
    assert document["present"] is True
    (row,) = document["rows"]
    assert row["mode"] == "check_sources"
    assert row["exit_code"] == "0"
    assert isinstance(row["duration_seconds"], str)

    backfilled = _run(archive, "--json", "--backfill-history")
    assert backfilled.returncode == 0, backfilled.stderr
    document = json.loads(backfilled.stdout)
    assert document["command"] == "backfill-history"
    assert document["added"] == 0
    assert document["migrated"] is False
    assert "added 0 missing run(s)" in backfilled.stderr


def test_history_that_is_not_utf8_refuses_by_name(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    runs = archive / "_fetch_runs"
    runs.mkdir(mode=0o700)
    (runs / "history.tsv").write_bytes(b"run_id\t\xff\n")
    completed = _run(archive, "--json", "--history")
    assert completed.returncode == 2
    assert "Traceback" not in completed.stderr
    assert json.loads(completed.stdout)["kind"] == "safety"

    (runs / "history.tsv").unlink()
    outside = tmp_path / "outside-history.tsv"
    outside.write_text("run_id\n", encoding="utf-8")
    (runs / "history.tsv").symlink_to(outside)
    completed = _run(archive, "--history")
    assert completed.returncode == 2
    assert "safe owned regular file" in completed.stderr


def test_a_json_run_keeps_stdout_for_the_document(tmp_path: Path) -> None:
    archive, short_name = _cli_archive(tmp_path)
    completed = _run(archive, "--json", "--check-sources")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    document = json.loads(completed.stdout)
    assert document["schema"] == "log-archive/v1"
    assert document["command"] == "check_sources"
    assert document["summary"]["exit_code"] == 0
    assert document["summary"]["successful_operations"] == 1
    (result,) = document["results"]
    assert result["machine"] == short_name
    assert result["status"] == "present"
    assert document["progress_error"] is None
    receipt = Path(document["receipt"])
    assert (receipt / "run.tsv").is_file()
    assert "Mode: check_sources" in completed.stderr
    assert "Mode: check_sources" in (receipt / "fetch.log").read_text(encoding="utf-8")


def test_a_failed_json_run_is_still_one_document(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path, present=False)
    completed = _run(archive, "--json", "--check-sources")
    assert completed.returncode == 1, completed.stdout + completed.stderr
    document = json.loads(completed.stdout)
    assert document["summary"]["status"] == "failed"
    assert document["summary"]["failed_operations"] == 1
    assert Path(document["receipt"]).is_dir()


def test_a_held_lock_answers_json_without_a_receipt(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    state = archive / "_fetch_state"
    state.mkdir(mode=0o700)
    lock = (state / "fetch.lock").open("a+", encoding="utf-8")
    try:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        completed = _run(archive, "--json", "--check-sources")
    finally:
        fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
        lock.close()
    assert completed.returncode == 2
    assert json.loads(completed.stdout)["kind"] == "lock_busy"


def test_output_that_cannot_land_is_exit_two(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    with Path("/dev/full").open("wb") as full:
        completed = subprocess.run(
            [str(archive / "fetch_agent_logs.sh"), "--list"],
            cwd=archive,
            stdout=full,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
    assert completed.returncode == 2
    assert "cannot write output" in completed.stderr
    assert "Traceback" not in completed.stderr

    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), "--list"],
        cwd=archive,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert process.stdout is not None and process.stderr is not None
    process.stdout.close()
    assert process.wait() == 2
    assert "Broken pipe" in process.stderr.read()


def test_broken_progress_does_not_kill_a_run(tmp_path: Path) -> None:
    """The log file is the record, so the receipt still seals."""
    archive, _ = _cli_archive(tmp_path)
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), "--check-sources"],
        cwd=archive,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env={key: value for key, value in os.environ.items() if key != "SSH_AUTH_SOCK"},
    )
    assert process.stdout is not None and process.stderr is not None
    process.stdout.close()
    assert process.wait() == 0
    stderr = process.stderr.read()
    assert "Traceback" not in stderr
    receipt = _latest_receipt(archive)
    assert "Mode: check_sources" in (receipt / "fetch.log").read_text(encoding="utf-8")
    assert stat.S_IMODE(receipt.stat().st_mode) == 0o500


def test_a_refusal_does_not_echo_controls_or_pages(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, "--json", "--bogus\nforged" + "x" * 500)
    assert completed.returncode == 2
    assert "\nforged" not in completed.stderr
    assert len(completed.stderr) < 300
    assert json.loads(completed.stdout)["kind"] == "usage"


# --- a blocked stream, a broken archive, and strange filenames ----------------
#
# The pipe cases here aren't timing races. Each one waits on something
# it can observe -- a pipe that's exactly full, a receipt whose
# run.tsv is complete, a log line -- and the fetcher sits in a state
# that outlasts the wait either way, so a hot machine only changes
# which of two equivalent moments the signal lands in. The generous
# bounds distinguish "wedged" from "slow"; none of them measures a
# duration.


def _unread_bytes(descriptor: int) -> int:
    count = array.array("i", [0])
    fcntl.ioctl(descriptor, termios.FIONREAD, count, True)
    return int(count[0])


def _pipe_is_full(write_end: int) -> bool:
    poller = select.poll()
    poller.register(write_end, select.POLLOUT)
    return not poller.poll(0)


def _wait_until(predicate: Callable[[], bool], description: str) -> None:
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError(f"60s without {description}")


def _stream_environment(fake_bin: Path) -> dict[str, str]:
    fake_bin.mkdir(exist_ok=True)
    if not (fake_bin / "tmux").exists():
        (fake_bin / "tmux").write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        (fake_bin / "tmux").chmod(0o755)
    environment = dict(os.environ)
    environment.pop("SSH_AUTH_SOCK", None)
    environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
    return environment


def _only_receipt(archive: Path) -> Path | None:
    runs = archive / "_fetch_runs"
    if not runs.is_dir():
        return None
    receipts = [
        path
        for path in runs.iterdir()
        if path.is_dir() and not path.is_symlink()
    ]
    return receipts[0] if len(receipts) == 1 else None


def _receipt_is_open(archive: Path) -> bool:
    receipt = _only_receipt(archive)
    if receipt is None or not (receipt / "run.tsv").exists():
        return False
    return "min_free_bytes" in (receipt / "run.tsv").read_text(
        encoding="utf-8", errors="replace"
    )


def _assert_sealed_interrupted(archive: Path) -> Path:
    receipt = _latest_receipt(archive)
    assert stat.S_IMODE(receipt.stat().st_mode) == 0o500
    rows = _read_tsv(receipt / "results.tsv")
    assert rows and all(row["status"] == "interrupted" for row in rows)
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")
    assert len(history) == 1 and history[0]["run_id"] == receipt.name
    log = (receipt / "fetch.log").read_text(encoding="utf-8")
    assert "interrupted" in log.lower()
    assert f"Metadata: {receipt}" in log
    return receipt


def test_a_full_pipe_at_the_run_header_still_seals_the_receipt(
    tmp_path: Path,
) -> None:
    """The header belongs inside the region that guarantees finalization.

    It used to sit before it, so a reader that stopped, plus a signal,
    left an unsealed receipt at 130 with an empty log. The fake tmux
    sleeps so the run is still a run even on a machine slow enough
    that the progress bound expires before the test gets its signal
    in; either moment has to end the same way.
    """
    archive, _ = _cli_archive(tmp_path)
    fake_bin = tmp_path / "stream-bin"
    fake_bin.mkdir()
    (fake_bin / "tmux").write_text("#!/bin/sh\nsleep 120\n", encoding="utf-8")
    (fake_bin / "tmux").chmod(0o755)
    read_end, write_end = os.pipe()
    os.set_blocking(write_end, False)
    try:
        while True:
            os.write(write_end, b"x" * 65536)
    except BlockingIOError:
        pass
    os.set_blocking(write_end, True)
    assert _unread_bytes(read_end) == fcntl.fcntl(read_end, fcntl.F_GETPIPE_SZ)
    errors = (tmp_path / "stderr.txt").open("wb")
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), "--check-sources"],
        cwd=archive,
        stdout=write_end,
        stderr=errors,
        env=_stream_environment(fake_bin),
    )
    os.close(write_end)
    try:
        _wait_until(lambda: _receipt_is_open(archive), "an open receipt")
        process.send_signal(signal.SIGINT)
        # Nobody drains the pipe. Exiting at all is the proof.
        assert process.wait(timeout=60) == 1
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(read_end)
    receipt = _assert_sealed_interrupted(archive)
    assert "Run: " in (receipt / "fetch.log").read_text(encoding="utf-8")
    assert "Traceback" not in (tmp_path / "stderr.txt").read_text(encoding="utf-8")


@pytest.mark.parametrize("signum", [signal.SIGINT, signal.SIGTERM])
def test_a_full_pipe_during_the_run_cannot_wedge_finalization(
    tmp_path: Path, signum: int
) -> None:
    """Finalization ignores signals, so it mustn't wait for a reader.

    A fetch blocked on rsync's progress, interrupted, used to try the
    same full stdout again under ``SIG_IGN`` and stay there, with
    SIGKILL as the only exit. The fake rsync emits far more than a
    pipe holds and then sleeps, so the run is either stalled on
    progress or waiting on rsync when the signal lands.
    """
    archive, _ = _cli_archive(tmp_path)
    fake_bin = tmp_path / "stream-bin"
    fake_bin.mkdir()
    rsync = fake_bin / "rsync"
    rsync.write_text(
        "#!/usr/bin/env python3\n"
        "import sys, time\n"
        "sys.stdout.write('r' * (2 * 1024 * 1024))\n"
        "sys.stdout.flush()\n"
        "time.sleep(120)\n",
        encoding="utf-8",
    )
    rsync.chmod(0o755)
    read_end, write_end = os.pipe()
    errors = (tmp_path / "stderr.txt").open("wb")
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh")],
        cwd=archive,
        stdout=write_end,
        stderr=errors,
        env=_stream_environment(fake_bin),
    )
    try:
        # Small header lines fragment a pipe's buffers, so "no longer
        # writable" is the observable fact rather than a byte count
        # that may never reach the nominal capacity.
        _wait_until(lambda: _pipe_is_full(write_end), "a pipe filled by progress")
        process.send_signal(signum)
        # No second signal and nobody draining: finalization ignores
        # termination, so exiting here is what proves it didn't try
        # to wait for this reader. Racing more signals against a
        # finalization that may already have finished would only test
        # the scheduler.
        assert process.wait(timeout=60) == 1
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(write_end)
        os.close(read_end)
    _assert_sealed_interrupted(archive)
    stderr = (tmp_path / "stderr.txt").read_text(encoding="utf-8")
    assert "progress to stdout stopped" in stderr
    assert "Traceback" not in stderr


@pytest.mark.parametrize(
    ("signum", "expected"), [(signal.SIGINT, 130), (signal.SIGTERM, 143)]
)
def test_a_signal_during_the_final_document_adds_no_second_one(
    tmp_path: Path, signum: int, expected: int
) -> None:
    """Half a document plus an exit parses as an interruption, and
    that's more than half a document with an error glued to it does."""
    archive, _ = _cli_archive(tmp_path)
    module = _fetcher_module()
    columns = module.HISTORY_COLUMNS  # type: ignore[attr-defined]
    runs = archive / "_fetch_runs"
    runs.mkdir(mode=0o700)
    rows = "".join(
        "\t".join([f"run-{index:05d}-" + "y" * 200] + [""] * (len(columns) - 1))
        + "\n"
        for index in range(3000)
    )
    (runs / "history.tsv").write_text("\t".join(columns) + "\n" + rows, encoding="utf-8")
    read_end, write_end = os.pipe()
    errors = (tmp_path / "stderr.txt").open("wb")
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), "--json", "--history"],
        cwd=archive,
        stdout=write_end,
        stderr=errors,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    os.close(write_end)
    capacity = fcntl.fcntl(read_end, fcntl.F_GETPIPE_SZ)
    try:
        _wait_until(
            lambda: _unread_bytes(read_end) == capacity,
            "the final document filling the pipe",
        )
        process.send_signal(signum)
        # Still nobody draining: a refusal that tried to write its own
        # document here would block until somebody did.
        assert process.wait(timeout=60) == expected
        data = b""
        while True:
            chunk = os.read(read_end, 65536)
            if not chunk:
                break
            data += chunk
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(read_end)
    assert data.startswith(b"{")
    assert b"log-archive-error" not in data
    assert "interrupted" in (tmp_path / "stderr.txt").read_text(encoding="utf-8")


@pytest.mark.parametrize(
    ("signum", "expected"), [(signal.SIGINT, 130), (signal.SIGTERM, 143)]
)
@pytest.mark.parametrize("refusal", ["usage", "safety"])
def test_a_signal_during_the_error_document_is_not_a_traceback(
    tmp_path: Path, refusal: str, signum: int, expected: int
) -> None:
    """An error document is a final document too.

    It's written from an ``except`` handler, so nothing above the
    refusal caught what a signal raised while it blocked on a full
    pipe: SIGINT killed the process with a traceback and SIGTERM
    exited 1, where the documented exits are 130 and 143. The pipe
    starts full, and the stderr note is the observable state -- once
    it has landed, the refusal is either building its document or
    blocked writing it, and either moment has to end the same way.
    """
    archive, _ = _cli_archive(tmp_path)
    if refusal == "safety":
        (archive / "_fetch_runs").write_text("x", encoding="utf-8")
        arguments = ["--json", "--list"]
    else:
        arguments = ["--json", "--bogus"]
    read_end, write_end = os.pipe()
    os.set_blocking(write_end, False)
    try:
        while True:
            os.write(write_end, b"x" * 65536)
    except BlockingIOError:
        pass
    os.set_blocking(write_end, True)
    capacity = fcntl.fcntl(read_end, fcntl.F_GETPIPE_SZ)
    assert _unread_bytes(read_end) == capacity
    errors_path = tmp_path / "stderr.txt"
    errors = errors_path.open("wb")
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), *arguments],
        cwd=archive,
        stdout=write_end,
        stderr=errors,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    os.close(write_end)
    try:
        _wait_until(
            lambda: errors_path.read_bytes().endswith(b"\n"),
            "the refusal's stderr note",
        )
        process.send_signal(signum)
        # Nobody drains the pipe. Exiting at the documented code,
        # rather than tracing back, is the whole proof.
        assert process.wait(timeout=60) == expected
        data = b""
        while True:
            chunk = os.read(read_end, 65536)
            if not chunk:
                break
            data += chunk
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(read_end)
    # No byte of the document landed, and no second attempt followed.
    assert data == b"x" * capacity
    stderr = errors_path.read_text(encoding="utf-8")
    assert "Traceback" not in stderr
    assert "run interrupted by" in stderr
    assert stderr.startswith("error: ")
    assert len(stderr.splitlines()) == 2


def test_a_fifo_history_or_config_refuses_instead_of_hanging(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path / "history-case")
    (archive / "_fetch_runs").mkdir(mode=0o700)
    os.mkfifo(archive / "_fetch_runs" / "history.tsv", 0o600)
    completed = subprocess.run(
        [str(archive / "fetch_agent_logs.sh"), "--json", "--history"],
        cwd=archive,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    assert completed.returncode == 2
    assert json.loads(completed.stdout)["kind"] == "safety"

    archive, _ = _cli_archive(tmp_path / "config-case")
    (archive / "machines.tsv").unlink()
    os.mkfifo(archive / "machines.tsv", 0o600)
    completed = subprocess.run(
        [str(archive / "fetch_agent_logs.sh"), "--list"],
        cwd=archive,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    assert completed.returncode == 2
    assert "owned regular file" in completed.stderr


def _history_columns() -> tuple[str, ...]:
    module = _fetcher_module()
    columns: tuple[str, ...] = module.HISTORY_COLUMNS  # type: ignore[attr-defined]
    return columns


def _archive_snapshot(archive: Path) -> dict[str, tuple[int, str]]:
    snapshot: dict[str, tuple[int, str]] = {}
    for path in sorted(archive.rglob("*")):
        metadata = path.lstat()
        detail = (
            os.readlink(path) if stat.S_ISLNK(metadata.st_mode) else str(metadata.st_size)
        )
        snapshot[str(path.relative_to(archive))] = (metadata.st_mode, detail)
    snapshot["."] = (archive.lstat().st_mode, "")
    return snapshot


def _restore_modes(archive: Path) -> None:
    for root, directories, files in os.walk(archive):
        os.chmod(root, 0o700)
        for name in files:
            path = Path(root) / name
            if not path.is_symlink():
                path.chmod(0o600)
        del directories


@pytest.mark.parametrize(
    ("case", "expected"),
    [
        ("runs-symlink", "symlink"),
        ("state-file", "not a directory"),
        ("lock-symlink", "fetch lock is not a regular file"),
        ("lock-fifo", "fetch lock is not a regular file"),
        ("latest-file", "non-symlink latest"),
        ("malformed-history", "unsupported history schema"),
        ("duplicate-history", "duplicate or empty run_id"),
        ("history-readonly", "appendable (permissions)"),
        ("archive-readonly", "archive cannot hold"),
        ("destination-missing-readonly", "archive cannot hold"),
        ("partials-symlink", "symlink"),
        ("partials-readonly-intermediate", "archive cannot hold"),
    ],
)
def test_list_judges_the_archive_state_a_run_would_meet(
    tmp_path: Path, case: str, expected: str
) -> None:
    """Each of these listed cleanly once and refused the next run.

    The snapshot around the list is the other half: judging the state
    is read-only work, so no directory appears and no mode moves.
    """
    archive, short_name = _cli_archive(tmp_path)
    runs = archive / "_fetch_runs"
    state = archive / "_fetch_state"
    columns = _history_columns()
    if case == "runs-symlink":
        outside = tmp_path / "outside"
        outside.mkdir()
        runs.symlink_to(outside, target_is_directory=True)
    elif case == "state-file":
        state.write_text("x", encoding="utf-8")
    elif case == "lock-symlink":
        state.mkdir(mode=0o700)
        (state / "fetch.lock").symlink_to(tmp_path / "nope")
    elif case == "lock-fifo":
        state.mkdir(mode=0o700)
        os.mkfifo(state / "fetch.lock", 0o600)
    elif case == "latest-file":
        runs.mkdir(mode=0o700)
        (runs / "latest").write_text("x", encoding="utf-8")
    elif case == "malformed-history":
        runs.mkdir(mode=0o700)
        (runs / "history.tsv").write_text("bogus\n", encoding="utf-8")
    elif case == "duplicate-history":
        runs.mkdir(mode=0o700)
        row = "\t".join(["x"] + [""] * (len(columns) - 1)) + "\n"
        (runs / "history.tsv").write_text(
            "\t".join(columns) + "\n" + row + row, encoding="utf-8"
        )
    elif case == "history-readonly":
        runs.mkdir(mode=0o700)
        (runs / "history.tsv").write_text("\t".join(columns) + "\n", encoding="utf-8")
        (runs / "history.tsv").chmod(0o400)
    elif case == "archive-readonly":
        archive.chmod(0o500)
    elif case == "destination-missing-readonly":
        runs.mkdir(mode=0o700)
        state.mkdir(mode=0o700)
        archive.chmod(0o500)
    elif case == "partials-symlink":
        (state / "partials").mkdir(parents=True, mode=0o700)
        outside = tmp_path / "outside"
        outside.mkdir()
        (state / "partials" / short_name).symlink_to(outside, target_is_directory=True)
    else:
        (state / "partials").mkdir(parents=True, mode=0o700)
        (state / "partials").chmod(0o500)
    try:
        before = _archive_snapshot(archive)
        listed = _run(archive, "--json", "--list")
        assert listed.returncode == 2, listed.stdout + listed.stderr
        assert json.loads(listed.stdout)["kind"] == "safety"
        assert expected in listed.stderr
        assert _archive_snapshot(archive) == before
    finally:
        _restore_modes(archive)


def test_list_does_not_refuse_what_a_run_simply_repairs(tmp_path: Path) -> None:
    """A runs or machine directory at 0500 gets reset by the run, and
    refusing it in the list would be its own kind of lying."""
    archive, short_name = _cli_archive(tmp_path)
    for path in (
        archive / "_fetch_runs",
        archive / "_fetch_state",
        archive / short_name,
    ):
        path.mkdir(mode=0o700)
        path.chmod(0o500)
    try:
        before = _archive_snapshot(archive)
        listed = _run(archive, "--json", "--list")
        assert listed.returncode == 0, listed.stdout + listed.stderr
        assert _archive_snapshot(archive) == before
    finally:
        _restore_modes(archive)


def test_latest_and_partials_refuse_before_a_receipt_exists(tmp_path: Path) -> None:
    archive, short_name = _cli_archive(tmp_path / "latest-case")
    runs = archive / "_fetch_runs"
    runs.mkdir(mode=0o700)
    (runs / "latest").write_text("x", encoding="utf-8")
    completed = _run(archive, "--json", "--check-sources")
    assert completed.returncode == 2
    assert json.loads(completed.stdout)["kind"] == "safety"
    assert [path.name for path in runs.iterdir()] == ["latest"]

    archive, short_name = _cli_archive(tmp_path / "partials-case")
    partials = archive / "_fetch_state" / "partials"
    partials.mkdir(parents=True, mode=0o700)
    outside = tmp_path / "outside"
    outside.mkdir()
    (partials / short_name).symlink_to(outside, target_is_directory=True)
    completed = _run(archive, "--json")
    assert completed.returncode == 2, completed.stdout + completed.stderr
    assert json.loads(completed.stdout)["kind"] == "safety"
    assert "internal_error" not in completed.stdout
    assert not (archive / "_fetch_runs").exists()
    assert list(outside.iterdir()) == []


def test_a_non_utf8_archive_path_has_one_spelling_everywhere(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "logs").mkdir(parents=True)
    (home / "logs" / "event.jsonl").write_text("{}\n", encoding="utf-8")
    _, machine_row = _local_machine_row(home)
    parent = tmp_path / os.fsdecode(b"strange-\xff")
    parent.mkdir()
    archive = _install_archive(parent, machine_row, "*\tlogs\tlogs\trequired\n")
    # The test interpreter directly, because this case is about the
    # fetcher's spelling and a launcher shim on some hosts won't even
    # accept a non-UTF-8 argv.
    completed = subprocess.run(
        [sys.executable, str(archive / "fetch_agent_logs.py"), "--json", "--check-sources"],
        cwd=archive,
        capture_output=True,
        text=True,
        check=False,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    document = json.loads(completed.stdout)
    assert r"\udcff" in document["receipt"]
    receipt = _latest_receipt(archive)
    assert r"strange-\udcff" in (receipt / "run.tsv").read_text(encoding="utf-8")
    assert r"strange-\udcff" in (receipt / "fetch.log").read_text(encoding="utf-8")


def test_retained_and_source_names_that_are_not_utf8_stay_readable(
    tmp_path: Path,
) -> None:
    """Log archives are exactly where strange filenames accumulate,
    so the warning, the manifest and the log all need the escape --
    and a lone surrogate escape in JSONL isn't one a strict reader
    takes back."""
    archive, short_name = _cli_archive(tmp_path)
    source = tmp_path / "home" / "logs"
    (source / os.fsdecode(b"new-\xff.txt")).write_bytes(b"new\n")
    destination = archive / short_name / "logs"
    destination.mkdir(parents=True, mode=0o700)
    (destination / os.fsdecode(b"bad-\xff.db")).write_bytes(b"x")
    completed = _run(archive, "--json")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert json.loads(completed.stdout)["results"][0]["status"] == "fetched"
    receipt = _latest_receipt(archive)
    for name in ("warnings.jsonl", f"manifests/{short_name}/logs.jsonl"):
        raw = (receipt / name).read_bytes()
        assert not re.search(rb"(?<!\\)\\udcff", raw), name
    warnings = [
        json.loads(line)
        for line in (receipt / "warnings.jsonl").read_text(encoding="utf-8").splitlines()
    ]
    assert any(warning["path"] == r"bad-\udcff.db" for warning in warnings)
    manifest = [
        json.loads(line)
        for line in (receipt / "manifests" / short_name / "logs.jsonl")
        .read_text(encoding="utf-8")
        .splitlines()
    ]
    assert any(entry["path"] == r"new-\udcff.txt" for entry in manifest)
    assert r"bad-\udcff.db" in (receipt / "fetch.log").read_text(encoding="utf-8")


def test_leading_zeros_are_not_digits_of_the_reserve(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, "--dry-run", "--min-free-bytes", "0" * 5000)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    completed = _run(archive, "--dry-run", "--min-free-bytes", "1" + "0" * 5000)
    assert completed.returncode == 2
    assert "too many digits" in completed.stderr


def test_a_config_field_cannot_forge_a_log_line(tmp_path: Path) -> None:
    archive = _install_archive(
        tmp_path,
        '"bad\nforged' + "x" * 400 + '"\thost.example.com\t/home/x\n',
        "*\tlogs\tlogs\toptional\n",
    )
    completed = _run(archive, "--json", "--list")
    assert completed.returncode == 2
    assert completed.stderr.count("\n") == 1
    assert len(completed.stderr) < 300
    assert len(json.loads(completed.stdout)["error"]) < 300


def test_both_pipes_closed_is_still_exit_two(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    out_read, out_write = os.pipe()
    err_read, err_write = os.pipe()
    os.close(out_read)
    os.close(err_read)
    process = subprocess.Popen(
        [str(archive / "fetch_agent_logs.sh"), "--list"],
        cwd=archive,
        stdout=out_write,
        stderr=err_write,
        env=_stream_environment(tmp_path / "stream-bin"),
    )
    os.close(out_write)
    os.close(err_write)
    assert process.wait(timeout=60) == 2


def test_history_display_shows_damage_that_a_run_refuses(tmp_path: Path) -> None:
    """Showing a damaged history is how somebody diagnoses it. The
    words just don't claim the archive was judged, and a quoted field
    comes back as the parser read it rather than as its exact bytes."""
    archive, _ = _cli_archive(tmp_path)
    columns = _history_columns()
    runs = archive / "_fetch_runs"
    runs.mkdir(mode=0o700)
    def row(run_id: str) -> str:
        return "\t".join([run_id] + [""] * (len(columns) - 1)) + "\n"

    history = runs / "history.tsv"
    history.write_text(
        "\t".join(columns) + "\n" + row("x") + row("x") + row("") + row('"x""y"'),
        encoding="utf-8",
    )
    viewed = _run(archive, "--json", "--history")
    assert viewed.returncode == 0, viewed.stderr
    assert [item["run_id"] for item in json.loads(viewed.stdout)["rows"]] == [
        "x",
        "x",
        "",
        'x"y',
    ]
    history.chmod(0)
    try:
        completed = _run(archive, "--json", "--history")
        assert completed.returncode == 2
        assert "permissions" in completed.stderr
        assert "owned" not in completed.stderr
    finally:
        history.chmod(0o600)


def test_the_backfill_count_and_rows_are_one_observation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    archive, _ = _cli_archive(tmp_path)
    module = _fetcher_module()
    original = module._read_history  # type: ignore[attr-defined]
    lock_was_held: list[bool] = []

    def read_history(archive_dir: Path) -> object:
        with (archive_dir / "_fetch_state" / "fetch.lock").open("a+") as lock:
            try:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                lock_was_held.append(True)
            else:
                fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
                lock_was_held.append(False)
        return original(archive_dir)

    monkeypatch.setattr(module, "_read_history", read_history)
    monkeypatch.setattr(module, "__file__", str(archive / "fetch_agent_logs.py"))
    assert module._main(("--json", "--backfill-history")) == 0  # type: ignore[attr-defined]
    capfd.readouterr()
    assert lock_was_held == [True]


def test_the_help_scopes_the_list_and_exit_two_honestly(tmp_path: Path) -> None:
    archive, _ = _cli_archive(tmp_path)
    completed = _run(archive, "--help")
    usage = " ".join(completed.stdout.split())
    assert "doesn't require rsync, du, ssh or agentcloudctl" in usage
    assert "that the lock is free" in usage
    assert "damaged receipt" in usage
    assert "a final answer that can't be written" in usage
    assert "Lost progress doesn't change a run's exit" in usage
    assert "an error document included" in usage
    assert "that a destination's contents can be read" in usage
    assert "even when every operation had already been recorded" in usage


@pytest.mark.parametrize(
    "case", ["runs", "state", "machine", "partials-intermediate"]
)
def test_an_unsearchable_directory_is_named_instead_of_its_child(
    tmp_path: Path, case: str
) -> None:
    """A directory nobody can look inside makes every name below it
    answer Permission denied, so naming the child would send the
    reader after a history file or a lock that may not exist."""
    archive, short_name = _cli_archive(tmp_path)
    if case == "runs":
        directory = archive / "_fetch_runs"
        child = directory / "history.tsv"
    elif case == "state":
        directory = archive / "_fetch_state"
        child = directory / "fetch.lock"
    elif case == "machine":
        directory = archive / short_name
        child = directory / "logs"
    else:
        directory = archive / "_fetch_state" / "partials"
        child = directory / short_name
    directory.mkdir(parents=True, mode=0o700)
    directory.chmod(0o400)
    try:
        # A presence check isn't held to partials only a transfer
        # creates, so that case speaks for the list and a dry run.
        actions = [("--json", "--list"), ("--json", "--dry-run")]
        if case != "partials-intermediate":
            actions.append(("--json", "--check-sources"))
        for arguments in actions:
            completed = _run(archive, *arguments)
            assert completed.returncode == 2, completed.stdout + completed.stderr
            assert json.loads(completed.stdout)["kind"] == "safety"
            assert "isn't searchable" in completed.stderr
            assert str(directory) in completed.stderr
            assert str(child) not in completed.stderr
        if case == "runs":
            viewed = _run(archive, "--json", "--history")
            assert viewed.returncode == 2
            assert str(directory) in viewed.stderr
            assert str(child) not in viewed.stderr
    finally:
        directory.chmod(0o700)


def test_an_unsearchable_leaf_a_run_resets_still_lists(tmp_path: Path) -> None:
    """The other half of the line: the run repairs an existing
    destination before it scans one and resets the partials leaf
    before rsync uses it, so 0400 there isn't a refusal the list
    gets to invent."""
    archive, short_name = _cli_archive(tmp_path)
    destination = archive / short_name / "logs"
    partials_leaf = archive / "_fetch_state" / "partials" / short_name / "logs"
    for path in (destination, partials_leaf):
        path.mkdir(parents=True, mode=0o700)
        (path / "old.jsonl").write_text("{}\n", encoding="utf-8")
        path.chmod(0o400)
    try:
        listed = _run(archive, "--json", "--list")
        assert listed.returncode == 0, listed.stdout + listed.stderr
        # The list is read-only, so approving the leaves didn't repair
        # them on the run's behalf.
        for path in (destination, partials_leaf):
            assert stat.S_IMODE(path.lstat().st_mode) == 0o400
    finally:
        for path in (destination, partials_leaf):
            path.chmod(0o700)


@pytest.mark.parametrize(
    ("mode", "contents"),
    [(0o400, True), (0o000, False), (0o100, False), (0o500, True)],
)
def test_an_existing_destination_is_repaired_before_it_is_scanned(
    tmp_path: Path, mode: int, contents: bool
) -> None:
    """Capacity is judged by expected growth, so the destination scan
    comes long before the transfer would have reset the leaf. A
    nonempty destination at 0400 listed cleanly and then failed the
    dry run as an internal error, because reading its names takes
    ``r`` while statting its children takes ``x``; empty leaves at
    0000 and 0100 failed at the scan itself."""
    archive, short_name = _cli_archive(tmp_path)
    destination = archive / short_name / "logs"
    destination.mkdir(parents=True, mode=0o700)
    if contents:
        (destination / "old.jsonl").write_text("{}\n", encoding="utf-8")
    destination.chmod(mode)
    try:
        assert _run(archive, "--json", "--list").returncode == 0
        completed = _run(archive, "--json", "--dry-run")
        assert completed.returncode == 0, completed.stdout + completed.stderr
        document = json.loads(completed.stdout)
        assert document["summary"]["status"] in {"complete", "complete_with_warnings"}
        assert [result["status"] for result in document["results"]] == [
            "dry_run_complete"
        ]
        assert stat.S_IMODE(destination.lstat().st_mode) == 0o700
    finally:
        destination.chmod(0o700)


def test_a_partials_leaf_nobody_can_read_still_runs(tmp_path: Path) -> None:
    """The half of the leaf judgement that already held: nothing reads
    the partials leaf before ``ensure_safe_directory`` resets it, and
    repairing the destination earlier mustn't move that."""
    archive, short_name = _cli_archive(tmp_path)
    leaf = archive / "_fetch_state" / "partials" / short_name / "logs"
    leaf.mkdir(parents=True, mode=0o700)
    (leaf / "old.jsonl").write_text("{}\n", encoding="utf-8")
    leaf.chmod(0o000)
    try:
        completed = _run(archive, "--json", "--dry-run")
        assert completed.returncode == 0, completed.stdout + completed.stderr
        assert stat.S_IMODE(leaf.lstat().st_mode) == 0o700
    finally:
        leaf.chmod(0o700)


@pytest.mark.parametrize("present", [True, False])
def test_a_breached_reserve_neither_repairs_nor_creates_a_destination(
    tmp_path: Path, present: bool
) -> None:
    """Repairing a destination belongs to the scan that needs it. A
    reserve that's already breached refuses on the disk alone, so it
    shouldn't chmod a leaf that's there or create directories for a
    run it's about to refuse."""
    archive, short_name = _cli_archive(tmp_path)
    destination = archive / short_name / "logs"
    if present:
        destination.mkdir(parents=True, mode=0o700)
        (destination / "old.jsonl").write_text("{}\n", encoding="utf-8")
        destination.chmod(0o400)
    try:
        completed = _run(
            archive, "--json", "--dry-run", "--min-free-bytes", "1000000000000000000"
        )
        assert completed.returncode == 1, completed.stdout + completed.stderr
        document = json.loads(completed.stdout)
        assert [result["status"] for result in document["results"]] == [
            "capacity_blocked"
        ]
        if present:
            assert stat.S_IMODE(destination.lstat().st_mode) == 0o400
        else:
            assert not (archive / short_name).exists()
            assert not (archive / "_fetch_state" / "partials").exists()
    finally:
        if present:
            destination.chmod(0o700)


@pytest.mark.parametrize("ending", ["sigint", "sigterm", "internal"])
def test_a_run_stopped_after_its_last_result_still_fails(
    tmp_path: Path,
    ending: str,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    """The summary used to derive everything from the results, so an
    interrupted run earned its exit 1 only from the incomplete
    results finalization invents for work that hadn't run yet. Once
    every operation is recorded there are none left to invent, and
    the window isn't small: ``record`` appends the result before it
    writes the ``Result:`` line, and that line polls a full pipe for
    ten seconds. A real signal there sealed a "complete" receipt at
    exit 0 while the log said the user had interrupted it.

    The fault lands in that line rather than through a pipe tuned to
    fill under it, because a committed case shouldn't depend on the
    test getting scheduled inside the product's ten-second silence
    bound on a hot machine. The real full-pipe cases above already
    prove that signals reach this handler.
    """
    archive, _ = _cli_archive(tmp_path)
    module = _fetcher_module()
    logger_type = module.RunLogger  # type: ignore[attr-defined]
    original_line = logger_type.line
    stopped: list[str] = []

    def line(self: object, message: str = "", *, error: bool = False) -> None:
        original_line(self, message, error=error)
        if message.startswith("Result:") and not stopped:
            stopped.append(message)
            if ending == "sigint":
                raise KeyboardInterrupt
            if ending == "sigterm":
                raise module.RunInterrupted("run interrupted by SIGTERM")  # type: ignore[attr-defined]
            raise RuntimeError("the run stopped after its last result")

    monkeypatch.setattr(logger_type, "line", line)
    monkeypatch.setattr(module, "__file__", str(archive / "fetch_agent_logs.py"))
    monkeypatch.delenv("SSH_AUTH_SOCK", raising=False)
    environment = _stream_environment(tmp_path / "stream-bin")
    monkeypatch.setenv("PATH", environment["PATH"])
    assert module._main(("--json", "--check-sources")) == 1  # type: ignore[attr-defined]
    document = json.loads(capfd.readouterr().out)
    assert stopped, "the fault never landed in the last progress line"
    assert document["summary"]["status"] == "failed"
    assert document["summary"]["exit_code"] == 1
    # The counts stay the results' own: the run failed, and no
    # operation did.
    assert document["summary"]["successful_operations"] == 1
    assert document["summary"]["failed_operations"] == 0
    assert [result["status"] for result in document["results"]] == ["present"]
    history = _read_tsv(archive / "_fetch_runs" / "history.tsv")
    assert [(row["status"], row["exit_code"]) for row in history] == [("failed", "1")]
    receipt = _latest_receipt(archive)
    assert stat.S_IMODE(receipt.stat().st_mode) == 0o500
    log = (receipt / "fetch.log").read_text(encoding="utf-8")
    assert "interrupted" in log.lower() or "failed unexpectedly" in log


def test_an_empty_history_shows_as_present_with_no_rows(tmp_path: Path) -> None:
    """A run accepts an empty history and writes the header, and the
    list approves it. Calling the same file an unsupported schema in
    the display was the two disagreeing for no reason."""
    archive, _ = _cli_archive(tmp_path)
    runs = archive / "_fetch_runs"
    runs.mkdir(mode=0o700)
    (runs / "history.tsv").write_text("", encoding="utf-8")
    viewed = _run(archive, "--json", "--history")
    assert viewed.returncode == 0, viewed.stderr
    document = json.loads(viewed.stdout)
    assert document["present"] is True
    assert document["legacy"] is False
    assert document["rows"] == []
    assert document["columns"] == list(_history_columns())
    assert _run(archive, "--history").stdout == "\t".join(_history_columns()) + "\n"
    assert _run(archive, "--list").returncode == 0
