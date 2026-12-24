"""Tests for the #3402 recovery drills.

CI runs the drills themselves, in ``repository.minibeads.drills``
against the pinned binary that graph builds. The live case here still
needs ``SUITE10_MB_BIN`` to name a built ``mb``, because this file also
runs in a component suite that builds nothing.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]


def test_drills_name_every_receipt() -> None:
    text = (REPO_ROOT / "scripts/suite10_drills.py").read_text()
    for name in ("expired holder", "torn event", "outbox replay",
                 "merge conflict", "rollback", "moved store"):
        assert name in text


@pytest.mark.skipif(not os.environ.get("SUITE10_MB_BIN"),
                    reason="SUITE10_MB_BIN doesn't name a built mb")
def test_drills_live(tmp_path: Path) -> None:
    proc = subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts/suite10_drills.py"),
         "--mb", os.environ["SUITE10_MB_BIN"], "--root", str(tmp_path / "d")],
        capture_output=True, text=True)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert proc.stdout.count("PASS") == 6


def test_the_graph_runs_the_drills_against_the_pinned_mb() -> None:
    from dagrun.io import dag_from_path

    steps = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    drills = steps["repository.minibeads.drills"]
    assert drills.cmd == ("python3 scripts/suite10_drills.py --mb "
                          "rs/target/validation-adapters/minibeads/release/mb")
    assert drills.deps == ["repository.minibeads.build-mb"]
    assert [(d.step, d.artifact) for d in drills.artifact_deps] == [
        ("repository.minibeads.build-mb", "minibeads-mb")]
    # One binary, built once: the drills and the layer eval share it rather
    # than each paying for a release build of the same pin.
    assert steps["repository.minibeads.layer-eval"].deps == drills.deps
