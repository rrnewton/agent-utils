---
title: 'warm-slot-timer: a slot kept past handoff expires on a strict timer'
status: open
priority: 2
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-20T05:37:23.607540252+00:00
updated_at: 2026-12-20T05:37:23.607540252+00:00
---

# Description

[galaxy-preview ephemeral030] Teardown at handoff is the default, and keeping a slot past that point should take an explicit request with a duration and a reason. TTL isn't this timer. It runs an abandonment ladder off heartbeat expiry and rescues uncommitted work three days later, which is a safety net rather than a cache policy.

A warm slot is a cache entry, so pressure beats the timer: least-recently-used first when the image passes its high threshold, with the receipt and the checkout rechecked before anything goes. Recycle already keeps caches while advancing the generation, and what's missing is the matchmaking that offers a warm slot for the same repository and a nearby base, plus the delegation a timer needs, since removal requires coordinator ancestry and `finisher` can therefore only plan retirement unattended.
