---
title: 'vibe-talk-first-scroll-to-head-swallowed-during-newest-settle: the first scroll to the head after Newest draws no older ask'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
created_at: 2026-12-01T17:00:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

After the reader jumps to Newest and the newest page settles, their first scroll to the head of the list asks for nothing: no older page is requested, however long they wait there. A second scroll to the same head is answered at once with the older ask (before=<the held window's first row>) and the older page lands. The first scroll is swallowed while the Newest settle is still landing: the event arrives, the settle owns the list's scroll position until it completes, and the older-load the scroll would have armed is never armed. Found by the standing perf lane while measuring scrollback in the far-jump walk (#2592); the walk now scrolls repeatedly as a reader does, which measures around the behaviour without fixing it.

# Acceptance Criteria

- After Newest lands, a reader's first scroll to the head draws the older ask (or the settle remembers the scroll and arms the older load when it completes), with no second scroll needed.
- A browser walk over a multi-page channel proves it: one scroll to the head after Newest, then the older page lands and the reader's place is held.
- The far-jump walk's scroll-nudge loop can then retire back to a single scroll.

# Notes

Probe evidence (local fixture, real Chromium, 2026-12-01, load1 258-283): after Newest stood with 52 rows held (a one-row far island plus the newest window of a 5,000-row channel), one evaluate scroll to scrollTop = 0 sent no timeline read at all over 120 s (only the 45 s polls, read_cursor=newest). A later identical scroll was answered with GET timeline?view=flat&limit=50&before=5150&reason=older and the rows grew 52 to 102 with the reader's place kept. Time series over the first scroll: scrollTop 0 and rows 52 unchanged at every 2 s sample. Where it sits: the channel list's scroll handling against the settle that follows a newest read (settleAfterRead and the anchor/follow machinery in web/src/view/channel/readcore.ts and its scroll listeners); the perf lane observes it from outside the page, so the inside trace - which listener drops or defers the event, and what re-arms the older load on the second scroll - is for the page lanes. Impact is a reader-visible stall at exactly the moment they go looking for older messages: the first flick to the top appears broken, the second works. No fix is attempted in the perf lane; its walk's repeated scrolls are measurement-only.

2026-12-04, about 1:15 to 1:35 PM ET: mu-clientperf ran its far-jump walk on 10493dec5 (test only, with a report-only evicted-Newest stage), one run at load1 207-209. After the far jump, deep scrollback loaded 15 older pages (851 distinct rows seen), while the rows held plateaued at 302 (the 300-row phone budget plus the island). The newest row stayed mounted throughout, and going to Newest from there cost 0 upstream reads, with 302 rows held after. So with today's single loading strategy, scrollback does not evict anything and Newest stays O(1). The same run reported:
- scrollback paint 2,214 ms, the swallowed-first-scroll cadence this issue tracks;
- far jump: 1 search read and 0 jump reads;
- perf budget (816 rows): identical to the standing baseline.
