---
title: 'kernel-mount-stale-root-sweep: loop mounts in dead test roots survive #2965 teardown and block stale-root cleanup'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
- agentctl
created_at: 2026-12-09T15:30:00-08:00
updated_at: 2026-12-09T15:30:00-08:00
---

# Description

#2965 restore-drill-fuse-teardown landed the FUSE teardown
(unmount on every teardown path, lazy detach with quiescence
guards, EPERM retry through the user manager). Two leaked mount
pairs found on 2026-12-09 predate that landing, but they expose a
path the fix does not cover: kernel-backend loop mounts in a test
root whose test process is already dead.

Evidence (2026-12-09 cleanup):

- `~/.aut/2159493` (2026-12-08): `test_restore_drill_missing_slot`
  left `/dev/loop12` + `/dev/loop13` ext4 mounts (slot + state).
- `~/.aut/1849702` (2026-12-09 06:26 PT, before #2965 landed
  07:04 PT): `test_drill_sigterm_mid_run` left `/dev/loop1` +
  `/dev/loop2` ext4 mounts. The SIGTERM drill kills the drill
  mid-run by design; a killed process cannot unmount its own
  kernel mounts.
- Gate stale-root cleanup then refuses the root instead of
  reclaiming it: "could not remove stale root ... mount(s) under
  it", so the mounts and the root persist across gates.
- `losetup` showed the 2159493 backing paths root-relative
  (`/.aut/2159493/...`): the kernel attach ran inside the gate's
  private mount namespace, so the loop device recorded the
  namespace-local path. The backing files are the same files
  under `~/.aut/2159493/...` in the host namespace.

# Acceptance Criteria

1. Stale-root reclamation (gate private-tmp cleanup and/or the
   slotimage session sweep) unmounts kernel loop mounts under a
   dead root before removing it, detaches the loop devices, and
   only then deletes the root. A root with a live holder still
   refuses.
2. The SIGTERM drill test asserts no mount of either backend
   (FUSE or kernel loop) remains under its test root after the
   killed drill, not only no FUSE mount.
3. Test temp roots honour `TMPDIR` everywhere (no test writes
   under host `/tmp` when `TMPDIR` is set), and browser/profile
   scratch from the vibe-talk suites is inside the same bound.

# Notes

Cleanup performed 2026-12-09: both mount pairs unmounted in the
host namespace, loop devices detached, both roots removed;
mountinfo scan shows no mounts under `~/.aut` afterwards. The
two drill tests pass on current main with no mounts left under
their roots (FUSE backend under the sudo guard; the kernel path
is exercised in gate context).
