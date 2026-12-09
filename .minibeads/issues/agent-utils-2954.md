---
title: 'workstream-registry: machine-readable workstream records with a stall alarm'
status: open
priority: 2
issue_type: task
created_at: 2026-12-09T01:07:58+00:00
updated_at: 2026-12-09T01:07:58+00:00
---

# Description

A hand-kept register loses workstreams. The founding example is a backend line that stalled for a week unnoticed because it fell out of the register; no lane owned it, and nothing said so.

Machine-readable workstream records in the tracker, one per topic. Type `workstream`, with fields: id, title, goal, origin, state, coordinator, lanes, hosts, priority_source, last_progress, next_step, stop_condition, closure, and resume_trigger. A paused record requires a resume trigger. A frozen or done record requires closure: a closed bead or a link to the owner message that closed it. A cross-team topic has one record in the owning tracker and a mirror stub, id plus link, in the other.

The tracker tool rejects the workstream type today. Its valid types are bug, feature, task, epic, chore, agent, role, rig, convoy, slot, queue, event, message, molecule, gate, merge-request, workflow and patrol. Slice 0 adds workstream to the issue-type enum and parser acceptance. Until then, interim records seed as epic with a workstream label, and the checker keys on label or type.

Slice 0: a checker script reading tracker directories plus the agent list as JSON, emitting a diff since 24 hours and the orphans. The alarm is an active workstream with no live mapped lane, or last progress over 24 hours old with no closure. Checker prototype with fixture tests is the Slice 0 implementation.

Slice 1: starting an agent requires a workstream id, stored on the agent record and shown in list and status, in both editions.

A nightly follow-through runs the checker over both teams' trackers. Seed records for our seven workstreams follow as a separate commit once the format lands; the other team seeds its topics on acceptance.

Relation to #2923 agentctl-team-mode-hierarchy-health: complementary. That issue is tree health, who reports to whom; this one is topic staffing, what work exists and whether anyone is on it.

# Acceptance Criteria

- The record format and alarm rule above are the contract, with paused, frozen and done records refusing to parse without their required fields.
- The tracker tool accepts the workstream type, and the checker reads label or type so interim seeds keep working.
- The checker emits the 24-hour diff and orphans from fixtures, and alarms on active with no live lane and on stale progress with no closure.
- Slice 1 stores the workstream on the agent record and shows it in list and status in both editions.
