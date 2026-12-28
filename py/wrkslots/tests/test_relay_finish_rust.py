"""Differential: wrkslotsd relays `finish` out of a slot box (#3493 finish-relay).

The Rust shim runs in a real slot slice scope with a slot-box environment and
the host entry runs through the real user manager, exactly as in
test_relay_core_rust. `finish` is the verb that judges a checkout, so these
cases check both halves: the relay's proof (own slot, live owner, current
generation, no coordinator claims) and that the host-side finish still refuses
a dirty tree and an unpublished commit as a direct run does. An unboxed run
keeps its ancestry rule. Fixtures are throwaway registries only.
"""

from __future__ import annotations

import json
import os
import struct
import subprocess
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_finish_write_rust import (
    _commit_in,
    _fixture as _finish_fixture,
    _fixture_bare,
)
from wrkslots.tests.test_relay_core import (
    _fixture as _relay_fixture,
    _relay_log,
    _require_user_manager,
    _slot_row,
)
from wrkslots.tests.test_relay_core_rust import _shim_rust

pytestmark = pytest.mark.ordinary_environment(
    reason="relay proof reads host /proc holder ancestry and the user manager (#3493)"
)


def _finish_argv(
    root: Path,
    *,
    slot: str = "slot-a",
    owner_pid: int | None = None,
    generation: int = 1,
    extra: tuple[str, ...] = (),
) -> list[str]:
    return [
        "finish", slot, "--agent", f"agent-{slot}",
        "--owner-pid", str(os.getpid() if owner_pid is None else owner_pid),
        "--expected-generation", str(generation),
        "--validation", "relay finish check",
        *extra,
        "--root", str(root),
    ]


def _handoff(root: Path, slot: str = "slot-a") -> object:
    return _slot_row(root, slot).get("handoff")


def _frame(verb: str, raw_arguments: list[str], cwd: Path) -> bytes:
    payload = json.dumps(
        {
            "v": 1,
            "verb": verb,
            "raw_arguments": raw_arguments,
            "cwd": str(cwd),
            "machine_env": None,
        },
        sort_keys=True,
    ).encode()
    return struct.pack(">I", len(payload)) + payload


def _host_entry(frame: bytes) -> subprocess.CompletedProcess[bytes]:
    env = dict(os.environ)
    env["WRKSLOTS_RELAY_HOST"] = "1"
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd())], input=frame, capture_output=True,
        check=False, timeout=300, env=env,
    )


def test_finish_relays_from_slot_box_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _finish_fixture(tmp_path)
    result = _shim_rust(root, _finish_argv(root))
    assert result.returncode == 0, result.stdout + result.stderr
    assert json.loads(result.stdout)["outcome"] == "handoff recorded"
    handoff = _handoff(root)
    assert isinstance(handoff, dict)
    assert handoff["validation"] == ["relay finish check"]
    log_path = root / "worktrees" / "relay-log" / "node-a.jsonl"
    entries = [json.loads(line) for line in log_path.read_text().splitlines()]
    assert [entry["event"] for entry in entries] == ["accepted", "verdict"]
    assert entries[0]["verb"] == "finish"
    assert entries[1]["exit_code"] == 0


def test_finish_relay_for_another_slot_refuses_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _relay_fixture(tmp_path, slots=("slot-a", "slot-b"))
    result = _shim_rust(
        root, _finish_argv(root, slot="slot-b"), slice_slot="slot-a"
    )
    assert result.returncode == 3, result.stdout + result.stderr
    assert "relay proof refused" in result.stderr
    assert _handoff(root, "slot-b") is None
    assert _handoff(root, "slot-a") is None


def test_finish_relay_with_a_forged_or_dead_owner_refuses_rust(tmp_path: Path) -> None:
    _require_user_manager()
    sleeper = subprocess.Popen(["sleep", "120"])
    try:
        root = _relay_fixture(tmp_path, owner_pid=sleeper.pid)
        forged = _shim_rust(root, _finish_argv(root, owner_pid=sleeper.pid))
        assert forged.returncode == 3, forged.stdout + forged.stderr
        assert "relay proof refused" in forged.stderr
        sleeper.terminate()
        sleeper.wait(timeout=30)
        dead = _shim_rust(root, _finish_argv(root, owner_pid=sleeper.pid))
        assert dead.returncode == 3, dead.stdout + dead.stderr
        assert _handoff(root) is None
    finally:
        if sleeper.poll() is None:
            sleeper.terminate()
            sleeper.wait(timeout=30)


def test_finish_relay_with_a_wrong_generation_refuses_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _finish_fixture(tmp_path)
    result = _shim_rust(root, _finish_argv(root, generation=2))
    assert result.returncode != 0, result.stdout + result.stderr
    assert "stale generation" in result.stderr
    assert _handoff(root) is None


@pytest.mark.parametrize(
    "claim",
    [
        ["--coordinator-pid", "5"],
        ["--coordinator-pid=5"],
        ["--coordinator-p", "5"],
        ["--coordinator-authorized"],
        ["--reopen"],
    ],
)
def test_finish_relay_refuses_coordinator_claims_on_the_host_rust(
    tmp_path: Path, claim: list[str]
) -> None:
    root = _finish_fixture(tmp_path)
    frame = _frame("finish", _finish_argv(root, extra=tuple(claim)), root)
    result = _host_entry(frame)
    assert result.returncode == 3, result.stdout + result.stderr
    assert b"relay refuses coordinator claims on finish" in result.stderr
    assert _handoff(root) is None
    assert not (root / "worktrees" / "relay-log").exists()


def test_finish_relay_still_refuses_a_dirty_tree_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _finish_fixture(tmp_path)
    (root / "worktrees" / "slot-a" / "repo" / "notes.txt").write_text("wip\n")
    result = _shim_rust(root, _finish_argv(root))
    assert result.returncode != 0, result.stdout + result.stderr
    assert "is dirty or has untracked/ignored files" in result.stderr
    assert _handoff(root) is None
    verdict = _relay_log(root)[-1]
    assert verdict["event"] == "verdict" and verdict["exit_code"] != 0


def test_finish_relay_still_refuses_an_unpublished_commit_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root, _upstream, checkout = _fixture_bare(tmp_path)
    _commit_in(checkout, "unpublished work")
    result = _shim_rust(root, _finish_argv(root))
    assert result.returncode != 0, result.stdout + result.stderr
    assert "has unaccounted commits" in result.stderr
    assert _handoff(root) is None


def test_unboxed_finish_keeps_its_ancestry_rule_rust(tmp_path: Path) -> None:
    """Outside a box nothing relays: an owner outside the caller's ancestry refuses."""

    root = _finish_fixture(tmp_path)
    sleeper = subprocess.Popen(["sleep", "120"])
    try:
        identity = wrkslots_cli._read_process_identity(sleeper.pid)
        path = root / "worktrees" / "ACTIVE.node-a.json"
        document = json.loads(path.read_text())
        document["slots"][0]["owner"] = {
            "pid": identity.pid,
            "start_ticks": identity.start_ticks,
            "boot_id": identity.boot_id,
            "host_id": identity.host_id,
            "cgroup_path": identity.cgroup_path,
        }
        path.write_text(json.dumps(document))
        env = dict(os.environ)
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
        env.pop("WRKSLOTS_RELAY_HOST", None)
        result = subprocess.run(
            [str(rust_wrkslotsd()), *_finish_argv(root, owner_pid=sleeper.pid)],
            capture_output=True, text=True, check=False, timeout=300, env=env,
        )
        assert result.returncode != 0, result.stdout + result.stderr
        assert (
            f"owner PID {sleeper.pid} is not in the invoking process ancestry"
            in result.stderr
        )
        assert _handoff(root) is None
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=30)
