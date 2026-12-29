---
title: 'abort-held-branch: a failed create aborts when another slot holds its planned branch'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-29T08:47:21+00:00
updated_at: 2026-12-29T08:47:21+00:00
closed_at: 2026-12-29T08:47:21+00:00
---

# Description

[galaxy-preview] A flat create died at `git worktree add` after its image storage was mounted, so its journal records `created: []` beside an empty directory and no branch was made. The lane retried under a second slot name with the same branch, and that create made the branch and committed the candidate there. `recover --abort-create` on the first journal then refused with "created branch ... moved from ...", though the first create never made that branch, and the standing journal blocked `hold` and the other ordinary lifecycle changes on every slot. Quarantine wasn't a route either, since it needs both recorded processes dead and a journal at least 24 hours old.

The abort now asks who holds a standing planned branch before it judges the tip. When this create recorded no checkout and none is present, and another ACTIVE row names the same repository and branch, and Git reads that branch in that row's own registered worktree, the branch belongs to that slot: the abort keeps it, names the slot in its output, and removes only the failed create's proven empty storage and journal. Git won't check one branch out twice, which is what makes the live checkout decisive. A row alone proves nothing, so a detached or absent checkout, a checkout of another repository that reuses the name, and a moved branch nobody holds all keep today's refusal. The holder's tip, uncommitted work and processes aren't judged, since the abort never deletes or moves the branch, while the failed storage still gets the whole #3082 abort-empty-mount proof and the ordinary use census. An absent branch and a recorded attach don't pay for the global-state read, because neither can be blamed for a standing branch.

Create recovery stays Python-owned in both editions, and a differential now pins that boundary: Rust refuses the exact scoped create journal with `--abort-create` and leaves its bytes alone instead of running a second, weaker abort. No persisted format changed, and nothing here ran against a live registry.

Two follow-ups from the same episode stay open by name and aren't folded into this urgent fix. Classification still reads proven empty image storage as an unrecorded path and skips the journal for another slot name, which is how the second create with the same agent and branch was admitted at all. A create journal without a finished hook failure also still stops slot-local changes to other slots through `_assert_no_journal`, where `heartbeat` already steps past it. Each one needs its own issue and lane, since the first touches classification in both editions and the second rescopes a gate almost every writer passes through.

Closed by the commit that carries this file; the packet names the fixture proof and what wasn't run.
