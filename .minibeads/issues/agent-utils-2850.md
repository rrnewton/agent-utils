---
title: 'older-step-no-wait: a step back answers from the copy or pending at once, never after an upstream wait'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Found by the #2843 decoupling-invariant audit. A step back the copy cannot prove waits 1.5 s on the one upstream walk before answering an empty/pending page (vibe-talk/src/ops.rs:1965-1970 OLDER_WAIT, :2149 timeout), and a jump to an unheld message pays that bound per walk step (vibe-talk/web/src/view/channel/readcore.ts:2225 growAround). Bounded and honest, but still an upstream wait on the critical path, contrary to the prime directive.

# Design

Answer every step back at once: the proven or covered-suffix rows where the copy has them (already so, ops.rs:3812), otherwise the pending page immediately, with the walk behind it and its result published by the existing `older` stream event. The 1.5 s wait exists so a healthy provider's step lands in the same answer; trade it away: the event + re-read already deliver the rows, and the control already says the step is under way. Keep one walk per view, its refusal backoff, and the landed keeping.

# Acceptance Criteria

- Load-invariant test: unproven step with the walk's upstream read never released answers pending before walk completion (order assertion); after release + event, rows render with exactly one re-read.
- A jump across several unheld steps issues no upstream-waiting answer: each step's answer precedes its walk's completion (counts/order only).
- Proven steps unchanged; walk refusal/backoff behaviour unchanged (#2264 cases green).

# Notes

From the #2843 audit, V6, paths P19-P20. Mildest violation; sequenced after the unbounded ones.

## Implementation

older_step no longer waits: the OLDER_WAIT timeout and the walk's oneshot are deleted. Every walk end is delivered unconditionally — Page kept under OLDER_KEPT for the walk's own cursor, one publish_older_ends over [own] ∪ waiting, claim released — so a walk completing before anything could drop a receiver still lands its page and event. The first step answers Pending at once like every repeat (source word cache-older-pending). Server reads keep their in-band provider walk (Relisted arm retained there). Tests: healthy-walk discriminator (Pending first on a healthy provider, one own-cursor event, kept re-read, one walk; red on main), jump per-step, held-walk order kept; two existing tests updated to the pending→event→re-read shape.

## Residual (2026-12-10 re-audit) and implementation

Only the literal older reason got the pending machinery; a search walk's older steps walked the provider inline, unbounded at the route. Reason=search (and an untagged HTTP timeline step) now shares the one walk, landed page, backoff and older event exactly; the server's own tool, Discuss and internal walks stay in-band. On the client, a pending search step burns no page budget and does not end the walk as done in either the column walk or the cards/replies walk: it resumes by the older event or recheck where that plumbing exists and by a bounded injected-clock recheck where it does not, and a backed-off step is failed, not done.

## Resolution (2026-12-17 reconciliation)

Closed as landed. `230eec408d` deleted the 1.5 s wait and the walk's
oneshot, so every step back answers proven rows, held rows, or pending at
once, and the walk's result arrives by the `older` event with its page
kept under the walk's own cursor. `dd2112933c` brought search and untagged
HTTP steps onto the same one-walk machinery, which the first landing had
left walking the provider inline. Refusal backoff and one walk per view
are unchanged, and #3235 has since made held-but-unproven rows answer
instead of pending where the copy has them.
