---
title: 'vibe-talk-shots-server-port-claim-race: the screenshot run''s throwaway server binds a claimed port late, so another process can take it first'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-05T04:33:00-05:00
closed_at: 2026-12-03T17:22:00-05:00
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

The fix took the Design's second way, the bounded retry, not port 0. Port 0 would change the documented 18091 default that `test-run-sh.sh` checks, and the server's config needs the mock's ports, so the mock must start before the server. A run whose port the caller chose (`--port` or `VIBE_TALK_SHOTS_PORT`) is never moved and fails as before. The retry's claims stay safe. Since #1863 the mock and the stub bind port 0, so the other three ports of a 4-port claim are claimed only because a claim covers four consecutive ports, and nothing of ours listens there. The old claim is not given up early either: the mock and the stub were started after the claim and inherited its descriptors, and a flock stays held while any process holds that open file, so the old ports stay claimed until they exit. `shots_release` closes only `run.sh`'s own copies, which lets `run.sh` claim the fresh run on the same descriptors.

Focused proof on f84c968e9, 2026-12-03, one screenshot state with a watcher that squats the claimed port after the claim and before the server binds. Main's `run.sh` failed in the gate's form (`Address already in use (os error 98)`, then "the throwaway server never answered"). The fix passed 3 of 3 with a bind-only squatter and 1 of 1 with a squatter that listens and never answers; each run said the port was taken, started the server again on a fresh port (try 2 of 3) and finished its state. The listening squatter showed the second bug: the `/healthz` probe had no time limit, so a port that accepts and never answers held it forever. Each probe now has `--max-time 10` and is retried; the loop's existing bound (60 tries of 0.5 s, ending early if the server exits) is unchanged, so this is a hang guard, not a verdict. load1 190-193.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as b1dac0eb4 (the retry) and 1f29433ba (the probe's hang guard). They replay the gated tree of f84c968e9, and the change's file, `vibe-talk/scripts/run.sh`, is identical to it. That tree passed its gate: 254 steps, none failed, incomplete or known-red. Both Acceptance Criteria hold: with a squatter on the claimed port the run starts its server and completes, and no wall-clock verdict was added.

2026-12-05 (cl-flaketriage, from the frequent-reds triage): one more sighting from before the fix. Head befa481a2, gate run 1796133891075410483-6e302d6d (2026-12-01), step `vibe-talk.shots.screenshots-desks`, exited 1 after 2 s: "Error: binding 127.0.0.1:43575 ... Address already in use (os error 98)", then "the throwaway server never answered". It is this issue's race, a port claimed and then bound late. The head predates b1dac0eb4 (2026-12-03), which starts the server again on a fresh port.
