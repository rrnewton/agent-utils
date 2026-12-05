---
title: 'wrkslots-manual-retire-prunable-registrations: the four prunable records in the shared nested-worktree host are removed only by a manual owner step on a quiet host'
status: open
priority: 3
issue_type: task
labels:
- wrkslots
created_at: 2026-12-04T21:06:00-05:00
updated_at: 2026-12-04T21:06:00-05:00
---

# Description

Four Git worktree records inside the shared nested-worktree host (#2790) point at directories that are gone:

- `worktrees/slots/singleton/.muse/worktrees/mu-clientperf/.muse/worktrees/land-2034-check` (HEAD de1185561)
- `.../land-2034-t2` (HEAD e93ac4dbf)
- `.../land-2042-t` (HEAD 354d0c058)
- `.../land-2051` (HEAD 4a5725e37)

Git lists them `prunable` ("gitdir file points to non-existent location"). mu-clientperf removed its tree on 2026-11-30.

What the 2026-12-04 inspection found:
- Every commit their HEADs and reflogs name is in a remote-tracking ref or patch-equivalent on main.
- Their `refs/` directories are empty.
- Two of them hold private submodule admin, whose HEAD is contained in the submodule's own remote.
- None is locked.

#2790 deliberately removes nothing. Its status and doctor list these records as `nested-registration-absent-here`, and hold warns on them and counts them. This issue removes them by a MANUAL step of the host slot's owner (coordb), on a quiet host. No automatic admin-dir deletion, no repo-wide `git worktree prune`, and no `git worktree remove -f` against a missing directory.

# Design

The manual step needs its own word from coordb and the liaison, and runs only on a quiet host: no agent running with a worktree under the host slot, no gate running from one. In order:

1. **Storage proof in the operator's namespace.**
   - The slot root is pinned by its open fd: `(st_dev, mnt_id)` from fdinfo, matched against this namespace's mountinfo. The bind record is matched by target and subvolume root, never by its mount id, because mount ids are per namespace.
   - No mount sits at or under the slot.
   - A descriptor-relative walk reaches `ENOENT` below a non-empty directory.
   - The whole proof is repeated just before each removal.
2. **Exact match.** Exactly one admin dir has a `gitdir` file whose bytes equal `<path>/.git`. There are no realpath alternatives, and two or more matches refuse.
3. **Allow-list review of each admin dir.**
   - Known files: `commondir`, `gitdir`, `HEAD`, `ORIG_HEAD`, `FETCH_HEAD`, `AUTO_MERGE` (only with no operation in progress), `COMMIT_EDITMSG`, `index` (no staged change against HEAD), `config.worktree`, `logs/**`, `refs/**`, `modules/**` (fully inventoried).
   - Refuse on in-progress operation state, `reftable/`, git lock files, and anything unknown. Observed today: a repository script's `check-issue-parse.lock`, which the operator accepts by name after inspection.
4. **Positive containment.** Every commit named by HEAD, ORIG_HEAD, FETCH_HEAD, `logs/**` and `refs/**` must be in a remote-tracking ref or in the patch-equivalent set against the landed ref. Merges are never in that set. Private submodule HEADs and refs must be in their module's remote refs. The landed ref can lag main; a lag refuses until it is fetched.
5. **Removal.** Move the admin dir out of `worktrees/` with `renameat2(RENAME_NOREPLACE)`, re-check, and delete, with the existing exact-retirement machinery and no Git command that deletes files. Finish only this step's own leftovers.

Why this stays manual: proving from one process that a registered directory is gone, and not just out of view, would need every mount namespace's view of the slot.

- **The direct direction.** A lane sandbox whose namespace lacks the slot's bind sees a bare directory.
- **The inverse direction.** A sandbox that started before the image was mounted can write a live tree into the bare directory underneath. The operator's view then shows the path absent while the tree exists, and an automatic removal would delete a live tree's index, worktree config and registration.
- **Why the namespaces can't be found.** Enumerating them means reading other processes' `/proc` entries, which the owner's no-/proc-scans rule forbids, even targeted per process. agentctl's records don't help either: the process an agent record pins is the host-side launcher, while the sandboxed harness is its child in a separate mount namespace. So a registry-driven census cannot reach the sandboxes.
- **The resolution:** a quiet host and the owner's word, or a later agentctl change that records each sandbox's identity, in a separate issue.

# Acceptance Criteria

- The 4 records are removed by the manual step on a quiet host, with coordb's and the liaison's word, and each removal is preceded by the proof, match, allow-list and containment checks above, with their output kept.
- Afterwards `git worktree list --porcelain` lists none of the 4. Every other registration and admin directory is byte-identical to before.
- No repo-wide `git worktree prune` and no `git worktree remove -f` is run.

# Notes

Split out of #2790 on the liaison's ruling of 2026-12-04, after delta review d2 of #2790's design. Carries d1's and d2's analysis.
