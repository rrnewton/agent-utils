---
title: 'cloud-revive-liveness: revive can never prove a cloud lane dead, so one missing viewer refuses every boot restore'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- restore
- cloud
created_at: 2026-12-24T08:51:50+00:00
updated_at: 2026-12-24T08:51:50+00:00
---

# Description

[galaxy-preview] A cloud lane whose local viewer pane is gone makes boot
restore refuse that lane on every boot, and no boot change helps. The
diagnosis ran read-only on 2026-12-24, with `restore --dry-run` on the
exact binary the restore unit would run (main `e9a404769a7c`, agentctl
0.50.0), because that unit had never run and no restore report existed.
Nothing was drained, restarted, revived or stopped to learn this.

The record wasn't the problem. Status showed a complete agentcloud
record — profile, recorded native session, pane and a pinned viewer
identity from the current boot — and the team manifest found no record
gap for it. Only the local presentation was gone: the recorded pane
wasn't present, no terminal was attached, and the pinned viewer process
no longer existed. The remote session itself wasn't halted; the cloud
side called it idle and done, last active on 2026-12-11. The tooling
disagreed with itself for exactly that reason. The manifest and its
embedded verify called the lane alive, since they ask the cloud session,
while restore asks the local pane. Restore refused it, the only refusal
in the dry-run, with "recorded harness process death is unverifiable; a
missing pane in the current boot is not proof of death".

The code on main explains why, and it's worse than a same-boot quirk.
`liveness_identity` in `rs/agentctl/src/subagents.rs` returns a harness
anchor for native terminal adapters, `harness_identity` for
`harness-wrapper`, and `custom_process_identity` for everything else. A
cloud record has none of those, because its only local identity is
`agentcloud.terminal_identity`, which that selector never consults. So
`revive_liveness` in `rs/agentctl/src/subagents/revive.rs` lands on
`Unknown` unconditionally, and `previous_boot_proven_dead` fails closed
for the same reason. Restart has a dedicated `restart_cloud` branch in
`rs/agentctl/src/subagents/cloud.rs`, but revive doesn't, and restore
goes through revive. In practice every future boot restore would have
exited 74 with this lane refused, until somebody retired it by hand.
Somebody did retire the finished experiment during the diagnosis, and a
second dry-run then showed nothing refused — but that cleared the
instance, not the gap. The next cloud lane whose viewer dies hits it
again.

This isn't #2793 agentctl-restore-cloud-agentterm-viewers. That issue
reopens a proven-dead cloud viewer from watch, repair and restore. Here
restore never gets that far, because the revive planner refuses the lane
before any viewer question is asked. A fix for one doesn't close the
other, though they'll want to share the viewer proof.

The number is surveyed rather than assumed. After a fetch, issue and
comment files across 2,244 refs (1,760 distinct tips, 934 distinct
tracker trees) run contiguously through 3438 apart from a fixture at
9999, and 693 registered worktrees hold nothing past 3438 either. No
refname carries 3439 or 3440, 17,436 commit bodies cite nothing past
3438, 6,421 unique issue blobs from reachable history mention neither
number, neither path appears in history, the reflog or the stash, and
the top-level coordinator and lane scratch prose holds no claim — its
only hits are commit ids, line numbers and measurements, read rather
than counted. The reserved 3300-3349 block (filed as #3300) sits below the range, so it isn't in
play. A lane on another host may still claim 3439, which is one of the
things the coordination message asks. This record names no host, lane,
session, pane or local path.

# Design

- Give revive a cloud branch the way restart already has one. A cloud
  record's liveness is two questions, not one: whether the recorded
  remote session is live, which only the cloud side can answer, and
  whether the local viewer is live, which `agentcloud.terminal_identity`
  can prove in the current boot and which a boot change proves dead on
  its own. Neither answer should be inferred from the other, and a
  missing viewer must never read as a dead agent.
- Let a restore complete around each honest state. A live remote session
  with a proven-dead viewer wants its viewer recreated against the
  recorded session, which is #2793
  agentctl-restore-cloud-agentterm-viewers' path, and it shouldn't refuse
  the lane or fail the run. A remote session the cloud side proves gone
  or halted wants a named finding with a remedy, not an unverifiable
  harness death. Only a state nothing can prove stays a refusal, and its
  reason should say which half couldn't be proved.
- Keep the fail-closed shape the native paths have. An unreadable cloud
  answer, a malformed terminal identity, or a viewer process that might
  still be the recorded one proves nothing, and no part of this creates,
  halts, resumes or stops a cloud session on its own. Retiring finished
  cloud lanes promptly keeps them out of the desired set in the meantime,
  but that's operator hygiene rather than the fix.

# Acceptance Criteria

- A fixture cloud record with a recorded session, a missing pane and a
  terminal identity from a previous boot no longer lands on `Unknown` in
  revive planning. The dry-run names the cloud state it proved instead of
  refusing with an unverifiable harness death, and the same case in the
  current boot, with the pinned viewer process proven gone, reads the
  same way.
- A restore dry-run holding such a lane beside ordinary lanes would
  complete, or refuse only for a reason that names the unproven half. No
  cloud session is created, halted, resumed or stopped by planning or by
  the viewer repair.
- The manifest, verify and restore agree about the lane, or each says
  plainly which question it's answering — remote session or local viewer
  — so one lane can't read alive in one report and refused-as-unverifiable
  in another without either report saying why.
- Negative cases stay refused: an unreadable cloud answer, a malformed
  terminal identity, and a viewer identity that still matches a live
  process. Nothing here needs a live cloud session; the cloud answers are
  scripted the way the existing cloud tests script them.

# Notes

[galaxy-preview] Filed from a read-only boot-restore diagnosis on
2026-12-24. Restore wasn't run for that boot, deliberately: a completing
run would have revived an unrelated headless lane and disturbed its
standing queue, which wasn't worth a green report. Everything above comes
from dry-runs, status, the team manifest and source reads at the binary's
own commit. Related: #2793 agentctl-restore-cloud-agentterm-viewers (the
viewer repair this refusal blocks), #1944 agentctl-revive-missing-pane-dead-proof (the
selector and boot proof the cloud record falls through), and #3440
failed-wrapper-old-snapshot, the other finding from the same diagnosis.
