---
title: 'output-removal-gate: uncollected state refuses teardown in both editions'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-20T05:37:23.609792468+00:00
updated_at: 2026-12-20T05:37:23.609792468+00:00
---

# Description

[galaxy-preview ephemeral030] #3341 made outputs declarable and collectable, and nothing stops a caller from removing a slot that never collected them. This slice closes that.

Finish should collect declared outputs first and record them in the handoff as collected, while undeclared ignored files keep refusing. That interaction is the real work, since a declared output in a checkout will almost always be an ignored file, and today finish refuses it, archives it locally, or records it as discarded, none of which is right for a file that's already in a durable store. Remove, retire-pending, and ttl-teardown then refuse undeclared, uncollected, changed, and stale-generation state by name. Both editions, because finish and remove route to Rust in the soak while slot-blockers and ttl-teardown stay in Python. The plugin also moves from an explicit argument into host configuration here, and host-specific values belong in the untracked local override, which accepts a fixed set of keys.
