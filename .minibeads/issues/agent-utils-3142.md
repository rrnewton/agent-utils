---
title: 'gate-ledger-evidence-markers: content refusals name the tree they measured, and every row says whether the command started'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:03:55.478393682+00:00
updated_at: 2026-12-17T01:07:08.379052742+00:00
---

# Description

[galaxy mu-shadow] A content-preflight refusal is a verdict on a tree, but its ledger row has not said which one. The writer filled head_sha and base_sha from whatever checkout the caller happened to be standing in, while the tree, the base ref, the merge base and the run id stayed null. Nobody can pair or judge evidence like that, and an aborted row has the mirror problem: the ledger does not say whether the gated command ever started, so a cancel in the window before the spawn looks exactly like one that stopped a running command.

This is the first bounded piece of a larger local evidence plan. The rest needs inputs that do not exist yet, so it stays out: the spooled local request and its translator, structured validation plans and record handover, per-step memory evidence in the journals, and any receipt builder or comparator. The local gate still decides everything, and nothing here changes routing or gives any run credit.

# Design

- gate.py reads the checkout the preflight will measure before the selection looks at it, and reads it again after a failure. A tree that moved meanwhile records invalid, on the same terms as a run whose tree moved mid-command.
- A missing local-pass marker names no tree. It measured nothing, and a row that named one would read as a verdict on it.
- Every row records payload_started from the process gate.py holds. The containment wrapper counts, because that spawn is the boundary gate.py controls.
- The ledger writer no longer reads git itself. Identity is only what the caller measured, and a trailing --base no longer loses the row.

# Acceptance Criteria

- A refusal over a dirty tree with a diverged base records head, tree, base ref and merge base exactly, beside a run id of its own.
- A tree that moves during the preflight records invalid and keeps the refusal exit status.
- Refusals, a missing marker, a spawn that raised and an abort before the spawn record payload_started false; a command that ran and an abort that stopped one record true.
- Focused gate tests cover each case. No broad validation in this lane, so the change is not landed on this evidence alone.

# Notes

[galaxy mu-shadow] Built on mu-shadow/gate-ledger-evidence-markers, not landed. Focused evidence only: the ledger/preflight/abort selection of py/tests/test_gate_admission.py passed 28 tests, test_gate_stats.py plus test_gate_load_summary.py passed 7, and strict mypy, issue-number, client-name and confidential-name checks passed on the change. No broad validation ran, so this stays open until a gate covers it and it lands.
