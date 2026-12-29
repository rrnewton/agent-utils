# farmd

A single-binary job farm prototype behind one scheduler trait, with
the farm on Linux and a client-only Windows build (#3105
farmd-tray-dashboard): a pull-worker reference queue (workers only dial out, fenced leases, git
bundles by content hash, declared artifacts, optional digest-pinned
rootless containers), or HTCondor answering the same client CLI
(Linux only, `--backend-config`; see `common/docs/farmd/HTCONDOR.md`).

```bash
rs/farmd/install.sh
~/.local/share/farmd/demo.sh ~/.local/bin/farmd "$(mktemp -d)"
~/.local/bin/farmd quickstart
```

Also bundled: `container-demo.sh` (one real digest-pinned rootless
container job; image must already be local, farmd never pulls),
`bundle-demo.sh` (two jobs, one stored bundle; have/want skips bytes
the reference server already has for that submitter), and
`htcondor-demo.py` (one container job on a loopback IDTOKENS pool).

The top level is the job verbs and running a machine, while the
operator commands — the daemons, tokens, tray, governor, storage,
HTCondor's operator half — live flat under `farmd adv`, with hidden
byte-quiet aliases keeping every old spelling working. Protocol
that other programs start, the HTCondor wrapper included, didn't
move at all, and neither did anything farmd renders this cycle.

Honest scope: loopback or Unix socket, optionally forwarded by SSH
stream-local units (`farmd adv unit-templates`). One bounded
second-machine trial ran 4/4 jobs on farmd 0.2.0 over an existing
interactive SSH master — ungoverned, a 300 s deadline rather than the
30 s default, without strict host keys, units, or linger, so the
runbook as written is still unproven, as a passive 0.2.0 install
reported at 38 jobs with its breakdown unreconciled also leaves it.
HTCondor's shipped demo is one
loopback job, beside scratch loopback runs on 26.1.0 of 3 simultaneous
container jobs and two defects measured at 0.5.1 — the
exiting-window wedge fixed in 0.5.2, the impersonator queue view
filtered in 0.6.0, neither live re-proven, residuals in HTCONDOR.md. `farmd health` is a
read-only JSON snapshot with test evidence only, and the dashboard,
trays, and installer on top of it don't strengthen it — Windows runs
the client alone over numeric loopback TCP, usually an SSH forward,
with no worker, server, or HTCondor there and no interactive shell
click proven yet; the
opt-in bundle cache has wired eviction, no measured wall-clock A/B, and
image GC stays unwired. That is WAN-shaped trusted transport, not
public WAN safety, a fleet, or a speedup. No mTLS, enrollment
automation, untrusted donors, quorum/checker, signed releases or HA
yet. See `common/docs/farmd/OSS_HANDOFF.md` for proofs, threat model
and gaps.

```bash
~/.local/share/farmd/bundle-demo.sh ~/.local/bin/farmd "$(mktemp -d)"
~/.local/share/farmd/container-demo.sh ~/.local/bin/farmd "$(mktemp -d)" name@sha256:DIGEST
```

## Large HTTPS artifacts

The ordinary HTTP wire limit for a worker is 4 MiB including the JSON
envelope. For workers that upload native build archives, the server operator
can publish `https-upload-workers.json` in the private server state directory.
This is a JSON object mapping an approved worker ID to the `sha256` field of
its current worker token record. Use an atomic rename and owner-only
permissions. The file takes SHA-256 digests, never bearer token values.

An approved credential can send an `upload` up to the server's artifact cap
and at most 64 MiB of raw artifact bytes. Base64 adds about one third to the
body length. The lease, output declaration, storage quota, and two-request
large-body concurrency limit still apply. A missing or invalid grant uses the
ordinary limit. Remove the entry to withdraw access, and replace its digest
if a new credential has been approved for that worker.

Before accepting native jobs through a public HTTPS endpoint, verify a
native-sized upload through the actual proxy route and compare the stored
artifact hash with the source.
