---
title: 'wrkslots-test-unmount-fence-scans-real-proc: worktrees-image unmount tests read the host process tree'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-24T03:25:00-05:00
updated_at: 2026-11-24T03:25:00-05:00
---

# Description

`test_validate_mount_fence_refuses_when_the_unmount_fails` fakes `_run` and the mount table, but the busy-unmount retry reaches `scan_mount_holders` with `proc_root` unset, so it reads the real `/proc`: every process's mountinfo (thousands of processes, about a thousand lines each) per retry. On a loaded host the test hit the 600 s per-test timeout in two gates. Two neighbouring tests reach the same scan.

# Design

Test-only: judge holders from a fake process tree (an empty fake `proc_root`, or a stubbed `scan_mount_holders` returning no holders) in every worktrees-image test whose fake unmount can report busy. No production change.

# Acceptance Criteria

- No worktrees-image test reads the host `/proc` for holder evidence; the image tests pass quickly on a loaded host.

# Notes

Found by the coordinator from gate logs; fixed on the #2104 lane as a separate test-only commit.

[spacecraft-preview] Closed after verification. Busy-unmount tests judge
holders from a fake process tree and record every root scanned. Twelve
fence and unmount tests passed in 3.55 seconds under load.
