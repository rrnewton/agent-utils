---
title: 'vibe-talk-system-messages: infrastructure traffic is hidden by default, not counted as read'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-25T13:05:19.584586399+00:00
updated_at: 2026-12-25T13:05:19.584586399+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase five of #3449 big-picture-glossary-program, and it lands before any definition request posts. The owner shouldn't see infrastructure traffic unless they ask for it, so the first request a deployment makes has to already be invisible.

Noise isn't this feature. A noise rule makes a message count as read, judged from its current text on every serve, which is right for a placeholder and wrong for a record: an edited envelope shouldn't change whether the owner sees infrastructure, and counting a request as read still leaves it drawn in the channel. Transcript threads are the precedent that fits, since the server classes them, the class is sticky in the store, and every raw surface excludes what the classifier classes while one view includes exactly that.

# Design

A system thread is a class beside the transcript class, with the definition thread as its first kind. The server classes it from its own record of the root it posted, then from a valid envelope posted by the configured vibe-talk sender, then from the fixed weekly title. Once classed, the whole thread is system traffic, answers included, because a reply there is infrastructure by where it stands. The owner is the exception: their own message in that thread surfaces it instead of joining the hidden record.

Hidden by default means the same thing everywhere. The feed, threads, unread counts and to-do list exclude system traffic from rows and counts alike, Discuss and Daily windows exclude it even when it's shown and name how much they left out, and search and agent tools exclude it unless asked. A summary that ingested its own definition requests would report infrastructure as news and then extract candidates from the envelopes.

One "Show system messages" control shows the thread where it stands, marked as system, and showing refetches with the flag rather than unhiding rows the page carried all along. The server owns the classification, so a phone and a desk can't disagree. Autoplay steps over a system message in both states, and fold-read has nothing to fold, because system traffic carries no read state at all. Bridge warnings stay where they are; they're auto-read, they sometimes want a person, and each later system kind should argue for itself.

# Acceptance Criteria

- One fixture thread is checked on every surface above, hidden and shown, including counts beside rows, Discuss coverage, search, autoplay stepping over a shown envelope, fold-read leaving it alone, and an owner's reply surfacing the thread.
- A week later, unhiding shows the whole exchange, because nothing archived or dismissed it in the meantime.
- Phone and desktop stills in both themes show the toggle and the shown thread, since a hidden-by-default feature is exactly the kind nobody notices is broken.
