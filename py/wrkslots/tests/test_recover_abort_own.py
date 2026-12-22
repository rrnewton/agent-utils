"""A lane aborts its own half-made create without a coordinator pid (#2017).

Recover ordinarily requires the named coordinator to be an ancestor of
the caller. A lane that created a slot and wants to roll that create
back has no coordinator to name; its authority is the recorded create
journal's owner: the caller must descend from that process identity
(the process lineage that ran `create`), and `_assert_caller_process`
proves that exactly. The hook configuration supplies a hook that only
runs for validate slots, so an agent create never triggers it.
"""

from __future__ import annotations

import json
import os
import subprocess

import pytest
from pathlib import Path

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    active_slots,
    checkout,
    command,
    create,
    create_journal_path,
    make_project,
    update_configuration,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def test_abort_own_create_without_coordinator_pid(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    # A hook that fails leaves a half-made create journal behind.
    update_configuration(project, post_provision_hooks=["false"])

    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()

    aborted = wrkslots.main(
        [
            "--project-root",
            str(project),
            "recover",
            "--slot",
            "slot01",
            "--abort-create",
        ]
    )
    assert aborted == 0
    assert active_slots(project) == []
    assert not journal.exists()
    assert not checkout(project).exists()


def _failed_create(tmp_path: Path) -> tuple[Path, Path]:
    project, _repository, _remote = make_project(tmp_path)
    update_configuration(project, post_provision_hooks=["false"])
    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()
    return project, journal


def _recover(project: Path, *extra: str) -> int:
    return wrkslots.main(
        ["--project-root", str(project), "recover", "--slot", "slot01", *extra]
    )


def test_abort_own_create_with_explicit_owner_pid(tmp_path: Path) -> None:
    """#2602: --owner-pid naming the journal owner (this process) aborts."""
    project, journal = _failed_create(tmp_path)

    aborted = _recover(project, "--abort-create", "--owner-pid", str(os.getpid()))

    assert aborted == 0
    assert not journal.exists()
    assert not checkout(project).exists()


def test_abort_own_explicit_owner_pid_refuses_a_guessed_live_pid(
    tmp_path: Path,
) -> None:
    """#2602: a different live process's pid is not the journal owner."""
    project, journal = _failed_create(tmp_path)
    sleeper = subprocess.Popen(["sleep", "60"])
    try:
        denied = _recover(project, "--abort-create", "--owner-pid", str(sleeper.pid))
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=10)

    assert denied != 0
    assert journal.is_file()
    assert checkout(project).exists()


def test_abort_own_explicit_owner_pid_refuses_a_different_live_ancestor(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2602: naming a different live ancestor fails the exact-match check.

    The journal owner is this test process. Naming its parent (a live
    process in the caller's ancestry, so the caller-ancestry proof alone
    would pass) must refuse at the journal-owner comparison itself.
    """
    project, journal = _failed_create(tmp_path)

    denied = _recover(
        project, "--abort-create", "--owner-pid", str(os.getppid())
    )

    assert denied != 0
    assert "does not match the create journal owner" in capsys.readouterr().err
    assert journal.is_file()
    assert checkout(project).exists()


def test_abort_own_owner_pid_refused_on_other_recover_routes(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2602 review NIT: --owner-pid outside the abort-own route refuses."""
    project, journal = _failed_create(tmp_path)

    assert (
        _recover(
            project,
            "--abort-create",
            "--coordinator-pid",
            str(os.getpid()),
            "--owner-pid",
            str(os.getpid()),
        )
        != 0
    )
    assert (
        "--owner-pid applies with --abort-create --slot SLOT and no "
        "--coordinator-pid" in capsys.readouterr().err
    )
    assert journal.is_file()
    assert checkout(project).exists()


def test_pinned_old_reader_reads_the_journal_and_post_abort_state(
    tmp_path: Path,
) -> None:
    """#2600/#2602 reader skew: no new persisted shape reaches the journal.

    The pinned old reader (f79789533dc0, the deployed pin) must classify
    a create journal the fixed writer left, and must read the global
    state cleanly after the owner abort removed it.
    """
    project, journal = _failed_create(tmp_path)
    repo_root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"],
        cwd=Path(__file__).parent,
        text=True,
        capture_output=True,
        check=False,
    )
    archive = (
        subprocess.run(
            ["git", "archive", "f79789533dc0", "py"],
            cwd=repo_root.stdout.strip(),
            capture_output=True,
            check=False,
        )
        if repo_root.returncode == 0
        else None
    )
    if archive is None or archive.returncode != 0:
        pytest.skip("pinned wrkslots commit f79789533dc0 is unavailable")
    extracted = tmp_path / "pinned-wrkslots"
    extracted.mkdir()
    subprocess.run(["tar", "-x", "-C", str(extracted)], input=archive.stdout, check=True)
    reader_code = (
        "import sys; sys.path.insert(0, sys.argv[1]);"
        "from wrkslots import cli;"
        "config = cli._load_config(sys.argv[2], 'testhost');"
        "cli._load_events(config);"
        "states, archives = cli._validate_global_state(config);"
        "cli._classify_create_journals(config, states, archives)"
    )

    def read_old() -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["python3", "-c", reader_code, str(extracted / "py"), str(project)],
            text=True,
            capture_output=True,
            check=False,
        )

    before = read_old()
    assert before.returncode == 0, before.stderr
    assert journal.is_file()
    assert _recover(project, "--abort-create", "--owner-pid", str(os.getpid())) == 0
    after = read_old()
    assert after.returncode == 0, after.stderr


def test_owner_pid_does_not_unlock_abort_import_or_resume(
    tmp_path: Path,
) -> None:
    """#2602: the owner proof is scoped to --abort-create only."""
    project, journal = _failed_create(tmp_path)

    assert _recover(project, "--abort-import", "--owner-pid", str(os.getpid())) != 0
    assert _recover(project, "--owner-pid", str(os.getpid())) != 0
    assert journal.is_file()
    assert checkout(project).exists()


@pytest.mark.ordinary_environment(reason="owner liveness is judged by host-visible process IDs (#2065)")
def test_abort_without_coordinator_refuses_a_foreign_journal(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    update_configuration(project, post_provision_hooks=["false"])
    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()

    # Rewrite the recorded owner to a process identity not in the
    # invoking process ancestry: the caller must not be able to pass.
    # A sleeper this test spawns is live by construction and, as the
    # caller's child, can never be its ancestor. A hard-coded low PID
    # is live only by luck on the host that chose it, so a host without
    # that process failed setup here with "owner PID ... is not live".
    # The rewrite goes through _write_journal, which records the
    # matching append-only progress first: editing the file alone is
    # refused as tampered provenance before the owner check runs, so
    # the old form never exercised the ancestry proof at all.
    sleeper = subprocess.Popen(["sleep", "60"])
    try:
        owner = wrkslots._read_process_identity(sleeper.pid)

        raw = json.loads(journal.read_text(encoding="utf-8"))
        raw["owner"] = {
            "pid": owner.pid,
            "start_ticks": owner.start_ticks,
            "boot_id": owner.boot_id,
            "host_id": owner.host_id,
            "cgroup_path": owner.cgroup_path,
        }
        wrkslots._write_journal(
            wrkslots._load_config(str(project), "testhost"),
            raw,
            journal_path=journal,
        )

        denied = wrkslots.main(
            [
                "--project-root",
                str(project),
                "recover",
                "--slot",
                "slot01",
                "--abort-create",
            ]
        )
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=10)

    assert denied != 0
    assert (
        f"create journal owner PID {sleeper.pid} is not in the "
        "invoking process ancestry" in capsys.readouterr().err
    )
    assert journal.is_file()
    assert checkout(project).exists()
