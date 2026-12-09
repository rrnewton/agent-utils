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
HELPER_PATH = Path("/usr/local/libexec/agent-scratch-helper")
HELPER_VERSION = "1"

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
RESERVED_NAMES = frozenset({"validate", "lost+found"})
_SLUG = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?\Z")
_OWNER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")


class ScratchError(RuntimeError):
    """A reservation, configuration, or backend refusal with a remedy."""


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
        if not isinstance(raw, str) or not Path(raw).is_absolute():
            raise ScratchError(f"config {name} must be an absolute path")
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
    quota_mode = value.get("quota_mode", "simple")
    if quota_mode not in ("simple", "full"):
        raise ScratchError("config quota_mode must be simple or full")
    return Config(
        image=path("image"), mount=path("mount"), state_dir=path("state_dir"),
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


def load_config(path: Path = CONFIG_PATH, *, require_root: bool = False) -> Config:
    """Read configuration; the helper additionally requires a root-owned file."""
    try:
        info = path.lstat()
    except OSError as exc:
        raise ScratchError(f"no configuration at {path}: {exc}; run agent-scratch init") from exc
    if require_root and (info.st_uid != 0 or info.st_mode & 0o022 or not path.is_file()):
        raise ScratchError(f"configuration {path} must be a root-owned file, not group/other writable")
    try:
        return parse_config(json.loads(path.read_text(encoding="utf-8")))
    except (OSError, ValueError) as exc:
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
    if not isinstance(renewals_raw, list) or len(renewals_raw) > 1000:
        raise ScratchError("metadata renewals must be a list of at most 1000")
    if not isinstance(warnings_raw, list) or len(warnings_raw) > 1000:
        raise ScratchError("metadata warnings must be a list of at most 1000")
    renewals: list[Renewal] = []
    for item in renewals_raw:
        if not isinstance(item, dict) or set(item) != {
                "at", "previous_expires_at", "expires_at", "ttl_seconds", "reason"}:
            raise ScratchError("metadata renewal has wrong fields")
        reason = item.get("reason")
        if reason is not None and not isinstance(reason, str):
            raise ScratchError("metadata renewal reason must be a string or null")
        renewals.append(Renewal(
            _field_int(item, "at", 0, 2**62),
            _field_int(item, "previous_expires_at", 0, 2**62),
            _field_int(item, "expires_at", 0, 2**62),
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
        warnings.append(Warning(
            threshold, _field_int(item, "sent_at", 0, 2**62),
            _field_str(item, "to"), via))
    result = Reservation(
        name=name, uuid=ident,
        purpose=_check_text(_field_str(value, "purpose"), "purpose", 160, one_line=True),
        owner=owner,
        lane=_check_text(_field_str(value, "lane"), "lane", 128, one_line=True),
        readme=_check_text(_field_str(value, "readme"), "readme", 2000),
        uid=_field_int(value, "uid", 1, 2**31 - 1),
        created_at=_field_int(value, "created_at", 0, 2**62),
        expires_at=_field_int(value, "expires_at", 0, 2**62),
        ttl_seconds=_field_int(value, "ttl_seconds", MIN_TTL_SECONDS, MAX_TTL_SECONDS),
        quota_bytes=_field_int(value, "quota_bytes", MIN_QUOTA_BYTES, MAX_QUOTA_BYTES),
        renewals=tuple(renewals), warnings=tuple(warnings))
    if result.expires_at <= result.created_at:
        raise ScratchError("metadata expires_at must be after created_at")
    if result.expires_at - result.created_at > COMPILED_MAX_LIFETIME_SECONDS:
        raise ScratchError("metadata expiry exceeds the compiled cumulative lifetime cap")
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
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        if os.fstat(fd).st_size > METADATA_LIMIT:
            raise ScratchError("metadata exceeds 64KiB")
        data = os.read(fd, METADATA_LIMIT + 1)
    finally:
        os.close(fd)
    return reservation_from_json(json.loads(data.decode("utf-8")), name)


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
                parsed = json.loads(raw.read_text(encoding="utf-8"))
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
    expires = now + ttl_seconds  # from now, never added to the old expiry
    if expires - old.created_at > config.max_lifetime_seconds:
        raise ScratchError(
            "renewal refused: expiry would exceed the cumulative lifetime cap "
            f"of {config.max_lifetime_seconds} seconds from creation")
    if reason is not None:
        _check_text(reason, "reason", 500, one_line=True)
    return replace(
        old, expires_at=expires, ttl_seconds=ttl_seconds, warnings=(),
        renewals=(*old.renewals, Renewal(now, old.expires_at, expires, ttl_seconds, reason)))


def stamp_warnings(
    old: Reservation, thresholds: Sequence[int], now: int, to: str, via: str
) -> Reservation:
    """Return a record with warning stamps."""
    kept = tuple(w for w in old.warnings if w.threshold_seconds not in thresholds)
    return replace(old, warnings=kept + tuple(
        Warning(t, now, to, via) for t in thresholds))


def _fsync_dir(path: Path) -> None:
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _write_atomic(path: Path, text: str) -> None:
    tmp = path.with_name(path.name + ".tmp")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o444)
    try:
        os.write(fd, text.encode("utf-8"))
        os.fsync(fd)
    finally:
        os.close(fd)
    os.chmod(tmp, 0o444)
    os.replace(tmp, path)


def render_readme(r: Reservation) -> str:
    """Render the human README copy."""
    return (
        f"# {r.name}\n\n{r.readme}\n\n"
        f"- Purpose: {r.purpose}\n- Owner: {r.owner}\n- Lane: {r.lane}\n"
        f"- Expires: {iso(r.expires_at)}\n- Quota bytes: {r.quota_bytes}\n"
        "- Writable directory: work/ (the reservation root is read-only)\n"
        "- Metadata authority: reservation.json; this file is a rendered copy.\n")


def write_metadata(shell: Path, r: Reservation) -> None:
    """Atomically write metadata and README."""
    _write_atomic(shell / "reservation.json",
                  json.dumps(r.to_json(), indent=1, sort_keys=True) + "\n")
    _write_atomic(shell / "README.md", render_readme(r))
    _fsync_dir(shell)


def iso(epoch: int) -> str:
    """Render epoch seconds in UTC."""
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_mountinfo(text: str, mount: Path) -> str | None:
    """Filesystem type of the topmost mount at ``mount``, or None."""
    found: str | None = None
    for line in text.splitlines():
        fields = line.split()
        if len(fields) > 6 and fields[4] == str(mount) and "-" in fields:
            found = fields[fields.index("-") + 1]
    return found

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


def proc_in_use(path: Path, proc: Path = Path("/proc")) -> list[str]:
    """Open-file and cwd evidence under ``path``; absence of /proc blocks."""
    target = str(path)
    try:
        pids = [p for p in proc.iterdir() if p.name.isdigit()]
    except OSError:
        return ["proc-unavailable"]
    evidence: list[str] = []
    for pid in pids:
        links = [pid / "cwd", pid / "exe"]
        try:
            links += sorted((pid / "fd").iterdir())
        except OSError:
            pass  # another user's fd directory; the served uid's are readable
        for link in links:
            try:
                dest = os.readlink(link).removesuffix(" (deleted)")
            except OSError:
                continue
            if dest == target or dest.startswith(target + "/"):
                evidence.append(f"pid {pid.name} {link.name} {dest}")
                break
    return evidence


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
            state = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}
        except ValueError:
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






