---
title: 'farmd-static-binary: static musl builds for distribution'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T16:00:00Z
updated_at: 2026-12-16T16:00:00Z
---

# Description

Farmd should distribute as one static binary where the platform allows it.
The musl target now builds: one ioctl request used a glibc-only type, and
`libc::Ioctl` is the portable spelling. The release binary is static-pie,
4.76 MB, and runs.

Windows remains a port, not a target flag. The crate is Unix throughout,
the tray has typed state without an adapter, and Linux tray work still
needs a dependency decision for StatusNotifierItem.

# Acceptance Criteria

- [x] x86_64 musl release build, statically linked, help runs.
- [ ] CI or release recipe builds it reproducibly; Windows scoped separately.
  The workflow rides in 0.24.1, but it hasn't run in CI yet, and the
  local gate can't run it.
