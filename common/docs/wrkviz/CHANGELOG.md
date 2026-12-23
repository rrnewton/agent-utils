# wrkviz changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Pull metadata in both editions needs a GitHub account configured outright when gh-paced is available. `$GH_PACED_ACCOUNT` names the login and `$GH_HOST` the host it's stored for, github.com when unset, and both travel in the paced line. The resolver no longer asks gh for its active login, because whichever login happens to be active on a shared machine isn't a configuration — it may be a suspended bot — and it doesn't ask GitHub who the caller is either. An explicit `$AGENT_UTILS_GH` wrapper still wins, and plain `gh` on `PATH` still answers when gh-paced isn't there (#3381 gh-identity).

## [0.1.6] - 2026-12-17

### Fixed

- Responsiveness counts daemon notices under their new `[agentctl daemon]` opening and still counts historical `[agentctl watch-agents]` notices, in both editions (#3131 message-pacing).

## [0.1.5] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).

## [0.1.4] - 2026-12-15

### Fixed

- A Rust combined export stopped by SIGTERM or SIGINT removes its own render directory and exits with the signal's status, instead of leaving the cleanup to the next run (#2140 wrkviz-export-temp-dirs-leak).

## [0.1.3] - 2026-12-15

### Fixed

- Render leftovers are git-ignored before creation and GC-held, a symlink state root refuses, both editions share one exact pid grammar and failure semantics, and apparent bytes count only after proven removal (#2140 wrkviz-export-temp-dirs-leak).

## [0.1.2] - 2026-12-15

### Fixed

- Combined export renders under its output, sweeps dead owners' leftovers,
  and reports `temporary_bytes_reclaimed` (#2140 wrkviz-export-temp-dirs-leak).

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
