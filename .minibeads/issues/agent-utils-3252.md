---
title: 'hosted-checkout-deps: shallow checkout and offline cargo metadata fail hosted checks'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-21T13:30:00+00:00
updated_at: 2026-12-21T13:30:00+00:00
---

# Description

[galaxy-preview mu-debloat] HEAD~1 graph test and two dagrun deps steps. Evidence is hosted CI 50798834668 and nightly 50798922285 on d81cdd1a19e1; validate was pending when this was filed and cancellation won't count as a pass.
