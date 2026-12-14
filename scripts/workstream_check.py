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
epic with that label. The record is the fenced ``yaml`` block in the issue:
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

Exit 0 clean (warnings allowed), 1 on any alarm, 2 on a parse or input error.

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
import json
import math
import os
import re
import sys
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

EASTERN = ZoneInfo("America/New_York")
STATES = ("active", "paused", "frozen", "done")
DEAD_LIFECYCLES = ("stopped", "archived", "launch_failed", "failed")
# Snapshot fields, in report order.
SNAPSHOT_FIELDS = (
    "title", "state", "coordinator", "hosts", "lanes", "mirror_of",
    "last_progress", "next_step", "resume_trigger", "closure",
)

Object = dict[str, object]


@dataclass
class InputError(Exception):
    path: str
    field_name: str
    message: str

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
    return instant.astimezone(EASTERN).date(), instant


def parse_now(value: str) -> datetime:
    text = value.strip()
    if re.fullmatch(r"\d{4}-\d{2}-\d{2}", text):
        return datetime.combine(date.fromisoformat(text), datetime.min.time(), EASTERN)
    instant = datetime.fromisoformat(text[:-1] + "+00:00" if text.endswith(("Z", "z")) else text)
    return instant.replace(tzinfo=EASTERN) if instant.tzinfo is None else instant


def _issues_dir(tracker: Path) -> Path:
    for candidate in (tracker / ".minibeads" / "issues", tracker / "issues", tracker):
        if candidate.is_dir() and (candidate == tracker or any(candidate.glob("*.md"))):
            if candidate != tracker or any(tracker.glob("*.md")):
                return candidate
    raise InputError(str(tracker), "tracker", "no .minibeads/issues, issues, or issue files here")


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


def _record(path: Path, tracker: str, front: dict[str, str | list[str] | None],
            body: str) -> Record:
    fences = re.findall(r"^```yaml[ \t]*\n(.*?)^```[ \t]*$", body, re.M | re.S)
    blocks = [fence for fence in fences if re.search(r"^(id|state):", fence, re.M)]
    if len(blocks) != 1:
        raise InputError(str(path), "yaml",
                         f"expected one yaml record block with id/state, found {len(blocks)}")
    fields = parse_block(blocks[0].splitlines(), path, "yaml")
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


def load_trackers(trackers: list[str]) -> tuple[list[Record], list[InputError]]:
    records: list[Record] = []
    errors: list[InputError] = []
    for name in trackers:
        try:
            issues = _issues_dir(Path(name))
        except InputError as error:
            errors.append(error)
            continue
        for path in sorted(issues.glob("*.md")):
            text = path.read_text(encoding="utf-8", errors="replace")
            match = re.match(r"^---\n(.*?)\n---(?:\n|$)", text, re.S)
            if match is None:
                continue  # not an issue file at all; it makes no workstream claim
            try:
                front = parse_block(match.group(1).splitlines(), path, "frontmatter")
            except InputError as error:
                # Only a file that claims to be a workstream is this checker's to refuse.
                if "workstream" in match.group(1):
                    errors.append(error)
                continue
            labels = _strings(front, "labels", path) if "labels" in front else []
            kind = _string(front, "issue_type", path) or _string(front, "type", path)
            if kind != "workstream" and "workstream" not in labels:
                continue
            try:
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
    records.sort(key=lambda r: (r.id, r.is_stub, str(r.source)))
    return records, errors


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
            # Stat the open file, so a capture replaced or removed after
            # the read cannot race the age check or crash it.
            with path.open(encoding="utf-8") as handle:
                captured = os.fstat(handle.fileno()).st_mtime
                document: object = json.loads(handle.read())
        except (OSError, json.JSONDecodeError) as error:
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
    note: Object = {"kind": kind, "id": record.id if record else "",
                    "detail": detail, "source": str(record.source) if record else ""}
    if host:
        note["host"] = host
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
    values: Object = {"id": record.id, "key": record.key, "source": str(record.source)}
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
        document: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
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
    after = {r.key: _snapshot(r) for r in records}
    if len(after) != len(records):
        raise InputError(str(path), "records",
                         "two current records share an id, stub-or-owning and file name; "
                         "rename an issue file so the baseline key is unique")
    changed: list[Object] = []
    for key in sorted(before.keys() & after.keys()):
        changes: Object = {name: {"from": before[key].get(name), "to": after[key].get(name)}
                           for name in SNAPSHOT_FIELDS
                           if before[key].get(name) != after[key].get(name)}
        if changes:
            changed.append({"id": after[key]["id"], "key": key, "changes": changes})
    return {"baseline": str(path), "baseline_written_at": written_at,
            "added": [{"id": after[k]["id"], "key": k} for k in sorted(after.keys() - before.keys())],
            "removed": [{"id": before[k].get("id", ""), "key": k}
                        for k in sorted(before.keys() - after.keys())],
            "changed": changed}


def record_document(record: Record, now: datetime) -> Object:
    today = now.astimezone(EASTERN).date()
    return {
        "id": record.id, "key": record.key, "state": record.state, "title": record.title,
        "coordinator": record.coordinator, "hosts": record.hosts, "lanes": record.lanes,
        "live_lanes": record.live_lanes, "missing_lanes": record.missing_lanes,
        "mirror_of": record.mirror_of or None, "tracker": record.tracker,
        "source": str(record.source), "last_progress": record.last_progress,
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


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tracker", action="append", required=True, metavar="DIR",
                        help="tracker directory (its .minibeads/issues, issues/, or the issue "
                             "files themselves); repeat for own and mirror trackers")
    parser.add_argument("--agents-json", action="append", default=[], metavar="HOST=FILE",
                        help="`agentctl list` JSON capture for the host label records name in "
                             "hosts; repeat per host")
    parser.add_argument("--now", default="",
                        help="injected instant, full ISO or YYYY-MM-DD (naive means Eastern); "
                             "default: the current time")
    parser.add_argument("--baseline", default="", metavar="FILE",
                        help="schema-1 baseline from an earlier --write-baseline, to diff against")
    parser.add_argument("--write-baseline", default="", metavar="FILE",
                        help="write the current records as a schema-1 baseline after any diff")
    parser.add_argument("--capture-max-age-hours", type=_capture_max_age,
                        default=24.0, metavar="HOURS",
                        help="alarm when an --agents-json file is older than this by mtime "
                             "(default 24; 0 disables); a capture over five minutes in "
                             "the future alarms too. A clean nightly on yesterday's "
                             "captures is not clean (#2954)")
    parser.add_argument("--json", action="store_true", help="print the schema-1 report as JSON")
    args = parser.parse_args(argv)
    errors: list[InputError] = []
    try:
        now = parse_now(args.now) if args.now else datetime.now(timezone.utc)
    except ValueError as error:
        print(f"workstream_check: --now: field now: {error}", file=sys.stderr)
        return 2
    records, tracker_errors = load_trackers(args.tracker)
    registries, agent_errors, captured_at = load_agents(args.agents_json)
    errors += tracker_errors + agent_errors
    if errors:
        for problem in errors:
            print(f"workstream_check: {problem}", file=sys.stderr)
        return 2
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
        if args.baseline:
            diff = diff_baseline(records, Path(args.baseline))
        if args.write_baseline:
            target = Path(args.write_baseline)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(json.dumps(baseline_document(records, now),
                                         indent=2, sort_keys=False) + "\n", encoding="utf-8")
    except InputError as error:
        print(f"workstream_check: {error}", file=sys.stderr)
        return 2
    except OSError as failure:
        print(f"workstream_check: {args.write_baseline}: field write-baseline: {failure}",
              file=sys.stderr)
        return 2
    documents = [record_document(r, now) for r in records]
    report: Object = {
        "schema": 1, "now": now.astimezone(timezone.utc).isoformat(),
        "today_eastern": now.astimezone(EASTERN).date().isoformat(),
        "records": documents,
        "active": [d for d in documents if d["state"] == "active"],
        "paused": [d for d in documents if d["state"] == "paused"],
        "alarms": alarms, "warnings": warnings, "orphans": orphans, "diff": diff,
    }
    print(json.dumps(report, indent=2) if args.json else render_text(report),
          end="" if not args.json else "\n")
    return 1 if alarms else 0


if __name__ == "__main__":
    raise SystemExit(main())
