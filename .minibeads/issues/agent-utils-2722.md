---
title: 'vibe-talk-summaries-health-live-push: summaries-health changes reach the page only on a re-read, and the banner outlives a recovery'
status: closed
priority: 2
issue_type: feature
assignee: mu-summhealth
labels:
- vibe-talk
- summaries
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-05T11:05:00-05:00
---

# Description

Summaries-health changes (a class or kind appears or clears) reach the page only when it re-reads. The banner also stays up after a recovery until the next sign-in. The owner asked for push, not polling.

# Design

- The server pushes summaries-health changes on an existing live event.
- The page applies them without a re-read, including clearing the banner on recovery.
- No new polling.

# Acceptance Criteria

- A server test shows the live event is emitted when a health class appears and when it clears.
- A page test applies both, and the banner clears on recovery without a re-read or sign-in.
- No new timer or poll is added.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. A follow-up to #2720; starts after #2720 lands.

Staffed 2026-12-03 with mu-summhealth.

Follow-up recorded 2026-12-05 (delta review d3, NIT 4): a thread-naming change that settles no naming turn (a channel delisted, its worker replaced, the one-hour overdue mark crossed with nothing settling) is not pushed until the next outcome or health read. Pushing then needs a queue-mutation hook with its own dedup care; left for a follow-up. The settled-turn path (a naming success or a pause) does push.

Closed 2026-12-05: landed as b6a3a233952b5c038d53dccde75554723be8a52d on
github/main (owner-priority gate ticket 1796483401250303769-89e51c49, pass,
268 steps). Summaries-health changes are pushed on the existing live streams
as a summaries_health event, produced only by the merged diagnostics report,
deduplicated on overall plus headline class and ordered by a generation
taken before each computation. Every stream carries the current standing at
attach, whatever it is, so a page that was away (or a server that restarted
healthy) clears a stale banner on reattach with no re-read, no sign-in and
no new poll or timer. The page applies the event through the one banner
applier on both the channel stream and the watch-all stream.

Evidence: server tests for the event on appear and clear, the stream-frame
tests (degraded first frame at attach; ok first frame on reattach after a
recovery while detached; cursor before standing on the all-channels
stream), the page restart test (degraded shown, stream dropped, reattach
clears with no client-config re-read), the dynamic loopback evidence, and
61 stills showing degraded arriving and clearing by push.

Follow-ups: a thread-naming change that settles no naming turn is not yet
pushed (recorded above); the stream-ordering comment follow-up from the
delta review (the attach comment overstates the ordering guarantee — one
stale frame can follow in a microsecond race, corrected by the next frame).
