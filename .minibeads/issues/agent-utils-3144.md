---
title: 'agentctl-transfer-registration: move a live owned agent between registries without changing who it is'
status: in_progress
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-17T01:05:00Z
updated_at: 2026-12-17T01:05:00Z
---

# Description

Promoting a live lane into another registry — as that registry's
coordinator, or under a sub-coordinator there — isn't possible today
without ending the runtime or inventing a new identity for it.
Nothing moves a live record between registries, and nothing retires
a valid one while its harness keeps running.

The nearby commands each stop short, and the audit behind this issue
checked them in code rather than in their guides:

- `adopt` registers the pane as foreign under a freshly minted
  token. It drops the slot, queue, purpose, `created_by`,
  environment names, launch history, and former tokens, because it
  only knows what the live pane reports.
- `retire-stale-registration` archives metadata without touching a
  runtime, but its proof only accepts a missing pane or a replaced
  presentation. A registration that still matches its live pane
  refuses by design.
- `stop` archives the complete record and queue by closing the
  owned tab. That's an ending, not a move.
- Restore's `also_registered` points another registry's coordinator
  record at the coordinator's live pane, by anchoring or re-adopting
  it. It's coordinator-only duplication: the source stays owned, the
  other side gets an adopted record, and two registries then drive
  one pane.
- `manage` and `delegate` move manager edges inside one registry,
  `move` changes a Herdr workspace, and `promote` only marks a live
  `launch_failed` record running. None of them crosses a registry.

So the operator's choices are all bad in a different way: lose the
conversation, lose the identity that bindings and edges resolve by,
or leave two records driving one pane.

```sh
agentctl --registry SOURCE transfer-registration NAME \
  --to-registry DIR (--managed-by MANAGER | --clear-manager) \
  [--as-coordinator] [--expected-token TOKEN] [--dry-run]
```

# Design

The first slice covers one live owned interactive Herdr agent, with
`--dry-run` in it from the start. Foreign, relay, tmux, headless,
and cloud records refuse by name until their own slices prove them;
a record this command can't carry whole doesn't move in part.

**Identity doesn't change.** The destination record keeps the same
token and former-token proof (`former_tokens`, name history, former
names), adapter, harness pin, native session,
slot and slot project, profile, launch spec, environment names,
purpose, pinned and standing flags, `created_by`, goal, paused
state, and record schema with its unknown keys. Only `managed_by`
changes when the pane stays where it is. When the destination
policy needs another workspace, Herdr reassigns the pane, tab, and
workspace, and possibly the terminal, so those presentation fields
follow its proved transition and nothing else does.
Same-token bindings therefore keep resolving to the same generation
when a bridge reads the destination registry, and the command
doesn't rewrite binding rows to get there.

The queue moves whole: both inboxes, inflight, processed, failed,
and the cancellation lanes. Processed history isn't bookkeeping —
it's what recognises a retried message id instead of typing it
again — so leaving it behind would break duplicate suppression.
Per-agent artifacts and lineage travel by manifest, and an unknown
artifact refuses by name rather than dropping quietly. The progress
declaration moves too. Landing holds don't: they're name-keyed
registry state about a chain of agents, not token proof, so an
active hold naming this agent on either side refuses until the
operator settles it. Live rename aliases carry when the destination
names are free and refuse when they aren't.

**Placement is explicit.** `--managed-by NAME` or `--clear-manager`
is required, with no guessing default, because a source edge can't
name a destination manager. `--as-coordinator` is its own flag and
requires `--clear-manager`; designation goes through the existing
designation seam under its locks, and the report names any reports
that seam rewires. A source designation still naming this agent
refuses, since the operator has to designate a successor there
first. Children left behind stay where they are and get named in the
report — their edges name the source registry and this token, so
control decisions skip them rather than inventing a parent. The
direct-report cap warns instead of refusing, as adoption does,
because this is recovery-shaped placement of a lane that already
exists.

**The destination refuses what adoption refuses.** A duplicate pane,
terminal, or native session, an existing name, a live alias
collision, pending rename, revive, move, or transfer journals on
either side, and unreadable neighbors all refuse before any write,
with the conflicting key named. The profile the record names has to
resolve in the destination to the definition a later restart would
apply; a missing or different profile refuses by name instead of
surprising the first revive. A workspace policy that doesn't match
the pane's live label isn't a refusal any more when the pane can
move natively: the next section joins Herdr's own workspace move to
this journal, because telling the operator to move the pane first
named an order that doesn't exist. `agentctl move` only moves an
agent into the workspace its own registry configures, so a lane
whose whole point is a new team's workspace could neither move
first nor transfer first.

**One journal covers both registries.** The immutable plan carries
one transfer id, both registry identities, the exact record digest,
the artifact and queue manifest, the placement, and the binding
scope it checked, and it's published in both registries so either
side can see the transfer standing. A pending transfer journal
quiesces the named agent everywhere it matters — drains, sends, and
lifecycle verbs refuse it by name — which is what makes the
in-between states safe rather than merely brief.

Locking follows the global order the tree commands settled, taken
for both registries in canonical registry order so opposite
transfers queue instead of deadlocking. The source stays quiesced
under its lifecycle and queue locks, and the pane lock is held
across the flip, so no drain types while ownership changes. The
destination directory is staged outside the active namespace first,
then proved there: the destination loaders read the record and
queue, the live pane, terminal, harness pin, and session still
match, and the manifest hashes check out. Only after that proof does
the staged directory become the active record, get read back in
place, and only then does the source archive. A crash anywhere
leaves the journal standing and the agent drainable nowhere, never
in two places; rerunning the same command derives the phase from
the journal and the hashed state it finds, refuses state it didn't
create, and finishes to one end state.

The source archive is proof, not a second copy of the work: it names
the destination registry, transfer id, token marker, placement, and
queue manifest, and it holds no queue items a later revive could
carry back. Commands that were waiting on the source name find that
proof and refuse naming the destination, instead of recreating a
record.

## The workspace move lives inside the same journal

The invariant: one journal, published in both registries, covers the
registry flip and Herdr's native workspace move together, so a crash
anywhere reruns to one end state and the agent is drainable nowhere
until it does. When the journal goes, the destination record names a
pane whose live workspace label is the destination policy. While it
stands, a rerun derives which halves are done from the journal, the
hashed files, and what Herdr reports, and it either finishes the
rest or refuses naming the half that's owed and the state that
disagrees. No pane close, signal, stop, or native-session resume
appears anywhere in the path, and the command types nothing, so the
queue history it carries whole is still what suppresses a retried
prompt afterward.

One correction to the shape this section started from, because the
code proved it wrong: the pane doesn't keep its identity across a
cross-workspace move, and neither do its tab and workspace. Herdr
assigns a new public pane ID and the moved pane lands in a freshly
labelled tab (`move_pane_to_new_tab` in `rs/agentctl/src/client.rs`,
which validates the returned transition, and
`move_preserves_the_managed_process_and_commits_the_new_herdr_identity`,
where `owned` becomes `project-pane`). A new terminal ID is possible
too. `repin_moved_terminal` exists for exactly that case, and it
records the new terminal only while the pinned harness process is
still the pane's foreground program.

So the identity that doesn't change is the process and the
generation, not the presentation. The token and its former-token
proof, the kernel harness pin, the native session, the slot and its
project, the profile, the launch spec, environment names, purpose,
pinned and standing flags, `created_by`, goal, paused state, the
aliases and lineage, and the whole queue are the source bytes. Four
record fields are allowed to differ in the destination: the manager
edge the placement settled, and the pane, tab, and workspace Herdr
assigned, with the terminal following them only under the anchor
proof above. A queue whose target binding names a pane is rebound
to the new pane in staging, which is what `agentctl move` does to
the source queue; a binding that names a session doesn't mention
the pane at all. Because Herdr chooses those IDs during the move,
the journal can't pin the destination record's bytes in advance. It
pins the source record and manifest instead, and every run derives
the one destination record those bytes plus the proved live
presentation allow, then hashes what stands against that derivation.

The ordering follows from two more pieces of evidence. A native
agent's Herdr name follows its pane through the move, and that name
is the recovery identity `agentctl move` already trusts when its
registry write was interrupted: the old pane must be gone, exactly
one presentation of the named pane must sit in the destination
workspace, its tab must hold no other pane, and the session, harness
kind, working directory, and workspace label must still resolve.
Staging is the half that can fail for dull reasons like a full disk,
so it goes first while the pane still matches its record. The
command therefore runs admission and every refusal, publishes the
journal in both registries, stages and hashes the copy outside the
active namespace, moves the pane or derives that Herdr already
moved it, rewrites the staged record and queue target to the proved
presentation, and only then proves, publishes, reads back,
designates, archives the source, and clears the journals last, in
the flip's existing order. Flipped but not moved isn't a state this
ordering can produce. A rerun that finds the destination record
published while Herdr puts the named pane back in the source
workspace is looking at a hand move, not a phase, so it refuses with
the journal standing instead of guessing which side to believe.

The journal carries the move as a plan and never as a counter: the
source pane, tab, workspace, and label, and the destination
workspace ID and label admission resolved from the destination
policy. There's no `move.json` beside it, because a second journal
would need its own reconciliation with the first. The schema becomes
`agentctl-transfer/v2` for every transfer, since an older build
that read a move plan as an unknown key could flip a registry
without moving anything, and no live registry has run either
version. A pending standalone move still refuses transfer admission
by name, and a standing transfer journal refuses `agentctl move` in
both editions, through the same load that refuses sends and drains.
The claim check also reserves the moved pane while the journal
stands, by asking Herdr where the managed name points, so adoption
under another name can't take the pane in the crash window between
the move and the flip.

Locking doesn't change shape, and that's what keeps opposite
promotions queueing. Both registries' binding, lifecycle, and
identity locks are taken in canonical registry order before the
source queue and pane locks, so the second of two opposite
transfers waits on the first registry's binding lock rather than
holding half of what the first one wants. The transfer holds the old
pane's lock across the move and takes the new pane's lock as soon as
Herdr has proved it, then keeps both until the journals go. Nothing here takes a binding, lifecycle, identity,
or queue lock inside a pane lock, and designation stays the leaf lock
the flip already used, so the order can't cycle with a drain or an
adoption either.

Only an owned native Herdr agent can move this way, and every other
record refuses by name before any write. Native means adapter
`herdr` with the harness anchor a flat record carries; a custom
pane (`herdr-pane`, which is how Muse usually launches, and a
nested row with no anchor) is reported to Herdr under its harness
kind rather than the agent's name, so there's no name to recover
the new pane by after a crash. Adopted, relay, tmux, headless, and
cloud records don't reach this check at all, since the flip already
refuses them. A tab holding another pane refuses too, as it does in
`agentctl move`, along with a destination workspace that doesn't
exist or isn't uniquely labelled, a managed name that doesn't point
at the recorded pane, and a recorded tab or workspace that disagrees
with the live presentation. Each refusal names its key. The
custom-pane refusal also names the manual sequence the command
won't fake — announce, wait for the lane's own safe point, stop the
source record, and resume the same native session in the
destination — and it says plainly that the token and queue history
don't survive that dance. A custom pane whose label already matches
the destination policy still transfers without moving, exactly as
the flip allowed before.

Two policy details are worth stating because a rerun will meet them.
If the destination policy was removed while the journal stood, the
rerun finishes to the exact workspace ID the journal names, which
is the precedent a pending standalone move set. If the policy now
names a different label, the rerun refuses with the journal
standing, since finishing would land the agent in a workspace the
destination itself won't drain.

Where this journal hands off, and stops: the report names the bridge
units and discovery entries, watchers, timers, and restore sets
still referencing the agent, with the systemd census still unchecked
by name, but the command repoints no bridge and claims no channel.
Per-registry unit names, the workspace key in team formation, and
the agent-teams join and refusal detail below stay their own slices.
A promotion that needs those steps still needs an operator for them,
and the report is the list that operator works from.

**Rollback is a reverse transfer, not time travel.** Naming the
transfer id moves the same token back under the same journal
discipline, carrying the queue and history as they stand then, with
an explicit manager choice again and proof archived on the side the
agent leaves. A reused name, a different token, or a destination
that no longer passes the checks refuses by name. Prompts typed in
between stay typed, and the report says so plainly.

**Services stay out of the command, and the report names them.**
Watchers, restore desired sets (pinned lists, exclusions, the
coordinator, and `also_registered`), bridge discovery entries and
units, inbox and tab-hygiene state, settings, and profiles are
registry-level state that doesn't move; the report lists every one
still referencing the agent, and anything it couldn't check is
named unchecked rather than empty. This matters most for restore: a
paused record still has a running lifecycle, so a registry-derived
desired set would revive it at boot on whichever side still lists
it. The dry run prints the same report the real run would, while
taking no registry lock and writing nothing. An existing bridge
state lock may be taken shared for the binding scan, exactly as the
rename scan takes it, because no lock file is made there.

# Acceptance Criteria

- [ ] A live Muse lane and a live Claude lane each transfer with
  token, former proof, slot, queue, profile, and launch spec
  unchanged, and no pane close, signal, or typing happens on the
  way. A bound bridge thread still routes to the same generation
  afterward.
- [ ] A crash at each journal step, rerun, reaches one end state:
  never two drainable records, never registered nowhere once the
  journal stands, and no prompt typed twice, inflight items with a
  dead claimant included.
- [ ] The refusals above each name their key and change nothing, and
  the cap warns without refusing. Children left behind, registry
  state that didn't move, and services still referencing the agent
  appear in the report, dry run included.
- [ ] Coordinator and sub-coordinator placement both work, restart
  and revive run in the destination from the carried profile and
  slot, and rollback returns the same token with proof on both
  sides.
- [ ] Python behavior is stated in the harness support matrix in the
  same commit as the verb, with the guides and changelog matching
  the code.
- [ ] A promotion whose destination policy needs another workspace
  moves the pane and flips the registry under one journal, for an
  owned native Herdr agent. A crash on either side of the workspace
  move reruns to one end state with the process, token, and queue
  unchanged and the live label matching the policy, while a journal
  that stands with Herdr disagreeing about the pane refuses naming
  the half that's owed. Records that can't move natively refuse by
  name before any write.

# Notes

One smaller trap belongs in the same audit trail: a stopped headless
agent reports `agent_status` stopped with no probe error, because
the status path doesn't probe a record that isn't running. That
reads as a clean probe to anything checking only the error field,
so transfer must judge liveness from the record and the live pane
proof itself, never from an absent probe error.

First slice landed on its branch: journal shape, admission, and
`--dry-run` in the Rust edition, with the flip and rollback refusing
by name. Still owed for the flip itself are staging outside the
active namespace, publishing under the pane lock with the source
archived only after destination proof, the pending-journal quiesce
of drains, sends, and lifecycle verbs, rollback as a reverse
transfer, the systemd unit census, and the crash-at-each-step tests
above.

A cold review of that slice found the dry run refusing ordinary real
queues and approving plans it couldn't bind to one moment. The
follow-up models the whole queue, rechecks everything it judged
before printing, walks every session selector and `name_history`,
and keeps the journal out of its own digest.

The flip followed, against fixtures only: staging, publishing under
the pane lock, source proof after read-back, journal quiesce in both
editions, and a crash at each step rerunning to one end state.
Rollback, restart and revive in the destination, and the systemd
census remain, and no live registry has run it.

The workspace move joined that journal in 0.34.0, for an owned native
Herdr agent only, with the design above and the matrix, guides, skill,
and CLI help matching it in the same commit. Its tests cover the seam
specifically — a crash at each step on either side of the move, moved
but not flipped, a published record whose pane went back by hand, a
standing journal with Herdr disagreeing about the pane, a reassigned
terminal, a pane-bound queue that mustn't retype processed history,
and the refusals — but they are written and unrun, because the host
had one heavy job already and this lane ran no cargo, build, or
validate. The focused command owed is
`RUST_TEST_THREADS=4 cargo test --release --no-fail-fast --manifest-path rs/Cargo.toml --target-dir rs/target/validation-tests -p agentctl --lib transfer`,
with `cargo clippy --release --all-targets --manifest-path rs/Cargo.toml -p agentctl -- -D warnings`
and `cargo fmt --all --manifest-path rs/Cargo.toml -- --check` beside
it, and the version pins want
`cargo test --release --manifest-path rs/Cargo.toml --target-dir rs/target/validation-tests -p agentctl --test build_provenance`.
Nothing here has touched a live registry, a live pane, or a real
team's state. Between this and a promotion nobody has to choreograph
there still stand those runs, a gate, restart and revive in the
destination, rollback, the systemd census, and the neighbouring
slices below — above all a recovery identity for custom panes, since
that's how Muse usually launches and the last promotions were Muse
lanes.

A live promotion of a lane into its own new team (2026-12-17) hit
the gaps this issue exists for, in order, and each one belongs in
the transfer and team-formation work rather than a rival issue:

- No transfer command ran, because none is live. The operator
  waited for the lane's own safe point, stopped the source record,
  and resumed the same harness session in the destination registry
  as its designated coordinator. The conversation survived; the
  token, queue history, and identity proofs above didn't, and the
  move needed a planned announce-before-and-after dance to keep
  the chat channel answering.
- The bridge followed by hand. Pointing an existing bridge unit at
  the destination registry meant editing its `--registry` argument
  and restarting it, with health and a real published message
  proved again afterward. A transfer report that only names
  services leaves this step manual, so the follow-up should either
  repoint the named bridge unit under its own journal or print the
  exact edit and restart sequence it won't do itself.
- Two lanes bound the same chat channel minutes apart, and the
  second had to disable its duplicate bridge before it admitted
  anything. Nothing claimed the channel atomically. One bridge per
  channel needs to be a check the bind itself makes, refusing by
  name when a live unit already serves it.
- `install-units` writes generic names, so a third team on a host
  can't take the default restore and watch units: those names
  already pointed at another registry, and the command rightly
  won't override a unit naming someone else. The operator wrote
  registry-qualified units by hand. Per-registry unit names should
  be a supported multi-team shape, not hand work.
- The destination profiles carried no workspace key, so nothing
  placed the coordinator in its own workspace until an operator
  added the label with a backup and readback. Team formation
  should name that decision up front, since profile contents stay
  owner policy and a setup lane shouldn't discover it mid-move.
- `agent-teams join` declared the new team and added its teams.json
  entry, but it didn't touch either routing list on the teams that
  were already there. The new coordinator's first proof send was
  refused because the receiving team didn't accept it, and the
  receiver's `may_send_to` didn't list the new team either, so a
  reply would have failed next. The documented same-host trust
  didn't rescue the send, and `agent-teams coordinators` still
  showed the new registry as "(no team declared)" while `check`
  passed, so the coordinator index and the declaration disagreed.
  Join should offer the peer edits explicitly — each receiving
  team's own declaration stays its owner's to change — and refresh
  or re-read the index entry its declaration just made true.
- The refused send said nothing useful. It exited 65 with
  "local refused: refused", while the receiving ledger held the
  real detail all along: "sender X may not send kind info to team
  Y". A refusal the ledger can explain should reach the sender
  with that explanation and the declaration to fix, because the
  sender otherwise can't tell an accept-list gap from a route or
  proof failure. The refused id also isn't reopened, which the
  output doesn't mention; the rerun needs `--again` or a fresh
  key, and saying so belongs in the same message.
