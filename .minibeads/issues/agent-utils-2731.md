---
title: 'agentctl-native-session-every-harness: every retired lane''s archive keeps its native session id, for every harness'
status: open
priority: 2
issue_type: feature
assignee: mu-ownerasks
labels:
- agentctl
- harness
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
---

# Description

The owner wants any past agent to be resumable, so every retired lane's archived record should keep its native session id and a short description. Codex lanes were archived with `native_session` null in `agent.json` and in `launch_spec`, while Claude lanes have it.

# Design

- Capture the native session id for every harness at start, or recover it at stop from the harness's session store, and keep it in the archive.
- Add a read-only back-fill report for older Codex records, matched from Codex's session store by working directory and start time.
  - Ambiguous matches are refused.
  - It writes only on the registry owner's word.
- Update the harness support matrix in the same commit.

# Acceptance Criteria

- A Codex start, through a stand-in codex, records `native_session`, and a stop recovers a missing one from the session store.
- The back-fill report lists matches and refuses ambiguous ones, writing nothing in its default mode.
- The harness support matrix is updated. The field already exists, so there is no reader-skew risk.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. An owner request.

Staffed 2026-12-03 with mu-ownerasks.
