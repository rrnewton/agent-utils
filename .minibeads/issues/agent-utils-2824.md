---
title: 'wrkslots-eden-dead-owner-salvage: a stopped owner''s Eden slot with untracked or dirty work has no path to removal'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-05T13:18:02+00:00
updated_at: 2026-12-19T07:30:27+00:00
closed_at: 2026-12-19T07:30:27+00:00
---

# Description

An Eden (Sapling) agent slot whose owner agent is stopped and that holds untracked or dirty files, or unpublished drafts the slot owns, has no path to removal. The motivating case is a stopped owner's Eden checkout left with one untracked file.

`wrkslots remove` refuses whenever `sl status` prints anything, untracked `?` entries included: `_reclaim_preconditions` calls `_assert_eden_checkout_safe` (`py/wrkslots/cli.py`), whose clean-tree check raises "checkout X has uncommitted Sapling changes (? path); preserve them (salvage bundle) before finishing". Eden checkouts are skipped by Git salvage ("salvaged in the Eden remove sequence"), and an Eden-only slot then falls into `_remove_preconditions`, whose draft accounting also refuses unaccounted own drafts. The Sapling salvage inside the Eden remove sequence is therefore unreachable for a dirty tree; even if it ran, `sl diff --git` leaves untracked files out, `sl bundle --all` bundles the whole shared store's drafts, nothing verifies what was saved beyond reading the files' bytes, and no receipt is written. `capture-drafts` only records the draft ledger and never preserves files; the `eden` verb only restarts daemons; `finish --discard-unaccounted` is owner-only and Git-only and refuses Eden drafts.

The Git side already works: remove salvages unpushed commits plus uncommitted and untracked non-ignored files into a read-back-verified bundle (fresh bare clone, exact ref, `fsck`). This issue is about Eden slots only, and about making the Eden path preserve work the same way instead of refusing forever. The user guide currently claims remove "first salvages Sapling work (patch plus draft bundle with read-back ...)"; that claim is wrong for a dirty tree today and is corrected in the same change.

Workarounds that exist today are not salvages: bring up a live successor that moves the file out or commits it as a draft, then account for the draft and remove; or copy the file out by hand outside wrkslots custody and delete it. Own unaccounted drafts still refuse in either case.

# Design

Design first, then code (the liaison, 2026-12-05): a design note covering enumeration, bundling, read-back, receipt, re-check, failure behavior, and fit into the existing remove sequence is reviewed before implementation. The design, in brief:

- Gate: Eden salvage runs only on the coordinator-authorized dead-owner removal path: agent slot, `--coordinator-authorized`, and the admission remove already proves (exact owner generation dead, heartbeat TTL expired, registered liveness `dead` or the attested-stop / never-started substitution). A live owner, including an owner-consented one, gets no Eden salvage; `finish` is unchanged.
- Enumerate: daemon and revision proof from `eden info` cross-checked with the working-copy parent; working-copy entries from `sl status --print0 --copies` plus ignored entries from `sl status --print0 -i`; own drafts from the per-checkout draft ledger scoping and `classify_drafts`, whose unaccounted set is the salvage set. Unjudged drafts still refuse for `capture-drafts` judgement; salvage never auto-judges another checkout's drafts.
- Preserve, never delete: modified, added, untracked, and ignored files are copied byte for byte (symlinks by target, executable bit recorded); removed and missing files are recorded with their parent version's hash; cache-glob paths and unchanged provisioned paths are excluded and counted; `HANDOFF*` entries refuse before anything is copied. Unaccounted drafts are bundled with `sl bundle` against their maximal public ancestors (never `--all`) and exported as per-commit patches.
- Archive and receipt: everything lands under `<archive_root>/wrkslots-salvage/<machine>/<slot>/<generation>/<checkout>-eden-<digest>/` (explicit `--salvage-archive-root` or the control directory default, resolved as Git salvage resolves it), staged, fsynced, verified, then renamed into place. `receipt.json` there lists each file's path and SHA-256, each draft's commit hash, the authorizing coordinator, and the attest note when the basis is attested.
- Read back before removal: every archived file is re-hashed; the bundle is parsed, unbundled into a scratch repository seeded with its public bases, and checked for the exact node set with parents and phases; patches are verified with `sl import --exact` where the chain is importable (merge drafts are covered by the bundle proof and marked as such).
- Clean re-check: removal proceeds only when a fresh enumeration still matches the salvaged manifest exactly (same digest, same source revision), checked in the reclaim preconditions and again immediately before `eden remove`. Any change refuses and names the rerun remedy; the rerun salvages the new state.
- Failure keeps everything: any enumeration, copy, bundle, or verification failure refuses removal, keeps the archive and its receipt (the receipt records the failed check), and deletes nothing. An interrupted removal re-derives the proof from the content-addressed archive and the recorded basis events; a resume after `eden remove` verifies the receipt standalone.
- Reader skew: no new persisted fields in wrkslots state, because an older pinned reader must keep reading the registry. Receipts live in files under the archive root; state events keep their existing kinds and fields; the finish journal gains no keys; Eden proofs are in-memory and re-derived.
- The same change rewrites the user guide's Eden retirement paragraph and the `remove` help so both describe the gated, verified salvage and its refusal cases.

# Acceptance Criteria

- RED on the base, GREEN after: an agent Eden slot with a stopped owner and one untracked file refuses `wrkslots remove` today; after the change, coordinator-authorized remove succeeds, the archive copy's SHA-256 equals the source file's, the receipt lists the path and hash, and the slot is removed with the archive retained.
- A dirty tracked file is preserved with its new bytes, its parent version's hash, and a working-copy patch entry.
- An unaccounted own draft is preserved: the receipt lists its commit hash, and the bundle unbundles in a scratch repository to exactly the recorded nodes. A real-Sapling test covers a hidden draft and a merge draft.
- A salvage that fails its read-back (corrupted bundle or copied file) removes nothing: the slot and mount remain, `eden remove` is never called, and the receipt records the failed check.
- The clean re-check refuses when something appears or changes between salvage and removal, and a rerun salvages the new state and completes.
- A mutation test proves salvage happens before removal: the recorded command order is salvage and verification strictly before `eden remove`, and skipping or moving the salvage makes the test fail.
- Gate cases refuse without archiving: dirty Eden without `--coordinator-authorized`, a live owner, and a validate Eden slot. The attested-stop basis succeeds and the receipt carries the attest note.
- Reader skew: after an Eden salvage removal, every state event keeps its existing kind and field set, the finish journal gains no keys, and the receipt exists only as a file under the archive root.
- The user guide and `remove` help no longer claim unconditional Eden salvage; they describe the gated path and its refusals.
- Existing Eden, finish-accounting, schema-skew, and salvage-recovery tests stay green, with the salvage unit test updated for the scoped bundle and export commands.

# Notes

P1. The Git salvage path is the model: temporary-index capture, verified local bundles with receipts, and a still-matches recheck before deletion. Eden needs the Sapling analogue because its working copy and draft store have no Git index or refs to bundle.

A remove dry-run that previews what salvage would keep is a separate P2 issue and is not part of this change.

Closed on 2026-12-19 because its code has been on main for over a week, not because this stack re-verified it in a running wrkslots. Gated dead-owner salvage with a read-back-verified archive landed as `22d956b50b` with follow-ups, and a half-retired slot finishing came with #3076 eden-validate-remove (`8529124085`). What this issue didn't deliver is just as clear: its design took aggregate lock-hold caps and daemon bounds as inputs and landed neither, so a removal could still hold the locks through slow Sapling and an unbounded daemon. That work moved to #3187 wrkslots-eden-remove-aggregate-timeout, whose stack now implements it, and the interim safety rule lives there alone rather than in three versions here, there and in #2827.

What stayed unproved should stay visible. The evidence is scratch fixtures, stub daemons and real Sapling against repositories the tests built; no real Eden daemon, lazy checkout, site hook or large repository has run through this salvage, and nothing has measured a real removal. A problem a real removal finds is a new issue, not a reason this one should have stayed open as a stale warning nobody could date.
