"""Disk-reservation substrate: sidecars, sysfs, admission (#2814 S2).

The image itself is `worktreesimage`'s (identity, loop, extents);
this module is the accounting over it, with no slot lifecycle. A
reservation is a versioned sidecar written before its subvolume may
exist and removed only when its qgroup is gone or reads zero, so a
crash at any point leaves bytes counted, never re-sold. Admission
is one flock and a pure sum; it refuses, never queues (queueing is
#2998's), and never reads missing evidence as zero.

The sum, per the M0 measurements: sidecars at face value as a floor
(more when their qgroup already references or allows more, as a
crash mid-raise leaves), the top-level tree and every unnamed
qgroup at max(referenced, limit), the configured metadata reserve,
and the request. Three M0 hazards are ruled explicitly. A stale
qgroup at zero -- an id no subvolume and no sidecar names, reading
0 -- counts zero and is named in status, because counting its old
limit encumbered the image forever; above zero it counts and
pauses, since sysfs cannot tell it from a nested subvolume, and a
nested subvolume escapes its parent's quota completely. The
top-level ``0/5`` is the one uncapped qgroup allowed: the image
root stays root-owned, so no lane writes it, and it counts at
max(referenced, limit). Any other uncapped, unexpected, unreadable
or inconsistent qgroup pauses admission by name. This is detection,
not prevention: between checks a nested subvolume can fill the
image and neighbours get ENOSPC, while the host stays bounded by
the allocated file.

Lock order: the admission flock is a short leaf lock, last of all.
A caller ensures the mount before it takes wrkslots' mutation locks
(the records lock lives inside ensure and is released there), then
takes the mutation locks it needs, and only then takes admission
for evidence, arithmetic and one sidecar write. The gate nests the
same way, its own admission lock first and the pool's inside it.
Nothing holding the admission lock may call back into wrkslots,
ensure a mount, or take a registry, config or records lock, and
the lock is never held through a checkout, a hook, a kill or a
wait. A lane lifecycle that sketched admission before the mutation
locks would deadlock against the production doors, which charge
inside the locks they already hold because charging any earlier
would leak bytes on every retry round.

Production pools (#3485, ``pooladmission``) write v2 sidecars over
the same ledger. A v2 record keeps every v1 field and adds the pool
it spends from, its owner and lease, the backing class judged at
admission, the pool file that priced it and the grandfathered or override
marks a ledger-only pool needs, so a row admitted as backed can't
later be read as a promise about a pool that changed underneath it.
Exact keys and fail-closed loading stay as v1 has them, and a v2
record in front of a v1 reader refuses by schema rather than being
half-read. Only a live backed row owes a subvolume id here, since a
ledger-only allocation is a path, not a subvolume.
"""

from __future__ import annotations

import contextlib
import dataclasses
import datetime
import fcntl
import json
import os
import re
import stat
import time
import uuid
from collections.abc import Callable, Iterator, Sequence
from pathlib import Path

from wrkslots import slotimage, worktreesimage

SCHEMA = "wrkslots-reservation/v1"
SCHEMA_V2 = "wrkslots-reservation/v2"
SYS_BTRFS = Path("/sys/fs/btrfs")
KINDS = ("lane", "run", "cache")
#: What a v2 row can be, and who can own one. The two lists agree
#: because a gate run, an export or a salvage hold is a reservation
#: in its own right, not a lane in disguise (#3485, shared with the
#: exported-output owner record).
KINDS_V2 = ("lane", "run", "gate", "cache", "outputs", "salvage")
OWNER_KINDS = KINDS_V2
BACKING_CLASSES = ("backed", "ledger-only")
STATES = ("reserved", "live", "pending-delete")
_I64_MAX = 2**63 - 1
_ID_RE = re.compile(r"[0-9a-f]{32}")
_SHA256_RE = re.compile(r"[0-9a-f]{64}")
_NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
_TOP_LEVEL_ID = 5


class ReservationError(worktreesimage.WorktreesImageError):
    """A reservation admission or record could not be proven safe."""


def sidecars_dir(control: Path) -> Path:
    """The directory holding the reservation sidecars under ``control``."""

    return control / "reservations" / "sidecars"


def admission_lock_path(control: Path) -> Path:
    """The admission lock file under ``control``."""

    return control / "reservations" / "locks" / "admission.lock"


@dataclasses.dataclass(frozen=True)
class Sidecar:
    """One reservation record, outside the image.

    A v1 record leaves every field from ``pool_id`` on at its default,
    and a v2 record names its pool, so ``pool_id`` alone tells the two
    apart. Remote is an attribute rather than a second record shape:
    every v2 row carries its pool and incarnation wherever it lives,
    and the refusal names stay the same everywhere.
    """

    reservation_id: str
    name: str
    kind: str
    incarnation_id: str
    operation_id: str
    bytes: int
    state: str
    created_at: str
    subvolume_id: int | None = None
    ceiling_bytes: int | None = None
    raise_history: tuple[dict[str, object], ...] = ()
    pool_id: str | None = None
    owner: dict[str, object] | None = None
    lease: dict[str, object] | None = None
    purpose: str | None = None
    backing: dict[str, object] | None = None
    pool_file: dict[str, object] | None = None
    allocation_path: str | None = None
    grandfathered: dict[str, object] | None = None
    disk_floor_override: bool = False
    reclaimable_build_output: bool = False

    @property
    def is_v2(self) -> bool:
        """Whether this is a production pool record rather than v1."""

        return self.pool_id is not None


@dataclasses.dataclass(frozen=True)
class Qgroup:
    """One sysfs qgroup reading, with ``limit`` None when uncapped."""

    level: int
    subvolume_id: int
    referenced: int
    exclusive: int
    limit: int | None  # None is uncapped (sysfs max_referenced 0)

    @property
    def label(self) -> str:
        """The qgroup's ``level/subvolume_id`` label."""

        return f"{self.level}/{self.subvolume_id}"


@dataclasses.dataclass(frozen=True)
class Subvolume:
    """One top-level subvolume of the reservation image, by name and id."""

    name: str
    subvolume_id: int


@dataclasses.dataclass(frozen=True)
class Snapshot:
    """One sysfs reading: filesystem id, qgroups and block-group allocation."""

    fsid: str
    qgroups: tuple[Qgroup, ...]
    allocation: dict[str, object]


@dataclasses.dataclass(frozen=True)
class Admission:
    """The admission sum for one request, with its refusals and notes."""

    size_bytes: int
    reserve_bytes: int
    requested_bytes: int
    committed_bytes: int
    largest_admissible_bytes: int
    encumbrances: dict[str, int]
    refusals: tuple[str, ...]
    notes: tuple[str, ...]

    @property
    def ok(self) -> bool:
        """Whether the request is admissible, with no refusal."""

        return not self.refusals


def _now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def _positive(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= _I64_MAX


def _nonnegative(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= _I64_MAX


def _one_line(value: object) -> bool:
    """A short, nonempty, single-line label a refusal can quote."""

    return (
        isinstance(value, str)
        and bool(value.strip())
        and len(value) <= 512
        and not any(character in value for character in "\n\r\x00")
    )


def _aware_timestamp(value: object) -> bool:
    if not isinstance(value, str):
        return False
    try:
        return datetime.datetime.fromisoformat(value).tzinfo is not None
    except ValueError:
        return False


def _absolute_path(value: object) -> bool:
    return (
        isinstance(value, str)
        and value.startswith("/")
        and "\x00" not in value
        and "\n" not in value
    )


_SIDECAR_KEYS = {
    "schema", "reservation_id", "name", "kind", "incarnation_id",
    "operation_id", "bytes", "state", "created_at", "subvolume_id",
    "ceiling_bytes", "raise_history",
}
_V2_KEYS = {
    "pool_id", "owner", "lease", "purpose", "backing", "pool_file",
    "allocation_path", "grandfathered", "disk_floor_override",
    "reclaimable_build_output",
}
_SIDECAR_KEYS_V2 = _SIDECAR_KEYS | _V2_KEYS


def sidecar_to_obj(sidecar: Sidecar) -> dict[str, object]:
    """One sidecar as its versioned JSON mapping."""

    record: dict[str, object] = {
        "schema": SCHEMA_V2 if sidecar.is_v2 else SCHEMA,
        "reservation_id": sidecar.reservation_id,
        "name": sidecar.name,
        "kind": sidecar.kind,
        "incarnation_id": sidecar.incarnation_id,
        "operation_id": sidecar.operation_id,
        "bytes": sidecar.bytes,
        "state": sidecar.state,
        "created_at": sidecar.created_at,
        "subvolume_id": sidecar.subvolume_id,
        "ceiling_bytes": sidecar.ceiling_bytes,
        "raise_history": [dict(entry) for entry in sidecar.raise_history],
    }
    if not sidecar.is_v2:
        if any(
            getattr(sidecar, key)
            for key in (
                "owner", "lease", "purpose", "backing", "pool_file",
                "allocation_path", "grandfathered", "disk_floor_override",
                "reclaimable_build_output",
            )
        ):
            raise ReservationError(
                "reservation-sidecar-malformed: a sidecar with pool fields "
                "must name its pool_id"
            )
        return record
    record.update(
        {
            "pool_id": sidecar.pool_id,
            "owner": dict(sidecar.owner) if sidecar.owner is not None else None,
            "lease": dict(sidecar.lease) if sidecar.lease is not None else None,
            "purpose": sidecar.purpose,
            "backing": dict(sidecar.backing) if sidecar.backing is not None else None,
            "pool_file": (
                dict(sidecar.pool_file) if sidecar.pool_file is not None else None
            ),
            "allocation_path": sidecar.allocation_path,
            "grandfathered": (
                dict(sidecar.grandfathered)
                if sidecar.grandfathered is not None
                else None
            ),
            "disk_floor_override": sidecar.disk_floor_override,
            "reclaimable_build_output": sidecar.reclaimable_build_output,
        }
    )
    return record


def _refuser(label: str) -> Callable[[str], ReservationError]:
    def refuse(why: str) -> ReservationError:
        return ReservationError(f"reservation-sidecar-malformed: {label}: {why}")

    return refuse


def _core_sidecar(
    value: object,
    refuse: Callable[[str], ReservationError],
    kinds: tuple[str, ...],
    live_needs_subvolume: bool,
) -> Sidecar:
    """The fields both versions share, judged exactly once."""

    if not isinstance(value, dict):  # the caller already checked the keys
        raise refuse("not a mapping")
    for key in ("reservation_id", "incarnation_id", "operation_id"):
        if not isinstance(value[key], str) or _ID_RE.fullmatch(value[key]) is None:
            raise refuse(f"{key} is not a 32-hex id")
    name = value["name"]
    if not isinstance(name, str) or _NAME_RE.fullmatch(name) is None:
        raise refuse(f"name {name!r} is not a plain subvolume name")
    if value["kind"] not in kinds or value["state"] not in STATES:
        raise refuse(f"kind/state are {value['kind']!r}/{value['state']!r}")
    if not _positive(value["bytes"]):
        raise refuse("bytes must be a positive i64 integer")
    ceiling = value["ceiling_bytes"]
    if ceiling is not None and (not _positive(ceiling) or ceiling < value["bytes"]):
        raise refuse("ceiling_bytes must be null or an integer at least bytes")
    subvolume_id = value["subvolume_id"]
    if subvolume_id is not None and (
        not isinstance(subvolume_id, int)
        or isinstance(subvolume_id, bool)
        or subvolume_id < 256
    ):
        raise refuse("subvolume_id must be null or a subvolume id of at least 256")
    if live_needs_subvolume and value["state"] == "live" and subvolume_id is None:
        raise refuse("a live reservation names its subvolume id")
    created = value["created_at"]
    if not isinstance(created, str):
        raise refuse("created_at is not a timestamp")
    try:
        datetime.datetime.fromisoformat(created)
    except ValueError:
        raise refuse("created_at is not a timestamp") from None
    history = value["raise_history"]
    if not isinstance(history, list):
        raise refuse("raise_history is not a list")
    entries: list[dict[str, object]] = []
    for entry in history:
        if (
            not isinstance(entry, dict)
            or set(entry) != {"at", "from_bytes", "to_bytes", "operation_id"}
            or not _positive(entry["from_bytes"])
            or not _positive(entry["to_bytes"])
            or entry["to_bytes"] <= entry["from_bytes"]
            or not isinstance(entry["at"], str)
            or not isinstance(entry["operation_id"], str)
            or _ID_RE.fullmatch(entry["operation_id"]) is None
        ):
            raise refuse(f"raise_history entry {entry!r} is not a raise")
        entries.append(dict(entry))
    return Sidecar(
        reservation_id=str(value["reservation_id"]),
        name=name,
        kind=str(value["kind"]),
        incarnation_id=str(value["incarnation_id"]),
        operation_id=str(value["operation_id"]),
        bytes=int(value["bytes"]),
        state=str(value["state"]),
        created_at=created,
        subvolume_id=subvolume_id,
        ceiling_bytes=ceiling,
        raise_history=tuple(entries),
    )


def sidecar_v1_from_obj(value: object, label: str = "reservation sidecar") -> Sidecar:
    """Validate a v1 sidecar exactly as the v1 reader always did.

    This is the old reader, kept under its own name: a v2 record
    refuses here by keys and schema rather than being half-read,
    which is what makes the build-before-key deploy order safe.
    """

    refuse = _refuser(label)
    if not isinstance(value, dict) or set(value) != _SIDECAR_KEYS:
        raise refuse("not a mapping with exactly the v1 keys")
    if value["schema"] != SCHEMA:
        raise refuse(f"schema is {value['schema']!r}, not {SCHEMA}")
    return _core_sidecar(value, refuse, KINDS, live_needs_subvolume=True)


def _owner_from_obj(
    value: object, refuse: Callable[[str], ReservationError]
) -> dict[str, object]:
    """The exact-key owner record a refusal names the holder from."""

    if not isinstance(value, dict) or set(value) != {
        "kind", "identity", "registry", "agent", "slot", "run_id"
    }:
        raise refuse("owner is not a mapping with exactly the owner keys")
    if value["kind"] not in OWNER_KINDS:
        raise refuse(f"owner kind is {value['kind']!r}")
    for key in ("identity", "registry"):
        if not _one_line(value[key]):
            raise refuse(f"owner {key} is not a short single-line name")
    for key in ("agent", "slot", "run_id"):
        if value[key] is not None and not _one_line(value[key]):
            raise refuse(f"owner {key} is neither null nor a short single-line name")
    return dict(value)


def _backing_from_obj(
    value: object, refuse: Callable[[str], ReservationError]
) -> dict[str, object]:
    """The class judged at admission, with its image identity."""

    if not isinstance(value, dict) or set(value) != {"class", "image_identity"}:
        raise refuse("backing is not a mapping with exactly class and image_identity")
    if value["class"] not in BACKING_CLASSES:
        raise refuse(f"backing class is {value['class']!r}")
    identity = value["image_identity"]
    if value["class"] == "backed" and not _one_line(identity):
        raise refuse("a backed row names the image that backs it")
    if value["class"] == "ledger-only" and identity is not None:
        raise refuse("a ledger-only row has no image identity to claim")
    return dict(value)


def sidecar_v2_from_obj(value: object, label: str = "reservation sidecar") -> Sidecar:
    """Validate a production pool sidecar exactly (#3485).

    The backing class is judged first, since it decides whether a
    live row owes a subvolume id. Contradictions refuse here rather
    than in arithmetic: a backed row can't be grandfathered,
    overridden or holder-clean build output, and a grandfathered row
    is its measured bytes plus its headroom, to the byte.
    """

    refuse = _refuser(label)
    if not isinstance(value, dict) or set(value) != _SIDECAR_KEYS_V2:
        raise refuse("not a mapping with exactly the v2 keys")
    if value["schema"] != SCHEMA_V2:
        raise refuse(f"schema is {value['schema']!r}, not {SCHEMA_V2}")
    backing = _backing_from_obj(value["backing"], refuse)
    backed = backing["class"] == "backed"
    core = _core_sidecar(value, refuse, KINDS_V2, live_needs_subvolume=backed)
    if not backed and core.subvolume_id is not None:
        raise refuse("a ledger-only row names a path, not a subvolume id")
    pool_id = value["pool_id"]
    if not isinstance(pool_id, str) or _NAME_RE.fullmatch(pool_id) is None:
        raise refuse(f"pool_id {pool_id!r} is not a plain pool name")
    owner = _owner_from_obj(value["owner"], refuse)
    lease = value["lease"]
    if (
        not isinstance(lease, dict)
        or set(lease) != {"expires_at", "renewal"}
        or not _aware_timestamp(lease["expires_at"])
        or not _one_line(lease["renewal"])
    ):
        raise refuse("lease is not an aware expires_at with a renewal rule")
    if not _one_line(value["purpose"]):
        raise refuse("purpose is not one line naming the work")
    pool_file = value["pool_file"]
    if (
        not isinstance(pool_file, dict)
        or set(pool_file) != {"path", "sha256"}
        or not _absolute_path(pool_file["path"])
        or not isinstance(pool_file["sha256"], str)
        or _SHA256_RE.fullmatch(pool_file["sha256"]) is None
    ):
        raise refuse("pool_file is not an absolute path with a sha256 digest")
    allocation_path = value["allocation_path"]
    if allocation_path is not None and not _absolute_path(allocation_path):
        raise refuse("allocation_path is neither null nor an absolute path")
    for key in ("disk_floor_override", "reclaimable_build_output"):
        if not isinstance(value[key], bool):
            raise refuse(f"{key} is not a boolean")
    grandfathered = value["grandfathered"]
    if grandfathered is not None:
        if (
            not isinstance(grandfathered, dict)
            or set(grandfathered) != {
                "measured_bytes", "measured_at", "headroom_bytes", "drain_date"
            }
            or not _nonnegative(grandfathered["measured_bytes"])
            or not _nonnegative(grandfathered["headroom_bytes"])
            or not _aware_timestamp(grandfathered["measured_at"])
        ):
            raise refuse("grandfathered is not a measured legacy row")
        drain = grandfathered["drain_date"]
        try:
            canonical = (
                isinstance(drain, str)
                and datetime.date.fromisoformat(drain).isoformat() == drain
            )
        except ValueError:
            canonical = False
        if not canonical:
            raise refuse("grandfathered drain_date is not a YYYY-MM-DD date")
        if (
            grandfathered["measured_bytes"] + grandfathered["headroom_bytes"]
            != core.bytes
        ):
            raise refuse(
                "a grandfathered row is its measured bytes plus its headroom, "
                "to the byte"
            )
    legacy = grandfathered is not None
    if backed and (legacy or value["disk_floor_override"]
                   or value["reclaimable_build_output"]):
        raise refuse(
            "a backed row is never grandfathered, overridden or holder-clean "
            "build output; backing is the proof"
        )
    if legacy and value["reclaimable_build_output"]:
        raise refuse(
            "a grandfathered row drains on its date; it isn't also "
            "holder-clean build output"
        )
    return dataclasses.replace(
        core,
        pool_id=pool_id,
        owner=owner,
        lease=dict(lease),
        purpose=str(value["purpose"]),
        backing=backing,
        pool_file=dict(pool_file),
        allocation_path=allocation_path,
        grandfathered=dict(grandfathered) if legacy else None,
        disk_floor_override=bool(value["disk_floor_override"]),
        reclaimable_build_output=bool(value["reclaimable_build_output"]),
    )


def sidecar_from_obj(value: object, label: str = "reservation sidecar") -> Sidecar:
    """Validate one sidecar exactly; unreadable state is never none."""

    if isinstance(value, dict) and value.get("schema") == SCHEMA_V2:
        return sidecar_v2_from_obj(value, label)
    return sidecar_v1_from_obj(value, label)


def load_sidecars(control: Path) -> tuple[Sidecar, ...]:
    """Every sidecar; only a missing directory is absence."""

    directory = sidecars_dir(control)
    try:
        info = os.lstat(directory)
    except FileNotFoundError:
        return ()
    except OSError as exc:
        raise ReservationError(
            f"reservation-sidecar-malformed: {directory} cannot be read: {exc}"
        ) from exc
    if not stat.S_ISDIR(info.st_mode):
        raise ReservationError(
            f"reservation-sidecar-malformed: {directory} is not a directory"
        )
    try:
        paths = sorted(directory.iterdir())
    except OSError as exc:
        # Unreadable (or vanished mid-read) is never absence: status
        # names it and admission pauses, neither gets a traceback.
        raise ReservationError(
            f"reservation-sidecar-malformed: {directory} cannot be read: {exc}"
        ) from exc
    found: list[Sidecar] = []
    for path in paths:
        if path.name.startswith(".tmp-"):
            continue  # a writer's torn temp; the rename is the record
        try:
            # O_NONBLOCK so a FIFO reaches the regular-file check
            # below instead of hanging every admission and status.
            descriptor = os.open(
                path,
                os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK,
            )
            with os.fdopen(descriptor, "r", encoding="utf-8") as handle:
                if not stat.S_ISREG(os.fstat(handle.fileno()).st_mode):
                    raise ReservationError(
                        f"reservation-sidecar-malformed: {path} is not a regular file"
                    )
                value = json.loads(handle.read())
        except ReservationError:
            raise
        except (OSError, ValueError) as exc:
            raise ReservationError(
                f"reservation-sidecar-malformed: {path} cannot be read: {exc}"
            ) from exc
        sidecar = sidecar_from_obj(value, str(path))
        if path.name != f"{sidecar.reservation_id}.json":
            raise ReservationError(
                f"reservation-sidecar-malformed: {path} names reservation "
                f"{sidecar.reservation_id}"
            )
        found.append(sidecar)
    names = [sidecar.name for sidecar in found]
    if len(set(names)) != len(names):
        raise ReservationError(
            "reservation-sidecar-malformed: several sidecars name one subvolume"
        )
    return tuple(found)


def _write_sidecar(control: Path, sidecar: Sidecar) -> None:
    """Durable atomic sidecar write; the caller holds the lock."""

    sidecar_from_obj(sidecar_to_obj(sidecar))
    directory = sidecars_dir(control)
    path = directory / f"{sidecar.reservation_id}.json"
    temporary = directory / f".tmp-{os.getpid()}-{uuid.uuid4().hex}"
    try:
        directory.mkdir(parents=True, exist_ok=True)
        descriptor = os.open(
            temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o644
        )
        try:
            with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
                handle.write(json.dumps(sidecar_to_obj(sidecar), indent=2, sort_keys=True) + "\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, path)
        except BaseException:
            with contextlib.suppress(OSError):
                temporary.unlink(missing_ok=True)
            raise
        _fsync_dir(directory)
    except OSError as exc:
        # A full host is exactly when admission gets asked, so it
        # arrives as a named refusal rather than a traceback. The
        # rename is the record, and a write that didn't reach it
        # sold nothing; one that failed only at the directory fsync
        # left a sidecar the next read will count.
        raise ReservationError(
            f"reservation-sidecar-write-failed: {path} couldn't be "
            f"written durably ({exc}); admission pauses until the "
            "control directory takes writes again"
        ) from exc


def write_sidecar(control: Path, sidecar: Sidecar) -> None:
    """Durably write one sidecar; the caller holds the admission lock.

    The pool ledger (#3485) judges its own transitions under the same
    flock, so it needs the record write without the image evidence
    the substrate's verbs gather around it. The record is validated
    exactly before anything reaches disk either way.
    """

    _write_sidecar(control, sidecar)


def remove_sidecar(control: Path, reservation_id: str) -> None:
    """Durably remove one sidecar; the caller holds the admission lock."""

    if _ID_RE.fullmatch(reservation_id) is None:
        raise ReservationError(
            f"reservation-sidecar-malformed: {reservation_id!r} is not a "
            "32-hex reservation id"
        )
    path = sidecars_dir(control) / f"{reservation_id}.json"
    try:
        path.unlink()
        _fsync_dir(sidecars_dir(control))
    except OSError as exc:
        raise ReservationError(
            f"reservation-sidecar-write-failed: {path} couldn't be "
            f"removed durably ({exc}); its bytes keep counting until "
            "the control directory takes writes again"
        ) from exc


def _fsync_dir(directory: Path) -> None:
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


@contextlib.contextmanager
def admission_lock(control: Path, *, timeout: float = 120.0) -> Iterator[None]:
    """The one flock serialising create, raise and release."""

    path = admission_lock_path(control)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
            0o600,
        )
        regular = stat.S_ISREG(os.fstat(descriptor).st_mode)
    except OSError as exc:
        raise ReservationError(
            f"reservation-admission-lock-unavailable: {path} couldn't "
            f"be opened ({exc}); admission pauses until the control "
            "directory takes writes again"
        ) from exc
    if not regular:
        os.close(descriptor)
        raise ReservationError(
            f"reservation-sidecar-malformed: admission lock {path} "
            "is not a regular file"
        )
    held = worktreesimage._flock_records_until(descriptor, time.monotonic() + timeout)
    if held is None:
        os.close(descriptor)
        raise ReservationError(
            f"reservation-admission-lock-busy: {path} was not free within "
            f"{timeout:g}s; another wrkslots command holds it; retry after it exits"
        )
    try:
        yield
    finally:
        fcntl.flock(held, fcntl.LOCK_UN)
        os.close(held)
        if held != descriptor:
            os.close(descriptor)


def _sysfs_int(path: Path) -> int:
    try:
        value = int(path.read_text(encoding="utf-8").strip())
    except (OSError, ValueError) as exc:
        raise ReservationError(
            f"reservation-qgroup-unreadable: {path} cannot be read: {exc}"
        ) from exc
    if value < 0:
        raise ReservationError(f"reservation-qgroup-unreadable: {path} reads {value}")
    return value


def sysfs_snapshot(device: str) -> Snapshot:
    """Qgroups and block groups from sysfs, unprivileged, fail closed.

    The filesystem is the one whose ``devices/`` names the mount's
    loop device, exactly one. Quotas off, inconsistent, not simple,
    a missing field or a directory this code cannot name all refuse
    rather than read as an empty image. Allocation is report-only:
    unreadable block groups read null there, never arithmetic.
    """

    name = os.path.basename(device)
    try:
        candidates = [
            entry
            for entry in sorted(SYS_BTRFS.iterdir())
            if entry.name != "features" and (entry / "devices" / name).exists()
        ]
    except OSError as exc:
        raise ReservationError(
            f"reservation-qgroup-unreadable: {SYS_BTRFS} cannot be read: {exc}"
        ) from exc
    if len(candidates) != 1:
        raise ReservationError(
            f"reservation-qgroup-unreadable: {len(candidates)} btrfs sysfs "
            f"filesystems name device {name!r}, expected exactly one"
        )
    sysfs = candidates[0]
    qgroups_dir = sysfs / "qgroups"
    if _sysfs_int(qgroups_dir / "enabled") != 1 or _sysfs_int(
        qgroups_dir / "inconsistent"
    ) != 0:
        raise ReservationError(
            "reservation-qgroup-unreadable: quotas are off or inconsistent "
            f"in {qgroups_dir}; admissions pause"
        )
    try:
        mode = (qgroups_dir / "mode").read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ReservationError(
            f"reservation-qgroup-unreadable: quota mode cannot be read: {exc}"
        ) from exc
    if mode != "squota":
        raise ReservationError(
            f"reservation-image-quota-mode: sysfs quota mode is {mode!r}, "
            "not simple; refusing"
        )
    qgroups: list[Qgroup] = []
    for entry in sorted(qgroups_dir.iterdir()):
        if not entry.is_dir():
            continue  # enabled/inconsistent/mode and their kin
        match = re.fullmatch(r"(\d+)_(\d+)", entry.name)
        if match is None:
            raise ReservationError(
                f"reservation-qgroup-unreadable: {entry} is not a qgroup this "
                "code can name; admissions pause"
            )
        limit = _sysfs_int(entry / "max_referenced")
        qgroups.append(
            Qgroup(
                level=int(match.group(1)),
                subvolume_id=int(match.group(2)),
                referenced=_sysfs_int(entry / "referenced"),
                exclusive=_sysfs_int(entry / "exclusive"),
                limit=limit or None,
            )
        )
    allocation: dict[str, object] = {}
    for kind in ("data", "metadata", "system"):
        row: dict[str, object] = {}
        for key in ("total_bytes", "bytes_used"):
            try:
                row[key] = int(
                    (sysfs / "allocation" / kind / key)
                    .read_text(encoding="utf-8")
                    .strip()
                )
            except (OSError, ValueError):
                row[key] = None
        allocation[kind] = row
    # Numeric order: sysfs names sort "0_256" before "0_5".
    qgroups.sort(key=lambda qgroup: (qgroup.level, qgroup.subvolume_id))
    return Snapshot(sysfs.name, tuple(qgroups), allocation)


def subvolume_inventory(mount_dir: Path) -> tuple[tuple[Subvolume, ...], tuple[str, ...]]:
    """Top-level subvolumes by readdir, inode 256 and rootid.

    Bounded by the image root, never a tree walk. A nested
    subvolume is invisible here by construction and surfaces in the
    sum as a qgroup no top-level subvolume names. Plain entries,
    symlinks and unreadable rootids are named problems.
    """

    found: list[Subvolume] = []
    problems: list[str] = []
    try:
        entries = sorted(mount_dir.iterdir(), key=lambda path: path.name)
    except OSError as exc:
        return (), (f"reservation-qgroup-unreadable: {mount_dir} cannot be listed: {exc}",)
    for path in entries:
        try:
            info = os.lstat(path)
        except OSError as exc:
            problems.append(f"reservation-qgroup-unreadable: {path} cannot be stat-ed: {exc}")
            continue
        if not stat.S_ISDIR(info.st_mode) or info.st_ino != 256:
            problems.append(
                f"reservation-unexpected-subvolume: top-level {path.name!r} is "
                "not a subvolume; the image root holds reservations only"
            )
            continue
        try:
            rootid = worktreesimage._run(
                ["btrfs", "inspect-internal", "rootid", str(path)], timeout=30.0
            ).stdout.strip()
        except (worktreesimage.WorktreesImageError, slotimage.AdminToolMissing) as exc:
            problems.append(f"reservation-qgroup-unreadable: rootid of {path}: {exc}")
            continue
        if not rootid.isdigit() or int(rootid) < 256:
            problems.append(
                f"reservation-qgroup-unreadable: rootid of {path} reads {rootid!r}"
            )
            continue
        found.append(Subvolume(path.name, int(rootid)))
    return tuple(found), tuple(problems)


def admission_decision(
    settings: worktreesimage.ReservationImageSettings,
    sidecars: Sequence[Sidecar],
    qgroups: Sequence[Qgroup],
    subvolumes: Sequence[Subvolume],
    requested_bytes: int = 0,
    *,
    problems: Sequence[str] = (),
) -> Admission:
    """The pure sum and every pause, judged before any byte is sold."""

    refusals: list[str] = list(problems)
    notes: list[str] = []
    encumbrances = {
        "live": 0, "reserved": 0, "pending_delete": 0,
        "top_level": 0, "unnamed": 0, "stale_zero": 0,
    }
    by_id: dict[int, Qgroup] = {}
    for qgroup in qgroups:
        if qgroup.level != 0:
            refusals.append(
                f"reservation-qgroup-unexpected: qgroup {qgroup.label} is not "
                "level 0; simple-quota reservations are level-0 only"
            )
        elif qgroup.subvolume_id in by_id:
            refusals.append(
                f"reservation-qgroup-unreadable: qgroup {qgroup.label} repeats"
            )
        else:
            by_id[qgroup.subvolume_id] = qgroup
    sub_by_name: dict[str, Subvolume] = {}
    for subvolume in subvolumes:
        if subvolume.name in sub_by_name or any(
            other.subvolume_id == subvolume.subvolume_id
            for other in sub_by_name.values()
        ):
            refusals.append(
                "reservation-qgroup-unreadable: subvolume inventory repeats "
                f"{subvolume.name!r} or id {subvolume.subvolume_id}"
            )
        sub_by_name[subvolume.name] = subvolume
    top = by_id.pop(_TOP_LEVEL_ID, None)
    if top is None:
        refusals.append("reservation-qgroup-unreadable: no top-level qgroup 0/5")
    else:
        # Root-owned root, so uncapped is allowed here and nowhere
        # else; it still counts at max(referenced, limit).
        encumbrances["top_level"] = max(top.referenced, top.limit or 0)
    claimed: set[int] = set()
    named: set[str] = set()
    for sidecar in sidecars:
        if sidecar.name in named:
            refusals.append(
                f"reservation-sidecar-malformed: several sidecars name {sidecar.name!r}"
            )
        named.add(sidecar.name)
        subvolume_or_none = sub_by_name.get(sidecar.name)
        if (
            subvolume_or_none is not None
            and sidecar.subvolume_id is not None
            and subvolume_or_none.subvolume_id != sidecar.subvolume_id
        ):
            refusals.append(
                f"reservation-unexpected-subvolume: {sidecar.name!r} is subvolume "
                f"{subvolume_or_none.subvolume_id}, its sidecar records "
                f"{sidecar.subvolume_id}"
            )
        if sidecar.state == "live" and subvolume_or_none is None:
            refusals.append(
                f"reservation-unexpected-subvolume: live reservation "
                f"{sidecar.name!r} has no top-level subvolume; it counts and "
                "admissions pause until its teardown is recorded"
            )
        qgroup_id = (
            subvolume_or_none.subvolume_id
            if subvolume_or_none is not None
            else sidecar.subvolume_id
        )
        qgroup_or_none = by_id.get(qgroup_id) if qgroup_id is not None else None
        if subvolume_or_none is not None and qgroup_or_none is None:
            refusals.append(
                f"reservation-qgroup-unreadable: subvolume {sidecar.name!r} "
                f"({qgroup_id}) has no qgroup"
            )
        if subvolume_or_none is not None and qgroup_or_none is not None and qgroup_or_none.limit is None:
            refusals.append(
                f"reservation-qgroup-uncapped: {sidecar.name!r} "
                f"({qgroup_or_none.label}) has no level-0 limit; admissions pause"
            )
        if qgroup_or_none is not None:
            claimed.add(qgroup_or_none.subvolume_id)
        key = {"live": "live", "reserved": "reserved"}.get(
            sidecar.state, "pending_delete"
        )
        encumbrances[key] += max(
            sidecar.bytes,
            qgroup_or_none.referenced if qgroup_or_none else 0,
            (qgroup_or_none.limit or 0) if qgroup_or_none else 0,
        )
    for subvolume in subvolumes:
        if subvolume.name in named:
            continue
        unnamed_qgroup = by_id.get(subvolume.subvolume_id)
        refusals.append(
            f"reservation-unexpected-subvolume: top-level {subvolume.name!r} "
            f"({subvolume.subvolume_id}) has no sidecar; it counts and "
            "admissions pause"
        )
        if unnamed_qgroup is None:
            refusals.append(
                f"reservation-qgroup-unreadable: subvolume {subvolume.name!r} "
                "has no qgroup"
            )
            continue
        claimed.add(unnamed_qgroup.subvolume_id)
        if unnamed_qgroup.limit is None:
            refusals.append(
                f"reservation-qgroup-uncapped: {subvolume.name!r} "
                f"({unnamed_qgroup.label}) has no level-0 limit"
            )
        encumbrances["unnamed"] += max(unnamed_qgroup.referenced, unnamed_qgroup.limit or 0)
    for subvolume_id, qgroup in sorted(by_id.items()):
        if subvolume_id in claimed:
            continue
        if qgroup.referenced == 0:
            notes.append(
                f"stale-zero qgroup {qgroup.label} (old limit {qgroup.limit}) "
                "counts zero"
            )
            continue
        encumbrances["unnamed"] += max(qgroup.referenced, qgroup.limit or 0)
        refusals.append(
            f"reservation-unexpected-subvolume: qgroup {qgroup.label} "
            f"references {qgroup.referenced} bytes and no top-level subvolume "
            "or sidecar names it -- a nested subvolume or a stale qgroup "
            "above zero; it counts at max(referenced, limit) and admissions pause"
        )
        if qgroup.limit is None:
            refusals.append(
                f"reservation-qgroup-uncapped: qgroup {qgroup.label} has no limit"
            )
    committed = settings.metadata_reserve_bytes + sum(encumbrances.values())
    largest = 0 if refusals else max(0, settings.size_bytes - committed)
    if requested_bytes < 0 or (
        requested_bytes and requested_bytes > settings.size_bytes - settings.metadata_reserve_bytes
    ):
        refusals.append(
            f"reservation-never-admissible: {requested_bytes} bytes cannot fit "
            f"size_bytes {settings.size_bytes} minus metadata reserve "
            f"{settings.metadata_reserve_bytes}, even in an empty image"
        )
    elif requested_bytes and committed + requested_bytes > settings.size_bytes:
        refusals.append(
            "reservation-budget-exceeded: "
            f"size_bytes={settings.size_bytes} reserve={settings.metadata_reserve_bytes} "
            + " ".join(f"{key}={value}" for key, value in encumbrances.items())
            + f" requested={requested_bytes} largest_admissible={largest}; "
            "quotas are referenced, post-compression bytes; remedy: retire a "
            "reservation or grow the image by an owner decision"
        )
    return Admission(
        settings.size_bytes, settings.metadata_reserve_bytes, requested_bytes,
        committed, largest, encumbrances, tuple(refusals), tuple(notes),
    )


def _mount_entry(control: Path) -> slotimage.MountEntry | str | None:
    """Status's mount entry: one, a named stack, or none.

    Table order is not stacking evidence, so a stack is a problem
    string, never whichever layer came last. Writers use
    :func:`worktreesimage.proven_reservation_mount` instead.
    """

    mount_dir = worktreesimage.reservation_image_mount_dir(control)
    standing = [
        candidate
        for candidate in worktreesimage.host_mount_table()
        if candidate.mount_point == mount_dir
    ]
    if len(standing) > 1:
        return (
            f"reservation-image-identity-mismatch: {len(standing)} mounts "
            f"stacked at {mount_dir}; refusing to guess which is on top"
        )
    return standing[0] if standing else None


def _evidence(
    root: Path, control: Path, settings: worktreesimage.ReservationImageSettings
) -> tuple[Snapshot, tuple[Subvolume, ...], tuple[str, ...]]:
    """Writer evidence: the full mount proof, then sysfs and root."""

    entry = worktreesimage.proven_reservation_mount(root, control, settings)
    if isinstance(entry, str):
        raise ReservationError(entry)
    snapshot = sysfs_snapshot(entry.source)
    subvolumes, problems = subvolume_inventory(entry.mount_point)
    return snapshot, subvolumes, problems


def _decide(
    root: Path,
    control: Path,
    settings: worktreesimage.ReservationImageSettings,
    requested: int,
) -> tuple[tuple[Sidecar, ...], Admission]:
    snapshot, subvolumes, problems = _evidence(root, control, settings)
    sidecars = load_sidecars(control)
    return sidecars, admission_decision(
        settings, sidecars, snapshot.qgroups, subvolumes, requested,
        problems=problems,
    )


def reserve_sidecar(
    root: Path,
    control: Path,
    settings: worktreesimage.ReservationImageSettings,
    *,
    name: str,
    reservation_bytes: int,
    kind: str = "lane",
    incarnation_id: str | None = None,
    operation_id: str | None = None,
    ceiling_bytes: int | None = None,
) -> Sidecar:
    """Admit and durably reserve bytes, before any subvolume exists."""

    sidecar = Sidecar(
        reservation_id=uuid.uuid4().hex,
        name=name,
        kind=kind,
        incarnation_id=incarnation_id or uuid.uuid4().hex,
        operation_id=operation_id or uuid.uuid4().hex,
        bytes=reservation_bytes,
        state="reserved",
        created_at=_now(),
        ceiling_bytes=ceiling_bytes,
    )
    sidecar_from_obj(sidecar_to_obj(sidecar))
    worktreesimage.ensure_reservation_image_mounted(root, control, settings)
    with admission_lock(control):
        sidecars, decision = _decide(root, control, settings, reservation_bytes)
        if any(sidecar.name == name for sidecar in sidecars):
            raise ReservationError(
                f"reservation-already-exists: {name!r} already has a sidecar"
            )
        if decision.refusals:
            raise ReservationError("; ".join(decision.refusals))
        _write_sidecar(control, sidecar)
        return sidecar


def raise_sidecar(
    root: Path,
    control: Path,
    settings: worktreesimage.ReservationImageSettings,
    reservation_id: str,
    to_bytes: int,
    *,
    operation_id: str | None = None,
) -> Sidecar:
    """Raise face value through admission; the caller raises the qgroup.

    The sidecar moves first, so a crash before ``qgroup limit``
    over-counts, and the sum's max(face, limit) covers the reverse.
    """

    worktreesimage.ensure_reservation_image_mounted(root, control, settings)
    with admission_lock(control):
        current = _one(control, reservation_id)
        if to_bytes <= current.bytes:
            raise ReservationError(
                f"reservation-never-admissible: raise to {to_bytes} is not "
                f"above the recorded {current.bytes}"
            )
        if current.ceiling_bytes is not None and to_bytes > current.ceiling_bytes:
            raise ReservationError(
                f"reservation-never-admissible: {to_bytes} exceeds this "
                f"reservation's ceiling {current.ceiling_bytes}"
            )
        _sidecars, decision = _decide(
            root, control, settings, to_bytes - current.bytes
        )
        if decision.refusals:
            raise ReservationError("; ".join(decision.refusals))
        raised = dataclasses.replace(
            current,
            bytes=to_bytes,
            raise_history=current.raise_history + ({
                "at": _now(), "from_bytes": current.bytes,
                "to_bytes": to_bytes,
                "operation_id": operation_id or uuid.uuid4().hex,
            },),
        )
        _write_sidecar(control, raised)
        return raised


def _one(control: Path, reservation_id: str) -> Sidecar:
    for sidecar in load_sidecars(control):
        if sidecar.reservation_id == reservation_id:
            return sidecar
    raise ReservationError(f"reservation-sidecar-missing: {reservation_id}")


_TRANSITIONS = {
    "reserved": {"reserved", "live", "pending-delete"},
    "live": {"live", "pending-delete"},
    "pending-delete": {"pending-delete"},
}


def update_sidecar(control: Path, updated: Sidecar) -> Sidecar:
    """Record state/subvolume id only; identity and bytes are fixed."""

    with admission_lock(control):
        current = _one(control, updated.reservation_id)
        fixed = ("name", "kind", "incarnation_id", "operation_id", "bytes",
                 "created_at", "ceiling_bytes", "raise_history", "pool_id",
                 "owner", "lease", "purpose", "backing", "pool_file",
                 "allocation_path", "grandfathered", "disk_floor_override",
                 "reclaimable_build_output")
        if any(getattr(current, key) != getattr(updated, key) for key in fixed):
            raise ReservationError(
                "reservation-sidecar-malformed: an update may change state "
                "and subvolume_id only; bytes move through raise_sidecar"
            )
        if updated.state not in _TRANSITIONS[current.state]:
            raise ReservationError(
                f"reservation-sidecar-malformed: {current.state} cannot "
                f"become {updated.state}"
            )
        if (
            current.subvolume_id is not None
            and updated.subvolume_id != current.subvolume_id
        ):
            raise ReservationError(
                "reservation-sidecar-malformed: a recorded subvolume id "
                "cannot change or vanish"
            )
        _write_sidecar(control, updated)
        return updated


def release_sidecar(
    root: Path,
    control: Path,
    settings: worktreesimage.ReservationImageSettings,
    reservation_id: str,
) -> None:
    """Remove a pending sidecar only once its bytes have returned.

    Delete return is commit-lagged (M0: about the commit interval
    unsynced), so this names ``reservation-qgroup-pending-return``
    and keeps the counting sidecar rather than waiting or re-selling.
    """

    worktreesimage.ensure_reservation_image_mounted(root, control, settings)
    with admission_lock(control):
        sidecar = _one(control, reservation_id)
        if sidecar.state != "pending-delete":
            raise ReservationError(
                f"reservation-qgroup-pending-return: {sidecar.name!r} is "
                f"{sidecar.state}, not pending-delete"
            )
        snapshot, subvolumes, problems = _evidence(root, control, settings)
        if problems:
            raise ReservationError("; ".join(problems))
        if any(item.name == sidecar.name for item in subvolumes):
            raise ReservationError(
                f"reservation-qgroup-pending-return: subvolume "
                f"{sidecar.name!r} still exists; its sidecar keeps counting"
            )
        qgroup = next(
            (item for item in snapshot.qgroups
             if item.level == 0 and item.subvolume_id == sidecar.subvolume_id),
            None,
        )
        if qgroup is not None and qgroup.referenced:
            raise ReservationError(
                f"reservation-qgroup-pending-return: qgroup {qgroup.label} "
                f"still references {qgroup.referenced} bytes; its sidecar "
                "keeps counting until sysfs reads gone or zero"
            )
        remove_sidecar(control, reservation_id)


def status_report(
    root: Path, control: Path, settings: worktreesimage.ReservationImageSettings
) -> dict[str, object]:
    """Read-only status: no sudo, no mount, no lock, degraded by name.

    Extents, sidecars, sysfs qgroups and block groups, the top-level
    inventory and the admission arithmetic. Kernel loop identity is
    a privileged read, so status says ``identity_verified: false``
    and admissions re-prove it; a malformed sidecar or unreadable
    sysfs is a named problem here, never an empty image.
    """

    image_file = settings.image_file(root)
    mount_dir = worktreesimage.reservation_image_mount_dir(control)
    problems: list[str] = []
    report: dict[str, object] = {
        "image_file": str(image_file),
        "mount_point": str(mount_dir),
        "size_bytes": settings.size_bytes,
        "default_lane_bytes": settings.default_lane_bytes,
        "metadata_reserve_bytes": settings.metadata_reserve_bytes,
        "image_exists": os.path.lexists(image_file),
        "identity_verified": False,
        "state": "missing" if not os.path.lexists(image_file) else "not-mounted",
    }
    if report["image_exists"]:
        attestation = worktreesimage.attest_reservation_image(
            image_file, settings.size_bytes
        )
        report["attestation"] = {
            "covered_bytes": attestation.covered_bytes,
            "allocated_bytes": attestation.allocated_bytes,
            "extents": attestation.extents,
            "nocow": attestation.nocow,
            "problems": list(attestation.problems),
        }
        if attestation.problems:
            problems.append(
                "reservation-image-underallocated: "
                + "; ".join(attestation.problems)
            )
    sidecars: tuple[Sidecar, ...] = ()
    try:
        sidecars = load_sidecars(control)
    except ReservationError as exc:
        problems.append(str(exc))
    report["sidecars"] = [sidecar_to_obj(sidecar) for sidecar in sidecars]
    entry = _mount_entry(control) if report["image_exists"] else None
    if isinstance(entry, str):
        report["state"] = "stacked"
        problems.append(entry)
    elif entry is not None:
        report["state"] = "mounted"
        report["device"] = entry.source
        if entry.fstype != "btrfs" or entry.root != "/":
            problems.append(
                f"reservation-image-identity-mismatch: mount at {mount_dir} "
                f"is {entry.fstype} root {entry.root}"
            )
        else:
            try:
                snapshot = sysfs_snapshot(entry.source)
                subvolumes, inventory_problems = subvolume_inventory(mount_dir)
            except ReservationError as exc:
                problems.append(str(exc))
            else:
                decision = admission_decision(
                    settings, sidecars, snapshot.qgroups, subvolumes,
                    problems=[*problems, *inventory_problems],
                )
                report["fsid"] = snapshot.fsid
                report["allocation"] = snapshot.allocation
                report["qgroups"] = [
                    {
                        "id": qgroup.label, "referenced": qgroup.referenced,
                        "exclusive": qgroup.exclusive, "limit": qgroup.limit,
                    }
                    for qgroup in snapshot.qgroups
                ]
                report["subvolumes"] = [
                    {"name": item.name, "id": item.subvolume_id}
                    for item in subvolumes
                ]
                report["admission"] = {
                    "committed_bytes": decision.committed_bytes,
                    "largest_admissible_bytes": decision.largest_admissible_bytes,
                    "encumbrances": decision.encumbrances,
                    "refusals": list(decision.refusals),
                    "notes": list(decision.notes),
                }
                problems = list(decision.refusals)
    report["problems"] = problems
    return report
