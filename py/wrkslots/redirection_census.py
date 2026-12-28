"""The redirection-output census audit reports (#3487 antlir-output-routing).

A slot's Eden redirections land build output in a target directory the
redirection record names, and a tool can add a redirection of its own
that no record names. This module prices what an audit can prove and
names the rest without touching it, in three classes that never mix:

* **Provable**: the slot's own ``wrkslots-redirections.json`` records
  the redirection and its target lies in storage the slot owns, by
  the roots removal itself proves. Only these rows carry bytes.
  Whether the derived link or bind is still live is a separate fact
  on the row, because a bind that's gone after a reboot doesn't
  erase bytes the record already proves. Nothing inside an Eden
  mount is ever walked or even stat'ed.
* **Inferred**: a live mount under a known Eden checkout that no record
  claims. The row names the likely slot and the pool, and the
  classification itself says why there are no bytes.
* **Unattributed**: what the census actually searches and no slot
  claims -- redirection mounts below a checkout place under the
  Eden mount root, and recorded or ``*-target`` directories inside
  unregistered slot directories. It isn't the whole residue picture,
  and the guide names what stays uninventoried.

Nothing in a row adds up to a chargeable total or to what deleting
the target returns. Leaf qgroup exclusive bytes miss extents shared
inside the target, ordinary allocated blocks count hardlinks per
name and ignore compression and reflinks, and a target that is
itself a subvolume overlaps its ordinary files. Per-subvolume
referenced and exclusive bytes therefore stand on their own, with
no summed total beside them, and a whole-target return belongs to
set-aware work. A gap nulls the numbers it touches, so a tree
nobody could read never reads as nothing to reclaim.

Mounts come from the host table and the core keeps only the ones
path lookup reaches, following each mount's parent, since a fresh
mount above an older one hides it. The walk still runs in this
process's namespace: host mount points inside a target stop it
claiming completeness, and a stale local view can still gap or age
ordinary files. A slot box censuses nothing at all, since its
mounts are private to it.

The census is report only. A gap here doesn't block a slot, a large
target doesn't make one actionable, and nothing in this module cleans,
unmounts, or writes anything. ``buck-out`` never produces a row, in
any class, because its own routing and cleaning already own it.

The core takes every input explicitly -- records, unregistered
directories, the mount root, a parsed mount table, a btrfs reader, a
subvolume test, limits, and a clock -- so the audit glue supplies the
production values and tests inject fixtures. There's no environment
seam. The other edition implements the same spec, so the wording of
every gap and human line here is exact rather than incidental.
"""

from __future__ import annotations

import datetime
import hashlib
import json
import math
import os
import re
import stat
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import NoReturn

from wrkslots import privexec, worktreesimage

#: Entries one census may list in all. Slots with a measurable
#: target share what's left equally as measurement reaches them,
#: so an expensive slot exhausts its own share and never a peer's.
WORK_LIMIT = 100_000
#: Wall seconds one census may spend in all, its host-table read and
#: btrfs commands included, shared between slots the same way.  The
#: wall governs scheduled work: a single in-process kernel call
#: that won't return can still hold the audit past it, which the
#: guide says plainly.
WALL_SECONDS = 30.0
#: Cleanup one census command may spend past its deadline, as the
#: SIGTERM grace and then the reap bound.  Census reads are
#: read-only, so they don't need the five seconds mount work gets,
#: and the whole cleanup is reserved inside the allowance that
#: granted the command.  At 51 slots a share starts under 0.6
#: seconds, so an unreserved five-second grace let six slots eat
#: the wall and left 45 peers exhausted without a command (#3487).
COMMAND_TERM_GRACE_SECONDS = 0.05
COMMAND_REAP_SECONDS = 0.05
COMMAND_CLEANUP_SECONDS = COMMAND_TERM_GRACE_SECONDS + COMMAND_REAP_SECONDS
#: Where pool filesystem UUIDs live, unless a caller names another place.
BY_UUID_DIRECTORY = Path("/dev/disk/by-uuid")
#: Where btrfs publishes each filesystem's quota flags.
SYSFS_BTRFS = Path("/sys/fs/btrfs")
#: The top-level gap a slot box publishes instead of any rows.
SLOT_BOX_GAP = (
    "redirection census is unavailable in a slot box: its mounts are "
    "private to it, so run audit outside the box or from a coordinator box"
)
#: The gap audit's stale-snapshot revalidation puts on a census row
#: whose registry identity moved while the census measured it.
STALE_GAP = (
    "registry changed during audit; this row was measured against a "
    "stale snapshot"
)

_RECORD_NAME = "wrkslots-redirections.json"
_BTRFS_COMMAND_SECONDS = 10.0
_GAP_LIMIT = 20
_RECORD_BYTES = 262_144
_RECORD_ENTRIES = 256
_TARGET_SCAN_NAMES = 1_024
_BY_UUID_SCAN_NAMES = 4_096
_SYSFS_SCAN_NAMES = 1_024
_COMMAND_LINES = 200_000
_LIST_BYTES = 4 * 1024 * 1024
_QGROUP_BYTES = 16 * 1024 * 1024
_ROOTID_BYTES = 4_096
_STDERR_BYTES = 64 * 1024
_SYSFS_BYTES = 128
_ASCII_WHITESPACE = " \t\n\r\v\f"
_DIRECTORY_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW
_SUBVOLUME_LINE = re.compile(r"^ID ([0-9]+) gen [0-9]+ top level [0-9]+ path (.+)$")
_RANK = {"provable": 0, "inferred": 1, "unattributed": 2}
#: Filesystems that aren't storage a redirection could price.
_PSEUDO_FILESYSTEMS = frozenset(
    {
        "tmpfs", "ramfs", "proc", "sysfs", "devtmpfs", "devpts", "cgroup",
        "cgroup2", "mqueue", "debugfs", "tracefs", "securityfs", "pstore",
        "bpf", "configfs", "fusectl", "hugetlbfs", "autofs", "binfmt_misc",
        "nsfs", "rpc_pipefs", "selinuxfs", "squashfs",
    }
)
#: Containers one record may nest. The Rust edition's parser refuses
#: a document nested deeper, so this one calls it malformed too.
_RECORD_DEPTH = 127


@dataclass(frozen=True)
class CensusRecord:
    """One local-shard slot record, as the audit glue hands it over.

    The slot and ``buck_out_root`` are the roots removal proves, and
    a record with no surviving Eden checkout still censuses its
    recorded targets, since the record plus those roots prove them.
    ``known_checkouts`` holds every checkout whatever its VCS, plus
    the older in-slot place, without inspecting any of them;
    ``eden_checkouts`` stays separate for inferred mounts.
    ``record_sha256`` is the ACTIVE-file snapshot's digest.
    """

    slot: str
    machine: str
    slot_type: str
    slot_path: Path
    buck_out_root: Path | None
    eden_checkouts: tuple[Path, ...]
    known_checkouts: tuple[Path, ...] = ()
    generation: int | None = None
    record_sha256: str | None = None


@dataclass(frozen=True)
class Mount:
    """One mount-table line, with the ids that say what it's mounted on."""

    point: Path
    root: str
    device: str | None
    fstype: str
    source: str | None
    mount_id: int = 0
    parent_id: int = 0


@dataclass(frozen=True)
class MountTable:
    """A parsed mount table, or None plus why it couldn't be read.

    An empty tuple is a different answer from None. The glue passes an
    empty table when nothing in the census could use mounts, while a
    needed table that couldn't be read or parsed publishes no rows
    and the gap, since partial rows from no table would imply
    searches that never ran. ``error`` is that whole gap.
    """

    mounts: tuple[Mount, ...] | None
    error: str | None = None


@dataclass(frozen=True)
class Pool:
    """The storage pool a row sits on; every field may be unknown."""

    device: str | None = None
    source: str | None = None
    filesystem: str | None = None
    uuid: str | None = None
    #: ``none``, ``simple``, or ``full`` on btrfs, read from sysfs;
    #: null when the flags don't say, and on every other filesystem.
    quota_mode: str | None = None
    quota_inconsistent: bool | None = None

    def to_obj(self) -> dict[str, object]:
        """The pool as audit publishes it, unknowns kept null."""

        return {
            "device": self.device,
            "source": self.source,
            "filesystem": self.filesystem,
            "uuid": self.uuid,
            "quota_mode": self.quota_mode,
            "quota_inconsistent": self.quota_inconsistent,
        }


@dataclass(frozen=True)
class Subvolume:
    """One subvolume inside a measured target, with its qgroup bytes."""

    path: str
    root_id: int | None = None
    referenced_bytes: int | None = None
    exclusive_bytes: int | None = None

    def to_obj(self) -> dict[str, object]:
        """The subvolume as audit publishes it, with no summed total."""

        return {
            "path": self.path,
            "root_id": self.root_id,
            "referenced_bytes": self.referenced_bytes,
            "exclusive_bytes": self.exclusive_bytes,
        }


@dataclass(frozen=True)
class RowProvenance:
    """What audit's stale revalidation needs, and never publishes.

    ``record_key`` is ``(machine, slot, generation)`` for a row a
    record owns, ``origin_directory`` the ``(slot_type, path)`` a
    directory row came from, and ``mount_identity`` the
    ``(mount_id, parent_id, point)`` of the mount a row names.
    """

    record_key: tuple[str, str, int] | None = None
    origin_directory: tuple[str, Path] | None = None
    redirection_record_path: Path | None = None
    mount_identity: tuple[int, int, str] | None = None


@dataclass(frozen=True)
class Row:
    """One census row, in exactly the shape audit publishes.

    Only provable rows carry bytes or subvolumes, and nothing here
    is addable into a chargeable or deletion-return total.
    ``measured_at`` is measurement start for a measured provable
    row and discovery time otherwise, which is the whole claim a
    mount that later moves on its own still has.
    """

    classification: str
    repo_path: str | None
    slot: str | None
    machine: str | None
    slot_type: str | None
    path: str
    derived_path: str | None = None
    form: str | None = None
    pool: Pool = Pool()
    ordinary_allocated_bytes: int | None = None
    subvolumes: tuple[Subvolume, ...] = ()
    gaps: tuple[str, ...] = ()
    generation: int | None = None
    record_sha256: str | None = None
    redirection_record_sha256: str | None = None
    measured_at: str = ""
    resolved_path: str | None = None
    derived_state: str | None = None
    target_is_subvolume: bool | None = None
    overlaps_other_provable_target: bool = False
    subvolume_list_complete: bool | None = None
    provenance: RowProvenance = field(
        default_factory=RowProvenance, compare=False, repr=False
    )

    def to_obj(self) -> dict[str, object]:
        """The row as audit publishes it; provenance stays unpublished."""

        return {
            "classification": self.classification,
            "repo_path": self.repo_path,
            "slot": self.slot,
            "machine": self.machine,
            "slot_type": self.slot_type,
            "path": self.path,
            "derived_path": self.derived_path,
            "form": self.form,
            "pool": self.pool.to_obj(),
            "ordinary_allocated_bytes": self.ordinary_allocated_bytes,
            "subvolumes": [item.to_obj() for item in self.subvolumes],
            "gaps": list(self.gaps),
            "generation": self.generation,
            "record_sha256": self.record_sha256,
            "redirection_record_sha256": self.redirection_record_sha256,
            "measured_at": self.measured_at,
            "resolved_path": self.resolved_path,
            "derived_state": self.derived_state,
            "target_is_subvolume": self.target_is_subvolume,
            "overlaps_other_provable_target": self.overlaps_other_provable_target,
            "subvolume_list_complete": self.subvolume_list_complete,
        }


@dataclass(frozen=True)
class CensusResult:
    """Rows, or the top-level gap that stands in place of them.

    ``work`` holds the integer counts audit's metrics publish.
    """

    rows: list[Row]
    gap: str | None = None
    work: Mapping[str, int] = field(default_factory=dict)


@dataclass(frozen=True)
class BtrfsRead:
    """What a btrfs reader learned about one target.

    ``complete`` says the subvolume list succeeded and was
    understood whole, which is the only evidence that covers a
    directory the walk couldn't read. It never covers a mount gap,
    since a same-filesystem list can't speak for a different
    filesystem planted inside the target.
    """

    subvolumes: tuple[Subvolume, ...]
    gaps: tuple[str, ...]
    complete: bool
    list_lines: int = 0
    qgroup_lines: int = 0


@dataclass(frozen=True)
class CommandAllowance:
    """The seconds one btrfs command may run, from a slot's share.

    ``wall_gap`` is set when the share, rather than the usual ten
    seconds, is what bounds the command: a command that times out
    on such an allowance spent the slot, so its row carries the
    wall-share gap instead of a command timeout nobody could word
    the same way twice.
    """

    seconds: float
    wall_gap: str | None = None


#: Hands the reader one command's allowance, or stops the slot when
#: nothing remains. The core owns the budget, so a reader can't run a
#: command the wall hasn't paid for.
CommandBudget = Callable[[], CommandAllowance]
#: Reads subvolumes for a target on a pool mount, given the roots the
#: walk itself discovered, the command budget, and whether the
#: pool's quota flags let it price qgroups at all.
BtrfsReader = Callable[[Path, Mount, tuple[Path, ...], CommandBudget, bool], BtrfsRead]
#: Whether a directory on a btrfs pool is a subvolume root.
SubvolumeTest = Callable[[Path, os.stat_result], bool]
#: Runs one btrfs command: argv, privileged or not, timeout seconds,
#: and the stdout and stderr caps, answering (return code, stdout,
#: stderr).
CommandRunner = Callable[[list[str], bool, float, int, int], tuple[int, str, str]]


def _is_subvolume_root(_path: Path, metadata: os.stat_result) -> bool:
    """The production subvolume test: inode 256, as btrfs roots carry."""

    return metadata.st_ino == 256


def needs_mount_table(
    records: Sequence[CensusRecord],
    unregistered: Sequence[tuple[str, Path]],
    eden_mount_root: Path,
) -> bool:
    """Whether this census could use the mount table at all.

    The glue reads the table only when some record has an Eden
    checkout or a redirection record -- a record whose checkout is
    gone still censuses its targets -- an unregistered directory
    carries ``.eden-state``, a ``*-target`` entry, or too many names
    to say, or the mount root is a directory. A Git-only audit
    therefore pays nothing for the census, and it doesn't touch the
    host's mount table on the way to an empty list.
    """

    for record in records:
        if record.eden_checkouts:
            return True
        try:
            os.lstat(record.slot_path / ".eden-state" / _RECORD_NAME)
        except FileNotFoundError:
            continue
        except OSError:
            return True
        return True
    try:
        if eden_mount_root.is_dir():
            return True
    except OSError:
        pass
    for _slot_type, path in unregistered:
        names, over = _scan_names(path, _TARGET_SCAN_NAMES)
        if over or any(
            name == ".eden-state" or name.endswith("-target") for name in names
        ):
            return True
    return False


def _scan_names(path: Path, limit: int) -> tuple[list[str], bool]:
    """One directory's names, capped, and whether the cap was passed.

    The scan reads one name past the limit to learn that much and
    stops there, so a directory nobody bounded can't make the
    census read it whole. An unreadable directory has no names.
    """

    names: list[str] = []
    try:
        with os.scandir(path) as entries:
            for entry in entries:
                names.append(entry.name)
                if len(names) > limit:
                    return names, True
    except OSError:
        return [], False
    return names, False


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def _work_counts(
    records: int,
    unregistered: int,
    **counts: int,
) -> dict[str, int]:
    work = {
        "records": records,
        "unregistered_directories": unregistered,
        "targets": 0,
        "rows": 0,
        "work_consumed": 0,
        "record_entries": 0,
        "exhausted_subjects": 0,
        "subvolume_list_lines": 0,
        "qgroup_lines": 0,
        "target_scan_names": 0,
        "by_uuid_scan_names": 0,
        "sysfs_scan_names": 0,
    }
    work.update(counts)
    return work


def unavailable_result(records: int, unregistered: int, gap: str) -> CensusResult:
    """The result a slot box publishes: no rows, and why."""

    return CensusResult([], gap, _work_counts(records, unregistered))


def human_lines(rows: Sequence[Row], gap: str | None = None) -> list[str]:
    """The census section of audit's human format, empty without rows.

    A top-level gap is one line of its own, since there are no rows
    for a heading to introduce.
    """

    if gap is not None:
        return [f"redirection output: {gap}"]
    if not rows:
        return []
    lines = ["redirection output (report only; audit cleans nothing here):"]
    for row in rows:
        line = (
            f"  {row.classification} {row.slot or '-'} "
            f"{row.repo_path or '-'}: {row.path}"
        )
        if row.classification == "provable":
            complete = (
                "unknown"
                if row.subvolume_list_complete is None
                else "yes"
                if row.subvolume_list_complete
                else "no"
            )
            line += (
                f" ordinary_allocated={_shown_bytes(row.ordinary_allocated_bytes)}"
                f" subvolumes={len(row.subvolumes)}"
                f" subvolume_list_complete={complete}"
                f" derived={row.derived_state or '-'}"
            )
        pool = row.pool
        line += (
            f" pool={pool.source or '-'} {pool.filesystem or '-'} "
            f"{pool.device or '-'} uuid={pool.uuid or '-'} "
            f"quota={pool.quota_mode or '-'}"
            + (" inconsistent" if pool.quota_inconsistent else "")
        )
        lines.append(line)
        lines.extend(f"    gap: {item}" for item in row.gaps)
    return lines


def mount_table_gap(cause: str) -> str:
    """The top-level gap for a host table that couldn't be used.

    The cause is one of a small shared set -- an errno, ``timed
    out``, ``exceeds 4194304 bytes``, ``malformed``, or ``command
    failed`` -- and never a language's own error text. The label
    stays ``/proc/1/mountinfo`` on both routes, since it's the host
    table either way.
    """

    return f"host mount table is unreadable: /proc/1/mountinfo ({cause})"


def mount_table_error(errno: int | None) -> str:
    """A host table read that failed, with its errno where there is one."""

    return mount_table_gap(f"errno {errno}" if errno else "errno unknown")


def _shown_bytes(value: int | None) -> str:
    """Measured bytes as they are, zero included; unknown stays worded."""

    return "unknown" if value is None else str(value)


def _lexical(candidate: Path | str) -> str:
    """An absolute path with repeated slashes and ``.`` components gone.

    This is the one lexical spelling every comparison here uses,
    because the languages' own path types don't agree about it:
    Python keeps a leading ``//`` where Rust's components don't, and
    a recorded target must not change its pool or its ownership for
    that. A ``..`` component stays, since only resolution can say
    where it lands, and a relative path keeps its spelling.
    """

    text = str(candidate)
    if not text.startswith("/"):
        return text
    parts = [part for part in text.split("/") if part not in ("", ".")]
    return "/" + "/".join(parts)


def _within(candidate: Path | str, parent: Path | str) -> bool:
    """Whether an absolute path is a parent or lies lexically below it.

    Component boundaries count, so ``/a/bc`` isn't within ``/a/b``. A
    relative path is within nothing here, since nothing in the census
    may be read against the caller's working directory.
    """

    child, base = _lexical(candidate), _lexical(parent)
    if not child.startswith("/") or not base.startswith("/"):
        return False
    return base == "/" or child == base or child.startswith(base + "/")


def _relative(candidate: Path | str, parent: Path | str) -> str | None:
    """The ``/``-joined path below a parent, empty at it, None outside."""

    child, base = _lexical(candidate), _lexical(parent)
    if not _within(child, base):
        return None
    if child == base:
        return ""
    return child[1:] if base == "/" else child[len(base) + 1 :]


def _sane_repo_path(value: object) -> bool:
    """A relative repo path with no empty, ``.``, or ``..`` component."""

    return (
        isinstance(value, str)
        and "\0" not in value
        and all(part not in ("", ".", "..") for part in value.split("/"))
    )


def _absolute_string(value: object) -> str | None:
    """An absolute path string as recorded, or None for anything else."""

    if isinstance(value, str) and value.startswith("/") and "\0" not in value:
        return value
    return None


def _sane_form(value: object) -> str | None:
    if isinstance(value, str) and value in ("bind", "symlink"):
        return value
    return None


def _is_buck_out(repo_path: str) -> bool:
    """Whether a repo path is ``buck-out`` or lies under it."""

    return repo_path == "buck-out" or repo_path.startswith("buck-out/")


def _at_or_under(repo_path: str, ancestor: str) -> bool:
    return repo_path == ancestor or repo_path.startswith(ancestor + "/")


def _capped_gaps(gaps: Sequence[str]) -> tuple[str, ...]:
    """Gaps deduped first-seen and capped, truncation named in the last."""

    unique = list(dict.fromkeys(gaps))
    if len(unique) <= _GAP_LIMIT:
        return tuple(unique)
    return (*unique[: _GAP_LIMIT - 1], "and more gaps were truncated")


def _real_directory_below(
    root: str, below: str
) -> tuple[os.stat_result | None, str | None]:
    """The directory below a root, with no symlink component on the way.

    Each component is stated as itself, so the walk never arrives
    somewhere a link chose. The problem is ``symlink``, ``absent``,
    or ``unreal`` for anything else at the end or on the way.
    """

    current = Path(root)
    metadata: os.stat_result | None = None
    for part in below.split("/"):
        current = current / part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            return None, "absent"
        except OSError:
            return None, "unreal"
        if stat.S_ISLNK(metadata.st_mode):
            return None, "symlink"
        if not stat.S_ISDIR(metadata.st_mode):
            return None, "unreal"
    return metadata, None


def _excluded_mount(mount: Mount) -> bool:
    return mount.fstype.startswith("fuse") or mount.fstype in _PSEUDO_FILESYSTEMS


def _sysfs_flag(path: Path) -> str | None:
    """One small sysfs flag, or None when it doesn't plainly read."""

    try:
        with open(path, "rb") as handle:
            data = handle.read(_SYSFS_BYTES + 1)
    except OSError:
        return None
    if len(data) > _SYSFS_BYTES:
        return None
    try:
        return data.decode("utf-8").strip(_ASCII_WHITESPACE)
    except UnicodeDecodeError:
        return None


def _line_count(text: str) -> int:
    """Lines in command output, a trailing newline ending the last one."""

    if not text:
        return 0
    return text.count("\n") + (0 if text.endswith("\n") else 1)


def _visible_mounts(mounts: Sequence[Mount]) -> tuple[Mount, ...] | None:
    """The mounts path lookup reaches, in table order, or None if malformed.

    This is cli's ``_MountLookup`` rule over this module's own
    lines: lookup starts above every mount whose parent the table
    doesn't list, and at each leading part of a path it moves to
    the last mount listed on the current one at that point, as many
    times as mounts are stacked there. Following mounts by parent,
    rather than taking the deepest point, sees that a mount made
    over a directory above an earlier mount hides that one. A
    duplicate mount id or a parent cycle makes the table malformed,
    which the caller publishes as the top-level gap.
    """

    entries = [replace(mount, point=Path(_lexical(mount.point))) for mount in mounts]
    by_id: dict[int, Mount] = {}
    for entry in entries:
        if entry.mount_id in by_id:
            return None
        by_id[entry.mount_id] = entry

    def parent_of(entry: Mount) -> int | None:
        if entry.parent_id not in by_id or entry.parent_id == entry.mount_id:
            return None
        return entry.parent_id

    sound: set[int] = set()
    for entry in entries:
        seen: set[int] = set()
        current: int | None = entry.mount_id
        while current is not None and current not in sound:
            if current in seen:
                return None
            seen.add(current)
            current = parent_of(by_id[current])
        sound.update(seen)
    nodes: dict[tuple[int, str], int] = {}
    on: dict[tuple[int | None, int], list[Mount]] = {}
    reached: dict[int, Mount | None] = {}

    def chain(path: Path) -> list[int]:
        answer = [0]
        for name in _lexical(path).split("/"):
            if name:
                answer.append(nodes.setdefault((answer[-1], name), len(nodes) + 1))
        return answer

    for entry in entries:
        on.setdefault((parent_of(entry), chain(entry.point)[-1]), []).append(entry)

    def stacked(current: Mount | None, node: int) -> Mount | None:
        while True:
            owner = None if current is None else current.mount_id
            above = [item for item in on.get((owner, node), ()) if item.mount_id != owner]
            if not above:
                return current
            current = above[-1]

    def reach(path: Path) -> Mount | None:
        parts = chain(path)
        start = len(parts)
        while start and parts[start - 1] not in reached:
            start -= 1
        current = reached[parts[start - 1]] if start else None
        for node in parts[start:]:
            current = stacked(current, node)
            reached[node] = current
        return current

    return tuple(entry for entry in entries if reach(entry.point) is entry)


@dataclass(frozen=True)
class _RecordFile:
    """One redirection record, with the digest of the bytes read.

    The digest is null when the file is absent, unreadable, or over
    a census cap, since in each case there are no bounded bytes the
    census actually read to stand behind.
    """

    state: str
    entries: Mapping[str, object] = field(default_factory=dict)
    error: int = 0
    digest: str | None = None
    entry_count: int = 0


def _reject_constant(_value: str) -> NoReturn:
    raise ValueError("not JSON")


def _finite_float(text: str) -> float:
    """One JSON float, refusing the infinities the other parser refuses."""

    value = float(text)
    if not math.isfinite(value):
        raise ValueError("not JSON")
    return value


def _bounded_int(text: str) -> int:
    """One JSON integer, refusing magnitudes the other parser refuses.

    A value past a 64-bit integer becomes a float over there, and a
    magnitude no float holds is out of range, so an integer here has
    to survive that conversion before the census trusts the record.
    """

    if not math.isfinite(float(text)):
        raise ValueError("not JSON")
    return int(text)


def _too_deep(value: object) -> bool:
    """Whether parsed JSON nests more containers than a record may.

    The walk is iterative, since a document deep enough to refuse is
    also deep enough to exhaust a recursive check.
    """

    pending: list[tuple[object, int]] = [(value, 0)]
    while pending:
        item, depth = pending.pop()
        if isinstance(item, Mapping):
            if depth >= _RECORD_DEPTH:
                return True
            pending.extend((child, depth + 1) for child in item.values())
        elif isinstance(item, list):
            if depth >= _RECORD_DEPTH:
                return True
            pending.extend((child, depth + 1) for child in item)
    return False


def _has_surrogate(value: object) -> bool:
    """Whether parsed JSON holds a lone surrogate anywhere.

    Python's parser accepts one where the Rust edition's refuses the
    document, so the census calls the record malformed in both.
    """

    if isinstance(value, str):
        return any(0xD800 <= ord(character) <= 0xDFFF for character in value)
    if isinstance(value, Mapping):
        return any(
            _has_surrogate(key) or _has_surrogate(item)
            for key, item in value.items()
        )
    if isinstance(value, list):
        return any(_has_surrogate(item) for item in value)
    return False


def _read_record(path: Path) -> _RecordFile:
    """Read one ``wrkslots-redirections.json`` without judging its entries.

    Malformed carries no parser detail anywhere, since the editions'
    parsers word the same broken document differently. That covers a
    document that isn't UTF-8 JSON, a lone surrogate, a ``NaN``, a
    number out of range, or nesting the other parser refuses,
    anything but an object whose ``redirections`` is an object, and a
    ``schema`` that's present and isn't the integer 1. A file over
    the byte cap, or a record over the entry cap, is over the census
    limits whole: five thousand malformed entries must not become
    five thousand rows under a work share of one.
    """

    try:
        with open(path, "rb") as handle:
            data = handle.read(_RECORD_BYTES + 1)
    except FileNotFoundError:
        return _RecordFile("absent")
    except OSError as exc:
        return _RecordFile("unreadable", error=exc.errno or 0)
    if len(data) > _RECORD_BYTES:
        return _RecordFile("over-cap")
    digest = hashlib.sha256(data).hexdigest()
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return _RecordFile("malformed", digest=digest)
    try:
        raw = json.loads(
            text,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
            parse_int=_bounded_int,
        )
        surrogate = _has_surrogate(raw)
    except (ValueError, RecursionError):
        return _RecordFile("malformed", digest=digest)
    if not isinstance(raw, dict) or surrogate or _too_deep(raw):
        return _RecordFile("malformed", digest=digest)
    schema = raw.get("schema", 1)
    if type(schema) is not int or schema != 1:
        return _RecordFile("malformed", digest=digest)
    entries = raw.get("redirections")
    if not isinstance(entries, dict):
        return _RecordFile("malformed", digest=digest)
    if len(entries) > _RECORD_ENTRIES:
        return _RecordFile("over-cap", entry_count=len(entries))
    return _RecordFile(
        "ok", entries=entries, digest=digest, entry_count=len(entries)
    )


def record_digest(path: Path) -> str | None:
    """The digest of a redirection record on a bounded reread.

    Audit's stale revalidation compares this against the digest a
    row carries, under the same caps the first read took.
    """

    return _read_record(path).digest


def _parse_subvolume_list(
    text: str, target: Path, mount: Mount
) -> tuple[dict[str, int], bool]:
    """Subvolumes by absolute path from ``btrfs subvolume list -o`` output.

    The list names paths relative to the filesystem, so the target's
    own prefix there is the pool mount's root plus the target's path
    below the mount point, where a root of ``/`` contributes nothing.
    Entries at or under that prefix map back to absolute paths, with
    the root id ``ID`` carries, and a leading ``<FS_TREE>/`` comes
    off once, the spelling the scratch helper already meets.

    Completeness means the list was understood whole. An entry
    outside the prefix in a ``-o`` list, a duplicate path, a line
    that doesn't parse, or too many lines all make it incomplete,
    because a list that matched nothing once dropped the nested
    subvolume worth most of the bytes and named no gap at all. What
    the list did name still stands beside the discovered roots.
    """

    below = _relative(target, mount.point) or ""
    prefix = "/".join(
        part
        for part in (*mount.root.split("/"), *below.split("/"))
        if part not in ("", ".")
    )
    records: dict[str, int] = {}
    if _line_count(text) > _COMMAND_LINES:
        # The line cap bounds the work, not just the verdict: an
        # overlong list names nothing, and discovered roots still
        # get their root ids, as in Rust.
        return records, False
    whole = True
    for line in text.split("\n"):
        if not line.strip(_ASCII_WHITESPACE):
            continue
        match = _SUBVOLUME_LINE.match(line)
        if match is None:
            whole = False
            continue
        shown = match.group(2).removeprefix("<FS_TREE>/")
        root_id = worktreesimage.btrfs_number(match.group(1))
        if root_id is None or shown.startswith("/") or not _sane_repo_path(shown):
            whole = False
            continue
        if prefix and shown == prefix:
            absolute = target
        elif prefix and shown.startswith(prefix + "/"):
            absolute = target / shown[len(prefix) + 1 :]
        elif prefix:
            whole = False
            continue
        else:
            absolute = target / shown
        if str(absolute) in records:
            whole = False
            continue
        records[str(absolute)] = root_id
    return records, whole


def _default_runner(
    argv: list[str], sudo: bool, timeout: float, stdout_limit: int, stderr_limit: int
) -> tuple[int, str, str]:
    result = worktreesimage.btrfs_read_command(
        argv,
        sudo=sudo,
        timeout=timeout,
        stdout_limit=stdout_limit,
        stderr_limit=stderr_limit,
        term_grace_seconds=COMMAND_TERM_GRACE_SECONDS,
        reap_seconds=COMMAND_REAP_SECONDS,
    )
    return result.returncode, result.stdout, result.stderr


def _default_probe(argv: list[str], site: str) -> str | None:
    # A probe, not an execution site: asking and backing off is the
    # behaviour the canary exists to force, so nothing is recorded.
    return privexec.refusal(argv, site, record=False)


@dataclass(frozen=True)
class ProductionBtrfsReader:
    """Subvolume and qgroup readings through the image module's routing.

    Every command goes through
    ``worktreesimage.btrfs_read_command``, so a privileged reading
    lands in the host mount namespace and the privileged-exec policy
    applies. The reader probes that policy first, without recording a
    canary, and a refusal prices nothing: the discovered roots stand
    with null numbers and the refusal as their gap.

    A failed list falls back to the roots the walk discovered, while
    a list that parsed only in part keeps what it named beside them.
    Root ids the list didn't name -- the target itself, which ``-o``
    never shows, or everything when the list failed -- come from the
    unprivileged ``inspect-internal rootid``. The qgroup table, and
    its failure, are cached once per pool, because three targets on
    one pool must not buy three whole-filesystem reads; lists and
    root ids stay per target. A pool whose quota flags won't let
    qgroups be priced still lists its subvolumes, and the command
    that would price them doesn't run at all.

    The slot's wall share bounds the reader as it bounds the walk.
    Each command asks the budget first and gets ten seconds or what
    remains of the share, whichever is less. Every command carries
    output caps, and every failure that reaches a row is worded
    from a small shared set rather than a language's error text.
    """

    runner: CommandRunner = _default_runner
    refusal_probe: Callable[[list[str], str], str | None] = _default_probe
    #: (numbers by qgroup id, failure) once per pool. Line counts
    #: belong only to the read that actually ran.
    _qgroups: dict[tuple[str, str], tuple[dict[str, tuple[int, int]] | None, str | None]] = field(
        default_factory=dict, compare=False, repr=False
    )

    def __call__(
        self,
        target: Path,
        mount: Mount,
        discovered: tuple[Path, ...],
        budget: CommandBudget,
        price_qgroups: bool = True,
    ) -> BtrfsRead:
        qgroup = ["btrfs", "qgroup", "show", "-re", "--raw", str(mount.point)]
        refusal = self.refusal_probe(
            ["sudo", "-n", *qgroup], "redirection census qgroup"
        )
        if refusal is not None:
            return BtrfsRead(
                tuple(
                    Subvolume(str(path))
                    for path in sorted(discovered, key=str)
                ),
                (f"qgroup read is unavailable: {refusal}",),
                False,
            )
        gaps: list[str] = []
        listed, list_error = self._command(
            ["btrfs", "subvolume", "list", "-o", str(target)],
            sudo=True,
            budget=budget,
            stdout_limit=_LIST_BYTES,
        )
        list_lines = 0 if listed is None else _line_count(listed)
        if list_error is not None:
            gaps.append(
                f"btrfs subvolume list for {target} failed: {list_error}"
            )
            root_ids: dict[str, int | None] = {}
            complete = False
        else:
            parsed, complete = _parse_subvolume_list(listed or "", target, mount)
            root_ids = dict(parsed)
            if not complete:
                gaps.append(f"btrfs subvolume list for {target} is unparsable")
        # Sorted, like every other order a shared budget can show:
        # which roots got a reading before the wall ran out must not
        # follow the walk's shape.
        for path in sorted(discovered, key=str):
            if str(path) not in root_ids:
                root_ids[str(path)] = self._root_id(path, budget)
        numbers: dict[str, tuple[int, int]] | None = None
        qgroup_lines = 0
        if price_qgroups and any(root_id is not None for root_id in root_ids.values()):
            numbers, qgroup_error, qgroup_lines = self._qgroup_table(
                qgroup, mount, budget
            )
            if qgroup_error is not None:
                gaps.append(
                    f"btrfs qgroup read for {mount.point} failed: {qgroup_error}"
                )
        subvolumes: list[Subvolume] = []
        for shown_path in sorted(root_ids):
            root_id = root_ids[shown_path]
            priced: tuple[int, int] | None = None
            if root_id is None:
                gaps.append(f"cannot read the root id of subvolume {shown_path}")
            elif numbers is not None:
                priced = numbers.get(f"0/{root_id}")
                if priced is None:
                    gaps.append(
                        f"no qgroup for subvolume {shown_path} (root id {root_id})"
                    )
            subvolumes.append(
                Subvolume(
                    shown_path,
                    root_id,
                    None if priced is None else priced[0],
                    None if priced is None else priced[1],
                )
            )
        return BtrfsRead(
            tuple(subvolumes), tuple(gaps), complete, list_lines, qgroup_lines
        )

    def _qgroup_table(
        self, argv: list[str], mount: Mount, budget: CommandBudget
    ) -> tuple[dict[str, tuple[int, int]] | None, str | None, int]:
        """One pool's qgroup table, read at most once for the census.

        The pool is its device where the table names one, else its
        source, else the mount point. A table over the line cap is
        a failure like any other, and it caches the same way, since
        reading it again for the next slot can't make it shorter.
        """

        if mount.device is not None:
            key = ("device", mount.device)
        elif mount.source is not None:
            key = ("source", mount.source)
        else:
            key = ("point", _lexical(mount.point))
        cached = self._qgroups.get(key)
        if cached is not None:
            return cached[0], cached[1], 0
        shown, error = self._command(
            argv, sudo=True, budget=budget, stdout_limit=_QGROUP_BYTES
        )
        lines = 0 if shown is None else _line_count(shown)
        if error is None and lines > _COMMAND_LINES:
            error = f"output exceeds {_COMMAND_LINES} lines"
            shown = None
        numbers = (
            None if shown is None else worktreesimage.parse_qgroup_show(shown)
        )
        self._qgroups[key] = (numbers, error)
        return numbers, error, lines

    def _command(
        self,
        argv: list[str],
        *,
        sudo: bool,
        budget: CommandBudget,
        stdout_limit: int,
    ) -> tuple[str | None, str | None]:
        """One bounded reading as (stdout, None) or (None, why not).

        The budget is asked before anything runs, and it stops the
        slot outright when nothing remains. A timeout on an
        allowance the share clipped is the share running out, not a
        command failure, so it stops the slot the same way.

        Every other failure is normalized here, because the editions'
        own error text names the same broken command differently: the
        runner already words a cap and non-UTF-8 output, a spawn
        failure keeps only its program and errno, and a nonzero exit
        keeps its first non-empty line, capped.
        """

        allowance = budget()
        try:
            code, stdout, stderr = self.runner(
                argv, sudo, allowance.seconds, stdout_limit, _STDERR_BYTES
            )
        except worktreesimage.WorktreesImageTimeout:
            if allowance.wall_gap is not None:
                raise _Exhausted(allowance.wall_gap) from None
            return None, f"timed out after {allowance.seconds:g} seconds"
        except worktreesimage.WorktreesImageError as exc:
            return None, str(exc)
        except UnicodeDecodeError:
            return None, "output is not UTF-8"
        except OSError as exc:
            errno = exc.errno if exc.errno else "unknown"
            # The routed program the spawn actually named -- sudo or
            # systemd-run for a privileged command -- not the bare
            # tool, so both editions say what couldn't run.
            program = exc.filename if isinstance(exc.filename, str) and exc.filename else argv[0]
            return None, f"cannot run {program} (errno {errno})"
        if code != 0:
            for text in (stderr, stdout):
                for line in text.split("\n"):
                    shown = line.strip(_ASCII_WHITESPACE)
                    if shown:
                        return None, shown[:512]
            return None, f"exited {code}"
        return stdout, None

    def _root_id(self, path: Path, budget: CommandBudget) -> int | None:
        shown, error = self._command(
            ["btrfs", "inspect-internal", "rootid", str(path)],
            sudo=False,
            budget=budget,
            stdout_limit=_ROOTID_BYTES,
        )
        if error is not None or shown is None:
            return None
        return worktreesimage.btrfs_number(shown.strip(_ASCII_WHITESPACE))


class _Exhausted(Exception):
    """One slot's work or wall share ran out, carrying its gap."""

    def __init__(self, gap: str) -> None:
        super().__init__(gap)
        self.gap = gap


@dataclass
class _Budget:
    """One slot's share of the census, debited where the work happens.

    The share is what's left of the census divided by the slots
    still to measure, so unused shares roll forward and an
    exhausted slot doesn't stop its peers -- sorted first-come
    spending would starve the same alphabetical slots every audit.
    Every entry a walk lists spends one unit, the target itself
    included.  The wall is checked on every debit and again before
    every entry is stat'ed, since listing a flat directory and
    then stat'ing its names are two costs and only the first one
    debits.
    """

    work_share: int
    deadline: float
    clock: Callable[[], float]
    consumed: int = 0
    stopped: str | None = None

    def _wall_gap(self) -> str:
        return "redirection census wall share for this slot is exhausted"

    def check_wall(self) -> None:
        """Stop the slot once its deadline is reached, not past it."""

        if self.clock() >= self.deadline:
            raise _Exhausted(self._wall_gap())

    def command_allowance(self) -> CommandAllowance:
        """One btrfs command's seconds, from what's left of the share.

        Nothing left stops the slot before the command runs, and so
        does a remainder the cleanup alone would spend.  The cleanup
        a timeout or an output cap needs is reserved here rather
        than spent from peers afterwards, so a clipped command's
        deadline plus its whole cleanup lands on the share's own
        deadline.  An allowance the share clipped carries the wall
        gap with it, so a command that spends it all reports the
        share rather than a timeout measured to the moment it started.
        """

        remaining = self.deadline - self.clock()
        if remaining <= COMMAND_CLEANUP_SECONDS:
            raise _Exhausted(self._wall_gap())
        if remaining <= _BTRFS_COMMAND_SECONDS + COMMAND_CLEANUP_SECONDS:
            return CommandAllowance(
                remaining - COMMAND_CLEANUP_SECONDS, self._wall_gap()
            )
        return CommandAllowance(_BTRFS_COMMAND_SECONDS)

    def debit(self) -> None:
        self.check_wall()
        if self.consumed >= self.work_share:
            raise _Exhausted(
                f"redirection census work share of {self.work_share} "
                "entries for this slot is exhausted"
            )
        self.consumed += 1


@dataclass
class _Walk:
    """One target's traversal, kept whole when a limit cuts it short."""

    device: int
    btrfs: bool
    ordinary: int = 0
    gaps: list[str] = field(default_factory=list)
    roots: list[Path] = field(default_factory=list)
    #: An unreadable directory or entry: a complete same-filesystem
    #: list can cover what subvolumes hide there.
    needs_list: bool = False
    #: A mount point or a device crossing. The list can't cover a
    #: different filesystem planted inside, so this forces list
    #: completeness false and ordinary bytes null whatever it says.
    mount_gap: bool = False
    target_is_subvolume: bool | None = None


@dataclass
class _Frame:
    """One open directory of a walk, with the names still to visit."""

    descriptor: int
    path: Path
    names: list[str]
    index: int = 0


@dataclass
class _Target:
    """One otherwise-provable target, before overlap or measurement."""

    row: Row
    resolved: str
    identity: tuple[int, int]
    owned_root: str
    overlaps: bool = False


@dataclass
class _RecordState:
    """One record plus what its redirection record claimed."""

    index: int
    record: CensusRecord
    recorded: tuple[str, ...] = ()
    digest: str | None = None
    rows: list[Row] = field(default_factory=list)
    targets: list[_Target] = field(default_factory=list)


class _Census:
    """The census itself: one mount table, one budget, every class."""

    def __init__(
        self,
        records: Sequence[CensusRecord],
        unregistered: Sequence[tuple[str, Path]],
        eden_mount_root: Path,
        table: MountTable,
        *,
        btrfs_reader: BtrfsReader,
        subvolume_test: SubvolumeTest,
        by_uuid_directory: Path,
        sysfs_btrfs: Path,
        work_limit: int,
        wall_seconds: float,
        clock: Callable[[], float],
        utc_clock: Callable[[], str],
        host_namespace: bool,
    ) -> None:
        # The wall starts with the census itself. The glue has
        # already clipped it by whatever the host-table read spent,
        # so the shares below divide what's honestly left.
        self.work_limit = work_limit
        self.wall_seconds = wall_seconds
        self.clock = clock
        self.utc_clock = utc_clock
        self.host_namespace = host_namespace
        self.started = clock()
        self.counts = _work_counts(len(records), len(unregistered))
        # Measuring order is sorted rather than registry order, since
        # shares make the order visible in which rows exhaust.
        usable = sorted(
            records,
            key=lambda record: (
                record.slot,
                record.slot_type,
                record.machine,
                _lexical(record.slot_path),
            ),
        )
        self.states = [
            _RecordState(index, record) for index, record in enumerate(usable)
        ]
        self.unregistered = sorted(
            unregistered, key=lambda item: (item[0], _lexical(item[1]))
        )
        self.eden_mount_root = eden_mount_root
        self.gap: str | None = None
        self.mounts: tuple[Mount, ...] = ()
        if table.mounts is None:
            self.gap = table.error or mount_table_error(None)
        else:
            visible = _visible_mounts(table.mounts)
            if visible is None:
                self.gap = mount_table_gap("malformed")
            else:
                self.mounts = visible
        self.mount_points = frozenset(_lexical(mount.point) for mount in self.mounts)
        self.reader = btrfs_reader
        self.subvolume_test = subvolume_test
        self.sysfs_btrfs = sysfs_btrfs
        self._quota: dict[tuple[str, str], tuple[str | None, bool | None]] = {}
        self._sysfs_listing: tuple[list[str], bool] | None = None
        if self.mounts:
            exact, by_name, names = _uuid_map(by_uuid_directory)
            self.uuids = (exact, by_name)
            self.counts["by_uuid_scan_names"] = names
        else:
            self.uuids = ({}, {})
        # A census with no table touches nothing, roots included.
        self.known_checkouts = () if self.gap is not None else self._known_checkout_points()
        self.budget = _Budget(0, self.started, clock)

    def run(self) -> CensusResult:
        if self.gap is not None:
            return CensusResult([], self.gap, self.counts)
        # Inventory finishes before measurement, so overlapping
        # targets are known before any of them is priced and the
        # shares divide between the slots that can actually be
        # measured.
        for state in self.states:
            self._inventory(state)
        self._mark_overlaps()
        self._measure_subjects()
        rows: list[Row] = []
        for state in self.states:
            rows.extend(state.rows)
        rows.extend(self._inferred())
        rows.extend(self._unattributed_mounts())
        rows.extend(self._unattributed_directories())
        rows = sorted(
            rows,
            key=lambda row: (
                _RANK[row.classification],
                row.slot or "",
                row.repo_path or "",
                row.path,
                row.slot_type or "",
            ),
        )
        self.counts["rows"] = len(rows)
        return CensusResult(rows, None, self.counts)

    def _measure_subjects(self) -> None:
        """Measure each slot with a measurable target on its share.

        A subject gets the remaining work divided by the remaining
        subjects, and a deadline the same way from what's left of
        the census wall. Targets within a slot go in repo-path order
        and share the slot's shares.
        """

        subjects = [
            state for state in self.states if any(not t.overlaps for t in state.targets)
        ]
        self.counts["targets"] = sum(
            sum(not t.overlaps for t in state.targets) for state in subjects
        )
        for position, state in enumerate(subjects):
            remaining_subjects = len(subjects) - position
            remaining_work = self.work_limit - self.counts["work_consumed"]
            now = self.clock()
            remaining_wall = self.wall_seconds - (now - self.started)
            self.budget = _Budget(
                max(0, remaining_work) // remaining_subjects,
                now + max(0.0, remaining_wall) / remaining_subjects,
                self.clock,
            )
            for target in state.targets:
                if target.overlaps:
                    continue
                state.rows.append(self._measure(target))
            self.counts["work_consumed"] += self.budget.consumed
            self.counts["exhausted_subjects"] += self.budget.stopped is not None

    # -- pools ------------------------------------------------------

    def _roots(self, record: CensusRecord) -> list[tuple[str, str]]:
        """The roots removal proves, as (spelling, resolved) pairs.

        Either spelling of the slot or the buck-out root may name a
        target. Cargo, the cache root, and the roots themselves are
        outside, since removal proves only what's strictly below.
        """

        roots = [record.slot_path]
        if record.buck_out_root is not None:
            roots.append(record.buck_out_root)
        pairs: list[tuple[str, str]] = []
        for root in roots:
            resolved = _lexical(os.path.realpath(root))
            for spelling in dict.fromkeys((_lexical(root), resolved)):
                pairs.append((spelling, resolved))
        return pairs

    def _known_checkout_points(self) -> tuple[str, ...]:
        """Every known checkout, under either spelling of a root.

        Nothing here inspects a checkout: a legacy in-slot checkout
        may be a fuse mount, and stating through it is exactly what
        the refusal exists to stop.
        """

        # Every checkout expands under every record's roots, to a
        # closure: another slot's checkout spelled through this
        # slot's link still claims its targets, and two roots that
        # resolve alike name it through either spelling. Rust's
        # `spellings` closes over the same set.
        roots = [pair for state in self.states for pair in self._roots(state.record)]
        mappings = [
            mapping
            for spelling, resolved in roots
            for mapping in ((spelling, resolved), (resolved, spelling))
            if mapping[0] != mapping[1]
        ]
        points: dict[str, None] = {}
        for state in self.states:
            record = state.record
            for checkout in record.known_checkouts or record.eden_checkouts:
                pending = [_lexical(checkout)]
                seen: set[str] = set()
                while pending:
                    shown = pending.pop()
                    if shown in seen:
                        continue
                    seen.add(shown)
                    points[shown] = None
                    for source, destination in mappings:
                        below = _relative(shown, source)
                        if below is not None:
                            pending.append(
                                _lexical(Path(destination) / below)
                                if below
                                else destination
                            )
        return tuple(points)

    def _pool_for_mount(self, mount: Mount) -> Pool:
        uuid = _uuid_for(self.uuids, mount.source) if mount.source else None
        mode, inconsistent = (
            self._quota_flags(mount, uuid)
            if mount.fstype == "btrfs"
            else (None, None)
        )
        return Pool(
            device=mount.device,
            source=mount.source,
            filesystem=mount.fstype,
            uuid=uuid,
            quota_mode=mode,
            quota_inconsistent=inconsistent,
        )

    def _quota_flags(
        self, mount: Mount, uuid: str | None
    ) -> tuple[str | None, bool | None]:
        """Quota mode and inconsistency from sysfs, once per pool.

        A command failure must never teach the census that quotas
        are off, so the flags come from sysfs alone. A known UUID
        names the directory; otherwise exactly one filesystem whose
        ``devices/`` names the source basename will do. Anything
        the flags don't plainly say is unknown, and an unknown mode
        prices no qgroups.
        """

        if mount.device is not None:
            key = ("device", mount.device)
        elif mount.source is not None:
            key = ("source", mount.source)
        else:
            key = ("point", _lexical(mount.point))
        if key in self._quota:
            return self._quota[key]
        directory: Path | None = None
        if uuid is not None and "/" not in uuid and uuid not in ("", ".", ".."):
            candidate = self.sysfs_btrfs / uuid
            if candidate.is_dir():
                directory = candidate
        if directory is None and mount.source:
            name = os.path.basename(mount.source.rstrip("/"))
            if self._sysfs_listing is None:
                names, over = _scan_names(self.sysfs_btrfs, _SYSFS_SCAN_NAMES)
                self._sysfs_listing = (names, over)
                self.counts["sysfs_scan_names"] = len(names)
            names, over = self._sysfs_listing
            matches = (
                []
                if over or name in ("", ".", "..")
                else [
                    item
                    for item in names
                    if item != "features"
                    and os.path.lexists(self.sysfs_btrfs / item / "devices" / name)
                ]
            )
            if len(matches) == 1:
                directory = self.sysfs_btrfs / matches[0]
        answer: tuple[str | None, bool | None] = (None, None)
        if directory is not None:
            qgroups = directory / "qgroups"
            enabled = _sysfs_flag(qgroups / "enabled")
            flag = _sysfs_flag(qgroups / "inconsistent")
            inconsistent = {"0": False, "1": True}.get(flag or "")
            mode: str | None = None
            if enabled == "0":
                mode = "none"
            elif enabled == "1":
                mode = {"squota": "simple", "qgroup": "full"}.get(
                    _sysfs_flag(qgroups / "mode") or ""
                )
            answer = (mode, inconsistent)
        self._quota[key] = answer
        return answer

    def _covering_mount(self, path: str) -> Mount | None:
        """The longest visible mount point at or above a path."""

        covering = [mount for mount in self.mounts if _within(path, mount.point)]
        if not covering:
            return None
        return max(covering, key=lambda mount: len(_lexical(mount.point)))

    def _pool_for_path(self, path: str) -> Pool:
        """The pool under a lexical path, unknown without a covering mount.

        Nothing resolves here, since a recorded path may name a
        checkout or a fuse mount and the census must not stat
        through either to learn a pool.
        """

        if not path.startswith("/") or "\0" in path:
            return Pool()
        mount = self._covering_mount(path)
        return Pool() if mount is None else self._pool_for_mount(mount)

    # -- provable ---------------------------------------------------

    def _record_provenance(self, record: CensusRecord) -> RowProvenance:
        return RowProvenance(
            record_key=(
                None
                if record.generation is None
                else (record.machine, record.slot, record.generation)
            ),
            origin_directory=(record.slot_type, record.slot_path),
            redirection_record_path=(
                record.slot_path / ".eden-state" / _RECORD_NAME
            ),
        )

    def _inventory(self, state: _RecordState) -> None:
        """One slot's recorded rows and targets, before any measurement.

        A record nobody can read is still a row for the slot, because
        hiding it would read as a slot with no redirection output,
        and a record over either cap is one row rather than thousands.
        An entry the census can't prove keeps its identity and a
        named gap. Liveness is judged here and never gates bytes.
        """

        record = state.record
        path = record.slot_path / ".eden-state" / _RECORD_NAME
        parsed = _read_record(path)
        state.digest = parsed.digest
        self.counts["record_entries"] += parsed.entry_count

        def base(repo_path: str | None, shown: str) -> Row:
            return Row(
                "provable",
                repo_path,
                record.slot,
                record.machine,
                record.slot_type,
                shown,
                pool=self._pool_for_path(shown),
                generation=record.generation,
                record_sha256=record.record_sha256,
                redirection_record_sha256=parsed.digest,
                measured_at=self.utc_clock(),
                provenance=self._record_provenance(record),
            )

        if parsed.state == "absent":
            return
        if parsed.state != "ok":
            if parsed.state == "over-cap":
                gap = f"redirection record exceeds the census limits: {path}"
            elif parsed.state == "unreadable":
                gap = (
                    f"redirection record is unreadable: {path} "
                    f"(errno {parsed.error})"
                )
            else:
                gap = f"redirection record is malformed: {path}"
            state.rows.append(replace(base(None, str(path)), gaps=(gap,)))
            return
        # A mount at a recorded place is that redirection, however
        # broken its entry, so sane repo paths claim their place here
        # before any entry is judged.
        state.recorded = tuple(
            repo for repo in parsed.entries if _sane_repo_path(repo)
        )
        for repo in sorted(parsed.entries):
            if _is_buck_out(repo):
                continue
            entry = parsed.entries[repo]
            fields = entry if isinstance(entry, dict) else {}
            form = _sane_form(fields.get("form"))
            derived = _absolute_string(fields.get("derived"))
            target = _absolute_string(fields.get("target"))
            if (
                not isinstance(entry, dict)
                or not _sane_repo_path(repo)
                or form is None
                or target is None
                or derived is None
            ):
                shown = fields.get("target")
                state.rows.append(
                    replace(
                        base(repo, shown if isinstance(shown, str) else str(path)),
                        derived_path=derived,
                        form=form,
                        gaps=(
                            f"recorded redirection {repo} is malformed in {path}",
                        ),
                    )
                )
                continue
            row = replace(base(repo, target), derived_path=derived, form=form)
            proven, problem = self._prove_target(record, repo, target)
            if proven is None:
                state.rows.append(replace(row, gaps=(problem or "",)))
                continue
            resolved, identity, owned_root = proven
            covering = self._covering_mount(resolved)
            row = replace(
                row,
                pool=Pool() if covering is None else self._pool_for_mount(covering),
                resolved_path=resolved,
                derived_state=self._derived_state(
                    form, target, derived, resolved, covering
                ),
                provenance=replace(
                    row.provenance,
                    mount_identity=(
                        None
                        if covering is None
                        else (
                            covering.mount_id,
                            covering.parent_id,
                            _lexical(covering.point),
                        )
                    ),
                ),
            )
            state.targets.append(_Target(row, resolved, identity, owned_root))

    def _prove_target(
        self, record: CensusRecord, repo: str, target: str
    ) -> tuple[tuple[str, tuple[int, int], str] | None, str | None]:
        """A target's resolved path, identity, and owned root, or its gap.

        Ownership is removal's, and then one step further because a
        walk follows where a record points. A ``..`` component, a
        known checkout, and the slot's Eden state all refuse before
        anything resolves or stats through the target, so a fuse
        checkout can't be walked by naming it. What remains must lie
        strictly below the slot or the buck-out root under either
        spelling, with no symlink component below that root and a
        real directory at the end. The resolved path is the resolved
        root plus the part below it, so resolution never walks
        through a link into somewhere else.
        """

        shown = _lexical(target)
        outside = (
            f"recorded redirection {repo} target {target} is outside "
            "the storage this slot owns"
        )
        if ".." in shown.split("/"):
            return None, outside
        if any(_within(shown, checkout) for checkout in self.known_checkouts):
            return None, (
                f"recorded redirection {repo} target {target} is at or under "
                "a known checkout, so it is not walked"
            )
        roots = self._roots(record)
        # The slot's spellings come first in _roots; its state
        # directory isn't output under either of them.
        slot_resolved = roots[0][1]
        if any(
            _within(shown, _lexical(Path(spelling) / ".eden-state"))
            for spelling, resolved in roots
            if resolved == slot_resolved
        ):
            return None, (
                f"recorded redirection {repo} target {target} is at or under "
                "the slot's Eden state, so it is not walked"
            )
        candidates = [
            (spelling, resolved, below)
            for spelling, resolved in roots
            if (below := _relative(shown, spelling))
        ]
        if not candidates:
            return None, outside
        spelling, resolved_root, below = max(
            candidates, key=lambda item: len(item[0])
        )
        metadata, problem = _real_directory_below(spelling, below)
        if metadata is None:
            if problem == "symlink":
                return None, (
                    f"recorded redirection {repo} target {target} crosses a "
                    "symlink below the storage this slot owns"
                )
            if problem == "absent":
                return None, f"recorded redirection {repo} target {target} is absent"
            return None, (
                f"recorded redirection {repo} target {target} is not a "
                "real directory"
            )
        resolved = _lexical(Path(resolved_root) / below)
        return (resolved, (metadata.st_dev, metadata.st_ino), resolved_root), None

    def _derived_state(
        self,
        form: str,
        target: str,
        derived: str,
        resolved: str,
        covering: Mount | None,
    ) -> str:
        """Whether the derived link or bind is still live, never a gate.

        A bind is judged from the host table alone and its path is
        never stated, since this namespace needn't hold the mount
        point at all. A symlink is judged locally only in the proven
        host namespace, and never through a checkout or a fuse mount.
        """

        shown = _lexical(derived)
        if form == "bind":
            if shown in (_lexical(target), resolved):
                return "mismatch"
            mount = next(
                (item for item in self.mounts if _lexical(item.point) == shown),
                None,
            )
            if mount is None:
                return "absent"
            # A device neither mount names proves nothing: two
            # absent devices aren't one filesystem, whatever the
            # roots say.
            if (
                covering is None
                or mount.device is None
                or covering.device is None
                or mount.device != covering.device
            ):
                return "mismatch"
            below = _relative(resolved, covering.point) or ""
            implied = _lexical(
                Path(covering.root) / below if below else Path(covering.root)
            )
            return "live" if _lexical(mount.root) == implied else "mismatch"
        if (
            not self.host_namespace
            or ".." in shown.split("/")
            or any(_within(shown, checkout) for checkout in self.known_checkouts)
            or any(
                mount.fstype.startswith("fuse") and _within(shown, mount.point)
                for mount in self.mounts
            )
        ):
            return "unchecked"
        try:
            metadata = os.lstat(derived)
        except FileNotFoundError:
            return "absent"
        except OSError:
            return "mismatch"
        if stat.S_ISLNK(metadata.st_mode) and os.path.realpath(derived) == resolved:
            return "live"
        return "mismatch"

    def _mark_overlaps(self) -> None:
        """Refuse identical or nested targets, across every record.

        Two repo paths naming one target, a nested target, and the
        same directory under different resolved paths -- which a
        bind can do, however much the mount refusal already catches
        -- would all price the same bytes twice. Every target in an
        overlap loses its bytes, since neither is the honest one.
        """

        targets = [target for state in self.states for target in state.targets]
        by_identity: dict[tuple[int, int], list[_Target]] = {}
        for target in targets:
            by_identity.setdefault(target.identity, []).append(target)
        for group in by_identity.values():
            if len(group) > 1:
                for target in group:
                    target.overlaps = True
        # Ancestor lookup, not a string-sorted stack: `/a-b` sorts
        # between `/a` and `/a/b` and would pop the ancestor away.
        by_resolved: dict[str, list[_Target]] = {}
        for target in targets:
            by_resolved.setdefault(target.resolved, []).append(target)
        for target in targets:
            ancestor: str | None = target.resolved
            while ancestor is not None:
                for other in by_resolved.get(ancestor, ()):
                    if other is not target:
                        target.overlaps = True
                        other.overlaps = True
                parent = ancestor.rsplit("/", 1)[0]
                ancestor = parent or ("/" if ancestor != "/" else None)
        for state in self.states:
            for target in state.targets:
                if target.overlaps:
                    state.rows.append(
                        replace(
                            target.row,
                            overlaps_other_provable_target=True,
                            gaps=(
                                "target overlaps another recorded redirection "
                                "target, so neither is priced",
                            ),
                        )
                    )

    # -- measuring --------------------------------------------------

    def _measure(self, subject: _Target) -> Row:
        """Price one proven target, or say exactly why a number is null.

        The walk starts from the resolved target, because the mount
        table, the subvolume list, and the pool all name resolved
        paths; the row itself keeps the recorded path beside it. No
        covering mount, a fuse covering mount, and a mount point
        strictly below the owned root all refuse before any walk,
        since the root didn't imply storage somebody planted there.
        A reader is asked only when the walk found a subvolume root
        or met evidence it couldn't complete on a btrfs pool.
        """

        if self.budget.stopped is not None:
            return replace(subject.row, gaps=(self.budget.stopped,))
        row = replace(subject.row, measured_at=self.utc_clock())
        target = Path(subject.resolved)
        mount = self._covering_mount(subject.resolved)
        if mount is None:
            return replace(
                row,
                gaps=(
                    f"no mount in the host table covers {subject.resolved}, "
                    "so the pool is unknown",
                ),
            )
        if mount.fstype.startswith("fuse") or _relative(
            mount.point, subject.owned_root
        ):
            return replace(
                row,
                gaps=(
                    f"mount point {mount.point} covers the target, "
                    "so it is not walked",
                ),
            )
        walk = _Walk(device=0, btrfs=mount.fstype == "btrfs")
        try:
            self._walk_target(walk, target)
            # After the walk, before anything publishes: a walk that
            # spent the share on its last entry hasn't earned bytes.
            self.budget.check_wall()
        except _Exhausted as exc:
            self.budget.stopped = exc.gap
            return replace(
                row,
                gaps=_capped_gaps([*walk.gaps, exc.gap]),
                target_is_subvolume=walk.target_is_subvolume,
                subvolume_list_complete=False,
            )
        ordinary = None if walk.gaps else walk.ordinary
        if walk.btrfs and (walk.roots or walk.needs_list or walk.mount_gap):
            if row.pool.quota_inconsistent:
                quota_gap: str | None = (
                    f"quota accounting for {mount.point} is inconsistent, "
                    "so qgroup bytes are not reported"
                )
            elif row.pool.quota_mode == "none":
                quota_gap = (
                    f"quotas are off for {mount.point}, "
                    "so qgroup bytes are not reported"
                )
            elif row.pool.quota_mode is None:
                quota_gap = (
                    f"quota mode for {mount.point} is unknown, "
                    "so qgroup bytes are not reported"
                )
            elif row.pool.quota_inconsistent is None:
                # Sysfs named a mode but not whether the accounting
                # holds together, which prices no better than an
                # unknown mode.
                quota_gap = (
                    f"quota inconsistency for {mount.point} is unknown, "
                    "so qgroup bytes are not reported"
                )
            else:
                quota_gap = None
            try:
                # The wall bounds the reader too, judged before its
                # probe: a walk that spent it earns the wall gap, not
                # a privileged-exec refusal.
                self.budget.check_wall()
                read = self.reader(
                    target,
                    mount,
                    tuple(walk.roots),
                    self.budget.command_allowance,
                    quota_gap is None,
                )
            except _Exhausted as exc:
                # Exhaustion in the reader spends the slot: no partial
                # numbers stand, and its later targets carry the gap.
                self.budget.stopped = exc.gap
                return replace(
                    row,
                    gaps=_capped_gaps([*walk.gaps, exc.gap]),
                    target_is_subvolume=walk.target_is_subvolume,
                    subvolume_list_complete=False,
                )
            self.counts["subvolume_list_lines"] += read.list_lines
            self.counts["qgroup_lines"] += read.qgroup_lines
            gaps = [*walk.gaps, *read.gaps]
            if quota_gap is not None and read.subvolumes:
                gaps.append(quota_gap)
            return replace(
                row,
                ordinary_allocated_bytes=ordinary,
                subvolumes=tuple(sorted(read.subvolumes, key=lambda item: item.path)),
                gaps=_capped_gaps(gaps),
                target_is_subvolume=walk.target_is_subvolume,
                subvolume_list_complete=read.complete and not walk.mount_gap,
            )
        return replace(
            row,
            ordinary_allocated_bytes=ordinary,
            gaps=_capped_gaps(walk.gaps),
            target_is_subvolume=walk.target_is_subvolume,
            subvolume_list_complete=not walk.gaps,
        )

    def _walk_target(self, walk: _Walk, target: Path) -> None:
        # The target spends its entry first, and the debit checks
        # the wall: a slot with nothing left doesn't even stat it.
        self.budget.debit()
        try:
            metadata = os.lstat(target)
        except OSError as exc:
            walk.gaps.append(
                f"cannot read directory {target} (errno {exc.errno or 0})"
            )
            walk.needs_list = True
            return
        walk.device = metadata.st_dev
        walk.target_is_subvolume = walk.btrfs and self.subvolume_test(
            target, metadata
        )
        if walk.target_is_subvolume:
            # The target itself may be a root. Its own blocks aren't
            # ordinary, and the walk continues inside it, where its
            # qgroup covers the files it finds.
            walk.roots.append(target)
        else:
            walk.ordinary += metadata.st_blocks * 512
        try:
            descriptor = os.open(target, _DIRECTORY_FLAGS)
        except OSError as exc:
            walk.gaps.append(
                f"cannot read directory {target} (errno {exc.errno or 0})"
            )
            walk.needs_list = True
            return
        # The walk owns the descriptor from here, on every path out.
        self._walk_directory(walk, descriptor, target)

    def _walk_directory(self, walk: _Walk, descriptor: int, path: Path) -> None:
        """Walk one open directory by descriptor, never following a link.

        Names are listed under the slot's share and then sorted by
        their bytes, so gaps arrive in walk order and the editions
        agree about that order whatever a name holds. A visible mount
        point is checked before the subvolume test, so a bound
        subvolume is a mount gap rather than a root; the device
        crossing stays after it, since a genuine root carries an
        anonymous device of its own. The stack is explicit, since a
        report-only census must not let a deep tree crash the audit
        that carries it.
        """

        frames: list[_Frame] = []
        pending: int | None = descriptor
        try:
            names = self._list_directory(walk, descriptor, path)
            if names is None:
                return
            frames.append(_Frame(descriptor, path, names))
            pending = None
            while frames:
                frame = frames[-1]
                if frame.index >= len(frame.names):
                    os.close(frame.descriptor)
                    frames.pop()
                    continue
                name = frame.names[frame.index]
                frame.index += 1
                # Before every entry, not only at a directory: the
                # names were debited as they were listed, and the
                # stats of a flat directory are the wall's other
                # half.  One stat can still overrun the share, since
                # it runs in this process; the check after the walk
                # keeps its bytes from publishing.
                self.budget.check_wall()
                child = frame.path / name
                # A visible mount point isn't even stat'ed: the host
                # table already says another filesystem stands there.
                if _lexical(child) in self.mount_points:
                    walk.gaps.append(f"mount point inside the target: {child}")
                    walk.mount_gap = True
                    continue
                try:
                    metadata = os.stat(
                        name, dir_fd=frame.descriptor, follow_symlinks=False
                    )
                except FileNotFoundError:
                    continue
                except OSError as exc:
                    walk.gaps.append(
                        f"cannot inspect entry {child} (errno {exc.errno or 0})"
                    )
                    walk.needs_list = True
                    continue
                if not stat.S_ISDIR(metadata.st_mode):
                    walk.ordinary += metadata.st_blocks * 512
                    continue
                if walk.btrfs and self.subvolume_test(child, metadata):
                    walk.roots.append(child)
                    continue
                if metadata.st_dev != walk.device:
                    walk.gaps.append(f"mount point inside the target: {child}")
                    walk.mount_gap = True
                    continue
                walk.ordinary += metadata.st_blocks * 512
                # Per directory, before it's opened: a tree of
                # unreadable directories still meets the wall.
                self.budget.check_wall()
                try:
                    pending = os.open(
                        name, _DIRECTORY_FLAGS, dir_fd=frame.descriptor
                    )
                except OSError as exc:
                    walk.gaps.append(
                        f"cannot read directory {child} (errno {exc.errno or 0})"
                    )
                    walk.needs_list = True
                    continue
                names = self._list_directory(walk, pending, child)
                if names is None:
                    os.close(pending)
                    pending = None
                    continue
                frames.append(_Frame(pending, child, names))
                pending = None
        finally:
            if pending is not None:
                os.close(pending)
            for frame in frames:
                os.close(frame.descriptor)

    def _list_directory(
        self, walk: _Walk, descriptor: int, path: Path
    ) -> list[str] | None:
        """One directory's names, sorted, or None with the gap named."""

        names: list[str] = []
        try:
            with os.scandir(descriptor) as entries:
                for entry in entries:
                    self.budget.debit()
                    names.append(entry.name)
        except OSError as exc:
            walk.gaps.append(
                f"cannot read directory {path} (errno {exc.errno or 0})"
            )
            walk.needs_list = True
            return None
        return sorted(names, key=os.fsencode)


    # -- inferred and unattributed ----------------------------------

    def _checkouts(self) -> list[tuple[Path, _RecordState]]:
        # A checkout with a ``..`` component claims no mounts: the
        # editions' lexical rules don't agree about where it lands,
        # and neither may resolve it to find out.
        return [
            (Path(checkout), state)
            for state in self.states
            for checkout in state.record.eden_checkouts
            if ".." not in _lexical(checkout).split("/")
        ]

    def _mount_identity(self, mount: Mount) -> tuple[int, int, str]:
        return mount.mount_id, mount.parent_id, _lexical(mount.point)

    def _inferred(self) -> list[Row]:
        """Mounts a tool added under a known checkout, claimed by no record.

        Only the topmost candidates count, since a mount inside a
        redirection is residue in that redirection rather than a
        second one. Nothing under a mount point is read here, not even
        a stat: the mount table is the whole evidence, which is also
        why these rows carry no bytes.
        """

        checkouts = self._checkouts()
        candidates: list[tuple[Mount, Row]] = []
        for mount in self.mounts:
            if _excluded_mount(mount):
                continue
            matches = [
                (checkout, state)
                for checkout, state in checkouts
                if _within(mount.point, checkout)
                and _lexical(mount.point) != _lexical(checkout)
            ]
            if not matches:
                continue
            # The deepest checkout holding the mount owns it, and the
            # sorted record order settles a checkout two records name.
            checkout, state = min(
                matches, key=lambda item: (-len(_lexical(item[0])), item[1].index)
            )
            repo = _relative(mount.point, checkout) or ""
            # A point whose path below the checkout isn't plain names
            # no repo path the census can trust, so it produces nothing.
            if not _sane_repo_path(repo) or _is_buck_out(repo) or any(
                _at_or_under(repo, recorded) for recorded in state.recorded
            ):
                continue
            record = state.record
            candidates.append(
                (
                    mount,
                    Row(
                        "inferred",
                        repo,
                        record.slot,
                        record.machine,
                        record.slot_type,
                        _lexical(mount.point),
                        pool=self._pool_for_mount(mount),
                        generation=record.generation,
                        record_sha256=record.record_sha256,
                        redirection_record_sha256=state.digest,
                        measured_at=self.utc_clock(),
                        provenance=replace(
                            self._record_provenance(record),
                            mount_identity=self._mount_identity(mount),
                        ),
                    ),
                )
            )
        return _topmost(candidates)

    def _unattributed_mounts(self) -> list[Row]:
        """Redirection mounts under the mount root that no slot claims.

        A mount exactly at ``<root>/<type>/<name>`` is a checkout
        mount, whatever its filesystem, so only what's below one can
        be a redirection. A point at or under a known checkout belongs
        to that slot's side of the census and doesn't appear here.
        """

        checkouts = [checkout for checkout, _state in self._checkouts()]
        candidates: list[tuple[Mount, Row]] = []
        for mount in self.mounts:
            if _excluded_mount(mount) or any(
                _within(mount.point, checkout) for checkout in checkouts
            ):
                continue
            below = _relative(mount.point, self.eden_mount_root)
            parts = below.split("/") if below else []
            if (
                len(parts) < 3
                or parts[0] not in ("agent", "validate")
                or any(part in ("", ".", "..") for part in parts)
            ):
                continue
            repo = "/".join(parts[2:])
            if _is_buck_out(repo):
                continue
            candidates.append(
                (
                    mount,
                    Row(
                        "unattributed",
                        repo,
                        None,
                        None,
                        parts[0],
                        _lexical(mount.point),
                        pool=self._pool_for_mount(mount),
                        measured_at=self.utc_clock(),
                        provenance=RowProvenance(
                            mount_identity=self._mount_identity(mount)
                        ),
                    ),
                )
            )
        return _topmost(candidates)

    def _unattributed_directories(self) -> list[Row]:
        """Targets in slot directories no record claims, and only those.

        A recorded target must have a sane repo path and exist as a
        real directory strictly below its own unregistered directory,
        with no symlink component below it and outside ``checkout``
        and ``.eden-state``. An unregistered record may not name any
        absolute path at all: ``/etc``, a missing path, and a
        ``../evil`` key produce no row. A malformed, unreadable, or
        over-cap record produces no record rows either, and the
        bounded directory scan still runs beside it.
        """

        directories = []
        for slot_type, path in self.unregistered:
            parsed = _read_record(path / ".eden-state" / _RECORD_NAME)
            self.counts["record_entries"] += parsed.entry_count
            directories.append((slot_type, path, parsed))
        rows: dict[str, Row] = {}
        extra: list[Row] = []

        def provenance(slot_type: str, path: Path) -> RowProvenance:
            return RowProvenance(
                origin_directory=(slot_type, path),
                redirection_record_path=path / ".eden-state" / _RECORD_NAME,
            )

        # Recorded targets first, across every directory, so a recorded
        # form wins over a scan that finds the same directory.
        for slot_type, path, parsed in directories:
            if parsed.state != "ok":
                continue
            for repo in sorted(parsed.entries):
                if _is_buck_out(repo) or not _sane_repo_path(repo):
                    continue
                entry = parsed.entries[repo]
                fields = entry if isinstance(entry, dict) else {}
                target = _absolute_string(fields.get("target"))
                if target is None:
                    continue
                resolved = self._unregistered_target(path, target)
                if resolved is None or resolved in rows:
                    continue
                rows[resolved] = Row(
                    "unattributed",
                    repo,
                    None,
                    None,
                    slot_type,
                    target,
                    derived_path=_absolute_string(fields.get("derived")),
                    form=_sane_form(fields.get("form")),
                    pool=self._pool_for_path(target),
                    redirection_record_sha256=parsed.digest,
                    measured_at=self.utc_clock(),
                    provenance=provenance(slot_type, path),
                )
        for slot_type, path, parsed in directories:
            names, over = _scan_names(path, _TARGET_SCAN_NAMES)
            self.counts["target_scan_names"] += len(names)
            if over:
                extra.append(
                    Row(
                        "unattributed",
                        None,
                        None,
                        None,
                        slot_type,
                        str(path),
                        pool=self._pool_for_path(str(path)),
                        gaps=(
                            f"directory scan exceeds the census limits: {path}",
                        ),
                        redirection_record_sha256=parsed.digest,
                        measured_at=self.utc_clock(),
                        provenance=provenance(slot_type, path),
                    )
                )
                continue
            resolved_root = _lexical(os.path.realpath(path))
            for name in sorted(names, key=os.fsencode):
                if not name.endswith("-target"):
                    continue
                repo = name[: -len("-target")]
                if _is_buck_out(repo):
                    continue
                entry = path / name
                try:
                    metadata = os.lstat(entry)
                except OSError:
                    continue
                resolved = _lexical(Path(resolved_root) / name)
                if not stat.S_ISDIR(metadata.st_mode) or resolved in rows:
                    continue
                # The directory is there whatever its name says, so a
                # bare ``-target`` keeps its row with a null repo path.
                rows[resolved] = Row(
                    "unattributed",
                    repo if _sane_repo_path(repo) else None,
                    None,
                    None,
                    slot_type,
                    str(entry),
                    pool=self._pool_for_path(str(entry)),
                    redirection_record_sha256=parsed.digest,
                    measured_at=self.utc_clock(),
                    provenance=provenance(slot_type, path),
                )
        return [*rows.values(), *extra]

    def _unregistered_target(self, directory: Path, target: str) -> str | None:
        """A recorded target's resolved path, when it's really in there."""

        shown = _lexical(target)
        if ".." in shown.split("/"):
            return None
        resolved_root = _lexical(os.path.realpath(directory))
        for spelling in dict.fromkeys((_lexical(directory), resolved_root)):
            if any(
                _within(shown, _lexical(Path(spelling) / name))
                for name in ("checkout", ".eden-state")
            ):
                return None
            below = _relative(shown, spelling)
            if not below:
                continue
            metadata, _problem = _real_directory_below(spelling, below)
            if metadata is None:
                return None
            return _lexical(Path(resolved_root) / below)
        return None


def _topmost(candidates: Sequence[tuple[Mount, Row]]) -> list[Row]:
    """Candidate rows whose mount point lies under no other candidate's."""

    points = [_lexical(mount.point) for mount, _row in candidates]
    return [
        row
        for mount, row in candidates
        if not any(
            point != _lexical(mount.point) and _within(mount.point, point)
            for point in points
        )
    ]


def _uuid_map(directory: Path) -> tuple[dict[str, str], dict[str, str], int]:
    """Filesystem UUIDs by device path, scanned once per census.

    The first map keys a link by where it resolves and the second by
    the ``/dev/`` form of its target's basename, since a mount source
    names the device the second way even when the link resolves
    somewhere else. They stay apart so an exact resolution always
    wins over a basename another link happened to carry first. The
    first link in sorted order wins a collision either way, and an
    unreadable or over-cap directory leaves UUIDs unknown without a
    gap, because the device still names the pool.
    """

    scanned, over = _scan_names(directory, _BY_UUID_SCAN_NAMES)
    if over:
        return {}, {}, len(scanned)
    names = sorted(scanned, key=os.fsencode)
    exact: dict[str, str] = {}
    by_name: dict[str, str] = {}
    for name in names:
        link = directory / name
        try:
            target = os.readlink(link)
            resolved = os.path.realpath(link)
        except OSError:
            continue
        exact.setdefault(resolved, name)
        basename = os.path.basename(target.rstrip("/"))
        if basename not in ("", ".", ".."):
            by_name.setdefault(f"/dev/{basename}", name)
    return exact, by_name, len(names)


def _uuid_for(uuids: tuple[dict[str, str], dict[str, str]], source: str) -> str | None:
    exact, by_name = uuids
    return exact.get(source) or by_name.get(source)


def census(
    records: Sequence[CensusRecord],
    unregistered: Sequence[tuple[str, Path]],
    eden_mount_root: Path,
    table: MountTable,
    *,
    btrfs_reader: BtrfsReader | None = None,
    subvolume_test: SubvolumeTest = _is_subvolume_root,
    by_uuid_directory: Path = BY_UUID_DIRECTORY,
    sysfs_btrfs: Path = SYSFS_BTRFS,
    work_limit: int = WORK_LIMIT,
    wall_seconds: float = WALL_SECONDS,
    clock: Callable[[], float] = time.monotonic,
    utc_clock: Callable[[], str] = _utc_now,
    host_namespace: bool = True,
) -> CensusResult:
    """Every redirection-output row, sorted, or the top-level gap.

    Records are the local shard's only, and unregistered directories
    are the on-disk slot directories no local record claims. The
    defaults are production's: the btrfs reader that probes the
    privileged-exec policy, inode 256 for a subvolume root,
    ``/dev/disk/by-uuid``, sysfs, and the census work and wall the
    slots share. The glue says whether this process is provably in
    the host namespace, since only there may a symlink be judged.
    """

    return _Census(
        records,
        unregistered,
        eden_mount_root,
        table,
        btrfs_reader=ProductionBtrfsReader() if btrfs_reader is None else btrfs_reader,
        subvolume_test=subvolume_test,
        by_uuid_directory=by_uuid_directory,
        sysfs_btrfs=sysfs_btrfs,
        work_limit=work_limit,
        wall_seconds=wall_seconds,
        clock=clock,
        utc_clock=utc_clock,
        host_namespace=host_namespace,
    ).run()
