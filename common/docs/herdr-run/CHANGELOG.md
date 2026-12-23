# herdr-run changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.5.0] - 2026-12-23

### Added

- `--json` is the whole of stdout when the wrapper fails too (#3387 herdr-run-cli). A bad command line, a refused run, a busy or unavailable pane, a configuration failure and a timeout each answer one `herdr-run-error/v1` document beside the same stderr words and exit code, with a timeout's partial streams and spool inside it instead of printed raw. Documents that already existed keep their exact shapes, text mode hasn't moved, and the top help now states the cooperative-rail boundary, the human-only policy file and the audit record.

## [0.4.2] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).

## [0.4.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.4.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
