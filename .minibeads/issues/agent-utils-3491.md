---
title: 'handoff-filesystem-boundary: a boxed agent cannot write its handoff from its private home layer'
status: closed
priority: 1
issue_type: bug
assignee: mu-coord
labels:
- wrkslots
created_at: 2026-12-28T19:36:00+00:00
updated_at: 2026-12-28T19:36:00+00:00
---

# Description

[galaxy-preview] The boxed-slot pilot found this live rather than in a fixture (OWNER418): a handoff written in the private home layer refused as indeterminate Git provenance, because `_ancestor_git_marker` walked every ancestor while Git's own discovery stops at a filesystem boundary. Inside the box, an lstat of `/home/.git` across the autofs boundary returns EPERM. The host half would have refused next, since the relay's re-judgement of the layer file found the harness marker across the state image boundary and called it a marker Git rejected. The relay tests couldn't see either half, because they use a `/tmp` source and a project that isn't a Git tree.

Both editions now stop the walk when a directory's device differs from the source parent's, before inspecting that directory's `.git`. The mountpoint itself still gets judged, so a marker in the layer root keeps refusing, and same-device behaviour is whole, stale-marker refusal included. A source inside a worktree still refuses, because a checkout's `.git` stands on the checkout's own device, and an ancestor directory that won't stat at all still refuses, fail-closed. Neither edition lets a caller widen this: both drop every `GIT_*` variable before `rev-parse`, so `GIT_DISCOVERY_ACROSS_FILESYSTEM` never reaches Git and the walk can't disagree with it. A same-device bind mount keeps the old judgement, which matches Git's device test rather than inventing a mount-aware one. The guide also stops saying writing registry commands run outside the box, which its host relay section had contradicted since the relay landed.

Two limits stay named. The other ancestor walk, `_has_ancestor_git_marker` for the local config override and its Rust mirror, still crosses boundaries the same way; it wasn't this change's scope, and it wants its own look. The Rust marker read also treats any `symlink_metadata` error as absence where Python refuses, so a same-device marker that won't lstat still diverges between editions. That gap predates this fix and needs its own differential case rather than riding along.

Closed by the commit that carries this file. The new tmpfs-boundary lifecycle test failed on the old code with "Git rejected ancestor marker" and passes now, beside the stale-marker test refusing on the same device, and the Rust differential of the same shape passes too. With the patched manager, the pilot lane wrote its handoff and released its slot from inside the box, both exit 0 through the relay. The full gate is still owed before landing.
