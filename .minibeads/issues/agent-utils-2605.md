---
title: 'vibe-talk-after-poll-cursor-expired: a few 410s an hour on after polls, cause known, recovery proven clean'
status: closed
priority: 3
issue_type: task
labels:
- vibe-talk
- performance
created_at: 2026-11-30T12:15:00-05:00
updated_at: 2026-11-30T22:45:00-05:00
---

# Description

The live page's timeline polls (read_reason=poll, read_cursor=after) receive a few 410 cursor_expired answers an hour, every hour (3-6 an hour on 2026-11-30, including one thread read), not caused by deploys. The standing perf lane was asked what expires an after cursor, which ordinary page behaviour produces a stale one, and whether the page recovers cleanly; the answers were established read-only from the code plus a local fixture walk, with no live reads.

# Acceptance Criteria

- The cause is named in code: what expires an after cursor, with the limit that bounds it.
- The ordinary page behaviours that produce a stale cursor are named.
- A local fixture walk forces a 410 on an after poll mid-read and proves the recovery: a newest read with no reload, the reading row moving at most 0.5 px, and the mounted rows unchanged (none duplicated, missing or reordered).

# Notes

## Resolution

Diagnosed and proven, and the recovery walk is now a gating browser test. The diagnosis above landed as this issue (d7c477cc), the cache-served recovery line as b852e856, and the walk as 715f5309 (vibe-talk/tests/cursor_expired_browser.py plus dag.d 203, step vibe-talk.check.cursor-expired-recovery-browser). The landed files are identical to the gated ones (the walk is blob af964d23a3aedbddb13b908aa05c397d3b6dd400 and the dag entry d1b8af873a9f9b8e57201ff6b799478148b9b4fe in both the gated 0450c1f98 and the landed 715f5309). Gate evidence: the full gate on 0450c1f98 failed only vibe-talk.check.scroll-stability-browser, whose older-page event wait (30 s wall cap) was starved under three-slot gate contention; it did not overlap the new step, passes 3 of 3 on the gate base and beside the new step, and its solo rerun on 0450c1f98 is green (exclusive-rerun, exit 0). The walk itself ran green repeatedly (130 of 130 rows, reading row moved 0.0 px) at load1 181-224; a run at load1 237 or above is still outstanding, noted rather than claimed. The scroll-stability wall-capped wait is followed up separately (#2639).

Cause. The 410 is ChatError::CursorExpired (vibe-talk/src/http/api.rs). A cursor is a stateless envelope (vibe-talk/src/timeline_forward.rs, v1); the server keeps no cursor registry, so there is no TTL, no ring, and neither a restart nor a cache reset can expire one. The ordinary expiry is the generic catch-up overflow: views the backend does not read forward itself (Flat, the thread list, and any view whose newest page was cache-served) are caught up by generic_since, which scans at most GENERIC_PAGES (3) newest pages of MAX_PAGE (99) entries and must reach below the cursor's floor (its position less a 120-second overlap, seen set capped at 64). More change than 297 entries since the cursor, and the read is refused with "more changed in this view than 3 pages hold; read the newest page again". Rarer paths: a native cursor that no longer fits its view (issued before a channel configuration change), and a Discord bridge answering 400, 405, 410 or 501 to a forward read. Forward reads are never answered from the message cache, so the cache neither expires nor rescues one.

Producers. The page polls every 45 s and a cursor advances only on a successful delta, so the stale-cursor producers are: a stalled poll loop (a read given up on holds its view unpolled while it may still run at the server, so minutes pass between successful polls on a busy host), a hidden or sleeping tab (the poll pauses while hidden and the return read is a delta from the pre-hide cursor), and a posting burst (more than about 297 new entries in one poll interval). Stream resets and view entries read in full by design, so they prevent these refusals rather than cause them. Native Main and Thread cursors on the Slack backend cannot expire by age; the one thread-read 410 fits a cache-served thread page, whose cursor is a generic position.

Recovery, proven. On a cursor refusal the page forgets the cursor and reads the newest page in the same hold (web/src/view/channel/readcore.ts; the same handling in placing.ts and threadlist.ts). A local browser walk (130 invented flat messages, the first armed after poll refused with the server's 410 shape, condition waits only, two runs at load1 236-246) showed the read sequence newest(enter), before(older), before(older), after(poll) refused, newest(poll); the reading row moved 0.0 px, 130 rows stood mounted before and after with an identical row-id list, and there was no navigation, no reload and no page error. No recovery fix is needed. Proposed options for an owner's word, none urgent: count these 410s as a health signal as they are; or raise GENERIC_PAGES so busier views expire less often at the cost of a longer catch-up read; or register the fixture walk as a gating browser test so the recovery contract cannot silently regress.

Recovery cost, from the local app log read in place (2026-11-30): every 410 on an after read is followed by a newest read of the same reason served from the message cache (served_from cache-first in Flat and Thread, cache in Main; 40 of 40 pairs), and no recovery read was served upstream, so a refused poll costs no extra upstream read and raising the generic scan cap is not needed on quota grounds.
