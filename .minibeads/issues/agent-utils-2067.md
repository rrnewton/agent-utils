---
title: 'wrkslots-eden-finish-shared-store: Eden finish accounting counts every draft in a shared backing repo'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-21T13:05:00-05:00
updated_at: 2026-11-21T13:05:00-05:00
---

# Description

A consumer reports that finishing an Eden slot whose checkout shares one backing repository with many other checkouts refuses with "has unaccounted commits: accounting landed=0 open=27 unaccounted=850". The 850 are Sapling drafts made by other checkouts of the same backing store. The Eden finish accounting added for #1702 asks for every `draft()` commit in the store rather than the slot's own, so every finish of a shared-store Eden slot refuses.

# Design

Scope the accounting to the slot: the drafts reachable from the slot's own working-copy parent and bookmarks, plus drafts the slot created (recorded or provable), and never other checkouts' drafts in the shared store. Keep #1702's protection: a slot's own unpushed drafts must still block finish.

# Acceptance Criteria

- A slot sharing a backing store with other checkouts that hold drafts finishes when its own work is accounted for.
- The slot's own unaccounted drafts still refuse finish.
- Deterministic tests with a fake Sapling runner; edition parity where a Rust edition exists.

# Notes

Filed by the coordinator so the issue link resolves on main; the owning lane refines this file as it works.

[mu-edenacct] Diagnosis and fix. Two automatic paths could produce the 850 on main: (1) `eden.classify_drafts` with `own_nodes=None` ran `sl log -r 'draft()'` store-wide (the #1702 reading, reached by slot-less accounting callers); (2) `_eden_scoped_draft_nodes` expanded `sl journal` entries through successors and unioned them into the slot's ledger — on an Eden mount the journal is store-wide (consumer-reported, recorded in the #1925 issue file), so foreign drafts entered the ledger permanently. Fix: the default classification scopes to the mount's own stack (`draft() & ::.`), and finish accounting attributes only ledger nodes wrkslots recorded from that stack at create/heartbeat/write-handoff/finish captures, closed under `successors()` at classify time. Obsolete (superseded) nodes are replaced by their successors and never count separately; hidden own drafts and live non-ancestor recorded drafts still refuse. No new persisted field, file, or event kind; the ledger format is unchanged.

Residual and why it is safe: a stack built and abandoned wholly between touchpoints, with the working copy never returning to it, is not in the ledger; finish instead refuses on it as an unjudged candidate (slot identity, at or after slot creation, hidden included) until `capture-drafts` judges it, so nothing passes silently. Missing a candidate loses accounting, not commits: removing an Eden slot never deletes commits from the shared backing store. The removal path is `eden.remove_sequence` in `py/wrkslots/eden.py` (`eden remove -y <mount>` plus stopping the slot's own daemon unit) followed by slot-directory/subvolume deletion in `_remove_slot_directory` in `py/wrkslots/cli.py`, which explicitly refuses to remove the in-image Eden backing root or anything inside it. No Eden code path runs `sl strip`, `sl hide`, `sl prune`, or any store garbage collection; the only Sapling mutations are clone and the salvage `bundle`/`export` reads. A repo-wide grep for those verbs over the Eden modules confirms this at the gated revision.

[mu-edenacct] Cold-review follow-up. Polluted ledgers (foreign nodes recorded by the old journal expansion) are cleaned by a re-judging `capture-drafts --rebuild`: recorded nodes the operator does not re-include leave the own set as audit-recorded disowns, and an explicitly named recorded hidden node is disownable; attribution only, the store commit is never touched, and the ledger format is unchanged so existing slots use it as-is. The unreadable-ledger rebuild no longer reads the journal at all. Busy-store measure (deterministic fake, 21 checkouts x 5 drafts under one identity): a finish lists 105 foreign same-identity candidates plus the slot's own moved-off draft once; one shown listing with `--none-of-these-are-mine` (plus `--include` for the slot's own) bulk-disowns all 105, each recorded per node, and later finishes list only drafts created since. The shared-bookmark-as-open question is filed separately as #2072.
