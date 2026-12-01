---
title: 'agentctl-py-drain-relocks-delivery-under-pane-lock: the Python drain takes the queue delivery lock while it holds the pane target lock, against the documented lock order'
status: open
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
created_at: 2026-11-30T22:30:00-05:00
updated_at: 2026-11-30T22:30:00-05:00
---

# Description

The documented lock order (rs/agent-queue/src/lib.rs, about lines 99-103) is: registry lifecycle lock, registry identity lock, queue delivery lock, queue binding lock, then the host-wide pane (target) lock. The Python drain `_drain` (py/agentctl/agent.py) releases the delivery lock (`fcntl.flock(descriptor, fcntl.LOCK_UN)`, about line 2592) before it takes the pane target lock (`_lock_resolved_target`, about line 2598). After the readiness wait it relocks delivery (`_relock()`, about lines 2618 and 2633) while it still holds the pane lock: pane, then delivery.

`_relock` waits with a bound (`_acquire_flock_bounded`, up to the drain's deadline), so no deadlock has been seen. But a path that holds delivery and then waits for the same pane lock would wait on this drain until the bound expires.

Found while checking #2636's lock ordering: the layout migration never takes the pane lock, so #2636 is unaffected.

# Design

- Audit for any path, in Python and Rust, that takes the delivery lock and then the pane lock (the documented order). With this drain's pane-then-delivery, such a path can wait on the drain until a bound expires.
- Then either restore the order (release the pane lock before relocking delivery, if the delivery after it allows) or document the exception and why its bound makes it safe.

# Acceptance Criteria

- Notes list every delivery-then-pane path found, or say none exists.
- The drain follows the documented order, or the exception is documented in the lock-order comment with its bound.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Related: #2636, #1480.
