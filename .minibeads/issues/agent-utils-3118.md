---
title: 'agent-teams-refusal-detail: keep the receiver reason in the sender receipt'
status: open
priority: 1
issue_type: bug
labels:
- agent-teams
created_at: 2026-12-16T17:50:00Z
updated_at: 2026-12-16T17:50:00Z
---

# Description

A receiver can refuse a sender or kind with an exact
`accepts_from` reason, but the sender recorded only the state word
`refused`. Status therefore couldn't tell the operator which rule
to amend, even though the receiver had already said so. Keep the
receiver detail beside the state in the attempt record. The
receiver-side declaration still belongs to its owner; this issue
doesn't edit another team's config.

# Acceptance Criteria

- A refused attempt retains the receiver's exact detail.
- Successful and detail-free answers keep their existing shape.
- The live receiver owner can amend one sender with the supported
  `accepts` command once a build carrying #3063 is installed.
