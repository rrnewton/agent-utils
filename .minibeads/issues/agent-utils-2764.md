---
title: 'team-tick-nightly-gate-books-first: team-tick''s nightly main-tip gate starts without a disk booking, and keeps flagging a cancelled nightly'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- team-tick
- gate
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T00:14:00-05:00
---

# Description

team-tick's nightly main-tip gate (21:00 ET) starts without a booking. During cross-team disk holds, every gate must write a booking START to the shared intake before it draws disk, and an END with the measured draw when it finishes.

team-tick also keeps flagging the 2026-12-01 nightly, which was cancelled by hand that day, as "no ledger row and not running".

# Design

- Before launching the nightly gate, write a booking START with a realistic size (the last nightly row's measured draw), and write the END with the measured draw when the row lands.
- Record a cancelled nightly as cancelled, or stop flagging it once the next nightly lands.

# Acceptance Criteria

- A nightly run writes START before the gate starts and END with the measured draw after its row, shown by a test with a stand-in intake directory.
- A cancelled nightly is reported as cancelled, not as missing.
- Small change.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Unstaffed. Small.
