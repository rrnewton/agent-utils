# local-ci-hub changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-16

### Added

- The Rust `transfer` module, which validates immutable content manifests
  and selects among an internal object store, a direct pull and private
  external staging with classification before availability (#3119
  store-transfer-routes). Internal-only content can't cross to an external
  route on a failure, approved content needs consent for the transfer in
  hand, and skipped refusals stay on the record. No connector, hasher or
  live route exists, and neither the CLI nor the Python surface moves.

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
