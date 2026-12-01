---
title: 'wrkslots-validate-unit-proof: prompt, deterministic teardown of validate slots (kill the slice, unlazy unmount, one namespace pass, O(1) delete) and a bounded sweep'
status: open
priority: 0
issue_type: feature
assignee: cl-census
labels:
- wrkslots
- validate
- reclamation
created_at: 2026-11-27T11:58:00-05:00
updated_at: 2026-11-30T20:52:00-05:00
---

# Description

Owner directive, 2026-11-27 10:20 AM ET: "that is a complete and embarrassing failure of our work slots infrastructure especially for validate slots. Reclamation must be prompt and deterministic. Work with agent utils and make this so ASAP. Overcome any barriers. Don't get stuck on protocol or some dumb checks it was previously doing such as the scans of all of proc. You need to be thoughtful about the checks it's doing and analyze the algorithm from the perspective of deterministic completion."

Today a validate slot's removal is gated by the same-UID process census (#2376, #1883). On a busy host the census does not close, so finished validate checkouts stay on disk. The consumer had 164 `validate-fresh-*` rows, with 7 stale binds and 2 subvolumes holding data that needed a root script on 2026-11-27.

This issue is v1: a teardown mode for validate slots on today's worktrees-image bind placement whose every step either finishes within a fixed bound or returns a named result. It has no census and no loop that waits for the process table to settle.

# Design

Design note, approved to code by the liaison (1048, then 1050 and 1051 for v1 on today's placement): `ai_docs/plans/2026-11-27-wrkslots-validate-deterministic-reclamation.md` in the harness repository.

`wrkslots remove --validate-complete --unit-proof` (and `--validation-proof-manifest` with `--unit-proof`):

1. Kill: `cgroup.kill` on `validate-<slot>.slice` (the derived name; no new record field), then an event-driven wait (`cgroup.events`, re-read every 0.5 s) bounded at 60 s for `populated 0`. Removal of the cgroup counts as empty. Past the bound the result is `cgroup-not-empty`, with the remaining tasks and their states. An absent slice prints `slice-absent: kill skipped`, and the later steps still run: the proof is never skipped.
2. Unmount the host binds once, never lazily. `EBUSY` is `checkout-in-use-through-host-path`. It needs no holder scan and no retry.
3. One pass over the same-UID `/proc/<pid>/ns/mnt` links in ascending PID order, deduplicated by namespace inode. Each namespace's `mountinfo` is read once, vanished PIDs and zombies are ignored, and the pass has a hard 10 s bound. Its results:
   - `namespace-scan-incomplete` when the bound passes;
   - `checkout-mounted-in-another-namespace` for any other mount of the subvolume or of a directory inside it;
   - `namespace-unreadable:<comm>` for a same-UID process whose namespace link the kernel refuses and which is not on the fixed allow-list (matched by `comm` AND `argv[0]`): the user systemd manager, `(sd-pam)`, `sshd`/`sshd-session`, `gnome-keyring-daemon`.

   Every unreadable PID is always listed. `listns(2)` exists on this kernel, but reading a foreign namespace's mounts needs `CAP_SYS_ADMIN` over it, and wrkslots runs unprivileged.
4. Delete with the existing O(1) privileged `sudo -n btrfs subvolume delete`, bounded at 120 s. Its results are `delete-timeout` or `delete-refused`, and the report says so. It never falls back to a file-by-file delete. A slot that cannot take this path (a per-slot disk image, the direct layout, no bind, initialized submodules) is `slot-not-unit-proof-placed`.

Every refusal re-establishes the bind and deletes nothing. Each teardown prints one line, `unit-proof slot=.. result=.. kill=.. kill_wait_s=.. unmount_s=.. scan_s=.. namespaces=.. unreadable=.. delete_s=.. referenced_bytes=.. remove_s=..`.

`wrkslots sweep-validate-teardowns --coordinator-pid P` re-attempts exactly the slots whose last unit-proof result was transient. It reports `teardown-stuck` after 3 consecutive sweep failures and never touches a slot in any other state.

Persisted state, reported to coordb and lead-014 before landing (no objection): no record field and no config key. The sweep's per-slot results live host-locally at `$XDG_STATE_HOME/wrkslots/validate-teardowns/<digest of the control path>/<slot>.json`, outside the control directory, so pinned readers never see them.

Accepted residuals (cooperative-process assumption, stated to the owner):

- A same-UID process outside the unit that reaches into it through `/proc/<pid>/root|cwd|fd` or ptrace.
- A same-UID process holding the subvolume through the root-owned image root's own path, which only wrkslots uses.
- An allow-listed non-dumpable process holding a private mount namespace copy.
- A namespace kept alive with no process in it, or created from a not-yet-visited namespace during the one pass.

v2, a box with cgroup, PID and network namespaces and the checkout mounted only inside it, removes these residuals and is the follow-up design.

# Acceptance Criteria

- Focused hermetic tests, with exact refusal prefixes:
  - each named result;
  - an empty and an absent slice;
  - `EBUSY` from a process in the host bind;
  - another namespace's mount, including a directory inside the subvolume;
  - an incomplete scan;
  - the unreadable allow-list, where an allow-listed process passes and an unknown one refuses;
  - delete timeout and refusal;
  - no fallback for each unplaced kind;
  - the sweep's re-attempt, its `teardown-stuck` and its dropping of gone rows;
  - an AST pin of the call sites of the unit-proof primitives and of `delete_slot_subvolume`.
- Interim user-level acceptance (real cgroups and real namespaces, no root): kill plus scan on 20 slots, with a positive control (the copy found before the kill), absent-slice and outside-copy negative controls. Done 2026-11-27 at load1 146-157: the mechanics passed 20/20, and the allow-list guard decision for `buck2` is pending.
- Root acceptance on the consumer's real validate units, run by the consumer's lead after its pin reaches the landed #2392 commit or later. The runbook is in the design note. The verdict is computed by a script from the printed `unit-proof` lines, never from prose:
  - 20 teardowns at load1 >= 237 for the whole run (recorded per run), each `retired` within its bounds;
  - one deliberately held slot (a process with its cwd in the host bind) returning `checkout-in-use-through-host-path` and deleting nothing;
  - its sweep re-attempt retiring once the holder exits, with both timestamps recorded (each result line carries `at=`);
  - `cgroup-not-empty` is proven by the hermetic test (a slice that stays populated lists its remaining tasks). A real uninterruptible task is optional, at the consumer's lead's discretion, and counts only after it is shown to stay in `D` state for 60 s after `kill -9` (FUSE waits are usually killable).
- The user guide documents the mode, the result names (a stable interface: add, never rename) and the residuals.

# Notes

Filed by cl-census (Claude lane); the number was assigned by coordb.

Dependency: the consumer's `--slice` reland (outer bounds) must launch validation boxes under `validate-<slot>.slice`. Until it does, step 1 prints `slice-absent: kill skipped`. The unmount and the scan still decide, so a live straggler gets a named refusal instead of being killed, and the sweep re-attempts it. The result lines show how often the kill was skipped.

Related: #2376 (named census causes, parked), #1883, #2379, #2380.

[opus 5] cl-census, 2026-11-30 (#2392 cold review on the rebased slice, ab8219823..66c17d24 and its follow-ups): the design text above still describes the namespace pass, which was dropped (slice 8); it is rewritten at the Resolution. Changes since, all on the unit-proof slice:
- No removal route runs `git worktree prune` any more (F2 on every route): the file-by-file validate route retires exactly this checkout's registrations in every registering repository (the admin directory whose gitdir names its fenced or recorded path, moved out of `.git/worktrees/` and deleted after re-checking the path). The subvolume route and recovery keep and report (D3); branches stay branch-pending (C10, #2406).
- The slot-state home is retired by identity on every route (F1 on the default route): checks and an identity-checked rename under the locks, a descriptor-relative deletion on one mount after them.
- Recover refuses `checkout-not-proven-deleted` while the slot's storage (a worktrees-image bind record, a per-slot image) may hide a missing checkout.
- The kill step refuses `slice-has-child-slices` (new result name) when the slot's slice nests other slices.
- REMAINING repository-wide prune, not a removal route: `wrkslots reap-stray-worktrees` (both editions: Python `_cmd_reap_stray_worktrees`, Rust `reap_strays.rs`) still runs `git worktree prune --expire now` in each source repository, behind its own guard (dry run by default; `--apply` refuses live or unpushed work and preserves a rescue ref first). It can drop an unlocked registration whose path is unavailable at that moment. Follow-up: give it the same exact retirement (a new issue, to be numbered by coordb).
- The lead, 2026-11-30 4:51 PM ET, reversing D3 for this case only: after the PROVEN subvolume delete (and in recovery once the checkout is proven gone), exactly this checkout's registration is retired with the same exact helper. Branches stay branch-pending (C10). This is one separate commit, so it can be dropped.

[opus 5] cl-census, 2026-11-30 (the lead's teardown design input, 7:54 PM ET; the split agreed with coordb the same evening). Evidence: six validate checkouts from 11-17/18 were deleted while still mounted, as private binds in the host namespace. Mount namespaces cloned from the host kept copies, so the btrfs cleaner could not free their subvolumes. The requirements for a deterministic teardown:
1. propagation that reaches cloned namespaces (shared or slave), or sandboxes that do not clone the validate mounts;
2. every view unmounted before the subvolume delete, with the bind record dropped first, under the `RECLAIM.<slot>.lock` marker (#2238);
3. a post-delete check that the subvolume left btrfs's deleted list, or a named report of what still pins it.

- #2392 covers part of (2). The unit-proof teardown kills the validation's slice, then unmounts every host view once, without lazy. `EBUSY` refuses with nothing deleted, and content beneath the bind refuses and re-binds, so a deleted subvolume still bound in the host namespace cannot come out of this path. Config loads do not re-bind the slot during the teardown, because its removal is journaled (`ensure_binds` skips journaled and fenced slots).
- Moved to #2619, after a scratch probe decides shared or unbindable:
  - all of (1);
  - the rest of (2): views in cloned namespaces; the `RECLAIM.<slot>.lock` marker on the unit-proof path, held from before the unmount until the record is dropped; and the record dropped before the delete and put back on a refused delete (today the unit-proof path drops it after the delete, so that a refused delete can re-bind);
  - all of (3): it needs a new privileged read (`btrfs subvolume list -d`, or `btrfs subvolume sync` with a backstop), and naming what pins it needs the namespace scan that slice 8 dropped.
- The user guide's worktrees-image `binds` bullet says a namespace that starts later "does not inherit a copy". That is wrong for a namespace cloned while the bind exists: it gets a copy at clone time, and a later unmount in the host does not reach a private copy. #2392 leaves that sentence alone; #2619 corrects it with the probe's outcome.
- Correction to the slot-state home line above: "every route" means every route that deletes the home (the ordinary remove tail and `reclaim-orphan-state`). The unit-proof teardown keeps the home and reports `state-home-kept`.
