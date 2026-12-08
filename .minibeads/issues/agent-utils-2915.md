---
title: 'typed-model-effort-enums: a controlled model registry and Effort enum with per-harness mapping'
status: open
priority: 2
issue_type: feature
external_ref: gh-375
labels:
- needs-owner
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

BLOCKED on an owner decision. Filed from GitHub gh-375 (open). As originally filed, `--model` passes unchanged to the harness and `--reasoning-effort` is free-form with per-harness legal sets, so typos surface only at launch inside the pane. Some harnesses encode effort in the model id and refuse a separate effort flag; others use a config key.

Current state, 2026-12-08: effort is already validated per harness against that harness's legal levels before launch, and there is deliberately no model allowlist of our own, because the harness is the authority that accepts or refuses a model name. A typed model registry would reverse that deliberate choice, so it needs an owner decision first and a named catalog source: where the model list comes from, who updates it, and how a model the catalog has not caught up with is handled. Do not build a hand-maintained registry without those answers.

Disposition 2026-12-08: open but BLOCKED on that owner decision and catalog source.

# Design

If the owner decides for it: a typed model registry owned by agent-utils (enum of models with family, provider, harness, supported efforts), a single Effort enum, and one mapping function per harness from (Model, Effort) to harness argv or config. Profiles carry registry values; invalid combinations refuse at start with the legal set named.

# Acceptance Criteria

- The owner decision is recorded, including the catalog source and update path, or the issue is closed as not wanted.
- If approved, start refuses an unknown model or unsupported effort before launch, naming legal values.
- Mapping covers each supported harness encoding, including effort in the model id.
- Profiles validate against the registry at load.
- Tests cover mapping per harness and refusal cases.

# Notes

GitHub gh-375 (2026-12-07). Related: #2916 agy-harness-support, which must not wait on this decision.
