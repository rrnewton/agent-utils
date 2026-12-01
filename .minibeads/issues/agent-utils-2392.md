---
title: 'wrkslots-validate-unit-proof: prompt, deterministic teardown of validate slots (kill the slice, unlazy unmount, one namespace pass, O(1) delete) and a bounded sweep'
status: closed
priority: 0
issue_type: feature
assignee: cl-census
labels:
- wrkslots
- validate
- reclamation
created_at: 2026-11-27T11:58:00-05:00
updated_at: 2026-12-01T03:10:00-05:00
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
- No removal route runs `git worktree prune` any more (F2 on every route): the file-by-file validate route retires exactly this checkout's registrations in every registering repository (the admin directory whose gitdir names its fenced or recorded path, moved out of `.git/worktrees/` and deleted after re-checking the path). The subvolume route and recovery first kept and reported (D3); that is superseded by the lead's reversal below (exact retirement there too). Branches stay branch-pending (C10, #2406).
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

[opus 5] cl-census, 2026-11-30 (round-3 cold review of 66c17d24..76e7d2d3; fixed forward on new commits):
- SHOULD1: with a worktrees image, a missing validate checkout is proven deleted only when the image is mounted here (read live) and the slot's subvolume is absent from it (`<image>/<slot>` in the bind layout; the slot's paths inside the image in the direct layout, through its validate bind). Before, the direct layout (no bind record) after a failed image mount, and the bind layout's window where a remover drops the record before its delete, counted as proven: the own lock was dropped, the registration retired, and the subvolume orphaned.
- SHOULD2: exact retirement keeps the inspected admin directory open through the move. The moved entry must be that very directory, and its `gitdir` and `locked` are read again from it; on any mismatch it is moved back. If its name was taken again, it is parked as `<moved>.kept` in `wrkslots-retired-worktrees/`, which wrkslots reports and never deletes. The delete refuses unless it opens that same directory.
- SHOULD3: an OS error in the retirement after a proven delete (making the retired directory, a lstat other than ENOENT, opening the common directory) keeps the registration and is named; it no longer escapes as a raw OSError.
- NITs fixed: private submodule admin counts as retired with its registration only when every own-repository admin naming the checkout was removed; the state-home mount check also compares the canonical control path (defence in depth: `_load_config` already canonicalises it).
- NITs noted, not changed: (a) the private-submodule sizing and "retired with it" lines come only from the unit-proof recovery. The delete-first route skips private submodules silently once the own admin is removed, and census-mode recovery retires without the complete-inventory condition. (b) A child slice created between the kill step's child-slice check and its `cgroup.kill` write is killed with the slot's slice; the refusal's "nothing was killed" covers only slices present at the check.
- Follow-ups from the MUST3 starved runs (each de-timed test, old and new, in its own user scope with `systemd-run --user --scope -p CPUQuota=N%`). Both are in the slice's supervise code and its tests, unchanged by round 3, and appear only far beyond a hot host:
  - At 1% CPU, `test_b6_the_command_returns_within_its_bound_when_the_kill_step_hangs_unkillably` fails before its kill step in both versions. The seal phase's supervised mountinfo read (`_seal_validate_batch_targets` -> `_assert_proc_consistent` -> `read_self_mountinfo`) went past its own bound, and its helper was abandoned (scope tainted). The next read then raised `supervise.Tainted` out of `main`: an uncaught exception, not a named refusal. Nothing had been deleted. Follow-up: turn a `SupervisedFailure` that escapes the seal phase into a named refusal, with a test.
  - At 3% and 1% CPU, `test_b6_an_unkillable_child_is_abandoned_by_pid_and_start_and_taints_the_scope` fails in both versions at `helper.start == _start_ticks(helper.pid)`. The starved child did not report its identity within the test's 0.3 s timeout, so the record carries `start=0`, the documented "never reported" value (treated as alive). That is a timing assumption in the test. Follow-up (test-only): let the child report before the deadline starts, or assert the start only when it was reported.

## Resolution

[opus 5] cl-census, 2026-11-30: landed as c62092aa on github/main, gated green on 3f9ffa1f (full validate, 374 steps, nothing failed or incomplete). The round-3 review follow-up described below lands with this note. The design text above predates slice 8; this is the delivered behaviour:
- `wrkslots remove --validate-complete --unit-proof` runs these steps, each in a killable, bounded child:
  - a strict lock admission;
  - the kill of the validation's systemd slice (refused when that slice nests another slot's slice);
  - one non-lazy unmount of every host view of the slot's worktrees-image bind (`EBUSY` refuses, with nothing deleted);
  - one privileged `btrfs subvolume delete`.
  There is no pass over other mount namespaces: a private copy there is the accepted residual, and propagation is #2619.
- After the proven delete, exactly this checkout's registration is retired. No removal route runs `git worktree prune`. Branches stay branch-pending (#2406, due 2026-12-14). The unit-proof teardown keeps the slot-state home; every other route retires it by identity.
- Recovery finishes an interrupted teardown, and refuses `checkout-not-proven-deleted` while the slot's storage may still hide the checkout.
- The follow-up that lands with this note:
  - the deletion proof reads this project's own image mount: its configured mount point, as btrfs from a loop device backed by the project's image file, with the direct layout's validate bind checked;
  - an error after a registration's move puts it back, or parks it as `.kept`;
  - the leftover pass never deletes a locked entry.
- Open elsewhere: #2619 (propagation, the reclaim marker, record-first order, the post-delete deleted-list check), #2406 (branches), and Rust parity for the state-home and registration writers (C4). The three follow-ups named in the Notes above have their own issues: #2641 wrkslots-reap-stray-worktrees-repo-wide-prune, #2642 wrkslots-seal-phase-supervised-failure-escapes and #2643 wrkslots-test-b6-unkillable-child-identity-timing.

[opus 5] cl-census, 2026-12-01 (tracked follow-ups from the last cold check of the recover deletion proof, landed through 6d07dffb; NOT yet coded):
- Intermediate components: `_missing_on_mount`, `_plain_absence_unproven` and `_absent_beneath` open each path with `O_NOFOLLOW`, which guards only the LAST component. A symlink planted in an intermediate directory below the control directory is followed; the mount-id check confines the result to the control mount. Follow-up: open one component at a time, or use `openat2(RESOLVE_NO_SYMLINKS)` where the kernel has it.
- The fenced-generation target match: the refusal for a bind record that targets the slot compares the target with this generation's fenced path and the canonical path EXACTLY. `_worktrees_bind_slot` accepts any generation's fenced sibling by pattern. Check whether a record can target a fenced sibling of another generation; if it can, match the fenced pattern there too.
- Tests still to add for exit 4's ancestor walk: a missing parent more than one level deep (a multi-level walk), a slot path outside the control directory (refuses), and a missing control directory (refuses).
