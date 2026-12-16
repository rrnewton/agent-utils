---
title: 'farmd-worker-availability: worker vetoes and profile coverage are visible before submit'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T18:10:00Z
updated_at: 2026-12-16T18:10:00Z
---

# Description

F4 from a controlled-build friction review, rated 3. That record isn't in
this tree, so this issue carries the finding in full.

Health shows claimability, but a submitter cannot easily see which worker carries a profile or why another stays vetoed.

# Acceptance Criteria

- Before submitting, a submitter can see which worker carries a profile and which workers are vetoed or otherwise unclaimable, from a read that doesn't sweep state.
- A vetoed worker says what would have to change and whose call that is; it doesn't print token values or private config.
- Claimability in health and the per-profile view can't disagree without one of them saying why.
