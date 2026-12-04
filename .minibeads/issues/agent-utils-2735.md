---
title: 'wrkslots-absent-agent-plan-network: recover-absent-agent-rows without --apply still uses the network and writes to the shared object store'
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

`recover-absent-agent-rows` without `--apply` is not free of writes or network. Its call chain is `_absent_agent_checkout_receipts` -> `_absent_agent_existing_containing_ref` -> `remote_refs_containing_commit`. That runs `ls-remote` and `fetch` against the checkout's remote through `_isolated_remote` without `own_objects`, so fetched objects land in the shared source object store. Its temporary bare repositories also go to the system temp directory (`dir=None`), which is host `/tmp` when `TMPDIR` is unset. Separately, an `insteadOf` rewrite can redirect the containment fetch to a stale local copy.

# Design

- Plan mode says in its help and output that it uses the network.
- Temporary repositories go under the project's private temp root, never host `/tmp`.
- Objects are fetched into a private store (`own_objects`), not the shared one.
- Print the resolved URL the containment check used.
- Consider a `--no-remote-containment` plan that reports `containment unchecked` and refuses `--apply` on it.

# Acceptance Criteria

- A plan run against a local remote leaves the shared object store unchanged and puts nothing in host `/tmp`.
- Plan output states the network use and the resolved URL.
- If `--no-remote-containment` is added, its plan is refused by `--apply`.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. From an audit by the other team.
