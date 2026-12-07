---
title: 'sandbox-protect-system-eacces: an unreadable foreign mount must not abort the read-only sweep'
status: closed
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-12T00:00:00+00:00
---

# Description

GitHub: https://github.com/rrnewton/agent-utils/issues/382, fixed by
https://github.com/rrnewton/agent-utils/pull/384

When `protect_system` sweeps `/proc/self/mountinfo` on a host running a
rootful container runtime, a root-only mount point such as
`/var/lib/containers/storage/overlay/<id>/merged` cannot even be opened
with `O_PATH` by the boxed user. `_target_fd_path` let that raw
`PermissionError` escape, so it bypassed `_remount_tree_read_only`'s
`except (MountError, SandboxError)` and the check that excuses a mount
this user cannot write anyway. One foreign mount the user has no access
to therefore aborted the whole box launch.

# Design

Wrap `OSError` from the `O_PATH` open in `_target_fd_path` into
`MountError`, preserving `errno` (0 when the error carries none) and
chaining the original. The sweep then judges an open failure exactly as
it already judged a mount failure: excused when `os.access(point,
os.W_OK)` is false, reported in its failure list when the mount is
writable, so nothing writable is silently left read-write. The existing
`EINVAL` carve-out for a shadowed, unreachable mount is unchanged.

Every other caller accepts the new type. `_mount_at_fd`, `_bind_fd`, and
`_mask` have no `OSError` handler of their own; `MountError` is a
`SandboxError`, the helper entry point already reports both the same way
and exits 126, and `_mask_git_config` — which catches `MountError`
around its mount — now also gets its named refusal for a target that
cannot be opened instead of a raw error. No failure that used to abort
the build is now skipped outside the sweep. The strict root build is
untouched: it resolves targets with `openat2` in `_resolve_fd`, which
already raises `MountError`. There is no Rust copy to change, because
the Rust edition launches this same Python `sandbox.py` helper to build
the view.

# Acceptance Criteria

- `_target_fd_path` raises `MountError` with `errno == EACCES` when the
  `O_PATH` open is denied.
- `_remount_tree_read_only` skips an unwritable mount whose open is
  denied, while a writable mount failing the same way still appears in
  the returned failures.
- The new test file is registered in `validation/components.json`.

# Notes

Cherry-picked from the GitHub pull request above and adapted only for
the internal issue, the test registration, the commit wording, and
strict typing (the test imports `os` directly rather than reaching it
through `sandbox`); the fix and its tests are the pull request's. Both tests were red on the
current main first (raw `PermissionError` escaping the sweep).
Unverified: no live box was launched on a host with a rootful container
runtime; the evidence is the focused tests with the denied open faked
at `os.open`.
