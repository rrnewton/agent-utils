---
title: 'validation-fragment-routing: registering one Rust step shouldn''t buy 247 browser checks'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] Anything unrouted under `validation/` selects
every group, so the fragments, editions, known-red and registries share one
global rule. Measured on 2026-12-20: a stack whose other 22 paths select 52
steps plans about 410 because it registers one light, offline step in
`validation/rust.dag.yaml`, and 247 of those steps are vibe-talk. The same
rule makes editing `validation/timeline.dag.yaml` cost what rewriting the
planner costs. #3054 validate-selection-precision left this standing on
purpose, and #1253 validate-selection-narrow already records the split as its
remaining work; this issue is that slice, priced.

# Design

Route fragments by the groups they contain before reaching for diffs.
`validation/rust.dag.yaml` holds hygiene-adjacent Rust work only — one
`validation-rust` step and 28 `validation-rust-workspace-tests` steps — so
RUST plus RUST_WORKSPACE_TESTS, beside the repository-infrastructure tests
the manifest already selects for `validation/`, plans 76 steps. That's the
honest price for a file that can change any Rust step's command, deps or
resource caps, and the graph contract is what proves the fragment is
well-formed. Nothing outside the Rust fragment depends on a `rust.*` step
today, which a contract test should pin rather than assume.

Each fragment wants the same treatment with its own evidence, and some won't
narrow much. `repository.dag.yaml` carries hygiene, docs, Python and Rust
build steps, so it's broad for real reasons. The vibe-talk fragment is one
tool's. `known-red.toml`, editions and signal targets each have a checker
that judges them, and running every step to prove something a checker proves
is the waste this issue is about. A new fragment stays global until somebody
routes it on purpose, exactly like a new workflow.

Diff-routing the graph YAML — proved step additions selecting only their
component — would take the measured stack from about 76 to about 52, and it
isn't obviously worth it. The selector deliberately doesn't parse YAML, the
fragments use anchors, and a step's identity, deps, caps and hints all need
proving before a narrow answer is safe. Measure after fragment routing lands
and decide from real gates, not from the appeal of the mechanism.

# Acceptance Criteria

- Registering a step in the Rust fragment plans the Rust groups and the
  graph contract, with no vibe-talk step, pinned by a test.
- A contract test proves each routed fragment's groups cover every label its
  steps carry, so adding a step with a new label fails by name.
- An unrouted fragment still selects everything, and the measured stack's
  count is recorded from a real `--list`.
