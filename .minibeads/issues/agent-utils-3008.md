---
title: 'job-farm-prototype: pull workers for whole runs today, HTCondor spike beside it'
status: open
priority: 1
issue_type: feature
assignee: wrkbox
labels:
- farmd
- local-ci
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

This tree has almost every hard local piece — exact-commit materialisation
and an evidence ledger in local-ci-hub, boxed DAG execution in dagrun, host
admission with fairness tiers and start-only vetoes in the gate, load
measurement, cancellation, and an authenticated cross-host message pattern
in agent-teams — and no job queue, no worker, no scheduler across hosts, and
no non-loopback server at all. Work therefore stays on the box that wanted
it, and a second machine's idle capacity is unreachable however the local
queue looks.

GitHub [#401 farmd](https://github.com/rrnewton/agent-utils/issues/401)
hands over a local governor prototype and an HTCondor execute-node
configuration on the `farmd-handoff-20261209` branch, with phases that
assume HTCondor. That assumption is the unproven part: the handoff's own
decision D4 says two of ten trial checks passed, none failed, and the rest
have not run, and the branch does not enumerate the ten, so neither the
passes nor the gaps can be credited. Upstream documents a multi-machine
pool as an administrator install and does not recommend building one from
unprivileged installations, while the requirement here is rootless, normal
user, no root needed. The branch shows a rootless tarball execute node can
run; nobody has shown the whole pool — central manager, submit point, token
issuance, containers, cgroup nesting, dispatch latency — rootless. The
governor also yields idle capacity to local CI rather than distributing CI,
its probe trusts the last decision line indefinitely, and the execute
config runs one non-partitionable slot per box.

# Design

The full design is `ai_docs/plans/2026-12-12-job-farm-prototype.md`. In
short: build a small hand-rolled pull-worker prototype that runs today, and
run a time-boxed HTCondor spike in parallel under written pass/fail gates,
with the job record, input, profile, and result contracts fixed across
backends so reversal replaces only the queue and claim middle.

- **The farm decides placement; the box decides admission.** Workers dial
  out and claim only when local authority would grant, so blackouts,
  deferral, measurement holds, and memory floors stay authoritative and no
  fourth admission domain appears beside the gate, dagrun, and image
  reservations. The governor, scrubbed and staleness-bounded, later becomes
  one admissibility input.
- **Whole runs, exact commits, no commands in records.** A job names a
  worker-configured profile, a class, declared resources, and a git bundle
  verified by hash, HEAD, tree, and cleanliness. Remote execution is
  intentional code execution, so submit rights are trust in commit authors;
  identity comes from the credential, never a payload, and no secret enters
  queue state.
- **Slice 1 is loopback and authenticated.** One `rs/farmd` binary
  (`serve`, `worker`, client verbs), file-per-record state, a framed JSON
  verb protocol that must also serve over stdio later, hashed mode-600
  tokens with roles, a loopback-only listener, class credits with aged
  protection, fenced leases, log streaming by offset, declared artifacts,
  and cancellation of a job's own proven process group. No root, container
  runtime, second machine, or real validation.
- **The HTCondor spike is scratch and gated.** A pinned rootless
  containerised local pool judged by eight checks — rootless build,
  authenticated pool, spread and submit-to-start latency, governor veto,
  containment, failure and cancellation, real bundle input, then a second
  machine through CCB and honest admin cost — inside two engineer-days,
  stopping at the first hard failure. Passing does not auto-adopt it;
  adoption also needs a need the pull farm cannot meet.
- **Later, in gate order:** SSH forced-command transport and a second
  machine, real local authority, shadow mode with denominators before real
  work, hub ledger integration, then per-job containers before untrusted
  capacity and a runner-population controller (ephemeral one-job runners
  managed by population size, not one farm job per hosted job).

Amended 2026-12-12 for six later GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) comments
(detailed in `ai_docs/plans/2026-12-12-job-farm-containers-wan.md`): the
owner decided option B — every job in its own hermetic base image, the
HTCondor worker outside it, siblings through farmd (preferably a restricted
docker-compatible shim; never the Podman socket), HTCondor fully in charge
of scheduling and lifecycle where used, option A's slot toolchain container
dropped; digest-pinned registry images with HTCondor owning pull/LRU through
the shim, farmd guarding disk bytes and optionally publishing
`CachedImages` for warm rank; the governor owning desktop detection and
graduated throttling behind one `FarmLevel`-shaped attribute. The comments'
ClassAd/HTCondor 25 mechanics are from memory and are a spike verification
list, not facts. The prototype as built already launches per-attempt
siblings but never pulls or prunes, keeps a host tier, and has no slice,
level, or warm ranking; whether option B also adopts HTCondor, the
hand-rolled pull policy, eviction per class, daemon placement, attribute
shape, and registry are owner decisions in that note.

Originally no code accompanied this issue; it was the design and the slice 1
specification. `common/docs/farmd/RELATED_WORK.md` must land with the first
code — the plan compares HTCondor, Slurm, Nomad, Kubernetes, BOINC,
Buildbot, Jenkins, Buildkite, and hosted runners, but user documentation
should not precede the tool.

# Acceptance Criteria

- Slice 1 runs end to end on loopback with no root and no container: one
  server and two workers spread eight synthetic jobs across both workers,
  beat serial wall time, and return every declared output hashed.
- Auth refuses by name: no token, wrong token, a worker token submitting, a
  submitter reading another submitter's job, and a non-loopback listen
  address at startup. No token appears in argv, state, or logs.
- A git bundle job over a repository the workers have never seen runs at the
  exact commit; a tampered blob and a wrong tree id each end could-not-run,
  never failure. Dirty trees and branch names are not inputs.
- A vetoed worker claims nothing and `queue --explain` says why; a veto
  arriving mid-run lets the running job finish and blocks the next claim.
  No farm lease overrides a local veto.
- Killing a worker mid-job requeues to the other worker; a replayed report
  from the dead fencing generation is rejected; exhausted attempts end
  could-not-run with the history. Cancellation aborts a running job with its
  proven process group gone, and timeout fails naming the timeout.
- Restarting the server with queued and running jobs loses none; duplicate
  submission returns the same job and a changed body under the same
  idempotency key refuses; a corrupt live record refuses start by name.
- Class credits order fresh `ci` ahead of fresh `backfill`, an aged
  protected job beats fresh `ci` on a worker that fits both, and an oversize
  job refuses at submit with the numbers when a worker is registered.
- The HTCondor spike report exists within its time box, states pass or fail
  for each of the eight checks with denominators and measurements, prices
  rootless deployment and operator cost, and makes no claim from the
  unenumerated two-of-ten trial. Per the amendment it proves option B or
  fails it: ClassAd mechanics verified against the pinned HTCondor 25,
  siblings through the shim with no socket, per-job limits nesting under
  the slice, HTCondor's suspend/vacate/remove reaching a sacrificial
  sibling, no unrecorded container or image touchable, and a cold
  digest-pinned pull. Scratch only; nothing installed system-wide.
- Nothing in slice 1 claims wide-area safety, container isolation, or real
  validation, and no consuming project's names or settings enter the tree.

# Notes

Related: GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) (the
governor handoff, container and runner-population inputs, and the safety
rules this design inherits), #2998 deterministic-resource-provisioning
(credits, protection, file-per-record state, and shadow discipline; the farm
borrows the thinking and must not wait for the ledger), and the local-ci-hub
run engine and ledger (the worker body and result record for a later slice,
not a queue to extend). Windows, unowned boxes, step-level distribution,
quotas, and high availability are explicitly out of slice 1.

## Update (2026-12-17 reconciliation)

Slice 1 shipped in full (`7d239f74be`, `0ac6039626`) and a great deal
landed after it: per-job containers, the governor, manifests and
quarantine, image GC, a host store plugin, the registration portal, and an
HTCondor backend behind the one scheduler trait. The acceptance above no
longer describes the work, for two reasons. The eight-check spike report
was never written — `common/docs/farmd/HTCONDOR.md` records demos and
scratch runs instead, and says the intended network remains unproven — and
the owner has since decided HTCondor should run for real, which
`ai_docs/plans/2026-12-16-farm-ci-htcondor-replan.md` turns into five
slices and a six-step migration, none of it built yet.

Residue, so it isn't lost: the container spike with the launcher socket and
advertised addresses; classification in bilateral matchmaking, proven live;
warm ads and Rank; executor grants one at a time with live proofs; and the
migration itself, starting with an inventory of what's actually live. Two
decisions still need recording here rather than in a plan's margins —
whether the reference backend stays as a local fallback, since the plan
keeps it and the owner's words deprecated it, and whether the eight-check
spike report is retired in favour of the replan's live proofs. The
HTCondor programme also needs its own issue; today it has a plan and GitHub
#410, while #3130 and the farmd detail issues cover the parts.
