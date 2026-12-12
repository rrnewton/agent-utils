---
title: 'agentctl-start-managed-by: explicit start manager and ancestry mismatch warning'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T23:30:00+00:00
updated_at: 2026-12-11T23:30:00+00:00
---

# Description

Allow `start --managed-by` under the existing manage rules, warn when detected creation ancestry and the recorded edge disagree or no edge can be proved, and never trust an unauthenticated environment name. A lieutenant must not be silently lost at start.

# Acceptance Criteria

- Fake-clock or synthetic tests prove the behavior and exceptions.
- Help, user guide, and harness matrix update in the same commit.

Rust `start --managed-by`; Python start keeps ancestry-only edges and
no explicit manager, documented rather than silently diverging on proof.
