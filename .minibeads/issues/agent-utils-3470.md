---
title: 'system-raw-surfaces: hidden means one thing on the feed, layout and live'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-26T00:22:56.223933322+00:00
updated_at: 2026-12-26T00:22:56.223933322+00:00
---

# Description

[galaxy-preview mu-bigprogram] The raw-server half of #3453, split out when wrkbox decided scope wins over compiling. Classification, the store and the whole contract landed alone; this issue makes hidden mean the same thing on the feed, threads, layout, pins and live egress.

The checkpoint in custody already contains a version of this work, so the job is carving and reviewing it rather than writing it again. Layout's NULL-root hole is the sharpest item: an unanswered weekly root gets counted while the timeline hides it, which is worse than either state alone.

# Design

One resolved classification per channel, whose is_system ignores the flag, since showing changes rows and shouldn't give a thread read state. Counts follow rows, unread never includes system in either state, noise returns no kind for system, and read-state guards stop dismissal, bankruptcy and the channel cursor from writing marks. Live keeps system in the hub and cache and decides at egress per subscription.

The flag's spelling is settled in `system_threads.rs`, so this slice doesn't invent one: REST reads and both live streams take `include_system=true` or `include_system=false` as a query parameter, the streams at attach, and absent means hidden. This slice mustn't flip `system_messages_supported`, though. #3468 owns that, once search and the tools honour the flag too, because a server claiming it understands system messages while search still returns them unasked is the halfway state #3453 calls worse than either state alone.

Classification reaches the title only through `definition_week_of_root` and `definition_week_of_summary`, whose parser is private for a reason. A summary's title is usually derived from its root's first line — Slack summaries, cache-built lists and pinned threads all do that — and the fixed title fits easily inside the cut, so reading `summary.title` directly would class a long root discussing this feature, conversation and all. The summary entry point lets the root answer first and counts the title only when the root can't explain it; a rootless summary is trusted as a held name, which obliges whoever builds one to supply a held name, the root, or a neutral fallback. Layout sets the reserved bit 9 on the system rows a shown read carries, and such a row carries neither done nor noise. `LiveLabelsEvent` carries no class on purpose, so the egress filter looks its message id up in the channel's resolved classification itself, as the message-labels list does.

An unavailable store isn't an error here. The classifier treats it as title-only, following `noise.rs`'s precedent, and since it can't remember surfacing it re-derives it from the replies on every read: an owner's reply in the thread surfaces it for that read, every read. A validated caller also brings the week and root it can see when it records, because the store won't let a weaker title sighting fill a validated row in afterwards.

# Acceptance Criteria

- The sequence fixture passes: root alone, request, answer, owner reply, with dismissal and bankruptcy attempts between.
- The fixture carries a derived-title thread beside the real one — a long root with the fixed title on its first line, and one under a leading quote — and neither classes on any surface, summary lists included.
- No store configured still hides, shows and surfaces correctly, and the capability stays false.
- Layout and timeline agree at every step, hidden and shown.
- A shown page updates live, and a hidden one never receives the rows.
