---
title: 'validate-evidence-handover: validate writes its plan as JSON and keeps the records it used to delete'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:12:35.648052405+00:00
updated_at: 2026-12-17T01:14:15.235891069+00:00
---

# Description

[galaxy mu-shadow] A validation run knows exactly what it selected and what its runners recorded, and then it throws both away. The plan exists only as printed lines, while the cross-coverage and per-case timing records live in temporary directories the process deletes on the way out. Anything that wants to compare two runs later has to scrape a transcript, and a transcript cannot tell a step the selector dropped from one it never considered.

This is the second bounded piece of the local evidence plan, after #3142 gate-ledger-evidence-markers. It does not wire gate.py to the new flag, build a receipt, or compare anything, and the local gate still decides everything.

# Design

- --evidence-dir names a caller-owned directory outside the checkout. Records inside the checkout would move the tree being measured, and a reused directory would mix two runs, so both refuse before the graph loads.
- plan.json is written before anything runs, from the one graph snapshot the phases and the record expectations also come from. Groups carry their state and reasons, components carry what selected them, dropped steps separate the labelled checks from the dependents they took with them, and the tags split by phase. Changed paths are null when the selection did not read them.
- The runners write straight into cross-coverage/ and case-timings/. Copying records out of a temporary directory would only add a step that can be skipped when a run dies.
- records.json closes the handover on every verdict, including a failed graph and a timing-inventory failure. A run killed before that file leaves a plan and partial records, which says plainly that it did not finish.
- Runtime skips stay out of the plan. Nobody knows them until the graph runs, so they belong to execution evidence rather than selection.

Receipt rule carried forward from the #3142 review, as design rather than code here: a FAILED ledger row with empty failed_steps is unknown, not a content verdict. A preflight that could not start and a command that named no step both look like that today. A receipt builder must require identity plus payload_started before it judges a row, and it must never read the absence of either field on an older row as false.

# Acceptance Criteria

- --list --evidence-dir writes only plan.json, and its phases match the STEP lines exactly.
- Partial and failed runs keep the raw cross and timing files, with expected and missing records named and every regular file hashed. A symlink is named and never followed.
- Without the flag, validate behaves as it did, temporary directories included.
- Focused tests cover the plan, every dropped-step reason, both refusals and the handover. No broad validation in this lane, so the change is not landed on this evidence alone.

# Notes

[galaxy mu-shadow] Built as its own commit on mu-shadow/gate-ledger-evidence-markers, stacked on #3142 and not landed. A real --list probe over this change wrote a 27 KB plan naming 405 main-phase steps, 9 dropped steps, 8 expected cross nodes and 112 expected timing gates. Focused evidence only: 20 selection and evidence tests in the contract suite, 32 cross-coverage and validation tests, 52 private-temp and case-timing tests with one skip, validate --self-test, strict mypy, and the name, issue-number and documented-default checks. No broad validation ran.
