---
title: 'wrkslots-shared-nested-host-slot-owner: the shared host of every coordb lane''s nested worktree has no live owner record'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

Every coordb lane's nested worktree lives under `worktrees/slots/singleton/.muse/worktrees/<lane>`. But the slot `singleton` belongs to the long-dead `mu-singleton` (generation 1, owner dead, expired). wrkslots reports about 202 inconsistencies of the "git registration without a row" kind for those trees. Neither wrkslots nor its operators can account for them, hold them or clean them safely:

- `wrkslots hold` refuses on doubly nested worktrees (for example `mu-clientperf/.muse/worktrees/land-2034-check`), so the slot cannot even be held today.
- The list includes 4 worktree records whose directories have been gone since 2026-11-30, when mu-clientperf removed its tree on coordb's word: `singleton/.muse/worktrees/mu-clientperf/.muse/worktrees/{land-2034-check (de1185561, detached), land-2034-t2, land-2042-t, land-2051}`. They are prunable, but no tool today can clear them safely.

Until this lands, the standing rule (the liaison, 2026-12-04) is: no `wrkslots remove`, `retire`, `clean-caches` or `doctor --fix` on slot `singleton`, by anyone. Lanes wind down their own nested worktrees only with `git worktree remove <literal path>`.

# Design

- A live owner record for the shared nested-worktree host. Either a coordinator-host slot adopted by coordb, with a checkout row per nested worktree, or per-lane slots again. The design weighs the two.
- A migration plan for the existing trees, with no move or delete of any live lane's tree.
- The 202 inconsistencies listed by cause.
- How records like the 4 prunable ones are cleared safely: never a repo-wide `git worktree prune`, and no writes to the primary checkout's `.git` admin directories except by the owner-record holder.
- `wrkslots hold` (and the commands that share its walk) handle doubly nested worktrees.
- The coordb brief's worktree rules are updated to match.

# Acceptance Criteria

- The shared host has a live owner record, and `wrkslots doctor` shows the nested trees as rows of it (or of per-lane slots), with the inconsistency count explained to zero or to a listed remainder.
- `wrkslots hold` succeeds on the host slot with doubly nested worktrees present, under a test.
- The 4 prunable records are cleared by the designed path, and a test shows that path never drops the record of a worktree whose directory is only out of view (for example an unmounted slot image).
- The migration moves or deletes no live lane's tree.

# Notes

Raised 2026-12-04 from the liaison's question. P1 on the liaison's ruling the same day, which also added the 4 prunable records and the safe-clearing requirement. Do not retry the hold until this lands; the name-based rule above stands until then. Filed by cl-flaketriage at coordb's request. Unstaffed.
