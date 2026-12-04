---
title: 'wrkslots-git-no-lazy-fetch: read-only Git calls on a partial-clone store lazy-fetch from the remote'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- git
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

On a partial-clone store with a promisor remote, any read-only Git call that touches a missing object fetches it from the remote, outside the sanctioned network path. One shared store was found to be a `tree:0` partial clone with 14 promisor packs, and the remote refused one such fetch with `not our ref`.

# Design

- wrkslots and its Git helpers export `GIT_NO_LAZY_FETCH=1` by default, and `GIT_OPTIONAL_LOCKS=0` for read-only calls. This covers status, audit, census, holder proofs and ttl-teardown, in both editions.
- A read that then lacks an object fails closed with a named error. It never treats a missing object as absent.

# Acceptance Criteria

- Against a local partial clone with a local promisor, the read-only commands make no fetch attempt.
- A missing object gives the named refusal, in both editions.
- The existing tests pass unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Raised by the other team's lead.
