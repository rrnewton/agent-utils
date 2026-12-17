---
title: 'vibe-talk-public-page: redo the public page around what native chat clients get wrong, plus a try-it page'
status: open
priority: 1
issue_type: task
labels:
- vibe-talk
- docs
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-12-11 20:02 ET: "Do we have a 'try vibe talk at meta' page/doc… I want to redo that vibe talk public page to be more focused on… what is bad about normal native slack/discord etc chat clients for vibing / how vibe talk fixes it."

There's no such page, and the public one hasn't moved. No commit touches `site/` after 2026-12-11, and `site/vibe-talk.html` last changed on 2026-11-17 (`5d99458d64`, "add setup routes guide and doctor check"). It still leads with clips and a supported-services table, with none of the points he named, and there's nothing for him to bookmark and hand to someone who wants to try it.

# Design

Rewrite the page around the argument rather than the feature list. Native clients assume a person is typing short messages to other people, and agent work breaks that in specific ways: long reports that don't fit a chat bubble, many parallel threads you can't see at once, no way to listen while driving, search that takes you away from the conversation, and read state that means "scrolled past" rather than "dealt with". Each complaint pairs with the vibe-talk answer he named, including the interleaved view, search as a filter, labelling, and the inbox, shown rather than asserted.

The try-it half is a separate, short page: what to install, how to pair a phone, and what to do when it doesn't work. Anything specific to one employer's infrastructure belongs in private deployment docs, so the public version should describe the generic path and link out for the rest.

Claims on the page have to be true of the current release. Several December features would make good material, and a few October ones no longer work the way the old page says.

# Acceptance Criteria

- The public page leads with what's wrong with native clients for agent work and how vibe-talk answers each point.
- A try-it page exists and someone can follow it from nothing to a paired phone without asking in chat.
- Every capability claim was checked against the current tree, and the page carries the vibe-talk version it describes.
