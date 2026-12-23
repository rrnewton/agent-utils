# tick-hub changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.17.0] - 2026-12-23

### Added

- The readers answer `--json` with one versioned document (`list` and `state` in both editions, `plan` and `history` where they live), `userguide` is a command, and a refused line that asked for JSON answers one error document at exit 2 (#3385 tick-hub-cli).

### Changed

- Breaking, as a minor below 1.0: `tick`, the conversion commands, the catalog and the guides refuse `--json` by name (a tick streams its line protocol), help, `--version` and the hidden `--userguide` alias stand alone, and an empty path refuses instead of meaning a default state, run log or config (#3385 tick-hub-cli).

## [0.16.0] - 2026-12-20

### Added

- Catalog check `symlink-dir-sync` checks that every entry in `source_dir` exists in `target_dir` and flags dangling symlinks in `target_dir`, relaying `HEALTH:` and `ACTION: symlink-dir-sync` (or `NOTE:` with `severity: note`).

## [0.15.0] - 2026-12-20

### Added

- Catalog check `git-pack-count` counts `.git/objects/pack/*.pack` files across configured `repos` and/or `glob` paths, relaying `HEALTH:`, `NOTE:` above `warn_packs` (default 50), and `ERROR:` + `ACTION: git-pack-count` above `error_packs` (default 150).

## [0.14.0] - 2026-12-20

### Added

- Catalog check `git-submodule-pin` verifies that a submodule checkout's `HEAD` matches its superproject gitlink at `ref` (default `HEAD`), relaying `HEALTH:` and `ACTION: git-submodule-pin` on drift or missing checkout and exiting 75 (`NO_RESULT`) on non-gitlink paths.

## [0.13.0] - 2026-12-20

### Added

- Catalog check `status-file-stall` monitors status files from a JSON `manifest` and/or `glob` against `threshold_secs` (default 7200s), skipping terminal lines (`terminal_regex`) and busy-elsewhere lanes (`exempt_cmd`), and relaying `HEALTH:`, `NOTE:`, and `ACTION: lane-stalled`.

## [0.12.0] - 2026-12-20

### Added

- Catalog check `systemd-timer-health` checks matching systemd user timers for active status, recent successful service execution within `max_age_secs`, and existing `ExecStart=` binaries, relaying `HEALTH:`, `ERROR:`, and `ACTION: systemd-timer-health` (exit 75 on `systemctl` failure).

## [0.11.0] - 2026-12-20

### Added

- Catalog check `rust-toolchain-age` compares a pinned `rust-toolchain.toml` channel (exact stable version or dated nightly) against the stable release manifest, relaying `HEALTH:` and `ACTION: rust-toolchain-age` when lag exceeds `max_lag_days` (default 90) and exiting 75 (`NO_RESULT`) on unreadable or floating channels.

## [0.10.0] - 2026-12-20

### Added

- Catalog check `home-litter` scans top-level entries in `home` (default `~`) against an `allowlist` file and/or inline `allowed` names plus optional `dot_prefixes`, relaying `HEALTH:` and `ACTION: home-litter` and exiting 75 (`NO_RESULT`) on unreadable paths.

## [0.9.0] - 2026-12-20

### Added

- Catalog check `git-ref-sync` compares `local_ref` and `remote_ref` (with optional `fetch`, `max_behind`, `max_ahead`, and `max_lag_hours` promotion-lag threshold), relaying `HEALTH:` and `ACTION: git-ref-sync` and exiting 75 (`NO_RESULT`) on fetch or ref errors.

## [0.8.0] - 2026-12-20

### Added

- Catalog check `git-hooks-drift` hashes installed git hooks against a ref's tracked hook directory, relaying `HEALTH:` and `ACTION: git-hooks-drift` on missing or drifted hooks and exiting 75 (`NO_RESULT`) when baselines cannot be read.

## [0.7.0] - 2026-12-20

### Added

- Append-only JSONL run log (`--run-log FILE` / `TICK_HUB_RUN_LOG` on `tick`) and `tick-hub history [--run-log FILE] [--hours N] [--limit N] [--now EPOCH] [--json]` subcommand to inspect recent ticks.

## [0.6.0] - 2026-12-20

### Added

- Driver conflict detection on fired-state: `--driver NAME` (or `TICK_HUB_DRIVER`) records `__tick_hub_internal__.driver.<NAME>=<epoch>` on `--flush` and emits an `ERROR:` when a second driver touches the same fired-state within `--driver-window-secs` (default 7200s), pruning expired driver entries automatically.

## [0.5.0] - 2026-12-20

### Added

- Catalog check `disk-free` measures free bytes and percent on a configured path against `action_gb`, optional `pressure_gb`, `error_gb`, and optional `min_free_pct`, relaying `HEALTH:`, `ACTION: disk-pressure`, and `ERROR:` below the error floor.

## [0.4.0] - 2026-12-20

### Added

- Gates may set `relay: true` to speak the `HEALTH:`/`ACTION:`/`NOTE:`/`ERROR:` record protocol directly on stdout. Valid records are relayed verbatim under the reminder's header, non-protocol lines collapse into one `ERROR:` without consuming cadence, and `emit:` may be omitted.

## [0.3.5] - 2026-12-20

### Fixed

- An empty `checks:` section loads as no checks in both editions, so the setup template works as shipped and uncommenting an entry gives ordinary YAML. The strict disk checker also proves a headless top coordinator by harness identity, boot, start time, and lifecycle, and it judges each farmd image directory on its own mount.

## [0.3.4] - 2026-12-20

### Fixed

- Validation registers the checks and false health refuses.

## [0.3.3] - 2026-12-20

### Fixed

- Both editions mirror the catalog failure modes.

## [0.3.2] - 2026-12-20

### Fixed

- Catalog checks report could-not-check honestly instead of reading healthy.

## [0.3.1] - 2026-12-20

### Fixed

- Catalog command and setup packaging find the checks where an agent starts.

## [0.3.0] - 2026-12-20

### Added

- Common health checks by name (#3332 tick-hub-health-library). `checks:` expands seven proven host checkers in the loader, both editions identical, with could-not-check as NO_RESULT and the strict disk checker kept a reporter under its #3330 limits.

## [0.2.2] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).

## [0.2.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.2.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
