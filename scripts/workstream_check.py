#!/usr/bin/env python3
"""Alarm when a workstream record has nobody on it, or no recent progress.

A hand-kept register loses workstreams: a topic falls out of the list, no lane
owns it, and nothing says so (#2954 workstream-registry). This read-only
checker reads the machine-readable workstream records in one or more tracker
directories plus one ``agentctl list`` JSON capture per host registry, and
emits the nightly section: active workstreams, alarms, paused workstreams
waiting on their trigger, orphan lanes, and the diff against a baseline.

Records are tracker issues selected by ``issue_type: workstream`` (or a
``type: workstream``) or a ``workstream`` label -- the interim seed shape is an
epic with that label. Those parsed fields decide the claim, either kind field
included, so a title about workstreams isn't a claim to be one, while a block
that won't parse and mentions the word, literally or through the escapes the
parser would have decoded, still fails closed, because nobody can know who
claimed what there. The record is the fenced ``yaml`` block in the issue:
id, title, goal, origin, priority_source, state, coordinator, hosts, lanes,
last_progress, next_step, stop_condition, resume_trigger, closure, notes, and
``mirror_of`` for a mirror stub. Unknown fields are tolerated; a malformed
record is refused by file and field, never skipped.

Lanes: ``hosts`` are labels, matched to the repeated
``--agents-json HOST=FILE`` captures. A lane is live when an agent of that name
exists in a capture for one of the record's hosts and its ``lifecycle`` is
neither ``stopped`` nor ``archived``; an idle agent is live. The pinned
capture shape is what ``agentctl list`` prints today (JSON by default, there
is no ``--json`` flag): a top-level list of rows carrying ``name``,
``lifecycle`` and, when probed, ``agent_status``. A ``{"agents": [...]}``
wrapper is also accepted. Other row fields are ignored, so tokens, paths and
purposes in a capture never reach this report.

Progress: ``last_progress`` starts with an ISO date, or a full ISO timestamp,
optionally followed by prose. The alarm boundary is a calendar one in
America/New_York: an active record with no closure alarms when its progress
date is on or before today minus two days, so progress today or yesterday is
always fresh whatever the hour. A timestamp also yields an exact age in
seconds; a date alone yields only an age in days, because the instant is not
known and inventing one would be a false reading. A naive timestamp is read
as Eastern.

Mirror stubs: a record with ``mirror_of: ws-<slug>`` is a stub, and its own id
may be that same slug. An active stub alarms when the owning record is absent
or paused, frozen or done, and any stub carrying lanes alarms. An active
record naming more than one host with no stub anywhere is a warning, not an
alarm: no input maps a host to a team, so more than one host label is the
available proxy for spanning teams, and a warning is the honest strength.

Diff: there is no git here. ``--write-baseline FILE`` stores the current
records as a schema-1 snapshot, and ``--baseline FILE`` diffs a later run
against it (added, removed, and per-field changes), keyed by id, stub-or-owning
and issue file name so the same id in two trackers stays two records.

``--json`` keeps stdout to one document either way. A clean run and a run
with alarms both print the schema-1 report, because alarms are the answer
rather than a failure of the checker; a bad command line or a bad input
prints one ``workstream-check-error/v1`` document instead, carrying every
problem as a path, a field and a message, beside the same words on stderr
and the same exit code. A value somebody named must not be empty, either, and
refuses by name: ``--tracker=`` isn't the current directory, and an empty
``--write-baseline=`` isn't a baseline nobody asked for. A lone surrogate in a
capture, a baseline or a claimed record refuses the same way, since no strict
caller can read it back and text mode can't print it at all, and so does JSON
nested 128 or more levels deep, because a decoder accepts far deeper than
the encoder can write back; a name that isn't UTF-8 is the operating system's
rather than the file's fault, so it's shown byte-escaped instead. Two records
with one shown key refuse before any baseline is read or written, since that
key is the identity the report publishes, and a report, a document or the
help that cannot be written exits 2 whatever it carried, with stderr left
best effort so commentary that couldn't land never moves a verdict. A
tracker directory nobody could list refuses by its real error too, rather
than counting as an empty one, since the fallback exists for empty and a
nightly shouldn't pass over records nobody read. A FIFO, a device or a
socket where a file belongs refuses by name in every position -- an issue
record, a capture, a baseline or a baseline target -- rather than hanging
the nightly, spending memory, or discarding a snapshot the report then
claims exists.

Exit 0 clean (warnings allowed), 1 on any alarm, 2 on a parse or input error
or on output that cannot be written.

Usage:
    agentctl list > /tmp/lanes-primary.json
    python3 scripts/workstream_check.py --tracker . --tracker ../other \\
        --agents-json 'primary host=/tmp/lanes-primary.json' \\
        --baseline ~/.local/state/workstreams.json --json
    python3 scripts/workstream_check.py --tracker . \\
        --agents-json 'primary host=/tmp/lanes-primary.json' \\
        --write-baseline ~/.local/state/workstreams.json
"""

from __future__ import annotations

import argparse
import errno
import json
import math
import os
import re
import stat
import sys
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import NoReturn, TextIO
from zoneinfo import ZoneInfo

EASTERN = ZoneInfo("America/New_York")
STATES = ("active", "paused", "frozen", "done")
DEAD_LIFECYCLES = ("stopped", "archived", "launch_failed", "failed")
# Snapshot fields, in report order.
SNAPSHOT_FIELDS = (
    "title", "state", "coordinator", "hosts", "lanes", "mirror_of",
    "last_progress", "next_step", "resume_trigger", "closure",
)
# Deepest JSON nesting refused, so 127 levels is the most accepted. The
# suite's strict JSON reader draws the line here too, and legitimate
# captures and baselines nest a handful of levels.
JSON_MAX_DEPTH = 128

Object = dict[str, object]


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Only names from the operating system reach here -- a file's contents
    refuse a lone surrogate instead (``_loads_json``,
    ``_reject_surrogates``) -- and a name that isn't UTF-8 arrives
    surrogateescaped, which no strict JSON caller can read and a UTF-8
    stdout can't print. Byte-escaping it is what the rest of the suite
    shows, and matching keeps the raw spelling, so an escaped
    host label never becomes a label a record could name. Valid text,
    astral characters included, is unchanged.
    """
    if not any(0xD800 <= ord(char) <= 0xDFFF for char in text):
        return text
    return "".join(f"\\u{ord(char):04x}" if 0xD800 <= ord(char) <= 0xDFFF else char
                   for char in text)


@dataclass
class InputError(Exception):
    path: str
    field_name: str
    message: str

    def __post_init__(self) -> None:
        # Every error is shown, on stderr and usually in the document, and
        # its path or message can carry a name that isn't UTF-8 -- a
        # baseline path inside an OSError, a bad word argparse echoes back.
        self.path, self.field_name, self.message = (
            _shown(self.path), _shown(self.field_name), _shown(self.message))

    def __str__(self) -> str:
        return f"{self.path}: field {self.field_name}: {self.message}"


@dataclass
class Record:
    id: str
    state: str
    source: Path
    tracker: str
    title: str = ""
    coordinator: str = ""
    hosts: list[str] = field(default_factory=list)
    lanes: list[str] = field(default_factory=list)
    mirror_of: str = ""
    last_progress: str = ""
    next_step: str = ""
    resume_trigger: str = ""
    closure: str = ""
    fields: dict[str, object] = field(default_factory=dict)
    progress_date: date | None = None
    progress_at: datetime | None = None
    live_lanes: list[str] = field(default_factory=list)
    missing_lanes: list[str] = field(default_factory=list)

    @property
    def is_stub(self) -> bool:
        return bool(self.mirror_of)

    @property
    def key(self) -> str:
        return f"{self.id}::{'stub' if self.is_stub else 'owning'}::{self.source.name}"


@dataclass
class Agent:
    name: str
    lifecycle: str
    agent_status: str = ""

    @property
    def live(self) -> bool:
        return self.lifecycle not in DEAD_LIFECYCLES


def _unquote(text: str) -> str:
    text = text.strip()
    if len(text) >= 2 and text[0] == "'" and text[-1] == "'":
        return text[1:-1].replace("''", "'")
    if len(text) >= 2 and text[0] == '"' and text[-1] == '"':
        try:
            value: object = json.loads(text)
        except json.JSONDecodeError:
            return text[1:-1]
        return value if isinstance(value, str) else text
    return text


def _split_inline_list(inner: str, path: Path, name: str) -> list[str]:
    items: list[str] = []
    current, quote, escaped = "", "", False
    for char in inner:
        if escaped:
            current, escaped = current + char, False
        elif char == "\\" and quote == '"':
            current, escaped = current + char, True
        elif quote:
            current += char
            if char == quote:
                quote = ""
        elif char in "'\"":
            current, quote = current + char, char
        elif char == ",":
            items.append(current)
            current = ""
        else:
            current += char
    if quote:
        raise InputError(str(path), name, "unterminated quote in inline list")
    if current.strip() or items:
        items.append(current)
    return [_unquote(item) for item in items if item.strip()]


def _scalar_or_list(text: str, path: Path, name: str) -> str | list[str] | None:
    text = text.strip()
    if text in ("", "~", "null", "Null", "NULL"):
        return None if text else ""
    if text.startswith("["):
        if not text.endswith("]"):
            raise InputError(str(path), name, f"unterminated inline list: {text!r}")
        return _split_inline_list(text[1:-1], path, name)
    return _unquote(text)


def parse_block(lines: list[str], path: Path, where: str) -> dict[str, str | list[str] | None]:
    """The flat YAML subset tracker records use: scalars, lists, block scalars.

    This is deliberately not a YAML library. Records are flat, the checker must
    run on a bare host, and a shape outside the subset should be refused by
    field name rather than half-read. Indented lines either continue a block
    scalar, supply ``- item`` list entries, or continue a plain scalar.
    """
    out: dict[str, str | list[str] | None] = {}
    current = ""
    block_scalar = False
    for raw in lines:
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw[:1] in (" ", "\t") or (current and (raw.startswith("- ") or raw == "-")):
            line = raw.strip()
            if not current:
                raise InputError(str(path), where, f"indented line with no field: {line!r}")
            value = out[current]
            if line.startswith("- ") or line == "-":
                if value in ("", None):
                    value = out[current] = []
                if not isinstance(value, list):
                    raise InputError(str(path), current, "list item under a scalar field")
                value.append(_unquote(line[1:].strip()))
            elif block_scalar or isinstance(value, str):
                joined = f"{value} {line}".strip() if isinstance(value, str) else line
                out[current] = joined
            else:
                raise InputError(str(path), current, f"cannot read indented line: {line!r}")
            continue
        match = re.match(r"^([A-Za-z_][A-Za-z0-9_-]*):(?:\s+(.*))?$", raw)
        if match is None:
            raise InputError(str(path), where, f"unreadable line: {raw!r}")
        current, rest = match.group(1), (match.group(2) or "").strip()
        if current in out:
            raise InputError(str(path), current, "field appears twice")
        block_scalar = rest in ("|", ">", "|-", ">-", "|+", ">+")
        out[current] = "" if block_scalar else _scalar_or_list(rest, path, current)
    return out


_PROGRESS = re.compile(
    r"^(\d{4}-\d{2}-\d{2})"
    r"(?:[T ](\d{2}:\d{2}(?::\d{2}(?:\.\d{1,6})?)?(?:Z|z|[+-]\d{2}:?\d{2})?))?"
    r"(?=$|[^0-9A-Za-z])"
)


def parse_last_progress(value: str, path: Path) -> tuple[date, datetime | None]:
    """Leading ISO date, or full ISO timestamp, then optional prose."""
    match = _PROGRESS.match(value.strip())
    if match is None:
        raise InputError(
            str(path), "last_progress",
            f"must start with YYYY-MM-DD or a full ISO timestamp: {value!r}",
        )
    try:
        day = date.fromisoformat(match.group(1))
    except ValueError:
        raise InputError(str(path), "last_progress", f"not a real date: {value!r}") from None
    stamp = match.group(2)
    if stamp is None:
        # A T straight after the date was meant as a timestamp, not as prose.
        if value.strip()[10:11] in ("T", "t"):
            raise InputError(str(path), "last_progress", f"unreadable timestamp: {value!r}")
        return day, None
    text = f"{match.group(1)}T{stamp}".replace("z", "Z")
    text = text[:-1] + "+00:00" if text.endswith("Z") else text
    text = re.sub(r"([+-]\d{2})(\d{2})$", r"\1:\2", text)
    try:
        instant = datetime.fromisoformat(text)
    except ValueError:
        raise InputError(str(path), "last_progress", f"unreadable timestamp: {value!r}") from None
    if instant.tzinfo is None:
        instant = instant.replace(tzinfo=EASTERN)
    try:
        return instant.astimezone(EASTERN).date(), instant
    except OverflowError:
        raise InputError(str(path), "last_progress",
                         f"timestamp leaves the calendar in Eastern: {value!r}") from None


def parse_now(value: str) -> datetime:
    text = value.strip()
    if re.fullmatch(r"\d{4}-\d{2}-\d{2}", text):
        instant = datetime.combine(date.fromisoformat(text), datetime.min.time(), EASTERN)
    else:
        instant = datetime.fromisoformat(
            text[:-1] + "+00:00" if text.endswith(("Z", "z")) else text)
        if instant.tzinfo is None:
            instant = instant.replace(tzinfo=EASTERN)
    # Everything a later step asks of the instant, asked once here: its
    # Eastern day, that day minus two for the stale boundary, its UTC form
    # for the report, and its epoch reading for a capture's age. An instant
    # at either end of the calendar parses fine and overflows at one of
    # these, which would traceback at the exit that means alarms.
    try:
        instant.astimezone(EASTERN).date() - timedelta(days=2)
        instant.astimezone(timezone.utc)
        instant.timestamp()
    except (OverflowError, OSError, ValueError):
        raise ValueError(f"instant is too near the end of the calendar: {value!r}") from None
    return instant


def _open_regular(path: Path, *, writing: bool = False) -> tuple[int, os.stat_result]:
    """A descriptor for the regular file at ``path``, or the refusal it earns.

    Discovery hands over names without statting them, because a read-only
    directory won't allow it and that refusal belongs to the file; this is
    where the question gets picked back up, once, for an issue record, a
    capture, a baseline and a baseline target alike. Statting a name and
    opening it afterwards wouldn't settle anything, since a swap between
    the two re-opens exactly the hang the look was meant to prevent.

    The open is nonblocking first and the descriptor answers for itself
    after, in the shape the rest of the suite uses. A FIFO with nobody
    attached would hang an ordinary open for ever, while a FIFO with a
    writer would happily read as a stream -- the descriptor refuses both
    without consuming whatever the writer put there -- and ``/dev/null``
    and ``/dev/zero`` refuse by name instead of counting as a file that
    said nothing or spending memory until the checker tracebacks at the
    exit that means alarms. What the kernel refuses keeps its real error,
    a socket's ``ENXIO`` and a denied directory's ``EACCES`` included, and
    a directory keeps the ``EISDIR`` an ordinary open gave it, which needs
    saying here because a descriptor open of a directory succeeds. Links
    aren't refused: a link to a regular file is the ordinary spelling in
    every one of these positions, so this isn't an ``O_NOFOLLOW`` change.

    Writing creates with the mode an ordinary create used, so the umask
    still decides a new baseline's permissions, and it opens without
    truncation. Regularity comes first and truncation second, because a
    FIFO with a reader standing by shouldn't receive a baseline and
    ``/dev/null`` shouldn't report a snapshot nobody wrote; a FIFO with
    nobody attached never gets that far, since its open refuses as
    ``ENXIO``. An existing target keeps its permissions and its inode, so
    a link still points at the file that grew the snapshot. No size cap
    comes with this and the write still isn't atomic: choosing a bound for
    a genuinely huge regular file is a different decision, and so is
    durability.
    """
    flags = os.O_CLOEXEC | os.O_NONBLOCK | (
        os.O_WRONLY | os.O_CREAT if writing else os.O_RDONLY)
    descriptor = os.open(path, flags, 0o666)
    try:
        info = os.fstat(descriptor)
        if stat.S_ISDIR(info.st_mode):
            raise IsADirectoryError(errno.EISDIR, os.strerror(errno.EISDIR), str(path))
        if not stat.S_ISREG(info.st_mode):
            raise OSError(errno.EINVAL, "not a regular file", str(path))
        if writing:
            os.ftruncate(descriptor, 0)
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor, info


def _issue_files(tracker: Path) -> list[Path]:
    """The tracker's issue files, from the first candidate that has any.

    Each candidate is listed explicitly, because ``is_dir`` and ``glob``
    can't tell unreadable from empty and don't even agree across
    interpreters: on Python 3.12 ``is_dir`` raises for a chmod-000
    tracker or a name that's too long, which tracebacked at the exit
    that means alarms, while a newer Python swallows both, and ``glob``
    swallows a permission error everywhere, so an unreadable preferred
    directory looked empty and a fallback beside it got read, reported
    clean and written into a baseline in its place. Missing, not a
    directory and genuinely without Markdown keep falling through, since
    an empty directory is what the fallback exists for; any other
    ``OSError`` refuses by the tracker and the real error, so the other
    trackers' problems still join the same document.

    The tracker itself is only statted, never listed up front, and the
    stat names a too-long name or a symlink loop by the path somebody
    actually gave rather than by a candidate under it. An execute-only
    tracker whose issues can be listed therefore still runs. The listed
    paths go back to the loader, because a second listing there would
    re-open the same question if access changed between the two calls,
    and matching names by their suffix keeps exactly what the glob
    matched, hidden files included, without statting an entry a
    read-only directory won't let anybody open -- that refusal belongs
    to the file itself when the loader reads it.
    """
    missing = "no .minibeads/issues, issues, or issue files here"
    try:
        os.stat(tracker)
    except (FileNotFoundError, NotADirectoryError):
        raise InputError(str(tracker), "tracker", missing) from None
    except OSError as error:
        raise InputError(str(tracker), "tracker", str(error)) from None
    for candidate in (tracker / ".minibeads" / "issues", tracker / "issues", tracker):
        try:
            with os.scandir(candidate) as entries:
                names = [entry.name for entry in entries
                         if entry.name.endswith(".md")]
        except (FileNotFoundError, NotADirectoryError):
            continue
        except OSError as error:
            raise InputError(str(tracker), "tracker", str(error)) from None
        if names:
            return sorted(candidate / name for name in names)
    raise InputError(str(tracker), "tracker", missing)


def _string(fields: dict[str, str | list[str] | None], name: str, path: Path) -> str:
    value = fields.get(name)
    if value is None:
        return ""
    if isinstance(value, list):
        raise InputError(str(path), name, "must be a scalar, not a list")
    return value.strip()


def _strings(fields: dict[str, str | list[str] | None], name: str, path: Path) -> list[str]:
    value = fields.get(name)
    if value is None or value == "":
        return []
    if isinstance(value, str):
        return [value.strip()] if value.strip() else []
    if not all(isinstance(item, str) and item.strip() for item in value):
        raise InputError(str(path), name, "must be a list of nonempty names")
    return [item.strip() for item in value]


def _reject_surrogates(fields: dict[str, str | list[str] | None], path: Path) -> None:
    """Refuse a lone surrogate in a claimed file's parsed fields, by field.

    Quoted YAML goes through the JSON loader in ``_unquote``, so
    ``"\\ud800"`` decodes to a character no strict caller can read back
    and a UTF-8 stdout can't print, which would traceback text mode at
    the exit that means alarms. The claimed fields are checked whole,
    unknown and shadowed ones included, because which field reaches the
    report depends on the rest of the record; an unclaimed file never
    gets here, since it isn't this checker's. A valid pair is one astral
    character by now and a single-quoted escape is literal text.
    """
    for name, value in fields.items():
        values = value if isinstance(value, list) else [value] if value else []
        if any(0xD800 <= ord(char) <= 0xDFFF for item in values for char in item):
            raise InputError(str(path), name, "lone surrogate in a quoted string")


def _record(path: Path, tracker: str, front: dict[str, str | list[str] | None],
            body: str) -> Record:
    fences = re.findall(r"^```yaml[ \t]*\n(.*?)^```[ \t]*$", body, re.M | re.S)
    blocks = [fence for fence in fences if re.search(r"^(id|state):", fence, re.M)]
    if len(blocks) != 1:
        raise InputError(str(path), "yaml",
                         f"expected one yaml record block with id/state, found {len(blocks)}")
    fields = parse_block(blocks[0].splitlines(), path, "yaml")
    _reject_surrogates(fields, path)
    record = Record(
        id=_string(fields, "id", path), state=_string(fields, "state", path),
        source=path, tracker=tracker,
        title=_string(fields, "title", path) or _string(front, "title", path),
        coordinator=_string(fields, "coordinator", path),
        hosts=_strings(fields, "hosts", path), lanes=_strings(fields, "lanes", path),
        mirror_of=_string(fields, "mirror_of", path),
        last_progress=_string(fields, "last_progress", path),
        next_step=_string(fields, "next_step", path),
        resume_trigger=_string(fields, "resume_trigger", path),
        closure=_string(fields, "closure", path),
        fields={str(k): v for k, v in fields.items()},
    )
    if not record.id:
        raise InputError(str(path), "id", "required")
    if record.state not in STATES:
        raise InputError(str(path), "state",
                         f"must be one of {', '.join(STATES)}: {record.state!r}")
    if not record.is_stub and not record.coordinator:
        raise InputError(str(path), "coordinator", "required")
    if record.state == "active" and not record.is_stub and not record.last_progress:
        raise InputError(str(path), "last_progress", "required when active")
    if record.state == "paused" and not record.is_stub and not record.resume_trigger:
        raise InputError(str(path), "resume_trigger", "required when paused")
    if record.state in ("frozen", "done") and not record.is_stub and not record.closure:
        raise InputError(str(path), "closure", f"required when {record.state}")
    if record.last_progress:
        record.progress_date, record.progress_at = parse_last_progress(record.last_progress, path)
    return record


def _claims_workstream(front: dict[str, str | list[str] | None]) -> bool:
    """Whether parsed frontmatter claims a workstream record.

    Either kind field and the labels decide it, never the raw text: a title
    about workstreams claims nothing, while an escaped
    ``"work\\u0073tream"`` the parser decoded claims a record the raw text
    never spells. A list holding the word counts too, so
    ``issue_type: [workstream]`` stays this checker's to refuse instead of
    slipping past as malformed noise. Selection and refusal both ask this
    one question, so a file can't be nobody's when it's clean and this
    checker's when something beside the claim is malformed.
    """
    for name in ("issue_type", "type", "labels"):
        value = front.get(name)
        values = value if isinstance(value, list) \
            else [value] if isinstance(value, str) else []
        if any(item.strip() == "workstream" for item in values):
            return True
    return False


_ESCAPE = re.compile(r"\\u([0-9a-fA-F]{4})")


def _mentions_workstream(raw: str) -> bool:
    """Whether an unparseable block mentions the word, escapes included.

    The fail-closed rule can't know who claimed what in a block nobody can
    inspect, so it has to see the claim the parser would have decoded:
    ``"work\\u0073tream"`` counts exactly as the literal word, in a title
    or a comment too, because the rule was always that crude here. A
    doubled backslash stays a backslash in front of the letter, so the
    literal escape the parser would have kept doesn't spell the word.
    """
    return "workstream" in _ESCAPE.sub(lambda match: chr(int(match.group(1), 16)), raw)


def load_trackers(trackers: list[str]) -> tuple[list[Record], list[InputError]]:
    records: list[Record] = []
    errors: list[InputError] = []
    for name in trackers:
        try:
            paths = _issue_files(Path(name))
        except InputError as error:
            errors.append(error)
            continue
        for path in paths:
            try:
                descriptor, _ = _open_regular(path)
                with os.fdopen(descriptor, encoding="utf-8", errors="replace") as handle:
                    text = handle.read()
            except OSError as error:
                # An issue file nobody could read hasn't been checked, and
                # its claim can't be known either, so this fails closed.
                errors.append(InputError(str(path), "tracker", str(error)))
                continue
            match = re.match(r"^---\n(.*?)\n---(?:\n|$)", text, re.S)
            if match is None:
                continue  # not an issue file at all; it makes no workstream claim
            try:
                front = parse_block(match.group(1).splitlines(), path, "frontmatter")
            except InputError as error:
                # A block that won't parse can't say who claimed what, so
                # the mention alone fails closed here and nowhere else.
                if _mentions_workstream(match.group(1)):
                    errors.append(error)
                continue
            try:
                # Each deciding field is read on its own. Joining the kind
                # fields with `or` let a nonempty issue_type shadow type
                # entirely, so a clean type claim was nobody's record
                # while the same file with malformed labels was this
                # checker's to refuse.
                if "labels" in front:
                    _strings(front, "labels", path)
                _string(front, "issue_type", path)
                _string(front, "type", path)
            except InputError as error:
                # Only a file whose fields claim a workstream is this
                # checker's to refuse; the rest of the tracker isn't.
                if _claims_workstream(front):
                    errors.append(error)
                continue
            if not _claims_workstream(front):
                continue
            try:
                _reject_surrogates(front, path)
                records.append(_record(path, name, front, text[match.end():]))
            except InputError as error:
                errors.append(error)
    owning: dict[str, Record] = {}
    for record in records:
        if record.is_stub:
            continue
        if record.id in owning:
            errors.append(InputError(
                str(record.source), "id",
                f"owning record {record.id} also in {owning[record.id].source}"))
        owning[record.id] = record
    # The shown key is the identity the report publishes, so a collision
    # refuses here, before any baseline is read or written, rather than
    # only where persistence happens to notice: a caller that keys the
    # plain report's records would otherwise lose one in silence, a
    # diff would do the same, and a write would produce a baseline this
    # checker's own loader refuses. Every record is asked, because no
    # kind is safe. Byte-escaping can make the collision (\xff.md beside
    # a file literally named \udcff.md), two stubs can simply share an
    # id and a file name, and the delimiter itself can do it with plain
    # ASCII: nothing keeps :: out of an id or a file name, so different
    # splits of one key collide with no duplicate id anywhere, owning
    # against owning included. The one pairing left alone is an owning
    # id already seen under that same key, whose key repeats only
    # because the id does; the duplicate above named that record. Every
    # other record past the first under a key draws the key error, so a
    # colliding key is always named, though a duplicate that was
    # already represented under it isn't the record that draws it.
    keyed: dict[str, Record] = {}
    owning_ids: dict[str, set[str]] = {}
    for record in records:
        key = _shown(record.key)
        first = keyed.get(key)
        if first is None:
            keyed[key] = record
        elif record.is_stub or record.id not in owning_ids.get(key, set()):
            errors.append(InputError(
                str(record.source), "key",
                f"shown key {key} also in {first.source}; "
                "rename an issue file so the key is unique"))
        if not record.is_stub:
            owning_ids.setdefault(key, set()).add(record.id)
    records.sort(key=lambda r: (r.id, r.is_stub, str(r.source)))
    return records, errors


def _scan_json_text(text: str) -> None:
    """Refuse a lone surrogate or deep nesting in JSON, before decoding.

    Scanned first for the reason the agentctl profiles loader gives: a
    decoded document has already lost a discarded duplicate key, and an
    ignored capture field should refuse here just as NaN in one already
    does. The depth bound rides in the same string-aware walk, so
    brackets inside a string never count. Bounding the text also gives
    the same answer on every interpreter, which catching the encoder
    wouldn't: the gate's Python 3.12 decodes a baseline field nested
    990 deep and then dies writing it back, while a newer Python runs
    it and the loader itself only refuses around 10,000. Escapes
    outside strings are the decoder's to refuse, as is any other
    malformed JSON this scan lets through. A valid pair and a literal
    ``\\\\ud800`` pass, because neither is a surrogate.
    """
    digits = "0123456789abcdefABCDEF"
    index = 0
    depth = 0
    while index < len(text):
        character = text[index]
        index += 1
        if 0xD800 <= ord(character) <= 0xDFFF:
            raise ValueError("lone surrogate in JSON text")
        if character in "[{":
            depth += 1
            if depth >= JSON_MAX_DEPTH:
                raise ValueError(
                    f"JSON nested {JSON_MAX_DEPTH} or more levels deep")
            continue
        if character in "]}":
            # A closer with nothing open is the decoder's to refuse; it
            # mustn't buy headroom for the nesting that follows it.
            depth = max(0, depth - 1)
            continue
        if character != '"':
            continue
        while index < len(text):
            character = text[index]
            index += 1
            if 0xD800 <= ord(character) <= 0xDFFF:
                raise ValueError("lone surrogate in JSON text")
            if character == '"':
                break
            if character != "\\" or index >= len(text):
                continue
            escape = text[index]
            index += 1
            if escape != "u":
                continue
            spelled = text[index:index + 4]
            if len(spelled) < 4 or any(digit not in digits for digit in spelled):
                continue  # not an escape the decoder will accept either
            code = int(spelled, 16)
            index += 4
            if 0xD800 <= code <= 0xDBFF:
                following = text[index:index + 6]
                if (len(following) == 6 and following[:2] == "\\u"
                        and all(digit in digits for digit in following[2:])
                        and 0xDC00 <= int(following[2:], 16) <= 0xDFFF):
                    index += 6
                else:
                    raise ValueError("lone surrogate in JSON escape")
            elif 0xDC00 <= code <= 0xDFFF:
                raise ValueError("lone surrogate in JSON escape")


def _loads_json(text: str) -> object:
    """JSON a strict caller would read back, or a ValueError.

    Python's loader accepts NaN and Infinity, turns 1e999 into an
    infinity, decodes a lone surrogate escape the writer would put
    straight back out, nests far deeper than its encoder can write back,
    and raises a plain ValueError past its integer-digit limit. The
    first ones would reach stdout inside a diff or an orphan, where
    --json promised one document a strict caller can parse and text
    mode couldn't print the surrogate at all, while the deep field
    would traceback at the final print, after a baseline write had
    already replaced its target. All of them refuse here, so both
    files answer by path and field before a diff or a write can use them.
    """
    def constant(name: str) -> float:
        raise ValueError(f"non-finite JSON constant: {name}")

    def number(reading: str) -> float:
        value = float(reading)
        if not math.isfinite(value):
            raise ValueError(f"non-finite JSON number: {reading}")
        return value

    _scan_json_text(text)
    return json.loads(text, parse_constant=constant, parse_float=number)


def load_agents(specs: list[str]) -> tuple[dict[str, dict[str, Agent]], list[InputError],
                                             dict[str, float]]:
    registries: dict[str, dict[str, Agent]] = {}
    errors: list[InputError] = []
    captured_at: dict[str, float] = {}
    for spec in specs:
        host, separator, filename = spec.partition("=")
        if not separator or not host.strip() or not filename.strip():
            errors.append(InputError(spec, "agents-json", "expected HOST=FILE"))
            continue
        host, path = host.strip(), Path(filename.strip())
        if host in registries:
            errors.append(InputError(str(path), "agents-json", f"host {host!r} given twice"))
            continue
        try:
            # The age comes from the descriptor that's already open, so a
            # capture replaced or removed after the read cannot race the
            # age check or crash it, and a link's own mtime never counts.
            descriptor, info = _open_regular(path)
            captured = info.st_mtime
            with os.fdopen(descriptor, encoding="utf-8") as handle:
                document: object = _loads_json(handle.read())
        except (OSError, ValueError, RecursionError) as error:
            errors.append(InputError(str(path), "agents-json", str(error)))
            continue
        rows: object = document.get("agents") if isinstance(document, dict) else document
        if not isinstance(rows, list):
            errors.append(InputError(str(path), "agents",
                                     "expected agentctl list output: a list of agent rows"))
            continue
        agents: dict[str, Agent] = {}
        for index, row in enumerate(rows):
            if not isinstance(row, dict):
                errors.append(InputError(str(path), f"agents[{index}]", "row is not an object"))
                continue
            name, lifecycle = row.get("name"), row.get("lifecycle")
            if not isinstance(name, str) or not name:
                errors.append(InputError(str(path), f"agents[{index}].name", "required string"))
                continue
            if not isinstance(lifecycle, str) or not lifecycle:
                errors.append(InputError(str(path), f"agents[{index}].lifecycle",
                                         "required string, as agentctl list prints it"))
                continue
            if name in agents:
                errors.append(InputError(str(path), f"agents[{index}].name",
                                         f"agent {name!r} appears twice"))
                continue
            status = row.get("agent_status")
            agents[name] = Agent(name, lifecycle, status if isinstance(status, str) else "")
        registries[host] = agents
        captured_at[host] = captured
    return registries, errors, captured_at


def _note(kind: str, record: Record | None, detail: str,
          host: str = "", lane: str = "") -> Object:
    # A source or a host label can be a name that isn't UTF-8; the record
    # and capture contents beside them already refused any surrogate.
    note: Object = {"kind": kind, "id": record.id if record else "",
                    "detail": _shown(detail),
                    "source": _shown(str(record.source)) if record else ""}
    if host:
        note["host"] = _shown(host)
    if lane:
        note["lane"] = lane
    return note


def check(records: list[Record], registries: dict[str, dict[str, Agent]],
          now: datetime) -> tuple[list[Object], list[Object], list[Object]]:
    """Alarms, warnings and orphan lanes. Mutates each record's lane split."""
    alarms: list[Object] = []
    warnings: list[Object] = []
    owning = {r.id: r for r in records if not r.is_stub}
    claimed: set[tuple[str, str]] = set()
    today = now.astimezone(EASTERN).date()
    for record in records:
        if not record.is_stub:
            for lane in record.lanes:
                live_on = [h for h in record.hosts
                           if lane in registries.get(h, {}) and registries[h][lane].live]
                for host in record.hosts:
                    if lane in registries.get(host, {}):
                        claimed.add((host, lane))
                (record.live_lanes if live_on else record.missing_lanes).append(lane)
    for record in records:
        if record.is_stub:
            if record.lanes:
                alarms.append(_note("stub_has_lanes", record,
                                    f"mirror stub of {record.mirror_of} carries lanes "
                                    f"{', '.join(record.lanes)}; lanes belong to the owning record"))
            if record.state == "active":
                owner = owning.get(record.mirror_of)
                if owner is None:
                    alarms.append(_note("stub_owning_absent", record,
                                        f"active stub, owning record {record.mirror_of} absent "
                                        "from the trackers given"))
                elif owner.state != "active":
                    alarms.append(_note("stub_owning_not_active", record,
                                        f"active stub, owning record {owner.id} is {owner.state}"))
            continue
        if record.state != "active":
            continue
        for host in record.hosts:
            if host not in registries:
                alarms.append(_note("missing_lane_input", record,
                                    f"no --agents-json capture for host {host!r}", host=host))
        if not record.live_lanes:
            alarms.append(_note("no_live_lane", record, "active with no live mapped lane"))
        for lane in record.missing_lanes:
            alarms.append(_note("missing_lane", record,
                                f"lane {lane!r} is not live on {', '.join(record.hosts) or 'any host'}",
                                lane=lane))
        if (not record.closure and record.progress_date is not None
                and record.progress_date <= today - timedelta(days=2)):
            alarms.append(_note("stale_progress", record,
                                f"last progress {record.progress_date.isoformat()} (Eastern), "
                                f"today {today.isoformat()}; yesterday or today would be fresh"))
        if len(record.hosts) > 1 and record.fields.get("mirror") != "single-tracker" and not any(r.mirror_of == record.id for r in records):
            warnings.append(_note("active_without_mirror_stub", record,
                                  f"active on {len(record.hosts)} hosts "
                                  f"({', '.join(record.hosts)}) with no mirror stub"))
    orphans: list[Object] = []
    for host in sorted(registries):
        for name in sorted(registries[host]):
            agent = registries[host][name]
            if agent.live and (host, name) not in claimed:
                orphan = _note("orphan_lane", None,
                               f"live lane {name!r} on {host!r} "
                               f"(lifecycle {agent.lifecycle}"
                               f"{', ' + agent.agent_status if agent.agent_status else ''}) "
                               "is mapped to no workstream", host=host, lane=name)
                orphans.append(orphan)
                alarms.append(orphan)
    def sort_key(note: Object) -> tuple[str, str, str, str, str]:
        return (str(note["id"]), str(note["kind"]), str(note.get("host", "")),
                str(note.get("lane", "")), str(note["source"]))

    return sorted(alarms, key=sort_key), sorted(warnings, key=sort_key), orphans


def _snapshot(record: Record) -> Object:
    # The shown key and source are the persisted ones, so a baseline for a
    # file whose name isn't UTF-8 reads back as the same record rather
    # than as one removed and one added.
    values: Object = {"id": record.id, "key": _shown(record.key),
                      "source": _shown(str(record.source))}
    for name in SNAPSHOT_FIELDS:
        values[name] = list(getattr(record, name)) if name in ("hosts", "lanes") \
            else getattr(record, name)
    return values


def baseline_document(records: list[Record], now: datetime) -> Object:
    return {"schema": 1, "kind": "workstream-baseline",
            "written_at": now.astimezone(timezone.utc).isoformat(),
            "records": [_snapshot(r) for r in records]}


def load_baseline(path: Path) -> tuple[str, dict[str, Object]]:
    try:
        descriptor, _ = _open_regular(path)
        with os.fdopen(descriptor, encoding="utf-8") as handle:
            document: object = _loads_json(handle.read())
    except (OSError, ValueError, RecursionError) as error:
        raise InputError(str(path), "baseline", str(error)) from None
    if not isinstance(document, dict) or document.get("schema") != 1:
        raise InputError(str(path), "schema", "expected a schema-1 workstream baseline")
    rows = document.get("records")
    if not isinstance(rows, list):
        raise InputError(str(path), "records", "expected a list")
    out: dict[str, Object] = {}
    for index, row in enumerate(rows):
        if not isinstance(row, dict) or not isinstance(row.get("key"), str):
            raise InputError(str(path), f"records[{index}].key", "required string")
        if str(row["key"]) in out:
            raise InputError(str(path), f"records[{index}].key", "key appears twice")
        out[str(row["key"])] = {str(k): v for k, v in row.items()}
    written = document.get("written_at")
    return (written if isinstance(written, str) else ""), out


def diff_baseline(records: list[Record], path: Path) -> Object:
    written_at, before = load_baseline(path)
    # load_trackers already refused a shown-key collision, so keying the
    # snapshots here can't lose a record, and a baseline the checker
    # writes isn't one its own loader would refuse for a repeated key.
    after = {str(snapshot["key"]): snapshot
             for snapshot in (_snapshot(record) for record in records)}
    changed: list[Object] = []
    for key in sorted(before.keys() & after.keys()):
        changes: Object = {name: {"from": before[key].get(name), "to": after[key].get(name)}
                           for name in SNAPSHOT_FIELDS
                           if before[key].get(name) != after[key].get(name)}
        if changes:
            changed.append({"id": after[key]["id"], "key": key, "changes": changes})
    return {"baseline": _shown(str(path)), "baseline_written_at": written_at,
            "added": [{"id": after[k]["id"], "key": k} for k in sorted(after.keys() - before.keys())],
            "removed": [{"id": before[k].get("id", ""), "key": k}
                        for k in sorted(before.keys() - after.keys())],
            "changed": changed}


def record_document(record: Record, now: datetime) -> Object:
    today = now.astimezone(EASTERN).date()
    return {
        "id": record.id, "key": _shown(record.key), "state": record.state,
        "title": record.title, "coordinator": record.coordinator,
        "hosts": record.hosts, "lanes": record.lanes,
        "live_lanes": record.live_lanes, "missing_lanes": record.missing_lanes,
        "mirror_of": record.mirror_of or None, "tracker": _shown(record.tracker),
        "source": _shown(str(record.source)), "last_progress": record.last_progress,
        "progress_date": record.progress_date.isoformat() if record.progress_date else None,
        "progress_at": record.progress_at.isoformat() if record.progress_at else None,
        "progress_age_days": (today - record.progress_date).days if record.progress_date else None,
        "progress_age_seconds": (
            int((now - record.progress_at).total_seconds()) if record.progress_at else None),
        "next_step": record.next_step, "resume_trigger": record.resume_trigger,
        "closure": record.closure,
    }


def _lines(title: str, notes: list[Object]) -> list[str]:
    if not notes:
        return [f"{title}: none"]
    return [f"{title}:"] + [
        f"  {n['id'] or '-'} {n['kind']}: {n['detail']}" for n in notes]


def render_text(report: Object) -> str:
    records = report["records"]
    assert isinstance(records, list)
    out = [f"Workstreams at {report['now']} (Eastern today {report['today_eastern']})", ""]
    active = [r for r in records if isinstance(r, dict) and r["state"] == "active"]
    out.append("Active:" if active else "Active: none")
    for row in active:
        assert isinstance(row, dict)
        age = (f"{row['progress_age_seconds']}s" if row["progress_age_seconds"] is not None
               else f"{row['progress_age_days']}d" if row["progress_age_days"] is not None else "?")
        live = row["live_lanes"]
        missing = row["missing_lanes"]
        out.append(f"  {row['id']} lanes "
                   f"live={','.join(live) if isinstance(live, list) and live else '-'} "
                   f"missing={','.join(missing) if isinstance(missing, list) and missing else '-'} "
                   f"progress={age} "
                   f"next={row['next_step'] or '-'}")
    paused = [r for r in records if isinstance(r, dict) and r["state"] == "paused"]
    out += ["", "Paused waiting trigger:" if paused else "Paused waiting trigger: none"]
    out += [f"  {r['id']}: {r['resume_trigger']}" for r in paused if isinstance(r, dict)]
    for title, name in (("Alarms", "alarms"), ("Warnings", "warnings"), ("Orphans", "orphans")):
        notes = report[name]
        assert isinstance(notes, list)
        out += [""] + _lines(title, [n for n in notes if isinstance(n, dict)])
    diff = report["diff"]
    out += [""]
    if not isinstance(diff, dict):
        out.append("Diff: no baseline given")
    else:
        out.append(f"Diff since baseline {diff['baseline_written_at'] or diff['baseline']}:")
        for name in ("added", "removed"):
            rows = diff[name]
            assert isinstance(rows, list)
            out.append(f"  {name}: {', '.join(str(r['id']) for r in rows if isinstance(r, dict)) or 'none'}")
        changed = diff["changed"]
        assert isinstance(changed, list)
        if not changed:
            out.append("  changed: none")
        for row in changed:
            if isinstance(row, dict) and isinstance(row["changes"], dict):
                detail = "; ".join(
                    f"{name} {c['from']!r} -> {c['to']!r}"
                    for name, c in row["changes"].items() if isinstance(c, dict))
                out.append(f"  changed {row['id']}: {detail}")
    return "\n".join(out) + "\n"


def _capture_max_age(value: str) -> float:
    try:
        hours = float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(f"expected hours, got {value!r}") from None
    if not math.isfinite(hours) or hours < 0:
        raise argparse.ArgumentTypeError("expected finite hours >= 0 (0 disables)")
    return hours


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, after which a
    word is a value. Argparse never swallows a bare ``--json`` as another
    flag's value -- it refuses that flag its argument instead -- so the
    flag behind a bad word still counts, while ``--tracker=--json`` is an
    inline path and ``--json=1`` is a usage error rather than a request.
    An abbreviation argparse accepts (``--jso``) still works on a line
    that parses; it just doesn't earn a document for a line that doesn't.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0, and UTF-8 whatever the locale claims, since a text report
    can carry words an ASCII stdout couldn't print. Backslashreplace
    is the handler Python gives stderr, so a word that isn't UTF-8
    keeps the literal \\udcXX spelling argparse used to write -- the
    one ``_shown`` puts in the document, where surrogateescape would
    put the raw byte back instead. Nothing the checker prints gives
    anything up for it, since a report or a document has already been
    through ``_shown`` or refused its surrogates.
    """
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as failure:
            return failure
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an
    exit the product already earned, in either direction."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    """The product, checked. A full log disk or a broken pipe means
    the caller didn't get an answer, so the exit that answer carried
    can't stand -- exit 1 here means alarms, and help nobody received
    isn't a success either. The reason goes where it can still be
    written."""
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"workstream_check: cannot write {what} to stdout: {failure}\n")
    return False


def _error_document(errors: list[InputError]) -> bool:
    return _stdout(json.dumps({
        "schema": "workstream-check-error/v1",
        "errors": [{"path": error.path, "field": error.field_name,
                    "message": error.message} for error in errors],
        "exit_code": 2}, indent=2) + "\n", "the error document")


def _fail(errors: list[InputError], as_json: bool) -> int:
    """Refuse at exit 2: one document when asked, the same words always.

    The words still go out when the document couldn't, since a failed
    write shouldn't take the refusal's ordinary form down with it.
    """
    if as_json:
        _error_document(errors)
    for problem in errors:
        _stderr(f"workstream_check: {problem}\n")
    return 2


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too,
    and the parser owns its own writes: help is checked like any other
    product, while a usage refusal on stderr stays best effort."""

    json_argv: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        if _json_in_argv(self.json_argv):
            _error_document([InputError("workstream_check", "command-line", message)])
        # Argparse's own refusal, in its ordinary form, whether or not
        # the document above reached the caller.
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.json_argv = words
    parser.add_argument("--tracker", action="append", required=True, metavar="DIR",
                        help="tracker directory (its .minibeads/issues, issues/, or the issue "
                             "files themselves); repeat for own and mirror trackers")
    parser.add_argument("--agents-json", action="append", default=[], metavar="HOST=FILE",
                        help="`agentctl list` JSON capture for the host label records name in "
                             "hosts; repeat per host")
    parser.add_argument("--now", default=None,
                        help="injected instant, full ISO or YYYY-MM-DD (naive means Eastern); "
                             "default: the current time")
    parser.add_argument("--baseline", default=None, metavar="FILE",
                        help="schema-1 baseline from an earlier --write-baseline, to diff against")
    parser.add_argument("--write-baseline", default=None, metavar="FILE",
                        help="write the current records as a schema-1 baseline after any diff")
    parser.add_argument("--capture-max-age-hours", type=_capture_max_age,
                        default=24.0, metavar="HOURS",
                        help="alarm when an --agents-json file is older than this by mtime "
                             "(default 24; 0 disables); a capture over five minutes in "
                             "the future alarms too. A clean nightly on yesterday's "
                             "captures is not clean (#2954)")
    parser.add_argument("--json", action="store_true",
                        help="print one JSON document on stdout and nothing else: the "
                             "schema-1 report when the check ran, alarms included, or a "
                             "workstream-check-error/v1 document carrying every problem "
                             "when it didn't, with the words on stderr either way")
    args = parser.parse_args(words)
    # An empty value is one somebody named, so it refuses before any work
    # runs. Path("") is the current directory, and an empty --now or
    # --write-baseline used to fall through to the clock or to no write.
    empty = [InputError(f"--{name}", name, "must not be empty")
             for name, value in (("tracker", "" if "" in args.tracker else None),
                                 ("agents-json", "" if "" in args.agents_json else None),
                                 ("now", args.now), ("baseline", args.baseline),
                                 ("write-baseline", args.write_baseline))
             if value == ""]
    if empty:
        return _fail(empty, args.json)
    try:
        now = parse_now(args.now) if args.now is not None else datetime.now(timezone.utc)
    except ValueError as error:
        return _fail([InputError("--now", "now", str(error))], args.json)
    records, tracker_errors = load_trackers(args.tracker)
    registries, agent_errors, captured_at = load_agents(args.agents_json)
    errors = tracker_errors + agent_errors
    if errors:
        return _fail(errors, args.json)
    alarms, warnings, orphans = check(records, registries, now)
    if args.capture_max_age_hours > 0:
        for host in sorted(captured_at):
            age = now.timestamp() - captured_at[host]
            if age < -300:
                alarms.append(_note(
                    "future_capture", None,
                    f"capture for host {host!r} is {-age / 3600:.1f} hours in the future; "
                    "its clock or copy is wrong, so its liveness is unproven",
                    host=host))
            elif age > args.capture_max_age_hours * 3600:
                alarms.append(_note(
                    "stale_capture", None,
                    f"capture for host {host!r} is {age / 3600:.1f} hours old "
                    f"(bound {args.capture_max_age_hours:g}); its liveness is not tonight's",
                    host=host))
    diff: Object | None = None
    try:
        if args.baseline is not None:
            diff = diff_baseline(records, Path(args.baseline))
        if args.write_baseline is not None:
            target = Path(args.write_baseline)
            target.parent.mkdir(parents=True, exist_ok=True)
            # Encoded before the target opens, as write_text encoded it
            # before opening anything, so a document nobody could build
            # never truncates the snapshot already there.
            snapshot = json.dumps(baseline_document(records, now),
                                  indent=2, sort_keys=False) + "\n"
            descriptor, _ = _open_regular(target, writing=True)
            with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
                handle.write(snapshot)
    except InputError as error:
        return _fail([error], args.json)
    except OSError as failure:
        return _fail([InputError(str(args.write_baseline), "write-baseline",
                                 str(failure))], args.json)
    documents = [record_document(r, now) for r in records]
    report: Object = {
        "schema": 1, "now": now.astimezone(timezone.utc).isoformat(),
        "today_eastern": now.astimezone(EASTERN).date().isoformat(),
        "records": documents,
        "active": [d for d in documents if d["state"] == "active"],
        "paused": [d for d in documents if d["state"] == "paused"],
        "alarms": alarms, "warnings": warnings, "orphans": orphans, "diff": diff,
    }
    if not _stdout(json.dumps(report, indent=2) + "\n" if args.json
                   else render_text(report), "the report"):
        return 2
    return 1 if alarms else 0


if __name__ == "__main__":
    raise SystemExit(main())
