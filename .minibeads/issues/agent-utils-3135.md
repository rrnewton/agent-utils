---
title: 'org-move-team-speaker: restructure the tree in one command, and let a granted lieutenant speak for the team'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
- agent-teams
created_at: 2026-12-16T19:21:51Z
updated_at: 2026-12-16T21:00:44Z
---

# Description

Putting a liaison above the current coordinator took three commands, and
the third one couldn't say what the first two had done to everyone else.
`coordinator set` moved the root, `manage --clear` freed the liaison, and
`manage --by` put the old coordinator under it. Every lane with no usable
`managed_by` edge hangs under whoever the root is, though, so those lanes
silently changed manager along the way. `handover` doesn't help here,
because it stops the old coordinator, and the old coordinator is exactly
the lieutenant the new shape keeps.

The owner asked for one command with a dry run that shows the tree before
and after. It should insert a new root above the current coordinator, or
move any agent under a new parent, and it should keep every implicit and
explicit report where it was. Ambiguous registries get refused by name.
After a real write, the command reads the tree back and proves it matches
the plan instead of trusting its own saves.

The second half is a team speaker. Cross-team sending belongs to the root
coordinator today, so a lieutenant that runs most of the team still has
to ask the liaison to relay everything. The fix isn't an ancestry trick
or a borrowed service identity. The root should grant a named lieutenant
an explicit, revocable right to send and receive team messages as
themselves, and the tree should show who holds it. Mail that doesn't name
the speaker, or that arrives after a revocation, still lands with the
coordinator, because a transport shouldn't lose a message over routing.

Until this ships and deploys, the supported interim stays a local
handoff. The lieutenant sends exact text to the root with `agentctl send`,
the root sends it through agent-teams, and the root forwards replies and
receipts back. Renaming the lieutenant, borrowing a service, or editing
declarations to get around the gate isn't supported.

# Acceptance Criteria

- [x] `agentctl org move` previews and applies a new root or a new parent,
      with before-and-after trees and every write named.
- [x] Implicit and explicit reports keep their effective parent, cycles
      included, and ambiguous or unreadable records refuse by name.
- [x] A real move re-plans under locks, writes pins before the designation,
      and verifies the tree it reads back.
- [x] The root or the owner console can grant and revoke a named
      lieutenant's team-speaker right, and `agentctl tree` shows it.
- [ ] A granted speaker sends and receives agent-teams mail as themselves,
      old receivers still deliver it, and revocation reroutes new replies
      to the coordinator without losing them.
- [x] The guides state the interim local-handoff route and what a grant
      doesn't change.

# Notes

Both halves are implemented and focused-tested, and this issue stays open
for the joint proof rather than the code. The agentctl suite covers the
live shape, cycles, refusals, the write-free dry run, partial failure and
read-back, and the grant lifecycle. The full agent-teams suite covers
granted sends, replies, revocation, sig4 tampering, and the relay tag.
What nobody has watched yet is the real agentctl meeting the real
agent-teams, because the teams fixtures answered `org speaker list` from
the pinned contract, and no gate or live registry has run either. The
speaker checkbox above therefore stays unchecked until that joint run.

The cold review's code findings are folded in agentctl 0.30.1. Planning
no longer stops at an effective match while a requested or written chain
reaches a raw cycle, so the coordinator's ignored manager, a reshaped
cycle, a lane attached under one, and a repeat over the current root all
come out normalized, each proved by a split the strict checks accept.
A disconnected cycle stays untouched. The read-back compares recorded
managers and rejects a touched cycle directly. Org writes take the one
global lock order beside #3129 direct-report-cap-guidance — binding,
designation, sorted lifecycle, identity, then the cap leaf — and the
shared designation write states that report rewiring belongs in a set,
never there, with the live-shape test proving the old coordinator's
explicit reports stay during assembly. The guides state the same-user
trust model and the returning-grant behavior plainly.

The cap and org halves are assembled in one tree. The rewire stayed in
the set rather than the shared designation write, so a root move leaves
the old coordinator's explicit reports where its plan put them and can't
wait on its own lifecycle and cap flocks. Sorted record locks are exact
names, because a live alias beside its target otherwise hung the rewire
on itself, and org warnings carry the cap's fitted split and wider tree.
A real set and a real root move met in one registry in both orders, each
first writer stopped part way through its lock set and each result read
at a 30-second bound, so the second re-planned or read the designation on
the tree the first one left.

What remains is the joint proof: a real agentctl grant
feeding real agent-teams send, reply, revocation, chunked late parts, and
cloud delivery, plus one signed speaker message through a mesh hub hop
when #3115 mesh-relay-auth is in the same tree. One
minor gap stays named rather than faked: a repeat after the designation
landed can't redo declaration fixes that needed the old coordinator's
name, because the record no longer says who that was, so the flagged
declaration's own `agent-teams init` fix remains the recovery there.
