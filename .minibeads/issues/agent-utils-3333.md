---
title: 'strict-agent-creation: every created agent gets an image slot and build cache'
status: open
priority: 0
issue_type: feature
assignee: storage030
created_at: 2026-12-20T05:30:00+00:00
updated_at: 2026-12-20T05:30:00+00:00
---

# Description

[galaxy-preview storage030] Owner 136-139. "The creation of a subagent needs
to be quite tightly bound to this fundamental primitive of allocating a
worktree slot, which always needs to be in a nested image... every created
agent needs a corresponding directory created in the build output image,
which it may symlink to from its slot. These invariants must be met every
time for every agent." Sub-coordinators included: "every agent we create
within a team really should be confined to its slot as a basic primitive and
then we should find other workarounds for whatever we need."

`strict_disk: true` in `.wrkslots.yml` is the one declaration, because
wrkslots owns the image, cache root, and isolation. `wrkslots
strict-provision` proves a registered slot on an image mount, creates
`<base>/<slug>/<slot>`, and links it as `build-out`; agentctl's manager
starts call it, so creation, revive, and restore share the gate. The
designated top coordinator is the one named, temporary exception, since it
owns the registry and bridges today; a slot-resident coordinator plus #3334
removes it.

Violations escalate by confidence. Provable ones notice, then speak louder,
then owe a pause only where a team opted in and the grace expired. Inferred
signals and could-not-check never pass a notice. Agentctl pause only holds
automation input, so suspension waits for #3334 rather than hand signals.

#3328 headless-can't-take-a-slot is a dependency, not a footnote. Owner 139:
"That absolutely needs to be fixed." Strict mode refuses headless lanes by
name meanwhile, and this series isn't done for a strict team until that lane
lands.

Gate cache gap, measured 2026-12-20: nested gate trees accumulated about
70 GB of rs/target and vibe-talk/target inside a slot image on home while
the build cache stayed nearly empty. Gate.py knows how to prune those two
checkout targets, but neither it nor validation reads the configured
build_cache_root or exports CARGO_TARGET_DIR and its vibe-talk equivalent
under <base>/<slug>/<slot>. Strict mode isn't complete until gates inherit
that routing by default and report when a step can't use it; relying on
each operator to remember the environment recreates this leak.
