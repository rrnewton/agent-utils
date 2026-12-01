---
title: 'wrkslots-salvage-remote-then-delete'
status: open
priority: 1
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- reclaim
created_at: 2026-11-30T19:00:00-05:00
updated_at: 2026-11-30T23:09:00-05:00
---

# Description

wrkslots must reclaim slots deterministically, with no agent in the loop. Today nothing does. (The design study behind this issue was done against github/main at ab8219823; line numbers below are approximate, in `py/wrkslots/cli.py` at that commit.)

- `ttl-teardown`, the only agent-free salvage-and-delete path (about lines 32942-33062), is never scheduled. The example timer runs the finisher as a dry run, and the finisher lists teardown candidates but never applies them (about lines 56706-56722).
- `remove` pushes salvage only to remotes listed in `salvage_push_remotes`. Otherwise it keeps local bundles under `<control>/wrkslots-salvage/_by-commit` for ever (about lines 115-121), so salvage never leaves the host and the bundles grow without bound.
- The teardown push trusts git's exit code (about lines 32589-32596) and never reads the pushed ref back. It also ignores the salvage allow-list.
- Teardown's delete is a plain `rmtree` (about line 33058). It does not unmount, does not delete the slot's subvolume, and does not drop the slot's worktree registration.

The owner's rules for reclaim (2026-11-30, relayed by another team's lead):
- No new barriers to removal. "We have much more erred on the side of leaked disk space than we have accidental deletions of work." Agents that push often leave "little risk of losing meaningful code".
- Delete WHOLE top-level entities (a whole slot), never part of a checkout.
- No keep lists and no retention knobs.

# Design

1. The config names a SALVAGE REMOTE per repository.
2. A scheduled sweep applies deterministic reclaim to every slot past its teardown step.
3. For each repository in the slot, push every unpushed branch tip, plus the stash or a WIP commit of uncommitted work, to the salvage remote under a fixed ref scheme (for example `archive/<slot>/<date>/<branch>`; `ttl_rescue_ref_root` already supports `refs/heads/archive`). The push goes through the existing isolated push code, with a clean git config so no global `insteadOf` rewrite applies. Then VERIFY it by reading it back: the `ls-remote` sha must equal the local tip.
4. Only after every tip is verified, delete the WHOLE slot with `remove`'s physical delete: unmount, delete the subvolume, and drop ONLY that slot's own worktree registration, never a repository-wide prune. This depends on #2392 F1/F2.
5. A slot whose tips are all already on a remote skips the push and is deleted.
6. A one-time publish of the existing local bundles to the salvage remote. Each bundle is deleted once every receipt that names it has a verified ref.
7. Refuse only on a real proof failure: a push or read-back failure keeps the slot and reports it. Holds or handoffs on a slot past its teardown step are not refusals.

# Acceptance Criteria

- A sweep test: an unpushed tip is pushed to the salvage remote, read back, and then the slot is deleted.
- A slot whose tips are already on a remote is deleted without a push.
- A failed read-back keeps the slot and reports it.
- The existing local bundles are published, then deleted.
- No repository-wide prune anywhere in the path.
- Every wait is on a condition (owner rule 346).

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Related: #1293 (`ttl-teardown`), #2392 (F1/F2: physical delete and per-slot registration drop), #2597 (cargo homes), #2081 (census).

[opus 5] cl-census, 2026-11-30 (from the #2392 follow-up cold check, for this issue's physical delete): `_checkout_deletion_unproven` still treats ANY mount visible at a validate slot's fenced or canonical path as "the storage is here, so the missing checkout is really gone", without checking whose storage it is. An unrelated mount there (a tmpfs, another project's bind) would count as proof. The fix: accept the visible mount only when it is provably the slot's own storage: in the bind layout, the topmost mount is a bind of `<image>/<slot>` (the image's device, root `<image root>/<slot>`); for a per-slot image, a loop device backed by that slot's image file. Not folded into #2392's follow-up, because it needs the per-slot-image identity as well.
