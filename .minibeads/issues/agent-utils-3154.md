---
title: 'headless-muse-workspace-roots: give serve sessions their workspace'
status: open
priority: 0
issue_type: bug
assignee: mu-deliveryfix
created_at: 2026-12-17T09:26:51.328121394+00:00
updated_at: 2026-12-17T09:26:51.328121394+00:00
---

# Description

[galaxy mu-deliveryfix] A fresh headless Muse lane on Muse 1.5.1 opened with only write_todos active. The wrapper ignored hello_lines cwd and sent no workspaceRoots on session/start or turn/start; the serve process directory does not give the session a workspace, and the session result said workspaceRoot null. A matched live MSP probe with workspaceRoots returned the directory and its journal listed the full workspace tool set. Send canonical roots on start and every turn (resume cannot carry them, so the turn repairs an old session), and refuse a fresh serve session that still reports no workspace instead of calling it ready. The adapter still says TESTED_VERSION 1.4.23 and logs a mismatch on 1.5.1 while carrying on; re-pinning the schema needs its own audit. Slots remain unsupported for headless agents, and no headless launch profile exists on the reporting team, so this fix alone does not make slot lanes movable.
