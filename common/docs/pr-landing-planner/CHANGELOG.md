# pr-landing-planner changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.6.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0, and a fix for a regression 0.5.0 introduced: the Rust planner no longer treats a git subcommand as a program. Its spawn guessed a wrapped call's inner program from the wrapper's length, even though local calls never went through the network wrapper, so with any `--net-wrapper` configured an unwrapped `git rev-parse …` after a fetch looked for `rev-parse` on `PATH` — usually refusing, and otherwise rewriting the subcommand to whatever executable carried that name. `net()` is the one place that knows a host call carries a wrapper now, resolving the inner `gh` or `git` before it prepends one and resolving it when there's no wrapper too, while the spawn below it resolves only the first word it was handed. Local git therefore resolves `git` itself, with subcommands, wrapper arguments and everything after them verbatim, a wrapper argument that's literally `git` included. The priority command still knows its own composition, a network wrapper in front of a resolved `bash -c`, and the shell command inside it stays its author's. A missing `gh` at collection time stops a live run at exit 2 and names the program, in both editions; enrichment alone degrades to nothing if `gh` stops resolving after the list, and those aren't the same claim, whatever a shorter summary might suggest.
- Breaking, same terms: a bare explicit program names a file or refuses, and the bytes of a `PATH` entry survive. `$AGENT_UTILS_GH`'s first word, `--gh-cmd` in both editions, a bare `$GH_PACED_REAL_GH` in the Python resolver and the Python version stamp's `git` resolve to the canonical first executable in a nonempty entry, the stamp printing `unknown` when there's nothing to find rather than running a planted `./git`. Neither `--gh-cmd` flag splits its value, a name carrying a slash stands as spelled, and only the first word of a command is the program, so the `gh` inside `env FOO=1 gh`, a priority shell command or a caller's own wrapper still searches `PATH` on its own terms. Python had resolved its `--gh-cmd` and override inside the network call since 0.5.0, so what's new there is an earlier, cleaner refusal through the command type, an empty program included; wrkviz and dagrun's artifacts are where bare overrides genuinely stopped spawning bare names. The Rust planner keeps `OsString` through its spawn path, since 0.5.0's lossy conversion introduced a replacement-character decoy a bare spawn hadn't had, and a program under a non-UTF-8 directory runs again. This edition still reads no account or host at all, so a `gh-team` it finds validates `$GH_HOST` itself and a git credential helper sees the variables as spelled. Planner refusals reach the command line as exit 2, a priority wrapper or `bash` that won't resolve included, apart from the enrichment and retirement degradations above (#3381 gh-identity).

## [0.5.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: neither planner spawns a bare name through an empty `PATH` entry any more. The Rust planner's bare `gh` ran the working directory's `./gh` under `PATH=` or `PATH=:`, both editions ran `./git` that way, and a bare wrapper or `bash` had the same hole, so the programs the planners chose themselves resolve to the canonical first executable in a nonempty entry before the spawn — the gh or git standing behind a `--net-wrapper` included, since a wrapper handed a bare name would search `PATH` again on its own — and a name no nonempty entry holds refuses. A relative `PATH` entry changed meaning in the same round, and this entry didn't say so when it was written: resolution moved into the parent, so an entry now counts from the planner process's directory rather than from `--git-dir` for the calls that change directory, local git and the wrapped fetch with its wrapper program. An entry that used to find `git` beside the clone therefore finds whatever stands beside the process, or nothing. The Rust spawn also guessed a wrapped call's inner program from the wrapper's length, which broke ordinary local git whenever a wrapper was configured, and its lossy `PATH` conversion introduced a non-UTF-8 decoy; 0.6.0 fixes both. The command inside a priority shell stays its author's, as ever, and only the first word of an explicit command was ever the planner's to resolve. The Python resolver also stops giving three answers to one host: a trailing colon goes only when it's an empty port, so `x.example:8443:` is invalid on the configured Python resolver route — the Rust planner reads no host, and neither do the override, no-account, `--gh-cmd` or git-fetch routes — and a configured `$GH_PACED_REAL_GH` that hardlinks gh-paced or might wrap it refuses by name. Those refusals reach the command line as exit 2, where a consumer that collapses a failed collection isn't told them apart from any other collection failure (#3381 gh-identity).

## [0.4.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a hermetic delta review of 0.3.0 found the resolver's neighbouring readers still open, and this round closes them in the planner's copy. An invalid host such as `.`, `:443` or `github.com:443:443` refuses where it's read instead of normalizing into github.com or an accepted spelling, the don't-wrap scan reads a whole readable script, a hardlink counts as the file it is, a non-UTF-8 identity refuses while a non-UTF-8 path survives, and no candidate at all refuses rather than returning a bare `gh` that a spawn would read as `./gh`. Trimming is ASCII, `$AGENT_UTILS_GH` keeps an explicit empty argument and refuses an unbalanced quote as a `GhResolveError` where Python used to leak a `ValueError`, and `--net-wrapper` refuses an unbalanced quote by name. The git fetch keeps the ambient environment without the four token variables in both editions, because "git doesn't get gh's pairs" overstated a fetch that still inherited an ambient `GH_TOKEN`, and the guide now says that `--priority-cmd` runs through `bash -c`, so a `gh` inside it is its author's choice. The resolver loosened beside those refusals, admitting an exec past 64 KiB, a line continuation, `env -u` and `exec -a`, and its refusals reach the planner's command line as exit 2, where a consumer that collapses a failed collection isn't told them apart from any other collection failure (#3381 gh-identity).

## [0.3.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a configured `$GH_PACED_ACCOUNT` isn't dropped when gh-paced is missing. The Python planner accepts `gh` only when the first one in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1` contract — a shell shebang, that exact marker, gh-paced named in code and an exec line handing over the account and host — so a linked `gh-team` keeps working, while a plain binary, a stub, an unreadable file or a script whose whole body is a comment naming gh-paced refuses naming the account. Requiring the marker breaks a custom wrapper that doesn't have one, which is part of this break rather than a footnote: its owner either adds the marker and means it, or names the wrapper in `$AGENT_UTILS_GH`. One host rule covers every configured route, each nonempty `$GH_HOST` and `$GH_TEAM_HOST` normalized, a disagreement refusing and neither meaning github.com, and the command carries that identity in the environment the gh child gets, because a wrapper branch that read only the account ran a configured tenant's login name on github.com. A candidate comes back as the canonical absolute file the resolver judged, with empty `PATH` entries skipped rather than treated as the current directory, so `PATH=:/team/bin` can't approve the team wrapper and then run `./gh`. Choosing the real gh still asks the broader question, skipping any readable script naming gh-paced, since wrapping an unmarked wrapper is worse than skipping a comment. The refusal asks you to build or install gh-paced, put a wrapper like `gh-team` first as `gh`, add the marker to a wrapper that really meets the contract, or set `$AGENT_UTILS_GH`. That variable still wins outright, and without an account plain `gh` still answers for a tool installed alone, neither paced nor identity-proved. A setup that configured an account and quietly ran as whichever login was active will break until one of those remedies stands, which is the point. The Rust edition doesn't resolve — it runs `gh` from `PATH` by default, unless `--gh-cmd` names something else — so a `PATH` wrapper is still what covers it. The Python planner's gh sites share one helper that owns the prefix, `--net-wrapper` and the identity environment together, so the git fetch doesn't inherit gh's merged pairs, and `--gh-cmd` still bypasses the resolver completely, which the help and guide now say outright. The version moves in both editions to keep them agreeing (#3381 gh-identity).
- Breaking, same terms, and worth naming on its own: `pr_landing_planner.gh_resolve.resolve_gh()` returns a `GhCommand` rather than a `list[str]`. A caller that appended gh's arguments to the list now appends them to `command.argv` and spawns with `env=command.environment()`, since the identity environment lives beside the argv and dropping it is how a configured tenant ran on github.com (#3381 gh-identity).

## [0.2.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: The Python planner needs a GitHub account configured outright when gh-paced is available. `$GH_PACED_ACCOUNT` names the login and `$GH_HOST` the host it's stored for, github.com when unset, and both travel in the paced line. The resolver no longer asks gh for its active login, because whichever login happens to be active on a shared machine isn't a configuration — it may be a suspended bot — and it doesn't ask GitHub who the caller is either. An explicit `$AGENT_UTILS_GH` wrapper still wins, and plain `gh` on `PATH` still answers when gh-paced isn't there, whatever account stands in the environment — the gap 0.3.0 closes (#3381 gh-identity).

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
