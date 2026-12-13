# farmd OSS handoff

Status first: a working single-binary prototype with measured local
proof, not a fleet system and not a release. No second machine has run
it in the records that ship here, no signed static binary exists, Docker
is unproven live, and HTCondor runs one loopback container job behind
the same CLI (HTCONDOR.md);
untrusted donors are a different system.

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
machines (stream-local forwarding code and runbook, second machine unrun;
forced-command stdio designed); 2 trusted mTLS (not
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

## Missing for OSS

A proved second-machine SSH trial (forwarding and key policy, linger and
login state, rootless Podman without a login session, storage, clock
steps, and tunnel loss) and an intended-network HTCondor run; a
clean-clone, clean-prefix install record; signed, reproducible static
releases (x86_64 and aarch64; `git` and a runtime stay external), a
commit identity for a plain-Cargo or archive build and in `ping` (a
checkout install names its commit in `--version`), rolling or
mixed-version upgrade, state
migration, and proved backup and restore; SSH host-key provisioning, an
enrollment ledger and uninstall, token expiry and capacity binding,
server-key rotation, SIGTERM drain, and config reload; image pull,
distribution, and wired cache eviction (the GC policy module has no
runtime adapter or worker pass); streamed or resumable blobs and warm
clones (reference have/want only skips re-uploading a bundle the server
already stores for that submitter); governed Docker/egress/host-network containers and a hard
ungoverned-container disk quota, IO/GPU caps, vacate-after-freeze; metrics and an
audit log, a secrets channel, fair-share shares and quotas beyond class
credits, flooding quotas beyond connection pools, and wired quorum, a
checker, or attestation for results (the manifest decisions are not
wired into scheduling); macOS and Windows, high availability, and NAT
endpoints or discovery for the reference transport. Operations as they
exist are in OPERATIONS.md; the detailed rules, limits, and non-claims
are in USER_GUIDE.md, and `farmd help <command>` has the exact options
for one command.

On HTCondor: disposable spikes proved keyless execute boxes (advertise+read
IDTOKEN, never POOL or DAEMON), revocation, loopback CCB reversal, and a
CAS transfer plugin; the backend now behind the trait ran one real
networkless container job on a loopback pool through the exact CLI
(HTCONDOR.md, with digest-pinned official images and the gap list). The
intended-network run, governor integration, and enrollment remain gates.
The bundled demo is a local host-profile check: one loopback server, two
workers, and eight synthetic jobs. Its split and wall time are scheduling
outcomes on that machine, not container, SSH, governor, or scale evidence. One real
digest-pinned container job also ran through the pull-worker path
(`rs/farmd/container-demo.sh`, rootless Podman, network none, loopback
transport), and two jobs with the same git bundle stored one bundle
blob by SHA-256 (`rs/farmd/bundle-demo.sh`); have/want now skips
bytes the reference server already stores for that submitter.
Untrusted donors, mTLS, enrollment and quorum remain missing above.
