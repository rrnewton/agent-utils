---
title: 'farmd-seccomp-field: a trusted profile can drop the syscall filter'
status: open
priority: 1
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T05:00:00Z
updated_at: 2026-12-16T05:00:00Z
---

# Description

A tracing workload refuses an inherited seccomp filter, and no allowlist
fixes that: stacked seccomp gives ERRNO precedence over TRACE, so the
container's refusal wins. A profile may therefore name
`"seccomp": "unconfined"` beside the default `runtime-default`, with no
path, content or options from config.

Unconfined is rootless Podman at network none for named trusted submitters
only. Host, Docker, the OCI runner, egress, host networking, a Podman
service, devices and HTCondor each refuse by name; governed isn't required,
and identity may stay. Default argv and records don't move, the manifest
fingerprint separates the policies under sandbox 6, and a pinned custom
profile stays future work. `"unmask_proc": true` rides on the same
terms: masked `/proc` paths lock the mount, so a nested namespace
can't mount fresh proc, and `--security-opt unmask=/proc/*` is the
whole grant (schema v4, sandbox 7).

# Acceptance Criteria

- [x] Shape checks at config load, plan, recorded reaping, doctor and
  manifest validation, with every refusal named and pinned.
- [x] `unmask_proc` on the same terms, schema v4/sandbox 7; disposable
  container: masked proc denied nested mount, unmask=/proc/* allowed it.
- [x] `systempaths_unconfined`, schema v5/sandbox 8, own refusal names
  and the full test matrix; an identity refuses beside it until probed,
  and the probe record below names what became readable.
- [ ] Disposable proof both ways: default fails the inherited-filter probe
  and unconfined passes it. No standing worker changes before that.
- [ ] A live governed job returns plausible peaks, and an ungoverned one
  carries none. Farmd 0.22.0 records memory and pids high-water marks
  plus cumulative CPU in `attempts[].peaks` for sizing declarations
  from what an attempt actually used, on breaking `farmd/wire/v3`; the
  parser, wire, bounds, and record are tested, but the cgroup read
  itself is unproven. The need came from the measured validate
  run, whose poller found no payload cgroup and left the caps
  generous for want of numbers.
- [ ] A live governed delegated job creates a case cgroup and
  migrates a process through the shipped path. Farmd 0.23.0 carries
  `delegated_cgroup` (schema v6, sandbox 9): governed trusted
  Podman at network none, unconfined seccomp and systempaths required
  beside it at load, admission, plan, doctor, manifest validation
  and reaping, a prestart hook that refuses any payload not strictly
  inside the attempt leaf, and a mode-700 job root read back at
  creation. The disposable proof used a hand-built hook, so it proves
  the mechanism and not this code; no standing worker changes before
  the live job.

Systempaths probe record: on the validate host, seccomp unconfined plus
unmask moved nested failure 10 to 11; unmask=/sys/*, ALL, cgroupns host,
cgroups disabled, SYS_ADMIN and tmpfs /sys kept sysfs denied, privileged
and systempaths=unconfined allowed it, and the full probe passed under all
three grants. A second host's disposable keep-id container found
/proc/keys readable, kcore/timer_list/sched_debug/sysrq-trigger/firmware
refused, sysrq and hostname writes denied, capabilities empty, fresh proc
mounted and sysfs still denied there. Network none doesn't contain
disclosure, since artifacts carry reads back; named trusted submitters are
the boundary. An identity refuses beside systempaths until probed. Beside
systempaths, unmask may add nothing; operators should write systempaths
alone unless the validate probe shows otherwise, or fingerprints split.
