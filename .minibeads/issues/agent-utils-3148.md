---
title: 'validate-request-translator: count what a typed request can carry'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:53:03.937642814+00:00
updated_at: 2026-12-17T01:53:03.940264369+00:00
---

# Description

[galaxy mu-shadow] The spool keeps what lanes run, and this slice asks whether a typed request can carry it. The translator is the only reader of argv in the #3146 design, and it runs in report-only mode: no sampler, no submission, and no credit.

Refusals are the product. A command it cannot model exactly becomes a counted exclusion with a stable reason, because the weekly report has to say whether unsupported means lanes do something odd or the translator is behind.

# Design

- Recognition comes from gate.py, by resolved script identity, and it now runs before the preflight so a refusal carries the same facts an admitted run does. The effective base includes validate origin/main default and its merge base, so the common landing shape translates without a literal --base.
- The spool also records the head tree, which is what lets the translator refuse a dirty checkout instead of assuming one.
- Reruns match gate.py exact dagrun grammar. Any other flag, a different graph, or a fifth step refuses by name.
- Free text becomes a class beside a hash, ineligible steps and timing opt-ins refuse the whole plan, and credited kinds are not representable in the schema.
- The pin-set hash stays null until a slice can compute it from the leased tree. Inventing one from a checkout that has since moved would be worse than the gap.

# Acceptance Criteria

- Fixtures cover the landing shape, every refusal family, reruns, preflight, free text, and the report counts.
- Light focused tests only while disk recovers. No broad validation, so the change is not landed on this evidence alone.

# Notes

[galaxy mu-shadow] Built stacked on the evidence and spool slices, not landed. Three translator tests, four spool tests, the component manifest self-test, and strict mypy passed. Light only while disk stays below the gate floor.
