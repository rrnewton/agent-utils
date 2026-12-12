"""Differential: wrkslotsd slot-blockers against the Python collector (#2945)."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_slot_blockers import _blockers, _finish, _fixture, _git, _retire_owner

pytestmark = pytest.mark.ordinary_environment(
    reason="slot-blockers runs the live slot-use census over /proc (#2945)"
)


def _blockers_rust(root: Path, *, compat: bool = False) -> dict[str, object]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    argv = (
        # #3004: agentctl's exact Python spelling, leading global and all.
        [str(rust_wrkslotsd()), "--project-root", str(root),
         "slot-blockers", "slot-a", "--json"]
        if compat
        else [str(rust_wrkslotsd()), "slot-blockers", "slot-a", "--json",
              "--root", str(root)]
    )
    result = subprocess.run(
        argv,
        cwd=root, capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    document: dict[str, object] = json.loads(result.stdout)
    return document


def _kinds(document: dict[str, object]) -> list[str]:
    blockers = document["blockers"]
    assert isinstance(blockers, list)
    return sorted(str(item["kind"]) for item in blockers if isinstance(item, dict))


def test_blocker_kinds_match_no_handoff(tmp_path: Path) -> None:
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    assert _kinds(_blockers_rust(root)) == _kinds(_blockers(root)) == ["no-handoff"]


def test_python_spelling_routes_to_the_native_command(tmp_path: Path) -> None:
    # #3004: the pycompat row, end to end on a fixture registry (the
    # handler's fixture-only guard still governs a live one). Same
    # document as the native spelling, same kinds as Python.
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    compat = _blockers_rust(root, compat=True)
    assert compat == _blockers_rust(root)
    assert _kinds(compat) == _kinds(_blockers(root)) == ["no-handoff"]


def test_blocker_kinds_match_dirty(tmp_path: Path) -> None:
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    (root / "worktrees" / "slot-a" / "repo" / "scratch.txt").write_text("dirty\n")
    assert _kinds(_blockers_rust(root)) == _kinds(_blockers(root))


def test_blocker_kinds_match_removable(tmp_path: Path) -> None:
    root, owner_proc, owner_pid, control = _fixture(tmp_path)
    _finish(root, owner_pid, control)
    _retire_owner(owner_proc)
    rust = _blockers_rust(root)
    assert rust["removable"] is True, rust
    assert _kinds(rust) == _kinds(_blockers(root)) == []


def test_blocker_kinds_match_unpushed(tmp_path: Path) -> None:
    root, owner_proc, owner_pid, control = _fixture(tmp_path)
    _finish(root, owner_pid, control)
    _retire_owner(owner_proc)
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / "file.txt").write_text("two\n")
    _git(checkout, "add", "file.txt")
    _git(checkout, "commit", "-q", "-m", "two")
    assert _kinds(_blockers_rust(root)) == _kinds(_blockers(root))
    assert "unpushed-commits" in _kinds(_blockers_rust(root))
