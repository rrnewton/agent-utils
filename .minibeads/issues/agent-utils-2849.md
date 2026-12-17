---
title: 'slackthread-place-cache-first: narrowed channels and placement reads answer from held rows'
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

Found by the #2843 decoupling-invariant audit. Two smaller arms of the same shape: a Slack channel narrowed to one thread (SlackThread shape) has no stale answer (vibe-talk/src/cache/sink.rs:2715-2717), so its reads wait upstream like Discord All did; and place/reply-place reads are not cache-first eligible (vibe-talk/src/cache_first.rs:433-452), waiting 10 s on upstream (0 only while the provider limited lately, vibe-talk/src/ops.rs:2581-2595) before a live reply is placed into its thread.

# Design

For SlackThread, answer from the copy's Main scope (which holds the thread's rows) dated, with the thread record the page carries rebuilt from held facts or said absent; upstream behind. For place/reply-place, answer placement from held rows at once (the copy usually knows the thread; where it does not, keep the row visibly unplaced in Main as today) and let the behind read correct placement by live event, exactly as a cache-first refresh corrects served rows. The reads that exist to ask the provider what the server does not know keep asking — behind the answer.

# Acceptance Criteria

- Load-invariant tests: SlackThread fake with warm copy renders before upstream release (0 upstream completions before first render); an unplaced live reply renders in its thread from held facts with 0 upstream calls, and a contradicting behind read corrects it by event.
- Placement correctness cases from #308 live-reply-in-main stay green.
- No placement answer claims a thread the copy does not support: unsupported stays unplaced and said.

# Notes

From the #2843 audit, V5, paths P7, P11-P12. Lower severity than the Discord All issue; same fix shape, may land together or after.

## Implementation

Arm 1: the three SlackThread early-Nones (stale_timeline, thread_layout_rows, held_below) are removed; the narrowed channel answers dated from its Main scope (the query already resolved Main), layout declining to the empty layout without a held record. Arm 2: Place/ReplyPlace are cache-first eligible; placement support is caller-computed (held record whose root row is among the held rows — a reply-derived stub or a record whose root was deleted does not support) and passed into the pure answers() predicate; the behind read keeps its Place reason with hurry = placing_under_limits at spawn. Warm-unsupported falls through to the upstream path, cold/gated answers the dated miss/gate shape. Tests: narrowed stale/suspect/layout-decline/step-back, supported place with two-step Delete-then-place correction, warm-unsupported upstream shape, cold miss, gated place.

## Residual (2026-12-10 re-audit) and implementation

The support predicate could never support the real client calls: both place and reply-place read Flat, which has no thread root, and a thread whose root was unheld fell through to the fallback wait. A narrowed channel's Flat also had no stale answer. The support gate is deleted: held rows answer dated at once on every shape (a narrowed channel's Flat from its Main scope), cold/gated answers the dated miss, and a placing read always wants a correction behind it — a fresh listing does not suppress it, and a busy claim or a schedule not due arms the existing bounded retry instead of dropping it. On the client, a dated placing answer marks no uncarried unplaced id answered (carried rows still place), and a dated reply-place whose target is absent posts nothing and says the channel is still being read, rather than definitively not among the newest.

## Resolution (2026-12-17 reconciliation)

Closed as landed. `c475984e68` gave narrowed Slack threads a dated answer
from their Main scope, and `dd2112933c` fixed the residual the re-audit
found: the placement support gate is deleted, because both placing calls
read Flat and Flat has no thread root to support them with. Held rows now
answer dated at once on every shape, cold and gated reads answer the dated
miss, and a placing read always wants a correction behind it. On the
client, a dated answer places only what it carries, so nothing claims a
thread the copy doesn't support, and a reply-place whose target is absent
says the channel is still being read. The #308 placement suite stands
unchanged beside the new dated cases.
