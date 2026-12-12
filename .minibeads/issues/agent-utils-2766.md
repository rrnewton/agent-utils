---
title: 'agent-teams-hook-inbox-misses-late-parts: the hook inbox silently drops late-parts and unverified keys'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agent-teams
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T00:14:00-05:00
---

# Description

`cmd_hook` in `rs/agent-teams` (`cli.rs`) skips any inbox item without an accepted or claimed ledger entry. Late-parts keys (`<id>-rest-<hash>`), and unverified or unparseable keys, are therefore moved to `claimed/` and never printed to teams that read their inbox through the hook. Meanwhile `contains()` reports them present.

That is a silent drop for those teams, against the no-lossy-transport rule. Found by a cold review of #2566 from reading the code; no run shows it yet.

# Design

- Print every key kind through the hook, or refuse it with a named refusal and a notice. Never drop it silently.

# Acceptance Criteria

- A test through `cmd_hook` with each key kind (accepted, late parts, unverified, unparseable) shows each printed or refused by name.
- None is moved to `claimed/` unseen.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Unstaffed; to be staffed after #2566. Related: #2566.

[spacecraft-preview] Closed: the hook prints recognised ledgerless late
parts, unverified and unparseable posts, and stranger alarms (key shape,
topic, and recorded ID must agree). Unreadable, malformed, empty, or
unrecognised items get a named refusal with the claimed path. Tombstones
and settled ledger entries stay unprinted. Output streams per item.
