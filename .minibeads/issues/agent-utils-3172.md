---
title: 'farmd-controllers-missing: an undelegated box refuses every job, and doctor should name the repair'
status: open
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-17T21:00:00Z
updated_at: 2026-12-17T21:00:00Z
---

# Description

A worker on a host whose administrator hasn't delegated the cgroup
controllers to the user session can't run anything, and nothing in the
report says what to do about it. The reporter had farmd 0.10.0, rootless
Podman 5.8.5 on overlay and cgroup v2, the pinned image present by
digest, one slot, network none, and ordinary declarations. Doctor said
`runtime-controllers-missing: podman cgroup controllers [] lack
["cpu", "memory", "pids"]: jobs refuse`, which reads like a farmd
setting somebody forgot.

It isn't one, and the report asked for either of two answers: delegate
the controllers to the user session, or give the operator a named
ungoverned mode that enforces the wall timeout and declares that it
can't apply cgroup limits. A hand-run fallback outside farmd isn't
available to that lane, so it's waiting on one of them.

Delegation is the real fix, and farmd can't do it. It runs as the normal
user, a controller the parent cgroup doesn't carry can't be enabled
below it however the writes are spelled, and `systemd-run -p
Delegate=yes` only passes down what the user manager already holds. An
administrator has to add the drop-in, reload, and give the worker a fresh
session. What farmd owes there is the remedy in doctor, beside the
finding, for the governed scope as well as the container.

The second answer ships as `"limits": "wall-timeout-only"` in a profile's
executor, defaulting to `"cgroup"` everywhere and never detected. It's
ungoverned rootless Podman at network none for named trusted submitters
on a one-slot worker, with no cpuset, device, identity, delegated
cgroup, unconfined seccomp or system paths, unmasked `/proc`, service,
or HTCondor. The worker still enforces the wall timeout and proves
container removal, declarations still decide admission, thread caps, and
tmpfs sizes, and the advertisement, every attempt reason, doctor, and
the profile manifest name the policy. A box that can enforce limits
refuses the stale opt-in, so delegating the controllers later can't leave
a profile uncapped for years.

# Acceptance Criteria

- [x] Doctor names the administrator's repair beside
  `runtime-controllers-missing` and `governor-scope-unavailable`: the
  `user@.service.d` drop-in with the controllers actually missing,
  `daemon-reload`, and the fresh login or user-manager restart a running
  session needs. The guide explains why farmd can't grant them itself.
- [x] `limits: "wall-timeout-only"` is the only other spelling, with no
  partial policy and no environment or detection path. Config load,
  admission, plan, doctor, manifest validation, reaping, both HTCondor
  surfaces, and the server's advertisement check refuse the shapes
  outside it by name.
- [x] The run carries `--cgroups=disabled` and no CPU, memory, swap,
  pids, cpuset, or cgroup-namespace flag, while the network, read-only
  root, capabilities, private PID/IPC/UTS namespaces, two binds, tmpfs
  caps, and thread caps don't move. An ordinary profile's argv, record,
  advertisement, and reason don't move either.
- [x] Tests cover the reported shape end to end against a fake runtime:
  the ordinary profile refusing before any run, the uncapped job and its
  reason, the wall timeout stopping and proving removal where the
  runtime's stop and kill don't end the CLI, the slot coming back, the
  stale opt-in on a delegated box, doctor's verdict both ways, and the
  config, reaping, advertisement, and manifest matrices. Schema v7 and
  sandbox 10 carry golden vectors from an encoder that reproduced every
  v6 vector first.
- [ ] A disposable job on a genuinely undelegated box. The fake runtime
  reports `cgroupControllers []` and judges what farmd sends it, which
  isn't evidence that Podman 5.8.5 accepts `--cgroups=disabled` there,
  that the in-box cgroup shape is what the guide says, or that a real
  runaway stops inside the custody bounds. Doctor starts no container,
  so that job is the proof, and no standing worker should change before
  it runs.
- [ ] The gate. This lane ran no cargo, validation, or container, because
  the frozen stack held the only heavy window, so the tests above are
  written and unrun.

Two decisions are worth a reviewer's eye rather than a silent default.
One slot is a config rule instead of admission making uncapped jobs
exclusive, because admission accounting is the only thing still treating
a declaration as a bound and two of them would meet in the host OOM
killer. An operator who wants more width can run a second worker knowing
they share a host nothing divides, though nothing stops that and the
guide says so. Second, the attempt reason names the policy as text
rather than a typed field. A typed attempt field breaks the wire for
every mixed pair, where the typed advertisement field only makes an
older server refuse this worker's claim before granting it anything, so
the wire stays v4 and the reason opens with the policy where truncation
can't reach it.

Unproven and named: a fork bomb or a memory runaway under the real
custody bounds, what `/sys/fs/cgroup` looks like inside a disabled
container, D-state processes, and whether the host OOM killer takes the
job or a neighbour. Tmpfs slab from empty files has no cgroup to stop it
here either, which the guide states beside `/build`.
