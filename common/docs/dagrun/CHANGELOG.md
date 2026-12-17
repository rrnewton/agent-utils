# dagrun changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.17.0] - 2026-12-16

### Added

- The journal's `step_end` carries the step's memory peak, applied ceiling, learned-cap flag, thread peak, and `memory.events` counters in both editions, with absent readings staying absent (#3150 dagrun-journal-memory-design). The Rust half hasn't run cargo yet.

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
