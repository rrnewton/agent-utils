---
title: 'buck-out-cache-root: the slot build-cache root gains buck-out on scratch'
status: closed
priority: 2
issue_type: task
assignee: wrkbox
created_at: 2026-12-09T11:30:00.000000000+00:00
updated_at: 2026-12-09T16:00:00.000000000+00:00
---

# Description

buck-out-cache-root: the slot build-cache root gains buck-out on scratch

Owner buck-out decision (option ii): lane buck-out lives in the scratch image beside the cargo target roots and the kache store, not inside the worktrees image. The wrkslots slice: the per-slot build-cache root derivation (#2946) gains a buck-out root under the slot's scratch root; Eden fixup targets it (bind preferred under #2975, symlink fallback recorded); remove deletes the root with the slot and verify_removed checks target-gone at the scratch root; clean-caches accounts buck-out bytes separately from cargo (build_cache_bytes split cargo/buck-out). Buck2's own cache also lands on scratch (path + config line named in the create report). F.1 evidence: buck-out 21.0 GB on the scratch loop, intra-buck-out stash/art copies dominate dedupable bytes (hardlink materialization setting checked in the same slice).

Renumbered from #2970 (collided with token-at-rest-hashing).

Landed: b7a13089b with the Eden C train (#2975).
