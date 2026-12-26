---
title: 'system-raw-surfaces: hidden means one thing on the feed, layout and live'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-26T00:22:56.223933322+00:00
updated_at: 2026-12-26T02:53:25.955637000+00:00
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

# Notes

## Cold review fold, 2026-12-25 ET: decisions, residuals and what the carve brought with it

[galaxy-preview] The checkpoint carve brought over more than this issue describes, and a few directions in the classification are choices rather than guarantees. Both belong here. A later slice shouldn't have to work out from the diff whether a surface changed on purpose, and "a hidden page never receives the rows" shouldn't stand unqualified where the server can't know a thread is infrastructure in the first place.

**An unknown root fails open, and that's the residual.** A reply rooted beyond the poller's seed, a root the copy hasn't applied yet, or a root that's simply nowhere findable — no store row, no held row, nothing in the hub, no summary carrying it — reads as ordinary work, and nothing retracts the row once the thread is recorded later. Classing at the producers and consulting the title candidates at egress narrow that to roots nothing can reach, which is a much smaller shape than the one the review found, but they don't close it. We aren't failing closed on it, because a root can be merely old: suppressing every reply whose root nobody can produce would hide ordinary conversation from before the copy began, and that would be its own bug wearing a safer name. An unavailable store and a store that can't answer still part ways as the design says, since only the second is a failure.

**A surfaced thread's suppressed rows come back by re-read, never by republication.** Both streams class a whole replay tail before deciding its first frame, so an owner's reply in the tail surfaces its thread ahead of the rows before it and a reconnect gets the exchange whole. Live is the other shape: when a frame surfaces a thread this connection already suppressed rows for, the stream sends a reset and ends, and the page re-reads. Republishing rows under fresh cursors would invent a second delivery rule for one case, while a reset already means exactly "your cursor can't describe what you're missing." A reset during replay now ends both streams for the same reason.

**Discuss and Daily aren't unchanged, whatever the changelog said.** Two changes rode along without belonging to any slice, and #3467 system-derived-exclude now says so in its own notes. A message summary classes its whole window and drops system neighbours from the context a model sees, while the target itself stands because it's an explicit ask, envelope included; that's derived-content exclusion, and it landed here rather than in #3467. Catchup moved under the same sentence. Its dismissal marks now resolve a classification and drop the system ones, so a definition exchange somebody dismissed before anyone classed it reaches Discuss as unread where it used to arrive read. Thread naming's provider sweep and the turn's recheck also landed here, with surfacing re-derived on both paths; #3467's notes carry the details and what's left there.

**Explicit pins and menu labels survive a transcript class, and `/messages` and `/page` don't.** A pin isn't a view: it's a record the owner made, and dropping it from the list left a revision counting a pin nobody could see or unpin, with no flag on the route to ask for it back. Pins and labels therefore leave out hidden system traffic alone, live labels events included, which restores what the base did. Transcript roots leaving `/messages` and `/page` is rows in a view, where the precedent applies, and the changelog names it because the CLI's `read_page` loses them too (#3468 carries that split).

**A stale held reply can surface a thread for good.** Surfacing re-derives from the copy, which is what makes a store-less server work at all, and a reply the copy holds may since have been deleted upstream while no relist has caught up. With a store the surfacing is terminal, so that thread stays ordinary even after the copy learns better; without one it surfaces on every read until the copy catches up. A cached reply standing in a page already carried the same risk, so this isn't a new class of mistake, and we aren't buying an upstream confirmation read for it. The downtime case has the mirror limit: if no read ever reached the stretch where the owner replied, no held reply exists to find.

**There is no validated caller yet.** The design above says a validated caller brings the week and root it can see when it records, because the store won't let a weaker title sighting fill a validated row in afterwards. That's an obligation on the request loop when it arrives, not a description of this tree. Nothing in production constructs an own record or a validated envelope — the envelope source is named and ranked and built by nobody — so the fixed title is the only signal that classes anything today, and the tests that pre-record an own-record row are exercising the merge, not a producer.

**The owner's explicit Mark read in isn't guarded, by design.** That's the owner telling the source provider where they've read to, and a server second-guessing it would leave the provider's cursor behind what they just asked for. The decision covers the explicit ask alone. It says nothing about the automatic paths that move the same cursor, which don't carry the owner's intent with them and have to argue for themselves.

**Forum names live in the copy now, so no store requirement was needed.** The message cache keeps the name a provider holds separately, only where the root can't explain it, and the resolver reads it in the same snapshot as the title candidates and the thread records' joins. A store-less server hides, shows and surfaces a forum thread from that, and a post hook notes every joined thread in case the class arrives later. What a restart still loses is a surfacing only this process knew, since a landed post went out as the bot.

**Counts recount from evidence.** A provider page carries the threads it counted `has_threads` from and the thread ids behind All's shortfall notice, and ops teaches that list before the page's rows and recounts both. A bridge can't name what it counted, so its recount falls back to the copy beside the page; an ordinary thread off the page that the copy doesn't hold won't count there. Partial rows don't teach: a push snippet equal to the fixed title stands as ordinary until a read proves it whole, which keeps a first sight consistent instead of right in one surface.

**Recording degrades, loading fails closed.** A store that can't answer a load still refuses the read, because showing infrastructure as work is the failure this feature exists to prevent. A recording the store refuses, or one malformed candidate, keeps the decision in memory rather than taking the channel away.
