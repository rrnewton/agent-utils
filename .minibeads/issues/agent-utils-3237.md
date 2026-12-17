---
title: 'vibe-talk-header-spill: a colon clause is not a title, and the slug yields'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T10:18:34.439603102+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 120 via au030-coord, verbatim: "I'm seeing some header line SPILL events... We tried to pack too much into the header of the message.. > 04:41 AM devbig449 agent-utils lead. That's the gap, honestly It was also a LONG thread slug and the whole line filled up and spilled turning into two lines and looking quite ugly. Something should be corrected/tuned there... That extra bit of the first message "That's the gap, honestly"... it has no reason to be promoted to the header as far as i can see. And it looks much uglier split from the rest of the sentence "neither place teaches it reliably." In this particular case I would just not have wanted that prefix in the header, especially as it resulted in the spill. (AND would have been one line if it combined with the rest of the sentence -- which means we didn't save a vertical line ANYWAY by this attempted promotion into the header."

Exact cached first line: "[devbig449 agent-utils lead] That's the gap, honestly: neither place teaches it reliably." heading.rs treated the colon clause as a title because the conversational guard covered . ? ! but not a colon, and the promotion width estimate in 14-rich-headers.css predates the slug badge, so a long slug wasn't counted. Promotion should happen only when it saves a line; optional content yields before time and author.

# Notes

Resolution: landed in 7a9f58e0b2 (vibe-talk 0.11.1), with the fixture's names scrubbed in b070439d00.

A colon clause is no longer a title, so "That's the gap, honestly: neither place teaches it reliably." stays one sentence in the body instead of splitting from the sentence it introduces and spilling the header. Without a time beside it, only a label qualifies — at most three words and no comma or semicolon — while short labels, timed titles, trailing titles and a parenthesised clock all keep working.

The promotion estimate counts the thread slug and the labels that share the line now, since it predated the slug badge and a long slug spilled a heading the estimate swore would fit. The slug yields first, truncating under a tighter cap wherever a heading shares the line. The page still doesn't measure layout to decide promotion, by design, so this is an estimate that counts its neighbours rather than a measurement; where the estimate is wrong, a promoted heading won't wrap inside itself, and the walk asserts it never spills by halves beside the controls on a phone and a desk in both schemes.
