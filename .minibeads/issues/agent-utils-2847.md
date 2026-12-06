---
title: 'held-gates-dated-answer: a warm copy answers dated with its doubt named, never by waiting upstream'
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
