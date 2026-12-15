---
title: 'muse-identity-launch-failed: one unsettled identity look fails a live Muse launch, and the record keeps no reason'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T18:07:42+00:00
updated_at: 2026-12-15T18:07:42+00:00
---

# Description

[spacecraft-preview] Audit of why a Muse identity can end as
`launch_failed`, across both editions, the launch paths, and the
harness matrix. No live lane was launched or stopped for it.

The short answer is that `launch_failed` covers much more than a
harness that never came up. On the standard custom-pane path, one
identity or screen look that did not settle inside the startup bound
was enough, and a record carrying caller or profile environment then
kept no reason at all. Session discovery, by contrast, cannot fail an
ordinary Muse start, and an unknown model name in a full footer
cannot either. The bounded slice below fixes the proven part; the
identity commit after the composer, the relay and tmux looks, and one
uncaptured narrow footer remain here.

## What the audit found

- **Process and pane identity, proven.** `start_pane_agent` in
  `py/agentctl/client.py` and `start_pane_agent_boxed` in
  `rs/agentctl/src/client.rs` pin the launcher by its opened launch
  image, then re-verify that generation around every screen read.
  Finding it propagated any terminal-host or kernel error at once —
  in Rust that includes a short-lived helper with no argv, which
  `custom_harness_observed` tries to observe and Python simply
  skips — and the readiness loop did the same for a torn foreground
  group, a failed read, the final look, and the pane report. The slot
  sandbox entry beside them already assumes a process mid-exec can
  yield one incoherent look, and the tmux loop already treats a
  failed foreground proof as unsettled. The custom-pane path was the
  strict outlier.
- **The reason was thrown away, proven.** Environment values may be
  echoed by a terminal host, so an environment-bearing start or
  revive omits the raw error. It omitted the whole reason with it,
  which is why this audit had to start from a lifecycle word.
- **Session id discovery does not fail a start.** Muse reports no
  session to the terminal host. Rust capture from the runtime's own
  report or held files (`capture_held_session`) only warns or leaves
  the id unknown, duplicates included, and Python takes no held-file
  capture at start at all. What can fail is a host-reported session
  that is incomplete, different, already owned, or not globally
  unique. One residual capture bug is worth a look on its own:
  `held_session_id` counts four components from the first `sessions`
  in the path, so a store root that itself contains that component
  names the wrong directory.
- **Timing is real, and already owned elsewhere.** The default bound
  is 30 s, while #2760 agentctl-restore-muse-startup-timeouts
  measured Muse revives at 45–75 s under load; an unknown startup
  dialog, a new placeholder hint, or a resumed turn that is already
  working spends that same bound and reads as a missing composer.
  The bound spans finding the process and the composer, not the
  presentation, slot entry, launch environment, or identity commit
  around it, and Rust's stable process observation can overshoot it
  on a single look. #1893 agentctl-launch-failed-but-live remains the
  hooks-dialog case, answered per policy since #1932.
- **Model and profile names mostly cannot do this.** A bad profile
  name or a malformed model refuses before any record exists, and
  the footer reader checks structure instead of names, so an unknown
  model, effort, and mode in three or more fields reads idle; a
  probe of both readers' shared rule confirmed it. The exception is
  unproven: a squeezed two-field footer must end its model in `…`,
  on the claim that the cut always shows (#1995
  agentctl-muse-working-delivery). A model short enough to fit the
  surviving budget without a cut would refuse in both editions, but
  no captured frame shows Muse drawing that, and it may instead
  keep another field. Loosening a delivery proof needs the capture.
- **What else stamps the word.** Presentation, slot entry, launch
  environment, an unsafe or non-ELF executable, a missing boxed
  runtime, a workspace trust prompt, a pane or workspace mismatch, a
  claim by another record, and a slotted pin the kernel proves dead
  after the launch. Brief delivery does not: the record is already
  running by then. The root relay retries its first process look but
  not its readiness looks, and tmux still propagates a failed pane
  state or screen read, so both keep a smaller form of the defect.
  Python interactive tmux and the headless workers are separate
  mechanisms, as the matrix says.

# Design

Landed slice, both editions:

- The custom-pane launch takes identity and screen looks until its
  bound. A look that did not settle is remembered and retried; a
  pinned process the kernel proves dead fails at once, a workspace
  trust prompt still refuses, and a bound that expires on an
  unsettled look reports that look instead of a missing composer.
  Answering the exact hooks dialog is safe to take again, because it
  re-reads the strict dialog before every key.
- An environment-bearing interactive record keeps one fixed reason
  label from a shared table — readiness timeout, process identity,
  native session identity, and the like — on start and on revive.
  No part of the raw message reaches the record.

Remainder, in the order I would take it:

1. **The identity commit after the composer.** `_launch_interactive`
   and the Rust `launch` still take single looks: the checked pane,
   the session capture and its owner and uniqueness census over
   every pane, the anchor, and a final checked pane after the record
   already says running. A transient there is still `launch_failed`,
   and a session that appears between the two checked looks reads as
   "changed during identity commit" rather than as discovery. That
   second case is latent while Muse reports no session, and
   accepting a late session means running the owner and uniqueness
   proofs for it, never just widening the comparison. Retry only the
   unavailable looks, inside a stated bound, and keep every definite
   mismatch a refusal.
2. **Relay and tmux looks** get the same unsettled-look treatment,
   with the relay's missing-pane case staying immediate.
3. **Capture the narrow footer** for a short model at the widths
   lanes use, then pin whichever shape Muse really draws. Until
   then the truncation mark stays required.
4. **Event-based readiness, if the polling cost ever matters.** The
   terminal host has output subscriptions, and a pidfd on the pinned
   process says death without a look. That replaces the 50 ms poll;
   it doesn't change any proof, and the screen still needs one
   verified read between identity looks, so it's an optimisation
   rather than a correctness fix.

# Acceptance Criteria

- [x] A failed process look, a disagreeing foreground group, and a
  failed screen read inside the bound still launch, in both
  editions, and identity that never settles fails naming itself.
- [x] An environment-bearing failed record names a fixed reason and
  holds no environment value, in both editions.
- [ ] A transient look in the identity commit doesn't fail a launch
  whose composer was already verified, and a definite mismatch
  still does.
- [ ] The relay and tmux readiness loops ride out the same unsettled
  looks, with their immediate cases unchanged.
- [ ] A captured short-model narrow frame pins the squeezed footer,
  whichever shape it turns out to have.

# Notes

[spacecraft-preview] The startup bound itself stays with #2760
agentctl-restore-muse-startup-timeouts, which owns the per-harness
default and the self-completing revive. Nothing here changes a
delivery proof: status and sends still verify the pinned generation
around every read, exactly as before.
