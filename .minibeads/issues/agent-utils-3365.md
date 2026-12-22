---
title: 'eden-precreated-redirections: create redirects a build tool''s output into the slot before the tool can claim host scratch'
status: open
priority: 1
issue_type: feature
assignee: mu-condor
labels:
- wrkslots
- eden
created_at: 2026-12-22T21:36:44+00:00
updated_at: 2026-12-22T21:36:44+00:00
---

# Description

[galaxy-preview mu-condor] A build tool that runs `eden redirect add`
itself during a build gets a target the daemon derives under host
scratch. That output sits outside the slot's record and teardown, it
spends host disk nobody accounts for, and ordinary removal then
refuses the slot because the live target isn't recorded storage.
Create already solves this for clone-time redirections, so the fix
belongs there rather than in a project hook, which Eden checkouts
skip anyway.

# Design

`configuration.eden_precreated_redirections` is a bounded list of
top-level checkout paths, validated the same way in both editions
while Eden creation stays Python-only. After the clone, create adds
each path the clone didn't already redirect through the slot's own
`--config-dir` and with `--strict`, re-lists the daemon's
redirections, and lets the one existing loop retarget the whole list.
There's deliberately no second linking mechanism to drift.

The destination rule doesn't change either, which matters more than it
sounds. `buck-out` goes to the slot's scratch root where a build cache
root exists, and that root carries no per-slot quota, while everything
else lands at `<slot>/<path>-target`. Mirroring `buck-out`'s
destination would only have moved the output between two unwatched
places.

Custody isn't a hard cap, and the documentation says so plainly.
Ordinary files spend a configured slot quota, but a btrfs subvolume
the tool creates inside the target gets its own unlimited qgroup
under simple quotas. A hand-run slot measured exactly that: 32 MiB of
ordinary output moved the slot qgroup by the write, and another 32
MiB in a child subvolume left the slot qgroup untouched. Layer
subvolumes are therefore bounded only by the worktrees image, they
can fill it and give neighbouring slots ENOSPC, and teardown reclaims
them with the slot. A hard per-slot ceiling would need a different
substrate, such as a per-slot image for the target, and that's a
separate decision rather than something to smuggle into a redirection
key.

# Acceptance Criteria

- A configured path the clone didn't redirect is added through the
  slot's own `--config-dir`, retargeted into the slot, recorded, and
  accepted by removal's ownership proof, in the symlink and in-image
  bind forms alike.
- A clone-time bind isn't added again. Another kind, a failed add, an
  add the daemon doesn't list as a bind, and a fresh list that doesn't
  carry the clone-time redirections whole all roll the create back.
- Nested, dotted, duplicated and oversized lists refuse at config
  load in Python and Rust alike.
- The guide and changelogs state the quota limit at its real strength,
  plain-directory slots and `buck-out` on scratch included.
- No consumer configuration or live slot changes with this issue. The
  configuration follows separately, and the first real slot after it
  lands gets its redirect list read back before lanes trust it, since
  no patched create has run against a shared registry and no layer
  build has exercised root-owned or read-only files at teardown.

The number is surveyed rather than assumed. After a fetch, 1,944 refs
held issue files through #3364 apart from a #9999 audit placeholder
that claims no number, no commit body cited #3365, and none of 478
worktrees held its file. Wrkslots takes 0.29.0 for the same reason:
main is at 0.26.1, in-flight series already claim 0.26.2 through
0.26.4, 0.27.0 and 0.28.0, and no ref tip or worktree claimed 0.29.
If this lands before those series, they'll renumber above it.
