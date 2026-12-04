---
title: 'agentctl-headless-control-socket-wall-clock: starting a headless agent fails when its wrapper is slow to open its control socket'
status: open
priority: 2
issue_type: bug
assignee: mu-ctlsocket
labels:
- agentctl
- headless
created_at: 2026-12-03T07:31:00-05:00
updated_at: 2026-12-03T07:31:00-05:00
---

# Description

Starting (or restarting, reviving or handing back) a headless agent waits a fixed span of wall clock for the wrapper to open its control socket, then gives up: the detached launch waits 10 s and the systemd-unit launch waits 15 s. On a loaded host the wrapper can need longer than that through no fault of its own, so a start that would have succeeded fails with "did not open its control socket within 10 s" (or 15 s). A coordinator that itself runs headless can therefore fail to restart on a busy host. Nothing about this wait is inherently real-time: the socket either becomes connectable, or the wrapper process is gone, and both are observable events.

# Design

- Wait on the events themselves: return as soon as the control socket answers a status request; fail at once, naming the wrapper, when the wrapper process (or its systemd unit) has exited first, reporting its exit status and the tail of its log.
- Keep only a generous hang backstop, measured in minutes and named as one constant, so a wrapper that neither opens its socket nor exits is still reported instead of waited on forever. No short wall-clock deadline remains on any headless launch path, and every launch path (start, relaunch for turnover and takeover, the detached and the systemd forms) behaves the same way.
- The wait must not spin the CPU while it waits: probes back off between attempts.

# Acceptance Criteria

- No fixed 10 s or 15 s wall-clock deadline gates a headless wrapper launch; the only remaining time bound is the named hang backstop in minutes.
- A wrapper that opens its socket late (past the old deadlines) starts successfully; a wrapper that exits first is refused at once by name with its exit status and log tail.
- The existing console test that starts a headless agent passes repeatedly under a CPU quota on a loaded host, with the host load recorded per run.
- Focused tests cover the late-socket and the exited-first cases without sleeping the test suite for the backstop's length.

# Notes

Sighting: a console test on a loaded gate host failed at start with "the headless wrapper (pid N) did not open its control socket within 10 s" (2026-12-01). Owner rule: nothing real-time-sensitive; wait on events or conditions with generous backstops, and every check passes with the host above 75% CPU. Related: #565 headless-coordinator, #671 headless-approval-surface, #1879, #2695.

Test-environment note (2026-12-03): under a long lane TMPDIR the existing wrapper tests `queued_items_at_an_idle_boundary_arrive_as_one_prompt_owner_first`, `console_input_from_inside_the_harness_is_refused_and_logged` and `a_bare_interrupt_holds_the_queue_until_a_console_line` fail at fixture setup because their control-socket path exceeds the 108-byte Unix socket limit; the same three pass with the default temp dir. Both runs are recorded in the lane evidence; the latent path-length gap is #2755, not this issue.
