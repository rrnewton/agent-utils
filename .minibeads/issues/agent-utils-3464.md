---
title: 'daily-repair-pass: a summary gets checked against its own terms, once'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.497859171+00:00
updated_at: 2026-12-25T17:15:57.497859171+00:00
---

# Description

[galaxy-preview mu-bigprogram] Split from #3452 glossary-resolver-calibration. Checking the terms a summary itself used and rewriting once touches chunking, section validation, citations, unknown-term reporting and metric timing, so it deserves its own slice after calibration has a receipt to repair from.

# Design

Ground deterministic candidates before summarising where that means something measurable, then check the model's unknown list and the summary's own terms, with one bounded repair pass and no loop. The metric records which pass its numbers describe.

# Acceptance Criteria

- A summary using an undefined label either repairs it or marks it dangling, never loops.
- Citations and section shape survive the repair, proved through the handler.
- Budget exhaustion stays unattempted in the record.
