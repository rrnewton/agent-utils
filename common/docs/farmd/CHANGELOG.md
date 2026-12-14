# farmd changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.6.0] - 2026-12-14

### Changed

- **Breaking:** the HTCondor backend's `inventory` is required
  non-empty, with no discovery opt-out. A config that relied on an
  empty or absent list now refuses by name at load
  (`bad-config: inventory is empty`) for every backend-config verb,
  `health` included (the wrapper and `attrs` load a worker config,
  not this one); the submit requirement, ad filter, and worker claims no
  longer have an empty-list branch.
- A listed node whose collector ads do not all parse to one `Name`
  root (more than one root, or any missing or malformed `Name`) is
  dropped from the worker view and named in `queue`'s new
  always-present `ambiguous_nodes`, names only, instead of the
  largest ad winning. Ambiguity is never an error and never blocks a
  submit: while any listed node is ambiguous the static fit refusal
  is suspended outright, since the survivors alone cannot establish
  that nothing fits — so a job that fits nowhere queues, still
  bounded by the inventory requirement, instead of refusing by name.
  Health counts drop the node without naming it. Collector
  identity is self-asserted on the pinned HTCondor, so this is a
  filter, not authentication (HTCONDOR.md gap 6).
- The front door matches the measured proof: top help, the embedded
  quickstart and user guide, crate docs, and the farmd documents name
  the bounded 0.2.0 second-machine trial and its departures, a passive
  0.2.0 install with 38 jobs as reported and its breakdown
  unreconciled, one real validation step and the 182-job stress run,
  HTCondor's shipped demo versus scratch loopback runs, health as
  tests-only, the bundle cache without a speedup claim, save-by-tag
  image seeding, Rust 1.85 install guidance, and which forwarded
  socket a tunnel operator must unlink. That text changes no
  behaviour, wire, or state, and the 0.2.0 evidence was not rerun; it
  rides 0.6.0 rather than claiming the text-only 0.5.2 its source
  branch used, because 0.5.2 here is the exiting-window fix.
- OPERATIONS.md is the standing deployment runbook for the reference
  transport: systemd user units and linger, enrollment tokens, image
  seeding where an archive changes the manifest digest, whole-farm
  upgrade and rollback with no migration, the health poll and a named
  watcher, logs, disk quotas and the unwired image GC, failure
  recovery, and a passive-worker acceptance checklist. Documentation
  only, and unrun as written: no box has been stood up by it, so it
  claims no standing deployment, watcher, upgrade, or rejoin.

## [0.5.2] - 2026-12-14

### Fixed

- HTCondor reconcile no longer wedges on a poll in a start's ~2 s
  exiting window (running, `NumJobStarts` already incremented,
  `ExitCode` set -- the same ad a live next start presents). A
  running poll may open a phantom generation for the exiting box;
  the first ended-state poll (idle, held, removed, completed) now
  rolls attempts past the authoritative ended count back, and a
  record already wedged by the old mapping reopens on the real
  start instead of failing every later save.

## [0.5.1] - 2026-12-13

### Fixed

- HTCondor `NumJobStarts` counts ended starts, not the live generation:
  the fail-closed wrapper now derives the generation as the proven prior
  count plus one, so zero runs the first start while a missing, malformed,
  duplicate, or oversize `.job.ad` count (and a start past `max_attempts`)
  still runs nothing. The coordinator maps running/suspended to the live
  generation, ended states to the counted one, and output transfer never
  guesses upwards, keeping attempts monotonic.

## [0.5.0] - 2026-12-13

### Added

- Setup timings in every terminal reason whose input setup ran
  (`setup cache=... bytes=... fetch/hash/clone/checkout/verify` in ms, a
  bounded string suffix, no wire or record change) and an opt-in,
  default-off pull-worker bundle cache (`bundle_cache_bytes`, at most
  `disk_bytes`): `state_dir/bundles/<sha256>`, single-flight fetch,
  whole-file rehash on every hit, corrupt entries refetched, quota- and
  entry-bounded eviction skipping pinned entries, bypass to the attempt
  file, governed retention reserving the quota, and a doctor line.
  Plaintext bundles persist until evicted or purged; no checkout cache,
  no cache advertisement, no HTCondor or untrusted-tier cache. Guide
  names the timing leak and the same-uid limits.

## [0.4.0] - 2026-12-13

### Added

- Governed Podman `network: "none"` profiles: `--cgroups=split` inside
  the job cgroup (runtime, payload, and storage under the declaration,
  payload memory minus a 128 MiB runtime reserve, ext4-image `/work`,
  read-only in-box cgroup), both-custody cancel and successor reaping by
  recorded ID or name, and doctor split/reserve lines. Docker,
  `oci-runner`, `egress`/`host`, a `CONTAINER_HOST` service, and a Podman
  without split refuse by name. Gaps in USER_GUIDE.md.

## [0.3.0] - 2026-12-13

### Added

- `farmd health`: one bounded, read-only `farmd/health/v1` JSON snapshot
  for a tray poll on either backend (exit 0 ok, 2 degraded, 3 unavailable,
  1 usage), with named problems, a tray derivation, and the local governor
  from `--config` even while the server is down. The reference verb skips
  sweep and retention and counts expired leases at their effective state;
  HTCondor reads records as last reconciled plus one deadline-bounded
  `condor_status`. No doctor, probe, image presence, or mutating action.

## [0.2.0] - 2026-12-13

### Added

- HTCondor behind the one scheduler trait and client CLI
  (`--backend-config`), the execute-side profile wrapper, one-upload
  quarantine into a whole-object CAS, a loopback IDTOKENS demo with one
  real container job, and `install.sh`. Gaps in HTCONDOR.md.
- Have/want bundle upload on the reference wire: a stored SHA-256
  bundle the submitter already owns is not sent again (the server
  re-proves the hash; missing or corrupt falls back to full bytes).
  Bundled `container-demo.sh` and `bundle-demo.sh`, installed beside
  `demo.sh`.
- `farmd --version` names the source commit (and a dirty tracked tree)
  when the build named one; `install.sh` pins its target directory and
  host triple, installs the docs and license beside the demos, and
  keeps one `farmd.prev`; `demo.sh` refuses a reused directory and
  prints the worker split without guaranteeing it.

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
