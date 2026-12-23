---
title: 'build-stamped-cli: a stamp describes the whole window, and --json carries the build'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- build-stamp
- cli
created_at: 2026-12-23T23:41:44+00:00
updated_at: 2026-12-23T23:41:44+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint slice beside #3405
check-cli-residue, #3406 embed-userguides-cli, #3407 agent-usage-cli,
#3408 standalone-check-cli, #3409 dependency-check-cli, #3411
irq-survey-cli, #3413 profile-chart-cli and #3414 dagrun-examples-cli.
A fresh survey picked it rather than inheriting it, and it's the slice
the last few packets kept pricing and passing over because
build-stamp's fourteen dependents put its plan at 158 steps. Across 686
local branches with a delta since Dec 18 the script and its test file
have no overlapping branch at all. The alternatives weren't really
command lines: the PID namespace init at 70 steps is protocol whose
stdout belongs to the command it runs, `slot_root.py` at 45 is a
library, the headless drill at 65 drives a live agentctl lane, and the
profile report at 62 has a quiet wrapper over shipped dagrun code that
recent branches already carry.

The lead finding is that an inherited environment could stamp a stale
binary with a new commit, which is the one thing this script exists to
prevent. A real Cargo honouring `CARGO_BUILD_TARGET` writes under
`target/<triple>/release`, while the script looked in `target/release`
and happily stamped whatever an older build left there. The tracked
launcher clears that pair of settings and runs Cargo from the
filesystem root, because Cargo discovers configuration by walking up
from its own working directory; this script did neither, so a checkout
nested in a consumer also inherited that consumer's `.cargo` config.

The window a stamp claimed was shorter than it sounded. One whole
snapshot was compared, then a fresh per-package snapshot nobody
compared supplied the dirty flag, so an edit between the check and the
stamp reached the stamp. A binary missing from the last package left
the earlier packages stamped, the staging name was the predictable
`.tool.provenance.<pid>.tmp` and the write followed a symlink planted
on it, and a symlinked binary got a stamp describing whatever its link
names later. The snapshot hash joined names and bytes with NULs, which
file bytes can also carry, and it couldn't see the index, a mode, the
difference between a deleted file and an empty one, or an input table
edited mid-build -- the table isn't even among some packages' inputs.
A malformed table traced back or passed pathspec magic to Git, and a
last row without its newline was read here while the launcher's read
loop drops it. `--json` didn't parse at all, a duplicated
`--target-dir` let the last one win, a missing Cargo took the old
stamps with it, and an interrupt traced back.

The number is surveyed rather than inherited, and surveyed again
before the commit: issue files in reachable history run through 3414
across 2,199 refs at the first survey, no commit message cites 3415,
and no worktree among 645 carried it before this one. That survey is
local, so publication wants the same recheck.

# Design

- The script stamps what Cargo reports building, and it doesn't look
  anywhere of its own. Clearing `CARGO_BUILD_TARGET` wasn't enough,
  because a config file in the caller's Cargo home can set
  `build.target` and no environment can stop it, so the build reads
  Cargo's artifact messages the way the case-timing runner already
  did and judges them whole: one report for every binary the table
  wants, from that package's manifest, inside the profile of the
  target directory this build named. Cargo still runs from the
  filesystem root, so a consumer's config can't be discovered, and
  the toolchain the caller named relatively -- the compiler, its
  wrappers, the homes, PATH itself -- freezes to absolute paths first,
  without following the last symlink of a rustup proxy. Another
  tree's Git pointers don't reach any Git call in the module, and the
  provenance names it owns arrive blank in both spellings, since
  this build names the revision itself. Only the owned names get
  that promise, and a forced `[env]` entry still wins even for one
  of them: an inherited name carrying a known suffix is blanked
  too, but a name nobody has listed isn't added, so an unforced
  entry can fill in an absent one and a novel suffix stands as the
  caller set it. Blanking the documented `_SOURCE_` half of the
  owned names wasn't enough, because Cargo passes the
  inherited environment to rustc and a binary reads its `_BUILD_` name
  for itself, so an ordinary unforced `[env]` entry put a foreign
  commit in the bytes beside a correct stamp the reader then ignored.
  A census test holds the blanked list against three literal
  shapes in Rust files in the package directories under `rs/`,
  `rs/target` aside -- `option_env!("NAME")`, `cargo:rustc-env=NAME`
  and a build script's `SOURCE` constants -- which is also how
  farmd's direct pair, missing from the first list, got in. That's
  a blunder guard for a package copying the established pattern,
  not a proof about the tree. A nested target and a literal in a
  comment both count, and what slips past it is best given as
  examples, because no list here closes the question: a name built
  with `concat!`, `env!`, `cargo::rustc-env=`, a formatted
  `cargo:rustc-env={}`, a build script's literal `env::var`, a
  renamed constant, a brace-delimited literal such as
  `option_env! {"NEWTOOL_SOURCE_COMMIT"}` -- rustfmt keeps that
  spelling, so it isn't formatting luck, and it's every bit as
  literal as the shape the scan knows -- a raw string, a lowercase
  name, `pub const SOURCE_COMMIT` and
  `const SOURCE_COMMIT: &'static str` are the escapes the reviews
  have named so far. Rust outside `rs/` is outside it too:
  vibe-talk embeds `VIBE_TALK_BUILD_SHA` and `VIBE_TALK_BUILD_DATE`,
  which the table and the manifest keep this script from building.
  Review owns anything outside the three shapes, those examples
  and anything else included, and defending against a committer who's
  deliberately spelling around the scan isn't worth a Rust parser
  here. An empty embedded value has to
  read as absence for every reader this script can build, and
  agentctl's was the one such reader that didn't: it would have
  printed a bare `commit` line and refused every state
  change, so its commit and fingerprint now have to be exact
  lowercase hexadecimal. That's the one place this slice leaves the
  script, and it carries agentctl's patch bump with it. Farmd's
  dashboard is outside that scope and doesn't meet it either: its
  banner takes `option_env!("FARMD_SOURCE_COMMIT")` before the
  health document's commit, so `Some("")` suppresses the fallback
  instead of falling back to it. Nothing false ships here, since
  farmd isn't in the table and no table package depends on it, and
  this slice doesn't pull farmd's bump in -- but adding farmd to the
  table later means judging that reader first. A target overlapping an
  input, sitting in the Git directory or spelled as a plain file
  refuses before Cargo runs, and a Cargo or compiler that's missing
  when it's checked keeps the old stamps. A Cargo that vanishes
  after that check can't: the snapshots have passed by the time the
  spawn fails, so that ending clears like any other failure there.
- Each package keeps its own snapshot, and every one of them is
  compared three times: before the build, after it, and again after
  the stamps land. Dirtiness comes from the snapshot that was compared
  rather than a fresh one, so an edit while stamps are landing removes
  them all. The hash length-prefixes every piece and covers the index
  entry and its bits, the kind and mode of each path, a submodule's
  own HEAD and files, and the input table itself, with names as bytes
  throughout. Dirtiness doesn't trust `git status` alone, since an
  input carrying assume-unchanged or skip-worktree is invisible to it
  however its bytes change, a populated but uninitialised gitlink
  hashes what's standing there and counts as dirty, and an input that
  names nothing or can't be read refuses. Ignored files stay outside it, because Git already
  calls them nobody's inputs.
- Every binary stamps or none does. Binaries are judged and hashed
  first, stamps are staged complete under mkstemp names beside them,
  and only then do the renames happen, with each binary re-hashed at
  the end. A failure or an interrupt between renames removes the
  stamps that landed and names any that wouldn't go, while a crash
  between renames can still leave a partial set; that residual is
  recorded here rather than dressed up as a transaction; each stamp
  in that partial set describes its own binary, while the hash-bound
  reader refuses a stamp whose bytes moved. The binaries re-hash
  before the final snapshot and the snapshot comes last, since the
  reader covers a binary that moves afterwards and nothing covers an
  input that does. Every clear scans the stamp directory again --
  before the old stamps go, when Cargo can't start or its stdout
  can't be read, after Cargo ends, before the publish, before the
  final snapshot and in the interrupt report -- because a scan
  can't name a triple that didn't exist when it ran, whether a
  writer planted one while the snapshots hashed the inputs or as
  Cargo was starting, or Cargo created one mid-build, and an
  interrupt discards the artifact list that would have named the
  last kind. The spawn ending needed its own handler, since it
  wasn't a clear at all: a `Popen` refusal named nothing, while an
  `OSError` reading Cargo's stdout travelled the same road after a
  window as long as a build. Those endings now rescan, remove the
  stamps the run owns and name any that wouldn't go, exactly as a
  Cargo failure does, and so does an `OSError` waiting for the
  child; that's what the exit-1 help promises. A Git that can't
  start needed the same treatment one level down, because a
  snapshot's filesystem reads already refused by name while its
  spawn wasn't a refusal at all: EMFILE in the after-build
  snapshot skipped the clear that snapshot's guard runs, so a
  sibling planted during the build stood unmentioned behind a
  bare errno. The spawn failure is named where Git runs now, and
  the snapshots taken after a build sit inside guards that clear
  around a refusal. One of those guards had to be added to
  `stamp_after_build` itself, because naming the spawn failure
  didn't put it inside a contract every snapshot caller already
  handled: the helper didn't guard its after-build snapshot at
  all. EMFILE inside `head_commit` answered None and read as
  moved, so the old stamp went, while the same EMFILE one spawn
  later left a hash-matching stamp for the earlier commit standing
  and unmentioned beside a binary the helper couldn't prove. An
  unreadable input, an interrupt and a binary named twice reached
  the same place, and the base had unlinked the stamp beside every
  binary before it snapshotted, so this slice removed that
  protection rather than inheriting the hole. The callers don't
  close it for the helper, either: the case-timing runner catches
  the refusal and returns 1 without touching a stamp, while
  `apply_stamp` deliberately runs outside the cache's broad
  handlers and only unlinks stamps itself before it calls the
  helper. The helper's whole pre-publish section -- the duplicate
  and empty checks together with the after-build snapshot -- now
  clears the stamps on anything, a refusal names any that wouldn't
  go, and an interrupt keeps its own shape, the way the publish
  already handled the final snapshot. That final snapshot also
  stops calling a Git failure a stamp that couldn't land, and
  `head_commit` still answers None, since an extracted archive
  isn't a failure. The CLI's before-build snapshots still come
  before its clear, so a checkout Git can't read before a build
  refuses without losing its provenance. A sibling planted
  during a success doesn't survive it, one that won't go stops the
  publish, and a reported
  binary is held to the two places Cargo puts a profile, judged on
  the real path, so the run never publishes somewhere its own cleanup
  wouldn't look. Those shapes, this profile and these names are the
  whole claim; another profile's stamp, another package's and one
  under `deps/` aren't this run's to remove, and the help says so.
  The stamp format didn't change, and neither did the signatures
  of the helpers the case-timing runner and the adapter cache
  import, but what those helpers prove and clear did: the table is
  judged whole, the snapshot covers the index
  and a submodule's own bytes, Git's environment drops another
  tree's pointers, binaries have to be executable regular files,
  and `stamp_after_build` refuses a binary named twice or none at
  all, guards its after-build snapshot, and publishes every stamp
  or none of them with a final snapshot after they land.
- The input table is judged whole, because the bash launcher reads the
  same file. Three fields, a final newline, plain checkout-relative
  paths without pathspec magic, one binary name per package across the
  whole table, and no binary ending in `.provenance`, where a stamp
  lives. A FIFO or a table that isn't UTF-8 refuses by name.
- `--json` prints one `build-stamped/v1` document with the commit, the
  profile, each package's dirtiness and every reported binary's stamp
  and hash, while Cargo's progress and diagnostics go to stderr in
  either shape. The text shape scripts already read didn't move,
  though the path in it is where Cargo really put the binary. A build
  that can't be stamped honestly is exit 1 with Cargo's own ending
  named, a signal included; a bad line or a stdout that can't be
  written is exit 2, and an interrupt is 130 saying what the run
  still owns there, which it reads again rather than trusting
  a flag the signal may have outrun. Stamps the final snapshot had
  already proved stay when only the printing was interrupted, and a
  full stdout doesn't rename that 130. There's no `adv` and
  no `-C`, because one build in this checkout doesn't need a tier, and
  `--target-dir` is the one other place it can name.

## Evidence and limits

Cargo is faked in the committed cases, for the reason the test file
already gave, but the fake answers the questions a real Cargo decides
by itself: where a Cargo-home config sends the binaries, what it
reports building, what directory it discovers configuration from, and
how it ends when a signal takes it. The neighbouring stamp cases in
the case-timing runner, the adapter cache and the artifact bundle
pass unedited, which shows the changed helpers still meet their
importers' existing cases rather than showing the helpers stayed
as they were, and tiny real Cargo builds covered the diverted target, a
warm rebuild, a relative compiler, another tree's `GIT_DIR` and a
compile failure. Nobody built a real tool here, so Cargo's own
freshness at scale, the cross differentials and fourteen dependents'
suites are the held farm's job.

A green farm still says nothing about a writer the snapshots can't
see, and the plainest version of that isn't the final snapshot at
all: an input edited, built from and reverted before the next
snapshot leaves every snapshot agreeing, so the script stamps HEAD
clean. No builder without filesystem isolation closes that, and
editing during the final snapshot, after a file was hashed, or
planting a stamp during that snapshot are the same window in smaller
pieces. Putting the snapshot last narrows it without closing it, and
the help names the edit-and-revert case instead of letting the final
snapshot sound like the whole residual.

The caller's toolchain also stays trusted in the way it has to. A
Cargo home config that forces even an owned provenance name past
the environment still wins, and outranking it from the command
line would take a dotted `--config env.NAME.value` for every owned
name, which Cargo won't merge with a plain string `[env]` entry --
a home the blanking handles gracefully would become a merge error.
A `build.rustc` or a wrapper in that home can lie regardless, so a
forced commit is a trusted-toolchain residual while an unforced
entry for an owned name isn't. That distinction doesn't extend to
a name the script hasn't listed, which an unforced entry can
still fill in when the environment doesn't carry it. A relative
loose command carrying arguments, `CC="./cc -m64"` say, also keeps
its spelling, since the sweep skips anything with a space rather
than judging a command this build may never need.

A crash between renames can leave a partial stamp set, each stamp in
it believed for its own binary, and it can also leave the other
binary's staging file behind, which a later run won't take because
cleanup only looks for its own token; the orphan is inert and a few
hundred bytes. There's no `fsync` either, which matters for power
loss rather than a process crash, and a stamp that comes back torn is
one the reader refuses. A second signal while the first is being
reported keeps the exit honest without promising the words landed.
