---
title: 'wrkslots-long-phase-holds-state-lock: validate remove walks a huge (Eden/FUSE) checkout under both mutation locks'
status: open
priority: 1
issue_type: bug
assignee: mu-edenwalk
labels:
- wrkslots
created_at: 2026-12-02T10:43:05-05:00
updated_at: 2026-12-03T19:00:00-05:00
---

# Description

A `wrkslots remove <slot> --validate-complete` on an Eden (FUSE) validate slot ran 489+ CPU-seconds with no output, holding both the configuration lock and the state lock, so heartbeats, creates, other removes and read-only `wrkslots status` all refused behind it. Py-spy showed the #2309 nested-linked-worktree scan (`_undeclared_nested_linked_worktree`, py/wrkslots/cli.py) doing `os.walk` over the whole target slot — on an Eden checkout that walks the entire repository through FUSE and may make Eden fetch tree data — from `_seal_validate_batch_targets`, i.e. inside the mutation locks. The scan's work-budget checkpoint only bounds remove-agent-batch items, not a validate remove, so nothing bounds it and nothing reports progress.

# Design

Verified on github/main e567529c3: the walk (cli.py `os.walk` in `_undeclared_nested_linked_worktree`) is reached under `_mutation_locks` in `_seal_validate_batch_targets` and again per removed item; status snapshots under a shared ACTIVE lock and therefore refuses behind the exclusive hold (30 s default wait). The Rust edition (rs/wrkslotsd/src/remove_write.rs `refuse_undeclared_nested_linked_worktree`) has the same unbounded walk but runs it lock-free and only for agent slots today.

Direction (full option analysis in the lane design note to the coordinator): keep the #2309 guarantee while (1) never descending across a mount boundary in the scan — an Eden/FUSE checkout is judged by the registration loop, and an undeclared mount root inside a slot refuses fail-closed by name; (2) giving the scan an explicit named fail-closed budget on every remove path, never deleting on uncertainty; (3) running the scan lock-free with stderr progress lines and reducing the under-lock section to a constant-time proof recheck in the existing prove-then-recheck style, so read-only status is no longer blocked by a long phase. No new persisted fields: the seal journal, ACTIVE rows and refusal remedy wording stay as the pinned older reader already parses them. An interrupted remove stays recoverable: the seal journal is written (with no targets) before the scan phase, and `wrkslots recover` retires it.

# Acceptance Criteria

- Removing a validate slot whose checkout is an Eden/FUSE mount does not walk the mounted tree (only the mount root's own `.git` file is probed); any other crossed mount refuses fail-closed by name, and a declared Git mount is walked exactly as before, by design, so the same refusal behaviour for an undeclared nested linked worktree (issue #2309 cases A-D) is preserved, with any residual shape named explicitly in the change.
- The scan is bounded by a named fail-closed refusal on validate removes as well as agent-batch removes; on budget refusal nothing is deleted and the refusal names its remedy.
- No long scan phase holds the state lock against read-only `wrkslots status`; long phases print progress lines.
- A test kills a validate remove mid-scan and `wrkslots recover` retires the leftover seal (including the no-targets seal) with the slot intact, after which a fresh remove succeeds.
- The Rust edition applies the same mount-boundary rule where its scan exists; no new persisted fields are introduced.

# Notes

Safety-critical (wrkslots remove/seal): a cold review runs beside the gate. Related: issue #2705 (event-log replay cost), issue #2699 (validate-remove liveness on hot hosts), issue #2709 (create refused under heartbeat churn), issue #2711. The consumer host's slots, units, journals and mounts are read-only for this work; the fix is developed and tested only in scratch projects.

Accepted residual (coordinator ruling, 2026-12-02): a linked worktree of a repository declared by NO record, hidden deep inside a DECLARED Eden checkout, is not found — neither the mount-pruned walk nor the registration loop sees it. The scan still probes the mount root's own `.git` file (one lstat, no descent), which catches a worktree rooted at the mount root but not deep nesting. Descending a declared Eden tree is exactly the defect being fixed, and a git linked worktree deep inside a declared Eden (non-git VCS) checkout is not a shape produced today. Undeclared mount roots inside a slot refuse by name with the declare-or-move remedy; that replaces silently deleting unknown mounted content and is not a barrier on any declared tree.

Budget measurement (2026-12-03, booked as measure-2718): the scan took 12.118 CPU-seconds worst of two runs (11.191 best) over a 255,100-directory same-filesystem fixture (250,000 leaf directories), process CPU at load1 ~167-177. Ten times the worst case is 121 seconds; the chosen default in both editions is 600 CPU-seconds (about 49x the measured worst case, roughly 12.7M directories at the measured rate), a hang backstop that may only be raised with --scan-seconds (Python edition). Step A carries the mount pruning, the backstop, and Rust parity; the lock-free scan move (Step B) follows with its own design note after Step A.
