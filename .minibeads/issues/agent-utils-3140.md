---
title: 'validate-tests-checkout-shape: validate tests judge validation, and the version checker reads trees in one batch'
status: closed
priority: 2
issue_type: bug
labels:
- gate
created_at: 2026-12-16T23:58:02+00:00
updated_at: 2026-12-16T23:58:02+00:00
---

# Description

A full gate allowed into a slot root that hosts a nested worktree produced
four red infrastructure steps, and three of them weren't code failures at
all. Validate pops the gate's slot-root allowance before the steps run, so
steps don't inherit it, but fourteen tests that drive `validate.main()`
with a fake graph then met the #2044 gate-refuses-slot-root-cwd refusal
themselves and failed on rc 2. The tests were judging where the gate
happened to run, not validation.

The fourth step, tool-versions, really did run out of CPU. Its journal
records `CPU-TIMEOUT >60s cpu` at 60.569 measured CPU seconds and
61.866s wall, with the 480s wall limit untouched and the host lightly
loaded, and two earlier gates that day ended the same way. The 40-byte log
proved nothing by itself, because a passing second invocation prints
nothing and the self-test line is exactly 40 bytes. The checker forked one
`git show` per path per tree, which is about 5,700 git processes over a
47-commit range, so process startup alone spent the step's 60 CPU seconds
before the check could answer.

# Design

Tests that drive `validate.main()` past the slot check monkeypatch
`validate.slot_root.slot_root_problem` to return no problem. Production
code doesn't change: `--list` already bypasses the check, and the
gate-admission test still pins the real refusal against a temporary
repository hosting a nested worktree. An autouse fixture wasn't an option,
since it would have covered that refusal test too.

`scripts/check_tool_versions.py` reads every tree in the range through one
`git cat-file --batch` process, deduplicated by revision and path, with
`rev-list --parents` naming first parents in the same call that lists the
range. A path a revision doesn't have stays an empty string, while any
other unclean batch answer fails the check instead of judging tools
against trees nobody read. The step's 60s CPU budget stays where it was.

# Acceptance Criteria

- [x] The fourteen tests pass from a checkout that actually hosts a nested
  worktree, after failing there with the refusal before the fix.
- [x] The production refusal test still passes, and no production refusal
  code changes.
- [x] The old and new version checkers print identical exemptions and
  failures over a 56-commit range plus the worktree.
- [x] The checker still refuses an unbumped tool-code change in the
  worktree, and its self-test covers a real blob, a missing path, and
  continuing the batch after that missing path.

# Notes

[galaxy-preview mu-f81infra] Measured on the 56-commit range plus a dirty
worktree, the old checker took 126.41s wall and 117.24 CPU seconds, while
the batch checker took 3.15s wall and 2.84 CPU seconds for identical
output. Focused tests only, with the nested probe worktree still present:
195 passed and 2 skipped across the cross-skip, validation-graph and
private-tmp files, the fourteen named tests passed on their own, and the
refusal test passed. I didn't run a broad gate.

The number didn't come from `mb create`, since teams hold ranges. I
scanned every ref in the primary repository, including issue trees and ref
names, and every registered worktree on disk; 3140 appeared nowhere.
