# farmd OSS handoff

Status first: a working single-binary prototype with measured local
proof, not a fleet system and not a release. One bounded second-machine
SSH trial ran 4/4 jobs on farmd 0.2.0, with the departures below, and
a remote passive 0.2.0 install since 2026-12-13 is reported at 38 jobs
with its breakdown unreconciled (below); no
signed static binary exists, Docker is unproven live, and HTCondor's
shipped demo is one loopback container job, beside a scratch loopback
run of 3 simultaneous container jobs on HTCondor 26.1.0 (HTCONDOR.md). Untrusted donors
are a different system.

## Problem and ceiling

Spread whole runs over pull workers that only dial out, where the farm
decides placement and the box decides admission — including a
foreground-aware governor (devserver 50% floor ramping to 90% on proven
idle, desktop payloads frozen at 0% — setup and collection are uncapped
supervisor work) so donated machines stay usable. The ceiling is
a handful to a few dozen trusted boxes, file-per-record state, blobs in
RAM under caps; see RELATED_WORK.md for why this exists beside HTCondor
and other schedulers, and when to use them instead.

Trust tiers: 0 loopback/Unix on one box; 1 SSH between trusted
machines (stream-local forwarding code and runbook, one bounded
second-machine trial but not the runbook as written; forced-command
stdio designed); 2 trusted mTLS (not
built); 3 untrusted donors — public work, quorum or a checker, never a
green check on one result. Wide-area transport, enrollment, a registry,
and release packaging are not built yet.

## Threat model

Jobs name administrator-configured profiles, never commands. Host profiles
are an accident boundary (same UID can read state and modify delegated
cgroups); digest-pinned containers isolate filesystem and network.
Network `host` needs an admin-configured profile. Tokens are 256-bit,
hash-stored, role-bound; clients pin the server key, but the nonce proof
is not channel binding, which is why shared boxes use Unix sockets, not
forwarded loopback. A leaked worker token can lie about static capacity;
revocation does not stop a running attempt. Results from a worker are
trusted within its tier.

## What is proven, with denominators

Local integration tests (`rs/farmd/tests/`): queue, fencing, leases,
bundles, artifacts, containers with a stub runtime plus doctor; governor
measured on one many-core Linux host — present at 50% one 1.5-core job
1.499 cores, idle two jobs 3.007, return to 50% both throttled to 1.999
and none killed; 384 MiB under a 128 MiB declaration OOM-killed as a
group; a 32 MiB disk image met ENOSPC at 24,117,248 bytes written;
desktop freeze stopped a heartbeat while the lease renewed, and frozen
cancel aborted. One host, one kernel, file probe: loginctl desktop
behaviour, FUSE performance, and pasta egress (experimental, pinned) are
unproven live. Governed Podman `network: "none"` on that host (Podman
5.8.5, crun 1.29.1): CLI and conmon in the split `runtime`, payload and
storage beside them under a 384 MiB root (58,900,480 bytes resident
idle), in-box `cpu.max`/`memory.max` 268,435,456/swap 0/`pids.max` 128
exact, cgroup write `EROFS`, root cpuset `0-1` inherited at 1500
millicores, payload OOM reported by the CLI as 137 with `oom_kill 1`,
ENOSPC at 24,117,248 bytes in a 32 MiB ext4 `/work` (FUSE `allow_other`
measured necessary for the bind), and a desktop freeze whose cancel
proved the cgroup empty and the container gone. Shed burners in the
shipped suite, reserve overflow, a cold store, and other Podman/crun
versions remain unproven.

Separately, and not governor evidence: two **ungoverned** container
workers on one host built a public Ubuntu package (`ed` 1.20.1-1, chosen for
the experiment; no signed-provenance claim) in fresh networkless digest-pinned
containers and produced the byte-identical `.deb` (self-reproducibility
on that one host and shared store, not cross-machine), with zero
container/volume/mount/process residue across success, failure, and
cancel, and retention reclaim proven. The same run confirmed container
disk unenforced and `nproc` at the host width under a 2-CPU quota (since
then: quota plus thread-cap environment at `ceil(millicores/1000)` by
default — affinity may still show the host — and a per-profile opt-in
cpuset, real container `nproc` 1 at 500 millicores and 2 at 1500). See
[the reproducible-build measurement](../../../ai_docs/reports/measurements/2026-12-13-farmd-reproducible-build.md).

The runs below are redacted summaries of scratch records that do not
ship here — neutral boxes, with versions, counts, and departures kept.
Farmd 0.2.0 evidence was not rerun as current evidence. On 0.2.0, one
host, loopback and ungoverned, this repository's real
`validate.py --self-test` step at a pinned commit ran from a
103,365,796-byte bundle in a digest-pinned networkless container:
1 job in 10.643 s, 4/4 in 13.661 s, for a step of about 0.85 s, with
commit, tree, and hash exact; the host-side clone took 5.266 s and
37.535 CPU-s, outside any container or governor quota. That proves one
real validation step, not a CI service or a speedup — setup dominated.
Also on 0.2.0, one box and 4 workers, a stress run accounted for 182
jobs exactly (177 succeeded, 3 failed, 1 aborted, 1 could-not-run),
including 160/160 queued jobs in 29.539 s and cancel, timeout, veto,
worker SIGKILL, and server SIGTERM cases. It did not run shed
induction, server SIGKILL, or disk and artifact hogs, and one box is
not scale or fleet evidence.

The second-machine trial, also 0.2.0, ran 4/4 jobs on a second Linux
box: a Unix socket (mode-700 directory, mode-600 socket) carried by
SSH stream-local reverse forwarding over an existing interactive mux
master, rootless Podman on the remote box, the validation slice in
21.640 s and 2 concurrent jobs in 28.185 s, normalized stdout
identical, residue measured and cleaned. Its departures bound it: a
300 s connection deadline rather than the 30 s default,
`StrictHostKeyChecking false`, an unrestricted shell credential,
placement pinned by labels, ungoverned, and no systemd unit, linger,
or governor. Still unproven are the runbook as written, strict host
keys, linger and login state, tunnel drop and rejoin, mixed placement,
and the 30 s default. It is trusted-personal-machines proof of shape,
not wide-area safety.

Separately reported, not a record that ships here: a remote passive
box has run farmd 0.2.0 since 2026-12-13, at 38 jobs as reported. The
identical/differed/failed breakdown does not yet sum to that headline,
so no breakdown, success rate, or speedup is claimed from it, and 8
jobs reported failed on a single-id user-namespace mapping are an open
classification question (which layer owns the mapping is unknown).
What it proves is an old binary installed by hand on one box, not the
current governed, cache, or HTCondor code, a named tier, a watcher, or
an upgrade and rejoin; a per-job table that sums, an upgrade, and a
re-run come before any stronger claim.

Health, the tray, and the bundle cache are landed code with narrower
evidence. `farmd health` (0.3.0) prints one read-only
`farmd/health/v1` snapshot for either backend, exit 0 ok, 2 degraded,
3 unavailable, 1 usage, and that's still test evidence only, with no
live-pool poll recorded. The dashboard, the Linux and Windows trays,
and the transactional installer now sit on top of it (#3105
farmd-tray-dashboard, through 0.38.0), which doesn't strengthen the
snapshot underneath: fixtures, a fake session bus, raw HTTP, and the
pure parts of the Windows shell running in the ordinary suite are the
shape of that evidence, and no interactive Windows shell click is
proven yet — not the menu, keyboard selection, an Explorer restart,
display scaling, a console flash at logon, or a non-ASCII profile
path. Windows is the client only, over numeric loopback TCP and so an
SSH forward in practice, with a worker, a server, HTCondor, worker
configs, and Unix sockets refusing by name; tokens there are judged
by DACL, autostart is a launcher and a Startup stub in a folder the
caller supplies, and status can't see Task Manager's StartupApproved
switch. The opt-in bundle cache (0.5.0,
`bundle_cache_bytes` default 0) rehashes on every hit, single-flights
fetches, and evicts under quota, with unit and acceptance tests
including a no-fetch hit; no wall-clock A/B was measured, the
per-attempt clone remains, and the cache is not a speedup claim.
Bundle-cache eviction is wired; image GC is not.

## Missing for OSS

The second-machine runbook as written (strict host keys and key
policy, units, linger and login state, rootless Podman without a login
session, storage, clock steps, tunnel loss and rejoin, mixed
placement, and the 30 s default) and an intended-network HTCondor run; a
clean-clone, clean-prefix install record; signed, reproducible static
releases (x86_64 and aarch64; `git` and a runtime stay external), a
commit identity for a plain-Cargo or archive build and in `ping` (a
checkout install names its commit in `--version`), rolling or
mixed-version upgrade, state
migration, and proved backup and restore; SSH host-key provisioning, an
enrollment ledger and uninstall, token expiry and capacity binding,
server-key rotation, SIGTERM drain, and config reload; image pull,
distribution, and wired image GC (bundle-cache eviction is wired; the
image-GC policy module has no runtime adapter or worker pass);
streamed or resumable blobs and warm
clones (reference have/want only skips re-uploading a bundle the server
already stores for that submitter); governed Docker/egress/host-network containers and a hard
ungoverned-container disk quota, IO/GPU caps, vacate-after-freeze; metrics and an
audit log, a secrets channel, fair-share shares and quotas beyond class
credits, flooding quotas beyond connection pools, and wired quorum, a
checker, or attestation for results (the manifest decisions are not
wired into scheduling); macOS, a Windows worker, server, or HTCondor
backend and a proven interactive Windows shell, high availability, and NAT
endpoints or discovery for the reference transport. Operations as they
exist are in OPERATIONS.md; the detailed rules, limits, and non-claims
are in USER_GUIDE.md, and `farmd help <command>` has the exact options
for one command.

On HTCondor: disposable spikes proved keyless execute boxes (advertise+read
IDTOKEN, never POOL or DAEMON), revocation, loopback CCB reversal, and a
CAS transfer plugin; the backend now behind the trait ships a demo of
one real networkless container job on a loopback pool through the exact
CLI (observed on HTCondor 25.0.15). A scratch loopback run on HTCondor
26.1.0, with the farmd code that landed as 0.5.1 except version and
changelog, passed 48 checks in a 95.9 s pool: CCB reversals in the job
phase, a shared port, `IN_LOWPORT` on both halves, and 3 container jobs
simultaneous at 1 attempt each. Loopback is still loopback — the
intended network, NAT, and link drops remain gates, as do governor
integration and enrollment. A further scratch loopback run on 26.1.0
and landed farmd found two defects measured at 0.5.1, named in
HTCONDOR.md: a hand-inserted impersonator ad owned the `farmd queue`
view, and a poll in the roughly 2 s exiting window of a scratch retry
experiment permanently wedged that job record. The wedge is fixed in
0.5.2 and 0.6.0 drops and names a listed node whose ads disagree;
both fixes are fake-schedd tested, not live re-proven, and
HTCONDOR.md gap 6 names the residuals. Collector identity is
self-asserted there, so farmd claims no node authentication, cached-
image advertisement, or readiness. Setup retries are product code
since 0.8.0 (#3068 htcondor-setup-retry), fake-schedd tested only, so
a live pool run is still owed before anyone calls them proven.
The bundled demo is a local host-profile check: one loopback server, two
workers, and eight synthetic jobs. Its split and wall time are scheduling
outcomes on that machine, not container, SSH, governor, or scale evidence. One real
digest-pinned container job also ran through the pull-worker path
(`rs/farmd/container-demo.sh`, rootless Podman, network none, loopback
transport), and two jobs with the same git bundle stored one bundle
blob by SHA-256 (`rs/farmd/bundle-demo.sh`); have/want now skips
bytes the reference server already stores for that submitter.
Untrusted donors, mTLS, enrollment and quorum remain missing above.
