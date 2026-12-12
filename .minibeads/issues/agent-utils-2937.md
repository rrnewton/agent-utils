---
title: 'tick-hub-placeholder-values-literal: placeholders expand only in the template, never inside substituted values'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-08T12:50:07+00:00
updated_at: 2026-12-08T12:50:07+00:00
---

# Description

Reported 2026-12-08 from a downstream lane, source-derived. tick-hub `render_emit` interpolates the title and configured field values, then scans every merged value for `{identifier}`. Captured gate values are literal data, so a finding whose filename contains `{case}` still looks like an unresolved template placeholder. It raises `UnresolvedPlaceholderError`, and the finding is never delivered as its domain action. Sequential replacement has the same root cause: a substituted value can be expanded again by a later key.

Placeholders must expand only in the template: the title and configured field values. A captured value is a leaf. It is copied byte for byte, even when it names another key. An unknown or cyclic placeholder in a template must still fail closed by name. Both editions carry the same rule, Rust first because it is the default.

# Acceptance Criteria

A brace-bearing captured filename (for example `data/{case}.json`) is delivered literally in the field and the title, in both editions. A captured value that spells another available key is not re-expanded. Unknown template placeholders still raise the named unresolved-placeholder error. Focused Python and Rust tests pass.

Verified on main: code landed in 3c7e6cfa6; Rust literal and unresolved-placeholder tests and Python placeholder tests pass.
