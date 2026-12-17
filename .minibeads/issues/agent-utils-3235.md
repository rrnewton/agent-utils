---
title: 'vibe-talk-older-held-rows: older messages vibe-talk holds, honest errors'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T09:01:36.751363622+00:00
updated_at: 2026-12-17T09:01:36.751363622+00:00
---

# Description

[galaxy vt-snippet030] Owner request 117 via au030-coord, verbatim: 'Th "Refresh failed" banners stick around A LONG TIME... I think the may stick around after it is no longer applicable.  They have no "X" to close and it as covering OTHER errors I was getting from Fetching older messages / Couldn''t fetch older messages.

What does "Couldn''t fetch older messages from Slack".  Attempting to load an old message in a thread HERE before this message https://fb.enterprise.slack.com/archives/C0CQFP0852S/p1797432835301819?thread_ts=1797219970.318659&cid=C0CQFP0852S Is failing..  (thread in agent-utils-449 channel)

I''m attempting to click messages in the Discuss pane that are further back and they were not loading.

But vibe-talk probably already has the older messages, the client should be attempting to fetch the older messages FROM VIBE TALK.  We should make our errors and warnings accurate and never say we''re interacting with "slack" when we''re interacting with vibe talk.  And if we WERE fetching from slack that needs to be fixed ASAP as I''ve asked many times to fix all code paths that cause the client to fetch from slack/discord directly.    That should all be server side.  Client access to those domains should be essentially banned.'

Measured: the client never called Slack. Vibe-talk held all 83 messages and refused the older 33 because no coverage claim reached them, while refresh starved the older walk. Serve held rows without claiming absence, prioritise the viewed walk, bound pending retries, audit and guard client domains, and give notices a dismiss control with honest wording.
