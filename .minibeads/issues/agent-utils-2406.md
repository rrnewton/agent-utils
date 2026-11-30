---
title: 'wrkslots-prune-pending: clean up the registrations and validate branches that #2392 keeps and reports as pending, within an enforceable boundary'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- validate
- reclamation
created_at: 2026-11-27T16:02:00-05:00
updated_at: 2026-11-30T17:49:00-05:00
---

# Description

#2392 (validate unit-proof teardown) removes validate slots without any git command that can delete files or prune registrations. Each removal **keeps** the slot's git worktree registration and its validate branch, and reports them as `registration-pending` and `branch-pending` in `doctor`. Those are derived from the archived validate rows. This was the "keep-and-report" design that the consumer's reviewer approved. The consumer's lead also ruled that removal deletes no branch (C10).

Kept entries pile up until something cleans them, at an estimated tens a day at the consumer's volume. A first prune-pending design was reviewed on 2026-11-27 and got CHANGES REQUESTED (review verdict 095273f8), with four findings:
- P1: git's real prune covers the whole repository and is re-evaluated when it runs, so it can go beyond the approved set. The design needs an enforceable object or set boundary.
- P1: an archived row's name doesn't identify which generation of a registration it refers to.
- P1: deleting a branch could follow a symbolic ref out of the intended namespace.
- P2: recording an object id doesn't keep the object alive.

The lead coordinator split prune-pending out of #2392 into this issue, so that it doesn't block #2392 or the lifting of the consumer's removal hold.

The reviewer also routed audit reporting of pending entries, in both editions, to this issue.

# Design

To be written and reviewed by the consumer's reviewer before any code. It must answer the four findings:
- **No repository-wide prune.** Remove exactly the registrations in the approved set, each by its own administrative directory, after checking that the directory still belongs to that generation (gitdir back-link, recorded identity), never with `git worktree prune`. #2392's F2 showed a repository-wide prune dropping every registration whose directory was briefly absent.
- **Generation identity.** Each pending entry records what identifies the registration it refers to (the administrative directory and its `gitdir` contents, plus a recorded nonce or inode), and cleanup refuses on any mismatch.
- **Branch deletion stays inside the namespace.** Delete only real refs under the validate branch prefix. Refuse symbolic refs. Compare the ref's value with the recorded commit before deleting (`update-ref -d <ref> <old>`).
- **Objects.** If an object must survive, keep it with a ref under a dedicated namespace, not just a recorded id. Or state that it need not survive.
- Report what was cleaned, what was refused and why, in both the Python and the Rust editions, with the same audit output.

# Acceptance Criteria

- The consumer's reviewer approves a revised design that addresses all four findings.
- Tests through the real entry points in both editions:
  - only the approved set is removed while other registrations' directories are temporarily absent;
  - a registration replaced by a new generation under the same name is refused;
  - a symbolic ref under the validate prefix is refused;
  - a branch moved since it was recorded is refused.
- Audit output lists the pending, cleaned and refused entries in both editions.

# Notes

Depends on #2392 landing (keep-and-report, both editions; the Rust stray reaper's repository-wide prune was folded into #2392). Related: #2392, #2376.

[opus 5] DUE 2026-12-14 (set by cl-census at coordb's direction, 2026-11-30): the validate branches kept by C10 (one per subvolume-route removal) and the registrations reported pending pile up until this lands. #2392's exact registration helper (`_retire_exact_registrations`: one administrative directory by its gitdir back-link, never a repository-wide prune) answers this design's first finding for registrations; branch cleanup still needs this issue's reviewed design.
