---
title: 'gh-paced-state-subdirs: keep snapshot directories and corrupt-file asides out of the state root'
status: open
priority: 3
issue_type: task
labels:
- gh-paced
- layout
depends_on:
  agent-utils-593: related
created_at: 2026-10-27T22:15:30.711082676+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] Found by the #593 registry-agents-subdir audit (AGENTS.md rule: a growing collection gets its own directory). The gh-paced state directory ($XDG_STATE_HOME/gh-paced) holds the per-account files (<acct>.json, leases, cooldowns) beside one snap-<pid>-<start>-<nonce>/ directory per running invocation (rs/gh-paced/src/snapshot.rs) and <acct>.json.corrupt-<n> asides that are never pruned. Snapshots are swept when abandoned, so they stay bounded by concurrency, but they still mix with the fixed files; the asides grow without bound. Low priority.

Proposed fix: snapshots/snap-.../ and corrupt/<acct>.json.<n>, with readers and the sweep accepting the old places for a deprecation period.

[spacecraft-preview] Partial: snapshots/corrupt subdirs, legacy root snapshots still swept, corrupt asides migrated opportunistically on corruption; explicit migration command/deprecation issue remain.

# Notes

[spacecraft-preview] 399dcdf1ef moved both collections, and nothing has
changed either file since: new snapshots go to snapshots/snap-.../ and new
state and cooldown asides to corrupt/, while the sweep reads the state root
and snapshots/ together, so abandoned legacy snapshots still go
(rs/gh-paced/src/snapshot.rs sweep_with, state.rs quarantine).

What remains is the migration story this issue already names. migrate_corrupt
runs only when state or a cooldown record corrupts again, so an install that
never corrupts again keeps its old root asides indefinitely, and there's no
explicit migration command, no deprecation date and no removal issue for root
snapshot support. corrupt/ also isn't pruned, though the proposed fix didn't
ask for a retention bound.
