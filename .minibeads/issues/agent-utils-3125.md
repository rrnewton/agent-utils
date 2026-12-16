---
title: 'farmd-deployed-skew: deployed farmd version and checkout skew are obvious'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T18:10:00Z
updated_at: 2026-12-16T18:10:00Z
---

# Description

F6 from a controlled-build friction review, rated 2. That record isn't in
this tree, so this issue carries the finding in full.

The live proof service can run an older wire and version than main, and help or docs from one must not be read as the other.

# Acceptance Criteria

- Health or the submit path shows the deployed farmd version and wire schema beside the client's, so skew is visible before a job is burned on it.
- The skill and the docs say which checkout and which deployed version a claim came from, and a mixed pair refuses by schema rather than running work nobody can read back.
- A disposable proof service isn't presented as a standing one, whatever version it runs.
