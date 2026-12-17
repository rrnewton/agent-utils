---
title: 'vibe-talk-older-held-rows: older messages vibe-talk holds, honest errors'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T09:01:36.751363622+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 117 via au030-coord, verbatim: 'Th "Refresh failed" banners stick around A LONG TIME... I think the may stick around after it is no longer applicable.  They have no "X" to close and it as covering OTHER errors I was getting from Fetching older messages / Couldn''t fetch older messages.

What does "Couldn''t fetch older messages from Slack".  Attempting to load an old message in a thread HERE before this message https://fb.enterprise.slack.com/archives/C0CQFP0852S/p1797432835301819?thread_ts=1797219970.318659&cid=C0CQFP0852S Is failing..  (thread in agent-utils-449 channel)

I''m attempting to click messages in the Discuss pane that are further back and they were not loading.

But vibe-talk probably already has the older messages, the client should be attempting to fetch the older messages FROM VIBE TALK.  We should make our errors and warnings accurate and never say we''re interacting with "slack" when we''re interacting with vibe talk.  And if we WERE fetching from slack that needs to be fixed ASAP as I''ve asked many times to fix all code paths that cause the client to fetch from slack/discord directly.    That should all be server side.  Client access to those domains should be essentially banned.'

Measured: the client never called Slack. Vibe-talk held all 83 messages and refused the older 33 because no coverage claim reached them, while refresh starved the older walk. Serve held rows without claiming absence, prioritise the viewed walk, bound pending retries, audit and guard client domains, and give notices a dismiss control with honest wording.

# Notes

Resolution: landed across 362f87c6c5, 5f8cbf4f14, 65fa39e68b, 8734bdda8e and 9b29a22660 (vibe-talk 0.10.3 to 0.11.3), with the gate tests brought to the new contract in d80071eabf and 8beaddff52.

The client never called Slack. This server held all 83 messages of the owner's thread and refused the older 33, because rows that arrived through pushes and All reads had no coverage claim reaching them, while background refresh starved the walk that would have claimed them. Held rows answer now, unproven and saying there may be more below, so nothing claims a row is absent and a hole isn't hidden. Two follow-ups were needed before that was true live: one unproven text no longer refuses a whole older step, since it's withheld and named in the notice instead, and an older step asks the cache in its own order, because a cursor timestamp that disagreed with the cache's ordering handed back the same page for ever.

The viewed thread's older walk also wins over refresh, a pending step stops the page asking one cursor again and again, and background refresh moved from 45 seconds a view to an hour, with its failure back-off on its own short schedule so one failure can't silence a view for hours. Notices carry a dismiss control, name vibe-talk rather than a service the client never called, clear on success, and don't hide a different error. A build check keeps every automatic request same-origin, so client access to chat domains is banned by a test rather than by convention.

Not done here, and not in the tree: the owner's proposal from the same morning for representing unknown gaps explicitly, with an interval marker and a small yellow bar, and the recommendations he asked for. That needs an issue of its own.
