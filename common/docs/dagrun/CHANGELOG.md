# dagrun changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.33.1] - 2026-12-23

### Changed

- A patch, because dagrun's production behaviour didn't move this round apart from the guide it embeds and a shared shipped test. The tool-versions check excludes documents and tests, so no bump was forced, but a patch carries the corrected embedded guide rather than leaving the new text under the old number, and editions agree on it. The guide's inventory needed the corrections. Rust `perf` and `wprof` aren't as spelled, since dagrun canonicalizes both the slash and the `PATH` forms before their preflights, so a shimmed `perf` loses its name there too, while `b3sum` really is bare and `sudo` stays a bare prefix. Python splits the other way, returning `shutil.which` as spelled for a bare name and a resolved path for a slash one. “As spelled” carries pathlib's small print beside that: the anchored answer drops a leading `./` and duplicate slashes, and the parent's directory is the kernel's physical directory, so a process that arrived through a symlinked cwd anchors to the target, although nothing about the file or its basename moves and `..` really is kept. The cross-tool sentences also stop compressing two resolvers into one list. Rust dagrun's sync resolver canonicalizes its `git`, `gh` and `unzip`, and the Rust planner's host resolver canonicalizes its `gh`, `git`, wrapper and `bash`; `unzip` belongs to dagrun alone, and a reader choosing a planner wrapper shim needs the other half. A shipped test in the shared resolver suite covers what the guide already promised there: a symlink loop yields in one node, in two and as the entry itself, for the spelled reading and a GitHub command's canonical one, and `..` stays in the answer for the kernel to walk, which `linkdir/../tools` proves by refusing where folding by hand would have found a planted copy. Dagrun's run exit didn't move, the corrections sit in the 0.33.0 entry, and this rides beside gh-paced 0.12.0 (#3381 gh-identity).

Corrections from the CHANGES review of gh-paced 0.12.0, kept here because this entry carries the same condensed sentence. “A leading `./` and duplicate slashes drop” was wrong at both edges where dagrun's guide states the rule exactly, since pathlib drops any `.` component and collapses repeated slashes apart from exactly two at the front of an absolute entry. Nothing in that round touches dagrun's code, embedded guide or tests, so this correction doesn't earn a version of its own.

## [0.33.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Python dagrun's generic resolver keeps a `PATH` entry's file as spelled, so a dispatching shim now runs the named tool for both version stamps, `_git_sha` and the sync backend's git instead of running under the shim's own name. That's a user-visible behaviour change rather than an invisible fix, and it's why this takes a minor: anyone who adapted to the canonical `argv[0]` those seats used in 0.31.0 and 0.32.0 — a shim that learned to dispatch on its canonical name, say — breaks when `git` arrives as `git` again, even though ordinary shim directories work the way they did before the resolver reached these spawns. A relative entry is anchored to the parent's directory without resolving symlinks or folding `..` away, because returning `tools/git` raw would let the child's directory choose again, and an explicit `.`, slash names, space names and the first executable winning all kept their answers. Only the gh-judgment seats ask for the canonical file explicitly now — a `GhCommand` at construction and at the spawn, `$AGENT_UTILS_GH`, a configured or discovered real gh, gh-paced, and the wrapper or plain gh — since the spawn there has to run the file that was judged. Rust dagrun's sync resolver still canonicalizes, so its `git`, `gh` and `unzip` still lose a shim's name and nobody should say the shim fix covers every spawn; Rust production behaviour didn't move this round apart from the version string and the guide it embeds, and its perf-row git still spawns bare. The shebangless-first limit stays a limit in Python. The first executable regular file wins whether or not the kernel can run it, so a shebangless `git` answers `ENOEXEC` and one whose interpreter is missing answers `ENOENT`, shadowing a working copy behind it where a bare `execvp` search moved on, while a directory, a non-executable file, a dangling symlink, a loop or a fifo still yields; a stamp answers `unknown` and the backend degrades. Choosing git means putting its directory before any other nonempty entry holding an executable `git`, not necessarily first in `PATH`. The corrections sit in the 0.32.0 entry that scoped the break too narrowly, and this rides beside gh-paced 0.11.0 (#3381 gh-identity).

Corrections from the CHANGES review of this release, kept here rather than only in 0.33.1. This entry's own sync list was exact, and the inventory sentences riding beside it in the guide weren't. Rust `perf` and `wprof` weren't “as spelled,” because `resolve_binary` canonicalized both the slash and `PATH` forms before the preflights, where `b3sum` really was bare; Python split the other way, with a bare name as spelled and a slash name resolved. “As spelled” also needed pathlib's small print, since the anchored answer dropped a leading `./` and duplicate slashes and the parent's directory was the kernel's physical one. The shared cross-tool sentence dropped the Rust planner's wrapper and `bash` while lending it dagrun's `unzip`, too. None of that moved dagrun's behaviour, which is why 0.33.1 is a patch carrying the corrected guide and a shared loop and `..` test rather than a fix to the resolver.

The review of gh-paced 0.12.0 found this entry's condensed pathlib sentence wrong at its edges too, although dagrun's guides weren't: pathlib drops any `.` component and collapses repeated slashes apart from exactly two at the front of an absolute entry, so `//home/…/tools` keeps both slashes and `tools/./` loses its `.`.

## [0.32.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Python dagrun's git stamps resolve the same way its git backend does. The review that found wrkviz's stamp running a planted `./git` sent us looking here, and both version stamps — dagrun's own and cpuset-alloc's — spawned bare `"git"` beside `_git_sha`, which ran it in the caller's directory to label a perf row. All three now name the canonical first executable in a nonempty `PATH` entry, so an empty, relative or unset `PATH` names a different program, or none, and a git no nonempty entry holds leaves the stamp answering `unknown` the way an absent git already did rather than running whatever the working directory holds. Cpuset-alloc run directly as a script still finds the package, which a probe checked rather than assumed. Dagrun outside sync and those stamps still spawns bare names — `systemctl`, `systemd-run` and `ps` for its scopes, `bash` for an unboxed step, and `sudo`, `b3sum`, `perf` and `wprof` through `shutil.which` or a bare prefix — while its pid-namespace wrapper is stricter than the resolver and searches absolute entries only. Other tools keep bare-`git` version stamps altogether: agent-scratch, tick-hub, herdr-run, local-ci-hub, run-agent-prompt, parallel-experiment-runner and wrkslots. A slash name stands as spelled wherever a caller can supply one, which the git backend isn't: both editions hardcode `"git"` there, so no caller can name `./git` or `/opt/tools/git` for a publish, and the only way to choose that file is to put its directory first in a nonempty `PATH` entry. The URL, branch and subdirectory stay the caller's explicit configuration, and the correction to the wider slash sentence sits in the 0.31.0 entry that wrote it. Rust dagrun's production behaviour didn't move this round apart from the version string itself, since `--version` prints the new number; its version stamps are compiled in, although the git that labels a perf row still spawns bare there and the guide says so instead of letting the Python sentence cover it. A backend that can't resolve its program still degrades, so dagrun's run exit doesn't move, and this rides beside gh-paced 0.10.0 (#3381 gh-identity).

Corrections from the CHANGES review of this release, kept here rather than only in 0.33.0. This entry scoped the break to an empty, relative or unset `PATH`, and a probe with none of those disproved it: with `git` symlinked to a dispatching shim in one ordinary absolute entry, the stamps and `_git_sha` ran the shim under its own name, as the sync backend's git had since 0.31.0, where the parent had run each under its own name. The canonical sentence above described the code accurately and never named that `argv[0]` price, which is the actual break a version manager's shim directory hits. "The only way to choose that file" overstated its sentence too, since the directory only has to come before any other nonempty entry holding an executable `git`. Nothing here named the shebangless-first candidate, either: the first executable regular file already won whether or not the kernel could run it, so a shebangless copy or a missing interpreter shadowed a working copy, while a directory, a non-executable file, a dangling symlink, a loop or a fifo yielded. Rust dagrun's production behaviour also didn't move apart from the version string *and the embedded guide*, which this entry excepted silently although `--userguide` output changed. 0.33.0 keeps Python's generic spawns as spelled, names the limits that stay, and leaves Rust's sync resolver canonical.

## [0.31.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Python's `git:` backend resolves git in the parent process, so the checkout-planted `./git` can't answer any more. The child runs in the fresh checkout, which meant an empty `PATH` entry named that checkout and a fetched branch carrying an executable `./git` ran it for the add, commit and push after checkout while the publish reported success. Git now names the canonical first executable in a nonempty entry and refuses by name when no such entry holds one, exactly as the Rust backend already did, and a relative entry counts from the parent's directory rather than from the checkout the child runs in — that last one is this round's own break, since an entry that used to find git beside the checkout now finds whatever stands beside the process, or nothing. The old bare-git limit is retired rather than merely disclosed, so the guides don't keep it. The accurate scope beside it is that every Python *GitHub* transport judges its `GhCommand` again at the spawn seat — this backend's artifacts transport, the planner's host and wrkviz's metadata transport — while the git backend carries no `GhCommand` at all and resolves its program through the same nonempty-entry reading. A slash name stands as spelled wherever a caller can supply one, which the git backend isn't — this entry first said the slash sentence without that scope, where it describes `program_on_path` rather than a backend that hardcodes `"git"` in both editions, so no caller could name `./git` or `/opt/tools/git` for a publish in this release either — and the URL, branch and subdirectory stay the caller's explicit configuration, authenticating however git's configuration says. Rust dagrun doesn't use the resolver, so its `gh`, `git` and `unzip` get the nonempty-entry resolution without the identity judgment, and it still reads no account or host. The Rust edition's production behaviour didn't change in this round apart from the version string itself, since `--version` prints the new number and saying it didn't change at all would except the one line every caller can see; its sync test did change. Python's stamps hadn't moved either in this release, whatever the backend beside them did: both version stamps and `_git_sha` still spawned bare git until 0.32.0. The test requires the child to say it ran exactly that one test and passed it, since an exit alone would let a rename turn it vacuous in silence, an ambient test directory without the parent's marker can't redirect the first copy, and a publish now plants an executable `./git` in the fresh checkout on checkout and requires every recorded call to be the tools git, with add, commit and push last. Only a header whose class, encoding, type and program-header table all agree skips the scan, and that skip is a heuristic rather than a proof the kernel could load the file. A crafted header satisfying every checked field — for example a foreign machine, a newline in the identification bytes, and one zeroed in-file program header — in front of a shell script skips the scan too; the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through `/bin/sh`, and the script runs under whatever account it names. It belongs with the hostile-configuration limits beside a pacer copy and a symlink alias, not with the accidental wrappers the scan stops. Dagrun's copy of the shared resolver carries that comment and a test pinning the polyglot on a PATH candidate and a configured one alike, in both resolver mirrors. A backend that can't resolve its program still degrades, so dagrun's run exit doesn't move, and dagrun outside sync still spawns bare names (#3381 gh-identity).

## [0.30.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: dagrun's copy of the shared Python resolver scans any readable real gh that isn't a plausible ELF binary, and its artifacts backend judges the command again at the spawn. Deleting the shebang from a wrapper proving another account walked past the `#!` scan in 0.29.0, although a spawn retries a file with no exec format through a shell once gh-paced gets it, so only a plausible ELF header skips the scan now — magic alone doesn't earn it — and a read that fails counts as wrapper-shaped, the first read included. A non-ELF binary that merely carries the word can be skipped for that reach, while a copy of the pacer, a symlink alias and a name built from strings don't name it, and a crafted plausible ELF header in front of a shell script skips the scan outright — a hostile-configuration limit this entry didn't name, which 0.31.0 states and pins in a test, since the header fields agreeing isn't the kernel agreeing to load the file. Construction alone wasn't the guard beside that, since a command's `argv` is a list a caller can clear afterwards, so each spawn judges the command before gh's own arguments join the line. The Rust edition's code didn't change in this round, and its version moves to keep the editions agreeing; its sync tests stopped asserting path strings and plant an executable decoy under the spelling each backend could run instead, requiring the decoy's marker to stay absent or reading the record the real process wrote, a non-UTF-8 entry's replacement character and a non-executable first candidate included. The backend still degrades on a resolver error, so dagrun's run exit doesn't move, Python's `git:` backend still spawns bare `git` in this release — a `./git` the fetched checkout planted ran for the add, commit and push behind an empty entry, which the guide disclosed in general without naming whose file that was, and 0.31.0 retires it — and dagrun outside sync still spawns bare names. The rebuilt Rust sync test also asserted only its child's exit here, which libtest gives for free if the test is renamed (#3381 gh-identity).

## [0.29.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: Rust dagrun's sync backends resolve the programs they spawn, and a relative `PATH` entry changes meaning there. The artifacts backend's `gh` and `unzip` and the `git:` backend's `git` each name the canonical first executable in a nonempty entry or refuse by name, an unset `PATH` counting as an empty one and executability judged for this user, so an empty entry can't run the working directory's copy and a non-UTF-8 entry survives as bytes. A relative entry counts from dagrun's own directory rather than from the fresh checkout the git child runs in, which is this round's own break rather than a correction to an earlier one: an entry that used to find `git` beside the checkout now finds whatever stands beside the process, or nothing. This edition still resolves no identity and reads no account or host at all, so `x.example:8443:` refuses in a `gh-team` it finds, not in dagrun, and the ambient variables travel to that wrapper as spelled. A backend that can't resolve its program degrades, a download planning from the local store and an upload warning, so dagrun's run exit stays whatever the steps earned. Dagrun outside sync still spawns bare names — a perf stamp, `getconf`, the scheduler's `bash` and their kin — and only the first word of a configured command is anyone's to resolve, so a step's shell command searches `PATH` on its own terms. Dagrun's copy of the shared Python resolver moves beside it: a bare `$AGENT_UTILS_GH` first word and a bare `$GH_PACED_REAL_GH` resolve in a nonempty entry or refuse by name, an empty command refuses, and a bare real gh therefore works through the resolver where the word used to travel on to gh-paced's absolute-path refusal. Python's `git:` backend still spawns bare `git`, so the empty-entry claim isn't tree-wide in either edition (#3381 gh-identity).

## [0.28.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: dagrun's copy of the shared resolver makes the same two judgments the other resolver copies make, which is the only dagrun code this round changes. Only the host rule is one gh-paced already made, whatever this entry first said: gh-paced itself compared canonical paths and didn't scan the real gh until its 0.7.0, so the hardlink judgment below wasn't its to copy. A trailing colon goes only when it's an empty port, so `x.example:8443:` is invalid on the configured Python resolver route rather than coming back unnormalized — Rust dagrun reads no host, and the override and no-account routes don't either — and a configured `$GH_PACED_REAL_GH` that hardlinks gh-paced or might wrap it refuses by name instead of being skipped for another file. The backend degrades on that resolver error as it does on the others, so dagrun's run exit doesn't move. The Rust edition still doesn't resolve, and its version moves only to keep the editions agreeing (#3381 gh-identity).

## [0.27.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a hermetic delta review of 0.26.0 found the resolver's neighbouring readers still open, and this round closes them in dagrun's copy of the shared resolver, which is the only dagrun code it changes. An invalid host refuses where it's read, because normalization alone laundered `.` and `:443` into github.com and `github.com:443:443` into an accepted spelling; the don't-wrap scan reads a whole readable script and a hardlink counts as the file it is; a non-UTF-8 identity refuses while a non-UTF-8 path survives; and no candidate at all refuses rather than returning a bare `gh` that a spawn would read as `./gh`, `PATH` unset included. Trimming is ASCII, `$AGENT_UTILS_GH` keeps an explicit empty argument and refuses an unbalanced quote as a `GhResolveError`, and script lines, `env` options and who can execute a candidate read the same as Rust wrkviz's mirror. The guide also says outright that its Python artifacts backend needs `$GH_PACED_ACCOUNT`, which it previously didn't mention at all, and that the Rust backend needs a wrapper first on `PATH`. The resolver loosened in the same round, since reading whole script lines admitted an exec past 64 KiB, a line continuation, `env -u` and `exec -a` that the old scan refused. Dagrun's own run exit didn't move apart from an unbalanced quote, where a leaked `ValueError` crash became a resolver error the backend degrades on. The Rust edition still doesn't resolve, so its version moves only to keep the editions agreeing (#3381 gh-identity).

## [0.26.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: a configured `$GH_PACED_ACCOUNT` isn't dropped when gh-paced is missing. The Python github-artifacts backend accepts `gh` only when the first one in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1` contract — a shell shebang, that exact marker, gh-paced named in code and an exec line handing over the account and host — so a linked `gh-team` keeps working, while a plain binary, a stub, an unreadable file or a script whose whole body is a comment naming gh-paced refuses naming the account. Requiring the marker breaks a custom wrapper that doesn't have one, which is part of this break rather than a footnote: its owner either adds the marker and means it, or names the wrapper in `$AGENT_UTILS_GH`. One host rule covers every configured route, each nonempty `$GH_HOST` and `$GH_TEAM_HOST` normalized, a disagreement refusing and neither meaning github.com, and the command carries that identity in the environment the gh child gets, because a wrapper branch that read only the account ran a configured tenant's login name on github.com. A candidate comes back as the canonical absolute file the resolver judged, with empty `PATH` entries skipped rather than treated as the current directory, so `PATH=:/team/bin` can't approve the team wrapper and then run `./gh`. Choosing the real gh still asks the broader question, skipping any readable script naming gh-paced, since wrapping an unmarked wrapper is worse than skipping a comment. The refusal asks you to build or install gh-paced, put a wrapper like `gh-team` first as `gh`, add the marker to a wrapper that really meets the contract, or set `$AGENT_UTILS_GH`. That variable still wins outright, and without an account plain `gh` still answers for a tool installed alone, neither paced nor identity-proved. A setup that configured an account and quietly ran as whichever login was active will break until one of those remedies stands, which is the point. The Rust edition doesn't resolve — it runs `gh` from `PATH` for artifacts — so a `PATH` wrapper is still what covers it; `gh-team` follows the same host rule for that direct caller, and dagrun's git backend remains networked git, authenticating however git's configuration says. The version moves in both editions to keep them agreeing (#3381 gh-identity).
- Breaking, same terms, and worth naming on its own: `dagrun.gh_resolve.resolve_gh()` returns a `GhCommand` rather than a `list[str]`. A caller that appended gh's arguments to the list now appends them to `command.argv` and spawns with `env=command.environment()`, since the identity environment lives beside the argv and dropping it is how a configured tenant ran on github.com (#3381 gh-identity).

## [0.25.0] - 2026-12-23

### Changed

- Breaking, as a minor below 1.0: The Python github-artifacts backend needs a GitHub account configured outright when gh-paced is available. `$GH_PACED_ACCOUNT` names the login and `$GH_HOST` the host it's stored for, github.com when unset, and both travel in the paced line. The resolver no longer asks gh for its active login, because whichever login happens to be active on a shared machine isn't a configuration — it may be a suspended bot — and it doesn't ask GitHub who the caller is either. An explicit `$AGENT_UTILS_GH` wrapper still wins, and plain `gh` on `PATH` still answers when gh-paced isn't there, whatever account stands in the environment — the gap 0.26.0 closes (#3381 gh-identity).

## [0.24.3] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.2] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.1] - 2026-12-20

- Dagrun CLI records work in this commit.

## [0.24.0] - 2026-12-20

### Added

- `$DAGRUN_FAILED_FILE` receives the failed steps as JSON, with reasons, in both editions (#3244). Its object also names what never launched, aborted steps and runtime skips with their reasons, while no-result steps keep their own file, so a consumer can route reds from records rather than scraping a transcript.

## [0.23.0] - 2026-12-18

### Added

- Zero-test OOM raises are raise-only and honour the step factor (#2339, landing after #3150's 0.22.0). `--zero-test-memory-raises` gives a step proved killed at its own cap before one test an installed-cap floor of 1.5x that cap, bounded by the configured ceiling, without moving its baseline or lowering any other step; ancestor and unknown kills don't qualify. Rust callers see `zero_test_cap_floor` and `PeakObservation.oom_group_kills`. A cross scenario covers the wide kill in both editions.

## [0.22.0] - 2026-12-18

### Added

- Journal step ends say whether the hint derives its cap from a baseline rather than a hard cap, in both editions, and validate receipts carry peak, ceiling, baseline flag and memory events per step (#3150; this takes 0.22.0, before #2339).

## [0.21.2] - 2026-12-18

### Fixed

- The Python `cpu.stat` parser keeps the good lines around a malformed one, exactly as the Rust parser does, and every reserving cross case carries a scratch core ledger (#2394, #2516).

## [0.21.1] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).
## [0.21.0] - 2026-12-16

### Added

- Journal `step_end` records carry the applied memory ceiling and the kernel's
  memory counters beside the peak, in both editions. `memory_max_bytes` is the
  cgroupfs readback, never the requested cap, and it reads `"max"` only when no
  visible level bounds the step. The `memory_events_*` counters are the step's
  owned view, with measured zeros kept and unpublished counters absent. An
  unboxed or unreadable cgroup contributes none of these fields, so a missing
  measurement can't read as a comfortable one.

## [0.20.0] - 2026-12-16

### Changed

- Breaking: declared data is measured under one bounded, contained contract in
  both editions. Directory symlinks are never followed, escapes and the root
  itself drop out, an unreadable or over-cap tree drops whole, and hashing runs
  timed with a checked exit. The cell's JSON is now byte-identical across
  editions, and the loader refuses empty names and paths
  (#3114 distributed-dag-partitioning).

### Removed

- The unwired `learned_bytes` and `transfer_seconds` helpers. `DataItem` is
  exported beside its siblings in both editions.

## [0.19.0] - 2026-12-16

### Added

- Journal `step_end` records carry `memory_peak_bytes` when the kernel measured
  it, in both editions, and stay without it when unboxed
  (#3114 distributed-dag-partitioning).

### Changed

- Breaking: steps no longer inherit an ambient `DAGRUN_PROFILE_DIR`, because
  the store belongs to the outer run. A step that declares its own store in
  `env` still gets it.

## [0.18.0] - 2026-12-16

### Added

- Time-series traces carry cgroup memory beside CPU: `anon_bytes`, `shmem_bytes`
  and cache-inclusive `memory_current_bytes` close the fixed columns in both
  editions. Unmeasured cells stay blank, and an after-exit anon stays blank too,
  because a dead tree's residue isn't demand (#3114 distributed-dag-partitioning).

## [0.17.0] - 2026-12-16

### Added

- Steps declare typed `inputs` and `outputs`, and the runner measures outputs
  into the profile row's `data_outputs` cell. Inputs have no consumer yet, and
  nothing learns a size or prices a transfer (#3114 distributed-dag-partitioning).

## [0.16.0] - 2026-12-16

### Added

- Published artifacts can carry measured bytes for transfer pricing (#3114 distributed-dag-partitioning).

## [0.15.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.15.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
