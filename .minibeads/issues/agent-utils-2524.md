---
title: 'merge-queue-adaptive-window-overlap-assertion: a merge-queue test requires two fake validations to have overlapped in time'
status: closed
priority: 3
issue_type: bug
labels:
- merge-queue
- tests
- flake-triage
created_at: 2026-11-28T18:56:00-05:00
updated_at: 2026-11-29T18:02:38-05:00
closed_at: 2026-11-29T18:02:38-05:00
---

# Description

`rs/merge-queue/tests/cli_run.rs::adaptive_window_grows_on_landings_and_halves_on_a_red_that_timed_out` ends with `assert!(r["max_concurrent"].as_u64().unwrap() >= 2)`. That asserts at least two of its fake validations actually ran at the same time.

Whether they overlap depends on scheduling. On a busy host the second can start only after the first has finished. On 2026-11-28 a full gate failed on exactly this assertion (host load about 266); the same tree passed on its solo rerun.

The window behaviour the test is named for (it grows on landings and halves after a red that timed out) is already asserted on the recorded `windows`. Requiring real overlap is a scheduling-sensitive assertion, which owner rule 346 keeps out of gating checks.

# Design

- Assert what the run decided, not what the host happened to schedule: for example, that the window allowed two or more validations at once (from `windows`, or from the number of validations started while another was open, if the report records it).
- Drop the observed `max_concurrent >= 2`, or make it deterministic: hold the first fake validation until the second has started.

# Acceptance Criteria

- The test passes on a host above 75% CPU without depending on two processes overlapping by chance.
- The window growth and halving it is named for stay asserted.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned). Seen in the #2514 gate (row 1795903679487515391-8eb5b34d).

Updated 2026-11-29 by mu-rustflakes: taken with the Design's deterministic option. The `aimd_run` fake validator now begins with a rendezvous: the first two validations to start wait for each other (arrival files under the fixture root, counted by shell glob so a waiter forks nothing but its sleep), so one pair provably overlaps however the host schedules them; once a pair has met, later validations pass straight through. A validation that never meets a peer proceeds after a generous backstop (480 tries, at least 120 s) and the existing `max_concurrent >= 2` assertion remains the verdict, failing only when the run really did serialise everything. The window growth and halving assertions are unchanged. Reproduced before the fix at CPUQuota 25% (host load1 about 134): `assertion failed: r["max_concurrent"] >= 2` at cli_run.rs:906. The companion donor-test timeout seen on the same heads (`a_mid_run_root_donor_job_records_the_base_it_was_planned_on`, a 60 s condition wait at cli_donor.rs) was reproduced the same way and its three condition waits in that test now carry a 600 s hang backstop. Close this issue when the coordinator accepts the change and the gate evidence shows the test green on a hot head.

## Landed fix, open for wall cost

Landed on main as ec36c9875 (gated as 0e95c7288; gate verdict pass 2026-11-29 1:43 PM ET, no failed or incomplete steps). Verification before the gate: the test passed 5x unloaded and 5x at CPUQuota 25% with load1 recorded per run (host load1 120-268 across runs); the sibling aimd test passed 5x unloaded; `cargo fmt --check` and `cargo clippy --all-targets -D warnings` clean. The companion donor test (`a_mid_run_root_donor_job_records_the_base_it_was_planned_on`) landed in the same commit: its rebuild wait now names the marker line with base and parent both equal to the new base (a line count raced whether the stale validation was cancelled before writing), its condition waits carry a 600 s hang backstop, and it passed 5x unloaded and 5x at CPUQuota 25% in 57-75 s per quota run.

This issue stays open for the wall cost: the `rust.merge-queue.test` gate step took 1220 s wall on the gated head against 814 s on a recent main row (a growth of about 407 s), because the rendezvous holds the first validation until its pair starts while candidate preparation is slow under load (CPU time stays low while waiting). Bring the step back to within about +2 min of 814 s without reintroducing a wall-clock budget: either keep the rendezvous and make the two aimd tests cheap (a smaller candidate/preparation fixture, or one shared prepared repo), or take the Design's other option (drop the observed `max_concurrent >= 2`) and record what concurrency coverage that loses and where else it is covered. Measure both routes (unloaded and CPUQuota 25%) before choosing.

## Resolution

The wall cost was a bug in the rendezvous itself, landed fixed on main as 012cd5f4e (gated as e735a57f0; gate verdict pass 2026-11-29 5:42 PM ET). The arrival file was touched with the pid inside single quotes, so every validation wrote the same literal `arrived-$$` file, the pair never met, and the first validation of each aimd test burned the whole 480-try backstop (about 450 s; barrier snapshots during a solo run show the single literal file standing for 450+ s). With only the directory quoted, the pid expands per validation and the pair meets at once: the adaptive test went from 495 s to 10.4 s unloaded, the cli_run binary (32 tests) from 493 s to 41.4 s unloaded and 749 s at CPUQuota 25%, and the `rust.merge-queue.test` gate step on the fixing head took 707 s wall, under the 814 s main baseline and the +2 min line (about 934 s). Route (b) was measured for comparison (binary 23.9 s unloaded, 645 s at CPUQuota 25%) and not taken: `max_concurrent >= 2` is the only assertion that validations actually overlapped in execution, and the rendezvous now proves it cheaply. No wall-clock budget was introduced; the assertion and hang backstop are unchanged.
