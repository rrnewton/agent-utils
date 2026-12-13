# farmd OSS handoff

Status first: a working single-binary prototype with measured local
proof, not a fleet system and not a release. No second machine has run
it, no signed static binary exists, Docker is unproven live, HTCondor
runs one loopback container job behind the same CLI (HTCONDOR.md), and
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

Trust tiers: 0 loopback/Unix on one box; 1 SSH between trusted machines (stream-local
forwarding today, forced-command stdio designed); 2 trusted mTLS (not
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
unproven live.

Separately, and not governor evidence: two **ungoverned** container
workers on one host built a public Ubuntu package (`ed` 1.20.1-1, chosen for
the experiment; no signed-provenance claim) in fresh networkless digest-pinned
containers and produced the byte-identical `.deb`, with zero
container/volume/mount/process residue across success, failure, and
cancel, and retention reclaim proven. The same run confirmed container
disk unenforced and `nproc` at the host width under a 2-CPU quota (since
then: quota plus thread-cap environment at `ceil(millicores/1000)` by
default — affinity may still show the host — and a per-profile opt-in
cpuset, real container `nproc` 1 at 500 millicores and 2 at 1500). See
[the reproducible-build measurement](../../../ai_docs/reports/measurements/2026-12-13-farmd-reproducible-build.md).

## Missing for OSS

Signed, reproducible static releases (x86_64 and aarch64; `git` and a
runtime stay external), install documentation beyond build-from-source,
an enrollment ledger and uninstall, token expiry and capacity binding,
server-key rotation, SIGTERM drain, streamed blobs, governed containers,
IO/GPU caps, vacate-after-freeze, Windows, high availability, NAT
endpoints, flooding quotas beyond connection pools, and attestation.
Operations as they exist are in OPERATIONS.md; the detailed rules are in
USER_GUIDE.md.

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
