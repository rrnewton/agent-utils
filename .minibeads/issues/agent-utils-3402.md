---
title: 'suite10-typed-assignments: minibeads tracks typed dispatches in an opt-in prototype'
status: open
priority: 1
issue_type: feature
assignee: mu-suite10
labels:
- minibeads
- lifecycle
created_at: 2026-12-23T16:53:50+00:00
updated_at: 2026-12-23T16:53:50+00:00
---

# Description

[galaxy-preview mu-suite10] The owner asked for the suite 1.0 prototype to
go into practice for one team now, with real code and a dogfood cycle rather
than another design pass. Other teams don't transition until everything
works and a final exit review passes. Plan A is minibeads as the task tracker
of reference, changed however we need so it tracks the machine-readable
dispatch state, while messaging and inboxes stay separate.

Today minibeads knows human issues and a claim that is really an assignee
plus a time window. That isn't enough for dispatch, and labels or tags
wouldn't make it enough, because operational records need typed identity,
dependencies, fenced claims, structured finish, deliverable lineage, and
conflict rules that a person's edit can't quietly break. Human plans also
have to stay readable, so the two layers need real semantic separation.

# Design

The first slice is narrow, opt-in, and reversible. Nothing exists until
`mb assignment init --partition NAME` runs in a store, ordinary `mb`
commands never create or read assignment state, and deleting
`.minibeads/assignments/` reverses the prototype without touching a human
issue file. Enforcement stays at the reporting level: journal invariants
hold, while nothing outside the journal acts. Current lanes, live
registries, and agentctl don't change in this slice.

Assignments are typed records in their own collections beside `issues/`.
Immutable history lives as append-only, versioned events with stable ids
derived from caller operation ids, epochs, claim generations, and canonical
hashes. The mutable claim gets the one serializer the local shape has, which
is minibeads' coarse store lock, and the same lock admits dependency edges
and assigns event sequences. Readiness stays derived, evidence and
deliverables only grow, and a deterministic fold produces one state from the
same admitted events in any arrival order.

The lifecycle runs in practice for the prototype's own new subagents. Fresh
disposable sessions are the default, and the settled design allows continuity
only as revival for the same recorded deliverable, since topic keys, reuse
claims, and successors aren't part of the record. A typed finish or blocked
claim is the door, with deliverable references, a handoff, validation
pointers, and a guard against live direct reports; the `DONE:` or `BLOCKED:`
line is a projection generated from that record. Bounded writable sets and
deterministic delete-and-recreate recycling apply only to allocations the
prototype itself created, with conservative reversible defaults mapped to
their decision numbers in the design document.

Messaging doesn't merge into the tracker. Assignment events link the message
ids of briefs, blocker answers, revocations, and reports, and the design
document shows how shared ids, durable inboxes, and linked events regain the
joint query and recovery that putting mail in the tracker would have bought.
The document also carries the Beads and Gas Town study with what we adopt or
reject, the minimal-mode evals, and the exit review that must pass before any
other team moves.

# Acceptance Criteria

- Typed assignments cover identity, dependencies and derived readiness,
  claims with leases and generations, structured finish, deliverable
  references, monotonic evidence, and the round-trip and conflict laws from
  the canonical lifecycle plan, each law falsifiable by a focused test.
- Human and operational layers stay separate in storage, commands, and
  views; a full assignment lifecycle leaves human issue files byte-identical,
  and neither listing shows the other layer.
- Core minibeads use passes a clean-environment eval with no assignment
  configuration, hidden state, or absence warnings, and rollback gets
  exercised rather than described.
- Real new prototype work runs under assignment records, with a running
  defect and improvement log whose receipts cover claim safety, recovery,
  offline and conflict cases, coordinator attention, startup and teardown
  cost, disk enforcement, and where minibeads helps or fights us.
- No heavy gate, deployment, live registry migration, or irreversible
  boundary gets crossed on a guessed default. Focused tests run as the code
  lands in draft.

# Notes

The low-level store may still change on evidence. If dogfooding shows a tight
append-only journal is cleaner for low-level state, with the tracker as the
high-level project view, that switch is allowed and the log should record the
friction that would justify it. The exit review is defined in the design
document now and run later: recovery, conflict and offline, minimal mode,
disk enforcement, exercised rollback, and no other-team transition before it
passes.
