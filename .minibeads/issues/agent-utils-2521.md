---
title: 'search-quotes-unfiltered: other channels quotes (All channels) and the Transcripts bucket are not filtered by Links or the author filter, so a chip or the count line can count hits the filter would hide'
status: open
priority: 3
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

`#2507` makes far cards in this channel pass the page's filters (Links, the author filter). Quotes are left out, both from the filtering and from the counts (olderwalks.ts: the filter is applied only where `hit.channel_id === channel`, then `def.source.count()` and `def.source.hits()`):
- the Transcripts bucket's own hits;
- other channels' hits under All channels.

Quotes have no seams, so they cannot grow and there is no rule-370 risk. But a chip or the count line can include hits the filter would hide:
- searching from Transcripts (that bucket is on by default) with Mine counts the assistant's turns;
- All channels with Mine counts other people's messages from other channels in the Main and Threads chips.

# Design

Either filter quotes by the same rule (for the "me" bucket, `bucketFor` ignores the channel), or state in `#2426`/`#2507` that the requirement covers in-channel cards only. The liaison decides.

# Acceptance Criteria

- Under Links or Mine, the chips and the count line count only hits the filter passes, quotes included. Or the exception is recorded and a walk asserts it.
- A walk checks Transcripts with Mine, and All channels with Mine.

# Notes

Numbered by coordb on 2026-11-28 when it approved the `#2507` review findings (F7 -> `#2521`, F12 -> `#2522`), from the cold review of `#2507`'s 8f1c5544. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is the review's finding 7 (counts, minor, or scope).

Related: `#2507`, `#2426`.
