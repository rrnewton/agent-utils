---
title: 'understanding-metric-report: the daily page carries what Discuss understood, denominators included'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- measurements
depends_on:
  agent-utils-3447: blocks
created_at: 2026-12-25T13:05:19.596735166+00:00
updated_at: 2026-12-25T13:05:28.776627596+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase nine of #3449 big-picture-glossary-program, last because a report is only worth reading once the record has real days in it. #3447 daily-understanding-metric writes the record and owns the rates in `understanding.rs`; this phase puts the aggregate where the team already looks.

A dedicated dashboard isn't the answer. Nobody would open it beside the daily numbers they already read, and #3246 gate-timing-dashboard already extends the existing tool rather than adding another. Language belongs on that page, with a drill-down for the person who has to fix it, because a rate says there's a problem and the terms say what to define before lunch.

# Design

An understanding section joins the daily measurements report beside gate timing, benchmark performance and test health as those series arrive. `scripts/gate_stats.py` formats the exported aggregate and doesn't recompute rates, redefine denominators, or learn what dangling means, with shared JSON fixtures pinning that boundary in both languages. Only aggregates leave the deployment: counts, rates, denominators, reasons and versions, without channel ids or message text. Whether recurring term names may appear in a private report, or stay behind an authenticated drill-down, is still the owner's decision, and the drill-down should exist either way.

No Daily run means no data, never a zero. The report shows summed seven-day denominators rather than averaged percentages, a visible break when the model or extractor version changes, and the counter-measures on the same page: important unread messages cited, summary output terms, WTF? presses and misses, unanswered definition requests, and the reviewed share. A week where unknowns fall while citations collapse isn't progress.

Targets wait for a baseline. A few weeks of quiet and busy days kept apart come first, and only then does anyone ask whether an alert belongs on dangling rate, recurrence, or neither.

# Acceptance Criteria

- Deterministic records for a quiet day, a busy truncated day, a recurring term that missed the warm-up, one that reached it and still failed, and links that don't all resolve produce the expected section.
- A missing run reads as no data, a version change breaks the series visibly, and no channel id or message text appears in the export.
- Rust and Python agree on the shared fixtures, and the Python side formats without recomputing.
