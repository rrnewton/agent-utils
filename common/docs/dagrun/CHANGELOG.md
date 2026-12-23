# dagrun changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.25.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: The Python github-artifacts backend needs a GitHub account configured outright when gh-paced is available. `$GH_PACED_ACCOUNT` names the login and `$GH_HOST` the host it's stored for, github.com when unset, and both travel in the paced line. The resolver no longer asks gh for its active login, because whichever login happens to be active on a shared machine isn't a configuration — it may be a suspended bot — and it doesn't ask GitHub who the caller is either. An explicit `$AGENT_UTILS_GH` wrapper still wins, and plain `gh` on `PATH` still answers when gh-paced isn't there (#3381 gh-identity).

## [0.24.3] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.2] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.1] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.0] - 2026-12-20

### Added

- `$DAGRUN_FAILED_FILE` receives the failed steps as JSON, with reasons, in both editions (#3244). Its object also names what never launched, aborted steps and runtime skips with their reasons, while no-result steps keep their own file, so a consumer can route reds from records rather than scraping a transcript.

## [0.23.0] - 2026-12-18

### Added

- Zero-test OOM raises are raise-only and honour the step factor (#2339, landing after #3150's 0.22.0). `--zero-test-memory-raises` gives a step proved killed at its own cap before one test an installed-cap floor of 1.5x that cap, bounded by the configured ceiling, without moving its baseline or lowering any other step; ancestor and unknown kills don't qualify. Rust callers see `zero_test_cap_floor` and `PeakObservation.oom_group_kills`. A cross scenario covers the wide kill in both editions.

## [0.22.0] - 2026-12-18

### Added

- Journal step ends say whether the hint derives its cap from a baseline rather than a hard cap, in both editions, and validate receipts carry peak, ceiling, baseline flag and memory events per step (#3150; this takes 0.22.0, before #2339).

## [0.21.2] - 2026-12-18

### Fixed

- The Python `cpu.stat` parser keeps the good lines around a malformed one, exactly as the Rust parser does, and every reserving cross case carries a scratch core ledger (#2394, #2516).

## [0.21.1] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).
## [0.21.0] - 2026-12-16

### Added

- Journal `step_end` records carry the applied memory ceiling and the kernel's
  memory counters beside the peak, in both editions. `memory_max_bytes` is the
  cgroupfs readback, never the requested cap, and it reads `"max"` only when no
  visible level bounds the step. The `memory_events_*` counters are the step's
  owned view, with measured zeros kept and unpublished counters absent. An
  unboxed or unreadable cgroup contributes none of these fields, so a missing
  measurement can't read as a comfortable one.

## [0.20.0] - 2026-12-16

### Changed

- Breaking: declared data is measured under one bounded, contained contract in
  both editions. Directory symlinks are never followed, escapes and the root
  itself drop out, an unreadable or over-cap tree drops whole, and hashing runs
  timed with a checked exit. The cell's JSON is now byte-identical across
  editions, and the loader refuses empty names and paths
  (#3114 distributed-dag-partitioning).

### Removed

- The unwired `learned_bytes` and `transfer_seconds` helpers. `DataItem` is
  exported beside its siblings in both editions.

## [0.19.0] - 2026-12-16

### Added

- Journal `step_end` records carry `memory_peak_bytes` when the kernel measured
  it, in both editions, and stay without it when unboxed
  (#3114 distributed-dag-partitioning).

### Changed

- Breaking: steps no longer inherit an ambient `DAGRUN_PROFILE_DIR`, because
  the store belongs to the outer run. A step that declares its own store in
  `env` still gets it.

## [0.18.0] - 2026-12-16

### Added

- Time-series traces carry cgroup memory beside CPU: `anon_bytes`, `shmem_bytes`
  and cache-inclusive `memory_current_bytes` close the fixed columns in both
  editions. Unmeasured cells stay blank, and an after-exit anon stays blank too,
  because a dead tree's residue isn't demand (#3114 distributed-dag-partitioning).

## [0.17.0] - 2026-12-16

### Added

- Steps declare typed `inputs` and `outputs`, and the runner measures outputs
  into the profile row's `data_outputs` cell. Inputs have no consumer yet, and
  nothing learns a size or prices a transfer (#3114 distributed-dag-partitioning).

## [0.16.0] - 2026-12-16

### Added

- Published artifacts can carry measured bytes for transfer pricing (#3114 distributed-dag-partitioning).

## [0.15.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.15.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
