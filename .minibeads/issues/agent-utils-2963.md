---
title: 'vibe-talk-directory-cold-search: the first channel-directory search after the kept listing expires still walks Slack serially for 7.6-10.5 s'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- directory
created_at: 2026-12-09T02:00:00Z
updated_at: 2026-12-09T02:00:00Z
---

# Description

Measured in the 12e205b8b8 deploy's live verification (2026-12-09): a directory search that must walk the listing took 7.6-10.5 s, against a 6.9 s pre-#2949 baseline; the same search warm (kept pages) answers in 0 ms. #2949 halved the page count (200-wide pages), named entries concurrently, and serves kept pages stale while refreshing behind the answer — but a search whose pages are absent or older than the stale bound still pays the whole serial walk on the person's wait: `users.conversations` pages at roughly 1.2 s a call through the shim, plus rate-limit budget waits when the bucket is contended (during the restart re-proving window the walk took the long end of the range). Adding a channel is the moment this search matters most, and it is the add flow's first step.

# Design

Bound the cold walk the way #2949 bounded the rest of the add path: answer from whatever listing is held (raising the stale bound for search answers, with the answer saying it is dated), and let the walk finish behind the answer; where nothing is held at all, answer the pages already walked with the existing truncation/cursor shape while the background refresh completes the listing, so the person sees results in about a second and the rest arrives without another search. The background refresh, its single-flight, and its generation guard from #2949 are the machinery; this issue is the cold case they do not cover. Search semantics stay exact: a bounded answer says it is bounded, and a completed listing answers the same search completely.

# Acceptance Criteria

- With a delayed fake listing (eight pages at 1.2 s), a cold search answers its first results in under 2 s and says the answer is partial/dated; the completed listing then answers the same search in full without the person searching again.
- A search past the keep but inside the stale bound still answers at once from kept pages (the #2949 behaviour, kept).
- No search waits on more than one listing page of upstream time on the person's path.
- Slack call counts per search do not grow against today (the walk still happens once, behind the answer).

# Notes

Filed from the 12e205b8b8 deploy verification (vt-030-deploy-de9921bf). Related: #2949 vibe-talk-channel-add-slow-slack-timeout (200-wide pages, concurrent naming, stale-serve, background warm), #371 channel-search-hash (the kept listing), #2962 vibe-talk-restart-reprove-serve-stale (the restart window that makes the cold walk slowest).
