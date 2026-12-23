# agent-scratch changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-22

### Added

- `--json` on every report, before or after the command, with an
  `agent-scratch-error/v1` document for refusals and usage errors and an
  `agent-scratch-install-plan/v1` document for the install plan, which
  used to accept the flag and print prose anyway. Rows keep their shape,
  an unclean reap stays rows at exit 1, `--format` and `--userguide`
  remain hidden aliases, and `release`/`reap` gain `--dry-run`. The human
  gate's prompt moves to stderr, so stdout is the document alone and a
  gated report may redirect it; a line that contradicts itself, the guide
  alias beside a command included, refuses at exit 2
  (#3366 agent-scratch-cli).

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
