"""The redirection-output census (#3487), priced only where it's proven.

The fixtures are the shared matrix both editions implement: a recorded
target with nested subvolumes, a tool-added mount, unattributed
residue, unreadable trees, a failed qgroup read, and every way a row
keeps its identity while losing its bytes. Mounts, the btrfs reader,
the subvolume test, and the limits are all injected, so nothing here
runs btrfs, reaches sudo, mounts anything, or reads a live registry.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import io
import json
import os
import subprocess
import sys
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import cast

import pytest

from wrkslots import cli as wrkslots_cli
from wrkslots import redirection_census, slotimage, supervise, worktreesimage
from wrkslots.redirection_census import (
    BtrfsRead,
    CensusRecord,
    Mount,
    MountTable,
    Pool,
    ProductionBtrfsReader,
    Row,
)

UUID = "11111111-2222-3333-4444-555555555555"
TIME = "2026-12-28T12:00:00+00:00"
DIGEST = "a" * 64


def _record(
    root: Path,
    slot: str = "eden-a",
    *,
    slot_type: str = "agent",
    buck_out_root: Path | None = None,
    eden_checkouts: tuple[Path, ...] | None = None,
    known_checkouts: tuple[Path, ...] | None = None,
) -> CensusRecord:
    slot_path = root / "slots" / slot
    slot_path.mkdir(parents=True, exist_ok=True)
    checkout = root / "eden-mounts" / slot_type / slot
    eden = (checkout,) if eden_checkouts is None else eden_checkouts
    return CensusRecord(
        slot=slot,
        machine="node-a",
        slot_type=slot_type,
        slot_path=slot_path,
        buck_out_root=buck_out_root,
        eden_checkouts=eden,
        known_checkouts=eden if known_checkouts is None else known_checkouts,
        generation=3,
        record_sha256=DIGEST,
    )


def _write_record(slot_path: Path, entries: Mapping[str, object]) -> Path:
    state = slot_path / ".eden-state"
    state.mkdir(parents=True, exist_ok=True)
    path = state / "wrkslots-redirections.json"
    path.write_text(
        json.dumps({"schema": 1, "redirections": dict(entries)}), encoding="utf-8"
    )
    return path


def _entry(form: str, target: Path, derived: Path) -> dict[str, object]:
    return {"form": form, "target": str(target), "derived": str(derived)}


def _linked_target(
    root: Path, record: CensusRecord, repo: str = "layer-out"
) -> tuple[Path, Path]:
    """A real target in the slot, with a symlink derived path naming it."""

    target = record.slot_path / f"{repo}-target"
    target.mkdir(parents=True, exist_ok=True)
    derived = root / "derived" / f"{record.slot}-{repo}"
    derived.parent.mkdir(parents=True, exist_ok=True)
    derived.symlink_to(target, target_is_directory=True)
    return target, derived


def _mount(
    point: Path,
    *,
    mount_root: str = "/",
    device: str | None = "0:44",
    fstype: str = "btrfs",
    source: str | None = "/dev/md0",
    mount_id: int = 0,
    parent_id: int = 0,
) -> Mount:
    return Mount(
        point=point,
        root=mount_root,
        device=device,
        fstype=fstype,
        source=source,
        mount_id=mount_id,
        parent_id=parent_id,
    )


def _table(mounts: Sequence[Mount]) -> MountTable:
    """A table with the ids the kernel would give, unless a test names them.

    Each mount's parent is the deepest earlier mount holding its
    point, which is how a stacked or nested mount arrives; a test
    for a duplicate id or a cycle names its ids outright.
    """

    answer: list[Mount] = []
    for index, mount in enumerate(mounts):
        if mount.mount_id:
            answer.append(mount)
            continue
        candidates = [
            item for item in answer if redirection_census._within(mount.point, item.point)
        ]
        parent = (
            max(
                candidates,
                key=lambda item: (
                    len(redirection_census._lexical(item.point)),
                    answer.index(item),
                ),
            ).mount_id
            if candidates
            else 0
        )
        answer.append(replace(mount, mount_id=index + 1, parent_id=parent))
    return MountTable(tuple(answer))


def _sysfs(
    root: Path,
    *,
    enabled: str = "1",
    inconsistent: str = "0",
    mode: str = "squota",
    device: str = "md0",
    name: str = "fs-1",
) -> Path:
    directory = root / "sysfs" / name
    (directory / "devices" / device).mkdir(parents=True, exist_ok=True)
    qgroups = directory / "qgroups"
    qgroups.mkdir(exist_ok=True)
    for key, value in (
        ("enabled", enabled),
        ("inconsistent", inconsistent),
        ("mode", mode),
    ):
        (qgroups / key).write_text(value + "\n", encoding="utf-8")
    return root / "sysfs"


def _by_uuid(root: Path) -> Path:
    directory = root / "by-uuid"
    directory.mkdir(exist_ok=True)
    # The relative form a real by-uuid directory holds, so the basename
    # mapping is what names /dev/md0 here rather than the resolution.
    (directory / UUID).symlink_to("../../md0")
    return directory


def _allocated(*paths: Path) -> int:
    return sum(os.lstat(path).st_blocks * 512 for path in paths)


def _no_reader(
    target: Path,
    mount: Mount,
    discovered: tuple[Path, ...],
    budget: redirection_census.CommandBudget,
    price_qgroups: bool,
) -> BtrfsRead:
    raise AssertionError(f"btrfs reader asked about {target} on {mount.point}")


def _no_subvolumes(_path: Path, _metadata: os.stat_result) -> bool:
    return False


def _census_result(
    root: Path,
    records: Sequence[CensusRecord] = (),
    unregistered: Sequence[tuple[str, Path]] = (),
    mounts: Sequence[Mount] = (),
    *,
    table: MountTable | None = None,
    reader: redirection_census.BtrfsReader = _no_reader,
    subvolume_test: redirection_census.SubvolumeTest = _no_subvolumes,
    work_limit: int = redirection_census.WORK_LIMIT,
    wall_seconds: float = redirection_census.WALL_SECONDS,
    clock: Callable[[], float] | None = None,
    utc_clock: Callable[[], str] = lambda: TIME,
    host_namespace: bool = True,
) -> redirection_census.CensusResult:
    if not (root / "sysfs").exists():
        _sysfs(root)
    return redirection_census.census(
        records,
        unregistered,
        root / "eden-mounts",
        _table(mounts) if table is None else table,
        btrfs_reader=reader,
        subvolume_test=subvolume_test,
        by_uuid_directory=root / "by-uuid",
        sysfs_btrfs=root / "sysfs",
        work_limit=work_limit,
        wall_seconds=wall_seconds,
        clock=(lambda: 0.0) if clock is None else clock,
        utc_clock=utc_clock,
        host_namespace=host_namespace,
    )


def _census(*args: object, **kwargs: object) -> list[Row]:
    result = _census_result(*args, **kwargs)  # type: ignore[arg-type]
    assert result.gap is None, result.gap
    return result.rows


def _list_text(entries: Sequence[tuple[int, str]]) -> str:
    return "".join(
        f"ID {root_id} gen 10 top level 5 path {path}\n"
        for root_id, path in entries
    )


def _qgroup_text(rows: Sequence[tuple[int, int, int]]) -> str:
    header = "qgroupid         rfer         excl     max_rfer     max_excl  groupid\n"
    return header + "".join(
        f"0/{root_id} {referenced} {exclusive} none none ---\n"
        for root_id, referenced, exclusive in rows
    )


@dataclass
class FakeBtrfs:
    """Real-shaped btrfs output, with every command recorded."""

    listed: str = ""
    qgroups: str = _qgroup_text(())
    root_ids: dict[str, int] = field(default_factory=dict)
    list_error: tuple[int, str] | None = None
    qgroup_error: tuple[int, str] | None = None
    calls: list[tuple[list[str], bool, float]] = field(default_factory=list)
    caps: list[tuple[int, int]] = field(default_factory=list)

    def __call__(
        self, argv: list[str], sudo: bool, timeout: float, stdout: int, stderr: int
    ) -> tuple[int, str, str]:
        self.calls.append((list(argv), sudo, timeout))
        self.caps.append((stdout, stderr))
        if argv[:3] == ["btrfs", "subvolume", "list"]:
            if self.list_error is not None:
                return self.list_error[0], "", self.list_error[1]
            return 0, self.listed, ""
        if argv[:3] == ["btrfs", "inspect-internal", "rootid"]:
            root_id = self.root_ids.get(argv[3])
            if root_id is None:
                return 1, "", "ERROR: cannot find root id\n"
            return 0, f"{root_id}\n", ""
        if argv[:3] == ["btrfs", "qgroup", "show"]:
            if self.qgroup_error is not None:
                return self.qgroup_error[0], "", self.qgroup_error[1]
            return 0, self.qgroups, ""
        raise AssertionError(f"unexpected btrfs command {argv}")


def _reader(fake: FakeBtrfs) -> ProductionBtrfsReader:
    return ProductionBtrfsReader(runner=fake, refusal_probe=lambda _argv, _site: None)


def _layer_target(
    root: Path, record: CensusRecord
) -> tuple[Path, Path, FakeBtrfs]:
    """A recorded target holding one discovered subvolume, layer-a."""

    target, derived = _linked_target(root, record)
    (target / "ordinary.txt").write_bytes(b"x" * 8192)
    (target / "layer-a").mkdir()
    (target / "layer-a/hidden").write_bytes(b"y" * 8192)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    below = target.relative_to(root).as_posix()
    fake = FakeBtrfs(
        listed=_list_text([(300, f"{below}/layer-a")]),
        qgroups=_qgroup_text([(300, 10000, 4000)]),
    )
    return target, derived, fake


def _is_layer(path: Path, _metadata: os.stat_result) -> bool:
    return path.name == "layer-a"


def test_recorded_target_with_nested_subvolumes_and_pool_uuid(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    (target / "ordinary.txt").write_bytes(b"x" * 8192)
    (target / "plain").mkdir()
    (target / "plain/inner").write_bytes(b"y" * 4096)
    (target / "link").symlink_to("ordinary.txt")
    (target / "layer-a/nested").mkdir(parents=True)
    (target / "layer-a/hidden").write_bytes(b"z" * 16384)
    _write_record(
        record.slot_path,
        {
            "layer-out": _entry("symlink", target, derived),
            # Buck-out beside it produces no row, however it stands.
            "buck-out": {"form": "bind", "target": 7},
            "buck-out/deep": _entry("symlink", target, derived),
        },
    )
    _by_uuid(root)
    # Only the list names the nested subvolume, since the walk stops
    # at layer-a and never looks inside it.
    below = target.relative_to(root).as_posix()
    fake = FakeBtrfs(
        listed=_list_text(
            [
                (300, f"pool-sub/{below}/layer-a"),
                (301, f"pool-sub/{below}/layer-a/nested"),
            ]
        ),
        qgroups=_qgroup_text([(300, 10000, 4000), (301, 20000, 5000)]),
    )
    rows = _census(
        root,
        [record],
        mounts=[_mount(root, mount_root="/pool-sub")],
        reader=_reader(fake),
        subvolume_test=_is_layer,
    )
    assert len(rows) == 1
    row = rows[0]
    assert row.to_obj() == {
        "classification": "provable",
        "repo_path": "layer-out",
        "slot": "eden-a",
        "machine": "node-a",
        "slot_type": "agent",
        "path": str(target),
        "derived_path": str(derived),
        "form": "symlink",
        "pool": {
            "device": "0:44",
            "source": "/dev/md0",
            "filesystem": "btrfs",
            "uuid": UUID,
            "quota_mode": "simple",
            "quota_inconsistent": False,
        },
        "ordinary_allocated_bytes": _allocated(
            target,
            target / "ordinary.txt",
            target / "plain",
            target / "plain/inner",
            target / "link",
        ),
        "subvolumes": [
            {
                "path": str(target / "layer-a"),
                "root_id": 300,
                "referenced_bytes": 10000,
                "exclusive_bytes": 4000,
            },
            {
                "path": str(target / "layer-a/nested"),
                "root_id": 301,
                "referenced_bytes": 20000,
                "exclusive_bytes": 5000,
            },
        ],
        "gaps": [],
        "generation": 3,
        "record_sha256": DIGEST,
        "redirection_record_sha256": hashlib.sha256(
            (record.slot_path / ".eden-state/wrkslots-redirections.json").read_bytes()
        ).hexdigest(),
        "measured_at": TIME,
        "resolved_path": str(target),
        "derived_state": "live",
        "target_is_subvolume": False,
        "overlaps_other_provable_target": False,
        "subvolume_list_complete": True,
    }
    # Per-subvolume bytes stand alone: no summed total could say what
    # deleting layers that reflink each other returns.
    assert fake.caps == [(4 * 1024 * 1024, 64 * 1024), (16 * 1024 * 1024, 64 * 1024)]
    assert fake.calls == [
        (["btrfs", "subvolume", "list", "-o", str(target)], True, 10.0),
        (["btrfs", "qgroup", "show", "-re", "--raw", str(root)], True, 10.0),
    ]


def test_inferred_tool_added_mount_under_a_known_checkout(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    # The entry is malformed, and its repo path still claims the place:
    # a mount there is that redirection, however broken the record.
    _write_record(record.slot_path, {"layer-out": {"form": "bind"}})
    _by_uuid(root)
    checkout = record.eden_checkouts[0]
    mounts = [
        _mount(root),
        _mount(checkout, device="0:99", fstype="fuse.edenfs", source="edenfs"),
        # Stacked at other-out, where the mount on top wins.
        _mount(checkout / "other-out", device="0:1", source="/dev/old"),
        _mount(checkout / "other-out"),
        _mount(checkout / "other-out/nested"),
        _mount(checkout / "fuse-out", fstype="fuse.something", source="x"),
        _mount(checkout / "layer-out"),
        _mount(checkout / "layer-out/deep"),
        _mount(checkout / "buck-out"),
        _mount(checkout / "buck-out/deep"),
    ]
    rows = _census(root, [record], mounts=mounts)
    inferred = [row for row in rows if row.classification == "inferred"]
    assert len(inferred) == 1, rows
    row = inferred[0]
    # The mount point doesn't exist in the fixture, which is the point:
    # nothing under it is read, not even a stat.
    assert not (checkout / "other-out").exists()
    assert (row.repo_path, row.slot, row.machine, row.slot_type) == (
        "other-out",
        "eden-a",
        "node-a",
        "agent",
    )
    assert row.path == str(checkout / "other-out")
    assert row.derived_path is None and row.form is None
    assert row.pool == Pool("0:44", "/dev/md0", "btrfs", UUID, "simple", False)
    assert (row.generation, row.record_sha256, row.measured_at) == (3, DIGEST, TIME)
    assert row.ordinary_allocated_bytes is None and row.subvolumes == ()
    assert row.gaps == ()


def test_unattributed_mount_and_unregistered_directory(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    gone = root / "slots/gone"
    names = ("layer-out-target", "stray-target", "buck-out-target", "escape-target")
    for name in names:
        (gone / name).mkdir(parents=True)
    (gone / "file-target").write_text("not a directory", encoding="utf-8")
    (gone / "link-target").symlink_to(gone / "stray-target", target_is_directory=True)
    _write_record(
        gone,
        {
            "layer-out": _entry(
                "symlink", gone / "layer-out-target", root / "derived/gone"
            ),
            "buck-out": _entry("bind", gone / "buck-out-target", root / "derived/b"),
            "../escape": {
                "form": "weird",
                "target": str(gone / "escape-target"),
                "derived": "relative",
            },
            "nowhere": {"form": "bind"},
        },
    )
    ghost = root / "eden-mounts/agent/ghost"
    mounts = [
        _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
        # Exactly at the checkout place, so a checkout mount whatever
        # its filesystem, with the redirection below it.
        _mount(ghost),
        _mount(ghost / "layer-out"),
        _mount(ghost / "layer-out/nested"),
        _mount(ghost / "buck-out"),
        _mount(root / "eden-mounts/other/ghost/layer-out"),
        _mount(root / "eden-mounts/validate/old/layer-out", fstype="fuse.x"),
    ]
    rows = _census(root, unregistered=[("agent", gone)], mounts=mounts)
    assert [row.classification for row in rows] == ["unattributed"] * 4
    by_path = {row.path: row for row in rows}
    mount_row = by_path[str(ghost / "layer-out")]
    assert (mount_row.repo_path, mount_row.slot, mount_row.machine) == (
        "layer-out",
        None,
        None,
    )
    assert mount_row.slot_type == "agent"
    assert mount_row.pool == Pool("0:44", "/dev/md0", "btrfs", None, "simple", False)
    assert mount_row.generation is None and mount_row.measured_at == TIME
    # The recorded form wins over the scan that finds the same directory.
    recorded = by_path[str(gone / "layer-out-target")]
    assert (recorded.repo_path, recorded.form, recorded.derived_path) == (
        "layer-out",
        "symlink",
        str(root / "derived/gone"),
    )
    assert recorded.pool == Pool("8:1", "/dev/sda1", "ext4", None)
    # An insane key produces no recorded row at all; the scan still
    # names the directory that's really there, by its own name.
    escape = by_path[str(gone / "escape-target")]
    assert escape.repo_path == "escape" and escape.form is None
    assert escape.derived_path is None
    stray = by_path[str(gone / "stray-target")]
    assert (stray.repo_path, stray.form, stray.derived_path) == ("stray", None, None)
    assert all(row.gaps == () and row.ordinary_allocated_bytes is None for row in rows)


def test_malformed_record_in_an_unregistered_directory_still_scans(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    gone = root / "slots/gone"
    (gone / "layer-out-target").mkdir(parents=True)
    (gone / "-target").mkdir()
    (gone / ".eden-state").mkdir()
    (gone / ".eden-state/wrkslots-redirections.json").write_text(
        "not json", encoding="utf-8"
    )
    rows = _census(root, unregistered=[("agent", gone)], mounts=[_mount(root)])
    # A bare ``-target`` is storage nobody claims whatever its name
    # can't say, so it keeps a row with a null repo path.
    assert [(row.repo_path, row.path) for row in rows] == [
        (None, str(gone / "-target")),
        ("layer-out", str(gone / "layer-out-target")),
    ]


def test_unreadable_tree_names_its_gap_and_loses_ordinary_bytes(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    (target / "ordinary.txt").write_bytes(b"x" * 8192)
    closed = target / "closed"
    closed.mkdir()
    (closed / "hidden").write_bytes(b"y" * 8192)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    closed.chmod(0)
    try:
        if os.access(closed, os.R_OK):
            pytest.skip("directory permissions are not enforced for this user")
        # The list came back complete and empty, so it covers what
        # the walk couldn't see: list completeness is true, and
        # ordinary bytes stay null beside it.
        fake = FakeBtrfs()
        row = _census(
            root, [record], mounts=[_mount(root)], reader=_reader(fake)
        )[0]
        assert row.ordinary_allocated_bytes is None
        assert row.subvolume_list_complete is True and row.subvolumes == ()
        assert row.gaps == (f"cannot read directory {closed} (errno 13)",)
        # Nothing has a root id, so the qgroup table isn't read at all.
        assert [call[0][:3] for call in fake.calls] == [["btrfs", "subvolume", "list"]]
        # On a pool the reader isn't asked about, the same gap makes
        # the walk incomplete.
        row = _census(
            root,
            [record],
            mounts=[_mount(root, device="8:1", fstype="ext4", source="/dev/sda1")],
        )[0]
        assert row.ordinary_allocated_bytes is None
        assert row.subvolume_list_complete is False
        assert row.gaps == (f"cannot read directory {closed} (errno 13)",)
    finally:
        closed.chmod(0o755)


def test_failed_qgroup_read_keeps_ordinary_bytes(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    fake.qgroup_error = (1, "ERROR: qgroup not enabled\n")
    row = _census(
        root,
        [record],
        mounts=[_mount(root)],
        reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    assert row.ordinary_allocated_bytes == _allocated(target, target / "ordinary.txt")
    # The list was understood whole; only the pricing failed.
    assert row.subvolume_list_complete is True
    shown = [
        (item.path, item.root_id, item.referenced_bytes) for item in row.subvolumes
    ]
    assert shown == [
        (str(target / "layer-a"), 300, None)
    ]
    assert row.gaps == (
        f"btrfs qgroup read for {root} failed: ERROR: qgroup not enabled",
    )


def test_failed_list_falls_back_to_discovered_roots(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    fake.list_error = (1, "ERROR: not a btrfs filesystem\n")
    fake.root_ids = {str(target / "layer-a"): 300}
    row = _census(
        root,
        [record],
        mounts=[_mount(root)],
        reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    # The discovered root gets its id and its bytes, and list
    # completeness stays false, since a failed list proves nothing.
    assert row.subvolumes[0].root_id == 300
    assert row.subvolumes[0].referenced_bytes == 10000
    assert row.subvolume_list_complete is False
    assert row.gaps == (
        f"btrfs subvolume list for {target} failed: ERROR: not a btrfs filesystem",
    )
    assert [call[1] for call in fake.calls] == [True, False, True]


def test_qgroup_read_is_unavailable_when_the_policy_refuses(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    probed: list[tuple[list[str], str]] = []

    def probe(argv: list[str], site: str) -> str | None:
        probed.append((list(argv), site))
        return "privileged-exec-refused: in a test run"

    reader = ProductionBtrfsReader(runner=fake, refusal_probe=probe)
    row = _census(
        root, [record], mounts=[_mount(root)], reader=reader, subvolume_test=_is_layer
    )[0]
    assert probed == [
        (
            ["sudo", "-n", "btrfs", "qgroup", "show", "-re", "--raw", str(root)],
            "redirection census qgroup",
        )
    ]
    assert fake.calls == []
    assert row.ordinary_allocated_bytes == _allocated(target, target / "ordinary.txt")
    assert row.subvolume_list_complete is False
    assert [(item.path, item.root_id) for item in row.subvolumes] == [
        (str(target / "layer-a"), None)
    ]
    assert row.gaps == (
        "qgroup read is unavailable: privileged-exec-refused: in a test run",
    )


def test_missing_qgroup_and_root_id_are_named(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    below = target.relative_to(root).as_posix()
    fake.listed = _list_text(
        [(300, f"{below}/layer-a"), (301, f"{below}/layer-a/nested")]
    )
    fake.qgroups = _qgroup_text([(300, 10000, 4000)])
    row = _census(
        root,
        [record],
        mounts=[_mount(root)],
        reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    assert row.subvolume_list_complete is True
    assert row.gaps == (
        f"no qgroup for subvolume {target / 'layer-a/nested'} (root id 301)",
    )
    # A discovered root whose id nobody can read is its own gap, and
    # the qgroup table isn't read for it.
    fake = FakeBtrfs(list_error=(1, "ERROR: no list\n"))
    row = _census(
        root,
        [record],
        mounts=[_mount(root)],
        reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    assert row.gaps == (
        f"btrfs subvolume list for {target} failed: ERROR: no list",
        f"cannot read the root id of subvolume {target / 'layer-a'}",
    )


def test_dead_derived_paths_keep_proven_bytes(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    first, first_derived = _linked_target(root, record, "a-out")
    first_derived.unlink()
    (root / "elsewhere").mkdir()
    first_derived.symlink_to(root / "elsewhere", target_is_directory=True)
    second = record.slot_path / "b-out-target"
    second.mkdir()
    absent = root / "derived/gone"
    third, third_derived = _linked_target(root, record, "c-out")
    _write_record(
        record.slot_path,
        {
            "a-out": _entry("symlink", first, first_derived),
            "b-out": _entry("bind", second, absent),
            # A symlink where a bind was recorded is no mount in the
            # host table, however exactly it resolves.
            "c-out": _entry("bind", third, third_derived),
        },
    )
    rows = _census(root, [record], mounts=[_mount(root)])
    assert [row.repo_path for row in rows] == ["a-out", "b-out", "c-out"]
    # The record plus removal's roots prove the targets, so liveness
    # is a fact on each row and never erases its bytes. A cleaned
    # host-scratch link and a bind that's gone after a reboot are
    # exactly the rows a dry run most needs.
    assert [row.derived_state for row in rows] == ["mismatch", "absent", "absent"]
    assert all(row.gaps == () for row in rows)
    assert all(row.ordinary_allocated_bytes is not None for row in rows)
    assert all(row.classification == "provable" for row in rows)
    # An absent symlink, judged in the host namespace.
    first_derived.unlink()
    rows = _census(root, [record], mounts=[_mount(root)])
    assert rows[0].derived_state == "absent"
    assert rows[0].ordinary_allocated_bytes is not None


def test_bind_form_and_buck_out_root_are_owned(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    cache = root / "cache/eden-a"
    record = _record(root, buck_out_root=cache / "buck-out")
    bound = record.slot_path / "a-out-target"
    bound.mkdir(parents=True)
    (bound / "file").write_bytes(b"x" * 4096)
    cached = cache / "buck-out/layer-out"
    cached.mkdir(parents=True)
    derived = root / "derived/cached"
    derived.parent.mkdir(parents=True)
    derived.symlink_to(cached, target_is_directory=True)
    _write_record(
        record.slot_path,
        {
            # A derived path equal to its target can't prove a bind,
            # which the old identity check accepted trivially.
            "a-out": _entry("bind", bound, bound),
            "layer-out": _entry("symlink", cached, derived),
        },
    )
    rows = _census(
        root,
        [record],
        mounts=[_mount(root, device="8:1", fstype="ext4", source="/dev/sda1")],
    )
    # A complete non-btrfs walk asks no reader and is complete with
    # no subvolumes.
    assert [row.gaps for row in rows] == [(), ()]
    assert [row.derived_state for row in rows] == ["mismatch", "live"]
    assert rows[0].ordinary_allocated_bytes == _allocated(bound, bound / "file")
    assert rows[1].path == str(cached)
    assert all(row.subvolume_list_complete is True for row in rows)
    assert all(row.pool.quota_mode is None for row in rows)


def test_work_and_wall_shares_stop_this_slots_later_targets(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    first, first_derived = _linked_target(root, record, "a-out")
    for name in ("one", "two", "three"):
        (first / name).write_text(name, encoding="utf-8")
    second, second_derived = _linked_target(root, record, "b-out")
    _write_record(
        record.slot_path,
        {
            "a-out": _entry("symlink", first, first_derived),
            "b-out": _entry("symlink", second, second_derived),
        },
    )
    rows = _census(root, [record], mounts=[_mount(root)], work_limit=3)
    gap = "redirection census work share of 3 entries for this slot is exhausted"
    assert [row.gaps for row in rows] == [(gap,), (gap,)]
    assert all(row.ordinary_allocated_bytes is None for row in rows)
    assert rows[0].subvolume_list_complete is False
    assert rows[1].subvolume_list_complete is None

    calls: list[float] = []

    def clock() -> float:
        calls.append(0.0)
        # Exactly the limit, since the wall trips there and not past it.
        return 0.0 if len(calls) == 1 else 2.5

    rows = _census(
        root, [record], mounts=[_mount(root)], wall_seconds=2.5, clock=clock
    )
    gap = "redirection census wall share for this slot is exhausted"
    assert [row.gaps for row in rows] == [(gap,), (gap,)]


def test_wall_bounds_the_btrfs_reader_and_every_later_target(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived, fake = _layer_target(root, record)
    later, later_derived = _linked_target(root, record, "z-out")
    _write_record(
        record.slot_path,
        {
            "layer-out": _entry("symlink", target, derived),
            "z-out": _entry("symlink", later, later_derived),
        },
    )
    now = [0.0]
    calls: list[tuple[str, float]] = []

    def spending(seconds: float) -> redirection_census.CommandRunner:
        def runner(
            argv: list[str], sudo: bool, timeout: float, out: int, err: int
        ) -> tuple[int, str, str]:
            calls.append((argv[1], timeout))
            answer = fake(argv, sudo, timeout, out, err)
            if argv[1] == "subvolume":
                now[0] += seconds
            return answer

        return runner

    def census(wall: float, runner: redirection_census.CommandRunner) -> list[Row]:
        reader = ProductionBtrfsReader(
            runner=runner, refusal_probe=lambda _argv, _site: None
        )
        return _census(
            root,
            [record],
            mounts=[_mount(root)],
            reader=reader,
            subvolume_test=_is_layer,
            wall_seconds=wall,
            clock=lambda: now[0],
        )

    # A list reading that spends most of the wall leaves the qgroup
    # reading only what remains, not a fresh ten seconds, and the
    # cleanup a timeout or cap would need is reserved inside that
    # remainder instead of spent from peers afterwards.
    rows = census(20.0, spending(18.0))
    assert calls == [("subvolume", 10.0), ("qgroup", 1.9)]
    assert rows[0].subvolumes[0].referenced_bytes == 10000
    assert rows[0].gaps == ()

    # Nothing left after the list means no qgroup command at all, no
    # partial numbers, and the same gap on the later target.
    now[0] = 0.0
    calls.clear()
    rows = census(20.0, spending(20.0))
    gap = "redirection census wall share for this slot is exhausted"
    assert calls == [("subvolume", 10.0)]
    assert [row.gaps for row in rows] == [(gap,), (gap,)]
    assert all(row.ordinary_allocated_bytes is None for row in rows)
    assert all(row.subvolumes == () for row in rows)

    # A command that times out on an allowance the share clipped spent
    # the slot, so the row names the share rather than the command.
    now[0] = 0.0
    calls.clear()

    def timing_out(
        argv: list[str], _sudo: bool, timeout: float, _out: int, _err: int
    ) -> tuple[int, str, str]:
        calls.append((argv[1], timeout))
        raise worktreesimage.WorktreesImageTimeout("timed out")

    rows = census(5.0, timing_out)
    gap = "redirection census wall share for this slot is exhausted"
    assert calls == [("subvolume", 4.9)]
    assert [row.gaps for row in rows] == [(gap,), (gap,)]


def test_symlink_target_refuses_and_sorted_measuring_order(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    # The target stands behind a symlink inside the slot, so the
    # recorded spelling isn't the one the mount table knows.
    real = record.slot_path / "real/layer-out-target"
    (real / "planted").mkdir(parents=True)
    (real / "planted/hidden").write_bytes(b"x" * 8192)
    (record.slot_path / "alias").symlink_to(
        record.slot_path / "real", target_is_directory=True
    )
    target = record.slot_path / "alias/layer-out-target"
    derived = root / "derived/eden-a-layer-out"
    derived.parent.mkdir(parents=True)
    derived.symlink_to(target, target_is_directory=True)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    row = _census(
        root,
        [record],
        mounts=[
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
            _mount(real / "planted", device="8:1", fstype="ext4", source="/dev/sda1"),
        ],
    )[0]
    # Resolution never walks through a link into somewhere else,
    # even a link that stays inside the slot.
    assert row.path == str(target) and row.resolved_path is None
    assert row.gaps == (
        f"recorded redirection layer-out target {target} crosses a "
        "symlink below the storage this slot owns",
    )

    # Records supplied in registry order still measure in sorted
    # order, and each slot gets its own share of four entries.
    other = _record(root, "eden-b")
    for item in (record, other):
        plain, plain_derived = _linked_target(root, item, "plain-out")
        for name in ("one", "two", "three"):
            (plain / name).write_text(name, encoding="utf-8")
        _write_record(
            item.slot_path,
            {"plain-out": _entry("symlink", plain, plain_derived)},
        )
    rows = _census(
        root,
        [other, record],
        mounts=[_mount(root, device="8:1", fstype="ext4", source="/dev/sda1")],
        work_limit=4,
    )
    assert [row.slot for row in rows] == ["eden-a", "eden-b"]
    share = "redirection census work share of 2 entries for this slot is exhausted"
    assert [row.gaps for row in rows] == [(share,), (share,)]

    # Work is spent as a directory is listed, not as its entries are
    # visited, so a listing nobody could afford names no walk gaps.
    planted = record.slot_path / "plain-out-target/a-planted"
    planted.mkdir()
    row = _census(
        root,
        [record],
        mounts=[
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
            _mount(planted, device="8:1", fstype="ext4", source="/dev/sda1"),
        ],
        work_limit=3,
    )[0]
    assert row.gaps == (
        "redirection census work share of 3 entries for this slot is exhausted",
    )


def test_malformed_and_unreadable_records_are_rows_for_the_slot(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    state = record.slot_path / ".eden-state"
    state.mkdir(parents=True)
    path = state / "wrkslots-redirections.json"
    for text in (
        "not json",
        "[]",
        '{"schema": 2, "redirections": {}}',
        '{"schema": true, "redirections": {}}',
        '{"schema": 1.0, "redirections": {}}',
        '{"redirections": []}',
        '{"redirections": {"layer-out": {"target": NaN}}}',
        '{"redirections": {}, "ignored": 1e999}',
        '{"redirections": {}, "ignored": ' + "[" * 127 + "]" * 127 + "}",
    ):
        path.write_text(text, encoding="utf-8")
        rows = _census(root, [record], mounts=[_mount(root)])
        assert len(rows) == 1, text
        assert rows[0].repo_path is None and rows[0].path == str(path)
        assert rows[0].gaps == (f"redirection record is malformed: {path}",)
    path.write_text('{"redirections": {}}', encoding="utf-8")
    path.chmod(0)
    try:
        if os.access(path, os.R_OK):
            pytest.skip("file permissions are not enforced for this user")
        rows = _census(root, [record], mounts=[_mount(root)])
        assert rows[0].gaps == (
            f"redirection record is unreadable: {path} (errno 13)",
        )
    finally:
        path.chmod(0o644)
    path.unlink()
    assert _census(root, [record], mounts=[_mount(root)]) == []


def test_target_outside_owned_storage_is_not_measured(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    outside = root / "elsewhere/target"
    outside.mkdir(parents=True)
    derived = root / "derived/a"
    derived.parent.mkdir(parents=True)
    derived.symlink_to(outside, target_is_directory=True)
    # A symlink component inside the slot can't move the walk out of
    # it, and the refusal says so by name.
    (record.slot_path / "link").symlink_to(
        root / "elsewhere", target_is_directory=True
    )
    escaped = record.slot_path / "link/target"
    second = root / "derived/b"
    second.symlink_to(escaped, target_is_directory=True)
    _write_record(
        record.slot_path,
        {
            "a-out": _entry("symlink", outside, derived),
            "b-out": _entry("symlink", escaped, second),
        },
    )
    rows = _census(root, [record], mounts=[_mount(root)])
    assert [row.gaps for row in rows] == [
        (
            f"recorded redirection a-out target {outside} is outside "
            "the storage this slot owns",
        ),
        (
            f"recorded redirection b-out target {escaped} crosses a "
            "symlink below the storage this slot owns",
        ),
    ]
    assert all(row.ordinary_allocated_bytes is None for row in rows)


def test_recorded_entry_gaps_keep_what_the_record_proves(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    absent = record.slot_path / "b-out-target"
    plain = record.slot_path / "c-out-target"
    plain.write_text("a file", encoding="utf-8")
    linked = record.slot_path / "d-out-target"
    linked.symlink_to(record.slot_path, target_is_directory=True)
    path = _write_record(
        record.slot_path,
        {
            "a-out": {"form": "weird", "target": 7, "derived": "/derived/a"},
            "b-out": _entry("bind", absent, root / "derived/b"),
            "c-out": _entry("bind", plain, root / "derived/c"),
            "d-out": _entry("bind", linked, root / "derived/d"),
            "e-out": {"form": "bind", "target": "relative/x", "derived": "/derived/e"},
            "../f-out": _entry("bind", absent, root / "derived/f"),
        },
    )
    rows = _census(root, [record], mounts=[_mount(root)])
    by_repo = {row.repo_path: row for row in rows}
    assert by_repo["a-out"].path == str(path)
    assert by_repo["a-out"].form is None
    assert by_repo["a-out"].derived_path == "/derived/a"
    assert by_repo["a-out"].gaps == (
        f"recorded redirection a-out is malformed in {path}",
    )
    assert by_repo["b-out"].gaps == (
        f"recorded redirection b-out target {absent} is absent",
    )
    assert by_repo["c-out"].gaps == (
        f"recorded redirection c-out target {plain} is not a real directory",
    )
    assert by_repo["d-out"].gaps == (
        f"recorded redirection d-out target {linked} crosses a symlink "
        "below the storage this slot owns",
    )
    # A relative target names no pool, since nothing may be read
    # against the caller's working directory.
    assert by_repo["e-out"].path == "relative/x"
    assert by_repo["e-out"].pool == Pool()
    assert by_repo["../f-out"].gaps == (
        f"recorded redirection ../f-out is malformed in {path}",
    )


def test_mount_point_inside_the_target_stops_the_walk(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    planted = target / "planted"
    planted.mkdir()
    (planted / "hidden").write_bytes(b"x" * 16384)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    fake = FakeBtrfs()
    row = _census(
        root,
        [record],
        mounts=[_mount(root), _mount(planted, device="0:45", source="/dev/md1")],
        reader=_reader(fake),
    )[0]
    # A complete same-filesystem list can't cover a different
    # filesystem planted inside, so completeness stays false.
    assert row.ordinary_allocated_bytes is None
    assert row.subvolume_list_complete is False
    assert row.gaps == (f"mount point inside the target: {planted}",)


def test_target_itself_can_be_a_subvolume_root(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    fake.root_ids = {str(target): 299}
    fake.qgroups = _qgroup_text([(299, 50000, 9000), (300, 10000, 4000)])

    def is_root(path: Path, _metadata: os.stat_result) -> bool:
        return path in (target, target / "layer-a")

    row = _census(
        root,
        [record],
        mounts=[_mount(root)],
        reader=_reader(fake),
        subvolume_test=is_root,
    )[0]
    # The target's own blocks aren't ordinary, its id comes from the
    # unprivileged reading, and the numbers overlap by construction:
    # the target's qgroup covers the ordinary file and layer too, so
    # nothing here may be added together.
    assert row.ordinary_allocated_bytes == _allocated(target / "ordinary.txt")
    assert [item.root_id for item in row.subvolumes] == [299, 300]
    assert row.target_is_subvolume is True
    assert row.resolved_path == str(target)
    assert row.gaps == ()


def test_gaps_are_capped_with_the_truncation_named(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    mounts = [_mount(root)]
    for index in range(25):
        planted = target / f"planted-{index:02d}"
        planted.mkdir()
        mounts.append(_mount(planted, device="0:45", source="/dev/md1"))
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    row = _census(root, [record], mounts=mounts, reader=_reader(FakeBtrfs()))[0]
    assert len(row.gaps) == 20
    assert row.gaps[0] == f"mount point inside the target: {target / 'planted-00'}"
    assert row.gaps[-1] == "and more gaps were truncated"


def test_unreadable_mount_table_publishes_no_rows(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, _fake = _layer_target(root, record)
    gone = root / "slots/gone"
    (gone / "stray-target").mkdir(parents=True)
    (root / "eden-mounts").mkdir()
    result = _census_result(
        root,
        [record],
        unregistered=[("agent", gone)],
        table=MountTable(None, redirection_census.mount_table_error(13)),
        subvolume_test=_is_layer,
    )
    # Partial rows from no table would imply searches that never ran.
    assert target.exists()
    assert result.rows == []
    assert result.gap == "host mount table is unreadable: /proc/1/mountinfo (errno 13)"
    assert redirection_census.human_lines([], result.gap) == [
        f"redirection output: {result.gap}"
    ]


def test_qgroup_parser_on_real_shaped_output() -> None:
    text = (
        "qgroupid         rfer         excl     max_rfer     max_excl  groupid\n"
        "0/256        16384         8192        none         none     ---\n"
        "0/257      1048576       999424        none         none     ---\n"
        "0/258        16384\n"
        "0/259           -1         8192        none         none     ---\n"
        "0/256            1            1        none         none     ---\n"
    )
    assert worktreesimage.parse_qgroup_show(text) == {
        "0/256": (16384, 8192),
        "0/257": (1048576, 999424),
    }
    # Only plain decimal is a btrfs number, and a malformed first
    # line for an id isn't rescued by a tidy repeat.
    assert worktreesimage.parse_qgroup_show(
        "0/256 +16384 8192\n0/257 1_0 1\n0/258 nope 1\n0/258 10 1\n"
        "0/259 9223372036854775808 1\n"
    ) == {}
    # The referenced-only reader keeps its old shape, short row included.
    assert worktreesimage._parse_qgroup_referenced(text, "0/258") == 16384
    assert worktreesimage._parse_qgroup_referenced(text, "0/999") is None


def test_subvolume_list_parser_maps_the_filesystem_prefix() -> None:
    target = Path("/data/users/x/slot/layer-out-target")
    mount = Mount(Path("/data"), "/sub", "0:44", "btrfs", "/dev/md0")
    text = (
        "\n"
        "ID 299 gen 9 top level 5 path sub/users/x/slot/layer-out-target\n"
        "ID 300 gen 10 top level 299 path sub/users/x/slot/layer-out-target/layer-a\n"
        "ID 301 gen 11 top level 300 "
        "path sub/users/x/slot/layer-out-target/layer a/nested\n"
    )
    records, whole = redirection_census._parse_subvolume_list(text, target, mount)
    assert whole
    assert records == {
        str(target): 299,
        str(target / "layer-a"): 300,
        str(target / "layer a/nested"): 301,
    }
    records, whole = redirection_census._parse_subvolume_list(
        text + "something else entirely\n", target, mount
    )
    assert not whole and len(records) == 3
    # A root of / contributes no prefix, and a target at the mount
    # point maps the filesystem's own paths straight back.
    mount = Mount(Path("/data"), "/", "0:44", "btrfs", "/dev/md0")
    records, whole = redirection_census._parse_subvolume_list(
        "ID 300 gen 10 top level 5 path users/x/layer-a\n", target, mount
    )
    assert not whole and records == {}
    records, whole = redirection_census._parse_subvolume_list(
        "ID 300 gen 10 top level 5 path users/x/layer-a\n", Path("/data"), mount
    )
    assert records == {"/data/users/x/layer-a": 300}
    # The shape is the one btrfs prints, exactly: other spacing, a
    # signed id, or a path with an insane component makes the list
    # incomplete, while a name may still end in a space.
    for line in (
        "ID  300 gen 10 top level 5 path users/x/layer-a\n",
        "ID -300 gen 10 top level 5 path users/x/layer-a\n",
        "ID 300 gen 10 top level 5 path users/../layer-a\n",
        "ID 300 gen 10 top level 5 path /users/x/layer-a\n",
    ):
        records, whole = redirection_census._parse_subvolume_list(
            line, Path("/data"), mount
        )
        assert not whole and records == {}, line
    records, whole = redirection_census._parse_subvolume_list(
        "ID 300 gen 10 top level 5 path users/x/layer-a \n", Path("/data"), mount
    )
    assert whole and records == {"/data/users/x/layer-a ": 300}
    # The spellings that once matched nothing and dropped the nested
    # subvolume: a <FS_TREE>/ prefix comes off once, while an entry
    # outside the -o prefix, a duplicate, and too many lines all make
    # the list incomplete beside what it did name.
    mount = Mount(Path("/data"), "/sub", "0:44", "btrfs", "/dev/md0")
    records, whole = redirection_census._parse_subvolume_list(
        "ID 300 gen 10 top level 5 path <FS_TREE>/sub/users/x/slot/layer-out-target/layer-a\n",
        target,
        mount,
    )
    assert whole and records == {str(target / "layer-a"): 300}
    for shown in (
        "ID 300 gen 10 top level 5 path sub/users/x/slot/layer-out-target/layer-a\n"
        "ID 302 gen 12 top level 5 path sub/users/y/other\n",
        "ID 300 gen 10 top level 5 path sub/users/x/slot/layer-out-target/layer-a\n"
        "ID 303 gen 12 top level 5 path sub/users/x/slot/layer-out-targetly\n",
        "ID 300 gen 10 top level 5 path sub/users/x/slot/layer-out-target/layer-a\n"
        "ID 300 gen 10 top level 5 path sub/users/x/slot/layer-out-target/layer-a\n",
        "x\n" * 200_001,
    ):
        _records, whole = redirection_census._parse_subvolume_list(shown, target, mount)
        assert not whole
    # Over the line cap the list isn't believed at all, valid first
    # line included, so the cap bounds the row as well as the verdict.
    records, whole = redirection_census._parse_subvolume_list(
        "ID 300 gen 10 top level 5 path sub/users/x/slot/layer-out-target/layer-a\n"
        + "x\n" * 200_000,
        target,
        mount,
    )
    assert not whole and records == {}
    # i64-max is a number; one past it isn't, and \x1c doesn't split
    # qgroup fields in either edition.
    assert worktreesimage.parse_qgroup_show(
        "0/300 9223372036854775807 9223372036854775807\n"
    ) == {"0/300": (9223372036854775807, 9223372036854775807)}
    assert worktreesimage.parse_qgroup_show("0/300\x1c10000\x1c4000\n") == {}


def test_human_lines_for_the_three_classes() -> None:
    rows = [
        Row(
            "provable",
            "layer-out",
            "eden-a",
            "node-a",
            "agent",
            "/slots/eden-a/layer-out-target",
            pool=Pool("0:44", "/dev/md0", "btrfs", UUID, "simple", True),
            ordinary_allocated_bytes=4096,
            gaps=("a named gap",),
            derived_state="absent",
            subvolume_list_complete=False,
        ),
        Row(
            "inferred",
            "other-out",
            "eden-a",
            "node-a",
            "agent",
            "/mounts/agent/eden-a/other-out",
            pool=Pool("0:44", "/dev/md0", "btrfs", UUID),
        ),
        Row("unattributed", "layer-out", None, None, "agent", "/slots/gone/x"),
    ]
    assert redirection_census.human_lines(rows) == [
        "redirection output (report only; audit cleans nothing here):",
        "  provable eden-a layer-out: /slots/eden-a/layer-out-target "
        "ordinary_allocated=4096 subvolumes=0 subvolume_list_complete=no "
        f"derived=absent pool=/dev/md0 btrfs 0:44 uuid={UUID} quota=simple inconsistent",
        "    gap: a named gap",
        "  inferred eden-a other-out: /mounts/agent/eden-a/other-out "
        f"pool=/dev/md0 btrfs 0:44 uuid={UUID} quota=-",
        "  unattributed - layer-out: /slots/gone/x pool=- - - uuid=- quota=-",
    ]
    assert redirection_census.human_lines([]) == []


def test_empty_inputs_and_a_git_only_record_set_read_no_mounts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path.resolve()
    assert _census(root) == []
    record = _record(root, eden_checkouts=())

    def unread(_timeout: float) -> tuple[bytes | None, str | None]:
        raise AssertionError("the mount table was read for a Git-only audit")

    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", unread)
    assert wrkslots_cli._redirection_mount_table(
        [record], [], root / "eden-mounts", 5.0
    ) == MountTable(())
    # Each condition on its own makes the table worth reading, a
    # redirection record with no surviving checkout included.
    state = record.slot_path / ".eden-state"
    state.mkdir()
    (state / "wrkslots-redirections.json").write_text("{}", encoding="utf-8")
    assert redirection_census.needs_mount_table([record], [], root / "eden-mounts")
    (state / "wrkslots-redirections.json").unlink()
    line = f"1 0 8:1 / {root} rw - ext4 /dev/sda1 rw\n".encode()
    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", lambda _t: (line, None))
    eden = _record(root, "eden-b")
    assert redirection_census.needs_mount_table([eden], [], root / "eden-mounts")
    gone = root / "slots/gone"
    gone.mkdir(parents=True)
    assert not redirection_census.needs_mount_table(
        [record], [("agent", gone)], root / "eden-mounts"
    )
    (gone / "stray-target").mkdir()
    assert redirection_census.needs_mount_table(
        [record], [("agent", gone)], root / "eden-mounts"
    )
    (root / "eden-mounts").mkdir()
    assert redirection_census.needs_mount_table([record], [], root / "eden-mounts")
    table = wrkslots_cli._redirection_mount_table(
        [record], [], root / "eden-mounts", 5.0
    )
    assert table.mounts is not None and len(table.mounts) == 1
    assert (table.mounts[0].mount_id, table.mounts[0].parent_id) == (1, 0)


def _audit(root: Path, output_format: str, scan_timeout: float = 60.0) -> tuple[int, str]:
    args = argparse.Namespace(
        project_root=str(root / "project"),
        machine=None,
        format=output_format,
        gate=True,
        cache_census_state=str(root / "census-state.json"),
        cache_work_limit=100000,
        cache_wall_seconds=60.0,
        cache_plan_total_seconds=30.0,
        wait_lock=0.0,
        jobs=1,
        all_machines=False,
        scan_timeout=scan_timeout,
        scan_memory_limit=0.0,
    )
    stream = io.StringIO()
    with contextlib.redirect_stdout(stream):
        code = wrkslots_cli._cmd_audit(args)
    return code, stream.getvalue()


def test_audit_carries_the_census_without_moving_the_gate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path.resolve()
    project = root / "project"
    (project / "worktrees").mkdir(parents=True)
    (project / "live.py").write_text("# probe\n", encoding="utf-8")
    (project / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {root}/eden-mounts\n",
        encoding="utf-8",
    )
    (project / "worktrees/ACTIVE.node-a.json").write_text(
        json.dumps(
            {"schema": 2, "machine": "node-a", "revision": 1, "slots": []}
        ),
        encoding="utf-8",
    )
    (project / "worktrees/ARCHIVED.node-a.json").write_text(
        json.dumps(
            {"schema": 2, "machine": "node-a", "revision": 1, "records": []}
        ),
        encoding="utf-8",
    )

    def unread(_timeout: float) -> tuple[bytes | None, str | None]:
        raise AssertionError("the mount table was read for an empty audit")

    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", unread)
    code, text = _audit(root, "json")
    payload = cast(dict[str, object], json.loads(text))
    assert code == 0 and payload["redirection_output"] == []
    assert payload["redirection_output_gap"] is None
    assert payload["state"] == "ok"

    # A redirection mount no slot claims is reported and nothing more:
    # the gate, the attention list, and the exit code don't see it.
    (root / "eden-mounts").mkdir()
    point = root / "eden-mounts/agent/ghost/layer-out"
    line = f"1 0 8:1 / {point} rw - ext4 /dev/sda1 rw\n".encode()
    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", lambda _t: (line, None))
    code, text = _audit(root, "json")
    payload = cast(dict[str, object], json.loads(text))
    assert code == 0 and payload["state"] == "ok"
    assert payload["attention_slots"] == [] and payload["unknown_slots"] == []
    rows = cast(list[dict[str, object]], payload["redirection_output"])
    assert [(row["classification"], row["repo_path"], row["path"]) for row in rows] == [
        ("unattributed", "layer-out", str(point))
    ]
    code, text = _audit(root, "human")
    assert code == 0
    assert "redirection output (report only; audit cleans nothing here):" in text
    assert f"  unattributed - layer-out: {point} pool=/dev/sda1 ext4 8:1" in text
    # After the foreign-shard notes (none here) and before the gate,
    # so the action line stays the last word in both editions.
    assert text.index("redirection output") < text.index("state=ok")
    assert redirection_census.mount_table_error(None) == (
        "host mount table is unreadable: /proc/1/mountinfo (errno unknown)"
    )
    # The metrics phase is always there, with the census's own counts.
    code, text = _audit(root, "json")
    payload = cast(dict[str, object], json.loads(text))
    phases = cast(list[dict[str, object]], cast(dict[str, object], payload["metrics"])["phases"])
    census_phase = next(item for item in phases if item["name"] == "redirection-census")
    work = cast(dict[str, int], census_phase["work"])
    assert work["records"] == 0 and work["rows"] == 1
    assert set(work) >= {
        "targets", "work_consumed", "record_entries", "exhausted_subjects",
    }
    # The census wall clips to what remains of --scan-timeout.
    walls: list[float] = []

    def fake_census(*args: object) -> redirection_census.CensusResult:
        walls.append(cast(float, args[-1]))
        return redirection_census.unavailable_result(0, 0, "clipped for the test")

    monkeypatch.setattr(wrkslots_cli, "_audit_redirection_output", fake_census)
    code, text = _audit(root, "json", scan_timeout=10.0)
    assert code == 0 and walls and walls[0] <= 10.0
    assert json.loads(text)["redirection_output_gap"] == "clipped for the test"


def test_ownership_is_removals_and_overlaps_price_neither(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    cache = root / "cache/eden-a"
    record = _record(root, buck_out_root=cache / "buck-out")
    slot = record.slot_path
    shared = slot / "shared-target"
    nested = slot / "nested-target"
    for path in (
        shared, nested / "sub", cache / "cargo", cache / "buck-out",
        slot / "checkout/layer", slot / ".eden-state/x", slot / "x-target",
        slot / "a/b", slot / "a-b",
    ):
        path.mkdir(parents=True, exist_ok=True)
    known = (*record.known_checkouts, slot / "checkout")
    record = replace(record, known_checkouts=known)
    targets = {
        "a-out": shared, "b-out": shared, "c-out": nested, "d-out": nested / "sub",
        "e-out": cache / "cargo", "f-out": cache, "g-out": cache / "buck-out",
        "h-out": slot, "i-out": slot / "checkout/layer",
        "j-out": slot / ".eden-state/x",
        "k-out": Path(f"{slot}/../eden-a/x-target"),
        # `a-b` sorts between `a` and `a/b`, which must not hide the
        # ancestor from the overlap check.
        "l-out": slot / "a", "m-out": slot / "a-b", "n-out": slot / "a/b",
    }
    _write_record(
        slot,
        {repo: _entry("bind", target, root / f"derived/{repo}")
         for repo, target in targets.items()},
    )
    rows = {row.repo_path: row for row in _census(root, [record], mounts=[_mount(root)])}
    # Duplicate and nested targets would price the same bytes twice.
    for repo in ("a-out", "b-out", "c-out", "d-out", "l-out", "n-out"):
        assert rows[repo].overlaps_other_provable_target, repo
        assert rows[repo].ordinary_allocated_bytes is None
        assert rows[repo].subvolume_list_complete is None
        assert "neither is priced" in rows[repo].gaps[0]
    # Cargo, the cache root, and the roots themselves are outside.
    for repo in ("e-out", "f-out", "g-out", "h-out", "k-out"):
        assert "is outside the storage this slot owns" in rows[repo].gaps[0], repo
    assert not rows["m-out"].overlaps_other_provable_target
    assert "at or under a known checkout" in rows["i-out"].gaps[0]
    assert "at or under the slot's Eden state" in rows["j-out"].gaps[0]

    # A flat git checkout equal to the slot refuses everything in it,
    # while a record with no surviving checkout still censuses.
    flat = _record(root, "flat", eden_checkouts=())
    flat = replace(flat, known_checkouts=(flat.slot_path,))
    target = flat.slot_path / "layer-target"
    target.mkdir()
    _write_record(flat.slot_path, {"layer": _entry("bind", target, root / "derived/flat")})
    row = _census(root, [flat], mounts=[_mount(root)])[0]
    assert "known checkout" in row.gaps[0] and row.ordinary_allocated_bytes is None

    gone = _record(root, "gone", eden_checkouts=(), known_checkouts=())
    target, _derived = _linked_target(root, gone)
    (target / "file").write_bytes(b"x" * 4096)
    _write_record(gone.slot_path, {"layer-out": _entry("bind", target, root / "derived/gone")})
    row = _census(root, [gone], mounts=[_mount(root)])[0]
    assert row.ordinary_allocated_bytes is not None and row.derived_state == "absent"


def test_hidden_mounts_no_covering_mount_and_pseudo_filesystems(
    tmp_path: Path,
) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    (target / "file").write_bytes(b"x" * 4096)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    # A fresh mount over the root hides the xfs slot mount under it,
    # which only parent-following lookup can see.
    row = _census(
        root, [record],
        mounts=[
            _mount(root),
            _mount(record.slot_path, device="8:2", fstype="xfs", source="/dev/sda2"),
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
        ],
    )[0]
    assert row.pool.filesystem == "ext4" and row.ordinary_allocated_bytes is not None
    # Nothing covers the target, so the pool is unknown, not a walk.
    row = _census(root, [record], mounts=[_mount(root / "other")])[0]
    assert row.pool == Pool() and row.subvolume_list_complete is None
    assert row.gaps == (
        f"no mount in the host table covers {target}, so the pool is unknown",
    )
    # A fuse covering mount and a mount below the owned root refuse.
    for mounts in (
        [_mount(root), _mount(record.slot_path, device="0:9", fstype="fuse.edenfs", source="eden")],
        [_mount(root), _mount(target, device="8:2", fstype="xfs", source="/dev/sda2")],
    ):
        row = _census(root, [record], mounts=mounts)[0]
        assert "covers the target, so it is not walked" in row.gaps[0]
        assert row.ordinary_allocated_bytes is None
    # A duplicate id or a parent cycle is a malformed table, whole.
    for mounts in (
        [_mount(root, mount_id=1, parent_id=2), _mount(root / "x", mount_id=2, parent_id=1)],
        [_mount(root, mount_id=1), _mount(root / "x", mount_id=1)],
    ):
        result = _census_result(root, [record], table=MountTable(tuple(mounts)))
        assert result.rows == []
        assert result.gap == "host mount table is unreadable: /proc/1/mountinfo (malformed)"

    # tmpfs isn't storage a redirection could price, in either search.
    checkout = record.eden_checkouts[0]
    rows = _census(
        root, [record],
        mounts=[
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
            _mount(checkout, device="0:9", fstype="fuse.edenfs", source="eden"),
            _mount(checkout / "scratch", device="0:10", fstype="tmpfs", source="tmpfs"),
            _mount(root / "eden-mounts/agent/ghost/scratch", device="0:10", fstype="tmpfs", source="tmpfs"),
            _mount(root / "eden-mounts/agent/ghost/layer-out", device="8:1", fstype="ext4", source="/dev/sda1"),
        ],
    )
    assert [(row.classification, row.repo_path) for row in rows] == [
        ("provable", "layer-out"), ("unattributed", "layer-out"),
    ]


def test_bind_liveness_from_the_table_and_unchecked_symlinks(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target = record.slot_path / "layer-out-target"
    target.mkdir(parents=True)
    checkout = record.eden_checkouts[0]
    derived = checkout / "layer-out"
    _write_record(record.slot_path, {"layer-out": _entry("bind", target, derived)})
    covering = _mount(root, mount_root="/pool-sub")
    fuse = _mount(checkout, device="0:9", fstype="fuse.edenfs", source="eden")
    # Live is the table's answer alone: this namespace needn't even
    # hold the mount point, so nothing here stats it.
    bound = _mount(derived, mount_root=f"/pool-sub/{target.relative_to(root)}")
    row = _census(root, [record], mounts=[covering, fuse, bound])[0]
    assert row.derived_state == "live" and row.ordinary_allocated_bytes is not None
    for mount in (
        _mount(derived, mount_root="/pool-sub/elsewhere"),
        _mount(derived, mount_root=f"/pool-sub/{target.relative_to(root)}",
               device="8:2", fstype="xfs", source="/dev/sda2"),
    ):
        row = _census(root, [record], mounts=[covering, fuse, mount])[0]
        assert row.derived_state == "mismatch"
    assert _census(root, [record], mounts=[covering, fuse])[0].derived_state == "absent"

    # A symlink under a checkout or a fuse mount, or outside the
    # proven host namespace, is unchecked rather than guessed at.
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    row = _census(root, [record], mounts=[covering, fuse])[0]
    assert row.derived_state == "unchecked" and row.ordinary_allocated_bytes is not None
    outside = root / "derived/layer-out"
    outside.parent.mkdir(parents=True)
    outside.symlink_to(target, target_is_directory=True)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, outside)})
    assert _census(root, [record], mounts=[covering])[0].derived_state == "live"
    row = _census(root, [record], mounts=[covering], host_namespace=False)[0]
    assert row.derived_state == "unchecked"
    fuse_elsewhere = _mount(root / "derived", device="0:9", fstype="fuse.x", source="x")
    row = _census(root, [record], mounts=[covering, fuse_elsewhere])[0]
    assert row.derived_state == "unchecked"


def test_quota_modes_come_from_sysfs_alone(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, base = _layer_target(root, record)
    del target
    variants = [
        ({"mode": "squota"}, "simple", None),
        ({"mode": "qgroup"}, "full", None),
        ({"enabled": "0"}, "none", f"quotas are off for {root}"),
        ({"inconsistent": "1"}, "simple", f"quota accounting for {root} is inconsistent"),
        ({"mode": "weird"}, None, f"quota mode for {root} is unknown"),
    ]
    for flags, mode, gap in variants:
        _sysfs(root, **flags)
        fake = FakeBtrfs(listed=base.listed, qgroups=base.qgroups)
        row = _census(
            root, [record], mounts=[_mount(root)], reader=_reader(fake),
            subvolume_test=_is_layer,
        )[0]
        assert row.pool.quota_mode == mode, flags
        assert row.subvolume_list_complete is True
        if gap is None:
            assert row.subvolumes[0].referenced_bytes == 10000 and row.gaps == ()
            assert [call[0][1] for call in fake.calls] == ["subvolume", "qgroup"]
        else:
            # The list still stands; the command that would price
            # qgroups doesn't run at all.
            assert row.subvolumes[0].referenced_bytes is None
            assert row.gaps == (f"{gap}, so qgroup bytes are not reported",)
            assert [call[0][1] for call in fake.calls] == ["subvolume"]
    assert row.pool.quota_inconsistent is False

    # Sysfs naming a mode but not whether the accounting holds
    # together prices no better than an unknown mode.
    _sysfs(root, mode="squota")
    (root / "sysfs/fs-1/qgroups/inconsistent").unlink()
    fake = FakeBtrfs(listed=base.listed, qgroups=base.qgroups)
    row = _census(
        root, [record], mounts=[_mount(root)], reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    assert row.pool.quota_mode == "simple"
    assert row.pool.quota_inconsistent is None
    assert row.subvolumes[0].referenced_bytes is None
    assert row.gaps == (
        f"quota inconsistency for {root} is unknown, "
        "so qgroup bytes are not reported",
    )
    assert [call[0][1] for call in fake.calls] == ["subvolume"]


def test_cleanup_stays_inside_the_share_at_fifty_one_slots(
    tmp_path: Path,
) -> None:
    # The delta review's arithmetic, as a fixture: 51 slots share 30
    # seconds, every privileged list read times out, and cleanup
    # spends its whole bound each time. Reserving that cleanup in
    # the allowance is what lets every peer attempt a command on an
    # equal share; the five-second mount grace let six slots eat the
    # wall and left the rest exhausted without one.
    root = tmp_path.resolve()
    records = []
    for index in range(51):
        record = _record(root, f"eden-{index:02d}")
        target, derived, _fake = _layer_target(root, record)
        del target, derived
        records.append(record)
    now = [0.0]
    timeouts: list[float] = []

    def timing_out(
        argv: list[str], _sudo: bool, timeout: float, _out: int, _err: int
    ) -> tuple[int, str, str]:
        timeouts.append(timeout)
        # The production runner's whole cost: its deadline, then the
        # cleanup bounds the census named.
        now[0] += timeout + redirection_census.COMMAND_CLEANUP_SECONDS
        raise worktreesimage.WorktreesImageTimeout("timed out")

    reader = ProductionBtrfsReader(
        runner=timing_out, refusal_probe=lambda _argv, _site: None
    )
    rows = _census(
        root, records, mounts=[_mount(root)], reader=reader,
        subvolume_test=_is_layer, wall_seconds=30.0, clock=lambda: now[0],
    )
    share = 30.0 / 51 - redirection_census.COMMAND_CLEANUP_SECONDS
    assert len(timeouts) == 51, timeouts
    assert all(abs(timeout - share) < 1e-9 for timeout in timeouts), timeouts
    assert now[0] <= 30.0 + 1e-9
    gap = "redirection census wall share for this slot is exhausted"
    assert [row.gaps for row in rows] == [(gap,)] * 51


def test_flat_directory_stats_meet_the_wall(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Listing debits the names, and stat'ing them is the other half
    # of the cost. The fake clock moves only inside a stat, the way
    # a hot filesystem spends real time there, so a walk that checks
    # the wall only at directories would stat the whole directory
    # before noticing.
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    for index in range(200):
        (target / f"f{index:03d}").write_bytes(b"x")
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    now = [0.0]
    stats = [0]
    real_stat = os.stat

    def slow_stat(*args: object, **kwargs: object) -> os.stat_result:
        if "dir_fd" in kwargs:
            stats[0] += 1
            now[0] += 0.01
        return real_stat(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "stat", slow_stat)
    row = _census(
        root, [record],
        mounts=[_mount(root, device="8:1", fstype="ext4", source="/dev/sda1")],
        wall_seconds=1.0, clock=lambda: now[0],
    )[0]
    # One stat may overrun, since it runs in this process; the walk
    # doesn't start the next entry after it.
    assert stats[0] == 100, stats
    assert row.gaps == ("redirection census wall share for this slot is exhausted",)
    assert row.ordinary_allocated_bytes is None


def test_a_bind_without_a_device_is_not_live(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target = record.slot_path / "layer-out-target"
    target.mkdir()
    derived = record.eden_checkouts[0] / "layer-out"
    _write_record(record.slot_path, {"layer-out": _entry("bind", target, derived)})
    below = target.relative_to(root).as_posix()
    row = _census(
        root, [record],
        mounts=[
            _mount(root, device=None, fstype="ext4", source="/dev/a"),
            _mount(
                derived, mount_root=f"/{below}", device=None,
                fstype="ext4", source="/dev/other",
            ),
        ],
    )[0]
    # Two absent devices aren't one filesystem, however neatly the
    # root lines up and whatever the sources say.
    assert row.derived_state == "mismatch"
    assert row.ordinary_allocated_bytes is not None


def test_fair_shares_do_not_starve_a_cheap_peer(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    records = []
    for slot, files in (("eden-a", 30), ("eden-b", 1)):
        record = _record(root, slot)
        target, derived = _linked_target(root, record)
        for index in range(files):
            (target / f"file-{index:02d}").write_bytes(b"x")
        _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
        records.append(record)
    ext4 = [_mount(root, device="8:1", fstype="ext4", source="/dev/sda1")]
    result = _census_result(root, records, mounts=ext4, work_limit=10)
    assert "work share of 5 entries" in result.rows[0].gaps[0]
    assert result.rows[1].gaps == ()
    assert result.rows[1].ordinary_allocated_bytes is not None
    assert result.work["exhausted_subjects"] == 1
    assert result.work["targets"] == 2 and result.work["work_consumed"] == 7

    # The wall divides the same way: the clock spends a second a
    # call, with no directory boundary anywhere in the expensive
    # target. The stat-shaped version of this is its own test above.
    now = [0.0]

    def clock() -> float:
        value = now[0]
        now[0] += 1.0
        return value

    rows = _census(root, records, mounts=ext4, wall_seconds=20.0, clock=clock)
    assert rows[0].gaps == ("redirection census wall share for this slot is exhausted",)
    assert rows[1].gaps == () and rows[1].ordinary_allocated_bytes is not None
    now[0] = 0.0
    row = _census(root, records[:1], mounts=ext4, wall_seconds=5.0, clock=clock)[0]
    assert row.gaps == ("redirection census wall share for this slot is exhausted",)
    assert row.ordinary_allocated_bytes is None


def test_record_and_scan_caps(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    state = record.slot_path / ".eden-state"
    state.mkdir(parents=True)
    path = state / "wrkslots-redirections.json"
    # Five thousand malformed entries must not become five thousand
    # rows under a work share of one, by bytes or by entries.
    path.write_bytes(b" " * 262_145)
    result = _census_result(root, [record], mounts=[_mount(root)], work_limit=1)
    assert len(result.rows) == 1
    assert result.rows[0].gaps == (f"redirection record exceeds the census limits: {path}",)
    assert result.rows[0].redirection_record_sha256 is None
    _write_record(record.slot_path, {f"out-{index}": 7 for index in range(5_000)})
    result = _census_result(root, [record], mounts=[_mount(root)], work_limit=1)
    assert len(result.rows) == 1 and "exceeds the census limits" in result.rows[0].gaps[0]
    _write_record(record.slot_path, {f"out-{index}": 7 for index in range(257)})
    result = _census_result(root, [record], mounts=[_mount(root)])
    assert len(result.rows) == 1 and result.work["record_entries"] == 257

    # An over-cap unregistered record gives no record rows, and the
    # scan still runs; an over-cap scan is one gap row.
    gone = root / "slots/gone"
    (gone / "stray-target").mkdir(parents=True)
    (gone / ".eden-state").mkdir()
    (gone / ".eden-state/wrkslots-redirections.json").write_bytes(b" " * 262_145)
    rows = _census(root, unregistered=[("agent", gone)], mounts=[_mount(root)])
    assert [row.repo_path for row in rows] == ["stray"]
    for index in range(1_025):
        (gone / f"name-{index}").write_bytes(b"")
    result = _census_result(root, unregistered=[("agent", gone)], mounts=[_mount(root)])
    assert len(result.rows) == 1
    assert result.rows[0].gaps == (f"directory scan exceeds the census limits: {gone}",)
    assert result.work["target_scan_names"] == 1_025
    # Over-cap by-uuid and sysfs scans leave their answers unknown.
    by_uuid = root / "many-uuids"
    by_uuid.mkdir()
    for index in range(4_097):
        (by_uuid / f"uuid-{index}").write_bytes(b"")
    assert redirection_census._uuid_map(by_uuid) == ({}, {}, 4_097)


def test_unregistered_records_may_not_name_the_host(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    gone = root / "slots/gone"
    real = gone / "custom-output"
    real.mkdir(parents=True)
    (gone / "checkout/layer").mkdir(parents=True)
    _write_record(
        gone,
        {
            "etc": _entry("bind", Path("/etc"), root / "derived/etc"),
            "usr": _entry("bind", Path("/usr"), root / "derived/usr"),
            "missing": _entry("bind", gone / "missing", root / "derived/m"),
            "../evil": _entry("bind", real, root / "derived/evil"),
            "checkout": _entry("bind", gone / "checkout/layer", root / "derived/c"),
            "real": _entry("bind", real, root / "derived/real"),
        },
    )
    rows = _census(root, unregistered=[("agent", gone)], mounts=[_mount(root)])
    assert [(row.repo_path, row.path) for row in rows] == [("real", str(real))]
    assert rows[0].provenance.origin_directory == ("agent", gone)


def test_bound_subvolume_is_a_mount_gap_beside_priced_roots(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, _derived, fake = _layer_target(root, record)
    planted = target / "planted"
    planted.mkdir()
    row = _census(
        root, [record],
        mounts=[_mount(root), _mount(planted, device="0:45", source="/dev/md1")],
        reader=_reader(fake), subvolume_test=_is_layer,
    )[0]
    # What the list proved stays, beside false completeness and null
    # ordinary bytes.
    assert row.subvolumes[0].referenced_bytes == 10000
    assert row.subvolume_list_complete is False
    assert row.ordinary_allocated_bytes is None
    # A bound subvolume itself isn't a root: the mount point wins
    # over the subvolume test.
    empty = FakeBtrfs()
    row = _census(
        root, [record],
        mounts=[_mount(root), _mount(target / "layer-a")],
        reader=_reader(empty), subvolume_test=_is_layer,
    )[0]
    assert row.subvolumes == () and row.subvolume_list_complete is False
    assert row.gaps == (f"mount point inside the target: {target / 'layer-a'}",)


def test_command_failures_are_worded_from_a_shared_set(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    _target, _derived, base = _layer_target(root, record)

    def run(runner: redirection_census.CommandRunner) -> Row:
        reader = ProductionBtrfsReader(runner=runner, refusal_probe=lambda _a, _s: None)
        return _census(
            root, [record], mounts=[_mount(root)], reader=reader,
            subvolume_test=_is_layer,
        )[0]

    def failing(error: BaseException) -> redirection_census.CommandRunner:
        def runner(argv: list[str], sudo: bool, timeout: float, out: int, err: int) -> tuple[int, str, str]:
            if argv[1] == "qgroup":
                raise error
            return FakeBtrfs(listed=base.listed)(argv, sudo, timeout, out, err)

        return runner

    cases = [
        (OSError(2, "no such file", "sudo"), "cannot run sudo (errno 2)"),
        (worktreesimage.WorktreesImageError("output is not UTF-8"), "output is not UTF-8"),
        (
            worktreesimage.WorktreesImageError("output exceeds 16777216 bytes"),
            "output exceeds 16777216 bytes",
        ),
        (worktreesimage.WorktreesImageTimeout("x"), "timed out after 10 seconds"),
    ]
    for error, shown in cases:
        row = run(failing(error))
        assert row.gaps == (f"btrfs qgroup read for {root} failed: {shown}",), shown
    # A nonzero exit keeps its first non-empty line, capped, and a
    # table over the line cap is a failure like any other.
    fake = FakeBtrfs(listed=base.listed, qgroup_error=(1, "\n  " + "x" * 600 + "\nsecond\n"))
    assert run(fake).gaps == (f"btrfs qgroup read for {root} failed: " + "x" * 512,)
    fake = FakeBtrfs(listed=base.listed, qgroups="x\n" * 200_001)
    row = run(fake)
    assert row.gaps == (f"btrfs qgroup read for {root} failed: output exceeds 200000 lines",)


def test_one_qgroup_read_prices_three_targets_on_a_pool(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    entries: dict[str, object] = {}
    root_ids: dict[str, int] = {}
    for index, repo in enumerate(("a-out", "b-out", "c-out")):
        target = record.slot_path / f"{repo}-target"
        (target / "layer-a").mkdir(parents=True)
        entries[repo] = _entry("bind", target, root / f"derived/{repo}")
        root_ids[str(target / "layer-a")] = 300 + index
    _write_record(record.slot_path, entries)
    fake = FakeBtrfs(
        root_ids=root_ids,
        qgroups=_qgroup_text([(300, 10, 1), (301, 20, 2), (302, 30, 3)]),
    )
    result = _census_result(
        root, [record], mounts=[_mount(root)], reader=_reader(fake),
        subvolume_test=_is_layer,
    )
    assert [row.subvolumes[0].referenced_bytes for row in result.rows] == [10, 20, 30]
    assert [call[0][1] for call in fake.calls].count("qgroup") == 1
    assert [call[0][1] for call in fake.calls].count("subvolume") == 3
    assert result.work["qgroup_lines"] > 0
    # A cached failure is just as shared.
    fake = FakeBtrfs(root_ids=root_ids, qgroup_error=(1, "ERROR: no qgroups\n"))
    rows = _census(
        root, [record], mounts=[_mount(root)], reader=_reader(fake),
        subvolume_test=_is_layer,
    )
    assert [call[0][1] for call in fake.calls].count("qgroup") == 1
    assert all("ERROR: no qgroups" in row.gaps[0] for row in rows)


def test_measured_at_is_measurement_start_or_discovery(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    _write_record(
        record.slot_path,
        {"a-out": _entry("symlink", target, derived), "b-out": 7},
    )
    stamps = iter(f"t{index}" for index in range(10))
    rows = _census(
        root, [record], mounts=[_mount(root)], utc_clock=lambda: next(stamps)
    )
    by_repo = {row.repo_path: row for row in rows}
    assert by_repo["b-out"].measured_at == "t1"
    assert by_repo["a-out"].measured_at == "t2"


def test_bounded_runner_drains_caps_and_bounds_descendants(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(slotimage, "TERM_GRACE_SECONDS", 0.05)
    monkeypatch.setattr(slotimage, "REAP_SECONDS", 2.0)
    script = (
        "import sys; sys.stdout.buffer.write(b'x'*220000); "
        "sys.stdout.buffer.flush(); sys.stderr.buffer.write(b'y'*220000)"
    )
    result = slotimage.run_bounded_bytes([sys.executable, "-c", script], timeout=10)
    assert len(result.stdout) == len(result.stderr) == 220000
    echoed = slotimage.run_bounded_text(
        [sys.executable, "-c", "import sys; sys.stdout.write(sys.stdin.read())"],
        timeout=10, input="x" * 100000,
    )
    assert echoed.stdout == "x" * 100000
    # A descendant that inherits a pipe can't hang the caller past
    # the deadline and its bounded cleanup.
    started = time.monotonic()
    with pytest.raises(subprocess.TimeoutExpired):
        slotimage.run_bounded_bytes(
            ["/bin/sh", "-c", "sleep 30 & echo done"], timeout=0.3
        )
    assert time.monotonic() - started < 5
    # An output cap stops the command rather than the reader.
    with pytest.raises(slotimage.CommandOutputLimit) as caught:
        slotimage.run_bounded_bytes(
            [sys.executable, "-c", "import sys,time; sys.stdout.write('x'*10000); sys.stdout.flush(); time.sleep(30)"],
            timeout=10, stdout_limit=1000,
        )
    assert str(caught.value) == "output exceeds 1000 bytes"
    with pytest.raises(slotimage.CommandOutputNotUtf8):
        slotimage.run_bounded_text(
            [sys.executable, "-c", "import sys; sys.stdout.buffer.write(b'\\xff')"],
            timeout=10,
        )
    # A caller may name the cleanup bounds, and a timeout and a cap
    # both spend exactly those rather than the mount defaults this
    # test monkeypatched above. The fake cleanup kills the leader
    # itself, since recording the bounds is the point here.
    cleanups: list[tuple[object, object]] = []

    def recording_stop(
        process: subprocess.Popen[bytes], **kwargs: object
    ) -> None:
        cleanups.append((kwargs["term_grace_seconds"], kwargs["reap_seconds"]))
        process.kill()
        process.wait()

    monkeypatch.setattr(slotimage, "stop_process_group", recording_stop)
    with pytest.raises(subprocess.TimeoutExpired):
        slotimage.run_bounded_bytes(
            [sys.executable, "-c", "import time; time.sleep(30)"],
            timeout=0.2, term_grace_seconds=0.05, reap_seconds=0.05,
        )
    with pytest.raises(slotimage.CommandOutputLimit):
        slotimage.run_bounded_bytes(
            [sys.executable, "-c", "import sys,time; sys.stdout.write('x'*10000); sys.stdout.flush(); time.sleep(30)"],
            timeout=10, stdout_limit=1000,
            term_grace_seconds=0.05, reap_seconds=0.05,
        )
    assert cleanups == [(0.05, 0.05), (0.05, 0.05)]
    monkeypatch.undo()
    monkeypatch.setattr(slotimage, "TERM_GRACE_SECONDS", 0.05)
    monkeypatch.setattr(slotimage, "REAP_SECONDS", 2.0)
    # The census route names its own bounds all the way down: its
    # default runner, through the btrfs reading, to the bounded
    # runner. Nothing live runs here.
    seen_runner: dict[str, object] = {}

    def fake_bounded(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        seen_runner.update(kwargs)
        return subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(slotimage, "run_bounded_text", fake_bounded)
    monkeypatch.setattr(slotimage, "admin_program", lambda name, **_k: name)
    monkeypatch.setattr(supervise, "active", lambda: False)
    assert redirection_census._default_runner(
        ["btrfs", "subvolume", "list", "/x"], False, 1.0, 4096, 512
    ) == (0, "", "")
    assert seen_runner["term_grace_seconds"] == 0.05
    assert seen_runner["reap_seconds"] == 0.05
    assert seen_runner["timeout"] == 1.0
    # Supervised execution has no cap seam, so it checks the result
    # and refuses over-cap or non-UTF-8 output by the same names.
    monkeypatch.setattr(supervise, "active", lambda: True)
    monkeypatch.setattr(slotimage, "admin_program", lambda name, **_k: name)
    answers = iter([
        subprocess.CompletedProcess(["btrfs"], 0, "x" * 100, ""),
        subprocess.CompletedProcess(["btrfs"], 0, "\udcff", ""),
    ])
    monkeypatch.setattr(supervise, "run_command", lambda *_a, **_k: next(answers))
    for shown in ("output exceeds 4 bytes", "output is not UTF-8"):
        with pytest.raises(worktreesimage.WorktreesImageError) as caught_error:
            worktreesimage.btrfs_read_command(
                ["btrfs", "qgroup", "show", "/x"], timeout=5,
                stdout_limit=4, stderr_limit=64 * 1024,
            )
        assert str(caught_error.value) == shown


def test_host_table_bytes_routes_and_causes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path.resolve()
    table = root / "mountinfo"
    line = f"1 0 8:1 / {root} rw - ext4 /dev/sda1 rw\n".encode()
    table.write_bytes(line)
    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(supervise, "active", lambda: False)
    assert wrkslots_cli._host_mount_table_bytes(5.0, _path=str(table)) == (line, None)
    data, error = wrkslots_cli._host_mount_table_bytes(5.0, _path=str(root / "missing"))
    assert data is None
    assert error == "host mount table is unreadable: /proc/1/mountinfo (errno 2)"
    table.write_bytes(b"x" * (4 * 1024 * 1024 + 1))
    data, error = wrkslots_cli._host_mount_table_bytes(5.0, _path=str(table))
    assert data is None and error is not None and "exceeds 4194304 bytes" in error
    # A coordinator box reads through the user manager; a failed
    # command there is its own cause.
    table.write_bytes(line)
    monkeypatch.setattr(slotimage, "box_kind", lambda: "coordinator")
    seen: list[list[str]] = []

    def identity(argv: list[str]) -> list[str]:
        seen.append(list(argv))
        return argv

    monkeypatch.setattr(slotimage, "_user_manager_argv", identity)
    assert wrkslots_cli._host_mount_table_bytes(5.0, _path=str(table)) == (line, None)
    assert seen[0][1:] == ["-c", str(4 * 1024 * 1024 + 1), str(table)]
    data, error = wrkslots_cli._host_mount_table_bytes(5.0, _path=str(root / "missing"))
    assert data is None and error is not None and error.endswith("(command failed)")
    # Malformed bytes refuse whole at the strict parser.
    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", lambda _t: (b"junk\n", None))
    record = _record(root)
    parsed = wrkslots_cli._redirection_mount_table([record], [], root / "eden-mounts", 5.0)
    assert parsed.mounts is None and parsed.error is not None
    assert parsed.error.endswith("(malformed)")
    # The table's five seconds include its cleanup, the way a
    # btrfs command's share does, and a remainder the cleanup alone
    # would spend starts no child at all.
    budgets: list[float] = []

    def recording_bytes(timeout: float) -> tuple[bytes | None, str | None]:
        budgets.append(timeout)
        return None, redirection_census.mount_table_gap("timed out")

    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", recording_bytes)
    monkeypatch.setattr(
        redirection_census, "needs_mount_table", lambda *_a: True
    )
    wrkslots_cli._redirection_mount_table([record], [], root / "eden-mounts", 30.0)
    assert budgets == [5.0 - redirection_census.COMMAND_CLEANUP_SECONDS]
    parsed = wrkslots_cli._redirection_mount_table(
        [record], [], root / "eden-mounts", redirection_census.COMMAND_CLEANUP_SECONDS
    )
    assert budgets == [5.0 - redirection_census.COMMAND_CLEANUP_SECONDS]
    assert parsed.error is not None and parsed.error.endswith("(timed out)")
    # A slot box gets the gap before any table read.
    monkeypatch.setattr(slotimage, "box_kind", lambda: "slot")

    def unread(_timeout: float) -> tuple[bytes | None, str | None]:
        raise AssertionError("a slot box read the host table")

    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", unread)
    result = wrkslots_cli._audit_redirection_output(
        cast(wrkslots_cli.Config, object()), [], [], {}, 30.0
    )
    assert result.rows == [] and result.gap == redirection_census.SLOT_BOX_GAP


def test_stale_snapshot_revalidation_is_per_row(tmp_path: Path) -> None:
    root = tmp_path.resolve()
    record = _record(root)
    target, derived = _linked_target(root, record)
    (target / "file").write_bytes(b"x" * 4096)
    _write_record(record.slot_path, {"layer-out": _entry("symlink", target, derived)})
    gone = root / "slots/gone"
    (gone / "stray-target").mkdir(parents=True)
    point = root / "eden-mounts/agent/ghost/layer-out"
    rows = _census(
        root, [record], unregistered=[("agent", gone)],
        mounts=[
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1"),
            _mount(point, device="8:1", fstype="ext4", source="/dev/sda1"),
        ],
    )
    assert [row.classification for row in rows] == [
        "provable", "unattributed", "unattributed",
    ]
    key = ("node-a", "eden-a", 3)
    on_disk = {("agent", record.slot_path), ("agent", gone)}

    def revalidate(**changes: object) -> list[Row]:
        snapshot: dict[str, object] = {
            "snapshot_records": {key: DIGEST}, "current_records": {key: DIGEST},
            "snapshot_journals": {}, "current_journals": {},
            "snapshot_seals": {}, "current_seals": {},
            "snapshot_seal_by_slot": {}, "current_seal_by_slot": {},
            "snapshot_seal_errors": {}, "current_seal_errors": {},
            "snapshot_on_disk": on_disk, "current_on_disk": on_disk,
        }
        snapshot.update(changes)
        return wrkslots_cli._revalidate_redirection_rows(rows, **snapshot)  # type: ignore[arg-type]

    assert revalidate() == rows
    # A record change takes the provable row's bytes and marks the
    # unclaimed mount stale, while the directory row stands.
    changed = revalidate(current_records={})
    assert changed[0].ordinary_allocated_bytes is None
    assert changed[0].subvolume_list_complete is None
    assert changed[0].measured_at == TIME and changed[0].generation == 3
    assert redirection_census.STALE_GAP in changed[0].gaps
    by_path = {row.path: row for row in changed}
    assert redirection_census.STALE_GAP in by_path[str(point)].gaps
    assert by_path[str(gone / "stray-target")].gaps == ()
    # A journal or seal identity change does the same to the record's
    # row, and a rewritten redirection record is caught by digest.
    for changes in (
        {"current_journals": {"eden-a": ("other",)}},
        {"current_seal_by_slot": {("node-a", "eden-a"): {3: "x"}}},
    ):
        assert revalidate(**changes)[0].ordinary_allocated_bytes is None
    _write_record(record.slot_path, {"layer-out": _entry("bind", target, derived)})
    assert revalidate()[0].ordinary_allocated_bytes is None
    # A directory that left the on-disk set loses its row's claim.
    changed = revalidate(current_on_disk={("agent", record.slot_path)})
    by_path = {row.path: row for row in changed}
    assert redirection_census.STALE_GAP in by_path[str(gone / "stray-target")].gaps


@pytest.mark.usefixtures("pinned_process_evidence")
def test_all_machines_census_uses_the_local_registered_set(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots.tests.test_audit_state_rust import _fixture

    root = _fixture(tmp_path)
    stray = root / "worktrees/ghost/stray-target"
    stray.mkdir(parents=True)
    state = json.loads((root / "worktrees/ACTIVE.node-a.json").read_text())
    foreign = json.loads(json.dumps(state["slots"][0]))
    foreign["slot"] = "ghost"
    foreign["agent"] = "agent-ghost"
    foreign["machine"] = "node-b"
    foreign["checkouts"][0]["path"] = "worktrees/ghost/repo"
    (root / "worktrees/ACTIVE.node-b.json").write_text(
        json.dumps({"schema": 2, "machine": "node-b", "revision": 7, "slots": [foreign]})
    )
    (root / "worktrees/ARCHIVED.node-b.json").write_text(
        json.dumps({"schema": 2, "machine": "node-b", "revision": 3, "records": []})
    )
    line = f"1 0 8:1 / {tmp_path.resolve()} rw - ext4 /dev/sda1 rw\n".encode()
    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(wrkslots_cli, "_host_mount_table_bytes", lambda _t: (line, None))
    args = argparse.Namespace(
        project_root=str(root), machine=None, format="json", gate=False,
        cache_census_state=str(tmp_path / "census.json"), cache_work_limit=100000,
        cache_wall_seconds=60.0, cache_plan_total_seconds=30.0, wait_lock=0.0,
        jobs=1, all_machines=True, scan_timeout=60.0, scan_memory_limit=0.0,
    )
    stream = io.StringIO()
    with contextlib.redirect_stdout(stream):
        wrkslots_cli._cmd_audit(args)
    payload = json.loads(stream.getvalue())
    rows = payload["redirection_output"]
    assert [(row["classification"], row["repo_path"], row["path"]) for row in rows] == [
        ("unattributed", "stray", str(stray))
    ]


def test_parity_edges_hidden_inferred_quota_and_rolled_shares(tmp_path: Path) -> None:
    """#3487 harmonization probes, mirrored in Rust.

    A mount inferred under a checkout disappears when a fresher
    mount over the checkout hides it, an unrelated filesystem's huge
    devices directory can't make a pool unknown, inconsistency beats
    quotas-off in the gap, and an unused work share rolls forward
    into the next subject's exact share.
    """

    root = tmp_path.resolve()
    record = _record(root)
    checkout = record.eden_checkouts[0]

    def table(tool_parent: int) -> MountTable:
        return MountTable((
            _mount(root, device="8:1", fstype="ext4", source="/dev/sda1", mount_id=1),
            _mount(checkout / "tool", device="8:2", fstype="ext4", source="/dev/sda2",
                   mount_id=2, parent_id=tool_parent),
            _mount(checkout, device="8:1", fstype="ext4", source="/dev/sda1",
                   mount_id=3, parent_id=1),
        ))

    assert _census(root, [record], table=table(1)) == []
    rows = _census(root, [record], table=table(3))
    assert [(row.classification, row.repo_path) for row in rows] == [("inferred", "tool")]

    _target, _derived, base = _layer_target(root, record)
    _sysfs(root, enabled="0", inconsistent="1")
    many = root / "sysfs/other/devices"
    many.mkdir(parents=True)
    for index in range(1_025):
        (many / f"device-{index}").mkdir()
    fake = FakeBtrfs(listed=base.listed, qgroups=base.qgroups)
    row = _census(
        root, [record], mounts=[_mount(root)], reader=_reader(fake),
        subvolume_test=_is_layer,
    )[0]
    assert row.pool.quota_mode == "none" and row.pool.quota_inconsistent is True
    assert row.gaps == (
        f"quota accounting for {root} is inconsistent, so qgroup bytes are not reported",
    )
    assert [call[0][1] for call in fake.calls] == ["subvolume"]

    records = []
    for slot, files in (("eden-a", 1), ("eden-b", 30), ("eden-c", 1)):
        peer = _record(root / "fair", slot)
        target, derived = _linked_target(root / "fair", peer)
        for index in range(files):
            (target / f"file-{index:02d}").write_bytes(b"x")
        _write_record(peer.slot_path, {"layer-out": _entry("symlink", target, derived)})
        records.append(peer)
    fair = root / "fair"
    rows = _census(
        fair, records,
        mounts=[_mount(fair, device="8:1", fstype="ext4", source="/dev/sda1")],
        work_limit=12,
    )
    assert rows[0].gaps == () and rows[2].gaps == ()
    # Eden-a spent 2 of its 4, so eden-b gets (12-2)//2, not 12//3.
    assert rows[1].gaps == (
        "redirection census work share of 5 entries for this slot is exhausted",
    )
