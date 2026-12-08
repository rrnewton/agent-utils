---
title: 'revive-binds-wrong-conversation: check and install a boot restore unit when a team has none'
status: open
priority: 2
issue_type: task
external_ref: gh-327
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #327 (the owner, open). After a restart, recovery was manual (no coordinator registered, no restore unit installed), and `agentctl revive` relaunched an agent resuming another agent's session id.

Triage 2026-12-08: open only as a narrow residual. The cross-binding half is delivered by #2124 agentctl-native-session-cross-binding (closed), and disagreeing identity fields belong to #1603 (open). Do not refile the delivered cross-binding refusal as scope here. The remaining question is the missing boot restore unit, if it is still absent: verify first whether team verify or the installer already reports or installs a boot restore path, and close this issue without new code if it does.

# Design

If the gap is still present, team verify reports a team with no boot restore path installed as a named finding, and the documented install path installs the boot restore unit. Identity binding itself stays with #2124 and #1603.

# Acceptance Criteria

- Current behaviour is verified first and the result recorded, before any code change.
- If still absent, team verify flags a team with no boot restore path installed, by name.
- If still absent, installing the boot restore path is documented or automated, with a test for the missing-unit finding.
- No duplicate cross-binding refusal work is added under this issue.

# Notes

GitHub #327 (the owner, 2026-11-15). Related: the recovery reconciler in GitHub PR #335 (identity proofs), GitHub #355 (non-systemd path), #2124 (closed) and #1603 (open).
