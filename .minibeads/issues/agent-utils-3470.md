---
title: 'system-raw-surfaces: hidden means one thing on the feed, layout and live'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-26T00:22:56.223933322+00:00
updated_at: 2026-12-26T00:22:56.223933322+00:00
---

# Description

[galaxy-preview mu-bigprogram] The raw-server half of #3453, split out when wrkbox decided scope wins over compiling. Classification, the store and the whole contract landed alone; this issue makes hidden mean the same thing on the feed, threads, layout, pins and live egress.

The checkpoint in custody already contains a version of this work, so the job is carving and reviewing it rather than writing it again. Layout's NULL-root hole is the sharpest item: an unanswered weekly root gets counted while the timeline hides it, which is worse than either state alone.

# Design

One resolved classification per channel, whose is_system ignores the flag, since showing changes rows and shouldn't give a thread read state. Counts follow rows, unread never includes system in either state, noise returns no kind for system, and read-state guards stop dismissal, bankruptcy and the channel cursor from writing marks. Live keeps system in the hub and cache and decides at egress per subscription.

# Acceptance Criteria

- The sequence fixture passes: root alone, request, answer, owner reply, with dismissal and bankruptcy attempts between.
- Layout and timeline agree at every step, hidden and shown.
- A shown page updates live, and a hidden one never receives the rows.
