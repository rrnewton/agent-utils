# dirsize changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-22

### Added

- A usage error under `--json` prints one `dirsize-error/v1` document on
  stdout, with the words still on stderr, whether the parser refused the
  line or the scan did. The rows keep their exact shape and an incomplete
  scan stays rows at exit 1, while the guides, `--help` and `--version`
  stay text. The help now says what each exit status means, that there's
  no project to find, and that a guide name is a command only as the first
  word (#3368 dirsize-cli).

## [0.1.2] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
