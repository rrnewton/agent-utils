---
title: 'bind-host-namespace: worktrees-image binds created from an agent shell stay shared in the host namespace'
status: open
priority: 1
issue_type: task
assignee: wrkbox
created_at: 2026-12-09T05:23:30.654646790+00:00
updated_at: 2026-12-09T05:23:30.654646790+00:00
---

# Description

bind-host-namespace: worktrees-image binds created from an agent shell stay shared in the host namespace

Finding (Eden A F.1, 2026-12-09): slot creation ran S12/S13 (bind slot subvolume + mount --make-private) in the caller's mount namespace. make-private is per-namespace: the caller's copy showed private, the host namespace copy stayed shared:1129. A shared bind propagates mount/unmount events into every peer view (dotsync peer mounts, later slot namespaces), so teardown or stacking in one view can move mounts in another. The bind created shared is also copied into every private namespace started while it exists (#1733) — privatising after the fact in the wrong namespace never reaches the host copy.

Fix: privileged worktrees-image commands (bind, make-private, umount, image mount) execute in the host mount namespace whenever the caller sits in a different namespace, via the user-manager service form (systemd-run --user --wait --pipe --collect -p PrivateMounts=no --), the form back-outs already use. Bind truth reads (mount table, mount IDs for bind records) likewise read the host namespace table (/proc/1/mountinfo) when namespaces differ; mount IDs are per-namespace, and the record names the mounting namespace's ID.

Scope examined, unchanged: per-slot image mounts (slotimage) already route through the user manager inside coordinator boxes and carry no make-private step, so the agent-shell end state is identical either way; Eden daemon mounts are FUSE mounts by the daemon in its own namespace, outside wrkslots' bind machinery.

Both editions (Python worktreesimage._run/host_mount_table/mount_id_at; Rust image_dispatch SubprocessRunner + mount_entries, remove_write mount reads). Regression tests: privileged argv wraps in the host-namespace form exactly when namespaces differ (both editions); host table read path. Must land before the next slot creation. Teardown of binds created before this fix (shared in host namespace): unbind runs in the host namespace under the fix and propagates to peer views, which is the desired end state; verify_removed reads the host table.
