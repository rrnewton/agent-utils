"""Phase 2a (#1300): pidfd-first liveness evidence and scoped census.

Cost assertions are counts (processes enumerated, /proc listings), never
wall time. Pre-namespace records (the five-key identity) must answer
exactly as before.
"""

from __future__ import annotations

import errno
import os
from collections.abc import Iterator
from pathlib import Path

import pytest

from wrkslots import cli


def _identity(pid: int, **overrides: object) -> cli.ProcessIdentity:
    values: dict[str, object] = {
        "pid": pid,
        "start_ticks": 1,
        "boot_id": "boot",
        "host_id": "host",
        "cgroup_path": "/fixture",
    }
    values.update(overrides)
    return cli.ProcessIdentity(**values)  # type: ignore[arg-type]


def test_identity_round_trip_with_dual_namespace_fields() -> None:
    identity = _identity(
        42, namespace_pid=7, pidns_inode="pid:[4026532000]"
    )
    obj = cli._identity_to_obj(identity)
    assert isinstance(obj, dict)
    assert obj["namespace_pid"] == 7
    assert obj["pidns_inode"] == "pid:[4026532000]"
    assert cli._identity_from_obj(obj, "owner") == identity


def test_old_identity_without_dual_fields_parses_and_omits_on_write() -> None:
    old = {
        "pid": 42,
        "start_ticks": 1,
        "boot_id": "boot",
        "host_id": "host",
        "cgroup_path": "/fixture",
    }
    identity = cli._identity_from_obj(old, "owner")
    assert identity is not None
    assert identity.namespace_pid is None
    assert identity.pidns_inode is None
    # Omitting absent fields is what lets old readers keep reading new records.
    assert cli._identity_to_obj(identity) == old


def test_live_owner_answers_via_pidfd_without_listing_proc(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    identity = cli._read_process_identity(os.getpid())
    listings: list[object] = []
    real_listdir = os.listdir

    def counting_listdir(
        path: str | bytes | os.PathLike[str] | os.PathLike[bytes] | int = ".",
        *args: object,
        **kwargs: object,
    ) -> list[str]:
        listings.append(path)
        result = real_listdir(path)
        return [str(item) for item in result]

    monkeypatch.setattr(os, "listdir", counting_listdir)
    state, _detail, source = cli._process_state_with_evidence(identity)
    assert state == "live"
    assert source == "pidfd"
    assert "/proc" not in listings and Path("/proc") not in listings


def test_pidfd_unavailable_falls_back_to_named_legacy_scan(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    identity = cli._read_process_identity(os.getpid())

    def refused(pid: int) -> int:
        raise PermissionError(1, "pidfd unavailable for test")

    monkeypatch.setattr(os, "pidfd_open", refused)
    state, _detail, source = cli._process_state_with_evidence(identity)
    assert state == "live"
    assert source == "legacy-scan"


def test_dead_owner_answers_via_pidfd() -> None:
    # A PID above the kernel maximum cannot be live; pidfd_open proves it.
    from dataclasses import replace

    live = cli._read_process_identity(os.getpid())
    identity = replace(live, pid=4_194_304 + 12345)
    state, _detail, source = cli._process_state_with_evidence(identity)
    assert state == "dead"
    assert source == "pidfd"


def test_no_owner_has_no_evidence_source() -> None:
    state, _detail, source = cli._process_state_with_evidence(None)
    assert state == "indeterminate"
    assert source == "none"


def _fake_cgroup(root: Path, name: str, pids: list[int]) -> Path:
    group = root / name
    group.mkdir(parents=True)
    (group / "cgroup.procs").write_text(
        "".join(f"{pid}\n" for pid in pids), encoding="ascii"
    )
    return group


def test_cgroup_member_pids_counts_only_the_named_cgroup(tmp_path: Path) -> None:
    _fake_cgroup(tmp_path, "team", [os.getpid(), 4_194_304 + 1])
    _fake_cgroup(tmp_path, "other", [4_194_304 + 2, 4_194_304 + 3])
    members = cli._cgroup_member_pids("/team", cgroup_root=tmp_path)
    assert members == cli._CgroupMembers(
        pids=(os.getpid(), 4_194_304 + 1), indeterminate=False
    )


def test_cgroup_member_pids_unavailable_is_none(tmp_path: Path) -> None:
    assert cli._cgroup_member_pids("/missing", cgroup_root=tmp_path) is None


def test_scoped_census_sees_only_cgroup_members(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    slot = tmp_path / "slot"
    slot.mkdir()
    monkeypatch.chdir(slot)
    _fake_cgroup(tmp_path, "team", [os.getpid()])
    record_owner = _identity(os.getpid(), cgroup_path="/team")
    record = object.__new__(cli.ActiveRecord)
    object.__setattr__(record, "owner", record_owner)
    census = cli._scoped_cgroup_slot_users(slot, record, cgroup_root=tmp_path)
    assert census is not None
    assert any(pid == os.getpid() for pid, _kind, _detail in census.users)


def test_scoped_census_clean_when_member_does_not_use_slot(
    tmp_path: Path,
) -> None:
    slot = tmp_path / "slot"
    slot.mkdir()
    _fake_cgroup(tmp_path, "team", [os.getpid()])
    record_owner = _identity(os.getpid(), cgroup_path="/team")
    record = object.__new__(cli.ActiveRecord)
    object.__setattr__(record, "owner", record_owner)
    census = cli._scoped_cgroup_slot_users(slot, record, cgroup_root=tmp_path)
    assert census is not None
    assert census.users == ()


def _scoped_record(cgroup_path: str = "/team") -> cli.ActiveRecord:
    record = object.__new__(cli.ActiveRecord)
    object.__setattr__(record, "owner", _identity(1, cgroup_path=cgroup_path))
    return record


def _fake_member(
    proc_root: Path,
    pid: int,
    *,
    cwd: Path | None = None,
    unreadable: bool = False,
    descriptors: int = 0,
    descriptor_target: Path | None = None,
) -> None:
    member = proc_root / str(pid)
    member.mkdir(parents=True)
    if cwd is not None:
        os.symlink(cwd, member / "cwd")
    if unreadable:
        # A regular file where procfs puts a link or a directory gives
        # the reader an OSError that isn't a vanished process, which
        # is the shape a root-owned neighbour's EACCES takes here.
        if cwd is None:
            (member / "cwd").write_text("unreadable", encoding="ascii")
        (member / "fd").write_text("unreadable", encoding="ascii")
        return
    fd_dir = member / "fd"
    fd_dir.mkdir()
    for index in range(descriptors):
        assert descriptor_target is not None
        os.symlink(descriptor_target, fd_dir / str(index))


@pytest.mark.parametrize("members", [(10, 11), (11, 10)])
def test_scoped_census_keeps_a_holder_beside_an_unreadable_member(
    tmp_path: Path, members: tuple[int, int]
) -> None:
    # Hosted 50850395178: the holder sat in a shared owner cgroup, and
    # one unreadable neighbour threw the whole scoped answer away, in
    # either order. Positive evidence stays positive; the neighbour
    # only makes the rest of the census indeterminate.
    slot = tmp_path / "slot"
    slot.mkdir()
    proc_root = tmp_path / "proc"
    _fake_cgroup(tmp_path, "team", list(members))
    _fake_member(proc_root, 10, cwd=slot)
    _fake_member(proc_root, 11, unreadable=True)
    census = cli._scoped_cgroup_slot_users(
        slot, _scoped_record(), proc_root=proc_root, cgroup_root=tmp_path
    )
    assert census == cli._ScopedCgroupCensus(
        users=((10, "cwd", str(slot)),), indeterminate=True
    )


def test_scoped_census_partial_or_bounded_read_is_never_clean(
    tmp_path: Path,
) -> None:
    slot = tmp_path / "slot"
    slot.mkdir()
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    proc_root = tmp_path / "proc"
    _fake_cgroup(tmp_path, "team", [12])
    # The visible cwd is clean, but the descriptors couldn't be read,
    # so the member hasn't been shown not to use the slot.
    _fake_member(proc_root, 12, cwd=elsewhere, unreadable=True)
    census = cli._scoped_cgroup_slot_users(
        slot, _scoped_record(), proc_root=proc_root, cgroup_root=tmp_path
    )
    assert census == cli._ScopedCgroupCensus(users=(), indeterminate=True)

    # The descriptor bound has the same answer past the bound, while a
    # member read whole at the bound still answers clean.
    for pid, count, indeterminate in (
        (13, cli._CGROUP_CENSUS_FD_LIMIT, False),
        (14, cli._CGROUP_CENSUS_FD_LIMIT + 1, True),
    ):
        root = tmp_path / f"case-{pid}"
        _fake_cgroup(root, "team", [pid])
        _fake_member(
            root / "proc",
            pid,
            cwd=elsewhere,
            descriptors=count,
            descriptor_target=elsewhere,
        )
        assert cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=root / "proc", cgroup_root=root
        ) == cli._ScopedCgroupCensus(users=(), indeterminate=indeterminate)


def _fail_scandir(
    monkeypatch: pytest.MonkeyPatch, blocked: Path, error_number: int
) -> None:
    real = os.scandir

    def failing(
        path: int | str | os.PathLike[str] = ".",
    ) -> Iterator[os.DirEntry[str]]:
        if not isinstance(path, int) and Path(path) == blocked:
            raise OSError(error_number, os.strerror(error_number), str(path))
        return real(path)

    monkeypatch.setattr(os, "scandir", failing)


def test_scoped_census_unlistable_cgroup_is_never_clean(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # os.walk without onerror skips a directory it can't list without
    # a word, so a holder in a masked or permission-changed child
    # answered clean and the slot-unused caller returned on it. The
    # failure is injected at scandir rather than spelled with mode
    # bits, which wouldn't deny a root runner anything.
    slot = tmp_path / "slot"
    slot.mkdir()

    # The holder sits only in the child the walk can't enter.
    only = tmp_path / "only"
    _fake_cgroup(only, "team", [])
    _fake_cgroup(only, "team/child", [10])
    _fake_member(only / "proc", 10, cwd=slot)
    with monkeypatch.context() as patch:
        _fail_scandir(patch, only / "team" / "child", errno.EACCES)
        census = cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=only / "proc", cgroup_root=only
        )
    assert census == cli._ScopedCgroupCensus(users=(), indeterminate=True)

    # A holder the walk did read stays seen beside that child, since
    # seal recovery refuses on the holder alone.
    beside = tmp_path / "beside"
    _fake_cgroup(beside, "team", [10])
    _fake_cgroup(beside, "team/child", [11])
    _fake_member(beside / "proc", 10, cwd=slot)
    with monkeypatch.context() as patch:
        _fail_scandir(patch, beside / "team" / "child", errno.EACCES)
        census = cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=beside / "proc", cgroup_root=beside
        )
    assert census == cli._ScopedCgroupCensus(
        users=((10, "cwd", str(slot)),), indeterminate=True
    )

    # The root is the same hole: is_dir() succeeds on it, and the
    # walk then yields nothing at all.
    with monkeypatch.context() as patch:
        _fail_scandir(patch, beside / "team", errno.EACCES)
        census = cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=beside / "proc", cgroup_root=beside
        )
    assert census == cli._ScopedCgroupCensus(users=(), indeterminate=True)

    # A child that genuinely vanished mid-walk still contributes
    # nothing, so the readable rest can answer whole.
    with monkeypatch.context() as patch:
        _fail_scandir(patch, beside / "team" / "child", errno.ENOENT)
        census = cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=beside / "proc", cgroup_root=beside
        )
    assert census == cli._ScopedCgroupCensus(
        users=((10, "cwd", str(slot)),), indeterminate=False
    )


@pytest.mark.parametrize(
    "damage", ["unreadable", "non-ascii", "malformed", "missing", "symlink"]
)
def test_scoped_census_keeps_a_holder_beside_a_broken_member_list(
    tmp_path: Path, damage: str
) -> None:
    # Enumeration used to throw away members it had already read
    # when a child's cgroup.procs couldn't be read, which is the
    # defect the census removes at the member level, one level up.
    # A list missing from a directory still present, and a child
    # the walk won't descend, were quieter still: both read clean.
    slot = tmp_path / "slot"
    slot.mkdir()
    _fake_cgroup(tmp_path, "team", [10])
    _fake_member(tmp_path / "proc", 10, cwd=slot)
    child = tmp_path / "team" / "child"
    if damage == "symlink":
        elsewhere = _fake_cgroup(tmp_path, "elsewhere", [11])
        os.symlink(elsewhere, child)
    else:
        child.mkdir()
        if damage == "unreadable":
            # A directory where the member list belongs gives the
            # reader an OSError on every runner, root included.
            (child / "cgroup.procs").mkdir()
        elif damage == "non-ascii":
            (child / "cgroup.procs").write_bytes(b"11\n\xff\n")
        elif damage == "malformed":
            (child / "cgroup.procs").write_text(
                "not-a-pid\n", encoding="ascii"
            )
        # "missing" leaves the present child with no member list.
    census = cli._scoped_cgroup_slot_users(
        slot, _scoped_record(), proc_root=tmp_path / "proc", cgroup_root=tmp_path
    )
    assert census == cli._ScopedCgroupCensus(
        users=((10, "cwd", str(slot)),), indeterminate=True
    )


def test_scoped_census_keeps_a_holder_at_the_directory_bound(
    tmp_path: Path,
) -> None:
    # Past the bound the walk stops rather than discarding the
    # members it read, so a holder in the root still refuses; a
    # hierarchy read whole at the bound still answers whole.
    slot = tmp_path / "slot"
    slot.mkdir()
    for children, indeterminate in (
        (cli._CGROUP_CENSUS_DIRECTORY_LIMIT - 1, False),
        (cli._CGROUP_CENSUS_DIRECTORY_LIMIT, True),
    ):
        root = tmp_path / f"case-{children}"
        _fake_cgroup(root, "team", [10])
        for index in range(children):
            _fake_cgroup(root, f"team/child-{index:04d}", [])
        _fake_member(root / "proc", 10, cwd=slot)
        assert cli._scoped_cgroup_slot_users(
            slot, _scoped_record(), proc_root=root / "proc", cgroup_root=root
        ) == cli._ScopedCgroupCensus(
            users=((10, "cwd", str(slot)),), indeterminate=indeterminate
        )


def test_scoped_exemption_does_not_spend_an_indeterminate_census(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The caller exempts its own process. If that was the only user
    # the scoped census could see and a neighbour was unreadable, the
    # exemption must not turn the answer clean: the legacy census
    # still decides.
    slot = tmp_path / "slot"
    slot.mkdir()
    monkeypatch.setattr(cli, "_assert_discarded_copies_unused", lambda: None)
    monkeypatch.setattr(
        cli,
        "_scoped_cgroup_slot_users",
        lambda *_args, **_kwargs: cli._ScopedCgroupCensus(
            users=((os.getpid(), "cwd", str(slot)),), indeterminate=True
        ),
    )
    observed: list[Path] = []

    def observe(path: Path, *_args: object, **_kwargs: object) -> None:
        observed.append(path)
        return None

    monkeypatch.setattr(cli, "_observe_slot_use_once", observe)
    cli._assert_slot_unused(slot, _scoped_record("/wrkslots-team"))
    assert observed == [slot]
