---
title: 'agentctl-tabs-direct-reports-after-coordinator: the Herdr tab order puts the coordinator''s standing direct reports right after it'
status: closed
priority: 2
issue_type: feature
assignee: mu-ownerasks
labels:
- agentctl
- herdr
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner directive: the coordinator and its lieutenants sit at the front of the Herdr tab list. The canonical order today (`role_for` and `canonical_tabs` in `tab_order.rs`) is:
- the liaison or bridge target;
- the designated coordinator;
- other coordinator-role agents;
- all other lanes, by name.

So lanes whose names sort early come before pinned lieutenants.

# Design

- Add a rank right after the designated coordinator for its standing direct reports: pinned agents whose `managed_by` resolves to the designated coordinator.
- Other lanes follow, by name.

# Acceptance Criteria

- With a designated coordinator, two pinned direct reports and several lanes whose names sort earlier, the canonical order puts the direct reports right after the coordinator.
- Unpinned lanes keep their name order.
- A test covers it.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Small. An owner directive relayed by the other team's lead.

Staffed 2026-12-03 with mu-ownerasks.

[spacecraft-preview] Closing as superseded by #2950
agentctl-tab-ordering-policy, which names this issue and says its
designated-report rank is not implemented. The owner policy landed in
2145b784f5, with the 0.2.0 bump in b2458d983a and review rounds through
d03f544f0d: one shared key puts the lead (designated coordinator and liaison
seats) first, then coordinators by transitive report count, then workers
pinned to a live chat thread, then other workers by name
(rs/agentctl/src/tab_order.rs OrderFacts::class_for, mirrored in Python's list
order and pinned by the _ordering differential).

Nothing ranks an agent for reporting to the designated coordinator, and
"pinned" means a live thread binding, so the rank this issue asked for isn't
a missing piece of the current design. #2950 stays open on its own remaining
acceptance items.
