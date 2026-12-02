---
title: 'wrkslots-ttl-rescue-unscoped: ttl rescue must touch only the slot being torn down'
status: open
priority: 0
issue_type: bug
created_at: 2026-12-02T20:30:00.000000000+00:00
updated_at: 2026-12-02T20:30:00.000000000+00:00
---

# Description

`_execute_ttl_rescue` in `py/wrkslots/cli.py` (the deterministic rescue that `ttl-teardown` runs before removing a slot) lists every worktree of the checkout's repository with `git worktree list --porcelain`. In the normal wrkslots layout a slot checkout is a linked worktree of a shared repository, so that listing is every lane's worktree plus the coordinator's own checkout. The rescue then runs `git add -A` and a WIP commit (`wrkslots ttl rescue WIP <slot> <date>`) in each dirty worktree, pushes each worktree's HEAD, every other local branch (`for-each-ref refs/heads`) and the shared stash to the remote under `refs/rescue/...`, and writes an `--all` bundle when any push fails. A teardown of one slot therefore commits and publishes the unpublished work of every other lane sharing the repository. A consumer has halted every ttl-teardown on every host until this is fixed. The rescue also runs through `_GitVcs`, which strips every `GIT_*` variable, so `GIT_NO_LAZY_FETCH` cannot reach it on a partial clone.

An audit of the other rescue and salvage paths found them scoped: removal salvage (`finish` and friends) works per recorded checkout through a temporary index and pushes one commit to one ref; absent-agent salvage names one rescue ref per checkout and leaves a divergent local branch untouched; ownerless-clone rescue publishes one ref per unreachable object. Only the ttl path is unscoped, and `finish` does not call it.

# Design

Rescue exactly the worktree being torn down. The slot's own worktree is identified from the `git worktree list` output: the checkout itself must be listed exactly once, and a shared repository's main worktree (the first listed entry when several are listed) is never a slot's worktree. Only that worktree is committed in (its dirty state becomes the WIP commit) and only its HEAD is pushed. Branch ownership is proven, never assumed: in a standalone clone (exactly one worktree) the whole repository is the slot's own, so every local branch and the stash are rescued as before; in a shared repository only the branch checked out in the slot's own worktree is its own, and branches checked out elsewhere or nowhere, and the shared stash, are never pushed. Any layout that cannot be scoped this way refuses by name before any write, and every checkout of a multi-checkout slot is proven before any is rescued, so a refusal never follows a partial rescue. The bundle fallback in a shared repository holds only the slot's own ref (`--all` remains standalone-only, where every ref is the slot's own). Read-only Git calls run with `GIT_NO_LAZY_FETCH=1`, set explicitly because the Git boundary strips `GIT_*`, so a missing object on a partial clone fails closed instead of fetching. Pushes go to the checkout's configured remote; once the public-remote classifier of #2728 lands, every push here must go through it (a public remote must refuse), and until then that gap is noted in the code rather than papered over with a second classifier. No new persisted fields are introduced, so older readers see the same receipts; the only new refusal surface is fail-closed refusals of layouts that cannot be scoped, which add no barrier to removing a standalone or properly linked slot.

An interim guard landed first, as its own change: rescue refuses by name unless the listing holds exactly the slot's own checkout, so no shared layout can be rescued at all while the scoped rescue is prepared. The scoped rescue then replaces the guard's blanket refusal with the per-layout behaviour above.

# Acceptance Criteria

Tests use fixture and temporary repositories only, with no network. A shared repository with three linked worktrees, two of them dirty: rescuing one slot commits and pushes only that slot (the other worktrees gain no commit, their indexes and statuses are unchanged, and no ref is pushed for them); the main worktree and the shared stash are untouched. A layout that cannot be scoped (the checkout is the shared repository's main worktree, or is not listed at all, as when its Git metadata is missing inside a parent repository) refuses by name with nothing committed or pushed. The bundle written after a failed push in a shared repository holds only the slot's own refs. Read-only calls carry `GIT_NO_LAZY_FETCH=1`. The existing standalone-clone rescue behaviour, including its branches, stash and `--all` bundle, keeps working unchanged. An operator can find what a past unscoped run published, read-only, with `git log --all --grep 'wrkslots ttl rescue WIP'`, `git for-each-ref refs/rescue` and `git ls-remote <remote> 'refs/rescue/*'`.

# Notes

Interim guard and scoped rescue are separate commits so the guard can land first under its own gate. The Rust edition has no ttl rescue executor (only configuration documentation and validation for the rescue ref root), so the fix is Python-only.
