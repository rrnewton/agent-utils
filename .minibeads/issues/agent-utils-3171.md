---
title: 'chat-nobots-token: !nobots anywhere in a message keeps it from the bots'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
assignee: mu-nobots
created_at: 2026-12-17T21:17:00+00:00
updated_at: 2026-12-17T21:17:00+00:00
---

# Description

[galaxy_preview_int mu-nobots] The owner asked for a tag they can put anywhere in a chat message to keep it from the agentctl bots altogether, and for `!help` to say so. Nothing built in did that. The nearest thing was the operator's `--ignore-text-prefix`, which only matches at the trimmed start of a message, only applies to the run it was given to, and still earns an eligible human the rejection reaction. That's a tool for text a machine keeps writing, not for a person who wants one message left alone in a channel the bots read. The token is `!nobots`, anywhere in the message, and the answer it gets is silence: no request, no acknowledgement or rejection reaction, no notice, no delivery.

# Design

- The rule is small enough to say in `!help`. The spelling is exact and lowercase, and the character on either side, where there is one, must not be a Unicode letter or digit or `_`. Punctuation counts as a boundary, so `!nobots.` and `(!nobots)` work, while `!nobotsx`, `x!nobots` and `!nobots_1` are longer words and deliver as usual. Nothing parses quotes, code fences or markdown, so discussing the token inside any of those suppresses the message too; a message that has to name it writes `!nobotsx` or a space after the bang. Whitespace-only splitting was the alternative, and it would have failed the natural `!nobots.` at the end of a sentence, which is exactly where a person puts it.
- The Rust bridge drops a tagged message at admission, after it joins the replay boundary and after an existing or retired request for it has had its say, but before the sender, the grants, the bound thread, `parse_bang` and the ignored prefixes. That order is what makes the silence hold for the owner, a grantee and a stranger alike, with outbound on or off, and it's why a command carrying the token doesn't run: `!@worker secret !nobots` opens nothing, and it doesn't hold the chat-binding lock on its way to doing nothing. Live batches, the Slack plugin's periodic rescan and a gap's backfill all arrive through this one admission, so none of them needs a rule of its own there. The cursor and the boundary commit as usual.
- Admission alone wasn't enough, because the bundled providers had already thrown the text away by then. Slack reduces an unallowed sender and an ignored prefix to a textless `MessageRejected`, and Discord does the same for a stranger and a refused target, so a tagged stranger would still have got a reaction from a bot they'd just asked to be left alone by. Both providers therefore checkpoint a tagged post, using the same `contains_no_bots_token` in `chat-subscription` that the bridge calls. Slack judges the whole text before the subtype, the sender and any truncation, which covers its stream, its rescan and its relay poll through the one `admit`, and it doesn't count a tagged message in the durable refusal record its alarm reads. Discord judges the post as written rather than the request addressing leaves behind, which covers native threads, reply chains and listen channels. A rescue an older plugin left pending is offered again without another look at its text, and an unbundled provider may not check at all, which is why the bridge check stays.
- A listed relay peer is the one exemption, in the bridge and in both providers. Its post is another team's signed mail, and a token quoted inside that envelope is prose rather than a person in this channel asking to be left alone, so dropping it would lose mail without telling either side. Anyone else in a relay channel gets the same silence as anywhere else, with no rejection reaction and no quarantine alarm.
- Python chat is a real bridge rather than a shim, so it gets the token too. `py/agentctl/chat.py` holds a durable single-coordinator bridge with its own poll, acknowledgement and delivery, and `chat_runtime.py` adds the live stream and reconciliation; it has no bang commands, no bound threads and no `!help`, which the harness matrix already says. A request is what carries the acknowledgement there, so dropping the message in `_ingest_result` leaves no reaction or delivery, and the high-water mark moves first, as it does for a sender the bridge doesn't allow. The stream checks earlier as well, because a possible reply echo is written to `deferred/` before ingest can judge it.
- `chat open-thread` refuses tagged text before it posts anything, and says why. It's the one local path that turns a person's words into a request with no provider event on it, so leaving it out would have let a coordinator deliver exactly what the token suppressed. A command can explain itself where a chat message gets silence.

# Acceptance Criteria

- A tagged message makes no request, adds no reaction, posts no answer or notice and delivers nothing, wherever the token sits and whoever sent it.
- The token holds on a live batch, inside a bound thread, on a provider rescan, and when the same message is offered again; a bound thread stays bound for the next ordinary message.
- `!nobotsx` delivers, and so does ordinary work, in both editions and in both bundled providers.
- `!help` lists the token with its boundary, and both guides explain it.
- A listed relay peer's envelope still arrives.

# Notes

[galaxy_preview_int mu-nobots] Three limits are deliberate, and the guides state them. Editing the token into a message afterwards does nothing, because a bridge only judges a message when the provider offers it, and nothing here withdraws work admitted before the token existed; Slack message edits aren't events the bridge admits in the first place. An unbundled provider that doesn't call the shared check still can't get a tagged message admitted, though a rejection it builds will draw the reaction it asked for. Provider diagnostics may name the drop by message id, which is how an operator finds out where a message went, while the channel hears nothing.

This landed as a light lane off a frozen base while that base's heavy gate was running, so Python's tests and the static checkers ran here and cargo didn't. The Rust tests, clippy and the gate stay owed at integration, and the issue stays open for that proof rather than closing on tests nobody has run. agentctl 0.40.0, with chat-subscription 0.1.1, chat-subscription-slack 0.1.2 and chat-subscription-discord 0.1.1; the agentctl number will likely need renumbering against whichever sibling lands first.
