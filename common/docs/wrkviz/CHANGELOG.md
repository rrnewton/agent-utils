# wrkviz changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.8.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: wrkviz's Python production behaviour does change this round, and not only the version string. A planted `./git` in the working directory, behind `PATH=:<tools>`, ran for both calls of `python3 -m wrkviz --version` in 0.7.1, because the stamp spawned bare `"git"` while the guide and that entry said the other Python spawns in this area resolved the same way; the correction sits in the 0.7.1 entry that made the claim. Every Python spawn wrkviz makes itself now resolves its first word through the same nonempty-entry reading — the version stamp, the workspace initializers, the zstd decoder and the model backends, whose defaults are bare `codex`, `claude` and `muse` — and only the browser opener isn't wrkviz's to resolve, since the standard library's `webbrowser` picks that program from `$BROWSER` or its own search. An empty, relative or unset `PATH` therefore names a different program, or none, for the stamp, the initializers, the decoder and the backends alike, and that's the break rather than a footnote to it. The refusals keep the shape an absent program already had. A stamped commit still wins outright and a git no nonempty entry holds leaves `--version` printing `commit unknown` at exit 0; a missing workspace git refuses by name through `CodexWorkspaceError`, while an unresolvable hg or sl stays the ordinary Git-only case; nothing naming zstd is simply no decoder; and a backend that won't resolve raises the `OSError` every caller already wraps, with an empty command refusing instead of letting `Popen` trip over it. Only a backend's first word is wrkviz's to resolve, everything after it belongs to that program, and a slash name stands as spelled wherever a caller can supply one. Rust wrkviz didn't move with it, apart from the version string itself: its stamp is compiled in, but it still spawns bare `zstd`, `xdg-open` and `kill`, runs its backends and `git init` as spelled, and finds hg or sl with a `which` that reads an empty entry as the working directory, so the guides name that difference instead of letting one sentence cover both editions. This rides beside gh-paced 0.10.0, and the metadata and cache shapes didn't move (#3381 gh-identity).

## [0.7.1] - 2026-12-23

### Changed

- Nothing else about wrkviz moved in this round, apart from the version string itself: `--version` prints the new number, and saying the behaviour didn't change at all would except the one line every caller can see. This entry says so rather than dressing a comment up as a fix: the version takes a patch rather than the minor the other three tools take, because only the shared resolver comments and the tests beside them moved here. The ELF reading itself didn't get stronger. Only a header whose class, encoding, type and program-header table all agree skips the scan, and that skip is a heuristic rather than a proof the kernel could load the file. A crafted header satisfying every checked field — for example a foreign machine, a newline in the identification bytes, and one zeroed in-file program header — in front of a shell script skips the scan too; the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through `/bin/sh`, and the script runs under whatever account it names. It belongs with the hostile-configuration limits beside a pacer copy and a symlink alias, not with the accidental wrappers the scan stops. Both resolver mirrors now pin that limit in a test — a crafted header with a foreign machine and a newline in the identification bytes, in front of a script naming gh-paced, still answers as the real gh on a PATH candidate and a configured one alike — and breaking one checked field brought the file back into the scan in the probe behind it, so the accidental-wrapper protection is real. The guides also scope the transport sentence to what the code supports. Every Python *GitHub* transport judges its `GhCommand` again at the spawn seat, wrkviz's metadata transport among them, while other Python spawns in this area carry no `GhCommand` at all. This entry first added that those spawns resolved their programs through the same nonempty-entry reading, and a planted `./git` disproved it: the version stamp spawned bare `"git"` twice, so `python3 -m wrkviz --version` behind `PATH=:<tools>` ran the planted file for both calls, and the bare `git init`, `shutil.which` and the model-backend defaults didn't resolve that way either. Gh-paced's guide was more careful, so the two documents contradicted each other until 0.8.0 fixed the stamp and its neighbours rather than narrowing the sentence. The resolver's stale docstrings tell callers to ask `spawn_argv` first now, since appending to `argv` directly would skip that judgment. A refusal on the default route still records a per-pull fetch failure, keeps the successful records and exits 2 after the rebuild, and the metadata and cache shapes didn't move (#3381 gh-identity).

## [0.7.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: only a plausible ELF binary skips the real-gh scan, and Python's transport judges its command at the spawn as well as at construction. A CHANGES review of 0.6.0 deleted the shebang from a wrapper proving another account and walked past every route, because the scan asked whether a file was a readable `#!` script. The kernel isn't the only reader, though, since a Rust spawn retries a file with no exec format through `/bin/sh` even where Python's own spawn raises for one, so a mark, a blank line, a space or bare ELF magic still leaves a script the shell runs once gh-paced gets it. The resolver in both editions therefore skips only a plausible ELF header — class, encoding, type and program-header table agreeing, with the table inside the file — scans everything else readable whole for gh-paced, and counts a read that fails as wrapper-shaped, the first read included. A non-ELF binary that merely carries the word can be skipped or refused for that reach, while a copy of the pacer, a symlink alias and a name built from strings don't name it, a crafted plausible ELF header in front of a shell script skips the scan outright, and anyone who can configure the real gh can still configure anything. That polyglot ran the inner account on every route in this release without being named, and 0.7.1 states it and pins it in a test rather than strengthening a reading that can't keep the promise. At gh-paced's own door, a fixed location also has to be an executable file this user can run, so a clean file nobody can execute doesn't block the gh behind it. Construction alone wasn't the transport's guard beside that, since a command's `argv` is a list a caller can clear afterwards and a cleared one ran a planted `./api`, `api` having become the program behind the empty `PATH` entry. Every spawn of this Python GitHub transport judges the command again — "every Python spawn", as this entry first put it, was wider than the code, since the git backends, the priority command and backend processes carry no `GhCommand` at all — before its own arguments join the line, as Rust's spawn seat already did, so an empty command refuses there and a bare rewrite resolves from a nonempty entry or refuses. The process tests plant the decoy under the exact spelling each seam could run and read a marker or a record back, rather than re-deriving a path from the resolver's return value. A refusal on the default route still records a per-pull fetch failure, keeps the successful records and exits 2 after the rebuild. The metadata and cache shapes didn't move (#3381 gh-identity).

## [0.6.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a bare explicit program has to name a file in both editions, because the quickstart's own `AGENT_UTILS_GH=gh` spelling ran the working directory's `./gh` under `PATH=:/nope` through routes that spawned the argv directly. `$AGENT_UTILS_GH`'s first word resolves to the canonical first executable in a nonempty entry or refuses by name, in the Python resolver copies and Rust's mirror alike, and a bare `$GH_PACED_REAL_GH` resolves the same way before it's judged, so `GH_PACED_REAL_GH=gh` works through a resolver now where the word used to meet gh-paced's absolute-path refusal. A slash-carrying relative name still stands as spelled. Only the first word is the program, and everything after it stays verbatim, so the `gh` inside `env FOO=1 gh` or a caller's own wrapper still searches `PATH` on its own terms; a canonical target also changes `argv[0]`, which breaks an explicit wrapper that dispatches on its own name. An empty command refuses rather than letting `api` become the program, and Rust's spawn seat makes that check defensively beside the resolver. Python's `GhApiTransport(gh=...)` constructs the same command type, so `gh=[]`, `gh=""` and a missing bare name raise `GhResolveError` at construction instead of failing as a fetch later, and a string isn't split. Construction alone wasn't the guard in this release, though, since `argv` is a list a caller can clear afterwards and a cleared one ran a planted `./api`; 0.7.0 judges the command again at the spawn, as Rust's spawn seat already did. The real-gh scan here read only a readable `#!` script as well, so a shebangless wrapper passed both editions. That seam is Python's alone, which the guide now says plainly: Rust's `GhApiTransport` always resolves, both editions pin `--hostname github.com` in the api line they build, and a Rust caller's own transport builds its own line with no pin from wrkviz. Neither the explicit transport nor the override or no-account routes read a host, although the ambient variables still travel, so a wrapper named there can refuse an invalid one before the pin matters. A refusal on the default route records a per-pull fetch failure and keeps the successful records, then exits 2 after the rebuild if any pull failed. The metadata and cache shapes didn't move (#3381 gh-identity).

## [0.5.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: the shared resolver makes the same two judgments in both editions. Only the host rule is one gh-paced already made, whatever this entry first said: the hardlink and don't-wrap judgment below was the resolvers' and Rust wrkviz's alone in this release, since gh-paced itself compared canonical paths and its scripts didn't scan the file, so a direct or `gh-team` route accepted both until gh-paced 0.7.0. A trailing colon goes only when it's an empty port, so `x.example:8443:` is invalid on the configured resolver routes rather than coming back unnormalized — the override returns before the account or host are interpreted, the no-account route checks nothing, and an explicit transport reads no host, although the ambient variables still travel — and a configured `$GH_PACED_REAL_GH` meets the don't-wrap judgment a `PATH` candidate gets: a hardlink to gh-paced, or a script that might wrap it, refuses by name instead of being skipped for another file, because somebody named that one outright. A file that isn't there stands as spelled, so gh-paced's own missing-gh refusal still answers. Those refusals reach the command line as exit 2, where a consumer that collapses a failed metadata fetch isn't told them apart from any other fetch failure. The gh-paced guide's inventory names Python's `GhApiTransport(gh=...)` beside the explicit transport now, since that seam chooses a command instead of the resolver's choice while keeping the github.com pin in the line (#3381 gh-identity).

## [0.4.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a hermetic delta review of 0.3.0 found the resolver's neighbouring readers and the edition divergences beside them still open, in both editions. Rust's `argv` holds OS strings, because a judged candidate under a non-UTF-8 directory used to come back through a lossy display conversion as a replacement-character decoy. An invalid host such as `.`, `:443` or `github.com:443:443` refuses where it's read instead of normalizing into github.com, Rust stops dropping a non-UTF-8 account or host with `.ok()`, the don't-wrap scan reads a whole readable script, a hardlink counts as the file it is, and no candidate at all refuses rather than returning a bare `gh` that a spawn would read as `./gh`. The editions agree on ASCII trimming and case folding, `$AGENT_UTILS_GH` splitting, script lines and `env` options, and who can execute a candidate, and a copied Rust binary no longer prefers a surviving build checkout. The resolver loosened beside those refusals, admitting an exec past 64 KiB, a line continuation, `env -u` and `exec -a`, and its refusals reach the command line as exit 2, where a consumer that collapses a failed metadata fetch isn't told them apart from any other fetch failure. The guide also names the explicit transport as a seam the resolver never sees (#3381 gh-identity).

## [0.3.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: pull metadata pins `--hostname github.com` in its `gh api` line, in both editions, because that's the only host this module ever means: it validates an api.github.com URL and strips it to a path. A stray `$GH_HOST` therefore refuses in gh-paced instead of retargeting that path at another host, and a `Cookie` or `Host` header refuses beside `Authorization` (#3381 gh-identity).

- Breaking, same terms: a configured `$GH_PACED_ACCOUNT` isn't dropped when gh-paced is missing, in both editions. The resolver accepts `gh` only when the first one in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1` contract — a shell shebang, that exact marker, gh-paced named in code and an exec line handing over the account and host — so a linked `gh-team` keeps working, while a plain binary, a stub, an unreadable file or a script whose whole body is a comment naming gh-paced refuses naming the account. Requiring the marker breaks a custom wrapper that doesn't have one, which is part of this break rather than a footnote: its owner either adds the marker and means it, or names the wrapper in `$AGENT_UTILS_GH`. One host rule covers every configured route, each nonempty `$GH_HOST` and `$GH_TEAM_HOST` normalized, a disagreement refusing and neither meaning github.com, and the command carries that identity in the environment the gh child gets, because a wrapper branch that read only the account ran a configured tenant's login name on github.com. A candidate comes back as the canonical absolute file the resolver judged, with empty `PATH` entries skipped rather than treated as the current directory, so `PATH=:/team/bin` can't approve the team wrapper and then run `./gh`. Choosing the real gh still asks the broader question, skipping any readable script naming gh-paced, since wrapping an unmarked wrapper is worse than skipping a comment. The refusal asks you to build or install gh-paced, put a wrapper like `gh-team` first as `gh`, add the marker to a wrapper that really meets the contract, or set `$AGENT_UTILS_GH`. That variable still wins outright, and without an account plain `gh` still answers, neither paced nor identity-proved. A setup that configured an account and quietly ran as whichever login was active will break until one of those remedies stands, which is the point; the metadata and cache shapes didn't move, while the resolver now returns a command object carrying its environment and both editions spawn with it, which is what makes the github.com pin above refuse a configured tenant instead of answering there. The guide describes that resolver now, rather than the `gh` on PATH and that `gh`'s login (#3381 gh-identity).

- Breaking, same terms, and worth naming on its own: `wrkviz.gh_resolve.resolve_gh()` returns a `GhCommand` rather than a `list[str]`, and Rust's `resolve_gh()` returns its `GhCommand` rather than a `Vec<String>`. A caller that appended gh's arguments to the list now appends them to `command.argv` and spawns with the command's environment, since the identity lives beside the argv (#3381 gh-identity).

## [0.2.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Pull metadata in both editions needs a GitHub account configured outright when gh-paced is available. `$GH_PACED_ACCOUNT` names the login and `$GH_HOST` the host it's stored for, github.com when unset, and both travel in the paced line. The resolver no longer asks gh for its active login, because whichever login happens to be active on a shared machine isn't a configuration — it may be a suspended bot — and it doesn't ask GitHub who the caller is either. An explicit `$AGENT_UTILS_GH` wrapper still wins, and plain `gh` on `PATH` still answers when gh-paced isn't there, whatever account stands in the environment — the gap 0.3.0 closes (#3381 gh-identity).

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
