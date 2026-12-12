# Job farm, next iteration: per-job containers and wide-area tiers, honestly bounded

Issue: #3008 job-farm-prototype. Status: design update first; the proof
slice that follows it in this branch is named exactly in "The proof slice"
and nothing here credits it before its tests run. Governing plan:
`2026-12-12-job-farm-prototype.md` (slice 1: loopback, host processes,
fenced leases). Inputs re-read for this note: GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) including
its runner-population comment, the handoff branch's phased plan
(`2a86f5e2`, phases 0-7, decisions D1-D5), the slice-1 code and tests, and
local runtime probes dated 2026-12-12 (commands below). No consuming
project, host, or deployment is named; a deterministic OCI runner found on
the probe box is described generically, by the interface it exposes,
because this tree has no settled name for it.

## Recommendation, first

The supervisor stays **outside** every container. In the hand-rolled farm
the worker creates **one ephemeral container per job attempt**, from a
digest-pinned image named in the worker's own profile, with no runtime
socket, no network, and only the attempt's workspace mounted; it records
the container ID the runtime returned and stops only that ID. That is the
owner's "every job in a container from a pinned image" taken literally,
and it needs no daemon inside a slot because a pull worker already dials
out from the host. The handoff's container-per-slot exists to house an
HTCondor execute daemon; it is an HTCondor-shaped compromise to price in
the spike, not a lifecycle to bake into the job contract. Mounting a
runtime socket into any container — slot or job — hands that container
the host user's container authority (for a rootful daemon, root itself),
so it is never the default and never a job option.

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
| 2 HTCondor execute daemon in a managed container | tension | Unbuilt, and now explicitly one of two priced shapes (below), not the assumed one. The spike's eight checks have not run. |
| 3 per-job kill isolation, auditable trail | tension | Slice 1 stops a job's own proven process group on cancel/timeout and records what it signalled — live, not dry-run, and a host group, which phase 3 forbids for the governor path. This iteration adds recorded-ID container stops. No static forbidden-call scan, no governor kill trail. |
| 4 fleet registration, speed benchmark, multiplier | deferred | Workers advertise configured static capacity on every claim; nothing is measured, no benchmark, no multiplier, no GPU or architecture in the advertisement. Configured-above-measured cannot yet be refused because nothing is measured. |
| 5 Linux desktop presence | deferred | A veto file is the whole of local admission. No session, CPU, or GPU presence; a native desktop would read idle. |
| 6 Windows | deferred | No Windows build, helper, or replay test. Entry condition D5 stands. |
| 7 boxes we do not own | designed | Enrollment, prebuilt binaries, and donor tiers are designed below; no token request, approval command, or checksummed binary exists. The farmd test binary is dynamically linked glibc (checked 2026-12-12; the probe box has no static libc either), so "donors will not compile" is still an open packaging gate. |

### Owner inputs and the runner population

| Row | Status | Evidence |
|---|---|---|
| Every job in a container from a pinned image, limits at container or slice layer | tension | Slice 1 is trusted host processes, said plainly. This iteration makes a pinned per-job container a profile choice; whether the host tier survives at all — it preserves toolchains and cache warmth — is an owner decision, listed below. Governor slice limits do not exist; container limits are the job's declared resources. |
| Governor owns the box; scheduler only matches and runs; eviction off | designed | The pull worker claims only when the local veto is absent and no lease overrides it, which is the same split with a file standing in for the governor. No eviction or preemption exists to turn off. |
| No separate user in production; rootless, normal user | implemented | No root, no system package, no second user anywhere in slice 1 or this slice; container profiles refuse a rootful runtime by name. A dedicated test user (D3) is still absent, so live kill tests on a shared box remain gated. |
| CI as farm jobs later; ephemeral runners, one job, just-in-time token | designed | Population controller below. No watcher, token delivery, or hosted-CI code. |
| Benchmark drains; running CI never preempted mid-job | designed | Exclusive jobs already require an empty worker and veto blocks new claims while running work finishes; a drain that targets a population is controller work, unbuilt. |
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
| No secrets in git, command lines, or logs | implemented | Tokens are mode-600 files, stored hashed, never argv; job records carry no command, environment, or secret. Registry credentials stay in the runtime's own auth store (below); farmd never pulls, so it never holds one. |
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

**HTCondor, priced in the spike.** Upstream's manual supports more than
the slot compromise, and the spike must price the supported shapes
before inventing one: the
[container universe](https://htcondor.readthedocs.io/en/latest/users-manual/container-universe-jobs.html)
runs a job in a container runtime the execution point selects (the
[universe list](https://htcondor.readthedocs.io/en/latest/users-manual/choosing-an-htcondor-universe.html)
names Singularity/Apptainer and Docker), and the docker universe runs a
Docker container as a job. Podman is not named as a supported runtime
in the manual pages checked 2026-12-12; "Podman speaks Docker CLI" is a
hypothesis for the spike to test, not support. Three shapes, one price
each: (a) execute daemon on the host, container-universe job per job —
closest to the hand-rolled lifecycle, if rootless daemon plus runtime
custody works; (b) the handoff's container per slot, daemon and
toolchain inside — jobs share a slot's lifecycle and image, and per-job
isolation is only as good as what the daemon does inside; (c) daemon in
a container with the host runtime socket mounted so it can start job
containers — rejected as a default, because the socket is the host
user's (or root's) container authority and any job that reaches it owns
the box; if the spike ever needs it, that is a written risk acceptance,
not a configuration detail. In every shape the governor stays outside,
eviction stays off, and limits have one authority.

**Limits have one authority.** The box decides admission; the declared
resources the worker admitted become the container limits verbatim. A
governor, when it lands, throttles its slice and vetoes new claims — it
does not also rewrite per-container limits, and HTCondor cgroups,
container limits, and a governor slice must never all price the same
job. The spike's containment check now says which layer held.

**Dry-run governor, live cancel.** Two different acts. The governor
reclaiming a box from running work is dry-run (`WOULD kill`, recorded
ID named) until the owner's audit, throttle first. Cancel and timeout
are the job's own contract: the worker stops the recorded container
(grace, then kill, then remove, proof in the reason) or the proven host
group, live. Fencing is the same: a stale attempt stops its own
container and says nothing.

**Images.** Digest only — `name@sha256:<64 hex>`, a tag refuses at
config load, because a tag is a mutable pointer and reproducibility is
the point. The worker never pulls: offline is the normal case, an
absent image is could-not-run, and provisioning is an operator act
whose registry credentials live in the runtime's auth store, never in
farmd records, argv, logs, or environment. That also decides cache and
prune: the store is the operator's, possibly shared, so farmd prunes
nothing and removes only containers it recorded; doctor reports the
store so an operator can price it, and a retention list of configured
digests is what a prune must respect. Architecture is checked at
preflight; multi-arch indexes resolve at provisioning time to the
digest the profile pins, so one profile names one architecture's image
and a mixed fleet configures per-box profiles. Cold-cache cost is
measured before CI is forced into containers, as before; a warm cache
mount would be a third mount and a trust decision, not a default.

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
made exact (the plan is amended in place): check 1 records which
runtime and whether Podman is supported or merely CLI-compatible;
check 2 tries the supported container universe before the slot
compromise and forbids a mounted runtime socket in the passing shape;
check 5 names the one limit authority, proves a planted host file and
socket invisible to a job, a tag refused, and cancel removing the
recorded container; check 8 prices IDTOKEN signing-key custody
rootless. A spike that passes only with a socket mount or a rootful
daemon has failed the owner's rules, whatever else it proved.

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

1. Does the host executor tier survive, for trusted own code with warm
   caches, or is "every job in a container" absolute once containers
   work?
2. Ratify the kill line: governor eviction dry-run until audited, but
   cancel/timeout of a job's own recorded container or proven group
   live.
3. HTCondor: run the spike at all now, given the hand-rolled per-job
   container works sooner — and if so, is a socket-mounted or rootful
   shape an automatic fail, as written here?
4. D3 test user and D5 Windows: still blocking shared-box live gates
   and phase 6; D4's trial date needs a new date or a burial.
5. Image provisioning: who builds and pins worker images, from what
   registry, and what cold-cache cost is acceptable before CI moves?
6. Wide area: is SSH enough for every real machine, making TLS tier 2
   permanently unnecessary? Are donors (tier 3) wanted at all?
7. Runner population: token channel and network egress for runner
   profiles are the gate; is hosted CI on the farm worth that surface?
