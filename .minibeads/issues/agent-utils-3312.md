---
title: 'vibe-talk-own-message-delete: delete your own message from vibe-talk'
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

Owner, 2026-10-23 08:19 ET, after duplicate threads appeared: "we don't have any concept of message deleting at the vibe talk side do we??" It was phrased as a question rather than a directive, and this issue records it at that strength. The answer is still no. The code at `d54e275c88` handles upstream deletions when a provider reports them, and it can remove an unsent item from the outbox, but there's no action that deletes a message you already sent, and no issue asks for one.

# Design

A Delete action on your own messages, where the provider allows it and only there. The server performs the deletion, since the page never talks to Slack or Discord directly, and the local copy follows the same tombstone path an upstream deletion already takes so search, summaries, and citations don't keep quoting a message that's gone. Refusals need to say why in plain words: too old for the provider, not your message, or the provider doesn't support it. A thread root with replies is the awkward case, and the design should state what happens to the replies rather than discovering it live.

Confirm the ask with the owner before building, since the original words were a question. Deletion is irreversible, so the action needs a confirmation that names the message, and it shouldn't ride a focused land.

# Acceptance Criteria

- Deleting your own message removes it upstream and from every vibe-talk view, search included, without a reload.
- Someone else's message offers no Delete action, and a provider refusal shows its reason instead of failing silently.
- The thread-root case behaves as the design states, with a test for it.
