---
title: 'list-doubt-time: a fill records what the provider list proved'
status: open
priority: 2
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-28T00:00:00.000000000+00:00
updated_at: 2026-12-28T00:00:00.000000000+00:00
---

# Description

[galaxy-preview mu-bigprogram] Thread-list doubt has no memory of time, so an ancient record the list can't carry pends every later held recap in that channel. Condor's delta2 review of #3468 ran the fill twice: the window answered the right 50 rows each time, and the root stayed partial.

Nothing in the fill can repair it today. Main walks back to the window's start and never reaches the root, the provider's list is a bounded scan that no longer names it, and the fill reads only threads active in the window. Present-list `incomplete` and `has_more` are time-blind the same way, and a channel past the 2,000-thread limit can't clear `has_more` either.

# Design

The copy holds `last_activity_ms`, and a fill that read the provider's list learned which threads were active in the window. It just doesn't store that proof. What a fill may record is the design question here, rather than a ride-along.

This fails conservative, which is why it didn't hold #3468's gate. The counts are right and the answer doesn't claim exactness it can't prove.

# Acceptance Criteria

- Two fills settle the old unlisted record, and the window comes back exact.
- A channel past the thread limit can still prove a window the list covered.
