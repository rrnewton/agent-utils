---
title: 'validate-sampler-prep-design: counting rules before anyone spends CPU'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T10:21:12.934341982+00:00
updated_at: 2026-12-17T10:21:12.934341982+00:00
---

# Description

[galaxy mu-shadow] Design only, in ai_docs/plans/2026-12-16-validate-sampler-prep.md. The sampler is the first piece that can spend somebody else CPU, so its selection, drop, and adjudication rules get written while they are still cheap to argue with.

# Design

- One durable record per distinct head and cohort, first eligible request winning. An unsampled green is neither a pair nor a drop, and a request still retrying is not a drop yet.
- Narrow greens go by a deterministic hash of the head under the cohort domain. Backlog expiry drops greens first and reds last, because dropping by age samples quiet periods.
- Adjudication runs by rule with raw discordance printed beside it, and deterministic mismatches never enter it.
- The empty-failure definition conflicts between the plan and the receipt audit. Identity plus a started payload proves the plan stratum; unknown should cover only what nobody proved ran.

# Acceptance Criteria

- A lane can staff the sampler without re-arguing its counting rules.
- No sampler, submission, or credit, and the transfer ordering contract lands first.
