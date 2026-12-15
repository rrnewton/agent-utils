---
title: 'farmd-fuse-trunc-probe: a fuse2fs stack ignores O_TRUNC, so every governed mount must prove truncation or refuse'
status: open
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-15T05:51:44+00:00
updated_at: 2026-12-15T05:51:44+00:00
---

# Description

[spacecraft-preview] The governed work directory's ext4-over-FUSE mount
can silently corrupt builds. On the measured host (fuse2fs 1.47.1,
libfuse 3.10.2) writing 100000 bytes, reopening `O_TRUNC`, and writing
1000 different bytes left a 100000-byte file: the smaller write in front
of a stale tail. `ftruncate` and rename behaved, which is why most tools
never notice. It was found in real output, not a probe: a governed dash
binary whose first 129784 bytes were identical to the correct build,
followed by 377440 stale bytes (`dh_strip` rewrites in place through
`cat >`), and a `configure` run whose `conftest` kept a stale tail. The
same governed flags on btrfs built correctly and a plain build on the
FUSE mount built wrongly, so the mount stack, not the caps or the job,
owns it. Under #3008 job-farm-prototype.

**Suspect builds.** Every governed ext4-image build that ran on an
affected stack is suspect, however green: any step that rewrites a file
in place through `O_TRUNC` (shell redirection, strip and install tools,
configure probes, linkers that reuse an output) may have kept a tail,
and an artifact hash only hashes the corrupted bytes faithfully.
Succeeded is no evidence of correctness for those attempts; anything
still relied on gets rebuilt somewhere the probe passes and compared,
or discarded. Nothing here retroactively clears a past build.

# Design

Fail closed at mount time, where the evidence is. `DiskImage::mount`
(`rs/farmd/src/governor.rs`), after the identity and sized-mount
proofs and under the
same kind of thread-plus-timeout bound as `statvfs` (10 s; a hung FUSE
daemon must not hold the attempt), writes a 100000-byte pattern to a
uniquely named `O_EXCL` dotfile in the mount root, fsyncs, reopens
`O_TRUNC`, writes 1000 different bytes, fsyncs, and requires the
readback to be exactly that smaller write, size and content. The image
is fresh and no job has run, so the unique name is belt and braces
against a job-visible file if removal fails; the file is removed on
every returning path (a pass whose removal fails refuses), and any
failure lazy-detaches and refuses as
`disk-quota-unenforceable: fuse filesystem ignores O_TRUNC` with the
measured sizes. The caller already maps every mount error to
`could_not_run` (`rs/farmd/src/worker.rs`), so a lying filesystem burns
no job failure and is retried only as setup faults are. The verdict half
is split out, so unit tests feed it the measured stale-tail readback
without a fake FUSE, and probe a correct directory for the pass and the
cleanup.

A zero exit is not a mount, either — the correction below is a mount
tool exiting 0 having mounted nothing. The sized check alone would not
always catch that: it is only an upper bound, so the same failure on a
state filesystem no larger than the declaration would pass size and
truncation unquota'd, on the plain directory. So identity is proved
before size and truncation, in the same bounded thread as `statvfs`:
the mountpoint's `st_dev`, captured before the mount, changed, and
`statfs` says what is there now is FUSE (`FUSE_SUPER_MAGIC`). Either
alone can be the wrong filesystem — a changed device that is not FUSE,
or a state directory already on some other FUSE mount. A failure
lazy-detaches and refuses `disk-quota-unenforceable: not a fuse mount`,
naming the unchanged device or the `f_type`; the verdict is a pure
function, unit-tested for same-device, non-FUSE, and FUSE-and-changed.
On the measured host the real mount passes identity and doctor still
reproduces the `O_TRUNC` refusal, so the order hides nothing.

`doctor` stops claiming binaries. A governed config's quota is proved
by really mounting one minimum-size image under `state_dir` — where
attempts live — truncation probe included, then unmounting and removing
it, under the same bounds; a mount that will not detach is left and
named, never walked. Limits, named: the doctor probe is the host shape
(a container mount adds `allow_other`, and the job mount re-probes
anyway), and doctor now writes under `state_dir` where it once only
looked. On the measured host doctor reproduces the refusal verbatim and
exits nonzero. The governed test gates ask the same probe: that host
skips by name, a correct stack runs the full assertions unchanged, and
`FARMD_GOVERNOR_REQUIRED=1` still fails, because it asserts the host can
prove the governor.

Of filesystem semantics, only `O_TRUNC` is proved. That is the
measured lie, not a POSIX
certificate: the next slice's acceptance below is wider, and a stack
that passes this probe has earned exactly this much trust.

## Quota route

Measured on the one host, read-only apart from own scratch: state and
home are one btrfs filesystem, `compress=zstd:3`, with no quota feature
in sysfs, and `btrfs qgroup show` refuses unprivileged (`Operation not
permitted`), so quota state is not even visible without an
administrator; two other local btrfs filesystems do carry
`simple_quota`. There is no XFS mount (kernel and `mkfs.xfs` present
only), loop control is `root:disk`, and the FUSE tools on PATH are
fuse2fs, fuse-overlayfs (no size cap; its upper is unbounded), and
read-only squashfuse — no union, encryption, or archive FUSE.

**Correction: `direct_io` never existed on this stack, and the probe
that "passed" measured the underlying btrfs.** `direct_io` was
first chosen to evaluate, on one scratch probe
that truncated correctly and single mmap and exec workings. All of
that is retracted. `direct_io` is a libfuse 2 option; the measured
stack is fuse2fs 1.47.1 on libfuse 3.10.2, and every spelling tried
answered ``fuse: unknown option(s): `-o direct_io'``, exited 0, and
mounted nothing — so the probe ran on the plain btrfs mountpoint and
passed, as btrfs does. Proved end to end: not a mount point, `statvfs`
reporting the 3.76 TB state filesystem against a 64 MiB image, and
truncation exact. No `direct_io` control was run, deliberately: there
was no such mount to control. Farmd's sized check would have refused
that host (3.76 TB over a 64 MiB declaration), which is exactly why
the hole was the small-state-filesystem case the identity proof above
now closes. Mount-option tuning is otherwise exhausted as far as it
was tried, each still keeping the stale tail: `no_default_opts`
(dropping `kernel_cache`), `auto_cache`, `sync`, `-s`, and zero
timeouts. The chosen route now is only fail closed; no replacement
mechanism is chosen, and no fixed fuse2fs is claimed to exist.

Ranked by next-slice order, not by wish:

- **An upstream-fixed, pinned fuse2fs (first to establish).** If a
  fixed release or upstream patch exists — not established here, and
  the root cause is not even located between fuse2fs and libfuse —
  it keeps every cap exactly: declared bytes, ENOSPC, cgroup CPU and
  memory, no administrator, same code but an explicit binary path,
  since PATH order found the lying one. Costs a per-box install and
  its supply chain. Cheapest to check, which is why it is first; if
  nothing fixed exists upstream, this entry is empty, not a plan.
- **Administrator btrfs simple quotas (second; the soundest
  filesystem here, gated on a decision).** Native kernel semantics
  and fast, and preferable to carrying a filesystem patch or
  adopting another FUSE below if an administrator grants it,
  but the administrator needs are the whole cost: enable quotas on a
  filesystem that has none (a rescan of a large shared filesystem, or
  move state to a dedicated one), and a privileged helper, because
  setting qgroup limits is privileged even where creating a subvolume
  is not — a narrow root service that validates the path under
  `state_dir`, the declared size, and cleanup. Two contract changes to
  decide, not absorb: exceeding a qgroup or project quota answers
  `EDQUOT`, not the declared ENOSPC, and on `compress=zstd` the
  accounting basis (disk bytes against logical) must be proved before
  declared bytes mean anything. Kernel loop-mounted images and XFS
  project quotas need the same helper for less (no XFS here at all).
- **A patched or vendored fuse2fs (third).** Only if no upstream fix
  exists and no administrator decision is forthcoming: locate the
  fault first (it may not be fuse2fs's), then carry a filesystem
  patch — rebasing it, taking its security updates, and proving the
  patch against the acceptance below rather than the one probe it
  was written for. No administrator beyond a per-box install, and
  the caps survive, but a private ext4 is a maintenance claim this
  tool has not otherwise made.
- **Another FUSE filesystem (fourth).** No candidate is identified,
  and none installed qualifies (fuse-overlayfs has no size cap,
  squashfuse is read-only). One would need an unprivileged hard size
  answering ENOSPC, POSIX good enough for builds, a daemon that runs
  in the job's cgroup, and the container bind's `allow_other`
  equivalent — a new dependency, possibly a per-box install, and a
  fresh set of quirks to prove. Writing own FUSE quota accounting
  stays rejected outright: a filesystem is not a quota shim.
- **tmpfs in a user namespace (not chosen).** It works as far as it
  goes: unprivileged `unshare --user --mount` mounted `size=1048576`
  and the write stopped at exactly that many bytes, ENOSPC included.
  But host jobs run in no mount or user namespace today, so this needs
  a holder process per attempt, jobs entering its namespace, and
  artifact collection through it (a container tmpfs dies with the
  container); worse, tmpfs pages are charged to the writer's memory
  cgroup, and the job root is `memory.max` at the memory declaration
  with `memory.swap.max` 0. Work bytes would spend the memory
  declaration and a job would OOM — payload group included — where it
  should meet ENOSPC or finish; raising `memory.max` by the disk
  declaration lets anonymous memory spend the disk budget, and
  admission would have to reserve memory plus disk against host RAM.
  A bounded opt-in could name that merged contract, but independent
  disk and memory caps are the feature, so it is not the route. That
  proof stands; nothing in the correction above touches it.
- **Ungoverned (the interim workaround, not a route).** Jobs on the
  underlying filesystem are correct, and that is what an affected box
  does today. It gives up the governor whole — a governed worker
  cannot drop only the disk quota — and with it the hard disk cap;
  whatever a profile otherwise enforces (a container's declared CPU
  and memory, disk admission accounting) is all that remains.

So: fail closed now, ungoverned where work must run. The next slice
first establishes whether an upstream fix exists and where the fault
is, and seeks the explicit administrator decision that would open the
btrfs helper; a vendored patch or another FUSE only if both come up
empty. This issue stays open for that slice.

## Upstream fix, and the pinned route

[spacecraft-preview] The first ranked entry is no longer empty. The
fault was fuse2fs's: upstream `b022aca269a5` fixed `O_TRUNC` in
1.47.3, and `6c6ce2d0c3cb` fixed `O_APPEND|O_TRUNC` in 1.47.4, the
latest tag when this was pinned. The second commit is why the pin is
1.47.4 and not merely "a version that passes": farmd's probe proves
`O_TRUNC` only, so a 1.47.3 binary would pass it carrying the
append fault. The version is still not a gate in code — nothing is
trusted or refused by `-V`, and the mount probe is the sole
authority for what it proves — but the recipe chooses the release
with both fixes, and the acceptance below tests append too.

Route, first verified from small files, then built and proved
below. The release directory,
`https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.4/`,
holds `e2fsprogs-1.47.4.tar.xz` (7337236 bytes by its headers),
`e2fsprogs-1.47.4.tar.sign` (310 bytes), and `sha256sums.asc`. That
sums file was fetched and its signature verified locally against
the kernel.org checksum autosigner key from the kernel pgpkeys tree
(`keys/632D3A06589DA6B1.asc`): a good signature by
`B8868C80BA62A1FFFAF5FDA9632D3A06589DA6B1`, and its `.tar.xz` line
is exactly the pinned
`fd5bf388cbdbe006a3d3b318d983b2948382440acc85a87f1e7d108653e8db0b`,
which had first come from a distribution derivation — two routes,
one hash. The autosigner is mirror integrity, not the developer:
`.tar.sign` is a signature over the uncompressed tar by subkey
`2B69B954DBFE0879288137C9F2F95956950D81A3` of the developer's
primary `3AB057B7E78D945C8C5591FBD36F769BC11804F0`
(`keys/D36F769BC11804F0.asc` in the same pgpkeys tree, subkey read
from the fetched key), and checking it needs the tarball; the
heavy proof below did exactly that. Configure was read the same way
(`configure.ac` and the `Makefile.in` files at the `v1.47.4` tag):
`--enable-fuse2fs` makes missing headers a failure where the
default quietly builds no fuse2fs, pkg-config `fuse3` selects
`FUSE_USE_VERSION=35` with `fuse3_CFLAGS`/`fuse3_LIBS` honoured as
overrides, the ext2fs libraries are static unless shared libraries
are asked for, and `make libs` plus `make -C misc fuse2fs` are real
targets. fuse2fs is GPL-2.0-only. On the measured host the runtime
is libfuse 3.10.2 and no fuse3 headers are installed, so the
header route there is an operator-supplied fuse3-devel prefix
matching that runtime, or headers installed by an administrator.

Written for this route:

- `governor.fuse2fs_path`, optional and absolute, strict JSON as
  the block already was. Unset keeps `PATH` discovery, now resolved
  to the path that will run; set must be a regular executable file
  at config load and again at every mount, refusing by name with no
  `PATH` fallback. Threaded through the resolved config, the
  attempt mount, and doctor's probe, so doctor probes the binary
  attempts would run; doctor also prints the resolved path and a
  bounded `-V`, both streams (the tool's line is on stderr,
  libfuse's on stdout), as a name and never a gate. `mkfs.ext4` and
  fusermount stay the system's, and stale-mount recovery now needs
  fusermount alone, so a box whose fuse2fs has gone still detaches.
- `rs/farmd/build-fuse2fs.sh`, installed in `share/farmd/`: pinned
  version, URL, and mandatory sha256; an already-fetched tarball
  accepted and hashed the same; the developer signature optional,
  operator-supplied with its key (a script must not fetch its own
  trust root), verified over the uncompressed tar and required to
  be the pinned subkey, its absence stated rather than faked;
  headers from pkg-config, `FUSE3_PREFIX` (a devel extraction
  included, dangling `libfuse3.so` falling to the system soname),
  or `FUSE3_CFLAGS`/`FUSE3_LIBS`, else a named refusal with the
  remedy and no packages downloaded; `--enable-fuse2fs
  --without-libarchive`, libfuse 3 proved in `config.h` before
  building, only the libraries and `misc/fuse2fs` built, a versioned
  prefix (`~/.local/lib/farmd/fuse2fs-1.47.4/` by default) with a
  marker, an agreeing build left alone and a different one never
  overwritten, no root, and the config snippet printed.
- Unit tests for the pin (absolute, relative, missing, plain file,
  directory, misspelled key, discovery, no fallback with a `PATH`
  on offer, doctor's line and its failing `-V`), and
  `FARMD_TEST_FUSE2FS_PATH` in both governed suites, so the heavy
  proof exercises `fuse2fs_path` itself rather than a `PATH`
  arrangement.

**Heavy proof, measured on the affected host** (system fuse2fs
1.47.1, libfuse and fusermount3 3.10.2, `mkfs.ext4` the system's,
btrfs under the state directory, Podman 5.8.5; load average about
33-38 through the runs, so performance below is indicative, and no
farm leg, live service, or live config was touched):

- **Supply chain.** The 7337236-byte tarball, its 310-byte
  `.tar.sign`, and the developer key were fetched read-only from the
  URLs in the script. The tarball sha256 is exactly the pin, and
  the signature over the uncompressed tar is a good signature by
  subkey `2B69B954DBFE0879288137C9F2F95956950D81A3` of primary
  `3AB057B7E78D945C8C5591FBD36F769BC11804F0`, verified once
  independently and again by the recipe. Headers needed no root
  and no install: the runtime-matching fuse3-devel 3.10.2 package
  was downloaded from the box's own configured repositories
  (`rpm -K`: digests signatures OK) and extracted unprivileged; its
  dangling `libfuse3.so` fell to the system `libfuse3.so.3`, as the
  recipe intends. Configure prints three noisy
  `fuse3_CFLAGS: command not found`-shaped lines when those
  variables are preset and then finds fuse3 and `fuse.h`; the
  build, link, and every mount below are the evidence. One recipe
  bug was found by running it: upstream ships no top-level
  `COPYING` and no GPL text, so the prefix now carries `NOTICE`
  and `lib/uuid/COPYING` by name instead of a loop that silently
  installed one file of two. The prefix is
  `~/.local/lib/farmd/fuse2fs-1.47.4/`; `-V` says `fuse2fs 1.47.4`
  on FUSE library 3.10.2, dynamic needs are `libfuse3.so.3` and
  libc only, 1816648 bytes, built `-O2`. Its sha256 is a local
  marker, not a reproducible-build claim: a rebuild in a different
  scratch directory differed (debug paths), and the recipe leaves
  an agreeing prefix alone.
- **Doctor, both ways, on scratch configs.** With the pin: exit 0,
  `minimum image mounted, O_TRUNC probe passed`, and the resolved
  pinned path with its bounded `-V`. Without it: exit 1, PATH
  discovery naming system 1.47.1 and the verbatim stale-tail
  refusal (100000 written, 1000 after `O_TRUNC`, 100000 read
  back). The version gated neither.
- **Semantics matrix** on a 256 MiB image mounted exactly as farmd
  mounts (`rw,fakeroot`, then `allow_other` added for the bind),
  every row exact-content, not exit-code: identity (device
  changed, `statfs` FUSE `0x65735546`, statvfs 259979264 inside
  the declaration); the probe's `O_TRUNC` shape; `O_APPEND|O_TRUNC`
  then a real append; truncation to empty; `ftruncate` shrink and
  zero-filled grow; rename over; hardlink (one inode, write
  through); symlink; shared mmap read through a fresh descriptor
  and private mmap invisible; a tiny program compiled on the
  mount, executed, stripped in place (17488 to 15032 bytes),
  re-executed, and a `cat >` rewrite of a padded copy back to the
  exact stripped bytes; file and directory fsync, unmount, remount,
  contents exact. ENOSPC on a 32 MiB declaration: statvfs
  32496640, 24117248 bytes written, then errno 28 on that file and
  on a second, and truncating the big file freed space for a fresh
  4 MiB write — ext4 overhead inside the declaration, as designed.
  The container bind ran the pinned build image
  (`sha256:2bc8a4126f502efb942186d8bf98ca6ed8597d18a7b9566070ee11ae852cd4c6`)
  under governed-like flags (read-only root, all caps dropped, no
  new privileges, network none, CPU, memory and pids caps, bounded
  tmpfs, keep-id, `/work` read-write and `/checkout` read-only):
  FUSE `/work`, `O_APPEND|O_TRUNC` exact inside, checkout write
  errno 30, the mount-built binary executed, and a nested
  `unshare --user --map-root-user --mount` mounted its own 1 MiB
  tmpfs (by syscall; the image has no mount binary) and truncated
  exactly on `/work`.
- **Costs, measured and not tuned away.** The pinned daemon holds
  about 36 MiB RSS from mount (its 32 MB disk cache) against about
  2 MiB for 1.47.1, all inside the job root: the governor suite's
  growth test, 300 MiB of payload in a 384 MiB declaration, OOMed,
  and now grows 272 MiB — still past the 256 MiB floor, with the
  measured overhead named in the test. No host runtime reserve was
  invented here; declarations must carry the daemon, and that is
  in the guide and operations text. Performance, two rounds in
  reverse order at load average 36.9/32.8/38.2: 64 MiB random
  write-plus-fsync 8.55 s on the mount against 0.036 s on btrfs,
  first read 8.6 s against 0.075 s, 2000 4 KiB files created in
  3.7 s against 0.08 s, read 0.39 s against 0.04 s, deleted
  0.14 s against 0.037 s. A repeat sequential read is
  kernel-cached (0.033 s in the diagnostic), and 16 MiB against
  the system stack was 0.66 s write and 1.22 s first read against
  0.040 s and 0.006 s — the correct stack is much slower uncached
  than the lying one. `cache_size` was probed, not adopted: 256M
  was worse, 8M faster, and the option does not exist on the older
  stack farmd may still meet, so no mount option changed in this
  slice. A real build's wall time under the cap remains a per-box
  trial; correctness was this slice's acceptance.
- **Suites.** Clean offline Cargo environment, one target: the
  prep code compiled with no slips, formatting and clippy
  (`--all-targets -D warnings`) clean, and with
  `FARMD_TEST_FUSE2FS_PATH` at the pin and
  `FARMD_GOVERNOR_REQUIRED=1` the governor suite passed 8 of 8
  (real ENOSPC `24117248`, daemon in the storage leaf, successor
  claim), the containers suite 13 of 13 (real governed split
  Podman, payload OOM reported, ENOSPC in `/work`, frozen cancel),
  and the full farmd suite 143 tests, none skipped by the probe.
  Mounts, containers, targets, and probes were cleaned up; the
  per-box prefix and small logs remain.

What this does not claim: a farm leg or any live worker now uses
the pin (enrollment is a config decision on each box, doctor
first), POSIX beyond the matrix and the per-mount `O_TRUNC` probe,
build performance anyone would choose, other boxes or libfuse
versions, or clearance for suspect earlier builds.

# Acceptance Criteria

- Done here: every ext4-image mount proves it is a FUSE mount on a
  changed device, then size, then `O_TRUNC`, each under a bound, or
  refuses `disk-quota-unenforceable` by name (measured sizes for
  truncation, the device or `f_type` for identity), reported
  `could_not_run`; doctor mounts and probes a minimum image instead of
  resolving binaries; unit tests cover a correct directory, cleanup,
  the stale-tail readback, wrong content, a short readback, and the
  identity verdicts (same device, non-FUSE, FUSE and changed);
  governed tests skip by name where the probe refuses and run full
  where it passes.
- Done in the pinned slice: the mechanism is the pinned upstream
  fuse2fs above, built by the recipe with the developer signature
  verified, and, identity included (the quota demonstrably in
  force where the job writes, never an exit 0), it passed
  `O_TRUNC`, `O_APPEND|O_TRUNC`, `ftruncate`, rename over,
  hardlink, shared and private mmap with writeback read through a
  fresh descriptor, exec and strip, fsync and remount, ENOSPC at
  the declaration with truncation freeing space, and the container
  bind with a nested user namespace, with indicative performance
  measured against the underlying btrfs and the daemon's memory
  cost named — then both governed suites and the full farmd suite
  ran on the measured host instead of skipping. Still open here:
  enrolling a live box on the pin and a real farm leg's build time
  under it, neither run in this slice.
- Suspect governed builds are named by whoever relied on them and
  rebuilt or discarded; none is cleared by this probe.
