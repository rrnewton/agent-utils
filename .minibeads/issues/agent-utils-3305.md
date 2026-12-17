---
title: 'vibe-talk-documents-source-dates: first-committed and last-modified metadata, and the sorts they enable'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
- documents
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-26 15:37 ET, quoted in the Documents design: "Documents that link into git should carry a little more metadata, such as when they were first committed and when they were most recently modified. That enables different sort orders in the documents view. Other sources may or may not have that metadata; pastes do somewhere."

`ai_docs/plans/2026-10-26-documents-view/README.md` designed all of it under "Document metadata and sort orders" and left it in phase 2, where it stayed. Documents itself shipped and has been refined for two months, but `vibe-talk/src/documents.rs` at `d54e275c88` has no first-committed or source-modified fields and none of those sorts, and no issue carries them. #544 was the design and #629 is the stale client container; neither is this.

# Design

The plan already answers the hard questions, so implement it rather than reopening it. Last modified rides in the batched GraphQL query that checks blob ids and costs nothing extra. First committed takes one more request, never changes, and gets fetched once and kept; the API doesn't follow renames, so a moved report shows its move as its creation, and holding clones to do better isn't worth it. Pastes get an optional metadata command printing JSON with whichever of `created`, `modified`, `author`, and `title` it can supply. A field nobody can supply stays empty and the card says nothing rather than guessing.

Sorts follow the plan's table: mention order by default and unchanged, then first linked, last modified, first committed, and last read. Rows without a source date sort by first linked after the dated rows and say "no source date". Nothing is fetched merely to sort, which was the owner's own correction on 2026-10-28, and the row shows the date the sort is by so the order explains itself.

# Acceptance Criteria

- A git document shows when it was first committed and last modified, with authors, and a paste shows whatever its metadata command returns.
- Each sort orders a mixed list as the plan's table states, undated rows included, and sorting alone causes no fetch.
- The default view is byte-for-byte the order it has today, proved by a test rather than by inspection.
