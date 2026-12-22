"""Differential: wrkslotsd small commands against the Python oracle.

#562 rust-primary-wrkslots P3/P4 slice: `quickstart`, `retirement-queue`,
`register`, `supersede-handoff`, and `config convert`. Each case runs the
Python handler on a copy of the fixture registry and the Rust command on
the original; stdout and the resulting state must match apart from
wall-clock stamps, process identities, and fixture-specific paths.
Temporary fixture registries only: writers are never pointed at a live
registry before the edition cutover.
"""

from __future__ import annotations

import argparse
import datetime as dt
import contextlib
import io
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import warm

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]
DIGEST = "b" * 64


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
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
    _git(path, "init", "-q")
    (path / "file.txt").write_text("one\n")
    _git(path, "add", "file.txt")
    _git(path, "commit", "-q", "-m", "one")
    return _git(path, "rev-parse", "HEAD")


def _live_identity() -> dict[str, object]:
    identity = wrkslots_cli._read_process_identity(os.getpid())
    return {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }


def _record(head: str) -> dict[str, object]:
    identity = _live_identity()
    return {
        "slot": "slot-a",
        "agent": "agent-slot-a",
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": identity,
        "coordinator_lease": identity,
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
                "remote_url_sha256": DIGEST,
                "landed_ref": "refs/remotes/origin/main",
                "head": head,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }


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
    _git(
        upstream, "worktree", "add", "-q", "-b", "suite/work",
        str(root / "worktrees" / "slot-a" / "repo"), "HEAD",
    )
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [_record(head)]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _pair(tmp_path: Path) -> tuple[Path, Path]:
    return _fixture(tmp_path / "rust"), _fixture(tmp_path / "oracle")


def _run(handler: object, args: argparse.Namespace) -> tuple[int, str]:
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = handler(args)  # type: ignore[operator]
    return int(code), buffer.getvalue()


def _rust(root: Path, *argv: str, fixture: bool = True) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if fixture:
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    else:
        env.pop("WRKSLOTSD_FIXTURE_WRITER", None)
    return subprocess.run(
        [str(rust_wrkslotsd()), *argv, "--root", str(root), "--machine", "node-a"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _handoff_setup(root: Path, source: Path) -> None:
    source.write_text("# Handoff\n\nAll done.\n")
    code, _ = _run(
        wrkslots_cli._cmd_write_handoff,
        argparse.Namespace(
            project_root=str(root), machine=None, slot="slot-a", agent="agent-slot-a",
            owner_pid=os.getpid(), expected_generation=1, from_file=str(source),
            wait_lock=0.0,
        ),
    )
    assert code == 0
    code, _ = _run(
        wrkslots_cli._cmd_read_handoff,
        argparse.Namespace(
            project_root=str(root), machine=None, slot="slot-a",
            coordinator_pid=os.getpid(), coordinator_authorized=True,
            adopt_legacy_change=False, expected_generation=None, wait_lock=0.0,
        ),
    )
    assert code == 0


def test_quickstart_matches_python() -> None:
    _, expected = _run(wrkslots_cli._cmd_quickstart, argparse.Namespace())
    result = subprocess.run(
        [str(rust_wrkslotsd()), "quickstart"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=dict(os.environ),
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout == expected


def test_config_convert_yaml_to_json_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    code, expected = _run(
        wrkslots_cli._cmd_config_convert,
        argparse.Namespace(
            project_root=str(oracle_root), machine="node-a", target="json", wait_lock=0.0
        ),
    )
    assert code == 0
    result = _rust(rust_root, "config", "convert", "--to", "json")
    assert result.returncode == 0, result.stderr
    assert result.stdout.replace(str(rust_root), "ROOT") == expected.replace(
        str(oracle_root), "ROOT"
    )
    assert (rust_root / ".wrkslots.yml").read_bytes() == (
        oracle_root / ".wrkslots.yml"
    ).read_bytes()
    assert (rust_root / ".wrkslots.yml.bak").read_bytes() == (
        oracle_root / ".wrkslots.yml.bak"
    ).read_bytes()


def test_config_convert_json_to_yaml_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    payload = {
        "schema": 2,
        "machine": "node-a",
        "worktrees_dir": "worktrees",
        "default_remote": "origin",
        "default_landed_ref": "refs/remotes/origin/main",
        "heartbeat_ttl_seconds": 60,
        "liveness_command": "live.py",
        "identity": {"email": "slot-bot@example.invalid", "name": "Slot Bot"},
    }
    for root in (rust_root, oracle_root):
        (root / ".wrkslots.yml").write_text(json.dumps(payload, indent=2) + "\n")
    code, expected = _run(
        wrkslots_cli._cmd_config_convert,
        argparse.Namespace(
            project_root=str(oracle_root), machine="node-a", target="yaml", wait_lock=0.0
        ),
    )
    assert code == 0
    result = _rust(rust_root, "config", "convert", "--to", "yaml")
    assert result.returncode == 0, result.stderr
    assert result.stdout.replace(str(rust_root), "ROOT") == expected.replace(
        str(oracle_root), "ROOT"
    )
    assert (rust_root / ".wrkslots.yml").read_bytes() == (
        oracle_root / ".wrkslots.yml"
    ).read_bytes()
    assert (rust_root / ".wrkslots.yml.bak").read_bytes() == (
        oracle_root / ".wrkslots.yml.bak"
    ).read_bytes()


def test_config_convert_hook_slot_types_matches_python(tmp_path: Path) -> None:
    """#1122: conversion renders the raw document in both directions."""

    rust_root, oracle_root = _pair(tmp_path)
    payload = {
        "schema": 2,
        "machine": "node-a",
        "worktrees_dir": "worktrees",
        "default_remote": "origin",
        "default_landed_ref": "refs/remotes/origin/main",
        "heartbeat_ttl_seconds": 60,
        "liveness_command": "live.py",
        "post_provision_hooks": [
            "true",
            {"command": "true", "slot_types": ["validate", "agent"]},
            {"command": "true"},
        ],
    }
    for root in (rust_root, oracle_root):
        (root / ".wrkslots.yml").write_text(json.dumps(payload, indent=2) + "\n")
    code, expected = _run(
        wrkslots_cli._cmd_config_convert,
        argparse.Namespace(
            project_root=str(oracle_root), machine="node-a", target="yaml", wait_lock=0.0
        ),
    )
    assert code == 0
    result = _rust(rust_root, "config", "convert", "--to", "yaml")
    assert result.returncode == 0, result.stderr
    assert result.stdout.replace(str(rust_root), "ROOT") == expected.replace(
        str(oracle_root), "ROOT"
    )
    assert (rust_root / ".wrkslots.yml").read_bytes() == (
        oracle_root / ".wrkslots.yml"
    ).read_bytes()
    assert (rust_root / ".wrkslots.yml.bak").read_bytes() == (
        oracle_root / ".wrkslots.yml.bak"
    ).read_bytes()


def test_config_convert_refuses_without_fixture_attestation(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "plain")
    before = (rust_root / ".wrkslots.yml").read_bytes()
    result = _rust(rust_root, "config", "convert", "--to", "json", fixture=False)
    assert result.returncode == 1
    assert "fixture-only" in result.stderr
    assert (rust_root / ".wrkslots.yml").read_bytes() == before


def test_retirement_queue_empty_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    for fmt in ("human", "json"):
        _, expected = _run(
            wrkslots_cli._cmd_retirement_queue,
            argparse.Namespace(
                project_root=str(oracle_root), machine=None, format=fmt, wait_lock=0.0
            ),
        )
        result = _rust(rust_root, "retirement-queue", "--format", fmt)
        assert result.returncode == 0, result.stderr
        assert result.stdout == expected


def test_retirement_queue_pending_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    _handoff_setup(rust_root, tmp_path / "rust-notes.md")
    _handoff_setup(oracle_root, tmp_path / "oracle-notes.md")
    _, expected = _run(
        wrkslots_cli._cmd_retirement_queue,
        argparse.Namespace(
            project_root=str(oracle_root), machine=None, format="human", wait_lock=0.0
        ),
    )
    result = _rust(rust_root, "retirement-queue", "--format", "human")
    assert result.returncode == 0, result.stderr
    assert result.stdout == expected
    assert result.stdout.startswith("pending=1\nPENDING: node-a/slot-a generation=1 sha256=")
    _, expected_json = _run(
        wrkslots_cli._cmd_retirement_queue,
        argparse.Namespace(
            project_root=str(oracle_root), machine=None, format="json", wait_lock=0.0
        ),
    )
    result = _rust(rust_root, "retirement-queue", "--format", "json")
    assert result.returncode == 0, result.stderr
    rust_payload = json.loads(result.stdout)
    oracle_payload = json.loads(expected_json)
    for payload, root in ((rust_payload, rust_root), (oracle_payload, oracle_root)):
        for row in payload["pending"]:
            row["enqueued_at"] = "T"
            if row.get("artifact_path"):
                row["artifact_path"] = row["artifact_path"].replace(str(root), "ROOT")
    assert rust_payload == oracle_payload


def _warm_record(root: Path, now: dt.datetime, *, expired: bool = False) -> Path:
    """One warm sidecar the Python writer wrote (#3343), for both editions.

    The record carries a renewal, because the current-term agreement
    is the part of the strict reader a loose port would skip.
    """

    config = wrkslots_cli._load_config(str(root), "node-a")
    active = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    checkout = active["slots"][0]["checkouts"][0]
    first = warm.make_term(now - dt.timedelta(hours=2), 3600, "first ask")
    latest = warm.make_term(
        now - dt.timedelta(hours=2) if expired else now,
        3600,
        "likely follow-up lane",
    )
    location = warm.slot_warm(config.control, "node-a", "slot-a", 1)
    warm.write(
        location,
        warm.WarmRecord(
            machine="node-a",
            slot="slot-a",
            generation=1,
            agent="agent-slot-a",
            requested_at=first.requested_at,
            expires_at=latest.expires_at,
            duration_seconds=latest.duration_seconds,
            reason=latest.reason,
            last_used_at=first.requested_at,
            renewals=(latest,),
            declaration_sha256="a" * 64,
            handoff_sha256="b" * 64,
            handoff_read_sequence=1,
            checkouts=(
                warm.WarmCheckout(
                    name=checkout["name"],
                    head=checkout["head"],
                    landed_ref=checkout["landed_ref"],
                    start_point=checkout["start_point"],
                ),
            ),
        ),
    )
    return location.path


def test_retirement_queue_warm_deadline_matches_python(tmp_path: Path) -> None:
    """#3343: both queues block, release, and distrust a warm record alike."""

    rust_root, oracle_root = _pair(tmp_path)
    _handoff_setup(rust_root, tmp_path / "rust-notes.md")
    _handoff_setup(oracle_root, tmp_path / "oracle-notes.md")
    now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)

    def compare(fmt: str = "human") -> str:
        _, expected = _run(
            wrkslots_cli._cmd_retirement_queue,
            argparse.Namespace(
                project_root=str(oracle_root), machine=None, format=fmt, wait_lock=0.0
            ),
        )
        result = _rust(rust_root, "retirement-queue", "--format", fmt)
        assert result.returncode == 0, result.stderr
        if fmt == "json":
            rust_payload = json.loads(result.stdout)
            oracle_payload = json.loads(expected)
            for payload, root in ((rust_payload, rust_root), (oracle_payload, oracle_root)):
                for row in payload["pending"]:
                    row["enqueued_at"] = "T"
                    if row.get("artifact_path"):
                        row["artifact_path"] = row["artifact_path"].replace(str(root), "ROOT")
            assert rust_payload == oracle_payload
        else:
            assert result.stdout == expected
        return result.stdout

    paths = [_warm_record(root, now) for root in (rust_root, oracle_root)]
    blocked = compare()
    assert "BLOCKED: node-a/slot-a" in blocked
    assert (
        f"reason=slot is warm until {warm.format_timestamp(now + dt.timedelta(hours=1))}: "
        "likely follow-up lane" in blocked
    )
    compare("json")

    # A record nobody can parse blocks in the same words, and a
    # deadline no request explains is one of those records.
    for path in paths:
        document = json.loads(path.read_text())
        document["expires_at"] = warm.format_timestamp(now + dt.timedelta(days=1))
        path.write_text(json.dumps(document))
    assert "slot has an unreadable warm record: the warm record's deadline isn't the one its last renewal set" in compare()
    for path in paths:
        path.write_text("{not json")
    assert "slot has an unreadable warm record: the warm record isn't valid JSON" in compare()

    # Past the deadline the block simply lifts in both editions.
    for root in (rust_root, oracle_root):
        _warm_record(root, now, expired=True)
    assert compare().startswith("pending=1\nPENDING: node-a/slot-a")


def _active_normalized(root: Path) -> dict[str, object]:
    doc: dict[str, object] = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    for record in doc["slots"]:  # type: ignore[attr-defined]
        record.pop("created_at", None)
        record.pop("heartbeat_at", None)
        record["owner"] = "OWNER"
        record["coordinator_lease"] = "COORDINATOR"
        for checkout in record.get("checkouts", []):
            checkout["head"] = "HEAD"
            checkout["start_point"] = "HEAD"
            checkout["remote_url_sha256"] = "SHA"
    return doc


def test_supersede_handoff_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    _handoff_setup(rust_root, tmp_path / "rust-notes.md")
    _handoff_setup(oracle_root, tmp_path / "oracle-notes.md")
    outputs: dict[str, tuple[int, str]] = {}
    for tag, root in (("rust", rust_root), ("oracle", oracle_root)):
        sleeper = subprocess.Popen(
            ["sleep", "3600"], cwd=root / "worktrees" / "slot-a"
        )
        try:
            if tag == "rust":
                result = _rust(
                    root, "supersede-handoff", "slot-a", "--agent", "agent-two",
                    "--owner-pid", str(sleeper.pid), "--expected-generation", "1",
                    "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
                    "--reason", "lane continues",
                )
                outputs[tag] = (
                    result.returncode,
                    result.stdout.replace(str(sleeper.pid), "PID"),
                )
                assert result.returncode == 0, result.stderr
            else:
                code, out = _run(
                    wrkslots_cli._cmd_supersede_handoff,
                    argparse.Namespace(
                        project_root=str(root), machine=None, slot="slot-a",
                        agent="agent-two", owner_pid=sleeper.pid, expected_generation=1,
                        coordinator_pid=os.getpid(), coordinator_authorized=True,
                        reason="lane continues", wait_lock=0.0,
                    ),
                )
                outputs[tag] = (code, out.replace(str(sleeper.pid), "PID"))
        finally:
            sleeper.terminate()
    assert outputs["rust"] == outputs["oracle"]
    assert _active_normalized(rust_root) == _active_normalized(oracle_root)


def test_supersede_handoff_without_candidate_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    with pytest.raises(Exception) as caught:
        _run(
            wrkslots_cli._cmd_supersede_handoff,
            argparse.Namespace(
                project_root=str(oracle_root), machine=None, slot="slot-a",
                agent="agent-two", owner_pid=os.getpid(), expected_generation=1,
                coordinator_pid=os.getpid(), coordinator_authorized=True,
                reason="lane continues", wait_lock=0.0,
            ),
        )
    assert "not a handoff-read retirement candidate" in str(caught.value)
    result = _rust(
        rust_root, "supersede-handoff", "slot-a", "--agent", "agent-two",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
        "--reason", "lane continues",
    )
    assert result.returncode == 1
    assert "not a handoff-read retirement candidate" in result.stderr


def test_register_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    for root, branch in ((rust_root, "suite/work-b"), (oracle_root, "suite/work-b")):
        upstream = root.parent / "upstream-repo"
        _git(
            upstream, "worktree", "add", "-q", "-b", branch,
            str(root / "worktrees" / "slot-b" / "repo"), "HEAD",
        )
    code, expected = _run(
        wrkslots_cli._cmd_register,
        argparse.Namespace(
            project_root=str(oracle_root), machine="node-a", slot="slot-b",
            slot_type="agent", coordinator_authorized=True, agent="agent-slot-b",
            task="do work", purpose="testing", owner_pid=os.getpid(),
            coordinator_pid=os.getpid(), verified_live=True,
            repo=["repo=../upstream-repo"], remote=[], remote_url=[],
            task_scope_unit=None, task_scope_invocation_id=None, wait_lock=0.0,
        ),
    )
    assert code == 0
    result = _rust(
        rust_root, "register", "slot-b", "--slot-type", "agent",
        "--coordinator-authorized", "--agent", "agent-slot-b", "--task", "do work",
        "--purpose", "testing", "--owner-pid", str(os.getpid()),
        "--coordinator-pid", str(os.getpid()), "--verified-live",
        "--repo", "repo=../upstream-repo",
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout == expected
    assert result.stdout == (
        "registered slot=slot-b agent=agent-slot-b generation=1 checkouts=1\n"
    )
    assert _active_normalized(rust_root) == _active_normalized(oracle_root)


def test_register_takes_only_the_exact_build_out_link(tmp_path: Path) -> None:
    """#3333: register_write's own copy of the contents rule.

    Python registration applies the shared check, so a slot that
    strict provisioning already linked registers there; the Rust
    copy knew only checkouts, a handoff and cargo-home. A sibling
    target refuses in both editions first, which is what says the
    name alone isn't doing the work.
    """

    rust_root, oracle_root = _pair(tmp_path)
    caches: dict[Path, Path] = {}
    for root in (rust_root, oracle_root):
        upstream = root.parent / "upstream-repo"
        _git(
            upstream, "worktree", "add", "-q", "-b", "suite/work-b",
            str(root / "worktrees" / "slot-b" / "repo"), "HEAD",
        )
        config_path = root / ".wrkslots.yml"
        config_path.write_text(
            config_path.read_text(encoding="utf-8")
            + f'build_cache_root: "{root.parent / "targets"}"\n',
            encoding="utf-8",
        )
        config = wrkslots_cli._load_config(str(root), "node-a")
        cache = wrkslots_cli._slot_build_cache_root(config, "slot-b")
        assert cache is not None
        (cache / "cargo").mkdir(parents=True)
        (cache.parent / "slot-a" / "cargo").mkdir(parents=True)
        caches[root] = cache

    def python_register() -> tuple[int, str]:
        return _run(
            wrkslots_cli._cmd_register,
            argparse.Namespace(
                project_root=str(oracle_root), machine="node-a", slot="slot-b",
                slot_type="agent", coordinator_authorized=True,
                agent="agent-slot-b", task="do work", purpose="testing",
                owner_pid=os.getpid(), coordinator_pid=os.getpid(),
                verified_live=True, repo=["repo=../upstream-repo"], remote=[],
                remote_url=[], task_scope_unit=None,
                task_scope_invocation_id=None, wait_lock=0.0,
            ),
        )

    def rust_register() -> subprocess.CompletedProcess[str]:
        return _rust(
            rust_root, "register", "slot-b", "--slot-type", "agent",
            "--coordinator-authorized", "--agent", "agent-slot-b",
            "--task", "do work", "--purpose", "testing",
            "--owner-pid", str(os.getpid()),
            "--coordinator-pid", str(os.getpid()), "--verified-live",
            "--repo", "repo=../upstream-repo",
        )

    for root in (rust_root, oracle_root):
        (root / "worktrees" / "slot-b" / "build-out").symlink_to(
            caches[root].parent / "slot-a"
        )
    with pytest.raises(Exception, match="unexpected entries build-out"):
        python_register()
    refused = rust_register()
    assert refused.returncode == 1, refused.stdout + refused.stderr
    assert "unexpected entries build-out" in refused.stderr

    for root in (rust_root, oracle_root):
        link = root / "worktrees" / "slot-b" / "build-out"
        link.unlink()
        link.symlink_to(caches[root])
    code, expected = python_register()
    assert code == 0
    result = rust_register()
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stdout == expected
    assert _active_normalized(rust_root) == _active_normalized(oracle_root)


def test_register_already_active_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path)
    with pytest.raises(Exception) as caught:
        _run(
            wrkslots_cli._cmd_register,
            argparse.Namespace(
                project_root=str(oracle_root), machine="node-a", slot="slot-a",
                slot_type="agent", coordinator_authorized=True, agent="agent-other",
                task="do work", purpose="testing", owner_pid=os.getpid(),
                coordinator_pid=os.getpid(), verified_live=True,
                repo=["repo=../upstream-repo"], remote=[], remote_url=[],
                task_scope_unit=None, task_scope_invocation_id=None, wait_lock=0.0,
            ),
        )
    assert "already active" in str(caught.value)
    result = _rust(
        rust_root, "register", "slot-a", "--slot-type", "agent",
        "--coordinator-authorized", "--agent", "agent-other", "--task", "do work",
        "--purpose", "testing", "--owner-pid", str(os.getpid()),
        "--coordinator-pid", str(os.getpid()), "--verified-live",
        "--repo", "repo=../upstream-repo",
    )
    assert result.returncode == 1
    assert "already active" in result.stderr


def test_outputs_and_warm_are_storage_not_slots(tmp_path: Path) -> None:
    """The census skips both record trees, and no slot may take a name."""

    root = _fixture(tmp_path / "census")
    for name in ("outputs", "warm"):
        (root / "worktrees" / name / "node-a" / "slot-a").mkdir(parents=True)
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    documents = []
    for argv in (
        [sys.executable, "-m", "wrkslots", "--project-root", str(root), "status"],
        [str(rust_wrkslotsd()), "status-text", "--root", str(root)],
    ):
        result = subprocess.run(
            [*argv, "--format", "json"],
            cwd=AU_ROOT, capture_output=True, text=True, check=False,
            timeout=900, env=env,
        )
        assert result.returncode == 0, result.stdout + result.stderr
        documents.append(json.loads(result.stdout))
    for document in documents:
        findings = document["registry_storage_inconsistencies"]
        assert not [
            item for item in findings if item.get("slot") in ("outputs", "warm")
        ], findings

    rust_root, oracle_root = _pair(tmp_path / "reserved")
    for name in ("outputs", "warm"):
        with pytest.raises(Exception) as caught:
            _run(
                wrkslots_cli._cmd_register,
                argparse.Namespace(
                    project_root=str(oracle_root), machine="node-a", slot=name,
                    slot_type="agent", coordinator_authorized=True,
                    agent="agent-other", task="do work", purpose="testing",
                    owner_pid=os.getpid(), coordinator_pid=os.getpid(),
                    verified_live=True, repo=["repo=../upstream-repo"],
                    remote=[], remote_url=[], task_scope_unit=None,
                    task_scope_invocation_id=None, wait_lock=0.0,
                ),
            )
        expected = (
            f"slot name {name!r} is reserved for wrkslots storage "
            "in the control directory"
        )
        assert expected in str(caught.value)
        result = _rust(
            rust_root, "register", name, "--slot-type", "agent",
            "--coordinator-authorized", "--agent", "agent-other",
            "--task", "do work", "--purpose", "testing",
            "--owner-pid", str(os.getpid()),
            "--coordinator-pid", str(os.getpid()), "--verified-live",
            "--repo", "repo=../upstream-repo",
        )
        assert result.returncode == 1, result.stdout + result.stderr
        assert expected in result.stderr
