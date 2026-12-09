---
title: 'older-step-no-wait: a step back answers from the copy or pending at once, never after an upstream wait'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-06T12:30:00-05:00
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
