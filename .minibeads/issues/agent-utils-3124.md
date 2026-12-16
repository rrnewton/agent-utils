---
title: 'farmd-submitter-role: submitter and operator authority have one clear boundary'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T18:10:00Z
updated_at: 2026-12-16T18:10:00Z
---

# Description

F5 from a controlled-build friction review, rated 3. That record isn't in
this tree, so this issue carries the finding in full.

Token minting, profile seeding, image presence, and veto changes belong to the operator, while recipe owners supply legs and hashes.

# Acceptance Criteria

- One doc, which the CLI help and the `farmd` skill both point at, lists what the operator owns (tokens, digest-pinned images, profiles, vetoes) beside what a submitter or recipe owner owns (complete legs, expected hashes, the job itself).
- A refusal that turns on that boundary names whose move it is, instead of leaving the submitter to guess.
- Nothing in the boundary lets a submitter read or print a token value.
