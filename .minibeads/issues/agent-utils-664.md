---
title: 'vibe-talk-reaction-latency: bridge reactions reach vibe-talk without a Slack round trip'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
created_at: 2026-10-28T17:39:22.154701197+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] owner 12:09 ET: reactions (bridge eyes) appear in vibe-talk 30-60+ s after Slack shows them. Log: message 1793203612.058579 (C0C91RW5FAR) reached vibe-talk via live/tail at 16:06:52.858 UTC, but the next live/tail POST (carrying reactions) came at 16:09:39. Find whether the events tail batches/delays reaction.created, or vibe-talk only refreshes reactions on relist (180 s now); make reactions near-real-time. Owner 12:18 ET: the bridge's first reaction (admitted) must reach the page without depending on Slack: map and time every hop on today's path (vibe-talk post -> Slack -> bridge events tail -> bridge reactions.add -> Slack -> vibe-talk tail -> live/tail ingest -> page) from both logs, and design a direct bridge->vibe-talk receipt (authenticated push to the vibe-talk server, no Slack in the loop; the Slack reaction still posted for native clients). Same channel could carry the B-number metadata (#658).

# Notes

[spacecraft-preview] The direct channel shipped under #708, not here:
0207f08e0f has the bridge POST every post and reaction it makes to
authenticated event sinks, and 19d6c70daf publishes those records at once
with no provider read (live_tail.rs add_reaction). Push is live in production
too, with pushed replies measured at 765ms to 4.4s in d4aceb238f. The old
latency also has an explanation: the owner-tailed Slack stream carries no
other bot's posts and no reactions, so bridge reactions waited for
rate-limited polling.

What didn't ship is this issue's actual ask. The transport records a reaction
only after Slack confirms it (chat_runtime.rs ensure_reaction decodes the
receipt, then calls note_reaction), admission itself emits no record, and the
bridge learns of the owner's message from Slack to begin with. So the first
emoji still depends on Slack, and it also waits for a Slack read where
vibe-talk holds no usable copy of the message. Nobody recorded the hop-by-hop
timing from both logs either.

Remaining work: a receipt emitted at admission, before and independently of
reactions.add, with the Slack reaction still posted for native clients, plus
a decision on whether vibe-talk should also hand the bridge the owner's
message directly. Close this only when the first emoji can appear while Slack
is refusing everything.
