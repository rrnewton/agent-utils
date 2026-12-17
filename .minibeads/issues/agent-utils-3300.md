---
title: 'au030-directive-bookkeeping-block: numbers 3300-3349 are reserved for the au030 directive bookkeeping'
status: closed
priority: 1
issue_type: task
labels:
- tracker
created_at: 2026-12-17T20:30:00+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Lead-449 assigned 3300-3349 exclusively to au030 for the December owner-directive bookkeeping, because issue numbers have no atomic reservation and lanes were filing in the 3200s at the same time. This record keeps other lanes from taking the block while that work lands.

# Design

The bookkeeping uses 3300 for this allocation record, 3301-3314 for recovered unfiled interface requests, 3315-3316 for shipped work whose reserved numbers were taken by other issues, and 3317 for fixing stale changelog citations. Numbers 3318-3349 stay reserved for follow-ups from the same audit until au030 releases them. Missing reserved numbers with no owner on main, namely 2882, 2889 and 3210-3214, were filed at their own numbers instead.

# Acceptance Criteria

- No lane outside the au030 bookkeeping files an issue from 3300-3349 while the block stands.

# Notes

The audit that found these requests read 2,552 cached owner messages and checked each interface directive against code, commits and the changelog. Closed status alone never counted as shipped.
