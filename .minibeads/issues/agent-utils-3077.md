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
- Next slice: a mechanism is chosen by the ranking above — none is
  chosen yet — and, identity included (the quota demonstrably in
  force where the job writes, never an exit 0), passes `O_TRUNC`, `ftruncate`,
  rename over, hardlink, shared and private mmap with writeback read
  through a fresh descriptor, exec, fsync, a hard refusal at the
  declaration (ENOSPC, or an explicitly decided `EDQUOT`),
  and the container bind, with build performance measured against the
  underlying btrfs — then the full governed suite runs on the
  measured host instead of skipping.
- Suspect governed builds are named by whoever relied on them and
  rebuilt or discarded; none is cleared by this probe.
