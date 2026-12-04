---
title: 'wrkslots-recover-absent-validate-stale-git-registration: recover refuses absent validate rows whose checkouts Git still registers, with no per-path unregister'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`recover-absent-validate-rows` refuses validate-fresh rows that are recoverable, whose directories are gone, because Git still registers each absent checkout as a worktree. No sanctioned step unregisters one path. Seven rows on one host are stuck this way.

# Design

- Inside recover, unregister exactly the absent path: the worktree entry whose `gitdir` points at it.
- Never use a repository-wide prune; all slots share one Git common directory.
- Record each unregister in the journal.

# Acceptance Criteria

- With one registered absent checkout in the plan, recover unregisters only that entry.
- Another registered absent checkout that is not in the plan is untouched, and a present checkout is refused.
- The journal records the unregister.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Raised by the other team's lead.
