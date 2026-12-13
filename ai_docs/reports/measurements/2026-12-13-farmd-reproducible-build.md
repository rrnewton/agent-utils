# farmd reproducible container build, measured (#3008 job-farm-prototype)

2026-12-13, one many-core Linux host (316 CPUs, load about 52–56 at
start), farmd built from `7f1741757` — the base **before** the governor
commit. Two **ungoverned** container workers on that one host (governed
workers are host-only until container cgroup nesting is proven, so this
proves nothing about the governor), shared isolated podman storage,
loopback server, throwaway tokens, no sudo. This is the short manifest;
bulk scratch (image store, harness, snapshots) was disposable and is not
in the tree.

## Substitution, stated

No provenance input arrived, so the package was substituted: Ubuntu noble
`ed` 1.20.1-1 amd64 (92,954 B orig; `Build-Depends: debhelper-compat
(= 13)` only; upstream `make check` in the build), real `dpkg-source -x`
plus `dpkg-buildpackage -us -uc -b`. Input hashes matched the noble
`Sources.gz` and `.dsc` (`ed_1.20.1-1.dsc` sha256
`2969dcaaddd61e9e039a235d1d8c36aafa5440412947ab90428b26309a802100`, orig
`c978d726607713e966bef6ed6da92e715724a045c384feb5551bc21ddcd55b59`).
The job input was a farmd git bundle (104,736 B, commit `4ebd94b7`, tree
`2d2f4f4f`) whose script re-ran `sha256sum -c` in-box.

The toolchain image was pre-staged, because the job never networks:
official `ubuntu-base-24.04.3` (published `SHA256SUMS` matched), apt
indexes signature-verified in-box, 104 .debs / 108,559,338 B installed
from a local `file:` repo, pinned as
`localhost/farm068-ed-toolchain@sha256:2e9603a937ce7dda328e6f985aeb54f4859836151d37610f16cd49e1d0602439`
(876,843,230 B virtual; gcc 13.3.0, debhelper 13.14.1ubuntu5). Rebuilding
that image later drifts with noble-updates; only the digest is pinned,
and a real fleet pre-stages it per box (farmd never pulls).

## Results

Build job: 2 CPUs, 536,870,912 memory bytes, 268,435,456 disk bytes
declared, pids 128, outputs only the `.deb`, `.buildinfo`, and
`result.txt`. In-box: only `lo`, header-only routes, `cpu.max=200000
100000`, `memory.max=536870912`, `memory.swap.max=0`, `pids.max=128`,
checkout and root unwritable. CPU/memory/pids were read as cgroup values,
not stress-tested to OOM.

Both workers, concurrently, produced the byte-identical `.deb`
(56,014 B, sha256
`360022f0c4d4c3f786640c767c9e790264c75fb0a39efb6c3066d62eaea5830f`,
equal to the local pre-run and asserted in-box) in 7.616 s and 7.659 s
submit-to-terminal; the unpacked `/bin/ed` passed its smoke. That is
self-reproducibility (same digest, path, host) — **not** a match to
Ubuntu's published `.deb`, and not cross-machine. `.buildinfo` carries a
wall-clock Build-Date.

Success, failure (exit 7), and a running cancel (`gone: true`,
cancel-to-terminal 1.678 s, slot proven back) left, at every snapshot,
zero containers, volumes, storage mounts, or job processes, and full
free capacity. Residue is declared-by-policy state: per build attempt
245 files / 2,349,239 B retained (newest 20), server records and
deduplicated blobs (one bundle blob for 4 bundle jobs, one `.deb` blob
for both builds). Twenty further short jobs pruned one worker from
5,144,320 B to exactly the newest 20 attempts, 60 B. A trivial job costs
about 0.62 s of farm-plus-container overhead and about 1.5 KB and 4–5
files across server and worker — a million-job farm is a file-count
problem, not a byte problem.

## Gaps confirmed live

1. **Container disk unenforced:** a job declaring 268,435,456 B wrote
   402,653,184 B undeclared and succeeded; `/work` is an unbounded host
   directory for containers, with tmpfs `/var/tmp` and `/run` besides.
   The governor's hard disk image is governed-host only, so this gap
   stands until governed containers exist.
2. **`nproc` is 316 under a 2-CPU quota** (quota, not cpuset), so builds
   must be told their parallelism or a naive `make -j$(nproc)` thrashes
   into the pids limit. The script fixed `parallel=2`.
3. One host, two workers, shared image store, loopback, trusted code: no
   WAN, enrollment, image distribution, or second-machine proof.
