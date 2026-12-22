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
`<base>/<slug>/<slot>`, and links it as `build-out`. Agentctl calls that
gate when it creates a lane -- an interactive start, a headless start, or
a trampoline child, which it provisions again through the child start --
and that's the whole gate; a cloud lane runs on its own node and returns
before it. The designated top coordinator is the one named, temporary
exception, since it owns the registry and bridges today;
a slot-resident coordinator plus #3334 spawn-trampoline removes it.

Revive, restore and restart don't share the gate, so the owner's invariant
doesn't hold yet for every running agent. In Rust they replay a slot a
record already holds: a record made before strict mode, with no slot,
revives unslotted forever, while a slotted one is proved registered and
standing but isn't re-proved against its image mount or build cache, and a
recorded project box revives too. Adoption can't even record a slot, so an
adopted pane is always a violation, even one standing inside a provisioned
slot. `strict-check` reports the `no-slot` cases as provable, but nothing
stops the next restore from bringing one back the same way. Python is
stricter, because it can't provision and refuses its own start, adopt,
revive, restart and headless repair or migrate paths in a strict workspace,
but that over-refusal doesn't close the Rust path a team actually restores
with.

Activation therefore needs a decision this issue still owns: refuse a
pre-strict record at revive, or migrate it into a slot. Refusing on its own
would leave a team that turns strict mode on with lanes it can't recover
after a reboot, so the refusal needs a migration story beside it, and
adoption needs a slot option before it can be judged at all. Until then,
turning strict mode on gives every created lane a provisioned image slot
and reports the lanes that don't have one. The user guide and the harness
support matrix already say this; this issue used to claim the gate was
shared, and it was wrong.

Violations escalate by confidence. Provable ones notice, then speak louder,
then owe a pause only where a team opted in and the grace expired. Inferred
signals and could-not-check never pass a notice. Agentctl pause only holds
automation input, so suspension waits for #3334 rather than hand signals.

#3328 headless-slot-box was a dependency, not a footnote. Owner 139: "That
absolutely needs to be fixed." It's fixed far enough for this issue: a
headless lane takes a slot now, so strict mode gates a headless start in any
harness the wrapper runs, with the slot resolved and provisioned before any
record stands and only the harness child entering the box, rather than
refusing headless lanes by name as this issue used to say. Nobody has run a
strict workspace live yet, though. Headless no longer blocks a strict team;
revive, adoption, cloud and the gate cache gap below still do.

Gate cache gap, measured 2026-12-20: nested gate trees accumulated about
70 GB of rs/target and vibe-talk/target inside a slot image on home while
the build cache stayed nearly empty. Gate.py knows how to prune those two
checkout targets, but neither it nor validation reads the configured
build_cache_root or exports CARGO_TARGET_DIR and its vibe-talk equivalent
under <base>/<slug>/<slot>. Strict mode isn't complete until gates inherit
that routing by default and report when a step can't use it; relying on
each operator to remember the environment recreates this leak.
