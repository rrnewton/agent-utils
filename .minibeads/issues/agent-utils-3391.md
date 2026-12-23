---
title: 'gate-prune-sync: a prune syncs only the image file systems it freed'
status: open
priority: 1
issue_type: bug
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-23T13:52:00+00:00
updated_at: 2026-12-23T13:52:00+00:00
---

# Description

[galaxy-preview mu-debloat] Gate run `1798030636466608303-fe448939` finished
288 of 289 steps green, and the one red wasn't a wrong result anywhere. In
`test_a_finished_gate_prunes_its_own_targets_and_records_the_bytes`, the
first gate subprocess passed every assertion — prune, trim, ledger bytes,
verdict last — while the second hit the case's fixed 60-second subprocess
timeout with its captured output ending on the "pruned 1 stale unit(s)"
line. The classification checked the base before blaming anything:
`scripts/gate.py`, the test file and both helpers gate.py loads beside
itself were byte-identical between the gated base and the gated tree, the
26 changed paths were somewhere else entirely, and the ledger held no
earlier sighting of the case. Load1 ran at a median of 84 and a maximum of
153 on a 316-thread host, which isn't a saturated machine, though the log
measured load rather than dirty pages and carries no timestamps inside the
subprocess, so it doesn't say where the minute went.

That distinction is what points at the product rather than the budget. The
next thing `prune_targets` does after printing that line is `os.sync()`,
and it does it whenever anything was removed, whatever the target dir sits
on. The sync has a real job (#940 gate-cargo-target-prune): online discard
returns freed blocks as the image's journal commits them, so something has
to commit the frees before the prune reads the host's allocation or the
reading can show no gain at all. But `os.sync()` commits every file system
on the host, so the gate pays for every neighbour's dirty data too, and it
paid in full here for a temporary target dir that isn't on an image and has
no host allocation to read. The log can't separate the sync itself from
spawning the trivial trim command after it, or either from interpreter
startup and admission before them. The sync is still the unbounded part
and it's worth removing on its own terms, but calling it the proven cause
of this sighting would claim more than fe44 measured, and the design below
treats the two halves separately for that reason.

The number is surveyed rather than assumed. Across 2,111 refs and 1,623
distinct trees, issue files in the 3350s and 3380s run through 3390 with
nothing at 3391, no refname carries it, and no commit body in any ref cites
it. If an in-flight claim exists that none of those sources holds, the lane
takes the next absent number instead, and nothing else here moves.

# Design

- The prune decides from the condition that earned the sync, not from a
  clock. It records which target dirs sit on a loop device before it prunes,
  and afterwards it syncs only the loop tops something was actually removed
  from. A resolved `host_allocation` isn't that condition, tempting as it
  is to reuse the reading that already fills `host_bytes_before`: that
  function also answers None for a real image whose backing file was
  attached under a path this mount namespace doesn't hold, or whose size no
  longer matches the device, and such an image still holds its frees in a
  journal that the trim after it wants committed. So the loop question goes
  to sysfs on its own — does the device have a `loop` directory — with
  `host_allocation` sharing that lookup rather than keeping a second copy
  of it. A plain target dir has no image journal and an image nothing went
  from has no frees to commit, so neither drags in a sync. When no image
  was pruned there's no sync at all, which is the case the fe44 test was in
  and the case every gate outside a slot is in.
- Where a sync is earned, it's `syncfs(2)` on an open directory, once per
  file system however many target dirs share it, since a slot's two targets
  are one image and syncing it twice buys nothing. Python doesn't expose
  syncfs, so the helper reaches it through ctypes, and only a loop-mounted
  image gets that far, which makes the platform Linux by construction
  rather than by a check somebody has to keep right. The caller passes the
  device it saw before pruning and the helper compares it against `fstat`
  on the descriptor, so a target dir replaced since can't send the sync to
  whatever file system now stands there; the open also takes `O_DIRECTORY`,
  since the same flags on a FIFO would block until somebody wrote to it.
- A refusal stays a refusal. A file system that won't open or won't sync is
  named in the prune's output and left.
  The call itself runs once per file system, since a refusal would repeat,
  but each target dir gets its chance to open and match first, because one
  deleted since the prune says nothing about its sibling on the same image. There's no fallback to the host-wide sync, because trading
  a stale number for every neighbour's writeback is the trade this issue
  exists to stop. The refusal does reach the ledger, though, as
  `host_sync_failures` beside `trim_exit`, since `os.sync()` couldn't fail
  and an unsettled `host_bytes_after` shouldn't read exactly like a settled
  one months later. Older rows haven't got the field and older readers
  ignore it.
- Nothing around the sync moves. The order is still sync, then
  `$GATE_TRIM_COMMAND`, then the settled allocation reading, and the trim
  still runs whenever anything was removed, image or not, because the trim
  command is the operator's and the gate doesn't know what file system it
  owns. Two models lose the sync they used to get, and both are deliberate
  rather than overlooked. A FUSE mount isn't a loop device, but its trim's
  `fstrim` talks to the same server that saw the deletions and the prune
  reports no host bytes for it either way. A btrfs worktrees image is the
  bigger one, since it's a storage model this suite actually runs: the
  kernel gives each subvolume an anonymous device number, so the loop image
  underneath never appears in sysfs under it and the loop question answers
  no. Detection through mountinfo is possible, and I don't want it, because
  that superblock is shared by every slot on the host and syncing it would
  charge the neighbours again in exactly the way this issue removes. The
  cost is real and worth stating plainly. That model never produced host
  bytes either, and async discard catches up on its own, but an `fstrim`
  run before the transaction commits may miss the frees the prune just made
  and leave them for the next trim. Device-mapper, overlay uppers and
  partitioned loops have the same blind spot, and no slot model here uses
  them, so they're scope rather than code. The 15-second settled
  poll doesn't change either; it's bounded, it only runs when there's an
  image to read, and this slice doesn't need to relitigate it.
- The case's subprocesses get the 300-second hang backstop the rest of
  `py/tests/` already uses, and that isn't the fix. The condition above is,
  since it removes the unbounded part instead of budgeting around it. What
  the backstop buys is honesty about fe44: nothing in that log identifies
  the stall, nothing in the case asserts latency, and keeping both the
  uncertainty and a tight number would just lose another gate to whichever
  part was really slow. A gate that never answers still fails by name.

# Acceptance Criteria

- In-process cases pin the condition without any clock: a plain target dir
  prunes and trims with no sync of either kind, a loop target whose backing
  file never resolved still syncs and trims while reporting no host bytes,
  a mixed prune syncs exactly the image top it removed something from and
  does it before the trim and
  the settled reading, and a prune that removed nothing syncs and trims
  nothing, and a dry run over a stale image syncs nothing either. The sync
  helper gets its own case for syncing one file system once under two
  names, counting a refusal instead of widening it, and syncing nothing
  when the target dir moved since the prune. A third case runs both
  platform seams for real, since mocks for the loop lookup and `syncfs`
  would otherwise leave the sysfs path and the ctypes signature covered
  only by a hand probe: a bad descriptor exercises the call and its errno
  without syncing anybody, and a fake sysfs root makes the lookup
  answer both ways, since a missing path alone never reaches sysfs.
- The end-to-end case that flaked passes with only its backstop changed, since it's the one that
  proves the trim, the ledger bytes and the verdict's place still hold with
  the sync gone from its path.
- A cold delta review reads the exact commit before it goes anywhere,
  since the first cut's condition couldn't see a btrfs subvolume and the
  packet hadn't said so.
- This rides as its own small slice with its own review. It doesn't join the
  vibe-talk stack it was found under, and no gate credit is claimed from
  focused tests.

# Notes

[galaxy-preview mu-debloat] What this doesn't prove is the part worth
keeping straight. No test here syncs a real loop-mounted image and watches
its allocation fall, because the suite has never had an image fixture for
the prune — #940 gate-cargo-target-prune measured that by hand on a live
slot, 4 GiB back within ten seconds and about half of it 0.3 seconds after
a sync. This change keeps that mechanism for the private loop images the
measurement was about, drops it where there was nothing to measure, and
drops it for the shared btrfs superblock too, where keeping it would have
kept the neighbours' bill,
so the deciding proof for the image side is still a gate on a real slot
reporting its host allocation, and the deciding proof for the flake is the
case running in gates without a sync on its path.
