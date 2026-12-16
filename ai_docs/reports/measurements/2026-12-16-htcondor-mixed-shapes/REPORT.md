# HTCondor mixed shapes: partitionable CPU and memory vectors on two hosts, and a port that hid a node

[galaxy_preview_int] 2026-12-16, disposable pool `r2`, under #3008
job-farm-prototype. One pool, two execute nodes, fifteen farmd jobs, then
teardown on both hosts, checked in the log. That scope is the claim. This isn't a
standing deployment, a scheduler-quality result, or proof of the farmd
code this report lands beside.

Hosts appear as host-a and host-b throughout, with execute nodes `ep-a`
and `ep-b` and documentation addresses. `logs/run.log`,
`logs/daemon-excerpts.log`, `evidence.json`, and the analysis regenerated
from that JSON are the evidence; tokens, the pool key, and the raw run
directories aren't here and never belonged here.

## The short answer

- **In this run, mixed shapes packed by vector on both hosts at once,
  through farmd.** Each execute node held four dynamic slots at the same
  time (4c/1024MiB, 1c/8192, 2c/4096, 1c/2048), which is 8 of 8 Condor
  CPUs and 15360 of 16384 MiB, and the partitionable slot then advertised
  0c/1024MiB. Guest timestamps put all eight job guests together for
  34.3s, and every guest reported the fractional quota farmd asked for:
  a 3500m job became a 4-CPU dynamic slot but kept `cpu.max=350000
  100000`, and it used 35.1 CPU-seconds around a 10s burn. Those overlaps
  are guest lifetimes, not concurrent burn, so this shows admission and
  accounting against artificial caps rather than saturation or
  enforcement under load.
- **Admission held jobs idle in both dimensions, and smaller work ran
  past a waiter.** A 1c/4096 job stayed idle beside a 1c/3072 leftover on
  each host while a later 1c/2048 job started in the same cycle that
  rejected the waiter. A 1c/512 job then stayed idle when memory fit and
  CPUs didn't.
- **The failure worth keeping is about ports, not scheduling.** The local
  execute node advertised a public ad for almost two minutes while the
  negotiator couldn't use it at all, because its shared-port daemon
  couldn't bind a port inside the ephemeral range. The one queue read
  before any submit called that node claimable, and farmd's code would
  have kept saying so, since the attribute list it fetches still doesn't
  include `MyAddress`.
- **Adoption gets no claim here.** Submit adoption and the batched schedd
  constraint (#3138 htcondor-submit-adoption) belonged to a separate run
  with the real adoption binary, so this pool didn't repeat a weaker copy
  of that probe. The binary here predates that work, as the next section
  spells out.

## What ran, and which farmd

The pool keeps the earlier hardened shape: HTCondor in Podman from a
preloaded local image ID, `a79b1aac...`, with the daemon reporting
26.1.0, host networking, keep-id, IDTOKENS required, keyless execute
nodes, name-bound `COLLECTOR_REQUIREMENTS`, CCB private networks, and a
systemd user unit for the host launcher on each host. Four things changed
for shapes. Both hosts ran an execute node (`ep-a` cold on host-a, `ep-b`
warm on host-b, 8 CPUs and 16 GiB partitionable each), the negotiator
used a 5s cycle (`NEGOTIATOR_CYCLE_DELAY=1`; the knobs the config
actually resolved are at the top of `logs/analysis.txt`), host labels let
Phase A pin shapes to a host, and the guest did real work. It touched a
quarter of its memory quota, burned its CPU quota for up to ten seconds,
slept out the rest of a 170s, 70s or 8s profile, and recorded start and
end epochs plus cgroup usage. The image wasn't digest-pinned in anything
this package can prove: host-b inspected that local ID to `/dev/null`,
nothing here ties it to a published digest or to the manifest pin in
`common/docs/farmd/HTCONDOR.md`, and the shipped script
accepts any `CONDOR_IMAGE` string without checking for a digest.

Farmd was a scratch 0.26.0 binary. The operator's record says it was
built from f4a7494d9 plus the warm-Rank line d7cda1ddb, the same build
the earlier cross-host run used, but the package itself can't prove that
provenance: it shows only `farmd 0.26.0` and `commit unknown` on host-b,
with no hash or version from host-a. That scratch side isn't an ancestor
of the tree this lands on, either. The two diverged at ecc6c3cbd, and the
scratch side carries unlanded manifest-credit work plus refusal wording,
which is how a "0.26.0" binary predates the "0.25.0" tree it lands
beside. The `job.sub` files show the difference without any git
archaeology, since they say `ON_EXIT_OR_EVICT` and carry the Rank line
while this tree emits `ON_EXIT` and no Rank at all.

Two limits follow, and neither is cosmetic. This run doesn't exercise
#3138 htcondor-submit-adoption, its batched query, or its upload fence,
because none of that code is in the binary. And although host-b reported
`farmd 0.26.0` at the same path, the run never hashed the binary on
either host, so "byte-identical" would be a claim nobody measured; the
shipped script prints both hashes now.

Every job went through the coordinator, the schedd, CCB claim activation,
the wrapper, the launcher socket, and a networkless sibling container
(`ifs=lo,` and `socket=0` in every guest record), and farmd collected all
fifteen outputs at one attempt each. A site control plane staged files
and started processes on host-b, which the sanitized log shows as
`<remote-exec>` and `<remote-cp>` rather than pretending it was ssh.
Condor's own connections went directly between the hosts. The connection
snapshot grepped only the pool's ports, so it supports the narrower
statement that host-b then held seven established connections to host-a's
collector port, plus a `[::1]:1456 <-> [::1]:39618` loopback pair on the
same grep; cross-host direct TCP to the collector stands, but the
snapshot can't say what else the host was talking to, and an earlier
draft that said otherwise overread its own grep.

The two clocks aren't a confound at this scale. Preflight recorded
host-b's epoch and then host-a's, 0.17s apart in sequence, which doesn't
prove exact sync but does make a 34.3s overlap hard to explain away as
skew.

| Phase | Shapes | Outcome |
|---|---|---|
| A, pinned per host | 3500m/1GiB + 500m/8GiB + 1500m/4GiB, then 500m/2GiB | 8 guests alive together, 34.3s common window (lifetimes, not burn) |
| A waiters | 500m/4GiB per host, then one unlabelled 500m/512MiB | idle on memory, then on CPU; started as slots freed |
| B, no host label | 11 Condor CPUs in four jobs | both hosts; one cycle matched two and rejected two, all four with the same `JobStartDate` second, 65.0s common window |

## The vectors, exactly

`logs/analysis.txt` carries every snapshot; the load-bearing ones are
these. Read the overlaps as guest lifetimes first, though, because a
citation will overread them otherwise. Each guest touched a quarter of
its memory quota, burned for at most 10s, then slept out its profile. In
Phase A the eight guests never burned together at all: the port failure
put host-b's burn about 110s before host-a's, so the 34.3s window is
mostly sleeping guests holding their allocations (6000m of 8000m in
quota, and 3.75 GiB touched, per host). Phase B's four burns did
plausibly overlap for a few seconds. What this proves is admission and
accounting against artificial caps, since neither host's physical box
was the limit; it doesn't show saturation or enforcement under load.

With three shapes running per host (`A-memwaiters`), each partitionable
slot advertised 1c/3072MiB beside dynamic slots of 4c/1024, 1c/8192 and
2c/4096, and advertised disk had fallen by exactly three times 74752
KiB. The 4096 MiB waiters stayed idle through several 5s cycles. The
negotiator cycle at 21:38:03 UTC rejected both waiters and matched both
2048 MiB jobs, so this queue didn't head-of-line block on a shape that
couldn't fit, at least when one cycle saw both.

At `A-cpuwaiter` both hosts showed `slot1` at 0c/1024MiB with four
claimed dynamic slots summing to 8c/15360MiB, and farmd's own queue view
agreed. Each worker reported `running: 4, free_cpus: 0,
free_memory_bytes: 1073741824, can_claim: false`, so that collapse of
partitionable plus dynamic ads into one record was right in this full-host
case. The one failed check in the log, `A-pslot-leftovers`, ran about a
second after those matches and still saw the 1c/3072 ads. The snapshot
thirteen seconds later has the exact vectors, which makes ad lag the
plain reading rather than a scheduling error. The reverse lag at phase
ends is thinner evidence: each snapshot sits about 1.2s after the last
guest ended and still shows a partial leftover, but nothing measures how
long that leftover stayed. Anyone pricing capacity from these ads should
expect seconds of staleness in at least the first direction.

Phase B dropped the labels for one unlabeled trial. The 21:40:47 UTC
cycle matched a 4-CPU job to each host and rejected the other two, yet
all four jobs carry that same second as `JobStartDate`. That's consistent
with leftover claiming placing the rejected pair, but no daemon log line
here names the mechanism, so the report doesn't either. Across the whole
run the negotiator logged six matches for fifteen starts; the waiters
started within seconds of a slot freeing, and claim expiry or reuse
isn't in the excerpts, so that mechanism stays inferred too.

Warmth didn't get tested in any way this report can cite, and the Phase
B split shouldn't be quoted as a Rank result. The placements were
`ep-b` 4c/1152 + 2c/4096 and `ep-a` 4c/1024 + 1c/8192, with leftovers of
2c/11136 and 3c/7168, but 11 Condor CPUs never fit one 8-CPU node in the
first place, `NEGOTIATOR_DEPTH_FIRST=false` gives one match per p-slot
per cycle, and the other two placements came through the inferred
mechanism above. The first Phase B job did match warm `ep-b`, which is
equally consistent with Rank working. The snapshots can't even show what
Rank saw, because they never fetched `FarmWarm` or `FarmCacheBytes`
(those aren't in `SLOT_ATTRS`), and the script sets both attributes by
hand because farmd's `attrs` output doesn't emit them. Rank was
scratch-only in this binary, it isn't in the tree this lands on — there's
no `rank =` line there at all — and one unlabelled trial can't judge it.

The 1100 MiB request became a 1152 MiB dynamic slot, which is the
default `quantize(RequestMemory,{128})` doing exactly what it says,
while the container kept the unquantized `memory.max=1153433600`.
Two readings belong in the templates. Condor
admission works in whole CPUs and 128 MiB steps, so a fleet of 500m jobs
wastes half the CPUs it claims unless farmd packs them or oversubscribes
`NUM_CPUS` on purpose. And `SLOT_WEIGHT` is still `Cpus`, so the 1c/8GiB
jobs counted as nearly free; nothing here tested fair share.

Disk was the one dimension nobody set. `SLOT_TYPE_1 = cpus=8,
memory=16384` left disk automatic, so the startds advertised an
automatically detected disk of about 734 GB and 740 GB, with the exact ad
values in the snapshots; there's no `df` in this package to say whose
filesystem that was, and the finding doesn't need that clause. Farmd's
queue repeated those numbers as worker disk. The
worker config beside them said `disk_bytes: 20000000000`. The run didn't
submit a job between those numbers, so it doesn't show the refusal that
follows; it shows the disagreement, which is enough. The coordinator's
fit check reads the ad and the wrapper reads the config, so templates
should provision disk absolutely, from the same number the worker config
carries.

## The port that hid a node

Host-a's three pinned jobs queued at 21:35:49 UTC and didn't start until
21:37:43, while host-b's identical jobs started in three seconds. The
local MasterLog shows why: the shared-port daemon couldn't bind 39620
(`errno = 98 Address already in use`), retried with backoff, and only
bound and registered with the CCB server 117 seconds after the first
failure. Preflight had checked listeners, and 39620 had none. It sits
inside `ip_local_port_range` (32768–65535 on that host), so any outgoing
socket could hold it, and the log doesn't identify the holder. Until the
bind succeeded, the startd's public ad had no `MyAddress` (compare the
two ads in the `empty` snapshot), the negotiator logged `Got ads: 6
public and 4 private` and `Could not lookup Name and StartdIpAddr` every
cycle. Farmd wasn't observed calling the node claimable the whole time,
so that half needs marking as inference: there's one queue read,
`initial_workers`, before any submit, where the inventory reported
`can_claim: true, free_cpus: 8` for `ep-a`, and the next queue view is
during Phase A, long after the bind succeeded. The code makes the rest a
safe inference, since `can_claim` is just "an unclaimed ad has CPUs" and
the only `condor_status` call in this tree's `htcondor.rs` doesn't fetch
`MyAddress`, so an unclaimed 8c ad would have read claimable throughout.
The bind failure carries the argument on its own. (Benchmarking isn't
evidence either way here: the only Benchmarking ad in the package is
`ep-a` in the `empty` snapshot, and `ep-b` reads Idle there, so an earlier
sentence about host-b matching during its own benchmark isn't in the
logs and isn't carried forward.)

Three requirements follow, and they're cheap. Standing shared ports
belong below the ephemeral range, which the shipped script now enforces
against the host's own range. Readiness should mean the negotiator can use
the node, meaning a `MyAddress` with a CCB contact and ideally a private
ad, not that a public ad exists. And a worker whose shared-port daemon
hasn't bound should say so in health, because from the coordinator's side
this failure is indistinguishable from a negotiator that simply won't
match.

## Teardown

Teardown ran in the script's `finally` block. The log's teardown
sections show no `condormixed` container, no job container in the scratch
Podman storage, no `condormixed*` unit, and no listener on the pool's
three ports on either host, and those container, unit and port checks are
what the teardown claim rests on. The process check beside them proves
little, because `ps -o comm | grep condormixed` can't match a python3 or
podman process, and any check the operator made afterwards isn't in the
log, so it isn't claimed here. Nothing standing was touched. The
scratch directories stayed on those hosts for inspection and aren't part
of this evidence, partly because they contain throwaway credentials.

## What this doesn't prove

- **A standing pool.** Two execute nodes for about seven minutes, one
  submitter, and no governor, cpuset, classification, preemption,
  backfill, defrag, or consumption policy. `PREEMPT = False` throughout,
  so the waiter behaviour says nothing about p-slot preemption.
- **Bin-packing quality, warmth, or saturation.** Phase A pinned its
  shapes by label, and Phase B is one unlabeled trial that happened to
  split evenly, with more CPUs than either node holds and no `FarmWarm`
  in the snapshots, so Rank — scratch-only here, absent from this tree —
  gets no verdict. The guests mostly slept, as the vectors section says,
  so nothing here loads a host. A queue that
  can fragment (plenty of CPUs here, plenty of memory there, nothing that
  fits together) wasn't constructed, and neither was a second submitter
  competing for fair share.
- **Enforcement by Condor.** `CGROUP_MEMORY_LIMIT_POLICY = none`, so every
  quota above is farmd's Podman container. That's the intended division,
  but Condor's bookkeeping is then the only thing standing between
  concurrent containers and oversubscription, and the wrapper's admission
  check judges one job against the whole box rather than an aggregate.
- **Timing.** The 5s cycle matched mixed work cross-host and waiters
  started within seconds of a slot freeing, but the port failure sits
  inside Phase A's start, and this run wasn't a measurement lane.
- **Current farmd.** The queue view, fit check, and wrapper above are the
  scratch 0.26.0 build's. Where the report says a gap remains, I checked
  the attribute list in the tree this lands on; I didn't re-run the pool
  against it.

An earlier scratch summary claimed a little more than this: a byte-
identical binary on both hosts, no other cross-host connections, and
leftover claiming and claim reuse as observed facts. The logs support
none of those as written, for the reasons given in place above, so they
aren't carried forward.

## Reproducing it

The scripts need two hosts that can speak directly on the pool's ports,
Podman and a systemd user manager on both, a C compiler on host-a, the
HTCondor image preloaded on both, and the same absolute workdir and farmd
paths on both. Nothing pulls an image. The two addresses must be IPv6,
because `prepare-cross` hardcodes `ipv6=True`; an IPv4 attempt fails
confusingly rather than by name. Pin `CONDOR_IMAGE` by digest yourself if
you want that guarantee, since the script only checks that the variable
is set.

```bash
export FARMD=/path/to/farmd                      # same path on both hosts
export CONDOR_IMAGE=...                          # preloaded; pin it by digest yourself, the script does not check
export MIXED_WORKDIR=/path/to/condor-mixed       # same path on both, outside a checkout
export MIXED_REMOTE_HOST=host-b                  # an ssh destination
python3 scripts/mixed_shapes_pool.py prepare-cross "$MIXED_WORKDIR/r3" <host-a-IPv6> <host-b-IPv6>
python3 scripts/mixed.py r3        # preflight, stage, both phases, teardown in finally
python3 scripts/analyze.py "$MIXED_WORKDIR/r3-evidence.json"
```

This copy isn't byte-for-byte the script that produced `r2`, and it
hasn't been re-run live. The differences I could detect make it
publishable and safer, and they're worth listing rather than smoothing
over. Nobody can verify that list is complete without the original,
which isn't in this package, so read it as the author's audit rather
than a proof:

- ssh and scp replace the site control plane, and the environment
  travels explicitly in `POOL_ENV` — farmd, the image, and the three
  ports beside them — because the hardcoded defaults that used to hide
  that requirement are gone;
- shared ports default to 19618/19620/19621 and a port inside the host's
  ephemeral range refuses, so a faithful rerun shouldn't reproduce the
  port failure. `MIXED_ALLOW_EPHEMERAL_PORTS` bypasses that refusal for
  anyone who really wants the original ports, and that's the only way
  back to them;
- host, node, and job names are the neutral ones the logs use, the busy-
  process preflight is an optional pattern rather than a named lane, and
  preflight no longer prints a hostname or a filesystem. Dropping that
  filesystem print mattered more than it looks: in the recorded run a
  `df` tail after `systemctl --user is-active` masked the exit 4 a clean,
  inactive unit returns, so a first shipped copy refused every clean
  remote host in preflight while an already-active launcher would have
  slipped through. The probe now ends with `; true` and refuses an
  `active` line in the output, the way the local side does it;
- the script hashes farmd on both hosts, `analyze.py` takes an
  evidence path instead of assuming a sibling run directory, and the
  scripts carry the type annotations this repository requires, which
  renamed one reused variable and split the evidence state into named
  pieces without changing what gets submitted or recorded;
- the pool script is `mixed_shapes_pool.py` here rather than the `pool.py`
  the run staged, because the earlier adoption report in this repository
  already owns that module name and the repository-wide type check won't
  take two. Every live reference moved with it — the copy, the import, the
  `scp` list, and the launcher and run-node commands on both hosts — but
  `logs/run.log` still says `pool.py`, since that's what the run printed;
- the run log ends with `EVIDENCE /work/condor-mixed/evidence.json` while
  the shipped script writes `<run>-evidence.json`. That's the sanitizer's
  private mapping renaming `r2-evidence.json`, not a change in the
  script, and `sanitize.py` itself is post-hoc: it ran on the raw logs
  afterwards and wasn't part of the run.

What I did verify here is narrower: all four scripts compile and pass
strict mypy with no explicit `Any`, the pool refuses a missing image and
an ephemeral shared port, the remote preflight passes an inactive unit
and refuses an active one against a fake ssh, `analyze.py` regenerates
`logs/analysis.txt` from the committed `evidence.json`, and the sanitizer
produced the logs from the raw ones with a private mapping that stayed
outside the repository.

The sanitizer does less than "refuses a token shape" would suggest, and
its code stays as it ran, since the shipped copy should be the one that
produced these logs. A sanitizer that listed the real names it removes
would publish them itself, so `scripts/sanitize.py` takes that mapping as
input and drops whole transport lines. It checks secrets before dropping
lines, which is the right order, and it refuses a JWT, a PEM private-key
block, and a labelled `password=`, `secret`, `pool key:` or signing-key
assignment whose value has eight or more non-space characters; a shorter
labelled value passes. It doesn't refuse `token=...`, `IDTOKEN: ...`,
`Bearer ...`, or a bare `token_urlsafe` pool key, all of which pass
straight through a probe. The generic patterns are just as specific:
`ws://` and `wss://` endpoints, non-documentation IPv6 with at least three
colon groups in colon and HTCondor dash form, home directories, ids of
four digits or more, any `--user uid:gid` (short ids included), and an
invocation ID. IPv4, compressed IPv6 with fewer groups (`2607::1234`,
`fe80::1`, `2001:4860::8888`), `https://` endpoints, `/run/user/<uid>`, and
short uids outside `--user` all miss. So the mapping and the grep carry
the safety claim, not the regexes: the output still got grepped for the
real names before anything was committed, and that check, rather than
the sanitizer alone, is why these logs are publishable.

`mixed_shapes_pool.py` also carries loopback and client paths from the
earlier pool proof. They weren't exercised here, and the client names a
profile this configuration doesn't define; they're kept because deleting
them would make the script less recognisably the one that ran, not because
they work.
