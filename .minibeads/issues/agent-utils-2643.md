---
title: 'wrkslots-test-b6-unkillable-child-identity-timing: test_b6_an_unkillable_child does not assume the child reports its identity within its 0.3 s timeout'
status: closed
priority: 3
issue_type: task
assignee: unassigned
labels:
- wrkslots
created_at: 2026-11-30T22:38:00-05:00
updated_at: 2026-11-30T22:38:00-05:00
---

# Description

`test_b6_an_unkillable_child_is_abandoned_by_pid_and_start_and_taints_the_scope` calls `supervise.call("sleep", ..., timeout=0.3)` and then asserts `helper.start == _start_ticks(helper.pid)`. That assert assumes the child reported its identity (pid, start ticks, boot id) within the 0.3 s timeout.

Starved at 3% and 1% CPU, the child did not report in time. The abandoned record then carried `start=0`, the documented "never reported" value (liveness treats it as alive), and the test failed. The failure is the same before and after #2392's round-3 fixes. This is a timing assumption in the test, not a product defect; it passed in every unstarved run at load 200-290.

# Design

Test-only. Either let the child report its identity before the deadline starts (a child that reports and then blocks unkillably, with the timeout counted from the report), or assert the start ticks only when the child reported them, and otherwise assert `start == 0` with the record still naming the pid.

# Acceptance Criteria

- The test passes when starved with `systemd-run --user --scope -p CPUQuota=1%`.
- It still proves the abandonment by pid, start ticks and boot id when the child reported, and the tainted scope's refusal without a spawn.
- No wall-clock assert (rule 346).

# Notes

[opus 5] Filed 2026-11-30 by cl-census; coordb assigned the number. This is one of the two MUST3 starved-run follow-ups named in #2392's Notes. Related: #2392, #2642.

[spacecraft-preview] Closed. The test accepts the documented start 0 when the starved child never reported, and its exact own ticks when it did; pid, boot id, abandonment and tainted refusal stay asserted. Passes unstarved and at CPUQuota=1%.
