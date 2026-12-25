---
title: 'chat-system-sender-class: a validated definition request reaches a pane, and nothing else does'
status: open
priority: 0
issue_type: feature
assignee: mu-bigprogram
labels:
- agentctl
- chat
created_at: 2026-12-25T13:05:19.588656295+00:00
updated_at: 2026-12-25T13:05:19.588656295+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase six of #3449 big-picture-glossary-program, standing alone because it's the bridge's admission boundary rather than vibe-talk's feature. It deserves a reviewer who reads it as a security change.

As code stands, the daily glossary question wouldn't reach the coding agent. Vibe-talk posts it in the bot's name through `reply_scoped`, while the bridge admits a message in an ordinary channel only from a permanent owner in `allowed_senders` or a sender holding an active grant. Anybody else becomes a rejection candidate and never a request. The relay class doesn't cover it either, since it belongs to a dedicated relay channel and its posts are never typed as prompts. Nobody has seen this fail because Daily has never run live and asking has always been false, and I didn't read any live bridge configuration, so this is a reading of code rather than an observed refusal.

Giving the bot a grant isn't the fix. A grant means owner-like authority to put prompts in a pane, and infrastructure traffic shouldn't hold it.

# Design

Configuration names the vibe-talk sender id per channel, following the relay peer precedent: a named sender, a narrow class, and a refusal to let that sender appear in `allowed_senders`. The bridge admits a post from it only when the body carries a valid definition-request envelope whose channel and thread agree with where the post actually stands, whose size and term counts sit inside the caps, and whose id hasn't been admitted before. The weekly root itself creates no prompt.

An admitted request becomes a real bridge request, unlike a relay post, because the coordinator needs a reply command that lands back in the weekly thread. The bridge renders what reaches the pane from the validated envelope, under a header saying infrastructure is asking for definitions and this isn't the owner, with excerpts fenced as quoted data. Terms and excerpts come from channel messages, so bounded validated fields and a prompt the bridge writes itself are what keep chat text from becoming instructions. A rate cap per channel per day belongs there too, because a vibe-talk bug shouldn't spend a coordinator's day.

The envelope schema lands here, with its fixtures, because the bridge is the side that has to validate it before anything reaches a pane. Vibe-talk then produces a shape that already exists rather than the two sides negotiating one in a single slice. The system thread class from #3453 doesn't depend on it in return, since vibe-talk's own record of the root it posted is the strongest signal and the envelope only adds another.

No bang commands, no thread bindings, no approvals, no grants, and no reactions implying a person is waiting. Where the class isn't configured, vibe-talk posts no requests and records the terms as unattempted for a stated reason.

# Acceptance Criteria

- Tests beside the relay peer tests refuse a system sender in `allowed_senders`, an unvalidated or oversize envelope, a channel or thread that disagrees with the post, a replayed id, and a day past the rate cap.
- Hostile fixtures prove an excerpt carrying instructions reaches the pane as quoted data inside a request for a definition, and that no bang command, binding or approval is reachable from the class.
- A fake-provider end to end admits one request, renders it, and routes the reply back into its thread.
- An older bridge beside a newer vibe-talk leaves terms unattempted rather than admitting anything new.
