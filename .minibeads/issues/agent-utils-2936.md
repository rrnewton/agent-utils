---
title: 'wrkslots-branch-rerecord: coordinator-authorized branch re-record when clean and old tip is ancestor'
status: in_progress
priority: 2
issue_type: task
assignee: wrkbox
created_at: 2026-12-08T12:06:30.993001651+00:00
updated_at: 2026-12-08T12:06:31.253962309+00:00
claimed_at: 2026-12-08T12:06:31.253962309+00:00
claimed_until: 2026-12-10T12:06:31.253857882+00:00
---

# Description

Promised to a consuming team before the host move, via the lieutenant team's handover 2026-12-08. Gap: no supported branch re-record; transfer-owner/finish/remove refuse 'branch changed: expected X, found Y' (py/wrkslots/cli.py ~36317/~41143/~47009/~54478 on 7a2d02d3). Proposed: coordinator-authorized re-record when the tree is clean and the old tip is an ancestor of HEAD. Design first: exact conditions (clean tree including index, ancestry proof, generation advance + event), refusal cases (dirty, non-ancestor, live owner mid-write), and tests.

# Acceptance Criteria

Design recorded; implementation gates green; the consuming team notified with the command shape.
