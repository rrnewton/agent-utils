---
title: 'agentctl-hold-ends-reminder-flake: a_hold_ends_once_the_coordinator_is_seen_working_or_its_delay_has_passed asserts on the time left in a real 100 ms hold'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T13:49:00-05:00
updated_at: 2026-12-13T12:38:17.000000000+00:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `chat_service::reply_reminders::tests::a_hold_ends_once_the_coordinator_is_seen_working_or_its_delay_has_passed` failed in 2 of 13 full parallel library runs on fc5e3f13b on 2026-11-30 (the `#2604` baseline: default 316 threads, no CPU quota, load1 172 to 312). Both times it panicked at `chat_service/reply_reminders.rs:1704`, the last assert:

    assert!(reminders.hold.as_ref().is_some_and(|hold| hold.until.saturating_duration_since(Instant::now()) > Duration::from_millis(60)));

It did not fail in 24 runs on the `#2575` change, or in any retained gate log (the gate runs agentctl at 4 test threads).

What bounds the hold (the short look coordb asked for):
- `ReplyReminders::hold_off` sets `Hold { until: Instant::now() + delay }`, where `delay = retry_delay(first, withdrawals, max)` doubles with each withdrawal in a row.
- `held()` compares `Instant::now()` with `until`. The hold runs on the system monotonic clock; nothing in it can be driven by a test.
- The test's last leg uses `with_retry(50 ms, 1 s)`:
  - a first hold of 50 ms;
  - `std::thread::sleep(60 ms)`;
  - an assert that the hold has ended;
  - a second `hold_off`, now 100 ms;
  - then the assert that more than 60 ms of it is left.

Cause: if the thread is descheduled for more than 40 ms between the second `hold_off` and that assert, it fails. Under parallel load that happens. The earlier `assert!(reminders.held(&turn))` right after the first 50 ms `hold_off` has the same exposure, but has not been seen failing.

# Design

- Give `ReplyReminders` an injectable clock (as `agent::drain_with_runtime` takes an `AgentRuntime`), so the hold's `until` and `held()` read the test's time. The test then advances the clock past the first hold and checks the second hold's length exactly, with no sleep.
- Smaller alternative: keep the delay on the `Hold`, and assert that the second hold's delay is twice the first rather than how much of it is left. The first leg's real 50 ms hold would still race, so the clock is the better fix.
- If not fixed promptly, disable only this test with `#[ignore]`, naming this issue.

# Acceptance Criteria

- No assertion in the test reads `Instant::now()` or sleeps: the hold's length and its end are driven by a test clock.
- The test passes 25x in full parallel library runs at the default thread count, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- It still shows: the hold ends when the coordinator is seen working (by status or by a running turn on screen), and otherwise when its delay passes, after which the next hold in a row is longer.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the robust-tests triage (item 9); the number is from coordb. Runs: `base-4` and `base-11` of the `#2604` baseline. Related: `#2604`, owner rule 346.

## Code change, repeat proof pending

[spacecraft-preview] 2026-12-13: the two private hold methods take the time
instead of reading it, so no clock field or trait object was needed.
`hold_off` and `held` each take a monotonic `now: Instant`, and their one
production caller each passes `Instant::now()`, so the log line, delay ladder
and state changes are unchanged. `record`'s wall-time milliseconds were not
reused, because the hold is monotonic.

The named test captures one origin before its assertions and uses fixed
offsets from it, so no assertion reads real time and nothing sleeps. The
status and screen legs still show work ending the hold at once and resetting
the count and idle period. The delay leg pins more than the old test: held at
49 ms, ended at exactly 50 ms with the idle period kept, a second hold whose
`until` is exactly 150 ms from the origin, held at 149 ms and ended at
150 ms.

This issue stays open, because its repeat proof was not done: no 25 full
parallel library runs and no hot-host run at load1 at or above 237. Focused
evidence only: the named test and the retry-delay ladder test passed in
release, and rustfmt, client-names and issue-parse were clean; a validation gate then
started, so clippy did not run here and no broad gate did either. One nearby race stays outside
this item: the owner-loop test
`a_reminder_taken_back_is_tried_again_after_its_retry_delay_though_the_agent_never_works`
in `chat_service.rs` uses a one second retry and samples the held state after
600 ms, so a slow loop could cross the full second first.
