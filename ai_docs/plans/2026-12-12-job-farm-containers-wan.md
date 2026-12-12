# Job farm, next iteration: per-job containers and wide-area tiers, honestly bounded

Issue: #3008 job-farm-prototype. Status: design update first; the proof
slice that follows it in this branch is named exactly in "The proof slice"
and nothing here credits it before its tests run. Governing plan:
`2026-12-12-job-farm-prototype.md` (slice 1: loopback, host processes,
fenced leases). Inputs re-read for this note: GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) including
its runner-population comment, the handoff branch's phased plan
(`2a86f5e2`, phases 0-7, decisions D1-D5), the slice-1 code and tests, and
local runtime probes dated 2026-12-12 (commands below). Amended
2026-12-12 for six later GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) comments
(10:01:24Z–10:32:13Z; the owner decision at
[10:26:37Z](https://github.com/rrnewton/agent-utils/issues/401#issuecomment-7649922587)
and its [image-cache correction](https://github.com/rrnewton/agent-utils/issues/401#issuecomment-7649996284)),
which reverse the HTCondor container shape from option A to option B. The
comments' HTCondor mechanics are explicitly from memory and unverified
against HTCondor 25 unless this note says the earlier manual survey checked
them; they are spike questions below, not facts. No consuming
project, host, or deployment is named; a deterministic OCI runner found on
the probe box is described generically, by the interface it exposes,
because this tree has no settled name for it.

## Recommendation, first

The supervisor stays **outside the job's container**. In the hand-rolled farm
the worker creates **one ephemeral container per job attempt**, from a
digest-pinned image named in the worker's own profile, with no runtime
socket, no network, and only the attempt's workspace mounted; it records
the container ID the runtime returned and stops only that ID. The owner
has now decided the same lifecycle for HTCondor — **option B**: every job
in its own hermetic base image, the HTCondor worker not inside that image,
job containers as siblings launched through farmd, and HTCondor (where it
is used) fully in charge of scheduling and lifecycle while farmd is only
the launcher. **Option A, one container per slot holding the worker and a
shared toolchain, is dropped**, not a shape to price; a lightweight
per-job HTCondor client layered on each base image was also judged not
promising. Projects need their own images for control, consistency, and
determinism, so a slot typed by one image — and the slot-mix
population-control problem that follows — is gone. That decision settles
the HTCondor integration shape; its own wording is conditional ("if
HTCondor exposes the hooks"), so it does not by itself pass the rootless
spike or answer the #3008 job-farm-prototype adoption question (a named
decision below). Mounting a
runtime socket into any container hands that container the host user's
container authority (for a rootful daemon, root itself) — it could kill
containers farmd never started, and its children could land outside
farmd's slice — so HTCondor never gets the Podman socket, and no job
option offers one. The preferred HTCondor seam is instead a restricted
docker-compatible shim in front of farmd (below). The hand-rolled
prototype does not yet match the image half of option B: **farmd currently
never pulls or prunes** (`--pull=never`; an absent digest is
could-not-run), while under HTCondor the scheduler would own on-demand
pull and cache eviction through that shim. Whether the hand-rolled farm
stays never-pull is an owner decision, not something this amendment
quietly changes.

Wide area is tiered, and the default stays loopback, fail closed. Internal
machines go over SSH forced-command stdio; trusted wide-area machines, if
ever needed, over mutually authenticated TLS behind the same verb
protocol; untrusted donors are a different system shape — public work
only, no secrets, redundant execution with validated results — and are
designed here only so nobody stretches the trusted farm into them by
accident. Nothing in this iteration opens a public listener, accepts
anonymous work, or logs into anything live.

## Coverage of #401 farmd, row by row

Statuses mean: **implemented** (code and a test in this tree),
**designed** (written, gated, unbuilt), **deferred** (named gate, no
design yet beyond it), **tension** (this tree deliberately does something
else, or only part, and the owner should see the seam). Evidence is the
slice-1 tree at the start of this iteration unless a row says otherwise.

### Phases 0-7

| Row | Status | Evidence, no overclaim |
|---|---|---|
| 0 adopt the crate | tension | `rs/farmd` is a workspace crate with guide, component registry, and the `farmd` name, but it is a new pull-worker queue, not the governor: the Idle/Desktop/Gaming policy, decision log, log-flood fix, and report time zone are **not** imported. The governor lands later as a staleness-bounded admissibility input, or not at all if local authority covers it. |
| 1 one binary: bootstrap, doctor, uninstall, token half of register | designed | One binary and hashed mode-600 token minting exist; `doctor` is this iteration's slice (runtime discovery only). No bootstrap, uninstall, ledger of installed artifacts, or systemd units; nothing installs itself, so there is nothing to uninstall yet. |
| 2 HTCondor integration | tension | Unbuilt. Option A (daemon plus toolchain in a slot container) is dropped by the owner; option B is a per-job sibling launched through farmd, preferably a restricted docker-compatible shim, with HTCondor keeping scheduling and lifecycle. Where the HTCondor daemon itself runs — host process or its own farmd container — is now unstated (below). The spike's eight checks have not run. |
| 3 per-job kill isolation, auditable trail | tension | Slice 1 stops a job's own proven process group on cancel/timeout and records what it signalled — live, not dry-run, and a host group, which phase 3 forbids for the governor path. This iteration adds recorded-ID container stops. No static forbidden-call scan, no governor kill trail. |
| 4 fleet registration, speed benchmark, multiplier | deferred | Workers advertise configured static capacity on every claim; nothing is measured, no benchmark, no multiplier, no GPU or architecture in the advertisement. Configured-above-measured cannot yet be refused because nothing is measured. |
| 5 Linux desktop presence | deferred | A veto file is the whole of local admission in this tree. No session, CPU, or GPU presence, no graduated level, no startd probe; a native desktop would read idle. The governor — not HTCondor sensing — is to own detection and throttling and publish one machine attribute (below). |
| 6 Windows | deferred | No Windows build, helper, or replay test. Entry condition D5 stands. |
| 7 boxes we do not own | designed | Enrollment, prebuilt binaries, and donor tiers are designed below; no token request, approval command, or checksummed binary exists. The farmd test binary is dynamically linked glibc (checked 2026-12-12; the probe box has no static libc either), so "donors will not compile" is still an open packaging gate. |

### Owner inputs and the runner population

| Row | Status | Evidence |
|---|---|---|
| Every job in its own hermetic base image (option B) | tension | The container executor already runs one ephemeral, digest-pinned sibling per attempt with the job's declared CPU/memory, which is option B's lifecycle — but the image is fixed in a worker profile, the host executor remains a profile choice (the default), farmd never pulls, and there is no governor slice, container label, registry, or warm-image ranking. "Virtually every job" versus a surviving host exception is an owner decision below. |
| Governor owns detection and throttling; HTCondor schedules | tension | The pull worker claims only when the local veto is absent and no lease overrides it — a boolean file standing in for a graduated governor. No `FarmLevel`-shaped attribute, presence, throttling, eviction, or preemption exists in this tree, and which classes HTCondor may suspend/vacate/preempt is undecided (below). |
| Images across machines: registry, digest, warm rank | designed | Digest-only profiles exist. No registry choice (ghcr.io or one on the farm server), pull-on-first-use, `CachedImages` advertisement, warm `Rank`, cache eviction, disk-budget guard, or idle pre-pull in either backend yet; under HTCondor pull and LRU are the scheduler's, through the shim. |
| No separate user in production; rootless, normal user | implemented | No root, no system package, no second user anywhere in slice 1 or this slice; container profiles refuse a rootful runtime by name. A dedicated test user (D3) is still absent, so live kill tests on a shared box remain gated. |
| CI as farm jobs later; ephemeral runners, one job, just-in-time token | designed | Population controller below. No watcher, token delivery, or hosted-CI code. |
| Benchmark drains; running CI never preempted mid-job | tension | Exclusive jobs already require an empty worker and veto blocks new claims while running work finishes; a drain that targets a population is controller work, unbuilt. The later comments name HTCondor preemption as part of its value and require suspend/vacate/remove to reach siblings, without saying which classes may be vacated — capability and policy must not be conflated (below). |
| Adoption order: batch first, then benchmarks, then CI | tension | Slice 1 ran only synthetic loopback jobs, but its classes and credits already order `ci` first. No real work of any class has run, so the order is unviolated in fact and unproven in policy. |
| Population, not jobs: target queued+running capped at graph width | designed | Below, with token, label, and lag questions open. Slice 1 must not pre-build it, and has not. |
| Farm priority places runners against batch and benchmarks | designed | Credits plus aged protection are the mechanism; no runner has ever been placed. |
| Later: own finer graph, one minimal hosted-facing runner posting checks | deferred | Waits for measured step-level costs, as before. |

### Safety rules and D1-D5

| Row | Status | Evidence |
|---|---|---|
| Kills dry-run by default | tension | Distinguished below: a governor evicting work for the box's sake stays dry-run until audited; a worker stopping **its own** attempt on the owner's cancel or the job's declared timeout is live, because a dry-run cancel is a lie. The owner should ratify that line. |
| Throttle before killing | deferred | No governor, no throttling. Container CPU/memory limits bound a job from birth, which is admission-time, not a reaction. |
| Kill only containers farmd started, by recorded ID | designed | This iteration's rule exactly: the ID comes from the runtime's cidfile for the attempt farmd spawned, never a name search, label sweep, or prune. |
| No secrets in git, command lines, or logs | implemented | Tokens are mode-600 files, stored hashed, never argv; job records carry no command, environment, or secret. The prototype never pulls, so it holds no registry credential; a shim that passes `pull` through must keep credentials in the runtime's own auth store, never in ClassAds, argv, records, or logs. |
| Experiments on a test host first, announced | deferred | Operational, not code. This iteration's proof is loopback, scratch storage, and a locally built tiny image; it announces nothing to a fleet because it touches none. |
| No broad validation inside a live team's login | implemented | Respected as process: focused crate tests only in this work. Nothing in code can enforce where a person runs a gate. |
| D1 keep the name `farmd` | implemented | Crate, binary, docs. |
| D2 public tree names no project; settings in local configuration | implemented | Profiles, images, labels, and classes are worker configuration; the client-name check runs on every change. |
| D3 separate test user, root once | deferred | Blocks shared-box live kill tests and phase 2/3 live gates. |
| D4 HTCondor trial: two of ten, none failed, rest unrun | tension | Still unenumerated, still uncredited, and the decision date has no new evidence. The eight spike checks replace the ten; this note updates the container checks and runs none of them. |
| D5 Windows waits for the login-wide termination to be explained | deferred | Unexplained here; no Windows work. The recorded-ID and proven-group rules are this tree's answer on Linux, not an explanation. |

## The runtime boundary

One executor seam, chosen per worker profile, never per job: a submitter
names a profile, so a submitter can never name an image, a mount, a
network, or a runtime. Four kinds, three of which can run work:

- **`host`** — slice 1, unchanged. Trusted own code, proven process
  group, accident boundary.
- **`podman`** — rootless, daemonless, the working proof. Probed
  2026-12-12: Podman 5.8.5 with buildah, rootless, overlay, cgroup v2,
  amd64. The default store held one multi-gigabyte local image and the
  session store none; the proof pulls nothing (below).
- **`docker`** — the same CLI-shaped executor, rootless only. No Docker
  exists on the probe box, so this is a fake-CLI contract test and is
  **unproven live** until a box with rootless Docker runs it. A rootful
  daemon refuses by name: its socket is root authority and the owner
  rule is no root needed, not root by proxy.
- **a deterministic OCI runner** (`oci-runner`, binary path configured,
  no default name) — discovered and inspected, **refused for jobs**.
  Probed 2026-12-12: it lists, inspects, pulls, prunes, and runs OCI
  images from the local store, with bind mounts, isolated loopback, a
  minimal guest environment, and a wall timeout; a tiny locally built
  image ran under it. But its own help says its memory setting "doesn't
  enforce an upper bound", its CPU count is a presented machine shape,
  and it offers no pids limit. A farm job's declared resources would be
  decoration. It becomes an executor only when an outer cgroup (the
  governor's slice, or a proven scope) enforces CPU, memory, and pids
  around it and custody of that scope on cancel is tested; determinism
  is a profile property worth having then, not a reason to run unbounded
  now.

`farmd doctor` is discovery, not a promise: for each configured profile
(or the runtimes on `PATH` with no config) it prints kind, binary,
version, rootless or not, storage root and driver where the runtime
reports them, architecture, whether the pinned image is present, and
the capabilities that are missing — absent binary, rootful daemon,
unenforced limits — each as a named line, bounded in time and output.
Doctor runs no job, pulls nothing, and starts no container. Worker
advertisements do not yet carry executor facts; a profile whose runtime
is broken fails its jobs could-not-run by name, and advertising
runtime health at claim time is a named follow-up, not smuggled in.

Preflight before every container spawn, bounded: binary present,
rootless (Docker's exact `name=rootless`, not a substring), cgroup v2
carrying the cpu/memory/pids controllers where reported, image present
by exact digest with no declared `VOLUME`s (a third writable mount),
image architecture and OS matching, and a local runtime endpoint: an
inherited non-unix `DOCKER_HOST`/`CONTAINER_HOST` or a named
`DOCKER_CONTEXT`/`CONTAINER_CONNECTION` is `runtime-remote-refused`
(custody included — a remote "no such container" proves nothing), a
local unix socket is kept, an ambient `CONTAINERS_CONF` never reaches
Podman, and a persisted endpoint is pinned local in every command:
Docker's `currentContext` (`$DOCKER_CONFIG`/`~/.docker`) under a
validated unix `DOCKER_HOST` or `DOCKER_CONTEXT=default`; Podman's
settled `engine.remote`/`engine.env` — a default connection alone
stays local, those do not, and `--remote=false` does not undo them —
under farmd's own `CONTAINERS_CONF_OVERRIDE` (`remote=false`,
`env=[]`), the rest of the settled config still applying.
Any failure is could-not-run naming
the check, never a pull, a fallback to host, or a tag. Doctor exits
nonzero when any report cannot run jobs.

## Topology: who lives where

**Hand-rolled, the default.** Server and worker are host processes. Per
attempt the worker runs one ephemeral container: digest-pinned image,
`--pull=never`, no network, read-only root filesystem, all capabilities
dropped, no new privileges, the job's declared CPUs and memory, a
profile pids limit, a bounded tmpfs `/tmp`, and exactly two mounts —
the attempt work directory writable at `/work`, the verified checkout
read-only at `/checkout`. No runtime socket, no token file, no state
directory, no host home; the guest environment is the image's plus
nothing farmd adds. `{work}` and `{checkout}` in the profile argv expand
to the container paths, and the profile argv is the entrypoint, so an
image entrypoint cannot reinterpret it. Declared memory includes swap
(`--memory-swap` equals it), the user is pinned worker-owned, and mount
and cidfile paths are canonicalised absolute. The container is removed
after the attempt by its recorded ID, with anonymous volumes; only an
inspect answered "no such container" proves removal — a down daemon or
absent binary is `container-custody-unproven`, fails the attempt, and
retains its records and slot. A worker that dies mid-attempt leaves the
atomically recorded runtime and ID in the attempt directory, and the
next worker on that state directory removes exactly those recorded IDs
before claiming, refusing to start over any it cannot prove removed —
never a sweep. Proven records drop `container.json` before the cidfile,
so the only crash residue is an orphan cidfile no successor keys on.
Bare doctor reports host plus only the runtimes executable on `PATH`.
Disk is the honest gap: rootless
overlay quotas are not portable, so declared disk is admission
arithmetic and artifact caps, not an enforced workspace quota; a job
that fills the disk is a worker-retention problem, named, not solved.

### HTCondor, option B: siblings through farmd, priced in the spike

The division the owner recorded is sharp. HTCondor stays **fully in charge
of scheduling and lifecycle** — matching, start, suspend or vacate,
completion and exit codes, and file transfer. farmd is **only the
launcher**: it starts each sibling, labels it, places it in farmd's
slice, records its ID for kill isolation, and applies the per-job CPU and
memory limits from the job's requests. HTCondor never gets the Podman
socket, jobs are never nested inside the worker, and any slot can run any
image at the per-job pull or start cost. That is a different farmd role
from the prototype's, where farmd is also queue, matcher, lease holder,
and result authority; the launcher seam must not be described as though
the two backends already share it.

Three integration seams were recorded, all from memory, to be verified
against the pinned HTCondor 25 before any is built, preferring (a) if it
holds up:

- **(a) A docker-compatible shim.** If, as remembered, the docker
  universe calls the executable named by a `DOCKER` configuration knob,
  farmd provides a restricted docker-CLI-compatible shim that routes the
  subset HTCondor issues to Podman with farmd's labels and cgroup parent,
  leaving HTCondor's lifecycle logic unchanged. The decision comment
  listed create/start/wait/inspect/rm/stats and "refuses anything else";
  the correction six minutes later added `pull` and `rmi` passthrough, so
  the remembered list is demonstrably not yet the allowlist. The spike
  captures the exact commands, flags, and output formats the pinned
  version issues (including version/probe and error paths) and the shim
  accepts that measured set and refuses the rest — an allowlist copied
  from memory would either break the lifecycle or grow by exception.
- **(b) `USER_JOB_WRAPPER` or starter job hooks** handing the job to
  farmd, likely more custom work, and the open question is whether
  suspend, vacate, exit codes, and file transfer still belong to HTCondor
  or quietly become farmd's.
- **(c) The container universe with a configured runtime**, if HTCondor
  25 allows a custom runtime command. The earlier manual survey (checked
  2026-12-12) found the
  [container universe](https://htcondor.readthedocs.io/en/latest/users-manual/container-universe-jobs.html)
  and a
  [universe list](https://htcondor.readthedocs.io/en/latest/users-manual/choosing-an-htcondor-universe.html)
  naming Singularity/Apptainer and Docker; Podman was not named as a
  supported runtime in the pages checked, so "Podman speaks Docker CLI"
  remains a hypothesis, not support, under (a) and (c) alike. Whether the
  container universe's own image-file transfer and cache make (c) a
  different image story from the docker universe is part of the same
  verification.

The gates below are worded for the preferred shim; if verification kills
(a) and (b) or (c) is chosen, the same custody, image, limit, and
lifecycle gates apply to that seam, renamed and not weakened.

**The shim is a privilege boundary, so recorded identity outranks
labels.** The phase-2 gate is that HTCondor's own suspend, vacate, and
remove reach the sibling container, and that no container outside
farmd's labels can be touched through the shim. Implemented literally as
a label check that gate is too weak: a label is a string another local
process can also set. The authority is the ID farmd recorded when the
shim created the container, exactly as in the prototype's cidfile rule;
labels are for audit and discovery, and an unrecorded ID refuses however
it is labelled. The gate as written covers containers only, so the shim
design must also scope what the correction added: `pull` accepts
digest-pinned references only, from configured registries, with
credentials in the runtime auth store; `rmi` reaches only digests the
shim itself pulled and recorded, never an in-use image, a configured
retention digest, or the operator's other images; and create may not
smuggle a runtime socket, host network, extra mounts, a different cgroup
parent, or dropped limits past farmd's policy. Which mounts and network
HTCondor's file transfer legitimately needs is unknown until the command
set is captured — that negotiation, not the verb list, is the real shim
design.

**Where the HTCondor worker itself runs is unstated.** Option B says not
in the job image, siblings through farmd, no socket; it does not say
whether the daemon is a host process or boxed in its own farmd container
(the 10:01 comment's premise). The answer changes what the shim is. As a
host process under the same user, the shim is custody and accident
control, not a security boundary — HTCondor could call Podman directly,
and the design must say so rather than claim isolation. Boxed, the shim
needs a channel back to farmd (IPC, socket, authentication, and who may
call it), and that channel is the new privilege boundary, to be designed
and tested as one. Neither is assumed here; it is a decision below, and
the spike must name which shape it proved.

**Job shape and ClassAds: verify, do not transcribe.** The earlier survey
checked that ClassAd matchmaking with bilateral `Requirements`/`Rank` and
partitionable slots exist. Everything mechanical in the later comments
was offered from memory with "please verify against the HTCondor 25
documentation", and the spike verifies it against the pinned version's
documentation *and* a live pool, recording the answer per item:
`request_cpus`/`request_memory`/`request_disk`/`request_gpus` and their
units and defaults; duration not being a resource, so a custom
`+ExpectedRuntime`-shaped attribute plus `periodic_remove`/
`periodic_hold`, or the remembered newer allowed-duration command (its
real name, and whether it kills, holds, or merely ranks); free-form
project, whole-machine, and duration-class attributes; partitionable
slots carving to the request; per-job cgroups with CPU a soft share by
default and memory hard, soft, or none by policy; docker-universe limits
passed through to the container, and in what flags; CPU oversubscription
by `NUM_CPUS` above the core count; the `DOCKER` knob, `USER_JOB_WRAPPER`
and starter hooks, and a configurable container-universe runtime; on-demand
image pull and an LRU cache by count (remembered as something like
`DOCKER_IMAGE_CACHE_SIZE`), including what counts as a use and what happens
to in-use images; whether cached images are published for matching out of
the box; and startd cron probes, `START`, and `KeyboardIdle`. No design
clause below may cite one of these as settled until that list comes back.
Two consequences already stand regardless: memory overcommit is risky and
no oversubscription values are decided, and the phase 2 and 3 gates must
verify that per-job limits nest under the slice limits rather than assume
the layers compose.

**The governor detects and throttles; HTCondor consumes one attribute.**
Not HTCondor's built-in sensing (keyboard/mouse idle plus load, via X11 or
its Windows kbdd, answered by suspend or evict): WSL2 jobs cannot see
Windows input and a Windows daemon cannot throttle a WSL2 guest,
games are not keyboard-idle (fullscreen, GameMode, or a game list), CI and
local builds are not user input, and the wanted response is graduated
cgroup throttling (Idle/Desktop/Gaming), not binary suspend. So the
governor owns detection and throttling and publishes one machine attribute
— `FarmLevel` or `FarmBackfillAllowed`, undecided — through a 1-second
startd cron probe, which the comment says is already implemented; HTCondor's
`START` consumes it, and a native X11 desktop may also use `KeyboardIdle`
as a second input (all of the HTCondor names in the verification list
above). "Already implemented" credits the handoff, not this tree: nothing
is imported here, and the governing plan's read of that probe is that it
trusts the last decision line indefinitely, so any reuse adds the
staleness bound first — a stale or missing level fails closed, whatever
cadence the probe runs at. The name is a real choice, not spelling:
`FarmLevel` carries the graduated level and lets `START` differ by job
class, at the price of every expression re-deriving policy;
`FarmBackfillAllowed` publishes one boolean the governor already decided,
which cannot express "CI may start, backfill may not" without more
attributes. Either way the attribute's encoding, its staleness bound, and
which classes each level admits are decided together. HTCondor's value, in
the comment's words, is matching, queueing, priorities, preemption, and
pull-based workers — not desktop sensing; what preemption may touch is the
tension below.

**Limits have one authority per layer.** In the prototype the box decides
admission and the declared resources the worker admitted become the
container limits verbatim. Option B describes two complementary layers:
the governor sets the slice's CPU/memory envelope by level, and HTCondor
packs jobs into that envelope by declared shape, with per-job limits
nesting under it — a gate to prove, above, not an assumption. But who
applies the per-job limit is double-stated in the comments: the docker
universe is remembered to pass limits to the container, and farmd is to
apply CPU/memory from the job's ClassAd requests. A shim sees container
flags, not the ClassAd, unless something hands it the requests. So the
spike must settle whether the shim trusts HTCondor's flags within
farmd-checked bounds, overrides them from a request record HTCondor
supplies, or refuses a mismatch; two writers pricing the same job is the
failure this note already forbade for HTCondor cgroups, container limits,
and a governor slice. Disk, GPU, and duration requests have no farmd
enforcement clause at all in the comments — the prototype enforces a wall
timeout, treats disk as admission arithmetic, and has no GPU — and CPU as
a soft share is not the prototype's `--cpus` quota, so "the same limits"
must name share versus cap before either backend claims equivalence. No
oversubscription values are decided.

**Dry-run governor, live cancel, and the eviction tension.** Two different
acts, now with a third undecided. The governor reclaiming a box from
running work is dry-run (`WOULD kill`, recorded ID named) until the
owner's audit, throttle first. Cancel and timeout are the job's own
contract: the worker stops the recorded container (grace, then kill, then
remove, proof in the reason) or the proven host group, live; fencing is
the same. The tension: the handoff keeps HTCondor's own eviction off
(`PREEMPT = False` in its execute template) and running CI is never
preempted mid-job, while the later comments put suspend/vacate in
HTCondor's lifecycle, name preemption as part of its value, and gate
phase 2 on suspend, vacate, and remove reaching the sibling. Capability
and policy separate cleanly, and this note keeps them separate: the spike
proves the mechanism on a sacrificial job, and production policy stays
eviction-off until the owner says which classes may be suspended, vacated,
or preempted, which are drain-only, and how that composes with graduated
throttling and the governor's dry-run rule. Passing the lifecycle gate
must not silently enable preemption.

**Images under HTCondor: the scheduler pulls, farmd guards the disk.**
Digest only in both backends — `name@sha256:<64 hex>`, a tag refuses,
because a tag is a mutable pointer and reproducibility is the point.
Distribution is a registry, ghcr.io or one on the farm server (undecided,
and the comments add no topology, authentication, or NAT story for a
"farm server"), images pinned by digest, pulled on first use and cached,
a shared base meaning shared layers; building reproducibly (Nix was the
comment's example) so layers are shared is an input, not a decided build
system. The correction then moves ownership: HTCondor's docker universe
is remembered to manage its own image cache — on-demand pull, the N most
recently used images, LRU by count and not bytes — so **farmd should not
reimplement LRU**. HTCondor owns pull and LRU eviction, issued through the
shim's scoped `pull`/`rmi`; farmd owns only a disk-budget guard, because
a count is not bytes, and optionally a startd cron `CachedImages`
attribute listing cached digests so a job can `Rank` a warm machine while
a cold one stays allowed and pays the pull. Whether HTCondor already
publishes cached images for matching is in the verification list; the
comment's memory is that it does not. `CachedImages` needs its own small
design before it is believed: digests or names, a bound on list size and
staleness, what a digest evicted between match and start does (pay the
pull, never fail the job for a stale advertisement), and rank weight
against fairness, so warmth does not become a permanent placement magnet.
Two residues stay open: pre-pulling popular images when a box is idle was
proposed before the correction gave farmd "only" the disk guard, so it is
neither dropped nor retained yet; and a disk-budget guard that cannot evict
must say what it does at the bound — refuse new pulls, refuse starts, or
ask HTCondor to shrink its count — without deleting images it did not
record. Architecture is checked at preflight in the prototype; an
HTCondor job's requirements must carry the equivalent, since a digest
names one architecture's image once a multi-arch index is resolved.

**Images in the prototype, unchanged.** The worker never pulls
(`--pull=never`): offline is the normal case, an absent image is
could-not-run by name, and provisioning is an operator act whose registry
credentials live in the runtime's auth store, never in farmd records,
argv, logs, or environment. The store is the operator's, possibly shared,
so farmd prunes nothing and removes only containers it recorded; doctor
reports the store so an operator can price it. Cold-cache cost is measured
before CI is forced into containers, as before; a warm cache mount would
be a third mount and a trust decision, not a default.

### Prototype alignment and gaps, against option B

Aligned already, and worth saying because it was built before the decision:
one ephemeral sibling per attempt with the supervisor outside it, no
runtime socket, no nesting, no image-typed slots (slots are generic; a
worker runs any profile it is configured for), digest-only images, the
job's declared CPU/memory applied at create, custody by the recorded
runtime ID and never a sweep, cancel and timeout reaching that container,
whole-machine work as an exclusive job, and a local veto no lease overrides.

Not aligned, in the order the decision touches them:

- **Never pulls.** No registry, pull-on-first-use, cache eviction, disk
  budget, or pre-pull; an unprovisioned digest is could-not-run, where
  option B under HTCondor expects a cold machine to pay the pull. This is
  the largest behavioural gap and the pull-policy decision below.
- **The image is the worker's, not the job's.** A submitter names a
  profile and can never name an image, so per-project images mean a
  configured profile per image per box. That is a deliberate trust choice
  the HTCondor shape must not casually reverse: a ClassAd that names any
  digest is a submitter choosing code and registry, so the shim's
  configured-registry and digest rules, and who may submit which image,
  are part of the spike design.
- **Host is still a tier, and the default.** "Virtually every job" in a
  hermetic image has not been reconciled with trusted host profiles.
- **No slice, label, or level.** Containers land in the runtime's default
  cgroup with no farmd cgroup parent and no labels; there is no governor,
  graduated throttling, or `FarmLevel`, only a boolean veto file; and the
  advertisement carries profiles by name and class, not cached digests, so
  there is no warm ranking to tune.
- **No HTCondor anything.** No shim, ClassAd, partitionable slot,
  suspend/vacate/preemption, file transfer, or GPU request; CPU is an
  integer quota, disk is admission arithmetic, and duration is an enforced
  wall timeout rather than a ranking attribute. farmd is queue and
  scheduler here, not only the launcher.

**The hand-rolled pull policy is an owner decision.** Keeping never-pull
keeps offline normal, credentials and registry trust out of farmd, and the
store the operator's, at the price of provisioning every digest on every
box before it can run and could-not-run for the one that was missed.
Pull-on-first-use matches option B's cold-machine expectation, but in the
hand-rolled farm there is no HTCondor to own the cache, so farmd would own
exactly what the correction told it not to reimplement: pull, eviction,
and a byte budget. If it is chosen, the constraints come with it, not after
it: configured profile digests from configured registries only, never a
submitter-named image; credentials only in the runtime auth store; a pull
bounded in time and bytes, before or outside the lease so a slow registry
cannot burn an attempt or hold a slot hostage, with a failed pull
could-not-run and not a retry storm; cached digests in the advertisement
with the same staleness and rank-weight questions as `CachedImages`;
eviction only of digests farmd pulled and recorded, never in-use or
configured-retention images; and idle pre-pull, if any, under the
governor's level. Until the owner chooses, the code and the user guide keep
saying never-pull, because that is what ships.

**CI population, unchanged in shape, now with an executor.** A runner
is a profile like any other — pinned runner image, one job, exit — and
the controller manages population size (queued plus running, capped at
graph width), not individual hosted jobs. The just-in-time token is the
hard part and stays open: it must reach the fenced attempt at start,
short-lived, never in queue state, argv, or logs, which for a container
means a bounded secret channel the current no-network, two-mount shape
deliberately does not have. Runners also need network to the hosted
system, so a network tier for profiles (none today; named egress later)
gates the population, not the other way round.

## Transport tiers

The verb protocol is the contract; transport is how bytes arrive.
Loopback is the default and fails closed — a non-loopback listen or
server address refuses by name today, and no tier below is reached by
loosening that check. Each tier is its own listener or entry point with
its own credential, and a server with no tier configured serves
loopback only.

0. **Loopback (implemented).** Pinned server identity, hashed tokens,
   bounded everything. The relay residual in the user guide stands:
   challenge is not channel binding, so a tunnel is conditional, never
   a wide-area claim.
1. **Internal SSH (next).** `serve --stdio` behind a forced command in
   the agent-teams pattern: identity from which key authenticated,
   never a payload; workers dial out; no inbound worker port; no new
   listener at all. The same acceptance suite with one worker on a
   second machine is the gate. Bulk transfer rides the same stdio
   framing, measured before real repositories move.
2. **Trusted wide area, TLS (only if SSH cannot reach a client).**
   Mutual TLS, per-worker certificates issued and revoked by the
   operator, the same verbs and caps, pre-auth bounds already in the
   server becoming the abuse surface they were built for. This is the
   tree's first self-owned network server and certificate lifecycle;
   it needs a client SSH cannot serve, a written threat note, and a
   persistent-flooding answer, in that order. No anonymous endpoint,
   no password login, no public listener by default — an operator
   binds it explicitly or it does not exist.
3. **Untrusted donors (a different system).** Public work only: public
   code, public inputs, no secrets, no private artifacts, no token a
   donor could replay elsewhere. Results are untrusted until validated
   — redundant execution on independently enrolled boxes with quorum,
   or a checker cheaper than the job, or both; a single donor result is
   a hint, never a verdict, and never a green check. Enrollment is
   request-and-approve with revocation, jobs are container-only with
   no network, and credit or reputation is out of scope until abuse is
   observed rather than imagined. BOINC is the honest comparison here;
   stretching tiers 0-2 to donors by adding a flag would inherit none
   of its lessons.

HTCondor mapping, from its manual: CCB connect-back
([networking and CCB](https://htcondor.readthedocs.io/en/lts/admin-manual/index.html))
is tier 1-2's NAT answer with a collector as the reachable endpoint;
[IDTOKENS and required encryption/integrity](https://htcondor.readthedocs.io/en/lts/admin-manual/security.html)
are its credential and channel, with a signing key whose rootless
custody the spike must show. It has no donor tier in this sense —
opportunistic capacity in a pool is administered capacity — so tier 3
does not argue for or against it. Somebody always runs a reachable
endpoint, under either backend.

## HTCondor spike checks, updated

The governing plan's eight checks stand, with the container content
made exact for option B (the plan is amended in place). Check 1 answers
the ClassAd verification list above against the pinned HTCondor 25,
records which seams — shim, wrapper/hooks, container universe — actually
exist, and whether Podman is supported or merely CLI-compatible. Check 2
forms the pool in the decided shape only: per-job siblings through farmd,
no slot toolchain container, no mounted runtime socket, the daemon's own
placement named, and the shim's real command set captured before its
allowlist is written. Check 4 publishes the governor attribute with a
staleness bound and shows `START` (or its verified equivalent) honouring
it by class, a stale level failing closed. Check 5 is the phase 2 and 3
gate: per-job limits proven to nest under the slice envelope with one
authority per layer, share versus cap named, a planted host file and
socket invisible to a job, a tag and an unconfigured registry refused,
and the shim refusing an unrecorded container however labelled, an
unrecorded or in-use image under `rmi`, and a create asking for a socket,
host network, or unlisted mount. Check 6 proves HTCondor's own suspend,
vacate, and remove reach a sacrificial sibling and that completion, exit
codes, and file transfer stay HTCondor's — capability only, with
production eviction policy still off. Check 7 adds images to the real
input: a cold machine paying a digest-pinned pull, a warm machine
preferred by `CachedImages` rank if that attribute is built, LRU by count
observed rather than remembered, and the disk-budget guard's behaviour at
its bound. Check 8 prices IDTOKEN signing-key custody rootless and the
registry's reachability and credentials from a second machine. A spike
that passes only with a socket mount, a rootful daemon, a slot toolchain
image, or farmd quietly taking over lifecycle has failed the owner's
rules, whatever else it proved. The two-engineer-day time box predates
option B's shim, verification list, and registry checks; it stands until
the owner resizes it, so a spike that runs out of box reports which checks
went unrun rather than thinning every gate to fit.

## The proof slice (this iteration, after this note)

Smallest working proof, focused tests, no broad gate, no pull: the
test builds a scratch image locally from a tiny guest program compiled
on the box plus its loader and libc (the guest is dynamically linked;
static libc is absent on the probe box and a static farmd is a packaging
gate, above), in isolated Podman storage under the test's own
directory, and skips by name where Podman or a C compiler is absent.
Disk was checked before any of this (162 GB free on the scratch
filesystem, 2026-12-12); the image is about 3.5 MB and no registry is
contacted, so no proxy question arises. One farm job runs in Podman by
pinned digest, no network, bounded CPU/memory/pids, only the workspace
mounted, output returned hashed; cancel and timeout each leave no
container; negatives refuse by name — tag, missing image, absent
runtime, rootful runtime — and a planted host file and unix socket are
invisible inside. The deterministic OCI runner gets doctor and inspect
plus its named refusal; Docker gets a fake-CLI contract test and stays
unproven live. Unproven after this slice, said plainly: HTCondor
entirely, Docker live, deterministic-runner jobs, disk quotas, network
tiers beyond loopback, the governor, presence, benchmark, population,
Windows, donors, and cold-cache cost.

Result, 2026-12-12, focused crate tests only: the Podman job succeeded
by pinned digest with `planted=0 socket=0 checkout_writable=0 ifs=lo,`,
its output hashed, cancel and timeout each left no container in the
isolated store, and the negatives refused by name; doctor reported
Podman 5.8.5 rootless and inspected the same image under the
deterministic runner, which also ran it manually and still refuses farm
jobs. `cargo test -p farmd`: 2 unit, 30 acceptance, 7 container tests
passed; clippy `-D warnings` clean. No registry, proxy, or broad gate.

## Decisions needing the owner

1. **Adoption, or only shape?** Option B is recorded with HTCondor fully
   in charge, conditional on the hooks existing; #3008 job-farm-prototype
   still gates HTCondor behind a rootless spike beside a working
   hand-rolled farm. Was the decision meant to adopt HTCondor outright, or
   to settle the integration shape if the spike earns it? Run the spike at
   all now, and is a socket-mounted, rootful, or slot-image shape an
   automatic fail, as written here?
2. **Hand-rolled pull policy.** Stay never-pull (operator provisioning,
   absent digest could-not-run), or pull-on-first-use with farmd owning
   cache, eviction, and byte budget under the constraints above? The
   HTCondor answer does not transfer, because there the scheduler owns it.
3. Does the host executor tier survive "virtually every job" in a hermetic
   image, for trusted own code with warm caches, and if so for which
   classes — or is the container absolute?
4. **Eviction policy.** Which classes may HTCondor suspend, vacate, or
   preempt, which are drain-only (running CI never preempted mid-job,
   benchmarks drain), and how does that compose with graduated throttling?
   Ratify the kill line with it: governor reclamation dry-run until
   audited, cancel/timeout of a job's own recorded container live.
5. **Daemon placement and the shim channel.** HTCondor as a host process
   (shim as custody, not isolation) or boxed in its own farmd container
   (an authenticated channel to farmd to design)? Who may submit which
   image, from which configured registries?
6. **`FarmLevel` or `FarmBackfillAllowed`**, its encoding and staleness
   bound, which classes each level admits, and whether native
   `KeyboardIdle` is a second input or a second authority.
7. **Registry and images.** ghcr.io or one on the farm server, who builds
   and pins images and with what reproducible build, what cold-pull cost
   is acceptable before CI moves, the disk budget and what its guard does
   at the bound, and whether idle pre-pull survived the correction.
   Oversubscription values (CPU share or cap, memory never overcommitted?)
   and disk/GPU/duration enforcement belong with this.
8. D3 test user and D5 Windows: still blocking shared-box live gates
   and phase 6; D4's trial date needs a new date or a burial. The later
   comments add no WAN, enrollment, or authentication requirement, so
   those gaps stand as written.
9. Wide area: is SSH enough for every real machine, making TLS tier 2
   permanently unnecessary? Are donors (tier 3) wanted at all?
10. Runner population: token channel and network egress for runner
    profiles are the gate; is hosted CI on the farm worth that surface?
