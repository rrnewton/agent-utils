---
title: 'vibe-talk-composer-at-autocomplete: typing @ in a message box offers people to mention, and the pick really notifies'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T14:20:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

[rhino-preview] The owner asked on 2026-11-16 for @-targeting in the composer with a popup autocomplete, and reported on 2026-11-17 that it had not shipped. It was never filed; this issue files it. Under the owner's rule of 2026-12-06, a direct owner UI request is P0 and ships as soon as possible.

Today there is no popup, and targeting fails even by hand: a typed `@name` in a message box is delivered as plain words and notifies nobody, because only a real mention token naming a person's account stays live on the way out. The owner should never need to know an account id. Typing `@` in a message box should offer the people who can be mentioned, and picking one should send a mention that notifies that person and renders as their named link in the sent message, the way incoming mentions already render.

# Design

Typing `@` in a message box opens a popup listing mentionable people, filtered as more of the name is typed. The popup opens only for a fresh `@` token: not inside an email-shaped word, not after `!` (the thread-binding word is never hijacked), and not inside a code span. It closes when the token ends, when the caret leaves the token, on Escape, on blur, and on send.

Candidates in this first version are the distinct authors of messages the page already holds for the box's channel, people and bots alike, ranked with the open thread's participants first, then the most recent speaker, then by how much they have spoken. At most eight are shown. The reader's own accounts are never offered. A person who has not spoken in the messages the page holds is not offered yet; #2870 vibe-talk-mention-people-read lifts that limit from the server's cache without any new upstream reads.

Picking a person writes `@Name` in the box, in readable words, never a raw account token. At send time, each picked `@Name` is converted to the real mention for that person from the pick record the box carries; an `@Name` typed by hand with no pick behind it is sent exactly as typed. The pick record travels with the draft: it survives saving and restoring a draft on the same device, syncing a draft to another device, and undoing a send, so a restored draft still converts its picks and only its picks.

While the popup is open, the arrow keys move the choice, Enter and Tab pick it and never send, and Escape closes the popup only. Tapping or clicking a row picks it and keeps the reader writing in the same box. The popup floats without moving the message being read, above the box on a desktop and above the keyboard on a phone, in light and dark alike, with rows tall enough to tap and names on one line.

The channel box, the thread box, the inline reply box, the quick-reply box, and the call's typed box all gain the popup. The Discuss follow-up box does not: its words are a prompt, not a channel post. Channel completion, agent-name completion after `!`, and room-wide targets are out of scope; the outgoing policy keeps only person mentions live, and the popup offers only what will really notify.

# Acceptance Criteria

- Typing `@` after a space in the channel box opens the popup with exactly the seeded matching people as rows; typing more of a name narrows the rows to the exact matching count, in the ranked order.
- Pressing Enter with the popup open picks the highlighted person and sends nothing: the box holds `@Name` followed by the rest of the typed words, exactly.
- Sending after a pick delivers a message whose text holds exactly one real mention for the picked person, and the drawn message shows exactly one mention link with that person's name.
- An `@Name` typed by hand with no pick is sent as typed words: zero mentions in the delivered text.
- The pick survives the draft: pick, leave and restore the draft (including a draft synced from another device), then send — exactly one real mention is delivered. Undoing the send restores the words and the pick, and sending again still delivers exactly one real mention.
- The email-shaped text `a@b` opens no popup, `!@a` opens no popup, and an `@` inside backticks opens no popup: zero popups in each case.
- The reply box and the thread box behave the same in their own threads: pick, send, exactly one real mention in the right thread.
- On a phone and on a desktop, in light and dark, with the keyboard open and closed: the popup opens and closes without moving the message being read, rows are at least 48 pixels tall, and no error banner appears.
- All checks are counts and exact values with condition-based waits; no check waits on a clock or sleeps to synchronise.
- Focused checks of every touched area pass, stills cover phone and desktop in light and dark, and the change lands on the owner-UI focused path with the full gate following on the landed result.

# Notes

Related: #1722 vibe-talk-mention-link-not-clickable made incoming mentions real links and explicitly left popup work to this ask; #2870 vibe-talk-mention-people-read is the follow-up that offers people who have only been mentioned, not yet spoken. On a provider whose bridge defuses mention-shaped words, the delivered mention still posts; whether that bridge notifies for it is that bridge's behaviour and is not promised here. The mention a pick delivers is the same form a quoted reply already carries, so quoting a message that mentions someone keeps notifying them.

Resolution (2026-12-09 close pass): `778023cd4e` — typing @ offers people to mention and a recorded pick becomes a real mention (tests, stills and the undo fix included); people silent in the held window are explicitly #2870 vibe-talk-mention-people-read. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
