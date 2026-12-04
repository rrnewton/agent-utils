---
title: 'agentctl-restore-cloud-agentterm-viewers: nothing detects or reopens a cloud agent''s disconnected agentterm -s viewer pane'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- restore
- cloud
created_at: 2026-12-04T16:53:00-05:00
updated_at: 2026-12-04T16:53:00-05:00
---

# Description

The owner asked on 2026-12-04 (12:22 PM ET) why disconnected viewer panes are not restored. For cloud agents the viewer is an `agentterm -s <session>` pane, and today nothing detects a dead one or reopens it:

- agentctl only prints the manual viewer command (`viewer_command` in `rs/agentctl/src/subagents/cloud.rs`), a hint for the user.
- `restart_cloud` halts and resumes the session, but keeps the record and its pane as they were.
- Nothing in `revive` or `restore` reopens a cloud viewer. `revive.rs` hands a cloud restart to `restart_cloud`, and `restore.rs` has no cloud viewer path at all.

So a cloud agent whose viewer pane falls back to a bare shell, or is closed, stays without a view until someone retypes the command by hand. #2791 fixes the same gap for headless agents' `agentctl console` viewers. This is the cloud half.

# Design

- Prove a cloud record's viewer the way #2791 and #2214 prove a headless one: its recorded pane provably runs this record's `agentterm -s <session>` against the recorded endpoint. An idle shell is dead. An unreadable or just-created pane is unproven, never touched.
- Watch's hygiene pass, `agentctl repair NAME` and `agentctl restore` recreate a proven-dead cloud viewer through the same path as the manual viewer command: in the recorded tab's own idle pane when that pane is ours and alone, else a fresh tab recorded on the agent. They report `recreated`, `dead` (report-only passes) or `failed` with the reason. They never close another agent's pane, and never start or stop the cloud session itself.
- `restart_cloud` and `restore` also check and reopen the viewer, so after a restart it points at the restarted session.
- This follows #2791 in the same lane and reuses its finding shape and planner rules.

# Acceptance Criteria

- Test, red on the code before the fix: a running cloud record whose recorded viewer pane is an idle shell gets exactly one `agentterm -s` command typed into that pane by one watch pass, plus a `recreated` finding. No tab is closed.
- Tests: report-only passes (`--check-only`, hygiene duty off) give a `dead` finding and no typed command. An unproven pane is left untouched. A live viewer gives no finding and no Herdr writes.
- Test: `agentctl repair` and `agentctl restore` recreate a dead cloud viewer and report it, and `restart_cloud` leaves the viewer on the restarted session.
- No cloud session is created, restarted or stopped by any of this.

# Notes

Filed 2026-12-04 by cl-flaketriage at coordb's request. P1, after the owner's question that day. Related: #2791 (headless console viewers, the first half; same lane), #2214 (restore proves headless viewers), #1225 (workspace goal reconciler, of which this was named a later phase).
