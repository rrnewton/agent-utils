---
title: 'wrkslots-transfer-owner-recorded-branch-drift: no supported way to hand a slot to a new owner when its clean checkout moved to another branch than the record names'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
created_at: 2026-11-28T16:27:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

The consumer's coordinator asked on 2026-11-28 for the supported way to hand a slot to a new agent when the slot's checkout is on a different branch from the one in the slot record.

The case: a slot at generation 2, whose recorded owner lane has exited. The record names the superproject checkout's branch as the branch the slot was created on. The previous agent did its work on a second branch it made inside the slot, and both checkouts (superproject and one submodule) are clean on their new branches. The successor ran:

    wrkslots --machine <host> transfer-owner ... (to the successor agent)

and got rc 3:

    REFUSED: checkout <repo> branch changed: expected <slot>/counters-host, found <slot>/diff1
    REMEDY: run 'wrkslots transfer-owner --help', correct the named condition, then rerun 'wrkslots transfer-owner' with the required arguments

`transfer-owner --help` has no option that accepts or records a changed branch. The two routes that exist both lose something:
- restore the recorded branch, then transfer: moves the checkout off the branch with the work (the lead coordinator's workaround was a variant that loses nothing: when the recorded branch is an ancestor of the work branch, check out the recorded branch and `merge --ff-only` the work branch into it, so HEAD and files stay the same, then transfer);
- `remove --archive-drifted-checkouts` and a new slot: costs a rebuild, and requires the old owner proven dead.

A second data point the same day (the consumer, a different slot): `remove --archive-ignored` refused with "checkout <repo> branch changed: expected <old lane branch>, found <successor branch>; preserve it and update the recorded checkout before reclaim", after a successor lane moved the branch inside the same slot. There is no command that "updates the recorded checkout"; the user guide says "Nobody can update the record once the owner is gone" (`common/docs/wrkslots/USER_GUIDE.md`).

The refusal comes from the recorded-branch check in both editions (Python `py/wrkslots/cli.py`, Rust `rs/wrkslotsd/src/transfer_write.rs` and `remove_write.rs`).

# Design

- An explicit, evidence-checked way to re-record a clean checkout's current branch at transfer, for example `transfer-owner --accept-branch REPO=BRANCH` (one per checkout, superproject and submodules named separately).
- It refuses unless: the checkout is clean (no uncommitted, untracked non-ignored or in-progress Git operation); HEAD is on the named branch (not detached); the old recorded branch's commits are contained in the new branch (or are reachable from a remote ref), so nothing the record pointed at is dropped; and the generation matches.
- It records the change as an event (old branch, new branch, HEAD, actor) in the same transaction as the transfer, so salvage, unpushed and remove checks afterwards judge the new branch.
- Reuse the branch-change event that #1574 designs for live lanes, so live-lane re-register and transfer-time re-record are one mechanism with two entry points; same rules in both editions.

# Acceptance Criteria

- Test: a released slot whose clean checkout moved to a branch that contains the recorded branch transfers with `--accept-branch`, and later finishes or removes through the ordinary path on the new branch.
- Test: the option refuses on a dirty checkout, a detached HEAD, a new branch that does not contain the old recorded branch's commits, a wrong generation, and a checkout name that is not in the record.
- Test: without the option, today's refusal text is unchanged.
- Python and Rust editions behave the same (parity test), and the change follows the persisted-field reader-skew rule for older readers.

# Notes

Filed by the lead coordinator on 2026-11-28 from the consumer's request (normal priority, unassigned). Related: #1574 (record an intentional branch change for live lanes; open), #2520 (transfer-owner refuses on an Eden/Sapling-backed slot), #2396/#2397 (strict loaders refused by stale rows).
