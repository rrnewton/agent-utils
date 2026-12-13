---
title: 'agentctl-direct-report-cap: cap direct reports at create and delegate a subset with a brief'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-13T01:08:26+00:00
updated_at: 2026-12-13T01:08:26+00:00
---

# Description

[spacecraft-preview] Owner request: a coordinator with many lanes is
spammed by its own automation, and nothing bounds how flat the org
gets. Notice shape is #3014 agentctl-notice-digest. This issue is the
shape itself. Neither needs the other to land.

Control is already a real tree in
`rs/agentctl/src/subagents/control.rs`. Edges name a generation by
token, `controller_of` walks to the nearest reachable manager, the
watcher skips a manager that cannot act, and a lieutenant is an
ordinary interior node whose lanes' notices go to it rather than the
top. Nothing makes anyone create that node.

- Rust `start` records proved ancestry or an explicit `--managed-by`
  (#2996 agentctl-start-managed-by). `--no-edges`, a profile with
  `record_edges: false`, or unproved ancestry creates a free-floating
  agent. Python `start` records no control edges at all
  (`py/agentctl/cli.py`), though it can read the tree.
- No manager, a manager in another registry, a stale token, or a cycle
  cut all hang under the designated coordinator in `agentctl tree`.
  Watcher notices and `send --to-manager` fall back the same way, so
  free-floating agents are direct load on one reader whatever the
  records say.
- There is no cap, span warning, or start preflight in either edition.
  `direct_children` already resolves direct `managed_by` children by
  token and can keep only `running` or `starting` records, but no
  caller counts effective children at the root.
- `agentctl manage` moves exactly one agent and sends no brief.
  Splitting a team today is one command per lane plus a hand-written
  brief that can disagree with the records, which is why it does not
  happen under load.
- Coordinator guidance pushes lane count up: a fresh agent per task,
  one reviewer per pull request, a dedicated lane per workstream
  (`skills/agent-utils-coordinator/SKILL.md`). Each is sound alone. No
  rule says when to widen a lane, freeze starts, skip a tick, or add a
  sibling coordinator instead.

A cap alone would be a trap. A coordinator already over it could not
start the sub-coordinator that fixes the shape, so the delegate path
and its cap arithmetic are part of this issue, not a follow-up.

# Design

One setting, one preflight, one delegate command, and guidance. No new
config file, no role registry, and no automatic split or retirement:
finished is not verified, and area boundaries are a coordinator
decision.

Cap defaults:

- `direct_report_cap` in the registry's `settings.json`, beside the
  existing tolerant keys in `rs/agentctl/src/profiles.rs`. Absent means
  8, 0 means off, and an unusable value warns and uses 8, as the
  seconds keys already behave. A warning is printed at 6 or more
  effective direct reports, so the split is planned before it is forced.
- Counted reports are `running` or `starting` records whose resolved
  `managed_by` parent is the manager. For the designated coordinator,
  live free-floating agents count too: no edge, an edge no record here
  answers to, another registry's edge, and a cycle cut, never the
  coordinator itself. Stopped, stopping, and launch-failed records do
  not count, and a corrupt record counts for nobody and is named in
  the warning rather than guessed.
- The effective manager of a create is the explicit `--managed-by`,
  else the ancestry-proved caller, else the designated coordinator.
  `--no-edges` and an unproved caller still count at the root, because
  that is who reads the notices. With no designated coordinator and no
  proved or explicit manager there is nobody to cap, and the existing
  unproved-edge warning stands.
- `start` refuses before any pane, record, slot claim, or brief when
  the create would exceed the cap, in every mode that creates a record:
  interactive, headless, and cloud. Adopt warns instead of refusing,
  because it is often recovery of a live pane. Restore, revive,
  rename, and stop are exempt; they create no new load. `manage` and
  `delegate` refuse when the destination would exceed the cap.
- No per-start bypass flag, which would be copied into every brief.
  Retire, delegate, or deliberately change the setting. The refusal
  names the manager, count, cap, setting, and direct reports, and
  prints the retire and delegate commands with those names filled in.
  It does not claim any lane is finished or idle, because a record
  alone does not prove that.
- Two starts can read the same tree. The check and record creation are
  serialised under one registry lock, or the remaining race is named in
  the guide with a test that shows its bound. It is never silently
  accepted, and no existing lifecycle lock is held in a new order
  without the lock-rank rules being updated with it.

Delegate an existing subset:

```text
agentctl delegate --to SUB NAME... --brief-file PATH [--dry-run]
```

- `SUB` is an existing live agent of this registry. Creating one stays
  `start`, with its profile, effort, and slot rules, below.
- Every name is validated before any write: same effective parent, not
  the root, not `SUB`, no cycle, no duplicate, and `SUB` inside the cap
  after the move. A free-floating lane's effective parent is the root,
  so it can be delegated without first recording an edge by hand.
  One bad name refuses the whole command and moves nothing.
- Edges are written under the named agents' lifecycle locks in name
  order, with proof `assigned`, as `manage --by` writes them.
  `created_by` never changes. A write failure part way reports exactly
  who moved and who did not, and repeating the command accepts lanes
  already under `SUB` rather than refusing them.
- One message is queued to `SUB`: the caller's brief, then a generated
  roster of name, purpose when recorded, lifecycle, and slot or
  directory, then what the sub-coordinator owns, meaning digests,
  questions, retirement, and a summary to its manager. The message id
  is derived from target, roster, and brief content, so a retry after
  a failed send does not brief twice. Moved lanes get no prompt; their
  next watcher notice and `--to-manager` send resolve the new edge.
- `--dry-run` prints the validated move, counts before and after for
  both managers, and the roster, and writes and sends nothing. Output
  is one JSON document either way.

Create the exit while full:

- `start SUB --takes-reports A,B,C` requires at least two effective
  direct reports of the new agent's effective manager, validates them
  as `delegate` does before launch, and judges the cap on the tree
  after the move for both managers. After a successful start it moves
  the subset and queues the same roster message. A launch failure
  moves nothing. A move failure after launch names the started agent
  and who moved, and the `delegate` command that finishes it.
- Without `--takes-reports` the plain cap applies, so the flag cannot
  become a bypass that takes one lane and adds a layer.

Pacing and wider lanes, as coordinator guidance rather than code:

- Skip: no new start at the cap or while three or more finished direct
  reports are unretired. Review, land, or retire first. A notice digest
  is a work list, and each line is acted on, retired, or delegated
  before anything new starts. Tick skipping is #3014
  agentctl-notice-digest.
- Sibling: plan the split at six reports and add or promote a sibling
  sub-coordinator by area at eight, with its own digest and tick
  config. The top reads sub-coordinator summaries, not lane traffic.
  Workers send to their direct manager; skip-level sends stay marked
  and rare (#1904 agentctl-send-to-manager-and-children).
- Wider before more: bundle related issues in one workstream into one
  lane brief, let a lane use its own harness subagents for read-only
  fan-out, queue same-workstream follow-ups to the warm lane, give one
  reviewer a stack where independence allows, and batch validation.
  Fresh context stays the rule for unrelated work and for an
  independent review. Width must not merge unrelated contexts, and a
  long-term lane is still not diverted to interrupt work.

Editions: the cap preflight lands in both, because a Python start that
ignored it would be the bypass. Python records no edge, so its
effective manager is the designated coordinator and it counts the tree
it already reads in `py/agentctl/subagents.py`; the refusal says a
manager is recorded with the Rust `manage`. `delegate`,
`--takes-reports`, and `manage` stay Rust-only with the rest of control,
and Python refuses them by name. No harness support changes, so the
matrix needs no cell; the commit says that rather than leaving it
unsaid.

# Acceptance Criteria

- Synthetic registries: the eighth effective report starts with a
  warning from six, the ninth refuses before pane, record, slot, or
  brief, and the refusal names manager, count, cap, reports, and both
  exit commands.
- Free-floating, stale-token, other-registry, and cycle-cut agents
  count at the root; direct reports of a sub-coordinator do not count
  at the root; stopped and launch-failed records count nowhere.
- Absent setting means 8, zero disables, an unusable value warns and
  uses 8, adopt warns, and restore, revive, and rename are exempt.
- Both editions refuse the same over-cap start from the same registry,
  and Python names the Rust control commands it does not have.
- Concurrent starts at the boundary cannot both pass, or the named race
  and its bound are tested and documented as designed.
- `delegate` moves a subset in one command, refuses a bad subset
  moving nothing, keeps `created_by`, queues one brief with a generated
  roster to the target only, and a repeat briefs nobody twice.
- A coordinator over the cap can `start --takes-reports` a
  sub-coordinator taking at least two reports, ending with both
  managers counted as designed; one report, a foreign report, or a
  launch failure moves nothing.
- Watcher notices and `send --to-manager` for a moved lane go to the
  sub-coordinator, and `agentctl tree` shows the new shape.
- Help, user guide, and coordinator guidance state the setting,
  defaults, counted agents, delegate commands, skip and sibling pacing,
  and wider-lane levers in the same commit.

# Notes

[spacecraft-preview] Filed from a read-only code audit requested by the
owner, with #3014 agentctl-notice-digest. Cap 8, warning at 6, and
three unretired finishes are defaults, not measurements: no live
registry was sampled. The cap is one setting, and the pacing numbers
are guidance.

Known cost: a Python start counts at the root until a manager is
recorded, so it can refuse where a Rust start under a sub-coordinator
would allow. That is stated in the refusal rather than hidden.
