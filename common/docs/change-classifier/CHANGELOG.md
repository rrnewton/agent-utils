# change-classifier changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-22

### Added

- `--json` is global, so it stands before or after the command, and `glob`
  and `check-vectors` answer it at the status their report earns:
  `change-classify-glob/v1` at 0 or 1, `change-classify-vectors-check/v1`
  with its failing cases at 1. Every exit-status-2 failure prints one
  `change-classify-error/v1` document on standard output with the words
  still on standard error, whether the parser refused the line or an input
  did. The classification and the unknown-node refusal keep their exact
  shapes (#3369 change-classify-cli).

### Changed

- Breaking, as a minor below 1.0: a `classify` line that says two things
  refuses at 2 before any file is read. `--head` or `--repo` without
  `--base` no longer drops the request beside `--paths`, and `-` beside
  other paths no longer classifies a path called `-` in place of standard
  input. Nobody in this repository spells either form, and the library,
  the golden vectors, every verdict and every exit status are unchanged.
  The help and guides also say what each status means and why there's no
  project to find, no dry run and no `adv` tier (#3369 change-classify-cli).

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
