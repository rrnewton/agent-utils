---
title: 'agentctl-watch-lifecycle-lock-starves-urgent: the watcher holds an agent lifecycle lock across long delivery attempts, urgent sends starve, and busy Muse panes are never steered'
status: open
priority: 1
issue_type: bug
assignee: mu-watchlock
created_at: 2026-12-01T10:40:00-05:00
updated_at: 2026-12-01T10:40:00-05:00
---

# Description

A Muse lane whose turn ran one foreground shell command for over an hour
accumulated ten queued prompts. The watcher reported typing none of them, its
queue past the stale threshold, and the pane editor held one earlier prompt's
text unsubmitted. An urgent send to that agent never obtained its lifecycle
lock: it stayed locked by another operation (the watcher's own agentctl) until
the send deadline, several hundred seconds later. A second urgent attempt did
obtain the lock but waited out its whole deadline for the pane to become
ready, because a pane running a foreground shell command never reads as
ready, and ended having typed nothing, with no urgent outcome recorded.

Three defects combine here. The watcher's delivery pass holds an agent's
lifecycle lock across a long delivery attempt into a pane that will not take
input, and re-takes it between tries without regard to who is waiting. An
urgent send waits for that lock as an ordinary waiter, so it cannot pre-empt
the watcher that starves it. And an urgent send only interrupts a running
turn after a first delivery has already been typed, so a busy pane that
never accepts the type never reaches the documented interrupt-and-submit
path. Text agentctl pasted into a Muse editor and never submitted is
likewise left sitting there, so the next delivery does not find an empty
editor.

# Design

Watcher holds of an agent's lifecycle lock are bounded: the lock is released
between delivery tries into a pane that will not take input, and before
re-taking it the watcher checks the lock's waiter records for a priority or
urgent waiter and yields to it. An urgent send waits for the lock as a
priority waiter, so the watcher's next release hands it over. No two holders
ever type into one pane concurrently; the existing per-pane and per-queue
guards keep that proof.

An urgent send into a busy Muse pane follows the documented path without
waiting for readiness: type as a follow-up the harness can steer, wait the
bounded boundary wait, and if the prompt is still queued, interrupt the turn
and submit. When the pane never accepts the initial type, the interrupt is
attempted anyway rather than waiting out the deadline. The outcome always
carries an urgent object saying whether a turn was interrupted. If neither
steering nor interrupting works, the prompt stays pending, never dropped,
and the outcome says why.

Text left in a Muse editor is taken back out only when the queue's
typed-prompt records prove agentctl typed it: the editor is cleared and the
prompt stays pending, so the next delivery finds an empty editor. Text that
cannot be proved to be agentctl's is left untouched and reported; it is
never submitted on anyone's behalf. A take-back that cannot prove the
editor empty leaves the text in place and reports that, rather than
claiming the prompt was never typed.

# Acceptance Criteria

- A watcher delivery pass into a pane that never takes input holds the
  agent's lifecycle lock only in bounded stretches and releases it between
  tries; a test with a fake pane and two contenders proves no two holders
  ever type into one pane concurrently while the watcher re-takes the lock.
- An urgent send waiting behind a watcher-held lock obtains it at the
  watcher's next release (priority wait, or an explicit handover), instead
  of waiting out its send deadline.
- An urgent send into a busy Muse pane (a turn running a foreground shell
  command, in a fake pane that stays busy) delivers promptly by the steer
  path or by interrupting and submitting, without waiting for the pane to
  read as ready; the outcome always carries an urgent object, and when
  neither path works the prompt stays pending with the reason named.
- Text agentctl typed into a Muse editor and never submitted is cleared
  out once its submission deadline passes, with the prompt left pending;
  text not proved to be agentctl's is left in place and reported, never
  submitted and never cleared.
- No prompt is ever dropped by any of these paths: every failure leaves it
  pending with a reason, or quarantined under the existing rules, never
  silently discarded.

# Notes

Related but distinct: #750 and #2590 cover neighbouring delivery behaviour;
this issue is specifically the watcher-held lifecycle lock, the urgent
wait behind it, the busy-pane readiness wait, and the unsubmitted editor
text. Lock changes are a safety component and get a cold review beside the
gate.
