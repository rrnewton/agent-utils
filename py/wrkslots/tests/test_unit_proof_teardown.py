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
import json
import os
import subprocess
import threading
import time
import types
from pathlib import Path
from typing import cast

import pytest

from wrkslots import cli as wrkslots
from wrkslots import unitproof, worktreesimage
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
    )
    assert unitproof.SLICE_ABSENT_NOTE == "slice-absent: kill skipped"
    assert unitproof.NOT_PLACED not in unitproof.SWEEPABLE_RESULTS
    assert unitproof.RETIRED not in unitproof.SWEEPABLE_RESULTS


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


def test_kill_step_records_slice_absent_and_lets_the_proof_continue(tmp_path: Path) -> None:
    report: dict[str, object] = {}
    wrkslots._unit_proof_kill_step("slot01", report, cgroup_root=tmp_path, uid=7, unified=True)
    assert report["slice"] == "validate-slot01.slice"
    assert report["kill"] == unitproof.SLICE_ABSENT_NOTE


# ------------------------------------------------------ step 3: namespaces


def _fake_proc(tmp_path: Path, processes: dict[int, tuple[str, str | None]]) -> Path:
    """pid -> (namespace link text, mountinfo text or None for vanished)."""

    proc = tmp_path / "proc"
    proc.mkdir()
    for pid, (namespace, mountinfo) in processes.items():
        pid_dir = proc / str(pid)
        (pid_dir / "ns").mkdir(parents=True)
        os.symlink(namespace, pid_dir / "ns" / "mnt")
        (pid_dir / "comm").write_text("sh\n", encoding="utf-8")
        (pid_dir / "cmdline").write_bytes(b"sh\0")
        if mountinfo is not None:
            (pid_dir / "mountinfo").write_text(mountinfo, encoding="utf-8")
    return proc


_HOST = "22 1 0:83 / /img rw - btrfs /dev/loop0 rw\n"
_COPY = "51 22 0:83 /slots/slot01 /box/checkout rw - btrfs /dev/loop0 rw\n"
_SUBDIR = "52 22 0:83 /slots/slot01/sub /box/sub rw - btrfs /dev/loop0 rw\n"
_SIBLING = "53 22 0:83 /slots/slot011 /box/other rw - btrfs /dev/loop0 rw\n"


def test_scan_finds_a_copy_in_another_namespace(tmp_path: Path) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST), 11: ("mnt:[2]", _HOST + _COPY)})
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert scan.complete and scan.namespaces == 2
    assert scan.holders == ["mnt:[2] (pid 11) at /box/checkout"]


def test_scan_counts_a_mount_of_a_directory_inside_the_subvolume(tmp_path: Path) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST + _SUBDIR + _SIBLING)})
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert scan.holders == ["mnt:[1] (pid 10) at /box/sub"]  # a sibling prefix is not a match


def test_scan_reads_each_namespace_once_and_ignores_vanished(tmp_path: Path) -> None:
    proc = _fake_proc(
        tmp_path,
        {
            10: ("mnt:[1]", None),  # vanished before its table was read
            11: ("mnt:[1]", _HOST),  # same namespace: read through this pid
            12: ("mnt:[1]", _HOST + _COPY),  # same namespace again: never read
        },
    )
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert scan.complete and scan.namespaces == 1 and scan.holders == []


def test_scan_stops_at_its_bound_with_no_rescan(tmp_path: Path) -> None:
    proc = _fake_proc(tmp_path, {pid: (f"mnt:[{pid}]", _HOST) for pid in range(10, 20)})
    ticks = iter(float(n) for n in range(1000))
    scan = unitproof.scan_namespaces_for_mount(
        "0:83", "/slots/slot01", proc_root=proc, bound_seconds=4, clock=lambda: next(ticks)
    )
    assert not scan.complete
    assert scan.processes_seen < 10


def test_unreadable_namespace_allow_list(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST), 11: ("mnt:[1]", _HOST), 12: ("mnt:[1]", _HOST)})
    (proc / "11" / "comm").write_text("systemd\n", encoding="utf-8")
    (proc / "11" / "cmdline").write_bytes(b"/usr/lib/systemd/systemd\0--user\0")
    (proc / "12" / "comm").write_text("spy\n", encoding="utf-8")
    (proc / "12" / "cmdline").write_bytes(b"/home/u/spy\0")
    real_readlink = os.readlink

    def readlink(path: str | os.PathLike[str]) -> str:
        if str(path).startswith(str(proc / "11")) or str(path).startswith(str(proc / "12")):
            raise PermissionError(13, "Permission denied")
        return real_readlink(path)

    monkeypatch.setattr(os, "readlink", readlink)
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    # Both unreadable pids are always listed; only the unknown one refuses.
    assert scan.unreadable == ["11:systemd:/usr/lib/systemd/systemd", "12:spy:/home/u/spy"]
    assert scan.unreadable_refused == [("12", "spy")]
    assert unitproof.unreadable_allowed("sshd", "sshd: user@notty")
    assert unitproof.unreadable_allowed("gnome-keyring-d", "/usr/bin/gnome-keyring-daemon")
    assert not unitproof.unreadable_allowed("systemd", "/tmp/systemd")
    assert not unitproof.unreadable_allowed("sshd", "/tmp/sshd")


def test_buck2_client_is_allow_listed_by_comm_and_argv0_basename(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Liaison 1053: a non-dumpable buck2 client no longer refuses the
    # teardown (a host-namespace hold is still caught by the unlazy
    # unmount's EBUSY); it is listed and counted by name.
    assert unitproof.unreadable_allowed("buck2", "buck2")
    assert unitproof.unreadable_allowed("buck2", "/usr/local/bin/buck2")
    assert not unitproof.unreadable_allowed("buck2", "/usr/local/bin/buck2-wrapper")
    assert not unitproof.unreadable_allowed("buck2", "")
    assert not unitproof.unreadable_allowed("notbuck2", "buck2")
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST), 11: ("mnt:[1]", _HOST), 12: ("mnt:[1]", _HOST)})
    (proc / "11" / "comm").write_text("buck2\n", encoding="utf-8")
    (proc / "11" / "cmdline").write_bytes(b"buck2\0test\0--agent-context\0")
    (proc / "12" / "comm").write_text("buck2\n", encoding="utf-8")
    (proc / "12" / "cmdline").write_bytes(b"/home/u/evil\0")
    real_readlink = os.readlink

    def readlink(path: str | os.PathLike[str]) -> str:
        if str(path).startswith((str(proc / "11"), str(proc / "12"))):
            raise PermissionError(13, "Permission denied")
        return real_readlink(path)

    monkeypatch.setattr(os, "readlink", readlink)
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert scan.unreadable == ["11:buck2:buck2", "12:buck2:/home/u/evil"]
    assert scan.unreadable_refused == [("12", "buck2")]  # comm alone is not enough
    assert unitproof.unreadable_allowed_counts(scan.unreadable) == "buck2 x1"
    line = wrkslots._unit_proof_line(
        {"slot": "s1", "result": "retired",
         "namespace_scan": {"unreadable": ["11:buck2:buck2", "4:systemd:/usr/lib/systemd/systemd"]}}
    )
    assert 'unreadable-allowed="buck2 x1, systemd x1"' in line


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
    scan: unitproof.NamespaceScan | None = None,
    busy: bool = False,
    delete_error: str | None = None,
) -> tuple[dict[str, object], list[str]]:
    state, calls = t._stub_subvolume_finish(monkeypatch, tmp_path)
    fenced = cast(Path, state["fenced"])
    hidden = tmp_path / "hidden-subvolume-tree"
    mounted = {"yes": True}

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
    scanned = scan or unitproof.NamespaceScan(True, 0.01, 50, 20, 3, [], [], [])

    def fake_scan(device: str, root: str) -> unitproof.NamespaceScan:
        calls.append(f"scan {device} {root}")
        return scanned

    monkeypatch.setattr(unitproof, "scan_namespaces_for_mount", fake_scan)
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


def test_unit_proof_retires_with_one_unmount_one_scan_one_delete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path)
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    order = [c for c in calls if c.split()[0] in {"unmount-once", "scan", "delete-subvolume"}]
    assert [c.split()[0] for c in order] == ["unmount-once", "scan", "delete-subvolume"]
    assert "scan 0:83 /slot01" in calls
    assert "ordinary-umount" not in calls  # never the retrying unmount
    assert "cache-walk" not in calls and "remove-worktree" not in calls
    assert report["referenced_bytes"] == 4096
    assert "sudo -n btrfs subvolume delete" in str(report["delete"])
    assert isinstance(report["delete_seconds"], float)
    assert isinstance(report["unmount_seconds"], float)


def test_unit_proof_subvolume_delete_is_the_only_deleter(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2392 (seat F1/F2, lead-014 D3/C10): after the whole-subvolume delete the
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
    assert "registration_pending=1 branch_pending=1" in line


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
    assert not any(c.startswith("scan") for c in calls)
    assert "rebind" not in calls  # still mounted: nothing to re-establish


def test_unit_proof_mount_in_another_namespace_refuses_and_rebinds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scan = unitproof.NamespaceScan(
        True, 0.01, 50, 20, 3, ["mnt:[9] (pid 99) at /box/checkout"], [], []
    )
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path, scan=scan)
    report: dict[str, object] = {}
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, report)
    assert str(excinfo.value).startswith("checkout-mounted-in-another-namespace: ")
    assert "pid 99" in str(excinfo.value)
    assert "rebind" in calls
    assert not any(c.startswith("delete-subvolume") for c in calls)
    assert report["namespace_scan"] == {
        "complete": True, "seconds": 0.01, "namespaces": 3, "same_uid_processes": 20,
        "holders": ["mnt:[9] (pid 99) at /box/checkout"], "unreadable": [], "unknown": [],
    }


def test_unit_proof_incomplete_scan_refuses_and_rebinds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scan = unitproof.NamespaceScan(False, 10.2, 900, 400, 40, [], [], [])
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path, scan=scan)
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith("namespace-scan-incomplete: ")
    assert "rebind" in calls
    assert not any(c.startswith("delete-subvolume") for c in calls)


def test_unit_proof_unknown_unreadable_namespace_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scan = unitproof.NamespaceScan(
        True, 0.01, 50, 20, 3, [], ["12:spy:/home/u/spy", "11:systemd:/usr/lib/systemd/systemd"],
        [("12", "spy")],
    )
    state, calls = _unit_proof_stubs(monkeypatch, tmp_path, scan=scan)
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith("namespace-unreadable:spy: ")
    assert "11:systemd" in str(excinfo.value)  # every unreadable pid is listed
    assert not any(c.startswith("delete-subvolume") for c in calls)


def test_unit_proof_allow_listed_unreadable_passes_and_is_reported(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scan = unitproof.NamespaceScan(
        True, 0.01, 50, 20, 3, [], ["11:systemd:/usr/lib/systemd/systemd"], []
    )
    state, _calls = _unit_proof_stubs(monkeypatch, tmp_path, scan=scan)
    report: dict[str, object] = {}
    assert _run(state, tmp_path, report) is True
    scan_report = cast("dict[str, object]", report["namespace_scan"])
    assert scan_report["unreadable"] == ["11:systemd:/usr/lib/systemd/systemd"]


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


@pytest.mark.parametrize("placement", ["slot-image", "no-bind", "direct", "submodules"])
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
        vcs = state["vcs"]
        monkeypatch.setattr(type(vcs), "initialized_submodules", lambda _self, _path: ["sub"])
    with pytest.raises(wrkslots.Refusal) as excinfo:
        _run(state, tmp_path, {})
    assert str(excinfo.value).startswith("slot-not-unit-proof-placed: ")
    assert calls == []  # nothing unmounted, scanned, walked or deleted


# ----------------------------------------------------- call-site contract


def _callers(source: str, attribute: str) -> set[str]:
    tree = ast.parse(source)
    found: set[str] = set()

    def visit(node: ast.AST, owner: str) -> None:
        for child in ast.iter_child_nodes(node):
            name = owner
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = child.name
            if (
                isinstance(child, ast.Call)
                and isinstance(child.func, ast.Attribute)
                and child.func.attr == attribute
            ):
                found.add(owner)
            visit(child, name)

    visit(tree, "<module>")
    return found


def test_call_sites_of_the_unit_proof_primitives_are_pinned() -> None:
    source = Path(wrkslots.__file__).read_text(encoding="utf-8")
    # The unit-proof unmount and the namespace pass run only inside the
    # delete step, after the slice proof; nothing else may call them.
    assert _callers(source, "unmount_bind_once") == {"_validate_subvolume_delete_first"}
    assert _callers(source, "scan_namespaces_for_mount") == {"_validate_subvolume_delete_first"}
    assert _callers(source, "kill_and_wait_empty") == {"_unit_proof_kill_step"}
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
            "namespace_scan": {"seconds": 0.6, "namespaces": 141, "unreadable": ["4:sshd:sshd: u"]},
            "delete_seconds": 0.1, "referenced_bytes": 10, "remove_seconds": 2.5,
        }
    )
    assert line.startswith("unit-proof slot=s1 result=retired ")
    assert 'kill="slice-absent: kill skipped"' in line
    assert "namespaces=141" in line and "delete_s=0.1" in line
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

    def relocate(*_a: object, once: bool = False) -> None:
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


def test_f4_qgroup_telemetry_commands_are_bounded(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[object] = []

    def fake_run(command: list[str], **kwargs: object) -> types.SimpleNamespace:
        seen.append(kwargs.get("timeout"))
        return types.SimpleNamespace(returncode=0, stdout="5\n", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_run)
    worktreesimage.qgroup_referenced_bytes(Path("/m"), Path("/m/s"), timeout_seconds=10.0)
    assert seen == [10.0, 10.0]  # the rootid read included, which had no bound


def test_f4_scan_checks_its_deadline_before_answering_complete(tmp_path: Path) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST)})
    # The start and the one per-process check read 0; the slow final read
    # and parse are over the bound by the time the answer is formed.
    readings = iter([0.0, 0.0] + [99.0] * 10)
    scan = unitproof.scan_namespaces_for_mount(
        "0:83", "/slots/slot01", proc_root=proc, bound_seconds=10, clock=lambda: next(readings)
    )
    assert not scan.complete


def test_f4_oversized_mount_table_is_incomplete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST * 50)})
    monkeypatch.setattr(unitproof, "MOUNTINFO_BYTES_LIMIT", 100)
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert not scan.complete and "size bound" in scan.unknown[0]


def test_f5_unreadable_table_of_a_live_process_is_unknown_not_absent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    proc = _fake_proc(tmp_path, {10: ("mnt:[1]", _HOST)})
    (proc / "10" / "stat").write_text("10 (sh) S 1 1 1", encoding="utf-8")
    real_open = open

    def guarded_open(file: object, *args: object, **kwargs: object) -> object:
        if str(file).endswith("/10/mountinfo"):
            raise PermissionError(13, "Permission denied")
        return real_open(file, *args, **kwargs)  # type: ignore[call-overload]

    monkeypatch.setattr("builtins.open", guarded_open)
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert not scan.complete
    assert scan.unknown == ["namespace mnt:[1] (pid 10): mount table unreadable"]


def test_f5_missing_namespace_link_counts_only_for_exited_processes(tmp_path: Path) -> None:
    proc = tmp_path / "proc"
    for pid, state in ((10, "Z"), (11, "S")):
        (proc / str(pid)).mkdir(parents=True)
        (proc / str(pid) / "stat").write_text(f"{pid} (sh) {state} 1", encoding="utf-8")
    scan = unitproof.scan_namespaces_for_mount("0:83", "/slots/slot01", proc_root=proc)
    assert not scan.complete
    assert scan.unknown == ["pid 11: no namespace link but not exited"]  # the zombie is fine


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
