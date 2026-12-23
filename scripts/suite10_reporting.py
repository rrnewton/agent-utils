#!/usr/bin/env python3
"""Reporting roster for #3402 suite10-typed-assignments (design 8.3).

Reporting is the middle level, and its whole point is what it refuses to
do. The journal records and verifies assignments, while nothing code
does outside that journal follows from them: a manual start, stop or
slot removal succeeds or fails on exactly the grounds it would in core,
and any disagreement with an assignment becomes a finding in a report
like this one. This script is that report. It acts on nothing.

What it reads:

- One agentctl registry, through ``agentctl --registry DIR list`` JSON
  for the listed lanes plus the archived records under ``archive/``,
  which list doesn't show. Archives matter most here, because a lane
  somebody stopped is exactly the record a helpful reader would promote
  to finished.
- One minibeads store, through ``mb --json assignment list``. The store
  must already have opted in; asking a core store for assignments
  refuses by name in ``mb``, and this script passes that refusal on
  rather than inventing an empty journal.

The join runs by assignment id where a record carries one, and otherwise
by lane. Today's agentctl records carry no assignment field at any
depth, so lane is the route that exists: a dispatched lane claims its
assignment under the name agentctl lists it by, in the registry the
caller names with ``--registry-id``. That id is a logical name in the
journal rather than a path, which is why this script asks for it instead
of guessing one from the directory, since a guessed registry would join
a lane to somebody else's work and call it known.

A lane can't tell generations apart, so the roster won't pretend it can.
A lane assignment attaches to the listed lane when there is one, and the
archives under that name stay unknown, because they're earlier
generations the current claim says nothing about. With no listed lane,
one archive takes the assignment, while several archives leave it
unmatched with the ambiguity named. An exact assignment id outranks all
of that, in either presence.

Every agent comes out ``known``, ``unknown`` or ``archived-unknown``.
Unknown is the expected state of everything core created: an idle pane
isn't finished, a ``DONE:`` line in an old transcript isn't finished, a
stopped record isn't finished, and a clean slot says the slot is clean.
Nothing here backfills, either. Backfill is an explicit act by a named
person that records its evidence and its provenance as backfilled, and
the journal hasn't got that verb yet — dispatch facts carry no subject
lane, no provenance and no asserted state, so a script that created an
ordinary assignment and called it a backfill would be writing a lie the
fold can't tell from code-watched work. The findings say a backfill is
what a person may do; they don't do it.

Findings are would-have-done receipts. Each one names the facts behind
it, what a stricter level or a person would do, and ``acted: false``,
because a report that can't prove it didn't act isn't evidence that
reporting is safe to leave running. This script writes no file of its
own. The two tools' own reads may create lock files in a registry or a
store, which is their reading habit rather than this roster's, and
neither read changes a record either tool wrote.

Usage:
    python3 scripts/suite10_reporting.py --agentctl PATH --registry DIR
        --registry-id eval-registry --mb PATH --store DIR/.minibeads
        [--json] [--now 2026-12-23T20:00:00Z] [--agentctl-arg ARG]...

Exit 0 whenever the roster could be built, findings included, since
findings are the deliverable. Exit 1 names what couldn't be read.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "suite10-reporting-roster/1"
COMMAND_TIMEOUT_SECONDS = 120
LIVE_STATES = frozenset({
    "queued", "working", "waiting-event", "blocked-actor",
    "ready-review", "ready-gate", "landing",
})
FINISHED_STATES = frozenset({"finished", "closed"})


class RosterError(Exception):
    """One named input couldn't be read as what it claims to be."""


@dataclass(frozen=True)
class Agent:
    """One agentctl record, listed or archived, as the roster needs it.

    The token stays out. A generation digest derived from it tells two
    archives of one name apart without carrying the raw value into a
    report people paste around, which is the journal's own rule too.
    """

    name: str
    presence: str  # listed, or archived
    lifecycle: str = ""
    agent_status: str = ""
    mode: str = ""
    pinned: bool = False
    standing: bool = False
    generation: str = ""
    assignment_id: str = ""
    probe_error: str = ""
    unreadable: str = ""


@dataclass(frozen=True)
class Assignment:
    """One assignment view, with the lane the view still names.

    A released or closed claim keeps no holder. The finish record names
    its actor, so finished and closed work still joins its lane, while
    abandoned and released work names nobody in the view at all. That's
    a journal gap this roster reports rather than paper over by
    replaying history it wasn't given.
    """

    assignment_id: str
    state: str
    lane: str = ""
    registry: str = ""
    lane_source: str = ""  # claim, finish, or empty
    task_ref: str = ""
    summary: str = ""
    created_at: str = ""
    claim_until: str = ""
    blocked_by: str = ""
    waiting_for: str = ""


@dataclass
class Finding:
    kind: str
    subject: str
    detail: str
    would_have_done: str

    def document(self) -> dict[str, object]:
        return {
            "kind": self.kind,
            "subject": self.subject,
            "detail": self.detail,
            "would_have_done": self.would_have_done,
            "acted": False,
        }


def _mapping(value: object, what: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise RosterError(f"{what} isn't a JSON object: {value!r}")
    result: dict[str, object] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            raise RosterError(f"{what} has a non-string key: {key!r}")
        result[key] = item
    return result


def _rows(value: object, what: str) -> list[dict[str, object]]:
    if not isinstance(value, list):
        raise RosterError(f"{what} isn't a JSON list: {value!r}")
    return [_mapping(row, f"{what} row") for row in value]


def _text(row: Mapping[str, object], key: str) -> str:
    value = row.get(key)
    return value if isinstance(value, str) else ""


def _digest(value: str) -> str:
    return hashlib.sha256(value.encode()).hexdigest()[:12] if value else ""


def _agent(row: Mapping[str, object], presence: str,
           fallback: str = "") -> Agent:
    token = _text(row, "token") or fallback
    return Agent(
        name=_text(row, "name"),
        presence=presence,
        lifecycle=_text(row, "lifecycle"),
        agent_status=_text(row, "agent_status"),
        mode=_text(row, "mode"),
        pinned=row.get("pinned") is True,
        standing=row.get("standing") is True,
        generation=_digest(token),
        assignment_id=_text(row, "assignment_id"),
        probe_error=_text(row, "probe_error") or _text(row, "error"),
    )


def parse_listed(value: object) -> list[Agent]:
    """Listed lanes from agentctl list JSON. A nameless row refuses."""
    agents = []
    for row in _rows(value, "agentctl list"):
        agent = _agent(row, "listed")
        if not agent.name:
            raise RosterError(f"agentctl list row names no agent: {row!r}")
        agents.append(agent)
    return agents


def read_archives(registry: Path) -> list[Agent]:
    """Archived records, read as files and never rewritten.

    One torn archive doesn't take the whole roster down, because the
    rest of the team is still worth reporting. It comes out
    archived-unknown with the read failure named, since a record nobody
    can parse certainly hasn't been finished by anybody.
    """
    archive = registry / "archive"
    if not archive.is_dir():
        return []
    agents = []
    for directory in sorted(p for p in archive.iterdir() if p.is_dir()):
        record = directory / "agent.json"
        try:
            value: object = json.loads(record.read_text(encoding="utf-8"))
            agent = _agent(_mapping(value, f"archived record {directory.name}"),
                           "archived", fallback=directory.name)
            if not agent.name:
                raise RosterError("the archived record names no agent")
        except (OSError, UnicodeDecodeError, json.JSONDecodeError,
                RosterError) as exc:
            agent = Agent(name="(unreadable archive)", presence="archived",
                          generation=_digest(directory.name),
                          unreadable=str(exc))
        agents.append(agent)
    return agents


def parse_assignments(value: object) -> list[Assignment]:
    """Assignment views from mb, in the order the store listed them."""
    assignments = []
    for row in _rows(value, "mb assignment list"):
        assignment_id = _text(row, "assignment_id")
        state = _text(row, "state")
        if not assignment_id or not state:
            raise RosterError(
                f"assignment row names no id or state: {row!r}")
        facts = _mapping(row["facts"], "assignment facts") \
            if isinstance(row.get("facts"), dict) else {}
        claim = _mapping(row["claim"], "assignment claim") \
            if isinstance(row.get("claim"), dict) else {}
        holder = _mapping(claim["holder"], "claim holder") \
            if isinstance(claim.get("holder"), dict) else {}
        finish = _mapping(row["finish"], "finish record") \
            if isinstance(row.get("finish"), dict) else {}
        finisher = _mapping(finish["actor"], "finish actor") \
            if isinstance(finish.get("actor"), dict) else {}
        blocked = _mapping(row["blocked"], "blocked claim") \
            if isinstance(row.get("blocked"), dict) else {}
        waiting = _mapping(row["waiting"], "waiting claim") \
            if isinstance(row.get("waiting"), dict) else {}
        actor, source = (holder, "claim") if holder else \
            (finisher, "finish") if finisher else ({}, "")
        assignments.append(Assignment(
            assignment_id=assignment_id,
            state=state,
            lane=_text(actor, "lane"),
            registry=_text(actor, "registry"),
            lane_source=source if _text(actor, "lane") else "",
            task_ref=_text(facts, "task_ref"),
            summary=_text(facts, "summary"),
            created_at=_text(row, "created_at"),
            claim_until=_text(claim, "until") if holder else "",
            blocked_by=_text(blocked, "actor_needed"),
            waiting_for=_text(waiting, "event_id"),
        ))
    return assignments


def _moment(text: str) -> datetime | None:
    if not text:
        return None
    try:
        parsed = datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        return None
    return parsed if parsed.tzinfo else parsed.replace(tzinfo=timezone.utc)


@dataclass
class _Join:
    """Which assignments reached which agent, and how."""

    by_agent: dict[int, list[tuple[Assignment, str]]] = field(
        default_factory=dict)
    matched: set[str] = field(default_factory=set)
    findings: list[Finding] = field(default_factory=list)

    def attach(self, index: int, assignment: Assignment, how: str) -> None:
        self.by_agent.setdefault(index, []).append((assignment, how))
        self.matched.add(assignment.assignment_id)


def _join(agents: Sequence[Agent], assignments: Sequence[Assignment],
          registry_id: str) -> _Join:
    join = _Join()
    by_id = {a.assignment_id: a for a in assignments}
    # Exact ids first, in either presence, because a record that names
    # its assignment isn't a guess the lane rule has to make.
    named: dict[str, list[int]] = {}
    for index, agent in enumerate(agents):
        if not agent.assignment_id:
            continue
        named.setdefault(agent.assignment_id, []).append(index)
        assignment = by_id.get(agent.assignment_id)
        if assignment is None:
            join.findings.append(Finding(
                "assignment-id-not-in-store", agent.name,
                f"the {agent.presence} record names assignment "
                f"{agent.assignment_id}, and this store hasn't got it",
                "ask whoever dispatched the lane which store owns that "
                "id; the lane stays unknown here rather than joining by "
                "lane over an exact name that didn't resolve"))
            continue
        join.attach(index, assignment, "assignment-id")
        if assignment.lane and (assignment.lane != agent.name
                                or assignment.registry != registry_id):
            join.findings.append(Finding(
                "assignment-lane-mismatch", agent.name,
                f"assignment {assignment.assignment_id} names lane "
                f"{assignment.registry}/{assignment.lane} through its "
                f"{assignment.lane_source}, and this record is "
                f"{registry_id}/{agent.name}",
                "show both names to the coordinator; the exact id wins "
                "the join, and nobody moves the claim on this evidence"))
    for assignment_id, indexes in sorted(named.items()):
        if len(indexes) > 1 and assignment_id in by_id:
            join.findings.append(Finding(
                "assignment-id-on-several-records", assignment_id,
                f"{len(indexes)} records name this assignment: "
                + ", ".join(f"{agents[i].name} ({agents[i].presence})"
                            for i in indexes),
                "ask the coordinator which generation owns it; every "
                "record stays shown, since hiding one would hide the "
                "disagreement"))
    # A record whose exact id didn't resolve doesn't fall back to lane.
    exact_agents = {i for assignment_id, indexes in named.items()
                    if assignment_id not in by_id for i in indexes}
    for assignment in assignments:
        if assignment.assignment_id in join.matched:
            continue
        if not assignment.lane or assignment.registry != registry_id:
            continue
        listed = [i for i, a in enumerate(agents)
                  if a.presence == "listed" and a.name == assignment.lane
                  and i not in exact_agents]
        archives = [i for i, a in enumerate(agents)
                    if a.presence == "archived"
                    and a.name == assignment.lane and i not in exact_agents]
        if len(listed) == 1:
            join.attach(listed[0], assignment, "lane")
        elif len(listed) > 1:
            join.findings.append(Finding(
                "lane-lists-several-agents", assignment.assignment_id,
                f"lane {assignment.lane} lists {len(listed)} agents, "
                "so a lane join can't pick one",
                "leave the assignment unmatched until a record carries "
                "its id; agentctl names should be unique, so this is "
                "also a registry defect worth a person"))
        elif len(archives) == 1:
            join.attach(archives[0], assignment, "lane")
        elif len(archives) > 1:
            join.findings.append(Finding(
                "lane-archives-are-ambiguous", assignment.assignment_id,
                f"lane {assignment.lane} has {len(archives)} archives "
                "and no listed lane, and a lane name can't tell those "
                "generations apart",
                "leave every archive unknown and the assignment "
                "unmatched; an exact assignment id on a record, or a "
                "generation digest agentctl and the journal agree on, "
                "is what would settle it"))
    return join


def _facts(agent: Agent) -> str:
    parts = [agent.presence]
    if agent.lifecycle:
        parts.append(f"lifecycle {agent.lifecycle}")
    if agent.agent_status:
        parts.append(f"status {agent.agent_status}")
    if agent.mode:
        parts.append(agent.mode)
    if agent.pinned:
        parts.append("pinned")
    if agent.standing:
        parts.append("standing")
    return ", ".join(parts)


def _agent_findings(agent: Agent, matched: Sequence[tuple[Assignment, str]],
                    now: datetime) -> list[Finding]:
    findings: list[Finding] = []
    assignments = [a for a, _ in matched]
    live = [a for a in assignments if a.state in LIVE_STATES]
    if agent.unreadable:
        findings.append(Finding(
            "archived-record-unreadable", agent.name,
            f"archive {agent.generation} couldn't be read: {agent.unreadable}",
            "keep the record and show it to a person; an unparseable "
            "archive is unknown work, never finished work"))
    if not assignments:
        if agent.presence == "archived":
            findings.append(Finding(
                "archived-not-finished", agent.name,
                f"{_facts(agent)}, and no assignment names this lane. "
                "A stopped record, an old DONE: line and a clean slot "
                "are core facts, and none of them finishes anything",
                "leave it archived and unknown. A person may explicitly "
                "backfill it with evidence once the journal has that "
                "verb, or decide its fate by hand; strict would not "
                "auto-retire, recycle or close it on this evidence"))
        else:
            findings.append(Finding(
                "unknown-agent", agent.name,
                f"{_facts(agent)}, and no assignment names this lane, "
                "so it arrived from core or a manual start bypassed "
                "typed dispatch",
                "ask its holder to dispatch the next unit of work, or "
                "to backfill this one explicitly once the journal has "
                "that verb. Manual commands keep succeeding on core "
                "grounds meanwhile"
                + ("; a pinned lane would also need a named exemption "
                   "before strict" if agent.pinned else "")))
        return findings
    names = ", ".join(f"{a.assignment_id} ({a.state})" for a in assignments)
    if agent.presence == "archived" and live:
        findings.append(Finding(
            "archived-under-live-assignment", agent.name,
            f"{_facts(agent)} while {names} is still live in the "
            "journal. That's a disagreement, not a violation: stopping "
            "a lane is a core act, and it succeeded on core grounds "
            "whatever the assignment said",
            "tell the assignment's holder and let a person choose "
            "between reviving the lane, finishing or abandoning the "
            "assignment, and re-dispatching it. Reporting revives "
            "nothing and rewrites no state"))
    if agent.presence == "listed":
        if live and agent.agent_status == "dead":
            findings.append(Finding(
                "dead-under-live-assignment", agent.name,
                f"{_facts(agent)} while {names} is still live",
                "alarm the holder with the dead record beside the live "
                "claim; a person revives by name or re-dispatches, "
                "since a dead pane proves the runtime died and nothing "
                "about the work"))
        if agent.probe_error and agent.lifecycle != "launch_failed":
            findings.append(Finding(
                "agent-unprobeable", agent.name,
                f"list couldn't probe the lane cleanly: {agent.probe_error}",
                "show the assignment beside the probe error and let a "
                "person look; an unprobeable lane is unverifiable, not "
                "idle and not finished"))
        finished = [a for a in assignments if a.state in FINISHED_STATES]
        if finished and not live:
            if agent.pinned or agent.standing:
                findings.append(Finding(
                    "finished-but-pinned", agent.name,
                    f"{_facts(agent)} and its work is {names}",
                    "keep the lane exactly where a person put it. A "
                    "verified finish doesn't outrank a pin, in strict "
                    "either"))
            else:
                findings.append(Finding(
                    "would-have-retired", agent.name,
                    f"{_facts(agent)} and its work is {names}, joined "
                    f"by {', '.join(sorted({how for _, how in matched}))}",
                    "strict would auto-retire this lane after grace, "
                    "on the verified finish and a completed harvest. "
                    "Reporting records the decision and its facts, and "
                    "the lane keeps running"))
    if len(live) > 1:
        findings.append(Finding(
            "several-live-assignments", agent.name,
            f"the lane holds {len(live)} live assignments: {names}",
            "show them together. A declared coordinator or standing "
            "exemption may make this ordinary, and this roster didn't "
            "read the store config, so it doesn't call it a violation"))
    for assignment in assignments:
        until = _moment(assignment.claim_until)
        if assignment.state in LIVE_STATES and until and until <= now:
            findings.append(Finding(
                "claim-expired", assignment.assignment_id,
                f"the claim on {agent.name} ran until "
                f"{assignment.claim_until}, and expiry makes a claim "
                "contestable rather than free",
                "alarm the holder and quarantine the decision for a "
                "person; reporting doesn't take over, salvage or "
                "release anything"))
        if assignment.state == "blocked-actor":
            findings.append(Finding(
                "assignment-blocked", assignment.assignment_id,
                f"{agent.name} is blocked on "
                f"{assignment.blocked_by or 'an unnamed actor'}",
                "put the named actor beside the age in the report. "
                "Timed escalation is strict's, and only where a clock "
                "is configured"))
        if assignment.state == "waiting-event":
            findings.append(Finding(
                "assignment-waiting", assignment.assignment_id,
                f"{agent.name} is waiting for "
                f"{assignment.waiting_for or 'an unnamed event'}",
                "show the event and its age; waiting doesn't finish a "
                "lane, and nobody gets woken by this report"))
    return findings


def _unmatched_findings(assignments: Sequence[Assignment],
                        registry_id: str,
                        ambiguous: set[str]) -> list[Finding]:
    findings = []
    for assignment in assignments:
        if assignment.assignment_id in ambiguous:
            continue
        if not assignment.lane:
            if assignment.state == "queued":
                kind, detail, would = (
                    "queued-assignment",
                    "queued in the journal and no lane holds it yet",
                    "show it beside the idle and unknown lanes. A person "
                    "or a dispatcher claims it; reporting doesn't pick "
                    "a worker")
            else:
                kind, detail, would = (
                    "assignment-lane-not-in-view",
                    f"{assignment.state} in the journal, and the "
                    "assignment view names no lane, because a released "
                    "claim keeps no holder and only a finish record "
                    "names its actor",
                    "keep it unmatched and name the gap. Replaying "
                    "history this roster wasn't given, or a lane on the "
                    "view itself, is what would join it")
        elif assignment.registry != registry_id:
            continue
        else:
            kind, detail, would = (
                "assignment-without-agent",
                f"{assignment.state} under lane {assignment.lane} "
                f"through its {assignment.lane_source}, and this "
                "registry lists and archives no such lane",
                "ask the holder where the lane went. The assignment "
                "keeps its claim meanwhile, since a missing record "
                "isn't proof the work stopped")
        findings.append(Finding(kind, assignment.assignment_id, detail, would))
    return findings


def _assignment_document(assignment: Assignment,
                         how: str = "") -> dict[str, object]:
    document: dict[str, object] = {
        "assignment_id": assignment.assignment_id,
        "state": assignment.state,
        "lane": assignment.lane or None,
        "registry": assignment.registry or None,
        "lane_source": assignment.lane_source or None,
        "task_ref": assignment.task_ref or None,
        "summary": assignment.summary or None,
        "created_at": assignment.created_at or None,
        "claim_until": assignment.claim_until or None,
    }
    if how:
        document["join"] = how
    return document


def build_roster(listed: Sequence[Agent], archives: Sequence[Agent],
                 assignments: Sequence[Assignment], registry_id: str,
                 now: datetime | None = None) -> dict[str, object]:
    """The whole report, as data. Nothing in here touches a tool."""
    moment = now or datetime.now(timezone.utc)
    agents = [*listed, *archives]
    join = _join(agents, assignments, registry_id)
    findings = list(join.findings)
    ambiguous = {f.subject for f in findings
                 if f.kind in ("lane-archives-are-ambiguous",
                               "lane-lists-several-agents")}
    rows: list[dict[str, object]] = []
    counts = {"known": 0, "unknown": 0, "archived_unknown": 0}
    for index, agent in enumerate(agents):
        matched = sorted(join.by_agent.get(index, []),
                         key=lambda pair: pair[0].assignment_id)
        classification = ("known" if matched else
                          "archived-unknown" if agent.presence == "archived"
                          else "unknown")
        counts[classification.replace("-", "_")] += 1
        findings.extend(_agent_findings(agent, matched, moment))
        rows.append({
            "name": agent.name,
            "presence": agent.presence,
            "classification": classification,
            "lifecycle": agent.lifecycle or None,
            "agent_status": agent.agent_status or None,
            "mode": agent.mode or None,
            "pinned": agent.pinned,
            "standing": agent.standing,
            "generation": agent.generation or None,
            "assignments": [_assignment_document(a, how)
                            for a, how in matched],
        })
    unmatched = [a for a in assignments
                 if a.assignment_id not in join.matched
                 and (not a.registry or a.registry == registry_id)]
    other = [a for a in assignments
             if a.assignment_id not in join.matched
             and a.registry and a.registry != registry_id]
    findings.extend(_unmatched_findings(unmatched, registry_id, ambiguous))
    findings.sort(key=lambda f: (f.kind, f.subject, f.detail))
    return {
        "schema": SCHEMA,
        "level": "reporting",
        "acted": False,
        "enforcement": (
            "journal invariants only. Manual start, stop and slot "
            "removal succeed or fail on core grounds, and every "
            "disagreement below is a finding rather than an action"),
        "registry_id": registry_id,
        "generated_at": moment.astimezone(timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"),
        "counts": {
            "listed": len(listed),
            "archived": len(archives),
            **counts,
            "assignments": len(assignments),
            "matched_assignments": len(join.matched),
            "unmatched_assignments": len(unmatched),
            "other_registry_assignments": len(other),
            "findings": len(findings),
        },
        "agents": rows,
        "unmatched_assignments": [_assignment_document(a) for a in unmatched],
        "other_registry_assignments": [a.assignment_id for a in other],
        "findings": [f.document() for f in findings],
    }


def render(roster: Mapping[str, object]) -> str:
    """The report a person reads, findings and all."""
    counts = _mapping(roster.get("counts"), "roster counts")
    lines = [
        f"reporting roster for {roster.get('registry_id')}: "
        f"{counts.get('listed')} listed, {counts.get('archived')} "
        f"archived; {counts.get('known')} known, "
        f"{counts.get('unknown')} unknown, "
        f"{counts.get('archived_unknown')} archived-unknown; "
        f"{counts.get('assignments')} assignment(s), "
        f"{counts.get('matched_assignments')} matched. "
        "Nothing was acted on.",
    ]
    agents = roster.get("agents")
    for row in _rows(agents, "roster agents") if isinstance(agents, list) else []:
        matched = row.get("assignments")
        named = ", ".join(
            f"{a.get('assignment_id')} ({a.get('state')}, by {a.get('join')})"
            for a in _rows(matched, "matched assignments")) \
            if isinstance(matched, list) and matched else "no assignment"
        lines.append(
            f"  {row.get('name')} [{row.get('presence')}] "
            f"{row.get('classification')} — {named}")
    unmatched = roster.get("unmatched_assignments")
    if isinstance(unmatched, list) and unmatched:
        lines.append("unmatched assignments: " + ", ".join(
            f"{a.get('assignment_id')} ({a.get('state')})"
            for a in _rows(unmatched, "unmatched assignments")))
    findings = roster.get("findings")
    for finding in _rows(findings, "findings") \
            if isinstance(findings, list) else []:
        lines.append(
            f"FINDING {finding.get('kind')} {finding.get('subject')}: "
            f"{finding.get('detail')}. Would have done: "
            f"{finding.get('would_have_done')}.")
    return "\n".join(lines) + "\n"


def _run_json(argv: Sequence[str], what: str,
              allow_failure: bool = False) -> tuple[object, int, str]:
    try:
        proc = subprocess.run(list(argv), capture_output=True, text=True,
                              check=False, timeout=COMMAND_TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise RosterError(f"{what} didn't run: {exc}") from exc
    try:
        value: object = json.loads(proc.stdout)
    except json.JSONDecodeError:
        raise RosterError(
            f"{what} exited {proc.returncode} without JSON: "
            f"{(proc.stdout + proc.stderr).strip()}") from None
    if proc.returncode and not allow_failure:
        raise RosterError(
            f"{what} exited {proc.returncode}: {proc.stderr.strip()}")
    return value, proc.returncode, proc.stderr.strip()


def collect(agentctl: Path, registry: Path, registry_id: str, mb: Path,
            store: Path, agentctl_args: Sequence[str] = (),
            now: datetime | None = None) -> dict[str, object]:
    """Read both tools and build the roster. Reads only, by construction."""
    # A list with probe errors may exit nonzero while still naming
    # every lane, and those lanes are the ones a roster mustn't lose.
    listed_value, code, stderr = _run_json(
        [str(agentctl), "--registry", str(registry), *agentctl_args, "list"],
        "agentctl list", allow_failure=True)
    assignments_value, _, _ = _run_json(
        [str(mb), "--mb-beads-dir", str(store), "--json",
         "assignment", "list"], "mb assignment list")
    roster = build_roster(parse_listed(listed_value), read_archives(registry),
                          parse_assignments(assignments_value), registry_id, now)
    if code:
        findings = roster["findings"]
        assert isinstance(findings, list)
        findings.append(Finding(
            "list-reported-probe-errors", registry_id,
            f"agentctl list exited {code} and still named its lanes"
            + (f": {stderr}" if stderr else ""),
            "report every lane list named, beside the failure. A probe "
            "error doesn't make a lane unknown to the journal, and it "
            "doesn't finish one either").document())
        counts = _mapping(roster["counts"], "roster counts")
        counts["findings"] = len(findings)
        roster["counts"] = counts
    return roster


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Reporting roster: one agentctl registry joined to "
                    "minibeads assignments, every agent known, unknown "
                    "or archived-unknown, and would-have-done findings "
                    "only. It acts on nothing.",
        epilog="Example: python3 scripts/suite10_reporting.py "
               "--agentctl dist/agentctl --registry work/.agentctl "
               "--registry-id eval-registry --mb dist/mb "
               "--store work/.minibeads --json")
    parser.add_argument("--agentctl", required=True, type=Path,
                        help="agentctl binary; only its list verb runs")
    parser.add_argument("--registry", required=True, type=Path,
                        help="the agentctl registry directory to read")
    parser.add_argument("--registry-id", required=True,
                        help="the logical registry name journal lanes "
                             "carry, for example eval-registry. It isn't "
                             "guessed from the path")
    parser.add_argument("--mb", required=True, type=Path,
                        help="mb binary; only assignment list runs")
    parser.add_argument("--store", required=True, type=Path,
                        help="the minibeads store directory, which must "
                             "already have opted into assignments")
    parser.add_argument("--agentctl-arg", action="append", default=[],
                        metavar="ARG",
                        help="extra argument for agentctl list, such as a "
                             "terminal backend flag (repeatable)")
    parser.add_argument("--now",
                        help="clock reading as RFC 3339, for claim expiry "
                             "(default: now). Tests inject it")
    parser.add_argument("--json", action="store_true",
                        help="the whole roster as JSON instead of text")
    args = parser.parse_args(argv)
    now = _moment(args.now) if args.now else None
    if args.now and now is None:
        print(f"FAIL --now {args.now!r} isn't an RFC 3339 clock reading",
              file=sys.stderr)
        return 1
    try:
        roster = collect(args.agentctl, args.registry, args.registry_id,
                         args.mb, args.store, args.agentctl_arg, now)
    except RosterError as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(roster, indent=2, sort_keys=True))
    else:
        sys.stdout.write(render(roster))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
