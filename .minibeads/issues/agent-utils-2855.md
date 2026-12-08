---
title: 'full-history-walk: server search must reach the beginning of every channel'
status: open
priority: 0
issue_type: bug
labels: [vibe-talk, cache]
created_at: 2026-12-08T08:25:03-05:00
updated_at: 2026-12-08T08:25:03-05:00
---

# Description

Owner decision (2026-12-06): server-side search must always go back to the start of time, and full backfill is on by default in the owner's deployments. The full-history walk does not reliably get there. From the accepted diagnosis of the live log (2026-10-28 to 2026-12-06): 208 full-history lines = 29 clean completions, 73 gappy completions, 106 resume restarts, 0 coverage-loss restarts, 0 stuck continuations. 105 of the 106 restarts are pre-send "bucket known empty" rate-limit refusals on conversations.history that restart whole cycles. The busiest channel (9,567 held) never completed cleanly in the window; its frontier sat below 2026-11-20 with the oldest held message at 2026-10-14, while about 660 full steps at the live pace of 2/min is roughly 5.5 hours of pure pace against 132 hours observed. Provider holds totalled 4,749, all rate-limited.

Causes ranked by the diagnosis: (1) transient refusals count toward resume and thread attempts and restart cycles; (2) completeness needs one zero-gap cycle and gaps never repair in place; (3) traversal exceeds the 7-day revalidation window under holds, focus serialization, hot/recent preemption and the idle gate; (4) deploy churn amplifies (frontier survives, in-memory due/focus/pace reset); (5) stuck state is invisible (gap causes at debug only). Storage, coverage-loss restarts, stuck continuations and cursor expiry on this provider were ruled out.

# Design

Five fix steps, from the diagnosis. Steps 1 and 5 are the first change; steps 2-4 sequence after.

- Step 1: transient failures wait and never count as attempts. A transient resume failure leaves the failure count unchanged and retries at now plus the larger of RESUME_RETRY (60 s) and the provider's retry-after; a transient thread failure requeues with its attempt count unchanged and retries at now plus the larger of BACKFILL_RETRY (600 s) and retry-after. Only dead-continuation (non-transient) errors restart: CursorExpired at once, other non-transient errors at the existing attempt bound. Provider holds and the budget gate additionally block step selection, so attempts happen only at admit instants.
- Step 2: gaps repair in place (a repair queue for gappy stretches instead of re-walking whole cycles).
- Step 3: completeness derived from coverage rather than one zero-gap cycle.
- Step 4: a progress guarantee across preemption and deploy churn.
- Step 5: stuck state becomes visible. Gap causes log at INFO, one line per gap or cause change; the frontier persists `last_progress_ms` (schema V6, additive, compat unchanged); a shared `stuck_reason` derivation (gaps_open / complete_stale / no_progress at 24 hours) surfaces in cache-stats, the history report count, and the search scope.

# Acceptance Criteria

- Counts-only tests (manual clock, no wall-clock assertions): under scripted rate-limit refusals the full walk reaches the fixture's oldest message with zero restarts and an unchanged cycle start; consecutive failed steps are at least 60 s apart in manual time and fake call counts do not move across held steps.
- A dead continuation restarts exactly once and then completes; classifier unit tests pin which errors count toward attempts.
- A walk held by rate limits for 25 hours of manual time reports stuck_reason no_progress in the derivation, channel history and cache-stats, with cursor and progress frozen; clearing the limits completes with no stuck reason.
- Schema rollback proof: a V6 frontier file opens under the deployed reader, and the deployed writer's literal insert/select succeed against it with position fields intact.
- Live effect stated as numbers: restarts on transient refusals = 0; busy channels complete; stuck state named in cache-stats.

# Notes

Sequencing: #2846 serve-off-upstream-first (full backfill by default) depends on #2855 steps 1-2; #2848 cache-miss-at-once gates after #2855 steps 1-2 in the decoupling sequence (#2843 audit). Related: #595 cache-full-history, #602 history-settings-and-limits, #603 server-side-search. The thread-gap cause split (give-ups vs unproven pages vs same-millisecond boundaries) remains unverified until step 5 logging lands.
