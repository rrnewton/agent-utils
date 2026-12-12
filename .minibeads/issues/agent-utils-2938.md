---
title: 'tick-hub-timeout-partial-evidence: a timed-out capture gate keeps its complete records and loses only the truncated tail'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-08T14:05:00+00:00
updated_at: 2026-12-08T14:05:00+00:00
---

# Description

A `capture: true` gate that publishes complete `key=value` records and then times out currently loses all of them: both runners return empty stdout on timeout, so the engine can only report the execution error. An operator gets no evidence from the work that finished, and a long gate is repeated with nothing to show for the completed part.

Keep only what the gate completely published. A complete record is a newline-terminated `key=value` stdout line; blank and `#` lines are ignored, a non-`key=value` line is not a record, and duplicate keys are preserved in order. On timeout each runner retains stdout up to the last newline only and discards any trailing partial line, still with `ok=False` and the timed-out error. Launch and OS errors keep empty stdout, and `capture: false` yields no partial records.

Coverage remains incomplete. The engine renders the reminder header, then one counted partial `ACTION:` per complete record, then the existing `ERROR:` and counted `NO-SIGNAL` action. It never renders `CLEAN:`, never consumes cadence, and a quiet dependent of the incomplete gate is unevaluable (`NO_RESULT:`) rather than clean. A truncated-only tail contributes no record.

This v1 uses the existing typed reporting only: no new wire protocol or schema. A versioned producer schema and producer authentication, as contemplated in a consumer design, are explicitly out of scope here; newline termination is the completeness rule.

# Acceptance Criteria

In both editions, a fake incomplete capture result with stdout `finding=alpha\nfinding=beta\nfinding=gamma-truncated` (no trailing newline) emits partial actions for alpha and beta in order, no gamma, then `ERROR:` and `NO-SIGNAL`, no `CLEAN:`, and no cadence stamp. Static literal configured fields are preserved and placeholder-bearing fields are not faked. A real runner producer that prints complete records plus a truncated no-newline tail and then sleeps returns only the complete stdout with `ok=False` at a one-second timeout. Capture-disabled and truncated-only controls emit no partial record, and a quiet dependent does not read clean. Focused Python and Rust tests pass.

Verified on main: code landed in c56ad2931; Rust tick-hub 109 tests, Python engine 53 and probes 10 pass.
