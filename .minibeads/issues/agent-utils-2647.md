---
title: 'vibe-talk-cache-race-test-sleep-ordering: the two-file-erases race test orders its second erase after the first with a 50 ms sleep'
status: open
priority: 3
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T23:40:00-05:00
updated_at: 2026-11-30T23:40:00-05:00
---

# Description

Owner rule 346: no gating check may depend on wall-clock timing. `cache::race_tests::two_file_erases_at_once_run_one_after_the_other` (vibe-talk/src/cache/race_tests.rs, about line 471) starts a purge (`erase_file(true)`) while a read holds the file, then starts a second erase (`erase_file(false)`, "off") on another thread and sleeps 50 ms (about line 505) before it lets the read go. The test then asserts that the purge reopened the file and that "off" ran last and left nothing open. The 50 ms is what orders "off" behind the purge: on a crowded host, the "off" thread may not yet be waiting when the read is released, so the order the assertions check is decided by the scheduler, not by the code.

Found while moving the cache tests' waits onto a hang backstop for #2637; that change leaves this sleep alone because it orders work rather than waiting for the writer.

# Design

- Replace the sleep with an explicit sync: wait until the second erase is known to be queued behind the first (a cfg(test) signal from `erase_file`, or a cache stat or state that shows a waiting erase), with only a hang backstop, then let the read go.
- Keep the behaviours asserted: the purge reopens, "off" runs last, nothing is left open, the file is gone.

# Acceptance Criteria

- The test's order no longer depends on a sleep; any bound left is a hang backstop.
- The test passes repeatedly under a CPU quota (as #2637's evidence did) and alone; record runs and load1 in Notes.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Fix after #2636 lands. Related: #2637, owner rule 346.
