---
title: 'wrkslots-reap-stray-worktrees-repo-wide-prune: reap-stray-worktrees retires exactly the stray registrations instead of running a repository-wide git worktree prune'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- wrkslots
created_at: 2026-11-30T22:38:00-05:00
updated_at: 2026-11-30T22:38:00-05:00
---

# Description

`wrkslots reap-stray-worktrees --apply` (both editions: Python `_cmd_reap_stray_worktrees`, Rust `reap_strays.rs`) still runs `git worktree prune --expire now` in each source repository. That prune is repository-wide. It drops every unlocked registration whose path is unavailable at that moment, including another slot's checkout hidden behind an unmounted bind or a per-slot image.

#2392 removed this prune from every removal route and replaced it with an exact retirement: only the administrative directory whose `gitdir` names the checkout just deleted. This command was left as it is, behind its own guard: a dry run by default, and `--apply` refuses live or unpushed work and preserves a rescue ref first.

# Design

- Reap with the exact retirement (`_retire_exact_registrations` in Python, its counterpart in Rust) for exactly the stray checkouts the command removes; never run `git worktree prune`.
- A registration naming any other path is never read past its `gitdir`.

# Acceptance Criteria

- A test in each edition: another slot's invisible, unlocked registration (its path missing) survives `reap-stray-worktrees --apply`, and the reaped stray's own registration is retired.
- `git worktree prune` no longer appears in any wrkslots write path (a grep-based check in the tests).

# Notes

[opus 5] Filed 2026-11-30 by cl-census; coordb assigned the number. This is the remaining repository-wide prune named in #2392's Notes (round-3 cold review). Related: #2392.
