"""Differential: wrkslotsd remove against the Python remove mutation.

#562 rust-primary-wrkslots slice 36, the eleventh writer slice. The
Python oracle is `_cmd_remove` on a copy of the fixture registry;
the Rust writer runs on the original. Resulting ACTIVE/ARCHIVED
records and event kinds must match apart from wall-clock stamps
and each fixture's own Git history. Salvage corners needing a
push, a bundle, owner consent, or attestation stay Python and are
refused explicitly by the Rust writer. Temporary fixture
registries only: writers are never pointed at a live registry
before the edition cutover.
"""

from __future__ import annotations

import argparse
import contextlib
import difflib
import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path
from typing import cast

import re
import shutil
from collections.abc import Iterator
from contextlib import contextmanager

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]


# The Rust/Python remove differentials that reach the post-fence census are
# marked git_stand_in: a host git wrapper can leave a detached helper after every
# git call, with the checkout as its working directory, and in a PID namespace
# the census is fast enough to reach it while it lives. The session's git
# stand-in (#2065) ends every call's processes with the call; the product fix is
# for wrkslots to wait for its own commands' descendants (#2418).


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
        }
    )
    result = subprocess.run(
        [
            "git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
            "-c", "commit.gpgsign=false", "-C", str(cwd), *args,
        ],
        capture_output=True, text=True, check=True, env=env, timeout=120,
    )
    return result.stdout.strip()


def _repo(path: Path) -> str:
    path.mkdir(parents=True)
    _git(path, "init", "-q", "-b", "main")
    (path / "file.txt").write_text("one\n")
    _git(path, "add", "file.txt")
    _git(path, "commit", "-q", "-m", "one")
    return _git(path, "rev-parse", "HEAD")


def _dead_identity() -> dict[str, object]:
    proc = subprocess.Popen(["sleep", "3600"])
    try:
        identity = wrkslots_cli._read_process_identity(proc.pid)
        return {
            "pid": identity.pid,
            "start_ticks": identity.start_ticks,
            "boot_id": identity.boot_id,
            "host_id": identity.host_id,
            "cgroup_path": identity.cgroup_path,
        }
    finally:
        proc.kill()
        proc.wait()


def _fixture(base: Path) -> Path:
    root = base / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    upstream = base / "upstream-repo"
    head = _repo(upstream)
    _git(upstream, "remote", "add", "origin", str(upstream))
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    _git(
        upstream, "worktree", "add", "-q", "-b", "suite/work",
        str(root / "worktrees" / "slot-a" / "repo"), "HEAD",
    )
    dead = _dead_identity()
    record: dict[str, object] = {
        "slot": "slot-a",
        "agent": "agent-slot-a",
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": dead,
        "coordinator_lease": dead,
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": "worktrees/slot-a/repo",
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": head,
                "remote": "origin",
                "remote_url_sha256": hashlib.sha256(
                    str(upstream).encode()
                ).hexdigest(),
                "landed_ref": "refs/remotes/origin/main",
                "head": head,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [record]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _pair(tmp_path: Path) -> tuple[Path, Path]:
    return _fixture(tmp_path / "rust"), _fixture(tmp_path / "oracle")


@contextmanager
def _own_fs(tmp_path: Path) -> Iterator[Path]:
    """A fixture base on a different filesystem device than tmp_path.

    #651: census-sensitive tests must not share the /tmp device with
    unrelated host processes, whose unreadable descriptors would
    otherwise refuse the census as indeterminate. Production slots
    are separate filesystem images; /dev/shm is the test stand-in.
    Skips with a clear reason when no distinct device is available.
    """
    shm = Path("/dev/shm")
    if not shm.is_dir() or os.stat(shm).st_dev == os.stat(tmp_path).st_dev:
        pytest.skip(
            "no distinct-device fixture filesystem available: census tests "
            "need e.g. /dev/shm on a different device than the pytest tmp dir"
        )
    # Unique by exclusive creation: /dev/shm is host-wide, and inside the gate's PID namespace
    # every shard's pytest has the same small pid, so a pid-and-test-name base was shared by the
    # same test in two concurrent gates, and one run's cleanup deleted the other's fixture.
    base = Path(tempfile.mkdtemp(prefix=f"wrkslots-remove-{tmp_path.name}-", dir=shm))
    try:
        yield base
    finally:
        shutil.rmtree(base, ignore_errors=True)


def _rust_remove(
    root: Path,
    *,
    fixture: bool = True,
    archive_ignored: bool = False,
    discard_ignored: bool = False,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if fixture:
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    else:
        env.pop("WRKSLOTSD_FIXTURE_WRITER", None)
    argv = [
        str(rust_wrkslotsd()), "remove", "slot-a",
        "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
        "--root", str(root),
    ]
    if archive_ignored:
        argv.append("--archive-ignored")
    if discard_ignored:
        argv.append("--discard-ignored")
    return subprocess.run(
        argv,
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env
    )


#: The item budget an in-process test remove runs under (#1195
#: reclaim-test-budget-sibling): far above a loaded gate host's /proc census
#: (about 48 s each), so a test of what remove does is not refused for host
#: speed. It keeps the default single-item path, unlike --no-lock-budget.
#: Tests of the budget itself pass ``budget_seconds=None`` and set their own.
_TEST_REMOVE_ITEM_SECONDS = 3600.0


def _python_remove(
    root: Path,
    *,
    no_lock_budget: bool = False,
    budget_seconds: float | None = _TEST_REMOVE_ITEM_SECONDS,
    archive_ignored: bool = False,
    discard_ignored: bool = False,
) -> int:
    args = argparse.Namespace(
        project_root=str(root), machine=None, slot="slot-a",
        coordinator_authorized=False, validate_complete=False,
        coordinator_pid=os.getpid(), expected_generation=1,
        salvage_archive_root=None, validation_proof_manifest=None,
        completed_record=None, attest_agent_stopped=None,
        attest_agent_never_started=None, attest_note=None,
        archive_drifted_checkouts=False, adopt_legacy_change=False, wait_lock=0.0,
        no_lock_budget=no_lock_budget,
        archive_ignored=archive_ignored, discard_ignored=discard_ignored,
    )
    if budget_seconds is None:
        return wrkslots_cli._cmd_remove(args)
    production = wrkslots_cli._AGENT_REMOVE_BATCH_ITEM_SECONDS
    wrkslots_cli._AGENT_REMOVE_BATCH_ITEM_SECONDS = budget_seconds
    try:
        return wrkslots_cli._cmd_remove(args)
    finally:
        wrkslots_cli._AGENT_REMOVE_BATCH_ITEM_SECONDS = production


def _scrub_doc(doc: dict[str, object]) -> dict[str, object]:
    for record in cast(list[dict[str, object]], doc.get("slots", doc.get("records", []))):
        handoff = record.get("handoff")
        if isinstance(handoff, dict):
            handoff.pop("recorded_at")
        for checkout in cast(list[dict[str, object]], record.get("checkouts", [])):
            checkout["head"] = "HEAD"
            checkout["start_point"] = "HEAD"
            checkout["remote_url_sha256"] = "URLSHA"
        record.pop("finished_at", None)
        record.pop("archive_id", None)
        if isinstance(record.get("validation"), list):
            record["validation"] = [
                re.sub(r"[0-9a-f]{40}", "HEAD", str(entry))
                for entry in cast(list[object], record["validation"])
            ]
        handoff_value = record.get("handoff")
        if isinstance(handoff_value, dict) and isinstance(
            handoff_value.get("validation"), list
        ):
            handoff_value["validation"] = [
                re.sub(r"[0-9a-f]{40}", "HEAD", str(entry))
                for entry in cast(list[object], handoff_value["validation"])
            ]
        for item in cast(list[dict[str, object]], record.get("salvage", [])):
            item["source_head"] = "HEAD"
            item["salvage_commit"] = "HEAD"
            # Python-edition mirror evidence (#1692); the Rust edition
            # proves directly and records none.
            item.pop("proof_mirror", None)
            archive = item.get("ignored_archive")
            if isinstance(archive, dict):
                archive["archive_root"] = "ARCHIVE_ROOT"
            summary = item.get("ignored_summary")
            if isinstance(summary, dict):
                manifest = cast(dict[str, object], summary).get("manifest")
                if isinstance(manifest, dict):
                    cast(dict[str, object], manifest)["archive_root"] = "ARCHIVE_ROOT"
    return doc


def _doc(root: Path, name: str) -> dict[str, object]:
    doc: dict[str, object] = json.loads((root / "worktrees" / name).read_text())
    return _scrub_doc(doc)


def _kinds_and_actions(root: Path) -> list[tuple[str, str]]:
    directory = root / "worktrees" / "EVENTS.node-a"
    found: list[tuple[str, str]] = []
    if not directory.is_dir():
        return found
    for path in sorted(directory.iterdir()):
        event: dict[str, object] = json.loads(path.read_text())
        assert event["sha256"] == wrkslots_cli._event_digest(
            {k: v for k, v in event.items() if k != "sha256"}
        )
        payload = cast(dict[str, object], event["payload"])
        found.append((str(event["kind"]), str(payload.get("action", ""))))
    return found


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_remove_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        _remove_matches_python(base)


def _remove_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    assert _python_remove(oracle_root) == 0
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["outcome"] == "removed and archived"
    assert _doc(rust_root, "ACTIVE.node-a.json") == _doc(oracle_root, "ACTIVE.node-a.json")
    assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
        oracle_root, "ARCHIVED.node-a.json"
    )
    assert _kinds_and_actions(rust_root) == _kinds_and_actions(oracle_root)
    for root in (rust_root, oracle_root):
        assert not (root / "worktrees" / "slot-a").exists()
        assert not (root / "worktrees" / "ACTIVE.node-a.journal").exists()


def _identity_obj(pid: int) -> dict[str, object]:
    identity = wrkslots_cli._read_process_identity(pid)
    return {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }


_HANDOFF_CHILD = """
import argparse, json, os, sys, time
sys.path.insert(0, sys.argv[1])
from pathlib import Path
from wrkslots import cli
root, source, done, mode = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
assert cli._cmd_write_handoff(argparse.Namespace(
    project_root=root, machine=None, slot="slot-a", agent="agent-slot-a",
    owner_pid=os.getpid(), expected_generation=1, from_file=source,
    wait_lock=0.0)) == 0
if mode == "read":
    assert cli._cmd_read_handoff(argparse.Namespace(
        project_root=root, machine=None, slot="slot-a",
        coordinator_pid=os.getpid(), coordinator_authorized=True,
        adopt_legacy_change=False, expected_generation=None,
        wait_lock=0.0)) == 0
Path(done).write_text("done")
time.sleep(3600)
"""


def _write_and_read_handoff(root: Path, source_dir: Path, *, read: bool) -> None:
    """Give slot-a a handoff sidecar via its owner process, then kill it.

    The owner must be the invoking process for write-handoff, so a
    child Python process owns the slot, writes (and optionally reads)
    the handoff as itself, signals completion, and is then killed so
    removal sees a proven-dead owner.
    """
    source_dir.mkdir(parents=True, exist_ok=True)
    source = source_dir / "notes.md"
    source.write_text("# Handoff\n\nAll done.\n")
    done = source_dir / "done"
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    proc = subprocess.Popen(
        [
            sys.executable, "-c", _HANDOFF_CHILD, str(AU_ROOT / "py"),
            str(root), str(source), str(done), "read" if read else "write",
        ],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    try:
        active_path = root / "worktrees" / "ACTIVE.node-a.json"
        doc = json.loads(active_path.read_text())
        doc["slots"][0]["owner"] = _identity_obj(proc.pid)
        doc["slots"][0]["coordinator_lease"] = _identity_obj(proc.pid)
        active_path.write_text(json.dumps(doc))
        for _ in range(300):
            if done.exists():
                break
            if proc.poll() is not None:
                _out, err = proc.communicate()
                raise AssertionError(f"handoff child failed: {err}")
            time.sleep(0.1)
        assert done.exists(), "handoff child did not finish"
    finally:
        proc.kill()
        proc.wait()


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_remove_read_sidecar_retires_it(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        _remove_read_sidecar_retires_it(base)


def _remove_read_sidecar_retires_it(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    _write_and_read_handoff(oracle_root, tmp_path / "oracle-src", read=True)
    _write_and_read_handoff(rust_root, tmp_path / "rust-src", read=True)
    assert _python_remove(oracle_root) == 0
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    assert _doc(rust_root, "ACTIVE.node-a.json") == _doc(oracle_root, "ACTIVE.node-a.json")
    assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
        oracle_root, "ARCHIVED.node-a.json"
    )
    assert _kinds_and_actions(rust_root) == _kinds_and_actions(oracle_root)
    retired_pattern = re.compile(
        r"HANDOFF-RETIRED\.[0-9a-f]{16}\.[0-9a-f]+\.[0-9a-f]+\."
        r"[0-9a-f]{64}\.[0-9a-f]{64}\.json"
    )
    for root in (rust_root, oracle_root):
        control = root / "worktrees"
        assert not (control / "HANDOFF.6.node-a.6.slot-a.1.json").exists()
        retired = [
            path for path in control.iterdir() if retired_pattern.fullmatch(path.name)
        ]
        assert len(retired) == 1
        assert not (root / "worktrees" / "slot-a").exists()


def test_remove_unread_sidecar_refuses_like_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    _write_and_read_handoff(oracle_root, tmp_path / "oracle-src", read=False)
    _write_and_read_handoff(rust_root, tmp_path / "rust-src", read=False)
    with pytest.raises(Exception) as caught:
        _python_remove(oracle_root)
    assert "contains an unread HANDOFF.md or handoff sidecar" in str(caught.value)
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "contains an unread HANDOFF.md or handoff sidecar" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_sidecar_without_intent_refuses_like_python(
    tmp_path: Path,
) -> None:
    # A real read sidecar whose contents were replaced afterwards: it
    # no longer byte-matches its owner-authenticated write intent, so
    # the publication gate refuses before any read-provenance credit.
    rust_root, oracle_root = _pair(tmp_path)
    _write_and_read_handoff(oracle_root, tmp_path / "oracle-src", read=True)
    _write_and_read_handoff(rust_root, tmp_path / "rust-src", read=True)
    for root in (rust_root, oracle_root):
        sidecar_path = root / "worktrees" / "HANDOFF.6.node-a.6.slot-a.1.json"
        sidecar = json.loads(sidecar_path.read_text())
        # recorded_at is part of the intent-bound artifact object but
        # is not otherwise constrained by the sidecar loader, so this
        # replacement reaches the publication gate itself.
        sidecar["recorded_at"] = "2026-10-26T09:09:09Z"
        sidecar_path.write_text(json.dumps(sidecar))
    with pytest.raises(Exception) as caught:
        _python_remove(oracle_root)
    assert "no matching owner-authenticated publication intent" in str(caught.value)
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "no matching owner-authenticated publication intent" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_remove_with_image_records_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        _remove_with_image_records(base)


def _remove_with_image_records(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    for root in (rust_root, oracle_root):
        control = root / "worktrees"
        active_path = control / "ACTIVE.node-a.json"
        doc = json.loads(active_path.read_text())
        record = json.loads(json.dumps(doc["slots"][0]))
        record["slot"] = "slot-img"
        record["agent"] = "agent-slot-img"
        record["checkouts"][0]["path"] = "worktrees/slot-img/repo"
        doc["slots"].append(record)
        active_path.write_text(json.dumps(doc))
        (control / "slot-img").mkdir()
        image_dir = control / "slot-images" / "agent" / "slot-img"
        image_dir.mkdir(parents=True)
        (image_dir / "slot.img").write_bytes(b"")
        (image_dir / "IMAGE.json").write_text(
            json.dumps(
                {
                    "schema": "wrkslots-slot-image/v1",
                    "slot": "slot-img",
                    "slot_type": "agent",
                    "phase": "ready",
                    "backend": "kernel",
                    "location": str(control / "slot-img"),
                    "created_at": "2026-10-26T00:00:00Z",
                    "ceiling_bytes": 1024,
                    "state_ceiling_bytes": 1024,
                }
            )
        )
    assert _python_remove(oracle_root) == 0
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    remaining = _doc(rust_root, "ACTIVE.node-a.json")
    remaining_slots = cast(list[dict[str, object]], remaining["slots"])
    assert [record["slot"] for record in remaining_slots] == ["slot-img"]


def _add_cache_globs(root: Path) -> Path:
    config = root / ".wrkslots.yml"
    config.write_text(config.read_text() + "cache_globs:\n  - cache-dir\n")
    cache = root / "worktrees" / "slot-a" / "repo" / "cache-dir"
    cache.mkdir(parents=True)
    (cache / "junk.txt").write_text("regenerable\n")
    return cache


@pytest.mark.git_stand_in
def test_remove_with_cache_globs_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        _remove_with_cache_globs(base)


def _remove_with_cache_globs(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    _add_cache_globs(rust_root)
    _add_cache_globs(oracle_root)
    assert _python_remove(oracle_root) == 0
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    assert _doc(rust_root, "ACTIVE.node-a.json") == _doc(oracle_root, "ACTIVE.node-a.json")
    assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
        oracle_root, "ARCHIVED.node-a.json"
    )
    assert not (rust_root / "worktrees" / "slot-a").exists()


@pytest.mark.git_stand_in
def test_remove_readonly_tree_matches_python(tmp_path: Path) -> None:
    # #1598: a mode-0555 checkout root and configured cache.  Forward
    # removal only; Rust finish recovery stays with Python.
    with _own_fs(tmp_path) as base:
        _remove_readonly_tree(base)


def _remove_readonly_tree(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    roots = (rust_root, oracle_root)
    for root in roots:
        cache = _add_cache_globs(root)
        cache.chmod(0o555)
        (root / "worktrees" / "slot-a" / "repo").chmod(0o555)
    try:
        assert _python_remove(oracle_root) == 0
        result = _rust_remove(rust_root)
        assert result.returncode == 0, result.stderr
        assert json.loads(result.stdout)["outcome"] == "removed and archived"
        assert _doc(rust_root, "ACTIVE.node-a.json") == _doc(
            oracle_root, "ACTIVE.node-a.json"
        )
        assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
            oracle_root, "ARCHIVED.node-a.json"
        )
        assert _kinds_and_actions(rust_root) == _kinds_and_actions(oracle_root)
        for root in roots:
            assert not (root / "worktrees" / "slot-a").exists()
            assert not (root / "worktrees" / "ACTIVE.node-a.journal").exists()
            assert not list((root / "worktrees").glob(".slot-a.fenced.*"))
            assert _git(
                root.parent / "upstream-repo",
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/heads/suite/work",
            )
    finally:
        # A failure can leave the fenced name, not slot-a.
        for root in roots:
            for current, dirs, _files in os.walk(root / "worktrees"):
                dirs[:] = [
                    name
                    for name in dirs
                    if not (Path(current) / name).is_symlink()
                ]
                with contextlib.suppress(OSError):
                    Path(current).chmod(0o755)


def test_remove_cache_nested_repo_refuses(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    cache = _add_cache_globs(rust_root)
    _repo(cache / "inner")
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "nested Git repository" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def _add_undeclared_nested(root: Path, case: str) -> Path:
    """One #2309 shape inside slot-a's declared checkout (repo)."""

    checkout = root / "worktrees" / "slot-a" / "repo"
    if case == "C":
        inner = checkout / "deep" / "inner"
        _repo(inner)
        target = checkout / "deep" / "inner-wt"
        _git(inner, "worktree", "add", "-q", "--detach", str(target), "HEAD")
        return target
    outside = root.parent / f"outside-{case.lower()}"
    _repo(outside)
    if case == "B":
        target = checkout / "deep" / "nested" / "wt-b"
        target.parent.mkdir(parents=True, exist_ok=True)
    else:
        target = checkout / "wt-d"
    _git(outside, "worktree", "add", "-q", "--detach", str(target), "HEAD")
    return target


@pytest.mark.parametrize("case", ["B", "C", "D"])
def test_remove_undeclared_nested_linked_worktree_refuses_in_both_editions(
    case: str, tmp_path: Path
) -> None:
    """#2309: neither edition deletes an undeclared nested linked worktree."""

    rust_root = _fixture(tmp_path / "rust")
    rust_target = _add_undeclared_nested(rust_root, case)
    result = _rust_remove(rust_root)
    assert result.returncode == 1, result.stderr
    assert rust_target.name in result.stderr
    assert "adopt-checkout" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()
    assert rust_target.exists()

    oracle_root = _fixture(tmp_path / "oracle")
    oracle_target = _add_undeclared_nested(oracle_root, case)
    with pytest.raises(Exception) as caught:
        _python_remove(oracle_root)
    message = str(caught.value) + str(getattr(caught.value, "remedy", ""))
    assert oracle_target.name in message
    assert "adopt-checkout" in message
    assert (oracle_root / "worktrees" / "slot-a").exists()
    assert oracle_target.exists()


def test_remove_dirty_checkout_refuses_salvage_scope(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "worktrees" / "slot-a" / "repo" / "notes.txt").write_text("wip\n")
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "salvage stays with the Python edition" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_unpublished_commit_refuses_salvage_scope(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    checkout = rust_root / "worktrees" / "slot-a" / "repo"
    # Point the checkout at a separate bare remote so a local commit
    # is genuinely unpublished (the fixture's self-remote shares the
    # branch ref with the checkout).
    bare = tmp_path / "bare.git"
    _git(tmp_path, "init", "-q", "--bare", str(bare))
    _git(checkout, "remote", "add", "pub", str(bare))
    _git(checkout, "push", "-q", "pub", "HEAD:main", "HEAD:suite/work")
    _git(checkout, "fetch", "-q", "pub", "+refs/heads/*:refs/remotes/pub/*")
    active_path = rust_root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active_path.read_text())
    record_checkout = document["slots"][0]["checkouts"][0]
    record_checkout["remote"] = "pub"
    record_checkout["landed_ref"] = "refs/remotes/pub/main"
    record_checkout["remote_url_sha256"] = hashlib.sha256(
        str(bare).encode()
    ).hexdigest()
    record_checkout["containing_remote_refs"] = ["refs/remotes/pub/main"]
    active_path.write_text(json.dumps(document))
    (checkout / "file.txt").write_text("two\n")
    _git(checkout, "add", "file.txt")
    _git(checkout, "commit", "-q", "-m", "two")
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "salvage stays with the Python edition" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_live_owner_refuses_consent_scope(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    active_path = rust_root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active_path.read_text())
    identity = wrkslots_cli._read_process_identity(os.getpid())
    document["slots"][0]["owner"] = {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }
    active_path.write_text(json.dumps(document))
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "consent" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_refuses_without_fixture_attestation(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    result = _rust_remove(rust_root, fixture=False)
    assert result.returncode == 1
    assert "fixture-only" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()
    doc: dict[str, object] = json.loads(
        (rust_root / "worktrees" / "ACTIVE.node-a.json").read_text()
    )
    assert len(cast(list[object], doc["slots"])) == 1


def _rebuild(root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            str(rust_wrkslotsd()), "rebuild",
            "--events-dir", str(root / "worktrees" / "EVENTS.node-a"),
            "--index", str(root / "rebuild.sqlite3"),
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


@pytest.mark.git_stand_in
def test_remove_event_log_replays_through_rust_reader(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        _event_log_replays(base)


def _event_log_replays(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    replay = _rebuild(rust_root)
    assert replay.returncode == 0, replay.stderr


def test_remove_liveness_bound_alive_refuses(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "live.py").write_text(
        "import sys\n"
        "print('agent=agent-slot-a rc=1', file=sys.stderr)\n"
        "sys.exit(1)\n"
    )
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "reports owner alive" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_liveness_unbound_exit_one_refuses(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "live.py").write_text(
        "import sys\n"
        "print('Traceback (most recent call last):', file=sys.stderr)\n"
        "print('RuntimeError: boom', file=sys.stderr)\n"
        "sys.exit(1)\n"
    )
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "unverifiable" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_liveness_alive_despite_dead_owner_refuses(tmp_path: Path) -> None:
    # The recorded owner process is dead, but the liveness authority
    # still reports the agent alive: Python refuses, and so must Rust.
    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "live.py").write_text(
        "import sys\n"
        "print('agent=agent-slot-a rc=1', file=sys.stderr)\n"
        "sys.exit(1)\n"
    )
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert (rust_root / "worktrees" / "slot-a").exists()


PANE_VERDICT_SCRIPT = (
    "import sys\n"
    "print('unverifiable agent=agent-slot-a rc=2 reason=unattributed-panes: "
    "1 live herdr pane(s) run an agent-capable process, but no record "
    "claims them: w1:p9 (bash, codex)', file=sys.stderr)\n"
    "sys.exit(2)\n"
)


def test_remove_unrelated_pane_verdict_removes(tmp_path: Path) -> None:
    """#993: a pane verdict referencing nothing of the slot does not
    veto Rust removal either."""

    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "live.py").write_text(PANE_VERDICT_SCRIPT)
    result = _rust_remove(rust_root)
    assert result.returncode == 0, result.stderr
    assert not (rust_root / "worktrees" / "slot-a").exists()


def test_remove_pane_process_in_slot_refuses(tmp_path: Path) -> None:
    """#993: a live process working inside the slot vetoes Rust
    removal, naming the pid."""

    rust_root = _fixture(tmp_path / "rust")
    (rust_root / "live.py").write_text(PANE_VERDICT_SCRIPT)
    user = subprocess.Popen(
        ["sleep", "3600"], cwd=rust_root / "worktrees" / "slot-a" / "repo", text=True
    )
    try:
        result = _rust_remove(rust_root)
    finally:
        user.kill()
        user.wait()
    assert result.returncode == 1, result.stderr
    assert str(user.pid) in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def test_remove_invalid_sidecar_refuses(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    sidecar = rust_root / "worktrees" / "HANDOFF.6.node-a.6.slot-a.1.json"
    sidecar.write_text("{}\n")
    result = _rust_remove(rust_root)
    assert result.returncode == 1
    assert "sidecar" in result.stderr
    assert (rust_root / "worktrees" / "slot-a").exists()


def _add_ignored_file(root: Path, relative: str = "ignored.log", content: bytes = b"scratch\n") -> None:
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("ignored.log\ntarget/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    target = checkout / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(content)


def test_remove_ignored_file_refuses_in_both_editions(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_ignored_file(root)
        with pytest.raises(wrkslots_cli.Refusal) as caught:
            _python_remove(oracle_root)
        assert "checkout repo holds 1 gitignored file(s)" in str(caught.value)
        assert "ignored.log (8 bytes)" in str(caught.value)
        result = _rust_remove(rust_root)
        assert result.returncode == 1, result.stderr
        assert "checkout repo holds 1 gitignored file(s)" in result.stderr
        assert "ignored.log (8 bytes)" in result.stderr
        for root in (rust_root, oracle_root):
            assert (root / "worktrees" / "slot-a" / "repo" / "ignored.log").exists()


@pytest.mark.git_stand_in
def test_remove_ignored_file_discards_in_both_editions(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_ignored_file(root)
        assert _python_remove(oracle_root, discard_ignored=True) == 0
        result = _rust_remove(rust_root, discard_ignored=True)
        assert result.returncode == 0, result.stderr
        assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
            oracle_root, "ARCHIVED.node-a.json"
        )
        for root in (rust_root, oracle_root):
            assert not (root / "worktrees" / "slot-a").exists()
            assert not list(root.rglob("ignored-*.tar"))


def _add_long_ignored_entries(root: Path) -> tuple[str, str]:
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("long-link\ndeep/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore long entries")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    target = "/" + "/".join(f"target{i:02d}" for i in range(18))
    assert len(target) > 100
    (checkout / "long-link").symlink_to(target)
    deep = "deep/" + "/".join(f"segment{i:02d}" for i in range(27)) + "/leaf.txt"
    assert len(f"repo/{deep}") > 255
    deep_path = checkout / deep
    deep_path.parent.mkdir(parents=True, exist_ok=True)
    deep_path.write_bytes(b"deep scratch\n")
    return target, deep


@pytest.mark.git_stand_in
def test_remove_ignored_long_symlink_archives_in_both_editions(
    tmp_path: Path,
) -> None:
    """#1873: a >100-byte symlink target and a >255-byte member name
    archive (PAX) instead of dying on USTAR limits."""

    import tarfile

    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        expected: dict[Path, tuple[str, str]] = {}
        for root in (rust_root, oracle_root):
            expected[root] = _add_long_ignored_entries(root)
        assert _python_remove(oracle_root, archive_ignored=True) == 0
        result = _rust_remove(rust_root, archive_ignored=True)
        assert result.returncode == 0, result.stderr
        assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
            oracle_root, "ARCHIVED.node-a.json"
        )
        archives = []
        for root in (rust_root, oracle_root):
            found = list(root.rglob("ignored-*.tar"))
            assert len(found) == 1
            archives.append(found[0].read_bytes())
            target, deep = expected[root]
            with tarfile.open(found[0], "r:") as bundle:
                members = {member.name: member for member in bundle.getmembers()}
            link = members["repo/long-link"]
            assert link.issym() and link.linkname == target
            leaf = members[f"repo/{deep}"]
            assert leaf.isfile()
            with tarfile.open(found[0], "r:") as bundle:
                assert bundle.extractfile(leaf).read() == b"deep scratch\n"  # type: ignore[union-attr]
        assert archives[0] == archives[1]


@pytest.mark.git_stand_in
def test_remove_ignored_file_archives_in_both_editions(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_ignored_file(root)
        assert _python_remove(oracle_root, archive_ignored=True) == 0
        result = _rust_remove(rust_root, archive_ignored=True)
        assert result.returncode == 0, result.stderr
        assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
            oracle_root, "ARCHIVED.node-a.json"
        )
        archives = []
        for root in (rust_root, oracle_root):
            found = list(root.rglob("ignored-*.tar"))
            assert len(found) == 1
            archives.append(found[0].read_bytes())
        assert archives[0] == archives[1]


def _add_dangling_copy(root: Path) -> None:
    """A submodule-worktree copy whose gitdir is gone, under ignored/ (#1774)."""

    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("ignored/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore copies")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    dangling = checkout / "ignored" / "reverie-third-party-a32b6494" / "dynamorio"
    dangling.mkdir(parents=True)
    (dangling / ".git").write_text(
        "gitdir: ../../../../../../.git/worktrees/slot-a/modules/"
        "reverie/modules/third-party/dynamorio\n"
    )
    (dangling / "file.txt").write_text("copied work\n")


@pytest.mark.git_stand_in
def test_remove_dangling_gitfile_discards_in_both_editions(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_dangling_copy(root)
        assert _python_remove(oracle_root, discard_ignored=True) == 0
        result = _rust_remove(rust_root, discard_ignored=True)
        assert result.returncode == 0, result.stderr
        assert _doc(rust_root, "ARCHIVED.node-a.json") == _doc(
            oracle_root, "ARCHIVED.node-a.json"
        )
        for root in (rust_root, oracle_root):
            assert not (root / "worktrees" / "slot-a").exists()
            archived = _doc(root, "ARCHIVED.node-a.json")
            records = cast(list[dict[str, object]], archived["records"])
            salvage = cast(list[dict[str, object]], records[0]["salvage"])
            paths = [
                entry["path"]
                for entry in cast(list[dict[str, object]], salvage[0]["ignored_files"])
            ]
            assert "ignored/reverie-third-party-a32b6494/dynamorio/.git" in paths
            assert "ignored/reverie-third-party-a32b6494/dynamorio/file.txt" in paths


@pytest.mark.git_stand_in
def test_remove_ignored_cache_target_still_removes_in_both_editions(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_ignored_file(root, "target/build.bin", b"cache\n")
        assert _python_remove(oracle_root) == 0
        result = _rust_remove(rust_root)
        assert result.returncode == 0, result.stderr
        rust_doc = _doc(rust_root, "ARCHIVED.node-a.json")
        oracle_doc = _doc(oracle_root, "ARCHIVED.node-a.json")
        # The proof mirror is Python-edition evidence (#1692); the Rust
        # edition proves directly, so its receipts carry no such record.
        for doc in (rust_doc, oracle_doc):
            for record in cast(list[dict[str, object]], doc["records"]):
                for receipt in cast(
                    list[dict[str, object]], record.get("salvage", [])
                ):
                    receipt.pop("proof_mirror", None)
        assert rust_doc == oracle_doc
        for root in (rust_root, oracle_root):
            archived = _doc(root, "ARCHIVED.node-a.json")
            records = cast(list[dict[str, object]], archived["records"])
            salvage = cast(list[dict[str, object]], records[0]["salvage"])
            assert "ignored_files" not in salvage[0]


def _add_foreign_worktree(root: Path) -> Path:
    """A clean linked worktree of a second repository inside slot-a (#1400)."""

    foreign = root.parent / "foreign-repo"
    _repo(foreign)
    _git(foreign, "remote", "add", "origin", str(foreign))
    _git(foreign, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    nested = root / "worktrees" / "slot-a" / "foreign"
    _git(
        foreign, "worktree", "add", "-q", "-b", "foreign/work", str(nested), "HEAD"
    )
    _git(nested, "push", "-q", "origin", "HEAD:foreign/work")
    return nested


def _bind_live_owner(root: Path) -> None:
    active_path = root / "worktrees" / "ACTIVE.node-a.json"
    doc: dict[str, object] = json.loads(active_path.read_text())
    slots = cast(list[dict[str, object]], doc["slots"])
    slots[0]["owner"] = _identity_obj(os.getpid())
    slots[0]["coordinator_lease"] = _identity_obj(os.getpid())
    active_path.write_text(json.dumps(doc))


def _write_handoff(root: Path, source: Path) -> int:
    return wrkslots_cli._cmd_write_handoff(
        argparse.Namespace(
            project_root=str(root), machine=None, slot="slot-a",
            agent="agent-slot-a", owner_pid=os.getpid(), expected_generation=1,
            from_file=str(source), wait_lock=0.0,
        )
    )


def _adopt_checkout(root: Path, name: str, path: Path) -> int:
    return wrkslots_cli._cmd_adopt_checkout(
        argparse.Namespace(
            project_root=str(root), machine=None, slot="slot-a",
            repo=f"{name}={path}", coordinator_pid=os.getpid(),
            expected_generation=1, wait_lock=0.0,
        )
    )


def test_write_handoff_warns_and_records_foreign_checkout(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _fixture(tmp_path / "case")
    nested = _add_foreign_worktree(root)
    _bind_live_owner(root)
    source = tmp_path / "handoff.md"
    source.write_text("ready\n")
    assert _write_handoff(root, source) == 0
    captured = capsys.readouterr()
    assert "WARNING" in captured.err
    assert "worktrees/slot-a/foreign" in captured.err
    assert "foreign-repo" in captured.err
    sidecars = list((root / "worktrees").glob("HANDOFF.*.slot-a.1.json"))
    assert len(sidecars) == 1
    sidecar: dict[str, object] = json.loads(sidecars[0].read_text())
    foreign = cast(list[dict[str, object]], sidecar["foreign_checkouts"])
    assert foreign[0]["path"] == "worktrees/slot-a/foreign"
    assert "foreign-repo" in str(foreign[0]["repository"])


def test_remove_refuses_foreign_checkout_naming_adopt(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    _add_foreign_worktree(root)
    with pytest.raises(Exception) as caught:
        _python_remove(root)
    message = str(caught.value) + str(getattr(caught.value, "remedy", ""))
    assert "adopt-checkout" in message
    assert "git worktree move" in message
    assert (root / "worktrees" / "slot-a" / "foreign").exists()


def test_adopt_checkout_refuses_dirty_foreign_worktree(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    nested = _add_foreign_worktree(root)
    (nested / "dirty.txt").write_text("uncommitted\n")
    with pytest.raises(Exception, match="clean|dirty|uncommitted"):
        _adopt_checkout(root, "foreign", nested)


def test_adopt_checkout_refuses_non_linked_path(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    plain = root / "worktrees" / "slot-a" / "plain"
    plain.mkdir()
    with pytest.raises(Exception, match="linked worktree"):
        _adopt_checkout(root, "plain", plain)


def test_adopt_checkout_refuses_unknown_repository(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    nested = _add_foreign_worktree(root)
    _git(nested, "remote", "remove", "origin")
    with pytest.raises(Exception, match="unknown repository|remote"):
        _adopt_checkout(root, "foreign", nested)


def _rust_write_handoff(root: Path, source: Path) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd()), "write-handoff", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--from-file", str(source), "--root", str(root)],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _sidecar_foreign(root: Path) -> list[dict[str, object]]:
    sidecars = list((root / "worktrees").glob("HANDOFF.*.slot-a.1.json"))
    assert len(sidecars) == 1
    doc: dict[str, object] = json.loads(sidecars[0].read_text())
    foreign = cast(list[dict[str, object]], doc["foreign_checkouts"])
    return [
        {
            "repository": Path(str(item["repository"])).name,
            "path": item["path"],
        }
        for item in foreign
    ]


def test_write_handoff_foreign_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            _add_foreign_worktree(root)
            _bind_live_owner(root)
        source = base / "handoff.md"
        source.write_text("ready\n")
        assert _write_handoff(oracle_root, source) == 0
        result = _rust_write_handoff(rust_root, source)
        assert result.returncode == 0, result.stderr
        assert "WARNING" in result.stderr
        assert "worktrees/slot-a/foreign" in result.stderr
        assert _sidecar_foreign(rust_root) == _sidecar_foreign(oracle_root)
        assert _sidecar_foreign(rust_root) == [
            {"repository": "foreign-repo", "path": "worktrees/slot-a/foreign"}
        ]


def test_remove_foreign_refuses_in_rust_too(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        rust_root = _fixture(base / "rust")
        _add_foreign_worktree(rust_root)
        result = _rust_remove(rust_root)
        assert result.returncode == 1, result.stderr
        assert "adopt-checkout" in result.stderr
        assert "git worktree move" in result.stderr
        assert (rust_root / "worktrees" / "slot-a" / "foreign").exists()


def test_adopt_checkout_stays_python_in_rust(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    nested = _add_foreign_worktree(root)
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    result = subprocess.run(
        [str(rust_wrkslotsd()), "adopt-checkout", "slot-a",
         "--repo", f"foreign={nested}", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1", "--root", str(root)],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )
    assert result.returncode == 1
    assert "stays with the Python edition" in result.stderr


def test_adopt_checkout_then_remove_salvages_it(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    nested = _add_foreign_worktree(root)
    assert _adopt_checkout(root, "foreign", nested) == 0
    active: dict[str, object] = json.loads(
        (root / "worktrees" / "ACTIVE.node-a.json").read_text()
    )
    records = cast(list[dict[str, object]], active["slots"])
    checkouts = cast(list[dict[str, object]], records[0]["checkouts"])
    assert [item["name"] for item in checkouts] == ["repo", "foreign"]

    # #1302 applies to the adopted checkout like any declared one.
    (nested / ".gitignore").write_text("ignored/\n")
    _git(nested, "add", ".gitignore")
    _git(nested, "commit", "-q", "-m", "ignore evidence")
    _git(nested, "push", "-q", "origin", "HEAD:foreign/work")
    evidence = nested / "ignored" / "note.bin"
    evidence.parent.mkdir(parents=True)
    evidence.write_bytes(b"foreign-evidence\n")
    with pytest.raises(Exception, match="ignored/note.bin"):
        _python_remove(root)
    assert _python_remove(root, discard_ignored=True) == 0
    assert not (root / "worktrees" / "slot-a").exists()
    salvage = _archived_salvage(root)
    by_name = {str(item["checkout"]): item for item in salvage}
    assert set(by_name) == {"repo", "foreign"}
    assert by_name["foreign"]["ignored_files"] == [
        {
            "path": "ignored/note.bin",
            "bytes": len(b"foreign-evidence\n"),
            "sha256": hashlib.sha256(b"foreign-evidence\n").hexdigest(),
            "disposition": "discarded",
        }
    ]


def _evidence_fixture(tmp_path: Path) -> Path:
    """A fixture slot with ``ignored/evidence/note.bin`` gitignored (#1302)."""

    root = _fixture(tmp_path)
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("ignored/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore evidence")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    evidence = checkout / "ignored" / "evidence" / "note.bin"
    evidence.parent.mkdir(parents=True)
    evidence.write_bytes(b"evidence-bytes\n")
    return root


def _archived_salvage(root: Path) -> list[dict[str, object]]:
    archived: dict[str, object] = json.loads(
        (root / "worktrees" / "ARCHIVED.node-a.json").read_text()
    )
    records = cast(list[dict[str, object]], archived["records"])
    assert len(records) == 1
    return cast(list[dict[str, object]], records[0]["salvage"])


def test_remove_refuses_ignored_evidence_by_default(tmp_path: Path) -> None:
    root = _evidence_fixture(tmp_path / "case")
    evidence = root / "worktrees" / "slot-a" / "repo" / "ignored" / "evidence" / "note.bin"
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_remove(root)
    message = str(caught.value)
    assert "ignored/evidence/note.bin" in message
    assert "--archive-ignored" in message
    assert "--discard-ignored" in message
    assert evidence.exists()
    assert (root / "worktrees" / "slot-a").exists()


def test_remove_archives_ignored_evidence_when_asked(tmp_path: Path) -> None:
    root = _evidence_fixture(tmp_path / "case")
    expected_sha256 = hashlib.sha256(b"evidence-bytes\n").hexdigest()
    assert _python_remove(root, archive_ignored=True) == 0
    assert not (root / "worktrees" / "slot-a").exists()

    salvage = _archived_salvage(root)
    assert len(salvage) == 1
    assert salvage[0]["ignored_files"] == [
        {
            "path": "ignored/evidence/note.bin",
            "bytes": len(b"evidence-bytes\n"),
            "sha256": expected_sha256,
            "disposition": "archived",
        }
    ]
    archive = salvage[0]["ignored_archive"]
    assert isinstance(archive, dict)
    tar_path = root / "worktrees" / str(archive["path"])
    assert tar_path.is_file()
    observed = tar_path.read_bytes()
    assert hashlib.sha256(observed).hexdigest() == archive["sha256"]
    assert len(observed) == archive["bytes"]
    with tarfile.open(fileobj=io.BytesIO(observed), mode="r:") as bundle:
        members = bundle.getmembers()
        assert [member.name for member in members] == ["repo/ignored/evidence/note.bin"]
        extracted = bundle.extractfile(members[0])
        assert extracted is not None
        assert extracted.read() == b"evidence-bytes\n"


def test_remove_discards_ignored_evidence_when_asked(tmp_path: Path) -> None:
    root = _evidence_fixture(tmp_path / "case")
    expected_sha256 = hashlib.sha256(b"evidence-bytes\n").hexdigest()
    assert _python_remove(root, discard_ignored=True) == 0
    assert not (root / "worktrees" / "slot-a").exists()

    salvage = _archived_salvage(root)
    assert len(salvage) == 1
    assert salvage[0]["ignored_files"] == [
        {
            "path": "ignored/evidence/note.bin",
            "bytes": len(b"evidence-bytes\n"),
            "sha256": expected_sha256,
            "disposition": "discarded",
        }
    ]
    assert "ignored_archive" not in salvage[0]
    assert not list(root.rglob("ignored-*.tar"))


def test_remove_discards_many_ignored_files_with_bounded_evidence(
    tmp_path: Path,
) -> None:
    """#1772: 70 ignored files leave a summary, not a 70-entry event list.

    The receipt keeps at most 64 inline entries; the full per-file list
    lives in a manifest receipt beside the salvage archive, written
    before the event that references it, and the archived record's
    salvage evidence stays small enough to replay.
    """

    root = _fixture(tmp_path / "case")
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("ignored/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore many")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    bulk = checkout / "ignored" / "bulk"
    bulk.mkdir(parents=True)
    for index in range(70):
        (bulk / f"file-{index:03d}.bin").write_bytes(f"bulk-{index}\n".encode())
    assert _python_remove(root, discard_ignored=True) == 0
    assert not (root / "worktrees" / "slot-a").exists()

    salvage = _archived_salvage(root)
    assert len(salvage) == 1
    inline = salvage[0]["ignored_files"]
    assert isinstance(inline, list)
    assert len(inline) == 64
    summary = salvage[0]["ignored_summary"]
    assert isinstance(summary, dict)
    assert summary["count"] == 70
    assert summary["dispositions"] == {"discarded": 70}
    assert summary["total_bytes"] == sum(
        len(f"bulk-{index}\n".encode()) for index in range(70)
    )
    manifest = summary["manifest"]
    assert isinstance(manifest, dict)
    manifest_path = Path(str(manifest["archive_root"])) / str(manifest["path"])
    assert manifest_path.is_file()
    contents = manifest_path.read_bytes()
    assert len(contents) == manifest["bytes"]
    assert hashlib.sha256(contents).hexdigest() == manifest["sha256"]
    document = json.loads(contents)
    assert len(document["files"]) == 70
    assert document["files"][0]["path"] == "ignored/bulk/file-000.bin"
    # No event in the log carries the unbounded list any more.
    events_dir = root / "worktrees" / "EVENTS.node-a"
    for event_path in events_dir.glob("*.json"):
        assert len(json.loads(event_path.read_text())["payload"]) >= 0
        assert event_path.stat().st_size < 1024 * 1024, event_path


def test_remove_never_blocks_on_cache_only_ignored_content(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / ".gitignore").write_text("target/\nnode_modules/\n")
    _git(checkout, "add", ".gitignore")
    _git(checkout, "commit", "-q", "-m", "ignore caches")
    _git(checkout, "push", "-q", "origin", "HEAD:suite/work")
    (checkout / "target" / "debug").mkdir(parents=True)
    (checkout / "target" / "debug" / "build.bin").write_bytes(b"cache\n")
    (checkout / "node_modules" / "pkg").mkdir(parents=True)
    (checkout / "node_modules" / "pkg" / "index.js").write_text("cache\n")
    # node_modules is a cache only once the project configures it, the
    # same definition clean-caches uses; target is covered by default.
    config_path = root / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text() + "cache_globs:\n  - node_modules\n"
    )
    assert _python_remove(root) == 0
    assert not (root / "worktrees" / "slot-a").exists()
    salvage = _archived_salvage(root)
    assert "ignored_files" not in salvage[0]


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_remove_forced_churn_refuses_like_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1102: a process that appears in the slot after the LAST scan listed /proc vetoes removal.

    Both editions, no host load. A first removal of a twin fixture counts the
    scans (WRKSLOTS_TEST_CENSUS_CHURN calls); the second fires on the last one,
    after the path fence, where no later scan would meet the appearing process:
    only the scan's own second listing can.
    """

    from wrkslots.tests.test_audit_state_rust import (
        _churn_hook,
        _seam_calls,
        _stop_appeared,
    )

    def remove(edition: str, root: Path) -> str | None:
        if edition == "python":
            try:
                _python_remove(root)
            except wrkslots_cli.Refusal as exc:
                return str(exc)
            return None
        result = _rust_remove(root)
        return None if result.returncode == 0 else result.stderr

    with _own_fs(tmp_path) as base:
        for edition in ("python", "rust"):
            counting = _fixture(base / f"{edition}-count")
            hook, _appeared = _churn_hook(
                base, f"{edition}-count", counting / "worktrees" / "slot-a" / "repo",
                fire_at=10**6,
            )
            monkeypatch.setenv("WRKSLOTS_TEST_CENSUS_CHURN", hook)
            assert remove(edition, counting) is None, edition
            scans = _seam_calls(base / f"churn-{edition}-count" / "calls")
            assert scans >= 1, edition
            root = _fixture(base / edition)
            hook, appeared = _churn_hook(
                base, edition, root / "worktrees" / "slot-a" / "repo", fire_at=scans
            )
            monkeypatch.setenv("WRKSLOTS_TEST_CENSUS_CHURN", hook)
            try:
                detail = remove(edition, root)
            finally:
                pid = _stop_appeared(appeared)
            assert detail is not None, (edition, "removed a slot in use")
            assert f"live process {pid} uses slot" in detail, (edition, detail)


def test_remove_still_counts_its_own_child_in_the_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2464: only the audit's census skips the caller's own children; remove's does not.

    The census seam (WRKSLOTS_TEST_CENSUS_OWN_CHILD_CWD) starts a child of the
    remove's own process in the slot during every capture. The remove refuses
    for that live process and keeps the slot; the twin fixture without the
    seam is removed, so the seam is the only difference.
    """

    with _own_fs(tmp_path) as base:
        plain = _fixture(base / "plain")
        result = _rust_remove(plain)
        assert result.returncode == 0, result.stderr
        assert not (plain / "worktrees" / "slot-a").exists()
        seamed = _fixture(base / "seamed")
        slot = seamed / "worktrees" / "slot-a"
        monkeypatch.setenv("WRKSLOTS_TEST_CENSUS_OWN_CHILD_CWD", str(slot / "repo"))
        result = _rust_remove(seamed)
        assert result.returncode != 0, "removed a slot its own child was working in"
        assert re.search(r"live process \d+ uses slot", result.stderr), result.stderr
        assert (slot / "repo" / "file.txt").exists()


# #1174 rust-remove-census-root-maps: a process whose ONLY use of the slot is
# its root directory (a chroot, in an unprivileged user namespace), or a file
# mapped from it whose descriptor it closed and which it then deleted.  Each
# prints "ready" once it holds nothing else in the slot.
_CHROOT_ONLY_CHILD = """
import os, sys, time
slot, outside = sys.argv[1], sys.argv[2]
away = os.open(outside, os.O_RDONLY)
os.chroot(slot)
os.fchdir(away)
os.close(away)
print("ready", flush=True)
time.sleep(3600)
"""
_MAP_ONLY_CHILD = """
import ctypes, os, sys, time
held, outside = sys.argv[1], sys.argv[2]
libc = ctypes.CDLL(None, use_errno=True)
libc.mmap.restype = ctypes.c_void_p
libc.mmap.argtypes = (
    ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long,
)
# libc's mmap, not Python's, which keeps a duplicate descriptor.
fd = os.open(held, os.O_RDONLY)
address = libc.mmap(None, 4096, 1, 2, fd, 0)
assert address not in (None, ctypes.c_void_p(-1).value), ctypes.get_errno()
os.close(fd)
os.unlink(held)
os.chdir(outside)
print("ready", flush=True)
time.sleep(3600)
"""


def _slot_only_user(kind: str, root: Path, outside: Path) -> subprocess.Popen[str]:
    checkout = root / "worktrees" / "slot-a" / "repo"
    if kind == "root":
        argv = ["unshare", "-r", sys.executable, "-c", _CHROOT_ONLY_CHILD,
                str(checkout), str(outside)]
    else:
        held = checkout / "mapped-then-deleted"
        held.write_bytes(b"x" * 4096)
        argv = [sys.executable, "-c", _MAP_ONLY_CHILD, str(held), str(outside)]
    user = subprocess.Popen(
        argv, cwd=outside, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True
    )
    assert user.stdout is not None
    if user.stdout.readline().strip() != "ready":
        user.kill()
        user.wait()
        pytest.skip(f"cannot hold the slot only through its {kind} here")
    return user


@pytest.mark.parametrize("kind", ["root", "map"])
def test_remove_refuses_a_slot_used_only_by_root_or_mapping_like_python(
    tmp_path: Path, kind: str
) -> None:
    """#1174: a chroot root or a mapped (even deleted) file in the slot vetoes removal in both editions."""

    with _own_fs(tmp_path) as base:
        for edition in ("python", "rust"):
            root = _fixture(base / edition)
            outside = base / f"{edition}-outside"
            outside.mkdir()
            user = _slot_only_user(kind, root, outside)
            try:
                if edition == "python":
                    with pytest.raises(wrkslots_cli.Refusal) as refused:
                        _python_remove(root)
                    detail = str(refused.value)
                else:
                    result = _rust_remove(root)
                    assert result.returncode == 1, (edition, result.stdout, result.stderr)
                    detail = result.stderr
            finally:
                user.kill()
                user.wait()
            assert f"live process {user.pid} uses slot" in detail, (edition, detail)
            assert (root / "worktrees" / "slot-a" / "repo").is_dir(), edition


def _liveness_evidence(root: Path) -> list[dict[str, object]]:
    directory = root / "worktrees" / "EVENTS.node-a"
    found: list[dict[str, object]] = []
    for path in sorted(directory.iterdir()):
        payload = cast(dict[str, object], json.loads(path.read_text())["payload"])
        if payload.get("action") == "registered-liveness-recorded":
            found.append(cast(dict[str, object], payload["evidence"]))
    return found


@pytest.mark.git_stand_in
def test_remove_records_the_same_liveness_line_as_python(tmp_path: Path) -> None:
    """#994: both editions record the dead line escaped, capped and flagged alike."""

    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        for root in (rust_root, oracle_root):
            (root / "live.py").write_text(
                "print('dead agent=agent-slot-a rc=0 reason=stopped-by-agentctl "
                "archived=/r/archive/x\\x01\\u00e9 ' + 'y' * 2000)\n"
                "print('second line')\n"
            )
        assert _python_remove(oracle_root) == 0
        result = _rust_remove(rust_root)
        assert result.returncode == 0, result.stderr
        expected = _liveness_evidence(oracle_root)
        assert len(expected) == 1
        assert expected[0]["detail_truncated"] is True
        assert "\\x01\u00e9 yyy" in str(expected[0]["detail"])
        assert _liveness_evidence(rust_root) == expected


# #1121 finish-journal-live-remover: the finish journal names the removing
# process as its top-level owner, so a classifier reads a live removal (one
# deleting its fenced tree outside the lock) as busy, not as interrupted by
# the removed slot's dead owner.
_INTERRUPTED_REMOVE = """
import sys
sys.path.insert(0, sys.argv[1])
from wrkslots import cli
cli._AGENT_REMOVE_BATCH_ITEM_SECONDS = 3600.0  # _TEST_REMOVE_ITEM_SECONDS (#1195)
sys.exit(cli.main([
    "--project-root", sys.argv[2], "remove", "slot-a",
    "--coordinator-pid", sys.argv[3], "--expected-generation", "1",
]))
"""


def _interrupted_python_remove(root: Path) -> tuple[Path, dict[str, object]]:
    """Kill a Python remove of slot-a right after it wrote its finish journal."""

    env = dict(os.environ)
    env["WRKSLOTS_TEST_INTERRUPT"] = "after-finish-journal"
    result = subprocess.run(
        [sys.executable, "-c", _INTERRUPTED_REMOVE, str(AU_ROOT / "py"), str(root), str(os.getpid())],
        capture_output=True, text=True, check=False, timeout=900, env=env,
    )
    assert result.returncode == 86, result.stderr
    path = root / "worktrees" / "ACTIVE.node-a.journal"
    journal: dict[str, object] = json.loads(path.read_text())
    return path, journal


def _classify_both(root: Path) -> tuple[tuple[int, str, str], subprocess.CompletedProcess[str]]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(root), "--machine", "node-a",
                "classify-create-journals", "slot-c", "--agent", "agent-other",
                "--slot-type", "agent", "--format", "json",
            ]
        )
    rust = subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals", "slot-c",
            "--agent", "agent-other", "--slot-type", "agent",
            "--machine", "node-a", "--root", str(root), "--format", "json",
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )
    return (rc, out.getvalue(), err.getvalue()), rust


def test_finish_journal_classifies_by_its_remover_in_both_editions(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "project")
    path, journal = _interrupted_python_remove(root)
    record = cast(dict[str, object], journal["record"])
    remover = cast(dict[str, object], journal["owner"])
    slot_owner = cast(dict[str, object], record["owner"])
    assert remover["pid"] != slot_owner["pid"]
    assert set(remover) == {"pid", "start_ticks", "boot_id", "host_id", "cgroup_path"}

    # The remover was killed: interrupted, as before.
    (rc, _out, err), rust = _classify_both(root)
    assert rc == 3 and "interrupted" in err, err
    # The Rust edition reports this refusal as a host fault, exit 1.
    assert rust.returncode not in (0, 75) and "interrupted" in rust.stderr, rust.stderr

    # A live remover, with the slot's owner dead: busy (75), kind finish.
    # Written as a remover writes it, so the event log carries it too.
    config = wrkslots_cli._load_config(str(root), "node-a")
    journal["owner"] = _identity_obj(os.getpid())
    wrkslots_cli._write_journal(config, journal, journal_path=path)
    (rc, out, err), rust = _classify_both(root)
    assert rc == 75, err
    assert json.loads(out)["busy"]["kind"] == "finish"
    assert json.loads(out)["busy"]["pid"] == os.getpid()
    assert rust.returncode == 75, rust.stderr
    assert json.loads(rust.stdout)["busy"]["kind"] == "finish"
    assert json.loads(rust.stdout)["busy"]["pid"] == os.getpid()

    # A journal from before #1121 has no owner: read, and classified exactly
    # as before, by the slot's dead owner.
    del journal["owner"]
    wrkslots_cli._write_journal(config, journal, journal_path=path)
    (rc, _out, err), rust = _classify_both(root)
    assert rc == 3 and "interrupted" in err, err
    assert rust.returncode not in (0, 75) and "interrupted" in rust.stderr, rust.stderr


def _finish_journals(root: Path) -> list[dict[str, object]]:
    """Every finish journal a removal recorded in its event log, in order."""

    journals: list[dict[str, object]] = []
    for event_path in sorted((root / "worktrees" / "EVENTS.node-a").iterdir()):
        event: dict[str, object] = json.loads(event_path.read_text())
        payload = cast(dict[str, object], event["payload"])
        if event["kind"] == "operation-progress-recorded":
            journal = cast(dict[str, object], payload["journal"])
            if journal.get("kind") == "finish":
                journals.append(journal)
    return journals


def _scrub_finish_journal(journal: dict[str, object]) -> str:
    """The journal as written, minus what differs per process and per run."""

    copy: dict[str, object] = json.loads(json.dumps(journal))
    copy["finished_at"] = "T"
    copy["archive_id"] = "ID"
    copy["fenced"] = re.sub(r"[0-9a-f]{32}$", "UUID", str(copy["fenced"]))
    owner = cast(dict[str, object], copy["owner"])
    owner["pid"] = owner["start_ticks"] = "REMOVER"
    record = cast(dict[str, object], copy["record"])
    _scrub_doc({"slots": [record]})
    # Each fixture root records its own dead slot owner.
    for key in ("owner", "coordinator_lease"):
        identity = record.get(key)
        if isinstance(identity, dict):
            identity["pid"] = identity["start_ticks"] = "SLOT-OWNER"
    for item in cast(list[dict[str, object]], copy.get("salvage", [])):
        item["source_head"] = item["salvage_commit"] = "HEAD"
        item.pop("proof_mirror", None)
    return json.dumps(copy, indent=2, sort_keys=True)


@pytest.mark.git_stand_in
def test_remove_writes_the_same_finish_journal_as_python(tmp_path: Path) -> None:
    """#1121: both editions write equivalent finish journals, owner included."""

    with _own_fs(tmp_path) as base:
        rust_root, oracle_root = _pair(base)
        assert _python_remove(oracle_root) == 0
        result = _rust_remove(rust_root)
        assert result.returncode == 0, result.stderr
        rust_journals = _finish_journals(rust_root)
        oracle_journals = _finish_journals(oracle_root)
        assert rust_journals and len(rust_journals) == len(oracle_journals)
        for rust_journal, oracle_journal in zip(rust_journals, oracle_journals):
            left, right = _scrub_finish_journal(rust_journal), _scrub_finish_journal(oracle_journal)
            assert left == right, "\n".join(difflib.unified_diff(right.splitlines(), left.splitlines(), "python", "rust", lineterm=""))
        # Each names its own remover: this process in Python, the binary in Rust.
        assert cast(dict[str, object], oracle_journals[0]["owner"])["pid"] == os.getpid()
        assert cast(dict[str, object], rust_journals[0]["owner"])["pid"] != os.getpid()


def test_recovery_rewrites_the_finish_journal_owner(tmp_path: Path) -> None:
    """#1121: a resumed finish journal names the resuming process."""

    with _own_fs(tmp_path) as base:
        root = _fixture(base / "project")
        _path, journal = _interrupted_python_remove(root)
        remover = cast(dict[str, object], journal["owner"])["pid"]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            rc = wrkslots_cli.main(
                ["--project-root", str(root), "recover", "--coordinator-pid", str(os.getpid())]
            )
        assert rc == 0
        owners = [cast(dict[str, object], item["owner"])["pid"] for item in _finish_journals(root)]
        assert owners[0] == remover
        assert owners[-1] == os.getpid()
        assert not (root / "worktrees" / "ACTIVE.node-a.journal").exists()


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_an_older_reader_refuses_only_an_outstanding_owner_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1121's upgrade exposure, measured with a stand-in for an older reader.

    A reader from before #1121 checks finish-journal keys exactly and does not
    know ``owner``.  While a finish journal carrying it is outstanding, its
    audit and recover refuse ("unknown owner"), so only a newer pin can recover
    that journal after a crash; status and doctor are unaffected, and
    mutations refuse as they already do while any journal is outstanding.  Once
    the removal completed, nothing changes for it: the event log keeps the
    journal, but only an outstanding one is checked.
    """

    with _own_fs(tmp_path) as base:
        outstanding = _fixture(base / "outstanding")
        _interrupted_python_remove(outstanding)
        completed = _fixture(base / "completed")
        assert _python_remove(completed) == 0
        monkeypatch.setattr(
            wrkslots_cli, "_FINISH_JOURNAL_OPTIONAL",
            wrkslots_cli._FINISH_JOURNAL_OPTIONAL - {"owner"},
        )

        def run(root: Path, *argv: str) -> tuple[int, str]:
            err = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                rc = wrkslots_cli.main(["--project-root", str(root), *argv])
            return rc, err.getvalue()

        pid = str(os.getpid())
        assert run(outstanding, "status") == (0, "")
        assert run(outstanding, "doctor") == (0, "")
        for argv in (("audit",), ("recover", "--coordinator-pid", pid)):
            rc, err = run(outstanding, *argv)
            assert rc == 3 and "finish journal has invalid fields: unknown owner" in err, (argv, err)
        assert run(completed, "status") == (0, "")
        assert run(completed, "audit")[0] == 0
