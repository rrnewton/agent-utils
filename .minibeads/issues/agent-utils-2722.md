---
title: 'vibe-talk-summaries-health-live-push: summaries-health changes reach the page only on a re-read, and the banner outlives a recovery'
status: open
priority: 2
issue_type: feature
assignee: mu-summhealth
labels:
- vibe-talk
- summaries
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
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
