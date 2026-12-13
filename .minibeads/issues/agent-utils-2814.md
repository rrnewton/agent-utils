---
title: 'wrkslots-image-reservations: disk reservations as real images or subvolumes with quotas, per lane and per run'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-05T02:45:00-05:00
updated_at: 2026-12-05T04:30:00-05:00
---

# Description

Disk admission today is a declaration plus a poller: a lane declares bytes before a run, a check line confirms the declaration fits, and a wrapper polls free space and kills the run below a floor. Nothing caps writes at the source. A booking is a self-declared number with no enforcement behind it, a polling wrapper sees free-space readings that lag seconds behind writes on a loop-mounted btrfs image, and a child that leaves the wrapper's process group is not stopped at all. Growth is measured by walking directory trees.

The storage substrates wrkslots already has are bounds, not reservations. Per-slot images are sparse ext4 files whose apparent size is an upper bound (`py/wrkslots/slotimage.py:29`), mounted with discard so deleted blocks return to the host. The project worktrees image is one sparse btrfs image with a per-slot qgroup limit applied at creation (`py/wrkslots/worktreesimage.py:884`), mounted without `nodiscard` so guest frees punch holes back into the host file; its quota mode, read from the superblock, is full qgroups, and its configured ceilings sum past any host budget. Chunked `fallocate` under a sparse device does not hold a reservation either: a byte count is not a position, guest frees punch below any admitted sum, and a host-full write can fail as an I/O error across the whole image. Where many lanes nest worktrees under one shared host slot, that slot as a whole carries one 256 GiB qgroup but there is no per-lane bound, and leaks surface only as host free space falling. A deployed older tool additionally still prunes registrations repo-wide on validate removal; current main replaced that with exact per-checkout retirement (`py/wrkslots/cli.py:74097`) and a unit-proof teardown (`py/wrkslots/cli.py:113519`), so deploying current main is part of this work.

Evidence from both teams sharing one host: a scheduled nightly drew host disk at up to 4e9 bytes per minute with no booking; a validation teardown removed its checkout about 22 minutes after the run finished (a process census) and left the per-run cargo home, artifacts folder and warm target behind; one team's registry showed 178 slots with missing or inconsistent storage at a heartbeat. The owner request (2026-12-05): make the nested worktree images and wrkslots actually work, with disk reservations as actual image files or subvolumes; sharing is the tricky part.

# Design

A **disk reservation** is a wrkslots-owned storage object in a **new project image that is itself bounded**: the guest device size equals the project budget N, `[0, N)` is fully allocated before formatting, the image mounts `nodiscard` with discard disabled at the loop queue, quotas are simple quotas enabled at creation, and trim refuses except inside a shrink. Full allocation covers data extents; host metadata conversion, host snapshots, FITRIM and mkfs discard are named residuals with named fixes (loop-queue discard disable re-applied by every ensure, `mkfs.btrfs -K`, no host snapshot over the image). The live full-qgroup image is never flipped; it drains and retires. Initial N is owner-set and trial-sized (one or two lanes); image creation is booked like any run; the image grows in steps as the old image drains.

- **Two images side by side.** A new non-ignorable `reservation_image:` config key (no version bump; one exclusion mechanism) names the second image at its own mount root, mounted by the config-load ensure before its binds. Bind records are per-image. A slot's image is identified by its mount-table entry (filesystem major:minor plus mount root plus inode 256, topmost mount, backing-file check), never by `st_dev`, which differs per subvolume. Launches refuse unless that identity matches, so an unmounted image cannot turn a slot path into an unbounded host directory. With the key absent, behaviour is exactly today's.
- **Lane slots** are top-level subvolumes in the new image, one reservation each; a lane's secondary trees are plain directories inside its slot. There are no sub-slots: nested subvolumes escape a parent quota, so the bound is a level-1 qgroup per reservation where measurement proves auto-inherit under simple quotas, else a level-0 limit plus refusal of unexpected subvolumes (inventory from sysfs qgroups, unprivileged). Eden `buck-out` redirections must land inside the owner's bound under the same rule.
- **Admission** is serialized by one dedicated lock taken on create, raise and grow. The reservation sidecar is written atomically before the subvolume exists and removed only when its qgroup has disappeared from, or reads zero in, sysfs, so deleting and stale qgroups count until returned. The sum counts live reservations, unnamed qgroups (including the image's top-level tree) at max(referenced, limit), and a fixed reserve fraction for metadata and block-group pinning; admission also refuses unless the image file's allocated blocks cover N. Sizes come from measured qgroup peaks (qgroups count compressed bytes); exhaustion reports EDQUOT at a qgroup limit and ENOSPC on a full image, and classifiers match both.
- **Run reservations** are top-level subvolumes for validation and scheduled runs, containing everything the run writes (checkout, targets, per-run cargo home, temp, artifacts; surviving outputs move to a bounded artifacts reservation, admitted before the copy). Gate runs build in the lane's slot and charge its quota, with a headroom preflight; snapshot gate runs are deferred.
- **Teardown** reuses the unit-proof shape, extended to reservation lane slots: owner precondition first (released or proven dead, heartbeat TTL, generation match, unpushed/dirty rules — before any kill, since the slot slice holds a live agent); run/finish record first; fence; cgroup proof from a **write-ahead launch record** (one generation-bound file per slot incarnation, random incarnation id shared with the sidecar; written in `wrkslots run` after placement is computed and before any scope join, under a flock that fences appends against removal; every recorded slice absent or empty after `cgroup.kill`); one non-lazy unmount; one subvolume delete with a durable `subvolume-deleted` journal phase (recovery skips the proof only on that phase confirmed by subvolume-id lookup); exact registration retirement; journal commit, then sidecar, then launch record last. Validate and old-image removals stay exactly as today. A repo-wide `git worktree prune` is never a teardown step, and `git gc` on the shared repository is configured never to prune worktrees. No process census runs on reservation paths.
- **Sharing.** Shared caches live in their own quota'd subvolumes bound into slots and runs: cargo registry/git read-write with cargo's own cache GC first and a private fallback on quota exhaustion; rustup toolchains and Playwright browsers read-only versioned binds; npm cache bounded the same way. Warm target bases are deferred until per-lane slots run. The shared Git object store stays in the primary checkout under a finisher gc policy and doctor reporting. A writers-outside-reservations table (old image, slot-state home layers, test temp, primary-checkout tool builds, unboxed service state, caches, session stores, Eden client state, the neighbouring team's writers) states for each row whether it is bounded, measured-and-reported, or carried by the floor monitor, and in which milestone it closes; floor protection retires only when the table empties.
- **Host accounting replaces the check line.** The image sizes are the ledger: admission sums are computed from sysfs qgroups and sidecars, status reports them without root, and two teams on one host share one owner-set budget table read only at create/raise/grow time. Neither team reads the other's state. No per-run declarations, freshness windows or polling remain once a run kind is reservation-backed.
- **Migration drains, never moves.** New lanes get per-lane slots in the new image; active lanes finish in the shared host slot; done and orphan trees retire rescue-first through #2790/#2803 routes. An exceptional move detaches first, inventories ignored files and nested registrations, rescues, rebinds the harness session, and retires the old tree by literal-path worktree removal.
- **Privilege and persisted state.** Root stays inside wrkslots' existing privileged path, invoked only by coordinator- or finisher-run wrkslots commands; there is no standing privileged daemon and no request queue (a slot box cannot write the control directory anyway). Status reads sysfs and sidecars without root. ACTIVE records gain no fields; reservation state is a versioned sidecar per reservation in its own control directory (schema `wrkslots-reservation/v1`), raise history lives in the sidecar never in EVENTS, and new control-directory names avoid the prefixes older readers parse. Rust write paths are deferred; the Rust run verbs refuse reservation slots until they write and check the launch record the same way.

Milestones, in order: M-1 deploy current main's wrkslots to the harness (closing the deployed repo-wide-prune hazard; the full-checkout shape books its suite-tool rebuilds); M0 measurements and substrate proofs under an explicit owner root word (quota accounting and inline-data charging, nested-subvolume branch decision, host-full data and metadata error modes, EDQUOT/ENOSPC behaviour, qgroup peaks, reserve sizing); M1 first real bound (the new image; coordinator-issued create and remove of per-lane slots; admission lock and sidecars; one non-ignorable config key deployed build-before-key; status from sysfs plus writers-outside reporting; one sanctioned hook observation before the first real lane); M1b gate interaction (headroom preflight, trim refusal, qgroup-referenced ledger reporting); M2 run reservations, reap-strays closure and the Eden backing reservation; M3 writers-outside closure; M4 retire booking and wrappers for reservation-backed work; M5 shared-host-slot drain and old-image retirement; M6 warm bases, snapshot gates, shrink and reclaim policy, ext4 parity, Rust write paths. Each milestone states what it retires, deterministic hot-host-safe tests, and its cold disk cost in the design note.

# Acceptance Criteria

- A throwaway-image test creates reservations to the project budget and shows the next create refused by name, then admitted after a teardown frees budget; the image file's allocated blocks cover N throughout, including after a FITRIM attempt and an unmount/ensure cycle.
- A test writes past a slot quota and shows EDQUOT inside the reservation (ENOSPC on a full image) with host allocation unchanged and a concurrent lane unaffected; admission refuses when allocated blocks fall below N.
- A lane slot that was started then stopped removes cleanly and the next create is admitted; a missing or earlier-incarnation launch record refuses; a live lane refuses removal and nothing is killed; a validation unit-proof removal gives the same result with and without `reservation_image:` set; an agent slot not on the reservation image refuses `slot-not-unit-proof-placed`.
- Concurrency and crash tests: two concurrent launches from different enclosing slices are both recorded; append-then-fence-then-launch fails or refuses; a crash between fence and proof re-proves on recovery; recovery after the delete but before its journal phase completes as done; an already-attached loop device is reused once, two attachments refuse, and an attachment mounted elsewhere refuses.
- A gate run that exhausts its lane quota fails naming the reservation and the EDQUOT/ENOSPC cause, and its ledger row records end-of-run qgroup referenced plus limit.
- A drain rehearsal on a synthetic host slot (dirty, orphan, idle and active trees) loses no work: rescue refs read back, registrations outside retired trees byte-identical, worktrees removed by literal path only.
- A shared-cache quota test shows the private fallback succeeding; a read-only bind write attempt fails; status reports every writers-outside row's bytes.
- An old-reader fixture refuses a config carrying `reservation_image:` naming the key, reads registry state with reservation sidecars present, and behaves exactly as today with the key absent; both editions round-trip the sidecar with parity tests.
- With the booking and wrapper machinery absent from the run path, a lane build, a gate, a validation run and a scheduled-shaped run each run reservation-backed, and an over-quota run fails inside its reservation while neighbours proceed.
- Each new test is shown red on main first.

# Notes

Owner-requested 2026-12-05. Design iterated through seven cold-review rounds (rev 7): the design note covers the budget-sized fully allocated image and its residuals, two-images operation, serialized admission accounting, the write-ahead launch-record proof, the writers-outside closure table, the teardown-versus-hook operation table with verdicts judged only from recorded denials (the owner ask is one sanctioned observation of the hook's verdict on the production removal argv, before the first real lane), privilege boundaries, and the remaining open questions. M1 is reviewed ready; implementation follows an approved slice plan (M0 proofs under an owner root word, then M1 slices in landing order, build deployed before the config key). Related: #2790 (shared nested host slot owner; drain precondition), #2497 (validate cleanup lock churn; its S1 reap-strays prune removal and lock work are consumed here), #1578 (nested-worktree guard), #1293 (TTL teardown), #1204/#1567 (Eden in the image), #2392 (validate unit proof, closed), #1829 (cgroup liveness), #2718/#2757 (nested scan refusals; removal rules still bind), #2459/#2219 (CPU-time budgets). Both teams sharing the host consume this; the neighbouring team's evidence (statfs lag, census-delayed teardown, unbooked nightly draw, inconsistent-slot counts) is folded into the design.

S1 replay note (2026-12-12, [muse]): the unlanded S1 reference was adapted to current
establish/read-only and host-mount-table code. Config shape settled as `{path, size_bytes,
default_lane_bytes, metadata_reserve_bytes, machines?}` — lane/reserve required even though S1
creates no lane, so an uncapped lane is never representable and no key needs rework at S2; no
fs/mount/quota/layout choice. M0 folds in S1: simple quotas only with no fallback, level-0 named
for lanes, discard-capable queue or superblock refusal, and LOOP_CTL_REMOVE after detach because
discard_max_bytes=0 is one-way. Extent attestation (FIEMAP gaps/flags plus NOCOW), admission
arithmetic including stale-zero qgroups and unexpected subvolumes, image creation, and the
explicit-root throwaway proof are S2; lane lifecycle and launch records are later. Rust validates
and renders the key and refuses every mutating/shell/image/removal verb project-wide while
configured or recorded. No config key is deployed anywhere and S1 alone must not be deployed with
one.

M0 record (2026-12-12, [muse]; the disposable-image report and raw evidence are kept with the
lane's scratch, summarized here so the landing record stands alone): substrate GO on one fully
allocated btrfs image, with four conditions. (1) Simple quotas, level-0 limits, and
unexpected-subvolume refusal: a nested subvolume escapes its parent's quota completely
(detection, not prevention), snapshot subvolumes arrive unlimited, the owner pays for shared
extents, over-quota is EDQUOT at write and at file creation, metadata is charged, and statvfs
inside a lane reports the whole image. (2) A reserve floor in bytes: a fraction alone is
disproven, because pinned metadata block groups are charged to nobody and chunk granularity,
not a percentage of a tiny trial image, is the exposure; FIEMAP coverage plus flags and NOCOW
is the attestation shape, and a quota is a ceiling, not a physical reservation, so only the
admission sum plus reserve keeps neighbours writable. (3) Delete teardown as a pending sidecar,
not a synchronous wait: return lag was the commit interval unsynced, and a stale qgroup at zero
counts zero while one above zero counts and pauses. (4) Loop detach must also remove the device:
discard_max_bytes=0 blocked FITRIM even after a discard remount, survived detach and rebind,
and could not be raised again, while LOOP_CTL_REMOVE on the unbound device succeeded. Also
measured: a second plain attach and a foreign mount of the same loop both succeed, so the census
is load-bearing; identity was verified by kernel backing device and inode, never the rendered
path. Unproven still: level-1 enforcement, metadata-full ENOSPC, compression charging in this
shape, box-namespace identity, reserve at trial size, and host-full error modes; reserve at
trial size and the sync question belong in the S2 throwaway proof before a real lane.

S1 cold-review fold ([muse]): standing mounts re-prove simple quotas at ensure and launch;
loop identity is LOOP_GET_STATUS64 in the root helper (verify-loop / detach-remove-loop, image
owned by the invoking user, no offset/size-limit/read-only), a plain --find plus second census
replaces --nooverlap so cleanup owns only its own device, and removal failure surfaces;
non-regular or misshapen bind records refuse in both editions, targets are contained to slot
roots and checked by target; coordinator box working directories inside a recorded slot take
the launch check.

S2 substrate replay (2026-12-13, [muse]): the unlanded S2 dirty delta was replayed alone onto
current main (the old S1 commits were not carried), keeping the landed stacked-mount logic.
It ships attestation (st_blocks plus FIEMAP plus NOCOW), image create/status, sidecars, sysfs
admission arithmetic and the Rust sidecar fence, with the audit's four fixes: O_NONBLOCK for a
FIFO image, sidecar or admission lock (regularity checked), one proven mount entry for writers
and a named stack in status, timezone.utc for the 3.10 target, and st_blocks actually run.
Explicitly substrate, proof pending, key still undeployable: no sudo/root throwaway proof was
run, admission has no lane caller yet, and grow, qgroup-limit application, two-edition sidecar
parity and writers-outside reporting remain later work.
The throwaway proof must also confirm a real empty nested subvolume's referenced bytes: one
reading 0 is stale-zero at zero, not a pause (detection, not prevention).
