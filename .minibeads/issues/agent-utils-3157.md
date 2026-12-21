---
title: 'host-retire-move: inventory, move, and retire a host across wrkslots, agentctl, agent-teams, systemd, bridges, and farmd, with proof and rollback'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
- wrkslots
- agent-teams
- farmd
created_at: 2026-12-17T15:05:00Z
updated_at: 2026-12-17T15:05:00Z
---

# Description

[galaxy mu-hostsweep] The owner asked (278) for a sweep of every reference to a retired host and a smoother way to move teams and lanes between machines, alongside promotion. Promotion answers which host leads. Nothing answers whether the old host is actually free to go, and a read-only audit of the most recent retirement shows how badly intuition does at that question: a host whose teams drained nine days earlier was still the only farmd worker allowed to claim jobs, with 31 of its 32 build profiles seeded nowhere else. Its agent-teams entries still advertised routes to the drained teams. Boot units for it sat enabled in a surviving copy of home, inert only because ConditionHost didn't match. One project's wrkslots configuration still selected the old host's shard, thirteen slots and all, while another project worked only because a local override masked a stale base value. An active timer on the new host was running a script out of the old host's ops tree, so the obvious cleanup would have broken a healthy job.

The audit also showed why a grep can't be the tool. The farmd worker record never contains the hostname; a worker ID and a label carry the identity. Live agent records contain the host's digits inside timestamps. Comments in active units, prose in archived output, regression comments in code, and hash-linked event shards all match a text search and none of them is a dependency. Telling these apart takes the knowledge each tool already has: wrkslots resolves its own machine override chain and salvage rules, farmd knows whether a worker can claim and which profiles are unique, agent-teams knows outbox and trust state, systemd knows effective units and enablement, and agentctl knows its bridge index.

Home makes it worse, because home travels by copy. A unit disabled on the retiring host can stay enabled in every surviving copy, armed behind a ConditionHost check. A clean inventory on one machine therefore proves very little about the others, and any proof the verb claims has to name the copies it actually checked.

# Design

One orchestrator, `agentctl host inventory|move|retire|prove|rollback`, following restore-teams in taking an explicit manifest and refusing host-wide discovery. The orchestrator composes JSON rows from per-tool adapters and never mutates another tool's private state itself. Manifest entries name an owner; entries the caller doesn't own become report-only blockers carrying the exact command that team would run. The manifest also declares the host's identity set — hostname, aliases, worker IDs, agent and bridge names, route names, paths — with derived candidates shown for confirmation. Unknown matches block apply.

Inventory runs read-only and first, always. Each row carries the adapter, the record, the matched field, a classification of live, armed, stale, history, or unknown, the observed evidence behind it, the owner, and the proposed action. Evidence means state, not filenames: enablement and the effective unit after drop-ins, last check-in and claim state and profile uniqueness, the machine source wrkslots resolved and whether slot storage exists and is salvaged, bridge-index membership, and whether referenced paths exist. The plan hashes its inputs without recording secrets, dry run is the default, and apply refuses when the world drifted since the plan.

Move and retire share an order, because the order is where the safety lives. Freeze and drain first: veto the worker, hold slot retirement, and treat deferred agent-teams mail to the old host as a blocker. Then rehome and prove the successor before touching the old host — reseed farm profiles and prove expected digests, register slots on the new shard from salvage, dry-run registry restore, get agent-teams check green. Cut over references next, moving bridge cursors while stopped and fenced against double delivery, re-minting credentials rather than copying them, and moving scripts that surviving timers run before anything archives the old tree. Seal last: append a host-retired event and make the old shard read-only instead of renaming hash-linked history, tombstone the worker record so old jobs resolve, untrust keys, banner the host documents, and revoke credentials at the very end. Retire without a successor replaces rehoming with named waivers, one per unique profile set, advertised entry, or unsalvaged slot; there is no blanket force. `wrkslots host-alias` keeps its meaning of same host, new machine identity, and the verb refuses it across machines.

Prove re-runs inventory plus active probes on every surviving copy of home the manifest names. Live, armed, or unknown rows fail it; stale rows need waivers; history is enumerated and allowed. Check-ins must age past a threshold, since a worker seen seconds ago hasn't retired whatever the plan says.

Rollback reads a step journal, one directory per move under the agentctl state directory, holding mode-0600 before-images of small configuration and the destinations of large state that was moved. Apply resumes an interrupted journal. The plan names a point of no return before credential revocation and shard sealing, because revoked values, delivered messages, and jobs that ran elsewhere don't come back; rollback before that point restores and re-enables, and after it the honest operation is a fresh move in the other direction.

Build it in slices: read-only inventory and prove first, then apply for systemd, agent-teams, and farmd, then wrkslots and agentctl rehoming, then rollback drills and documentation.

# Acceptance Criteria

- [ ] `agentctl host inventory` against a fixture and against a real retired host classifies every row from observed state, and it finds the cases a hostname grep can't: a claimable worker that never names the host, unique farm profiles, armed ConditionHost units in a copied home, a stale base machine value masked by a local override, and an active timer depending on a script path in the old host's tree.
- [ ] Comments, archived prose, backups, and hash-linked history classify as history without edits, unknown matches block apply, and entries owned by another team appear as report-only blockers with that team's exact command.
- [ ] Dry run is the default everywhere, the plan contains no secret values, and apply refuses a drifted plan, deferred mail to the old host, and a successor that hasn't proved reseeded profiles, salvaged slots, and a green agent-teams check.
- [ ] A throwaway team moves between two real hosts end to end — registry, slots, bridge cursor, routes, units, worker — and prove then passes on every named copy of home, with the old shard sealed and readable, old jobs still resolving, and credentials re-minted rather than copied.
- [ ] Retire without a successor refuses unique profiles, advertised entries, and unsalvaged slots until each carries a named waiver.
- [ ] An interrupted apply resumes from its journal, rollback before the point of no return restores configuration and enablement in a drill, and rollback after it refuses with the fresh-move command instead of pretending.
- [ ] Help, quickstart, and the user guides describe the manifest, the classifications, the order of operations, and what rollback can't undo; the harness support matrix gains a row if behavior differs per harness.
