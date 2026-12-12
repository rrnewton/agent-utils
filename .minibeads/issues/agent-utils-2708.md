---
title: 'agent-teams-model-harness-wallclock-poll: the auto-drain test gives its helper 5 s of wall clock and reads its record before it is written'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agent-teams
- tests
- flake-triage
created_at: 2026-12-01T22:34:00-05:00
updated_at: 2026-12-03T20:18:00-05:00
---

# Description

Owner rule 346: no wall-clock budget decides a gating verdict. `rs/agent-teams/tests/model_harness.rs` `auto_drain_spawns_bounded_helper` (the assert at line 1062) hands an item over with auto-drain on, then polls 50 times, 100 ms apart (5 s of wall clock), for the fake helper's record and asserts it starts with `drain-one` and names the item. On a hot host it panics with an empty record: "helper spawned with drain-one argv: ". Seen on 2 of 149 full gates since 2026-11-26: 2026-11-28 3:22 PM ET on c545284f9, and 2026-12-01 10:20 PM ET on b46ff6d06; neither head touches agent-teams.

Two ways the record reads empty: the helper has not run within the 5 s budget; or it has started and the read lands between the shell creating the file and writing to it (the fake helper is `echo "$@" >> record`, so the file exists empty for a moment, and the loop stops at the first successful read).

# Design

- Wait on the condition itself: poll until the record holds a complete line (ends with a newline) that starts with `drain-one`, under a generous hang backstop (the suite's usual one), not a 5 s budget; the failure keeps naming what was read.
- The same for the drain record the helper's own run writes later in the test, if it polls the same way.
- Test-first: show the current test red under CPU pressure (a CPU-quota scope), and green with the change under the same pressure.

# Acceptance Criteria

- No fixed wall-clock budget is left in the test's waits; each waits on its condition under the hang backstop, and an empty or partial record is never taken as the answer.
- The test passes repeatedly under the CPU pressure that made it red before (runs and load in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Related: owner rule 346.

[spacecraft-preview] Closed: the test waits for a complete helper line
under a 600 s hang backstop, and the disabled case checks the synchronous
spawn log instead of sleeping. The drain record is written by a synchronous
call, so it needs no wait. Evidence: normal focused pass; three passes in a
CPUQuota=0.1% scope (14.00, 14.00, 14.98 s) at load about 48. The old
binary also passed that quota (13.00 s), because the quota throttles its
poll sleeps too; its red evidence remains the two full gates above, where
an empty record was taken as the answer.
