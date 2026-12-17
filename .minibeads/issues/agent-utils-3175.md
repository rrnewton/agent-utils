---
title: 'agentctl-promote-team: one command promotes a lane and its reports into their own team, proved whole or refused by name'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
- agent-teams
created_at: 2026-12-17T22:10:00Z
updated_at: 2026-12-17T22:10:00Z
---

# Description

Promoting a lane into its own team is still choreography, and the record
is only one part of it. #3144 agentctl-transfer-registration moves one
live owned agent between registries without changing who it is, with the
native Herdr workspace move joining that journal in its own slice. That
leaves the rest of a promotion to whoever is running it: the lane's
reports, the bridges that serve them, watchers, restore sets on both
sides, unit names, and the agent-teams declarations that let the new
coordinator speak at all.

Two live promotions show where hand choreography fails, and neither
failure was the pane. Herdr moves a live pane between workspaces natively
(`herdr pane move --new-tab --workspace`), and `agentctl move` already
wraps it with a durable intent, queue rebinding, and recovery on rerun.
What went wrong was everything around it:

- A plan named two bridges where three were active on the source
  registry. The third was transient and served one lane, and only a
  second agent's read-only inventory caught it before cutover. A missed
  bridge keeps draining an old record, and a transient bridge doesn't
  survive a reboot anyway, so neither dry runs nor operator lists are a
  terminal state.
- The other promotion edited a bridge unit's `--registry` by hand,
  disabled a duplicate after two lanes bound the same channel minutes
  apart, wrote registry-qualified restore and watch units by hand
  because `install-units` writes generic names, and added the missing
  workspace key to profiles mid-move. `agent-teams join` then touched
  neither peer routing list, the coordinator index still said no team
  was declared while `check` passed, a cross-host declaration named the
  sender with a host suffix the envelope never carries, and the refused
  send said "local refused: refused" while the receiving ledger held the
  real reason.

#3144 keeps services out of the transfer command on purpose, and its
report names what still references the agent. This issue owns the
composed command above it. It isn't a rival transfer: every agent still
crosses under a #3144 journal, and the follow-up bullets at the end of
#3144 become acceptance here instead of notes.

```sh
agentctl --registry SOURCE promote-team ROOT \
  --to-registry DIR --team NAME (--include-reports | --leave-reports) \
  [--defer NAME]... [--peer TEAM[@HOST]]... [--dry-run]
```

`promote` already means marking a `launch_failed` record running, so the
verb needs its own name.

# Design

**Exit 0 means the end state is proved.** Every other outcome is loud.
Admission refuses before any write, naming the key, or the journal stands
and says which clauses are still owed. Nothing required becomes a warning,
and evidence the command couldn't check is a refusal rather than a
footnote. The safety half never relaxes — one owner, one drainer, one
bridge per channel — while the completion half may stand open without
holding the team hostage, since a destination that's already the sole
owner should keep working while a teams proof is owed.

**The plan comes from a census, not from the operator.** `discover_all`
already finds every agentctl service on the host, transient units
included, and returns unreadable units with reasons; bridge discovery
adds registry `bridges/` entries and the per-user index. Promotion needs
both, plus restore.json on both sides, timers and scheduled pairs, the
coordinator index, and the teams declarations. Every unit referencing
either registry gets classified as moving, staying, shared-host, or
unknown, and unknown refuses. Bridges attach by their state and thread
bindings rather than by name, so a bridge nobody listed still appears in
the plan. Channels appear as digests and unit environment values never
reach a journal or a report.

**Admission settles every authority question first.** Profile contents and
the workspace label stay owner policy, so a destination with no workspace
key refuses naming that decision instead of discovering it mid-move. The
same pass settles enabling units, converting transient bridges to
persistent ones, peer declaration edits, and how bridges and teams get
proved. A peer declaration on another host isn't this command's to edit:
it must already be right, sender spelling and kinds included, or it stands
owed and the command doesn't exit 0. Records this command can't carry —
adopted, custom-pane, relay, tmux, headless, cloud, a tab with a sibling
pane — refuse by name before any write, naming the manual sequence it
won't fake. Those limits are ours, by the way. Herdr moves any pane and
doesn't care who owns it, and the docs should say so.

**One promotion journal covers the tree.** It's published in both
registries, it binds the census and plan by digest, and per-agent #3144
transfer journals run under it: the root first as designated coordinator,
then reports breadth-first, because a manager has to be live in the
destination before an edge can name it. Bridges and watchers serving
moving agents stay held across the flip, and a pending journal quiesces
every named agent on whichever side currently holds it. Units running a
binary too old to honour that quiesce refuse, or stop for the window with
the operator's explicit say-so. Internal edges keep their tokens and take
destination registry identity; edges crossing the boundary are explicit
choices with no guessing default, children left behind stay named, and the
direct-report cap warns as it does for transfer.

Identity needs one honest correction from Herdr's own docs. A pane moved
into another workspace receives a new workspace-qualified pane ID, with a
new tab, and the terminal may change; `repin_moved_terminal` already
handles either way. Token, process, harness pin, native session, slot,
profile, launch spec, and queue are what must not change, and the journal
carries the old-to-new pane mapping as proof. No tab move exists in Herdr,
so a multi-pane tab can't cross as a unit anywhere. Slots don't move
storage either: the record carries its slot and project, and the report
says plainly when that project isn't the destination harness.

**Services follow under the same journal.** The destination gets
registry-qualified watcher, watch, and restore units — the shepherd unit's
key pattern already does this, so a third team shouldn't need hand-written
names — and restore desired sets get edited on both sides, since a paused
record still has a running lifecycle and would revive at boot wherever a
derived set lists it. How restore treats a pinned name whose record is
gone needs checking rather than assuming. Bridges go last. `chat repoint`
retargets an agent inside one registry, so crossing registries means
editing the unit's `--registry` and restarting it, with the state
directory, bindings, and same-token threads intact and the discovery index
rewritten on start. One bridge per channel is a claim the census checks,
refusing by name when a live unit already serves it.

**Proof belongs to the command.** A watcher that's merely active proves
little, so its state has to be fresh after the flip. Restore dry runs on
both sides have to show the destination's desired set and the source's
without the moved names, `!who` rendered for the destination has to show
only that team with the tree's shape, and old records have to be unable to
drain or revive. Bridge proof is health plus, when the operator chose it
at admission, one factual cutover reply under a deterministic request id
with its sent receipt read back. Teams proof is a delivered message to
each named peer under a deterministic key, with `check` and the
coordinator index agreeing afterwards. A refusal the receiving ledger can
explain reaches the sender with that explanation, the declaration to fix,
and the note that a refused id needs `--again` or a fresh key. No proof
message posts or types twice on a rerun, because every external effect
carries an idempotency key derived from the promotion id.

A working lane that can't move now is ordinary, so `--defer NAME` records
that lane and its exact boundary in the plan. The journal then stays
standing and the command doesn't claim success until a rerun brings the
lane over. Rollback is a reverse promotion under the same discipline, not
time travel: prompts typed and messages posted in between stay typed and
posted, and the report says so. Locking follows the canonical registry
order transfer settled, extended with a stated order for the user manager
and teams state, so opposite promotions queue instead of deadlocking.

# Acceptance Criteria

- [ ] A fixture team with a root, nested reports, and three bridges —
  one of them transient and absent from every operator input — promotes
  whole. The census finds all three, the tree keeps its shape and tokens,
  and no pane close, signal, stop, or native-session resume appears
  anywhere in the path.
- [ ] A crash at each phase, rerun, reaches one end state or a standing
  journal naming what's owed: never two owners or drainers, never two
  bridges on a channel, and no prompt, reply, or teams message sent
  twice. A deferred lane keeps the journal standing until it moves.
- [ ] The refusals above each name their key and write nothing, unchecked
  evidence included. The dry run prints the same report the real run
  would, census and proofs included, while writing nothing.
- [ ] Watcher, watch, and restore units end enabled under
  registry-qualified names, restore dry runs and `!who` prove both sides,
  and a wrong peer sender spelling refuses with the declaration to fix
  rather than a bare refusal.
- [ ] Python behaviour and per-harness support are stated in the harness
  support matrix in the same commit, `move` included, with guides, skill,
  and changelog matching the code. A capability that only exists for owned
  native Herdr agents reads that way everywhere.

# Notes

Neighbouring work stays where it is. #3135 restructures a tree inside one
registry and grants a team speaker, #677 repoints a bridge inside one
registry, #1793 cultivates workspaces, and #3144 owns the per-agent flip,
its rollback, and restart and revive in the destination. This issue needs
#3144's flip and workspace move first; the census, unit names, and teams
refusal detail don't depend on them and can land earlier, since each one
removes hand work from the next manual promotion even before the composed
command exists.

Nothing here has run against a live registry, and the design came from
code, help text, and two promotions' evidence rather than from watching a
pane move. Whether the terminal ID changes in practice is one thing the
first live proof should record.
