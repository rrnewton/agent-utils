---
title: 'wrkslots-image-status-btrfs-path: unprivileged admin tools resolve through PATH, then /usr/sbin and /sbin, so image status works from a service unit'
status: open
priority: 1
issue_type: bug
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T08:50:00-05:00
updated_at: 2026-12-01T08:50:00-05:00
---

# Description

`agentctl restore` runs `wrkslots image status` once per project to remount image-backed slots before any agent starts. On both boots on 2026-12-01 that step died with `FileNotFoundError: [Errno 2] No such file or directory: 'btrfs'`, and the restore report recorded the step as failed with the traceback.

The call chain was `status_report` -> `quota_mode_at` -> `_simple_quota_flag`, which runs `btrfs inspect-internal dump-super` without sudo. The restore unit's PATH lacks `/usr/sbin`, where `btrfs` lives. Privileged calls were not affected: `sudo -n btrfs ...` resolves the name through sudo's own secure path. Only the unprivileged calls depended on the caller's PATH.

# Design

- `slotimage.resolve_admin_tool(name)` returns the program to run. It looks on PATH first, then in `/usr/sbin`, then in `/sbin`, and picks only executable files. A name that already contains a directory is returned as given.
- A tool found nowhere raises `AdminToolMissing`, a `FileNotFoundError` whose message names every place searched. It is deliberately neither a `WorktreesImageError` nor an `ImageError`. Callers that turn a failed probe into a quiet answer (quotas "none", no simple-quota flag) therefore cannot hide a missing tool, and the command still fails visibly, as it did before.
- `worktreesimage._run` resolves argv[0] for unprivileged commands only: `btrfs inspect-internal dump-super`, `btrfs inspect-internal rootid` and `chattr`. Privileged commands keep the bare name and their exact command line, in both the plain and the supervised (#2392) paths. Error messages still name the command as written.
- `slotimage._run` (the per-slot image's `e2fsck` and `resize2fs`, both in `/usr/sbin`) resolves the same way. A tool found nowhere is still its own `ImageError` ("... failed to run"), as any spawn failure was.
- The restore report keeps showing the real step result. Restore records the command's exit status and stderr; this change does not touch it. With the fix the step runs. If a tool really is missing, the step still fails, and its message names where wrkslots looked.

# Acceptance Criteria

- `py/wrkslots/tests/test_admin_tool_path.py` checks:
  - the resolution order (PATH, then `/usr/sbin`, then `/sbin`), that non-executable files are skipped, and that names with a directory are used as given;
  - the missing-tool error: its type, and that it names every place searched;
  - the restore failure itself: `status_report` reports `quota_mode: simple` from a fake `btrfs` found only in the sbin fallback, with PATH holding no programs;
  - that unprivileged commands run the resolved path while `sudo -n` commands keep the bare name;
  - that failure messages still name the command as written;
  - the per-slot image helper's resolution;
  - the default fallback list.
- On main these tests fail. The regression test fails with the original `FileNotFoundError: ... 'btrfs'`. With the change they pass.

# Notes

[opus 5] Filed 2026-12-01 by cl-census at coordb's request. The evidence is the restore report from the 2026-12-01 boots (its `slot_images` row, action `failed`, with the traceback above).

Follow-up: the opt-in Rust edition (`WRKSLOTS_ENGINE=rust`) of `image status` and `worktrees-image status` (`rs/wrkslotsd/src/image_dispatch.rs`, `quota_mode_at`) spawns the bare name `btrfs` for the same unprivileged probe. There, a spawn failure reads as "no simple-quota flag", so quota mode would show as "full". Its production runner needs the same resolution, and the same visible failure for a missing tool, before the Rust edition serves these commands by default. This change leaves it untouched; the Python edition is the one restore runs.
