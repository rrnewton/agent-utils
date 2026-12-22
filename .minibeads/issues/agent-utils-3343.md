---
title: 'warm-slot-timer: a slot kept past handoff expires on a strict timer'
status: open
priority: 2
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-20T05:37:23.607540252+00:00
updated_at: 2026-12-20T09:26:09+00:00
---

# Description

[galaxy-preview ephemeral030] Teardown at handoff is the default, and keeping a slot past that point should take an explicit request with a duration and a reason. TTL isn't this timer. It runs an abandonment ladder off heartbeat expiry and rescues uncommitted work three days later, which is a safety net rather than a cache policy.

A warm slot is a cache entry, so pressure beats the timer: least-recently-used first when the image passes its high threshold, with the receipt and the checkout rechecked before anything goes. Recycle already keeps caches while advancing the generation, and what's missing is the matchmaking that offers a warm slot for the same repository and a nearby base, plus the delegation a timer needs, since removal requires coordinator ancestry and `finisher` can therefore only plan retirement unattended.

## Progress

[galaxy-preview ephemeral2] The first slice landed in wrkslots 0.28.0, and this issue stays open for pressure eviction, warm matchmaking, and the delegation.

`wrkslots warm request` records a generation-bound deadline under `control/warm/` for a slot that already is a cache entry: a finish handoff, declared outputs collected and current, no hold, a matching retirement-queued handoff read, and no blocker beyond live processes. The duration and the reason are both required with no default, and a week is a bound rather than a measured policy, since requests and renewals are only now countable and nobody has measured a recycle hit rate. One blocked reason in the retirement derivation covers the queue, `retire-pending`, and the finisher, Rust's retirement queue reads the same record in the same words, holds keep precedence, and `ttl-teardown` refuses a warm slot by name while `ttl-report` shows `blocked: warm`. An unreadable record blocks by name the way an unreadable hold does, and it doesn't expire on its own.

Expiry lifts the block and does nothing else. A coordinator-run sweep then removes the slot through ordinary remove with every guard intact and the outputs gate included, so no new deletion code exists. `warm report` rechecks everything and classifies each record warm, expired-ready, expired-blocked, invalidated, unreadable, or stale, expired first and least-recently-used leading, with the disk signals that exist and no invented threshold. Re-running the request is the only renewal and it appends history, while no read renews anything and `last_used_at` stays seeded at the first request until something records a real use.

What remains is the larger half of the description. Nothing evicts a warm slot when the image passes a high threshold, so pressure doesn't beat the timer yet. Nothing offers a warm slot for the same repository and a nearby base, so recycle is still chosen by hand and no receipt says whether a lane started warm. And nothing deletes a slot unattended, because removal requires coordinator ancestry and the finisher can therefore only plan retirement on a timer; that delegation is #3334 spawn-trampoline's to provide. Warmth also doesn't gate a direct remove, deliberately, and `--coordinator-authorized` is still self-asserted, with `--coordinator-pid` adding an ancestry check when it's passed.

No real slot has been kept warm or torn down by any of this. The evidence is disposable registries with a fixture store plugin, where an expired warm slot retired through ordinary remove in the same sweep that didn't attempt a warm one.
