---
title: 'hooks-trust-pane-only: the watch hooks-trust sweep skips headless and cloud records'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
assignee: mu-hookstrust
created_at: 2026-12-17T15:20:11+00:00
updated_at: 2026-12-17T15:20:11+00:00
---

# Description

[galaxy mu-hookstrust] `agentctl watch` runs the plugin-hooks trust sweep over every registered name, and the sweep judged only the harness. A headless Muse record says harness "muse" while having no pane, so it passed that check, took its lifecycle lock, and then failed in `input_allowed` with "it has no pane". The watcher therefore reported a `hooks_trust` problem for a healthy headless lane on every pass, and nothing an operator does to the lane can clear it. `watch-agents` doesn't have the bug, because its observations carry no screen for a headless or cloud record, and cloud records were already out of the sweep by their harness. Neither of those accidents is the rule, though. The dialog is a pane state, so the sweep should ask for a Muse pane. No earlier issue covers this: #1932 agentctl-muse-hooks-trust-auto-decline built the sweep before headless Muse existed, and #2121 agentctl-watch-hooks-trust-missing-file and #2222 agentctl-watch-archived-agent-sweeps made missing and archived records silent.

# Design

- `answer_hooks_trust_if_dialog` returns nothing, silently, unless the record is a Muse pane: harness "muse", not headless, not cloud, and not a turn runner, which has no pane this agentctl drives either. The check runs before the lifecycle lock and again on the record read under it, since a record can change transport between the loads.
- Adopted foreign panes stay excluded, and a malformed existing record still reports its error, so the skip doesn't swallow real problems.

# Acceptance Criteria

- A headless Muse record created through `start_headless` makes the sweep return nothing with no error and no key, while a genuine Muse pane in the same registry still has its exact dialog answered per policy.
- A cloud record likewise returns nothing and takes no key.
- The harness support matrix says the watchers answer the dialog in Muse panes only.
