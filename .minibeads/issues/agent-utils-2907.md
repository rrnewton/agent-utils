---
title: 'local-ci-hub-prepare-checkout: pinned submodules and toolchain before exact-commit runs'
status: open
priority: 2
issue_type: feature
external_ref: gh-365
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-365 (open). An isolated validation checkout must have the target commit's required Git submodules and a usable toolchain before it can validate. A failed preparation must remain distinguishable from a failed test. The hub's run start currently creates a shared detached clone and initializes no submodules.

Disposition 2026-12-08: open, fenced from #2565 local-ci-hub-s5-run-engine. The S5 v1 run engine has no submodules, so this is follow-on preparation work and must not expand the S5 v1 scope.

# Design

Run preparation materializes the pinned submodules the target commit declares and checks the toolchain the project's validation needs, recording preparation as its own phase with its own failure disposition in the receipt.

# Acceptance Criteria

- A run on a commit with submodules validates against the pinned submodule contents.
- Preparation failure produces a distinct receipt disposition, never a test failure.
- Tests cover missing submodule, wrong pin, and unusable toolchain.

# Notes

GitHub gh-365 (2026-12-01).
