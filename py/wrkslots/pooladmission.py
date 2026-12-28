"""Production disk-pool admission over the reservation substrate (#3485).

A pool is one budget with one ledger, and the ledger lives with the
pool rather than with whichever registry asked first. That sentence
carries most of the design: two registries sharing a cache can't
each sell the same unspent bytes, because both of them reserve
against the same sidecars under the same flock, and the refusal
names whoever holds the bytes.

The classes never blur. A backed pool's bytes already exist in a
filesystem whose total size is the budget, which this module
requires the caller to prove at admission time with qgroup evidence
and an allocated byte count that still covers the budget; without
that evidence admission pauses by name, since doubt never reads as
zero. A ledger-only pool caps its summed ledger against an owner
budget and still checks the live free-space floor, because a ledger
can't see writers outside it. That floor subtracts every byte that
isn't on disk yet as well as the request, since a reserved row that
materialises tomorrow spends free space just as surely; ``decide``
documents the exact debt. Ledger-only pools say so in the first
line of every refusal and carry a drain date, and an expired date
is a named gap in status rather than a date nobody reads.

Numbers belong to the owner, so required pool numbers have no code
defaults. An absent pool file means admission isn't enabled and
costs one stat; a present but malformed file refuses by name. Every
refusal reports the pool file path and digest it priced the request
from, so a number's provenance isn't a coordinator's memory.

Holder-clean build output is always reclaimable, so it gets no
protection here: such a row shows in status as reclaimable bytes,
it doesn't count as committed, reconcile frees it at any time
without an ask, and the live floor still catches the physical bytes
until a cleaner actually reclaims them. Cleanup and recovery admit
nothing and stay ungated at zero free, always, since a tool that
can't clean below its own floor has made the floor permanent.

Clocks are injected as ``now`` epoch seconds throughout, and free
space and btrfs evidence arrive as arguments wherever a caller has
them, which keeps the arithmetic testable on a hot machine without
a mount, a sleep or a live filesystem.
"""

from __future__ import annotations

import contextlib
import dataclasses
import datetime
import errno
import hashlib
import math
import os
import re
import stat
import sys
import time
import uuid
from collections.abc import Iterator, Sequence
from pathlib import Path

from wrkslots import reservations, worktreesimage
from wrkslots.reservations import Qgroup, Sidecar, Subvolume

POOL_FILE_ENV = "DISK_POOLS_CONFIG"
POOL_KINDS = reservations.BACKING_CLASSES
#: Evidence that can renew a lease. A heartbeat nobody sends isn't
#: on the list, and neither is can't-tell, which renews nothing.
LEASE_EVIDENCE = ("transcript-progress", "gate-ticket", "cpu-movement")
RELEASE_PROOFS = ("allocation-gone", "run-finished", "qgroup-returned")
#: What can move a ledger-only row live. A backed row takes neither:
#: its subvolume and qgroup are the only proof there.
COMMIT_PROOFS = ("allocation-stands", "gate-run")
_ID_RE = re.compile(r"[0-9a-f]{32}")
_NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
_ENCUMBRANCES = (
    "metadata_reserve", "unallocated_floor", "contingency", "live",
    "reserved", "pending_delete", "grandfathered", "top_level", "unnamed",
    "protected", "reclaimable_build_output",
)


class PoolError(reservations.ReservationError):
    """A disk pool, its file or an admission couldn't be proven safe."""


@dataclasses.dataclass(frozen=True)
class Pool:
    """One pool from the pool file, with the file that priced it.

    Field names follow the file exactly. ``drain_date``,
    ``free_path`` and ``free_floor_bytes`` stand only on ledger-only
    pools, since a backed pool's backing is the proof they'd
    otherwise approximate.
    """

    id: str
    kind: str
    control_dir: Path
    budget_bytes: int
    metadata_reserve_bytes: int
    unallocated_floor_bytes: int
    contingency_bytes: int
    default_lane_bytes: int
    default_validate_bytes: int
    ceiling_bytes: int
    lease_seconds: int
    source_path: Path
    source_sha256: str
    drain_date: str | None = None
    free_path: Path | None = None
    free_floor_bytes: int | None = None
    project_roots: tuple[Path, ...] = ()
    gate_roots: tuple[Path, ...] = ()
    gate_classes: dict[str, int] = dataclasses.field(default_factory=dict)

    @property
    def backed(self) -> bool:
        """Whether proven allocated bytes stand behind this pool."""

        return self.kind == "backed"

    @property
    def fixed_bytes(self) -> int:
        """The encumbrances that count before anyone gets a byte."""

        return (
            self.metadata_reserve_bytes
            + self.unallocated_floor_bytes
            + self.contingency_bytes
        )


@dataclasses.dataclass(frozen=True)
class PoolFile:
    """The owner's pool file as read, with its digest."""

    path: Path
    sha256: str
    pools: tuple[Pool, ...]

    def pool(self, pool_id: str) -> Pool | None:
        """The pool named ``pool_id``, where the file carries one."""

        return next((item for item in self.pools if item.id == pool_id), None)


@dataclasses.dataclass(frozen=True)
class BackedEvidence:
    """What a caller proved about a backed image before asking.

    The qgroups, top-level subvolumes and inventory problems are the
    substrate's own readings, ``allocated_bytes`` is the extents
    attestation's allocated count, and ``image_identity`` names the
    image those readings came from. This module never mounts or
    probes anything itself, so a pool nobody can gather evidence for
    refuses by name rather than pretending.
    """

    qgroups: Sequence[Qgroup]
    subvolumes: Sequence[Subvolume]
    problems: Sequence[str] = ()
    allocated_bytes: int = 0
    image_identity: str | None = None


@dataclasses.dataclass(frozen=True)
class Decision:
    """One admission judgment: the arithmetic and who holds what.

    ``encumbrances`` includes ``reclaimable_build_output`` for
    status, but ``committed_bytes`` deliberately doesn't: holder-
    clean build output is always reclaimable and reserves no
    protection. ``protected`` does count, since that's the bytes a
    queue is holding for tickets ahead of this one.
    """

    refusals: tuple[str, ...]
    encumbrances: dict[str, int]
    committed_bytes: int
    largest_admissible_bytes: int
    holders: tuple[str, ...]
    requested_bytes: int
    notes: tuple[str, ...] = ()
    #: Existing rows' bytes the live free floor still owes the
    #: filesystem, before protected queue bytes and the request.
    unmaterialised_bytes: int = 0

    @property
    def ok(self) -> bool:
        """Whether the request is admissible, with no refusal."""

        return not self.refusals


@dataclasses.dataclass(frozen=True)
class PoolRequest:
    """One pool's share of a bundle, such as a lane and its cache."""

    pool: Pool
    name: str
    nbytes: int
    kind: str
    owner: dict[str, object]
    purpose: str
    allocation_path: Path | str | None = None
    ceiling_bytes: int | None = None
    lease_seconds: int | None = None
    incarnation_id: str | None = None
    backed_evidence: BackedEvidence | None = None
    free_bytes: int | None = None
    override_disk_floor: bool = False
    protected_bytes: int = 0
    reclaimable_build_output: bool = False


def _epoch(now: float | None) -> float:
    return time.time() if now is None else float(now)


def _iso(epoch: float) -> str:
    return datetime.datetime.fromtimestamp(
        epoch, datetime.timezone.utc
    ).isoformat()


def _from_iso(value: object) -> float | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.datetime.fromisoformat(value)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return None
    return parsed.timestamp()


def _lease_expiry(sidecar: Sidecar) -> float | None:
    return _from_iso(sidecar.lease.get("expires_at")) if sidecar.lease else None


def _drain_expired(pool: Pool, epoch: float) -> bool:
    """Whether a ledger-only pool has outlived its drain date."""

    if pool.drain_date is None:
        return False
    today = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc).date()
    return today > datetime.date.fromisoformat(pool.drain_date)


# --- the owner's pool file -------------------------------------------------


def pool_file_path(explicit: Path | str | None = None) -> Path:
    """Where the pool file lives: explicit, the environment, or home.

    Always absolute. A relative ``$DISK_POOLS_CONFIG`` would name a
    different file in every working directory, and the digest in a
    refusal has to point at the file that was actually read, so the
    path is anchored to this process's directory once, here.
    """

    if explicit is not None:
        candidate = Path(explicit).expanduser()
    elif os.environ.get(POOL_FILE_ENV):
        candidate = Path(os.environ[POOL_FILE_ENV]).expanduser()
    else:
        return (
            Path.home() / ".local" / "etc" / "host-limits" / "disk-pools.toml"
        )
    return Path(os.path.normpath(candidate.absolute()))


_COMMON_KEYS = {
    "id", "kind", "control_dir", "budget_bytes", "metadata_reserve_bytes",
    "unallocated_floor_bytes", "contingency_bytes", "default_lane_bytes",
    "default_validate_bytes", "ceiling_bytes", "lease_seconds",
    "project_roots", "gate_roots", "gate_classes",
}
_LEDGER_KEYS = {"drain_date", "free_path", "free_floor_bytes"}
_POSITIVE_KEYS = (
    "budget_bytes", "default_lane_bytes", "default_validate_bytes",
    "ceiling_bytes", "lease_seconds",
)
_NONNEGATIVE_KEYS = (
    "metadata_reserve_bytes", "unallocated_floor_bytes", "contingency_bytes",
)


def _pool_from_table(
    table: object, source: Path, digest: str, index: int
) -> Pool:
    def refuse(why: str, name: str = f"pools[{index}]") -> PoolError:
        return PoolError(f"disk-pool-file-malformed: {source}: {name}: {why}")

    if not isinstance(table, dict):
        raise refuse("not a table")
    raw_id = table.get("id")
    name = f"pool {raw_id!r}" if isinstance(raw_id, str) else f"pools[{index}]"
    unknown = sorted(set(table) - _COMMON_KEYS - _LEDGER_KEYS)
    if unknown:
        raise refuse(
            f"unknown key(s) {', '.join(unknown)}; a key this reader "
            "doesn't know may be a number the owner meant to set",
            name,
        )
    kind = table.get("kind")
    if kind not in POOL_KINDS:
        raise refuse(f"kind is {kind!r}, not one of {', '.join(POOL_KINDS)}", name)
    required = _COMMON_KEYS | (_LEDGER_KEYS if kind == "ledger-only" else set())
    missing = sorted(required - set(table))
    if missing:
        raise refuse(
            f"missing required {', '.join(missing)}; required numbers "
            "have no code defaults, so the owner sets them in the file",
            name,
        )
    if kind == "backed" and _LEDGER_KEYS & set(table):
        raise refuse(
            "a backed pool may not carry "
            + ", ".join(sorted(_LEDGER_KEYS & set(table)))
            + "; its backing is the proof, and a drain date or free-space "
            "floor would blur the classes",
            name,
        )
    if not isinstance(raw_id, str) or _NAME_RE.fullmatch(raw_id) is None:
        raise refuse(f"id {raw_id!r} is not a plain pool name", name)
    for key in _POSITIVE_KEYS + _NONNEGATIVE_KEYS:
        value = table[key]
        floor = 1 if key in _POSITIVE_KEYS else 0
        if (
            not isinstance(value, int)
            or isinstance(value, bool)
            or not floor <= value <= 2**63 - 1
        ):
            raise refuse(
                f"{key} is {value!r}, not an integer of at least {floor}", name
            )
    if table["budget_bytes"] <= sum(table[key] for key in _NONNEGATIVE_KEYS):
        raise refuse(
            f"budget_bytes {table['budget_bytes']} doesn't exceed the "
            "metadata reserve, unallocated floor and contingency "
            f"({sum(table[key] for key in _NONNEGATIVE_KEYS)}), so the pool "
            "could never sell a byte",
            name,
        )

    def absolute(key: str, value: object) -> Path:
        if not isinstance(value, str) or not value.startswith("/"):
            raise refuse(f"{key} {value!r} is not an absolute path", name)
        return Path(os.path.normpath(value))

    def roots(key: str) -> tuple[Path, ...]:
        value = table[key]
        if not isinstance(value, list):
            raise refuse(f"{key} is not a list of absolute paths", name)
        return tuple(absolute(key, item) for item in value)

    classes = table["gate_classes"]
    if not isinstance(classes, dict) or any(
        not isinstance(key, str)
        or not key
        or not isinstance(value, int)
        or isinstance(value, bool)
        or value < 1
        for key, value in classes.items()
    ):
        raise refuse("gate_classes is not a table of class names to byte counts", name)
    drain: str | None = None
    free_floor: int | None = None
    if kind == "ledger-only":
        raw_drain = table["drain_date"]
        if isinstance(raw_drain, datetime.date) and not isinstance(
            raw_drain, datetime.datetime
        ):
            drain = raw_drain.isoformat()
        elif isinstance(raw_drain, str):
            try:
                drain = datetime.date.fromisoformat(raw_drain).isoformat()
            except ValueError:
                raise refuse(f"drain_date {raw_drain!r} is not a date", name) from None
            if drain != raw_drain:
                raise refuse(f"drain_date {raw_drain!r} is not a YYYY-MM-DD date", name)
        else:
            raise refuse(f"drain_date {raw_drain!r} is not a date", name)
        free_floor = table["free_floor_bytes"]
        if (
            not isinstance(free_floor, int)
            or isinstance(free_floor, bool)
            or free_floor < 0
        ):
            raise refuse(f"free_floor_bytes is {free_floor!r}", name)
    return Pool(
        id=raw_id,
        kind=str(kind),
        control_dir=absolute("control_dir", table["control_dir"]),
        budget_bytes=int(table["budget_bytes"]),
        metadata_reserve_bytes=int(table["metadata_reserve_bytes"]),
        unallocated_floor_bytes=int(table["unallocated_floor_bytes"]),
        contingency_bytes=int(table["contingency_bytes"]),
        default_lane_bytes=int(table["default_lane_bytes"]),
        default_validate_bytes=int(table["default_validate_bytes"]),
        ceiling_bytes=int(table["ceiling_bytes"]),
        lease_seconds=int(table["lease_seconds"]),
        source_path=source,
        source_sha256=digest,
        drain_date=drain,
        free_path=(
            absolute("free_path", table["free_path"])
            if kind == "ledger-only"
            else None
        ),
        free_floor_bytes=free_floor,
        project_roots=roots("project_roots"),
        gate_roots=roots("gate_roots"),
        gate_classes={str(key): int(value) for key, value in classes.items()},
    )


def load_pool_file(explicit: Path | str | None = None) -> PoolFile | None:
    """The pool file, or None where admission simply isn't enabled.

    Absence costs one stat and means today's behaviour exactly. A
    file that's present but malformed refuses by name instead,
    because falling back to invented numbers is how a budget the
    owner set quietly stops applying.

    Only ``ENOENT`` and ``ENOTDIR`` count as absence, since both
    prove no regular file can stand at the path — nobody enabled
    admission there. ``EACCES`` and its kin prove no such thing: a
    file may well stand there unreadable, and running inert over it
    would quietly drop the owner's budget, so those refuse.
    """

    source = pool_file_path(explicit)
    try:
        info = source.stat()
    except OSError as exc:
        if exc.errno in (errno.ENOENT, errno.ENOTDIR):
            return None
        raise PoolError(
            f"disk-pool-file-malformed: {source} cannot be read: {exc}"
        ) from exc
    if not stat.S_ISREG(info.st_mode):
        raise PoolError(f"disk-pool-file-malformed: {source} is not a regular file")
    # The TOML reader loads here, not at module scope, so importing
    # this module still works on Python 3.10 without tomli.
    if sys.version_info >= (3, 11):
        import tomllib
    else:  # Python 3.10: the tomli package provides the same API
        try:
            import tomli as tomllib
        except ModuleNotFoundError as exc:
            raise PoolError(
                "reading the disk pool file on Python 3.10 requires tomli, "
                "but that package is not installed; repair this installation "
                "with: python3 -m pip install 'tomli>=2'"
            ) from exc
    try:
        data = source.read_bytes()
    except OSError as exc:
        raise PoolError(
            f"disk-pool-file-malformed: {source} cannot be read: {exc}"
        ) from exc
    digest = hashlib.sha256(data).hexdigest()
    try:
        parsed: object = tomllib.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise PoolError(
            f"disk-pool-file-malformed: {source} is not valid TOML ({exc}); "
            "fix the file, then retry"
        ) from exc
    if not isinstance(parsed, dict) or set(parsed) != {"version", "pools"}:
        raise PoolError(
            f"disk-pool-file-malformed: {source}: the file carries exactly "
            "version and pools"
        )
    if parsed["version"] != 1 or isinstance(parsed["version"], bool):
        raise PoolError(
            f"disk-pool-file-malformed: {source}: version is "
            f"{parsed['version']!r}, not 1"
        )
    tables = parsed["pools"]
    if not isinstance(tables, list):
        raise PoolError(f"disk-pool-file-malformed: {source}: pools is not a list")
    pools = tuple(
        _pool_from_table(table, source, digest, index)
        for index, table in enumerate(tables)
    )
    for label, values in (
        ("pool id", [pool.id for pool in pools]),
        ("control_dir", [str(pool.control_dir) for pool in pools]),
    ):
        repeated = sorted({value for value in values if values.count(value) > 1})
        if repeated:
            raise PoolError(
                f"disk-pool-file-malformed: {source}: {label} "
                f"{', '.join(repeated)} appears more than once; one pool has "
                "exactly one control directory and one ledger"
            )
    return PoolFile(source, digest, pools)


def _resolved(path: Path | str) -> Path:
    candidate = Path(path).expanduser()
    try:
        return candidate.resolve(strict=False)
    except (OSError, RuntimeError):
        return Path(os.path.abspath(candidate))


def _one_pool(
    pool_file: PoolFile, matches: list[Pool], what: str, target: Path
) -> Pool | None:
    if len(matches) > 1:
        raise PoolError(
            f"disk-pool-ambiguous: {what} {target} matches pools "
            f"{', '.join(sorted(pool.id for pool in matches))} in "
            f"{pool_file.path} (sha256={pool_file.sha256}); one ledger must "
            "own the bytes, so narrow the roots in the pool file"
        )
    return matches[0] if matches else None


def find_slot_pool(pool_file: PoolFile, project_root: Path | str) -> Pool | None:
    """The pool whose project roots name this project exactly."""

    target = _resolved(project_root)
    return _one_pool(
        pool_file,
        [
            pool
            for pool in pool_file.pools
            if any(_resolved(root) == target for root in pool.project_roots)
        ],
        "project root",
        target,
    )


def find_gate_pool(pool_file: PoolFile, cwd: Path | str) -> Pool | None:
    """The pool whose gate roots cover this working directory."""

    target = _resolved(cwd)
    return _one_pool(
        pool_file,
        [
            pool
            for pool in pool_file.pools
            if any(
                target == _resolved(root) or _resolved(root) in target.parents
                for root in pool.gate_roots
            )
        ],
        "gate directory",
        target,
    )


def owner_record(
    kind: str,
    identity: str,
    registry: str,
    agent: str | None = None,
    slot: str | None = None,
    run_id: str | None = None,
) -> dict[str, object]:
    """Who holds the bytes, in the record every door shares.

    ``identity`` is the holder as a coordinator would name it and
    ``registry`` says which registry asked, which is what lets a
    second registry's refusal name the first one plainly.
    """

    record: dict[str, object] = {
        "kind": kind, "identity": identity, "registry": registry,
        "agent": agent, "slot": slot, "run_id": run_id,
    }
    if kind not in reservations.OWNER_KINDS:
        raise PoolError(
            f"reservation-sidecar-malformed: owner kind is {kind!r}, not "
            f"one of {', '.join(reservations.OWNER_KINDS)}"
        )
    for key, value in record.items():
        if key == "kind" or value is None and key in ("agent", "slot", "run_id"):
            continue
        if (
            not isinstance(value, str)
            or not value.strip()
            or len(value) > 512
            or any(character in value for character in "\n\r\x00")
        ):
            raise PoolError(
                f"reservation-sidecar-malformed: owner {key} is not a short "
                "single-line name"
            )
    return record


# --- refusals a coordinator can act on --------------------------------------


def _holder_line(sidecar: Sidecar) -> str:
    marks = ""
    if sidecar.grandfathered is not None:
        marks += f", grandfathered until {sidecar.grandfathered.get('drain_date')}"
    if sidecar.reclaimable_build_output:
        marks += ", holder-clean build output (reclaimable, unprotected)"
    if sidecar.disk_floor_override:
        marks += ", disk-floor override"
    if not sidecar.is_v2:
        return (
            f"{sidecar.name} {sidecar.bytes} ({sidecar.kind}, "
            f"{sidecar.state}{marks}, v1 sidecar with no pool owner)"
        )
    owner = sidecar.owner or {}
    who = [f"{owner.get('registry')}/{owner.get('identity')}"]
    who.extend(
        f"{key}={owner[key]}"
        for key in ("agent", "slot", "run_id")
        if owner.get(key) is not None
    )
    expires = (sidecar.lease or {}).get("expires_at")
    return (
        f"{sidecar.name} {sidecar.bytes} ({sidecar.kind}, "
        f"{sidecar.state}{marks}, {', '.join(who)}, expires {expires}, "
        f"{sidecar.purpose})"
    )


def _holders(sidecars: Sequence[Sidecar]) -> tuple[str, ...]:
    return tuple(
        _holder_line(sidecar)
        for sidecar in sorted(sidecars, key=lambda item: item.name)
    )


def _remedy(pool: Pool, code: str) -> str:
    if code == "reservation-host-floor":
        return (
            "reclaim build output or retire work until free space covers "
            "the floor, or use the recorded disk-floor override during "
            "the drain; 'wrkslots disk-pools status' shows the pool and "
            "cleanup stays ungated"
        )
    if code in ("reservation-budget-exceeded", "reservation-never-admissible"):
        if pool.backed:
            return (
                "retire a reservation, wait for pending return, or grow "
                "the image by an owner decision; no override reaches past "
                "proven backing"
            )
        return (
            "retire a reservation, wait for pending return, reconcile "
            "with 'wrkslots disk-pools reconcile', or raise the budget "
            "by an owner decision in the pool file; the disk-floor "
            "override never reaches past the summed budget"
        )
    if code == "reservation-grandfathered-growth":
        return (
            "migrate the lane to a backed pool, finish and retire it, or "
            "shrink it where it lives; cleanup, rescue and removal stay "
            "ungated"
        )
    return (
        "'wrkslots disk-pools status' shows the evidence and the holders, "
        "and 'wrkslots disk-pools reconcile' judges stranded rows; "
        "admissions pause until the doubt is resolved, and nothing "
        "deletes unattributed bytes"
    )


def _format_refusal(
    pool: Pool,
    code: str,
    detail: str,
    encumbrances: dict[str, int],
    committed: int,
    requested: int,
    largest: int,
    holders: Sequence[str],
    remedy: str | None = None,
) -> str:
    """One refusal with its class, arithmetic, holders and remedy."""

    kind = "backed" if pool.backed else "ledger-only, not backed"
    arithmetic = " ".join(
        f"{key}={encumbrances.get(key, 0)}" for key in _ENCUMBRANCES
    )
    return (
        f"{code}: pool {pool.id} ({kind}): {detail}\n"
        f"  arithmetic: budget_bytes={pool.budget_bytes} {arithmetic} "
        f"committed={committed} requested={requested} "
        f"largest_admissible={largest}\n"
        f"  holders: {'; '.join(holders) if holders else 'none'}\n"
        f"  pool_file: {pool.source_path} sha256={pool.source_sha256}\n"
        f"  remedy: {remedy or _remedy(pool, code)}"
    )


def _named(
    pool: Pool,
    code: str,
    detail: str,
    *,
    sidecars: Sequence[Sidecar] | None = None,
    requested: int = 0,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    now: float | None = None,
    remedy: str | None = None,
) -> PoolError:
    """A named refusal, priced against the ledger where one is loaded."""

    if sidecars is None:
        kind = "backed" if pool.backed else "ledger-only, not backed"
        return PoolError(
            f"{code}: pool {pool.id} ({kind}): {detail}\n"
            f"  pool_file: {pool.source_path} sha256={pool.source_sha256}\n"
            f"  remedy: {remedy or _remedy(pool, code)}"
        )
    judged = _decide(
        pool, sidecars, requested, backed_evidence=backed_evidence,
        free_bytes=free_bytes, now=now,
    )
    return PoolError(
        _format_refusal(
            pool, code, detail, judged.encumbrances, judged.committed_bytes,
            requested, judged.largest_admissible_bytes, judged.holders, remedy,
        )
    )


def _never_detail(pool: Pool, nbytes: int) -> str | None:
    empty = pool.budget_bytes - pool.fixed_bytes
    if isinstance(nbytes, bool) or not isinstance(nbytes, int) or nbytes < 1:
        detail = f"{nbytes!r} bytes is not a positive byte count"
    elif nbytes > pool.ceiling_bytes:
        detail = (
            f"{nbytes} bytes exceeds ceiling_bytes {pool.ceiling_bytes}, "
            "the largest single reservation this pool sells"
        )
    elif nbytes > empty:
        detail = (
            f"{nbytes} bytes cannot fit budget_bytes {pool.budget_bytes} "
            f"minus the metadata reserve, unallocated floor and "
            f"contingency ({pool.fixed_bytes}), even in an empty pool"
        )
    else:
        return None
    return detail


def never_admissible(pool: Pool, nbytes: int) -> str | None:
    """Why no empty pool could ever take this request, where that's so.

    A queue asks this at enqueue, so nobody waits behind a request
    that can't fit once every running gate releases its bytes.
    """

    detail = _never_detail(pool, nbytes)
    if detail is None:
        return None
    largest = min(pool.budget_bytes - pool.fixed_bytes, pool.ceiling_bytes)
    encumbrances = dict.fromkeys(_ENCUMBRANCES, 0)
    encumbrances.update(
        metadata_reserve=pool.metadata_reserve_bytes,
        unallocated_floor=pool.unallocated_floor_bytes,
        contingency=pool.contingency_bytes,
    )
    return _format_refusal(
        pool, "reservation-never-admissible", detail, encumbrances,
        pool.fixed_bytes, nbytes if isinstance(nbytes, int) else 0, largest,
        ("not judged here, since no empty pool takes this request",),
    )


# --- the pure sum -------------------------------------------------------------


def _ledger_doubts(
    pool: Pool, sidecars: Sequence[Sidecar]
) -> list[tuple[str, str]]:
    """Ledger disagreements that count and pause, never read as zero."""

    doubts: list[tuple[str, str]] = []
    for label, values in (
        ("name", [item.name for item in sidecars]),
        ("reservation_id", [item.reservation_id for item in sidecars]),
        ("operation_id", [item.operation_id for item in sidecars]),
    ):
        for value in sorted({item for item in values if values.count(item) > 1}):
            doubts.append((
                "reservation-pool-ledger-mismatch",
                f"several sidecars in this control share {label} {value!r}; "
                "they all count and admissions pause",
            ))
    for sidecar in sidecars:
        if not sidecar.is_v2:
            doubts.append((
                "reservation-pool-ledger-mismatch",
                f"v1 sidecar {sidecar.name!r} stands in a pool ledger with "
                "no pool owner; it counts at face value and admissions pause",
            ))
            continue
        if sidecar.pool_id != pool.id:
            doubts.append((
                "reservation-pool-ledger-mismatch",
                f"sidecar {sidecar.name!r} spends from pool "
                f"{sidecar.pool_id!r} but stands in pool {pool.id!r}'s "
                "control; it counts and admissions pause",
            ))
        judged = (sidecar.backing or {}).get("class")
        if judged != pool.kind:
            doubts.append((
                "reservation-pool-ledger-mismatch",
                f"sidecar {sidecar.name!r} was judged {judged!r} at "
                f"admission and this pool is {pool.kind!r}; it counts and "
                "admissions pause rather than re-read the row as a promise "
                "about a pool that changed underneath it",
            ))
        if pool.backed and (
            sidecar.grandfathered is not None
            or sidecar.disk_floor_override
            or sidecar.reclaimable_build_output
        ):
            doubts.append((
                "reservation-pool-ledger-mismatch",
                f"backed sidecar {sidecar.name!r} carries a ledger-only "
                "mark; it counts and admissions pause",
            ))
    return doubts


def _split_refusal(text: str) -> tuple[str, str]:
    code, separator, detail = text.partition(": ")
    return (code, detail) if separator else ("reservation-qgroup-unreadable", text)


def _unmaterialised_bytes(sidecar: Sidecar) -> int:
    """One ledger-only row's bytes free space doesn't reflect yet.

    A ``reserved`` row counts whole, reclaimable or not: its sidecar
    landed before the allocation may exist, and a create that's
    halfway through can't say how much is on disk, so doubt counts
    the lot. A live or pending-delete row with a recorded path counts
    nothing, because the allocation was proven to stand and free
    space already reflects what's there; counting it again would
    charge the host twice for one slot. The split a grandfathered
    row records is better evidence still, so its measured bytes stay
    in free space and only its headroom is debt. A row with no path
    counts whole in any state, since nothing can say whether its
    bytes materialised — a gate row in particular goes live at grant,
    before the run has spent a byte.
    """

    if sidecar.state == "reserved" or sidecar.allocation_path is None:
        return sidecar.bytes
    if sidecar.state == "live" and sidecar.grandfathered is not None:
        headroom = sidecar.grandfathered.get("headroom_bytes")
        return headroom if isinstance(headroom, int) and headroom > 0 else 0
    return 0


def _decide(
    pool: Pool,
    sidecars: Sequence[Sidecar],
    requested: int = 0,
    *,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    now: float | None = None,
    protected_bytes: int = 0,
    override_disk_floor: bool = False,
) -> Decision:
    epoch = _epoch(now)
    doubts = _ledger_doubts(pool, sidecars)
    notes: list[str] = []
    encumbrances = dict.fromkeys(_ENCUMBRANCES, 0)
    encumbrances.update(
        metadata_reserve=pool.metadata_reserve_bytes,
        unallocated_floor=pool.unallocated_floor_bytes,
        contingency=pool.contingency_bytes,
        protected=max(0, protected_bytes),
    )
    if protected_bytes < 0:
        doubts.append((
            "reservation-never-admissible",
            f"protected_bytes {protected_bytes} is negative",
        ))
    if pool.backed:
        if free_bytes is not None:
            notes.append(
                "free space doesn't judge a backed pool; its allocated "
                "image is the proof"
            )
        if backed_evidence is None:
            doubts.append((
                "reservation-backed-evidence-unavailable",
                "no qgroup, subvolume and allocation evidence was "
                "supplied, so the bytes this pool would sell aren't "
                "proven to exist; the ledger counts at face value and "
                "admissions pause",
            ))
            for sidecar in sidecars:
                key = {"live": "live", "reserved": "reserved"}.get(
                    sidecar.state, "pending_delete"
                )
                encumbrances[key] += sidecar.bytes
        else:
            if backed_evidence.allocated_bytes < pool.budget_bytes:
                doubts.append((
                    "reservation-image-underallocated",
                    f"allocated bytes {backed_evidence.allocated_bytes} "
                    f"don't cover budget_bytes {pool.budget_bytes}; a host "
                    "write could fail outside the image, so admissions pause",
                ))
            identity = backed_evidence.image_identity
            if not identity:
                doubts.append((
                    "reservation-backed-evidence-unavailable",
                    "the evidence names no image identity, so it isn't "
                    "proven to describe this pool's image",
                ))
            for sidecar in sidecars:
                recorded = (sidecar.backing or {}).get("image_identity")
                if sidecar.is_v2 and identity and recorded != identity:
                    doubts.append((
                        "reservation-image-identity-mismatch",
                        f"sidecar {sidecar.name!r} was admitted against "
                        f"image {recorded!r} and the evidence describes "
                        f"{identity!r}",
                    ))
            # The substrate's sum is the hard part and it's tested, so
            # the backed classes come from it directly: sidecars at
            # max(face, referenced, limit), the top-level tree and
            # every unnamed qgroup at max(referenced, limit), and a
            # named pause for anything uncapped, nested or unreadable.
            substrate = reservations.admission_decision(
                worktreesimage.ReservationImageSettings(
                    "pool", size_bytes=pool.budget_bytes,
                    default_lane_bytes=pool.default_lane_bytes,
                    metadata_reserve_bytes=pool.metadata_reserve_bytes,
                ),
                sidecars, backed_evidence.qgroups,
                backed_evidence.subvolumes, 0,
                problems=backed_evidence.problems,
            )
            for key in ("live", "reserved", "pending_delete", "top_level", "unnamed"):
                encumbrances[key] = substrate.encumbrances[key]
            doubts.extend(_split_refusal(text) for text in substrate.refusals)
            notes.extend(substrate.notes)
    else:
        if backed_evidence is not None:
            doubts.append((
                "reservation-backed-evidence-unexpected",
                "btrfs evidence was supplied for a ledger-only pool; the "
                "classes don't blur, so admissions pause until the caller "
                "judges the pool it meant",
            ))
        for sidecar in sidecars:
            if sidecar.reclaimable_build_output:
                encumbrances["reclaimable_build_output"] += sidecar.bytes
            elif sidecar.grandfathered is not None:
                encumbrances["grandfathered"] += sidecar.bytes
            else:
                key = {"live": "live", "reserved": "reserved"}.get(
                    sidecar.state, "pending_delete"
                )
                encumbrances[key] += sidecar.bytes
        if _drain_expired(pool, epoch):
            notes.append(
                f"disk-pool-drain-expired: pool {pool.id} (ledger-only, "
                f"not backed) passed its drain date {pool.drain_date}; it "
                "either converts to a backed image or leaves the pool file"
            )
    committed = sum(
        value
        for key, value in encumbrances.items()
        if key != "reclaimable_build_output"
    )
    # The live floor's debt before this request: existing rows the
    # filesystem hasn't seen yet, plus the queue bytes protected for
    # tickets ahead. A request that only fits by spending the head's
    # protected bytes, or a reserved lane's, doesn't fit at all.
    unmaterialised = (
        sum(_unmaterialised_bytes(item) for item in sidecars)
        if not pool.backed
        else 0
    )
    floor_debt = unmaterialised + encumbrances["protected"]
    if doubts:
        largest = 0
    else:
        largest = min(pool.ceiling_bytes, max(0, pool.budget_bytes - committed))
        if not pool.backed and free_bytes is not None and not override_disk_floor:
            floor = pool.free_floor_bytes or 0
            largest = min(largest, max(0, free_bytes - floor - floor_debt))
    holders = _holders(sidecars)
    refusals = [
        _format_refusal(
            pool, code, detail, encumbrances, committed, requested, largest,
            holders,
        )
        for code, detail in doubts
    ]
    # The enqueue judgment, priced against the real ledger so the
    # holders and arithmetic are the ones that actually stand.
    impossible = _never_detail(pool, requested) if requested else None
    if impossible is not None:
        refusals.append(_format_refusal(
            pool, "reservation-never-admissible", impossible, encumbrances,
            committed, requested, largest, holders,
        ))
    elif committed + requested > pool.budget_bytes:
        detail = (
            f"committed {committed} plus requested {requested} exceeds "
            f"budget_bytes {pool.budget_bytes}"
            + (
                "; quotas are referenced, post-compression bytes"
                if pool.backed
                else "; the ledger caps summed ceilings, so lanes can't "
                "fill the host together"
            )
        )
        refusals.append(_format_refusal(
            pool, "reservation-budget-exceeded", detail, encumbrances,
            committed, requested, largest, holders,
        ))
    if (
        not pool.backed
        and free_bytes is not None
        and not override_disk_floor
        and free_bytes - floor_debt - max(0, requested)
        < (pool.free_floor_bytes or 0)
    ):
        refusals.append(_format_refusal(
            pool, "reservation-host-floor",
            f"free bytes {free_bytes} on {pool.free_path} minus "
            f"unmaterialised {unmaterialised} minus protected "
            f"{encumbrances['protected']} minus requested "
            f"{max(0, requested)} leaves "
            f"{free_bytes - floor_debt - max(0, requested)}, below "
            f"free_floor_bytes {pool.free_floor_bytes}; a ledger can't "
            "see writers outside it, reserved and protected bytes "
            "aren't on disk yet, and holder-clean build output still "
            "occupies physical bytes until a cleaner reclaims it",
            encumbrances, committed, requested, largest, holders,
        ))
    for sidecar in sidecars:
        expiry = _lease_expiry(sidecar)
        if (
            expiry is not None
            and expiry <= epoch
            and not sidecar.reclaimable_build_output
        ):
            notes.append(
                f"lease expired for {_holder_line(sidecar)}; expiry is an "
                "ask and the bytes keep counting"
            )
    return Decision(
        tuple(refusals), encumbrances, committed, largest, holders,
        requested, tuple(notes), unmaterialised,
    )


def decide(
    pool: Pool,
    sidecars: Sequence[Sidecar],
    requested: int = 0,
    *,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    now: float | None = None,
    protected_bytes: int = 0,
) -> Decision:
    """Judge one request against a ledger, purely (#3485).

    ``free_bytes=None`` leaves the ledger-only live floor unjudged,
    since the pure sum shouldn't reach for a filesystem its caller
    didn't name; ``reserve``, ``raise_reservation`` and
    ``pool_status`` measure ``free_path`` themselves when nobody
    supplies the number. ``protected_bytes`` is what a queue holds
    for tickets ahead of this one on the same pool, which is how a
    later ticket doesn't leapfrog a large gate that's waiting.

    Where the floor is judged, it holds exactly where::

        free_bytes - unmaterialised - protected_bytes - requested
            >= free_floor_bytes

    and ``largest_admissible_bytes`` is capped by the same debt.
    ``unmaterialised`` counts every reserved row whole, reclaimable
    rows included, every row with no recorded path whole in any
    state (a gate row goes live at grant, before the run spends a
    byte), and a live grandfathered row's headroom. A live or
    pending-delete row whose allocation path was proven to stand
    counts nothing beyond that headroom, since free space already
    reflects what's on disk. This is a floor guard rather than
    backing: nobody measures how far a live lane has grown toward
    its ceiling, and the summed budget is what caps the ceilings.
    """

    return _decide(
        pool, sidecars, requested, backed_evidence=backed_evidence,
        free_bytes=free_bytes, now=now, protected_bytes=protected_bytes,
    )


# --- the locked ledger --------------------------------------------------------


def load_pool_sidecars(pool: Pool) -> tuple[Sidecar, ...]:
    """Every sidecar in this pool's control, v1 rows included.

    A v1 row loads here and pauses in ``decide`` rather than
    vanishing at the reader, since its bytes still stand.
    """

    try:
        return reservations.load_sidecars(pool.control_dir)
    except reservations.ReservationError as exc:
        raise PoolError(str(exc)) from exc


@contextlib.contextmanager
def _lock(pool: Pool, lock_timeout: float | None = None) -> Iterator[None]:
    """The pool's one admission flock, with this module's error type.

    ``lock_timeout=None`` keeps the substrate's own wait, which is
    what every caller got before this argument existed. A caller
    already holding a wider lock — the gate's admission lock, say —
    passes a short timeout instead, so ordinary pool contention
    comes back as ``reservation-admission-lock-busy`` from the real
    call rather than from a probe another client can race. Zero
    tries the flock once. The timeout bounds waiting for the flock
    only; the evidence and the write inside it aren't interruptible.
    """

    if lock_timeout is not None and (
        isinstance(lock_timeout, bool)
        or not math.isfinite(lock_timeout)
        or lock_timeout < 0
    ):
        raise _named(
            pool, "reservation-admission-lock-unavailable",
            f"lock_timeout {lock_timeout!r} isn't a finite count of "
            "seconds of at least zero",
        )
    try:
        if lock_timeout is None:
            held = reservations.admission_lock(pool.control_dir)
        else:
            held = reservations.admission_lock(
                pool.control_dir, timeout=lock_timeout
            )
        with held:
            yield
    except reservations.ReservationError as exc:
        if isinstance(exc, PoolError):
            raise
        raise PoolError(str(exc)) from exc


def _write(pool: Pool, sidecar: Sidecar) -> None:
    try:
        reservations.write_sidecar(pool.control_dir, sidecar)
    except reservations.ReservationError as exc:
        raise PoolError(str(exc)) from exc


def _measure_free(pool: Pool) -> int:
    """Live free bytes on ``free_path`` itself, refusing on doubt.

    There's no walk to a nearest ancestor here. Slot create reads a
    validate root that way because create is about to make the root,
    but a pool's ``free_path`` is the owner's statement of which
    filesystem the floor guards, and a typo in it would otherwise
    measure a roomier parent and admit against the wrong disk.
    """

    path = pool.free_path
    if path is None:  # a backed pool never reaches here
        raise _named(
            pool, "reservation-host-floor-unavailable",
            "this pool names no free_path to measure",
        )
    try:
        info = os.statvfs(path)
    except OSError as exc:
        raise _named(
            pool, "reservation-host-floor-unavailable",
            f"free_path {path} doesn't stand or can't be measured "
            f"({exc}); admission won't guess at an ancestor, since a "
            "typo there measures the wrong filesystem",
            remedy=(
                "fix free_path in the pool file to a path that stands on "
                "the filesystem the floor guards, then retry"
            ),
        ) from exc
    return info.f_bavail * info.f_frsize


def _free_for(pool: Pool, free_bytes: int | None) -> int | None:
    return None if pool.backed else (
        _measure_free(pool) if free_bytes is None else free_bytes
    )


def _path_state(value: str | None) -> str:
    """``present``, ``absent`` or ``unreadable`` for one allocation."""

    if value is None:
        return "unrecorded"
    try:
        os.lstat(value)
    except FileNotFoundError:
        return "absent"
    except OSError:
        return "unreadable"
    return "present"


def _one(pool: Pool, sidecars: Sequence[Sidecar], reservation_id: str) -> Sidecar:
    for sidecar in sidecars:
        if sidecar.reservation_id == reservation_id:
            if (
                not sidecar.is_v2
                or sidecar.pool_id != pool.id
                or (sidecar.backing or {}).get("class") != pool.kind
            ):
                raise _named(
                    pool, "reservation-pool-ledger-mismatch",
                    f"sidecar {sidecar.name!r} isn't a v2 {pool.kind} row "
                    "of this pool, so this ledger won't move it",
                    sidecars=sidecars,
                )
            return sidecar
    raise _named(
        pool, "reservation-sidecar-missing",
        f"no sidecar names reservation {reservation_id}",
        sidecars=sidecars,
    )


def _request_fields(
    pool: Pool,
    *,
    name: str,
    nbytes: int,
    kind: str,
    operation_id: str,
    allocation_path: Path | str | None,
    ceiling_bytes: int | None,
    lease_seconds: int | None,
    override_disk_floor: bool,
    reclaimable_build_output: bool,
) -> tuple[str | None, int, int]:
    """Validate a sale's own shape before the ledger judges it."""

    if _NAME_RE.fullmatch(name) is None:
        raise _named(
            pool, "reservation-sidecar-malformed",
            f"name {name!r} is not a plain reservation name of at most 64 "
            "characters",
        )
    if _ID_RE.fullmatch(operation_id) is None:
        raise _named(
            pool, "reservation-sidecar-malformed",
            f"operation_id {operation_id!r} is not a 32-hex id",
        )
    if kind not in reservations.KINDS_V2:
        raise _named(
            pool, "reservation-sidecar-malformed",
            f"kind is {kind!r}, not one of {', '.join(reservations.KINDS_V2)}",
        )
    if pool.backed and override_disk_floor:
        raise _named(
            pool, "reservation-never-admissible",
            "a backed pool takes no disk-floor override, since an "
            "override can't manufacture allocated bytes",
            requested=nbytes,
        )
    if pool.backed and reclaimable_build_output:
        raise _named(
            pool, "reservation-never-admissible",
            "holder-clean build output is a ledger-only row; inside a "
            "backed image its qgroup is already the bound",
            requested=nbytes,
        )
    ceiling = pool.ceiling_bytes if ceiling_bytes is None else ceiling_bytes
    if ceiling_bytes is not None and (ceiling < nbytes or ceiling > pool.ceiling_bytes):
        raise _named(
            pool, "reservation-never-admissible",
            f"ceiling_bytes {ceiling} doesn't stand between the request "
            f"({nbytes}) and the pool ceiling ({pool.ceiling_bytes})",
            requested=nbytes,
        )
    lease = pool.lease_seconds if lease_seconds is None else lease_seconds
    if isinstance(lease, bool) or not isinstance(lease, int) or lease < 1:
        raise _named(
            pool, "reservation-never-admissible",
            f"lease_seconds {lease!r} is not a positive count of seconds",
            requested=nbytes,
        )
    allocation = None if allocation_path is None else str(allocation_path)
    return allocation, ceiling, lease


def _same_request(
    pool: Pool,
    existing: Sidecar,
    *,
    name: str,
    nbytes: int,
    kind: str,
    owner: dict[str, object],
    purpose: str,
    incarnation_id: str | None,
    allocation: str | None,
    ceiling_bytes: int | None,
    override_disk_floor: bool,
    reclaimable_build_output: bool,
    backed_evidence: BackedEvidence | None = None,
) -> bool:
    """Whether a retry asks for exactly what its operation already bought.

    Only what the caller stated counts: an incarnation or ceiling
    the first attempt generated from defaults can't turn a blind
    retry into a conflict, and neither can a pool file whose digest
    moved between attempts. The row itself counts too, though. It
    has to be this pool's row in this pool's class, against the same
    image where evidence names one, and it can't be pending-delete:
    a teardown somebody recorded isn't a successful reserve, and
    returning it as one would hand a creator bytes that are already
    on their way back. Reserved and live both resume, since a retry
    can't tell how far the first attempt got.
    """

    identity = backed_evidence.image_identity if backed_evidence else None
    return (
        existing.is_v2
        and existing.pool_id == pool.id
        and (existing.backing or {}).get("class") == pool.kind
        and existing.state in ("reserved", "live")
        and (
            not pool.backed
            or identity is None
            or (existing.backing or {}).get("image_identity") == identity
        )
        and existing.grandfathered is None
        and existing.name == name
        and existing.bytes == nbytes
        and existing.kind == kind
        and existing.owner == owner
        and existing.purpose == purpose
        and existing.allocation_path == allocation
        and existing.disk_floor_override == override_disk_floor
        and existing.reclaimable_build_output == reclaimable_build_output
        and (incarnation_id is None or existing.incarnation_id == incarnation_id)
        and (ceiling_bytes is None or existing.ceiling_bytes == ceiling_bytes)
    )


def _sidecar_for(
    pool: Pool,
    *,
    name: str,
    nbytes: int,
    kind: str,
    owner: dict[str, object],
    purpose: str,
    operation_id: str,
    incarnation_id: str | None,
    allocation: str | None,
    ceiling: int | None,
    expires: float,
    epoch: float,
    state: str = "reserved",
    image_identity: str | None = None,
    grandfathered: dict[str, object] | None = None,
    override_disk_floor: bool = False,
    reclaimable_build_output: bool = False,
) -> Sidecar:
    return Sidecar(
        reservation_id=uuid.uuid4().hex,
        name=name,
        kind=kind,
        incarnation_id=incarnation_id or uuid.uuid4().hex,
        operation_id=operation_id,
        bytes=nbytes,
        state=state,
        created_at=_iso(epoch),
        ceiling_bytes=ceiling,
        pool_id=pool.id,
        owner=dict(owner),
        lease={"expires_at": _iso(expires), "renewal": "evidence"},
        purpose=purpose,
        backing={"class": pool.kind, "image_identity": image_identity},
        pool_file={"path": str(pool.source_path), "sha256": pool.source_sha256},
        allocation_path=allocation,
        grandfathered=grandfathered,
        disk_floor_override=override_disk_floor,
        reclaimable_build_output=reclaimable_build_output,
    )


def _reserve(
    pool: Pool,
    *,
    name: str,
    nbytes: int,
    kind: str,
    owner: dict[str, object],
    purpose: str,
    operation_id: str,
    incarnation_id: str | None = None,
    allocation_path: Path | str | None = None,
    ceiling_bytes: int | None = None,
    lease_seconds: int | None = None,
    now: float | None = None,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    override_disk_floor: bool = False,
    protected_bytes: int = 0,
    reclaimable_build_output: bool = False,
    lock_timeout: float | None = None,
) -> tuple[Sidecar, bool]:
    """Reserve, and say whether this attempt created the row."""

    epoch = _epoch(now)
    allocation, ceiling, lease = _request_fields(
        pool, name=name, nbytes=nbytes, kind=kind, operation_id=operation_id,
        allocation_path=allocation_path, ceiling_bytes=ceiling_bytes,
        lease_seconds=lease_seconds, override_disk_floor=override_disk_floor,
        reclaimable_build_output=reclaimable_build_output,
    )
    if incarnation_id is not None and _ID_RE.fullmatch(incarnation_id) is None:
        raise _named(
            pool, "reservation-sidecar-malformed",
            f"incarnation_id {incarnation_id!r} is not a 32-hex id",
        )
    with _lock(pool, lock_timeout):
        free = _free_for(pool, free_bytes)
        sidecars = load_pool_sidecars(pool)
        same_operation = [
            item for item in sidecars if item.operation_id == operation_id
        ]
        if len(same_operation) > 1:
            raise _named(
                pool, "reservation-operation-conflict",
                f"operation {operation_id} already names several rows in "
                "this pool",
                sidecars=sidecars, requested=nbytes,
                backed_evidence=backed_evidence, free_bytes=free, now=epoch,
            )
        if same_operation:
            existing = same_operation[0]
            if _same_request(
                pool, existing, name=name, nbytes=nbytes, kind=kind,
                owner=owner, purpose=purpose,
                incarnation_id=incarnation_id, allocation=allocation,
                ceiling_bytes=ceiling_bytes,
                override_disk_floor=override_disk_floor,
                reclaimable_build_output=reclaimable_build_output,
                backed_evidence=backed_evidence,
            ):
                # A killed creator's retry resumes what it bought,
                # whatever the pool looks like now. Re-judging it
                # would let a pool that filled in the meantime take
                # back bytes the sidecar already counts. The retry
                # renews the lease under this lock, because a creator
                # demonstrably retrying is evidence of work, and
                # without the renewal a stranded row whose lease had
                # run out would stay expired into its journal: a
                # reconcile whose journal scan ran before that
                # journal existed would then free a journaled
                # create's row, and recovery would keep the slot
                # uncharged. Holder-clean output holds no protection
                # to renew, and the renewal never shortens a lease
                # the row already holds.
                if existing.reclaimable_build_output:
                    return existing, False
                held = _lease_expiry(existing) or epoch
                renewed = dataclasses.replace(
                    existing,
                    lease={
                        "expires_at": _iso(max(held, epoch + lease)),
                        "renewal": "evidence",
                    },
                )
                if renewed != existing:
                    _write(pool, renewed)
                return renewed, False
            raise _named(
                pool, "reservation-operation-conflict",
                f"operation {operation_id} already bought "
                f"{_holder_line(existing)}, and this request asks for "
                "something else; one operation never sells twice",
                sidecars=sidecars, requested=nbytes,
                backed_evidence=backed_evidence, free_bytes=free, now=epoch,
            )
        taken = next((item for item in sidecars if item.name == name), None)
        if taken is not None:
            raise _named(
                pool, "reservation-already-exists",
                f"{name!r} already has a sidecar: {_holder_line(taken)}",
                sidecars=sidecars, requested=nbytes,
                backed_evidence=backed_evidence, free_bytes=free, now=epoch,
            )
        decision = _decide(
            pool, sidecars, nbytes, backed_evidence=backed_evidence,
            free_bytes=free, now=epoch, protected_bytes=protected_bytes,
            override_disk_floor=override_disk_floor,
        )
        if decision.refusals:
            raise PoolError("\n".join(decision.refusals))
        sidecar = _sidecar_for(
            pool, name=name, nbytes=nbytes, kind=kind, owner=owner,
            purpose=purpose, operation_id=operation_id,
            incarnation_id=incarnation_id, allocation=allocation,
            ceiling=ceiling, expires=epoch + lease, epoch=epoch,
            image_identity=(
                backed_evidence.image_identity
                if pool.backed and backed_evidence is not None
                else None
            ),
            override_disk_floor=override_disk_floor,
            reclaimable_build_output=reclaimable_build_output,
        )
        # The durable sidecar lands before the allocation may exist,
        # so a crash from here on leaves bytes counted, never re-sold.
        _write(pool, sidecar)
        return sidecar, True


def reserve(
    pool: Pool,
    *,
    name: str,
    nbytes: int,
    kind: str,
    owner: dict[str, object],
    purpose: str,
    operation_id: str,
    incarnation_id: str | None = None,
    allocation_path: Path | str | None = None,
    ceiling_bytes: int | None = None,
    lease_seconds: int | None = None,
    now: float | None = None,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    override_disk_floor: bool = False,
    protected_bytes: int = 0,
    reclaimable_build_output: bool = False,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Admit and durably reserve bytes, before any allocation exists.

    One flock per pool serialises the evidence, the arithmetic and
    the sidecar write, so two creators racing the last bytes produce
    one sidecar and one refusal that names the winner. Retrying the
    same ``operation_id`` with the same request returns the existing
    row where it's still reserved or live, which is what makes a
    crashed creator's retry safe to run blind. A pending-delete row,
    a row from another pool or class, the same operation asking for
    something else, and a taken name all refuse by name instead.

    ``override_disk_floor`` bypasses the live free-space floor only.
    It never reaches past the summed budget, it never applies to a
    backed pool, and the sidecar records it until the row goes.
    ``reclaimable_build_output`` records holder-clean build output:
    the sale itself is judged like any other, but the row then
    reserves no protection, doesn't count as committed and is
    reclaimable at any time without an ask. ``lock_timeout`` bounds
    only the wait for this pool's flock, with None keeping the
    substrate's own wait; every locked verb here takes the same
    argument and reads it the same way.
    """

    return _reserve(
        pool, name=name, nbytes=nbytes, kind=kind, owner=owner,
        purpose=purpose, operation_id=operation_id,
        incarnation_id=incarnation_id, allocation_path=allocation_path,
        ceiling_bytes=ceiling_bytes, lease_seconds=lease_seconds, now=now,
        backed_evidence=backed_evidence, free_bytes=free_bytes,
        override_disk_floor=override_disk_floor,
        protected_bytes=protected_bytes,
        reclaimable_build_output=reclaimable_build_output,
        lock_timeout=lock_timeout,
    )[0]


def _backed_evidence_problems(
    pool: Pool, evidence: BackedEvidence | None, row: Sidecar | None = None
) -> list[tuple[str, str]]:
    """Why evidence doesn't prove this pool's image, or this row's.

    Identity is the load-bearing check. Qgroups from another image
    read exactly like a returned qgroup does, so evidence that names
    no image, or a different image from the one a row was admitted
    against, proves nothing about that row's bytes.
    """

    if evidence is None:
        return [(
            "reservation-backed-evidence-unavailable",
            "no qgroup, subvolume and allocation evidence was supplied, "
            "so nothing about this image is proven",
        )]
    problems = [_split_refusal(text) for text in evidence.problems]
    if evidence.allocated_bytes < pool.budget_bytes:
        problems.append((
            "reservation-image-underallocated",
            f"allocated bytes {evidence.allocated_bytes} don't cover "
            f"budget_bytes {pool.budget_bytes}",
        ))
    if not evidence.image_identity:
        problems.append((
            "reservation-backed-evidence-unavailable",
            "the evidence names no image identity, so it isn't proven "
            "to describe this pool's image",
        ))
    elif row is not None:
        recorded = (row.backing or {}).get("image_identity")
        if recorded != evidence.image_identity:
            problems.append((
                "reservation-image-identity-mismatch",
                f"sidecar {row.name!r} was admitted against image "
                f"{recorded!r} and the evidence describes "
                f"{evidence.image_identity!r}; another image's sysfs "
                "can't prove this row's bytes stood or came back",
            ))
    return problems


def _backed_proof(
    pool: Pool,
    sidecars: Sequence[Sidecar],
    evidence: BackedEvidence | None,
    epoch: float,
    row: Sidecar | None = None,
) -> BackedEvidence:
    problems = _backed_evidence_problems(pool, evidence, row)
    if problems or evidence is None:
        code, detail = problems[0]
        raise _named(
            pool, code,
            detail + (
                f" (and {len(problems) - 1} more evidence problem(s))"
                if len(problems) > 1 else ""
            ),
            sidecars=sidecars, backed_evidence=evidence, now=epoch,
        )
    return evidence


def commit(
    pool: Pool,
    reservation_id: str,
    *,
    backed_evidence: BackedEvidence | None = None,
    now: float | None = None,
    proof: str | None = None,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Move a reservation to ``live`` on proof, not optimism.

    A backed row needs evidence from its own image, its subvolume
    under the recorded name, a matching id where one was recorded,
    and a level-0 limit equal to its bytes. A ledger-only row needs
    its recorded allocation path to stand. The one pathless case
    that works is a gate row under the ``gate-run`` proof, since a
    gate's bytes don't live at one path and its run is the thing
    being admitted; the row's ``gate`` kind names that proof where
    the caller doesn't, which is how the gate door calls this. Any
    other pathless row refuses, because nothing was proven to exist
    and live would be a guess. Committing a row that's already live
    re-judges the same proof and returns it, so a recovery that
    can't tell how far a create got can simply commit again.
    """

    if proof is not None and proof not in COMMIT_PROOFS:
        raise _named(
            pool, "reservation-allocation-unproven",
            f"proof {proof!r} isn't one of {', '.join(COMMIT_PROOFS)}",
        )
    epoch = _epoch(now)
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        current = _one(pool, sidecars, reservation_id)
        if current.state == "pending-delete":
            raise _named(
                pool, "reservation-qgroup-pending-return",
                f"{current.name!r} is pending-delete and can't go live; "
                "its bytes keep counting until the return is proven",
                sidecars=sidecars, backed_evidence=backed_evidence, now=epoch,
            )
        if pool.backed:
            if proof is not None:
                raise _named(
                    pool, "reservation-allocation-unproven",
                    f"{proof!r} doesn't prove a backed row; its own "
                    "image's subvolume and level-0 limit are the proof",
                    sidecars=sidecars, backed_evidence=backed_evidence,
                    now=epoch,
                )
            evidence = _backed_proof(
                pool, sidecars, backed_evidence, epoch, current
            )
            subvolume = next(
                (item for item in evidence.subvolumes if item.name == current.name),
                None,
            )
            if subvolume is None:
                raise _named(
                    pool, "reservation-unexpected-subvolume",
                    f"no top-level subvolume named {current.name!r} stands "
                    "in the image, so the row stays reserved and counting",
                    sidecars=sidecars, backed_evidence=evidence, now=epoch,
                )
            if (
                current.subvolume_id is not None
                and current.subvolume_id != subvolume.subvolume_id
            ):
                raise _named(
                    pool, "reservation-unexpected-subvolume",
                    f"{current.name!r} is subvolume "
                    f"{subvolume.subvolume_id} and its sidecar records "
                    f"{current.subvolume_id}",
                    sidecars=sidecars, backed_evidence=evidence, now=epoch,
                )
            qgroup = next(
                (
                    item for item in evidence.qgroups
                    if item.level == 0
                    and item.subvolume_id == subvolume.subvolume_id
                ),
                None,
            )
            if qgroup is None or qgroup.limit != current.bytes:
                found = "no qgroup" if qgroup is None else (
                    "an uncapped qgroup" if qgroup.limit is None
                    else f"a level-0 limit of {qgroup.limit}"
                )
                raise _named(
                    pool, "reservation-qgroup-uncapped" if (
                        qgroup is not None and qgroup.limit is None
                    ) else "reservation-qgroup-unreadable",
                    f"{current.name!r} has {found}, not the level-0 limit "
                    f"of {current.bytes} its sidecar sold; the row stays "
                    "reserved and counting",
                    sidecars=sidecars, backed_evidence=evidence, now=epoch,
                )
            live = dataclasses.replace(
                current, state="live", subvolume_id=subvolume.subvolume_id
            )
        else:
            state = _path_state(current.allocation_path)
            if state == "unrecorded":
                named = proof or ("gate-run" if current.kind == "gate" else None)
                if named != "gate-run" or current.kind != "gate":
                    raise _named(
                        pool, "reservation-allocation-unproven",
                        f"{current.name!r} records no allocation path, so "
                        "nothing is proven to stand behind it; only a "
                        "gate row goes live on the 'gate-run' proof, and "
                        "every other row needs the path its allocation "
                        "stands at",
                        sidecars=sidecars, now=epoch,
                    )
            elif state != "present" or proof == "gate-run":
                detail = (
                    f"{current.name!r} records an allocation path, so "
                    "'gate-run' isn't its proof; the path itself has to stand"
                    if proof == "gate-run" and state == "present"
                    else f"the allocation at {current.allocation_path} is "
                    f"{state}, so {current.name!r} stays reserved and "
                    "counting until a create proves it"
                )
                raise _named(
                    pool, "reservation-allocation-unproven", detail,
                    sidecars=sidecars, now=epoch,
                )
            live = dataclasses.replace(current, state="live")
        if live != current:
            _write(pool, live)
        return live


def mark_pending_delete(
    pool: Pool, reservation_id: str, *, lock_timeout: float | None = None
) -> Sidecar:
    """Record that teardown started; the bytes stay counted."""

    with _lock(pool, lock_timeout):
        current = _one(pool, load_pool_sidecars(pool), reservation_id)
        if current.state == "pending-delete":
            return current
        pending = dataclasses.replace(current, state="pending-delete")
        _write(pool, pending)
        return pending


def release(
    pool: Pool,
    reservation_id: str,
    *,
    proof: str,
    backed_evidence: BackedEvidence | None = None,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Remove a sidecar only where its bytes provably came back.

    ``allocation-gone`` verifies the recorded path is absent,
    ``qgroup-returned`` verifies sysfs reads the qgroup gone or zero
    with no subvolume standing, and ``run-finished`` is the gate's
    own word that its run ended. Release doesn't require a prior
    ``mark_pending_delete``, because the proof carries the safety
    and pending-delete exists for the stretch where no proof is
    available yet; until then the bytes stay counted and status names
    them as pending return. Returns the row that went.
    """

    if proof not in RELEASE_PROOFS:
        raise _named(
            pool, "reservation-release-unproven",
            f"proof {proof!r} isn't one of {', '.join(RELEASE_PROOFS)}",
        )
    epoch = _epoch(None)
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        current = _one(pool, sidecars, reservation_id)
        if pool.backed and proof != "qgroup-returned":
            raise _named(
                pool, "reservation-qgroup-pending-return",
                f"{proof!r} doesn't prove a backed row's bytes returned; "
                "delete return lags the commit interval, so only sysfs "
                "reading the qgroup gone or zero releases "
                f"{current.name!r}",
                sidecars=sidecars, backed_evidence=backed_evidence, now=epoch,
            )
        if proof == "qgroup-returned":
            if not pool.backed:
                raise _named(
                    pool, "reservation-release-unproven",
                    "a ledger-only pool has no qgroup to return; prove the "
                    "allocation gone or the run finished",
                    sidecars=sidecars, now=epoch,
                )
            evidence = _backed_proof(
                pool, sidecars, backed_evidence, epoch, current
            )
            if any(item.name == current.name for item in evidence.subvolumes):
                raise _named(
                    pool, "reservation-qgroup-pending-return",
                    f"subvolume {current.name!r} still exists; its sidecar "
                    "keeps counting",
                    sidecars=sidecars, backed_evidence=evidence, now=epoch,
                )
            qgroup = next(
                (
                    item for item in evidence.qgroups
                    if item.level == 0
                    and item.subvolume_id == current.subvolume_id
                ),
                None,
            )
            if qgroup is not None and qgroup.referenced:
                raise _named(
                    pool, "reservation-qgroup-pending-return",
                    f"qgroup {qgroup.label} still references "
                    f"{qgroup.referenced} bytes; the sidecar keeps counting "
                    "until sysfs reads gone or zero",
                    sidecars=sidecars, backed_evidence=evidence, now=epoch,
                )
        elif proof == "allocation-gone":
            state = _path_state(current.allocation_path)
            if state != "absent":
                detail = (
                    "the row records no allocation path, so there's "
                    "nothing to verify absent"
                    if state == "unrecorded"
                    else f"the allocation at {current.allocation_path} is {state}"
                )
                raise _named(
                    pool, "reservation-release-unproven",
                    f"{detail}; {current.name!r} keeps counting",
                    sidecars=sidecars, now=epoch,
                )
        else:  # run-finished
            # Only a gate row returns on its run's own word, since a
            # gate's bytes don't live at one path. A validate slot is
            # a run with a path, and its path has to be proven gone.
            if current.kind != "gate":
                raise _named(
                    pool, "reservation-release-unproven",
                    f"{current.name!r} is a {current.kind} row, not a gate "
                    "row whose run finishing returns its bytes; prove the "
                    "allocation gone instead",
                    sidecars=sidecars, now=epoch,
                )
        reservations.remove_sidecar(pool.control_dir, reservation_id)
        return current


def renew_lease(
    pool: Pool,
    reservation_id: str,
    *,
    evidence: str,
    now: float | None = None,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Extend a lease on evidence of work, never on a heartbeat.

    ``evidence`` is one of :data:`LEASE_EVIDENCE`, and the new expiry
    is a full pool lease from ``now`` where that doesn't shorten what
    the row already holds. ``"cant-tell"`` renews nothing and deletes
    nothing: it returns the row unchanged, as does a pending-delete
    row, whose bytes are waiting on a return rather than on work.
    """

    if evidence not in LEASE_EVIDENCE and evidence != "cant-tell":
        raise _named(
            pool, "reservation-release-unproven",
            f"lease evidence {evidence!r} isn't one of "
            f"{', '.join(LEASE_EVIDENCE)} or 'cant-tell'",
        )
    epoch = _epoch(now)
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        current = _one(pool, sidecars, reservation_id)
        if (
            evidence == "cant-tell"
            or current.state == "pending-delete"
            or current.grandfathered is not None
            or current.reclaimable_build_output
        ):
            # A drain date isn't a lease evidence can move, and
            # holder-clean output holds no protection to renew.
            return current
        held = _lease_expiry(current) or epoch
        expires = max(held, epoch + pool.lease_seconds)
        renewed = dataclasses.replace(
            current,
            lease={"expires_at": _iso(expires), "renewal": "evidence"},
        )
        if renewed != current:
            _write(pool, renewed)
        return renewed


def expired_asks(pool: Pool, now: float | None = None) -> tuple[str, ...]:
    """Rows whose lease ran out, as asks with a named way back.

    Expiry is deliberately not deletion: the bytes keep counting
    until recovery or a coordinator frees them. Holder-clean build
    output isn't an ask at all, since it's always reclaimable.
    """

    epoch = _epoch(now)
    asks: list[str] = []
    for sidecar in sorted(load_pool_sidecars(pool), key=lambda item: item.name):
        expiry = _lease_expiry(sidecar)
        if (
            expiry is None
            or expiry > epoch
            or sidecar.reclaimable_build_output
        ):
            continue
        asks.append(
            f"reservation-lease-expired: pool {pool.id} "
            f"({'backed' if pool.backed else 'ledger-only, not backed'}): "
            f"{_holder_line(sidecar)}; the bytes keep counting until "
            "evidence renews the lease, a coordinator retires the row, "
            "or 'wrkslots disk-pools reconcile' frees a stranded "
            "reservation no journal knows"
        )
    return tuple(asks)


def _reconcile_entry(
    pool: Pool, sidecar: Sidecar, action: str, reason: str, applied: bool
) -> dict[str, object]:
    return {
        "pool_id": pool.id,
        "action": action,
        "applied": applied,
        "reservation_id": sidecar.reservation_id,
        "operation_id": sidecar.operation_id,
        "name": sidecar.name,
        "kind": sidecar.kind,
        "state": sidecar.state,
        "bytes": sidecar.bytes,
        "owner": dict(sidecar.owner) if sidecar.owner else None,
        "purpose": sidecar.purpose,
        "allocation_path": sidecar.allocation_path,
        "reason": reason,
    }


def _judge_row(
    pool: Pool,
    sidecar: Sidecar,
    epoch: float,
    known: frozenset[str],
    evidence: BackedEvidence | None,
) -> tuple[str, str]:
    """One stranded row's action and reason, judged from evidence."""

    if (
        not sidecar.is_v2
        or sidecar.pool_id != pool.id
        or (sidecar.backing or {}).get("class") != pool.kind
    ):
        return "pause", (
            f"the row isn't a v2 {pool.kind} row of this pool; it counts "
            "and recovery won't move bytes it can't attribute"
        )
    if sidecar.reclaimable_build_output:
        return "free", (
            "holder-clean build output is always reclaimable, with no "
            "owner, supersession or ask; this frees the ledger row, and "
            "the live floor still catches the physical bytes until a "
            "cleaner reclaims them"
        )
    expiry = _lease_expiry(sidecar)
    expired = expiry is not None and expiry <= epoch
    if pool.backed:
        problems = _backed_evidence_problems(pool, evidence, sidecar)
        if problems or evidence is None:
            return "pause", "; ".join(
                f"{code}: {detail}" for code, detail in problems
            )
        standing = any(item.name == sidecar.name for item in evidence.subvolumes)
        qgroup = next(
            (
                item for item in evidence.qgroups
                if item.level == 0 and item.subvolume_id == sidecar.subvolume_id
            ),
            None,
        )
        returned = not standing and (qgroup is None or qgroup.referenced == 0)
        if sidecar.state == "live" and not standing:
            return "pause", (
                "a live backed row whose subvolume is gone counts and "
                "pauses until its teardown is recorded"
            )
        if sidecar.state == "pending-delete":
            return ("free", "sysfs reads the qgroup gone or zero") if returned else (
                "keep",
                "pending return: the subvolume or its qgroup still stands, "
                "and recovery deletes nothing",
            )
        if sidecar.state == "reserved" and expired and returned:
            if sidecar.operation_id in known:
                return "ask", (
                    "the lease expired but a journal knows the operation; "
                    "recovery finishes the rollback the journal describes"
                )
            return "free", (
                "an expired reservation no journal knows, with no "
                "subvolume behind it"
            )
        return ("ask" if expired else "keep"), (
            "the lease expired and the bytes keep counting"
            if expired
            else "the row stands as recorded"
        )
    state = _path_state(sidecar.allocation_path)
    if state == "unreadable":
        return "pause", (
            f"the allocation at {sidecar.allocation_path} can't be read; "
            "doubt pauses and the bytes keep counting"
        )
    if state == "unrecorded":
        # No path isn't an absent allocation. A gate row is the one
        # pathless shape with a proof of its own, and even there a
        # live run may still be standing, so expiry alone frees
        # nothing live; every other kind stays an ask until somebody
        # records where its bytes live or proves the return.
        if sidecar.kind != "gate":
            return "ask", (
                f"a {sidecar.kind} row with no allocation path proves "
                "neither that its bytes stand nor that they came back; "
                "it counts until a coordinator records the path or "
                "proves the return"
            )
        if sidecar.state == "pending-delete":
            return "free", (
                "teardown was recorded for a gate row, whose run "
                "finishing is the proof its bytes came back"
            )
        if sidecar.state == "reserved" and expired:
            if sidecar.operation_id in known:
                return "ask", (
                    "the lease expired but a journal knows the "
                    "operation; recovery finishes what it describes"
                )
            return "free", (
                "an expired gate reservation no journal knows, which "
                "never went live"
            )
        return ("ask" if expired else "keep"), (
            "a live gate row whose lease expired; the run may still "
            "stand, so it's an ask until ticket-gone recovery exists"
            if expired
            else "the gate row stands as recorded"
        )
    gone = state == "absent"
    if sidecar.state == "pending-delete" and gone:
        return "free", "teardown was recorded and the allocation is gone"
    if sidecar.state == "pending-delete":
        return "keep", (
            "pending return: the allocation still stands, and recovery "
            "deletes nothing"
        )
    if sidecar.state == "live" and state == "absent":
        return "free", (
            "a live ledger-only row whose allocation is provably absent; "
            "ordinary removal already took the bytes back"
        )
    if sidecar.state == "reserved" and expired and gone:
        if sidecar.operation_id in known:
            return "ask", (
                "the lease expired but a journal knows the operation; "
                "recovery finishes the rollback the journal describes"
            )
        return "free", (
            "an expired reservation no journal knows, with no allocation "
            "behind it; a killed creator's abandonment ends here"
        )
    if expired:
        return "ask", (
            "the lease expired; expiry is an ask with a named owner, and "
            "the bytes keep counting"
        )
    return "keep", "the row stands as recorded"


def reconcile(
    pool: Pool,
    *,
    apply: bool = False,
    now: float | None = None,
    known_operation_ids: frozenset[str] = frozenset(),
    backed_evidence: BackedEvidence | None = None,
    lock_timeout: float | None = None,
) -> list[dict[str, object]]:
    """Judge every stranded row from evidence, dry by default.

    Applying frees an expired reservation no journal knows where no
    allocation stands, holder-clean build output at any time without
    an ask, a pending-delete row whose allocation or qgroup came
    back, and a live ledger-only row whose path is provably absent.
    It never deletes unattributed or unnamed bytes, and a live backed
    row whose subvolume went missing pauses until teardown is
    recorded. Unnamed backed qgroups stand in the report as pauses
    with their bytes, and so does every doubt that pauses admission
    — an uncapped named subvolume, a missing top-level qgroup, an
    image that doesn't match its rows — since a report that only
    lists sidecars would call a broken image clean. A row with no
    allocation path isn't a row whose allocation is absent: gate
    rows judge by their run, and every other kind stays an ask.
    Running it twice changes nothing the second
    time, and cleanup admits nothing, so this works at zero free.
    A dry report takes no lock at all, so ``lock_timeout`` only
    bounds the applying run.
    """

    epoch = _epoch(now)

    def judge(sidecars: Sequence[Sidecar]) -> list[tuple[Sidecar, str, str]]:
        return [
            (sidecar, *_judge_row(
                pool, sidecar, epoch, known_operation_ids, backed_evidence
            ))
            for sidecar in sorted(sidecars, key=lambda item: item.name)
        ]

    def unnamed(sidecars: Sequence[Sidecar]) -> list[dict[str, object]]:
        if not pool.backed or backed_evidence is None:
            return []
        claimed = {
            item.subvolume_id for item in sidecars if item.subvolume_id is not None
        } | {5}
        named = {item.name for item in sidecars}
        claimed.update(
            item.subvolume_id
            for item in backed_evidence.subvolumes
            if item.name in named
        )
        rows: list[dict[str, object]] = []
        for qgroup in backed_evidence.qgroups:
            if qgroup.level == 0 and qgroup.subvolume_id not in claimed:
                if qgroup.referenced == 0:
                    continue  # a stale-zero qgroup counts zero
                rows.append({
                    "pool_id": pool.id, "action": "pause", "applied": False,
                    "reservation_id": None, "operation_id": None,
                    "name": f"qgroup {qgroup.label}", "kind": "unnamed",
                    "state": "unnamed",
                    "bytes": max(qgroup.referenced, qgroup.limit or 0),
                    "owner": None, "purpose": None, "allocation_path": None,
                    "reason": (
                        "no top-level subvolume or sidecar names these "
                        "bytes; they count, admissions pause, and recovery "
                        "never deletes unattributed bytes"
                    ),
                })
        return rows

    def doubts(sidecars: Sequence[Sidecar]) -> list[dict[str, object]]:
        # The admission judgment itself, minus the budget and floor:
        # those say the pool is full, not that its evidence is broken.
        judged = _decide(
            pool, sidecars, 0, backed_evidence=backed_evidence, now=epoch
        )
        rows: list[dict[str, object]] = []
        for refusal in judged.refusals:
            code, _detail = _split_refusal(refusal)
            if code in (
                "reservation-budget-exceeded",
                "reservation-host-floor",
                "reservation-never-admissible",
            ):
                continue
            rows.append({
                "pool_id": pool.id, "action": "pause", "applied": False,
                "reservation_id": None, "operation_id": None,
                "name": code, "kind": "admission", "state": "doubt",
                "bytes": 0, "owner": None, "purpose": None,
                "allocation_path": None,
                "reason": refusal.splitlines()[0],
            })
        return rows

    if not apply:
        sidecars = load_pool_sidecars(pool)
        return [
            _reconcile_entry(pool, sidecar, action, reason, False)
            for sidecar, action, reason in judge(sidecars)
        ] + unnamed(sidecars) + doubts(sidecars)
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        extra = unnamed(sidecars) + doubts(sidecars)
        entries: list[dict[str, object]] = []
        for sidecar, action, reason in judge(sidecars):
            applied = action == "free"
            if applied:
                reservations.remove_sidecar(
                    pool.control_dir, sidecar.reservation_id
                )
            entries.append(
                _reconcile_entry(pool, sidecar, action, reason, applied)
            )
        return entries + extra


def record_grandfathered(
    pool: Pool,
    *,
    name: str,
    measured_bytes: int,
    headroom_bytes: int,
    owner: dict[str, object],
    purpose: str,
    operation_id: str,
    allocation_path: Path | str,
    measured_at: float | None = None,
    now: float | None = None,
    kind: str = "lane",
    incarnation_id: str | None = None,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Record one grandfathered row at measured bytes plus headroom.

    Existing lanes don't get pretend reservations at their ceilings,
    since counting ceilings nobody backed would pause admission
    forever. This writes the inventory row even where the pool is
    already over budget, after which new admission refuses by name;
    the row then only shrinks, and its lease runs to the pool's drain
    date. The allocation has to stand at its recorded path, since
    measured bytes for a path that isn't there are a typo or a lane
    somebody already removed. A corrupt ledger still pauses the
    inventory, because recording into a ledger nobody can attribute
    helps nobody.
    """

    epoch = _epoch(now)
    if pool.backed:
        raise _named(
            pool, "reservation-never-admissible",
            "a backed pool takes no grandfathered row; legacy lanes drain "
            "beside the image, never inside it on a promise",
        )
    nbytes = measured_bytes + headroom_bytes
    if (
        isinstance(measured_bytes, bool)
        or isinstance(headroom_bytes, bool)
        or measured_bytes < 0
        or headroom_bytes < 0
        or nbytes < 1
    ):
        raise _named(
            pool, "reservation-never-admissible",
            f"measured {measured_bytes!r} plus headroom "
            f"{headroom_bytes!r} isn't a legacy row of at least one byte",
        )
    allocation, _ceiling, _lease = _request_fields(
        pool, name=name, nbytes=min(nbytes, pool.ceiling_bytes), kind=kind,
        operation_id=operation_id, allocation_path=allocation_path,
        ceiling_bytes=None, lease_seconds=None, override_disk_floor=False,
        reclaimable_build_output=False,
    )
    measured = epoch if measured_at is None else float(measured_at)
    drain = pool.drain_date or ""
    expires = datetime.datetime.combine(
        datetime.date.fromisoformat(drain) + datetime.timedelta(days=1),
        datetime.time.min,
        datetime.timezone.utc,
    ).timestamp()
    legacy: dict[str, object] = {
        "measured_bytes": measured_bytes,
        "measured_at": _iso(measured),
        "headroom_bytes": headroom_bytes,
        "drain_date": drain,
    }
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        standing = _path_state(allocation)
        if standing != "present":
            raise _named(
                pool, "reservation-allocation-unproven",
                f"the legacy allocation at {allocation} is {standing}, "
                f"so {name!r} won't be recorded live at measured bytes "
                "nobody can find; fix the path, or drop a lane ordinary "
                "removal already took back",
                sidecars=sidecars, now=epoch,
            )
        same = next(
            (item for item in sidecars if item.operation_id == operation_id), None
        )
        if same is not None:
            recorded = same.grandfathered or {}
            if (
                same.is_v2
                and same.pool_id == pool.id
                and (same.backing or {}).get("class") == pool.kind
                and same.state == "live"
                and same.name == name
                and same.bytes == nbytes
                and recorded.get("measured_bytes") == measured_bytes
                and recorded.get("headroom_bytes") == headroom_bytes
                and (measured_at is None
                     or recorded.get("measured_at") == legacy["measured_at"])
                and same.owner == owner
                and same.allocation_path == allocation
            ):
                return same
            raise _named(
                pool, "reservation-operation-conflict",
                f"operation {operation_id} already bought "
                f"{_holder_line(same)}",
                sidecars=sidecars, now=epoch,
            )
        taken = next((item for item in sidecars if item.name == name), None)
        if taken is not None:
            raise _named(
                pool, "reservation-already-exists",
                f"{name!r} already has a sidecar: {_holder_line(taken)}",
                sidecars=sidecars, now=epoch,
            )
        doubts = _ledger_doubts(pool, sidecars)
        if doubts:
            judged = _decide(pool, sidecars, 0, now=epoch)
            raise PoolError("\n".join(
                _format_refusal(
                    pool, code, detail, judged.encumbrances,
                    judged.committed_bytes, 0,
                    judged.largest_admissible_bytes, judged.holders,
                )
                for code, detail in doubts
            ))
        sidecar = _sidecar_for(
            pool, name=name, nbytes=nbytes, kind=kind, owner=owner,
            purpose=purpose, operation_id=operation_id,
            incarnation_id=incarnation_id, allocation=allocation,
            ceiling=None, expires=expires, epoch=epoch, state="live",
            grandfathered=legacy,
        )
        _write(pool, sidecar)
        return sidecar


def raise_reservation(
    pool: Pool,
    reservation_id: str,
    to_bytes: int,
    *,
    operation_id: str | None = None,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
    now: float | None = None,
    protected_bytes: int = 0,
    lock_timeout: float | None = None,
) -> Sidecar:
    """Grow a row through admission; the caller moves any qgroup second.

    The sidecar moves first, so a crash on either side over-counts
    instead of under-selling. A grandfathered lane that outgrows its
    row gets a refusal naming the migration route rather than a
    quiet raise. Repeating a raise under its own operation id returns
    the row it already produced.
    """

    epoch = _epoch(now)
    if protected_bytes < 0:
        raise _named(
            pool, "reservation-never-admissible",
            f"protected_bytes {protected_bytes} is negative",
        )
    operation = operation_id or uuid.uuid4().hex
    if _ID_RE.fullmatch(operation) is None:
        raise _named(
            pool, "reservation-sidecar-malformed",
            f"operation_id {operation!r} is not a 32-hex id",
        )
    with _lock(pool, lock_timeout):
        sidecars = load_pool_sidecars(pool)
        current = _one(pool, sidecars, reservation_id)
        for entry in current.raise_history:
            if entry.get("operation_id") == operation:
                if entry.get("to_bytes") == to_bytes and current.bytes >= to_bytes:
                    return current
                raise _named(
                    pool, "reservation-operation-conflict",
                    f"operation {operation} already raised "
                    f"{current.name!r} to {entry.get('to_bytes')}",
                    sidecars=sidecars, now=epoch,
                    backed_evidence=backed_evidence,
                )
        if current.grandfathered is not None:
            raise _named(
                pool, "reservation-grandfathered-growth",
                f"{current.name!r} is a grandfathered legacy row of "
                f"{current.bytes} bytes draining by "
                f"{current.grandfathered.get('drain_date')}, and "
                "grandfathered rows only shrink; growing to "
                f"{to_bytes} needs the migration route instead",
                sidecars=sidecars, requested=max(0, to_bytes - current.bytes),
                now=epoch,
            )
        if current.state == "pending-delete":
            raise _named(
                pool, "reservation-qgroup-pending-return",
                f"{current.name!r} is pending-delete and can't grow",
                sidecars=sidecars, backed_evidence=backed_evidence, now=epoch,
            )
        if to_bytes <= current.bytes:
            raise _named(
                pool, "reservation-never-admissible",
                f"raise to {to_bytes} isn't above the recorded "
                f"{current.bytes}",
                sidecars=sidecars, backed_evidence=backed_evidence, now=epoch,
            )
        ceiling = min(
            pool.ceiling_bytes,
            current.ceiling_bytes
            if current.ceiling_bytes is not None
            else pool.ceiling_bytes,
        )
        if to_bytes > ceiling:
            raise _named(
                pool, "reservation-never-admissible",
                f"{to_bytes} exceeds this reservation's ceiling {ceiling}",
                sidecars=sidecars, requested=to_bytes - current.bytes,
                backed_evidence=backed_evidence, now=epoch,
            )
        free = _free_for(pool, free_bytes)
        decision = _decide(
            pool, sidecars, to_bytes - current.bytes,
            backed_evidence=backed_evidence, free_bytes=free, now=epoch,
            protected_bytes=protected_bytes,
        )
        # A delta can look never-admissible against the single-
        # reservation ceiling only where the row itself already
        # breaks it, which the ceiling check above settled. The
        # budget, floor and doubt refusals are the real judgment.
        refusals = [
            text for text in decision.refusals
            if not text.startswith("reservation-never-admissible:")
            or to_bytes - current.bytes > pool.budget_bytes - pool.fixed_bytes
        ]
        if refusals:
            raise PoolError("\n".join(refusals))
        raised = dataclasses.replace(
            current,
            bytes=to_bytes,
            raise_history=current.raise_history + ({
                "at": _iso(epoch), "from_bytes": current.bytes,
                "to_bytes": to_bytes, "operation_id": operation,
            },),
        )
        _write(pool, raised)
        return raised


def reserve_bundle(
    requests: Sequence[PoolRequest],
    *,
    operation_id: str,
    now: float | None = None,
    lock_timeout: float | None = None,
) -> tuple[Sidecar, ...]:
    """Reserve across pools under one operation, all or nothing.

    Locks go one at a time in canonical pool-id order and no pair is
    ever held together, since a held pair is a deadlock waiting for
    the bundle that orders itself differently. A failure rolls back
    the ``reserved`` rows this attempt created, cheapest first
    because no allocation exists yet; rows a previous attempt of the
    same operation already bought stay, since recovery judges those
    by journal presence rather than by this attempt's luck. The
    sidecars come back in request order. One pool appears at most
    once, because one operation buys one row per ledger.
    ``lock_timeout`` bounds each pool's flock separately, rollback
    included, rather than the bundle whole; a rollback that can't
    get its flock in time leaves the row counted and says so in the
    refusal, exactly as any other rollback failure does.
    """

    if not requests:
        return ()
    ids = [request.pool.id for request in requests]
    repeated = sorted({item for item in ids if ids.count(item) > 1})
    if repeated:
        pool = next(item.pool for item in requests if item.pool.id == repeated[0])
        raise _named(
            pool, "reservation-operation-conflict",
            f"the bundle names pool(s) {', '.join(repeated)} more than "
            "once; one operation buys one row per ledger, so sum that "
            "pool's share into one request",
        )
    created: list[tuple[Pool, Sidecar]] = []
    bought: dict[str, Sidecar] = {}
    try:
        for request in sorted(requests, key=lambda item: item.pool.id):
            sidecar, fresh = _reserve(
                request.pool, name=request.name, nbytes=request.nbytes,
                kind=request.kind, owner=request.owner,
                purpose=request.purpose, operation_id=operation_id,
                incarnation_id=request.incarnation_id,
                allocation_path=request.allocation_path,
                ceiling_bytes=request.ceiling_bytes,
                lease_seconds=request.lease_seconds, now=now,
                backed_evidence=request.backed_evidence,
                free_bytes=request.free_bytes,
                override_disk_floor=request.override_disk_floor,
                protected_bytes=request.protected_bytes,
                reclaimable_build_output=request.reclaimable_build_output,
                lock_timeout=lock_timeout,
            )
            bought[request.pool.id] = sidecar
            if fresh:
                created.append((request.pool, sidecar))
    except BaseException as failure:
        stranded: list[str] = []
        for pool, sidecar in reversed(created):
            try:
                with _lock(pool, lock_timeout):
                    standing = next(
                        (
                            item for item in load_pool_sidecars(pool)
                            if item.reservation_id == sidecar.reservation_id
                        ),
                        None,
                    )
                    if (
                        standing is not None
                        and standing.state == "reserved"
                        and standing.operation_id == operation_id
                    ):
                        reservations.remove_sidecar(
                            pool.control_dir, sidecar.reservation_id
                        )
                    elif standing is not None:
                        stranded.append(
                            f"{pool.id}/{sidecar.name} is {standing.state}"
                        )
            except Exception as exc:  # the original failure stays the story
                stranded.append(f"{pool.id}/{sidecar.name}: {exc}")
        if stranded and isinstance(failure, PoolError):
            raise PoolError(
                f"{failure}\n  bundle rollback left "
                f"{'; '.join(stranded)} counted for reconcile"
            ) from failure
        raise
    return tuple(bought[request.pool.id] for request in requests)


def pool_status(
    pool: Pool,
    *,
    now: float | None = None,
    backed_evidence: BackedEvidence | None = None,
    free_bytes: int | None = None,
) -> dict[str, object]:
    """Read-only status: no lock, no mount, degraded by name.

    The class, budget, every encumbrance, largest admissible,
    holders with leases, pending return, grandfathered rows with
    drain dates, reclaimable bytes and the pool file digest. A
    malformed ledger, missing backed evidence or an expired drain
    date (``disk-pool-drain-expired``) is a named problem here, never
    an empty or healthy pool.
    """

    epoch = _epoch(now)
    problems: list[str] = []
    sidecars: tuple[Sidecar, ...] = ()
    ledger_unreadable = False
    try:
        sidecars = load_pool_sidecars(pool)
    except reservations.ReservationError as exc:
        problems.append(str(exc))
        ledger_unreadable = True
    free = free_bytes
    if not pool.backed and free is None and not problems:
        try:
            free = _measure_free(pool)
        except PoolError as exc:
            problems.append(str(exc))
    judged = _decide(
        pool, sidecars, 0, backed_evidence=backed_evidence,
        free_bytes=free, now=epoch,
    )
    problems.extend(judged.refusals)
    gaps = [note for note in judged.notes if note.startswith("disk-pool-")]
    problems.extend(gaps)
    holders: list[dict[str, object]] = []
    for sidecar in sorted(sidecars, key=lambda item: item.name):
        expiry = _lease_expiry(sidecar)
        holders.append({
            "reservation_id": sidecar.reservation_id,
            "name": sidecar.name,
            "kind": sidecar.kind,
            "state": sidecar.state,
            "bytes": sidecar.bytes,
            "pool_id": sidecar.pool_id,
            "incarnation_id": sidecar.incarnation_id,
            "operation_id": sidecar.operation_id,
            "owner": dict(sidecar.owner) if sidecar.owner else None,
            "lease": dict(sidecar.lease) if sidecar.lease else None,
            "lease_expired": expiry is not None and expiry <= epoch,
            "purpose": sidecar.purpose,
            "allocation_path": sidecar.allocation_path,
            "grandfathered": (
                dict(sidecar.grandfathered) if sidecar.grandfathered else None
            ),
            "disk_floor_override": sidecar.disk_floor_override,
            "reclaimable_build_output": sidecar.reclaimable_build_output,
            "ceiling_bytes": sidecar.ceiling_bytes,
            "line": _holder_line(sidecar),
        })
    return {
        "id": pool.id,
        "pool_id": pool.id,
        "kind": pool.kind,
        "class": pool.kind,
        "backed": pool.backed,
        "control_dir": str(pool.control_dir),
        "budget_bytes": pool.budget_bytes,
        "ceiling_bytes": pool.ceiling_bytes,
        "default_lane_bytes": pool.default_lane_bytes,
        "default_validate_bytes": pool.default_validate_bytes,
        "lease_seconds": pool.lease_seconds,
        "drain_date": pool.drain_date,
        "drain_expired": _drain_expired(pool, epoch),
        "free_path": str(pool.free_path) if pool.free_path else None,
        "free_bytes": free,
        "free_floor_bytes": pool.free_floor_bytes,
        "encumbrances": dict(judged.encumbrances),
        "unmaterialised_bytes": judged.unmaterialised_bytes,
        "committed_bytes": judged.committed_bytes,
        "largest_admissible_bytes": (
            0 if ledger_unreadable else judged.largest_admissible_bytes
        ),
        "reclaimable_bytes": judged.encumbrances["reclaimable_build_output"],
        "reclaimable_build_output_bytes": judged.encumbrances[
            "reclaimable_build_output"
        ],
        "pending_return_bytes": sum(
            item.bytes for item in sidecars if item.state == "pending-delete"
        ),
        "holders": holders,
        "holder_lines": list(judged.holders),
        "pending_return": [
            row for row in holders if row["state"] == "pending-delete"
        ],
        "grandfathered": [
            row for row in holders if row["grandfathered"] is not None
        ],
        "expired_asks": [
            f"reservation-lease-expired: {row['line']}"
            for row in holders
            if row["lease_expired"] and not row["reclaimable_build_output"]
        ],
        "sidecars": [
            reservations.sidecar_to_obj(item)
            for item in sorted(sidecars, key=lambda entry: entry.name)
        ],
        "pool_file": {
            "path": str(pool.source_path), "sha256": pool.source_sha256,
        },
        "pool_file_path": str(pool.source_path),
        "pool_file_sha256": pool.source_sha256,
        "project_roots": [str(item) for item in pool.project_roots],
        "gate_roots": [str(item) for item in pool.gate_roots],
        "gate_classes": dict(pool.gate_classes),
        "notes": list(judged.notes),
        "gaps": gaps,
        "problems": problems,
        "ok": not problems,
    }
