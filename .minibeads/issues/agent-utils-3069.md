---
title: 'farmd-single-id-userns: eight passive jobs failed on a single-id user-namespace mapping'
status: open
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-14T22:07:17+00:00
updated_at: 2026-12-14T22:07:17+00:00
---

# Description

[spacecraft-preview] On a remote passive box (farmd 0.2.0 since
2026-12-13), 8 jobs are reported failed on the worker's user-namespace
single-id mapping, out of 38 jobs as reported whose identical/differed
breakdown is not yet reconciled — no denominator beyond that is claimed
here. Which layer owns the single id is not yet known, and this issue
must not guess: (a) the worker process itself running in a user namespace
with one mapped id; (b) rootless Podman `--userns=keep-id` with
`--user=<uid>:<gid>` (`rs/farmd/src/executor.rs`) where no subuid/subgid
range exists, so in-container chown, user creation, or foreign-owned
files fail; (c) a job-internal dagrun step namespace, whose single-id
uid/gid map and overflow id are documented under #2922
dagrun-step-pid-namespace. Container jobs also run `--cap-drop=ALL` and
`no-new-privileges`, which can masquerade as a mapping failure. Under
#3008 job-farm-prototype and #3065 passive-worker-tiers; retry
consequences are #3068 htcondor-setup-retry's boundary too.

# Design

First capture, redacted: failing argv/profile, exit state and reason as
recorded (`failed` vs `could_not_run` matters — a setup fault reported
`failed` is never retried), `uid_map`/`gid_map` at worker, container, and
step layers, subuid/subgid presence, runtime and farmd versions. Then fix
at the owning layer: doctor probes the mapping and refuses or de-labels a
profile it cannot serve, setup-class faults report `could_not_run`, and
no silent fallback to a host profile or wider mapping. Note 0.2.0 is what
failed and current is 0.6.0; recheck on current before fixing code that
may have moved.

# Acceptance Criteria

- The 8 failures classified per job by layer, in a per-job table whose
  rows sum to the 38-job headline or correct it.
- A reproduction that fails before and passes after, or a named refusal
  where the box cannot serve the profile.
- Doctor output shows the mapping.
- #2922 dagrun-step-pid-namespace updated if the layer is dagrun's.
