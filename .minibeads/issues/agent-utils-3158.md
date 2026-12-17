---
title: 'team-pin-symlinked-bridge-state: carry the helper through a linked bridge state'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-17T15:22:03+00:00
updated_at: 2026-12-17T15:22:03+00:00
---

# Description

[galaxy-preview] The first deliberate team-pin bump on a bridge whose unit
names its state through the old link failed inside the outbound helper
write with `Not a directory`. The watcher had already moved, and the
deploy rolled the bridge and the team's `current` link back, so the pin,
the watcher, and the bridge ended up naming different commits.

`chat migrate-state` leaves that link on purpose, and the bridge's own
command line follows a link this user owns, so the unit spelling is
valid. Services discovery kept the spelling instead of applying the same
rule. The durable writer renamed `bridge.json` into place and then opened
the link itself without following it to sync the directory, which is where
the run failed: the write had landed, but the transaction could only call
it a failure.

The number was checked free below the 3200 block against current `main`,
local branches, and worktrees before this lane started. Assembly may still
renumber it beside parallel lanes.

# Design

Discovery resolves a bridge state through `follow_own_link`, the exact
function `--bridge-state` uses. A link this user owns gives the real
directory, and anything else stays as given for the state's own checks to
refuse. The unit's definition and arguments don't change, so the deploy
doesn't rewrite an operator's unit around a link that works, while the
census, the state lock, the backup, the helper write, the rollback script,
and the health check all name the directory the bridge itself opens.
Fixing it in discovery rather than at the write also means the digest
authority check can inspect a migrated state at all, since the runtime
refuses a linked root.

The directory link is the bridge's contract, and a linked `bridge.json`
isn't. The runtime opens that leaf without following links, so the census
now calls a linked leaf unreadable instead of judging a document outside
the proved state. The write path reads it again under the state lock with
`O_NOFOLLOW` and reads from the opened file, which catches a leaf swapped
after the census. Nothing writes through a link after that read either:
the atomic write renames over the name itself, and `ROLLBACK.sh` copies
with `--remove-destination`, so a leaf planted since the run is replaced
rather than followed.

The durable writer loses its half of the trap too, because discovery
covers the bridge and not every caller. Its directory sync follows a link
that names the directory, as the temporary, the rename, and the Python
edition's `_fsync_dir` already do; refusing the sync protected nothing,
since the write had landed. The boundaries don't move. Private directories
are still proved without following links before a write, entries keep
`O_NOFOLLOW`, and temporary cleanup, the one path that deletes, still
refuses a linked directory. No ownership check goes on the sync either,
because callers sync the unowned parent of a directory they just created.

A parallel branch fixed only the writer for #3109
team-pinned-agentctl, at `70eee6b0`, and this change retires it by
reference rather than landing both. That branch would have carried the
live bridge, whose state holds neither record directory, but a migrated
bridge holding gap-retry or boundary records would still have blocked in
the census, and a linked leaf still read through the census, the backup,
and `ROLLBACK.sh`. Its writer regression is folded in here, with the
cleanup case turned around to prove deletion keeps its boundary.

# Acceptance Criteria

- A team-pin apply carries the outbound helper and restarts a bridge whose
  unit names its state through a link this user owns. The link and the
  unit spelling stand afterwards, the report names the real directory, and
  a fresh status reads converged.
- A `bridge.json` that's a link at the census blocks by name, and the
  document outside the state keeps its bytes.
- A leaf swapped for a link between the census and the bridge's turn
  leaves the bridge untouched, holds `current`, and doesn't touch the
  outside document.
- A linked state holding gap-retry records is inspected in the real
  directory, so its digest authority is judged on the records rather than
  refused at the link.
- A durable write through a linked directory lands whole, a link planted
  inside is neither read nor written through, and temporary cleanup still
  refuses the linked directory.
- No live unit is hand-edited and no apply is rerun as part of this change.
  The fix lives in the deployer, so pinning it isn't enough by itself:
  an old `current` running `--apply` would discover the state the old
  way and fail in the same place. The team that hit it bumps its pin to
  a landed commit carrying the fix, runs its usual command with
  `--build` to prove that snapshot without touching a unit, then runs
  `--apply` once with `ROOT/snapshots/COMMIT12/bin/agentctl`, keeping
  every other flag exactly as its timer has them. `current` carries the
  fixed deployer from that flip on, and a fresh census plus bridge
  health are the live proof.

# Notes

The regressions are
`a_pin_carries_the_helper_through_a_linked_bridge_state` in the services
tests, against the fake user manager the other team-pin tests use, and
`a_state_directory_named_through_a_symlink_still_writes` beside the
writer. They weren't run in this lane, because the host was below its disk
floor and a cold agentctl test build is the heavy work that floor exists
to stop. Formatting ran on the touched files. The focused tests, the
repository checkers that need a full tree, and the broad gate still owe a
run before this lands, once the floors clear.
