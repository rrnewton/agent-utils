# gh-paced changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.3.0] - 2026-12-23

### Added

- `--hostname HOST` names the GitHub host the configured login is stored for, defaulting to `$GH_HOST` and then github.com. An empty flag refuses rather than meaning the default, and a scheme, path or userinfo isn't a hostname.

### Changed

- Breaking, as a minor below 1.0: the account isn't a budget label any more. Before a non-local call is admitted — before the rate-limit refresh, then, since that refresh is an API call too — gh-paced reads the configured account's stored token for the configured host from gh's local credential store with `--no-refresh`, and a missing login refuses at exit 78 instead of falling back to the active account or an ambient token. The child gets that credential and no other real one: every ambient token variable is removed, the stored token goes in the variable the host uses, and the other host family's variable holds a plainly fake placeholder, so a target gh infers can't reach a stored login nobody configured. Identity is never discovered from GitHub, no budget is charged for a refusal, and local calls still need no login.
- Breaking, same terms: a target gh-paced can read has to name the configured host. `$GH_REPO`, a `--repo` value, a `gh api` hostname or full URL, an attestation hostname and a git credential request naming another host all refuse at exit 64, as does an unrecognised `gh api` flag, since it may take the endpoint as its value. `auth status` and `auth token` are pinned to the configured host and account, because the bare status tests every host gh knows and the bare token prints whichever login is active. `auth login`, `logout`, `refresh` and `switch` now refuse on every route, aliases included, rather than only through `gh-team`, and `auth token` without `--no-refresh` is a paced WRITE, since gh may refresh it over the network.
- `gh-team` reads no credential now. It drops every ambient token variable and names the account and host outright, so the pacer's proof is the only one and a direct call means what a wrapped one does. That also fixes the Enterprise case, where the wrapper used to put the stored token in `GH_TOKEN`, the variable gh ignores for that host.

The shared resolver moves with it, in dagrun, the planner and wrkviz: an account has to be configured outright, with no active-login guess. This is #3381 gh-identity. The sanctioned account for this repository is the owner's own, `rrnewton`, because the shared bot is suspended; the proof can't say GitHub still accepts a login, and an extension that reads the credential store itself stays outside it.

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
