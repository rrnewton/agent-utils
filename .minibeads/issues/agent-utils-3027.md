---
title: 'progress-metric: a declared progress file is judged whole and its declaration revalidated'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T16:45:13+00:00
updated_at: 2026-12-13T16:45:13+00:00
closed_at: 2026-12-13T16:45:13+00:00
---

# Description

[spacecraft-preview] `agentctl progress` (#570
agent-progress-monitoring) is how a dispatcher says what progress
looks like for a lane, so `watch-agents` can tell activity from a goal
that has not moved for the declared hours. The #3024
blank-working-state-failures audit named this module the sibling it did
not take, and the #3025 chat-context-artifact-parity and #3026
chat-latency-state-failures audits left it for the design choice below.
In `rs/agentctl/src/progress_metric.rs` a file metric froze at its
first megabyte, a pipe held the watcher, and a declaration was never
judged again after it was written.

A file was read `take(1 MiB)` from the head, as text. An appended
status file — the shape the guide declares, a status line an hour
narrowed by `--matching` to the lines that carry the count — therefore
stopped moving for ever once it passed a megabyte: the count appended
after it, and the line a notice quotes, were both past the head.
Probed on the base, a file holding `crashes recorded: 0` and a
megabyte of heartbeats read the same after `crashes recorded: 1` was
appended, quoted line included, so the watcher reported no progress
on a lane whose count had moved and went on reporting it. One byte no
encoding claims, or a character the megabyte cut in half, made every
pass a read error instead. A FIFO where the metric belonged blocked
the open with no writer coming (the red probe needed an outer timeout
by construction), and a device was read for what it gave.

The declaration was a plain unbounded `fs::read_to_string` that
followed a link and checked only its schema. A pipe there hung the
pass the same way, and a hand-edited or torn declaration no writer
could have written was taken as written: neither source read as a
reading with no value, no error and an empty source, which the
watcher ages into a no-progress notice naming nothing; both sources
read the file in silence; a needle on a command was ignored; hours at
or under zero reported at once; and a finite `1e308` hours, which the
CLI and `declare` both took, overflowed its window in seconds to
infinity, a metric that can never be reported. `declared_at` was not
judged at all.

A command's output was taken at its 64 KiB limit with no overflow
check and its read error dropped. Output the pipe happened to hold
read as a truncated value that had stopped moving, and a larger
writer met the closed pipe: probed on the base, 70000 bytes was
`the metric command failed (signal: 13 (SIGPIPE))`, naming neither
the limit nor the remedy.

# Design

Only `rs/agentctl/src/progress_metric.rs` moves substantively, with
this issue, the changelog and the version copies. No new flag, config,
protocol, persisted field, schema, lock or transport change, and
`Declaration`, `Reading`, `load`, `declare`, `clear` and `read` keep
their shapes, so the watcher, CLI and subagent callers need no change.
There is no Python side: that edition refuses `progress` outright.

The design choice the earlier audits left was refuse an oversize file,
read its tail, or stream a fingerprint. Refusing keeps a large status
file broken until an operator rotates it, reporting a failed read
where the count is present. A tail is worse than it looks: as
heartbeats append, old matching lines leave the window one by one, so
the matching value moves on activity alone and can mask the stillness
the metric exists to report, and a count rewritten before the tail is
invisible. The pass therefore streams the whole file.

1. A file metric is its bytes, streamed in bounded memory. Exactly
   the length the file had when it was opened is read in 8 KiB chunks,
   so an append during a pass is the next pass's progress and a file
   cut short under the pass is an error rather than a shorter metric.
   With no needle the fingerprint is SHA-256 over a domain string and
   every byte. With one, it is over the domain, the needle by length,
   and each line containing it by its length and its own fingerprint,
   so a new needle is a new metric and lines cannot be joined or split
   into the same one. A line is scanned as it streams — its own
   hasher, the bytes a needle could still be completed from across a
   chunk boundary, and at most 4 KiB from its first non-blank byte for
   the quote — so a line of any length costs the same memory and a
   needle a chunk splits still matches. Lines are split at a newline
   and fingerprinted without it, a carriage return included, so an
   unterminated last line is that line; an empty needle is every line,
   as it was. The file has no size limit, because no writer bounds an
   appended status file and a number here would be invented.
2. The comparison value carries the quote. A file reading's `value`
   is the fingerprint with the newest non-blank relevant line after
   it, trimmed to the 120 characters a notice always quoted, and
   `quoted()` returns that line rather than judging the fingerprint
   as one; a file with no such line quotes nothing, and a command's
   output or a value built in memory is judged by its own lines as
   today. That is what lets `Reading` keep its shape: its consumers
   only hash the value between passes and quote it. The quote alone
   reads bytes lossily, so one bad byte neither blinds the metric nor
   joins two counts into one replacement character.
3. A metric is one regular file, and still the agent's own.
   `O_CLOEXEC|O_NONBLOCK`, then the type through the descriptor, so a
   pipe, directory or device is an error naming the path instead of a
   held pass. The link a dispatcher declared is followed and no
   owner, mode or link count is asked: the file is a status at its
   umask's mode, not registry state, and the private contract beside
   it would refuse ordinary metrics.
4. A declaration is one bounded private regular file, revalidated.
   `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`; a missing file or directory is
   still `None`, a dangling link is not missing, and through the
   descriptor it must be a regular file of the effective uid, at most
   one link, private, at most 64 KiB by the opened length, and the
   length it was opened at. A path or a shell line and two numbers
   make that headroom for a long command and unknown v1 fields, and
   `declare` refuses an encoded declaration past it before writing,
   so it never writes one `load` refuses. Unknown fields stay
   ignored. One `validate` behind `declare`, `load` and `read` judges
   exactly one source, a needle only on a file, and hours that are
   positive with a finite window in seconds; the whole declaration
   adds its schema and a finite, non-negative `declared_at`, with a
   future one left alone because nothing judges a metric by it.
   Nothing else is judged: an empty path, needle or command is what
   the writer always took, and a reader may not invent a stricter
   declaration than the writer's. A declaration built in memory that
   no writer could have written reads as an error with an infinite
   window, with no source read. `clear` still removes whatever is
   there, a pipe included.
5. A command's output is refused past its limit. One byte past
   64 KiB is read, the read's own error is kept, and oversize is
   named before the status, because a command stopped by the closed
   pipe its output met failed because of the limit. The timeout, the
   process group and the trimmed lossy output do not move; a wait
   that fails now stops the group it spawned.

Do not do these, and this change does not: no lock and no watcher
change, so a declaration that cannot be loaded keeps the watcher's
infinite window below; no migration or rewrite of a declaration that
cannot be read; no cap on a metric file, no private-mode or link-count
claim on one, and no strict-JSON duplicate-key import for one atomic
state file; no new report field for the fingerprint, which is a
comparison value and not a count an operator can act on.

# Acceptance Criteria

Module tests only, because the callers are held many times over and
keep their shapes.

- A status file holding a count and a megabyte of heartbeats does not
  move on another megabyte of heartbeats, moves on the count appended
  after them with that line quoted, does not move on the heartbeats
  after that, and moves on its first matching line rewritten; the
  whole file moves on a heartbeat.
- An empty file and a file with no matching line quote nothing, the
  newest non-blank matching line is quoted trimmed, an unterminated
  last line is that line where the whole file knows its newline,
  joined lines, a new needle and an empty needle are distinct
  metrics, a needle a chunk boundary splits matches, a line far past
  a chunk moves on its last byte with its quote unmoved at 120
  characters, and two bytes no encoding claims are two counts.
- A pipe metric is refused without hanging, on a thread with a
  receive timeout, a directory is refused, a link to an ordinary-mode
  status is read, and a dangling one is an error.
- Declarations naming neither or both sources, a needle on a command,
  hours at, under or past a window a pass can compare, a
  `declared_at` no clock gave, another schema or a truncated document
  are refused by name with their bytes left alone; an unknown v1
  field, an empty needle and a future clock read; and a declaration
  built in memory is judged the same.
- A declaration at 64 KiB in an unknown field reads, one byte past it
  is refused with the limit named, the writer refuses its own oversize
  and overflowing declarations with nothing written, and a public,
  hard-linked, linked, directory or pipe declaration is refused, the
  pipe without hanging and still clearable.
- A command's output at 64 KiB reads whole, and one byte and far past
  it is refused with the limit named. The three existing tests should
  not move: their declarations are the tool's own, their file is small
  and judged by equality and its quote, and their command is short.

# Notes

Residuals, named rather than fixed here. A file metric's clock
restarts once on the first pass after this change, because its value
is a fingerprint where it was the file's head; a lane already past its
hours is reported that many hours late, once. A huge regular metric
is streamed whole every pass, so its memory is bounded and its time
is not: a dispatcher who declares a multi-gigabyte log pays for it
each interval, where a command metric or a rotated status is the
remedy. A same-length in-place rewrite during a pass can be read torn,
an append during one is the next pass's, and a pseudo-file whose
opened length lies — a `/proc` file at zero, a `/sys` file padded past
its text — is not a metric source this reads. The watcher's persisted
hash of the value is still 64 bits of FNV-1a, not the fingerprint
itself. A line whose first 4 KiB past its blank bytes are whitespace
no ASCII byte names quotes the line before it, a file converted
between line endings moves, a needle holding a newline still matches
nothing, and a command whose output imitates a file reading's header
is quoted after it.

A declaration the watcher cannot load — corrupt, invalid, a pipe, or
past the limit — still gets the watcher's infinite window in held
`agent_watch.rs`, so it disables that metric in silence where
`agentctl progress NAME` names the file and the reason; that was
already true of a corrupt declaration, and giving a failed declaration
a notice of its own is a watcher change. A hand-written declaration
at an ordinary mode, or a command past 64 KiB encoded, is now refused
where the tool's own were always private and short. `.progress/`
itself is still followed, as in the neighbouring state readers, a
duplicated JSON key is last-wins, and no lock orders a pass against a
declaration being replaced: the atomic rename is what a pass races
with, and a new declaration's metric is compared against the old
one's hash, so redeploying a metric can look like progress once.

A command's output is still read lossily, so two invalid byte strings
can be one value, its standard error is still dropped, oversize output
followed by a sleep is still the 30-second timeout rather than the
limit, and a command is still whatever the dispatcher declared, run
with `sh -c` in the agent's directory every pass. The CLI help still
says only that `--hours` is greater than 0 and names no output limit,
and the guide says a file metric is the file narrowed to its matching
lines, which is now true at every size; both files are held many times
over, and every refusal here names itself.

agentctl 0.3.13 in every copy. No guide or harness-matrix change: no
harness support moves, and the guide's contract is the one restored.
Verification is named in the commit that closes this.
