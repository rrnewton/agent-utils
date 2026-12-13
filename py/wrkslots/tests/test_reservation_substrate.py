"""Tests for the reservation substrate (#2814 S2).

Fake runners and fixture sysfs throughout: no sudo, mount, loop
or btrfs command executes. The explicit-root throwaway proof is
still pending (it needs an owner root word and a disposable
image), so this suite proves the substrate, not real-kernel
shapes, and the config key stays undeployable.
"""

from __future__ import annotations

import argparse
import dataclasses
import fcntl
import json
import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest

from wrkslots import imagecmd, reservations, slotimage, worktreesimage
from wrkslots.reservations import Qgroup, Sidecar, Subvolume

SETTINGS = worktreesimage.ReservationImageSettings(
    "res.img", size_bytes=1000, default_lane_bytes=300,
    metadata_reserve_bytes=100,
)
TOP = Qgroup(0, 5, referenced=10, exclusive=10, limit=None)


def _sidecar(name: str = "lane-a", **over: object) -> Sidecar:
    base: dict[str, object] = {
        "reservation_id": "a" * 32, "name": name, "kind": "lane",
        "incarnation_id": "b" * 32, "operation_id": "c" * 32,
        "bytes": 300, "state": "reserved",
        "created_at": "2026-12-12T00:00:00+00:00",
    }
    base.update(over)
    return Sidecar(**base)  # type: ignore[arg-type]


def _problems(report: dict[str, object]) -> list[object]:
    problems = report["problems"]
    assert isinstance(problems, list)
    return problems


# --- extents -------------------------------------------------------------


def test_extent_shapes_m0_measured() -> None:
    extent = worktreesimage.FileExtent
    covered, problems = worktreesimage.extent_problems(
        [extent(0, 600, 0x800), extent(600, 4096, 0x801)], 1000
    )
    assert (covered, problems) == (1000, ())  # past-EOF rounding covers
    assert worktreesimage.extent_problems([], 1000)[0] == 0  # sparse
    _c, hole = worktreesimage.extent_problems(
        [extent(0, 400, 0), extent(600, 400, 1)], 1000
    )
    assert any("gap [400, 600)" in p for p in hole)
    _c, shared = worktreesimage.extent_problems([extent(0, 1000, 0x2001)], 1000)
    assert any("SHARED" in p for p in shared)  # reflink: full, still refused
    for flags, name in ((0x200, "DATA_INLINE"), (0x4, "DELALLOC"),
                        (0x2, "UNKNOWN"), (0x8, "ENCODED"), (0x4000, "0x4000")):
        _c, bad = worktreesimage.extent_problems([extent(0, 1000, flags | 1)], 1000)
        assert any(name in p for p in bad), name
    _c, overlap = worktreesimage.extent_problems(
        [extent(0, 700, 0), extent(600, 400, 1)], 1000
    )
    assert any("overlaps" in p for p in overlap)


def test_attestation_nocow_size_and_symlink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    image = tmp_path / "res.img"
    descriptor = os.open(image, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    os.posix_fallocate(descriptor, 0, 8192)  # real st_blocks
    os.close(descriptor)
    monkeypatch.setattr(
        worktreesimage, "_fiemap_extents",
        lambda _fd: [worktreesimage.FileExtent(0, 8192, 0x801)],
    )
    monkeypatch.setattr(worktreesimage, "_inode_flags", lambda _fd: 0)
    result = worktreesimage.attest_reservation_image(image, 8192)
    assert not result.ok and any("NOCOW" in p for p in result.problems)
    monkeypatch.setattr(
        worktreesimage, "_inode_flags", lambda _fd: worktreesimage._FS_NOCOW_FL
    )
    proven = worktreesimage.attest_reservation_image(image, 8192)
    assert proven.ok and proven.allocated_bytes >= 8192
    assert not worktreesimage.attest_reservation_image(image, 16384).ok
    link = tmp_path / "link.img"
    link.symlink_to(image)
    assert not worktreesimage.attest_reservation_image(link, 8192).ok
    # st_blocks runs too: a sparse file whose (faked) FIEMAP claims
    # full coverage still refuses on allocated blocks alone.
    sparse = tmp_path / "sparse.img"
    with sparse.open("wb") as handle:
        handle.truncate(1 << 20)
    monkeypatch.setattr(
        worktreesimage, "_fiemap_extents",
        lambda _fd: [worktreesimage.FileExtent(0, 1 << 20, 0x801)],
    )
    refused = worktreesimage.attest_reservation_image(sparse, 1 << 20)
    assert any("st_blocks" in p for p in refused.problems), refused


def test_fifo_image_sidecar_and_lock_refuse_without_hanging(tmp_path: Path) -> None:
    image = tmp_path / "res.img"
    os.mkfifo(image)
    result = worktreesimage.attest_reservation_image(image, 1000)
    assert any("not a regular file" in p for p in result.problems)
    with pytest.raises(worktreesimage.WorktreesImageError, match="not a regular"):
        worktreesimage.ensure_reservation_image_mounted(
            tmp_path, tmp_path / "c", SETTINGS
        )
    directory = reservations.sidecars_dir(tmp_path)
    directory.mkdir(parents=True)
    os.mkfifo(directory / ("a" * 32 + ".json"))
    with pytest.raises(reservations.ReservationError, match="not a regular"):
        reservations.load_sidecars(tmp_path)
    lock = reservations.admission_lock_path(tmp_path)
    lock.parent.mkdir(parents=True)
    os.mkfifo(lock)
    with pytest.raises(reservations.ReservationError, match="not a regular"):
        with reservations.admission_lock(tmp_path, timeout=0.01):
            pass


class Recorder:
    def __init__(self, fail_on: str | None = None) -> None:
        self.calls: list[tuple[list[str], bool]] = []
        self.fail_on = fail_on

    def __call__(self, argv: list[str], *, sudo: bool = False,
                 timeout: float | None = None,
                 stdin: str | None = None) -> subprocess.CompletedProcess[str]:
        self.calls.append((list(argv), sudo))
        if argv[0] == self.fail_on:
            raise worktreesimage.WorktreesImageError(f"fake {argv[0]} failure")
        return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")


@pytest.fixture()
def create_world(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Recorder:
    recorder = Recorder()
    monkeypatch.setattr(worktreesimage, "_run", recorder)
    monkeypatch.setattr(
        worktreesimage, "_inode_flags", lambda _fd: worktreesimage._FS_NOCOW_FL
    )
    monkeypatch.setattr(
        worktreesimage, "_fiemap_extents",
        lambda _fd: [worktreesimage.FileExtent(0, 8192, 0x801)],
    )
    monkeypatch.setattr(
        worktreesimage, "ensure_reservation_image_mounted",
        lambda *a: recorder.calls.append((["ensure"], True)),
    )
    return recorder


SMALL = dataclasses.replace(SETTINGS, size_bytes=8192)


def test_create_order_nocow_fallocate_mkfs_k_ensure(
    tmp_path: Path, create_world: Recorder
) -> None:
    image = worktreesimage.create_reservation_image(tmp_path, tmp_path / "c", SMALL)
    assert image.stat().st_size == 8192  # real posix_fallocate
    assert stat.S_IMODE(image.stat().st_mode) == 0o600
    argv = [call[0] for call in create_world.calls]
    assert argv[0][:2] == ["chattr", "+C"]
    assert argv[1][:2] == ["mkfs.btrfs", "-K"] and create_world.calls[1][1]
    assert argv[2] == ["ensure"]  # S1 loop/discard/nodiscard/simple
    with pytest.raises(worktreesimage.WorktreesImageError, match="already exists"):
        worktreesimage.create_reservation_image(tmp_path, tmp_path / "c", SMALL)


def test_create_refuses_silent_nocow_and_removes_unproven(
    tmp_path: Path, create_world: Recorder, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(worktreesimage, "_inode_flags", lambda _fd: 0)
    with pytest.raises(
        worktreesimage.WorktreesImageError, match="reservation-image-underallocated"
    ):
        worktreesimage.create_reservation_image(tmp_path, tmp_path / "c", SMALL)
    assert not (tmp_path / "res.img").exists()
    create_world.fail_on = "mkfs.btrfs"
    monkeypatch.setattr(
        worktreesimage, "_inode_flags", lambda _fd: worktreesimage._FS_NOCOW_FL
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="fake mkfs"):
        worktreesimage.create_reservation_image(tmp_path, tmp_path / "c", SMALL)
    assert not (tmp_path / "res.img").exists()


def test_create_holds_reservation_lock_through_mkfs_and_ensure(
    tmp_path: Path, create_world: Recorder, monkeypatch: pytest.MonkeyPatch
) -> None:
    # After fallocate an unformatted file passes attestation, so a
    # concurrent establishing load must block on the reservation
    # records lock (ensure's lock), never mount it during mkfs.
    control = tmp_path / "c"
    lock = control / "reservations" / "bind-records.json.lock"
    held: list[str] = []

    def probe(step: str) -> None:
        if not lock.exists():
            return
        descriptor = os.open(lock, os.O_RDWR)
        try:
            with pytest.raises(BlockingIOError):
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
        held.append(step)

    def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        probe(argv[0])
        return create_world(argv, **kwargs)  # type: ignore[arg-type]

    def ensure(_root: Path, ctl: Path, _settings: object) -> None:
        probe("ensure")
        with worktreesimage._records_lock(ctl, reservation=True):
            pass  # the real ensure re-enters; it must not self-deadlock

    monkeypatch.setattr(worktreesimage, "_run", run)
    monkeypatch.setattr(worktreesimage, "ensure_reservation_image_mounted", ensure)
    worktreesimage.create_reservation_image(tmp_path, control, SMALL)
    assert held == ["chattr", "mkfs.btrfs", "ensure"]


def test_create_o_excl_race_is_the_named_refusal(
    tmp_path: Path, create_world: Recorder, monkeypatch: pytest.MonkeyPatch
) -> None:
    real_open = os.open

    def racing_open(path: object, flags: int, mode: int = 0o777) -> int:
        if Path(str(path)) == tmp_path / "res.img" and flags & os.O_EXCL:
            raise FileExistsError("appeared after the existence check")
        return real_open(path, flags, mode)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "open", racing_open)
    with pytest.raises(worktreesimage.WorktreesImageError, match="already exists"):
        worktreesimage.create_reservation_image(tmp_path, tmp_path / "c", SMALL)


def test_ensure_refuses_underallocated_before_privilege(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "res.img").write_bytes(bytes(1000))
    monkeypatch.setattr(worktreesimage, "_fiemap_extents", lambda _fd: [])
    monkeypatch.setattr(
        worktreesimage, "_inode_flags", lambda _fd: worktreesimage._FS_NOCOW_FL
    )
    monkeypatch.setattr(
        worktreesimage, "_run",
        lambda *a, **k: (_ for _ in ()).throw(AssertionError("sudo reached")),
    )
    with pytest.raises(
        worktreesimage.WorktreesImageError, match="reservation-image-underallocated"
    ):
        worktreesimage.ensure_reservation_image_mounted(
            tmp_path, tmp_path / "c", SETTINGS
        )


# --- sidecars, sysfs, inventory -------------------------------------------


def test_sidecar_schema_strict() -> None:
    sidecar = _sidecar(ceiling_bytes=500)
    assert reservations.sidecar_from_obj(reservations.sidecar_to_obj(sidecar)) == sidecar
    good = reservations.sidecar_to_obj(sidecar)
    for change in (
        {"schema": "v2"}, {"bytes": 0}, {"bytes": True}, {"bytes": 2**63},
        {"name": "../x"}, {"kind": "slot"}, {"state": "live"},  # no subvolume id
        {"ceiling_bytes": 100}, {"subvolume_id": 5}, {"created_at": "soon"},
        {"extra": 1}, {"raise_history": [{"at": "t", "from_bytes": 5,
                                          "to_bytes": 5, "operation_id": "d" * 32}]},
    ):
        with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
            reservations.sidecar_from_obj({**good, **change})


def test_load_sidecars_absence_tmp_and_malformed(tmp_path: Path) -> None:
    assert reservations.load_sidecars(tmp_path) == ()
    directory = reservations.sidecars_dir(tmp_path)
    directory.mkdir(parents=True)
    (directory / ".tmp-torn").write_text("{", encoding="utf-8")
    assert reservations.load_sidecars(tmp_path) == ()
    (directory / "stray.json").write_text("{}", encoding="utf-8")
    with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
        reservations.load_sidecars(tmp_path)
    (directory / "stray.json").unlink()
    (directory / ("a" * 32 + ".json")).symlink_to(directory / ".tmp-torn")
    with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
        reservations.load_sidecars(tmp_path)


def test_unreadable_sidecars_directory_is_named_not_a_crash(
    tmp_path: Path,
) -> None:
    if os.geteuid() == 0:
        pytest.skip("root reads through the mode bits")
    directory = reservations.sidecars_dir(tmp_path)
    directory.mkdir(parents=True)
    directory.chmod(0o111)  # lstat works, listing refuses
    try:
        with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
            reservations.load_sidecars(tmp_path)
        report = reservations.status_report(tmp_path, tmp_path, SETTINGS)
        assert any("sidecar-malformed" in str(p) for p in _problems(report))
    finally:
        directory.chmod(0o755)
    directory.parent.chmod(0o000)  # now lstat itself refuses
    try:
        with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
            reservations.load_sidecars(tmp_path)
    finally:
        directory.parent.chmod(0o755)


def _sysfs(root: Path, qgroups: list[Qgroup], **flags: str) -> Path:
    if root.exists():
        shutil.rmtree(root)
    fs = root / "fsid-1"
    (fs / "devices" / "loop7").mkdir(parents=True)
    qdir = fs / "qgroups"
    qdir.mkdir()
    for key, value in {"enabled": "1", "inconsistent": "0",
                       "mode": "squota", **flags}.items():
        (qdir / key).write_text(value + "\n", encoding="utf-8")
    for qgroup in qgroups:
        entry = qdir / f"{qgroup.level}_{qgroup.subvolume_id}"
        entry.mkdir()
        for key, number in (("referenced", qgroup.referenced),
                           ("exclusive", qgroup.exclusive),
                           ("max_referenced", qgroup.limit or 0)):
            (entry / key).write_text(f"{number}\n", encoding="utf-8")
    for kind in ("data", "metadata", "system"):
        row = fs / "allocation" / kind
        row.mkdir(parents=True)
        (row / "total_bytes").write_text("500\n", encoding="utf-8")
        (row / "bytes_used").write_text("50\n", encoding="utf-8")
    return root


def test_sysfs_snapshot_fail_closed(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _sysfs(tmp_path / "sys", [TOP, Qgroup(0, 256, 5, 5, 300)])
    monkeypatch.setattr(reservations, "SYS_BTRFS", root)
    snapshot = reservations.sysfs_snapshot("/dev/loop7")
    assert snapshot.qgroups == (TOP, Qgroup(0, 256, 5, 5, 300))
    assert snapshot.allocation["metadata"] == {"total_bytes": 500, "bytes_used": 50}
    for flags, name in (({"inconsistent": "1"}, "qgroup-unreadable"),
                        ({"enabled": "0"}, "qgroup-unreadable"),
                        ({"mode": "full"}, "quota-mode")):
        _sysfs(root, [TOP], **flags)
        with pytest.raises(reservations.ReservationError, match=name):
            reservations.sysfs_snapshot("/dev/loop7")
    _sysfs(root, [TOP])
    (root / "fsid-1/qgroups/0_5/referenced").unlink()
    with pytest.raises(reservations.ReservationError, match="qgroup-unreadable"):
        reservations.sysfs_snapshot("/dev/loop7")
    with pytest.raises(reservations.ReservationError, match="exactly one"):
        reservations.sysfs_snapshot("/dev/loop9")


def test_inventory_plain_and_rootid(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    mount = tmp_path / "mnt"
    (mount / "lane-a").mkdir(parents=True)
    (mount / "plain").write_text("x", encoding="utf-8")
    real_lstat = os.lstat

    def fake_lstat(path: Path) -> os.stat_result:
        info = real_lstat(path)
        if Path(path).name == "lane-a":
            fields = list(info)
            fields[1] = 256
            return os.stat_result(fields)
        return info

    monkeypatch.setattr(os, "lstat", fake_lstat)
    monkeypatch.setattr(
        worktreesimage, "_run",
        lambda argv, **k: subprocess.CompletedProcess(argv, 0, "256\n", ""),
    )
    found, problems = reservations.subvolume_inventory(mount)
    assert found == (Subvolume("lane-a", 256),)
    assert any("unexpected-subvolume" in p for p in problems)


# --- pure admission ---------------------------------------------------------


def _decide(sidecars: list[Sidecar], qgroups: list[Qgroup],
            subvolumes: list[Subvolume], requested: int = 0) -> reservations.Admission:
    return reservations.admission_decision(
        SETTINGS, sidecars, qgroups, subvolumes, requested
    )


def test_admission_exact_budget_and_numbers() -> None:
    lane = _sidecar(state="live", subvolume_id=256)
    qgroups = [TOP, Qgroup(0, 256, 20, 20, 300)]
    subs = [Subvolume("lane-a", 256)]
    assert _decide([lane], qgroups, subs, 590).ok  # 100+10+300+590 == 1000
    over = _decide([lane], qgroups, subs, 591)
    assert "reservation-budget-exceeded" in over.refusals[0]
    assert "largest_admissible=590" in over.refusals[0]
    assert "post-compression" in over.refusals[0]
    never = _decide([], [TOP], [], 901)
    assert "reservation-never-admissible" in never.refusals[0]


def test_admission_sidecar_classes_and_face_floor() -> None:
    sidecars = [
        _sidecar(state="live", subvolume_id=256),
        _sidecar("lane-b", reservation_id="d" * 32, bytes=100),
        _sidecar("lane-c", reservation_id="e" * 32, bytes=100,
                 state="pending-delete", subvolume_id=258),
    ]
    # Lane-a's qgroup allows 400 (crash mid-raise): max, not face.
    qgroups = [TOP, Qgroup(0, 256, 20, 20, 400), Qgroup(0, 258, 90, 90, 100)]
    result = _decide(sidecars, qgroups, [Subvolume("lane-a", 256)])
    assert result.ok, result.refusals
    assert result.encumbrances == {
        "live": 400, "reserved": 100, "pending_delete": 100,
        "top_level": 10, "unnamed": 0, "stale_zero": 0,
    }


def test_admission_hazards_pause_by_name() -> None:
    stale = _decide([], [TOP, Qgroup(0, 261, 0, 0, 128)], [], 890)
    assert stale.ok and any("stale-zero" in n for n in stale.notes)
    nested = _decide([], [TOP, Qgroup(0, 257, 50, 50, None)], [])
    assert nested.encumbrances["unnamed"] == 50 and nested.largest_admissible_bytes == 0
    assert any("unexpected-subvolume" in r for r in nested.refusals)
    assert any("qgroup-uncapped" in r for r in nested.refusals)
    unexpected = _decide([], [TOP, Qgroup(0, 256, 20, 20, 200)],
                         [Subvolume("snap", 256)])
    assert unexpected.encumbrances["unnamed"] == 200  # max(ref, limit)
    assert any("unexpected-subvolume" in r for r in unexpected.refusals)
    lane = _sidecar(state="live", subvolume_id=256)
    uncapped = _decide([lane], [TOP, Qgroup(0, 256, 20, 20, None)],
                       [Subvolume("lane-a", 256)])
    assert any("qgroup-uncapped" in r for r in uncapped.refusals)
    for result, name in (
        (_decide([lane], [TOP], []), "unexpected-subvolume"),
        (_decide([lane], [TOP], [Subvolume("lane-a", 256)]), "qgroup-unreadable"),
        (_decide([], [Qgroup(1, 1000, 0, 0, 10), TOP], []), "qgroup-unexpected"),
        (_decide([], [], []), "qgroup-unreadable"),
    ):
        assert any(name in r for r in result.refusals), result.refusals


# --- locked operations and status -------------------------------------------


class World:
    def __init__(self, tmp_path: Path) -> None:
        self.root, self.control = tmp_path, tmp_path / "control"
        self.sys = tmp_path / "sys"
        self.qgroups = [TOP]
        self.subvolumes: list[Subvolume] = []
        self.sync()

    def sync(self) -> None:
        _sysfs(self.sys, self.qgroups)


@pytest.fixture()
def world(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> World:
    state = World(tmp_path)
    mount = worktreesimage.reservation_image_mount_dir(state.control)
    mount.mkdir(parents=True)
    (tmp_path / "res.img").write_bytes(bytes(1000))
    monkeypatch.setattr(reservations, "SYS_BTRFS", state.sys)
    monkeypatch.setattr(worktreesimage, "ensure_reservation_image_mounted", lambda *a: None)
    entry = slotimage.MountEntry(mount, "btrfs", "/dev/loop7", device="0:99")
    monkeypatch.setattr(
        worktreesimage, "proven_reservation_mount", lambda *a, **k: entry
    )
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [entry])
    monkeypatch.setattr(
        reservations, "subvolume_inventory",
        lambda _mount: (tuple(state.subvolumes), ()),
    )
    monkeypatch.setattr(
        worktreesimage, "attest_reservation_image",
        lambda _p, size: worktreesimage.ReservationAttestation(size, size, size, 1, True, ()),
    )
    return state


def test_reserve_raise_release_readmit(world: World) -> None:
    lane = reservations.reserve_sidecar(
        world.root, world.control, SETTINGS, name="lane-a",
        reservation_bytes=300, ceiling_bytes=400,
    )
    assert reservations.load_sidecars(world.control) == (lane,)
    with pytest.raises(reservations.ReservationError, match="already-exists"):
        reservations.reserve_sidecar(world.root, world.control, SETTINGS,
                                     name="lane-a", reservation_bytes=10)
    with pytest.raises(reservations.ReservationError, match="budget-exceeded"):
        reservations.reserve_sidecar(world.root, world.control, SETTINGS,
                                     name="lane-b", reservation_bytes=591)
    assert len(reservations.load_sidecars(world.control)) == 1  # no torn sale
    with pytest.raises(reservations.ReservationError, match="never-admissible"):
        reservations.raise_sidecar(world.root, world.control, SETTINGS,
                                   lane.reservation_id, 401)
    lane = reservations.raise_sidecar(world.root, world.control, SETTINGS,
                                      lane.reservation_id, 400)
    assert lane.raise_history[0]["from_bytes"] == 300
    lane = reservations.update_sidecar(
        world.control, dataclasses.replace(lane, state="live", subvolume_id=256)
    )
    with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
        reservations.update_sidecar(world.control, dataclasses.replace(lane, bytes=1))
    with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
        reservations.update_sidecar(
            world.control, dataclasses.replace(lane, state="reserved")
        )
    lane = reservations.update_sidecar(
        world.control, dataclasses.replace(lane, state="pending-delete")
    )
    world.qgroups = [TOP, Qgroup(0, 256, 90, 90, 400)]
    world.sync()  # commit-lagged return: counted, not re-sold
    with pytest.raises(reservations.ReservationError, match="pending-return"):
        reservations.release_sidecar(world.root, world.control, SETTINGS,
                                     lane.reservation_id)
    world.qgroups = [TOP, Qgroup(0, 256, 0, 0, 400)]
    world.sync()
    reservations.release_sidecar(world.root, world.control, SETTINGS,
                                 lane.reservation_id)
    assert reservations.reserve_sidecar(
        world.root, world.control, SETTINGS, name="lane-b", reservation_bytes=890
    ).bytes == 890


def test_admission_lock_contention(world: World) -> None:
    with reservations.admission_lock(world.control):
        with pytest.raises(reservations.ReservationError, match="admission-lock-busy"):
            with reservations.admission_lock(world.control, timeout=0.01):
                pass


def test_status_read_only_and_degraded(world: World, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        worktreesimage, "_run",
        lambda *a, **k: (_ for _ in ()).throw(AssertionError("privilege reached")),
    )
    world.qgroups = [TOP, Qgroup(0, 257, 50, 50, None), Qgroup(0, 261, 0, 0, 128)]
    world.sync()
    report = reservations.status_report(world.root, world.control, SETTINGS)
    assert report["state"] == "mounted" and report["identity_verified"] is False
    assert any("unexpected-subvolume" in str(p) for p in _problems(report))
    admission = report["admission"]
    assert isinstance(admission, dict) and admission["largest_admissible_bytes"] == 0
    assert any("stale-zero" in n for n in admission["notes"])
    directory = reservations.sidecars_dir(world.control)
    directory.mkdir(parents=True)
    (directory / "stray.json").write_text("{}", encoding="utf-8")
    degraded = reservations.status_report(world.root, world.control, SETTINGS)
    assert any("sidecar-malformed" in str(p) for p in _problems(degraded))


def test_status_missing_and_cli_floor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    report = reservations.status_report(tmp_path, tmp_path / "c", SETTINGS)
    assert report["state"] == "missing" and report["problems"] == []
    config = argparse.Namespace(
        root=tmp_path, control=tmp_path / "c",
        disk_provisioning_floor_bytes=10**18,
    )
    monkeypatch.setattr(imagecmd, "_reservation_settings", lambda _a: (config, SETTINGS))
    from wrkslots import cli

    parser = cli._build_parser()  # real registration, not only handlers
    assert parser.parse_args(["reservation-image", "create"]).handler is (
        imagecmd._cmd_reservation_image_create
    )
    parsed = parser.parse_args(["reservation-image", "status", "--format", "json"])
    assert parsed.handler is imagecmd._cmd_reservation_image_status
    assert parsed.format == "json"
    with pytest.raises(cli.Refusal, match="reservation-image-host-floor"):
        imagecmd._cmd_reservation_image_create(argparse.Namespace())
    assert imagecmd._cmd_reservation_image_status(
        argparse.Namespace(format="json")
    ) == 0
    assert json.loads(capsys.readouterr().out)["state"] == "missing"


def test_stacked_mount_named_in_status_and_writer(
    world: World, monkeypatch: pytest.MonkeyPatch
) -> None:
    mount = worktreesimage.reservation_image_mount_dir(world.control)
    stacked = [
        slotimage.MountEntry(mount, "btrfs", "/dev/loop7", device="0:99"),
        slotimage.MountEntry(mount, "btrfs", "/dev/loop8", device="0:100"),
    ]
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: stacked)
    report = reservations.status_report(world.root, world.control, SETTINGS)
    assert report["state"] == "stacked"
    assert any("2 mounts stacked" in str(p) for p in _problems(report))
    assert "device" not in report and "admission" not in report
    # The writer judges one table read and returns its entry, or the
    # refusal -- never a re-read guess at the top layer.
    monkeypatch.undo()
    refused = worktreesimage.proven_reservation_mount(
        world.root, world.control, SETTINGS, entries=stacked
    )
    assert isinstance(refused, str) and "2 mounts stacked" in refused
    monkeypatch.setattr(
        worktreesimage, "_reservation_mount_refusal", lambda *a, **k: None
    )
    assert worktreesimage.proven_reservation_mount(
        world.root, world.control, SETTINGS, entries=stacked[:1]
    ) is stacked[0]
