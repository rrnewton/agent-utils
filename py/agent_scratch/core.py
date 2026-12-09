"""TTL scratch reservations: policy, metadata, and the unprivileged service.

A dedicated btrfs image holds one subvolume per reservation. The image top
level is the only registry: ``<mount>/<name>/reservation.json`` is the
authority, ``README.md`` is a rendered copy, and ``work/`` is the only
writable part. This module never mutates the image itself. Mutations go
through a backend (the checking root helper in production, a directory
backend in tests), which re-reads and re-validates before acting.

The boundary is an accident and authority boundary for cooperative agents,
not containment of a hostile process: a user with unrestricted passwordless
sudo can bypass the helper entirely.
"""

from __future__ import annotations

import fcntl
import json
import os
import re
import stat
import subprocess
import tempfile
import uuid as uuid_module
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass, field, replace
from datetime import datetime, timezone
from pathlib import Path
from typing import Protocol, TypeGuard

SCHEMA = "agent-scratch-reservation/v1"
CONFIG_SCHEMA = "agent-scratch-config/v1"
CONFIG_PATH = Path("/etc/agent-scratch/config.json")
PROOF_CONFIG_PATH = Path("/etc/agent-scratch-proof/config.json")
HELPER_PATH = Path("/usr/local/libexec/agent-scratch-helper")
CLI_PATH = Path("/usr/local/bin/agent-scratch")
# The package needs 3.10 or later. Bare ``python3`` and ``/usr/bin/python3``
# may be older (3.9 on the first install host), so the printed install
# plan pins this interpreter by full path, with ``init --python`` to name
# another checked 3.10-or-later interpreter.
PYTHON_PATH = Path("/usr/local/bin/python3")
SUDO_PATH = Path("/usr/bin/sudo")
HELPER_VERSION = "2"

DAY = 86_400
GIB = 1024**3
DEFAULT_TTL_SECONDS = 3 * DAY
MIN_TTL_SECONDS = 4 * 3600
MAX_TTL_SECONDS = 30 * DAY
DEFAULT_QUOTA_BYTES = 16 * GIB
MIN_QUOTA_BYTES = 64 * 1024**2
MAX_QUOTA_BYTES = 128 * GIB
# Cumulative caps. The per-grant maxima above are owner policy; these two
# cumulative defaults were not pinned by the owner, so configuration may
# lower them (never raise them past the compiled values) and, for the
# lifetime, see the user guide: treat them as provisional until confirmed.
DEFAULT_MAX_LIFETIME_SECONDS = 90 * DAY
COMPILED_MAX_LIFETIME_SECONDS = 90 * DAY
DEFAULT_LANE_QUOTA_BYTES = 128 * GIB
COMPILED_MAX_LANE_QUOTA_BYTES = 512 * GIB
WARNING_THRESHOLDS = (DAY, 3600)
MISSED_WARNING_DEFERRAL_SECONDS = DAY
METADATA_LIMIT = 64 * 1024
CONFIG_LIMIT = 64 * 1024
# Renewals are a history, not a log: 256 grants cover a 90-day lifetime
# renewed about every eight hours, and keep the record inside the limit
# above at ordinary reason lengths. Warnings are the two thresholds plus
# the missed-warning stamp, each at most once per grant.
MAX_RENEWALS = 256
MAX_WARNINGS = 3
MAX_NESTED_SUBVOLUMES = 1024
MAX_EPOCH = 4_102_444_800  # 2100-01-01; metadata times stay renderable
RESERVED_NAMES = frozenset({"validate", "lost+found"})
_SLUG = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?\Z")
_OWNER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")


class ScratchError(RuntimeError):
    """A reservation, configuration, or backend refusal with a remedy."""


def loads_json(data: str | bytes) -> object:
    """Parse JSON; deep nesting is a refusal, not a crash."""
    try:
        return json.loads(data)
    except RecursionError as exc:
        raise ScratchError("JSON is nested too deeply") from exc


@dataclass(frozen=True)
class Config:
    """The root-owned installed configuration, read identically by client and helper."""

    image: Path
    mount: Path
    budget_bytes: int
    uid: int
    state_dir: Path
    fs_uuid: str | None = None
    coordinator: str | None = None
    lane_quota_bytes: int = DEFAULT_LANE_QUOTA_BYTES
    max_lifetime_seconds: int = DEFAULT_MAX_LIFETIME_SECONDS
    quota_mode: str = "simple"


def _is_int(value: object) -> TypeGuard[int]:
    return isinstance(value, int) and not isinstance(value, bool)


# Lexical location policy, checked when configuration is parsed so the
# printed install text, the client, and the helper all see the same rule.
# The mount is one direct child of /mnt; the image is a dedicated file
# outside system, home, temporary, and mount trees. A root-owned parent
# chain (below) is the second half: a permitted spelling under a
# user-writable directory still refuses in the helper.
_SYSTEM_IMAGE_TREES = (
    "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64", "/mnt",
    "/proc", "/root", "/run", "/sbin", "/sys", "/tmp", "/usr", "/var/tmp",
)


def validate_config_paths(image: Path, mount: Path) -> None:
    """Refuse mount and image locations a root helper must never serve."""
    if mount.parent != Path("/mnt") or not _SLUG.match(mount.name) \
            or mount.name in RESERVED_NAMES:
        raise ScratchError(
            f"config mount {mount} must be one direct child of /mnt "
            "with a lowercase slug name")
    if not image.is_absolute() or len(image.parts) < 3 or image.name in ("", ".", "..") \
            or image == mount or mount in image.parents \
            or any(image == Path(tree) or Path(tree) in image.parents
                   for tree in _SYSTEM_IMAGE_TREES):
        raise ScratchError(
            f"config image {image} must be a dedicated file outside "
            "system, home, temporary, and mount trees")


def _check_owned(info: os.stat_result, path: Path, owner: int, kind: str) -> None:
    if info.st_uid != owner or info.st_mode & 0o022:
        raise ScratchError(
            f"{kind} {path} must be owned by uid {owner} and not "
            "group/other writable")


def check_directory_chain(directory: Path, *, owner: int = 0,
                          allow_missing: bool = False) -> None:
    """Prove every directory from / down is owned, unwritable, no symlink.

    The walk opens each component with O_NOFOLLOW relative to the previous
    descriptor and fstats the descriptor it opened, so a symlink swapped
    in after a pathname check is still the thing refused. With
    ``allow_missing``, the nearest existing ancestor must pass: a root
    helper may then create the rest under it, and the caller re-checks.
    """
    if not directory.is_absolute():
        raise ScratchError(f"directory chain {directory} must be absolute")
    fd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        current = Path("/")
        _check_owned(os.fstat(fd), current, owner, "directory")
        for part in directory.parts[1:]:
            current = current / part
            try:
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY
                                | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=fd)
            except FileNotFoundError:
                if allow_missing:
                    return
                raise ScratchError(f"directory {current} is missing") from None
            except OSError as exc:
                raise ScratchError(
                    f"directory {current} is not a plain directory: {exc}") from exc
            os.close(fd)
            fd = child
            _check_owned(os.fstat(fd), current, owner, "directory")
    finally:
        os.close(fd)


def check_file_ancestry(path: Path, *, owner: int = 0) -> None:
    """Root self-check: one plain owned file under an owned chain.

    The leaf is lstat-checked, not opened: an execute-only helper is a
    legitimate installation, and a link is not a regular file.
    """
    check_directory_chain(path.parent, owner=owner)
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ScratchError(f"file {path} is not a regular file")
    _check_owned(info, path, owner, "file")


def config_to_json(config: Config) -> dict[str, object]:
    """Return the canonical configuration document."""
    return {
        "schema": CONFIG_SCHEMA, "image": str(config.image),
        "mount": str(config.mount), "fs_uuid": config.fs_uuid,
        "budget_bytes": config.budget_bytes, "uid": config.uid,
        "state_dir": str(config.state_dir), "coordinator": config.coordinator,
        "lane_quota_bytes": config.lane_quota_bytes,
        "max_lifetime_seconds": config.max_lifetime_seconds,
        "quota_mode": config.quota_mode,
    }


def parse_config(value: object) -> Config:
    """Validate configuration strictly; unknown fields and raised caps refuse."""
    if not isinstance(value, dict):
        raise ScratchError("config must be a JSON object")
    allowed = {
        "schema", "image", "mount", "fs_uuid", "budget_bytes", "uid",
        "state_dir", "coordinator", "lane_quota_bytes",
        "max_lifetime_seconds", "quota_mode",
    }
    unknown = sorted(set(value) - allowed)
    if unknown:
        raise ScratchError(f"config has unknown fields: {', '.join(unknown)}")
    if value.get("schema") != CONFIG_SCHEMA:
        raise ScratchError(f"config schema must be {CONFIG_SCHEMA}")

    def path(name: str) -> Path:
        raw = value.get(name)
        if not isinstance(raw, str) or not Path(raw).is_absolute() \
                or ".." in Path(raw).parts or "\0" in raw:
            raise ScratchError(
                f"config {name} must be an absolute path with no '..'")
        return Path(raw)

    def integer(name: str, low: int, high: int, default: int | None = None) -> int:
        raw = value.get(name, default)
        if not _is_int(raw) or not low <= int(raw) <= high:
            raise ScratchError(f"config {name} must be an integer in [{low}, {high}]")
        return int(raw)

    fs_uuid = value.get("fs_uuid")
    if fs_uuid is not None and (not isinstance(fs_uuid, str) or not fs_uuid):
        raise ScratchError("config fs_uuid must be a non-empty string or null")
    coordinator = value.get("coordinator")
    if coordinator is not None and (
        not isinstance(coordinator, str) or not _OWNER.match(coordinator)
    ):
        raise ScratchError("config coordinator must be an agent name or null")
    # Full qgroups are not selectable: only the simple mode is offered,
    # and only as gated by the root proof (see the user guide).
    quota_mode = value.get("quota_mode", "simple")
    if quota_mode != "simple":
        raise ScratchError("config quota_mode must be simple")
    image, mount = path("image"), path("mount")
    validate_config_paths(image, mount)
    return Config(
        image=image, mount=mount, state_dir=path("state_dir"),
        budget_bytes=integer("budget_bytes", MIN_QUOTA_BYTES, 64 * 1024**4),
        uid=integer("uid", 1, 2**31 - 1),
        lane_quota_bytes=integer(
            "lane_quota_bytes", MIN_QUOTA_BYTES, COMPILED_MAX_LANE_QUOTA_BYTES,
            DEFAULT_LANE_QUOTA_BYTES),
        max_lifetime_seconds=integer(
            "max_lifetime_seconds", MAX_TTL_SECONDS, COMPILED_MAX_LIFETIME_SECONDS,
            DEFAULT_MAX_LIFETIME_SECONDS),
        fs_uuid=fs_uuid, coordinator=coordinator, quota_mode=str(quota_mode),
    )


def load_config(path: Path = CONFIG_PATH, *, require_root: bool = False,
                chain_owner: int = 0) -> Config:
    """Read configuration through O_NOFOLLOW, bounded, fstat-checked.

    The helper additionally requires a root-owned parent chain: every
    directory from / to the configuration directory, opened component by
    component with O_NOFOLLOW, plus a root-owned plain file.
    """
    if require_root:
        check_directory_chain(path.parent, owner=chain_owner)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    except OSError as exc:
        raise ScratchError(f"no configuration at {path}: {exc}; run agent-scratch init") from exc
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > CONFIG_LIMIT:
            raise ScratchError(f"configuration {path} must be a plain file of at most 64KiB")
        if require_root:
            _check_owned(info, path, chain_owner, "configuration")
        data = os.read(fd, CONFIG_LIMIT + 1)
    finally:
        os.close(fd)
    if len(data) > CONFIG_LIMIT:
        raise ScratchError(f"configuration {path} exceeds 64KiB")
    try:
        return parse_config(loads_json(data))
    except (ValueError, RecursionError) as exc:
        raise ScratchError(f"cannot read configuration {path}: {exc}") from exc


def validate_name(name: str) -> str:
    """Return a valid slug, or refuse."""
    if name in RESERVED_NAMES or name.startswith(".") or not _SLUG.match(name):
        raise ScratchError(
            f"invalid reservation name {name!r}: a 1-48 character lowercase "
            "slug, not starting or ending with a hyphen, and not reserved")
    return name


def parse_ttl(text: str) -> int:
    """Parse a per-grant TTL."""
    match = re.fullmatch(r"([1-9][0-9]*)(h|d|w)", text)
    if match is None:
        raise ScratchError(f"invalid TTL {text!r}: an integer plus h, d, or w (bare numbers refuse)")
    seconds = int(match.group(1)) * {"h": 3600, "d": DAY, "w": 7 * DAY}[match.group(2)]
    if not MIN_TTL_SECONDS <= seconds <= MAX_TTL_SECONDS:
        raise ScratchError(f"TTL {text} is outside 4h to 30d per grant")
    return seconds


def parse_quota(text: str) -> int:
    """Parse a per-grant quota."""
    match = re.fullmatch(r"([1-9][0-9]*)(MiB|GiB)", text)
    if match is None:
        raise ScratchError(f"invalid quota {text!r}: an integer plus MiB or GiB (bare numbers refuse)")
    size = int(match.group(1)) * (1024**2 if match.group(2) == "MiB" else GIB)
    if not MIN_QUOTA_BYTES <= size <= MAX_QUOTA_BYTES:
        raise ScratchError(f"quota {text} is outside 64MiB to 128GiB per grant")
    return size


def _check_text(value: str, name: str, limit: int, *, one_line: bool = False) -> str:
    if not value.strip() or len(value) > limit or "\0" in value:
        raise ScratchError(f"{name} must be non-empty and at most {limit} characters")
    if one_line and ("\n" in value or "\r" in value):
        raise ScratchError(f"{name} must be one line")
    if name == "readme" and re.search(r"\n\s*\n", value):
        raise ScratchError("readme must be one paragraph (no blank line)")
    return value


@dataclass(frozen=True)
class Renewal:
    """One recorded renewal."""
    at: int
    previous_expires_at: int
    expires_at: int
    ttl_seconds: int
    reason: str | None = None


@dataclass(frozen=True)
class Warning:
    """One delivered warning stamp."""
    threshold_seconds: int
    sent_at: int
    to: str
    via: str


@dataclass(frozen=True)
class Reservation:
    """Authoritative reservation metadata."""
    name: str
    uuid: str
    purpose: str
    owner: str
    lane: str
    readme: str
    uid: int
    created_at: int
    expires_at: int
    ttl_seconds: int
    quota_bytes: int
    renewals: tuple[Renewal, ...] = ()
    warnings: tuple[Warning, ...] = ()

    def to_json(self) -> dict[str, object]:
        """Return the metadata document."""
        return {
            "schema": SCHEMA, "name": self.name, "uuid": self.uuid,
            "purpose": self.purpose, "owner": self.owner, "lane": self.lane,
            "readme": self.readme, "uid": self.uid,
            "created_at": self.created_at, "expires_at": self.expires_at,
            "ttl_seconds": self.ttl_seconds, "quota_bytes": self.quota_bytes,
            "renewals": [
                {"at": r.at, "previous_expires_at": r.previous_expires_at,
                 "expires_at": r.expires_at, "ttl_seconds": r.ttl_seconds,
                 "reason": r.reason} for r in self.renewals],
            "warnings": [
                {"threshold_seconds": w.threshold_seconds, "sent_at": w.sent_at,
                 "to": w.to, "via": w.via} for w in self.warnings],
        }


def metadata_text(reservation: Reservation) -> str:
    """Encode metadata, refusing a record the reader would call oversize."""
    text = json.dumps(reservation.to_json(), indent=1, sort_keys=True) + "\n"
    if len(text.encode("utf-8")) > METADATA_LIMIT:
        raise ScratchError(
            "metadata would exceed 64KiB; refusing to write a record "
            "that would read back unreadable")
    return text


def _field_int(value: Mapping[str, object], name: str, low: int, high: int) -> int:
    raw = value.get(name)
    if not _is_int(raw) or not low <= int(raw) <= high:
        raise ScratchError(f"metadata {name} must be an integer in [{low}, {high}]")
    return int(raw)


def _field_str(value: Mapping[str, object], name: str) -> str:
    raw = value.get(name)
    if not isinstance(raw, str):
        raise ScratchError(f"metadata {name} must be a string")
    return raw


def reservation_from_json(value: object, expected_name: str) -> Reservation:
    """Strict metadata: exact schema and fields; a future schema is unreadable."""
    if not isinstance(value, dict):
        raise ScratchError("metadata must be a JSON object")
    fields = {
        "schema", "name", "uuid", "purpose", "owner", "lane", "readme", "uid",
        "created_at", "expires_at", "ttl_seconds", "quota_bytes", "renewals",
        "warnings",
    }
    if set(value) != fields:
        raise ScratchError(
            f"metadata fields must be exactly {sorted(fields)}, got {sorted(value)}")
    if value.get("schema") != SCHEMA:
        raise ScratchError(f"unknown metadata schema {value.get('schema')!r}")
    name = validate_name(_field_str(value, "name"))
    if name != expected_name:
        raise ScratchError(f"metadata name {name!r} != directory {expected_name!r}")
    ident = _field_str(value, "uuid")
    try:
        if str(uuid_module.UUID(ident)) != ident:
            raise ValueError(ident)
    except ValueError as exc:
        raise ScratchError("metadata uuid is not a canonical UUID") from exc
    owner = _field_str(value, "owner")
    if not _OWNER.match(owner):
        raise ScratchError("metadata owner is not an agent name")
    renewals_raw, warnings_raw = value.get("renewals"), value.get("warnings")
    if not isinstance(renewals_raw, list) or len(renewals_raw) > MAX_RENEWALS:
        raise ScratchError(f"metadata renewals must be a list of at most {MAX_RENEWALS}")
    if not isinstance(warnings_raw, list) or len(warnings_raw) > MAX_WARNINGS:
        raise ScratchError(f"metadata warnings must be a list of at most {MAX_WARNINGS}")
    renewals: list[Renewal] = []
    for item in renewals_raw:
        if not isinstance(item, dict) or set(item) != {
                "at", "previous_expires_at", "expires_at", "ttl_seconds", "reason"}:
            raise ScratchError("metadata renewal has wrong fields")
        reason = item.get("reason")
        if reason is not None:
            if not isinstance(reason, str):
                raise ScratchError("metadata renewal reason must be a string or null")
            _check_text(reason, "reason", 500, one_line=True)
        renewals.append(Renewal(
            _field_int(item, "at", 0, MAX_EPOCH),
            _field_int(item, "previous_expires_at", 0, MAX_EPOCH),
            _field_int(item, "expires_at", 0, MAX_EPOCH),
            _field_int(item, "ttl_seconds", MIN_TTL_SECONDS, MAX_TTL_SECONDS),
            reason))
    warnings: list[Warning] = []
    for item in warnings_raw:
        if not isinstance(item, dict) or set(item) != {
                "threshold_seconds", "sent_at", "to", "via"}:
            raise ScratchError("metadata warning has wrong fields")
        threshold = _field_int(item, "threshold_seconds", 0, DAY)
        if threshold not in (*WARNING_THRESHOLDS, 0):
            raise ScratchError("metadata warning threshold is not 24h, 1h, or expiry")
        via = _field_str(item, "via")
        if via not in ("owner", "coordinator"):
            raise ScratchError("metadata warning via must be owner or coordinator")
        to = _field_str(item, "to")
        if not _OWNER.match(to):
            raise ScratchError("metadata warning to is not an agent name")
        if via == "owner" and to != owner:
            raise ScratchError("metadata warning via owner must name the owner")
        warnings.append(Warning(
            threshold, _field_int(item, "sent_at", 0, MAX_EPOCH), to, via))
    result = Reservation(
        name=name, uuid=ident,
        purpose=_check_text(_field_str(value, "purpose"), "purpose", 160, one_line=True),
        owner=owner,
        lane=_check_text(_field_str(value, "lane"), "lane", 128, one_line=True),
        readme=_check_text(_field_str(value, "readme"), "readme", 2000),
        uid=_field_int(value, "uid", 1, 2**31 - 1),
        created_at=_field_int(value, "created_at", 0, MAX_EPOCH),
        expires_at=_field_int(value, "expires_at", 0, MAX_EPOCH),
        ttl_seconds=_field_int(value, "ttl_seconds", MIN_TTL_SECONDS, MAX_TTL_SECONDS),
        quota_bytes=_field_int(value, "quota_bytes", MIN_QUOTA_BYTES, MAX_QUOTA_BYTES),
        renewals=tuple(renewals), warnings=tuple(warnings))
    if result.expires_at <= result.created_at:
        raise ScratchError("metadata expires_at must be after created_at")
    if result.expires_at - result.created_at > COMPILED_MAX_LIFETIME_SECONDS:
        raise ScratchError("metadata expiry exceeds the compiled cumulative lifetime cap")
    # The history must be the grant: no orphan expiry a writer invented.
    if len({w.threshold_seconds for w in result.warnings}) != len(result.warnings):
        raise ScratchError("metadata warning thresholds must be unique")
    if any(w.sent_at < result.created_at for w in result.warnings):
        raise ScratchError("metadata warning predates creation")
    previous: int | None = None
    for renewal in result.renewals:
        if renewal.at < result.created_at \
                or renewal.expires_at != renewal.at + renewal.ttl_seconds \
                or renewal.expires_at - result.created_at \
                > COMPILED_MAX_LIFETIME_SECONDS \
                or (previous is not None
                    and renewal.previous_expires_at != previous):
            raise ScratchError("metadata renewal history is inconsistent")
        previous = renewal.expires_at
    if result.renewals:
        if result.expires_at != result.renewals[-1].expires_at \
                or result.ttl_seconds != result.renewals[-1].ttl_seconds:
            raise ScratchError("metadata expiry does not match its last renewal")
    elif result.expires_at != result.created_at + result.ttl_seconds:
        raise ScratchError("metadata expiry does not match its grant")
    metadata_text(result)
    return result


def make_reservation(
    config: Config, name: str, purpose: str, owner: str, lane: str,
    readme: str, ttl_seconds: int, quota_bytes: int, now: int,
) -> Reservation:
    """Build validated new metadata."""
    if not _OWNER.match(owner):
        raise ScratchError(f"owner {owner!r} is not an agent name")
    if not MIN_TTL_SECONDS <= ttl_seconds <= MAX_TTL_SECONDS:
        raise ScratchError("TTL is outside 4h to 30d per grant")
    if not MIN_QUOTA_BYTES <= quota_bytes <= MAX_QUOTA_BYTES:
        raise ScratchError("quota is outside 64MiB to 128GiB per grant")
    return Reservation(
        name=validate_name(name), uuid=str(uuid_module.uuid4()),
        purpose=_check_text(purpose, "purpose", 160, one_line=True), owner=owner,
        lane=_check_text(lane, "lane", 128, one_line=True),
        readme=_check_text(readme, "readme", 2000), uid=config.uid,
        created_at=now, expires_at=now + ttl_seconds,
        ttl_seconds=ttl_seconds, quota_bytes=quota_bytes)


@dataclass(frozen=True)
class Entry:
    """One top-level entry and its status."""
    name: str
    status: str  # valid | unreadable | unowned | incomplete | foreign
    reason: str | None = None
    reservation: Reservation | None = None
    qgroup_bytes: int | None = None


def _read_metadata(shell: Path, name: str) -> Reservation:
    path = shell / "reservation.json"
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ScratchError("metadata is not a regular file")
        if info.st_size > METADATA_LIMIT:
            raise ScratchError("metadata exceeds 64KiB")
        data = os.read(fd, METADATA_LIMIT + 1)
    finally:
        os.close(fd)
    return reservation_from_json(loads_json(data), name)


def read_entries(mount: Path, qgroups: Mapping[str, int] | None = None) -> tuple[Entry, ...]:
    """Snapshot every top-level entry; problem entries are data, never skipped."""
    if mount.is_symlink() or not mount.is_dir():
        raise ScratchError(f"scratch mount {mount} is missing; refusing to use an empty mount point")
    entries: list[Entry] = []
    for child in sorted(mount.iterdir(), key=lambda p: p.name):
        name, size = child.name, (qgroups or {}).get(child.name)
        if name in RESERVED_NAMES or name.startswith(".") or child.is_symlink() \
                or not child.is_dir():
            entries.append(Entry(name, "foreign", "not a reservation directory", qgroup_bytes=size))
            continue
        try:
            validate_name(name)
            # A blank or absent owner is its own remedy, not generic damage.
            raw = child / "reservation.json"
            if raw.is_file() and not raw.is_symlink() and raw.stat().st_size <= METADATA_LIMIT:
                parsed = loads_json(raw.read_bytes())
                if isinstance(parsed, dict) and not parsed.get("owner"):
                    entries.append(Entry(name, "unowned", "metadata owner is blank",
                                         qgroup_bytes=size))
                    continue
            reservation = _read_metadata(child, name)
        except (ScratchError, OSError, ValueError) as exc:
            entries.append(Entry(name, "unreadable", str(exc), qgroup_bytes=size))
            continue
        work = child / "work"
        if work.is_symlink() or not work.is_dir():
            entries.append(Entry(name, "incomplete", "work/ is missing", reservation, size))
        else:
            entries.append(Entry(name, "valid", None, reservation, size))
    return tuple(entries)


def check_admission(config: Config, entries: Sequence[Entry], new: Reservation) -> None:
    """No overcommit, and a cumulative quota cap per lane.

    Valid quotas count at face value. Problem entries count their qgroup
    referenced bytes; if those are unknown, creation refuses rather than
    guessing zero.
    """
    if any(e.name == new.name for e in entries):
        raise ScratchError(f"reservation {new.name} already exists")
    total = new.quota_bytes
    lane = new.quota_bytes
    for entry in entries:
        if entry.reservation is not None and entry.status in ("valid", "incomplete"):
            total += entry.reservation.quota_bytes
            if entry.reservation.lane == new.lane:
                lane += entry.reservation.quota_bytes
        else:
            if entry.qgroup_bytes is None:
                raise ScratchError(
                    f"problem entry {entry.name} ({entry.status}) has unknown bytes; "
                    "refusing creation until a human resolves it")
            total += entry.qgroup_bytes
    if total > config.budget_bytes:
        raise ScratchError(
            f"admission refused: quotas plus problem bytes {total} would exceed "
            f"budget {config.budget_bytes} (no overcommit)")
    if lane > config.lane_quota_bytes:
        raise ScratchError(
            f"admission refused: lane {new.lane} quotas {lane} would exceed "
            f"the cumulative lane cap {config.lane_quota_bytes}")


def renew_reservation(
    config: Config, old: Reservation, now: int, ttl_seconds: int, reason: str | None
) -> Reservation:
    """Return a renewed record, or refuse a cap."""
    if not MIN_TTL_SECONDS <= ttl_seconds <= MAX_TTL_SECONDS:
        raise ScratchError("TTL is outside 4h to 30d per grant")
    if len(old.renewals) >= MAX_RENEWALS:
        raise ScratchError(
            f"renewal refused: {MAX_RENEWALS} renewals already recorded; "
            "release and create a fresh reservation")
    expires = now + ttl_seconds  # from now, never added to the old expiry
    if expires - old.created_at > config.max_lifetime_seconds:
        raise ScratchError(
            "renewal refused: expiry would exceed the cumulative lifetime cap "
            f"of {config.max_lifetime_seconds} seconds from creation")
    if reason is not None:
        _check_text(reason, "reason", 500, one_line=True)
    updated = replace(
        old, expires_at=expires, ttl_seconds=ttl_seconds, warnings=(),
        renewals=(*old.renewals, Renewal(now, old.expires_at, expires, ttl_seconds, reason)))
    # Round-trip through the strict reader (count, consistency, and the
    # 64KiB limit) so a writer can never leave an unreadable authority.
    return reservation_from_json(updated.to_json(), old.name)


def stamp_warnings(
    old: Reservation, thresholds: Sequence[int], now: int, to: str, via: str,
    coordinator: str | None = None,
) -> Reservation:
    """Return a record with warning stamps, round-tripped before writing.

    ``to`` and ``via`` must agree with the reservation and configuration:
    an owner stamp names the owner, a coordinator stamp names the one
    configured coordinator. Thresholds are the two warning thresholds or
    the missed-warning stamp, each once. A threshold stamp is accepted
    only in its due window, exactly as the reaper computes due: the
    threshold is below the whole grant, expiry is within it, and the
    reservation has not expired. An early stamp would otherwise clear
    the missed-warning deferral without a warning ever being due.
    """
    wanted = tuple(dict.fromkeys(thresholds))
    if not wanted or any(t not in (*WARNING_THRESHOLDS, 0) for t in wanted):
        raise ScratchError("warning thresholds must be 24h, 1h, or expiry")
    if 0 in wanted and now < old.expires_at:
        raise ScratchError("the missed-warning stamp is only for expired data")
    for threshold in wanted:
        if threshold and not (threshold < old.ttl_seconds
                              and now < old.expires_at
                              and old.expires_at - now <= threshold):
            raise ScratchError(
                f"warning threshold {threshold} is not due: it needs a "
                "grant above it and expiry within it, before expiry")
    if via == "owner" and to != old.owner:
        raise ScratchError("warning via owner must name the reservation owner")
    if via == "coordinator" and (coordinator is None or to != coordinator):
        raise ScratchError("warning via coordinator must name the configured coordinator")
    if via not in ("owner", "coordinator"):
        raise ScratchError("warning via must be owner or coordinator")
    kept = tuple(w for w in old.warnings if w.threshold_seconds not in wanted)
    updated = replace(old, warnings=kept + tuple(
        Warning(t, now, to, via) for t in wanted))
    return reservation_from_json(updated.to_json(), old.name)


def missed_warning_deferral(reservation: Reservation, now: int) -> str | None:
    """Why an expired deletion must wait, from metadata stamps alone.

    A warning delivered before expiry clears deletion. Otherwise the
    earliest post-expiry stamp buys 24 hours, and no stamp at all never
    clears it. The helper calls this too, so a direct expired delete
    cannot skip the reaper's deferral.
    """
    r = reservation
    if any(w.sent_at < r.expires_at for w in r.warnings):
        return None
    if not r.warnings:
        return "expired without a delivered warning; warn and defer 24h"
    until = min(w.sent_at for w in r.warnings) + MISSED_WARNING_DEFERRAL_SECONDS
    if now < until:
        return f"missed-warning deferral until {iso(until)}"
    return None


def _fsync_dir(path: Path) -> None:
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_atomic(path: Path, text: str, mode: int = 0o444) -> None:
    """Replace one file from an O_EXCL temporary; never follow a link."""
    if path.is_symlink():
        raise ScratchError(f"refusing to rewrite symlink {path}")
    fd, raw = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.",
                               suffix=".tmp")
    tmp = Path(raw)
    try:
        os.write(fd, text.encode("utf-8"))
        os.fchmod(fd, mode)
        os.fsync(fd)
        os.close(fd)
        fd = -1
        if path.is_symlink():
            raise ScratchError(f"refusing to rewrite symlink {path}")
        os.replace(tmp, path)
        _fsync_dir(path.parent)
    finally:
        if fd >= 0:
            os.close(fd)
        tmp.unlink(missing_ok=True)


def render_readme(r: Reservation) -> str:
    """Render the human README copy."""
    return (
        f"# {r.name}\n\n{r.readme}\n\n"
        f"- Purpose: {r.purpose}\n- Owner: {r.owner}\n- Lane: {r.lane}\n"
        f"- Expires: {iso(r.expires_at)}\n- Quota bytes: {r.quota_bytes}\n"
        "- Writable directory: work/ (the reservation root is read-only)\n"
        "- Metadata authority: reservation.json; this file is a rendered copy.\n")


def write_metadata(shell: Path, r: Reservation) -> None:
    """Atomically write metadata and README, inside the read limit."""
    reservation_from_json(r.to_json(), r.name)
    write_atomic(shell / "reservation.json", metadata_text(r))
    write_atomic(shell / "README.md", render_readme(r))
    _fsync_dir(shell)


def iso(epoch: int) -> str:
    """Render epoch seconds in UTC."""
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


@dataclass(frozen=True)
class MountRow:
    """One mountinfo row: device, filesystem root, mount point, type."""

    device: str
    root: str
    mountpoint: str
    fstype: str
    options: str = ""


def _unescape_proc(value: str) -> str:
    return re.sub(r"\\([0-7]{3})",
                  lambda m: chr(int(m.group(1), 8)), value)


def parse_mountinfo_rows(text: str) -> tuple[MountRow, ...]:
    """Parse mountinfo, unescaping octal path escapes."""
    rows: list[MountRow] = []
    for line in text.splitlines():
        fields = line.split()
        if len(fields) < 8 or "-" not in fields:
            continue
        sep = fields.index("-")
        if sep < 6 or sep + 1 >= len(fields):
            continue
        rows.append(MountRow(
            device=fields[2], root=_unescape_proc(fields[3]),
            mountpoint=_unescape_proc(fields[4]), fstype=fields[sep + 1],
            options=fields[5]))
    return tuple(rows)


def parse_mountinfo(text: str, mount: Path) -> str | None:
    """Filesystem type of the topmost mount at ``mount``, or None."""
    found: str | None = None
    for row in parse_mountinfo_rows(text):
        if row.mountpoint == str(mount):
            found = row.fstype
    return found


def _under(value: str, target: str) -> bool:
    return value == target or value.startswith(target.rstrip("/") + "/")

class Backend(Protocol):
    """Privileged operations. Every method re-reads and re-validates."""

    def entries(self) -> tuple[Entry, ...]:
        """Return every top-level entry."""
        ...

    def create(self, reservation: Reservation) -> None:
        """Create one reservation after re-validation."""
        ...

    def renew(self, name: str, ident: str, now: int, ttl: int,
              reason: str | None) -> Reservation:
        """Renew one reservation after re-validation."""
        ...

    def stamp(self, name: str, ident: str, thresholds: Sequence[int], now: int,
              to: str, via: str) -> Reservation:
        """Stamp delivered warnings after re-validation."""
        ...

    def delete(self, name: str, ident: str, now: int, *,
               expired_only: bool) -> None:
        """Delete one reservation after re-validation."""
        ...

    def force_delete(self, name: str, reason: str) -> None:
        """Force-delete one problem entry."""
        ...

    def init_image(self) -> dict[str, object]:
        """Provision the image, or refuse."""
        ...


def proc_in_use(path: Path, proc: Path = Path("/proc"), *,
                strict: bool = False) -> list[str]:
    """Evidence a reservation shell is in use; absence of /proc blocks.

    Every process is checked for open files (``fd``), ``cwd``, ``exe``,
    chroot ``root``, memory-``maps`` pathnames, and ``mountinfo`` mounts
    at or under the shell or bind mounts of anything inside it. A bind
    is recognised by the scratch filesystem device and its root inside
    that filesystem, taken from the caller's own mount table, so a
    container that sees only the bound work directory still counts.

    Vanishing processes are ignored. With ``strict`` (the root helper),
    a process whose evidence cannot be read is itself evidence: root
    can read every task, so unreadable means the negative is unproven.
    The unprivileged client leaves ``strict`` off, because other users'
    tasks are routinely unreadable there and the helper re-checks.
    """
    target = str(path)
    try:
        pids = sorted((p for p in proc.iterdir() if p.name.isdigit()),
                      key=lambda p: int(p.name))
    except OSError:
        return ["proc-unavailable"]
    evidence: list[str] = []

    def unreadable(pid: Path, kind: str, exc: OSError) -> None:
        if strict and not isinstance(
                exc, (FileNotFoundError, NotADirectoryError, ProcessLookupError)):
            evidence.append(f"pid {pid.name} {kind} unreadable: {exc}")

    def reference(rows: Sequence[MountRow]) -> MountRow | None:
        found = [r for r in rows if r.mountpoint == str(path.parent)]
        return found[-1] if found else None

    own: MountRow | None = None
    try:
        own = reference(parse_mountinfo_rows(
            (proc / "self" / "mountinfo").read_text(encoding="utf-8")))
    except OSError:
        own = None
    for pid in pids:
        links = [(kind, pid / kind) for kind in ("cwd", "exe", "root")]
        try:
            links += [(f"fd {link.name}", link)
                      for link in sorted((pid / "fd").iterdir(),
                                         key=lambda p: p.name)]
        except OSError as exc:
            unreadable(pid, "fd", exc)
        for label, link in links:
            try:
                dest = os.readlink(link).removesuffix(" (deleted)")
            except OSError as exc:
                unreadable(pid, label, exc)
                continue
            if _under(dest, target):
                evidence.append(f"pid {pid.name} {label} {dest}")
        try:
            maps = (pid / "maps").read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            unreadable(pid, "maps", exc)
            maps = ""
        for line in maps.splitlines():
            fields = line.split(None, 5)
            if len(fields) == 6:
                dest = _unescape_proc(
                    fields[5].strip().removesuffix(" (deleted)"))
                if _under(dest, target):
                    evidence.append(f"pid {pid.name} maps {dest}")
                    break
        try:
            rows = parse_mountinfo_rows(
                (pid / "mountinfo").read_text(encoding="utf-8", errors="replace"))
        except OSError as exc:
            unreadable(pid, "mountinfo", exc)
            rows = ()
        ref = own or reference(rows)
        for row in rows:
            if _under(row.mountpoint, target):
                evidence.append(
                    f"pid {pid.name} mountinfo mount {row.mountpoint}")
            elif ref is not None and row.device == ref.device and _under(
                    row.root, (ref.root.rstrip("/") + "/" + path.name)
                    if ref.root != "/" else "/" + path.name):
                evidence.append(
                    f"pid {pid.name} mountinfo bind {row.root} "
                    f"on {row.mountpoint}")
            elif ref is None and row.fstype == "btrfs" \
                    and _under(row.root, "/" + path.name):
                evidence.append(
                    f"pid {pid.name} mountinfo bind {row.root} "
                    f"on {row.mountpoint}")
        if len(evidence) >= 32:
            break
    return evidence[:32]


def agentctl_notify(agent: str, text: str) -> bool:
    """Deliver with ``agentctl send``; the only agent message path used here."""
    handle = tempfile.NamedTemporaryFile(
        "w", encoding="utf-8", suffix=".txt", delete=False)
    try:
        handle.write(text)
        handle.close()
        result = subprocess.run(
            ["agentctl", "send", agent, "--file", handle.name],
            capture_output=True, text=True, timeout=120, check=False)
        return result.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False
    finally:
        handle.close()
        os.unlink(handle.name)


def agentctl_live(agent: str) -> bool:
    """True only on positive running evidence; no record is not live.

    The status text is a human surface, so this is deliberately narrow;
    callers that know a better registry check should inject one.
    """
    try:
        result = subprocess.run(
            ["agentctl", "status", agent], capture_output=True, text=True,
            timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return False
    if result.returncode != 0:
        return False
    return bool(re.search(r'"lifecycle"\s*:\s*"running"|lifecycle[:=] ?running\b',
                          result.stdout))


Notifier = Callable[[str, str], bool]


@dataclass
class Service:
    """Decision logic over a backend, with clock and effects injected by callers."""

    config: Config
    backend: Backend
    notify: Notifier = agentctl_notify
    in_use: Callable[[Path], list[str]] = proc_in_use
    owner_live: Callable[[str], bool] = agentctl_live
    _lock_depth: int = field(default=0, repr=False)

    @contextmanager
    def _locked(self) -> Iterator[None]:
        if self._lock_depth:
            self._lock_depth += 1
            try:
                yield
            finally:
                self._lock_depth -= 1
            return
        self.config.state_dir.mkdir(parents=True, exist_ok=True)
        fd = os.open(self.config.state_dir / "mutation.lock",
                     os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            self._lock_depth = 1
            yield
        finally:
            self._lock_depth = 0
            os.close(fd)

    def _audit(self, row: Mapping[str, object]) -> None:
        self.config.state_dir.mkdir(parents=True, exist_ok=True)
        with open(self.config.state_dir / "audit.jsonl", "a", encoding="utf-8") as handle:
            handle.write(json.dumps(dict(row), sort_keys=True) + "\n")

    def _find(self, name: str) -> Entry:
        validate_name(name)
        for entry in self.backend.entries():
            if entry.name == name:
                return entry
        raise ScratchError(f"reservation {name} does not exist")

    def create(self, name: str, purpose: str, owner: str, lane: str, readme: str,
               ttl_seconds: int, quota_bytes: int, now: int) -> dict[str, object]:
        """Create one reservation after re-validation."""
        with self._locked():
            reservation = make_reservation(
                self.config, name, purpose, owner, lane, readme,
                ttl_seconds, quota_bytes, now)
            check_admission(self.config, self.backend.entries(), reservation)
            self.backend.create(reservation)
            self._audit({"event": "create", "at": now, "name": name,
                         "uuid": reservation.uuid})
            return self._row(Entry(name, "valid", None, reservation), now)

    def _row(self, entry: Entry, now: int) -> dict[str, object]:
        shell = self.config.mount / entry.name
        row: dict[str, object] = {
            "name": entry.name, "status": entry.status, "reason": entry.reason,
            "path": str(shell), "work": str(shell / "work"),
            "qgroup_bytes": entry.qgroup_bytes,
            "purpose": None, "owner": None, "lane": None, "age_seconds": None,
            "expires_at": None, "expires": None, "seconds_left": None,
            "ttl_seconds": None, "quota_bytes": None, "renewals": None,
            "uuid": None,
        }
        r = entry.reservation
        if r is not None:
            row.update(
                purpose=r.purpose, owner=r.owner, lane=r.lane, uuid=r.uuid,
                age_seconds=now - r.created_at, expires_at=r.expires_at,
                expires=iso(r.expires_at), seconds_left=r.expires_at - now,
                ttl_seconds=r.ttl_seconds, quota_bytes=r.quota_bytes,
                renewals=len(r.renewals), created_at=r.created_at)
        return row

    def list_rows(self, now: int) -> list[dict[str, object]]:
        """Return report rows for every entry."""
        return [self._row(e, now) for e in self.backend.entries()]

    def renew(self, name: str, ttl_seconds: int, reason: str | None,
              now: int) -> dict[str, object]:
        """Renew one reservation after re-validation."""
        with self._locked():
            entry = self._find(name)
            if entry.status != "valid" or entry.reservation is None:
                raise ScratchError(f"cannot renew {name}: {entry.status} ({entry.reason})")
            updated = self.backend.renew(
                name, entry.reservation.uuid, now, ttl_seconds, reason)
            self._audit({"event": "renew", "at": now, "name": name,
                         "uuid": updated.uuid, "reason": reason})
            return self._row(Entry(name, "valid", None, updated,
                                   entry.qgroup_bytes), now)

    def release(self, name: str, now: int, *, yes: bool) -> dict[str, object]:
        """Report or delete one valid reservation."""
        entry = self._find(name)
        if entry.status != "valid" or entry.reservation is None:
            raise ScratchError(
                f"cannot release {name}: {entry.status} ({entry.reason}); problem "
                "entries are reported, never auto-deleted (a human may force-release)")
        if not yes:
            return {**self._row(entry, now), "action": "would_release"}
        with self._locked():
            evidence = self.in_use(self.config.mount / name)
            if evidence:
                raise ScratchError(f"cannot release {name}: in use ({'; '.join(evidence)})")
            self.backend.delete(name, entry.reservation.uuid, now, expired_only=False)
            self._audit({"event": "release", "at": now, "name": name,
                         "uuid": entry.reservation.uuid})
            return {"name": name, "action": "released", "uuid": entry.reservation.uuid}

    def force_release(self, name: str, reason: str, now: int) -> dict[str, object]:
        """Problem entries only; the CLI enforces the interactive human gate."""
        _check_text(reason, "reason", 500, one_line=True)
        with self._locked():
            entry = self._find(name)
            if entry.status == "valid":
                raise ScratchError(f"{name} is valid; use ordinary release")
            if entry.status == "foreign":
                raise ScratchError(
                    f"cannot force-release foreign entry {name}; a human must "
                    "inspect it in the image first")
            evidence = self.in_use(self.config.mount / name)
            if evidence:
                raise ScratchError(f"cannot force-release {name}: in use ({'; '.join(evidence)})")
            self.backend.force_delete(name, reason)
            self._audit({"event": "force_release", "at": now, "name": name,
                         "status": entry.status, "reason": reason})
            return {"name": name, "action": "force_released", "status": entry.status}

    def _deliver(self, r: Reservation, now: int, kind: str) -> tuple[str, str] | None:
        text = (
            f"agent-scratch {kind}: reservation {r.name} ({r.purpose}), lane "
            f"{r.lane}, expires {iso(r.expires_at)} ({r.expires_at - now} "
            f"seconds from this warning), quota {r.quota_bytes} bytes, work "
            f"{self.config.mount / r.name / 'work'}. Renew: agent-scratch renew "
            f"{r.name} --ttl 3d. Release: agent-scratch release {r.name} --yes.")
        if self.notify(r.owner, text):
            return r.owner, "owner"
        coord = self.config.coordinator
        if coord and coord != r.owner and self.notify(coord, text):
            return coord, "coordinator"
        return None

    def reap(self, now: int, *, apply: bool) -> tuple[list[dict[str, object]], bool]:
        """Dry by default. Returns report rows and whether the run is clean."""
        with self._locked():
            rows: list[dict[str, object]] = []
            clean = True
            for entry in self.backend.entries():
                try:
                    row, ok = self._reap_one(entry, now, apply=apply)
                except ScratchError as exc:  # one bad entry never blocks the rest
                    row, ok = {"name": entry.name, "action": "problem",
                               "status": entry.status, "reason": str(exc)}, False
                rows.append(row)
                clean = clean and ok
                if apply:
                    self._audit({"event": "reap", "at": now, **row})
            if apply:
                self._escalate_problems(rows, now)
            return rows, clean

    def _escalate_problems(self, rows: Sequence[dict[str, object]], now: int) -> None:
        """First-seen state outside the image; it can never change a TTL."""
        path = self.config.state_dir / "problems.json"
        try:
            state = loads_json(path.read_bytes()) if path.is_file() else {}
        except (ValueError, ScratchError):
            state = {}
        if not isinstance(state, dict):
            state = {}
        current: dict[str, object] = {}
        for row in rows:
            if row.get("action") != "problem":
                continue
            name = str(row["name"])
            old = state.get(name)
            first = int(old["first_seen"]) if isinstance(old, dict) \
                and _is_int(old.get("first_seen")) else now
            last = int(old["last_warned"]) if isinstance(old, dict) \
                and _is_int(old.get("last_warned")) else 0
            current[name] = {"first_seen": first, "last_warned": last}
            row["first_seen"] = first
            row["age_seconds"] = now - first
            if self.config.coordinator and (last == 0 or now - last >= 7 * DAY):
                if self.notify(self.config.coordinator,
                               f"agent-scratch problem entry {name}: "
                               f"{row.get('status')} {row.get('reason')}; it will "
                               "not be auto-deleted."):
                    current[name] = {"first_seen": first, "last_warned": now}
        path.write_text(json.dumps(current, indent=1, sort_keys=True) + "\n",
                        encoding="utf-8")

    def _reap_one(self, entry: Entry, now: int, *,
                  apply: bool) -> tuple[dict[str, object], bool]:
        base = self._row(entry, now)
        r = entry.reservation
        if entry.status != "valid" or r is None:
            return {**base, "action": "problem"}, False
        stamped = {w.threshold_seconds for w in r.warnings}
        if now < r.expires_at:
            due = [t for t in WARNING_THRESHOLDS
                    if t < r.ttl_seconds and r.expires_at - now <= t and t not in stamped]
            if not due:
                return {**base, "action": "live"}, True
            if not apply:
                return {**base, "action": "would_warn", "thresholds": due}, True
            sent = self._deliver(r, now, "expiry warning")
            if sent is None:
                return {**base, "action": "problem",
                        "reason": "warning undeliverable"}, False
            self.backend.stamp(r.name, r.uuid, due, now, sent[0], sent[1])
            return {**base, "action": "warned", "thresholds": due,
                    "via": sent[1]}, True
        # Expired. A warning first sent at or after expiry buys 24 hours.
        if not any(w.sent_at < r.expires_at for w in r.warnings):
            post = [w.sent_at for w in r.warnings]
            if not post:
                if not apply:
                    return {**base, "action": "deferred",
                            "reason": "expired unwarned; would warn and defer 24h"}, False
                sent = self._deliver(r, now, "expired without a prior warning")
                if sent is None:
                    return {**base, "action": "problem",
                            "reason": "expiry warning undeliverable"}, False
                self.backend.stamp(r.name, r.uuid, [0], now, sent[0], sent[1])
                return {**base, "action": "deferred", "via": sent[1],
                        "reason": "missed warning; deletion deferred 24h",
                        "deferred_until": now + MISSED_WARNING_DEFERRAL_SECONDS}, False
            until = min(post) + MISSED_WARNING_DEFERRAL_SECONDS
            if now < until:
                return {**base, "action": "deferred",
                        "reason": "missed-warning deferral", "deferred_until": until}, False
        evidence = self.in_use(self.config.mount / r.name)
        if evidence or self.owner_live(r.owner):
            reason = (f"in use ({'; '.join(evidence)})" if evidence
                      else f"owner {r.owner} is live")
            return {**base, "action": "deferred", "reason": reason}, False
        if not apply:
            return {**base, "action": "would_delete"}, True
        self.backend.delete(r.name, r.uuid, now, expired_only=True)
        return {**base, "action": "deleted"}, True






