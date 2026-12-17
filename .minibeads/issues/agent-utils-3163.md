---
title: 'validate-sampler-core: counting rules with no submission path'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T18:36:42.737335936+00:00
updated_at: 2026-12-17T18:36:42.737335936+00:00
---

# Description

[galaxy mu-shadow] The sampler is the first piece that can spend somebody else CPU, so its counting core lands before any process that could. This module ingests spool entries through the translator, selects by the frozen cohort rules, and keeps one durable record per distinct head. There is no client, no farmd call, and no credit, and a test says so by reading the source.

# Design

- A local unknown is an exclusion that does not consume its head, while a shadow unknown is a drop in the stratum that sampled it. An eligible green nobody selected is neither a pair nor a drop.
- Narrow greens go by a deterministic hash of the head under the cohort domain. Backlog expiry drops greens first and reds last, because dropping by age samples quiet periods.
- State lives under one lock and gets replaced atomically, and a state file belonging to another cohort refuses rather than blending denominators.
- Pairing runs the comparator with the cohort ids, so a local receipt built before any cohort existed still judges under frozen rules.

# Acceptance Criteria

- Fixtures cover selection, expiry order, repeats, exclusions, drops, and the absent submission path.
- Light tests only. No sampler process, submission, live job, or credit.
