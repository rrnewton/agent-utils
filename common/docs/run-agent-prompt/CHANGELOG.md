# run-agent-prompt changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-23

### Added

- `--json` prints one `run-agent-prompt-answer/v1` document on stdout and
  nothing else: the winning answer verbatim, null when every harness
  failed, beside each attempt's harness, profile, status, exit, duration,
  model and effort (#3378 run-agent-prompt-cli). A refusal prints a
  `run-agent-prompt-error/v1` document with the words still on stderr.
  Text mode keeps the bare answer and the
  attempt-line shape a recovery caller scrapes, though a spawn error, a
  deadline skip and a failing log can each change a stderr line.

### Changed

- Breaking, as a minor below 1.0: the line is judged before the prompt is
  read or a harness starts, and the log file opens before stdin is
  consumed (a prompt file reads first), so a directory where the log
  belongs can't empty a stdin or lose an answer a harness already
  produced; a log write or close that fails mid-chain is named on
  stderr and the ending stands.
  Timeouts must be finite (`nan` disabled the deadline silently), an empty
  model, effort, command or path refuses instead of meaning the default, a
  command line that doesn't parse refuses by flag name, `--profile` needs
  `--profile-file`, `--only` refuses beside one, the config's keys are a
  closed set, a prompt that isn't UTF-8 refuses instead of raising, and
  the guides, `--help` and `--version` stand alone. Only a genuinely
  missing default config is an empty one, since a file behind an
  unsearchable directory used to read as missing and drop its pin, a
  spawn error keeps the model it would have run, whitespace isn't a
  profile value, and a log a crash left partial gets its newline back
  before the next run appends. Two profiles on one
  harness also get a fresh workspace each, as the guide always promised.

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
