---
title: 'wrkslots-eden-transfer-owner-vcs: ownership commands use the recorded VCS for Eden checkouts'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-28T17:56:22-05:00
updated_at: 2026-11-28T17:56:22-05:00
---

# Description

A validate slot whose record names a dead, expired, unheld owner cannot be transferred to its live successor when the slot has an Eden checkout. `transfer-owner` refuses before ownership is judged because a checkout check invokes Git against the Eden backing repository, which is a Sapling store rather than a Git repository. The same recorded-VCS assumption must be checked in the other ownership commands, `adopt` and `supersede-handoff`, before they are relied on for an Eden slot.

# Design

Ownership commands must dispatch checkout checks by the slot record's recorded `vcs`, never by assuming a Git worktree. For a Git checkout they keep the existing Git evidence. For an Eden checkout they use Sapling evidence in the Eden mount: a clean working copy from `sl status`, and the recorded commit or bookmark still matching the mount, following the same judgement style as Eden finish accounting. No command invokes Git with an Eden backing repository as its working directory or repository argument. `transfer-owner` is fixed first; `adopt` and `supersede-handoff` are audited and either receive the same dispatch or are proven by tests not to invoke Git for an Eden record.

# Acceptance Criteria

- `transfer-owner` for an Eden validate slot with a provably dead owner succeeds for an eligible successor when the Sapling working copy is clean and the recorded Eden revision still matches.
- The same transfer refuses when the Sapling working copy is dirty or when the recorded Eden revision or bookmark has drifted, without invoking Git against the Eden backing repository.
- `adopt` and `supersede-handoff` are covered by tests showing their Eden path, or by a fix giving them the same recorded-VCS dispatch.
- Hermetic Eden-shaped fixtures use fake runners that fail any Git call naming an Eden backing repository; no real Eden mount or external checkout is touched.
- Python and Rust editions are checked; if the Rust edition routes the same checks, it receives the same recorded-VCS dispatch and tests.
- No new persisted record field, file, event kind, or configuration key without a separate coordinator ruling.

# Notes

Consumer-blocking: no new Eden slot ownership transfer can complete for the affected validate-slot shape while this assumes a Git-backed checkout. The owner has a hold in place meanwhile, so no live work is at risk while the fix is prepared.
