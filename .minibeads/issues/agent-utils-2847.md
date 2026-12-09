---
title: 'held-gates-dated-answer: a warm copy answers dated with its doubt named, never by waiting upstream'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Found by the #2843 decoupling-invariant audit. `stale_timeline` returns None — demoting the read to upstream-first — when serving is off, the channel is unrouted, the provider account is not Verified, the scope is blocked, the shadow view is not Served, or rows empty after partial-text retention (vibe-talk/src/cache/sink.rs:2686-2726). After a restart, verification is pending until first account checks complete, so a warm cache answers nothing while upstream is slow — exactly when the copy matters most — with no client-visible distinction from an empty cache.

# Design

Split the gates by what they protect. Identity/access gates (account mismatch/suspension, access in doubt, erase pending) keep withholding rows, but answer at once with a dated empty page naming the reason class, never an upstream wait. Completeness gates (coverage gaps, suspect rows, partial texts, barrier) answer with what may be handed back, dated no later than the instant known complete, with the doubt named — the existing incompleteness machinery (vibe-talk/src/ops.rs:3756-3820) already builds exactly this page. Partial-text rows stay withheld individually; they no longer empty the whole answer when other rows stand. The proven serve rule (`try_serve`/`decide`) is unchanged: it governs claiming currency, not answering at all.

# Acceptance Criteria

- Load-invariant test: warm copy with verification held pending (fake account check never answers) renders a dated answer (rows or named empty) before any upstream timeline completion; upstream timeline calls before first render: 0.
- A dropped offer / suspect stretch renders the trusted rows dated at the last proven instant, doubt named in the page's words.
- Account-mismatch and blocked-scope cases still hand back no rows of the doubted scope, and say so at once.
- Shadow/serve counting unchanged for proven serves.

# Notes

From the #2843 audit, V3, paths P1-P3, P7-P8. Related: #297 cache-coverage-races (the gates' origin), #1070 cache-account-mismatch-guard (identity gate stays absolute for rows).

## Implementation

Identity/access gates (`GateReason`: Unverified, Mismatched, Suspended, AccessDoubt, ErasePending) answer the dated miss shape at once naming the class, with no rows and no checked/has-threads metadata crossing the gate. Completeness gates answer dated partials with the doubt named through `CopyIncomplete`: suspect stretch (dated at the checked instant), coverage gap or unvouched band row (dated at the proven-to instant), no head, and withheld partial texts; an all-partial page answers dated empty naming the partial text. Unrouted channels, a closed cache, and shape limits keep today's path. A Slack claim that may have left a message out still proves its stretch was listed, so only a coverage hole is a gap doubt. Tests: three gated access tests, suspect/gap/headless dated answers, all-partial dated empty, sink erase-pending gate, withheld-partial doubt; the #2848 unverified upstream-wait test now asserts the dated gated answer.

Resolution (2026-12-09 close pass): `f33700a0f1` — a warm gated copy answers dated with its doubt named, and identity gates withhold rows rather than waiting upstream. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
