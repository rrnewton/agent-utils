# agent-teams changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.1.1] - 2026-12-13

### Fixed

- A pump re-walk no longer mirror-posts a stored envelope (#863
  relay-mirror-rewalk, part (a)): only a direct accept that hands the
  message over in that walk posts the copy, so `known` and receipt
  answers settle without one and enabling mirror later never backfills
  what was already delivered. A crashed claim found with the deliverer
  answers `known`, not `accepted`.

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
