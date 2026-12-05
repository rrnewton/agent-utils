---
title: 'host-shared-mcp-mux-survey: can one MCP helper process per host serve every agent session instead of several per session?'
status: open
priority: 2
issue_type: task
labels:
- agentctl
created_at: 2026-12-04T22:10:00-05:00
updated_at: 2026-12-04T22:10:00-05:00
---

# Description

On a busy shared host, every interactive agent session starts its own set of MCP helper processes. On 2026-12-04 one host's swap was about 93% used, almost all of it the paged-out idle memory of these helpers across roughly 200 live agent sessions: about 3.7 multiplexer helpers per Claude session (836 in all, about 97 GB), plus dev-AI, kernel-MCP and Codex helpers. There was no memory pressure at the time; the risk is swap exhaustion.

agentctl can already start lanes with no MCP servers (`no_mcp_servers` for Codex, `strict_mcp_config` with an empty config for Claude Code). This issue is about the lanes that do need MCP.

# Design

A survey, no code: for each MCP helper the harnesses start, find out whether one process per host (or per user) can serve many sessions safely: isolation between sessions, credentials and identity, crash blast radius, upgrade path, and what the harness or plugin would have to support. List which helpers are agentctl's to change and which belong to the harness or a plugin. Recommend per helper: share, keep per session, or start lazily.

# Acceptance Criteria

- A report under the harness repo's ai_docs with the per-helper table (memory per session measured from the process's own cgroup or smaps, no host-wide process sweeps), the safety analysis, and the recommendation.
- Follow-up issues filed for anything agentctl should change.

# Notes

Requested 2026-12-04 by a neighbouring team's lead, low priority. Filed at coordb's request.
