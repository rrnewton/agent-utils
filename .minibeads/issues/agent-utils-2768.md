---
title: 'agentctl-chat-owner-loop-headless-test-load-sensitive: the chat owner-loop headless test fails under full parallel load'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- chat
- tests
- flake-triage
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T00:14:00-05:00
---

# Description

`chat_service::tests::the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` in `rs/agentctl` fails under full parallel load with `chat delivery was cancelled before queue drain`, and passes alone, 3 of 3 and more. Seen on 2026-12-03 in two lanes' full runs.

# Design

- First a pre-fix check: does the red come from those lanes' own changes, or from main?
- Reproduce under a CPU quota in a scratch scope.
- Replace any wall-clock wait in the test with a condition wait under the hang backstop (owner rule 346), with the assertion unchanged.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage, after #2655. Related: owner rule 346.
