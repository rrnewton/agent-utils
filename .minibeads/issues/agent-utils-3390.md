---
title: 'memory-floor-cli: --json answers a refusal too, and the verdict is always JSON'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T13:07:06+00:00
updated_at: 2026-12-23T13:55:15+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
puts `scripts/memory_floor.py` with validation, among the commands agents
experience rather than install, and the shared contract says `--json`
prints its record on stdout and nothing else, errors included. This reader
looked conformant already, because its verdict has always been one JSON
line. That line is a contract other programs parse, so it shouldn't move,
but a refusal beside it was prose alone, and `--json` itself didn't parse.

Probing it found the sharper things, and they're all the same shape: the
contract in the file header wasn't true at its edges. A file that exists
but is malformed is supposed to refuse with exit 2, yet undecodable bytes,
an integer past float and an integer past the conversion limit each raised
a traceback at exit 1, three cases the slot manager's reader of this
contract already fails closed on. The cold review found two neighbours
that reader doesn't cover either -- nesting past tomllib's recursion and
a home expanduser can't determine -- beside a `poll_s` either wait could
crash on and writes nobody checked. Finite inputs could overflow the
comparison itself, so the line called JSON carried `Infinity`, and a floor file whose name isn't
UTF-8 put a lone surrogate in `source`. An empty `--config=` read the host
file and an empty `--meminfo=` the real /proc, which means a script with
an empty variable judged another host than the one it named.

A fresh survey picked this as the next slice rather than the residue list.
Across 621 local branches with a commit since Dec 18, the reader and its
tests have no overlapping branch at all. The gate loads it as a library
and the slot manager reimplements the file contract, so the slice doesn't
touch either caller or change what a valid file means. Agent-usage still
drags a version copy into 21 branches' manifest and lock, the planner and
wrkviz overlap other work, and gate and validate (77), local-ci-hub,
wrkslots (174), vibe-talk, farmd (205) and agentctl (113) are all crowded.
Repository infrastructure as a component is busy, because it owns most of
`scripts/`, but this slice moves three files in it beside the shared root
changelog.

The number is surveyed rather than inherited. Across 2,109 refs, issue
files that have ever existed in reachable history run through 3389, no
commit message cites 3390, and none of the 564 worktrees carries a 3390
file. That survey is local, so publication wants the same recheck.

# Design

- The default verdict line doesn't move: same keys, same exits (0 admit,
  78 not yet, 2 malformed), because live callers parse it without a flag.
  `--json` adds `memory-floor-verdict/v1` and the command, and a refusal
  answers one `memory-floor-error/v1` document carrying the command, the
  exit code and the same words stderr got. Only the exact flag before `--`
  earns a document for a line the parser itself refuses, so
  `--config=--json` stays an inline path and `--json=1` stays a usage
  error; an abbreviation still works on a line that parses. The command
  in that document comes from the parser's own state, so `--bogus check
  --json` names check, which argparse parsed before refusing the extra
  word, while `bogus check --json` names none.
- `wait` streams rather than buffering a document nobody can act on. Each
  changed verdict is a line of its own, judged whole rather than by the
  margin alone, and a floor that goes malformed mid-wait ends the stream
  with the error document instead of leaving a caller to guess why the
  lines stopped. `poll_s` is clamped in `load_config`, to 0.1 through
  60 seconds with 0 still taking the default, because the gate caches
  that value at startup and sleeps on it itself: a fix in this script's
  wait alone would leave the gate crashing on `poll_s = 1e308`. The
  ceiling sits well under the gate's 300-second error persistence, and
  clamping rather than refusing keeps a `check` from failing over an
  interval it never uses.
- Every malformed input the header promises exit 2 for now gets it:
  undecodable config or meminfo, the plain `ValueError` tomllib lets
  through past the digit limit, integers float can't hold, nesting past
  the parser's recursion on any key, and a `~user` path whose home
  doesn't exist behind either flag or either environment variable.
  Output that can't be written exits 2 too, whatever the verdict was --
  a full disk or a broken pipe under a verdict, either document or the
  help, with the reason on stderr and the refusal still there in its
  ordinary form -- so the exit vocabulary stays 0, 78 and 2. A stderr
  that fails doesn't move an exit the product already earned. A floor
  and need that overflow the comparison refuse too, which fails closed
  the way a malformed floor does; the gate already treats an unreadable
  floor as not admitted and refuses cleanly if it persists. Names that
  aren't UTF-8 are shown byte-escaped in documents and on stderr, and a
  corrupt file doesn't choose how long its refusal is. The descriptor
  writer has to use `backslashreplace` for that, since that's the
  handler Python gives stderr: the delta review caught
  `surrogateescape` putting the raw byte back for an unrecognized word
  that isn't UTF-8, which argparse writes as it arrived rather than
  repr-ing it, so the document and stderr stopped saying the same
  thing and plain mode's ordinary form wasn't UTF-8 either.
- A path somebody named must not be empty, and both empty flags are named
  in one answer before any work runs. An empty environment variable still
  reads as unset, deliberately: the other reader of this contract has it
  that way, and timers export blanks they never meant.

What's left stays left, and it isn't because the two readers currently
match. This slice won't tighten the file contract from one side --
`version = true` and `1.0`, `poll_s = 0`, duplicate meminfo lines and a
MemAvailable above MemTotal in a planted hook all judge here as written.
The disagreements already there stay recorded instead of quietly
absorbed: wrkslots clamps a floor that overflows the comparison to
MemTotal and answers a zero budget where this reader refuses the file,
it takes the first `MemTotal:` line and rejects a float total outright
where this one takes the last and accepts the float, it never reads
MemAvailable at all, and its reader still raises on the nesting and
home cases above. Widening this slice into that crowded file isn't its
job; whoever reconciles the contract owns those. `wait` on a need that
can never fit
still polls, since the config reload is the documented way an operator
rescues it, and the gate's own wait already starts such a job with a
warning. There's no `-C`, no discovery and no `adv`: two commands over a
per-host file don't hide a daily one.

# Acceptance Criteria

The tests drive the script as a subprocess and read every document back
as a strict caller would, since Python's loader accepts `Infinity` and
hands a lone surrogate back as a character. They pin the default line's
exact keys beside the versioned one, admit and not-yet, usage and runtime
refusals with stderr asserted, a line naming no command, the spellings
that don't earn a document, both empty flags together, undecodable files,
the three unrepresentable floors, a margin that overflows, a name that
isn't UTF-8, and refusal lengths a corrupt file can't stretch. Cases
drive `wait` for real, reading its first line before they move the host
under it -- to admission, to a malformed floor, to nesting past the
parser, to a total that moves without the margin doing, and under a
huge poll turned on mid-wait, where sleeping the clamped minute rather
than exiting is the assertion. The review round also pins the poll
`load_config` returns, since that's what the gate consumes, stdout on
`/dev/full` and on a broken pipe for the verdicts, both documents and
the help with stderr's own failure beside them, and the command name
behind a bad word against a bad positional, and an unrecognized word
that isn't UTF-8 -- behind a valid line, as a positional and in front
of the command, with plain mode beside them -- where the document's
message has to appear in stderr and no raw byte may. Twelve cases
failed on the original code first, the seven review-round cases failed
on the reviewed tip, and that last case failed on the tip the delta
review refused.

No tool version moves, because repository infrastructure doesn't carry
one. A delta review comes before any farm run -- neither reviewed tip should
farm -- and the farm owes the selected validation, which is where the
gate admission tests and the whole-tree
types step run. A gate in landing position comes after that, and this
slice doesn't claim it.
