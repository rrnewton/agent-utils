# farmd on HTCondor

The same six client verbs — `submit`, `status`, `queue`, `cancel`, `wait`,
`collect`, same records, states, and refusal names — answered by HTCondor
instead of the dumb reference queue. HTCondor owns matching, claims, NAT
traversal, and daemon authentication; farmd owns job records and
idempotency, profile containment (the per-job sibling container, through
the same executor the reference worker uses), the upload quarantine and
CAS, and every explanation. This is a working cut with named gaps below,
not a fleet claim: the shipped demo is one container job on a loopback
pool, and the larger live proofs are scratch runs — a loopback run of 3
simultaneous container jobs and a further one that bounded it, plus one
disposable two-host pool with a scratch binary, cited below for exactly
what it does and doesn't show.
Two defects the loopback runs found are named below with what fixed them
and what remains.

The destination is settled, though, and it isn't this cut grown wider.
Cooperation is assumed among our own machines, so
[`2026-12-16-farm-ci-htcondor-replan.md`](../../ai_docs/plans/2026-12-16-farm-ci-htcondor-replan.md)
puts the HTCondor server and clients in Podman containers, gives Condor
the network, the queue, ranking, and dispatch, and keeps farmd on
profiles, the executor, and the records. Workers split by what data they
may receive, with classification judged before anything transfers, warm
state feeds Rank, and the reference backend stays local. Nothing in that
design is built yet, and the gaps below still describe the code that
exists.

## Demo: one real container job, WAN-shaped

```bash
rs/farmd/install.sh                       # ~/.local/bin/farmd
# An upstream HTCondor tarball, unpacked (usr/ + etc/condor), or equivalent:
python3 rs/farmd/htcondor-demo.py ~/.local/bin/farmd "$(mktemp -d)" /path/to/condor
```

Central manager, access point, and execute box are separate daemons with
separate state, but one uid on one filesystem in the demo, so credential
isolation between them is not what it proves; authentication, encryption, and integrity are required
(IDTOKENS only), and the execute box is **keyless** — an advertise+read
token, never POOL, never DAEMON scope (a DAEMON token could submit to the
schedd in the spike). The demo builds a scratch guest image locally, pulls
nothing, submits through the farmd CLI, and collects the output. Observed
2026-12-13 with HTCondor 25.0.15: `job-000001` succeeded on `ep1`,
`ifs=lo, memory.max=536870912 cpu.max=150000 100000 socket=0` — networkless
sibling container, exact 512 MiB and 1.5-core quotas, no runtime socket,
artifact in the CAS, container removal proven in the record.

That one job is what ships, not the whole record. A scratch run that
does not ship here, on loopback with an HTCondor 26.1.0 tarball and the
farmd code that landed as 0.5.1 except version and changelog, passed
48 checks with no failures over a 95.9 s pool: CCB reversals in the job
phase, a shared port, `IN_LOWPORT` on both halves, 3 container jobs
simultaneous at 1 attempt each, and an unlisted fake node invisible to
farmd. A further scratch loopback run on 26.1.0 and landed farmd
bounded it from the other side. Collector identity was self-asserted —
a spoofed identity was accepted — and a hand-inserted impersonator ad
for a listed node, claiming 999 CPUs, burned no starts but owned the
`farmd queue` view outright. In a scratch retry experiment (retries were
not product code then; gap 4), a farmd poll in the roughly 2 s window where
an exiting start still reads as running with its start already counted
opened the next generation for the exiting box and permanently wedged
that job record. Both defects were measured at 0.5.1. The
exiting-window wedge is fixed in 0.5.2 (the ended count settles it; a
transient phantom can still show inside the window), and 0.6.0 drops
and names a listed node whose ads do not all parse to one `Name` root
instead of the largest ad winning. Both fixes are fake-schedd tested,
not live re-proven on a pool, and gap 6 names what root-checking cannot
see (a same-root inflated ad, a copied exact `Name`, a real startd
impersonator). So farmd still claims no node authentication on this backend.
Image readiness has since landed in code — the launcher probes its own
stores in parallel with a date per verdict, the capacity cron drops a
stale profile beside its warm neighbours, job Requirements ask for the
profile in `FarmReadyProfiles` beside the static token, and the launcher
judges the latest verdict again before custody or reclaim. That gate
saves the displacement, and for unpinned work it doesn't save the
attempt: jobs already matched when a digest closes still spend their
start there. A pinned manifest claim the box can't prove is the
narrow exception, since both readiness gates ask for a typed
giveback first, but no submit path pins a claim yet, so nothing live
changes and only steady-state matching is free of cold failures. The readiness work
carries only fake-schedd, evaluator, and unit evidence, so a live pool
still owes the proof that dynamic slots inherit the cron attributes;
a legacy startd publishing no readiness at all keeps its old behavior,
and the wrapper preflight remains the backstop for an image that
leaves between probe and spawn, with its error closing the digest in
the launcher's record at once. Setup
retries are product code in 0.8.0 but fake-schedd tested only (gap 4),
and the intended network — link drops and a real NAT execute box —
remains unproven either way, although direct two-host TCP isn't
loopback-only any more.

A disposable two-host pool on 2026-12-16
([the mixed-shapes report](../../../ai_docs/reports/measurements/2026-12-16-htcondor-mixed-shapes/REPORT.md))
ran 15 farmd jobs against artificial 8-CPU/16 GiB partitionable caps.
Mixed CPU and memory vectors packed on both execute nodes at once,
admission held jobs idle in each dimension while smaller work ran past a
waiter, and containers kept the fractional quotas farmd asked for. The
same run showed a shared port inside the ephemeral range hiding an
execute node from the negotiator for 117s while farmd's queue view, which
still doesn't fetch `MyAddress`, called it claimable. The binary was a
scratch build off a divergent branch, not this tree's farmd: it carried a
warm-Rank line this tree doesn't have and predated submit adoption, so
nothing here proves current farmd, Rank, packing quality, fair share, or
a NAT execute box. The overlaps in that report are guest lifetimes rather
than concurrent burn, too, so they don't show saturation either.

Official images for a real deployment, pin by digest never tag: base
26.1.0-el9 manifest
`sha256:73f9350b698a73aa5a2fbed9a9410b2c9dcdab1adf8769d0a3908100e59cb2b9`;
LTS 26.0.1-el9
`sha256:ebda1b8976afe11908a52f82be0a496be898a30f58e127d0cb312c7ae24319a9`.
Nixpkgs htcondor 24.2.2 is broken; the demo's tarball shape or these images
come first.

## Wiring a pool

Coordinator (submit side), one config file names the backend; HTCondor's
own pool, token, and CCB configuration stays in `condor_config`:

```json
{"backend": "htcondor", "state_dir": "/srv/farmd", "submitter": "me",
 "condor_config": "/etc/condor/condor_config", "condor_bin_dir": null,
 "schedd": null, "inventory": ["ep1"],
 "upload_quota_bytes": 67108864, "upload_quota_files": 64}
```

`log_cap_bytes` defaults to 8388608, `command_timeout_secs` to 60; the
upload quota is explicit policy with no default. Then every client verb
takes `--backend-config FILE` instead of `--server/--token-file/--server-key`.

Execute box: the same worker JSON the reference worker takes (profiles,
digest-pinned images, labels, veto), its attributes in the startd config,
and farmd as the job wrapper:

```bash
farmd adv htcondor attrs --config worker.json --node ep1   # FarmNode/DataTier/Profiles/Labels
# in the startd configuration, beside that output:
#   USER_JOB_WRAPPER = /usr/local/bin/farmd-wrapper
# where farmd-wrapper is:  exec farmd htcondor wrapper --config worker.json --node ep1 "$@"
```

The two spellings above are both correct, and the difference is who
runs the command. `attrs`, `pool-templates` and `pool-check` are what
an operator runs, so `farmd adv htcondor` teaches those three.
`wrapper`, `launcher`, `launch` and `capacity-ad` are protocol that
HTCondor, a unit, a shim or a startd cron starts, so they stay off
that listing, running one under `adv` refuses it by name, and their
old argv hasn't moved at all. The wrapper's `exec` line therefore
stays `farmd htcondor wrapper` deliberately, as does every unit,
cron line, shim and template this page shows or farmd renders for
this cycle; don't rewrite one to match the guides. The command's
help still documents the whole surface, since an operator installs
the protocol even though a person doesn't type it.

The transferred executable is a refusal script and the wrapper ignores it
(it parses exactly its own `--config`/`--node` pairs, then stops: no
trailing token, option-shaped or not, can redirect it):
a job names a profile, and argv, image, and network come only from the
execute box's config, rechecked there (class, network, labels, resources,
veto, allowed submitters) because ads are claims and config changes after
matching. `inventory` is the node list of record, required non-empty with
no discovery opt-out: an empty or absent list refuses by name at load
(`bad-config: inventory is empty`) for every backend-config verb, `health`
included (the wrapper and `attrs` load a worker config, not this one), jobs
require a listed `FarmNode`, and `queue` shows no other ad. Collector
identity is self-asserted in the ad itself — observed on 26.1.0, a
hand-inserted ad spoofing another box's identity was accepted and retained
verbatim — so farmd ships no identity clause in any job expression, and the
inventory is a filter, not authentication. The standing-pool templates
below close the publish side instead: `COLLECTOR_REQUIREMENTS` binds each
node token to its own ad names, which the pool proofs showed rejecting a
replayed ad under another name. A pool wired by hand without that clause
keeps the older exposure, and a real startd claiming a listed node with
that node's own token remains what it is, a compromised node. What the view can do honestly is refuse to pick a winner:
a listed node is shown only if every ad claiming it parses to one and the
same `Name` root (the suffix after the last `@`, non-empty on both sides,
so a partitionable slot and its dynamic slots share one). More than one
root, or any missing or malformed `Name`, drops the node and names it in
`queue`'s `ambiguous_nodes` — always present, names only, never roots or
claimed capacities. Ambiguity is never an error and never a matchmaking
veto: live, the negotiator ignored the hand-inserted ad and the real box
ran the job, so a submit whose only node is ambiguous still submits, and
so does one whose only fitting node is ambiguous beside an honest
non-fitting survivor: while any listed node is ambiguous the static fit
refusal (`no-worker-can-fit`) is suspended outright, because an ambiguous
node's claims cannot establish fit honestly and the survivors alone
cannot establish that nothing fits. One inserted ad therefore buys no
submit, queue, or health denial of service. The price is explicit: in
that state a job that fits nowhere queues instead of refusing by name,
still bounded by the job ad's inventory requirement, and stays
queued until a listed node can run it or the operator cancels it (nothing
re-judges fit when the ambiguity clears).
This must be a dedicated pool whose schedd WRITE policy admits only the
coordinator (and HTCondor itself): the transferred
farmd envelope is not farmd-authenticated, so `allowed_submitters` in it is
only as strong as that WRITE policy — anyone else who can submit can name
any submitter and profile. The demo's ALLOW_WRITE is that shape.

## A standing pool, from one inventory

`farmd adv htcondor pool-templates --config POOL.json` prints every file a
standing pool needs and installs nothing. What it renders keeps the
old spelling throughout, for the reason above. One strict inventory generates
the backend list, every `ALLOW_*` list, `COLLECTOR_REQUIREMENTS`, and the
token script, so they can't disagree about which nodes exist — a node in
one list and forgotten in another is how a pool advertises a box it won't
accept ads from. Capacity, tier, profiles, and labels come from each
node's own worker config, and a box that couldn't advertise gets no
template at all: no tier, a governor, a cpuset profile, a host profile,
fractional CPUs, or zero disk all refuse by name before anything prints.

The shape is the one the pool proofs ran, with standing intervals in place
of their five-second cycles:

- Condor runs in digest-pinned Podman containers (`--pull=never`), one
  server with master, collector, negotiator, and schedd, and keyless
  execute nodes. Each node token may advertise and act as a client, the
  operator's token is the pool's only WRITE, and daemon traffic rides
  family and match passwords, so `DAEMON` and `ADMINISTRATOR` stay
  undefined. `COLLECTOR_REQUIREMENTS` judges identity plus name and never
  `MyType`, because a sender asserts that string while the update command
  picks the collector's table. `IGNORE_INVALIDATE` is on, since
  invalidation isn't covered by that clause.
- Every daemon binds a fixed shared port outside the hosts' ephemeral
  range, and execute nodes reach the server through classic CCB on their
  own private network. A shared port that draws an ephemeral port collides
  with whatever the host hands out next, and the failure reads as a node
  that advertises without an address.
- Slots are partitionable, with absolute CPU, memory, and disk from the
  worker config. Percentage disk provisions from what the daemon sees,
  which on a container is the host filesystem, so two nodes with the same
  config would promise different disks. Mixed shapes then carve naturally:
  the proofs ran small and medium jobs concurrently on one node, queued
  work that didn't fit the leftover, and reclaimed the slot when a job
  finished. A second, backfill slot shadows the same resources unless a
  node turns it off, takes only `backfill` work, and is preempted on
  `ResourceConflict`. An eviction spends one of the job's attempts, so
  backfill work should be short or carry attempts to spare.
- `START` judges class, classification, and a fresh capacity ad before
  the starter moves a byte. A startd cron republishes the veto and the
  envelope every 30 seconds with `If_Changed`, and `START` stops trusting
  it after `capacity_staleness_secs`. That's the part of the foreground
  governor a pool can use today — admission before matching, so a veto
  doesn't burn attempts in the wrapper. The ramp and the governed cgroup
  stay refused by name, because neither has been proven in a wrapper.
- The launcher advertises a hermetic manifest claim per container
  profile, and nothing matches on it yet (#3146
  validate-spool-typed-request-design). A slow thread of its own
  publishes `capacity/manifests.json` at startup, every five minutes,
  and when the config bytes change: one claim — hermetic mode, leased
  false, fingerprint, observed image digest — or the reason there
  isn't one, bound to a digest of the exact config it judged, with
  twenty seconds per profile and two minutes for the pass. The pass
  rotates its starting profile, beginning at a profile that timed
  out under what the previous pass had left, or else at the first
  profile it never attempted, so a hot host can't starve the same
  names on every pass — counting a truncated attempt as an attempt
  would hand the same boundary names the same short remainder
  forever, while a profile that wedges under the full twenty
  seconds still spends that bound only once before the rotation
  moves on. The publisher also meets HTCondor's own
  refusals on every reload, not just at startup: a device, identity,
  mount, delegated cgroup, unconfined seccomp or paths, or
  wall-timeout-only profile edited in later publishes that reason,
  and an undeclared tier, unsafe static spellings, or a governor
  outside disposable proof empties the set. The publisher holds the
  proof environment, so the disposable governed pool keeps its
  claims through a cron that can't see it.
  The capacity cron only reads that file, since resolving images
  inside a thirty-second cron would make a slow runtime look like a
  dead node. Every successful run emits `FarmManifests` with its
  time, config digest, and the current profile tokens, labels, tier,
  and governed identity; a missing, torn, stale, future-dated, or
  mismatched fact emits the empty set rather than omitting the
  attributes, and ordinary capacity never vetoes on it. A worker
  config that won't load isn't a successful run, though — the cron
  prints nothing, and the previous terms stale out through capacity
  staleness in `START` and the parser's fifteen-minute manifest
  bound. Both startds run the cron, but the parser believes only the
  foreground partitionable ad, so a background or dynamic slot can't
  lend a node a claim. It joins a claim only where those current
  terms still equal the installed static ad, so a config edit that
  changes a profile's network or classes, adds or removes a profile,
  or moves labels, tier, or the governor owes a template reinstall
  before claims return; ordinary capacity stands in the meantime,
  and an image-only edit needs no reinstall. A claim is a runtime
  claim, too: an image deleted a minute after a pass keeps its token
  until the next one. The launcher and the wrapper now re-derive a
  pinned claim before work runs, so that window can't run the wrong
  profile, but no submit path pins one and there's no `START` term,
  no submit requirement, and no lease behind any of this; a real cron
  beside both startds still owes the disposable proof.
A startd sees its own tree, the shared config and scripts, the
capacity directory, and the launcher socket directory, with those
three read-only in both startds; custody beside the socket stays
host-owned, and a sister token doesn't exist in the container.
The farmd binary rides
read-only too, while each startd still writes the rest of its own tree,
including its token, config, execute tree, logs, and worker state; none
of that reaches capacity inputs, custody, or another identity. Daemons and shims keep host networking, though, so host TCP and abstract
sockets remain reachable. Every pool container carries the executor's
containers pin from the state root no container sees, dropped
capabilities, private namespaces, a read-only root, and pids and
memory bounds; token minting has no network, and client shims see
`usr` plus the server state rather than the pool. The isolation rerun's negative legs passed.
Undefined-identity reachability, a real ExecStop, SELinux,
memory and pids enforcement, and host-environment absence still
owe a run,
and turning `IGNORE_INVALIDATE` off has to appear in a deployment's
record, which the template header now prints. A startd that races
the collector may never gain a CCB address, so deployment waits until
`condor_status -collector` answers before starting startds, including
after a collector restart or reboot. A `no-ccb-address` or
`background-no-ccb` reason persisting past several 30-second intervals
earns one restart of the affected startd unit, then investigation. An old launcher keeps
publishing the old fact paths while a new cron reads `capacity/`, so a
node vetoes until the launcher restarts. Shared trees take `:z`, though a host with SELinux disabled can't settle relabelling, the unlabeled binary included. farmd's pin replaces `CONTAINERS_CONF_OVERRIDE` rather than merging
with it, so engine settings a host supplies only through an ambient
override don't survive, and ambient `podman ps` may not see farmd's
containers at all. A by-hand listing, exec, or stop must replicate the
unit's environment while keeping `CONTAINERS_STORAGE_CONF`; a systemd
service ordinarily inherits neither shell variable, so the pinned image
has to be pulled into the store the service sees. The host launcher accepts
a scratch directory under its execute root and nothing else, checks the
peer's uid, and bounds what actually runs on the box: one attempt per
scratch, the worker's slots in flight, and aggregate declared CPU, memory,
and disk inside the worker's totals. HTCondor's bookkeeping isn't a host
quota — a backfill shadow, a stale ad, or a doubled starter can each match
past the envelope — so the launcher is where the envelope holds. It runs
Podman work only, because a host job shares the PID namespace where a
daemon's `/proc/<pid>/environ` carries the family session secret, while a
sibling container has its own. Every launch is recorded by job, outcome,
and time, with no path in the record. The client keeps its stream open for
the whole attempt, so when the starter signals it on eviction or cancel,
closing its write side is the launcher's notice and it waits, bounded, for
the aborted result before exiting; a
primary job arriving inside that vacate window waits it out, bounded,
rather than spending an attempt. The wrapper also dies with a restarted
launcher, though the successor can admit beside wrappers still stopping
containers for that window. Declared disk bounds admission, not writes.

HTCondor suffixes the real hostname onto the schedd name, so read it from
`condor_status -schedd -af Name` once the server is up and put that exact
name in `backend.json`; skipping the step leaves submissions unable to
find the schedd. Readiness is an ad the negotiator can use, not an ad that exists. A node
reads claimable only with a CCB address, a partitionable slot, and a data
tier; `queue` names the rest in `not_ready_nodes` and doesn't show a
node with no partitionable slot as a worker at all, since every job
requires a partitionable or dynamic slot and a legacy static ad was
visible but never usable, and
`farmd adv htcondor pool-check --backend-config FILE` says which reason applies
and exits 1 until every listed node is ready. Run it after any config
change and believe it over the daemon logs. Submit fit doesn't consult
readiness, since a shared port that hasn't bound yet may bind in seconds
and refusing the job would be the wrong answer.

Classification decides what content may reach, before anything transfers.
A job declares `--classification internal-only` or `external-approved` with
an `--approval-ref`, 64 lowercase hex hashing the decision record rather
than naming it; undecided refuses at submit, before the record and before
the schedd, because a queue isn't a place to park a data decision. A worker
declares `data_tier` as `internal` or `approved-only`. The tier sits in the
job's `Requirements` and the classification in the startd's `START`, never
in `Rank`, since a preference can't enforce a boundary. The wrapper
rechecks both against its own config, which is a drift backstop rather than
the gate: by then the bytes have travelled. The schedd belongs to the
internal tier either way, because its spool holds whatever the pool
transfers, and outputs and logs inherit the job's classification. A
reference worker with no tier takes only undecided work, so classifying a
job or configuring a tier each fail closed against a peer that did neither.

An execute token carries only its two ADVERTISE scopes, and every daemon
denies it READ outright, since ADVERTISE would otherwise imply it. One
`condor@domain` identity covers schedd, master, and
negotiator without a name bound to it, so the shape is close rather than
exact.

### Revoking an execute node (#703)

Revocation is not immediate. On a standing pool generated by
`pool-templates`, revoking `<node>` via `farmd token revoke --state DIR
--id <node> --htcondor-revoke-file <root>/<server>/config.d/99-revoked.conf
--htcondor-domain <domain> --htcondor-state <root>/<server>/farmd-state
--condor-reconfig <root>/bin/condor-reconfig-server
--condor-vacate-job <root>/bin/condor_vacate_job
--condor-config <root>/usr/condor_config [--schedd <schedd>]` applies four
bounded layers:

1. Revokes the `farmd` API token and pending pairings and records `<node>` in
   `<state_dir>/revoked-nodes.json`, so new submissions exclude `<node>` from
   `Requirements` immediately.
2. Writes `<root>/<server>/config.d/99-revoked.conf` (`DENY_ADVERTISE_STARTD`,
   `DENY_ADVERTISE_MASTER`, `DENY_CLIENT`, `DENY_READ`, and
   `NEGOTIATOR_SLOT_CONSTRAINT = (FarmNode =!= "<node>" ...)`) and sends
   `SIGHUP` to `condor_master` (`condor-reconfig-server`, keeping
   `DENY_ADMINISTRATOR = *`). New matches stop within one negotiation cycle
   (`NEGOTIATOR_INTERVAL`, **<= 20 s**), and any stale collector ClassAd
   expires within `CLASSAD_LIFETIME` (**<= 90 s**).
3. Runs `condor_vacate_job -fast` against jobs running on `<node>`, evicting
   running work within one schedd shadow teardown (**<= 30 s**, bypassing
   `MAX_JOB_RETIREMENT_TIME`) and returning evicted jobs to Idle to rematch
   on healthy nodes.

A reused claim judges the ad from match time, and a leftover dynamic slot
carries its claim-time capacity ad without refresh, so a veto can take up
to the staleness bound to close every route; symmetric re-evaluation held
the line in the live proof, and the bound is what closes it for certain. There's no profile
floor either: a submitter declares the classification, outputs inherit it
on the record alone, and an internal bundle lands in the coordinator's CAS
and spool before matching, so "the schedd belongs to the internal tier" is
an assumption an operator must honour. The opaque approval reference rides
the envelope to the execute box. A label still isn't a gate.

No object-store plugin is configured. The host-store plugin seam is where
one belongs once bucket ownership and consent are decided, and the templates
disable job-supplied transfer plugins meanwhile. Inputs and uploads still
travel whole through the schedd.


## Mapping and data path

Durable farmd record first, then `condor_submit -terse`; cluster/proc live
only in the coordinator's private record. A crash or timeout after the
schedd accepted and before the id was recorded leaves the record
unconfirmed with its reason (a spool failure records one too), and the
next read, repeat, or cancel asks the schedd by `+FarmdJobId` and adopts
the one matching job, so cancel really cancels it. Several matches
refuse as `scheduler-ambiguous-submission` without picking a winner,
since both jobs write one spool. No match refuses a repeat as
`scheduler-submit-unconfirmed` with the stored reason, and farmd won't
resubmit it: absence now doesn't prove the job never ran, because it may
have run and been purged, its transaction may not have landed yet, or the
config may now name another schedd. A person decides whether that work
runs again, under a new idempotency key.
Profile/class/network and labels are `member(...)` requirements over startd
attributes; classes also set job priority. `condor_q -json` ads join the
record on every read, in one batched constraint query for every job the
verb needs, fetched before the transaction lock rather than one serial
query per job under it. The constraint names the FarmdJobIds and each
recorded cluster.proc besides, so an ad naming somebody else still
refuses as `scheduler-protocol` instead of looking gone. An ad only
reconciles the record it was fetched for: a job that appeared or changed
while the query was in flight comes back unreconciled and named as such,
never terminalised on a missing ad, and `cancel` refuses
`scheduler-record-changed` rather than acting on one. A failed batch
fails the whole verb by the tool's name with nothing mutated; there's no
serial fallback, and a queue large enough to overflow the tool's
arguments or capped output refuses by name until pagination exists.
Terminal records and confirmed repeats need no query at all. Idle/held is
queued (hold reason named), running/
transferring/suspended is running, `NumJobStarts` counts only starts
already ended -- 0 throughout the first start, in the schedd ad and the
starter's `.job.ad` alike, on HTCondor 26.1.0 and 25.0.15 both -- so a
live generation is that proven prior count plus one, except that an
exit shows as running for ~2 s with the count already incremented
and `ExitCode` set, indistinguishable from the live next start, so
an ended-state poll rolls any phantom generation past the count
back rather than wedging the record, and a wrapper whose
`.job.ad` carries no single such count runs nothing (an eviction is a
lost lease), removed is cancelled or aborted, completed is
judged from the wrapper result — no valid result is
`wrapper-result-missing` could-not-run, never success. `cancel` is
`condor_rm` plus the reference tombstone shape. Terminal records never
re-query; `leave_in_queue` keeps the schedd copy for the operator.

Outputs are the quarantined one-upload shape, simplest form. The wrapper
packs declared outputs into one bundle (one format byte, then contents in
sorted path order; the declaration's sizes and hashes define the slicing)
and HTCondor's authenticated transfer streams that file, the result, and
the capped log into the coordinator spool. No execute box holds a CAS
credential. At first observation the coordinator spends the attempt in the
persisted upload ledger, verifies bundle and files against declaration and
quota, and only then promotes whole objects to `cas/objects/<sha256>` with
a manifest beside them. The fence it spends comes from its own record, the
generation the schedd's count established, never from the worker's intent,
so an intent naming another generation refuses as `stale-generation` and
spends nothing; a restored verified upload gets the same check. Input
bundles are CAS objects too, transferred natively and
hash/HEAD/tree-verified on the box. `collect` hash-checks every artifact
it writes.

Attempt timings come back in the reference worker's shape: typed
`attempts[].timings` beside the bounded setup suffix in the reason, setup
alone for a setup fault (the intermediate attempt a requeue ingests
included), run and collection once those phases happen, and nothing for a
refusal before setup ran. Two phases aren't quite the reference's,
because HTCondor transferred the bundle before the wrapper existed.
`fetch_ms` is therefore the wrapper reading that file rather than the
network, `cache` is always `off` for a bundle since an execute node has
no bundle cache, and the transfer itself stays unmeasured. The
coordinator keeps only numbers inside the shared bounds and phases the
outcome can carry, so absurd figures from an untrusted box drop instead
of losing a verified result. A result an older wrapper wrote, without
the field, still parses; upgrade the coordinator before the wrappers,
because an older coordinator refuses a result that carries timings.

`farmd health --backend-config FILE` is the read-only tray snapshot
(USER_GUIDE.md, Health and tray polling), on Linux only — a Windows
client speaks the reference wire alone and refuses `--backend-config`
by name, so an HTCondor farm has no Windows tray: coordinator records as last
reconciled, with no lock taken and nothing created, a capped CAS and log
scan (spool excluded), then one `condor_status` given only the remaining
health deadline, which is also checked inside the record, storage, and
ad loops (records capped in count and size). It never calls `condor_q`,
reconciles, or promotes an upload — the client verbs batch their query
now, but health still won't mutate a record or spend its deadline on a
schedd — and it degrades by name while any
job is non-terminal. An ambiguous node drops out of its worker counts
without being named there; naming it is a health-schema change of its
own, and `queue` carries the name meanwhile.

## Gaps, in the order they will bite

1. **Private and tunnelled networks unproven.** Direct IPv6 between two
   internal hosts is proven on 26.1.0
   (`ai_docs/reports/measurements/2026-12-17-htcondor-cross-host/`), and a
   private loopback node couldn't reach the collector at all. The shipped
   demo is loopback, and the earlier two-host scratch pool's binary wasn't
   this tree's, so neither adds a NAT or link-drop claim. CCB is connection
   reversal, not a relay (the access point must accept inbound TCP,
   private-to-private unsupported), and link drops and a real NAT execute
   box are the production gate.
2. **Grant-before-bytes does not exist.** Declaration and bundle ride one
   schedd transfer, so the capability is spent before any CAS write, not
   before the bytes travel; the spool is pre-bounded only by `request_disk`
   and pool policy (startd disk enforcement was off in the spike). No
   presigned URLs, chunking, resume, dedup, or CAS GC; whole objects in
   RAM under quota. Logs arrive at exit, not streamed.
3. **The governor ramp and cpuset refuse by name.** Admission moved before
   matching — a capacity cron publishes the veto and envelope and `START`
   bounds how old that ad may be — but the foreground ramp, the governed
   cgroup, and allocated CPU sets have no proven wrapper execution, so a
   governed box or a cpuset profile advertises nothing and runs nothing.
   Partitionable slots are whole CPUs (the container quota is still
   exact); exclusive jobs and non-safe-id labels refuse. The generated
   pool has run as a disposable loopback pool with configs split
   mechanically from the templates
   (`ai_docs/reports/measurements/2026-12-16-htcondor-generated-pool/`):
   both tiers ready, a veto holding work idle with no starts, and a
   primary job reclaiming long backfill at one attempt. It has also run
   across two hosts with synthetic tiers and sleeping guests; tunnels,
   private nodes, queue scale, and a standing deployment remain unproven.
   Declared outputs need `+FailureFiles` to ride a requeued exit, which
   a spool-watching drill proved for the generations it watched. Custody
   lives in launcher-owned state rather than result text: the wrapper
   records spawn risk before spawn, refusing where it can't, and clears
   it only on proven removal, while a risk file that outlives a launcher
   holds the whole node on restart until an operator proves the
   container gone. An evicted
   scratch the starter deleted isn't recreated by the launcher, though
   the wrapper's own custody result may rebuild a stub tree.
   The politeness mechanisms now exist behind that refusal. Placement
   sits beside class: foreground work reserves CPU and memory against
   the live band, while background work reserves memory under its own
   cap and concurrency on a separate startd, runs at nice 19 with the
   idle weight, and yields first. `START` mirrors the launcher's
   admission refusal term for term apart from the host reserve —
   benchmarks whole, a factor at or below 1000 raw, rounding up,
   slots, shared base, shared disk — and the declared snapshot it
   judges is dated, republished on a heartbeat, and vetoed when it's
   absent, torn, stale, or future-dated, so a dead launcher can't look
   fresh because the cron kept running. Reclaim needs no grant file:
   the launcher reclaims only when a validated foreground job fits
   once background work leaves, it takes the deficit with background
   backfill first, and it judges every pass of the wait. None of it
   lifts `governor-scheduler-unproven`, and
   `FARMD_GOVERNED_CONDOR_PROOF=disposable` is a gate for that proof,
   not evidence. The [disposable placement
   proof](../../ai_docs/reports/measurements/2026-12-18-htcondor-placement/REPORT.md)
   has since run all twelve cases on a busy shared box: two backfill types
   coexisting, governed beside ungoverned, missing and invalid facts
   matching nothing (HTCondor drops vanished cron attributes), stale
   fallback, snapshot honesty, drift reclaim twice, attempt-free
   resubmission, and freeze beside veto; both crons published
   throughout, including while the launcher was stopped, which earns
   cron permissions in the disposable shape and no wider. An old job on a new node, a
   new job on an old node, a binding host reserve, steady-state
   reclaim, and the accounted leg still owe live evidence, and lifting
   the refusal stays a separate reviewed decision.
4. **Setup retries and submit adoption, live-unverified.** Since 0.8.0
   (#3068 htcondor-setup-retry) a written `could_not_run` -- veto, absent
   profile, governor, cpuset/device-unproven, admission refusal, unknown
   starts, bad transfer -- exits the wrapper 75 and the same cluster
   restarts while `max_attempts` remain; a job that ran (failed and
   timeout included) or aborted exits 0 and never retries, and the result
   file, not the exit code, is the record. The submit file says it in
   HTCondor's supported spelling, `max_retries = max_attempts - 1` with
   `success_exit_code = 0` -- the manual's maximum restarts after a
   non-success exit ([26.1.0 automatic job management](https://htcondor.readthedocs.io/en/latest/users-manual/automatic-job-management.html),
   [JDL](https://htcondor.readthedocs.io/en/lts/man-pages/htcondor-jdl.html)) --
   not a hand-written `on_exit_remove`, because the manual never states
   whether `NumJobStarts` (locally an ended-only count, above) has
   incremented when that expression evaluates, so its bound would be a
   guessed off-by-one, and `ExitCode` is undefined on a signal exit.
   `periodic_remove` and the wrapper (an extra start runs nothing; a
   removal past the max with no cancel is `attempts-exhausted`, not a
   cancel) stay backstops. Divergences, named: every start advances the
   generation, and an ordinary fault still isn't a free `refused` --
   a deterministic fault burns its attempts fast, no backoff, and no
   different-node requirement, hard or soft, so the same box may
   take the retry. The typed giveback below is the one attempt-free
   refusal, and only a pinned claim can earn one.
   A missing declared output holds a job, so an early farmd wrapper error
   leaves the three declared files and retries, while no farmd wrapper
   (the exit-97 placeholder) or a wrapper killed before answering lands
   held, operator-owned. Declared outputs don't ride a requeued non-success exit, so the submit
   file also names the result and log as `+FailureFiles`; a disposable
   drill watched the spool and saw each generation's reason arrive and
   land on its attempt. No result is
   `lease_expired`, and a spool result
   older than the final start is `wrapper-result-missing`, never a false
   `failed`. Only a written `failed` proves the profile ran: an eviction
   can still re-run one, bounded as before. Mixed versions degrade
   safely by reasoning, not observation -- a new coordinator with an
   old always-zero wrapper is the old terminal behaviour, an old
   coordinator reading a sentinel exit still reads the result, though
   one older than the timings field refuses a result that carries it;
   retry needs both new, and the coordinator goes first. **Adoption is
   proven on a real pool; the restart count still isn't.** The fake
   schedd applies the manual's restart count to the fields parsed from
   the emitted `job.sub`, so a demo run still owes the restart count,
   transfer timing, and holds. The batched constraint doesn't rest on
   it anymore. A disposable HTCondor 26.1.0 pool — server and execute
   nodes in Podman with IDTOKENS, shared ports, and CCB, first on
   loopback and then with the execute node on a second host over direct
   IPv6 — evaluated `member(FarmdJobId, {...})` exactly as the code
   spells it. The load-bearing case held: `FarmdJobId` is undefined on
   a job that never carried one, and the recorded-cluster clause still
   surfaces that ad, so a cluster naming nobody, or somebody else,
   refuses as `scheduler-protocol` rather than looking gone. Two
   clusters carrying one id both come back, a wrong proc matches
   nothing while a nonzero one matches its own ad, and an absent id is
   an empty answer rather than an error. Farmd's own lost submits then
   adopted on read, on repeat of the same key with no read in between,
   in a mixed batched queue, and on cancel, with one counted
   `condor_q` for the queue. While two jobs carried one id the record
   refused as `scheduler-ambiguous-submission` and adopted once the
   extra was removed, and a zero-match repeat refused with nothing
   resubmitted. The scripts and both logs live in
   `ai_docs/reports/research/2026-12-16-farmd-htcondor-adoption-pool/`,
   with the limits stated there: two ads at one cluster.proc stay
   fake-only, since a real schedd won't produce them, and scale wasn't
   asked. What those runs didn't do is kill `condor_submit`
   mid-transaction: the shim lost the answer after the schedd had
   accepted the job, which is the state farmd has to recover from, but
   how a transaction settles when its client dies before the reply
   stays unobserved, and it needs a tracking issue of its own. Health reports
   `last-reconciled` jobs by design rather than for want of a query,
   and there's still no verb to abandon an unconfirmed record a person
   has settled, so health keeps counting it. Queue-depth quotas,
   retention and pruning (records, spool,
   `leave_in_queue` jobs), and aged-job protection are the schedd's or
   nobody's.
5. **One submitter per coordinator.** The token script mints one scoped
   token per identity and keeps execute nodes keyless, but moving a token
   to its node, rotating it, and distributing a revocation expression are
   operator work, and nothing enrolls a node on its own. Suspend
   through the container wrapper, plugin credentials, second-machine
   cancel timing, and schedd backup/HA are unproven.
6. **Trust is unchanged.** Quarantine bounds one attempt's bytes; it does
   not prove an untrusted box computed honestly. Result trust (quorum,
   Sybil) is a separate problem, and worker capacity in `queue` is ad
   claims collapsed per node, an operator view, not matchmaking's input.
   A generated pool binds each node token to its own ad names at the
   collector, which the proofs showed rejecting a replayed ad under
   another name, but farmd's own view still can't authenticate what it
   reads: an inflated ad under the real root wins the totals if the
   collector let it in, root-checking can't see it, and a compromised
   node holding its own token can claim a sister's tier in its ad. The
   inventory and `ambiguous_nodes` are a filter, and the wrapper's tier
   recheck is the last line, not a proof about the box. An approval
   reference isn't an authorization either, since farmd can't know the
   decision record exists.

Governed wrapper enforcement belongs to the launcher, not the startd.
The launcher starts the same governor runtime the reference worker
uses, creates each job in its placement cgroup before spawn, and
keeps custody accounting until removal is proven. The payload enters that cgroup; the wrapper stays outside it. The disposable pool proved band caps, freeze, and
reclaim together, but a binding reserve is still missing, so
`governor-scheduler-unproven` stays in place.

Attempt-free Condor displacement belongs to the coordinator, and the
mechanism exists now. HTCondor retries count starts, so an evicted
cluster ends cleanly and reconciliation records a durable
resubmission intent — a new epoch, its generation base, and whether
the tool has started — before any caller reaches `condor_submit`,
which runs outside the transaction lock. One allowance drives the
submit file, the transfer's `max_starts`, and the wrapper, so at most
`max_attempts + 16` starts can ever run work, and the sixteenth
reclaim ends the job as `evictions-exhausted` rather than climbing on
every poll. Attempt history survives, because cluster-local starts
translate at the coordinator boundary.

A typed giveback rides the same epoch machinery, and it lands dark.
The wrapper result carries a closed `giveback` kind -- today only
`manifest_claim_mismatch`, with the claim the box did re-derive
where it derived one -- rather than asking the coordinator to
recognise a reason prefix, and the wrapper exits 0 for it, because
exit 75 would let `max_retries` rematch the job hot inside the
cluster before the coordinator saw the field that's supposed to
make the start attempt-free. The coordinator then records the
attempt as `given_back`, counts it job-wide beside the evictions,
and resubmits under a per-node hold in Requirements: the refusing
node releases only on a manifest publication the refusal couldn't
have seen (`FarmManifestsObserved` past the future-skew margin) or
when a backoff passes, five minutes doubling to the fifteen-minute
staleness cap. Other nodes aren't held at all, since a stale ad on
one box shouldn't cost a job the rest of the pool. Sixteen
givebacks end the job as `givebacks-exhausted`, and every fence --
background work, a foreign node, a stale or extra start, custody
in doubt, a claim spelled unlike a claim, a cancel already
recorded, a job the record never pinned -- keeps the ordinary
`could_not_run` and spends the attempt. Custody is the launcher's
to judge, from state it owns: a retained container record, spawn
risk nobody cleared, or a job cgroup that won't empty rewrites a
giveback (or a reclaim) into an ordinary refusal before anything
transfers, whichever way the wrapper ended, because a record an
earlier crash retained stands beside a refusal whose own words
say nothing about it. A job that ran keeps its result either way.

The envelope now carries the whole expected claim, still dark.
Mode, leased, fingerprint, and image digest travel together in one
typed field, because a fingerprint alone can't be inverted into
the digest the cron token contains, and the comparison is whole:
a digest-only difference gives the attempt back exactly as a
different fingerprint does. The coordinator keeps the pin in its
record beside the holds and copies it into every spool, since a
giveback rewrites the spool from that record and a pin living only
there would come back unpinned in the new epoch. No submit path
sets it, static fit doesn't judge it, and no requirement renders
it, so only a hand-written disposable record can pin a job today
and an edited envelope alone can't earn a giveback.

Two re-derivations stand between a pin and a spawn, and only the
second is the authority. The launcher judges the claim after the
bundle hash and before the admission wait, through the same
resolver its manifest thread publishes with, so background work
isn't reclaimed and no declaration or cgroup stands for a job the
box already knows it can't prove. The wrapper then derives it
again from its own single config load, just before the executor
plan, because the config and the image store both had the whole
wait and setup to change in; admission, the claim, and the plan's
profile all read that one load, so an edit landing during setup
can't talk the check into a profile the plan won't run. A deleted
image, an edited or deleted profile, a scheduler refusal the
publisher wouldn't have advertised, and a config that won't load
are all the claim gone, while a veto, tier, or label refusal
beside a claim the box still proves whole keeps its ordinary name
and price. A client that went away, or custody in doubt, takes no
launcher giveback either, because an eviction isn't a claim
disagreement and a held envelope has to keep the flow that holds
it. An image deleted between the wrapper's check and the plan's
own preflight stays an ordinary setup refusal under
`--pull=never`. Matching still owes the requirement and the
disposable proof, which is also what will say whether claim reuse
and partitionable leftovers re-judge the hold, and nothing here
authorizes a pin in a standing pool before that requirement rides
along with it.

The retry rule is deliberately narrow. Farmd retries what it can
prove didn't happen — spool, verified input, and spawn failures stay
not-started for the next reconciling read — and everything after the
marker is adopted by job and epoch or named unconfirmed for a person,
since absence in `condor_q` doesn't prove a transaction never landed.
Resubmitting a refused or unparseable submit would be exactly the
duplicate the epoch exists to prevent. A downgrade isn't free either:
an older coordinator won't load a resubmitted record, and an older
wrapper refuses an envelope with fewer starts left than
`max_attempts`, so both move together.

Honest limits remain on this side. Oversubscription isn't fully
delivered for foreground work on Condor, because its requests
still carve the partitionable slot raw. Background requests are
bookkeeping, so background oversubscription is real even though `START`, submit
fit, and the launcher account the same way; and two jobs in one
negotiation cycle see one declared snapshot, since the cron publishes
every thirty seconds, so the launcher settles that race and its loser
waits or spends a start. The judged envelope also isn't bound to the
wrapper's second parse by a hash. The disposable proof showed two
evictions and resubmissions with no consumed attempt, but governed
execution still lifts only on a separate reviewed decision.

A coordinator that dies after the started marker can leave a job
unconfirmed forever, since no verb abandons that record yet and cancel
doesn't rescue an intent whose adoption matches nothing. The priced
scratch and the ext4 image still aren't in the storage leaf, health
reports primary running work alone rather than both placements, and a
hand-wired box needs the launcher and its capacity cron beside the
attributes `adv htcondor attrs` prints, because attributes alone publish
no capacity and enforce no quota.
Current and envelope fit on the reference side still compare raw
numbers, which is conservative rather than unsafe, so an
oversubscribed job that fits at submit may not read as fitting the
reference claim yet.
Generated expressions also run through the pinned image's own
`classad_eval` in the farmd suite, and the disposable proof refuses
by name without that image. An ordinary validate on a host without it
skips those cases, so `FARMD_CLASSAD_REQUIRED=1` is part of proof
preparation rather than something a green suite implies.
