# gh-paced changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.0] - 2026-12-23

### Added

- `--json` stands before or after `status` and `classify`, and a failure of either prints one `gh-paced-error/v1` document on standard output with the words still on standard error. The reports themselves keep their established shapes exactly, because callers already read them, and a refusal a classification names stays in the report at status 0.
- `help status` and `help classify` print those pages.

### Changed

- Breaking, as a minor below 1.0: a command line that says two things refuses instead of doing half of it. The guides take no arguments, help and `--version` no longer print over an unknown argument, `status --help --all` and `classify --help -- ...` refuse, `status --all --account NAME` is a usage error even when the configuration is bad too, and an explicit empty `--admin-allow-file` refuses before gh starts instead of leaving the environment's or the default allowlist in force. A paced call still refuses `--json` before `--`, now by name and with the error document, since that call's standard output belongs to gh.
- Status names a failed account in JSON. One account used to answer `null` and `--all` used to drop the account, leaving an array that looked complete; the error document now stands where the failed account does, in account order, and the accounts that could be read aren't thrown away. Text no longer claims there's no account state when every account failed. The listing in front of the reports stops guessing too: a state directory that can't be listed is the one error at exit 78 instead of a complete-looking `[]`, a missing one still has no accounts and isn't created, an account with only a cooldown file appears with its pause, and a dangling symbolic link fails rather than reporting fresh full budgets. A value flag that doesn't belong to the command no longer spends the `--json` behind it, `--version` names itself in its document as `--help` does, and the help and guide say that an empty `$GH_PACED_ADMIN_ALLOW_FILE` counts as unset.

The classifier, the budgets, the content guard, the allowlist's matching, the audit log and the protocol flags are unchanged, and so is every exit status except state that status couldn't honestly report, which moves from 0 to 78. This is #3377 gh-paced-cli, the first gh-paced slice of the CLI cleanup: it covers gh-paced's own commands, while sampling gh's surface against the classifier and the guard remains its own work.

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
