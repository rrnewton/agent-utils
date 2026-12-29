---
title: 'mobile-thread-list-blank: a phone leaves no blank space above the thread list'
status: closed
priority: 0
issue_type: bug
assignee: devbig449/wrkbox-ui180
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-29T15:04:59.610380683+00:00
updated_at: 2026-12-29T18:11:17.140363066+00:00
closed_at: 2026-12-29T18:11:17.140363066+00:00
claimed_at: 2026-12-29T15:04:59.613623105+00:00
claimed_until: 2026-12-31T15:04:59.613508883+00:00
---

# Description

[galaxy-preview] Owner UI P0, chat item 180 (message 155, 2026-12-29T13:42:36Z, screenshot F0D0XDL9W1F), in his exact words: "Spacing is also weird on mobile. You can see that above the word thread list there is empty blank space for no reason". It came two minutes after item 179, where he describes a mobile search and "a little bar at the top where I can filter the results on Main or in threads etc", so the search is the state to measure first. F0D0XDL9W1F itself stays unreachable: the printed file command needs a token bare, and with the app environment sourced it answers 502 file_unavailable, files.info unknown_method through the shim, with no cached copy on hand.

The blank above the title was the bucket panel's reserved head room. At phone width the stylesheet always reserved two rows of chips, but whether three chips share a line turns on the counts and on the phone's own font. In a phone font they fit one line at 412px, and the reserved second row stood as 54px between the panel and the heading, 67px above the words "Thread list"; this host's wider font reaches the same state at 460px. Larger type went the other way, with the panel wrapping to three rows at 360px and covering the heading. The room is now the rows the panel actually took, measured where the chips are drawn and again whenever the panel resizes, with the width's guess kept only until a panel can be measured. A search carried in from All also kept the long count's own line, so "1 of 3 threads" grew the bar a third row into the panel; the cards' count is the short form and says so now.

The heading wrap below the title was real too, and its compaction stays: packed at 360px the order chip took a second line by itself, and Unpacked made three lines at ordinary phone widths, because #2691 vibe-talk-thread-list-pack-unpack-last-k gave the All and Last K controls a whole line below a chip that had already wrapped. The chips stand closer on a phone and the scope controls flow with the rest, so packed is one 44px line and unpacked is 93px on two. The chips keep the height they had, 31.7px in Chromium, and the K field keeps 44px under a finger; what the compaction spends is about 3px of inline padding on each chip and a little gap, which is the price, stated rather than hidden.

Measuring the room mustn't move the cards under it, and the first version of this fix did. A cold reviewer scrolled a 460px list, changed the counts so the chips wrapped onto a second row, and watched a card slide from 182.9 to 229.3px while the list's scroll position never changed; the packet beside that fix claimed the reader kept their row, and that claim was false for the side list. The hold a head change went through kept Main's row alone, and this room is padding inside Main's scroller but outside the thread list's, so the list's whole window slides. That one hold now keeps both: it measures what the list's content did in the viewport after the change and corrects by exactly that through the scroll owner, which is what makes the foot come out right in both directions instead of counting the browser's clamp twice. At the very top there's no hold, as Main has none, and near it a room that shrinks by more than the reader had scrolled clamps at the top, because that's the list's own end. Two columns carry no bucket padding on the side column, so the same measurement moves nothing there.

Everything else above the title took only its own room when I measured it: a closed list in every order and pack state, banners and the dismissed marker one at a time and together, the freshness line, search open, pending and settled, Main rows, scroll positions, the control bar at the top, a 47px safe-area inset, keyboard height, and landscape. What closes this without the screenshot is that one measured state matches his words exactly and the rest don't; if his phone still shows a blank on the deployed build, that's a new issue with a picture somebody can open.

# Acceptance Criteria

A browser walk at phone sizes in both schemes measures the chrome against the heading and the title's words, freshness, and the first card, and it fails on the old page at the blank row. The same walk scrolls a long thread list for real and changes the query so the server's counts wrap the chips one way and unwrap them the other, holding a named card that's whole on the screen to its place in the viewport, at the foot and at the first reservation too, with the top and two columns beside them; it fails on the page that measured the room without holding the list. Focused and full voice_page, stills, and a cold packet.
