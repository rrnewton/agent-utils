---
title: 'agent-usage-cli: a bad line does no work, and --json answers the refusal too'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
created_at: 2026-12-23T20:12:00+00:00
updated_at: 2026-12-24T03:06:00+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
gives agent-usage only conformance, plus one honest line about cost, and
the cost line was already there: the help says no model call, no session,
no tokens. What a recount found underneath was a parser that read every
option into one bag and let each command take what it liked. Running the
real binary in an empty home, rather than reading for it, `poll --cached`
polled anyway, `daemon --once --provider agy` read every provider,
`daemon --detach --once` started a daemon that ran forever, and
`status --cached --max-age 0` read now because the later flag won. A
provider named either side of another was read and appended twice, since
the parser only dropped consecutive repeats and the polling step doesn't
update its samples inside the loop. An unknown command answered 70 for a
missing HOME rather than 64 for bad arguments, `--json` was ignored by
`path`, `--version`, the detached start and the stop, and every failure
left a `--json` caller parsing stderr. `pace` read a directory as an
empty history and paced it, hung outright on a FIFO, turned a real
history whose name isn't UTF-8 into a name that doesn't exist, and read
February 31 as March 3.

A fresh survey picked this over the neighbours. Across 658 local branches
with a delta since Dec 18 the crate and its guides have no overlapping
branch at all, and it shares no core file with #3405 check-cli-residue,
#3406 embed-userguides-cli or the gh-identity work, while the dependency
checks and the profile chart pull dagrun's selection in behind them, the
standalone check carries the package groups, build-stamp has fourteen
dependents, and the log archive is credential-adjacent at 135 KB. The
number is surveyed rather than inherited: issue files in reachable
history run through 3406 across 2,169 refs, no commit message cites 3407,
and none of the 615 worktrees carried it. That survey is local, so
publication wants the same recheck.

# Design

- One table names the options each command reads, and the parser judges
  the whole line against it before the environment, the cache or any
  provider is touched. An option anywhere else is bad arguments, as are
  `--json` beside `--line` or `--lines`, `--cached` beside `--max-age`,
  `--once` beside `--detach`, a scalar named twice, an unknown command or
  daemon action, and help for a command that doesn't exist or with work
  options riding along. Boolean repeats stay fine, `--provider` and
  `--history` stay repeatable, and every ordinary caller line keeps its
  meaning. The daemon always polls every provider, which the help now
  says instead of letting `--provider` imply otherwise.
- `--json` is the whole of stdout. A failure prints one
  `agent-usage-error/v1` document there, carrying the same words stderr
  got and the exit status, and only the exact flag earns it, because a
  file or provider value spelling `--json` is a value. The short answers
  name themselves (`agent-usage-path/v1`, `agent-usage-version/v1`,
  `agent-usage-daemon-start/v1`, `agent-usage-daemon-stop/v1`), while the
  status object, the poll and history lines, the pace object and the
  daemon status object don't move, since callers already read those
  shapes. The foreground daemon and the guides refuse the flag by name,
  because they print a log and a document rather than an answer.
- `daemon stop --dry-run` names which daemon would get SIGTERM and sends
  nothing, which is the destructive-verb rule at the size this tool
  needs. A detached start answers 75 only where a daemon already runs;
  an unusable cache is 70, as the help always claimed. The daemon
  documents claim only what they've proved, too. A cold review planted
  a directory where `daemon.pid` belongs, and again where `daemon.lock`
  does, and the start still answered 0 with a pid for a child already
  dead, so the parent now waits on the child's own announcement, made
  once it holds the lock and has written that pid, or on the child
  dying first. There's no timeout for a hot machine to miss, and a FIFO
  where a daemon file belongs refuses instead of hanging the wait. The
  child takes ownership of that socket before it opens anything,
  because the next review invented descriptor 3 with nothing inherited
  and watched the lock file take that very number, so the announcement
  closed the lock it had just proved and a second daemon started beside
  the first. It duplicates the named descriptor close-on-exec at the
  door, closes the original, and keeps only a Unix socket, which means
  a number closed at entry stays discarded whatever takes it later. The
  stop field is `signalled` beside `dry_run`, since SIGTERM sent isn't
  the daemon gone and waiting for the lock could mean waiting out a
  poll. A failed `--once` poll exits 70 with the pid file still cleaned
  up, because cron watches the status and nothing else, while a huge
  `--interval` saturates its wake time rather than wrapping negative
  in a release build and polling again at once, forever, so the
  interval keeps no top end worth naming.
- `pace` judges every named file before loading any of them, so a missing,
  unreadable, directory or FIFO config, lanes or history file refuses by
  name at 70. File values keep their exact bytes, a pinned date that
  doesn't exist refuses in the CLI rather than in the shared ISO parser
  that also reads provider replies, and a history that isn't a regular
  file reads as empty while the append beside it refuses, so a FIFO in
  the cache can't hang a poll.

The crate also has a dependent, whatever the component graph says.
vibe-talk links it by path for quota-reset reading and the Codex
app-server handshake, and a caret requirement below 1.0 stops at the
next minor, so `version = "0.2.0"` left vibe-talk's manifest
unresolvable at 0.3.0 outright. Cargo said so when the review asked
it, and the requirement, the lockfile entry, a vibe-talk patch bump
and its changelog heading all move in this commit, since calling this
0.2.1 to keep the plan light would have mislabelled a breaking change
to suit the selector. The graph itself
still can't name that edge: `validation/components.json` holds no
vibe-talk component, its reverse dependencies have to name components,
and inventing one here would be a different change. The selector's
`rs/agent-usage/` rule reaches the Rust group alone, so an
agent-usage-only change still won't pull vibe-talk's suite in. This
commit touches vibe-talk and therefore does, and closing the general
gap belongs to whoever next owns the selector rather than to a slice
that would select every group by touching it.

What's left stays recorded. There's no `adv`, because eight everyday
commands don't need a tier to hide under, and no `-C`, because there's no
project to find; the cache comes from the environment the guides name.
The help is still hand-written beside the option table, so the two can
drift where a test pins the table's behaviour but not the page's words,
and `--once --json` has no answer beyond the refusal, since giving the
foreground daemon a document means deciding what a log stream owes a
script. The drifts the review could already see didn't wait, though:
the positional `version` command stands in the usage lines,
`help help help` refuses, a pinned `+99:99` offset refuses beside the
leap second that stays, and the age arithmetic saturates so a crafted
history at `i64::MIN` doesn't panic the report. That last one isn't a
judgement of the stored format as a whole, and nothing here claims it
is.

# Acceptance Criteria

Binary tests drive the real program in an isolated home with no provider
login anywhere, the ordinary form beside every refusal: bad lines at 64
with no history written and no daemon started, an unknown command with no
HOME, a provider appended once, error documents whose words match stderr
at 64, 70 and 75, a value spelling `--json` earning nothing, the named
path and version documents, a directory and a FIFO refusing where a real
non-UTF-8 history reads, February 31 refusing beside a leap day that
passes, and a real daemon started, refused a second time, stopped dry,
proved still running, then stopped. All four cases failed on the original
code first. The successor's cases sit beside them: a failed `--once` at
70 with the ordinary cron form at 0, an invented readiness descriptor
naming the first free number beside a real file and a real socket at
that same number, a detached daemon at the largest
interval proved running and then stopped on one poll's samples, a
directory and a FIFO where each daemon file belongs, `signalled`
without a `stopped` key, the help and offset refusals beside the forms
that still pass, and a crafted `i64::MIN` sample through both status
forms. They failed against the reviewed code first, apart from the
FIFO daemon files, which hung it rather than answering wrongly.
agent-usage moves to 0.3.0, breaking as a minor below 1.0 because lines
the old parser ignored parts of now refuse, with the manifest, both
lockfiles, every changelog and both guides moved together, and
vibe-talk takes a patch bump for the pin that earns it. A patch rather
than a `No-Version-Bump` trailer, because the manifest counts as tool
code and this repository patch-bumps basically every commit that
changes it; the library surface vibe-talk calls didn't move, so
nothing a reader sees did either.
