---
title: 'chat-publish-closes-request: an answer published into the request thread still counts unanswered'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-20T05:40:00+00:00
updated_at: 2026-12-20T05:40:00+00:00
---

# Description

The bridge counted sixteen requests unanswered (197–212) that had
been answered by `chat publish` into their own threads. The answers
stand where the owner asked, so health is the only surface that's
wrong — but health is what someone checks to learn whether the owner
still waits, and sixteen false rows teach them to ignore it.

The proof already exists, and only one consumer reads it.
`published_in_thread` asks the publish ledger whether this bridge
recorded a publish into a thread at or after a request's admission,
and the reply-window summary uses it (#2555), because a request
answered that way shouldn't close as silence. The reminder
candidates don't: `reply_reminder_candidates_scoped` settles a burst
only through a later request with `reply_count > 0`, and
`reminder_status` calls a request open while its reply count is zero
and its window hasn't closed. A publish increments no reply count,
so both surfaces keep the request unanswered however plainly the
ledger says otherwise.

# Design

Either shape closes it, and the first is better:

1. **A publish into the request thread closes the request.** When
   `record_publish` lands, settle open requests in that thread
   admitted before it, on the same burst terms reminders already
   use — same channel, and only requests delivered before the
   publish, so a later question keeps every protection. The record
   says a publish answered it rather than pretending a reply was
   captured.
2. **Health names the receipts it can see.** Reminder candidates
   and `unanswered_after_reminder` consult `published_in_thread`
   and drop, or separately label, requests the ledger covers. This
   is weaker: the ledger keeps only its duplicate window, so an old
   publish ages out and the request turns unanswered again.

Whichever lands, a miss in the ledger proves nothing and must read
unknown, exactly as `published_in_thread` documents. Nothing here
should infer an answer from a thread the bridge didn't publish into.

# Acceptance Criteria

- Sixteen requests answered by publish no longer count unanswered in
  health, reminders, or the window summary, and they agree with each
  other.
- A question asked after the publish still reminds on schedule.
- A publish into another thread, or before admission, settles
  nothing.
- An aged-out ledger entry doesn't resurrect a request the first
  shape closed.

# Notes

I surveyed below 3200 before taking #3133: issue files in all
reachable history, commit subjects, and the local slots' worktrees.
#3134 is the TTL driver design beside this one.
