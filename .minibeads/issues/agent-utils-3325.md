---
title: 'farmd-trusted-jobs: trusted submitters run arbitrary container commands, and profiles become the lower-trust mode'
status: open
priority: 1
issue_type: feature
labels:
- farmd
created_at: 2026-12-18T11:35:13Z
updated_at: 2026-12-18T11:35:13Z
---

# Description

[galaxy-preview] The Dec 18 clarification on GitHub #413 says the primary use case
is flexible raw grid compute between trusted submitters and trusted or
semi-trusted machines, and that running a quick `uname -a` shouldn't require
editing worker configs on every machine. Main doesn't work that way yet.
`SubmitBody` requires a worker-configured profile and carries no command,
image, or environment, Condor matches a `profile:class:network` token, and
the wrapper ignores the transferred executable entirely. Profiles-only is a
good lower-trust mode — a profile running a submitted bundle is already
arbitrary code in the sandbox — but it shouldn't be the only shape.

The grant has to come before the `--cmd` flag. HTCondor's envelope isn't
authenticated by farmd today: the pool gives one operator `WRITE`, the backend
config names the submitter as a string, and anyone who can submit to the
schedd can put any name in `farmd-job.json`. That's tolerable while the wrapper
runs only a local profile, and it stops being tolerable the moment the
envelope carries a command. So a submitter signs each job with their own
Ed25519 key and carries a grant certificate the farm authority signed, naming
classes, networks, classifications, image prefixes, and resource ceilings with
an expiry. The coordinator checks the pair early; the execute box checks it
again against its pinned authority key, trust mode, tier, and hard bounds
before it pulls an image or spawns anything.

Containment doesn't change. An arbitrary job gets the landed rootless Podman
recipe — read-only root, dropped capabilities, private namespaces, declared
CPU/memory/pids, `/work` writable and `/checkout` read-only — through a
narrower door than profiles have: network none, cgroup limits required, and no
device, identity, writable root, or unconfined anything in v1. Images are
digest-pinned as they are now, and a box either pulls a missing digest into a
quota-proved store or says it won't, in which case cached digests decide
eligibility instead of burned attempts. Classification keeps its matrix and
stays in `Requirements` and `START`, never in `Rank`.

Two limits are worth stating up front. An existing worker config with no
trust block keeps running profiles only, since an upgrade shouldn't widen a
box nobody re-consented; new configs write trusted mode. And `nvidia-smi`
won't see a GPU when this lands, because farmd has no GPU model yet — that
capability belongs to the GPU lane, which this issue owes an ad it can extend.

The politeness lane (#3326 farmd-politeness, filed in parallel) shares the
schema freeze, so this issue doesn't mint a wire version on its own. Soak is
a fifth class below backfill in the grant and capability vocabulary, absent
soak config means off, static fit judges the maximum reachable band (the
soak cap for soak) while admission judges the current one, and the first
v5 binary must parse both lanes' optional fields or the second lane takes
v6. Transfer versioning follows required features rather than job shape,
and that lane lifts the governed Condor refusal and proves
trusted-and-governed work.

Slices: (1) schema, grants, and refusals core, then the reference queue;
(2) HTCondor capability attributes, `Requirements` and `START`,
feature-versioned transfer, and wrapper verification; (3) bounded image
pull, the disposable proof, and the docs.

# Acceptance Criteria

- [ ] `farmd submit --image <name@sha256:...> --cmd 'uname -a'` runs on a
  disposable Condor node and through the reference queue with no worker-config
  edit per workload, beside exact-argv and image-entrypoint spellings. Logs,
  declared outputs, exit codes, and attempt records agree on both backends.
- [ ] Grants are authority-signed certificates with ceilings and an expiry, and
  jobs are submitter-signed over the finished spec, input hash included. An
  ungranted submitter, an expired grant, and a job outside its grant refuse by
  name at submit with nothing recorded; a hand-edited envelope handed straight
  to the wrapper refuses as `authorization-signature-invalid`.
- [ ] A profile-only box doesn't match arbitrary work and refuses it in the
  wrapper as `trusted-mode-refused`, while its profiles keep running. A trusted
  box runs both shapes, and a config with no trust block behaves exactly as it
  does today.
- [ ] Classification holds in both directions on both backends: `undecided`
  refuses at submit, `internal-only` never reaches an `approved-only` box, and
  no classification term appears in any `Rank`.
- [ ] Containment is asserted from inside the job: read-only root, `/work`
  writable, `/checkout` not, no network or runtime socket, no host paths or
  daemon environment, empty capabilities, and declared memory and pids binding.
  Host networking, egress, devices, identities, and `wall-timeout-only` refuse
  by name for arbitrary work.
- [ ] Images cover present, pulled-from-a-disposable-registry, and
  `never`-without-the-digest, where the last doesn't match rather than burning
  an attempt. Tags, image volumes, and wrong architectures refuse by name, and
  a pull without a quota-proved store refuses at config load.
- [ ] Capability ads carry classes, networks, executor, architecture, pull
  mode, cached digests, authority hash, and allowed submitters, with matching
  judged in `Requirements` and `START` both. Jobs queued before the upgrade,
  with no job-kind attribute, still match.
- [ ] Compatibility uses stored bytes: old profile records, ads, and configs
  parse and re-serialize unchanged, a retained idempotency key still returns
  its job, transfer v1 still runs profiles that need no new feature, and a v4
  wire peer refuses at the handshake. The guide states what rollback past an
  arbitrary record needs.
- [ ] Custody doesn't regress in the disposable proof — cancel, backfill
  reclaim, veto before matching, quarantine and CAS promotion, submit
  adoption, and node-token denials. No service is installed and no backend
  default changes.
