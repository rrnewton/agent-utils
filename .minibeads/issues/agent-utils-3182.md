---
title: 'validate-default-base-identity: one identity for receipt, spool and request'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-18T08:52:26.195417+00:00
updated_at: 2026-12-18T08:52:26.195417+00:00
---

# Description

[galaxy mu-shadow] Without an explicit `--base`, a local receipt carried null base identity while the translator filled it from the spool's effective facts. A shadow receipt naming the pinned base would therefore decline on identity every time. Validate defaults the base to origin/main, and gate now resolves that ref beside the tree, after the queue for an admitted run and beside the preflight identity for a refusal. A refusal never ran validate, so that pins the would-be validate base as request identity.

# Design

- The spool entry and its receipt carry the effective base, base ref and merge base for a recognised validate run, while the ledger row keeps its own meaning.
- A rerun inherits the rescued run's base only when that entry is still spooled and names the same head and tree.
- The translator takes the spool identity as its single source, refuses old unbound entries rather than repairing them from pre-queue facts, and checks the receipt, ledger row and effective facts against it.

# Acceptance Criteria

- Fixtures cover explicit and default bases, a proven and a moved rerun, and disagreement. No live job, submission or credit.
