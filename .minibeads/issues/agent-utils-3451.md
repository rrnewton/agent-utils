---
title: 'summary-shared-homes: citations and windowing each get one owner, and callers pass policy'
status: closed
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T13:05:03.014806210+00:00
updated_at: 2026-12-25T17:38:49.178905970+00:00
closed_at: 2026-12-25T17:38:49.178905850+00:00
claimed_at: 2026-12-25T16:25:03.506529520+00:00
claimed_until: 2026-12-27T16:25:03.506406154+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase three of #3449 big-picture-glossary-program. The owner settled that any piece which can be shared should be shared, almost obsessively, and this phase finishes two seams the metric slice deliberately left named as residue.

`ops::catchup_fetch` and the pure context builder in `catchup.rs` already own most of windowing, but Daily still filters its period after the fetch, recomputes whether the window was truncated, and drops excess chunks in the caller. Citations have the same shape: `shape_answer`, `validate_cites` and `message_link` are shared, while five callers still build their own cite closure, recompute trusted addresses, and assemble footer links. That last ten percent is where coverage and citation rules drift.

# Design

One window request carries scope, view or thread, an optional period, a message limit and a fill policy, and the fetch returns truncation with its reasons, although it doesn't name the recap bound or page exhaustion, because the old boolean didn't either and naming them would change saved windows. One citation and evidence-packet builder in `catchup.rs` takes the window and named policies (which ids are allowed, whether cache-resolved messages outside the window count, whether an owner citation is dropped or flagged, which view a link opens, and whether the footer lists unread or cited messages), then returns shaped text, cited ids, trusted addresses and footer links together. Covered ids stay with the callers, since they don't follow from a citation: Daily intersects unread with shown, and Update merges.

A caller that needs a new policy adds a named policy at the seam. It doesn't copy the closure a sixth time, and it doesn't re-derive coverage the fetch already returned. Read state doesn't move in this phase: the store and `own_read::settle` already own it, and Daily and Big Picture consume that snapshot while writing none of it.

Some duplication honestly stays. The browser needs its own link encoder, so shared conformance fixtures make the twins agree while the server stays the authority for which addresses are trusted.

# Acceptance Criteria

- Discuss, Daily, WTF? retrieval and staleness checks enter windowing through one request, and no caller filters messages or guesses at coverage.
- Every citation caller uses the packet builder with its own named policy, and a policy matrix covers owner dropped or flagged, in-window or cache-resolved, and unread or cited footers.
- Existing Discuss and Daily outputs stay byte-identical through the extraction where policy hasn't changed, proved by the fixtures rather than asserted.
