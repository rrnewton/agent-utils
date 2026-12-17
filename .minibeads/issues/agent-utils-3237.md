---
title: 'vibe-talk-header-spill: a colon clause is not a title, and the slug yields'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T10:18:34.439603102+00:00
updated_at: 2026-12-17T10:18:34.439603102+00:00
---

# Description

[galaxy vt-snippet030] Owner request 120 via au030-coord, verbatim: "I'm seeing some header line SPILL events... We tried to pack too much into the header of the message.. > 04:41 AM devbig449 agent-utils lead. That's the gap, honestly It was also a LONG thread slug and the whole line filled up and spilled turning into two lines and looking quite ugly. Something should be corrected/tuned there... That extra bit of the first message "That's the gap, honestly"... it has no reason to be promoted to the header as far as i can see. And it looks much uglier split from the rest of the sentence "neither place teaches it reliably." In this particular case I would just not have wanted that prefix in the header, especially as it resulted in the spill. (AND would have been one line if it combined with the rest of the sentence -- which means we didn't save a vertical line ANYWAY by this attempted promotion into the header."

Exact cached first line: "[devbig449 agent-utils lead] That's the gap, honestly: neither place teaches it reliably." heading.rs treated the colon clause as a title because the conversational guard covered . ? ! but not a colon, and the promotion width estimate in 14-rich-headers.css predates the slug badge, so a long slug wasn't counted. Promotion should happen only when it saves a line; optional content yields before time and author.
