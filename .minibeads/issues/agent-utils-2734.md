---
title: 'agentic-identity-launcher-compliance-impact: inventory what runs under the agentic-identity launcher and what would break under it'
status: open
priority: 2
issue_type: task
assignee: cl-agentjail
labels:
- security
- research
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

The owner asked for an inventory of which harnesses and daemons already run under the agentic-identity launcher, which uses an agent certificate and makes the user certificate inaccessible. It should also find which of the suite's functions pass or fail under it.

# Design

- Make a pass/fail list under the launcher. It covers:
  - sudo and root;
  - `/dev/kvm`;
  - loop and btrfs mounts;
  - cgroup delegation;
  - Herdr and agentctl;
  - the forward proxy and herdr-run;
  - scratch and slot paths;
  - Git push via herdr-run;
  - build tools that run outside the repository.
- Give a sanctioned answer for each failure.
- The report goes in the harness repository's docs.
- No launch changes until the owner approves.

# Acceptance Criteria

- The report lists each item as pass or fail with evidence.
- Each failure has a proposed sanctioned answer.
- No launch configuration changes without the owner's approval.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Deadline 2026-12-14. Staffed with cl-agentjail. Related: #2748.
