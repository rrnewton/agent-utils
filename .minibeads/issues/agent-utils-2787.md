---
title: 'agentctl-restore-fresh-prompt-lineage-and-teams-serial: a revive-fresh completed by restore''s completion pass loses the FRESH prompt and lineage, and restore-teams runs registries one after another'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- restore
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

Two gaps, carried over across the review rounds of #2760 agentctl-restore-muse-startup-timeouts (raised in its first review, and still open in the second and third):

- A real restore failure, and the main part of this issue: when `agentctl restore`'s completion pass (added by #2760) finishes a lane's revive by starting it fresh, the lane loses the "you started FRESH, with no memory of its previous conversation" prompt and the `revive_fresh` lineage entry. The main loop gives both through `revive_fresh` in `rs/agentctl/src/restore.rs`, and the pass gives neither. So a lane can come back with no task and no record that its memory was lost.
- The lower part: `agentctl restore-teams` (`restore_teams` in `rs/agentctl/src/restore_teams.rs`) restores registries one after another. The second team's coordinator waits for every lane of the first, and with #2760's longer per-lane startup waits that delay is now longer and unbounded.

# Design

- The completion pass starts a lane fresh through the same path as the main loop, so the fresh-start prompt and the lineage entry are written exactly as the main loop writes them. One shared function, not a second copy.
- Then restore-teams runs registries concurrently, or each with its own bounded budget, so one slow registry cannot hold back another team's coordinator. Keep each registry's own restore order unchanged.

# Acceptance Criteria

- A test drives a revive-fresh through the completion pass. It shows the FRESH prompt delivered and the lineage entry recorded, and it is red on the code before the fix.
- A test with two registries, one of them slow (a fake whose revive waits on a condition, no sleeps), shows the other registry's coordinator restored without waiting for the slow one.
- No wall-clock waits in the new tests (owner rule 346).

# Notes

Filed 2026-12-04 by cl-flaketriage at coordb's request. The number was reserved on 2026-12-03 for this slug. Unstaffed. Related: #2760 (its completion pass and its longer startup waits), whose Notes link here.
