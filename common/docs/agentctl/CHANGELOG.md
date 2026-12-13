# agentctl changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.1] - 2026-12-13

### Fixed

- `restore --dry-run`, and so each registry of `restore-teams --dry-run`, no
  longer parks behind a running restore or waits out the Herdr interval
  (#2893 recovery-reconciler): it try-locks the restore lock and refuses by
  name while a restore holds it (a teams error row, the rest still running),
  and its readiness gate samples Herdr once without starting its unit: a
  down Herdr is not probed again for the headless viewers, which read
  `unproven` with the sampled detail, while planning against a live Herdr
  queries it more. A real restore still
  waits for the lock and replays the completed report, still waits for
  Herdr, and still starts its configured unit.

## [0.2.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
