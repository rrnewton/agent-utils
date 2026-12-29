"""Recover an absent agent row standing as an empty subvolume (#3499).

The live shape is an ACTIVE agent row whose Eden mount is gone, whose
slot is its own completely empty worktrees-image subvolume behind a
recorded bind (with a mirror view of the same bind), whose recorded
owner is dead, and whose agent name a new live lane carries again.
Only the mount table and the privileged image commands are faked, on
real directories, and the Sapling query answers from a fixture store,
so recovery runs its ordinary journal, census, bind-record,
slot-removal, Git and archive chain. No fixture touches a live mount.
"""

from __future__ import annotations

import dataclasses
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots import eden, slotimage, worktreesimage
from wrkslots.tests.test_lifecycle import (
    _audit_json,
    active_slots,
    allow_test_host_for_absent_validate_recovery,
    create,
    git,
    make_project,
    run_absent_agent_recovery,
    set_liveness,
    update_configuration,
)

SLOT = "empty-dead-1222"
AGENT = "agent-empty-dead-1222"
HEAD = "e0361e90e70fe25093437bc345a5c7a3a25a21a1"
_REAL_PATH_MATCH = wrkslots._absent_validate_privileged_path_match


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


@dataclasses.dataclass
class _World:
    project: Path
    repository: Path
    remote: Path
    control: Path
    slot: Path
    subvolume: Path
    mirror: Path
    entries: list[slotimage.MountEntry]
    calls: list[list[str]]
    record: wrkslots.ActiveRecord
    backing: Path
    sl_calls: list[list[str]]
    uncover: list[str]


def _mount_id(path: Path) -> int:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        return wrkslots._fd_mount_id(fd, str(path))
    finally:
        os.close(fd)


def _fake_image(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    project: Path,
    slot: Path,
    *,
    direct: bool,
    recorded: bool,
) -> tuple[Path, Path, Path, list[slotimage.MountEntry], list[list[str]], list[str]]:
    image: dict[str, object] = {"path": "wt.img", "size_bytes": 2 << 30}
    if direct:
        image["mount_at"] = "worktrees_dir"
    update_configuration(project, worktrees_image=image)
    (project / "wt.img").write_bytes(b"")
    control = project / "worktrees"
    mount_dir = control / "slots" if direct else control / ".slots-image"
    subvolume = slot if direct else mount_dir / SLOT
    slot.mkdir(parents=True, exist_ok=True)
    subvolume.mkdir(parents=True, exist_ok=True)
    mirror = tmp_path / "dotsync-home" / "worktrees" / "slots" / SLOT
    mirror.mkdir(parents=True, exist_ok=True)
    entries = [
        slotimage.MountEntry(
            mount_point=mount_dir, fstype="btrfs", source="/dev/loop0",
            device="0:476", root="/", mount_id=_mount_id(mount_dir), parent_id=1,
        )
    ]
    if not direct:
        for point in (slot, mirror):
            entries.append(
                slotimage.MountEntry(
                    mount_point=point, fstype="btrfs", source="/dev/loop0",
                    device="0:476", root=f"/{SLOT}",
                    mount_id=_mount_id(slot), parent_id=2,
                )
            )
        if recorded:
            worktreesimage.save_bind_records(
                control,
                {SLOT: worktreesimage.BindRecord(subvolume=SLOT, target=str(slot))},
            )
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop0" / "loop").mkdir(parents=True)
    (sysblock / "loop0" / "loop" / "backing_file").write_text(
        f"{project / 'wt.img'}\n", encoding="utf-8"
    )
    calls: list[list[str]] = []
    uncover: list[str] = []
    saved = list(entries)

    def run(
        argv: list[str],
        *,
        sudo: bool = False,
        timeout: float | None = None,
        stdin: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        del sudo, timeout, stdin
        calls.append(list(argv))
        if argv[:2] == ["mount", "--make-private"]:
            pass
        elif argv[:2] == ["mount", "--bind"]:
            entries[:] = [
                e for e in saved if e.mount_point == Path(argv[3])
            ] + [e for e in entries if e.mount_point != Path(argv[3])]
        elif argv[:1] == ["umount"]:
            entries[:] = [e for e in entries if e.mount_point != Path(argv[1])]
            if uncover and Path(argv[1]) == slot:
                (slot / uncover.pop()).write_text("beneath\n", encoding="utf-8")
        elif argv[:3] == ["btrfs", "subvolume", "delete"]:
            Path(argv[3]).rmdir()
        else:
            raise AssertionError(f"unexpected image command: {argv}")
        return subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(
        slotimage, "mount_table",
        lambda mountinfo=Path("/proc/self/mountinfo"): list(entries),
    )
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: list(entries))
    monkeypatch.setattr(worktreesimage, "ensure_image_mounted", lambda *a, **k: None)
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    monkeypatch.setattr(
        worktreesimage, "current_state", lambda *a, **k: worktreesimage.MOUNTED
    )
    monkeypatch.setattr(worktreesimage, "_run", run)
    monkeypatch.setattr(
        worktreesimage, "is_subvolume", lambda path: path in (slot, subvolume)
    )
    return control, subvolume, mirror, entries, calls, uncover


def _world(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    shape: str = "eden",
    direct: bool = False,
    recorded: bool = True,
    sl_nodes: list[str] | None = None,
) -> _World:
    flat = shape not in ("nested-git", "mixed")
    project, repository, remote = make_project(
        tmp_path,
        layout="flat" if flat else None,
        worktrees_directory="worktrees/slots" if flat else "worktrees",
    )
    made = create(
        project, slot=SLOT, agent=AGENT, branch=f"{AGENT}/task",
        checkout_name="monorepo" if shape == "eden" else "product",
    )
    assert made.returncode == 0, made.stderr
    config = wrkslots._load_config(str(project), "testhost")
    state = wrkslots._load_active(config)
    record = state.slots[0]
    assert record.owner is not None
    slot = wrkslots._slot_directory(config, SLOT, "agent")
    checkout_path = wrkslots._stored_path(
        config, record.checkouts[0].path, "test checkout"
    )
    backing = tmp_path / "slots-image" / ".eden-backing" / "monorepo"
    sl_calls: list[list[str]] = []
    if shape in ("eden", "mixed"):
        # The Eden mount and the slot's own state are simply gone; no
        # Git registration ever named either.
        if shape == "eden":
            git(repository, "worktree", "remove", "--force", "--", str(checkout_path))
        else:
            shutil.rmtree(checkout_path)
            if slot.exists():
                for child in slot.iterdir():
                    shutil.rmtree(child) if child.is_dir() else child.unlink()
        mount_root = tmp_path / "eden-mounts"
        update_configuration(
            project, eden_mount_root=str(mount_root), eden_host_cap=10
        )
        mount = mount_root / "agent" / SLOT
        backing.mkdir(parents=True)
        (backing / ".hg").mkdir()
        checkout = wrkslots.Checkout(
            name="monorepo",
            path=str(mount),
            repository=str(backing),
            branch=eden.EDEN_BRANCH,
            start_point=HEAD,
            remote=eden.EDEN_REMOTE,
            remote_url_sha256=hashlib.sha256(
                str(backing).encode("utf-8")
            ).hexdigest(),
            landed_ref=eden.EDEN_LANDED_REF,
            head=HEAD,
            containing_remote_refs=(),
            vcs="eden",
        )
        record = dataclasses.replace(
            record,
            checkouts=(checkout,) if shape == "eden" else (checkout, *record.checkouts),
        )
        nodes = [HEAD] if sl_nodes is None else sl_nodes

        def sl(argv: list[str]) -> tuple[int, str, str]:
            sl_calls.append(list(argv))
            assert argv[:3] == ["sl", "-R", str(backing)]
            assert "--hidden" in argv
            assert f"present({HEAD})" in argv
            return 0, "".join(f"{node}\n" for node in nodes), ""

        monkeypatch.setattr(wrkslots, "_eden_remove_runner", sl)
    else:
        # A Git checkout deleted behind Git's back: its registration
        # still stands, and the slot is empty (flat) or holds nothing
        # but the directory the checkout sat in (nested, emptied too).
        shutil.rmtree(checkout_path)
        if slot.exists():
            for child in slot.iterdir():
                shutil.rmtree(child) if child.is_dir() else child.unlink()
    config = wrkslots._load_config(str(project), "testhost")
    assert record.owner is not None
    record = dataclasses.replace(
        record,
        owner=dataclasses.replace(record.owner, pid=2_147_483_647),
        heartbeat_at="2026-12-20T00:00:00+00:00",
    )
    wrkslots._write_active_state(
        config,
        wrkslots._replace_record(state, record),
        action="test-owner-exited",
        slot=SLOT,
    )
    control, subvolume, mirror, entries, calls, uncover = _fake_image(
        tmp_path, monkeypatch, project, slot, direct=direct, recorded=recorded
    )
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    return _World(
        project, repository, remote, control, slot, subvolume, mirror,
        entries, calls, record, backing, sl_calls, uncover,
    )


def _journal(world: _World) -> dict[str, object]:
    path = world.control / "ACTIVE.testhost.journal"
    assert path.is_file(), "recovery journal should stand"
    raw = json.loads(path.read_text(encoding="utf-8"))
    assert isinstance(raw, dict)
    return raw


def _archived(world: _World) -> dict[str, object]:
    config = wrkslots._load_config(str(world.project), "testhost")
    _states, archives = wrkslots._validate_global_state(config)
    rows = [
        row
        for archive in archives
        for row in archive.records
        if row.get("slot") == SLOT
    ]
    assert len(rows) == 1
    return dict(rows[0])


def _assert_intact(world: _World) -> None:
    assert [row["slot"] for row in active_slots(world.project)] == [SLOT]  # type: ignore[index]
    assert world.slot.is_dir()
    assert world.subvolume.is_dir()
    assert not any(
        call[:3] == ["btrfs", "subvolume", "delete"] for call in world.calls
    )


def test_plan_names_the_storage_step_and_writes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch, recorded=False)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=False) == 0

    out = capsys.readouterr().out
    assert "detail=empty-slot-subvolume" in out
    assert "planned_storage_step=remove-empty-bind-subvolume" in out
    assert out.index("planned_storage_step") < out.index("branch_witnesses")
    assert "eden_backing=" in out and HEAD in out
    # A plan records no bind, unmounts nothing and journals nothing.
    assert worktreesimage.load_bind_records(world.control) == {}
    assert world.calls == []
    assert not (world.control / "ACTIVE.testhost.journal").exists()
    _assert_intact(world)


def test_exact_live_shape_recovers_in_one_command(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    # A new live lane carries the agent name again, as on the host.
    set_liveness(world.project, "alive")
    monkeypatch.setattr(wrkslots, "_in_initial_pid_namespace", lambda: True)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    captured = capsys.readouterr()
    assert "cannot be using this row" in captured.err
    assert active_slots(world.project) == []
    assert not world.slot.exists()
    assert not world.subvolume.exists()
    assert worktreesimage.load_bind_records(world.control) == {}
    # Both views of the bind came down, and nothing else did.
    unmounted = [call[1] for call in world.calls if call[:1] == ["umount"]]
    assert sorted(unmounted) == sorted([str(world.slot), str(world.mirror)])
    assert world.sl_calls, "the backing head was never proven"
    handoff = _archived(world)
    validation = "\n".join(handoff["validation"])  # type: ignore[arg-type]
    assert "empty worktrees-image subvolume (bind layout)" in validation
    assert "externally absent" not in validation
    assert "still knows the recorded head" in validation
    assert "touched no backing store" in validation
    assert world.backing.is_dir()
    receipt = handoff["salvage"][0]  # type: ignore[index]
    assert receipt["disposition"] == "eden-backing-untouched"
    assert receipt["backing_repository"] == str(world.backing)


@pytest.mark.parametrize("shape", ["flat-git", "nested-git"])
def test_empty_subvolume_git_row_still_rescues_and_unregisters(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], shape: str,
) -> None:
    world = _world(tmp_path, monkeypatch, shape=shape)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists()
    config = wrkslots._load_config(str(world.project), "testhost")
    assert wrkslots._GitVcs().worktree_registration(
        world.repository,
        wrkslots._stored_path(
            config, world.record.checkouts[0].path, "test checkout"
        ),
    ) is None
    refs = git(world.remote, "for-each-ref", "--format=%(refname)").stdout
    assert "refs/rescue/" in refs or world.record.checkouts[0].head in git(
        world.remote, "rev-list", "--all"
    ).stdout


def test_empty_direct_subvolume_recovers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch, direct=True)
    capsys.readouterr()
    assert run_absent_agent_recovery(world.project, world.record, apply=False) == 0
    assert "planned_storage_step=remove-empty-direct-subvolume" in capsys.readouterr().out

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists()
    assert not any(call[:1] == ["umount"] for call in world.calls)
    assert [c for c in world.calls if c[:3] == ["btrfs", "subvolume", "delete"]]


def test_unrecorded_empty_bind_recovers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch, recorded=False)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists()
    assert worktreesimage.load_bind_records(world.control) == {}


def test_crash_after_the_subvolume_removal_resumes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    real_interrupt = wrkslots._interrupt_for_test

    def crash(point: str) -> None:
        if point == "after-absent-agent-empty-subvolume-remove":
            raise RuntimeError(point)

    monkeypatch.setattr(wrkslots, "_interrupt_for_test", crash)
    with pytest.raises(RuntimeError):
        run_absent_agent_recovery(world.project, world.record, apply=True)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", real_interrupt)
    journal = _journal(world)
    assert journal["empty_slot_subvolume"] == {"kind": "bind", "subvolume": SLOT}
    assert journal["x"] == {"min_wrkslots_version": "0.30.0"}
    assert not world.slot.exists()
    assert [row["slot"] for row in active_slots(world.project)] == [SLOT]  # type: ignore[index]
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=False) == 0
    assert "detail=resume planned_storage_step=remove-empty-bind-subvolume" in (
        capsys.readouterr().out
    )
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not (world.control / "ACTIVE.testhost.journal").exists()


def test_content_and_unproven_mounts_refuse_intact(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    (world.slot / "leftover").write_text("work\n", encoding="utf-8")
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3
    err = capsys.readouterr().err
    assert "not proven to be the row's own empty" in err
    assert "leftover" in err or "not empty" in err
    _assert_intact(world)
    assert world.calls == []
    (world.slot / "leftover").unlink()

    # A foreign mount at the slot, then a stacked one: neither is
    # this project's proven subvolume, whatever its contents.
    real = list(world.entries)
    world.entries[:] = [
        dataclasses.replace(e, source="/dev/loop9", device="0:999") if e.mount_point == world.slot else e
        for e in real
    ]
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3
    assert "not proven" in capsys.readouterr().err
    _assert_intact(world)
    world.entries[:] = real + [e for e in real if e.mount_point == world.slot]
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3
    assert "not proven" in capsys.readouterr().err
    _assert_intact(world)


# The real find census trusts /usr/bin/find only as a root-owned
# executable in the initial identity user namespace. It isn't one in
# the mapped-root namespace the other cases here run in, so this case
# alone carries the host routing the census cases use (#2065); the
# content and mount cases above stub the census and stay put.
@pytest.mark.skipif(
    not wrkslots._has_identity_user_namespace(),
    reason="the census commands are trusted only in the initial identity user namespace",
)
@pytest.mark.ordinary_environment(reason="the census commands are trusted only in the initial identity user namespace (#2065)")
def test_a_real_holder_refuses_intact(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    # A real process standing in the empty slot: the ordinary census
    # refuses, and nothing is unmounted.
    holder = subprocess.Popen(
        [sys.executable, "-c", "import sys; print('ready', flush=True); sys.stdin.read()"],
        cwd=world.slot, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    try:
        assert holder.stdout is not None and holder.stdout.readline() == "ready\n"
        proc = Path(f"/proc/{holder.pid}")
        generation = wrkslots._process_start_ticks(proc)
        namespace = wrkslots._mount_namespace(proc)
        assert generation is not None and namespace is not None
        observation = wrkslots._AbsentProcessObservation(
            holder.pid, generation, "", namespace
        )
        monkeypatch.setattr(
            wrkslots, "_absent_validate_process_snapshot",
            lambda **_kw: (observation,),
        )
        monkeypatch.setattr(
            wrkslots, "_absent_validate_privileged_path_match", _REAL_PATH_MATCH
        )

        def privileged_as_same_uid(program, arguments, **kwargs):  # type: ignore[no-untyped-def]
            kwargs.pop("input_limit", None)
            return wrkslots._run_same_uid_command(program, arguments, **kwargs)

        monkeypatch.setattr(
            wrkslots, "_run_root_owned_command", privileged_as_same_uid
        )
        assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3
        err = capsys.readouterr().err
        assert str(holder.pid) in err
        _assert_intact(world)
        assert not any(call[:1] == ["umount"] for call in world.calls)
    finally:
        holder.kill()
        holder.wait()


def test_content_beneath_the_bind_rebinds_and_deletes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    world.uncover.append("original")
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    err = capsys.readouterr().err
    assert "beneath" in err
    assert "journal were retained" in err
    _assert_intact(world)
    assert (world.slot / "original").is_file()
    assert any(call[:2] == ["mount", "--bind"] for call in world.calls)
    assert worktreesimage.load_bind_records(world.control)
    assert _journal(world)["phase"] == "prepared"


def test_content_arriving_during_the_census_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    real_liveness = wrkslots._assert_absent_agent_liveness
    calls: list[int] = []

    def arrive(config: object, record: object, paths: object) -> object:
        result = real_liveness(config, record, paths)  # type: ignore[arg-type]
        calls.append(1)
        if len(calls) >= 3 and not (world.slot / "late").exists():
            (world.slot / "late").write_text("late\n", encoding="utf-8")
        return result

    monkeypatch.setattr(wrkslots, "_assert_absent_agent_liveness", arrive)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    assert "not proven" in capsys.readouterr().err
    _assert_intact(world)
    assert not any(call[:1] == ["umount"] for call in world.calls)


@pytest.mark.parametrize("damage", ["unknown-head", "missing-backing", "live-owner"])
def test_eden_and_owner_damage_refuses_intact(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], damage: str,
) -> None:
    world = _world(
        tmp_path, monkeypatch, sl_nodes=[] if damage == "unknown-head" else None
    )
    if damage == "missing-backing":
        shutil.rmtree(world.backing)
    if damage == "live-owner":
        config = wrkslots._load_config(str(world.project), "testhost")
        state = wrkslots._load_active(config)
        assert world.record.owner is not None
        world.record = dataclasses.replace(
            world.record,
            owner=dataclasses.replace(world.record.owner, pid=os.getpid()),
        )
        wrkslots._write_active_state(
            config, wrkslots._replace_record(state, world.record),
            action="test-owner-live", slot=SLOT,
        )
        set_liveness(world.project, "alive")
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    err = capsys.readouterr().err
    if damage == "unknown-head":
        assert "doesn't know the recorded head" in err
    elif damage == "missing-backing":
        assert "not a real directory" in err
    _assert_intact(world)
    assert world.calls == []


def test_checkout_still_standing_beside_an_empty_slot_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    mount = Path(world.record.checkouts[0].path)
    mount.mkdir(parents=True)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    assert f"physical storage at {mount}" in capsys.readouterr().err
    _assert_intact(world)


def test_ordinary_absent_eden_row_recovers_without_storage_step(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    # Storage wholly gone: no subvolume, no bind, no directory.
    world.entries[:] = []
    shutil.rmtree(world.slot)
    shutil.rmtree(world.subvolume)
    worktreesimage.save_bind_records(world.control, {})
    capsys.readouterr()
    assert run_absent_agent_recovery(world.project, world.record, apply=False) == 0
    out = capsys.readouterr().out
    assert "detail=physical-storage-absent" in out
    assert "planned_storage_step" not in out

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert world.calls == []


def test_journal_without_the_version_floor_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    world = _world(tmp_path, monkeypatch)
    real_interrupt = wrkslots._interrupt_for_test
    monkeypatch.setattr(
        wrkslots, "_interrupt_for_test",
        lambda point: (_ for _ in ()).throw(RuntimeError(point))
        if point == "after-absent-agent-journal" else None,
    )
    with pytest.raises(RuntimeError):
        run_absent_agent_recovery(world.project, world.record, apply=True)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", real_interrupt)
    path = world.control / "ACTIVE.testhost.journal"
    raw = json.loads(path.read_text(encoding="utf-8"))
    raw.pop("x")
    path.write_text(json.dumps(raw), encoding="utf-8")
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    assert "version floor" in capsys.readouterr().err
    _assert_intact(world)


def test_mixed_eden_and_git_row_recovers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Eden first: journal prefixes must not shift the Git witness."""
    world = _world(tmp_path, monkeypatch, shape="mixed")
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists()
    handoff = _archived(world)
    salvage = handoff["salvage"]
    assert isinstance(salvage, list)
    dispositions = [r["disposition"] for r in salvage]
    assert dispositions[0] == "eden-backing-untouched"
    assert dispositions[1] in ("salvaged", "already-on-remote")


def _crash_in_removal(
    world: _World, monkeypatch: pytest.MonkeyPatch, window: str
) -> None:
    """Stop one apply in a window after the ordinary removal's unmount."""
    real_delete = worktreesimage.delete_slot_subvolume

    def crash(path: Path) -> None:
        if window == "delete":
            real_delete(path)
        raise RuntimeError(window)

    monkeypatch.setattr(worktreesimage, "delete_slot_subvolume", crash)
    with pytest.raises(RuntimeError):
        run_absent_agent_recovery(world.project, world.record, apply=True)
    monkeypatch.setattr(worktreesimage, "delete_slot_subvolume", real_delete)


@pytest.mark.parametrize("window", ["forget-bind", "delete"])
def test_crash_after_the_unmount_resumes_from_the_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], window: str,
) -> None:
    """Both windows after the unmount finish on the next run (#3499 review).

    The ordinary removal unmounts, drops the bind record, deletes
    the subvolume, and only then removes the directory. A crash
    before the delete (forget-bind) or after it (delete) leaves an
    empty plain directory no mount proof can judge, and the journal's
    subvolume identity is the only thing that still names what stood
    there. The resume finishes exactly the steps still owed.
    """
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    _crash_in_removal(world, monkeypatch, window)
    # The window itself: no mount, no record, the directory still
    # standing, and the subvolume present only before its delete.
    assert world.slot.is_dir() and not os.listdir(world.slot)
    assert not any(entry.mount_point == world.slot for entry in world.entries)
    assert worktreesimage.load_bind_records(world.control) == {}
    assert world.subvolume.exists() == (window == "forget-bind")
    assert _journal(world)["empty_slot_subvolume"] == {
        "kind": "bind", "subvolume": SLOT
    }
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=False) == 0
    assert "detail=resume planned_storage_step=remove-empty-bind-subvolume" in (
        capsys.readouterr().out
    )
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists()
    assert not world.subvolume.exists()
    assert worktreesimage.load_bind_records(world.control) == {}
    assert not (world.control / "ACTIVE.testhost.journal").exists()
    validation = "\n".join(_archived(world)["validation"])  # type: ignore[arg-type]
    assert "empty worktrees-image subvolume (bind layout)" in validation


@pytest.mark.parametrize("where", ["subvolume", "slot"])
def test_nonempty_unmounted_leftover_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], where: str,
) -> None:
    """A journal never finishes off content a crash window now holds."""
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    _crash_in_removal(world, monkeypatch, "forget-bind")
    target = world.subvolume if where == "subvolume" else world.slot
    (target / "late-work").write_text("work\n", encoding="utf-8")
    calls_before = list(world.calls)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    err = capsys.readouterr().err
    assert "late-work" in err
    assert (target / "late-work").is_file()
    assert world.slot.is_dir() and world.subvolume.is_dir()
    assert _journal(world)["phase"] == "prepared"
    assert [row["slot"] for row in active_slots(world.project)] == [SLOT]  # type: ignore[index]
    # The refusal deleted nothing: no new image command ran at all.
    assert world.calls == calls_before


def test_a_different_empty_subvolume_refuses_by_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """The journal planned one subvolume; another empty one isn't it."""
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    real_interrupt = wrkslots._interrupt_for_test
    monkeypatch.setattr(
        wrkslots, "_interrupt_for_test",
        lambda point: (_ for _ in ()).throw(RuntimeError(point))
        if point == "after-absent-agent-journal" else None,
    )
    with pytest.raises(RuntimeError):
        run_absent_agent_recovery(world.project, world.record, apply=True)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", real_interrupt)
    other = world.subvolume.parent / "someone-else"
    other.mkdir()
    worktreesimage.save_bind_records(
        world.control,
        {SLOT: worktreesimage.BindRecord(
            subvolume="someone-else", target=str(world.slot))},
    )
    world.entries[:] = [
        dataclasses.replace(entry, root="/someone-else")
        if entry.mount_point == world.slot else entry
        for entry in world.entries
    ]
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    err = capsys.readouterr().err
    assert "someone-else" in err and "the journal planned" in err
    _assert_intact(world)
    assert other.is_dir()
    assert not any(call[:1] == ["umount"] for call in world.calls)


def test_audit_reports_the_empty_subvolume_as_recoverable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Audit names the same command recovery accepts (#3499 review)."""
    world = _world(tmp_path, monkeypatch)
    set_liveness(world.project, "dead")
    monkeypatch.setattr(
        wrkslots, "_capture_process_path_census",
        lambda _paths: wrkslots._ProcessPathCensus((), ()),
    )
    capsys.readouterr()

    code, output = _audit_json(world.project, capsys)
    row = next(
        item for item in json.loads(output)["slots"] if item["slot"] == SLOT
    )

    assert code == 0
    assert row["verdict"] == "RECOVERABLE", row["reasons"]
    assert row["cache_bytes"] == 0 and row["cache_error"] is None
    plan = (
        f"wrkslots recover-absent-agent-rows --row "
        f"{SLOT}={row['generation']}={row['record_sha256']}"
    )
    assert row["reasons"] == [
        "slot directory stands only as its own empty worktrees-image "
        f"subvolume (bind layout): {world.slot}; every checkout is gone, "
        "so this row is retired by recovery, not removal: on machine "
        f"testhost, run '{plan}' for the read-only plan, then repeat it "
        "with '--apply --coordinator-authorized --coordinator-pid "
        "<coordinator-pid>'; don't hand-unmount it"
    ]
    # A plan writes nothing, audit included.
    assert world.calls == []
    _assert_intact(world)

    # Content ends the classification: the ordinary reasons decide.
    (world.slot / "leftover").write_text("work\n", encoding="utf-8")
    code, output = _audit_json(world.project, capsys)
    row = next(
        item for item in json.loads(output)["slots"] if item["slot"] == SLOT
    )
    assert row["verdict"] != "RECOVERABLE", row
    assert "empty worktrees-image subvolume" not in " ".join(row["reasons"])


@pytest.mark.parametrize("window", ["forget-bind", "delete"])
@pytest.mark.parametrize("site", [1, 2])
def test_a_census_refusal_never_withdraws_a_leftover_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], window: str, site: int,
) -> None:
    """One transient census must not strand the row (#3499 review).

    A census refusal normally withdraws a prepared journal, since
    a fresh plan is the retry. Here no fresh plan exists: the
    journal is the only thing that selects the unmounted leftover,
    so the first refusal keeps it and the next run finishes the row.
    Both withdrawal sites are covered: the safety pass's census and
    the one the retire step re-runs immediately before it acts.
    """
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    _crash_in_removal(world, monkeypatch, window)
    real_liveness = wrkslots._assert_absent_agent_liveness
    calls: list[int] = []

    def refuse_once(config: object, record: object, paths: object) -> object:
        calls.append(1)
        if len(calls) == site:
            raise wrkslots.Refusal("the census couldn't decide a pane")
        return real_liveness(config, record, paths)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_assert_absent_agent_liveness", refuse_once)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3

    err = capsys.readouterr().err
    assert "couldn't decide" in err and "withdrawn" not in err
    assert _journal(world)["empty_slot_subvolume"] == {
        "kind": "bind", "subvolume": SLOT
    }
    assert world.slot.is_dir()
    assert world.subvolume.exists() == (window == "forget-bind")

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0
    assert active_slots(world.project) == []
    assert not world.slot.exists() and not world.subvolume.exists()


def test_an_undecidable_leftover_keeps_its_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """A census refusal plus storage nobody can decide keeps it too."""
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()
    _crash_in_removal(world, monkeypatch, "forget-bind")
    real_liveness = wrkslots._assert_absent_agent_liveness
    calls: list[int] = []

    def refuse_and_cloud(config: object, record: object, paths: object) -> object:
        calls.append(1)
        if len(calls) == 1:
            # Content the recheck can't prove empty, standing where
            # the journal's subvolume is.
            (world.subvolume / "late").write_text("work\n", encoding="utf-8")
            raise wrkslots.Refusal("the census couldn't decide a pane")
        return real_liveness(config, record, paths)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_assert_absent_agent_liveness", refuse_and_cloud)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 3
    assert "withdrawn" not in capsys.readouterr().err
    assert _journal(world)["phase"] == "prepared"

    (world.subvolume / "late").unlink()
    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0
    assert active_slots(world.project) == []


def test_a_peer_view_still_standing_comes_down_first(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """A crash inside the unmount can leave only the mirror up."""
    world = _world(tmp_path, monkeypatch)
    mirror_entry = next(
        entry for entry in world.entries if entry.mount_point == world.mirror
    )
    capsys.readouterr()
    _crash_in_removal(world, monkeypatch, "forget-bind")
    world.entries.append(mirror_entry)
    capsys.readouterr()

    assert run_absent_agent_recovery(world.project, world.record, apply=True) == 0

    assert active_slots(world.project) == []
    assert not world.slot.exists() and not world.subvolume.exists()
    assert not any(
        entry.mount_point in (world.slot, world.mirror) for entry in world.entries
    )
    unmounted = [call[1] for call in world.calls if call[:1] == ["umount"]]
    assert unmounted.count(str(world.mirror)) == 2
