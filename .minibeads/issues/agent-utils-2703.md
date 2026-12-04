---
title: 'wrkslots-create-fetch-failure-names-remedy: a failed remote probe in create names the failing helper or remote and the --offline-reason option'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`wrkslots create` probes the repository's remote (`vcs.fetch_remote`). When the repository's Git credential helper binary is missing, or the host cannot reach the Git host, the probe fails with Git's raw error. The refusal names neither the failing helper or command nor the `--offline-reason` option (#1929). One case was a helper configured to point at a binary that had not been built yet.

# Design

- Classify the probe failure. A credential helper that is missing or not executable: name the helper command from the Git config. An unreachable remote: name the remote URL.
- In both cases, say that `--offline-reason` exists and what it skips.
- No new network access.

# Acceptance Criteria

- A config whose credential helper points at a missing binary gives a refusal that names that helper and mentions `--offline-reason`.
- An unreachable local URL gives a refusal that names the remote and the option.
- Successful probes are unchanged, and the tests use no network.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Related: #1929.
