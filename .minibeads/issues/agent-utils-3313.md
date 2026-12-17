---
title: 'vibe-talk-herdr-view: browse herdr workspaces, tabs and agent transcripts inside vibe-talk'
status: open
priority: 2
issue_type: feature
labels:
- vibe-talk
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-28 13:30 ET, on seeing research into Ovis: "Cool, so could we integrate that with vibe-talk for our own herdr-view!?… optionally do chat view for agents." No issue, document, or code on main at `d54e275c88` mentions Ovis outside that research report, and nothing browses herdr from vibe-talk.

December's #2865 isn't this ask, though the names are close enough to cause confusion. That issue puts a shell terminal in vibe-talk through the existing web front. This one is about seeing the agents: which workspaces and tabs exist, what each agent is doing, and reading a transcript as chat rather than as terminal scrollback.

# Design

Read-only first, because the interesting half is visibility and the dangerous half is control. The server asks herdr for workspaces, tabs, and panes, joins them to the agentctl registry so a pane shows its agent's name, role, and slot, and renders a selected agent's transcript through the existing transcript extraction rather than scraping the screen. A chat view for agents means turns, tool calls, and results as messages, with the raw pane available when the extraction has nothing to say.

Control actions (send a message, interrupt, stop) should be a separate decision with their own issue. A phone that can read every transcript is already a capability question, and the design should say what a paired device may see before anyone builds the view.

# Acceptance Criteria

- Vibe-talk lists workspaces, tabs, and agents with their live state, and opening an agent shows its transcript as chat.
- A pane with no registered agent still appears and says so, rather than vanishing.
- The view performs no control actions, and the capability decision is written down in the design.
- Herdr being down shows as a named degraded state, not an empty list.
