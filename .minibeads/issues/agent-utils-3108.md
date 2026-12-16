---
title: 'wrkslots-submodule-subset: provision only the submodules a slot needs'
status: open
priority: 2
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-15T07:00:00-05:00
updated_at: 2026-12-16T00:00:00-05:00
---

# Description

Post-provision hooks are project shell commands. Create has no supported way
to skip them or name a submodule subset, so a slot needing one small
submodule can clone every submodule and fail when direct egress is denied.
Shared submodules avoid clones only where the primary module exists and pins
are present.

# Acceptance Criteria

- Create records an explicit submodule subset or no-submodules intent in
  its journal; hooks and recovery honour it, doctor names it, and an
  unlisted initialized submodule refuses rather than silently widening.
- Network routing stays the project's hook, because wrkslots must not learn
  one host's proxy.

# Notes

#2226 wrkslots-create-skip-post-provision-hooks covers the broader opt-out:
a recorded `--skip-post-provision-hooks REASON`, status visibility, and
re-provisioning a skipped slot on request. This issue is the narrower
submodule intent, so the two should be read together rather than either one
absorbing the other.

The first slice, wrkslots 0.14.0, is narrower than the acceptance above and
this issue stays open for the rest. An offline create now journals an empty
hook list in both editions, so it runs no post-provision hooks and recovery
can't quietly restore them, and create says how many it skipped. That's all
it does. There's no recorded submodule subset or no-submodules intent,
doctor doesn't name one, and nothing refuses an unlisted initialized
submodule.

It also doesn't make Python offline creates network-free, which matters
because denied egress is the reported pain. (The Rust create doesn't share
submodule object stores, so it has no pin prefetch to skip.) Create's
prepare step still runs `_prefetch_pinned_submodule_commits` unconditionally, and
`_ensure_pinned_submodule_commit` fetches a missing pinned commit and
refuses when the fetch fails. A slot whose shared module repository lacks
the pin can therefore still die before the hooks would have run. Closing
that gap — refusing by name, or honouring a subset so the pin isn't needed
— belongs with the subset intent itself.
