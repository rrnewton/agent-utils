---
title: 'tick-hub-plan-due: list due reminder headers without running gates or writing state'
status: closed
priority: 2
issue_type: task
created_at: 2026-12-08T19:18:19+00:00
updated_at: 2026-12-08T19:18:19+00:00
---

# Description

A dry-run tick still evaluates the whole tick: due shell gates run, health
checks probe the filesystem, and the report mixes headers with verdicts. There
is no way to ask only which reminders are due and runnable at a clock, even
though the engine already computes exactly that while planning a tick.

Add that plan to the Rust edition. The library function lists the headers of
every reminder due and runnable at a given clock, reusing the tick engine's
own due computation so cadence, phased offsets and windows, the master
switch, and required flags cannot drift between plan and tick. It runs no
gates and writes no fired state. The CLI form prints those headers and
nothing else.

The config alone cannot answer dueness: it holds no last-fired epochs, master
switch, or flags. The signature therefore carries the ops-state and the fired
map beside the config, as a tick does. An empty fired map means no reminder
has ever fired, so every cadence is due, subject to the master switch and
required flags.

# Acceptance Criteria

- The library plan lists due, never-fired, and every-tick reminder headers in
  config order, and excludes reminders that are not due.
- A disabled ops-state yields no headers. A due reminder whose required flags
  are missing or untruthy is excluded as not runnable, with no suppressed
  record.
- Plan takes no gate runner or file-age probe and does not advance fired
  state. Deadline and ordering-edge skips are execution decisions and are not
  applied to the plan.
- `tick-hub plan` accepts `--config`, `--state`, `--fired-state`, and
  `--now`, loads them read only, and prints headers only, one per line. A
  missing fired-state stays missing, an existing one keeps its exact bytes,
  and a gate command that would create a marker does not create it.
- `--flush` is refused for plan, as are the other tick-only options.
- The embedded guide and quickstart describe the command.

Verified on main: code landed in d999ac1b5; Rust tick-hub 109 tests, Python engine 53 and probes 10 pass.
