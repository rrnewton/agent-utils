---
title: 'cursor-refresh-dead-sequence: a provider gap leaves cursor refresh to replay a sequence the provider already refused'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- chat
- slack
- bridge
created_at: 2026-12-20T17:45:27+00:00
updated_at: 2026-12-20T17:45:27+00:00
---

# Description

[galaxy-preview] A quiet channel got two gap warnings from one dead
sequence, and the plugin manufactured the second one itself. The subscription
resumed after a reboot from a sequence that had aged out of the provider's
retention, the bridge committed a time cursor at the far side of that gap,
and reconciliation found nothing missed. Two hours later the cursor-refresh
driver reopened the stream from the same refused sequence, so the provider
overflowed again and the bridge warned the agent and the owner a second time,
over a window that started at the first gap. It won't do it a third time in
the same subscription — the next due check only disables further reopens —
but the subscription has lost its cursor-refresh protection for the rest of
its life, even if a real message later moves it to a fresh sequence.

The mechanism, in `rs/chat-subscription-slack/src/plugin.rs`:

1. Opening from `slack1:seq:<n>` records `floor_sequence = <n>` and
   `advanced_at_millis = now`, with `reopened_at_millis = None`
   (plugin.rs:809-810, 897-911). The tail runs a catch-up from that sequence
   (`cli.rs:176`), and the provider's retention-overflow line becomes a gap
   (`cli.rs:323-335`).
2. `gap()` commits the far side as a `slack1:since:<millis>` time cursor taken
   from the clock, records it as the rescan ledger's `gap_cursor`, and keeps
   the stream running (plugin.rs:1493-1523). It never touches
   `floor_sequence`, `advanced_at_millis` or `reopened_at_millis`, and
   `acknowledge()` doesn't either — it only clears the pending delivery and
   saves the ledger (plugin.rs:3303-3340). The driver therefore still
   believes its cursor is the dead sequence, last moved when the subscription
   opened, although the bridge has committed a `since:` cursor. Repointing the
   bridge to another agent resets none of this, since the running service
   applies a repoint while its chat subscription stays up.
3. With the channel quiet, no sequenced event moves the floor. On the first
   idle wait or heartbeat once the cursor hasn't moved for the refresh
   interval (`DEFAULT_CURSOR_REFRESH` is two hours, plugin.rs:228-229),
   `refresh_cursor()` stamps `reopened_at_millis`, closes the live tail, and
   opens a new one with `Catchup::Sequence(<n>)` (plugin.rs:1365-1420). The
   comment there says reopening loses nothing because the new stream replays
   everything after the committed sequence, but that premise is false here:
   `<n>` is precisely the position the provider already said it can't replay.
   Closing the live tail first also opens a real, if short, coverage seam, so
   the second warning isn't a pure duplicate; the periodic rescan is what
   covers that seam, since it admits the window's messages from channel
   history and the bridge dedupes by message key.
4. The bridge treats each provider gap as its own reconcile, because
   `open_gap_reconcile_locked` (`rs/agentctl/src/chat_runtime/gap_reconcile.rs`)
   keeps the earlier record only when both the proposed cursor and the reasons
   match, and a clock-derived time cursor never repeats. The new record's
   window starts at the last commit before the gap — the first gap batch —
   which is why the warning spanned the two quiet hours, and the notice step
   then told the agent and the owner once each for the new record
   (`chat_service/gap_reconcile.rs:15-68`).

One repeat is all this code can produce, provided the subscription stays up
and the live tail reports no genuinely new gap. Only `StreamRecord::Position`
clears `reopened_at_millis` (plugin.rs:3140-3141), and `PositionProof`
requires the catch-up to print `Fetched N events`, which it prints only when
the read ends normally; a retention overflow writes its own message instead,
and the subscribe response that follows ends the proof with no candidate
(`cli.rs:342-462`). Once the refresh interval has also passed since the
reopen, `refresh_cursor()` sets `cursor_refresh = None`, logs `cursor refresh
stopped: the stream reopened from sequence {floor} proved no position in {n}
minutes`, and returns without opening anything (plugin.rs:1377-1391). The
existing test `a_reopen_that_proves_nothing_stops_further_reopens`
(`tests/plugin.rs`) pins that stopping behaviour for a throttled catch-up; the
overflow gap is the case nobody wrote down, although the stamp's lifecycle
doesn't depend on which failure failed to prove a position. The lasting harm
is the stamp itself: a real sequenced event commits its own sequence and
resets `advanced_at_millis` (plugin.rs:3211-3219) without clearing
`reopened_at_millis`, so two quiet hours after that event the driver disables
refresh instead of reopening from the fresh sequence. The live tail keeps
delivering either way, but a sequence cursor that then sits still for most of
the provider's roughly eight-hour retention can overflow at a later restart
and earn one more legitimate gap warning.

The safe action for a live bridge in this state is no action at all. Nothing
needs doing before the next refresh check comes due — no restart, no state
edit, no alarm snooze, no test message to move the cursor — because that
check only writes the diagnostics line above. At the next convenient
maintenance point the bridge's owner should let an ordinary restart or
reconnect restore the protection. A fresh subscription from the `since:`
cursor has no floor, so the stale reopen can't recur, and because that cursor
equals the ledger's `gap_cursor` the rescan still admits messages back to the
ledger's start, which keeps the gap window covered across the restart
(plugin.rs:840-861). It stays on the time cursor until the next real event,
after which refresh is properly armed again.

There's deliberately no supported command that converts the time cursor to a
proven sequence, and none belongs in this fix. A time cursor resumes as a
`--since=` catch-up with `floor_sequence = None` (plugin.rs:812-815),
`PositionProof::new` proves nothing unless the catch-up is an explicit
sequence catch-up (`cli.rs:392-404`), and the driver refuses to convert a time
cursor even if a position somehow arrived (plugin.rs:3143-3147). The gap
operator commands don't apply either: `chat retry-checkpoint-gap` and
`retry-boundary-gap` require an unresolved halting gap and a stopped runner,
whereas this provider gap was admitted resolved; `chat accept-checkpoint-boundary`
needs a boundary mismatch that doesn't exist; and `chat alarm ack`/`snooze`
silence only the held-requests episode, since the gap notice is posted on a
separate path that never reads the silence record. Hand-editing the checkpoint
to a sequence is actively harmful, because a resume cursor the rescan ledger
doesn't recognise resets `tracking_since_micros` to now, after which the
rescan won't rescue anything created before the edit (plugin.rs:950-985), and
there's no proven current sequence to write in any case.

# Design

Keep `floor_sequence` for what it's good at — skipping replays at or before it
and catching an event behind a proven position — and stop using it alone as
permission to reopen. `refresh_cursor()` should reopen only when the current
durable cursor is that sequence, which `Cursor::decode(self.last_cursor)`
answers directly and which already strips a rescan rescue suffix back to its
base cursor (plugin.rs:626-633). After a gap commits a `since:` cursor that
check fails, so the driver never replays the dead position. Two stamp fixes
belong in the same change: a sequenced event that advances the floor should
clear `reopened_at_millis`, since the new floor has never been reopened from,
and a gap should clear it as well so a later event starts clean.

Suppressing duplicate-looking gap warnings in the bridge is the wrong layer,
and real gap detection shouldn't move at all under this fix. The reason string
for a retention overflow is constant and the window derives from the previous
commit, so any dedupe keyed on reason, window or recency would also swallow a
genuinely new gap that happens to share the cause — including the real seam a
refresh reopen creates. Overflow lines, `GAP` records and the
event-behind-a-proof check should all go on reporting exactly as they do
today, because gap detection here is honest; the defect is only that the
plugin manufactured a second gap out of a position it already knew was dead.

# Acceptance Criteria

- Regression for the manufactured gap: open from `slack1:seq:500` with a short
  `cursor_refresh_seconds`, answer the catch-up with a retention-overflow
  line, commit the `since:` gap, then advance the clock past the interval and
  assert that only one stream was ever opened and no second gap was offered.
- Companion regression for the protection coming back: deliver a live
  sequenced event after that gap, go quiet for the refresh interval, and
  assert that the stream reopens from that event's sequence rather than
  staying disabled for the subscription's life.
- A genuinely new gap still warns: in that same subscription, after the
  overflow gap has committed its `since:` cursor, a fresh `GAP` record on the
  live tail offers its own gap with its own cursor, so the fix suppresses only
  the manufactured replay and never dedupes a real loss that happens to share
  its cause. A fresh overflow on a later catch-up and an event behind a proven
  position likewise still each report a gap, and
  `a_reopen_that_proves_nothing_stops_further_reopens` still passes.

# Notes

The running snapshot was `7df0d1700d3d` (agentctl 0.41.1,
`chat-subscription-slack` 0.1.2), and current main at `137b14e4b5f0` carries
the same plugin: diffing the two shows no change to
`rs/chat-subscription-slack/src/` or to the gap, alarm and CLI files named
above, so an upgrade alone won't fix this. The two older changes that interact
are the quiet-cursor refresh from #399 slack-quiet-cursor and the provider gap
committing at its far side instead of halting, from #2440
chat-bridge-never-halt (D5/D6). This issue comes from reading code against the
reported sequence of warnings; nobody probed or restarted the live bridge or
changed a cursor to write it, and a genuinely new `GAP` record or a reconnect
during such an episode would change the timing without changing the defect.

I picked 3248 after surveying issue files across every ref (1,542 refs, 1,325
unique tips) and every slot and nested worktree on disk, plus branch names,
issue and comment bodies across all history, and commit bodies: 3241-3247 are
taken on unlanded branches, nothing mentions 3248 as an issue, and 3300-3349
is a reserved block for another team, so 3248 is the next free number outside
it.
