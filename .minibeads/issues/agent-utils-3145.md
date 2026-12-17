---
title: 'validate-receipt-comparator: evidence-only receipts, judged in one direction at a time'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:22:57.177858391+00:00
updated_at: 2026-12-17T01:22:57.180207495+00:00
---

# Description

[galaxy mu-shadow] The ledger can name a tree now, and validate can hand over its plan and records. Nothing yet binds the two together or says whether two runs of the same tree agree, so any future shadow work would start by inventing a comparator under time pressure.

This core is deliberately offline. It builds receipts from a ledger row, an evidence directory, and a runner journal, and it compares fixture pairs. There is no spool, no gate wiring, no live venue, and credit_class is always none, because a credited form would need issuing by the coordinator into its own namespace rather than relabelling from a shadow.

# Design

- The builder refuses evidence that cannot carry a verdict. Identity and payload_started are required, since absence is not false, a missing local-pass marker cannot pair, a rerun must name the gate it rescues, and missing or hash-mismatched records and journals stop the build.
- The comparator declines before it disagrees. Cohort, allowlist, normalisation, width, known-red blob and date, and identity must all match, a moved tree is invalid rather than a verdict, and ineligible steps never count toward agreement.
- An empty failed_steps on a FAILED row is unknown, never clean. A preflight that could not start, a spawn that raised, and a command that named no step all look like that.
- Inventory direction is part of the answer. Missing cases, records, steps, or test counts are deterministic blockers, extra measured work owes an explanation, and only adjudication can turn a loose candidate into a confirmed loose verdict.
- Exact pairs need keep-going on both sides. Without it the pair is verdict-only, and only work both sides executed can carry an inventory judgement. Content-preflight refusals pair on their named checks.
- Logs and failure signatures ride by hash as supporting material. They move with load, so the comparator never reads them as pass or fail evidence.

Named gaps, because the inputs do not exist yet: the spool must supply the environment allowlist, profile fingerprint, image and snapshot digests, worker identity, and the rest of the recorded fields; Playwright timing records need the case_timings normalizer rather than a second one here; per-step memory peaks and caps wait on the journal slice.

# Acceptance Criteria

- Fixtures cover every builder refusal, unknown empty failures, exact and verdict-only pairs, preflight pairs, ineligible steps, tampering, and each inventory direction.
- Without a caller, no existing run changes at all.
- Focused tests only. No broad validation in this lane, so the change is not landed on this evidence alone.

# Notes

[galaxy mu-shadow] Built as its own commit stacked on #3142 and #3143, not landed. Six fixture tests passed, beside 13 neighbouring selection and evidence tests, validate --self-test, the component manifest self-test, and strict mypy. No broad validation ran.
