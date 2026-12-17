---
title: 'vibe-talk-short-ref-forms: emoji and bare shorthand links where known'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:58:40.245997232+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner UI P0 via au030-coord: his own thread shorthand doesn't link in a sent message (C0CQFP0852S p1797460690580089). The exact cache text is literal ':thread:216' drawn dotted, so parsing works and resolution had nothing: this instance configures no short_refs_files, and that channel's bridge lives on another host. Vibe-talk should also link the emoji form a client may send, and narrow bare forms such as 'my 063' and 'reply 216' where the server knows the number, without linking versions, counts, dates or code, and without guessing where a number is both a message and a thread. Configure the local bridge files; remote numbers stay dotted until a snapshot route delivers them.

# Notes

Status, checked at d54e275c88: the renderer and the snapshot route both shipped, and this stays open for the configuration the owner's own case needed.

a966cbb1d9 links the literal tag, the emoji a client makes of it, and narrow bare forms such as my 063, thread 216 and reply 216, only where the server knows the number in that channel. A number that's both a message and a thread isn't guessed at, and versions, dates, ranges, fractions, small counts and code stay plain. Remote numbers have their route as well: 11d5756ef3 takes a bridge's whole short-reference document over the ingest credential, and d797a679fe makes agentctl offer it as an opt-in sink kind, with the route in both inventories since 467a47cc48.

Residue: configure the local bridge files on the owner's instance, enable the snapshot sink on the bridge that lives on the other host, and record here that the shorthand in the owner's thread links. The commits both say that half is deployment configuration and that no live sink was configured there, and the tree still carries short_refs_files only as a commented example, so main can't show his :thread:216 resolving.
