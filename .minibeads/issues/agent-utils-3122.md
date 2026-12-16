---
title: 'farmd-self-serve-build: a controlled build can start without operator archaeology'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T18:10:00Z
updated_at: 2026-12-16T18:10:00Z
---

# Description

F3 from a controlled-build friction review, rated 4. That record isn't in
this tree, so this issue carries the finding in full.

A complete recipe owner still needs an operator to find wiring, profile state, bundle inputs, and exact submit settings.

# Acceptance Criteria

- A supported command or doc gives a recipe owner the wiring, the profile state, the bundle inputs, and the exact submit settings for a complete recipe, without opening private config or credentials.
- Anything only the operator can supply is named as the operator's, with what to ask for, rather than left to archaeology.
- A disposable proof worker stays distinct from a standing validate service wherever the settings appear.
