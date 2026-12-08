---
title: 'revive-auto-mode-dialog: revived panes must not stall behind the auto-mode dialog'
status: closed
priority: 2
issue_type: bug
external_ref: gh-344
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #344 (a bot account, open). Revived Claude panes stall behind the "Teach auto mode about your environment?" dialog despite --dangerously-skip-permissions surviving restore in argv and transcript permission mode. Queued prompts stall behind it. Team verify now detects the dialog (TEACH_AUTO_MODE_DIALOG, b12eb02cc) but detection alone does not unblock delivery.

Triage 2026-12-08: closed as delivered. #1416 team-restore-verify (closed) covered restore health checks including blocked panes, and current team verify dismisses the dialog rather than only detecting it.

# Design

Revive and restore detect the dialog on a revived pane and clear it through the harness's own dismissal path (or prevent it via the recorded permission mode), then confirm delivery proceeds. Verify keeps reporting any pane still blocked, by name.

# Acceptance Criteria

- A revived pane showing the dialog accepts queued prompts without an owner keystroke.
- A pane blocked for another reason still reports blocked with its cause.
- Tests cover dialog detection, clearing, and non-dialog blockers.

The criteria above are the original ones; this issue is closed because that behaviour is delivered, per the resolution in Notes.

# Notes

GitHub #344 (a bot account, 2026-11-17). Detection landed in team verify (b12eb02cc, rs/agentctl/src/team_verify.rs TEACH_AUTO_MODE_DIALOG).

Resolution, triage 2026-12-08: closed as delivered by #1416 (closed) plus current team verify dismissing the dialog. Reopen only for a reproduced plain-revive gap, with the reproduction recorded; a restore-path stall alone is not evidence that plain revive still stalls.
