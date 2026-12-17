---
title: 'vibe-talk-full-width-messages: only my messages show narrower on phone, and an unclassified author says so'
status: closed
priority: 0
issue_type: bug
assignee: vt-width030
labels:
- vibe-talk
created_at: 2026-12-16T17:44:11.854696550+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-width030] OWNER REQUEST, verbatim: "I'm really sick of my threaded messages wasting screen width when I'm in my all messages view. One of the core principles of vibe talk was supposed to be that we optimized for information density and showing a lot of this verbose agent text on the screen. As you can see in this screenshot for reasons I don't understand we bring in the colored threaded message margins so they don't touch the edges of the screen. Remember that agent messages are supposed to be full width. Only the message from me are supposed to be narrower to distinguish them and because I don't need to read my own messages. Not only should this message show as full width (while keeping the colored accent) but the left and right margin within the message could probably be narrower to fit more text. I've tolerated the end result this long on Android, but it's far worse on iOS on my smaller iPhone 16 screen."

Owner follow-up, verbatim: "Actually I have this behavior when I drill into the thread as well. I think this is a bug I saw before where it's classifying the messages as from other instead of from the bot. Let's completely get rid of that mode where the other message shows as narrower on phone. It can stay on desktop. But let's put a clearer warning banner at the top of the message. Clicking that warning banner should take us straight to the settings menu to fix it. If there is an other entity in the channel, we should basically treat it as unknown and unclassified. The fix should be to classify it ASAP. I don't remember if we have a third category yet. But we should. The category should be me, bots, or other humans. Anything unclassified to get classified to one of those three buckets. The bot messages should display full width as I said. Other human messages once confirmed in that category should show full width as well but with some kind of decoration in the header or footer that sets them apart from the bot messages."

Root, found in the code: `bucketFor` in `vibe-talk/web/src/core/channels/identities.ts` knows "me" by construction or configuration and the coding agent only from `coding_agent_user_ids` (Slack always disables the sole-other-bot guess, #323 slack-system-bots). Everything else fell into a centred "other" treatment with margins on both sides, so an unclassified Slack agent read as classified and narrower in All and in a thread alike. This recurs from #488 slack-app-agents; the owner has since confirmed his coding agent was indeed classified as other bot, and fixing that choice largely fixed the width, but the left inner margin is still bigger than needed.

Deliver: three categories (me, bots, other humans) plus unknown/unclassified; on phone nothing except the owner's messages shows narrower, while a desktop may keep the narrower other mode; an unknown author gets a clear warning banner at the top of the message whose click opens Settings straight to who-is-who for that channel; confirmed other humans show full width with header decoration bots don't have; the thread strip's colored accent stays touching the edge; inner left/right padding tightens, especially the left on phone, with characters per line measured before and after at iPhone 16 width. Classification settings already exist and sync server-side (#488 slack-app-agents), so this reuses them.

The reply-to arrow (#204 reply-arrow) and gathered bridge (#215 reply-coalesce) keep their deliberate 44px left touch target; they aren't this bug, and the coordinator confirmed they stay and get reported.

Owner refinement (coordinator, verbatim sense): other-human already exists; it's fine to keep other-bot beside coding-agent, and it's even okay to keep the narrow width for the other-agent category because those should stand out and be exceptional, not normal. So coder and bot don't merge into one display. Coding agents and confirmed humans show full width on phone, the owner's messages stay narrower, a deliberately chosen other-bot may stay narrow, and unknown reads full width with the warning banner, since the banner is the signal and unknown must not look settled. The report says how unknown displays on desktop too.

Classification call (coordinator): practical, not strict. The owner wants normal cases full width and exceptions visible, and bannering every colleague would make the banner noise within a day. A provider non-bot is a confirmed other human, and the sole-other-bot guess stays where nothing turned it off (Discord). Unknown is exactly the bug case: a bot nobody named coder, me, or deliberate other-bot. Slack agents still hit unknown, because Slack disables the guess.

Before, measured in Chromium at iPhone 16 width (393px, coarse pointer) in All with a threaded unclassified agent: its box ran 24..369 of 393, so 48px wasted on the two edges, and its body was 304px at about 40 characters a line. A classified coding agent's box already touched both edges, but its body started 28.6px in because All kept the thread strip's whole 22px hit box plus 0.35rem as a text lane, about 48 characters a line.

After, same cast and method (mean of full lines from Chromium ranges, last line dropped): the unclassified threaded agent in All went from 40.2 to 48.2 characters a line, box 0..393 and body 304px to 374px starting 13px in; in the thread, 41.9 to 51.4. The classified coding agent gained the lane too, 46.9 to 47.7 in All (body 357px to 374px) and 49.1 to 50.3 in the thread. A person matches the agent's width with a "· person" pill. The owner's threaded row and the deliberate other bot stayed narrower. On a desk the reading column holds: unknown takes the agent's frame exactly, banner and warning edge included, while a person keeps the third-party inset; in two columns the agent property is nothing, so unknown spans its column.

Other views, checked: Main, the thread, pinned and the right column share the speaker rules, so they take the fix with All. The Threads cards still sit 12px in from each edge on a phone and an unpacked row keeps its bridge gutter inside the card, which is the bridge's touch target rather than a speaker inset. The voice transcript's other speaker still gives up 15% on the right (`06-two-speakers.css`); that two-speaker geometry is a separate design and this change doesn't touch it. The side column's pinned list has no speaker rules at all, which predates this work and wants its own look. Discuss already runs to its panel's edges. The strip's hit box kept its 22px and now stands over the row's first few pixels, so a tap on the very first characters selects the thread; the reader light's 0.2rem shadow still fits inside the tighter padding, which I checked in the CSS rather than by playing audio.

# Notes

Resolution: landed in 9343a42a53 (vibe-talk 0.7.0).

A bot nobody has named the coding agent, the owner or a deliberate other bot is unknown now, beside other-human and other-bot, and a provider non-bot counts as a confirmed person so the banner doesn't become noise. On a phone the coding agent, a person and an unclassified bot all run edge to edge with the thread strip's colour on the edge itself; only the owner's messages and a deliberately chosen other bot stay narrower. Unknown carries a warning banner at the top of its message, and tapping it opens Settings straight to Who is who for that account, where the picker says unclassified instead of showing a bucket nobody chose. A person's name wears a pill that says they are one, since width no longer sets them apart. On a desk the reading column holds: a person keeps the third-party inset, while unknown takes the agent's frame exactly, so it never looks settled.

Inner room got tighter too, especially on the left. Measured in Chromium at iPhone 16 width with the same cast, the unclassified threaded agent went from 40.2 to 48.2 characters a line in All and from 41.9 to 51.4 in the thread, and the classified coding agent gained the lane as well. Main, pinned and the right column share the speaker rules, so they take the fix with All.

Deliberate limits: the reply arrow and gathered bridge keep their touch targets, as confirmed; Threads cards still sit 12px in on a phone; the voice transcript's two-speaker geometry is a separate design; and the side column's pinned list has no speaker rules at all, which predates this work and wants its own look. Browser walks that priced the old inset were #3224.
