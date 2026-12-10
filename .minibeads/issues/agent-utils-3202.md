---
title: 'vibe-talk-discuss-preview-cache-only: a truncated thread preview answers held at once, one page behind it'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-10T12:00:00-05:00
updated_at: 2026-12-10T12:00:00-05:00
---

# Description

Provisional, au030 block: the number is from a reserved block and is not yet confirmed upstream.

Found by the #2843 decoupling re-audit. A truncated Discuss thread preview read one older provider page in the request with no route deadline at all (a raw message id is not a served cursor, and its reason was not the older step's), and the panel then recursed immediately and unbounded. A bare older-step reuse would not have fixed it either: an ordinary before page is offered as rows without a listing claim, so the held walk would fall back to the same count and re-walk it.

# Design

A preview Step never calls the timeline in the request. What is held answers at once, and one page is fetched behind it under the view's backward claim with the older walk's backoff and end event, offered as the recap fill's chained listing (the newest page where nothing is held). The preview alone carries fetch_pending, omitted when false; backed off, or nowhere for a page to land, is fetch_blocked; a claim another read holds is pending with no second read. The writer is barriered before the end is said, and a provider error or a page after which the held walk holds no more counts as failure for the backoff. Cache-only channel previews and an explicit Summarize (All) are unchanged in band. The panel draws the held bound usable at once and re-previews on a capped, clock-injected backoff: only the first attempt bumps the generation, a user-edited bound and the saved record stand, and the cap stops saying a summary covers what is held.

Residuals, named: the page is asked before the oldest held row's own id, as the in-band step always asked it, so a provider that issues only its own cursors refuses it and the preview says blocked after one pending answer; a shape that proves no thread listing, and a thread whose oldest held row lies inside the copy's unsettled band, likewise make no held progress and back off. Explicit Summarize is the escape in each case.

# Acceptance Criteria

- Load-invariant tests with the provider held: a truncated thread answers its held 99 pending before release, a repeat starts no second read, released pages grow it durably to 198 then the whole 211, a failure blocks with no new read, and an empty copy is pending at once.
- Client tests: one timed retry at a time on the named schedule, the bound usable at once, an edited bound and the record kept, and the cap stopping with honest words.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing.
