"""Warm-slot deadlines: a finished slot kept past handoff as a cache.

This is the first slice of ``#3343 warm-slot-timer``, and it's narrow on
purpose. Teardown at handoff stays the default, so keeping a slot takes
an explicit coordinator request with a duration and a reason, and the
retirement sweep honours that deadline. When the deadline passes the
block simply lifts: the existing coordinator-run ``retire-pending`` or
``finisher --apply`` removes the slot through ordinary remove, with
every guard intact. Nothing here deletes anything, evicts under
pressure, or matches a warm slot to a new lane.

A record is a generation-bound sidecar under
``control/warm/<machine>/<slot>/warm.<generation>.json``, following the
outputs pattern rather than adding a registry field or an event kind
the other edition would have to learn in the same breath. A collection
that grows with use gets its own directory, and the directory carries
its own lock, never the registry's. Readers validate strictly and
check the identity on every read, because a record somebody can't
parse must never expose a slot: the caller turns ``WarmError`` into a
named block, the way an unreadable hold already blocks.

The other retirement queue reads this same record, so the field set,
the timestamp spelling, and the blocked-reason wording here are a
contract between the editions, not a Python convenience.
"""

from __future__ import annotations

import contextlib
import datetime as dt
import fcntl
import json
import os
import re
import stat
import tempfile
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path

SCHEMA = "wrkslots/warm-slot/v1"
#: A cache kept for a weekend is plausible and one kept for a month is a
#: leak with a justification attached, so a request runs at most a
#: week. There's no default: the plan's default-duration question
#: needs recycle hit rates rather than a guess, and this slice only
#: makes requests and renewals countable.
MIN_DURATION_SECONDS = 1
MAX_DURATION_SECONDS = 7 * 86_400
MAX_REASON_CHARS = 500
MAX_RENEWALS = 128
MAX_CHECKOUTS = 64
_RECORD_CAP = 1024 * 1024
_HASH_RE = re.compile(r"[0-9a-f]{64}\Z")
_SHA_RE = re.compile(r"[0-9a-f]{40}\Z")
_NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}\Z")
_AGENT_RE = re.compile(r"[a-z][a-z0-9-]{0,31}\Z")
# The writer's one spelling, so both editions judge the same strings:
# UTC, second precision, an explicit +00:00.
_TIMESTAMP_RE = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\+00:00\Z")
_RECORD_NAME_RE = re.compile(r"warm\.([1-9][0-9]*)\.json\Z")

_FIELDS = frozenset(
    {
        "schema",
        "machine",
        "slot",
        "generation",
        "agent",
        "requested_at",
        "expires_at",
        "duration_seconds",
        "reason",
        "last_used_at",
        "renewals",
        "declaration_sha256",
        "handoff_sha256",
        "handoff_read_sequence",
        "checkouts",
    }
)
_TERM_FIELDS = frozenset(
    {"requested_at", "expires_at", "duration_seconds", "reason"}
)
_CHECKOUT_FIELDS = frozenset({"name", "head", "landed_ref", "start_point"})


class WarmError(ValueError):
    """A warm record or request refused by name."""


@dataclass(frozen=True)
class WarmTerm:
    """One coordinator request: when, for how long, and why."""

    requested_at: dt.datetime
    expires_at: dt.datetime
    duration_seconds: int
    reason: str

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {
            "requested_at": format_timestamp(self.requested_at),
            "expires_at": format_timestamp(self.expires_at),
            "duration_seconds": self.duration_seconds,
            "reason": self.reason,
        }


@dataclass(frozen=True)
class WarmCheckout:
    """One checkout as the request proved it, for future matchmaking."""

    name: str
    head: str
    landed_ref: str
    start_point: str

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {
            "name": self.name,
            "head": self.head,
            "landed_ref": self.landed_ref,
            "start_point": self.start_point,
        }


@dataclass(frozen=True)
class WarmRecord:
    """One generation's warm deadline and the state it was granted on.

    ``requested_at`` is the first request and ``last_used_at`` is seeded
    there; nothing records a real use until matchmaking exists, and a
    renewal isn't a use, so neither moves on renewal. ``expires_at``,
    ``duration_seconds``, and ``reason`` carry the current term, which
    is the last entry of ``renewals`` when a coordinator renewed. The
    checkout, declaration, and handoff snapshot is what the latest
    request re-proved, so the report can tell a cache entry from a slot
    somebody wrote into after asking.
    """

    machine: str
    slot: str
    generation: int
    agent: str
    requested_at: dt.datetime
    expires_at: dt.datetime
    duration_seconds: int
    reason: str
    last_used_at: dt.datetime
    renewals: tuple[WarmTerm, ...]
    declaration_sha256: str
    handoff_sha256: str
    handoff_read_sequence: int
    checkouts: tuple[WarmCheckout, ...]

    def expired(self, now: dt.datetime) -> bool:
        """Whether the deadline has passed; the deadline itself expires."""

        return now >= self.expires_at

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {
            "schema": SCHEMA,
            "machine": self.machine,
            "slot": self.slot,
            "generation": self.generation,
            "agent": self.agent,
            "requested_at": format_timestamp(self.requested_at),
            "expires_at": format_timestamp(self.expires_at),
            "duration_seconds": self.duration_seconds,
            "reason": self.reason,
            "last_used_at": format_timestamp(self.last_used_at),
            "renewals": [term.to_obj() for term in self.renewals],
            "declaration_sha256": self.declaration_sha256,
            "handoff_sha256": self.handoff_sha256,
            "handoff_read_sequence": self.handoff_read_sequence,
            "checkouts": [checkout.to_obj() for checkout in self.checkouts],
        }


@dataclass(frozen=True)
class SlotWarm:
    """Where one slot generation's warm record lives."""

    directory: Path
    machine: str
    slot: str
    generation: int

    @property
    def path(self) -> Path:
        """Path."""
        return self.directory / f"warm.{self.generation}.json"


def slot_warm(control: Path, machine: str, slot: str, generation: int) -> SlotWarm:
    """One generation's warm record, outside the slot and the registry.

    The caller has already validated the names.
    """

    return SlotWarm(
        directory=control / "warm" / machine / slot,
        machine=machine,
        slot=slot,
        generation=generation,
    )


def discover(control: Path, machine: str) -> tuple[SlotWarm, ...]:
    """Every canonical warm record for one machine, stale ones included.

    Recycle orphaning a record is information the report lists rather
    than dropping, so discovery doesn't consult the registry. Files
    that aren't a canonical ``warm.<generation>.json`` under a valid
    slot name aren't records, exactly as the outputs readers only ever
    read their exact path.
    """

    root = control / "warm" / machine
    try:
        slot_directories = sorted(root.iterdir(), key=lambda item: item.name)
    except FileNotFoundError:
        return ()
    except OSError as exc:
        raise WarmError(f"cannot list the warm records: {exc}") from exc
    found: list[SlotWarm] = []
    for directory in slot_directories:
        if not _NAME_RE.match(directory.name) or directory.is_symlink():
            continue
        if not directory.is_dir():
            continue
        try:
            entries = sorted(directory.iterdir(), key=lambda item: item.name)
        except OSError as exc:
            raise WarmError(f"cannot list the warm records: {exc}") from exc
        for entry in entries:
            matched = _RECORD_NAME_RE.match(entry.name)
            if matched is None:
                continue
            found.append(
                SlotWarm(
                    directory=directory,
                    machine=machine,
                    slot=directory.name,
                    generation=int(matched.group(1)),
                )
            )
    return tuple(sorted(found, key=lambda item: (item.slot, item.generation)))


def format_timestamp(moment: dt.datetime) -> str:
    """The record's one timestamp spelling: UTC, second precision."""

    return moment.astimezone(dt.timezone.utc).isoformat(timespec="seconds")


def _parse_timestamp(value: object, label: str) -> dt.datetime:
    if not isinstance(value, str) or not _TIMESTAMP_RE.match(value):
        raise WarmError(
            f"the warm record's {label} isn't a UTC timestamp in the "
            "writer's spelling (YYYY-MM-DDTHH:MM:SS+00:00)"
        )
    try:
        return dt.datetime.fromisoformat(value)
    except ValueError as exc:
        raise WarmError(f"the warm record's {label} isn't a real time") from exc


def validate_duration(value: object) -> int:
    """Validate duration."""
    if (
        not isinstance(value, int)
        or isinstance(value, bool)
        or not MIN_DURATION_SECONDS <= value <= MAX_DURATION_SECONDS
    ):
        raise WarmError(
            f"a warm duration runs between {MIN_DURATION_SECONDS} and "
            f"{MAX_DURATION_SECONDS} seconds (a week); there's no default, "
            "because nobody has measured a recycle hit rate yet"
        )
    return value


def validate_reason(value: object) -> str:
    """Validate reason."""
    if not isinstance(value, str):
        raise WarmError("a warm reason is one non-empty line of text")
    reason = value.strip()
    if (
        not reason
        or len(reason) > MAX_REASON_CHARS
        or any(ord(char) < 32 or ord(char) == 127 for char in reason)
    ):
        raise WarmError(
            f"a warm reason is one non-empty line of at most "
            f"{MAX_REASON_CHARS} characters, with no control characters"
        )
    return reason


def make_term(now: dt.datetime, duration_seconds: int, reason: str) -> WarmTerm:
    """One request term, normalized the way the record stores it.

    Truncating to the second before adding the duration keeps
    ``expires_at`` exactly ``requested_at`` plus the duration, which is
    an identity the strict reader re-proves.
    """

    requested = now.astimezone(dt.timezone.utc).replace(microsecond=0)
    duration = validate_duration(duration_seconds)
    return WarmTerm(
        requested_at=requested,
        expires_at=requested + dt.timedelta(seconds=duration),
        duration_seconds=duration,
        reason=validate_reason(reason),
    )


def blocked_reason(record: WarmRecord) -> str:
    """The retirement block, in the words both editions share.

    It sits beside ``slot is held: ...`` in the same queue, so it keeps
    that shape and names the deadline a coordinator is waiting on.
    """

    return (
        f"slot is warm until {format_timestamp(record.expires_at)}: "
        f"{record.reason}"
    )


def unreadable_reason(error: WarmError) -> str:
    """The block a malformed record earns, in both editions' words."""

    return f"slot has an unreadable warm record: {error}"


@contextlib.contextmanager
def locked(location: SlotWarm) -> Iterator[None]:
    """Serialize requests for one slot under the warm directory's lock.

    Never the registry's lock: judging eligibility runs the checkout
    and census checks, and holding a mutation lock through them would
    stall every other slot on the host.
    """

    location.directory.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(location.directory / ".lock", os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        yield
    finally:
        os.close(descriptor)


def write(location: SlotWarm, record: WarmRecord) -> None:
    """Publish one record atomically, the outputs writers' way."""

    if (record.machine, record.slot, record.generation) != (
        location.machine,
        location.slot,
        location.generation,
    ):
        raise WarmError("the warm record doesn't belong at this path")
    path = location.path
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(
        prefix=path.name + ".", suffix=".tmp", dir=str(path.parent)
    )
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(record.to_obj(), handle, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temporary)
        raise


def _term_from(value: object, label: str) -> WarmTerm:
    if not isinstance(value, dict) or set(value) != _TERM_FIELDS:
        raise WarmError(
            f"the warm record's {label} doesn't hold exactly requested_at, "
            "expires_at, duration_seconds, reason"
        )
    term = WarmTerm(
        requested_at=_parse_timestamp(value["requested_at"], f"{label}.requested_at"),
        expires_at=_parse_timestamp(value["expires_at"], f"{label}.expires_at"),
        duration_seconds=validate_duration(value["duration_seconds"]),
        reason=validate_reason(value["reason"]),
    )
    if term.reason != value["reason"]:
        raise WarmError(f"the warm record's {label}.reason isn't stored trimmed")
    if term.expires_at != term.requested_at + dt.timedelta(
        seconds=term.duration_seconds
    ):
        raise WarmError(
            f"the warm record's {label} deadline isn't its request plus its duration"
        )
    return term


def _checkouts_from(value: object) -> tuple[WarmCheckout, ...]:
    if not isinstance(value, list) or not value or len(value) > MAX_CHECKOUTS:
        raise WarmError(
            f"the warm record's checkouts isn't a list of 1 to {MAX_CHECKOUTS}"
        )
    checkouts: list[WarmCheckout] = []
    for index, entry in enumerate(value):
        if not isinstance(entry, dict) or set(entry) != _CHECKOUT_FIELDS:
            raise WarmError(
                f"the warm record's checkouts[{index}] doesn't hold exactly "
                "name, head, landed_ref, start_point"
            )
        name = entry["name"]
        head = entry["head"]
        landed = entry["landed_ref"]
        start = entry["start_point"]
        if (
            not isinstance(name, str)
            or not _NAME_RE.match(name)
            or not isinstance(head, str)
            or not _SHA_RE.match(head)
            or not isinstance(start, str)
            or not _SHA_RE.match(start)
            or not isinstance(landed, str)
            or not landed
            or len(landed) > 512
            or any(ord(char) < 33 or ord(char) == 127 for char in landed)
        ):
            raise WarmError(
                f"the warm record's checkouts[{index}] doesn't name a checkout, "
                "two commit ids, and a landed ref"
            )
        checkouts.append(
            WarmCheckout(name=name, head=head, landed_ref=landed, start_point=start)
        )
    if len({item.name for item in checkouts}) != len(checkouts):
        raise WarmError("the warm record names one checkout twice")
    return tuple(checkouts)


def _record_from(
    document: Mapping[str, object], location: SlotWarm, expected_agent: str | None
) -> WarmRecord:
    if set(document) != _FIELDS:
        raise WarmError(f"the warm record doesn't hold exactly the {SCHEMA} fields")
    expected: dict[str, object] = {
        "schema": SCHEMA,
        "machine": location.machine,
        "slot": location.slot,
        "generation": location.generation,
    }
    if expected_agent is not None:
        expected["agent"] = expected_agent
    for key, want in expected.items():
        if document.get(key) != want or isinstance(document.get(key), bool):
            raise WarmError(
                f"the warm record names {key} {document.get(key)!r}, not "
                f"{want!r}; a record from another slot, agent, or generation "
                "proves nothing about this one"
            )
    agent = document["agent"]
    if not isinstance(agent, str) or not _AGENT_RE.match(agent) or agent == "archive":
        raise WarmError("the warm record names no usable agent")
    requested = _parse_timestamp(document["requested_at"], "requested_at")
    expires = _parse_timestamp(document["expires_at"], "expires_at")
    last_used = _parse_timestamp(document["last_used_at"], "last_used_at")
    duration = validate_duration(document["duration_seconds"])
    reason = validate_reason(document["reason"])
    if reason != document["reason"]:
        raise WarmError("the warm record's reason isn't stored trimmed")
    raw_renewals = document["renewals"]
    if not isinstance(raw_renewals, list) or len(raw_renewals) > MAX_RENEWALS:
        raise WarmError(
            f"the warm record's renewals isn't a list of at most {MAX_RENEWALS}"
        )
    renewals = tuple(
        _term_from(entry, f"renewals[{index}]")
        for index, entry in enumerate(raw_renewals)
    )
    # The top level is the current term, so it has to agree with the
    # last renewal when there is one and with the first request when
    # there isn't. A record whose deadline no request explains is
    # exactly the silent replacement renewals exist to prevent.
    if renewals:
        latest = renewals[-1]
        if (expires, duration, reason) != (
            latest.expires_at,
            latest.duration_seconds,
            latest.reason,
        ):
            raise WarmError(
                "the warm record's deadline isn't the one its last renewal set"
            )
    elif expires != requested + dt.timedelta(seconds=duration):
        raise WarmError(
            "the warm record's deadline isn't its request plus its duration"
        )
    if last_used != requested:
        raise WarmError(
            "the warm record's last_used_at isn't seeded at its first request; "
            "nothing records a real use yet"
        )
    declaration = document["declaration_sha256"]
    handoff = document["handoff_sha256"]
    sequence = document["handoff_read_sequence"]
    if (
        not isinstance(declaration, str)
        or not _HASH_RE.match(declaration)
        or not isinstance(handoff, str)
        or not _HASH_RE.match(handoff)
    ):
        raise WarmError("the warm record names no declaration and handoff digests")
    if not isinstance(sequence, int) or isinstance(sequence, bool) or sequence < 1:
        raise WarmError("the warm record names no handoff read sequence")
    return WarmRecord(
        machine=location.machine,
        slot=location.slot,
        generation=location.generation,
        agent=agent,
        requested_at=requested,
        expires_at=expires,
        duration_seconds=duration,
        reason=reason,
        last_used_at=last_used,
        renewals=renewals,
        declaration_sha256=declaration,
        handoff_sha256=handoff,
        handoff_read_sequence=sequence,
        checkouts=_checkouts_from(document["checkouts"]),
    )


def load(
    location: SlotWarm, *, expected_agent: str | None = None
) -> WarmRecord | None:
    """This generation's warm record, strictly, or ``None`` when absent.

    The path's machine, slot, and generation are identity-checked on
    every read, and so is the agent when the caller knows the current
    row. Discovery passes no agent, because a stale record's agent is
    part of what the report wants to say. Error text carries no path:
    both editions must block in the same words, and the caller already
    knows where it looked.
    """

    path = location.path
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise WarmError(
            f"the warm record can't be inspected: {exc.strerror or exc}"
        ) from exc
    if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
        raise WarmError("the warm record isn't a regular file")
    if info.st_size > _RECORD_CAP:
        raise WarmError(
            f"the warm record is {info.st_size} bytes, over the record cap"
        )
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise WarmError(
            f"the warm record can't be read: {exc.strerror or exc}"
        ) from exc
    except UnicodeError as exc:
        raise WarmError("the warm record isn't UTF-8") from exc
    try:
        value = json.loads(text)
    except json.JSONDecodeError as exc:
        raise WarmError("the warm record isn't valid JSON") from exc
    if not isinstance(value, dict):
        raise WarmError("the warm record isn't a JSON object")
    return _record_from(value, location, expected_agent)
