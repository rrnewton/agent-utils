---
title: 'remove-readonly-trees: remove and recover finish a slot holding read-only trees instead of wedging lifecycle operations'
status: open
priority: 1
issue_type: bug
external_ref: gh-289
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-11-15T17:47:04.000000000+00:00
---

# Description

wrkslots remove wedges when a slot contains a read-only tree (directories without owner write, mode 555, for example copied build or source trees). git worktree remove --force deletes the checkout's .git file and registration, then fails deleting the read-only trees; wrkslots recover then refuses ("checkout has no safe .git file to repair"), and while that journal is pending every other removal, hold, handoff, register, and adopt on the host is blocked. The only way out today is by hand: make the trees writable and delete the fenced directory by literal path.

# Design

After the fence and salvage, before deletion, make directories inside the fenced slot owner-writable (bounded walk, never following symlinks out of the fenced path, refusing on mount crossings as in _remove_ownerless_clone_tree); reuse that helper's chmod-retry pattern on the ordinary remove/recover deletion path. Recover must also handle a removal Git already started whose .git file is gone: verify the registration is gone, finish deleting the fenced directory, and complete the journal. A still-undeletable entry refuses naming the slot only, never wedging unrelated slots.

# Acceptance Criteria

- Test: a slot containing a nested mode-555 directory tree removes cleanly.
- Test: an interrupted removal of such a slot (registration and .git file already gone) finishes via recover.
- Test: another slot's lifecycle operation proceeds while the first slot is fenced.

# Notes

[watermelon-full-preview] Filed from GitHub #289 remove-readonly-trees (https://github.com/rrnewton/agent-utils/issues/289) during Request 098 triage. Related: #911 (root-owned entries, ownership rather than mode) and the ownerless-clone tree deletion in py/wrkslots/cli.py.

[spacecraft-preview] 2026-12-14 global-journal audit, leaving #1598 remove-readonly-trees open.
Forward removal (Python, and Rust's agent remove) and Python recovery of the real Git midpoint landed
in f21947d91 (`test_remove_readonly_trees.py`), and the third acceptance line is literally met: that
midpoint test holds slot02 beside slot01's dead fence, and this slice's test holds and unholds it.
The Design line is not met. A still-undeletable fence still wedges most unrelated work, and the audit
found worse than a wedge in two removals. Reproduced before the fix, with slot01 read-only, fenced by
a subprocess that then exited (dead journal actor): ordinary `remove slot02` printed "proceeding
beside the interrupted finish of slot 'slot01'", returned 0, and left slot01 active with its fenced
tree present and no journals at all. `_assert_no_journal(target_slot=...)` (#1700) stepped past the
dead finish, then the ordinary path wrote its own finish to the same `ACTIVE.<machine>.journal`
(`_write_journal` has no identity check) and cleared it on completion. An absent validate row's
`remove --validate-complete` also returned 0 through that journal: `_reconcile_deleted_bind_validate_row`
reached `_write_journal` with no journal gate at all, unlike the dedicated absent-row command.

This slice is the bounded safety fix, not coexistence. `_assert_no_journal(writes_finish_journal=True)`
at every `_cmd_remove_in_scope` gate (pre-lock, prepared commit, locked) refuses a dead finish a
slot-local caller may step past, naming the fenced slot and its exact recover command; a group's own
`allowed` members are unchanged, and a failed create is still stepped past. The absent-row reconcile
now calls `_assert_no_journal(config)` under its locks. Tests pin hold/unhold proceeding, both
removals refusing with the journal bytes and fenced tree unchanged, then recover and the same removal
succeeding.

Exact rules beside a verified dead finish with no seal, from the code (only hold/unhold tested here):
hold, unhold and capture-drafts pass `target_slot`; heartbeat, release and finish go through
`_assert_validate_cleanup_journals_disjoint_from_record`, which without a seal does the same
(heartbeat also steps past a live foreign scoped journal); an owner's retire-absent-row refuses only
a readable journal naming its own slot. Blocked: create (`_classify_create_journal` refuses a dead finish as a
mutation that "cannot coexist", despite its own scoped CREATE journal); register, import-existing,
adopt, adopt-checkout, transfer-owner, supersede-handoff, recover-unbound-owner, read-handoff,
write-handoff, relocate-repository, share-submodules and ttl-teardown (`_assert_no_journal` with no
target); remove-validate-batch (its seal gate likewise, and a single validate-complete removal by
the same classification); the dedicated ownerless and absent-row commands (any other journal); and
now every finish-writing removal. Live, legacy, indeterminate and unreadable journals keep refusing
or reading busy as before, heartbeat's scoped exception apart.

A scoped ordinary journal is therefore not a path change alone. `_validate_journal_shape` accepts a
scoped FINISH only for a grouped member (`x.group`, `x.sealed`, size at least 2, a minimum version)
or a direct completed-validation removal, and Rust's `journal_state.rs` mirrors that refusal.
Recovery excludes only its own journal and grouped siblings, or a seal's paired finishes, before the
same cannot-coexist classification, so two ungrouped finishes at different paths would each strand
the other's recovery. Named remainder: (1) a deliberate scoped ordinary finish shape with its
older-reader and Rust-reader story, path selection for ordinary, grouped, validation and absent
removals, and recovery coexistence judged by liveness, disjointness and seal state, tested with the
second removal interrupted and both slots recovered in either order; (2) each blocked slot-local
caller above decided on its own writes (import-existing writes the ACTIVE journal, so it needs a
scoped journal or keeps refusing); (3) Rust finish recovery, which `recover_main_write.rs` still
refuses as staying with Python, with Rust remove/hold parity (Rust remove refuses any journal, so it
never clobbered one; its hold steps past only a failed create). Whoever ports Rust resume ports the
read-only residue recovery with it.
