"""Tests for the #3402 recovery drills.

CI runs the drills themselves, in ``repository.minibeads.drills``
against the pinned binary that graph builds. The live case here still
needs ``SUITE10_MB_BIN`` to name a built ``mb``, because this file also
runs in a component suite that builds nothing.
"""

from __future__ import annotations

import ast
import importlib.util
import os
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]


def test_drills_name_every_receipt() -> None:
    text = (REPO_ROOT / "scripts/suite10_drills.py").read_text()
    for name in ("expired holder", "torn event", "outbox replay",
                 "merge conflict", "rollback", "cycle hold", "moved store",
                 "amend widens", "amend narrows"):
        assert name in text


def _drills() -> ModuleType:
    """The drill script as a module, so the test asks the same probes the
    drills ask about what this host can run."""
    spec = importlib.util.spec_from_file_location(
        "suite10_drills", REPO_ROOT / "scripts/suite10_drills.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_the_receipt_total_matches_the_script() -> None:
    """Every drill prints a receipt or a skip, and the total is what the live
    test holds the output to, so it can't drift from the script."""
    text = (REPO_ROOT / "scripts/suite10_drills.py").read_text()
    drills = _drills()
    assert text.count("self.receipt(") == drills.RECEIPTS
    for name in drills.SKIPPABLE:
        assert f"def {name}(" in text, name
    assert set(drills.host_skips()) <= set(drills.SKIPPABLE)


def test_every_drill_that_prints_a_receipt_is_run() -> None:
    """The receipt total counts `self.receipt(` calls, so a drill that is
    written but left out of `run_all` would still be counted. Hold the two to
    each other: the methods that print a receipt are exactly the ones
    `run_all` calls, and the amend and cycle drills are among them."""
    tree = ast.parse((REPO_ROOT / "scripts/suite10_drills.py").read_text())
    drill = next(node for node in tree.body
                 if isinstance(node, ast.ClassDef) and node.name == "Drill")
    methods = {node.name: node for node in drill.body
               if isinstance(node, ast.FunctionDef)}

    def self_calls(function: ast.FunctionDef) -> set[str]:
        return {node.func.attr for node in ast.walk(function)
                if isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name)
                and node.func.value.id == "self"}

    def self_refs(function: ast.FunctionDef) -> set[str]:
        return {node.attr for node in ast.walk(function)
                if isinstance(node, ast.Attribute)
                and isinstance(node.value, ast.Name)
                and node.value.id == "self"}

    printing = {name for name, function in methods.items()
                if "receipt" in self_calls(function)}
    assert {"amend_widens", "amend_narrows", "cycle_hold"} <= printing
    run = self_refs(methods["run_all"]) & set(methods)
    assert printing <= run, sorted(printing - run)


def test_a_host_without_strace_skips_by_name_and_says_so(
        monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """The case the live test's total exists for: three drills need `strace`,
    and a host without it must report three named skips rather than fail a
    count that assumed it."""
    drills = _drills()
    monkeypatch.setattr(drills, "have_strace", lambda: False)
    drills.host_skips.cache_clear()
    try:
        assert drills.host_skips() == drills.SKIPPABLE
        drill = drills.Drill(Path("/no/such/mb"), tmp_path)
        drill.interrupted_recycle()
        drill.pid_namespace()
        drill.masked_proc_namespace()
    finally:
        drills.host_skips.cache_clear()
    out = capsys.readouterr().out
    assert drill.skipped == list(drills.SKIPPABLE)
    assert out.count(": SKIPPED — ") == len(drills.SKIPPABLE)
    assert "PASS" not in out
    assert drill.passed == 0


def test_pull_merges_a_journal_the_way_git_does(tmp_path: Path) -> None:
    """The cycle drill's merge: a file only one side has crosses over, files
    both have must agree, and a difference is a conflict, not a winner."""
    drills = _drills()
    drill = drills.Drill(Path("/no/such/mb"), tmp_path)

    def store(name: str, files: dict[str, str]) -> Path:
        root = tmp_path / name / ".minibeads"
        for rel, body in files.items():
            path = root / "assignments" / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(body)
        return root

    ours = store("ours", {"records/x/events/e1.json": "one",
                          "claims/x.json": "claim"})
    theirs = store("theirs", {"records/x/events/e1.json": "one",
                              "records/y/events/e2.json": "two"})
    drill.pull(theirs, ours)
    assert (ours / "assignments/records/y/events/e2.json").read_text() == "two"
    assert not (theirs / "assignments/claims/x.json").exists(), \
        "pull moved a file the wrong way"
    drill.pull(ours, theirs)
    assert drill.journal(ours) == drill.journal(theirs)
    assert set(drill.journal(ours)) == {"records/x/events/e1.json",
                                        "records/y/events/e2.json",
                                        "claims/x.json"}
    (theirs / "assignments/records/x/events/e1.json").write_text("other")
    with pytest.raises(AssertionError, match="differs between the stores"):
        drill.pull(theirs, ours)


@pytest.mark.skipif(not os.environ.get("SUITE10_MB_BIN"),
                    reason="SUITE10_MB_BIN doesn't name a built mb")
def test_drills_live(tmp_path: Path) -> None:
    drills = _drills()
    proc = subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts/suite10_drills.py"),
         "--mb", os.environ["SUITE10_MB_BIN"], "--root", str(tmp_path / "d")],
        capture_output=True, text=True)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    lines = proc.stdout.splitlines()
    passed = [line for line in lines if ": PASS — " in line]
    skipped = [line.split(":", 1)[0] for line in lines
               if ": SKIPPED — " in line]
    # A drill the host can run is never skipped, and one it can't is skipped
    # by name, so a missing tool is reported as a skip rather than failing a
    # count that assumed every tool: passes plus skips is every receipt.
    assert sorted(skipped) == sorted(drills.host_skips()), proc.stdout
    assert len(passed) + len(skipped) == drills.RECEIPTS, proc.stdout
    # None of these drills needs a tool the host might lack, so each passes
    # everywhere instead of being skipped by name.
    for name in ("amend widens the bound", "amend narrows the bound",
                 "cycle hold"):
        assert any(line.startswith(f"{name}: PASS — ") for line in passed), \
            proc.stdout
    assert lines[-1].startswith(f"drills: {len(passed)} passed, "
                                f"{len(skipped)} skipped"), lines[-1]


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
