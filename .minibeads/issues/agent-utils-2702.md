---
title: 'known-red-tooling-pathspec: a change to gate.py, validate.py or components.json gets no known-red exemption'
status: open
priority: 2
issue_type: task
assignee: cl-flaketriage
labels:
- gate
- known-red
created_at: 2026-12-01T16:19:00-05:00
updated_at: 2026-12-01T16:19:00-05:00
---

# Description

#2536: SOURCE's own scripts/gate.py decides which failures match a known-red entry, and its scripts/validate.py and validation/components.json decide which steps the change touches (land-main runs SOURCE's selector). A change that edits them can make its own failure look known or untouched, the same way a list edit could before land-main compared the list with main's.

# Design

- land-main exempts no known-red step when SOURCE's range changes scripts/gate.py, scripts/validate.py or validation/components.json (compared with the fetched main), as it does for validation/known-red.toml; such changes land on a fully green gate.

# Acceptance Criteria

- A change that edits any of those files gets no known-red exemption; tests cover each file and the unchanged case.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb, a follow-up of #2536; the number is from coordb.
