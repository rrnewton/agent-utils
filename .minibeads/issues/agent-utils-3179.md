---
title: 'wrkslots-core-worktree-removal: removal leaves the shared module pointing at a deleted fence'
status: open
priority: 1
issue_type: bug
assignee: mu-shadow
labels:
- wrkslots
created_at: 2026-12-17T23:35:02.134079+00:00
updated_at: 2026-12-17T23:35:02.134079+00:00
---

# Description

[galaxy mu-shadow] A slot's shared submodule is a linked worktree of the primary's module repository, but the nested repair after a fence rename wrote `core.worktree` with plain `git config`. That write lands in the common config even under `--git-dir=<linked admin>`, so removal pointed every worktree of the shared module at the fenced slot and then deleted it. Git afterwards failed in each sibling slot with `Invalid path ... No such file or directory`, and the team that hit it repaired the shared config by hand.

# Design

- The repair tells a linked worktree from a private clone by the admin directory's `commondir`. A linked checkout's location lives in its own `gitdir` link, which is the only file the repair repoints.
- A private clone keeps the `core.worktree` write, because it lands in its own config.
- The repair also removes a `core.worktree` an earlier fence left in the common config, but only where shared preparation already holds the main checkout's value in `config.worktree`. Without that held value the shared one may be the main checkout's own, so it stays.
- The Rust edition doesn't repair nested repositories, so it never made this write and there's no mirrored writer to fix.

# Acceptance Criteria

- A regression removes one of two shared-submodule slots and then runs Git in the source submodule and the sibling slot, with no `core.worktree` in the shared config.
- The regression fails on the old code with the incident's own error.
