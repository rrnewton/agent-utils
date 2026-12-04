---
title: 'agentctl-watch-write-amplification: agentctl watch writes gigabytes a day for a state of a few megabytes'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- disk
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`agentctl watch` (watch-agents) writes far more than it stores. One team's watcher unit wrote about 53 GB in one day, about 1 MB/s on average with bursts of 26 MB/s, while its state directory held about 8 MB, 7 MB of it `watch.log`. Another watcher wrote 14 GB over a similar span. Something rewrites whole files on each pass: the log, the state file or pane captures.

# Design

- First measure which files the writes go to, with per-file write accounting in a test run.
- Then make writes proportional to change: append to the log instead of rewriting it, write the state file (atomically) only when it changed, and keep pane captures in memory unless a notice needs them.

# Acceptance Criteria

- A watch pass with nothing changed writes at most a small fixed number of bytes, counted over several passes by a test through an injected writer or file sizes.
- With changes, the bytes written grow with the change, not with the log's size.
- The existing watch notices are unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed.
