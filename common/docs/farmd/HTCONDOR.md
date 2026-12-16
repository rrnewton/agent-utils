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
impersonator). So farmd still claims no node authentication,
cached-image advertisement or readiness on this backend; setup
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
farmd htcondor attrs --config worker.json --node ep1   # FarmNode/Profiles/Labels
# in the startd configuration, beside that output:
#   USER_JOB_WRAPPER = /usr/local/bin/farmd-wrapper
# where farmd-wrapper is:  exec farmd htcondor wrapper --config worker.json --node ep1 "$@"
```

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
identity is self-asserted on the pinned HTCondor — observed on 26.1.0, a
hand-inserted ad spoofing another box's identity was accepted and retained
verbatim — so farmd ships no identity clause in any expression, and the
inventory is a filter, not authentication; a real startd claiming a listed
node is untested. What the view can do honestly is refuse to pick a winner:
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
(USER_GUIDE.md, Health and tray polling): coordinator records as last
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

1. **Intended network unproven.** The shipped demo is loopback, and
   shared-port and CCB reversal behaviour are proven there, on 26.1.0.
   The disposable two-host scratch pool cited above spoke direct TCP
   between hosts that could reach each other, which retires "loopback
   only" as a blanket sentence and nothing more: no link drop and no real
   NAT appeared in it, and its binary wasn't this tree's. CCB is
   connection reversal, not a relay (the access point must accept inbound
   TCP, private-to-private unsupported), and link drops and a real NAT
   execute box stay the production gate.
2. **Grant-before-bytes does not exist.** Declaration and bundle ride one
   schedd transfer, so the capability is spent before any CAS write, not
   before the bytes travel; the spool is pre-bounded only by `request_disk`
   and pool policy (startd disk enforcement was off in the spike). No
   presigned URLs, chunking, resume, dedup, or CAS GC; whole objects in
   RAM under quota. Logs arrive at exit, not streamed.
3. **Governor and cpuset refuse by name.** The landed governor admits for
   the reference worker; startd START-policy integration and allocated CPU
   sets do not exist here, so governed boxes and cpuset profiles run no
   HTCondor job. Partitionable slots are whole CPUs (the container quota
   is still exact); exclusive jobs and non-safe-id labels refuse.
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
   generation, so there is no free `refused` -- a deterministic fault
   burns its attempts fast, no backoff -- and no different-node
   requirement, hard or soft, so the same box may take the retry.
   `ON_EXIT` transfers on the job's own exit and a missing declared
   output holds it ([file transfer](https://htcondor.readthedocs.io/en/lts/users-manual/file-transfer.html)),
   so an early farmd wrapper error leaves the three declared files and
   retries, while no farmd wrapper (the exit-97 placeholder) or a wrapper
   killed before answering lands held, operator-owned: no
   `periodic_release`, the hold reason is named, and release is the
   operator's. A transferred intermediate reason is kept on its attempt
   (never its upload); no result is `lease_expired`, and a spool result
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
5. **One submitter per coordinator**, no enrollment automation: keys,
   per-node split keys (the demo shares POOL between central manager and
   access point; production must not), short-lived tokens, revocation
   expression distribution, and rotation are operator work. Suspend
   through the container wrapper, plugin credentials, second-machine
   cancel timing, and schedd backup/HA are unproven.
6. **Cooperation is assumed, and node authentication still isn't
   claimed.** These are our machines, so a worker lying about capacity
   isn't the current worry and self-asserted collector identity doesn't
   block warm Rank. The observations don't change, though. Collector
   identity is self-asserted on the pinned HTCondor (a spoofed ad
   accepted, observed), so the inventory and `ambiguous_nodes` are a
   filter, not authentication: an extra inflated ad under the real root
   (`slot9@` the real host) still wins the view, untested live, and
   root-checking cannot see it; a copied exact `Name` is a collector-key
   question nobody has asked yet; and a real startd claiming a listed
   node — also untested — would have a claim id and could take work its
   wrapper config allows. Quarantine bounds one attempt's bytes, which
   is worth keeping for accidents alone, and worker capacity in `queue`
   is ad claims collapsed per node, an operator view rather than
   matchmaking's input. What the replan adds is the boundary that does
   matter: two worker tiers by data sensitivity, with classification in
   bilateral matchmaking before any byte transfers. That gate doesn't
   exist in this cut, so don't run internal work on a pool whose clients
   you wouldn't send it to by hand.
