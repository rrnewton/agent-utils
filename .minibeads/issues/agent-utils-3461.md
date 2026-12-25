---
title: 'glossary-calibration: Daily schedules the feedback loop instead of containing it'
status: in_progress
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.490087795+00:00
updated_at: 2026-12-25T20:16:09.562403222+00:00
claimed_at: 2026-12-25T20:16:09.562403222+00:00
claimed_until: 2026-12-27T20:16:09.562274999+00:00
---

# Description

[galaxy-preview mu-bigprogram] Split from #3452 glossary-resolver-calibration, which bundled a meaning change, a Daily sequencing change, a page contract change, and candidate classes that don't exist yet. The resolver core keeps #3452; this issue carries calibration without the repair pass.

Pending replies, learning, question intent and warm-up assembly sit across daily.rs, http/api.rs and catchup.rs. Warm-up ranking counts substrings, reserved thirds fight closures, and selected learned changes move the fingerprint while unselected ones don't. Closure-whole selection isn't a mechanical move, because a reviewed term can depend on a learned one.

# Design

One calibration module owns pending replies, learning, the question's intent and idempotency, and warm-up assembly that takes known closures whole and returns what it kept and omitted. Daily schedules it and files its receipt. Existing pending behaviour and the manual Ask stay exactly as they are; no new automated request appears here, since hiding and admission come first.

# Acceptance Criteria

- Warm-up fixtures prove closures arrive whole or the term is omitted with a reason, and the fingerprint moves when selection does.
- The two-day learning loop, idempotency and no-retry tests still pass through the real handler.
- Daily's receipt names what calibration spent and what it left unattempted.

## Note from the #3452 cold review

A moved source stops the lookup cache and the metric, and nothing else. `discuss_warmup` still feeds that row to the summarizer, so until warm-up assembly moves here the metric can call a definition ungrounded while the warm-up tells the model what the term means.
