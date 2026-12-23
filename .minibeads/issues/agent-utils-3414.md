---
title: 'dagrun-examples-cli: every shipped example runs, and --json carries the verdict'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- dagrun
- cli
created_at: 2026-12-23T22:29:25+00:00
updated_at: 2026-12-23T22:29:25+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint light slice beside
#3405 check-cli-residue, #3406 embed-userguides-cli, #3407
agent-usage-cli, #3408 standalone-check-cli, #3409
dependency-check-cli, #3411 irq-survey-cli and #3413
profile-chart-cli, and it's the examples check the last few packets
kept pricing and passing over. A fresh survey picked it rather than
inheriting it. Across 676 local branches with a delta since Dec 18 the
script has no overlapping branch at all, there's no test file for it
to overlap with, and pricing the candidates with the real selector put
this slice at 63 steps once a new test file is registered, the PID
namespace init at 70 and build-stamped at 158 through build-stamp's
fourteen dependents. The profile report prices at 62, but only its
wrapper is quiet: the command line lives in shipped dagrun code, and
four recent branches already carry that module. The namespace init is
protocol rather than a command line, `slot_root.py` is a library, the
headless drill belongs to agentctl, the log archive is
credential-adjacent, and the package checkers still carry their
overlapping branches.

The lead finding is that the gate couldn't see an example it claimed
to validate. The loader takes `.yaml` and `.yml` as YAML in any case
and everything else as JSON, while the harness globbed `*.json` and
`*.yaml`, so a `.yml` or an uppercase example would ship, get
documented, and never run under either engine. What the glob did catch
wasn't judged, either: a FIFO with an example's name would hang the
gate, a directory would read as one example's failure rather than the
tree being wrong, and an empty `examples/` traced back.

The budgets weren't as honest as the docstring suggested. A finite
cgroup cap of zero was dropped as a missing signal, so example 08 ran
on a runner with no memory at all and the engine's refusal counted as
a failure. The ancestor walk gave up after 64 levels and reported the
tightest cap below them as if the slices above had been read, two v2
lines left the last one standing, a `..` in the path walked the scan
out of the hierarchy, and a cap the kernel wouldn't write was skipped
rather than making the signal unreadable. A jobs budget of a few
thousand digits crashed `int()` instead of clamping like a merely
large one.

The refusal judgement is the part worth pushing on, because it's what
a small runner's green rests on. The harness searched the combined
output for the refusal's words and took the first `budget N bytes` it
found, so an earlier line mentioning a small budget could vouch for a
refusal that named a larger one than the runner has, and anything a
guest printed on stdout counted as the engine refusing to spawn it.
Beyond that, the engine's exit code passed through whole -- its
refusals are exit 2, which is also a bad command line, and a signal
came back negative -- a duplicated `--engine` let the last one win,
which is how a step validates one implementation twice while its name
promises the other, bad bytes or a missing engine traced back with the
attempted examples untimed, and `--json` didn't parse at all.

The number is surveyed rather than inherited, and surveyed again
before the commit: issue files in reachable history run through 3413
across 2,190 refs at the recheck, no commit message cites 3414, and
no worktree among 636 carried it before this one. That survey is
local, so publication wants the same recheck.

# Design

- The inventory is every example the loader reads, directly inside
  `examples/`, JSON first and YAML after it in the order the gate has
  always used. Directories below it hold fragments rather than
  examples, so they don't count. A matching name that isn't a regular
  file fails by name before anything runs, while a symlink to a
  regular file is an example like any other. Everything else directly
  inside the directory is judged as well, because the loader's rule
  is wider than three extensions: `09-new.txt`, a name with no
  extension and `13-e.JSON ` all load as JSON, so a file that's
  neither an example spelling nor a named non-example (the README
  and the scaling workload, by exact name) fails by name. A future
  data file then updates that list on purpose instead of slipping
  past it.
- The runner's budgets are read whole or not at all. One v2 line names
  an absolute path inside the hierarchy, every ancestor is read
  however deep it is, a slice without `memory.max` simply doesn't have
  the controller enabled, and a cap that's there in any spelling but
  the kernel's makes the signal unreadable -- the files are read as
  bytes, since a text read's newline translation would turn a CRLF
  into the kernel's own ending, and a cap wrapped in spaces of any
  kind, or one without the kernel's newline at the end of it, is a
  file somebody else wrote. The slices themselves have to
  exist, too: a cgroup path that doesn't exist isn't a slice without
  the controller, so it doesn't earn the root's cap. Zero is a
  budget, in however many digits: every decimal reader here converts
  the digits that carry the value, because bounding the stripped
  length and then converting the original is how five thousand zeros
  reached Python's digit limit and crashed a check that had just
  judged them reasonable. A host
  total needs the kernel's own `MemTotal: N kB` line, once. An
  unreadable budget still isn't a small one: with no signal the
  example runs, because a refusal the harness can't predict can't be
  required, and that hasn't changed.
- A documented refusal is the engine's own line on stderr, in either
  engine's spelling, with everything the producers fix judged rather
  than only its outline. Both engines write the memory source and the
  named budget from the numbers one run actually had, so a plain
  `--max-mem` source is the budget this harness passed -- the graph
  contract's fake, which names a tighter ceiling beside it, still
  works -- and an `effective` source is the named budget itself. The
  width line may carry the producers' one fixed sentence or nothing,
  since the same fakes write it truncated, and `; ran anyway` isn't
  their line. Exactly one refusal-shaped line may stand on stderr and
  none on stdout, because a valid line beside a contradictory one is
  two answers about what the engine did. Counting reads the producer
  opening in both matchers, since a shape that required the source
  whole let a second answer go uncounted through the middle of that
  source: every truncation from the opening on counts, a tail the
  engines don't write, a trailing space or carriage return, the
  modeled ceiling or the CPA refusal an engine prints instead of the
  documented one, and a whole refusal naming its budget ``8GiB``,
  with a sign or underscores, or in words for width. The one line
  that survives still has to be whole. The known warnings are the
  exceptions and they're enumerable, because both engines write the
  same ones: four share a memory opening -- the two ceilings tighter
  than the request and the two outer-scope lines naming which ceiling
  won -- and those are judged whole on stderr, numbers included, so a
  warning cut short, one whose numbers couldn't come from one run, or
  the same line on stdout counts as an answer instead. The inherited
  default, an unparseable request, the modeled-floor note and the
  cgroup warnings open differently, and a bare ``REFUSED`` line, a
  leading space and the scheduler's starve line stay outside because
  neither engine opens an answer that way. The split is on newlines
  alone: `splitlines()` also breaks on a vertical tab or U+2028 that
  neither engine prints. The footprint stays the full fixed contract,
  the named budget stays below the cap and no larger than this
  runner's, and the guest's marker stays absent from both streams. The real Python engine's
  two refusals were probed while this was written and their exact
  lines are the committed fixtures; Rust writes the same lines from
  the same format, which the farm's `examples.run.rust` proves live
  rather than this slice claiming it from a fake.
- The text keeps the gate log's shape, because the gate starts this
  check. Headings, the engine's output live where the engine put it,
  the validated count -- plus a line naming a failure the engine's own
  output didn't explain. Captured output is captured as bytes in the
  first place, so a refusal the harness doesn't accept replays
  exactly: text mode's universal newlines had already eaten the
  carriage returns before anything could, and the refusal matchers
  get real newlines to split on.
- `--json` prints one `dagrun-examples-check/v1` document with the
  budgets, the inventory, every result and the cases that didn't run,
  taken when the run ends. The engine speaks on stderr there, live
  rather than captured, so its output can't reach the document's
  stream and a long example doesn't go quiet until it finishes. An
  expected refusal is the exception in either shape, and the help
  says so: the harness captures it because it has to judge it, so a
  refusal it accepts is reported as its result rather than speaking
  live. The profile smoke's row carries the engine's ending as data
  besides, the way every example row does, and the timing record
  names a case the way the document does, raw byte included. A
  failure before there's a verdict answers one
  `dagrun-examples-check-error/v1` document carrying the same words
  stderr got, usage errors included, and only the exact flag before
  `--` earns that document for a line the parser refuses itself.
- Exit 1 is the check failing however it failed, with the engine's own
  code or signal named in the message and the document. Nothing here
  reads the step's code beyond zero or not, so normalizing it costs no
  caller anything and stops an engine refusal impersonating a bad
  command line. A timing record a caller asked for and didn't get
  fails the run with the results still in the document, and an
  interrupt is 130 with the attempted cases timed wherever it
  arrived. One guard covers the whole run rather than the engine call
  alone, the prologue that builds its state included, because the
  signal lands just as well on a heading blocked on a full pipe, in
  the memory-budget read, or in the bookkeeping between one case and
  the next. The run registers its own interrupt answer with that guard
  once there's state to read, which matters beyond the prologue: a
  `try:` line isn't inside its own guard, so a signal on the profile
  smoke's or the engine call's leaves the run altogether and only the
  outer guard can still time what was attempted. A case's clock starts
  before the case is named and it's named before its heading, since
  the other order timed the first case at the host's uptime, and one
  list of outcomes is what both the timing record and the document
  read, so the two can't disagree about a case a signal split.
  The timing record carries an identity rather than a name pattern.
  The shared writer names a record for the runner, the gate, the
  process and a counter, so a retained directory can hold that exact
  name through pid reuse and a second `main()` finds the first
  invocation's record standing there; judging a retry by the names on
  disk let an old record satisfy the verifier for cases that never
  landed, and made the retry write a duplicate when its rename had
  overwritten the old one. The run chooses a token before the emit
  begins instead, the shared writer writes into a staging directory
  this run owns, and the rename lands the record on the one name the
  token gives it, so no other run's name is touched. Every emit
  writes the record fresh and never reads whatever sits in staging,
  because a staged name isn't evidence: reusing it landed a foreign
  or partial file, and worse, it landed the previous finish pass's
  cases when a signal sent that pass round again with the interrupted
  case appended. The finish handler accounts for the active case the
  way the outer guard does and goes round again from the timing
  stage, since an output-gone finish starts with only the recorded
  cases -- the heading that couldn't be written never ran its example
  -- and a signal inside it, at the rename, in the directory lookup,
  on the loop's ``try:`` or after the record landed, shouldn't leave
  the named case untimed at 130. There's no snapshot for a signal to
  land in, and only a signal in the retry too leaves the finish path
  asking whether this run's own record, contents included, is there;
  a record that still can't land is named as a `timing_error` in the
  130 document. The token and the report's own state belong to the
  run, because a signal can send the finish path round again through
  the outer guard. Building the report retries once at 130, while a
  write that was attempted doesn't retry at all, since it may already
  have landed in part or whole, and the record isn't rewritten behind
  a document like that either. An interrupt keeps 130 even when its
  document can't be written, in the budgets and in the engine alike;
  ordinary failures to a full stdout stay at 2, because output that
  can't be written owns that case. Module import stays outside any
  guard, and the guard has two edges outside its own exception table:
  its opening line, where nothing has run, and the return after the
  run finishes, where the work is done and reported. A signal landing
  exactly on either escapes, as a second signal during the reporting
  itself can, and a prologue signal under an abbreviation like
  ``--jso`` answers in text because the parser hasn't finished and
  only the exact flag counts there. A staging directory holding a
  subdirectory survives cleanup, and a killed process can leave an
  empty one in somebody else's timing directory; both want an actor
  or a kill, and the verifier ignores them either way. Those are
  residuals worth naming rather than reasons to widen the slice. A
  stdout that isn't writable is knowable before any work, so
  it's exit 2 with nothing spent in either shape -- JSON mode was
  where that mattered, because progress goes to stderr there and a
  closed stdout used to spend the clean-build sweep first, and the
  question is whether the mode is one of the two writable ones rather
  than whether it's read-only, since access mode 3 isn't and it spent
  the whole JSON run before the document failed -- while a
  full disk or a broken pipe can't be known in advance and keeps the
  ordinary write failure. The profile smoke judges the store it
  got -- no repeated column shadowing the producer's `step`, no extra
  or missing cells. There's no `adv` and no `-C`, because one check
  over the tree this script lives in needs neither.
- The environment stays trusted, deliberately. The outer gate delivers
  the delegated cgroup and the outer run through it, and scrubbing
  `DAGRUN_*` would unbox the nested run the gate delegated. The jobs
  channel is this harness's own control and still doesn't reach the
  engine or its guests.

The package checks still owe their exit codes, and the profile report
is a different question, since its command line lives in shipped
dagrun code. Build-stamped stays expensive for a reason that has
nothing to do with its own lines.

# Acceptance Criteria

The committed cases cover the inventory, the budgets, the refusals and
the command line over a fake engine that honours `text=` the way the
real call does, newline translation included: every spelling the
loader reads beside a fragment that doesn't count, a file outside the
three extensions failing by name in each spelling the review built, a
directory, a FIFO and a broken link failing by name, a hierarchy
deeper than the old walk with a zero cap in it, paths that leave the
hierarchy, a cgroup path that doesn't exist, a cap wrapped in
non-breaking spaces, long runs of zeros in the cap and in a refusal, a
jobs budget of five thousand digits, the text shape word for word
beside a verifiable timing record, the document with both refusals
timed as skips, the producers' refusal lines whole against the sources,
tails, contradictions and line separators they can't write, bad bytes
and carriage returns replayed exactly, the engine's codes and a
signal, an engine that can't start, the profile store judged with its
row carrying the ending, a lost timing record, another run's record
sitting under the shared writer's exact name while a signal lands in
the directory lookup, before the write, after it and after the final
rename, a second `main()` in one process, a signal between naming a
case and the line after it in both places a case is named, a signal on
each line of the prologue in either shape, interrupts at a heading,
in the budgets, in the timing emit once, always and after its rename,
and in a document write, a staged foreign, partial or doubled record
never becoming this run's, an output-gone finish taking its signal at
the rename, on the loop's ``try:`` as well, at the first heading and
after the record landed, every truncation of each producer line from
its opening on beside each known warning, an interrupt answered in
JSON to a full stdout keeping 130 where ordinary failures keep 2,
every bad line doing no work, an abbreviation,
the help, a closed or unwritable stdout spending no examples in either shape, and a
raw byte in a name staying distinct from the six characters naming it
in both records. The first round's thirty-nine of forty-one cases
failed on the original code, and every case a review added fails on the
tip that review judged, for behavioural reasons -- clean-directory
cases are how the timing identity stayed hidden through the first
review, the prologue cases escape as `KeyboardInterrupt`, which is
the defect rather than a harness artifact, and a later review found
the neighbours the ordinary shapes didn't reach: a staged name read
as evidence, an interrupt renamed to 2 by a full stream, a second
budget answer counted only in the producers' exact spelling, and a
descriptor mode that wasn't read-only spending the whole run. Probes past them ran the real Python engine under the
stricter matchers: both refusals at their real budgets and the memory
one at zero, the real profile smoke, and the harness itself over the
shipped linear chain beside the fixed-width example at four CPUs, which
passed, refused and timed as the document said, twice over a retained
timing directory. A sweep puts one interrupt before every executed opcode in the guard,
finish, timing and reporting functions in three shapes, with an
earlier run's record already in the directory under the shared
writer's exact name; the only failures in each shape are the guard's
two edges, its opening line and the return after the run, and every
other firing answers 130 with the foreign record untouched, at most
one record of its own, no staging left, sane durations, a document
that agrees with the record, and no case named on stderr that the
record doesn't hold. Repeated signals in the finish path -- the
writer or the rename interrupted twice or always, a signal in the
handler's own rebuild or in cleanup -- keep the same agreement, with
a named timing error where no record could land.
The Rust producer gets read rather than built here, so its examples
step stays with the farm. Strict mypy covers the touched Python and the
light checkers are clean, but the selected plan itself is still the
farm's, and a gate in position is owed after it. No tool version moves, because this is a repository
script rather than shipped dagrun code, and the commit's
No-Version-Bump trailer says so for the checker, which sees dagrun's
source prefixes move.
