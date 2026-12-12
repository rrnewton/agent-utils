---
title: 'wrkslots-ttl-report-generation: ttl-report --json carries the slot generation so ttl-teardown can pin it without printing command lines'
status: closed
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`ttl-teardown --expected-generation` needs the slot's generation. The only read that prints it today is `status --json`, which also prints the owner's command line. Consumer lanes must never print command lines.

# Design

- Add the generation to `wrkslots ttl-report --json`.
- It is an output-only field; no persisted record changes, so there is no reader-skew risk.

# Acceptance Criteria

- `ttl-report --json` shows each slot's generation, matching the registry.
- `ttl-teardown --expected-generation <that value>` succeeds, and a stale value refuses as today.
- No persisted format changes.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Small.

[spacecraft-preview] Closed: `ttl-report --format json` (the command's
JSON form; the issue's `--json` was shorthand) rows carry the registry
`generation`. It is output only. Focused tests prove distinct
generations in JSON, teardown succeeding with the reported value, and
a stale pin refusing before rescue (report, teardown, and guard suites:
25 passed).
