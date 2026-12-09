---
title: 'eden-nfs-protocol: per-slot Eden NFS mount protocol with a FUSE benchmark'
status: open
priority: 2
issue_type: task
assignee: wrkbox
created_at: 2026-12-09T11:30:00.000000000+00:00
updated_at: 2026-12-09T16:00:00.000000000+00:00
---

# Description

eden-nfs-protocol: per-slot Eden NFS mount protocol with a FUSE benchmark

Owner addition 069 to Eden A: after the FUSE trial slot proved the round trip, one test lane slot runs Eden's NFS mount protocol (per-instance [clone] default-mount-protocol = "NFS" in that slot's own config dir; the default instance and other clones stay FUSE). Host cap counts both protocols. Benchmark both at the same revision: sl status warm+cold, sl goto between two revisions, one buck2 build, large tree walk; medians of 3, CPU-seconds primary. Sudo surface (owner-approved list v3 addendum): nfs-utils install and modprobe contingencies only if Eden's per-daemon userspace NFS server needs them on this host, verified from Eden docs/code. Teardown through the same remove/verify_removed path, NFS-specific steps (exports, stale mounts) named. Success bar: recommend NFS over FUSE only on a material CPU or latency win at equal correctness.

Protocol key landed with the Eden C train (b7a13089b, eden_mount_protocol); the live NFS trial + benchmark remain open, gated on the Eden C trial.
