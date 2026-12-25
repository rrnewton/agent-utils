---
title: 'log-archive-cli: --list judges what the run judges, and --json carries every action'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T01:40:00+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The agent log archive fetcher is the next
light CLI slice, and the lead finding is that its inspection step
didn't inspect the things a run refuses. The README tells a new user
to run `--list` before the first transfer, but `--list` skipped the
archive's privacy check and never walked a destination chain, so it
approved a world-readable archive and a destination reached through
a symlink that the run itself then refused. The fetcher's transfer
half was already careful — excludes for credentials, sealed receipts,
capacity reserves, bounded children — so this slice doesn't move a
transfer, a receipt or an exclude. It fixes the line, the readers and
the streams around them.

Probing the old code over a private fixture found the rest quickly.
`--help --bogus` printed help at exit 0, because help short-circuited
the parse where `--bogus --help` refused. `--history
--min-free-bytes 0` slipped past a falsy check, `--list` ignored a
mode and a reserve somebody had spelled, a second reserve silently
won, and `int()` accepted `1_0`, `+5` and a leading space as byte
counts. `--json` didn't parse at all. A closed pipe traced back from
`--list`, a history that wasn't UTF-8 traced back from the reader
that was supposed to name it, and a broken progress stream killed a
run whose receipt was still open, before its log could seal.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather than
the repository alone. Across 699 local branches with a delta since
Dec 18 the fetcher and its tests have no overlapping branch at all,
and the real selector prices the slice at 45 steps. The fingerprint
and the engine resolver price at 413 each, since everything ships
behind them; the node provisioners land near 300; the profile report
is 62 but four recent branches carry its shipped dagrun code; the
namespace init is protocol whose stdout belongs to its command; and
`slot_root.py`, the other 45, is a library rather than a command.

The number came from the assigned survey starting at 3421. It covered
2,216 refs, every commit message and 664 worktrees, beside the
agentctl records, purposes and pending, in-flight and processed
queues, the scratch notes and the lane directory names. #3421
nested-worktree-caches was already spent, and nothing claimed #3422
in any source, so I claimed it in the coordinators' queues before
touching any code. A full scratch walk still wasn't practical, since
those cold trees run to about 120 GB, so the scope is where
assignments actually live. The next survey wants #3423 or later,
checked fresh.

## What changes

- `--list` judges the archive state it can see, in read-only form,
  and the archive is judged before its configuration is read on every
  action. That state is the privacy, every selected destination and
  partials chain, the runs and state directories where they exist,
  the lock and `latest` types, the history schema, and whether the
  archive can hold directories it doesn't have yet. Getting the
  reset set right matters here, because a run resets some directories
  to 0700 on its way in: the list shouldn't refuse a runs directory
  at 0500 that the run would simply repair, or approve a missing
  partials leaf under a 0500 intermediate that nobody resets. The
  list doesn't require rsync, du, ssh or agentcloudctl, because
  inspecting a configuration shouldn't need the tools that would move
  it, and it can't promise the rest of a run -- a free lock, answering
  sources, capacity, a backfill that finds no damaged receipt, a
  destination whose contents can be read, or an archive nobody
  changes after it looks. Its text tables didn't move
  by a byte. `latest` and the partials chains refuse before a receipt
  exists on a run, too, where a stale regular file used to cost a
  completed run its document and a symlinked partials directory
  became an `internal_error` per operation.
- The whole line is judged before anything reads an archive. One
  action belongs on it: `--list` takes only the selectors, the
  history commands take no fetch option, and `--min-free-bytes`
  belongs to a fetch or a dry run, since a presence check transfers
  nothing for a reserve to judge. No flag or selector repeats, a
  reserve is plain decimal digits with leading zeros counting for
  nothing, and help rides in
  the parse result, so a valid line can still ask for it while a bad
  option beside it refuses. A refusal quotes and cuts a word carrying
  controls or running for pages, so one argument can't forge log
  lines or size the answer. Config fields get the same treatment,
  because a quoted field carrying a newline could forge one just as
  easily.
- `--json` prints one `log-archive/v1` document on stdout for help,
  the list, the history, a backfill and a finished run, with nothing
  else there. Progress and warnings go to stderr, children were
  already captured, and the run log keeps both either way. A refusal
  answers one `log-archive-error/v1` document with the same words
  stderr got and a kind a caller can branch on, and only an exact
  `--json` standing as a flag earns it, because `--machine --json`
  selects a machine. History rows stay strings, blanks included,
  since a blank legacy metric the fetcher never knew shouldn't become
  a number on its way out. They aren't the file's exact bytes, because
  the TSV parser has already unquoted a quoted field, and display
  isn't judgement: a damaged history still shows for diagnosis while
  a run and the list refuse it. The backfill reads the history inside
  the lock, so its count and its rows are one observation. Names that
  aren't UTF-8 keep one escaped spelling everywhere -- the document,
  the log, the warnings and the manifest -- because log archives are
  exactly where strange filenames accumulate.
- The history is read once, through a descriptor that won't follow a
  symlink, and display works from those bytes. The old printer parsed
  the file and then read it again to write it, so the header it
  approved and the bytes a caller got could be two different files.
  Both that reader and the config reader open non-blocking, so their
  `fstat` can judge a FIFO at once instead of waiting for a writer.
- Output answers for itself, including output whose reader simply
  stops. A stdout that's closed or open for reading refuses before
  any work, and a final answer that can't be written is exit 2 with a
  named reason. Progress is genuinely best-effort: the run header
  sits inside the region that guarantees finalization, a reader that
  accepts nothing for ten seconds stops taking progress (the bound is
  on silence, so a slow reader that keeps draining never trips it),
  finalization under ignored signals doesn't wait at all, and an
  interrupted stream counts as broken rather than getting another
  chance. The log goes first and stays complete, and lost progress
  doesn't change a run's exit. Once the first answer byte may have
  landed, a refusal can't owe stdout another document, so a signal
  during a large final document leaves half of it, a stderr note and
  the exit. An error document is a final document too, so the refusal
  guards its whole ending -- the note included -- because a small
  document blocked on a pipe a stopped reader had already filled used
  to escape from the ``except`` handler as a traceback. A signal while
  a receipt is open seals it at exit 1, and an interrupt anywhere else
  is 130 where SIGTERM there is 143. That exit doesn't come from the
  results alone, because a signal during the last progress line --
  which can poll a full pipe after its result landed -- leaves no
  incomplete result for finalization to invent; the summary now
  learns that the run stopped, so its status fails while the counts
  stay the results' own. A directory nobody can look
  inside is named in its own refusal, rather than a history file or a
  lock that may not exist. A destination or partials leaf a run
  resets still lists cleanly at 0400, and the run now repairs an
  existing destination before it scans one, since capacity is judged
  by expected growth and a nonempty leaf at 0400 used to defeat that
  scan long before the transfer would have reset it. A reserve that's
  already breached refuses on the disk alone, so it neither repairs a
  leaf that's there nor creates directories for a run it's about to
  refuse. An empty history shows as
  present with no rows instead of an unsupported schema the list had
  just approved.

## What deliberately didn't change

There's no `adv` and no `-C`, because the fetcher is installed beside
the archive it serves and finds its configuration there by design.
The text shapes didn't move: the list tables, a missing history's
header and an ordinary refusal are byte-identical to the old code's
over the same fixture, with only the help growing. Apart from
repairing an existing destination before its scan, the transfer,
the default excludes, the capacity arithmetic, the receipt layout
and the history schemas are untouched, and no tool version moves,
since this is a repository script rather than a shipped tool.

The residuals stay stated. A check-to-transfer race remains where it
always was, because another actor can swap a destination component
between the judging and rsync's own walk, and closing that honestly
wants directory descriptors throughout. A progress stream that
breaks also doesn't stop the transfer, deliberately: the log file is
the record and the receipt should seal, but a caller who pipes a
fetch into `head` gets the whole fetch anyway, and a reader that
stops costs the run its ten-second silence bound once per stream.
The list also doesn't walk the receipts a backfill would, so a
damaged one is still a run-time refusal the promise names rather
than hides, and it doesn't walk a destination's contents either: an
unreadable directory nested inside one stays a run-time failure,
while only the leaf in the judged chain gets repaired.

## Evidence

The file runs 126 cases over local fixtures and the fakes it already
owned. The first pass added 36 beside the fetcher's 42, 26 of them
red against the old code, and a cold review of that tip found the
blocked-stream endings, the FIFO hang, the list's remaining gaps and
the non-UTF-8 records. Its 28 further cases cover a full pipe at the
header, a full pipe during the run under either signal, a signal
during a large final document, twelve archive states the list now
refuses without mutating anything, and the smaller corrections; 27
of them failed against the reviewed tip, and the remaining one is
the guard that a directory a run repairs still lists cleanly. The
pipe cases wait on observable states rather than durations, so a hot
machine changes which equivalent moment a signal lands in and not
the outcome. A further review found the one ending that pass missed,
a signal while the JSON error document blocked on a pre-filled pipe;
its ten cases cover that refusal under either signal for a bad line
and an unsafe archive, the unsearchable directories and the leaf a
run resets, and the empty history, with nine of the ten red against
the reviewed tip and the leaf as the guard. A third review attacked
that leaf judgement and the new exit sentence, and both claims
failed: the destination is scanned before it's reset, and a signal
after the last result sealed a complete receipt at exit 0. Its ten
further cases cover the repaired leaves, a breached reserve that
touches nothing, and a run stopped by either signal or an internal
error after its last result, with six red against the reviewed tip
and the rest as guards. The stopped-run case lands its fault in the
progress line rather than through a pipe tuned to fill under it,
because a gating case shouldn't depend on getting scheduled inside
the product's ten-second silence bound; a local probe proved the
real full pipe under both signals instead. Nothing
here proves a remote fetch, a real ssh or agentcloud transport, or a
cron line on another host, and whoever lands this still owes one
real `--check-sources` and `--json --list` against a live archive.
The selected 45-step plan is the farm's, held until a cold review
says READY at the tip.

## Resolution

[galaxy-preview] The slice landed in
`17ed47e71308c5e4a03df88424d0ffd290055be5`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_agent_log_archive_fetcher.py` passed
126 cases inside `python.repository-infrastructure.test`, which passed whole.

What stays unverified is live proof, and it's still owed: one real
`--check-sources` and `--json --list` against a live archive, a remote fetch
over a real transport, and a cron line on another host. The gate's evidence is
local fixtures and the fakes the test file already owned, including the
full-pipe and signal endings, and nobody should read it as an archive having
been touched. This issue closes because the change it's about is delivered and
gated.
