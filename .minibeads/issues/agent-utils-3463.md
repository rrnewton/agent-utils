---
title: 'glossary-reference-classes: labels, direct and deictic references get measured, not guessed'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.495679121+00:00
updated_at: 2026-12-25T17:15:57.495679121+00:00
---

# Description

[galaxy-preview mu-bigprogram] Split from #3452 glossary-resolver-calibration. Acronyms and labels, direct references, deictic references, ambiguous cross-channel definitions and model-proposed dependencies don't exist as extractors today, so none of them is a move. The metric marks them unmeasured, which is honest until precision fixtures exist.

Cross-channel evidence is the clearest current bug in this area: global messages and documents cross channels while the learned row lands in one channel.

# Design

Each class arrives with precision fixtures of its own and a scope policy, and the metric's extractor version moves when candidates change. Ambiguous scope and deictic references shouldn't be claimed until the extractor can tell them from ordinary words at a measured precision.

# Acceptance Criteria

- Fixtures per class, with false positives counted, not just hits.
- The metric reports a class only once its extractor is versioned and measured.
- Cross-channel evidence is scoped or explicitly ranked, never silently local.
