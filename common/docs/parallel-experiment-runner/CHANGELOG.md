# parallel-experiment-runner changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.4.0] - 2026-12-22

### Added

- `--json` before or after `run` or `plan-round`, with one document on
  stdout and nothing else there. A plan prints
  `parallel-experiment-runner-plan-round/v1`, which it used to accept the
  flag for and then print prose, while a sweep keeps its exact keys and its
  progress, containment notices and scheduler lines move to stderr in that
  mode. Refusals, the parser's own usage errors and a containment failure
  included, print one `parallel-experiment-runner-error/v1` document with
  the words still on stderr. `userguide` is a command now; `--format` and
  `--userguide` stay hidden aliases (#3376 parallel-experiment-runner-cli).

### Changed

- Breaking, as a minor below 1.0: a line the runner can't honour refuses at
  exit 2 before anything is boxed. A size that doesn't parse used to read
  like an omitted cap, so `--memory bogus` ran uncapped, and a spec file
  dropped its caps the same way, since `"memory_bytes": "4G"`, a quoted
  number, an envelope that isn't a mapping and an unknown field name all
  read as no cap while `true` became one byte. Spec limits refuse by field
  name now, with an integral float still accepted and omitted or `null`
  still unset; a hit regex compiles up front, `--max-concurrency` takes at
  least 1, a malformed YAML spec and an empty `--spec ''` refuse, a detached
  report path that's already there refuses before boxing, `--spec` beside
  a workload after `--` refuses, and `--userguide` beside a command no
  longer prints the guide instead of running it. Exit codes otherwise
  keep their meanings, and text output hasn't moved
  (#3376 parallel-experiment-runner-cli).

## [0.3.2] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.3.1] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
