---
title: 'services-global-only-adopt: move only the global agentctl, adopting an unknown binary by explicit consent'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- services
created_at: 2026-12-11T23:37:37.000000000+00:00
updated_at: 2026-12-11T23:37:37.000000000+00:00
---

# Description

The only sanctioned mover for the global `agentctl` binary is
`move_global_binary` inside `agentctl services turnover`. It cannot do a safe
global-only move today, for two reasons.

First, turnover always discovers every user unit on the host. It has no
`--only` or `--global-only`, so an apply run can refresh another registry's
bridge. Second, a global binary whose `--version` reports no commit decides
as unknown, and the global binary moves only on a refresh decision. An old
global binary therefore stays old even after every service in its registry
moves to a current snapshot.

Hand-copying a binary or editing its symlink would bypass the snapshot check,
backup, commit verification, and automatic rollback. The services tool should
own this narrow move.

# Design

Add explicit global-only turnover:

```sh
agentctl services turnover --global-only --from CHECKOUT --revision REV
agentctl services turnover --global-only --adopt-unknown-global \
  --from CHECKOUT --revision REV
```

Global-only skips unit discovery, units, notify calls, and tab gardening. It
takes the refresh lock, honours `ROOT/global.pin`, builds or reuses the
verified snapshot, refuses a known commit ahead of the candidate, and makes a
current global binary a no-op. Report and dry-run modes write nothing.

Unknown adoption is separate explicit consent. Without
`--adopt-unknown-global`, a binary with no commit refuses. With it, the old
binary's first `--version` line must name `agentctl`. The run records the
symlink target or file backup plus SHA-256 under `ROOT/global-backups`, then
reuses `move_global_binary` for the atomic symlink or file move, commit
verification, and automatic rollback.

Known behind globals move through the same path. A known commit that cannot
be compared refuses. The global pin is checked before the move and again at
its turn.

# Acceptance Criteria

- An unknown symlinked global is adopted only with explicit consent. Its
  previous target and SHA-256 are recorded, and the new binary reports the
  candidate commit.
- An unknown file global is backed up before it moves.
- No adopt flag, a pin, a known-ahead commit, and a non-agentctl first version
  line refuse without changing the global binary.
- A current global is a no-op. Dry-run and report write nothing.
- A fake host proves global-only makes no unit discovery or restart calls.
- Help, services guide, Python surface, and differential agree.

# Notes

[spacecraft-preview] Filed 2026-12-11 ET after a registry services refresh
left the unknown global binary behind. Do not apply this to a live host until
the change has landed and the coordinator names the window.

Resolution: global-only turnover ships with separate unknown-adoption
consent, refresh lock, global pin, identity backup, atomic move, commit
verification, and fake-host tests proving no discovery or restart calls.
