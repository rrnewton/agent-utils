---
title: 'dependency-check-cli: one judgement for both vendored crates, and --json carries it'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T20:56:16+00:00
updated_at: 2026-12-23T20:56:16+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint light slice beside
#3405 check-cli-residue, #3406 embed-userguides-cli, #3407
agent-usage-cli and #3408 standalone-check-cli, and it's the pair those
packets kept pricing and deferring: the dependency checks for the two
vendored crates, which carry dagrun's cross differentials behind them
rather than anything of their own. A fresh survey picked them over the
neighbours. Across 663 local branches with a delta since Dec 18 the
two scripts have no overlapping branch at all, and pricing the
candidates with the real selector put this slice, the interrupt survey
and the examples check at 63 steps each once a new test file is
registered, the profile chart at 62 with its existing tests, and
build-stamped at 158 through build-stamp's fourteen dependents. The
headless drill belongs to agentctl, the log archive is
credential-adjacent, the PID namespace init is protocol rather than a
command line, and the Python and Rust package checkers still carry 19
and 10 overlapping branches. Two shared lines everyone touches ride
along, the root changelog and the scripts README, beside the
component manifest, which has to learn the shared module and the new
test file or selection would quietly miss both.

Probing the checks with a fake Cargo found the sharper half, and it's
worse than missing help. The model's direct-dependency rule read only
the plain `[dependencies]` table by key, so `libc` renamed to `serde`,
`serde` under `cfg(unix)`, a build dependency and a workspace
inheritance that renames all answered clean. A second package under
one name and version won the metadata by standing last, which hid a
build script behind a clean copy, while features written as a list
and targets written as a word were ignored rather than judged. An
ambient `CARGO_BUILD_TARGET` resolved another platform's closure,
Cargo itself could come from a relative PATH entry in the tree being
judged, and the self-tests were asserts, so an optimised interpreter
carried none of them and answered ok for an allowlist it never read.
The ordinary failures traced back: Cargo missing, metadata that
wasn't JSON, output that wasn't UTF-8, and a manifest that didn't
parse. The help named no exit, `--json` didn't parse, a closed stdout
answered the help at exit 0, and the model's help described
testrun-core's build twice, because the two copies had drifted and
nobody had a reason to reread either.

The number is surveyed rather than inherited, and surveyed again
before the commit: issue files in reachable history run through 3408
across 2,177 refs at the recheck, no commit message cites 3409, and
this worktree alone among 624 carried it. Main moved by one
vibe-talk test commit while the slice was being written, and the
worktree fast-forwarded over it before the plan was listed, so the
base is the current local main rather than the survey's. That survey is local, so publication wants the
same recheck.

# Design

- One judgement, two allowlists. `scripts/dependency_check.py` holds
  the resolver, the rules, the self-test and the command line, and
  each script keeps what's genuinely its own: the subject, the
  allowed and build-script sets, its direct set with the reason that
  set is exact, and a help screen that describes its own crate. The module isn't a command and
  says so. This is the part worth pushing on, since a shared module
  is a bigger move than the neighbouring slices made, and the
  argument for it is simply that the drift already happened and the
  next fix would otherwise land twice or once.
- The text keeps its shape, because the gate starts these checks and
  the step log is the contract: the ok line, one stderr line per
  violation and the rule behind them. The rule stops claiming the
  closure is exactly the allowed set, since the code has always
  judged a subset and a crate that stops needing memchr hasn't broken
  anything. `--json` prints one `dependency-check/v1` document with
  every package, its kinds and declared features, the subject's
  direct set and the violations, while a failure that isn't a verdict answers
  one `dependency-check-error/v1` document carrying the same words
  stderr got, usage errors included. Only the exact flag before `--`
  earns that document for a line the parser refuses itself, and a line
  it finished keeps an abbreviation.
- The manifest declares the direct set whole, for both crates.
  Renames resolve to the crate they name, target-specific and build
  tables count, and a workspace inheritance resolves through the
  workspace table, while dev-dependencies don't ship and stay out.
  The tree stays the host closure, exactly as a build would resolve
  it, because `--target all` pulls serde_derive and its compile-time
  crates into the real tree and would fail a closure that's genuinely
  clean; the manifest half is where a target-specific declaration
  gets caught, for every target rather than the host's. The first cut
  gave only the model that half, on the grounds that nothing rests on
  serde staying transitive for testrun-core, and the cold review
  showed that answers a different question: a `cfg(windows)`
  `serde_yaml` in a locked real tree answered clean, because nothing
  read that manifest at all. Testrun-core's direct set is `libc`,
  `serde` and `serde_json` now, with its own words for the refusal.
  Transitive dependencies only another platform needs still stay out
  of sight either way, since the manifest catches the subject's own
  declarations rather than its dependencies'.
- Cargo's answers have to describe the tree. The metadata names each
  wanted name and version exactly once, targets and features have to
  be the shapes Cargo writes, and anything else fails by name rather
  than shrinking the judgement: at least one target, at least one
  kind on each, and kinds drawn from Cargo's own set, since the real
  closures carry test and bench targets beside lib and a narrower
  list would fail the genuine tree. Cargo comes only from an absolute
  PATH entry and runs from the filesystem root without the settings
  that choose a closure. The root matters as much as the scrub, and
  it's the cold review's lead finding: Cargo discovers
  `.cargo/config.toml` from its working directory upward, so a
  `[build] target` written into the tree being judged hid a
  `cfg(unix)` YAML dependency from real Cargo, while `RUSTC_WRAPPER`
  reached it through the environment and real Cargo invoked it.
  Running outside any tree covers the target, a source replacement
  and a wrapper in one move, where pinning `--target` alone wouldn't,
  and a relative cache, home or toolchain home is made absolute first
  or the move would quietly point the offline cache somewhere else.
  The cache and the toolchain stay trusted, config file in
  `CARGO_HOME` included, with `RUSTUP_TOOLCHAIN` and `RUSTUP_HOME`
  beside it, because staging an empty cache would break the offline
  run the check exists for and a caller may pin its toolchain that
  way. Every file a check names -- its own manifest, the workspace
  manifest and the lock -- is a regular file before Cargo starts. A
  FIFO manifest used to hang the real check, since Cargo ran before
  the refusal and the fake in the test never read a manifest; another
  workspace member can still block Cargo, as it would any Cargo step,
  and the documents shouldn't claim more than that.
- Exit 0 means the tree held or the self-test passed; exit 1 means the
  check failed, whether the closure broke a rule or Cargo and its
  answers couldn't be judged, with Cargo's own stderr kept; exit 2 is
  a bad command line, which resolves nothing, or output that can't be
  written, the help included; an interrupt is 130. The self-tests
  judge with ordinary conditions and name their case counts from the
  cases that actually ran.

What's left stays recorded. The judgement is by name, and that limit
belongs beside the cache: a path crate named `libc`, build script and
all, passes real Cargo cleanly, as would a `[patch.crates-io]` or git
substitution keeping the allowed name and version, because the
metadata carries `id` and `source` and the check reads neither.
Judging sources is older than this slice and a CLI slice shouldn't be
held to it. The tree line's trailing text also isn't cross-checked
against the metadata, so a Cargo that contradicts itself about a
proc-macro can still pass; once the kinds are validated that's a
contradiction rather than omitted evidence. The package checks still
owe their exit codes, and the interrupt survey, the examples check
and the profile chart are the next dagrun-shaped slices at about the
same price. There's no
`adv` and no `-C`, because one check and its self-test don't need a
tier and the scripts find their own tree from their path.

# Acceptance Criteria

A fake Cargo drives both scripts, with the ordinary form beside every
refusal, because the real tree can't offer a renamed dependency or an
ambiguous package on demand: the help naming each crate and its exits,
usage errors in both shapes with a word that isn't UTF-8, the ok line
byte-identical beside its document, violations in both shapes, the
self-tests failing under `-O` when the allowlist admits a crate a case
expects refused, every place a direct dependency can hide in either
manifest with dev-dependencies still out, metadata that doesn't
describe the tree with its empty and unknown kinds beside the
ordinary test and bench targets, Cargo missing, planted, failing and
speaking in bad bytes, a config planted in the tree while the case
pins Cargo's working directory at the filesystem root, the wrappers
and the ambient target scrubbed with a relative cache made absolute,
a manifest that's malformed, missing and a FIFO with Cargo never
invoked, closed stdout, and an interrupt that leaves no traceback.
All thirteen cases failed on the original code first, and the six the
cold review changed failed on the reviewed tip before their fixes. A
fake Cargo can't discover a config it doesn't read, so the config
case also ran against real Cargo in a scratch workspace of path
crates: a transitive `cfg(unix)` YAML crate stays refused with a
windows target in the repo, in `rs/` and in an ancestor, the same
`cargo tree` argv from the tree hides it as the control, a
`cfg(windows)` direct declaration refuses on the manifest, the
logging wrapper never runs, and a FIFO in each named place refuses
before Cargo can block. Strict mypy covers the touched Python and the light
checkers are clean. The real closures ran locally and held, which is
more than the neighbouring slices could say, but the selected plan
itself is still the farm's, and a gate in position is owed after it.
No tool version moves, because these are repository checks rather
than a shipped tool, and the commit's No-Version-Bump trailer says
so for the checker, which sees dagrun's source prefixes move.
