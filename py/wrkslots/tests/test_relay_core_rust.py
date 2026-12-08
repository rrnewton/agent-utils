"""Differential: wrkslotsd host relay against the Python relay (#2935).

The Rust shim runs in a real slot slice scope with a slot-box
environment; the host entry runs through the real user manager.
Registry outcomes must match the Python relay's: heartbeat renews,
cross-slot refuses, handoff sidecars carry the same bytes.
Fixtures are throwaway registries only.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest
from wrkslots import sandbox

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_relay_core import _fixture, _require_user_manager, _slot_row

pytestmark = pytest.mark.ordinary_environment(
    reason="relay proof reads host /proc holder ancestry and the user manager (#2935)"
)


def _shim_rust(
    root: Path, argv: list[str], *, slice_slot: str = "slot-a"
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env.update(
        {
            "WRKSLOTS_SANDBOX": "userns",
            "WRKSLOTS_SLOT": slice_slot,
            "WRKSLOTS_SLOT_TYPE": "agent",
            "WRKSLOTSD_FIXTURE_WRITER": "1",
        }
    )
    env.pop("WRKSLOTS_BOX", None)
    env.pop("WRKSLOTS_RELAY_HOST", None)
    slice_name = sandbox.slice_name("agent", slice_slot)
    return subprocess.run(
        ["systemd-run", "--user", "--scope", "--quiet", "--collect",
         f"--slice={slice_name}", "--",
         str(rust_wrkslotsd()), *argv],
        cwd=root, capture_output=True, text=True, check=False, timeout=300, env=env,
    )


def test_heartbeat_relays_from_slot_box_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    before = _slot_row(root, "slot-a")["heartbeat_at"]
    result = _shim_rust(
        root,
        ["heartbeat", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--root", str(root)],
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert _slot_row(root, "slot-a")["heartbeat_at"] != before
    log_path = root / "worktrees" / "relay-log" / "node-a.jsonl"
    entries = [json.loads(line) for line in log_path.read_text().splitlines()]
    assert [entry["event"] for entry in entries] == ["accepted", "verdict"]


def test_cross_slot_relay_refuses_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path, slots=("slot-a", "slot-b"))
    before_b = _slot_row(root, "slot-b")["heartbeat_at"]
    result = _shim_rust(
        root,
        ["heartbeat", "slot-b", "--agent", "agent-slot-b",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--root", str(root)],
        slice_slot="slot-a",
    )
    assert result.returncode == 3, result.stdout + result.stderr
    assert "relay proof refused" in result.stderr
    assert _slot_row(root, "slot-b")["heartbeat_at"] == before_b


def test_write_handoff_relays_rust(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    source = tmp_path / "notes.txt"
    source.write_text("rust relay notes\n")
    result = _shim_rust(
        root,
        ["write-handoff", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--from-file", str(source), "--root", str(root)],
    )
    assert result.returncode == 0, result.stdout + result.stderr
    sidecars = list((root / "worktrees").glob("HANDOFF.*.json"))
    assert len(sidecars) == 1
    payload = json.loads(sidecars[0].read_text())
    assert payload["contents_utf8"] == "rust relay notes\n"
    assert payload["source_path"] == str(source.resolve())
    assert shutil.which("systemd-run") is not None
