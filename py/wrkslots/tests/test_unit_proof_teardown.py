"""Unit-proof teardown of validate slots (owner directive 2026-11-27).

Hermetic: no root, no real cgroup, no real mount.  The kernel-facing steps
are exercised against fake ``cgroup.events`` files and fake ``/proc`` trees;
the integration tests drive ``_validate_subvolume_delete_first`` with the
same stubs the #1746 tests use, so every named result is pinned with the
exact refusal prefix consumers match on.
"""

from __future__ import annotations

import argparse
import ast
import contextlib
import contextvars
import errno
import inspect
import json
import os
import select
import signal
import subprocess
import sys
import threading
import time
import types
from pathlib import Path
from typing import cast

import pytest

from wrkslots import cli as wrkslots
from wrkslots import slotimage, supervise, unitproof, worktreesimage
from wrkslots.tests import test_lifecycle as t

# ------------------------------------------------------------------ names


def test_result_names_are_a_stable_interface() -> None:
    # Consumers (a validation launcher, the sweep, operators) match on these
    # exact strings: renaming one is an interface break.  Add, never rename.
    assert unitproof.RESULT_NAMES == (
        "retired",
        "cgroup-not-empty",
        "checkout-in-use-through-host-path",
        "checkout-mounted-in-another-namespace",
        "namespace-scan-incomplete",
        "namespace-unreadable",
        "delete-timeout",
        "delete-refused",
        "slot-not-unit-proof-placed",
        "teardown-stuck",
        "refused-before-proof",
        "outside-proof-retained",
        "kill-timeout",  # #2392 seat B6 (new names, appended)
        "unmount-timeout",
        "slice-has-child-slices",  # #2392 cold review SHOULD4 (appended)
    )
    assert unitproof.SLICE_ABSENT_NOTE == "slice-absent: kill skipped"
    assert unitproof.NOT_PLACED not in unitproof.SWEEPABLE_RESULTS
    assert unitproof.RETIRED not in unitproof.SWEEPABLE_RESULTS
    assert unitproof.SLICE_HAS_CHILD_SLICES not in unitproof.SWEEPABLE_RESULTS


# --------------------------------------------------------- step 1: the slice


def test_slice_path_is_derived_by_systemd_dash_nesting() -> None:
    assert unitproof.slice_relative_path("validate-a-b.slice") == Path(
        "validate.slice/validate-a.slice/validate-a-b.slice"
    )
    root = Path("/cg")
    assert unitproof.slice_cgroup_dir("validate-x.slice", uid=7, cgroup_root=root) == (
        root / "user.slice/user-7.slice/user@7.service/validate.slice/validate-x.slice"
    )
    with pytest.raises(unitproof.UnitProofError) as excinfo:
        unitproof.slice_relative_path("../escape.slice")
    assert excinfo.value.result == unitproof.NOT_PLACED


def _fake_cgroup(tmp_path: Path, populated: str) -> Path:
    cgroup = tmp_path / "validate-slot01.slice"
    cgroup.mkdir()
    (cgroup / "cgroup.events").write_text(f"populated {populated}\nfrozen 0\n", encoding="ascii")
    (cgroup / "cgroup.procs").write_text("", encoding="ascii")
    return cgroup


def test_absent_slice_is_reported_and_not_an_error(tmp_path: Path) -> None:
    result = unitproof.kill_and_wait_empty(tmp_path / "missing.slice", unified=True)
    assert result.state == "absent"


def test_absent_slice_proves_nothing_without_unified_cgroup2(tmp_path: Path) -> None:
    with pytest.raises(unitproof.UnitProofError) as excinfo:
        unitproof.kill_and_wait_empty(tmp_path / "missing.slice", unified=False)
    assert excinfo.value.result == unitproof.CGROUP_NOT_EMPTY


def test_empty_slice_is_not_killed(tmp_path: Path) -> None:
    cgroup = _fake_cgroup(tmp_path, "0")
    result = unitproof.kill_and_wait_empty(cgroup, unified=True)
    assert result.state == "empty"
    assert not (cgroup / "cgroup.kill").exists()


def test_populated_slice_is_killed_then_waited_until_empty(tmp_path: Path) -> None:
    cgroup = _fake_cgroup(tmp_path, "1")

    def empty_later() -> None:
        # The "kernel" empties the cgroup once cgroup.kill was written.
        for _ in range(400):
            if (cgroup / "cgroup.kill").exists():
                (cgroup / "cgroup.events").write_text("populated 0\n", encoding="ascii")
                return
            time.sleep(0.01)

    helper = threading.Thread(target=empty_later)
    helper.start()
    result = unitproof.kill_and_wait_empty(cgroup, unified=True, backstop_seconds=0.05)
    helper.join()
    assert result.state == "killed"
    assert (cgroup / "cgroup.kill").read_text(encoding="ascii") == "1"


def test_removed_slice_counts_as_empty(tmp_path: Path) -> None:
    cgroup = _fake_cgroup(tmp_path, "1")

    def remove_later() -> None:
        for _ in range(400):
            if (cgroup / "cgroup.kill").exists():
                for name in ("cgroup.events", "cgroup.procs", "cgroup.kill"):
                    (cgroup / name).unlink()
                cgroup.rmdir()
                return
            time.sleep(0.01)

    helper = threading.Thread(target=remove_later)
    helper.start()
    result = unitproof.kill_and_wait_empty(cgroup, unified=True, backstop_seconds=0.05)
    helper.join()
    assert result.state == "killed"


def test_slice_still_populated_after_the_bound_is_cgroup_not_empty(tmp_path: Path) -> None:
    cgroup = _fake_cgroup(tmp_path, "1")
    (cgroup / "cgroup.procs").write_text(f"{os.getpid()}\n", encoding="ascii")
    ticks = iter(float(n) for n in range(1000))
    with pytest.raises(unitproof.UnitProofError) as excinfo:
        unitproof.kill_and_wait_empty(
            cgroup, unified=True, bound_seconds=3, backstop_seconds=0.001,
            clock=lambda: next(ticks),
        )
    assert excinfo.value.result == unitproof.CGROUP_NOT_EMPTY
    assert f"{os.getpid()}:" in excinfo.value.detail  # remaining tasks are listed


# --------------------------------- the slice nests other slices (#2392 cold review SHOULD4)


def _fake_slice(tmp_path: Path, slice_name: str, *, uid: int = 7) -> Path:
    cgroup = unitproof.slice_cgroup_dir(slice_name, uid=uid, cgroup_root=tmp_path)
    cgroup.mkdir(parents=True)
    (cgroup / "cgroup.events").write_text("populated 1\nfrozen 0\n", encoding="ascii")
    return cgroup


def test_nesting_slots_are_exactly_the_dash_extensions_of_the_name() -> None:
    others = ["fresh-1", "fresh-2-a", "fresh2", "freshx-1", "fresh", "validate-x", "other"]
    assert unitproof.nesting_slots("fresh", others) == ["fresh-1", "fresh-2-a"]
    assert unitproof.nesting_slots("validate", others) == ["validate-x"]
    assert unitproof.nesting_slots("fresh-1", others) == []
    # The path systemd uses: validate-fresh-1.slice sits under validate-fresh.slice.
    assert unitproof.slice_relative_path("validate-fresh-1.slice") == Path(
        "validate.slice/validate-fresh.slice/validate-fresh-1.slice"
    )


def test_kill_refuses_a_slice_that_holds_child_slices_and_writes_no_kill(tmp_path: Path) -> None:
    """A populated slice with a child slice cgroup (another slot's validation below it)
    is never killed: cgroup.kill is not written, the result is named."""

    cgroup = _fake_slice(tmp_path, "validate-fresh.slice")
    (cgroup / "validate-fresh-1.slice").mkdir()
    with pytest.raises(unitproof.UnitProofError) as excinfo:
        unitproof.kill_and_wait_empty(cgroup, unified=True)
    assert excinfo.value.result == unitproof.SLICE_HAS_CHILD_SLICES
    assert "validate-fresh-1.slice" in excinfo.value.detail
    assert not (cgroup / "cgroup.kill").exists()  # nothing was killed


@pytest.mark.parametrize(
    ("slot", "others", "refused"),
    [
        ("fresh", ["fresh-1", "other"], True),  # owns validate-fresh-1.slice
        ("validate", ["validate-x"], True),  # the slot named exactly 'validate'
        ("validate", ["fresh-1"], False),  # no slice nests under validate-validate.slice
        ("fresh-1", ["fresh", "fresh-2"], False),  # siblings and the parent are not below
    ],
)
def test_kill_step_refuses_a_slot_whose_slice_is_the_parent_of_an_active_slots_slice(
    tmp_path: Path, slot: str, others: list[str], refused: bool
) -> None:
    """Static, from the registry's names, before any cgroup is touched: an active validate
    slot whose name extends this one by a dash runs under this slot's slice."""

    report: dict[str, object] = {}
    if refused:
        with pytest.raises(unitproof.UnitProofError) as excinfo:
            wrkslots._unit_proof_kill_step(
                slot, report, cgroup_root=tmp_path, uid=7, unified=True, other_validate_slots=others
            )
        assert excinfo.value.result == unitproof.SLICE_HAS_CHILD_SLICES
        assert "kill" not in report
        assert not any(tmp_path.rglob("cgroup.kill"))
    else:
        wrkslots._unit_proof_kill_step(
            slot, report, cgroup_root=tmp_path, uid=7, unified=True, other_validate_slots=others
        )
        assert report["kill"] == unitproof.SLICE_ABSENT_NOTE


def test_kill_step_records_slice_absent_and_lets_the_proof_continue(tmp_path: Path) -> None:
    report: dict[str, object] = {}
    wrkslots._unit_proof_kill_step("slot01", report, cgroup_root=tmp_path, uid=7, unified=True)
    assert report["slice"] == "validate-slot01.slice"
    assert report["kill"] == unitproof.SLICE_ABSENT_NOTE


# ------------------------------------------------ no namespace pass (#2392)


def test_there_is_no_namespace_pass_and_no_unreadable_namespace_flag() -> None:
    """#2392 (the lead, 2026-11-28 5:13 PM ET, under the owner's no-/proc-scans
    direction): the one namespace pass and its operator acceptance flag are gone. The
    persisted policy keeps an always-empty accept_unreadable, and a non-empty one
    refuses."""

    for name in ("scan_namespaces_for_mount", "namespace_scan_problem", "NamespaceScan",
                 "ACCEPTABLE_UNREADABLE_ROLES", "unreadable_acceptance"):
        assert not hasattr(unitproof, name), name
    assert not hasattr(wrkslots, "_supervised_scan")
    assert "scan" not in supervise.OPERATIONS
    with pytest.raises(SystemExit):
        wrkslots._build_parser().parse_args(
            ["remove", "s1", "--validate-complete", "--unit-proof",
             "--accept-unreadable-namespace", "systemd", "--coordinator-pid", "1",
             "--expected-generation", "1"]
        )
    policy = cast("dict[str, object]", wrkslots._with_removal_policy({})["x"])["removal_policy"]
    assert policy == {"policy": "unit-proof", "accept_unreadable": []}
    with pytest.raises(wrkslots.Refusal, match="invalid x.removal_policy"):
        wrkslots._journal_removal_policy(
            Path("FINISH.x.journal"),
            {"x": {"removal_policy": {"policy": "unit-proof", "accept_unreadable": ["systemd"]}}},
        )


# ------------------------------------------- integration: the delete step


def _context(report: dict[str, object]) -> wrkslots._PrivateCleanupContext:
    return cast(
        wrkslots._PrivateCleanupContext,
        types.SimpleNamespace(unit_proof=True, unit_proof_report=report),
    )


def _unit_proof_stubs(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    *,
    busy: bool = False,
    delete_error: str | None = None,
) -> tuple[dict[str, object], list[str]]:
    state, calls = t._stub_subvolume_finish(monkeypatch, tmp_path)
    fenced = cast(Path, state["fenced"])
    hidden = tmp_path / "hidden-subvolume-tree"
    mounted = {"yes": True}
    # The stub configuration has no registry; no other validate slot is active.
    monkeypatch.setattr(wrkslots, "_active_validate_slot_names", lambda _config: [])

    def unmount_once(_path: Path) -> list[Path]:
        calls.append("unmount-once")
        if busy:
            raise worktreesimage.WorktreesImageBusy(f"umount {fenced}: target is busy")
        (fenced / "checkout").rename(hidden)
        mounted["yes"] = False
        return [fenced]

    def identity(path: Path) -> tuple[str, str] | None:
        if path == fenced:
            return ("0:83", "/slot01") if mounted["yes"] else None
        return ("0:83", "/")

    # Real bind records name one subvolume directly under the image root.
    monkeypatch.setattr(
        worktreesimage,
        "load_bind_records",
        lambda *_a: {"slot01": worktreesimage.BindRecord("slot01")},
    )
    monkeypatch.setattr(worktreesimage, "unmount_bind_once", unmount_once)
    monkeypatch.setattr(worktreesimage, "bind_identity", identity)
    monkeypatch.setattr(
        worktreesimage, "umount_point", lambda *_a: calls.append("ordinary-umount")
    )
    monkeypatch.setattr(worktreesimage, "qgroup_referenced_bytes", lambda *_a, **_k: 4096)
    if delete_error is not None:
        def failing_delete(_path: Path) -> None:
            calls.append("delete-subvolume")
            raise worktreesimage.WorktreesImageError(delete_error)

        monkeypatch.setattr(worktreesimage, "delete_slot_subvolume", failing_delete)
    return state, calls


def _run(state: dict[str, object], tmp_path: Path, report: dict[str, object]) -> bool:
    return wrkslots._validate_subvolume_delete_first(
        cast(wrkslots.Config, state["config"]),
        cast(wrkslots.ActiveRecord, state["record"]),
        cast("dict[str, object]", state["journal"]),
        cast(wrkslots._GitVcs, state["vcs"]),
        fenced_slot=cast(Path, state["fenced"]),
        moved_checkouts=[cast(wrkslots.Checkout, state["checkout"])],
        moved_paths={"main": cast(Path, state["fenced"]) / "checkout"},
        removed=set(),
        removing=set(),
        journal_path=tmp_path / "journal.json",
        registration_probe=False,
        unit_proof=_context(report),
    )


def test_unit_proof_retires_with_one_unmount_and_one_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 (the lead, 2026-11-28 5:13 PM ET): one plain unmount, then the delete;
    no namespace pass in between."""

    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    order = [c for c in calls if c.split()[0] in {"unmount-once", "delete-subvolume"}]
    assert [c.split()[0] for c in order] == ["unmount-once", "delete-subvolume"]
    assert "namespace_scan" not in report
    assert "ordinary-umount" not in calls  # never the retrying unmount
    assert "cache-walk" not in calls and "remove-worktree" not in calls
    assert report["referenced_bytes"] == 4096
    assert "sudo -n btrfs subvolume delete" in str(report["delete"])
    assert isinstance(report["delete_seconds"], float)
    assert isinstance(report["unmount_seconds"], float)


def test_unit_proof_subvolume_delete_is_the_only_deleter(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2392 (seat F1/F2, the lead D3/C10): after the whole-subvolume delete the
    unit-proof path runs no `git worktree prune` (repository-wide) and deletes no
    branch; the registration and the branch stay and are reported pending."""

    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    fenced = cast(Path, state["fenced"])
    vcs = state["vcs"]
    monkeypatch.setattr(
        type(vcs), "listed_worktrees", lambda _self, _repo: {(fenced / "checkout").absolute()}
    )
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    assert not [c for c in calls if "prune" in c], calls
    assert not [c for c in calls if c.startswith("delete-branch")], calls
    assert report["registration_pending"] == 1 and report["branch_pending"] == 1
    err = capsys.readouterr().err
    assert f"registration-pending: {tmp_path / 'repo'} {fenced / 'checkout'}" in err
    assert "branch-pending:" in err and "validate/slot01" in err
    line = wrkslots._unit_proof_line({"slot": "slot01", "result": "retired", **report})
    # This stub VCS cannot locate an administrative directory, so nothing is
    # retired and the registration is reported pending.
    assert "registration_pending=1 registration_removed=0 branch_pending=1" in line


def test_unit_proof_keeps_the_state_home(tmp_path: Path) -> None:
    """#2392 (seat F1): the post-removal state-home rmtree never runs on the
    unit-proof path (the source pins it to the non-unit-proof branch)."""

    import inspect

    source = inspect.getsource(wrkslots._finish_removal_tail)
    keep = source.index("unit_proof_cleanup.unit_proof")
    reclaim = source.index("_reclaim_slot_state_home(")
    assert keep < reclaim
    assert source[keep:reclaim].count("else:") == 1


def test_unit_proof_ebusy_refuses_by_name_and_deletes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path, busy=True)
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith("checkout-in-use-through-host-path: ")
    assert not any(c.startswith("delete-subvolume") for c in calls)
    assert "rebind" not in calls  # still mounted: nothing to re-establish


@pytest.mark.parametrize(
    ("error", "name"),
    [
        ("sudo -n btrfs subvolume delete x timed out after 120s", "delete-timeout"),
        ("sudo -n btrfs subvolume delete x failed: Operation not permitted", "delete-refused"),
    ],
)
def test_unit_proof_delete_failures_are_named(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error: str, name: str
) -> None:
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path, delete_error=error)
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith(f"{name}: ")
    assert "rebind" in calls


@pytest.mark.parametrize(
    "placement", ["slot-image", "no-bind", "direct", "shared-or-embedded-submodule"]
)
def test_unit_proof_never_falls_back_to_a_file_by_file_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, placement: str
) -> None:
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    if placement == "slot-image":
        monkeypatch.setattr(wrkslots, "_slot_image_at", lambda *_a: Path("/img"))
    elif placement == "no-bind":
        monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", lambda *_a: None)
    elif placement == "direct":
        monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", lambda *_a: None)
        state["config"] = types.SimpleNamespace(
            control=tmp_path / "control", worktrees_image=types.SimpleNamespace(direct=True)
        )
        monkeypatch.setattr(worktreesimage, "is_subvolume", lambda *_a: True)
    else:
        # #2392 (reviews of 2026-11-28): a PRIVATE submodule is taken; a
        # shared, embedded or unclassifiable one still refuses here (the
        # classification itself is tested on real Git below).
        monkeypatch.setattr(
            wrkslots, "_unit_proof_submodules",
            lambda _v, _p: ([], ["submodule sub has shared admin (a linked worktree of /m)"]),
        )
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith("slot-not-unit-proof-placed: ")
    assert calls == []  # nothing unmounted, walked or deleted


# ----------------------------------------------------- call-site contract


def _callers(source: str, attribute: str) -> set[str]:
    tree = ast.parse(source)
    found: set[str] = set()

    def visit(node: ast.AST, owner: str) -> None:
        for child in ast.iter_child_nodes(node):
            name = owner
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = child.name
            if isinstance(child, ast.Call) and (
                (isinstance(child.func, ast.Attribute) and child.func.attr == attribute)
                or (isinstance(child.func, ast.Name) and child.func.id == attribute)
            ):
                found.add(owner)
            visit(child, name)

    visit(tree, "<module>")
    return found


def test_call_sites_of_the_unit_proof_primitives_are_pinned() -> None:
    source = Path(wrkslots.__file__).read_text(encoding="utf-8")
    # The unit-proof unmount runs only inside the delete step; nothing else may
    # call it. (#2392: there is no namespace pass any more.)
    assert _callers(source, "unmount_bind_once") == {"_validate_subvolume_delete_first"}
    # #2392 seat B6: the kill goes through its supervised form (a killable child
    # inside a unit-proof scope), whose only caller is the kill step.
    assert _callers(source, "kill_and_wait_empty") == {"_unit_proof_kill_step"}
    assert _callers(source, "_supervised_kill") == {"_unit_proof_kill_step"}
    # The O(1) subvolume delete: a new caller must be added here on purpose.
    # _remove_slot_directory is the pre-existing agent/whole-slot path; the
    # unit-proof mode reaches the delete only through the subvolume-first step.
    assert _callers(source, "delete_slot_subvolume") == {
        "_validate_subvolume_delete_first",
        "_remove_slot_directory",
    }


# ------------------------------------------------------------- the sweep


@pytest.fixture(autouse=True)
def _private_state_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "xdg-state"))


def test_teardown_state_counts_sweep_failures_and_clears_on_retire(tmp_path: Path) -> None:
    control = tmp_path / "control"
    control.mkdir()
    first = unitproof.record_teardown_result(control, "s1", 1, "cgroup-not-empty", "d")
    assert first is not None and first["attempts"] == 0  # the launcher's own try
    for expected in (1, 2, 3):
        state = unitproof.record_teardown_result(
            control, "s1", 1, "delete-timeout", "d", swept=True
        )
        assert state is not None and state["attempts"] == expected
    due, stuck = unitproof.sweep_candidates(unitproof.list_teardown_states(control))
    assert due == [] and [s["slot"] for s in stuck] == ["s1"]
    unitproof.record_teardown_result(control, "s1", 1, "retired", "")
    assert unitproof.list_teardown_states(control) == []
    # Nothing in the control directory (pinned readers would see an unknown
    # slot directory); the results live host-locally in their own subdirectory.
    assert os.listdir(control) == []
    directory = unitproof.teardown_state_dir(control)
    assert directory.parent == tmp_path / "xdg-state" / "wrkslots" / "validate-teardowns"


def test_sweep_reattempts_due_slots_and_reports_stuck(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    unitproof.record_teardown_result(control, "due", 4, "checkout-in-use-through-host-path", "x")
    unitproof.record_teardown_result(control, "gone", 2, "cgroup-not-empty", "x")
    unitproof.record_teardown_result(control, "placed", 1, "slot-not-unit-proof-placed", "x")
    for _ in range(3):
        unitproof.record_teardown_result(control, "stuck", 1, "delete-timeout", "x", swept=True)
    config = types.SimpleNamespace(control=control, machine="m1")
    monkeypatch.setattr(wrkslots, "_load_config", lambda *_a, **_k: config)
    monkeypatch.setattr(
        wrkslots,
        "_load_active_snapshot",
        lambda _c: types.SimpleNamespace(
            slots=[
                types.SimpleNamespace(slot="due", generation=4, machine="m1"),
                types.SimpleNamespace(slot="stuck", generation=1, machine="m1"),
            ]
        ),
    )
    seen: list[tuple[str, int, bool, bool, bool]] = []
    outcomes = iter(["refuse", "retire"])

    def fake_remove(item: object, *, emit: bool) -> int:
        args = cast(types.SimpleNamespace, item)
        seen.append(
            (args.slot, args.expected_generation, args.unit_proof, args.validate_complete,
             args.unit_proof_swept)
        )
        if next(outcomes) == "refuse":
            unitproof.record_teardown_result(
                control, args.slot, args.expected_generation,
                "checkout-in-use-through-host-path", "busy", swept=args.unit_proof_swept,
            )
            raise wrkslots.Refusal("checkout-in-use-through-host-path: busy")
        unitproof.record_teardown_result(control, args.slot, args.expected_generation, "retired", "")
        return 0

    monkeypatch.setattr(wrkslots, "_cmd_remove", fake_remove)
    argv = ["sweep-validate-teardowns", "--coordinator-pid", str(os.getpid()), "--format", "json"]
    assert wrkslots.main(argv) == 1
    first = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in first["rows"]}
    assert rows["stuck"]["result"] == "teardown-stuck"
    assert rows["gone"]["result"] == "row-gone"
    assert rows["due"]["result"] == "checkout-in-use-through-host-path"
    assert rows["due"]["attempts"] == 1
    assert "placed" not in rows  # never swept
    assert seen == [("due", 4, True, True, True)]
    assert wrkslots.main(argv) == 0
    second = json.loads(capsys.readouterr().out)
    assert {row["slot"]: row["result"] for row in second["rows"]} == {
        "stuck": "teardown-stuck", "due": "retired",
    }
    assert unitproof.load_teardown_state(control, "due") is None


def test_unit_proof_flag_is_refused_outside_validation_removal() -> None:
    args = types.SimpleNamespace(unit_proof=True, validate_complete=False, validation_proof_manifest=None)
    with pytest.raises(wrkslots.Refusal, match="--unit-proof applies only to validation removal"):
        wrkslots._cmd_remove(cast(argparse.Namespace, args))


def test_result_line_names_the_result_and_each_step() -> None:
    line = wrkslots._unit_proof_line(
        {
            "slot": "s1", "result": "retired", "kill": unitproof.SLICE_ABSENT_NOTE,
            "kill_wait_seconds": 0.0, "unmount_seconds": 0.02,
            "delete_seconds": 0.1, "referenced_bytes": 10, "remove_seconds": 2.5,
        }
    )
    assert line.startswith("unit-proof slot=s1 result=retired ")
    assert 'kill="slice-absent: kill skipped"' in line
    assert "delete_s=0.1" in line and "namespaces=" not in line and "scan_s=" not in line
    assert wrkslots._unit_proof_result_name("cgroup-not-empty: x") == "cgroup-not-empty"
    assert wrkslots._unit_proof_result_name("namespace-unreadable:spy: x") == "namespace-unreadable"
    assert wrkslots._unit_proof_result_name("lock busy") == "refused-before-proof"


def test_sweep_human_lines_carry_the_result_and_a_timestamp(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    unitproof.record_teardown_result(control, "gone", 2, "cgroup-not-empty", "x")
    config = types.SimpleNamespace(control=control, machine="m1")
    monkeypatch.setattr(wrkslots, "_load_config", lambda *_a, **_k: config)
    monkeypatch.setattr(
        wrkslots, "_load_active_snapshot", lambda _c: types.SimpleNamespace(slots=[])
    )
    argv = ["sweep-validate-teardowns", "--coordinator-pid", str(os.getpid())]
    assert wrkslots.main(argv) == 0
    out = capsys.readouterr().out
    assert out.startswith("sweep slot=gone result=row-gone at=20")
    assert wrkslots.main(argv) == 0
    assert capsys.readouterr().out == "sweep-validate-teardowns: nothing due\n"


# ------------------------------------------------ review fixes F3-F7 (#2392)


def test_f3_unit_proof_fence_uses_one_unmount_and_names_ebusy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls: list[str] = []
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"s1": worktreesimage.BindRecord("s1")}
    )

    def once(_p: Path) -> list[Path]:
        calls.append("once")
        raise worktreesimage.WorktreesImageBusy("umount x: target is busy")

    monkeypatch.setattr(worktreesimage, "unmount_bind_once", once)
    monkeypatch.setattr(worktreesimage, "unmount_bind", lambda *_a, **_k: calls.append("retrying"))
    with pytest.raises(worktreesimage.WorktreesImageBusy):
        worktreesimage.relocate_bind(tmp_path, tmp_path, "s1", tmp_path / "a", tmp_path / "b", once=True)
    assert calls == ["once"]  # never the retrying, holder-scanning unmount
    # The fence maps it to the named result only in unit-proof mode.
    monkeypatch.setattr(wrkslots, "_slot_image_at", lambda *_a: None)
    monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", lambda *_a: "s1")
    monkeypatch.setattr(wrkslots, "_refresh_owned_mounts", lambda *_a: None)
    monkeypatch.setattr(worktreesimage, "image_mount_dir", lambda *_a: tmp_path)

    def relocate(*_a: object, once: bool = False, **_k: object) -> None:
        raise worktreesimage.WorktreesImageBusy("umount x: target is busy")

    monkeypatch.setattr(worktreesimage, "relocate_bind", relocate)
    config = cast(wrkslots.Config, types.SimpleNamespace(control=tmp_path))
    token = wrkslots._UNIT_PROOF_FENCE.set(True)
    try:
        with pytest.raises(wrkslots._UnitProofFenceBusy):
            wrkslots._rename_slot_path(config, tmp_path / "a", tmp_path / "b")
    finally:
        wrkslots._UNIT_PROOF_FENCE.reset(token)
    with pytest.raises(OSError) as ordinary:
        wrkslots._rename_slot_path(config, tmp_path / "a", tmp_path / "b")
    assert not isinstance(ordinary.value, wrkslots._UnitProofFenceBusy)
    source = Path(wrkslots.__file__).read_text(encoding="utf-8")
    assert "except _UnitProofFenceBusy as exc:\n            raise Refusal(\n                f\"{unitproof.CHECKOUT_IN_USE}:" in source
    assert wrkslots._unit_proof_result_name(
        "checkout-in-use-through-host-path: umount x: target is busy; ..."
    ) in unitproof.SWEEPABLE_RESULTS


def test_f4_remaining_task_listing_is_bounded(tmp_path: Path) -> None:
    cgroup = tmp_path / "cg"
    for index in range(unitproof.REMAINING_TASKS_CGROUPS + 10):
        (cgroup / f"c{index}").mkdir(parents=True)
    listed = unitproof._remaining_tasks(cgroup)
    assert listed[-1] == "(listing stopped at its bound)"
    ticks = iter(float(n) for n in range(0, 1000, 5))
    assert unitproof._remaining_tasks(cgroup, lambda: next(ticks))[-1] == "(listing stopped at its bound)"


def test_f4_qgroup_telemetry_commands_are_bounded(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #2659: the unprivileged rootid read resolves btrfs before it spawns, so
    # give it one outside an empty PATH: the test never depends on the host.
    sbin = tmp_path / "sbin"
    sbin.mkdir()
    (sbin / "btrfs").write_text("#!/bin/sh\nexit 0\n")
    (sbin / "btrfs").chmod(0o755)
    (tmp_path / "empty").mkdir()
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    monkeypatch.setattr(slotimage, "_ADMIN_TOOL_FALLBACK_DIRS", (sbin,))
    seen: list[tuple[list[str], float]] = []

    def fake_bounded(
        command: list[str], *, timeout: float, input: str | None = None
    ) -> subprocess.CompletedProcess[str]:
        del input
        seen.append((list(command), timeout))
        return subprocess.CompletedProcess(command, 0, "5\n", "")

    def unbounded(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("a bounded qgroup command took subprocess.run")

    # A bounded command runs in its own session through
    # ``run_bounded_text`` (#3187), because ``subprocess.run`` kills
    # only the wrapper and then waits without a bound for its pipes.
    # Stubbing the old runner would let the real ``sudo`` spawn, so
    # record the bounded one and trap the fallback outright.  The
    # privileged read is pinned to the host namespace too, since a
    # peer namespace wraps it in ``systemd-run`` instead.
    monkeypatch.setattr(slotimage, "run_bounded_text", fake_bounded)
    monkeypatch.setattr(subprocess, "run", unbounded)
    monkeypatch.setattr(worktreesimage, "_in_host_mount_namespace", lambda: True)
    # Nothing spawns, so the test-run sudo guard has nothing to stop.
    monkeypatch.setattr("wrkslots.worktreesimage.privexec.refusal", lambda *a, **k: None)
    worktreesimage.qgroup_referenced_bytes(Path("/m"), Path("/m/s"), timeout_seconds=10.0)
    assert seen == [
        ([str(sbin / "btrfs"), "inspect-internal", "rootid", "/m/s"], 10.0),
        (["sudo", "-n", "btrfs", "qgroup", "show", "-re", "--raw", "/m"], 10.0),
    ]  # the rootid read included, which had no bound


def test_f6_sweep_counts_failures_that_never_reach_the_teardown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    unitproof.record_teardown_result(control, "due", 4, "checkout-in-use-through-host-path", "x")
    config = types.SimpleNamespace(control=control, machine="m1")
    monkeypatch.setattr(wrkslots, "_load_config", lambda *_a, **_k: config)
    monkeypatch.setattr(
        wrkslots,
        "_load_active_snapshot",
        lambda _c, **_k: types.SimpleNamespace(
            slots=[types.SimpleNamespace(slot="due", generation=4, machine="m1")]
        ),
    )

    def lock_refusal(_item: object, *, emit: bool) -> int:
        raise wrkslots.Refusal("state lock is busy for ACTIVE; retry")

    monkeypatch.setattr(wrkslots, "_cmd_remove", lock_refusal)
    argv = ["sweep-validate-teardowns", "--coordinator-pid", str(os.getpid()), "--format", "json"]
    results = []
    for _ in range(4):
        wrkslots.main(argv)
        results.append(json.loads(capsys.readouterr().out)["rows"][0])
    assert [r["result"] for r in results[:3]] == ["refused-before-proof"] * 3  # the current outcome
    assert [r["attempts"] for r in results[:3]] == [1, 2, 3]
    assert results[3]["result"] == "teardown-stuck"


def test_f6_stuck_row_of_a_gone_slot_is_dropped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    for _ in range(3):
        unitproof.record_teardown_result(control, "old", 1, "delete-timeout", "x", swept=True)
    monkeypatch.setattr(
        wrkslots, "_load_config", lambda *_a, **_k: types.SimpleNamespace(control=control, machine="m1")
    )
    monkeypatch.setattr(
        wrkslots, "_load_active_snapshot", lambda _c, **_k: types.SimpleNamespace(slots=[])
    )
    wrkslots.main(["sweep-validate-teardowns", "--coordinator-pid", str(os.getpid()), "--format", "json"])
    assert json.loads(capsys.readouterr().out)["rows"][0]["result"] == "row-gone"
    assert unitproof.load_teardown_state(control, "old") is None


def test_f7_result_directory_inside_control_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    monkeypatch.setenv("XDG_STATE_HOME", str(control / "state"))
    with pytest.raises(unitproof.UnitProofError, match="overlaps the control directory"):
        unitproof.record_teardown_result(control, "s1", 1, "cgroup-not-empty", "x")
    assert not (control / "state").exists()  # nothing written under control
    alias = tmp_path / "alias"
    alias.symlink_to(control)
    monkeypatch.setenv("XDG_STATE_HOME", str(alias))
    with pytest.raises(wrkslots.Refusal, match="overlaps"):
        wrkslots._assert_teardown_state_dir_outside(
            cast(wrkslots.Config, types.SimpleNamespace(control=control))
        )


def test_identity_must_match_the_record_and_be_one_subvolume(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fenced = tmp_path / "fenced"
    shown = {"bind": ("0:83", "/other-subvolume")}
    monkeypatch.setattr(
        worktreesimage,
        "bind_identity",
        lambda path: shown["bind"] if path == fenced else ("0:83", "/"),
    )
    assert wrkslots._unit_proof_subvolume_identity(tmp_path, "slot01", fenced) is None
    shown["bind"] = ("0:83", "/slot01")
    assert wrkslots._unit_proof_subvolume_identity(tmp_path, "slot01", fenced) == ("0:83", "/slot01")
    for bad in ("a/b", "..", "", " slot01"):
        assert wrkslots._unit_proof_subvolume_identity(tmp_path, bad, fenced) is None


def test_a_deleted_subvolume_is_never_rebound(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)

    def forget_fails(*_a: object, **_k: object) -> None:
        raise worktreesimage.WorktreesImageError("records lock timed out")

    monkeypatch.setattr(worktreesimage, "forget_bind", forget_fails)
    calls.clear()
    with pytest.raises(wrkslots.Refusal, match="is deleted, but its bind record"):
        _run(state, tmp_path, {})
    assert "rebind" not in calls


# ------------------------------- #2392 seat P1-1 / P1-2 / F3 / hold, real entry


def _interrupted_unit_proof_teardown(
    tmp_path: Path, *, point: str = "after-path-fence", extra: tuple[str, ...] = ()
) -> tuple[Path, Path, Path, Path]:
    """A validate slot on an UNSUPPORTED placement (a plain worktree, no bind) whose
    unit-proof teardown is interrupted at ``point`` (admitted as a row that lost its
    placement after the admission preflight would be; the delete step then refuses), beside an unrelated MISSING
    registration (the F2 sentinel a repository-wide prune would delete).

    Returns (project, repository, finish journal, sentinel path)."""

    project, repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    sentinel = tmp_path / "sentinel-worktree"
    t.git(repository, "worktree", "add", "-q", "-b", "sentinel", str(sentinel), "HEAD")
    import shutil

    shutil.rmtree(sentinel)
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete", "--unit-proof",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", *extra,
        env={"WRKSLOTS_TEST_INTERRUPT": point, "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    return project, repository, journal, sentinel


def _policy(journal: Path) -> object:
    extension = cast("dict[str, object]", json.loads(journal.read_text())).get("x")
    return cast("dict[str, object]", extension).get("removal_policy") if extension else None


def _held(project: Path) -> bool:
    return "held=yes" in t.raw_command(project, "status").stdout


def test_p1_1_the_exact_bug_scenario_keeps_policy_hold_and_every_registration(
    tmp_path: Path,
) -> None:
    """the lead condition 1: interrupted unit-proof teardown on an unsupported placement,
    then a NEW recover. Recovery runs in unit-proof mode (it refuses by the placement
    name instead of falling back to git worktree remove / branch delete / prune); the
    refusal's fence rollback clears the journal and the paired-seal recorder writes it
    back; END STATE: that journal still carries x.removal_policy, the hold is still in
    place, and the unrelated missing registration was never pruned."""

    project, repository, journal, sentinel = _interrupted_unit_proof_teardown(tmp_path)
    assert _policy(journal) == {"policy": "unit-proof", "accept_unreadable": []}
    assert _held(project)
    branch_before = t.git(repository, "rev-parse", "refs/heads/wrkslots/validate/testhost/val1/product").stdout
    recovered = t.raw_command_with_census_authority_stub(
        project, "recover", "--coordinator-authorized", "--coordinator-pid", str(os.getpid())
    )
    assert recovered.returncode != 0
    assert "slot-not-unit-proof-placed" in recovered.stderr  # unit-proof mode, no fallback
    assert journal.exists() and _policy(journal) == {"policy": "unit-proof", "accept_unreadable": []}
    assert _held(project)
    listed = t.git(repository, "worktree", "list", "--porcelain").stdout
    assert f"worktree {sentinel}" in listed  # no repository-wide prune ran
    assert t.git(repository, "rev-parse", "refs/heads/wrkslots/validate/testhost/val1/product").stdout == branch_before


def test_p1_1_no_ordinary_finish_and_no_unhold_while_the_journal_exists(tmp_path: Path) -> None:
    """the lead condition 4 (both sides): unhold refuses by name; the echoed flag releases."""

    project, _repository, journal, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    refused = t.raw_command(project, "unhold", "val1")
    assert refused.returncode != 0
    assert "held by its unit-proof teardown" in refused.stderr
    assert _held(project)
    forced = t.raw_command(project, "unhold", "val1", "--release-unit-proof-hold")
    assert forced.returncode == 0, forced.stderr
    assert "release_unit_proof_hold=forced" in forced.stdout
    assert not _held(project)
    assert journal.exists() and _policy(journal) is not None  # the policy itself stays


def test_p1_2_registration_loss_under_the_policy_is_outside_the_proof(tmp_path: Path) -> None:
    """seat P1-2: a unit-proof journal whose checkout lost its Git registration is never
    archived-and-rmtree'd nor its branch deleted: recovery refuses outside-proof-retained."""

    project, repository, journal, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    payload = cast("dict[str, object]", json.loads(journal.read_text()))
    fenced = project / str(payload["fenced"])
    checkout = next(path for path in fenced.iterdir() if (path / ".git").exists())
    admin = Path((checkout / ".git").read_text().split("gitdir:", 1)[1].strip())
    import shutil

    shutil.rmtree(admin)  # registration loss (the test's own scratch repository)
    marker = checkout / "keep-me.txt"
    marker.write_text("kept\n", encoding="utf-8")
    branch = "refs/heads/wrkslots/validate/testhost/val1/product"
    assert t.git(repository, "rev-parse", "--verify", branch).returncode == 0
    recovered = t.raw_command_with_census_authority_stub(
        project, "recover", "--coordinator-authorized", "--coordinator-pid", str(os.getpid())
    )
    assert recovered.returncode != 0
    assert "outside-proof-retained" in recovered.stderr
    assert marker.read_text(encoding="utf-8") == "kept\n"
    assert t.git(repository, "rev-parse", "--verify", branch).returncode == 0
    assert not list((t.control_directory(project) / "wrkslots-salvage").glob("*")) if (
        t.control_directory(project) / "wrkslots-salvage"
    ).exists() else True
    assert journal.exists() and _policy(journal) is not None and _held(project)


def test_p1_1_x_extension_over_its_limit_refuses_by_name_never_truncates() -> None:
    """the lead condition 3."""

    small = wrkslots._with_removal_policy({"x": {"a": 1}})
    extension = cast("dict[str, object]", small["x"])
    assert extension["a"] == 1
    # #2392 (no namespace pass): the acceptance list stays in the shape, always empty.
    assert extension["removal_policy"] == {"policy": "unit-proof", "accept_unreadable": []}
    big = {"x": {"recovery_notes": "n" * (wrkslots._JOURNAL_EXTENSION_LIMIT_BYTES - 40)}}
    with pytest.raises(wrkslots.Refusal, match="over its 16384-byte limit; the unit-proof teardown did not start"):
        wrkslots._with_removal_policy(big)
    with pytest.raises(wrkslots.Refusal, match="invalid x.removal_policy"):
        wrkslots._journal_removal_policy(
            Path("FINISH.x.journal"), {"x": {"removal_policy": {"policy": "ordinary"}}}
        )


def test_p1_1_a_unit_proof_journal_is_never_finished_as_an_ordinary_removal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The finish gate: a non-unit-proof finish of a unit-proof journal refuses before
    anything is touched while any storage is left; with nothing left it only records,
    still under the unit-proof rules."""

    canonical = tmp_path / "slots" / "val1"
    fenced = tmp_path / "slots" / ".val1.fenced.1.x"
    canonical.mkdir(parents=True)
    monkeypatch.setattr(wrkslots, "_record_slot_directory", lambda *_a: canonical)
    monkeypatch.setattr(wrkslots, "_finish_fenced_slot", lambda *_a: fenced)
    reached: list[bool] = []

    def inner(*_a: object, unit_proof_mode: bool, **_k: object) -> dict[str, object]:
        reached.append(unit_proof_mode)
        return {}

    monkeypatch.setattr(wrkslots, "_finish_remove_paths_in_policy", inner)
    journal = {"x": {"removal_policy": {"policy": "unit-proof", "accept_unreadable": []}}}
    record = cast(wrkslots.ActiveRecord, types.SimpleNamespace(slot="val1", slot_type="validate"))
    finish = cast(wrkslots._FinishContext, types.SimpleNamespace(private_cleanup=None))
    config = cast(wrkslots.Config, types.SimpleNamespace(control=tmp_path))
    with pytest.raises(wrkslots.Refusal, match="removal-policy: .* only a unit-proof finish"):
        wrkslots._finish_remove_paths(
            config, record, dict(journal), cast(wrkslots._GitVcs, None), finish,
            journal_path=tmp_path / "FINISH.j.journal",
        )
    assert reached == []
    canonical.rmdir()
    wrkslots._finish_remove_paths(
        config, record, dict(journal), cast(wrkslots._GitVcs, None), finish,
        journal_path=tmp_path / "FINISH.j.journal",
    )
    assert reached == [True]


def test_p1_2_unit_proof_end_never_uses_the_generic_storage_remover(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Only the EMPTY fenced mount point the subvolume delete left is removed."""

    monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", lambda *_a: None)
    monkeypatch.setattr(wrkslots, "_refresh_owned_mounts", lambda *_a: None)
    monkeypatch.setattr(
        wrkslots, "_remove_fenced_directory",
        lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("generic remover reached")),
    )
    config = cast(wrkslots.Config, types.SimpleNamespace(control=tmp_path / "control"))
    record = cast(wrkslots.ActiveRecord, types.SimpleNamespace(slot="val1"))

    def outside(detail: str) -> wrkslots.Refusal:
        return wrkslots.Refusal(f"outside-proof-retained: {detail}")

    fenced = tmp_path / ".val1.fenced.1.y"
    (fenced / "left").mkdir(parents=True)
    underlay = wrkslots._directory_underlay_identity(fenced)  # as the fence records it
    with pytest.raises(wrkslots.Refusal, match="outside-proof-retained: .* is not empty: left"):
        wrkslots._unit_proof_retire_fenced_path(
            config, record, fenced, outside, expected_underlay=underlay
        )
    assert (fenced / "left").is_dir()
    (fenced / "left").rmdir()
    real = wrkslots._fd_mount_id
    monkeypatch.setattr(
        wrkslots, "_fd_mount_id", lambda fd, label: 77 if label == str(fenced) else real(fd, label)
    )
    with pytest.raises(wrkslots.Refusal, match="is still a mount point"):
        wrkslots._unit_proof_retire_fenced_path(
            config, record, fenced, outside, expected_underlay=underlay
        )
    monkeypatch.setattr(wrkslots, "_fd_mount_id", real)
    # seat B3: no recorded identity, or a same-name empty stand-in: kept.
    with pytest.raises(wrkslots.Refusal, match="recorded no identity"):
        wrkslots._unit_proof_retire_fenced_path(config, record, fenced, outside, expected_underlay=None)
    fenced.rename(tmp_path / "the-recorded-one")
    fenced.mkdir()
    with pytest.raises(wrkslots.Refusal, match="is not the host directory the fence recorded"):
        wrkslots._unit_proof_retire_fenced_path(
            config, record, fenced, outside, expected_underlay=underlay
        )
    assert fenced.is_dir()
    fenced.rmdir()
    (tmp_path / "the-recorded-one").rename(fenced)
    wrkslots._unit_proof_retire_fenced_path(
        config, record, fenced, outside, expected_underlay=underlay
    )
    assert not fenced.exists()


def test_f3_a_rebound_canonical_bind_takes_the_one_shot_unmount_and_names_busy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """seat F3: under the unit-proof fence the rebound canonical bind is dropped by ONE
    non-lazy unmount; EBUSY is checkout-in-use-through-host-path; the retrying
    holder-scanning unmount is never called."""

    from wrkslots import slotimage

    original = tmp_path / "val1"
    fenced = tmp_path / ".val1.fenced.1.z"
    original.mkdir()
    fenced.mkdir()
    entry = types.SimpleNamespace
    table = [
        entry(mount_point=original, root="/val1", device="0:83"),
        entry(mount_point=fenced, root="/val1", device="0:83"),
    ]
    monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", lambda *_a: "val1")
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    monkeypatch.setattr(slotimage, "mount_table", lambda *_a, **_k: table)
    monkeypatch.setattr(
        worktreesimage, "umount_point",
        lambda *_a: (_ for _ in ()).throw(AssertionError("retrying unmount reached")),
    )
    commands: list[list[str]] = []

    def run(argv: list[str], *, sudo: bool = False, **_k: object) -> None:
        commands.append(argv)
        if argv[0] == "umount":
            raise worktreesimage.WorktreesImageError("umount: target is busy")

    monkeypatch.setattr(worktreesimage, "_run", run)
    config = cast(wrkslots.Config, types.SimpleNamespace(control=tmp_path))
    token = wrkslots._UNIT_PROOF_FENCE.set(True)
    try:
        with pytest.raises(wrkslots.Refusal, match="^checkout-in-use-through-host-path: "):
            wrkslots._drop_rebound_canonical_bind(config, "val1", original, fenced)
    finally:
        wrkslots._UNIT_PROOF_FENCE.reset(token)
    assert commands == [["mount", "--make-private", str(original)], ["umount", str(original)]]
    assert original.is_dir()


def test_hold_passes_only_for_its_own_unit_proof_teardown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    record = cast(
        wrkslots.ActiveRecord, types.SimpleNamespace(slot="val1", machine="m", generation=3)
    )
    config = cast(wrkslots.Config, types.SimpleNamespace(control=tmp_path))
    holds = {"reason": wrkslots._unit_proof_hold_reason(3)}
    monkeypatch.setattr(wrkslots, "_load_hold", lambda *_a, **_k: holds)
    with pytest.raises(wrkslots.Refusal, match="is held"):
        wrkslots._assert_not_held(config, record)  # outside a unit-proof teardown
    wrkslots._assert_not_held(config, record, unit_proof_owner=True)
    token = wrkslots._UNIT_PROOF_FENCE.set(True)
    try:
        wrkslots._assert_not_held(config, record)
        holds["reason"] = wrkslots._unit_proof_hold_reason(2)  # another generation's
        with pytest.raises(wrkslots.Refusal, match="is held"):
            wrkslots._assert_not_held(config, record)
        holds["reason"] = "operator hold"
        with pytest.raises(wrkslots.Refusal, match="is held"):
            wrkslots._assert_not_held(config, record)
    finally:
        wrkslots._UNIT_PROOF_FENCE.reset(token)


def test_f4_the_task_listing_reads_cgroup_procs_to_a_byte_bound(tmp_path: Path) -> None:
    cgroup = tmp_path / "cg"
    cgroup.mkdir()
    (cgroup / "cgroup.procs").write_text(
        "\n".join(str(n) for n in range(100000, 140000)) + "\n", encoding="ascii"
    )
    found = unitproof._remaining_tasks(cgroup)
    assert len(found) <= unitproof.REMAINING_TASKS_LIMIT + 1
    assert found[-1] in {"(more tasks not listed)", "(listing stopped at its bound)"}


# ------------------------------------------------ #2392 seat B5: recovery rollback


def test_b5_recovery_census_refusal_rolls_back_a_bound_fence_with_the_one_shot_unmount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (recover) of an interrupted unit-proof teardown whose fenced slot is a
    worktrees-image bind: the recovery's proof refuses (since seat R4 its step 1, the
    kill of the validation's slice, in place of the ordinary census), so recovery rolls
    the path fence back BEFORE the finish wrapper. That rollback takes the journal's policy: the bind is
    relocated with the one-shot unmount (once=True), the ordinary retrying unmount is
    unreachable, and its EBUSY is named checkout-in-use-through-host-path; the journal,
    its policy and the hold stay."""

    project, _repository, journal, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    fenced = next(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    # The stubs the subprocess launcher installs, in-process (supervised steps in-
    # process too, so the refusing census below applies).
    _in_process_recovery_stubs(monkeypatch)

    def kill_refuses(*_a: object, **_k: object) -> None:
        raise unitproof.UnitProofError(
            unitproof.CGROUP_NOT_EMPTY, f"live process 4242 uses slot {fenced}: it stayed in the slice"
        )

    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", kill_refuses)
    # The fenced slot is a bind (with its record and a consistent identity, so the
    # delete step reaches its kill, seat S1): the rollback relocates it.
    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == fenced else None
    )
    monkeypatch.setattr(worktreesimage, "image_mount_dir", lambda *_a: tmp_path)
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    monkeypatch.setattr(wrkslots, "_refresh_owned_mounts", lambda *_a: None)
    relocations: list[bool] = []

    def relocate(*_a: object, once: bool = False, **_k: object) -> None:
        relocations.append(once)
        raise worktreesimage.WorktreesImageBusy("umount x: target is busy")

    def ordinary(*_a: object, **_k: object) -> None:
        raise AssertionError("the ordinary retrying unmount was reached")

    monkeypatch.setattr(worktreesimage, "relocate_bind", relocate)
    monkeypatch.setattr(worktreesimage, "unmount_bind", ordinary)
    monkeypatch.setattr(worktreesimage, "umount_point", ordinary)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code != 0
    assert relocations == [True]  # the one-shot unmount, once
    assert "checkout-in-use-through-host-path: cannot restore path fence" in output.err
    assert "cgroup-not-empty: live process 4242 uses slot" in output.err  # the kill step's refusal
    assert fenced.is_dir()
    assert journal.exists() and _policy(journal) == {"policy": "unit-proof", "accept_unreadable": []}
    assert _held(project)


# ------------------------------------------------ #2392 seat B4: recovery echoes F5


def _in_process_recovery_stubs(monkeypatch: pytest.MonkeyPatch) -> None:
    """The stubs the subprocess census launcher installs, for an in-process recover.

    Supervised calls run in-process here (supervise.IN_PROCESS), so these fakes
    apply; the supervisor itself is tested with real children below (seat B6)."""

    monkeypatch.setattr(
        supervise, "IN_PROCESS", contextvars.ContextVar("wrkslots_supervise_in_process", default=True)
    )

    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)
    # Every census the launcher stubs, not just the all-process one.  The
    # same-UID census was missing here, so an in-process recovery ran it
    # for real, it sent the host's non-dumpable processes to the
    # privileged readers, and a test run refuses that sudo (#2685).  The
    # legacy-recovery case passed on the refusal while the canary failed
    # the session; one later case had already added both stubs by hand.
    for census in (
        "_capture_process_path_census",
        "_capture_lsof_process_path_census",
        "_capture_same_uid_process_path_census",
    ):
        monkeypatch.setattr(
            wrkslots, census, lambda *_a, **_k: wrkslots._ProcessPathCensus((), ())
        )
    monkeypatch.setattr(
        wrkslots, "_scoped_validation_run_cgroup_state", lambda _r: ("empty", None, "stub")
    )
    monkeypatch.setattr(wrkslots, "_validation_run_host_evidence", lambda: ((), ()))
    monkeypatch.setattr(wrkslots, "_assert_host_process_view", lambda: None)
    # #2392 seat R4: unit-proof recovery's step 1 kills the validation's slice;
    # in-process tests record it instead of touching the host's cgroups.
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", lambda *_a, **_k: None)


# ------------------------------------------------ #2392 seat B1: hold release


def _hold_registry_locks_in_another_process(project: Path) -> subprocess.Popen[str]:
    code = "\n".join(
        (
            "import sys, time",
            "from pathlib import Path",
            f"sys.path.insert(0, {str(t.PY_ROOT)!r})",
            "from wrkslots import cli as wrkslots",
            f"subject = Path({str(t.control_directory(project) / 'ACTIVE')!r})",
            "with wrkslots._locked(subject, exclusive=True, wait_seconds=0):",
            "    print('locked', flush=True)",
            "    time.sleep(3600)",
        )
    )
    holder = subprocess.Popen(
        [sys.executable, "-c", code], text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    )
    assert holder.stdout is not None
    assert holder.stdout.readline().strip() == "locked"
    return holder


def test_b1_an_unrelated_recover_never_releases_a_hold_published_before_its_journal(
    tmp_path: Path,
) -> None:
    """The hold-before-journal boundary (teardown A interrupted after its hold, before its
    journal): an unrelated recover's end-of-command sweep keeps A's hold, because A's
    slot generation is neither archived nor a transaction that recover resumed. (2951f89e
    released it here: no journal was all its sweep checked.) Only an operator's unhold,
    which needs no flag without a journal, gives it back."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete", "--unit-proof",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-unit-proof-hold",
             "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert not list(t.control_directory(project).glob("FINISH.*val1.journal"))
    assert _held(project)
    t.raw_command_with_census_authority_stub(
        project, "recover", "--coordinator-authorized", "--coordinator-pid", str(os.getpid())
    )
    assert _held(project)  # kept by the unrelated recover
    assert t.raw_command(project, "unhold", "val1").returncode == 0
    assert not _held(project)


def test_b1_the_sweep_releases_only_under_the_locks_and_only_as_its_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The end-of-recover sweep takes the mutation locks: while another process holds
    them it releases nothing (busy keeps the hold). Under the locks it releases a
    journal-less hold only for a transaction it resumed itself whose row is still that
    generation, never another's; the helper itself refuses outside the locks."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete", "--unit-proof",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-unit-proof-hold",
             "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    config = wrkslots._load_config(str(project), "testhost")
    with pytest.raises(wrkslots.StateError, match="only under the mutation locks"):
        wrkslots._release_unit_proof_hold(config, "testhost", "val1", 1, owner=True)
    args = argparse.Namespace(project_root=str(project), machine="testhost", wait_lock=0.0)
    holder = _hold_registry_locks_in_another_process(project)
    try:
        wrkslots._release_finished_unit_proof_holds(args, (("val1", 1),))
    finally:
        t.terminate_process(holder)
    assert _held(project)  # the locks were busy: nothing was released
    wrkslots._release_finished_unit_proof_holds(args, ())  # not its transaction
    assert _held(project)
    wrkslots._release_finished_unit_proof_holds(args, (("val1", 2),))  # another generation
    assert _held(project)
    wrkslots._release_finished_unit_proof_holds(args, (("val1", 1),))  # its own, row kept
    assert not _held(project)


def test_b1_the_teardown_publishes_hold_and_journal_inside_one_lock_scope(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """No locked sweep can fall between the hold and the journal: the teardown places
    the hold and writes its journal while it holds the mutation locks, in one scope."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    seen: list[tuple[str, bool]] = []
    place = wrkslots._place_unit_proof_hold
    write = wrkslots._write_journal

    def placing(config: wrkslots.Config, record: wrkslots.ActiveRecord) -> None:
        seen.append(("hold", wrkslots._MUTATION_LOCKS_HELD.get()))
        place(config, record)

    def writing(*args: object, **kwargs: object) -> None:
        if seen and seen[-1][0] == "hold":
            seen.append(("journal", wrkslots._MUTATION_LOCKS_HELD.get()))
        write(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_place_unit_proof_hold", placing)
    monkeypatch.setattr(wrkslots, "_write_journal", writing)
    held_paths: list[int] = []
    real_release = wrkslots._mutation_locks_unmarked

    def counting(*args: object, **kwargs: object) -> object:
        held_paths.append(len(seen))
        return real_release(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_mutation_locks_unmarked", counting)
    monkeypatch.setattr(
        wrkslots, "_assert_unit_proof_placement",
        lambda _c, record, _v: wrkslots._assert_unit_proof_representation(record),
    )
    _in_process_recovery_stubs(monkeypatch)
    wrkslots.main(
        ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
         "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1"]
    )
    assert seen[:2] == [("hold", True), ("journal", True)]
    # No lock scope was entered (or left and re-entered) between the two.
    assert all(count != 1 for count in held_paths)


# ------------------------------------------------ #2392 seat B3: post-delete recovery


def _post_delete_crash_state(tmp_path: Path) -> tuple[Path, Path, Path, Path, Path]:
    """An interrupted unit-proof teardown brought, through the journal's own writer, to
    the state a crash between the subvolume delete (and forget_bind) and the rmdir
    leaves: ``removing`` recorded, the subvolume's tree gone, and at the fenced path the
    bare host directory the fence recorded beneath its bind (x.removal_policy.
    fenced_underlay). Returns (project, repository, journal, fenced path, sentinel)."""

    project, repository, journal_path, sentinel = _interrupted_unit_proof_teardown(tmp_path)
    (fenced,) = list(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    fenced.rename(tmp_path / "deleted-subvolume-tree")  # the delete
    fenced.mkdir(mode=0o755)  # the host directory that was beneath the bind
    config = wrkslots._load_config(str(project), "testhost")
    journal = cast("dict[str, object]", json.loads(journal_path.read_text(encoding="utf-8")))
    record = cast("dict[str, object]", journal["record"])
    journal["removing"] = sorted(
        cast(str, item["name"]) for item in cast("list[dict[str, object]]", record["checkouts"])
    )
    journal = wrkslots._with_removal_policy_member(
        journal, "fenced_underlay", wrkslots._directory_underlay_identity(fenced)
    )
    wrkslots._write_journal(config, journal, journal_path=journal_path)
    return project, repository, journal_path, fenced, sentinel


def test_b3_recovery_finishes_a_teardown_killed_between_the_delete_and_the_rmdir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (recover) in the interval before the rmdir: the fenced path is exactly
    the recorded host directory and no bind record is left, so recovery removes it (empty,
    no mount) and completes the archive, instead of refusing at the mounted-identity gate;
    no prune ran and the hold goes with the completed transaction."""

    project, repository, journal_path, fenced, sentinel = _post_delete_crash_state(tmp_path)
    _in_process_recovery_stubs(monkeypatch)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code == 0, output.err
    assert "was the recorded host directory beneath the deleted subvolume" in output.err
    assert "recovered finish: archived and removed slot=val1" in output.out
    assert not fenced.exists() and not journal_path.exists()
    config = wrkslots._load_config(str(project), "testhost")
    assert [row["slot"] for row in wrkslots._load_archive(config).records] == ["val1"]
    listed = t.git(repository, "worktree", "list", "--porcelain").stdout
    assert f"worktree {sentinel}" in listed  # no repository-wide prune ran
    assert not _held(project)


def test_b3_a_same_name_empty_directory_is_never_taken_for_the_recorded_one(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The same interval, but the directory now at the fenced path is not the recorded
    one: recovery does not remove it (the mounted-identity gate refuses), and the journal,
    its policy and the hold stay."""

    project, _repository, journal_path, fenced, _sentinel = _post_delete_crash_state(tmp_path)
    fenced.rmdir()
    fenced.mkdir(mode=0o755)  # a stand-in: same name, another inode
    _in_process_recovery_stubs(monkeypatch)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code != 0
    assert "was the recorded host directory" not in output.err
    assert fenced.is_dir() and journal_path.exists()
    assert _held(project)


def test_b3_the_fence_records_the_host_directory_beneath_the_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """relocate_bind shows the bare destination to on_underlay after the rename and before
    the bind covers it; a unit-proof fence records exactly that directory's identity in
    x.removal_policy.fenced_underlay with phase=fenced (real entry, in-process, the bind
    relocation stubbed at the mount syscalls)."""

    calls: list[object] = []
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"s1": worktreesimage.BindRecord("s1")}
    )
    monkeypatch.setattr(worktreesimage, "unmount_bind_once", lambda path: calls.append("unmount"))
    monkeypatch.setattr(worktreesimage, "_bind_private", lambda _src, dst: calls.append("bind"))
    monkeypatch.setattr(worktreesimage, "mount_id_at", lambda *_a: 5)
    monkeypatch.setattr(worktreesimage, "_update_bind_records", lambda *_a: None)
    source, destination = tmp_path / "a", tmp_path / "b"
    source.mkdir()
    worktreesimage.relocate_bind(
        tmp_path, tmp_path, "s1", source, destination, once=True,
        on_underlay=lambda path: calls.append(("underlay", path, path.is_dir())),
    )
    assert calls == ["unmount", ("underlay", destination, True), "bind"]

    # Real entry: the unit-proof fence of val1 relocates its (stubbed) bind.
    (tmp_path / "p").mkdir()
    project, _repository, _remote = t.make_project(tmp_path / "p")
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    canonical = wrkslots._slot_directory(
        wrkslots._load_config(str(project), "testhost"), "val1", "validate"
    )
    seen: list[list[int]] = []

    def relocate(*args: object, once: bool = False, on_underlay: object = None) -> None:
        src, dst = cast(Path, args[3]), cast(Path, args[4])
        assert once and callable(on_underlay)
        src.rename(dst)
        seen.append(wrkslots._directory_underlay_identity(dst))
        on_underlay(dst)

    class Stop(BaseException):
        pass

    def interrupt(point: str) -> None:
        if point == "after-path-fence":
            raise Stop()

    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == canonical else None
    )
    monkeypatch.setattr(worktreesimage, "relocate_bind", relocate)
    monkeypatch.setattr(
        worktreesimage, "load_bind_records",
        lambda *_a: {"val1": worktreesimage.BindRecord("val1")},
    )
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    monkeypatch.setattr(worktreesimage, "image_mount_dir", lambda *_a: tmp_path)
    monkeypatch.setattr(wrkslots, "_refresh_owned_mounts", lambda *_a: None)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", interrupt)
    _in_process_recovery_stubs(monkeypatch)
    with pytest.raises(Stop):
        wrkslots.main(
            ["--project-root", str(project), "remove", "val1", "--validate-complete",
             "--unit-proof", "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
             "--expected-generation", "1"]
        )
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    payload = cast("dict[str, object]", json.loads(journal.read_text(encoding="utf-8")))
    assert payload["phase"] == "fenced"
    assert _policy(journal) == {
        "policy": "unit-proof", "accept_unreadable": [], "fenced_underlay": seen[0],
    }


# ------------------------------------------- a twice-bound validate row


def test_twin_host_binds_are_both_unmounted_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A validate subvolume bound twice on the host (its recorded path and an alias path
    under a second tree that mirrors the first), the recorded view doubled (#2039):
    step 2 finds every view by the mount table's device and subvolume root (fields 3 and
    4), not by the recorded path, privatises each and unmounts each layer once, never
    lazily; the namespace pass then reads the host table too and finds no mount of the
    subvolume, so it does not refuse. A host view that refused would have been EBUSY,
    checkout-in-use-through-host-path, before the pass."""

    recorded = tmp_path / "home/work/proj/worktrees/validate/.v11.fenced.1.f"
    alias = tmp_path / "data/mirror/work/proj/worktrees/validate/.v11.fenced.1.f"
    other = tmp_path / "home/work/proj/worktrees/validate/v12"

    def entry(point: Path, root: str) -> slotimage.MountEntry:
        return slotimage.MountEntry(point, "btrfs", "/dev/loop0", device="0:83", root=root)

    table = [
        entry(alias, "/v11"),
        entry(recorded, "/v11"),
        entry(recorded, "/v11"),  # a doubled layer
        entry(other, "/v12"),
    ]
    commands: list[list[str]] = []

    def run(argv: list[str], *, sudo: bool = False, **_k: object) -> None:
        commands.append(argv)
        if argv[0] == "umount":
            point = Path(argv[1])
            index = max(i for i, item in enumerate(table) if item.mount_point == point)
            del table[index]

    monkeypatch.setattr(slotimage, "mount_table", lambda *_a, **_k: list(table))
    monkeypatch.setattr(worktreesimage, "_run", run)
    unmounted = worktreesimage.unmount_bind_once(recorded)
    assert commands == [
        ["mount", "--make-private", str(alias)],
        ["mount", "--make-private", str(recorded)],
        ["umount", str(alias)],
        ["umount", str(recorded)],
        ["umount", str(recorded)],
    ]
    assert unmounted == [alias, recorded, recorded]
    assert [item.mount_point for item in table] == [other]  # only the other subvolume stays


# ------------------------------------------------ #2392 seat B6: the supervisor (real children)


#: A hang backstop for the supervisor tests (rule 346): only a stuck test trips it.
#: Nothing here asserts how fast a step was; the conditions (reaped, abandoned,
#: the signals sent, nothing spawned) carry the claims.
_HANG_BACKSTOP_SECONDS = 600.0


def _start_ticks(pid: int) -> int:
    return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])


def _reap_literal(pid: int) -> None:
    """End a helper this test abandoned, by its literal pid only."""

    with contextlib.suppress(ProcessLookupError):
        os.kill(pid, signal.SIGKILL)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline and Path(f"/proc/{pid}").exists():
        state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
        if state == "Z":
            break
        time.sleep(0.02)


def test_b6_a_supervised_call_returns_its_result_and_reports_its_identity_first() -> None:
    with supervise.scope():
        assert supervise.call("sleep", {"seconds": 0}, timeout=30, result="kill-timeout") == {
            "slept": True
        }
        assert supervise.abandoned() == []
        text = supervise.read_self_mountinfo(64 << 20)
    assert " - " in text.splitlines()[0]  # a mount table, read by the child


def test_b6_a_step_that_does_not_finish_is_killed_reaped_and_named_within_its_bound(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The bound is the supervisor's own deadline: past it the child's process group gets
    SIGTERM first (then SIGKILL only if it is still there), and the call ends reaped and
    named. Proved by the signals sent and the reap, not by elapsed time (rule 346)."""

    sent: list[int] = []
    real_killpg = os.killpg

    def recording(pgid: int, sig: int) -> None:
        sent.append(sig)
        real_killpg(pgid, sig)

    monkeypatch.setattr(os, "killpg", recording)
    with supervise.scope():
        started = time.monotonic()
        with pytest.raises(supervise.SupervisedTimeout) as caught:
            supervise.call("sleep", {"seconds": 600}, timeout=0.5, result="kill-timeout")
        assert time.monotonic() - started < _HANG_BACKSTOP_SECONDS
        assert not isinstance(caught.value, supervise.Abandoned)
        assert caught.value.result == "kill-timeout"
        assert "killed and reaped" in str(caught.value)
        assert sent[:1] == [signal.SIGTERM] and set(sent) <= {signal.SIGTERM, signal.SIGKILL}
        assert supervise.abandoned() == []  # reaped: the scope stays usable
        assert supervise.call("sleep", {"seconds": 0}, timeout=30, result="x") == {"slept": True}


def test_b6_an_unkillable_child_is_abandoned_by_pid_and_start_and_taints_the_scope(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A child that SIGKILL cannot end (uninterruptible sleep; simulated here by a kill
    that reaches nothing) never holds the parent: after the fixed grace it is abandoned,
    reported by its own pid, start time and boot id, and every later supervised call in
    the scope refuses at once without spawning."""

    monkeypatch.setattr(os, "killpg", lambda *_a: None)
    with supervise.scope():
        started = time.monotonic()
        with pytest.raises(supervise.Abandoned) as caught:
            supervise.call("sleep", {"seconds": 600}, timeout=0.3, result="unmount-timeout")
        elapsed = time.monotonic() - started
        helper = caught.value.helper
        try:
            assert elapsed < _HANG_BACKSTOP_SECONDS  # never held: a hang backstop only
            assert helper.op == "sleep" and helper.result == "unmount-timeout"
            # Starved, the child may not report within the bound (#2643):
            # start 0 is the documented never-reported value, and the
            # record still names the pid.  Reported, it is its own ticks.
            assert helper.pid > 0
            assert helper.start in (0, _start_ticks(helper.pid))
            assert helper.boot_id == Path("/proc/sys/kernel/random/boot_id").read_text().strip()
            assert "was not reaped after SIGKILL" in str(caught.value)
            assert supervise.abandoned() == [helper]
            spawned: list[object] = []
            real_popen = subprocess.Popen
            monkeypatch.setattr(
                subprocess, "Popen",
                lambda *a, **k: spawned.append(a) or real_popen(*a, **k),  # type: ignore[func-returns-value]
            )
            with pytest.raises(supervise.Tainted, match=f"helper sleep:{helper.pid} of this command"):
                supervise.read_self_mountinfo(1 << 20)
            assert spawned == []  # refused before any spawn (no wait to time: nothing ran)
        finally:
            _reap_literal(helper.pid)


def test_b6_a_helper_reaped_after_sigterm_gets_no_further_signal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2392 cold review SHOULD6: an always-abandon (exec) helper that exits on SIGTERM is
    reaped, so its pid -- the process group id -- may be reused at once; the supervisor
    sends no SIGKILL to that group afterwards. It is still reported abandoned (what it
    started may outlive it)."""

    sent: list[tuple[int, int]] = []
    real_killpg = os.killpg

    def recording(pgid: int, sig: int) -> None:
        sent.append((pgid, sig))
        real_killpg(pgid, sig)

    monkeypatch.setattr(os, "killpg", recording)
    # Load-robust (rule 346): the wait after SIGTERM ends at the reap, so a long
    # TERM_SECONDS costs nothing and a slow host can never turn it into a SIGKILL.
    monkeypatch.setattr(supervise, "TERM_SECONDS", 300.0)
    # The child inherits SIGTERM's default action at every stage of its start-up,
    # even where the test process runs with SIGTERM ignored.
    previous = signal.signal(signal.SIGTERM, signal.SIG_DFL)
    try:
        with supervise.scope():
            with pytest.raises(supervise.Abandoned) as caught:
                supervise.run_command(
                    [sys.executable, "-c", "import time; time.sleep(600)"],
                    op="qgroup", timeout=0.5, result="qgroup-timeout",
                )
            assert "was killed, but the privileged command" in str(caught.value)
    finally:
        signal.signal(signal.SIGTERM, previous)
    assert [sig for _pgid, sig in sent] == [signal.SIGTERM], sent


class _Recorder:
    """An in-memory LaunchRecorder: the transitions a journal would record."""

    def __init__(self, fail: bool = False, fail_bound: bool = False) -> None:
        self.events: list[tuple[str, dict[str, object]]] = []
        self.fail = fail
        self.fail_bound = fail_bound

    def launched(self, entry: dict[str, object]) -> None:
        if self.fail:
            raise OSError("journal write failed")
        self.events.append(("launched", dict(entry)))

    def bound(self, entry: dict[str, object], pid: int, start: int) -> None:
        if self.fail_bound:
            raise OSError("journal write failed")
        self.events.append(("bound", {**entry, "state": "bound", "pid": pid, "start": start}))

    def finished(self, entry: dict[str, object]) -> None:
        self.events.append(("finished", dict(entry)))

    def abandoned(self, entry: dict[str, object], pid: int, start: int) -> None:
        self.events.append(("abandoned", {**entry, "pid": pid, "start": start}))


#: A launch token for seeded journal entries (#2392 seat R1: every entry carries one).
_TOKEN = "0123456789abcdef0123456789abcdef"


def test_b6_a_privileged_command_that_times_out_is_always_abandoned(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """An exec child (the sudo -n helper form) that times out is tracked as abandoned
    even when it was reaped (its root command can outlive sudo); a MUTATING one is
    recorded BEFORE it is spawned and marked abandoned with the wrapper's identity
    (seat N2); without a recorder, or when the record cannot be written, it is never
    spawned (NotRecorded)."""

    spawned: list[object] = []
    real_popen = subprocess.Popen
    monkeypatch.setattr(
        subprocess, "Popen",
        lambda *a, **k: spawned.append(a) or real_popen(*a, **k),  # type: ignore[func-returns-value]
    )
    with supervise.scope():
        with pytest.raises(supervise.NotRecorded, match="no journal is open"):
            supervise.run_command(["sleep", "600"], op="delete", timeout=5, result="delete-timeout")
        token = supervise.LAUNCH_RECORDER.set(_Recorder(fail=True))
        try:
            with pytest.raises(supervise.NotRecorded, match="could not be recorded"):
                supervise.run_command(["sleep", "600"], op="delete", timeout=5, result="delete-timeout")
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
        assert spawned == []  # recorded, or never ran
        recorder = _Recorder()
        token = supervise.LAUNCH_RECORDER.set(recorder)
        try:
            with pytest.raises(supervise.Abandoned) as caught:
                supervise.run_command(
                    ["sleep", "600"],
                    op="delete", timeout=0.3, result="delete-timeout",
                )
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
        helper = caught.value.helper
        try:
            assert helper.op == "delete" and helper.result == "delete-timeout"
            assert [kind for kind, _ in recorder.events] == ["launched", "bound", "abandoned"]
            launched, bound, abandoned = (event for _kind, event in recorder.events)
            assert launched["state"] == "launched" and launched["argv"] == ["sleep", "600"]
            assert "pid" not in launched and len(str(launched["token"])) == 32
            assert bound["pid"] == helper.pid and bound["start"] == helper.start
            assert abandoned["pid"] == helper.pid and abandoned["start"] == helper.start
            with pytest.raises(supervise.Tainted):
                supervise.run_command(["true"], op="qgroup", timeout=5, result="unmount-timeout")
        finally:
            _reap_literal(helper.pid)
    with supervise.scope():  # a new command starts untainted; a read-only helper needs no record
        done = supervise.run_command(["echo", "ok"], op="qgroup", timeout=30, result="unmount-timeout")
        assert done.returncode == 0 and done.stdout.strip() == "ok"


def test_b6_the_alive_check_is_same_boot_and_wrapper_or_worker(tmp_path: Path) -> None:
    """seat N1: alive when the wrapper (pid + start) lives OR any process runs the recorded
    privileged argv (the worker outliving its sudo wrapper); gone only on positive
    evidence; an unknown boot id is indeterminate, never "another boot"."""

    argv = ["sleep", "3600.4747"]
    sleeper = subprocess.Popen(argv)
    try:
        start = _start_ticks(sleeper.pid)
        boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()

        def item(**fields: object) -> dict[str, object]:
            return {"op": "delete", "argv": argv, "boot_id": boot, "at": "t", "state": "abandoned",
                    "pid": sleeper.pid, "start": start, "token": _TOKEN, **fields}

        with supervise.scope():
            states = supervise.helpers_alive(
                [
                    item(),                                            # the wrapper itself
                    item(pid=2_147_483_000, start=1),                  # wrapper gone, worker lives
                    item(pid=2_147_483_000, start=1, argv=["sleep", "3600.9191"]),  # neither
                    item(boot_id="another-boot"),                      # known other boot
                    item(boot_id=""),                                  # unknown boot
                ]
            )
        assert states == ["alive", "alive", "gone", "gone", "indeterminate"]
    finally:
        sleeper.kill()
        sleeper.wait()


def test_b6_mount_table_reads_inside_a_scope_go_through_a_child(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spawned: list[str] = []
    real = supervise._spawn

    def counting(mode: str, op: str, *args: object, **kwargs: object) -> object:
        spawned.append(op)
        return real(mode, op, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(supervise, "_spawn", counting)
    direct = slotimage.mount_table()
    assert spawned == []
    with supervise.scope():
        supervised = slotimage.mount_table()
        worktreesimage.mount_id_at(Path("/"))
    assert spawned == ["mountinfo", "mountinfo"]
    assert {entry.mount_point for entry in supervised} >= {Path("/")}
    assert len(supervised) > 0 and len(direct) > 0


def test_b6_recovery_refuses_while_an_abandoned_helper_runs_and_rederives_after(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (recover): the journal records an abandoned helper that still runs, so
    recovery refuses helper-still-running and changes nothing; once it has exited, the
    record is cleared and recovery goes on (here to the placement refusal)."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    sleeper = subprocess.Popen(["sleep", "3600.5151"])  # a unique worker command line
    try:
        config = wrkslots._load_config(str(project), "testhost")
        helper = {
            "op": "delete", "argv": ["sleep", "3600.5151"], "state": "abandoned",
            "pid": sleeper.pid, "start": _start_ticks(sleeper.pid),
            "boot_id": Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
            "at": "2026-11-28T11:00:00Z", "token": _TOKEN,
        }
        journal = cast("dict[str, object]", json.loads(journal_path.read_text(encoding="utf-8")))
        wrkslots._write_journal(
            config, wrkslots._with_removal_policy_member(journal, "abandoned", [helper]),
            journal_path=journal_path,
        )
        _in_process_recovery_stubs(monkeypatch)
        argv = ["--project-root", str(project), "recover", "--coordinator-authorized",
                "--coordinator-pid", str(os.getpid())]
        assert wrkslots.main(argv) != 0
        output = capsys.readouterr()
        assert "helper-still-running: delete sleep 3600.5151" in output.err
        assert f"(wrapper pid {sleeper.pid}, abandoned): alive" in output.err
        assert cast("dict[str, object]", _policy(journal_path))["abandoned"] == [helper]
        assert _held(project)
    finally:
        sleeper.kill()
        sleeper.wait()
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "have exited; recovery re-derives the bind and subvolume state" in output.err
    assert "slot-not-unit-proof-placed" in output.err  # it went on
    # (The refused recovery's paired-seal restore may write the earlier journal
    # copy back, record included; every recovery re-checks it, and a helper that
    # has exited never blocks.)


def test_b6_the_command_returns_within_its_bound_when_the_kill_step_hangs_unkillably(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (remove --validate-complete --unit-proof): the kill step's child never
    finishes and cannot be killed. The command still returns within the step bound plus
    the fixed grace and names kill-timeout with the abandoned helper's pid.

    GOALPOST CHANGE for the seat's own judgment (seat S1, the lead 11:14 AM ET): until
    5fb1ba6a the kill ran in the batch before any finish journal, and this test asserted
    "no finish journal for the slot" (5fb1ba6a: "and the seal keeps the abandoned kill").
    The kill is now step 1 of the delete step, so a hung kill leaves the slot HELD with
    its finish journal holding the abandoned kill entry -- the state an older reader
    keeps (its seal recovery is paired; its recover refuses the hold)."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    _placed_on_a_bind(monkeypatch, tmp_path, wrkslots._slot_directory(config, "val1", "validate"))
    monkeypatch.setattr(unitproof, "EMPTY_WAIT_SECONDS", 0.3)
    monkeypatch.setattr(unitproof, "STEP_MARGIN_SECONDS", 0.2)
    monkeypatch.setattr(os, "killpg", lambda *_a: None)  # uninterruptible, as far as we can tell
    real_call = supervise.call

    def hanging(op: str, payload: object, **kwargs: object) -> object:
        if op == "kill":
            return real_call("sleep", {"seconds": 600}, **kwargs)  # type: ignore[arg-type]
        return real_call(op, payload, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(supervise, "call", hanging)
    # The stand-in for the kill is recorded exactly as the kill is.
    monkeypatch.setattr(supervise, "MUTATING_OPERATIONS", supervise.MUTATING_OPERATIONS | {"sleep"})
    started = time.monotonic()
    code = wrkslots.main(
        ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
         "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1"]
    )
    elapsed = time.monotonic() - started
    output = capsys.readouterr()
    import re

    abandoned = re.search(r"abandoned=sleep:(\d+)", output.out + output.err)
    try:
        assert code != 0
        assert "result=kill-timeout" in output.out
        assert abandoned is not None
        assert elapsed < _HANG_BACKSTOP_SECONDS  # a hang backstop only (rule 346)
        journals = list(t.control_directory(project).glob("FINISH.*val1.journal"))
        assert len(journals) == 1, (output.out + output.err, sorted(p.name for p in t.control_directory(project).iterdir()))
        (journal,) = journals
        (kept,) = cast("list[dict[str, object]]", cast("dict[str, object]", _policy(journal))["abandoned"])
        assert kept["state"] == "abandoned" and str(kept["pid"]) == abandoned.group(1)
        assert _held(project)
    finally:
        if abandoned is not None:
            _reap_literal(int(abandoned.group(1)))


def test_preflight_refuses_an_unplaced_row_before_the_kill_the_seal_and_the_hold(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Admission (the lead's review of 2026-11-28): a validate row with no worktrees-image bind, or
    one whose submodule the teardown cannot take, refuses slot-not-unit-proof-placed
    before step 1: no kill, no seal journal, no hold, no finish journal."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    killed: list[str] = []
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", lambda slot, *_a, **_k: killed.append(slot))
    _in_process_recovery_stubs(monkeypatch)
    argv = ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
            "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1"]
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "slot-not-unit-proof-placed: validate slot val1 has no worktrees-image bind; nothing was killed, sealed or deleted" in output.out + output.err
    # Placed on a bind, but a submodule refuses: the same name, the same point.
    canonical = wrkslots._slot_directory(
        wrkslots._load_config(str(project), "testhost"), "val1", "validate"
    )
    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == canonical else None
    )
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    monkeypatch.setattr(
        wrkslots, "_unit_proof_submodules",
        lambda _v, _p: ([], ["submodule mod keeps its repository inside the checkout (x)"]),
    )
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "slot-not-unit-proof-placed: validate slot val1 checkout product: submodule mod keeps its repository inside the checkout" in output.out + output.err
    assert killed == []
    assert not list(t.control_directory(project).glob("FINISH.*"))
    assert not _held(project)


def _git_quiet(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update({"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"})
    done = subprocess.run(
        ["git", "-c", "user.email=t@example.invalid", "-c", "user.name=T",
         "-c", "protocol.file.allow=always", "-c", "commit.gpgsign=false", "-C", str(cwd), *args],
        capture_output=True, text=True, check=True, env=env, timeout=120,
    )
    return done.stdout


def test_submodules_are_classified_private_shared_or_embedded_on_real_git(tmp_path: Path) -> None:
    """Git's own layouts: a submodule initialized in a linked worktree keeps its Git
    directory under that worktree's admin entry (PRIVATE: allowed, reported pending);
    one checked out as a linked worktree of the module repository is SHARED, and one
    with its repository inside the checkout is EMBEDDED (both refuse)."""

    module = tmp_path / "module"
    module.mkdir()
    _git_quiet(module, "init", "-q", "-b", "main")
    (module / "m.txt").write_text("m\n", encoding="utf-8")
    _git_quiet(module, "add", "m.txt")
    _git_quiet(module, "commit", "-q", "-m", "m")
    superproject = tmp_path / "super"
    superproject.mkdir()
    _git_quiet(superproject, "init", "-q", "-b", "main")
    _git_quiet(superproject, "submodule", "add", "-q", str(module), "mod")
    _git_quiet(superproject, "commit", "-q", "-m", "with a submodule")
    vcs = wrkslots._GitVcs()

    private_tree = tmp_path / "private"
    _git_quiet(superproject, "worktree", "add", "-q", "--detach", str(private_tree))
    _git_quiet(private_tree, "submodule", "update", "-q", "--init")
    private, refusals = wrkslots._unit_proof_submodules(vcs, private_tree)
    assert refusals == []
    assert [relative for relative, _ in private] == ["mod"]
    assert private[0][1] == (superproject / ".git/worktrees/private/modules/mod").resolve()
    assert wrkslots._bounded_tree_bytes(private[0][1]).isdigit()

    shared_tree = tmp_path / "shared"
    _git_quiet(superproject, "worktree", "add", "-q", "--detach", str(shared_tree))
    (shared_tree / "mod").rmdir()
    _git_quiet(module, "worktree", "add", "-q", "--detach", str(shared_tree / "mod"))
    _private, refusals = wrkslots._unit_proof_submodules(vcs, shared_tree)
    assert len(refusals) == 1 and "has shared admin" in refusals[0]

    embedded_tree = tmp_path / "embedded"
    _git_quiet(superproject, "worktree", "add", "-q", "--detach", str(embedded_tree))
    (embedded_tree / "mod").rmdir()
    _git_quiet(tmp_path, "clone", "-q", str(module), str(embedded_tree / "mod"))
    _private, refusals = wrkslots._unit_proof_submodules(vcs, embedded_tree)
    assert len(refusals) == 1 and "keeps its repository inside the checkout" in refusals[0]


def test_private_submodule_admin_is_reported_pending_with_its_size_after_the_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The delete step with a PRIVATE submodule: the subvolume delete runs, the submodule's
    admin directory is kept (never deleted, no git command) and named with its size, and
    the unit-proof line counts it."""

    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    admin = tmp_path / "admin" / "modules" / "mod"
    (admin / "objects").mkdir(parents=True)
    (admin / "objects" / "pack").write_bytes(b"x" * 8192)
    monkeypatch.setattr(wrkslots, "_unit_proof_submodules", lambda _v, _p: ([("mod", admin)], []))
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    err = capsys.readouterr().err
    assert f"submodule-admin-pending: {admin} bytes=" in err
    size = err.split(f"submodule-admin-pending: {admin} bytes=", 1)[1].split()[0]
    assert size.isdigit() and int(size) >= 8192
    assert report["submodules_pending"] == 1
    assert (admin / "objects" / "pack").read_bytes() == b"x" * 8192  # kept
    assert "submodules_pending=1" in wrkslots._unit_proof_line({**report, "slot": "s"})


def test_a_nested_private_submodule_is_private_too_and_classification_is_total(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The lead's conditions (1) and (3): a submodule of a submodule, initialized
    recursively in a linked worktree, keeps its Git directory under the superproject
    worktree's admin entry (.../modules/mod/modules/inner): PRIVATE. Every submodule is
    exactly one of PRIVATE, SHARED, EMBEDDED; one Git cannot open is refused by name."""

    inner = tmp_path / "inner"
    inner.mkdir()
    _git_quiet(inner, "init", "-q", "-b", "main")
    (inner / "i.txt").write_text("i\n", encoding="utf-8")
    _git_quiet(inner, "add", "i.txt")
    _git_quiet(inner, "commit", "-q", "-m", "i")
    module = tmp_path / "module"
    module.mkdir()
    _git_quiet(module, "init", "-q", "-b", "main")
    _git_quiet(module, "submodule", "add", "-q", str(inner), "inner")
    _git_quiet(module, "commit", "-q", "-m", "with inner")
    superproject = tmp_path / "super"
    superproject.mkdir()
    _git_quiet(superproject, "init", "-q", "-b", "main")
    _git_quiet(superproject, "submodule", "add", "-q", str(module), "mod")
    _git_quiet(superproject, "commit", "-q", "-m", "with mod")
    tree = tmp_path / "tree"
    _git_quiet(superproject, "worktree", "add", "-q", "--detach", str(tree))
    _git_quiet(tree, "submodule", "update", "-q", "--init", "--recursive")
    vcs = wrkslots._GitVcs()
    private, refusals = wrkslots._unit_proof_submodules(vcs, tree)
    assert refusals == []
    admin = (superproject / ".git/worktrees/tree").resolve()
    assert sorted(private) == [
        ("mod", admin / "modules/mod"),
        ("mod/inner", admin / "modules/mod/modules/inner"),
    ]
    # Unclassifiable (Git cannot open it): refused by name, never taken as private.
    real = wrkslots._submodule_git_dirs
    monkeypatch.setattr(
        wrkslots, "_submodule_git_dirs",
        lambda v, path: None if Path(path).name == "inner" else real(v, path),
    )
    private, refusals = wrkslots._unit_proof_submodules(vcs, tree)
    assert refusals == ["submodule mod/inner cannot be opened by Git"]


# ------------------------------------------------ #2392 seat N3 / N4: the supervisor's IPC


def test_n3_a_child_that_never_reads_a_large_payload_never_holds_the_parent() -> None:
    """The payload is fed through the same poll() loop under the deadline: a child that
    stalls before reading a payload several times the pipe capacity is timed out and
    killed within its bound, the parent never blocks in a write."""

    with supervise.scope():
        started = time.monotonic()
        with pytest.raises(supervise.SupervisedTimeout):
            supervise.call(
                "stall", {"blob": "x" * (4 << 20)}, timeout=0.5, result="kill-timeout"
            )
        elapsed = time.monotonic() - started
    # The claim is that the parent never blocked in a write: it returned at all, with
    # the timeout. A hang backstop only (rule 346), no speed claim.
    assert elapsed < _HANG_BACKSTOP_SECONDS


def test_n4_a_result_at_its_bound_is_whole_and_one_byte_over_is_refused(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Framing is accounted apart from the payload bound: exactly the bound arrives
    whole (its final line present); one byte over is SupervisedIncomplete, never a
    shorter result."""

    monkeypatch.setattr(supervise, "OUTPUT_LIMIT", 4096)
    with supervise.scope():
        whole = supervise.call("bytes", {"count": 4096}, timeout=30, result="kill-timeout")
        assert isinstance(whole, str) and len(whole) == 4096 and whole.endswith("x\n")
        with pytest.raises(supervise.SupervisedIncomplete, match="exceeded|exceeds"):
            supervise.call("bytes", {"count": 4097}, timeout=30, result="kill-timeout")
    assert not issubclass(supervise.SupervisedIncomplete, OSError)


def test_n4_a_mount_table_over_its_bound_is_refused_never_read_short(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The supervised mount-table read either returns the whole table, last entry
    included, or refuses as incomplete evidence; slotimage.mount_table propagates the
    refusal instead of parsing a truncated table."""

    real = Path("/proc/self/mountinfo").read_bytes()
    with supervise.scope():
        text = supervise.read_self_mountinfo(len(real) + 4096)
        assert text.splitlines()[-1].split()[4] == real.decode("utf-8", "surrogateescape").splitlines()[-1].split()[4]
        with pytest.raises(supervise.SupervisedIncomplete, match="incomplete evidence"):
            supervise.read_self_mountinfo(64)
        monkeypatch.setattr(slotimage, "MOUNTINFO_BYTES_LIMIT", 64)
        with pytest.raises(supervise.SupervisedIncomplete):
            slotimage.mount_table()


# ------------------------------------------------ #2392 seat N5: total classification


def _superproject_with_gitlink(tmp_path: Path) -> tuple[Path, Path]:
    """A superproject whose index has a gitlink "mod", and a linked worktree of it with
    the submodule NOT initialized (an empty mod directory)."""

    module = tmp_path / "module"
    module.mkdir()
    _git_quiet(module, "init", "-q", "-b", "main")
    (module / "m.txt").write_text("m\n", encoding="utf-8")
    _git_quiet(module, "add", "m.txt")
    _git_quiet(module, "commit", "-q", "-m", "m")
    superproject = tmp_path / "super"
    superproject.mkdir()
    _git_quiet(superproject, "init", "-q", "-b", "main")
    _git_quiet(superproject, "submodule", "add", "-q", str(module), "mod")
    _git_quiet(superproject, "commit", "-q", "-m", "with mod")
    tree = tmp_path / "tree"
    _git_quiet(superproject, "worktree", "add", "-q", "--detach", str(tree))
    return superproject, tree


#: A mode-000 fixture is unreadable only outside a user namespace: the shards' mapped
#: root bypasses permission bits (DAC), so those cases run in the host steps (#2065).
_UNREADABLE_NEEDS_HOST = pytest.mark.ordinary_environment(
    reason="a mode-000 fixture is readable to the mapped root of a user namespace (DAC override)"
)


@pytest.mark.parametrize(
    "state",
    ["malformed", pytest.param("unreadable", marks=_UNREADABLE_NEEDS_HOST), "dangling",
     "files-without-git", "uninitialized"],
)
def test_n5_every_gitlink_is_classified_and_the_unclassifiable_refuse_by_name(
    tmp_path: Path, state: str
) -> None:
    """Real Git: a gitlink whose directory holds a malformed, unreadable or dangling
    .git, or files but no .git, is UNCLASSIFIABLE and refused by name (it is never
    skipped as "unpopulated"); only an absent or empty (uninitialized) one passes. The
    sentinel files are never touched."""

    _superproject, tree = _superproject_with_gitlink(tmp_path)
    mod = tree / "mod"
    if state != "uninitialized":
        (mod / "sentinel.txt").write_text("keep", encoding="utf-8")
    if state == "malformed":
        (mod / ".git").write_text("not a gitdir line\n", encoding="utf-8")
    elif state == "unreadable":
        (mod / ".git").write_text("gitdir: ../somewhere\n", encoding="utf-8")
        (mod / ".git").chmod(0)
    elif state == "dangling":
        (mod / ".git").write_text(f"gitdir: {tmp_path / 'gone'}\n", encoding="utf-8")
    try:
        private, refusals = wrkslots._unit_proof_submodules(wrkslots._GitVcs(), tree)
    finally:
        if state == "unreadable":
            (mod / ".git").chmod(0o644)
    assert private == []
    if state == "uninitialized":
        assert refusals == []
        return
    expected = {
        "malformed": "its .git is malformed",
        "unreadable": "its .git cannot be read",
        "dangling": "its .git points at a missing Git directory",
        "files-without-git": "it holds files but no .git",
    }[state]
    assert refusals and refusals[0].startswith("submodule mod is unclassifiable: ")
    assert expected in refusals[0]
    assert (mod / "sentinel.txt").read_text(encoding="utf-8") == "keep"


def test_n5_admission_refuses_an_unclassifiable_submodule_before_any_kill(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry: a validate row on a (stubbed) worktrees-image bind whose checkout has a
    gitlink directory with a malformed .git refuses slot-not-unit-proof-placed at
    admission, naming it; the kill step never runs, no target is held or fenced, and the
    sentinel is intact."""

    project, repository, _remote = t.make_project(tmp_path)
    module = tmp_path / "module"
    module.mkdir()
    _git_quiet(module, "init", "-q", "-b", "main")
    (module / "m.txt").write_text("m\n", encoding="utf-8")
    _git_quiet(module, "add", "m.txt")
    _git_quiet(module, "commit", "-q", "-m", "m")
    _git_quiet(repository, "submodule", "add", "-q", str(module), "mod")
    _git_quiet(repository, "commit", "-q", "-m", "with a submodule")
    _git_quiet(repository, "push", "-q", "origin", "HEAD:main")
    _git_quiet(repository, "fetch", "-q", "origin")
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    checkout = next(path for path in [canonical, *canonical.iterdir()] if (path / ".git").is_file())
    (checkout / "mod" / "sentinel.txt").write_text("keep", encoding="utf-8")
    (checkout / "mod" / ".git").write_text("not a gitdir line\n", encoding="utf-8")
    killed: list[str] = []
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", lambda slot, *_a, **_k: killed.append(slot))
    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == canonical else None
    )
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    _in_process_recovery_stubs(monkeypatch)
    code = wrkslots.main(
        ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
         "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1"]
    )
    output = capsys.readouterr()
    assert code != 0
    assert "slot-not-unit-proof-placed: validate slot val1 checkout" in output.out + output.err
    assert "submodule mod is unclassifiable: its .git is malformed" in output.out + output.err
    assert killed == []
    assert not list(t.control_directory(project).glob("FINISH.*"))
    assert not _held(project)
    assert canonical.is_dir() and (checkout / "mod" / "sentinel.txt").read_text(encoding="utf-8") == "keep"


# ------------------------------------------------ #2392 seat N6: the inventory after a crash


@pytest.mark.parametrize("deadline", ["normal", "backstop-hit"])
def test_n6_post_delete_recovery_reports_the_private_admin_from_the_retained_registration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
    deadline: str,
) -> None:
    """Interruption counterpart of the pending-size report: a unit-proof teardown of a row
    whose checkout has a PRIVATE submodule is killed after the subvolume delete; recovery
    (real entry) has no worktree left, re-reads the module repository from the retained
    registration (read-only, bounded, seat R3) and prints the same path and size and the
    count; the admin stays.

    "backstop-hit" (the lead's R3 test, 8:49 AM ET): the inventory's wall backstop is
    reached (as a hung filesystem on a hot host would). The inventory is then UNKNOWN,
    by name, the count is "unknown" (never a number), and the registration and every
    module repository in it stay exactly as they were: nothing is deleted on a partial
    count."""

    project, repository, _remote = t.make_project(tmp_path)
    module = tmp_path / "module"
    module.mkdir()
    _git_quiet(module, "init", "-q", "-b", "main")
    (module / "m.txt").write_text("m\n", encoding="utf-8")
    _git_quiet(module, "add", "m.txt")
    _git_quiet(module, "commit", "-q", "-m", "m")
    _git_quiet(repository, "submodule", "add", "-q", str(module), "mod")
    _git_quiet(repository, "commit", "-q", "-m", "with a submodule")
    _git_quiet(repository, "push", "-q", "origin", "HEAD:main")
    _git_quiet(repository, "fetch", "-q", "origin")
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    config = wrkslots._load_config(str(project), "testhost")
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    checkout = next(path for path in [canonical, *canonical.iterdir()] if (path / ".git").is_file())
    _git_quiet(checkout, "submodule", "update", "-q", "--init")
    own = Path(_git_quiet(checkout, "rev-parse", "--absolute-git-dir").strip())
    admin_module = own / "modules" / "mod"
    assert (admin_module / "HEAD").is_file()
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete", "--unit-proof",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-path-fence", "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    (journal_path,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    (fenced,) = list(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    fenced.rename(tmp_path / "deleted-subvolume-tree")  # the subvolume delete
    fenced.mkdir(mode=0o755)
    journal = cast("dict[str, object]", json.loads(journal_path.read_text(encoding="utf-8")))
    record = cast("dict[str, object]", journal["record"])
    journal["removing"] = sorted(
        cast(str, item["name"]) for item in cast("list[dict[str, object]]", record["checkouts"])
    )
    journal = wrkslots._with_removal_policy_member(
        journal, "fenced_underlay", wrkslots._directory_underlay_identity(fenced)
    )
    wrkslots._write_journal(config, journal, journal_path=journal_path)
    _in_process_recovery_stubs(monkeypatch)
    if deadline == "backstop-hit":
        monkeypatch.setattr(wrkslots, "_ADMIN_INVENTORY_SECONDS", 0.0)

    def tree(root: Path) -> list[tuple[str, int, bytes]]:
        return sorted(
            (str(item.relative_to(root)), item.lstat().st_mode,
             item.read_bytes() if item.is_file() and not item.is_symlink() else b"")
            for item in root.rglob("*")
        )

    admin_before = tree(own)
    seal_path = wrkslots._validate_batch_seal_journal_path(config)
    assert seal_path.exists()
    extra = _trap_extra_scans(monkeypatch)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code == 0, output.err
    # Seat S2, route 3: the finish COMPLETED (real state update) and the tail's
    # seal-only recovery then retired the seal under the seal's own policy: no
    # operator scan and no /proc host-process count anywhere in this recovery.
    assert not seal_path.exists() and not journal_path.exists()
    assert extra == [], extra
    if deadline == "backstop-hit":
        # An unknown inventory keeps the registration whole: nothing is deleted on a
        # partial count (the lead's R3).
        assert tree(own) == admin_before  # the registration and its modules: untouched
        assert (admin_module / "HEAD").is_file()  # kept
        assert "submodule-admin-inventory=unknown: checkout" in output.err
        assert "deadline of 0s reached" in output.err
        assert "submodules-pending=unknown (validate slot val1)" in output.err
        assert "submodule-admin-pending:" not in output.err  # no partial count
        assert "registration-pending:" in output.err and "registration-removed:" not in output.err
        return
    # #2392 (the lead, 2026-11-30 4:51 PM ET, reversing D3 here; a stated goalpost
    # change: this test asserted the registration and its modules untouched): the
    # inventory is complete and the checkout proven gone, so exactly this
    # registration is retired, its private module repository with it, each named
    # with its size first.
    assert not own.exists()
    assert "registration-removed: " in output.err
    assert f"submodule-admin-retired: {admin_module} bytes=" in output.err
    size = output.err.split(f"submodule-admin-retired: {admin_module} bytes=", 1)[1].split()[0]
    assert size.isdigit() and int(size) > 0
    assert "(submodule mod, inside the registration of checkout" in output.err
    assert "submodules-pending=0 (validate slot val1)" in output.err  # the count, asserted
    assert "submodule-admin-inventory=unknown" not in output.err


# ------------------------------------------------ #2392 seat N1 / N2: recorded helpers


def _boot() -> str:
    return Path("/proc/sys/kernel/random/boot_id").read_text().strip()


def _record_helper(project: Path, journal_path: Path, entry: dict[str, object]) -> None:
    config = wrkslots._load_config(str(project), "testhost")
    journal = cast("dict[str, object]", json.loads(journal_path.read_text(encoding="utf-8")))
    wrkslots._write_journal(
        config, wrkslots._with_removal_policy_member(journal, "abandoned", [entry]),
        journal_path=journal_path, helpers_authoritative=True,
    )


def _trap_after_the_helper_check(monkeypatch: pytest.MonkeyPatch) -> list[str]:
    """Record every restoration, seal recovery, mount call or mount-table read made AFTER
    recovery's helper check ran."""

    after: list[str] = []
    checked = {"yes": False}
    real_check = supervise.helpers_alive

    def check(helpers: object) -> list[str]:
        result = real_check(helpers)  # type: ignore[arg-type]
        checked["yes"] = True
        return result

    def trap(name: str, real: object) -> object:
        def wrapped(*args: object, **kwargs: object) -> object:
            if checked["yes"]:
                after.append(name)
            return real(*args, **kwargs)  # type: ignore[operator]

        return wrapped

    monkeypatch.setattr(supervise, "helpers_alive", check)
    for module, name in (
        (wrkslots, "_restore_interrupted_private_finish_after_refusal"),
        (wrkslots, "_recover_validate_batch_seal_journal"),
        (wrkslots, "_refresh_owned_mounts"),
        (worktreesimage, "_run"),
        (slotimage, "mount_table"),
        (supervise, "read_self_mountinfo"),
    ):
        monkeypatch.setattr(module, name, trap(name, getattr(module, name)))
    return after


def test_n1_a_live_worker_whose_wrapper_exited_blocks_recovery_with_nothing_done(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (recover): the journal records an abandoned privileged helper whose sudo
    wrapper is gone but whose worker (a process running the recorded argv) lives. Recovery
    refuses helper-still-running, and after its check makes NO restoration, seal recovery,
    mount call or mount-table read; journal and hold stay. Once the worker exits, recovery
    clears the record and goes on."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    worker = subprocess.Popen(["sleep", "3600.6161"])
    try:
        _record_helper(project, journal_path, {
            "op": "mount", "argv": ["sleep", "3600.6161"], "boot_id": _boot(),
            "at": "2026-11-28T12:00:00Z", "state": "abandoned", "pid": 2_147_483_000, "start": 1,
            "token": _TOKEN,
        })
        _in_process_recovery_stubs(monkeypatch)
        after = _trap_after_the_helper_check(monkeypatch)
        argv = ["--project-root", str(project), "recover", "--coordinator-authorized",
                "--coordinator-pid", str(os.getpid())]
        assert wrkslots.main(argv) != 0
        output = capsys.readouterr()
        assert "helper-still-running: mount sleep 3600.6161 (wrapper pid 2147483000, abandoned): alive" in output.err
        assert after == []  # nothing at all after the check
        assert cast("dict[str, object]", _policy(journal_path))["abandoned"]
        assert _held(project)
    finally:
        worker.kill()
        worker.wait()
    monkeypatch.undo()
    _in_process_recovery_stubs(monkeypatch)
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "have exited; recovery re-derives the bind and subvolume state" in output.err
    assert "slot-not-unit-proof-placed" in output.err  # it went on


def test_n1_an_unknown_boot_id_never_proves_a_helper_gone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    _record_helper(project, journal_path, {
        "op": "delete", "argv": ["btrfs", "subvolume", "delete", "/nowhere"], "boot_id": "",
        "at": "2026-11-28T12:00:00Z", "state": "launched", "token": _TOKEN,
    })
    _in_process_recovery_stubs(monkeypatch)
    assert wrkslots.main(["--project-root", str(project), "recover", "--coordinator-authorized",
                          "--coordinator-pid", str(os.getpid())]) != 0
    assert "launched): indeterminate" in capsys.readouterr().err


def test_n2_a_mount_helper_that_hangs_is_journaled_before_it_runs_and_blocks_recovery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (recover) through the REAL supervisor and the REAL journal recorder: the
    recovery's fence rollback relocates the bind, whose privileged mount helper hangs and
    cannot be killed. The helper was recorded in the journal BEFORE it was spawned
    (launched), and is marked abandoned with its wrapper pid and start; the refusal names
    unmount-timeout. The next recover refuses while the helper runs, and goes on after it
    exits. A read-only helper's abandonment, by contrast, persists nothing."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    fenced = next(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    _in_process_recovery_stubs(monkeypatch)

    class Census:
        def assert_slot_unused(self, *_a: object, **_k: object) -> None:
            raise wrkslots.Refusal("live process 4242 uses the slot")

    monkeypatch.setattr(wrkslots, "_capture_process_path_census", lambda *_a, **_k: Census())
    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == fenced else None
    )
    monkeypatch.setattr(worktreesimage, "image_mount_dir", lambda *_a: tmp_path)
    monkeypatch.setattr(os, "killpg", lambda *_a: None)  # the helper cannot be killed

    def run(argv: list[str], *, sudo: bool = False, timeout: float | None = None) -> object:
        # The privileged mount, as worktreesimage._run would supervise it, but hanging.
        return supervise.run_command(
            ["sleep", "3600.7171"], op="mount", timeout=0.3, result="unmount-timeout"
        )

    def relocate(*_a: object, once: bool = False, **_k: object) -> None:
        worktreesimage._run(["mount", "--bind", "src", "dst"], sudo=True)

    monkeypatch.setattr(worktreesimage, "_run", run)
    monkeypatch.setattr(worktreesimage, "relocate_bind", relocate)
    argv = ["--project-root", str(project), "recover", "--coordinator-authorized",
            "--coordinator-pid", str(os.getpid())]
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "unmount-timeout: " in output.err and "abandoned=mount:" in output.err
    (entry,) = cast("list[dict[str, object]]", cast("dict[str, object]", _policy(journal_path))["abandoned"])
    pid = cast(int, entry["pid"])
    try:
        assert entry["op"] == "mount" and entry["state"] == "abandoned"
        assert entry["argv"] == ["sleep", "3600.7171"] and entry["boot_id"] == _boot()
        assert entry["start"] == _start_ticks(pid)
        monkeypatch.undo()
        _in_process_recovery_stubs(monkeypatch)
        assert wrkslots.main(argv) != 0
        assert "helper-still-running: mount sleep 3600.7171" in capsys.readouterr().err
    finally:
        _reap_literal(pid)
    assert wrkslots.main(argv) != 0
    assert "have exited; recovery re-derives" in capsys.readouterr().err

    # A read-only helper (the mount-table read) that hangs: tainted and named, nothing recorded.
    recorder = _Recorder()
    monkeypatch.setattr(
        supervise, "IN_PROCESS", contextvars.ContextVar("wrkslots_supervise_in_process", default=False)
    )
    monkeypatch.setattr(os, "killpg", lambda *_a: None)
    real_call = supervise.call

    def hanging(op: str, payload: object, **kwargs: object) -> object:
        if op == "mountinfo":
            return real_call("sleep", {"seconds": 600}, **kwargs)  # type: ignore[arg-type]
        return real_call(op, payload, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(supervise, "call", hanging)
    monkeypatch.setattr(supervise, "MOUNTINFO_SECONDS", 0.3)
    with supervise.scope():
        token = supervise.LAUNCH_RECORDER.set(recorder)
        try:
            with pytest.raises(supervise.Abandoned) as caught:
                supervise.read_self_mountinfo(1 << 20)
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
            _reap_literal(caught.value.helper.pid)
    assert recorder.events == []


def test_n2_a_launched_helper_left_by_a_crashed_parent_blocks_recovery_until_it_exits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A parent killed right after spawning a mutating helper leaves only its "launched"
    entry (no wrapper identity yet): recovery finds the worker by its recorded argv and
    refuses until it exits."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    worker = subprocess.Popen(["sleep", "3600.8181"])
    try:
        _record_helper(project, journal_path, {
            "op": "delete", "argv": ["sleep", "3600.8181"], "boot_id": _boot(),
            "at": "2026-11-28T12:00:00Z", "state": "launched", "token": _TOKEN,
        })
        _in_process_recovery_stubs(monkeypatch)
        argv = ["--project-root", str(project), "recover", "--coordinator-authorized",
                "--coordinator-pid", str(os.getpid())]
        assert wrkslots.main(argv) != 0
        assert "(wrapper pid -, launched): alive" in capsys.readouterr().err
    finally:
        worker.kill()
        worker.wait()
    assert wrkslots.main(argv) != 0
    assert "have exited" in capsys.readouterr().err


def test_b_admission_refuses_an_inconsistent_bind_or_a_locked_checkout_before_any_kill(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Cover point (b): admission also refuses, before any target is killed, held or
    fenced, a bind whose identity is inconsistent and a checkout an operator locked in
    Git (both were refused only in the delete step before)."""

    project, repository, remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    checkout = next(path for path in [canonical, *canonical.iterdir()] if (path / ".git").is_file())
    killed: list[str] = []
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", lambda slot, *_a, **_k: killed.append(slot))
    monkeypatch.setattr(
        wrkslots, "_worktrees_bind_slot", lambda _c, path: "val1" if Path(path) == canonical else None
    )
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    _in_process_recovery_stubs(monkeypatch)
    argv = ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
            "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1"]
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: None)
    assert wrkslots.main(argv) != 0
    assert "has no consistent mount identity" in capsys.readouterr().err
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    t.git(repository, "worktree", "lock", "--reason", "operator keeps it", str(checkout))
    assert wrkslots.main(argv) != 0
    assert "is locked in repository" in capsys.readouterr().err
    assert killed == []
    assert not list(t.control_directory(project).glob("FINISH.*")) and not _held(project)
    t.git(repository, "worktree", "unlock", str(checkout))
    config = wrkslots._load_config(str(project), "testhost")

    def untouched() -> None:
        assert killed == []
        assert not list(t.control_directory(project).glob("FINISH.*")) and not _held(project)
        assert not wrkslots._validate_batch_seal_journal_path(config).exists()
        assert not list(t.control_directory(project).parent.glob("**/.val1.fenced.*"))

    # #2392 seat R6: a lock state that cannot be read refuses (never "no lock") ...
    real_lock_state = wrkslots._GitVcs.worktree_lock_state

    def refusing(self: object, repo: Path, path: Path) -> object:
        raise wrkslots.Refusal("git worktree list failed: injected")

    monkeypatch.setattr(wrkslots._GitVcs, "worktree_lock_state", refusing)
    assert wrkslots.main(argv) != 0
    err = capsys.readouterr().err
    assert "the Git lock state of checkout" in err and "could not be read" in err and "injected" in err
    untouched()
    monkeypatch.setattr(wrkslots._GitVcs, "worktree_lock_state", real_lock_state)
    # ... and a lock held only in a SECOND repository that registers the checkout
    # refuses too. Seat S3: that repository is named by REAL registry state (a slot
    # row of its own), and the strict inventory asks it.
    second = _second_registering_repository(project, remote, checkout)
    assert wrkslots.main(argv) != 0
    err = capsys.readouterr().err
    assert f"is locked in repository {second} (operator in the second repository)" in err
    untouched()
    # Seat S3: when that repository's membership cannot be established (an injected
    # recognition failure), it is NOT left out: the admission refuses by name.
    real_run = wrkslots._GitVcs._run

    def failing_probe(repository: Path, args: object, **kwargs: object) -> object:
        if Path(repository) == second and list(cast("list[str]", args))[:1] == ["rev-parse"]:
            return subprocess.CompletedProcess(["git"], 1, "", "fatal: injected probe failure")
        return real_run(repository, args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots._GitVcs, "_run", staticmethod(failing_probe))
    assert wrkslots.main(argv) != 0
    err = capsys.readouterr().err
    assert f"whether {second} is a Git repository that may register checkout" in err
    assert "injected probe failure" in err
    untouched()


def _second_registering_repository(project: Path, remote: Path, checkout: Path) -> Path:
    """A second repository named by real registry state (its own agent slot row) that also
    holds a LOCKED registration of ``checkout`` (#2392 seat S3)."""

    second = project / "repo-other"
    subprocess.run(["git", "clone", "-q", str(remote), str(second)], check=True,
                   capture_output=True, text=True)
    assert t.create(project, slot="other", agent="other", branch="other/task",
                    repository_name="repo-other").returncode == 0
    entry = second / ".git" / "worktrees" / "val1-elsewhere"
    entry.mkdir(parents=True)
    (entry / "gitdir").write_text(f"{checkout}/.git\n")
    (entry / "commondir").write_text("../..\n")
    (entry / "HEAD").write_text("ref: refs/heads/main\n")
    (entry / "locked").write_text("operator in the second repository")
    assert wrkslots._GitVcs().worktree_lock_state(second, checkout) == (
        True, "operator in the second repository"
    )
    return second


# ----------------------------------------- #2392 seats R1/R2: one identity, recorded kill

_PARENT_SCRIPT = """
import os, signal, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from wrkslots import cli, supervise
project, journal, point, marker, stop_file = sys.argv[2:7]

def seam(where, identity):
    if where == point:
        # Keep the bootstrap alive (stopped) past its parent's death, say who it
        # is, then die at exactly this point.
        os.kill(identity.pid, signal.SIGSTOP)
        Path(stop_file).write_text(str(identity.pid))
        os.kill(os.getpid(), signal.SIGKILL)

supervise._CRASH_SEAM = seam
config = cli._load_config(project, "testhost")
with supervise.scope():
    supervise.LAUNCH_RECORDER.set(cli._HelperJournal(config, Path(journal)))
    supervise.run_command(["sleep", marker], op="mount", timeout=60, result="mount-timeout")
"""


def _processes_running(argv: list[str]) -> list[int]:
    found: list[int] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            raw = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        if raw.rstrip(b"\0").split(b"\0") == [part.encode() for part in argv]:
            found.append(int(entry.name))
    return found


def _wait_gone(pid: int, seconds: float = 30.0) -> bool:
    """Wait (event-polled, generous bound) until ``pid`` has exited (gone or zombie)."""

    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
        except (FileNotFoundError, ProcessLookupError):
            # ESRCH: the entry was opened while the process was being reaped
            # (the gate's d0f1cc05 run read it so); it is gone either way.
            return True
        if state in ("Z", "X"):
            return True
        time.sleep(0.05)
    return False


@pytest.mark.parametrize("point", ["identity", "bound"])
def test_r1_a_parent_killed_before_the_go_leaves_a_bootstrap_that_never_execs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], point: str
) -> None:
    """seat R1, with a REAL parent process killed (SIGKILL) at the two points that
    matter: before its bootstrap's identity is journaled ("identity": the entry stays
    "launched", no pid) and BETWEEN that journal write and the go byte ("bound": the
    entry holds the bootstrap's pid and start). The bootstrap is stopped by the parent
    just before it dies, so it outlives it. While it lives, recovery reads the entry as
    a helper that may still run (by its token, or by its bound pid and start) and
    refuses with nothing done after the check: no restoration, no seal recovery, no
    mount call, no mount-table read. Continued, the bootstrap reads EOF on its go pipe
    and exits WITHOUT exec: the privileged command line never appears. Recovery then
    clears the entry and goes on."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    marker = f"3600.{os.getpid() % 10000}{len(point)}2"
    stop_file = tmp_path / "bootstrap.pid"
    package = str(Path(wrkslots.__file__).resolve().parent.parent)
    parent = subprocess.run(
        [sys.executable, "-c", _PARENT_SCRIPT, package, str(project), str(journal_path), point,
         marker, str(stop_file)],
        capture_output=True, text=True, timeout=120, check=False,
    )
    assert parent.returncode == -signal.SIGKILL, parent.stderr
    bootstrap = int(stop_file.read_text())
    try:
        argv_seen = (Path(f"/proc/{bootstrap}/cmdline").read_bytes().rstrip(b"\0").split(b"\0"))
        (entry,) = cast("list[dict[str, object]]", cast("dict[str, object]", _policy(journal_path))["abandoned"])
        assert f"{supervise.LAUNCH_PREFIX}{entry['token']}".encode() in argv_seen
        if point == "identity":
            assert entry["state"] == "launched" and "pid" not in entry
            shown = "(wrapper pid -, launched): alive"
        else:
            assert entry["state"] == "bound" and entry["pid"] == bootstrap
            assert entry["start"] == _start_ticks(bootstrap)
            shown = f"(wrapper pid {bootstrap}, bound): alive"
        assert _processes_running(["sleep", marker]) == []
        _in_process_recovery_stubs(monkeypatch)
        after = _trap_after_the_helper_check(monkeypatch)
        argv = ["--project-root", str(project), "recover", "--coordinator-authorized",
                "--coordinator-pid", str(os.getpid())]
        assert wrkslots.main(argv) != 0
        output = capsys.readouterr()
        assert f"helper-still-running: mount sleep {marker} {shown}" in output.err
        assert after == []  # nothing at all after the check
        assert _held(project)
    finally:
        os.kill(bootstrap, signal.SIGCONT)
    assert _wait_gone(bootstrap)
    assert _processes_running(["sleep", marker]) == []  # it never exec'd
    monkeypatch.undo()
    _in_process_recovery_stubs(monkeypatch)
    assert wrkslots.main(argv) != 0
    output = capsys.readouterr()
    assert "have exited; recovery re-derives the bind and subvolume state" in output.err
    assert "slot-not-unit-proof-placed" in output.err  # it went on


def test_r1_a_bootstrap_whose_identity_cannot_be_journaled_is_killed_before_it_acts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """seat R1: when the bound write fails, the bootstrap was spawned but is killed
    before its go; the privileged command never runs, the result is NotRecorded, and
    the (reaped) launch is dropped."""

    marker = f"3600.{os.getpid() % 10000}93"
    recorder = _Recorder(fail_bound=True)
    with supervise.scope():
        token = supervise.LAUNCH_RECORDER.set(recorder)
        try:
            with pytest.raises(supervise.NotRecorded, match="identity could not be recorded"):
                supervise.run_command(["sleep", marker], op="delete", timeout=30, result="delete-timeout")
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
        assert supervise.abandoned() == []
    assert [kind for kind, _ in recorder.events] == ["launched", "finished"]
    assert _processes_running(["sleep", marker]) == []


def _fake_procfs(root: Path, processes: dict[str, tuple[bytes | None, str | None]]) -> Path:
    """A procfs-shaped tree: pid -> (cmdline bytes, stat text); None leaves the file out,
    a stat of "DIR" makes it unreadable (a directory)."""

    for pid, (cmdline, stat) in processes.items():
        directory = root / pid
        directory.mkdir(parents=True)
        if cmdline is not None:
            (directory / "cmdline").write_bytes(cmdline)
        if stat == "DIR":
            (directory / "stat").mkdir()
        elif stat is not None:
            (directory / "stat").write_text(stat)
    return root


def _stat(pid: str, state: str, flags: int) -> str:
    # pid (comm) state ppid pgrp session tty tpgid flags ... (starttime is field 22)
    rest = ["1", pid, pid, "0", "-1", str(flags)] + ["0"] * 12 + ["555"]
    return f"{pid} (x) {state} " + " ".join(rest)


def test_r1_an_empty_or_unreadable_command_line_never_proves_a_helper_gone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seat R1: a process whose command line reads EMPTY is unknown unless its stat
    positively shows it exited (Z) or is a kernel thread; one whose stat cannot be read
    is unknown too. Any unknown process makes the check indeterminate, and a real-entry
    recovery then refuses with nothing done after the check."""

    boot = _boot()
    entry: dict[str, object] = {"op": "delete", "argv": ["sleep", "3600.3131"], "boot_id": boot,
                                "at": "t", "state": "launched", "token": _TOKEN}
    monkeypatch.setattr(supervise, "_EMPTY_REREAD_SECONDS", 0.2)
    harmless: dict[str, tuple[bytes | None, str | None]] = {
        "2": (b"", _stat("2", "S", 0x00200040)),       # kernel thread
        "300": (b"", _stat("300", "Z", 0)),            # exited, not reaped
        "302": (b"", _stat("302", "R", 0x00000004)),   # in exit, mm already released
        "301": (b"bash\0-l\0", _stat("301", "S", 0)),  # an ordinary process
    }

    def check(extra: dict[str, tuple[bytes | None, str | None]], name: str) -> str:
        monkeypatch.setattr(supervise, "_PROC_ROOT", str(_fake_procfs(tmp_path / name, {**harmless, **extra})))
        (state,) = cast("list[str]", supervise._op_alive({"items": [entry]}))
        return state

    assert check({}, "a") == "gone"
    assert check({"100": (b"", _stat("100", "S", 0))}, "b") == "indeterminate"  # empty, live
    assert check({"101": (b"", "DIR")}, "c") == "indeterminate"  # empty, stat unreadable
    assert check({"102": (b"", None)}, "d") == "gone"  # exited between the two reads
    assert check({"103": (None, _stat("103", "S", 0))}, "e") == "gone"  # gone before the read
    launch = f"python3\0-c\0boot\0{supervise.LAUNCH_PREFIX}{_TOKEN}\0".encode()
    assert check({"104": (launch, _stat("104", "S", 0))}, "f") == "alive"  # its bootstrap
    # An exec in progress reads empty for a moment: it is read again (bounded) and
    # judged by what it then shows -- here the recorded privileged argv.
    real_read = supervise._read_cmdline
    reads = {"105": 0}

    def exec_in_progress(pid: str) -> bytes | None:
        if pid == "105":
            reads["105"] += 1
            return b"" if reads["105"] == 1 else b"sleep\x003600.3131\x00"
        return real_read(pid)

    monkeypatch.setattr(supervise, "_read_cmdline", exec_in_progress)
    assert check({"105": (b"", _stat("105", "R", 0))}, "h") == "alive"
    assert reads["105"] == 2
    monkeypatch.setattr(supervise, "_read_cmdline", real_read)

    (tmp_path / "p").mkdir()
    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path / "p")
    _record_helper(project, journal_path, entry)
    monkeypatch.setattr(
        supervise, "_PROC_ROOT",
        str(_fake_procfs(tmp_path / "g", {**harmless, "100": (b"", _stat("100", "S", 0))})),
    )
    _in_process_recovery_stubs(monkeypatch)
    after = _trap_after_the_helper_check(monkeypatch)
    assert wrkslots.main(["--project-root", str(project), "recover", "--coordinator-authorized",
                          "--coordinator-pid", str(os.getpid())]) != 0
    assert "(wrapper pid -, launched): indeterminate" in capsys.readouterr().err
    assert after == []
    assert cast("dict[str, object]", _policy(journal_path))["abandoned"]


def test_r2_the_operation_vocabulary_is_one_partition() -> None:
    """seat R2: every operation is exactly one of mutating (recorded before it is
    spawned) or read-only, the kill is mutating, and the journal validator takes its
    vocabulary from the supervisor."""

    assert supervise.MUTATING_OPERATIONS.isdisjoint(supervise.READ_ONLY_OPERATIONS)
    assert supervise.MUTATING_OPERATIONS | supervise.READ_ONLY_OPERATIONS == supervise.OPERATIONS
    assert "kill" in supervise.MUTATING_OPERATIONS and "census" not in supervise.OPERATIONS

    def valid(**fields: object) -> bool:
        item = {"op": "kill", "argv": [], "boot_id": "b", "at": "t", "state": "launched",
                "token": _TOKEN, **fields}
        return wrkslots._valid_policy_member("abandoned", [item])

    assert valid()
    assert valid(state="bound", pid=1, start=2) and valid(state="abandoned", pid=1, start=2)
    assert not valid(op="scan")                    # not an operation (the pass is gone)
    assert not valid(op="mount")                   # an exec helper needs its argv
    assert valid(op="mount", argv=["mount", "x"])
    assert not valid(state="bound")                # bound needs pid and start
    assert not valid(pid=1, start=2)               # launched carries neither
    assert not valid(token="short")


def test_r2_the_kill_is_recorded_before_it_runs_and_bound_before_it_acts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """seat R2: the supervised kill goes through the recorder exactly as a privileged
    command: no recorder, or a failing one, means it is never spawned; recorded, its
    events are launched -> bound -> finished."""

    spawned: list[object] = []
    real_popen = subprocess.Popen
    monkeypatch.setattr(
        subprocess, "Popen",
        lambda *a, **k: spawned.append(a) or real_popen(*a, **k),  # type: ignore[func-returns-value]
    )
    payload = {"cgroup_dir": str(tmp_path / "missing.slice"), "unified": True}
    with supervise.scope():
        with pytest.raises(supervise.NotRecorded, match="no journal is open"):
            supervise.call("kill", payload, timeout=30, result="kill-timeout")
        token = supervise.LAUNCH_RECORDER.set(_Recorder(fail=True))
        try:
            with pytest.raises(supervise.NotRecorded, match="could not be recorded"):
                supervise.call("kill", payload, timeout=30, result="kill-timeout")
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
        assert spawned == []
        recorder = _Recorder()
        token = supervise.LAUNCH_RECORDER.set(recorder)
        try:
            value = cast("dict[str, object]", supervise.call("kill", payload, timeout=30, result="kill-timeout"))
        finally:
            supervise.LAUNCH_RECORDER.reset(token)
    assert value["state"] == "absent"
    assert [kind for kind, _ in recorder.events] == ["launched", "bound", "finished"]
    launched = recorder.events[0][1]
    assert launched["op"] == "kill" and launched["argv"] == [] and len(spawned) == 1


def test_r2_after_an_abandonment_no_mutating_helper_is_recorded_or_spawned(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """seat R2 (the seat's goalpost note): once a helper is abandoned the scope is
    tainted; a mutating privileged command AND the mutating kill then refuse with no
    recorder event and no spawn."""

    recorder = _Recorder()
    with supervise.scope():
        token = supervise.LAUNCH_RECORDER.set(recorder)
        try:
            with pytest.raises(supervise.Abandoned) as caught:
                supervise.run_command(["sleep", "600"], op="delete", timeout=0.3, result="delete-timeout")
            helper = caught.value.helper
            try:
                events = len(recorder.events)
                spawned: list[object] = []
                real_popen = subprocess.Popen
                monkeypatch.setattr(
                    subprocess, "Popen",
                    lambda *a, **k: spawned.append(a) or real_popen(*a, **k),  # type: ignore[func-returns-value]
                )
                with pytest.raises(supervise.Tainted):
                    supervise.run_command(["mount", "x"], op="mount", timeout=5, result="mount-timeout")
                with pytest.raises(supervise.Tainted):
                    supervise.call("kill", {"cgroup_dir": "/nowhere"}, timeout=5, result="kill-timeout")
                assert len(recorder.events) == events and spawned == []
            finally:
                _reap_literal(helper.pid)
        finally:
            supervise.LAUNCH_RECORDER.reset(token)


@pytest.mark.parametrize("failure", ["oserror", "stateerror", "malformed"])
def test_r2_a_stale_journal_write_refuses_when_the_recorded_helpers_cannot_be_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, failure: str
) -> None:
    """seat R2: an in-memory journal copy older than the helper record is written over
    the file only after the file's helpers are carried into it. When the file cannot be
    read (injected OSError or StateError) or parsed, the write refuses and the file -- the
    helper barrier included -- stays byte for byte; with a readable file the helper is
    carried (the file's copy wins)."""

    project, _repository, journal_path, _sentinel = _interrupted_unit_proof_teardown(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    stale = cast("dict[str, object]", json.loads(journal_path.read_text(encoding="utf-8")))
    entry = {"op": "delete", "argv": ["sleep", "3600.2121"], "boot_id": _boot(), "at": "t",
             "state": "bound", "pid": 2_147_483_000, "start": 1, "token": _TOKEN}
    _record_helper(project, journal_path, entry)
    if failure == "malformed":
        journal_path.write_text('{"kind": "finish", ')
    before = journal_path.read_bytes()
    real_read = wrkslots._read_bounded_regular_file

    def failing(path: Path, *args: object, **kwargs: object) -> bytes:
        if Path(path) == journal_path and failure == "oserror":
            raise OSError("injected read failure")
        if Path(path) == journal_path and failure == "stateerror":
            raise wrkslots.StateError("injected state failure")
        return real_read(path, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_read_bounded_regular_file", failing)
    with pytest.raises(wrkslots.Refusal, match="could not be read to carry its recorded helpers"):
        wrkslots._write_journal(config, stale, journal_path=journal_path)
    assert journal_path.read_bytes() == before
    if failure == "oserror":
        monkeypatch.undo()
        wrkslots._write_journal(config, stale, journal_path=journal_path)
        assert cast("dict[str, object]", _policy(journal_path))["abandoned"] == [entry]


def _placed_on_a_bind(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, canonical: Path) -> None:
    """Make val1 look placed on a worktrees-image bind (canonical or fenced path), with a
    consistent mount identity, so a unit-proof remove reaches the delete step's kill."""

    def bind_slot(_config: object, path: object) -> str | None:
        name = Path(str(path)).name
        return "val1" if Path(str(path)) == canonical or name.startswith(".val1.fenced.") else None

    monkeypatch.setattr(wrkslots, "_worktrees_bind_slot", bind_slot)
    monkeypatch.setattr(
        worktreesimage, "load_bind_records", lambda *_a: {"val1": worktreesimage.BindRecord("val1")}
    )
    monkeypatch.setattr(worktreesimage, "image_mount_dir", lambda *_a: tmp_path)
    monkeypatch.setattr(wrkslots, "_unit_proof_subvolume_identity", lambda *_a: ("0:83", "/val1"))
    monkeypatch.setattr(wrkslots, "_refresh_owned_mounts", lambda *_a: None)

    def relocate(*args: object, once: bool = False, on_underlay: object = None) -> None:
        source, destination = cast(Path, args[3]), cast(Path, args[4])
        source.rename(destination)  # the (stubbed) bind moves with its directory
        if callable(on_underlay):
            on_underlay(destination)

    monkeypatch.setattr(worktreesimage, "relocate_bind", relocate)


def test_s1_the_forward_kill_runs_after_the_hold_and_the_finish_journal_and_records_there(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seat S1 (the lead, 11:14 AM ET): the kill is step 1 of the DELETE step. When it is
    launched the slot is already held and its finish journal (with x.removal_policy)
    exists, and the kill's recorder is that finish journal -- so an older reader never
    sees a recorded kill without a held finish journal beside it. The seal carries the
    unit-proof policy and no helper member."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    _placed_on_a_bind(monkeypatch, tmp_path, canonical)
    _in_process_recovery_stubs(monkeypatch)
    seen: list[dict[str, object]] = []

    def kill_spy(slot: str, report: dict[str, object], **_k: object) -> None:
        (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
        recorder = supervise.LAUNCH_RECORDER.get()
        seal = cast("dict[str, object]", json.loads(
            wrkslots._validate_batch_seal_journal_path(config).read_text()
        ))
        seen.append({
            "slot": slot,
            "policy": cast("dict[str, object]", _policy(journal))["policy"],
            "held": _held(project),
            "recorder": type(recorder).__name__,
            "recorder_journal": getattr(recorder, "journal_path", None) == journal,
            "seal_x": sorted(cast("dict[str, object]", seal["x"])),
            "seal_policy": cast("dict[str, object]", seal["x"]).get("removal_policy"),
        })
        raise unitproof.UnitProofError(unitproof.CGROUP_NOT_EMPTY, "stop here (test)")

    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", kill_spy)
    code = wrkslots.main(
        ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
         "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1"]
    )
    output = capsys.readouterr()
    assert code != 0
    assert seen == [{
        "slot": "val1", "policy": "unit-proof", "held": True, "recorder": "_HelperJournal",
        "recorder_journal": True, "seal_x": ["operator", "removal_policy"],
        "seal_policy": {"policy": "unit-proof"},
    }], output.out + output.err


# ------------------------------------------------ #2392 seat R3: bounded admin inventory


def _admin_tree(tmp_path: Path) -> tuple[Path, Path, Path]:
    """common/worktrees/wt1 naming ``checkout``, with module repositories mod,
    path/seg (a submodule name with a path segment) and mod/inner (nested)."""

    common = tmp_path / "common"
    checkout = tmp_path / "checkout"
    admin = common / "worktrees" / "wt1"
    admin.mkdir(parents=True)
    (admin / "gitdir").write_text(f"{checkout}/.git\n")
    (common / "worktrees" / "other").mkdir()
    (common / "worktrees" / "other" / "gitdir").write_text("/elsewhere/.git\n")
    for module in ("modules/mod", "modules/path/seg", "modules/mod/modules/inner"):
        (admin / module / "objects").mkdir(parents=True)
        (admin / module / "HEAD").write_text("ref: refs/heads/main\n")
    return common, checkout, admin


def test_r3_the_inventory_lists_every_module_repository_when_complete(tmp_path: Path) -> None:
    common, checkout, admin = _admin_tree(tmp_path)
    result = supervise.admin_inventory(
        common, [f"{checkout}/.git"], max_entries=4096, max_depth=16, seconds=60
    )
    assert result == {
        "complete": True,
        "modules": [["mod", str(admin / "modules/mod")],
                    ["mod/inner", str(admin / "modules/mod/modules/inner")],
                    ["path/seg", str(admin / "modules/path/seg")]],
        "reasons": [],
    }
    assert supervise.admin_inventory(
        common, ["/no/such/.git"], max_entries=4096, max_depth=16, seconds=60
    ) == {"complete": True, "modules": [], "reasons": []}


@pytest.mark.parametrize(
    "case",
    [pytest.param("unreadable", marks=_UNREADABLE_NEEDS_HOST), "entries", "depth", "symlink-loop",
     "symlink-modules", "deadline"],
)
def test_r3_an_incomplete_inventory_is_unknown_by_name_never_a_shorter_list(
    tmp_path: Path, case: str
) -> None:
    """seat R3: an unreadable directory, the entry or depth bound, a symlink (a loop
    under modules/, or modules/ itself) and the deadline each make the inventory
    incomplete with the cause named; a symlink is never traversed."""

    common, checkout, admin = _admin_tree(tmp_path)
    limits = {"max_entries": 4096, "max_depth": 16, "seconds": 60.0}
    expected = ""
    if case == "unreadable":
        (admin / "modules/path").chmod(0)
        expected = f"{admin / 'modules/path'}: Permission denied"
    elif case == "entries":
        limits["max_entries"] = 3
        expected = "over 3 entries"
    elif case == "depth":
        limits["max_depth"] = 0
        expected = "deeper than 0 levels"
    elif case == "symlink-loop":
        (admin / "modules/loop").symlink_to("..")
        expected = f"symlink at {admin / 'modules/loop'}: not traversed"
    elif case == "symlink-modules":
        (admin / "modules").rename(tmp_path / "real-modules")
        (admin / "modules").symlink_to(tmp_path / "real-modules")
        expected = f"symlink at {admin / 'modules'}: not traversed"
    else:
        limits["seconds"] = 0.0
        expected = "deadline of 0s reached"
    try:
        result = supervise.admin_inventory(
            common, [f"{checkout}/.git"], max_entries=int(limits["max_entries"]),
            max_depth=int(limits["max_depth"]), seconds=limits["seconds"],
        )
    finally:
        if case == "unreadable":
            (admin / "modules/path").chmod(0o755)
    assert result["complete"] is False
    assert any(expected in reason for reason in cast("list[str]", result["reasons"])), result
    if case == "symlink-loop":
        names = [name for name, _path in cast("list[list[str]]", result["modules"])]
        assert names == sorted(set(names)) and all("loop" not in name for name in names)


def test_r3_the_inventory_runs_in_a_killable_child_and_names_a_failed_lookup(tmp_path: Path) -> None:
    """seat R3: inside a supervise scope the whole discovery (the Git common-directory
    lookup included) runs in a child; a lookup that fails is an unknown inventory with
    its reason, not an empty one."""

    spawned: list[str] = []
    real = supervise._spawn

    def counting(mode: str, op: str, *args: object, **kwargs: object) -> object:
        spawned.append(op)
        return real(mode, op, *args, **kwargs)  # type: ignore[arg-type]

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(supervise, "_spawn", counting)
        with supervise.scope():
            inventory = wrkslots._retained_private_admin(tmp_path / "not-a-repository", (tmp_path / "c",))
    assert spawned == ["inventory"]
    assert inventory.complete is False and inventory.modules == ()
    assert any("common directory of" in reason for reason in inventory.reasons)


# ------------------------------------------------ #2392 seat R4: the permitted proof only


def test_r4_unit_proof_recovery_runs_the_forward_proof_in_order_and_never_the_census(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seats R4/S1/S4 (t7; the lead, 9:02 and 11:14 AM ET): real entry (recover) of an
    interrupted unit-proof teardown with a present checkout runs the recorded-worker
    match first, then the delete step's proof in the forward order -- the strict lock
    admission, the kill of the validation's slice, the one-shot unmount, ONE namespace
    pass, the subvolume delete -- and never the ordinary process census or the operator
    process scan."""

    (tmp_path / "p").mkdir()
    (tmp_path / "host").mkdir()
    project, _repository, journal, _sentinel = _interrupted_unit_proof_teardown(tmp_path / "p")
    _record_helper(project, journal, {
        "op": "delete", "argv": ["sleep", "3600.7171"], "boot_id": "another-boot", "at": "t",
        "state": "abandoned", "pid": 1, "start": 1, "token": _TOKEN,
    })
    _in_process_recovery_stubs(monkeypatch)
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path / "host")
    real_alive = supervise.helpers_alive

    def alive(items: object) -> list[str]:
        calls.append("recorded-worker-match")
        return real_alive(items)  # type: ignore[arg-type]

    def forbidden(name: str) -> object:
        def call(*_a: object, **_k: object) -> object:
            calls.append(name)
            raise AssertionError(f"{name} ran under the unit-proof policy")

        return call

    monkeypatch.setattr(supervise, "helpers_alive", alive)
    monkeypatch.setattr(
        wrkslots, "_unit_proof_kill_step", lambda slot, *_a, **_k: calls.append(f"kill {slot}")
    )
    real_locks = wrkslots._assert_unit_proof_locks

    def locks(*args: object, **kwargs: object) -> None:
        calls.append("lock-admission")
        real_locks(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_assert_unit_proof_locks", locks)
    monkeypatch.setattr(wrkslots, "_capture_process_path_census", forbidden("census"))
    monkeypatch.setattr(wrkslots, "_other_live_wrkslots_processes", forbidden("operator-scan"))

    def finish(
        _config: object, _record: object, journal: dict[str, object], _vcs: object,
        context: wrkslots._FinishContext, *, journal_path: Path,
    ) -> dict[str, object]:
        cleanup = context.private_cleanup
        assert cleanup is not None and cleanup.unit_proof
        assert wrkslots._validate_subvolume_delete_first(
            cast(wrkslots.Config, state["config"]),
            cast(wrkslots.ActiveRecord, state["record"]),
            cast("dict[str, object]", state["journal"]),
            cast(wrkslots._GitVcs, state["vcs"]),
            fenced_slot=cast(Path, state["fenced"]),
            moved_checkouts=[cast(wrkslots.Checkout, state["checkout"])],
            moved_paths={"main": cast(Path, state["fenced"]) / "checkout"},
            removed=set(), removing=set(), journal_path=tmp_path / "host-journal.json",
            registration_probe=False, unit_proof=cleanup,
        )
        return journal

    monkeypatch.setattr(wrkslots, "_finish_remove_paths", finish)
    monkeypatch.setattr(wrkslots, "_finish_state_update", lambda *_a, **_k: None)
    extra = _trap_extra_scans(monkeypatch)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code == 0, output.err
    assert "census" not in calls and "operator-scan" not in calls
    assert extra == [], extra  # seat S2: no operator scan, no /proc host-process count
    proof = [
        call for call in calls
        if call in ("recorded-worker-match", "lock-admission", "unmount-once", "ordinary-umount")
        or call.startswith(("kill ", "scan ", "delete-subvolume"))
    ]
    assert [call.split(" ")[0] for call in proof] == [
        "recorded-worker-match", "lock-admission", "kill", "unmount-once", "delete-subvolume",
    ], calls


def test_r4_the_legacy_recovery_path_is_unchanged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seat R4 (the lead's test, 8:49 AM ET): an interrupted ORDINARY (not unit-proof)
    validate removal still recovers through the ordinary process census of the fenced
    checkout and its slot-use verdict, and never runs the unit-proof kill step."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", env={"WRKSLOTS_TEST_INTERRUPT": "after-path-fence"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    assert _policy(journal) is None  # ordinary removal
    (fenced,) = list(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    _in_process_recovery_stubs(monkeypatch)
    census: list[tuple[str, object]] = []

    class Census:
        def assert_slot_unused(self, path: Path, *_a: object, **_k: object) -> None:
            census.append(("verdict", Path(path)))

    def capture(paths: object, **_k: object) -> Census:
        census.append(("capture", tuple(cast("tuple[Path, ...]", paths))))
        return Census()

    def no_kill(*_a: object, **_k: object) -> None:
        raise AssertionError("the unit-proof kill step ran on the legacy path")

    monkeypatch.setattr(wrkslots, "_capture_process_path_census", capture)
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", no_kill)
    recovered = wrkslots.main(
        ["--project-root", str(project), "recover", "--coordinator-authorized",
         "--coordinator-pid", str(os.getpid())]
    )
    captured = capsys.readouterr()
    # The recovery finished, not merely reached the census: while the
    # same-UID census ran for real here, its sudo refusal could stop the
    # recovery after these two entries and nothing noticed.
    assert recovered == 0, captured.err
    assert census[:2] == [("capture", (fenced,)), ("verdict", fenced)], census


@pytest.mark.parametrize("policy", ["legacy", "unit-proof"])
def test_r4_seal_recovery_runs_no_operator_scan_under_the_unit_proof_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, policy: str
) -> None:
    """seat R4 (t8): a seal whose target is absent while its row remains, its actor
    alive. On the legacy path the operator process scan still decides (none found: the
    absent row is resolved). Under the unit-proof policy the scan never runs: the target
    stays unresolved, with the reason named, until the actor has exited."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete",
        *(["--unit-proof"] if policy == "unit-proof" else []),
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-validate-batch-seal-target-planned",
             "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert not list(t.control_directory(project).glob("FINISH.*"))
    config = wrkslots._load_config(str(project), "testhost")
    slot = wrkslots._slot_directory(config, "val1", "validate")
    slot.chmod(0o755)
    slot.rename(tmp_path / "gone-val1")  # the sealed target is absent; its row remains
    scans: list[str] = []

    def operator_scan(*_a: object, **_k: object) -> bool:
        scans.append("operator-scan")
        return False

    monkeypatch.setattr(wrkslots, "_other_live_wrkslots_processes", operator_scan)
    if policy == "legacy":
        seal = json.loads(wrkslots._validate_batch_seal_journal_path(config).read_text())
        assert "removal_policy" not in cast("dict[str, object]", seal["x"])  # absent: legacy
        wrkslots._recover_validate_batch_seal_journal(
            config, recovery_kind=wrkslots._ValidateBatchSealRecoveryKind.SEAL_ONLY, emit=False
        )
        assert scans == ["operator-scan"]
        return
    seal_path = wrkslots._validate_batch_seal_journal_path(config)
    # Seat S2: the policy is durable on the seal itself; nothing is passed in.
    assert cast("dict[str, object]", json.loads(seal_path.read_text())["x"])["removal_policy"] == {
        "policy": "unit-proof"}
    with pytest.raises((wrkslots.Refusal, wrkslots.StateError), match="no operator process scan runs"):
        wrkslots._recover_validate_batch_seal_journal(
            config, recovery_kind=wrkslots._ValidateBatchSealRecoveryKind.SEAL_ONLY, emit=False,
        )
    assert scans == []
    assert seal_path.exists()


# ------------------------------------- #2392 seat S2: the seal's policy is durable


def _trap_extra_scans(monkeypatch: pytest.MonkeyPatch) -> list[str]:
    """Record every operator process scan and every /proc host-process count (both are
    outside the unit-proof route's permitted proof, seat S2)."""

    calls: list[str] = []
    real_scan = wrkslots._other_live_wrkslots_processes
    real_count = wrkslots._host_process_count

    def scan(*args: object, **kwargs: object) -> list[int]:
        calls.append("operator-scan")
        return real_scan(*args, **kwargs)  # type: ignore[arg-type]

    def count() -> int:
        calls.append("host-process-count")
        return real_count()

    monkeypatch.setattr(wrkslots, "_other_live_wrkslots_processes", scan)
    monkeypatch.setattr(wrkslots, "_host_process_count", count)
    return calls


class _Stop(BaseException):
    """A crash at a named seam, in-process (the seam would os._exit in a subprocess)."""


def _stop_at(monkeypatch: pytest.MonkeyPatch, seam: str) -> None:
    def interrupt(point: str) -> None:
        if point == seam:
            raise _Stop(point)

    monkeypatch.setattr(wrkslots, "_interrupt_for_test", interrupt)


def _recover_argv(project: Path) -> list[str]:
    return ["--project-root", str(project), "recover", "--coordinator-authorized",
            "--coordinator-pid", str(os.getpid())]


@pytest.mark.parametrize("policy", ["unit-proof", "legacy"])
def test_s2_public_seal_only_recovery_before_any_kill_follows_the_seals_own_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], policy: str
) -> None:
    """seat S2, route 1: interrupted after the seal and before any kill (no finish
    journal). A fresh public 'recover' is told nothing: under the seal's own
    x.removal_policy it runs NO operator scan and NO /proc host-process count; a seal
    without the member (legacy) still asks the operator scan exactly as before."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    interrupted = t.raw_command_with_census_authority_stub(
        project, "remove", "val1", "--validate-complete",
        *(["--unit-proof"] if policy == "unit-proof" else []),
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-validate-batch-seal-target-planned",
             "WRKSLOTS_TEST_PAST_PLACEMENT_PREFLIGHT": "1"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert not list(t.control_directory(project).glob("FINISH.*"))
    config = wrkslots._load_config(str(project), "testhost")
    seal_path = wrkslots._validate_batch_seal_journal_path(config)
    member = cast("dict[str, object]", json.loads(seal_path.read_text())["x"]).get("removal_policy")
    assert member == ({"policy": "unit-proof"} if policy == "unit-proof" else None)
    calls = _trap_extra_scans(monkeypatch)
    code = wrkslots.main(_recover_argv(project))
    output = capsys.readouterr()
    assert code == 0, output.err
    assert not seal_path.exists()  # the seal-only recovery ran and retired it
    if policy == "unit-proof":
        assert calls == [], calls
    else:
        assert "operator-scan" in calls  # the legacy decision, unchanged


def test_s2_recovery_after_a_crash_after_the_kill_runs_no_extra_scan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seat S2, route 2: a teardown that crashed right after its (successful) kill. A
    fresh 'recover' whose own kill then refuses rolls back and runs its PAIRED seal
    recovery; it runs no operator scan and no /proc host-process count (the policy
    comes from the seal and the finish journal, not from the process)."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    _placed_on_a_bind(monkeypatch, tmp_path, wrkslots._slot_directory(config, "val1", "validate"))
    _in_process_recovery_stubs(monkeypatch)
    _stop_at(monkeypatch, "after-unit-proof-kill")
    with pytest.raises(_Stop):
        wrkslots.main(
            ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
             "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
             "--expected-generation", "1"]
        )
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", lambda _point: None)
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    assert _held(project)

    def kill_refuses(*_a: object, **_k: object) -> None:
        # The recovery's kill refuses, so it rolls back and runs its PAIRED seal
        # recovery: the route whose policy must come from durable state.
        raise unitproof.UnitProofError(unitproof.CGROUP_NOT_EMPTY, "a task stayed (test)")

    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", kill_refuses)
    paired: list[str] = []
    real_seal = wrkslots._recover_validate_batch_seal_journal

    def seal_recovery(*args: object, **kwargs: object) -> bool:
        paired.append(str(kwargs.get("recovery_kind")))
        return real_seal(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_recover_validate_batch_seal_journal", seal_recovery)
    calls = _trap_extra_scans(monkeypatch)
    assert wrkslots.main(_recover_argv(project)) != 0  # route 2
    assert "cgroup-not-empty" in capsys.readouterr().err
    assert paired, "the paired seal recovery did not run"
    capsys.readouterr()
    assert calls == [], calls
    assert calls == [], calls


def test_s2_a_rerun_after_a_crash_that_cleared_the_helper_record_runs_no_extra_scan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """seat S2, route 4: a recovery proves a recorded helper gone (another boot), clears
    the record, and crashes right then. The rerun -- told nothing -- still takes the
    unit-proof route: no operator scan, no /proc host-process count, its paired seal
    recovery included."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    _placed_on_a_bind(monkeypatch, tmp_path, wrkslots._slot_directory(config, "val1", "validate"))
    _in_process_recovery_stubs(monkeypatch)
    _stop_at(monkeypatch, "after-path-fence")
    with pytest.raises(_Stop):
        wrkslots.main(
            ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
             "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
             "--expected-generation", "1"]
        )
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    _record_helper(project, journal, {
        "op": "kill", "argv": [], "boot_id": "another-boot", "at": "t", "state": "abandoned",
        "pid": 1, "start": 1, "token": _TOKEN,
    })
    calls = _trap_extra_scans(monkeypatch)
    _stop_at(monkeypatch, "after-unit-proof-helpers-cleared")
    with pytest.raises(_Stop):
        wrkslots.main(_recover_argv(project))
    assert not cast("dict[str, object]", _policy(journal)).get("abandoned")
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", lambda _point: None)

    def kill_refuses(*_a: object, **_k: object) -> None:
        raise unitproof.UnitProofError(unitproof.CGROUP_NOT_EMPTY, "a task stayed (test)")

    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", kill_refuses)
    assert wrkslots.main(_recover_argv(project)) != 0
    assert "cgroup-not-empty" in capsys.readouterr().err
    assert calls == [], calls


# ------------------------------------- #2392 seat S4: recovery revalidates the locks


@pytest.mark.parametrize("change", ["primary-lock", "second-repository-lock", "unreadable-query"])
def test_s4_a_recovered_teardown_refuses_a_lock_taken_while_interrupted_before_any_kill(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], change: str
) -> None:
    """seat S4: a teardown interrupted after its fence; while it was interrupted an
    operator locked the checkout (in its repository, or only in a second repository the
    registry names), or the lock state became unreadable. The recovery's delete step
    refuses by name at its strict lock admission: zero kill, zero deletion; the journal,
    policy and hold stay."""

    project, _repository, remote = t.make_project(tmp_path)
    assert t.create(project, slot="val1", slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    checkout_name = next(path for path in canonical.iterdir() if (path / ".git").is_file()).name
    _placed_on_a_bind(monkeypatch, tmp_path, canonical)
    _in_process_recovery_stubs(monkeypatch)
    _stop_at(monkeypatch, "after-path-fence")
    with pytest.raises(_Stop):
        wrkslots.main(
            ["--project-root", str(project), "remove", "val1", "--validate-complete", "--unit-proof",
             "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
             "--expected-generation", "1"]
        )
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", lambda _point: None)
    (journal,) = list(t.control_directory(project).glob("FINISH.*val1.journal"))
    (fenced,) = list(t.control_directory(project).parent.glob("**/.val1.fenced.*"))
    fenced_checkout = fenced / checkout_name
    if change == "primary-lock":
        t.git(_repository, "worktree", "lock", "--reason", "operator, meanwhile", str(fenced_checkout))
        expected = "is locked in repository"
    elif change == "second-repository-lock":
        second = _second_registering_repository(project, remote, fenced_checkout)
        expected = f"is locked in repository {second} (operator in the second repository)"
    else:
        def refusing(self: object, repo: Path, path: Path) -> object:
            raise wrkslots.Refusal("git worktree list failed: injected")

        monkeypatch.setattr(wrkslots._GitVcs, "worktree_lock_state", refusing)
        expected = "could not be read (git worktree list failed: injected)"
    killed: list[str] = []
    deleted: list[str] = []
    monkeypatch.setattr(wrkslots, "_unit_proof_kill_step", lambda slot, *_a, **_k: killed.append(slot))
    monkeypatch.setattr(worktreesimage, "delete_slot_subvolume", lambda path: deleted.append(str(path)))
    code = wrkslots.main(_recover_argv(project))
    output = capsys.readouterr()
    assert code != 0
    assert expected in output.err, output.err
    assert killed == [] and deleted == []
    assert journal.exists() and cast("dict[str, object]", _policy(journal))["policy"] == "unit-proof"
    assert _held(project)


# ------------- the real kernel: slave copies go with the host unmount; a private copy is residual A
#
# Since the namespace pass was dropped (#2392, the lead 2026-11-28 5:13 PM ET) this twin no
# longer runs any production scanner: it records, from the fixture's own processes, what the
# kernel does to each kind of copy when the host makes its ONE plain unmount. The private copy
# that remains is the accepted residual the user guide states.

_NS_TWIN = r'''
import hashlib, json, os, subprocess, sys, time
from pathlib import Path
root = Path(sys.argv[1])
root.mkdir(parents=True, exist_ok=False)
img, top, private_mounts = root / "img", root / "top", root / "private-mounts"
for directory in (img, top, private_mounts):
    directory.mkdir()

def run(*argv):
    subprocess.run(argv, check=True, timeout=60)

run("mount", "-t", "tmpfs", "twin-img", str(img)); run("mount", "--make-shared", str(img))
run("mount", "-t", "tmpfs", "twin-top", str(top)); run("mount", "--make-shared", str(top))
subvolume = img / "slot01"
(subvolume / "sub").mkdir(parents=True)
sentinel = subvolume / "sub" / "sentinel"
sentinel.write_text("keep me\n")
target = top / "slot01"
target.mkdir()
holders = {}

def start(name, unshare, script):
    ready = root / f"{name}.ready"
    holders[name] = subprocess.Popen(["unshare", *unshare, "sh", "-c", script + f'; touch "{ready}"; exec sleep 600'])
    deadline = time.monotonic() + 60
    while not ready.exists():
        if holders[name].poll() is not None:
            raise SystemExit(f"holder {name} exited before it was ready: {holders[name].returncode}")
        if time.monotonic() > deadline:
            raise SystemExit(f"holder {name} was not ready within 60s")
        time.sleep(0.05)

def namespace(name):
    return os.readlink(f"/proc/{holders[name].pid}/ns/mnt")

def copies(name):
    lines = Path(f"/proc/{holders[name].pid}/mountinfo").read_text().splitlines()
    return [
        line.split()[4] for line in lines
        if line.split()[2] == device
        and (line.split()[3] == subroot or line.split()[3].startswith(subroot + "/"))
    ]

start("slave-propagated", ["-m", "--propagation", "slave"], "true")
run("mount", "--bind", str(subvolume), str(target))   # the host's slot bind
run("mount", "--make-private", str(target))           # untagged, as the real slot binds
host_line = next(l for l in Path("/proc/self/mountinfo").read_text().splitlines() if f" {target} " in l)
device, subroot = host_line.split()[2], host_line.split()[3]
start("slave-cloned", ["-m", "--propagation", "slave"], "true")
start("nested-userns", ["-Um", "--propagation", "slave"], "true")
start("private", ["-m", "--propagation", "private"],
      f'mkdir -p "{private_mounts}/sub" && mount --bind "{target}/sub" "{private_mounts}/sub"')
before = {name: {"ns": namespace(name), "copies": copies(name)} for name in holders}
sentinel_before = hashlib.sha256(sentinel.read_bytes()).hexdigest()
run("umount", str(target))                            # ONE host unmount, never lazy
after = {name: copies(name) for name in holders}
private_sentinel = Path(f"/proc/{holders['private'].pid}/root") / str(private_mounts).lstrip("/") / "sub" / "sentinel"
private_reads = private_sentinel.read_text()           # residual A: the private copy still works
for proc in holders.values():
    if proc.poll() is None:
        proc.kill(); proc.wait(timeout=60)
print(json.dumps({
    "device": device, "subroot": subroot, "before": before, "after": after,
    "private_reads": private_reads,
    "sentinel_unchanged": hashlib.sha256(sentinel.read_bytes()).hexdigest() == sentinel_before,
}))
'''


#: The twin's namespaces (seat U1): user, mount and PID namespaces with a fresh /proc; the
#: forked namespace init is bound to the wrapper (--kill-child=KILL sets its parent-death
#: signal), so when the wrapper dies -- a test timeout kills it -- the init dies and with it
#: every process of the PID namespace.
_TWIN_UNSHARE = ["unshare", "-Urmpf", "--mount-proc", "--kill-child=KILL"]


def _require_twin_namespaces() -> None:
    """The twins' one named capability skip: only "unshare -Urmpf true" failing with
    EPERM, ENOSYS or EINVAL (or no unshare(1) at all) skips, naming the capability and
    the OS error. Any other probe failure fails."""

    import shutil

    if shutil.which("unshare") is None:
        pytest.skip("capability missing: the unshare(1) program is not installed")
    probe = subprocess.run(_TWIN_UNSHARE + ["true"],
                           capture_output=True, text=True, timeout=60, check=False)
    if probe.returncode != 0:
        reason = probe.stderr.strip()
        if any(text in reason for text in ("Operation not permitted", "Function not implemented",
                                           "Invalid argument")):
            pytest.skip(f"capability missing: unprivileged user+mount+PID namespaces "
                        f"({' '.join(_TWIN_UNSHARE)} true: {reason})")
        pytest.fail(f"unshare probe failed unexpectedly (rc {probe.returncode}): {reason}")


def test_real_kernel_slave_copies_go_with_the_host_unmount_and_a_private_copy_is_residual_a(
    tmp_path: Path,
) -> None:
    """The real kernel (unprivileged user + mount + PID namespaces, a fresh /proc):
    four namespaces hold copies of a slot-like bind -- slave created before it (the copy
    arrives by propagation), slave cloned after it, a nested user namespace (locked
    copies, as rootless podman's pause) and a PRIVATE one that also binds a subdirectory.
    After ONE non-lazy host unmount the three slave copies are gone with it. The private
    copy and its subdirectory bind remain and still read the checkout: that is residual A,
    which unit-proof removal accepts and the user guide states (there is no namespace
    pass to refuse it). The sentinel is unchanged."""

    _require_twin_namespaces()
    run = subprocess.run(
        _TWIN_UNSHARE + [sys.executable, "-I", "-c", _NS_TWIN, str(tmp_path / "ns")],
        capture_output=True, text=True, timeout=300, check=False,
    )
    assert run.returncode == 0, run.stderr[-4000:]
    data = cast("dict[str, object]", json.loads(run.stdout.strip().splitlines()[-1]))
    before = cast("dict[str, dict[str, object]]", data["before"])
    after = cast("dict[str, list[str]]", data["after"])
    assert len({info["ns"] for info in before.values()}) == 4  # four distinct namespaces
    assert all(before[name]["copies"] for name in before)  # every one held a copy
    for name in ("slave-propagated", "slave-cloned", "nested-userns"):
        assert after[name] == [], (name, after[name])  # gone with the host unmount
    assert len(after["private"]) == 2  # residual A: the private copy and its subdirectory bind
    assert data["private_reads"] == "keep me\n"  # ... and it still reads the checkout
    assert data["sentinel_unchanged"] is True


def test_real_kernel_twin_timeout_takes_down_the_whole_namespace_tree(tmp_path: Path) -> None:
    """seat U1: the twin's timeout contains its forked process tree. A deliberately
    waiting fixture (the same unshare invocation; its namespace init forks two waiters
    and waits forever) hits a timeout (Popen.wait(timeout=1)), and its wrapper is then
    killed exactly as subprocess.run kills it on a timeout (kill + wait); every recorded
    descendant -- found on the host by its unique command line -- must then be gone.
    Same named capability skip as the twin; anything else fails. Named residual: a
    task in uninterruptible sleep outlives SIGKILL until its kernel call returns; the
    waiters here are interruptible, and a residual of that kind would FAIL this test,
    never skip it."""

    _require_twin_namespaces()
    _require_pidfds()
    marker = f"3600.{os.getpid() % 100000}{time.monotonic_ns() % 1000}"
    ready = tmp_path / "ready"
    script = (f'sleep {marker} & sleep {marker} & touch "{ready}"; wait')
    waiters = _FixtureWaiters()
    process = subprocess.Popen(_TWIN_UNSHARE + ["sh", "-c", script])
    try:
        _assert_the_namespace_tree_dies_with_its_wrapper(process, ready, marker, waiters)
    finally:
        # A regression (the containment flag removed) fails the assertion above and
        # would leave the fixture's own waiters alive. They are ended ONLY through the
        # pidfds taken while they were known fixture members (the seat's P2 on
        # 4c847caa): a waiter already proved gone is not signalled at all, and the
        # pidfd of one that exited reaches nobody, even if its pid number was reused.
        waiters.kill_unproven()
        waiters.close()


def _assert_the_namespace_tree_dies_with_its_wrapper(
    process: subprocess.Popen[bytes], ready: Path, marker: str, waiters: _FixtureWaiters
) -> None:
    argv = ["sleep", marker]
    try:
        deadline = time.monotonic() + 60
        found = _processes_running(argv)
        while not ready.exists() or len(found) < 2:
            assert process.poll() is None, f"the fixture exited early: {process.returncode}"
            assert time.monotonic() < deadline, f"the waiting fixture was not ready within 60s: {found}"
            time.sleep(0.05)
            found = _processes_running(argv)
        assert len(found) == 2, found  # the recorded descendants, by host pid
        for pid in found:  # handles taken while the wrapper and its init still run
            waiters.adopt(pid, argv)
        with pytest.raises(subprocess.TimeoutExpired):
            process.wait(timeout=1)  # it waits forever: the timeout path
    finally:
        process.kill()  # what subprocess.run does to the wrapper on its timeout
        process.wait(timeout=60)
    alive = [pid for pid in waiters.pids() if not waiters.wait_gone(pid, 30.0)]
    assert alive == [], alive
    assert _processes_running(argv) == []


# --------------------------- fixture process handles that cannot reach a replacement (P2, 4c847caa)


class _FixtureWaiters:
    """Handles on a fixture's own processes that can never reach another process.

    Each handle is a pidfd, taken while the process is a known fixture member and
    verified after it is taken: the command line read through ``/proc/PID`` must be
    the fixture's, and a null signal through the pidfd must still find the process
    alive AFTER that read, so the pid named the pidfd's own process during the read.
    Cleanup signals ONLY through these pidfds. The kernel answers ESRCH for the pidfd
    of a process that has exited and delivers to nobody, even when the pid number now
    names a different process. There is no numeric-pid fallback, and a process already
    proved gone (its pidfd polled readable) is not signalled at all. (Self-contained:
    the real pid-reuse test runs this class's source inside a PID namespace.)"""

    def __init__(self) -> None:
        self._fds: dict[int, int] = {}
        self.gone: set[int] = set()

    def pids(self) -> list[int]:
        return list(self._fds)

    def adopt(self, pid: int, argv: list[str]) -> None:
        fd = os.pidfd_open(pid)
        try:
            seen = self._cmdline_once_published(pid, fd)
            signal.pidfd_send_signal(fd, 0)  # still alive after the read: same process
        except BaseException:
            os.close(fd)
            raise
        if seen != [part.encode() for part in argv]:
            os.close(fd)
            raise AssertionError(f"pid {pid} is not the fixture's {argv}: {seen!r}")
        self._fds[pid] = fd

    @staticmethod
    def _cmdline_once_published(pid: int, fd: int) -> list[bytes]:
        """The command line, once the kernel shows one (#2392 gate red on 311a1f05).

        Popen returns when the child's close-on-exec pipe closes, and the kernel closes
        it in begin_new_exec, BEFORE the new image's argument area is published
        (create_elf_tables sets mm->arg_start/arg_end later): a read in that window is
        EMPTY. An empty read is never compared: it is waited out, by condition (the
        pidfd turning readable means the process exited instead, which fails at once;
        the bound is a hang backstop only). A non-empty read is compared exactly."""

        poller = select.poll()
        poller.register(fd, select.POLLIN)
        deadline = time.monotonic() + 600.0
        while True:
            with open(f"/proc/{pid}/cmdline", "rb") as handle:
                raw = handle.read()
            if raw:
                return raw.rstrip(b"\0").split(b"\0")
            if poller.poll(10):
                raise AssertionError(f"pid {pid} exited before its command line was published")
            if time.monotonic() > deadline:
                raise AssertionError(f"pid {pid} published no command line within the hang backstop")

    def wait_gone(self, pid: int, seconds: float) -> bool:
        poller = select.poll()
        poller.register(self._fds[pid], select.POLLIN)
        if poller.poll(int(seconds * 1000)):
            self.gone.add(pid)
            return True
        return False

    def kill_unproven(self, sig: int = signal.SIGKILL) -> list[int]:
        signalled: list[int] = []
        for pid, fd in self._fds.items():
            if pid in self.gone:
                continue
            try:
                signal.pidfd_send_signal(fd, sig)
            except ProcessLookupError:
                self.gone.add(pid)  # it exited: the kernel signalled nobody
                continue
            signalled.append(pid)
        return signalled

    def close(self) -> None:
        for fd in self._fds.values():
            os.close(fd)
        self._fds.clear()


def _require_pidfds() -> None:
    """The fixture handles' named capability: pidfds (Linux 5.3). Without them the test
    SKIPS before any fixture starts; it never falls back to numeric pids."""

    if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
        pytest.skip("capability missing: pidfds (os.pidfd_open, signal.pidfd_send_signal)")
    try:
        os.close(os.pidfd_open(os.getpid()))
    except OSError as exc:
        if exc.errno == errno.ENOSYS:
            pytest.skip(f"capability missing: pidfd_open(2) ({exc})")
        raise


def _stopped_not_killed(pid: int) -> bool:
    """True when ``pid`` (our unreaped child) stops on OUR SIGSTOP: it had received no
    SIGKILL before it. A SIGKILL sent earlier -- by a cleanup -- would have ended it, and
    SIGSTOP cannot be ignored, so this needs no clock."""

    os.kill(pid, signal.SIGSTOP)
    _, status = os.waitpid(pid, os.WUNTRACED)
    return os.WIFSTOPPED(status)


def test_fixture_waiters_wait_out_the_exec_window_and_never_compare_an_empty_read(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2392 gate red on 311a1f05 (python.wrkslots.shard-3): adopt read /proc/PID/cmdline
    right after Popen returned and got [b''] -- the child was inside exec, past the
    close-on-exec pipe but before the kernel published its new argument area. Forced
    here: the first read returns empty. The handle waits for the command line and then
    compares it (on 311a1f05 it raised "is not the fixture's ... [b'']"); a process that
    exits instead fails at once, not at the backstop."""

    import builtins
    import io

    _require_pidfds()
    marker = f"3600.{os.getpid() % 100000}{time.monotonic_ns() % 1000}3"
    argv = ["sleep", marker]
    child = subprocess.Popen(argv)
    waiters = _FixtureWaiters()
    real_open = builtins.open
    empty_reads: list[str] = []

    def first_read_empty(file: object, *args: object, **kwargs: object) -> object:
        if file == f"/proc/{child.pid}/cmdline" and not empty_reads:
            empty_reads.append(str(file))
            return io.BytesIO(b"")
        return real_open(file, *args, **kwargs)  # type: ignore[call-overload]

    try:
        monkeypatch.setattr(builtins, "open", first_read_empty)
        waiters.adopt(child.pid, argv)
        monkeypatch.undo()
        assert empty_reads == [f"/proc/{child.pid}/cmdline"]
        assert waiters.pids() == [child.pid]
    finally:
        monkeypatch.undo()
        waiters.close()
        child.kill()
        child.wait()
    exited = subprocess.Popen(["true"])
    try:
        os.waitid(os.P_PID, exited.pid, os.WEXITED | os.WNOWAIT)  # exited, not reaped
        with pytest.raises(AssertionError, match="exited before its command line was published"):
            _FixtureWaiters().adopt(exited.pid, ["true"])
    finally:
        exited.wait()


def test_fixture_waiters_never_signal_a_gone_or_replaced_waiter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The seat's P2 on 4c847caa, on the host: a waiter that exited and was reaped (its
    pid free for reuse) and a waiter proved gone are adopted fixture members; a
    replacement with the very same command line then runs. Cleanup signals nobody: it
    makes no numeric-pid call at all (os.kill and os.killpg are traps), skips the proved
    waiter without a call, and its one pidfd signal, to the reaped waiter, reaches no
    process (ESRCH). The replacement then stops on our own SIGSTOP, which proves it got
    no SIGKILL. A process that is not the fixture's is refused a handle."""

    _require_pidfds()
    marker = f"3600.{os.getpid() % 100000}{time.monotonic_ns() % 1000}7"
    argv = ["sleep", marker]
    waiters = _FixtureWaiters()
    started: list[subprocess.Popen[bytes]] = []
    try:
        reaped = subprocess.Popen(argv)
        started.append(reaped)
        proved = subprocess.Popen(argv)
        started.append(proved)
        waiters.adopt(reaped.pid, argv)
        waiters.adopt(proved.pid, argv)
        reaped.kill()
        reaped.wait(timeout=60)  # reaped: its pid may now be given to anyone
        proved.kill()
        assert waiters.wait_gone(proved.pid, 60.0)
        proved.wait(timeout=60)
        replacement = subprocess.Popen(argv)  # looks exactly like a reused waiter
        started.append(replacement)
        with pytest.raises(AssertionError, match="is not the fixture's"):
            waiters.adopt(replacement.pid, ["sleep", f"{marker}9"])
        assert sorted(waiters.pids()) == sorted([reaped.pid, proved.pid])
        tried: list[int] = []
        real_send = signal.pidfd_send_signal

        def numeric(*_args: object) -> None:
            raise AssertionError("cleanup signalled a numeric pid")

        def spy(fd: int, sig: int, *rest: object) -> None:
            tried.append(fd)
            real_send(fd, sig)

        with monkeypatch.context() as patch:
            patch.setattr(os, "kill", numeric)
            patch.setattr(os, "killpg", numeric)
            patch.setattr(signal, "pidfd_send_signal", spy)
            assert waiters.kill_unproven() == []  # nothing was signalled
        assert len(tried) == 1  # only the reaped waiter's pidfd, which answered ESRCH
        assert waiters.gone == {reaped.pid, proved.pid}
        assert _stopped_not_killed(replacement.pid)
    finally:
        waiters.close()
        for child in started:  # our own unreaped children: their pids cannot be reused
            if child.poll() is None:
                child.kill()
                child.wait(timeout=60)


_PID_REUSE = r"""
import ctypes, json, os, select, signal, struct, sys, time
CLASS_SOURCE
libc = ctypes.CDLL(None, use_errno=True)

def spawn(argv, pid=0):
    # clone3(2) with set_tid: the new process gets exactly ``pid`` in this PID
    # namespace (we hold CAP_SYS_ADMIN in the user namespace that owns it).
    tids = (ctypes.c_int * 1)(pid)
    raw = struct.pack("=11Q", 0, 0, 0, 0, int(signal.SIGCHLD), 0, 0, 0,
                      ctypes.addressof(tids) if pid else 0, 1 if pid else 0, 0)
    buf = ctypes.create_string_buffer(raw, len(raw))
    child = libc.syscall(435, buf, ctypes.c_size_t(len(raw)))
    if child == 0:
        try:
            os.execvp(argv[0], argv)
        finally:
            os._exit(127)
    if child < 0:
        raise OSError(ctypes.get_errno(), "clone3")
    return child

def wait_exec(pid, argv):
    # A clone3 child runs our code until its exec; adopt() rightly refuses it
    # before then, so wait (event-polled, generous bound) for the exec.
    want = [part.encode() for part in argv]
    deadline = time.monotonic() + 60
    while True:
        with open(f"/proc/{pid}/cmdline", "rb") as handle:
            if handle.read().rstrip(b"\0").split(b"\0") == want:
                return
        if time.monotonic() > deadline:
            raise SystemExit(f"process {pid} did not exec {argv} within 60s")
        time.sleep(0.01)

argv = ["sleep", sys.argv[1]]
waiters = _FixtureWaiters()
first = spawn(argv)
wait_exec(first, argv)
waiters.adopt(first, argv)
os.kill(first, signal.SIGKILL)
os.waitpid(first, 0)                  # reaped: its pid is free
second = spawn(argv, pid=first)       # a NEW process with the same pid and command line
wait_exec(second, argv)
signalled = waiters.kill_unproven()
os.kill(second, signal.SIGSTOP)
_, status = os.waitpid(second, os.WUNTRACED)
stopped = os.WIFSTOPPED(status)
os.kill(second, signal.SIGKILL)
os.waitpid(second, 0)
waiters.close()
print(json.dumps({"first": first, "second": second, "signalled": signalled,
                  "gone": sorted(waiters.gone), "stopped": stopped}))
"""


def test_real_kernel_a_reused_pid_receives_no_cleanup_signal() -> None:
    """The seat's P2 on 4c847caa, with a REAL pid reuse: in a fresh user + PID
    namespace a waiter is adopted, killed and reaped, and a new process is created with
    the SAME pid and the same command line (clone3 set_tid). The cleanup, run from the
    class's own source, signals nobody (its pidfd answers ESRCH), and the replacement
    then stops on our SIGSTOP: it received no SIGKILL. Same named capability skip as
    the twin; a clone3 without set_tid support (ENOSYS) is not expected on a supported
    kernel and fails."""

    _require_twin_namespaces()
    _require_pidfds()
    marker = f"3600.{os.getpid() % 100000}{time.monotonic_ns() % 1000}5"
    script = _PID_REUSE.replace("CLASS_SOURCE", inspect.getsource(_FixtureWaiters))
    run = subprocess.run(_TWIN_UNSHARE + [sys.executable, "-I", "-c", script, marker],
                         capture_output=True, text=True, timeout=120, check=False)
    assert run.returncode == 0, run.stderr[-4000:]
    data = cast("dict[str, object]", json.loads(run.stdout.strip().splitlines()[-1]))
    assert data["second"] == data["first"]  # the pid really was reused
    assert data["signalled"] == []  # the cleanup reached nobody
    assert data["gone"] == [data["first"]]  # it knows the adopted waiter exited
    assert data["stopped"] is True  # the replacement got no SIGKILL


# ------------------------- #2392 F2 on every removal route (cold review MUST1)


def _registered_repo(tmp_path: Path) -> Path:
    repository = tmp_path / "repo"
    repository.mkdir()
    t.git(repository, "init", "-q")
    t.git(repository, "commit", "-q", "--allow-empty", "-m", "init")
    return repository


def _add_registration(repository: Path, path: Path, branch: str, *, keep_dir: bool = False) -> None:
    t.git(repository, "worktree", "add", "-q", "-b", branch, str(path))
    if not keep_dir:
        import shutil

        shutil.rmtree(path)  # the test's own scratch: a registration whose path is missing


def _listed(repository: Path) -> str:
    return t.git(repository, "worktree", "list", "--porcelain").stdout


def test_exact_retirement_touches_only_the_named_checkouts_registration(tmp_path: Path) -> None:
    """Only the administrative directory whose gitdir names THIS checkout goes. Another
    path's registration (another slot's, invisible right now), a prefix-sharing path, a
    locked one and one whose path is back are all kept, unchanged."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    other = tmp_path / "slot2" / "product"  # missing here: invisible to this caller
    prefix = tmp_path / "slot1" / "product-x"
    locked = tmp_path / "slot3" / "product"
    back = tmp_path / "slot4" / "product"
    for path, branch in ((target, "b1"), (other, "b2"), (prefix, "b3"), (locked, "b4")):
        _add_registration(repository, path, branch)
    _add_registration(repository, back, "b5", keep_dir=True)
    t.git(repository, "worktree", "lock", "--reason", "someone else", str(locked))
    admin = repository / ".git" / "worktrees"
    before = {entry.name: (entry / "gitdir").read_text() for entry in admin.iterdir()}
    rows = wrkslots._retire_exact_registrations(
        wrkslots._GitVcs(), [repository], [target, locked, back]
    )
    outcome = {str(path): result for _repo, path, result in rows}
    assert outcome == {str(target): "removed", str(locked): "kept-locked", str(back): "kept-path-exists"}
    listed = _listed(repository)
    assert f"worktree {target}\n" not in listed
    for kept in (other, prefix, locked, back):
        assert f"worktree {kept}\n" in listed, kept
    after = {entry.name: (entry / "gitdir").read_text() for entry in admin.iterdir()}
    assert len(after) == len(before) - 1 and all(before[name] == text for name, text in after.items())
    assert not list((repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR).iterdir())


def _swap_before_retire_rename(monkeypatch: pytest.MonkeyPatch, change: object) -> None:
    """Run ``change()`` once, right before the retirement's rename by name."""

    real = wrkslots._renameat_noreplace
    done: list[bool] = []

    def renameat(src_fd: int, src_name: str, dst_fd: int, dst_name: str, label: str) -> None:
        if label.startswith("retire registration") and not done:
            done.append(True)
            cast("types.FunctionType", change)()
        real(src_fd, src_name, dst_fd, dst_name, label)

    monkeypatch.setattr(wrkslots, "_renameat_noreplace", renameat)


def test_exact_retirement_never_removes_a_directory_that_took_the_inspected_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 round-3 review SHOULD2. Between the inspection and the rename by name, this
    checkout's admin directory goes and a DIFFERENT checkout's registration takes its name
    (a concurrent `git worktree add` reusing it). The moved entry is not the directory that
    was inspected, so it is put back and kept: the other checkout's registration survives
    (on 76e7d2d3 it was moved out and deleted)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    other = tmp_path / "slot2" / "product"
    _add_registration(repository, target, "b1")
    _add_registration(repository, other, "b2")
    admin = repository / ".git" / "worktrees"
    by_path = {(entry / "gitdir").read_text().strip(): entry.name for entry in admin.iterdir()}
    mine, theirs = by_path[str(target / ".git")], by_path[str(other / ".git")]
    aside = tmp_path / "mine-went-away"

    def reuse_name() -> None:
        (admin / mine).rename(aside)
        (admin / theirs).rename(admin / mine)

    _swap_before_retire_rename(monkeypatch, reuse_name)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    assert [(path, result) for _repo, path, result in rows] == [
        (target, "kept: the entry moved was not the directory inspected (its name was reused)")
    ]
    assert (admin / mine / "gitdir").read_text().strip() == str(other / ".git")  # put back, intact
    assert not list((repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR).iterdir())


def test_exact_retirement_keeps_a_registration_locked_while_it_was_being_retired(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 round-3 review SHOULD2: a lock taken on the inspected directory after it was
    read and before the move is read again from the moved directory: it is put back and
    kept locked (on 76e7d2d3 it was deleted with its lock)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    _swap_before_retire_rename(monkeypatch, lambda: (entry / "locked").write_text("operator\n"))
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    assert [(path, result) for _repo, path, result in rows] == [(target, "kept-locked")]
    assert (entry / "locked").read_text() == "operator\n"
    assert f"worktree {target}\n" in _listed(repository)


def test_an_error_after_the_move_puts_the_registration_back_and_a_later_pass_keeps_it_locked(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 round-3 follow-up SHOULD2: a lock is taken in the window, then the post-move
    lstat of `locked` fails (EIO). The entry is put back (not left under the plain moved
    name), and a later retirement, with nothing failing, keeps it locked. On 3f9ffa1f it
    stayed at <retired>/<name>.<hex> and the next call's leftover pass deleted the locked
    registration."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    moved: list[bool] = []
    real = wrkslots._renameat_noreplace
    real_lstat = os.lstat

    def renameat(src_fd: int, src_name: str, dst_fd: int, dst_name: str, label: str) -> None:
        if label.startswith("retire registration") and not moved:
            (entry / "locked").write_text("operator\n")
            real(src_fd, src_name, dst_fd, dst_name, label)
            moved.append(True)
            return
        real(src_fd, src_name, dst_fd, dst_name, label)

    def lstat(path: object, *, dir_fd: int | None = None) -> os.stat_result:
        if moved and dir_fd is not None and path == "locked":
            raise OSError(errno.EIO, os.strerror(errno.EIO))
        return real_lstat(path, dir_fd=dir_fd)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_renameat_noreplace", renameat)
    monkeypatch.setattr(os, "lstat", lstat)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    monkeypatch.undo()
    again = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    assert (entry / "locked").exists(), (
        "the locked registration is gone: left under the plain moved name, a later pass deleted it; "
        f"retired dir now {sorted(p.name for p in retired.iterdir())}"
    )
    assert (entry / "locked").read_text() == "operator\n"  # back at worktrees/<name>, lock and all
    assert f"worktree {target}\n" in _listed(repository)
    ((_repo, path, result),) = rows
    assert path == target and result.startswith("kept: it could not be re-checked after the move"), result
    assert [(item[1], item[2]) for item in again] == [(target, "kept-locked")]


def test_the_leftover_pass_never_deletes_a_locked_leftover(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2392 round-3 follow-up SHOULD2: an admin directory left under the retired
    directory (a retirement that stopped after its move) with a `locked` file is kept and
    reported, even though its checkout path is missing (on 3f9ffa1f it was deleted)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    (entry / "locked").write_text("operator\n")
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    retired.mkdir()
    leftover = retired / f"{entry.name}.{'a' * 16}"
    entry.rename(leftover)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    assert (leftover / "locked").exists(), "the locked leftover was deleted"
    assert rows == []
    assert (leftover / "locked").read_text() == "operator\n"
    assert "a leftover is never deleted while it is locked" in capsys.readouterr().err


def test_an_entry_that_can_be_neither_put_back_nor_parked_is_never_deleted_later(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up cold check NIT1/NIT3: the re-check after the move fails (an OSError
    reading its gitdir again) and BOTH the put-back and the park refuse, so the entry keeps
    its plain moved name. It carries no proof marker, so a later pass puts it back instead
    of deleting it on a plain "path missing" (on 2a3a4558 that later pass deleted it)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    real_rename = wrkslots._renameat_noreplace
    real_read = wrkslots._registered_checkout
    reads: list[int] = []

    def renameat(src_fd: int, src_name: str, dst_fd: int, dst_name: str, label: str) -> None:
        if label.startswith(("put back registration", "park registration")):
            raise wrkslots.Refusal(f"cannot {label}: the test refused it")
        real_rename(src_fd, src_name, dst_fd, dst_name, label)

    def read_twice_fails(admin_fd: int, admin: Path) -> Path | None:
        reads.append(1)
        if len(reads) == 2:
            raise OSError(errno.EIO, os.strerror(errno.EIO))
        return real_read(admin_fd, admin)

    monkeypatch.setattr(wrkslots, "_renameat_noreplace", renameat)
    monkeypatch.setattr(wrkslots, "_registered_checkout", read_twice_fails)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    monkeypatch.undo()
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    assert [p.name for p in retired.iterdir() if p.is_dir()] != []  # stranded under its plain name
    wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [])  # a later pass, another checkout
    assert (entry / "gitdir").is_file(), (
        f"the stranded registration was deleted; retired dir now {sorted(p.name for p in retired.iterdir())}"
    )
    assert f"worktree {target}\n" in _listed(repository)
    ((_repo, _path, result),) = rows
    assert "no proof marker" in result, result


def test_an_interrupt_after_the_move_puts_the_registration_back_and_re_raises(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up NIT3: a non-Exception (an interrupt) during the post-move checks puts the
    entry back to worktrees/<name> and re-raises; nothing is deleted."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    real_read = wrkslots._registered_checkout
    reads: list[int] = []

    def interrupted(admin_fd: int, admin: Path) -> Path | None:
        reads.append(1)
        if len(reads) == 2:
            raise KeyboardInterrupt
        return real_read(admin_fd, admin)

    monkeypatch.setattr(wrkslots, "_registered_checkout", interrupted)
    with pytest.raises(KeyboardInterrupt):
        wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    monkeypatch.undo()
    assert (entry / "gitdir").is_file(), "the interrupted retirement did not put the entry back"
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    assert sorted(p.name for p in retired.iterdir()) == []
    assert f"worktree {target}\n" in _listed(repository)


def test_a_marker_written_before_a_failure_never_outlives_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up NIT1: the proof marker is written and then its fsync fails, and both the
    put-back and the park refuse. The marker is removed with the failure, so a later pass puts
    the entry back instead of taking it for a proven retirement (on 61c4e3a7 the marker stayed
    and the later pass deleted the registration)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    real_write = wrkslots._write_retirement_proof
    real_rename = wrkslots._renameat_noreplace

    def write_then_fail(retired_fd: int, moved: str, identity: tuple[int, int]) -> None:
        real_write(retired_fd, moved, identity)
        raise OSError(errno.EIO, "fsync failed after the marker was written")

    def renameat(src_fd: int, src_name: str, dst_fd: int, dst_name: str, label: str) -> None:
        if label.startswith(("put back registration", "park registration")):
            raise wrkslots.Refusal(f"cannot {label}: the test refused it")
        real_rename(src_fd, src_name, dst_fd, dst_name, label)

    monkeypatch.setattr(wrkslots, "_write_retirement_proof", write_then_fail)
    monkeypatch.setattr(wrkslots, "_renameat_noreplace", renameat)
    wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    monkeypatch.undo()
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [])  # a later pass
    assert (entry / "gitdir").is_file(), (
        f"a stale proof marker let a later pass delete it; retired dir now {sorted(p.name for p in retired.iterdir())}"
    )


def test_an_unremovable_marker_gets_a_veto_and_is_never_finished(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up 3 cold check NIT2: the marker is written, its fsync fails, the marker
    cannot be unlinked, and the put-back and the park both refuse. A veto is written beside
    it, so a later pass never finishes that retirement (on 50f3b006 the swallowed unlink left
    a valid marker and the later pass deleted the registration)."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    (entry,) = list((repository / ".git" / "worktrees").iterdir())
    real_write = wrkslots._write_retirement_proof
    real_rename = wrkslots._renameat_noreplace
    real_unlink = os.unlink
    stuck: list[str] = []

    def write_then_fail(retired_fd: int, moved: str, identity: tuple[int, int]) -> None:
        real_write(retired_fd, moved, identity)
        stuck.append(f"{moved}{wrkslots.RETIRED_PROVEN_SUFFIX}")
        raise OSError(errno.EIO, "fsync failed after the marker was written")

    def renameat(src_fd: int, src_name: str, dst_fd: int, dst_name: str, label: str) -> None:
        if label.startswith(("put back registration", "park registration")):
            raise wrkslots.Refusal(f"cannot {label}: the test refused it")
        real_rename(src_fd, src_name, dst_fd, dst_name, label)

    def unlink(path: object, *, dir_fd: int | None = None) -> None:
        if path in stuck:
            raise OSError(errno.EIO, os.strerror(errno.EIO))
        real_unlink(path, dir_fd=dir_fd)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_write_retirement_proof", write_then_fail)
    monkeypatch.setattr(wrkslots, "_renameat_noreplace", renameat)
    monkeypatch.setattr(os, "unlink", unlink)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    monkeypatch.undo()
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [])  # a later pass
    assert (entry / "gitdir").is_file(), (
        f"a later pass finished a retirement whose marker could not be removed; retired dir now "
        f"{sorted(p.name for p in retired.iterdir())}"
    )
    ((_repo, _path, result),) = rows
    assert "a veto keeps any pass from deleting it" in result, result


def test_a_retirement_itself_waits_for_the_retired_directory_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up 3 cold check NIT3: with the leftover pass out of the way, the
    retirement of one registration still takes the lock: held by someone else past the
    backstop, it keeps the registration and says so."""

    import fcntl as _fcntl

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    retired.mkdir()
    monkeypatch.setattr(wrkslots, "_RETIRED_LOCK_BACKSTOP_SECONDS", 0.3)
    monkeypatch.setattr(wrkslots, "_finish_retired_leftovers", lambda *_a, **_k: None)
    holder = os.open(retired, os.O_RDONLY | os.O_DIRECTORY)
    try:
        _fcntl.flock(holder, _fcntl.LOCK_EX)
        rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    finally:
        os.close(holder)
    assert [(item[1], item[2]) for item in rows] == [
        (target, f"kept: {retired} is locked by another retirement; kept")
    ], rows
    assert f"worktree {target}\n" in _listed(repository)


def test_retirements_in_one_repository_take_turns(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2392 follow-up NIT2: a leftover pass or retirement waits for another one holding the
    retired directory's lock, and past the backstop keeps everything and says so (on 61c4e3a7
    it went ahead, so a sweep could unlink a concurrent retirement's marker)."""

    import fcntl as _fcntl

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    retired = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    retired.mkdir()
    monkeypatch.setattr(wrkslots, "_RETIRED_LOCK_BACKSTOP_SECONDS", 0.3)
    holder = os.open(retired, os.O_RDONLY | os.O_DIRECTORY)
    try:
        _fcntl.flock(holder, _fcntl.LOCK_EX)
        rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    finally:
        os.close(holder)
    assert rows == [], rows
    assert "locked by another retirement" in capsys.readouterr().err
    assert f"worktree {target}\n" in _listed(repository)
    again = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    assert [(item[1], item[2]) for item in again] == [(target, "removed")]


@pytest.mark.parametrize("where", ("retired-mkdir", "locked-lstat", "worktrees-lstat"))
def test_exact_retirement_names_an_os_error_and_keeps_the_registration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], where: str
) -> None:
    """#2392 round-3 review SHOULD3: after a proven delete an OS error in the retirement
    (the retired directory cannot be made, e.g. a full disk; a lstat failing with anything
    but ENOENT) keeps the registration and is named; on 76e7d2d3 it escaped as a raw
    OSError, which recover then hit on every retry."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    real_mkdir, real_lstat = os.mkdir, os.lstat

    def mkdir(path: object, mode: int = 0o777, *, dir_fd: int | None = None) -> None:
        if where == "retired-mkdir" and path == wrkslots.RETIRED_REGISTRATIONS_DIR:
            raise OSError(errno.ENOSPC, os.strerror(errno.ENOSPC))
        real_mkdir(path, mode, dir_fd=dir_fd)  # type: ignore[arg-type]

    def lstat(path: object, *, dir_fd: int | None = None) -> os.stat_result:
        if dir_fd is not None and (where, path) in (("locked-lstat", "locked"), ("worktrees-lstat", "worktrees")):
            raise OSError(errno.EIO, os.strerror(errno.EIO))
        return real_lstat(path, dir_fd=dir_fd)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "mkdir", mkdir)
    monkeypatch.setattr(os, "lstat", lstat)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    err = capsys.readouterr().err
    monkeypatch.undo()
    if where == "worktrees-lstat":
        assert rows == [] and "registration-pending:" in err and "Input/output error" in err, err
    else:
        expected = "No space left on device" if where == "retired-mkdir" else "Input/output error"
        ((_repo, path, result),) = rows
        assert path == target and result.startswith("kept: ") and expected in result, result
    assert f"worktree {target}\n" in _listed(repository)


def test_exact_retirement_never_follows_a_symlink_or_crosses_into_another_mount(tmp_path: Path) -> None:
    """The administrative directory is opened by descriptor, never through a symlink: a
    worktrees/<id> that is a symlink to elsewhere is not read and not removed."""

    repository = _registered_repo(tmp_path)
    target = tmp_path / "slot1" / "product"
    _add_registration(repository, target, "b1")
    admin = repository / ".git" / "worktrees"
    (real,) = list(admin.iterdir())
    elsewhere = tmp_path / "elsewhere"
    real.rename(elsewhere)
    (admin / real.name).symlink_to(elsewhere)
    rows = wrkslots._retire_exact_registrations(wrkslots._GitVcs(), [repository], [target])
    assert rows == []
    assert (admin / real.name).is_symlink() and (elsewhere / "gitdir").is_file()


def test_forward_validate_removal_keeps_another_slots_invisible_registration(tmp_path: Path) -> None:
    """MUST1 through the real entry point (the file-by-file validate route, which per-slot
    images and image slots with initialized submodules take): removing val1 retires val1's
    registration only. val2's checkout directory is invisible to the removal (moved away,
    as an unmounted per-slot image is), and its registration -- unlocked, path missing --
    survives; a repository-wide `git worktree prune` dropped it (red on github/main)."""

    project, repository, _remote = t.make_project(tmp_path)
    for slot in ("val1", "val2"):
        assert t.create(project, slot=slot, slot_type="validate", branch=None).returncode == 0
    t.set_original_coordinator_dead(project)
    config = wrkslots._load_config(str(project), "testhost")
    val1 = wrkslots._slot_directory(config, "val1", "validate") / "product"
    val2 = wrkslots._slot_directory(config, "val2", "validate") / "product"
    assert f"worktree {val2}\n" in _listed(repository)
    hidden = tmp_path / "val2-invisible"
    val2.rename(hidden)
    try:
        removed = t.raw_command_with_census_authority_stub(
            project, "remove", "val1", "--validate-complete", "--coordinator-authorized",
            "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
        )
        assert removed.returncode == 0, removed.stderr
        listed = _listed(repository)
        assert f"worktree {val2}\n" in listed, "another slot's registration was pruned"
        assert str(val1) not in listed
    finally:
        hidden.rename(val2)
    assert t.git(val2, "status", "--porcelain").returncode == 0  # val2's checkout still works


# ----------- #2392 cold review (goalpost follow-up): invisible is not deleted


def _in_process_batch_recovery_stubs(monkeypatch: pytest.MonkeyPatch) -> None:
    """The census-authority launcher's stubs (test_lifecycle), for an in-process recover."""

    _in_process_recovery_stubs(monkeypatch)
    empty = wrkslots._ProcessPathCensus((), ())
    monkeypatch.setattr(wrkslots, "_capture_lsof_process_path_census", lambda *_a, **_k: empty)
    monkeypatch.setattr(wrkslots, "_capture_same_uid_process_path_census", lambda *_a, **_k: empty)
    monkeypatch.setattr(
        wrkslots, "_retained_unit_cgroup_members", lambda units, root=None: dict.fromkeys(units, 0)
    )


def test_recover_never_treats_a_checkout_hidden_by_its_storage_as_deleted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The goalpost scenario (a fenced validate checkout also registered, under wrkslots'
    own lock, in a second repository), but the checkout is only INVISIBLE: its storage
    (here a worktrees-image bind record still kept for the slot, with no mount visible at
    the slot's paths) may be mounted where recover cannot see it. Recover refuses by name
    and changes nothing: the own lock, both registrations and the row all stay."""

    project, fenced, foreign, fenced_checkout = t._fenced_validate_with_foreign_registration(
        tmp_path, wrkslots.WORKTREES_IMAGE_LOCK_REASON
    )
    hidden = tmp_path / "storage-mounted-elsewhere"
    fenced.rename(hidden)  # present, but not at the path recover looks at
    monkeypatch.setattr(
        wrkslots,
        "_worktrees_bind_slot",
        lambda _config, path: "target" if path.name == "target" or path.name.startswith(".target.fenced.") else None,
    )
    _in_process_batch_recovery_stubs(monkeypatch)
    foreign_before = _listed(foreign)
    code = wrkslots.main(
        ["--project-root", str(project), "recover", "--slot", "target",
         "--coordinator-pid", str(os.getpid())]
    )
    output = capsys.readouterr()
    assert code != 0
    assert "checkout-not-proven-deleted" in output.err, output.err
    assert "worktrees-image bind record (target) still exists" in output.err
    assert _listed(foreign) == foreign_before  # registration and its lock unchanged
    assert f"worktree {fenced_checkout}\n" in foreign_before and "locked" in foreign_before
    assert "target" in [row["slot"] for row in t.active_slots(project) if isinstance(row, dict)]
    hidden.rename(fenced)
    assert (fenced_checkout / ".git").is_file()  # the checkout itself was never touched


# ---------------- #2392 round-3 review SHOULD1: a missing checkout in a worktrees image


def _image_config(tmp_path: Path, *, direct: bool) -> wrkslots.Config:
    """A fixture project's config with a worktrees-image section (no real image) and a
    slots directory named ``slots``, so the direct layout has a separate validate bind."""

    import dataclasses as _dataclasses

    project, _repository, _remote = t.make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    slots = tmp_path / "managed" / "slots"
    slots.mkdir(parents=True)
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="worktrees.img",
        size_bytes=1 << 30,
        mount_at=worktreesimage.MOUNT_AT_WORKTREES_DIR if direct else worktreesimage.MOUNT_AT_BINDS,
    )
    return _dataclasses.replace(config, worktrees=slots, worktrees_image=settings)


_LOOP_DEVICE = "0:77"


def _real_mount_id(path: Path) -> int:
    """The mount id a lookup of ``path`` really reaches (what the proof compares with)."""

    path.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        return wrkslots._fd_mount_id(fd, str(path))
    finally:
        os.close(fd)


def _image_world(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, config: wrkslots.Config,
    mounts: list[tuple[Path, str, str]], backed_by: Path,
) -> None:
    """A REAL classification input: a fake mount table (``(point, fstype, device)``; the
    first entry comes from /dev/loop7) and a fake /sys/block whose loop7 is backed by
    ``backed_by``. Nothing about the classification itself is mocked."""

    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{backed_by}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    table = [
        slotimage.MountEntry(
            mount_point=point, fstype=fstype, source="/dev/loop7",
            device=device, root="/" if index == 0 else "/validate",
            mount_id=_real_mount_id(point),  # a single layer the path really reaches
        )
        for index, (point, fstype, device) in enumerate(mounts)
    ]
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(table))


@pytest.mark.parametrize(
    "case",
    (
        "binds-unmounted", "binds-sibling-image", "binds-other-backing", "binds-not-btrfs",
        "binds-subvolume-still-there", "binds-proven",
        "direct-unmounted", "direct-validate-bind-missing", "direct-validate-bind-foreign",
        "direct-subvolume-still-there", "direct-proven",
    ),
)
def test_a_missing_slot_checkout_is_proven_deleted_only_by_this_projects_mounted_storage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str,
) -> None:
    """#2392 round-3 review SHOULD1 and its follow-up, through the REAL classification
    (the mount table and /sys/block are faked, current_state is not). The image must be
    mounted at exactly the point the subvolume check reads (<control>/.slots-image, or the
    slots directory in the direct layout), as btrfs from a loop device backed by THIS
    project's image file; the direct layout's validate bind must be a bind of the image's
    validate directory; and the slot's subvolume must be absent. On 3f9ffa1f the
    sibling-image, other-backing and foreign-validate-bind cases were proven deleted."""

    import dataclasses as _dataclasses

    direct = case.startswith("direct")
    config = _image_config(tmp_path, direct=direct)
    if not direct:
        # The usual nesting: the slots directory inside the control directory, so the old
        # current_state point (worktrees.parent/.slots-image) is <control>/.slots-image.
        config = _dataclasses.replace(config, worktrees=config.control / "slots")
    if case == "binds-sibling-image":
        # Nested layout with a slots directory not named 'slots': control == worktrees.
        config = _dataclasses.replace(config, worktrees=config.control)
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    other = tmp_path / "another-project.img"
    other.write_bytes(b"")
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    point = config.worktrees if direct else worktreesimage.image_mount_dir(config.control)
    point.mkdir(parents=True, exist_ok=True)
    external = worktreesimage.validate_external_dir(config.worktrees)
    mounts: list[tuple[Path, str, str]] = []
    backed_by = image
    expected: str | None = "refuse"
    if case == "binds-sibling-image":
        sibling = config.worktrees.parent / worktreesimage.IMAGE_MOUNT_NAME
        sibling.mkdir(exist_ok=True)
        mounts = [(sibling, "btrfs", _LOOP_DEVICE)]
        backed_by = other
        expected = f"not mounted at {point}"
    elif case == "binds-other-backing":
        mounts = [(point, "btrfs", _LOOP_DEVICE)]
        backed_by = other
        expected = "not by this project's image"
    elif case == "binds-not-btrfs":
        mounts = [(point, "ext4", _LOOP_DEVICE)]
    elif case in ("binds-subvolume-still-there", "binds-proven"):
        mounts = [(point, "btrfs", _LOOP_DEVICE)]
        if case == "binds-proven":
            expected = None
        else:
            (point / "val1").mkdir()
    elif case == "direct-validate-bind-missing":
        mounts = [(point, "btrfs", _LOOP_DEVICE)]
    elif case == "direct-validate-bind-foreign":
        mounts = [(point, "btrfs", _LOOP_DEVICE), (external, "btrfs", "0:99")]
        expected = "is not a bind of the image's validate directory"
    elif case in ("direct-subvolume-still-there", "direct-proven"):
        mounts = [(point, "btrfs", _LOOP_DEVICE), (external, "btrfs", _LOOP_DEVICE)]
        if case == "direct-proven":
            expected = None
        else:
            canonical.mkdir(parents=True)
    _image_world(tmp_path, monkeypatch, config, mounts, backed_by)
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if expected is None:
        assert why is None, why
    else:
        assert why is not None, case
        if expected != "refuse":
            assert expected in why, why


def _direct_world(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, config: wrkslots.Config,
    entries: list[slotimage.MountEntry], backing_text: str,
) -> None:
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(backing_text + "\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))


@pytest.mark.parametrize(
    "case",
    ("stacked-bottom-is-the-bind", "stacked-top-listed-first", "stacked-in-no-provable-order",
     "bind-with-the-wrong-root", "backing-file-deleted", "loop-partition", "covered-image-point",
     "covered-validate-point", "single-proper-bind"),
)
def test_the_direct_layout_proof_reads_the_topmost_mount_and_this_images_own_loop(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str,
) -> None:
    """#2392 follow-up cold check SHOULD1 and NIT3, through the real classification. A
    validate bind at the BOTTOM of a stack with an empty mount on top must refuse (the
    topmost layer, ordered by parent ids, decides; on 2a3a4558 the first table entry
    did, so the empty top made the checkout "proven deleted"); a stack in no provable
    order refuses; and a bind on the image device with the wrong root, a "(deleted)"
    backing file and a loop partition all refuse. The single proper bind is the control."""

    config = _image_config(tmp_path, direct=True)
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    external = worktreesimage.validate_external_dir(config.worktrees)
    source = "/dev/loop7p1" if case == "loop-partition" else "/dev/loop7"
    real = _real_mount_id(config.worktrees)
    image_mount = slotimage.MountEntry(
        mount_point=config.worktrees, fstype="btrfs", source=source, device="0:77", root="/",
        mount_id=real, parent_id=1,
    )
    bind = slotimage.MountEntry(
        mount_point=external, fstype="btrfs", source="/dev/loop7", device="0:77",
        root="/elsewhere" if case == "bind-with-the-wrong-root" else "/validate",
        mount_id=_real_mount_id(external), parent_id=2,
    )
    top = slotimage.MountEntry(
        mount_point=external, fstype="tmpfs", source="tmpfs", device="0:88", root="/",
        mount_id=real + 100000, parent_id=bind.mount_id,
    )
    entries = [image_mount, bind]
    if case == "stacked-bottom-is-the-bind":
        entries.append(top)
    elif case == "stacked-top-listed-first":
        entries = [image_mount, top, bind]
    elif case == "stacked-in-no-provable-order":
        entries.append(slotimage.MountEntry(
            mount_point=external, fstype="tmpfs", source="tmpfs", device="0:88", root="/",
        ))
    if case == "covered-image-point":
        # A mount over a PARENT hides the image: the table still lists it, but a
        # lookup of the slots directory reaches another mount (here: any other id).
        entries[0] = slotimage.MountEntry(
            mount_point=config.worktrees, fstype="btrfs", source=source, device="0:77", root="/",
            mount_id=real + 200000, parent_id=1,
        )
    elif case == "covered-validate-point":
        entries[1] = slotimage.MountEntry(
            mount_point=external, fstype="btrfs", source="/dev/loop7", device="0:77", root="/validate",
            mount_id=real + 300000, parent_id=2,
        )
    backing = f"{image} (deleted)" if case == "backing-file-deleted" else str(image)
    _direct_world(tmp_path, monkeypatch, config, entries, backing)
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if case == "single-proper-bind":
        assert why is None, why
        return
    assert why is not None, case
    expected = {
        "stacked-bottom-is-the-bind": "is not a bind of the image's validate directory",
        "stacked-top-listed-first": "is not a bind of the image's validate directory",
        "covered-image-point": "another mount covers it or one of its parents",
        "covered-validate-point": "another mount covers it or one of its parents",
        "stacked-in-no-provable-order": "in no provable order",
        "bind-with-the-wrong-root": "is not a bind of the image's validate directory",
        "backing-file-deleted": "cannot be compared",
        "loop-partition": "not a loop device",
    }[case]
    assert expected in why, why


def test_a_mount_stacked_on_the_image_point_decides_by_its_topmost_layer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up NIT3: in the bind layout, an empty tmpfs stacked on <control>/.slots-image
    over the real image (listed in either order) makes the topmost layer the tmpfs: refused."""

    import dataclasses as _dataclasses

    config = _image_config(tmp_path, direct=False)
    config = _dataclasses.replace(config, worktrees=config.control / "slots")
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    point = worktreesimage.image_mount_dir(config.control)
    real = _real_mount_id(point)
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    lower = slotimage.MountEntry(mount_point=point, fstype="btrfs", source="/dev/loop7", device="0:77",
                                 root="/", mount_id=real + 7, parent_id=1)
    upper = slotimage.MountEntry(mount_point=point, fstype="tmpfs", source="tmpfs", device="0:88",
                                 root="/", mount_id=real, parent_id=real + 7)
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    fenced = wrkslots._slot_directory(config, "val1", "validate").parent / f".val1.fenced.1.{'0' * 32}"
    for table in ([lower, upper], [upper, lower]):
        monkeypatch.setattr(slotimage, "mount_table", lambda table=table: list(table))
        why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
        assert why is not None and "is tmpfs, not the btrfs worktrees image" in why, why


@pytest.mark.parametrize("case", ("tmpfs-over-the-live-bind", "tmpfs-alone", "the-slots-own-bind"))
def test_a_mount_at_the_slot_path_decides_only_as_the_slots_own_visible_storage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    """#2392 follow-up 3 cold check SHOULD-A (bind layout): a mount listed at the slot path
    used to mean "the storage is here, so the missing checkout is gone", whatever the mount
    was. An empty tmpfs stacked over the slot's LIVE bind, or a tmpfs alone, now refuses. Only
    the slot's own bind of <image>/<slot>, as what a lookup reaches, decides (the control).
    On 50f3b006 both tmpfs cases were proven deleted."""

    import dataclasses as _dataclasses

    config = _image_config(tmp_path, direct=False)
    config = _dataclasses.replace(config, worktrees=config.control / "slots")
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    point = worktreesimage.image_mount_dir(config.control)
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    reached = _real_mount_id(canonical)
    image_mount = slotimage.MountEntry(mount_point=point, fstype="btrfs", source="/dev/loop7", device="0:77",
                                       root="/", mount_id=_real_mount_id(point), parent_id=1)
    live_bind = slotimage.MountEntry(mount_point=canonical, fstype="btrfs", source="/dev/loop7", device="0:77",
                                     root="/val1", mount_id=reached if case == "the-slots-own-bind" else reached + 9,
                                     parent_id=2)
    tmpfs = slotimage.MountEntry(mount_point=canonical, fstype="tmpfs", source="tmpfs", device="0:88", root="/",
                                 mount_id=reached, parent_id=live_bind.mount_id if case == "tmpfs-over-the-live-bind" else 3)
    entries = [image_mount] + {
        "tmpfs-over-the-live-bind": [live_bind, tmpfs], "tmpfs-alone": [tmpfs], "the-slots-own-bind": [live_bind],
    }[case]
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if case == "the-slots-own-bind":
        assert why is None, why
    else:
        assert why is not None and "is not the slot's own bind of the image subvolume" in why, why


def test_a_mount_over_the_directory_between_the_image_and_the_slot_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up 3 cold check SHOULD-B (direct layout, slots directory NOT named
    'slots', so the validate directory is inside the image and no bind is checked): a tmpfs
    over <slots>/validate hides the slot's subvolume while the image point itself checks out.
    The absence check now opens that parent and compares its mount id with the image's, and
    reads the names through that descriptor. On 50f3b006 this was proven deleted."""

    import dataclasses as _dataclasses

    config = _image_config(tmp_path, direct=True)
    config = _dataclasses.replace(config, worktrees=config.control / "worktree-root")
    assert config.worktrees_image is not None
    assert worktreesimage.validate_external_dir(config.worktrees) == worktreesimage.validate_image_dir(config.worktrees)
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    canonical.parent.mkdir(parents=True, exist_ok=True)
    real = _real_mount_id(config.worktrees)
    entries = [slotimage.MountEntry(mount_point=config.worktrees, fstype="btrfs", source="/dev/loop7",
                                    device="0:77", root="/", mount_id=real, parent_id=1)]
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))
    assert wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product") is None  # control: nothing covers it
    real_fd_mount_id = wrkslots._fd_mount_id
    covered = str(canonical.parent)

    def covering(fd: int, label: str) -> int:  # a tmpfs mounted over <slots>/validate
        return real + 5 if label == covered else real_fd_mount_id(fd, label)

    monkeypatch.setattr(wrkslots, "_fd_mount_id", covering)
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    assert why is not None and "another mount covers it or one of its parents" in why, why


def test_the_slots_own_bind_at_canonical_proves_nothing_while_the_checkout_is_there(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up 4 cold check SHOULD-2 (bind layout): the caller saw the checkout missing
    under the FENCED path, but the slot's live, visible bind sits at CANONICAL with the checkout
    in it. The storage mount now decides only with the checkout absent THROUGH that verified
    mount; here it is present, so it refuses (on ec2eac91 it was proven deleted)."""

    import dataclasses as _dataclasses

    config = _image_config(tmp_path, direct=False)
    config = _dataclasses.replace(config, worktrees=config.control / "slots")
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    point = worktreesimage.image_mount_dir(config.control)
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    (canonical / "product").mkdir(parents=True)  # the LIVE checkout, in the slot's bind
    entries = [
        slotimage.MountEntry(mount_point=point, fstype="btrfs", source="/dev/loop7", device="0:77",
                             root="/", mount_id=_real_mount_id(point), parent_id=1),
        slotimage.MountEntry(mount_point=canonical, fstype="btrfs", source="/dev/loop7", device="0:77",
                             root="/val1", mount_id=_real_mount_id(canonical), parent_id=2),
    ]
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    assert why is not None and f"its checkout {canonical / 'product'} still exists" in why, why
    (canonical / "product").rmdir()
    assert wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product") is None


@pytest.mark.parametrize("root", ("/sub", "/"))
def test_a_per_slot_image_mount_counts_only_at_the_image_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, root: str
) -> None:
    """#2392 follow-up 4 cold check SHOULD-1: a bind of an EMPTY SUBDIRECTORY of the slot's own
    per-slot image laid over the slot path is the same loop device, and a lookup reaches it;
    it must refuse (on ec2eac91 it proved the live checkout underneath deleted). The image root
    is the control."""

    project, _repository, _remote = t.make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    image = tmp_path / "slot.img"
    image.write_bytes(b"")
    monkeypatch.setattr(wrkslots, "_slot_image_at", lambda _c, _p: types.SimpleNamespace(slot_image=image))
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    entries = [slotimage.MountEntry(mount_point=fenced, fstype="ext4", source="/dev/loop7", device="7:7",
                                    root=root, mount_id=_real_mount_id(fenced), parent_id=1)]
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if root == "/":
        assert why is None, why
    else:
        assert why is not None and "shows /sub of the slot's image, not its root" in why, why


@pytest.mark.parametrize("case", ("tmpfs-over-the-validate-dir", "image-record-without-its-file",
                                  "checkout-at-canonical", "plain-and-gone"))
def test_a_plain_directory_checkout_is_proven_gone_only_through_its_own_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    """#2392 follow-up 4 cold check SHOULD-3: with no worktrees image the function used to prove
    deletion with no check at all. Now a tmpfs over the slots (validate) directory refuses, a
    per-slot image record whose file is gone refuses, and a checkout still present at the
    canonical path refuses; a plain checkout really gone is proven (the control). On ec2eac91
    the first three were proven deleted."""

    project, _repository, _remote = t.make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    fenced.mkdir(parents=True)  # the fenced slot directory, its checkout gone
    expected = None
    if case == "tmpfs-over-the-validate-dir":
        real = wrkslots._fd_mount_id
        covered = str(canonical.parent)
        monkeypatch.setattr(wrkslots, "_fd_mount_id", lambda fd, label: real(fd, label) + (5 if label == covered else 0))
        expected = "not the control directory's mount"
    elif case == "image-record-without-its-file":
        monkeypatch.setattr(wrkslots, "_slot_image_at", lambda _c, _p: types.SimpleNamespace(slot_image=tmp_path / "gone.img"))
        expected = "which is gone; refusing rather than proving"
    elif case == "checkout-at-canonical":
        (canonical / "product").mkdir(parents=True)
        expected = f"its checkout {canonical / 'product'} still exists"
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if expected is None:
        assert why is None, why
    else:
        assert why is not None and expected in why, why


@pytest.mark.parametrize("covered", (False, True))
def test_a_missing_slot_parent_is_judged_on_the_control_directorys_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, covered: bool
) -> None:
    """#2392 follow-up 5 cold check MUST-1 (plain directories): when the slot's parent directory
    is missing, the proof used to `continue` for both slot paths and return "proven". Now the
    nearest existing ancestor must be on the control directory's own mount, and the missing
    component is looked up through it. A mount over that ancestor (simulated: it reports another
    mount id) refuses; on 5d9c3996 it was proven. Uncovered is the control."""

    import dataclasses as _dataclasses

    project, _repository, _remote = t.make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    config = _dataclasses.replace(config, worktrees=config.control / "wt" / "slots")
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    ancestor = canonical.parent.parent
    ancestor.mkdir(parents=True, exist_ok=True)
    assert not canonical.parent.exists()  # the validate directory itself is missing
    if covered:
        real = wrkslots._fd_mount_id
        label = str(ancestor)
        monkeypatch.setattr(wrkslots, "_fd_mount_id", lambda fd, shown: real(fd, shown) + (5 if shown == label else 0))
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    if covered:
        assert why is not None and "another mount covers it or one of its parents" in why, why
    else:
        assert why is None, why


def test_a_bind_record_found_by_its_target_refuses_whatever_its_key(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2392 follow-up 5 cold check SHOULD-1 (bind layout): a relocated unrecorded mount is
    recorded under its mount root's name, so a record keyed X with subvolume X can target this
    slot's canonical path. <image>/<slot> is absent, but <image>/X holds the live checkout; the
    proof used to look only for a record keyed by the slot's name and proved it deleted (on
    5d9c3996). Now any record whose target is the fenced or canonical path refuses."""

    import dataclasses as _dataclasses

    config = _image_config(tmp_path, direct=False)
    config = _dataclasses.replace(config, worktrees=config.control / "slots")
    assert config.worktrees_image is not None
    image = config.worktrees_image.image_file(config.root)
    image.write_bytes(b"")
    point = worktreesimage.image_mount_dir(config.control)
    (point / "X" / "product").mkdir(parents=True)  # the live checkout, in subvolume X
    record = cast("wrkslots.ActiveRecord", types.SimpleNamespace(slot="val1", slot_type="validate"))
    canonical = wrkslots._slot_directory(config, "val1", "validate")
    fenced = canonical.parent / f".val1.fenced.1.{'0' * 32}"
    worktreesimage.save_bind_records(
        config.control, {"X": worktreesimage.BindRecord(subvolume="X", target=str(canonical))}
    )
    entries = [slotimage.MountEntry(mount_point=point, fstype="btrfs", source="/dev/loop7", device="0:77",
                                    root="/", mount_id=_real_mount_id(point), parent_id=1)]
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(f"{image}\n", encoding="utf-8")
    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(entries))
    why = wrkslots._checkout_deletion_unproven(config, record, fenced, fenced / "product")
    assert why is not None and "the worktrees-image bind record X (subvolume X) still targets" in why, why


def test_recovery_reads_the_deletion_proof_again_right_before_the_retirement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2392 follow-up NIT3 (the re-read): the goalpost scenario, in process. The proof
    holds when recover first judges the missing checkout and fails when it is read again
    right before the retirement: the registration is kept and named, not retired (on
    3f9ffa1f, which had no re-read, it was retired)."""

    import shutil as _shutil

    project, fenced, foreign, fenced_checkout = t._fenced_validate_with_foreign_registration(
        tmp_path, wrkslots.WORKTREES_IMAGE_LOCK_REASON
    )
    admin = Path((fenced_checkout / ".git").read_text(encoding="utf-8").removeprefix("gitdir:").strip())
    _shutil.rmtree(admin)
    _shutil.rmtree(fenced)
    calls: list[int] = []

    def proof(_config: object, _record: object, _fenced: object, _checkout: object) -> str | None:
        calls.append(1)
        return None if len(calls) == 1 else "the test made the proof fail at the re-read"

    monkeypatch.setattr(wrkslots, "_checkout_deletion_unproven", proof)
    _in_process_batch_recovery_stubs(monkeypatch)
    wrkslots.main(["--project-root", str(project), "recover", "--slot", "target",
                   "--coordinator-pid", str(os.getpid())])
    output = capsys.readouterr()
    assert len(calls) >= 2, output.err
    assert "just before its retirement the test made the proof fail at the re-read" in output.err, output.err
    assert f"worktree {fenced_checkout}\n" in _listed(foreign)  # kept, not retired
    assert f"registration-removed: {foreign}" not in output.err


# ---------------- #2392 F1 on the default route (cold review MUST2): the state home


def _state_home_project(tmp_path: Path) -> tuple[Path, Path]:
    """A project and the slot-state home of an archived-looking agent slot 'gone1'."""

    project, _repository, _remote = t.make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    home = wrkslots._slot_state_home(config, "agent", "gone1")
    (home / "cache").mkdir(parents=True)
    (home / "cache" / "own.txt").write_text("own\n", encoding="utf-8")
    return project, home


def _reclaim_in_namespace(project: Path, setup: str) -> dict[str, object]:
    """Run ``_reclaim_slot_state_home`` in an unprivileged user+mount namespace after
    ``setup`` (Python run there first, with ``home`` and ``mount_bind`` in scope)."""

    import shutil as _shutil
    import textwrap as _textwrap

    unshare = _shutil.which("unshare")
    if unshare is None or subprocess.run([unshare, "-U", "-m", "-r", "true"], capture_output=True).returncode:
        pytest.skip("no unprivileged user+mount namespace")
    code = _textwrap.dedent(f"""
        import json, os, subprocess, sys
        from pathlib import Path
        sys.path.insert(0, {str(t.PY_ROOT)!r})
        os.environ["WRKSLOTS_INIT_REPRESENTATION"] = "worktree"
        from wrkslots import cli
        config = cli._load_config({str(project)!r}, "testhost")
        home = cli._slot_state_home(config, "agent", "gone1")
        def mount_bind(source, target):
            subprocess.run(["mount", "--bind", str(source), str(target)], check=True)
    """) + _textwrap.dedent(setup) + _textwrap.dedent("""
        error = None
        try:
            result = cli._reclaim_slot_state_home(config, "agent", "gone1")
        except BaseException as exc:
            result, error = None, f"{type(exc).__name__}: {exc}"
        print(json.dumps({"result": result, "error": error}))
    """)
    run = subprocess.run([unshare, "-U", "-m", "-r", sys.executable, "-c", code],
                         capture_output=True, text=True)
    assert run.returncode == 0, run.stderr[-3000:]
    outcome = cast("dict[str, object]", json.loads(run.stdout.strip().splitlines()[-1]))
    outcome["stderr"] = run.stderr
    return outcome


def test_state_home_control_an_ordinary_home_is_deleted_with_no_leftover(tmp_path: Path) -> None:
    project, home = _state_home_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    assert wrkslots._reclaim_slot_state_home(config, "agent", "gone1") is True
    assert not home.exists()
    assert not [p for p in home.parent.iterdir() if p.name.startswith(".reclaim-")]


def test_state_home_bind_mount_beneath_it_keeps_its_source(tmp_path: Path) -> None:
    """The real hazard: shutil.rmtree recursed through a bind beneath the home and
    deleted the bound source's files (red on github/main)."""

    project, home = _state_home_project(tmp_path)
    victim = tmp_path / "victim"
    victim.mkdir()
    (victim / "precious.txt").write_text("precious\n", encoding="utf-8")
    outcome = _reclaim_in_namespace(
        project, f'(home / "bound").mkdir()\nmount_bind({str(victim)!r}, home / "bound")\n'
    )
    assert (victim / "precious.txt").read_text(encoding="utf-8") == "precious\n", outcome
    assert outcome["result"] is False and outcome["error"] is None, outcome
    assert "is a mount point at or beneath" in str(outcome["stderr"])
    assert (home / "cache" / "own.txt").exists()  # refused before anything moved


def test_state_home_that_is_itself_another_mount_refuses(tmp_path: Path) -> None:
    project, home = _state_home_project(tmp_path)
    victim = tmp_path / "victim"
    victim.mkdir()
    (victim / "precious.txt").write_text("precious\n", encoding="utf-8")
    outcome = _reclaim_in_namespace(project, f"mount_bind({str(victim)!r}, home)\n")
    assert (victim / "precious.txt").read_text(encoding="utf-8") == "precious\n", outcome
    assert outcome["result"] is False and outcome["error"] is None, outcome


def test_state_home_under_a_symlinked_ancestor_refuses(tmp_path: Path) -> None:
    """control/slot-state/<type> replaced by a symlink to elsewhere: nothing there is
    deleted (red on github/main: rmtree followed the ancestor)."""

    project, home = _state_home_project(tmp_path)
    elsewhere = tmp_path / "elsewhere"
    home.parent.rename(elsewhere)
    home.parent.symlink_to(elsewhere)
    config = wrkslots._load_config(str(project), "testhost")
    assert wrkslots._reclaim_slot_state_home(config, "agent", "gone1") is False
    assert (elsewhere / "gone1" / "cache" / "own.txt").read_text(encoding="utf-8") == "own\n"


def test_state_home_of_a_name_that_is_active_again_is_kept(tmp_path: Path) -> None:
    """Checked under the locks: a home whose slot name is active (a new generation) belongs
    to it (red on github/main)."""

    project, _repository, _remote = t.make_project(tmp_path)
    assert t.create(project, slot="gone1").returncode == 0
    config = wrkslots._load_config(str(project), "testhost")
    home = wrkslots._slot_state_home(config, "agent", "gone1")
    (home / "cache").mkdir(parents=True, exist_ok=True)
    (home / "cache" / "own.txt").write_text("own\n", encoding="utf-8")
    assert wrkslots._reclaim_slot_state_home(config, "agent", "gone1") is False
    assert (home / "cache" / "own.txt").exists()


def test_state_home_quarantine_leftover_is_listed_and_finished_by_reclaim_orphan_state(
    tmp_path: Path,
) -> None:
    """A crash between the rename (under the locks) and the delete leaves
    slot-state/<type>/.reclaim-<slot>-<token>: reclaim-orphan-state lists it and --apply
    deletes it (same bound walk)."""

    project, home = _state_home_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    quarantine = wrkslots._quarantine_slot_state_home(config, "agent", "gone1")
    assert quarantine is not None and not home.exists()
    plan = t.raw_command(project, "reclaim-orphan-state")
    assert plan.returncode == 0 and "outcome=quarantined-leftover" in plan.stdout, plan.stdout
    applied = t.raw_command(project, "reclaim-orphan-state", "--apply")
    assert applied.returncode == 0, applied.stderr
    assert "outcome=quarantined-leftover-deleted" in applied.stdout
    assert not (home.parent / quarantine).exists()


# ------ #2392 D3 reversed for this case (the lead, 2026-11-30): exact retirement after the delete


def test_subvolume_route_retires_exactly_this_checkouts_registration_after_the_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """After the PROVEN subvolume delete (it returned, the fenced directory is gone) the
    admin directory whose gitdir names this checkout is retired, and nothing else: a
    registration naming a DIFFERENT path -- another slot's, missing here -- is never
    removed. The branch is not deleted (C10)."""

    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    fenced = cast(Path, state["fenced"])
    repository = tmp_path / "repo"  # created (empty) by the stub
    t.git(repository, "init", "-q")
    t.git(repository, "commit", "-q", "--allow-empty", "-m", "init")
    _add_registration(repository, tmp_path / "own-scratch", "validate/slot01")
    (own_admin,) = list((repository / ".git" / "worktrees").iterdir())
    # Point this registration at the slot's checkout, as wrkslots' own checkout is.
    (own_admin / "gitdir").write_text(f"{fenced / 'checkout' / '.git'}\n", encoding="utf-8")
    other = tmp_path / "slot02" / "product"
    _add_registration(repository, other, "validate/slot02")
    real = wrkslots._GitVcs()
    monkeypatch.setattr(type(state["vcs"]), "common_directory", lambda _s, repo: real.common_directory(repo), raising=False)
    monkeypatch.setattr(type(state["vcs"]), "listed_worktrees", lambda _s, repo: real.listed_worktrees(repo))
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    listed = _listed(repository)
    assert f"worktree {fenced / 'checkout'}\n" not in listed  # this checkout's: retired
    assert f"worktree {other}\n" in listed, "a registration naming a different path was removed"
    assert not own_admin.exists()
    assert report["registration_removed"] == 1 and report["registration_pending"] == 0
    assert not [c for c in calls if "prune" in c or c.startswith("delete-branch")], calls
    err = capsys.readouterr().err
    assert f"registration-removed: {repository} {fenced / 'checkout'}" in err
    assert "branch-pending:" in err
    line = wrkslots._unit_proof_line({"slot": "slot01", "result": "retired", **report})
    assert "registration_pending=0 registration_removed=1 branch_pending=1" in line
