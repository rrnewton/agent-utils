---
title: 'vibe-talk-older-pending-client: older threads wait on their walk, every read is timed, and no read holds the stream'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-10T12:00:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Provisional, au030 block: the number is from a reserved block and is not yet confirmed upstream.

Found by the #2843 decoupling re-audit. The thread list dropped a pending or backed-off step back, so its button went idle, the picker stopped silently, and the walk-end event was discarded. Several reads had no timeout at all, so a hung socket held their controls for good. Coming back to a hidden page resumed the stream only after its reads, a cold reopen waited seconds for the stream to attach, and a plain channel's behind read with a copy published nothing, so a dated-empty channel could sit empty until the next poll.

# Design

The list mirrors the column's pending state rather than inventing a second protocol: the exact empty, same-cursor predicate, pending kept fetching with the event or the shared recheck retaking it, an event that beats the answer remembered, backed off said as a retryable failure, both handlers offered every older event, and the picker stopping without turning or claiming failure. A consumptive kept page may make a retake re-pend; that is the same branch again.

One read timeout lives with the requests core and is handed to views that may not name it. The timeout combiner takes a caller signal separately from a read holder: Stop reaches the wire at once, a timeout aborts only its own request, and holder preemption and abandoned late answers stand. Timed, in the aborting form: older steps threaded and plain (a timeout holds the step for a tap, never an auto-recheck), the side list and older threads at their one wiring (no blip retry on a timeout), the search route, history prioritize and state, the replies read, Discuss preview and record GETs only (never a model POST; a preview timeout enters the same capped backoff as a pending preview, a first preview still resetting its bound when it lands), and client config with its recheck.

Visibility resumes the stream in the same tick, before the reads. A cold reopen pays its read unconditionally and the dead attach wait, its constant and its tuning band are deleted; the stated price is exactly one cache-priced replay read for a tail mutation or unshown reply, and a poll whose sign-in paid that read does not read beside it. With no saved shell, a non-refused config failure arms the poll itself. No generic dated recheck: nearly every warm answer is dated, and that would recreate a poll storm.

A plain behind page publishes in every case, served ids excluded, then corrections for the served rows. Accepted, by name: the plain client's cursor and more-above, and the order of a published row older than the drawn foot, wait for the next poll, because a first-row re-read races the writer and the burst; a held timeline whose schedule is not due or whose claim is held is likewise bounded by live ingestion plus the poll.

# Acceptance Criteria

- Load-invariant fixture tests, timers expired by hand and routes gated: pending, recheck, backed-off, picker and early-event older threads; hung older steps threaded and plain with scroll held and a late answer dropped; the caller-signal, holder and abandoned forms of the timeout; hung side list with one ask, search, history state and prioritize, replies, Discuss preview and GET-only wiring, and client config with and without a saved shell; a stream frame landing while the visible read hangs; reopen counts exact (one replay read, no attach wait); dated-empty over held-but-uncovered threaded rows. Server: a cold behind page publishes its rows once in order, and a warm one publishes only the new row and corrects a served edit.
- Typecheck, the touched page and module suites, the focused server suite and clippy clean.

# Notes

Implemented as designed, uncommitted at the time of writing. The walk back behind held rows already recorded pending from the previous bundle and was verified, not redone; an event beating that walk's answer still recovers by its recheck. Residuals: a seed step with no cursor has nothing to hold a timeout by and stands as before; an async picker failure after the picker stopped is said on the side list, not as a picker retry; a full picker page does not auto-turn on the retake; the Discuss timeout shares the pending cap, so each attempt may also spend the read bound; no browser pixel test.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `f529791462`, with `47084f3dd9` beside it. Older
threads consume pending by event and recheck, so the button doesn't go
idle and the picker stops without turning or claiming failure. Older,
side, search, history, replies, Discuss GET and client-config reads share
one bound with Stop preserved, visibility resumes the stream before the
reads, and a cold reopen pays its read unconditionally instead of waiting
for attach, at the stated price of one cache-priced replay read where the
tail carries one. A plain behind page publishes what it brought in every
case. The lane's own gate clause was satisfied afterwards rather than in
it: full `voice_page` runs, a clean typecheck and page build, clippy with
warnings denied, and an async gate that ran the server suite all stand in
later commits.
