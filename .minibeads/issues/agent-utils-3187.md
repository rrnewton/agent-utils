---
title: 'wrkslots-eden-remove-aggregate-timeout: Eden removal enumerates the whole manifest for changed files and has no aggregate bound under the registry locks'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-18T23:18:13+00:00
updated_at: 2026-12-18T23:25:31+00:00
---

# Description

[galaxy-preview] An Eden (Sapling) agent removal on a very large lazy checkout hit two related walls in practice: a site `pre-manifest` hook refused `sl manifest`, and a clean, released removal ran past an external 600-second timeout, leaving the slot released, `journals: []`, and the checkout present. Neither wall is an operator mistake. Verified against `origin/main` `1e74dea93225` (2026-12-18), which already contains #2824 wrkslots-eden-dead-owner-salvage (`22d956b50b` and follow-ups) and #3076 eden-validate-remove (`8529124085`, the journaled `removing` intent). Dead-owner salvage and the journal-clearing defect are therefore not what this issue asks for; the enumeration cost and the missing aggregate bound are.

## The manifest call is wrkslots'

`_enumerate_eden_manifest` (`py/wrkslots/cli.py`) runs `sl -R <mount> manifest --debug -r <source_revision>` with no path argument whenever `sl status` reports any modified, removed, or missing (`M`/`R`/`!`) entry. It needs only the parent filenode of those changed paths, but `sl manifest` is deprecated and, by its own help text, "lists all files and can be slow in large repositories," and `eden.parse_manifest_debug` then builds a dictionary for the whole revision. A site `pre-manifest` hook refuses the command outright, so salvage of a dirty tracked file cannot even enumerate, however few files changed. Disabling the site hook with `--config hooks.pre-manifest=` isn't the fix: the call itself doesn't belong in removal.

The enumeration also repeats. A clean agent removal enumerates lock-free in `_eden_salvage_before_locks`, again lock-free in `_removal_salvage` while preparing (no salvage proof exists for a clean checkout), then under the registry locks in `_reclaim_preconditions`, and once more under the locks immediately before `eden remove`: four full enumerations, two of them locked. A salvaged checkout skips the preparing enumeration, because its proof already exists, but it takes `_assert_eden_salvage_current` at both locked points, which re-enumerates in full and re-verifies the archive (in full at the second point). Recovery enumerates lock-free in `_recover_eden_salvage_before_locks` and again under the locks in `_recover_eden_salvage_proofs`. Each enumeration runs `eden info`, two `sl status` calls (copies, then ignored), the manifest call above when a tracked entry changed, ledger capture plus the unjudged-candidate census, `classify_drafts` (successors per ledger node, `last(public(), 1000)` with full descriptions, then description/phase/author calls per draft node), draft parents and bundle nodes when drafts exist, and `sl diff --git`.

## No aggregate bound, and the daemon calls have none at all

#2827 wrkslots-eden-remove-salvage-holds-global-locks capped each Sapling call at 120 seconds, with commit cloud and prefetch off, and salvage itself now runs before the locks. Nothing caps the sum. Five slow-but-successful calls already pass 600 seconds, and none has to time out individually. On-demand lazy fetches still aren't disabled; the per-call bound is what catches them.

The Eden daemon calls under the locks aren't bounded at all. `_eden_runner` defaults `timeout=None`, and the locked sequence calls it that way for `eden list`, `eden redirect list`, and `eden du --json`, while `eden.remove_sequence` uses the same runner for `eden remove -y`, `eden stop`, the daemon-unit `systemctl` stop/disable/is-active calls, and the final `list` and `du`. `_eden_not_mounted` and `_eden_checkout_gone` list through it too. A tolerated `eden du` failure is fine; a hang holds the locks. #2827's notes say this plainly and assign aggregate lock-hold caps and daemon bounds to #2824 as design inputs, but the #2824 implementation didn't land them, and both issues still read open.

Eden gets neither escape the Git path has. `_begin_finish` defers deletion out of the locks only when the record isn't Eden, so the whole Eden sequence runs inline inside the mutation locks. The remove item deadline doesn't help either, because these calls go through plain `subprocess.run` rather than `_run_within_item_budget`, and the Eden branch returns before `_item_seconds_left("the path fence")`.

## What `journals: []` proves now

Less than it used to, in a good way, but still not "nothing happened." Since #3076 the sequence journals `removing` before `eden remove`, and a `Refusal` no longer clears a journal that names a removing checkout, so a failure after Eden took the checkout stays recoverable. An empty journal list on current code means the removal stopped before that write — during lock-free enumeration or salvage, during the locked reclaim or recheck, or at a refusal in the redirect or peer-unmount probes before the intent write, which still clears a `prepared` journal with nothing removing — or that an older wrkslots ran. Ledger recapture and registry events may already have been written either way. `recover` has nothing to resume without a journal, and an agent checkout that Eden already removed, with no journaled `removing` intent, still can't finish on a retry (only a validate slot, or an agent checkout the journal names, can).

# Design

Three pieces, in the order that makes the worst case safe first:

1. **Stop enumerating the revision.** Parent versions come from a path-scoped read of just the `M`/`R`/`!` entries — for example archiving each parent version's content with `sl cat -r <rev> <path>` and hashing it, which preserves more than a filenode does, or another scoped Sapling call the lane proves returns the filenode without listing the tree. The lane should check what a scoped read can actually return on a scratch repo first: `sl files -v` gives size, and its template gives paths, not filenodes. Receipt fields may change shape only while older readers keep reading them, or with the skew rule the salvage design already follows.
2. **Give the removal one aggregate budget.** Every Sapling and Eden call draws it down, with process-group termination, and the removal refuses by name before the destructive step when the budget is spent. The budget covers the lock-free enumeration too, since a caller-side timeout killing the command is how this was found, but the locked hold gets its own, tighter cap.
3. **Move the slow proof work out of the locks.** Status, draft accounting, and the redirect/du probes run lock-free, and the locked phase rechecks a cheap fingerprint, the way prepared Git removal already works. Batching the per-node `sl log` calls and narrowing the public-history description read would cut the usual case a lot, but they're optimizations beside the bound, not substitutes for it.

Dirty, moved, and unaccounted work still needs Sapling, and this issue doesn't try to remove that: only Sapling separates untracked from ignored and knows about missing files and copies, and only `sl log` revsets can say whether ledger nodes were rewritten, are hidden, landed, or have unjudged successors in the shared store. `finish --discard-unaccounted` stays Git-only.

# Acceptance Criteria

Validation runs only on scratch Eden fixtures and scratch registries, never on a real slot, and no test waits in real time — inject the clock or the budget.

- A recording stub runner proves the argv set for a dirty tracked file, a removed file, and a missing file: no `manifest`, no unscoped `files`, no `bundle --all`, and every `sl` call carries the offline configuration. The receipt still records the parent version of each such path, and a read-back verifies it.
- Slow stubs that each succeed inside 120 seconds prove the aggregate bound refuses by name before `eden remove`, with the slot, mount, and lock hold all bounded.
- A hanging `eden du`, and separately a hanging `eden remove`, each refuse by name instead of holding the locks; the second keeps its journal with `removing` named.
- A failure injected after a successful `eden remove` still leaves the journal in place, and `wrkslots recover` finishes the removal from it (#3076's guarantee, kept under the new bounds).
- Dirty, moved-head, unjudged-candidate, and unaccounted-draft fixtures still salvage or refuse exactly as #2824 specifies, and a clean fixture at its recorded head still removes end to end.
- Existing Eden, Eden-salvage, finish-accounting, recovery, and schema-skew tests stay green, since older readers must keep reading whatever receipt and journal fields this writes.

# Notes

P1. #2824 wrkslots-eden-dead-owner-salvage and #2827 wrkslots-eden-remove-salvage-holds-global-locks both still read open although their code landed, so neither should be cited as verified in a running wrkslots; closing or restating them is worth doing beside this work, with the aggregate and daemon bounds named as what moved here.

Until this lands and is verified in the running wrkslots, the interim rule stands: don't remove or retire real Eden slots on a host where Sapling or the daemon can be slow, don't raise the caller timeout and retry blind, and keep the slots exactly as they are. Hand removal, `eden remove` by hand, and editing journals or registry state aren't supported substitutes.

This issue first landed as #3328 (`6ca1d97dcf`, corrected in `85f4d24ada`), inside the 3300-3349 block #3300 au030-directive-bookkeeping-block reserves, so it moved here in a follow-up rename rather than a history rewrite. I surveyed below 3200 first: issue and comment files at every one of 1,306 ref tips (745 distinct trees) and in all reachable history, 253 registered worktrees plus the slots and their nested worktrees, ref names, every commit body, the contents of those issue trees and worktree heads, and coordinator scratch prose. #3174 is reserved in prose for single-disk-steward and #3193 is taken in flight, while #3187 appeared nowhere.
