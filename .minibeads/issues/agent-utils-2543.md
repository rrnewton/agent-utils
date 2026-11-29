---
title: 'local-ci-hub-publish-git-timeouts: per-call git deadlines under the checkout flock'
status: open
priority: 2
issue_type: task
assignee: mu-rustport
labels:
- local-ci-hub
- rust-primary
created_at: 2026-11-29T06:46:22-05:00
updated_at: 2026-11-29T06:46:22-05:00
---

# Description

Follow-up from the #2537 cold reviews. The publisher's git children have no deadline: a hung fetch or push (a stalled credential helper, a dead network mount, a wedged remote) blocks `ledger publish` forever while holding the publisher checkout flock, so no later publish on that checkout can proceed either. Other publishers against the same authority are unaffected, and the spool is never at risk, but the checkout is wedged until an operator kills the process.

# Design

- Every git child in the publish path runs under a per-call deadline (a generous default, overridable in the publish settings); on expiry the child process group is killed and the call refuses by name with the spool retained.
- A timed-out attempt leaves the checkout in the same reset state as any other refusal, so the next run refuses or succeeds for a real reason, never as a stale-lock or dirty-tree artifact.
- The deadline applies uniformly (fetch, checkout, add, show, commit, push, ancestry proof) rather than only to network-shaped calls, so no call site can reintroduce an unbounded wait.
- The serialized-writer transport gets the same treatment as the direct push.

# Acceptance Criteria

- A git shim that parks a fetch and one that parks a push each produce a named timeout refusal within the deadline, the child process group is gone afterwards, and the spool is retained.
- After each timeout refusal, a following publish with a healthy git succeeds and drains exactly once.
- The default deadline is documented in the PublishSettings surface, and an explicit setting overrides it; focused crate tests and the gate's selected checks pass.

# Notes

Number pre-assigned by the coordinator during the #2537 review rounds (2026-11-28/29). S4 lands without this: a hung git child is an availability wedge for one checkout, never a data-loss or false-ACK path.
