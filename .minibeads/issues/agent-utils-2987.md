---
title: 'owner-principal-marker: show the owner above the designated coordinator without inverting control'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-09T20:18:48+00:00
updated_at: 2026-12-09T20:18:48+00:00
---

# Description

Owner request (reply 100): the control tree should show who the designated
coordinator answers to. Today `agentctl tree` roots the tree at the
designated coordinator, so the human principal above it is invisible, and
watch notices about the coordinator itself have nobody above it to reach.

Inverting the recorded edges to get that picture is not sound, per the
daemons manage-shape answer of 2026-12-09, read against the code. Control
is a tree whose designated coordinator is its root
(`rs/agentctl/src/subagents/control.rs` module contract). Making a liaison
the coordinator's `managed_by` parent runs at write time, because `manage`
refuses only an explicit-edge cycle and the implicit unmanaged-agent fallback
is not in that walk, but the rest of the system assumes the root: `tree`
forces the designated coordinator's parent to none and re-parents every
parentless agent under it, so the display is the opposite of the recorded
edges; `agent-teams check` flags `designated-not-root`, `target-is-child`
and `tree-root-mismatch`; and restore still revives the coordinator first by
construction, before its recorded manager. Routing keeps working only
because delivery resolves the designation, not the edges. The owner-visible
tab ordering needs none of this: a liaison-marked seat already ranks ahead
of the designated coordinator (`rs/agentctl/src/tab_order.rs`).

# Design

- Display only. `agentctl tree` renders an owner-principal marker as the
  line above the designated coordinator, and `agentctl status` names the
  owner principal for the designated coordinator. The marker is not an agent
  record, not a `managed_by` edge, and not a designation change: routing,
  sender standing, relationship sends, restore order, tab ordering and
  existing watch recipients are unchanged, and `agent-teams check` gains no
  flags. With no designated coordinator there is nothing to mark, and both
  surfaces say what they say today.
- Optional coordinator-notify edge. A registry may name one liaison to also
  receive watch notices about the designated coordinator, recorded beside
  the designation (for example `agentctl coordinator set --notify NAME`, or
  a `coordinator_notify` field `controller_of` consults only for the
  designated agent). It is a notice recipient, never a manager: it grants
  no restart or tasking authority, no team send rights, and no place in the
  control tree beyond the liaison's own seat. An unreachable or stale
  recipient is skipped and named, never a delivery refusal, and a notice is
  never sent twice to the same agent.
- Both editions carry the same display and notice rule where parity applies,
  and the harness support matrix is checked in the same change: this is
  registry display and routing, not a per-harness capability, so no cell is
  expected to move.

# Acceptance Criteria

- `agentctl tree` shows the owner-principal marker above the designated
  coordinator, with every recorded edge below it rendered as today; status
  names the principal. No record or edge is created by either surface.
- A registry with a liaison managed by, or unmanaged beside, its coordinator
  passes `agent-teams check` with no new flags, restores in today's order,
  and routes team delivery to the designated coordinator as today.
- With a coordinator-notify liaison named, a watch notice about the
  designated coordinator also reaches the liaison once; notices about every
  other agent keep today's recipient, and an unreachable liaison is skipped
  and named without refusing the pass.
- Without the notify edge, watch behaviour is byte-for-byte today's.
- Tests cover the tree and status rendering with and without a designation,
  the notify copy, the stale-recipient skip, and that no control edge,
  restore order or check flag changed.

# Notes

Display half done in the misc stack at agentctl 0.11.1: tree marker and
status `owner_principal` for the designated coordinator only, no record,
edge or routing change. The optional coordinator-notify edge remains, so
this stays open.
