---
title: 'vibe-talk-discord-bridge-open-threads: the Discord bridge opens new threads, not only replies in place'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- agentctl
- chat
created_at: 2026-12-06T14:05:00-05:00
updated_at: 2026-12-06T14:05:00-05:00
---

# Description

[rhino-preview] The owner asked (2026-11-15) that the Discord bridge can open new threads, not only reply in place. It is a direct owner request, so it is priority 0 and ships as fast as its dependencies allow.

Today the bridge's Discord provider speaks a thread as a chain of replies to the thread's root message. A send into a thread posts a reply to the root in the channel, and the provider never creates a native Discord thread. A reader in Discord sees reply chains where a thread should be. A native thread opened in Discord itself is not seen by the bridge at all, because the provider reads only the configured channels, and a thread's messages live under the thread's own identity.

The chat viewer already opens a native Discord thread when the first reply is posted into a text channel thread, and that behaviour stays. In a Discord channel that contains only threads, such as a forum channel, the viewer can reply inside existing threads but cannot open a new one: a top-level post there is refused with a notice to open a thread, and no control opens one.

# Design

Two slices land separately under this issue. The bridge slice goes first and is gated before landing, because it changes bridge delivery. The viewer slice follows on the owner-request fast track for interface changes.

**Bridge slice: true Discord threads.** The Discord provider gains the thread calls the viewer already proves: read a thread, create a thread from its root message with a name taken from the root's text, reuse the thread when creation reports it already exists, and post into the thread itself. A send into a thread first makes sure the native thread exists, then posts inside it. The acknowledgement line for a request posts in the same place the request sits, inside its thread when it has one. Relay receipts are threaded sends, so a receipt lands inside the native thread with its envelope text untouched.

No message is ever dropped for a thread-permission failure. When thread creation is refused for missing permission, the send falls back to posting in the channel, as a reply to the root where a root exists, and the fallback is announced, never silent: the posted text carries the visible note `[agentctl chat bridge] WARNING: could not open a thread here (missing permission); posted in the channel`, with the tag in the bridge-authored tag form and the words after it in italics, and the provider logs a warning saying the same. The note wording lives in one place. A relay post whose envelope must stay whole keeps its envelope untouched and carries the note as its own following post instead. Once the permission is granted, the next threaded send opens the thread; nothing needs repair by hand.

Inbound, the provider also reads the native threads of its configured channels. It learns each channel's guild from one channel read when it starts, lists active threads each poll, and reads messages only from threads whose latest message has moved past what it already holds, so an unchanged thread costs no read. A message inside a native thread belongs to the same bridge thread as replies chained to the same root, so a conversation that began as a reply chain and continues in a native thread stays one bound thread. Admission, addressing and relay classification are unchanged. A thread that is archived leaves the active set and stops being read. Opening a bound thread needs no new bridge core behaviour: the binding acknowledgement is the first threaded send, and it opens the native thread.

The provider documentation gains the create-threads permission beside the send-in-threads permission it already names, and its thread description covers native threads beside the reply chains that predate them.

**Viewer slice: open a thread in a thread-only channel.** The viewer's provider contract gains an open-thread operation that a provider refuses unless it supports opening threads. The Discord provider supports it in thread-container channels: one creation call makes the thread with a name and its first message, and the answer is checked to belong to the channel asked for. Text channels keep today's behaviour, where a top-level post is the root and its first thread reply creates the thread; opening is refused there with a plain reason rather than silently posting something else. A missing-permission refusal surfaces the same sentence thread creation already uses, naming the permissions the bot needs.

The viewer's send path carries an open-thread post with its title and text under the same send-deduplication discipline as other sends, so a retried send opens one thread, never two. In a thread-container channel the channel composer gains a title field beside its one Send; sending opens the thread and then opens that thread in view. Other channels draw no title field. The composer keeps one primary Send, short labels, full-size touch targets, the page spacing scale, and a dark-mode surface matching the message cards.

# Acceptance Criteria

Bridge slice, all with counted calls on a fake provider and no timing assertions:

- A first threaded send makes exactly the calls read-thread, read the root for its name, create-thread, post-in-thread; a second send to the same thread reads the thread and posts, with the create count still one.
- A creation race that reports the thread already exists reads again and posts exactly once in the thread.
- A permission refusal on creation posts exactly once in the channel as a reply to the root, with the warning note present in the posted text and a warning logged; the create count is one and no message is lost.
- A long threaded send creates the thread once and posts every part inside the thread.
- A relay receipt send creates the thread once and posts the receipt inside it with the envelope text byte-identical; on a permission refusal the envelope posts untouched and the note follows as its own post.
- A message inside a native thread produces exactly one bridge event for the thread rooted at the same root as a reply-chained message, and the two forms yield the same thread identity.
- A thread belonging to another channel produces no events; each poll lists active threads once per guild, and a thread whose latest message has not moved costs no message read.
- After a restart, messages already past the held position produce no new events.
- End to end on the fake: opening a bound thread posts one root, its acknowledgement opens the native thread, the agent's reply posts inside it, and the owner's reply inside the native thread reaches the bound agent exactly once.
- When no guild can be learned, active-thread listing is never attempted and reply-chain behaviour is unchanged.
- The existing Discord provider test suite passes.

Viewer slice, counted assertions only:

- Opening a thread in a thread-container channel creates exactly one thread and one root message, and the answer carries both; the same send retried under its key creates nothing more.
- Opening in a text channel is refused with no provider call; a permission refusal shows the named-permissions sentence and lists no new thread afterwards.
- The page draws one title field in a thread-container channel and none in a text channel, whose send body is unchanged; an empty title sends nothing and says the title is missing.
- In a real browser against the fake: opening a thread grows the thread list by one, the new thread opens, and a reply inside it posts exactly one message there, with no error banner.
- Evidence stills cover phone and desktop, light and dark, keyboard open and closed, with the changed composer in each state, and the build record names the page assets served.

# Notes

Related: #516 discord-start-thread (first-reply thread creation in the viewer, done), #185 reply-new-thread (the Reply start choice), #1052 post-to-main (a quote-reply that starts a clean top-level thread), #1587 agent-teams-relay-discord (the Discord provider this completes), #2817 agentctl-chat-bridge-authored-prefix (the tag form the fallback note follows), #2812 vibe-talk-thread-card-bound-agent (bound-thread cards; the viewer slice bases after its first part).

Known limits: replies posted as a chain before this change stay in the channel; Discord cannot move them into the thread opened later, and the bridge treats both forms as the one conversation. A thread the bridge opens is named from its root's text; renaming threads is not part of this issue. Threads in channels the bridge is not configured for are never read.
