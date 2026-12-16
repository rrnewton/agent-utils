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
