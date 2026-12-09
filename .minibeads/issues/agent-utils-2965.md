---
title: 'restore-drill-fuse-teardown: image-slot test mounts must unmount on every teardown path'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- wrkslots
created_at: 2026-12-08T21:05:00-08:00
updated_at: 2026-12-08T21:05:00-08:00
---

# Description

A restore-drill test run left `fuse.ext4` slot mounts (`slot01`
and `state`) behind under its test root after the test process was
gone. The mounts had to be unmounted manually in the host
namespace. A FUSE mount outlives the process that created it, so
any teardown path that does not explicitly unmount — test timeout,
process kill, an assertion between mount and unmount, a reboot
step that ends the test early — leaks a host mount and a mount
point holding test state.

The image-slot drill tests mount real slot images through the
slot manager (`py/tests/test_agentctl_restore_drill.py`, the
`Drill` fixture with `slot_representation="image"`), and slot
images generally mount through `py/wrkslots/slotimage.py`
(`_fuse_mount`). Neither side guarantees unmount on interruption:
the drill's teardown unmounts on the orderly path, but nothing
sweeps mounts a killed or timed-out test leaves, and nothing
asserts after the suite that no test mount remains.

# Design

- The drill fixture tracks every image slot it mounts and
  unmounts all of them in teardown unconditionally (finally
  semantics: orderly exit, assertion failure, and test timeout
  alike), tolerating already-unmounted slots and retrying with a
  lazy detach when a plain unmount reports busy.
- A signal path covers interruption of the test process itself:
  SIGTERM during a drill test triggers the same unmount sweep
  before exit.
- A session-level regression check runs after the drill suite:
  scan the mount table for FUSE mounts under the test roots and
  fail the teardown, naming any mount that remains, so a leak is
  a red test instead of a host cleanup task. The sweep unmounts
  leftovers it finds under its own test roots before asserting.
- `slotimage` unmount robustness: when a plain FUSE unmount
  reports busy, fall back to lazy detach so teardown cannot be
  refused by a lingering reader; the mounted-state read-back
  still decides success.

# Acceptance Criteria

- A drill test that mounts an image slot and then fails an
  assertion leaves no FUSE mount under its test root.
- A drill test interrupted by SIGTERM mid-run leaves no FUSE
  mount under its test root.
- The suite-end mount scan passes on a clean suite and fails,
  naming the mount point, when a mount is deliberately left
  behind (regression check proven by a fixture-level test).
- Slot image unmount succeeds against a mount point with an open
  reader via the lazy-detach fallback, and `image status` then
  reports not mounted.
- Existing restore-drill and slotimage tests keep passing.
