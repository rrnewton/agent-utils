# agent-usage changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.3.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: an option the command doesn't read refuses the whole line instead of being ignored, because `poll --cached` polled, `daemon --provider agy` read every provider, and `daemon --detach --once` started a daemon that ran forever. Contradictions and unknown commands refuse the same way, before the environment is read, and a provider named twice in any order is read once rather than appended twice (#3407 agent-usage-cli).
- `--json` covers the unhappy path and the short answers: one `agent-usage-error/v1` document as the whole of stdout on failure, beside named documents for `path`, `version` or `--version`, a detached start and `daemon stop`, while the status, poll, history and pace shapes callers already read don't move. The start document waits until its child holds the lock and has written the pid it names, so a child that dies on a broken cache is an error rather than a pid for nothing, and the stop document says `signalled`, because SIGTERM sent is all it has proved. `daemon stop --dry-run` names which daemon would get SIGTERM and sends nothing.
- Every file `pace` is named has to be a readable regular file, so a directory can't pace an empty history and a FIFO can't hang the read; file names keep their exact bytes, a date or a zone offset that doesn't exist refuses, and 75 means only that a daemon is already running. A failed `--once` poll exits 70 for the cron job that watches nothing else, a huge `--interval` naps instead of wrapping round into a busy loop, and a crafted history at the bottom of the timestamp range saturates its age rather than panicking the report.

## [0.2.0] - 2026-12-20

### Added

- `agent-usage pace` subcommand (`--config`, `--lanes`, `--lines`, `--json`, `--now`, repeatable `--history`) for multi-bucket weekly quota pacing across Claude, Codex and Antigravity allowances.
- Pure pacing solver (`jog`) computing day-6 deadline rates (with day-7 spill and expected waste), next-agent bucket selection by work class and deficit, closed-form and cap-aware simulated no-gap ceilings, finish floor, capped lexicographically optimal jog profile (flow form cross-checked against Yao-Demers-Shenker), and per-bucket jog splits.
- Multi-host history merging per bucket (newest reading wins; stale hosts never hide fresh readings; stale-only buckets mark totals `partial`), 3-hour burn rate with a 30-minute minimum coverage floor, measured vs `ASSUMED` lane-rate basis reporting, and `PACE:` / `ACTION:` line output.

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
