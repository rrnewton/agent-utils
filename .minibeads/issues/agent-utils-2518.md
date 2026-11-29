---
title: 'sandbox-mount-namespace-registry: lane sandboxes record each mount namespace they create, and slot or validate-checkout reclaim refuses while a recorded namespace is alive, without a /proc walk'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- sandbox
- proposal
created_at: 2026-11-28T17:14:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

A proposal from the consumer's lead (2026-11-28), made while #2392's validate unit-proof teardown was being cut down to drop its one namespace pass.

Probes on the host (unprivileged, no real slot; kernel 7.1.3) showed:
- A PRIVATE bind copy of a slot's btrfs subvolume held in another mount namespace is a separate mount object. The host's plain (non-lazy) unmount succeeds (EBUSY only sees our own namespace), and the subvolume delete then succeeds too: the kernel does not refuse.
- With a LIVE holder whose cwd is inside such a copy, the holder is left in a "(deleted)" cwd with an empty view: a running process outside the slot's slice loses its checkout mid-run (case A, the one case #2392 now accepts as a residual).
- A STALE private copy (no process uses it; its namespace kept alive by another process) is harmless for data: after the delete it lists empty, still reports the old subvolume id, and refuses writes (ENOENT).
- Slave-propagated copies (for example a rootless container pause process) vanish with the host unmount.
- Unprivileged, there is no way to find such copies without walking `/proc/<pid>/ns/mnt`: `listns(2)` only lists the caller's own namespaces, and `listmount(2)` on a foreign namespace needs its id (only obtainable through `/proc`) and CAP_SYS_ADMIN over its owner.

Not known: whether the space of a deleted subvolume stays pinned while a stale copy keeps its root referenced. The probes could only delete empty subvolumes; the consumer's lead is measuring it on a real multi-subvolume pass (df before and after the deletes and after the trim).

The owner directed (quoted in #2392) that global `/proc` process scans be replaced. #2392 therefore drops its namespace pass and documents case A as an accepted residual. This proposal is the stronger proxy that closes case A for copies that lanes' own sandboxes make, without a `/proc` walk.

# Design

- Every sandbox or box launcher in the suite that creates a mount namespace (lane sandboxes, validation boxes) writes a record when it creates it: the namespace id (`NS_GET_MNTNS_ID` or the namespace inode, taken from its own process at creation), the creating lane or run, the slot or checkout paths it binds, and a liveness handle that can be checked without `/proc` (for example a lifetime lock file the namespace's init process holds, or a pidfd kept by a supervisor).
- Records live per host in their own subdirectory (one file per namespace), never mixed with fixed state.
- Slot reclaim and validate-checkout reclaim read the records for the target's paths and refuse by name while any recorded namespace is still alive; a record whose liveness handle proves it dead is pruned.
- The same records tell when freed space may be pinned by a stale copy (a live recorded namespace that binds a deleted subvolume).
- Copies made outside the suite's launchers stay #2392's accepted residual; this design does not claim to see them.

# Acceptance Criteria

- Test: a sandbox-created namespace holding a private copy of a slot makes reclaim of that slot refuse, naming the namespace record and its lane; after the namespace exits, reclaim proceeds and the record is pruned.
- Test: the liveness check runs with no `/proc` access (trap any `/proc` read in the reclaim path).
- Test: a crashed creator whose namespace is gone leaves a record that is judged dead and pruned, not a permanent refusal.
- The user guide states which copies are covered (suite-made) and which stay a residual.

# Notes

Normal priority, behind #2497 (a validate-checkout cleanup worker cannot make progress). Filed by the lead coordinator from the consumer's lead's request. Related: #2392 (validate unit-proof teardown; case A residual), #2519 (replace the recovery-only `/proc` enumeration with a cgroup or lifetime-lock worker identity), #2196 (persistent per-lane box).
