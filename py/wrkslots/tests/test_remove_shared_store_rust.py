"""Differential: wrkslotsd remove leaves a foreign parent store stable (#2948).

The Rust edition refuses dirty salvage, so this covers its write
surface: the fetch (packs + tracking refs) during a clean published
removal whose parent repository is embedded in another slot.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_remove_shared_store import _fixture, _git, _store_snapshot

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2948)"
)


def test_rust_remove_leaves_embedded_parent_store_byte_stable(tmp_path: Path) -> None:
    root, parent = _fixture(tmp_path)
    # Clean the checkout: the Rust edition salvages published clean
    # checkouts and refuses dirty ones explicitly.
    checkout = root / "worktrees" / "slot-x" / "repo"
    (checkout / "file.txt").write_text("one\n")
    # Publish the slot branch so the checkout is contained.
    _git(checkout, "push", "-q", "origin", "suite/slot-x")
    # Advance the remote after the push so remove's fetch transfers objects.
    (parent / "file.txt").write_text("three\n")
    _git(parent, "add", "file.txt")
    _git(parent, "commit", "-q", "-m", "three")
    _git(parent, "push", "-q", "origin", "main")
    before = _store_snapshot(parent)
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    result = subprocess.run(
        [str(rust_wrkslotsd()), "remove", "slot-x",
         "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
         "--root", str(root)],
        cwd=root, capture_output=True, text=True, check=False, timeout=600, env=env,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    after = _store_snapshot(parent)
    assert after == before, (
        "embedded parent store changed during another slot's removal: "
        f"added={sorted(set(after) - set(before))} "
        f"changed={sorted(k for k in before if before.get(k) != after.get(k))}"
    )
    document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    assert document["slots"] == []
