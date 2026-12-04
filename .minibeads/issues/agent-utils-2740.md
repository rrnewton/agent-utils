---
title: 'shared-run-placement-record: one durable placement record per run, shared by the requesting lane and the placer (design first)'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- placement
- design
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

Another team asked for one durable placement record per run, shared by the lane that requests the run and the placer that places it. The record holds the source and config hashes, absolute tool paths, the argv, a unique reservation, the verdict and the authorization. Approved light runs could then be placed against one reservation ledger without a single placer becoming the bottleneck; their placer serves about 40 lanes.

# Design

- Write a short design note first: the record's fields and lifecycle, who may write which part, and how the reservation ledger stays consistent when several placers use it.
- Implementation follows in its own issue once the note is agreed.

# Acceptance Criteria

- A design note covering the fields, writers, the reservation ledger and failure cases is reviewed and agreed.
- A follow-up implementation issue is filed from it.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Design first.
