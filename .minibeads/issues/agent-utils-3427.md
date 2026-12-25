---
title: 'rust-only-smoke-cli: the functional smoke judges a known answer whole, and a relative binary directory works'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T03:43:17+00:00
updated_at: 2026-12-25T10:04:51+00:00
closed_at: 2026-12-25T10:04:51+00:00
---

# Description

[galaxy-preview mu-shadow] The Rust-only functional smoke is the next
light CLI slice, and its lead finding is that the known answers
weren't really being checked. The assertions trusted a prefix, so a
dirsize that totalled 80 bytes passed for 8, ten agents passed for
one, `count=420` passed for 42, a planner that named PR 10430 and
`src/shared.rs.bak` passed for 1043 and the shared file, and herdr-run
printing NOT ALLOWED passed the check that's supposed to prove it
admitted `git status`. The flows themselves were real; the verdict
resting on them was thinner than it read, which matters more here
than in an ordinary script, since this smoke is the authoritative
claim that the Rust-primary tools work with no Python present.

The documented host run didn't work either. Both the script and the
Containerfile spell it `BIN_DIR=rs/target/release`, and dagrun and
herdr-run run in their own scratch directories, so the relative
directory stopped meaning anything the moment those flows changed
directory. Whoever ran it by hand got two failures that said nothing
about either tool, while the DAG job happened to pass an absolute
path and never saw it.

The rest followed the same habit of trusting a shape nobody had
judged. `--help` named a binary directory, so asking for help ran
every flow against a directory called --help, and extra arguments
were ignored. An empty PATH entry means the current directory, but
the interpreter scan skipped it, so a python3 sitting where the smoke
ran was invisible; `python2`, `python2.7` and `python311` weren't in
its spellings at all, while a plain file, a directory or a broken link
named python3 counted as an interpreter. A missing fixture read as a
run of tool failures, and a pinned command that wrote the wrong bytes
still counted, because only the file's existence was checked.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. No branch among the 706 with a delta since
Dec 18 touches the smoke or its test, and the real selector prices
these four paths at 51 steps, listed exactly in the packet. The
wrkslots shadow helper looks quiet on its own and isn't: its version
bump reaches 395 recent branches. The source fingerprint stays
global by design, the Node provisioner prices at 281 steps through
both browser suites, the validation adapters at 112 through their
dependents, and a new load-generator test still needs the cross
graph that 39 recent branches carry.

The number came from the survey starting at 3426, which #3426
tick-deliver-cli already holds. It covered 2,224 refs and 671
worktrees, beside 24,563 agentctl files in every queue state, 12,124
scratch notes and 22,286 lane directory names. I rechecked at 10:40
PM ET on Dec 23 — local origin/main still 8b20378e21ab, 24,567
agentctl files, #3427 only where the #3426 claim and packet said the
next survey wants it or later — and claimed 3427 in the queues before
touching any code. The next survey wants #3428 or later, checked
fresh.

# Design

A known answer is judged whole. Two helpers carry the JSON cases, so
a scalar has to end where JSON ends it and a string has to close its
quote, in compact and pretty spacing alike. The text lines keep their
own shapes: the ACTION line starts the line and its count ends at a
space, `ALLOWED: program=git subcommand=status` starts the line it
proves -- admitting `git push` isn't admitting `git status`, and the
check always prints the subcommand -- the declared team ends at a
space, and `check: OK` is the whole line. Nothing here
parses JSON, since the smoke runs where only a POSIX shell and the
ordinary tools exist; it just stops accepting a longer answer that
starts the same way.

Both directories become absolute before any flow runs, read from the
caller's directory, so the documented host run of the smoke itself
means what the caller meant. A relative `--bin-dir` through the
checker doesn't, and this slice doesn't pretend otherwise: the
checker checks its candidates from the caller's directory and then
runs the smoke from the repository root with the candidate spelled
as given, so through the checker a relative directory means the
caller's only from the repository root, for `BIN_DIR` in the
environment as much as for `--bin-dir`. The Notes record that fix
as owed. The whole command line is judged first, too. `-h` and
`--help` alone print the usage with defaults, examples and exit codes; extra, empty
and option-like words refuse at exit 2, with `./-name` named for a
directory that really starts with a dash, and an environment variable
set but empty refuses rather than falling back to a default it
resembles. There's no `--json`, because the per-tool lines and the two
verdict lines are the output.

A missing fixture refuses at exit 2 and names itself, since no flow
can say anything about a tool it couldn't set up for, and the list
names every file in the fixture tree rather than the ones a flow
reaches first: a missing timeline or slot record would otherwise
read as a wrkvizd or wrkslotsd failure. The test walks the tree, so
a fixture added later can't slip past the list unnoticed. Each
flow's own setup joins its chain rather than failing silently beside
it, and a binary directory that's really a file says so instead of
claiming it doesn't exist. A missing binary stays a flow failure,
though: that's the answer the smoke
exists to give. The scratch directory is checked before it's
used, and an interrupt or a termination exits with its own status
instead of cleaning up and carrying on.

The interpreter scan follows the spellings the meter's
`is_python_name` removes, as #3405 check-cli-residue redefined it:
`python` or `pypy`, an optional version of digits separated by single
dots, and an optional single lowercase letter, `-config` or `-dbg`,
so `pypy3`, `python3-config` and `python3x` count while
`python.12`, `python..3` and `python3.` don't. The smoke can't import
the meter, since its whole job is running where no interpreter exists,
so the scan is a second copy and the test has to make drift loud. It
imports the meter to sort its candidate names rather than restating the
verdict, and it pins the definition the shell was written against:
the assignment that compiles the expression as its syntax tree
beside the runtime expression and flags, the predicate whole, the
bindings of `_INTERPRETER`, `is_python_name` and `scrubbed_path`,
and every filter in the scrub that calls the predicate, which goes
in as its whole syntax tree rather than as a list of the conditions
known today.
Sorting alone wouldn't do it, because a corpus catches a redefinition
only where the redefinition crosses a name the corpus already holds:
a `-abi3` or `-static` suffix, a `cpython` stem, or an extra acceptance
in the function's body moves no name the corpus holds. The predicate
alone wouldn't either, since the scrub is its sole caller and a
`graalpy` condition there, a separate continue, or normalising case
or a `.exe` suffix where the name arrives would drop names the smoke
keeps, while a `functools.wraps` wrapper over either function would
leave the pinned source standing and run other code. The compiled
pattern at runtime wouldn't carry the alarm either, because the gate
runs Linux: an `.exe` suffix or case-insensitive flags added only
where `os.name` reads `nt` would show exactly the pinned pattern
here, whether the branch sat in the one assignment itself, in a
variable it reads or in a helper that compiles for it, so the
assignment has to hold the compile itself, with an explicit
`re.UNICODE` as its one other form. So a move in the
pinned definition reds by name until somebody re-syncs the scan and
updates the pin together, while the corpus proves the current
translation. This isn't a pin on the whole meter, on purpose:
`_probe_environ` and the rest of the probe environment sit outside the
alarm, as do deliberately dynamic moves such as a `setattr` rebinding
or replacing a builtin or import the pinned code resolves, because
those aren't how an innocent edit drifts.
Empty PATH entries are included, trailing colon and all, and the split runs with pathname expansion off, because an
entry called `a[1]` is that directory rather than whichever sibling
an expansion lands on. Only an executable file counts, because a
name nobody can run isn't an interpreter, and `pythonic` stays
clean. A directory entry that's searchable but unreadable fails the
environment flow by name instead, since command search needs only
`+x` while the glob needs `+r`, so a runnable python3 there is one
the shell will happily run and the scan can't see; an empty entry
whose current directory is unreadable does the same. The line says
the smoke couldn't read the entry, rather than claiming it found an
interpreter it didn't see. Nothing else moves: a
readable-but-unsearchable entry, an entry with neither permission,
a missing entry and a file entry can't hand the shell a command,
and the scrub already drops a directory it can't iterate. The shell
spells its digits and letters out rather than ranging them, since a
range follows the locale's collation and the meter's ASCII classes
don't, so a non-ASCII digit or letter stays kept in any locale.

Compatibility is the point for a script the DAG and the container
both call, so the argv, the defaults, the environment variables,
both verdicts and the exit codes of a real run don't move, and the
per-tool lines keep their shape; the environment line now says "the
meter's spellings" rather than listing a subset of them. The one
behaviour a caller might notice is a failure where a tool's answer
was wrong in a way the old assertions couldn't see, or a setup
refusal where the fixtures aren't there.

# Acceptance Criteria

- A wrong answer that shares a prefix with the known one fails its
  flow, for counts, booleans, paths, names and the admission line
  alike, the admission line names the subcommand it claims, and
  compact and pretty JSON both still pass.
- The documented relative `BIN_DIR` and `SMOKE_FIXTURES` run every
  flow, dagrun and herdr-run included, and the positional directory
  still wins over the environment.
- Help runs nothing and makes no scratch, and a command line the
  script can't use refuses at exit 2 before any flow.
- An empty PATH entry finds an interpreter in the current directory,
  the spellings the imported meter removes all count and the names
  it keeps don't, a move in the pinned definition -- the assignment
  that compiles the expression, the predicate, their bindings or
  every filter in the scrub -- reds on the pin in the test until
  the scan and the pin are re-synced
  together, with `_probe_environ` and the probe environment outside
  the alarm on purpose, a PATH entry
  isn't pathname-expanded into its sibling, and an unrunnable name doesn't count. A searchable but unreadable
  entry, an empty entry in an unreadable directory included, fails
  the environment flow by name without claiming an interpreter,
  while entries that can't hand the shell a command stay clean.
- Every file in the fixture tree, removed one at a time by a test
  that walks the tree, refuses by name at exit 2, while a missing binary
  and a wrong pinned-command output stay flow failures, and the
  systemd-scope signature still reads BLOCKED rather than FAIL.

# Notes

Fixtures drive scripted fakes on a PATH holding only the ordinary
tools, so nothing here proves the real release binaries, the slim
container, or cpuset-alloc's real scope refusal on a host.

The checker fix is owed work, recorded here rather than taken in this
slice, since another live branch carries the checker and a fifth
path would cost this slice its disjointness. `run_functional` in
`scripts/check_rust_only.py` hands the smoke the caller's whole
environment and never scrubs PATH, although `scrubbed_path` sits in
the same file, and it passes its candidate through spelled as given
while running the smoke from the repository root. Fixing it means
scrubbing PATH for the smoke and resolving the candidate before the
change of directory, with cases for an ordinary PATH and for a
relative `--bin-dir` from another directory whose `bin` isn't the
root's. Until that lands, the DAG's `rust.rust-only.check` will red
on the environment flow whenever the staged tree happens to hold
release binaries and the step's PATH is ordinary. The functional
half either skips by name, or the environment flow is the only
failure, with a BLOCKED cpuset-alloc under its systemd-scope
signature allowed beside it, and the base does the same. That's what
makes this ownership naming rather than a regression; a tool
failure, or an environment red the base doesn't share, would be the
real signal. Nobody should read the predicted red as a tool failure,
or a skip as proof.

The coupling this issue recorded is settled in the combined tree.
#3405 check-cli-residue redefined `is_python_name` as a regular
expression over `python` and `pypy`, with an optional dotted version
and an optional single-letter, `-config` or `-dbg` suffix, without
touching the smoke, and the paths don't overlap outside
`CHANGELOG.md`, which is exactly why nobody would have noticed: the
old scan missed `pypy3`, `python3-config` and `python2.7-config`
while counting `python.12` and `python3.` that the meter keeps, and
its cases hardcoded the old spellings, so a green gate would have
shown none of it. Whoever landed second owed the re-sync, and this
batch is second, so the scan now follows the new meter in POSIX
shell, while the cases read the meter and pin the assignment that
compiles the expression, the predicate, their bindings and every
filter in the scrub, since reading the meter alone would let a shape
the corpus doesn't hold -- or a filter in the predicate's sole
caller, or a platform branch the gate's Linux never compiles --
sail through green. Its `run_functional`
still hands the smoke the caller's environment and the candidate as
given, which is the checker fix above and stays owed.

Whoever lands this still owes one run against built binaries,
including the relative spelling, with PATH scrubbed of Python so the
environment flow can mean anything. Spelled out, that's the smoke
itself from the repository root --
`BIN_DIR=rs/target/release SMOKE_FIXTURES=validation/rust-only/fixtures
sh validation/rust-only/smoke.sh` -- on a PATH holding the ordinary
tools and no interpreter, or the checker invoked by an absolute
interpreter path on that same scrubbed PATH, from the root. A plain
`scripts/check_rust_only.py --functional` on an ordinary PATH can't
go green as written today, and the issue no longer promises it. The
Containerfile wasn't touched either: its entrypoint takes no
arguments and gets the defaults, and the image has no interpreter to
scrub.

One limit stays and is worth naming plainly. The assertions judge
fields, not their binding to each other, and not the whole document.
A planner that gave `refire-stale-gate` to 1043 instead of 942, with
`src/shared.rs` on a different edge, would still pass, as would a
tick whose count was 420 while its title happened to carry
`count=42`, and a wrong field nobody named passes too. The fixture
title can't do that today, and binding the planner's action to its
PR wants a JSON reader the container deliberately hasn't got, so
the wording is sharpened and the mechanism stays. The JSON helpers
also fit the spacing the real emitters produce rather than JSON in
general: a space before the colon, or a CRLF after a last scalar,
isn't accepted.

## Landed in part — the smoke is delivered, the checker fix isn't

[galaxy-preview] This issue stays open, on purpose. The smoke landed in
`8bd03ef5fdc2a4b4456e2ff54a95b338b09d411d`, beside the meter re-sync in
`6ec6e765ccc9d96d5db163a70438570e43e17048`, and the acceptance criteria above
are delivered. The one admitted gate is the landing credit, not any standalone
farm: run `1798172592296439842-dec2c309` passed 143 of 143 selected steps on
`c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a` (tree
`ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_rust_only.py` passed 85 cases and
`rust.rust-only.check` passed its meter half, with 8 of 8 Rust-primary
dispatched tools running with no Python on PATH.

The functional half was skipped by name, though, and nobody should read the
skip as proof. The step printed `SKIP functional smoke: release binaries not
built in .../rs/target/release`, so no scrubbed run against built binaries has
happened, in either spelling: not the smoke itself from the repository root
with `BIN_DIR=rs/target/release` on a PATH with no interpreter, and not the
checker by an absolute interpreter path on that same scrubbed PATH. The slim
container and cpuset-alloc's real scope refusal are equally unshown.

What keeps this issue open is undelivered work, not only unverified work. The
checker fix recorded in the Notes is still owed exactly as written there:
`run_functional` in `scripts/check_rust_only.py` hands the smoke the caller's
whole environment and never scrubs PATH, although `scrubbed_path` sits in the
same file, and it passes its candidate spelled as given while running the smoke
from the repository root. Fixing it means scrubbing PATH for the smoke and
resolving the candidate before the change of directory, with cases for an
ordinary PATH and for a relative `--bin-dir` from another directory whose `bin`
isn't the root's. Until that lands, the DAG's `rust.rust-only.check` will red
on the environment flow whenever the staged tree happens to hold release
binaries and the step's PATH is ordinary, and the gate above avoided that red
only by skipping. Close this issue when the checker fix lands with its cases,
or when that work gets its own issue and this file names it.

## The checker fix, in this change

[galaxy-preview] `run_functional` now gives the smoke the meter's own
environment rather than the caller's whole one, and it makes its
candidate absolute while the caller's directory still gives a relative
spelling its meaning, so this issue closes with the change that carries
the fix. The smoke's PATH is a shim of symlinks to everything ordinary
on the caller's absolute entries except the interpreters in
`is_python_name`, and no engine switch, interpreter variable or shell
startup file travels beside it, because a PATH-only scrub would have
left an absolute `$AGENT_UTILS_PYTHON` in reach of the very run that
claims no Python is present. Empty, relative and unreadable entries
drop out with the scrub, and the scrub now claims a name only for an
executable file, as the smoke's scan already did, since a plain file
named `sh` first on PATH used to leave the shim holding a dead shell
where command search would have skipped past it; the pinned definition
in the test moved with it, which aligns the two readers rather than
drifting them, and a missing PATH means the system default a
shell would use instead of an empty shim, and the named skip still
comes first, since a run that does nothing needs no shell to do it
with. The root becomes absolute beside the candidate, so the fixtures
and the smoke itself can't be reinterpreted by the change of
directory either, and a `$BIN_DIR` set but empty refuses at exit 2
rather than quietly naming the caller's directory, while `--bin-dir`
still wins over it. Nothing else moves: `--functional` keeps its argv,
the default directory, the smoke's own exit with signals mapped above
128, and the Containerfile, whose image has no interpreter to scrub.

The cases drive the real checker and the real smoke from another
directory, which the ones above couldn't do. The repository root holds
a complete `bin` of its own whose tools answer nothing, so `bin`,
`sub/../bin` and a link to it each have to mean the caller's in either
spelling or the decoy runs and the tool flows fail. Interpreters in
several spellings sit in the same directory as the ordinary tools for
the DAG's own shape, an ordinary PATH with the default binaries
included, and one flow fails on any interpreter variable the checker
let through, since the smoke's environment flow reads PATH alone.
Scripted fakes are still the committed evidence, though. No run
against built release binaries has happened in either spelling, and
the slim container and cpuset-alloc's real scope refusal stay unshown;
a gate whose staged tree happens to hold release binaries would now
run the default spelling for real instead of skipping or redding on
the environment, and whoever judges that gate should say which of the
two it did.
