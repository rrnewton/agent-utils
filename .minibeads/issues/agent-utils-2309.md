---
title: 'wrkslots-remove-refuses-undeclared-self-contained-nested-repo: remove and retire-pending delete undeclared nested linked worktrees'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-28T22:17:18-05:00
updated_at: 2026-11-29T17:45:10-05:00
closed_at: 2026-11-29T17:45:10-05:00
---

# Description

remove and retire-pending should refuse a slot holding ANY undeclared nested linked worktree until it is declared with adopt-checkout or moved out. Today two guards leave a gap, proven dynamically at de25c8a5 in a scratch project (worktree representation, no root):

- Case A (undeclared linked worktree of the slot's declared repository, nested two levels inside the declared checkout): both commands REFUSE, from _assert_no_cross_repository_target_registrations in py/wrkslots/cli.py ("source repository ... registers unexpected path ... inside target slot ...", with the adopt-checkout remedy).
- Case B (undeclared linked worktree of a SEPARATE repository outside the slot, nested two levels inside the declared checkout): both commands DELETE the slot, linked worktree included; the outside repository is left holding a stale registration for the deleted path.
- Case C (a repository created inside the slot plus its own linked worktree, both deep inside the slot): the first remove/retire attempt retains the slot with "changed after salvage", and a rerun then deletes the fully self-contained pair. "Provably disposable" by gitdir location does not prove there is no unique (unpushed) work.
- Case D (undeclared linked worktree of an outside repository at the declared checkout's top level): both commands DELETE the slot, as in case B.

# Design

Close the gap in the guards so any undeclared nested linked worktree inside a slot refuses, wherever its repository lives:

- _assert_no_cross_repository_target_registrations (py/wrkslots/cli.py) enumerates only the declared repositories of active records and lists their registered worktrees; a linked worktree whose repository is no slot's declared repository is never enumerated, so its presence inside a declared checkout is invisible to it.
- _judge_nested_git_repository (py/wrkslots/cli.py) judges nested repositories discovered during the deletion walk and treats a '.git is a file' as disposable when its gitdir resolves inside the deleted roots; an outside-registered linked worktree inside a declared checkout is removed as ordinary content without ever being classified, and a self-contained pair satisfies the gitdir test while possibly holding unpushed work.

The refusal must name the undeclared worktree and the adopt-checkout remedy, matching case A's existing message. Declared nested worktrees (adopt-checkout) keep working exactly as today.

# Acceptance Criteria

- remove and retire-pending refuse slots shaped like cases B, C and D, naming the undeclared nested linked worktree and the adopt-checkout remedy; nothing inside or outside the slot changes.
- Case A still refuses as today; a declared nested worktree still removes cleanly.
- Deterministic regression tests for all four shapes on both commands (fakes or the lifecycle harness; no root, no wall clock).

# Notes

Probe evidence (scratch projects at de25c8a5, since deleted): A refused by both commands with the cross-registration message; B and D were removed by both commands (return code 0, slot and linked worktree gone, outside repository left with a stale worktree registration); C was retained on the first attempt with "changed after salvage" and deletes on rerun. This widens the originally reported self-contained case (C) to outside-repository worktrees (B and D), which are deleted on the first attempt.

## Resolution

Landed as f2e428ec on 2026-11-29 (gate 1795984701869352670-246e845a on ee68002b1 plus its exclusive rerun 1795988189882021614-91c968b0; the gate's only reds were untouched known-red/load steps, rerun green). Re-proved on current main before fixing: B and D deleted on both commands; C looped on "changed after salvage" without ever naming the worktree. The fix scans the target slot for linked worktrees (a .git file whose gitdir lives under a worktrees directory), exempting declared checkouts, tolerated paths, submodule-owned gitdirs under modules, and anything inside a configured cache directory, and refuses the first undeclared one by name with case A's adopt-checkout remedy (StateError, refusal class operator). The Rust edition refuses the same shapes explicitly. Deterministic tests cover A-D on remove and retire-pending, a declared nested worktree, and B/C/D in the remove differential. No persisted fields were added.
