# dagrun changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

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

- Steps declare typed inputs/outputs; profiles learn sizes and intervals (#3114).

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
