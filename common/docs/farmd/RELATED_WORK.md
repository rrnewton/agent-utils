# farmd related work

Public open-source systems only, compared on the problem `farmd` actually
has: spread whole, exact-commit runs over a few machines one user owns,
rootless, with the local box — not the scheduler — deciding admission, and
with could-not-run kept distinct from failure. The governing analysis is
`ai_docs/plans/2026-12-12-job-farm-prototype.md`; this note is the standing
comparison that lands with the first code.

## HTCondor

The only serious buy, and the reason a gated spike runs beside the
prototype rather than a paragraph dismissing it. ClassAd matchmaking,
accounting groups and core-share fair share, sandbox file transfer, IDTOKENS,
per-job cgroup limits, DAGMan, flocking, and CCB connect-back for NAT-bound
execute boxes are exactly the missing layer, mature and Apache-2.0. The
disqualifiers are deployment and fit: upstream documents a multi-machine
pool as an administrator install and does not recommend building one from
unprivileged installations, while the requirement here is rootless;
unprivileged daemons cannot switch UIDs, so jobs either share one user or
lose toolchains and caches; fair share prices cores over time, not memory,
disk, or exclusivity; negotiation is periodic; and it provides none of the
exact-commit input, receipts, or could-not-run semantics, so the wrapper is
most of the job record anyway. What it would save is claim, lease, reaper,
and transport. Adoption needs the spike green and a need the pull farm
cannot meet — a larger fleet, opportunistic or Windows capacity (the
Windows build is a client, and a client isn't capacity), flocking,
or thousands of jobs a day. The job, profile, bundle, and result contracts
are kept backend-neutral so reversal replaces only that middle. If the
spike runs, its decided shape is per-job hermetic sibling containers
launched through farmd — preferably a restricted docker-compatible shim,
never a runtime socket or a shared slot toolchain image — with HTCondor
keeping scheduling and lifecycle and owning image pull and cache eviction;
none of that is built, and the shipped prototype never pulls an image.

## Cluster and container schedulers

Slurm assumes an administered cluster and root daemons; its partitions,
accounts, and backfill are far past a few owned boxes, and admission would
move to the cluster. Nomad and Kubernetes schedule services and containers
under an operator this tree does not have: a control plane, image
distribution, and a container lifecycle per job, with cold caches as the
default. Each is the right answer at its own scale; none is rootless,
single-binary, or interested in a local veto file outranking the scheduler.

## Volunteer and CI systems

BOINC is for untrusted volunteers and replicated work — credit, validation
by quorum, and clients nobody administers. That trust model is the opposite
of trusted own code on own boxes, and replication would waste the exact
capacity being harvested. Buildbot, Jenkins, and Buildkite are CI servers
whose agents, verdicts, and evidence would replace rather than reuse this
farm's job record; their queues also assume the server assigns work to agents,
where a host's start-only vetoes (blackouts, memory floors, measurement
holds) need the worker to claim only when admission will actually grant.
Hosted and self-hosted Actions runners are a consumer of a farm, not the
farm: the queue, labels, and priorities would be the host's, and non-CI
batch and benchmark work would not fit. A later controller may schedule
ephemeral one-job runners by population size over the same job record.

## Smaller shapes, rejected

SSH push dispatch needs inbound SSH to every worker and advertisements that
age between offer and start. Git as the queue has claim contention, push
latency, history bloat from heartbeats, and nowhere for leases to expire.
An HTTP hub with tokens or mTLS would be this tree's first network-facing
server and first self-owned TLS surface, justified only by clients that
cannot SSH; the verb protocol is kept transport-separate so it could go
behind the same verbs later. A local run engine is a worker body rather
than a queue, and a DAG runner's steps share checkouts and caches, so the
cheap unit to move is a whole run; local admission stays the authority a
worker must obey.

## What farmd keeps, and its ceiling

One binary, no root requirement, no database, state under the user's
directories, reference workers that only dial out to a reachable endpoint
(no inbound worker listener, but no NAT traversal or connect-back broker),
polling latency beside minute-to-hour jobs, and one reachable queue host
as a single point of scheduling, not of execution. We own lease and reaper
correctness. The intended ceiling is a handful to a few dozen trusted machines. That
range is a design target, not a load-test result. Polling, file records,
transaction reloads, and in-RAM blobs are the first limits to measure.
