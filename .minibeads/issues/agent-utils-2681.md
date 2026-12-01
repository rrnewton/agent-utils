---
title: 'vibe-talk-shots-server-port-claim-race: the screenshot run''s throwaway server binds a claimed port late, so another process can take it first'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-01T09:57:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.shots.screenshots-desks` failed after 2 s on a gate of an unrelated head (2026-12-01, the #2536 pair befa481a2): the throwaway server exited with `Error: binding 127.0.0.1:43575 ... Address already in use (os error 98)`, and `run.sh` reported that it never answered.

Cause: `vibe-talk/scripts/run.sh` chooses the screenshot server's port by a claim (#887, #1037) and the server binds it later. The claims only exclude other claiming runs, so any process that binds an ephemeral loopback port without a claim can take the port in between. #1863 moved every mock to port 0 with a port handshake, but deliberately kept the server's own port on the claim mechanism, and its notes name this race. Our own concurrency is not enough to cause it: none of 120 focused walk runs for #2655 (up to three `run.sh` screenshot runs at once) hit it.

# Design

The fix is in the harness, not the page or the server's product behaviour:
- the throwaway server binds port 0 and `run.sh` reads the bound port back (a port file in the run's throwaway directory, as the mocks do since #1863) before the walk starts; or
- `run.sh` retries the server start on a fresh claimed port when the bind fails with `EADDRINUSE`, a bounded number of times, and says so in its output.
The first removes the race; the second only narrows it, so prefer the first if the walk can take the port after the server starts.

# Acceptance Criteria

- With a squatter holding the claimed candidate port, a screenshot run still starts its server and completes.
- No wall-clock verdict is added; any wait is on the port handshake under the existing hang backstop.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Related: #887, #1037, #1855, #1863, #2655, owner rule 346.
