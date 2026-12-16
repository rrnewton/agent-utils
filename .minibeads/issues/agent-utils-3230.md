---
title: 'vibe-talk-short-ref-forms: emoji and bare shorthand links where known'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:58:40.245997232+00:00
updated_at: 2026-12-16T22:58:40.245997232+00:00
---

# Description

[galaxy vt-snippet030] Owner UI P0 via au030-coord: his own thread shorthand doesn't link in a sent message (C0CQFP0852S p1797460690580089). The exact cache text is literal ':thread:216' drawn dotted, so parsing works and resolution had nothing: this instance configures no short_refs_files, and that channel's bridge lives on another host. Vibe-talk should also link the emoji form a client may send, and narrow bare forms such as 'my 063' and 'reply 216' where the server knows the number, without linking versions, counts, dates or code, and without guessing where a number is both a message and a thread. Configure the local bridge files; remote numbers stay dotted until a snapshot route delivers them.
