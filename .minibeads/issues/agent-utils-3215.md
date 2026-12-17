---
title: 'delivery-latency: a rate-limited channel must not silence the live poller'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- live
created_at: 2026-12-14T12:00:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Provisional, au030 block: the number is from a reserved block and is not yet confirmed upstream.

A thread reply was seen about 80 seconds late on an instance with no push producer and a 120-second live poll. An audit of that day's logs and cache (ids, times and flags only) found the delay was ours, not transport: the reply reached the cache at +79.5 s through a cache-first behind-refresh, the client fetched it 0.12 s later, and a 1.6 s client freeze was the only later risk.

The poller was in an 8 m 26 s loop-wide backoff. Another channel's rate limit asked for 11.6 s more, the unsent refusal counted as a failure, and the loop slept the interval doubled per failure, at the most over all channels (240/480/960 s, capped 1920 s), with hints blocked for the whole wait. That day: live-poll window gaps p50 131.6 s, p90 241.4 s, max 1097.4 s; failure-to-recovery for the audited channel p50 254.0 s, p90 502.5 s, max 1037.6 s; 230 live failures, 11 real provider 429s and 2763 unsent budget refusals. A near-real-time sample of 23 messages had cache lag p50 38.6 s, p90 79.5 s, max 101.7 s (thread replies p50 44.2 s, main p50 13.7 s). A day-wide distribution was unmeasurable: a row's observed time moves when it is offered again, and no per-message line was logged.

Refresh also starved the poller it substitutes for: 12965 of 20737 sent calls (62.5%, 7456 of them thread replies, for 119 messages created that day) against the poller's 4411, and refresh held the whole of each method's ceiling while live work stopped at three quarters.

# Design

- Per-channel due instants in the live poll loop. A rate-limited channel is due one second after the provider's outstanding `Retry-After`, never an exponential multiple of the interval; any other failure keeps the capped doubling for that channel alone. Healthy channels keep the periodic cadence (bulk head reads included), the loop wakes for the earliest of the periodic pass, a due instant and a hint owed a healthy channel, and a hint never shortens its own channel's backoff. A retry or hint moves neither the periodic deadline nor another channel's due instant.
- Budget: refresh stops at three quarters of each method's ceiling and live work may spend the whole, inverting #1715 vibe-talk-refresh-refused-stale-page's reservation on the measured evidence above. The overall rate is unchanged; the serial poller is one read a channel an interval, so the whole ceiling in its hands is a reservation, not a storm. A person's read keeps the whole ceiling and writes are never held.
- Instrumentation: the cache's in-memory arrivals record writes one INFO line on the first offer of a recent message — `lag_ms`, source, kind, home scope, never a channel, an id, text or a name (cache logs carry no ids) — so the push/poll/refresh lag distribution is exact from the log, though no line is tied to a message. It is the first offer this process recorded, so a restart re-offers recent history once.

Not in this change: lowering the 120-second interval, or any push producer. Proposal, in order, once the arrival line has measured the fix: lower `live_poll_seconds` toward 30–45 s against refused/429 counts; consider a bridge live sink, because a person tail never carries other bots and bot messages were most of the audited channel's day; state that bot gap wherever the tail is offered.

# Acceptance Criteria

- Load-invariant paused-clock test: one channel rate-limited twice at a 12 s `Retry-After` is retried at 13 s and 26 s while the other channel is read at every periodic pass; a hint for a healthy channel is read while a neighbour is in backoff, and the existing test still proves a hint cannot shorten a channel's own backoff.
- Budget test: refresh filling a method stops at three quarters, live work then spends the reserved quarter and no more, and a small learned ceiling still leaves live room.
- Arrival test: exactly one INFO line with the fields above on a first offer, none on a re-offer or an old pushed edit, and no channel, id, text or name in it.

# Notes

Follow-ups not done here: cap an owed-thread retry's re-read to the owed threads (refresh volume, the other half of the audit's budget finding); a client drawn/below-fold line for a live arrival, which needs page work and its layout suites; the interval and push proposal in Design. Unverified until a deployment runs it: the arrival line's lag distribution in production, and refresh behaviour at three quarters under a learned ceiling.

Resolution: landed in 42aa49fd94 (vibe-talk 0.5.9), and the budget share was tightened again in d4aceb238f.

Every acceptance clause is in the tree. The live poll loop keeps per-channel due instants, so a rate-limited channel is due one second after the provider's Retry-After while any other failure keeps the capped doubling for that channel alone; healthy channels and their hints keep the cadence, and a hint still can't shorten its own channel's backoff. The paused-clock tests in vibe-talk/src/live.rs prove the exact 13s and 26s retries beside a neighbour read at every periodic pass. Refresh can't take live work's reservation any more — it shipped at three quarters of each method's ceiling as designed, and the push-banner work later cut it to half on fresh measurements, so the current bound is stricter than this issue asked for, with the budget test updated to match. The cache also writes one INFO line on the first offer of a recent message, carrying lag_ms, source, kind and home scope and nothing of the message itself.

Deliberate limits, none of them this issue's scope: the 120-second interval wasn't lowered here, push arrived under the later banner and doctor work, and the follow-ups this issue names — capping an owed-thread retry's re-read, a client drawn/below-fold line for a live arrival, and the interval proposal — still need issues of their own. The production lag distribution also isn't recorded in the tree; the arrival line makes it measurable, but nobody has written the numbers down here.
