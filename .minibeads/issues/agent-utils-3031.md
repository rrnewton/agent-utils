---
title: 'headless-event-state-failures: the headless event log keeps whole events at its window and write boundaries, and no pipe, link or index value hangs the wrapper, truncates another file or reuses a sequence number'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T17:47:06+00:00
updated_at: 2026-12-13T17:47:06+00:00
closed_at: 2026-12-13T17:47:06+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/headless/events.rs` is the typed log
of an agent with no screen: the wrapper is its only writer under the
headless lock, and tail, watch, the chat transcript, approval relay and
status read it. The guide promises one write per event and `seq` as a
stable address across generations. The headless wrapper and its event log
have no Python twin, so there is no second edition to move.

An exact recent window lost its first whole event, with no corruption at
all. `read_recent` assumed a nonzero window start cut a line and skipped
to the next newline, without looking at the byte before the window:
three equal events read `[]` for a budget of exactly the last one and
only the third for exactly the last two. The callers' budgets are 512 KiB,
4 MiB and 32 MiB, so an exact boundary was chance, not routine, but the
function also read to end of file after sizing the window, so a segment
that grew meanwhile was read past its budget.

One short write corrupted the next event and reused its `seq`. `append`
returned `WriteZero` but left the partial line, `next_seq` and
`segment_bytes` unmoved and the writer usable, and the wrapper ignores
some emits, so a disk-full or file-size-limit short write there was
followed by ordinary events. Probed through a nearly full nonblocking
pipe, the next append returned the same `seq` and the pipe held one
unparseable line: both events lost, and a third event's `seq` naming a
line no reader can see. Startup repair only truncates a partial final
line, so it could not undo the concatenation.

Pipes hung the wrapper and links were truncated. `segments` accepted any
name that parsed, `repair_tail` was `fs::read` then `set_len` through a
second path open, `read_index` was `fs::read`, every reader was a plain
`File::open`, and the index temporary was one predictable
create-and-truncate name per process. A FIFO segment, `index.json` and
index temporary each blocked writer open or every turn and lifecycle
index write; a symlinked `1.jsonl` had its outside target truncated to
its last newline and its `seq` adopted; a symlinked index temporary
overwrote its victim and left `index.json` itself a symlink to it. This
is the operator's own private registry, not an attack; what prices it is
a wrapper that never starts or never finishes a turn, beside neighbouring
record readers that already open checked descriptors for exactly this.

Non-canonical names duplicated a segment key. Digits were digits, so
`0.jsonl`, `001.jsonl` and `1.01.jsonl` all listed beside `1.jsonl`, two
of them under one key in directory order, and a follower carried the
first one's offset into the second. The writer only ever writes
`segment_name` from generation 1 up, so no honest log holds these names.

Index values at the limit panicked or wrapped, and a follower could sit
past the end for ever. Generation, `seq`, turn and segment increments
were unchecked, `append` wrote a representable `next_seq` of `u64::MAX`
before overflowing, and prune summed segment sizes in `u64`; no release
profile here turns overflow checks on, so the same values wrapped to a
reused generation or `seq`. `read_from` past the end seeked, read nothing
and returned the same offset, so a follower whose segment shrank below
its offset polled empty until the file regrew past it, silently skipping
what replaced it. Rotation could also brand every later append failed:
it replaced the file, then synced the directory, and only then recorded
the new segment, so a sync failure held the new file under the old
segment number with the byte count still at the limit, and every later
append wrote into the new segment and then tried to create it again.
That ordering was inferred; a directory-sync failure was not simulated.

# Design

Only `rs/agentctl/src/headless/events.rs` substantively, plus this issue,
the changelog and the version copies. Every signature, persisted shape,
retention bound and reader tolerance stays: corrupt complete lines are
still skipped, unknown fields, types and envelope versions still read,
and `read_index` keeps its `Option` shape. No new flag, field, schema,
lock, event cap or index cap.

- Canonical regular segments, one checked opener. `segments` lists a
  name only when it is exactly `segment_name(generation, segment)` for a
  generation above zero, and a canonical name whose type can be seen and
  is not a regular file is an error naming it; a name that vanished
  meanwhile is skipped. One local opener behind `first_seq`, `read_from`,
  `read_recent`, `complete_length`, `repair_tail` and `read_index` opens
  `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, requires a regular file through the
  descriptor, and names the path in its errors while preserving the
  error kind, because callers skip `NotFound` for a segment pruned
  meanwhile. Mode and owner are not judged: the directory is already
  private, and fixtures and restores write ordinary modes. `repair_tail`
  reads through that descriptor, and only when a partial tail must go
  reopens no-follow for writing and checks device and inode are the file
  it read, so a complete read-only segment still starts a new generation
  and a link is never the thing truncated. `prune` sizes segments without
  following links and refuses one no longer regular. `read_index` through
  the opener makes a pipe, link or directory index `None`: segments
  recover the sequence, a pipe or link is renamed over by the next index
  write, and a directory is that write's named failure, because a rename
  cannot replace one and this slice deletes nothing it did not mint.
- The recent window is the window asked for. `read_recent` reads at most
  the bytes its budget bought from the length it sized, plus the one byte
  before the window when there is one, and skips a first line only when
  that byte is not a newline, so an exact boundary keeps its event, a cut
  line is still skipped, and growth during the read is left to the
  follower or the next caller. `read_from` with an offset past the
  descriptor's length is an error naming path, offset and length, so a
  follower over a shrunken segment says so through its callers' existing
  error paths instead of polling quiet; the returned offset is checked.
- The index is written by the shared atomic writer. `write_index` ends in
  `agent_queue::fsio::atomic_json` — unique create-new private
  temporary, sync, rename, directory sync, the same pretty JSON and final
  newline — mapped to `io::Error`. No cap on reading it back: the index
  lists every segment, empty segments are not pruned by bytes, and there
  are honest states, rotation having pruned the segment holding the last
  event and left the empty current one, where only the index knows the
  sequence, so an invented size that read a large index as absent would
  reuse `seq`.
- A failed write ends the writer, not the next event. `append` checks
  before writing that a `seq` after this one exists, keeps the single
  `write(2)`, and on a write error or a short write marks the writer
  failed; every later append refuses by name without writing, whatever
  the caller did with the first error. A complete line whose sync, prune
  or index write then fails is not a failed writer: the event and its
  newline are in the file, `seq` has moved, and the next append is
  ordinary. Restart repairs a partial final line exactly as today, now
  that nothing can have been concatenated onto it by this writer.
- Checked counters, rotation state in one step. Writer open refuses a
  generation or next `seq` it cannot represent, naming the value, before
  anything is pruned or created; rotation checks the next segment before
  opening it; prune totals in `u128`; `segment_bytes` saturates.
  `begin_turn` saturates rather than panics or wraps, because its
  signature is held and cannot refuse. `rotate` records file, segment
  and zero bytes together as soon as the new segment exists, before the
  directory sync, prune and index, so a failure in any of those leaves a
  writer that continues in the segment it actually holds; a failed
  create still leaves the old segment and retries at the next append.

Deliberately not done: no event validation, so a newer wrapper's events
keep reading and this build judges only what it writes; no event, line or
index size cap and no streaming rewrite of `read_from`, because
`assistant.text` is the agent's prose verbatim and no finite cap is
derivable in this file; no follower identity of its own, because record
replacement is already judged by the transcript and tail; no
retention decision; and no guide or harness-matrix change, because the
guide already promises one write per event, 0600 files and a stable
`seq`, and no harness support moves.

# Acceptance Criteria

- Windows, in the module only: budgets of exactly the last event, exactly
  the last two, one byte more, one byte less than a line, a cut line, the
  whole log and past it, a partial final line at each boundary, and
  exactly across a segment boundary with an empty newest segment. A
  segment grown between sizing and reading is not simulated; the read is
  a `take` of the sized window.
- Names and types: `0.jsonl`, `001.jsonl` and `1.01.jsonl` ignored beside
  an honest log, with a corrupt complete line skipped, an unknown
  version, type and field read, and a complete read-only segment starting
  a new generation; a FIFO, symlink, dangling symlink and directory at
  `1.jsonl` error by name from `segments`, every reader, repair, a
  follower at the end and writer open, on a thread with a receive
  timeout, the link target byte-identical; a FIFO and a symlink
  `index.json` read as none and writer open recovers the sequence from
  the segments and replaces it, a directory index reads as none and is
  the index write's named failure, and a pipe or link at the old
  predictable temporary name changes nothing.
- Writing: a short write through a nearly full nonblocking pipe in place
  of the file, with room made again so a writer that went on would land
  the next event, and a write error with a writable file restored, each
  leave `next_seq` unmoved and the next append refusing without writing,
  and a fresh writer over a real partial tail repairs and continues at
  that `seq`. Maximum `last_seq` and `last_generation` refuse at open
  through the index and through the segments, `next_seq` of `u64::MAX`
  refuses before a byte, a maximum turn repeats, a maximum segment
  refuses rotation, the byte count saturates into a rotation, and an
  offset past the end errors by name while the end itself reads and a
  pruned segment is still skipped by its callers. A prune failure after
  the new segment exists leaves the writer in it, a pre-created next
  segment makes the crossing append fail after its event and, once
  removed, the next append rotates, and an index failure after a synced
  line leaves the next append ordinary.
- Existing events, tail, watch, transcript and wrapper tests should not
  move: honest names are canonical regular files and their windows are
  not exact.

# Notes

[spacecraft-preview] Resolution: the headless event log keeps the whole
events its recent window bought, lists only the canonical regular
segments the writer mints through one checked descriptor, writes its
index through the shared atomic writer, ends a writer whose event write
failed or landed short, and checks or saturates every counter with
rotation state recorded in one step; agentctl 0.3.17 in every copy. No
guide or harness-matrix change, for the reasons above.

Residuals, named rather than hidden. A pipe, link or directory at a
canonical segment name now fails writer open, tail and watch by name
until an operator removes it, where it hung or was followed; the
transcript reads that as no log and says replies come only through
`chat reply`. A directory at `index.json` reads as no index and then
fails the index write by name, after the new generation's empty segment
was created, until an operator removes it. A non-canonical name is
ignored whole, so a hand-renamed `001.jsonl` is no longer read. One short
or failed event write ends useful appending for that wrapper generation
even if the disk recovers a second later: ignored emits then fail too,
and the next propagated emit ends the wrapper for a restart that repairs
the tail. A corrupt index sequence or generation below the limit is
still believed, because honest states need it; a turn at `u64::MAX`
repeats instead of refusing, and a segment at the limit refuses rotation
after each whole event rather than ending the writer. A segment rewritten
in place to at least the follower's offset, a same-size swap between list
and open by a non-cooperating writer, a hard link's other name, a public
or foreign-owned regular segment in a directory someone else made
readable, and a symlinked events directory for readers are not caught.
Events and the index stay unbounded in memory, a corrupt complete line
stays skipped, and empty segments still accumulate until retention by
age.
