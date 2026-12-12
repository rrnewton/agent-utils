---
title: 'wrkslots-shared-nested-host-slot-owner: the shared host of every coordb lane''s nested worktree has no live owner record'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-12T13:36:00-08:00
---

# Description

Every coordb lane's nested worktree lives under `worktrees/slots/singleton/.muse/worktrees/<lane>`. But the slot `singleton` belongs to the long-dead `mu-singleton` (generation 1, owner dead, expired). wrkslots reports 204 inconsistencies of the "git registration without a row" kind for those trees. Neither wrkslots nor its operators can account for them, hold them or clean them safely:

- The 204 break down by cause as follows:
  - 31 present trees of working lanes, 75 of idle lanes, 46 of done lanes;
  - 48 present trees with no lane record (retired lanes or probe trees);
  - 4 records whose directories are gone.
- `wrkslots hold` refuses on the slot. The refusal is about absence, not nesting depth: hold already tolerates a PRESENT nested worktree at any depth (#2122). It refuses only because a registered path does not exist. The 4 such records are doubly nested: `singleton/.muse/worktrees/mu-clientperf/.muse/worktrees/{land-2034-check (de1185561, detached), land-2034-t2, land-2042-t, land-2051}`. Their directories have been gone since 2026-11-30, when mu-clientperf removed its tree on coordb's word. Every commit their HEADs and reflogs name is in a remote-tracking ref or patch-equivalent on main.
- The slot's own checkout was used as a working tree by later lanes after its owner stopped (2026-11-13 to 11-18). Its HEAD moved from the recorded 4d99a54a to 23ecb7016. That commit is not pushed, but each commit on it is patch-equivalent on main. The checkout also holds an uncommitted draft of #1839 and 141 log files from a retired lane.

Until this lands, the standing rule (the liaison, 2026-12-04) is: no `wrkslots remove`, `retire`, `clean-caches` or `doctor --fix` on slot `singleton`, by anyone. Lanes wind down their own nested worktrees only with `git worktree remove <literal path>`.

# Design

Reviewed in three rounds and approved by the liaison on 2026-12-04.

The recommended direction is **(a'), the coordinator host in place**. Coordb takes over `singleton` with the existing `transfer-owner --to-agent` rename. The old owner is provably dead, and the rename event has been readable by every pinned reader since ba31f68e3. Present nested worktrees then show as derived rows of the live-owned slot. Two alternatives were rejected:

- **A persisted checkout row per nested worktree.** Every reader enforces exactly one checkout per row under the flat layout, at the slot's own directory, so this would need a new persisted row shape that older readers reject.
- **Per-lane slots.** They cannot take today's trees, because nothing may move. They also need a root operation per lane on a worktrees-image host. They remain a compatible later option.

**D1. Rename guard** (`_assert_clean_tree_for_rebind`, both editions).
- A status entry `? <dir>/` or `! <dir>/` is tolerated only when a strict descriptor-relative walk finds nothing but allowed members. The `!` form appears when the nested-worktree root is ignored by an untracked rule such as `info/exclude`, and git then shows one collapsed entry. Allowed members are:
  - (i) **Registered linked worktrees of the slot's repository.** Each must be lstat a directory, not a symlink. Its path must be byte-equal to a `git worktree list --porcelain -z` entry. Its `.git` file must name an admin dir whose `gitdir` names exactly `<dir>/.git`.
  - (ii) **Trees of empty directories.**
- The walk refuses on an unreadable directory, a mount crossing, or any other entry.
- Each commit in `<recorded head>..HEAD` must be in a remote-tracking ref or in the patch-equivalent set of `patch_equivalents(<landed ref>, HEAD)`. Merges are never in that set, so an uncontained merge refuses.
- The guard's git calls run with `GIT_OPTIONAL_LOCKS=0`, so the rename never refreshes the slot checkout's index.

**D2. Derived nested rows** (status and doctor output only, both editions).
- For a slot whose recorded owner is alive and whose liveness command answers rc 1, a present nested registration is listed as a nested row (path, branch or HEAD, depth) and not counted as an inconsistency.
- One whose directory is absent from this view is counted under its own finding kind, `nested-registration-absent`, with the remedy "not proven gone outside this view: do not remove; see #2803". Deleted and merely out of view (another mount namespace, an unmounted image) are not told apart: the mount proof that could do it belongs to #2803's manual step.
- The census, remove, retire, clean-caches, finish, unpushed and audit keep the existing `git-registration-without-row` handling.
- Dead-owner slots are unchanged.

**D4. Hold never refuses over registration bookkeeping** (both editions). It warns on absent registrations as it does on present ones and prints `hold: N nested registrations (P present, A absent)`.

**D5. Heartbeat is unchanged.** It still refuses an absent nested registration.

**D6. Owner continuity.**
- At session start the owner confirms `held=yes`, treats an expired heartbeat as expected (TTL is diagnosis only), and runs a plain `transfer-owner` when the recorded owner is dead.
- Each transfer records the nested list in its existing event evidence key, about 66 KB today.

No new persisted field or event. No code in this change writes or removes a Git worktree admin directory. Removing the 4 absent records is out of scope: see #2803.

**Migration (moves or deletes no live lane's tree).**
- **M0.** Land D1, D2 and D4, and announce the changed status and doctor counts to consumers that compare them.
- **M1. Preconditions for the rename.**
  - The root-HEAD history is recorded.
  - **Private rescue of the slot checkout's uncommitted work:**
    - a create-only local ref `refs/rescue/2790-root-1839`, built through a temporary index with parent 23ecb7016 and never pushed;
    - a thin bundle of that ref;
    - copies of the 141 logs with a sha256 manifest, in a private directory.
  - **Clean.** It runs only after the rescue verifies (the ref resolves, the bundle verifies, the copies match the manifest) and only on the liaison's explicit word naming that step. It restores the 5 files with `git restore --source=HEAD --worktree`, which leaves the index alone, and removes the 2 untracked files and the log directory by literal path.
  - The rename guard's view of the whole tree is re-checked, and liveness answers rc 1 for the new owner.
- **M2.** `wrkslots hold singleton`.
- **M3.** `wrkslots transfer-owner singleton --agent mu-singleton --to-agent coordb`.
- **M4.** `wrkslots doctor` shows 200 nested rows of singleton and 4 `nested-registration-absent`.

**Brief changes.** Nested worktrees go under `<host>/.muse/worktrees/<lane>[-<purpose>]`, never inside another worktree. Nobody works with cwd = the host root, and the root is read only with `GIT_OPTIONAL_LOCKS=0`. A lane whose tree's directory is gone but still registered stops and tells coordb; no prune and no `remove -f`. The host slot is held and owned by coordb.

# Acceptance Criteria

- The shared host has a live owner record, and `wrkslots doctor` shows its present nested trees as nested rows of it. The inconsistency count is explained to a listed remainder: the 4 absent mu-clientperf records (shown as absent nested registrations; cleared under #2803), plus other slots' findings.
- `wrkslots hold` succeeds on the host slot with doubly nested worktrees present and with absent registrations, printing a count, under a test.
- No command in this change writes or removes a Git worktree admin directory. A test shows status, doctor, hold, heartbeat and transfer-owner leave every admin directory byte-identical, including one whose directory is absent from this view (deleted or only out of view, such as an unmounted slot image: the commands cannot tell these apart and write nothing for either). The test forces the index-refresh condition (a stat-changed, content-clean entry), so it does not depend on timing.
- The migration moves or deletes no live lane's tree.

# Notes

Raised 2026-12-04 from the liaison's question. P1 on the liaison's ruling the same day, which also added the 4 prunable records and the safe-clearing requirement. Filed by cl-flaketriage at coordb's request.

2026-12-04: design by cl-hostslot. Cold review d1 asked for the mount-identity fixes. Delta review d2 found that an automatic proof of absence would need every process's mount namespace, which the no-/proc-scans rule rules out, so the liaison moved removal of the 4 records to #2803. Delta review d3 asked for `GIT_OPTIONAL_LOCKS=0` in the rename guard. The liaison approved revision 4.

2026-12-04 (the liaison, during implementation): D2 and D4 report one absent kind instead of "absent here" and "out of view". Telling them apart needs the removal routes' mount proof, which exists only in the Python edition, while status and doctor run the Rust edition; the distinction is display-only in this change, so the proof stays with #2803's manual step.

2026-12-12: M0 code implemented in both editions (D1 rename guard, D2 derived nested rows, D4 hold counts; D5 heartbeat unchanged), with the changed status and doctor counts announced in the changelog and user guide. This issue stays open: M1-M4 are operator migration steps, and the live-host acceptance and no-tree-moved criteria are theirs to show.
