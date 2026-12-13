---
title: 'chat-latency-state-failures: chat latency summaries keep their profile and refuse corrupt state'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T16:27:27+00:00
updated_at: 2026-12-13T16:27:27+00:00
closed_at: 2026-12-13T16:27:27+00:00
---

# Description

[spacecraft-preview] A chat latency summary in
`rs/agentctl/src/chat_latency.rs` was keyed by slugs for the bridge,
coordinator, model, effort and adapter, with a digest only of the #897
chat-latency-stamps fields and only when one was set. A slug lowercases,
folds every character that is not ASCII alphanumeric or `-` to `-`,
squeezes the hyphens, truncates at 48 and reads an empty result as
`unknown`, under a comment that said key parts cannot collide. Probed
verbatim on the base: `Claude Opus 4.5` and `claude-opus-4-5` are one
slug, `Claude/Opus` and `claude--opus` agree, an empty and an
all-non-ASCII model are both `unknown`, and two models that differ only
past 48 characters are one slug. So two profiles under the same stamps
shared one directory, and because `load` never asked whose summary it
read, the second folded into the first's raw values: the comparison by
model these summaries exist for (#801 chat-latency-summaries, #897
chat-latency-stamps) reported one model with both models' requests, for
as long as both were in use. The stamp digest separated fields with a
NUL byte, so stamps holding a NUL could also be two keys with one digest
input. And the name need not fit: five 48-character slugs are 244 bytes
unstamped and 261 stamped, past the 255-byte component limit, so a
long-named profile's fold simply failed, every request, with the request
already marked folded.

A present summary that could not be read was a fresh one. `load` read
any I/O error and any parse failure as absence, and `fold` then renamed
a one-request summary over it, so a truncated, corrupt, unreadable or
wrong-schema day lost the whole day in silence, and a summary of another
profile, another day or a later schema was incremented and written back
under its own raw identity. Duplicate stage keys were last-wins. A known
stage vector shorter than the bucket a duration fell in panicked, and a
bucket or `folded` at its maximum overflowed; a vector longer than the
buckets, or counts that sum past `folded`, were taken as written. The
fold runs under the exclusive state lock on every path, so the panic was
in the bridge's capture or startup, not in a listing.

The reads were unbounded and a pipe hung them. `load` and `read_window`
were plain `fs::read`, so a FIFO where a summary belongs blocked a fold
under the state lock, the upkeep's export and the operator's listing,
and a symlink to a huge file grew memory without bound; owner and type
were never asked. The same lock was held over `read_jams` before every
fold, over a jam mark's append and over the stamped row's append, and
`append_line` opened a FIFO for append, which blocks until a reader
comes. One pipe in the latency state could hold every bridge writer.

The export was a false success. `read_window` dropped a directory it
could not list and a summary it could not read or parse, checked neither
the schema nor that the summary's day was the file's day, and
`export_week` wrote what was left; `maintain` then saw the export
exists, never wrote that week again, and pruned on schedule. A FIFO or a
directory at the export's own path also counted as written, because
`exists()` was the whole check, so the week and the prune both stopped.
`merge` added `u32` counts unchecked, `stages_json` summed them in
`u32`, and `bucket_label` panicked one bucket past the last, before its
own open-ended check.

A day need not be a date. `day_number` parsed three signed integers and
allowed day 31 in every month. Probed: 31 February 2026 was 3 March, 29
February 1900 was 1 March, 31 April was 1 May, and `0000-01-01`,
`10000-01-01`, `2026-2-3`, `+2026-02-03` and `2026-+2-+3` were all days.
The CLI's `--since-day` and `--until` check is this function, so it
accepted a day that does not exist and then windowed by the string;
prune, and the digest ledger's retention beside it, judged a file named
for 31 February as one named for March. `fold` and `append_record` also
took their day as a path component unchecked, which only the runtime's
`et_date` kept safe.

Do not overclaim the statistics: a corrupt summary loses or
misattributes counts, and a pipe is the operator's own private state
root. What prices the slice is that the collision needs no corruption at
all, two ordinary model names do it, and that the hang and the panic sit
under the bridge's state lock. This is the slice the #3023
services-transients-fail-closed audit named the clearest following one.

# Design

Change `rs/agentctl/src/chat_latency.rs` only, plus this issue, the
changelog and the version copies. No new flag, config, protocol,
persisted field, schema, lock or transport change. Every caller stays in
its shape: `fold`, `export_week`, `maintain`, `append_jam` and
`append_record` already return `Result`, and `read_window` and
`read_jams` keep their lossy `Vec` shape. The summaries are written and
read only by this module, so there is no second edition to move.

- The directory names the whole raw key. `summary_dir` always appends
  the first 16 bytes of a SHA-256 over a domain string and every raw
  field in order, bridge, coordinator, model, effort, adapter, harness,
  launch profile, role and protocol, each length-prefixed, then the
  jammed byte, as 32 hex digits. The readable part stays the five slugs,
  each cut to 43 characters in the directory only, `slug` itself
  unchanged, so the longest name is 252 bytes and a long profile folds.
  Old directories are not renamed and cannot be unmixed; readers already
  scan every directory and group by the raw stamps, so a day split
  between an old and a new directory merges in the listing and the
  export, prune judges both by their file days, and the old names age
  out under the 90 days.
- One bounded regular-file reader, local to this module. Not the chat
  history helper: it requires a private mode and one link, where
  summaries are written by `write_atomic` at the umask's mode inside the
  private state root, so importing that contract would refuse every
  existing summary. Open `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, require
  through the descriptor a regular file of the effective uid. A capped
  summary, replaced by atomic rename, has its cap refused from the
  opened length before reading, at most the cap plus one byte read, and
  any length change refused. The uncapped jam file below is a snapshot
  instead. The summary cap is 1 MiB, derived and not invented: every
  raw stamp comes out of a request record capped at 512 KiB, the bridge
  is one path component, and the histograms are fixed, so a summary this
  tool can be asked to write from a record is well inside it, where the
  well-under-a-kilobyte day in the module doc is a typical size and not a
  bound. `fold` refuses an encoded summary past the cap before writing,
  so it never writes a file its reader refuses. No mode or link-count
  claim.
- `load` refuses what is present and wrong. It returns
  `Result<Summary, String>`, its only in-tree caller is `fold`, with
  absence alone fresh: strict JSON through the plugin crate's strict
  decoder, as the other state readers use, the schema exactly
  `agentctl.chat-latency/1`, a real day, every stage vector present
  exactly 15 buckets and summing to at most `folded`, and every raw key
  field, the jammed flag and the day equal to the key and day asked for,
  so a fold inherits the identity check from the load it already made.
  Missing known stages stay legal and unknown stages are kept: the stage
  list has grown 6, 8, 10 under this schema with the edges unchanged, so
  an old summary reads and a newer stage is not dropped by a fold.
  Bucket and `folded` increments are checked. `fold` and `append_record`
  refuse a day that is not a real date before it is a path.
- The scan has a strict form for the export. One internal scan behind
  both: a missing `latency/` is empty, a non-directory entry and a file
  that is not a real day's `.json` are not summaries, and an in-window
  summary must read under the bounded reader, validate as above, and
  carry its file's day. `read_window` keeps skipping what fails, because
  its callers are held; `export_week` errors on a summary directory it
  cannot list, the root included, or an in-window summary it cannot
  read, naming the path, and writes nothing. `maintain` counts only a
  regular file, not following a link, as a written export, so a pipe
  there is replaced by the atomic rename instead of stopping the upkeep.
  Sort ties break on the whole raw key and then the path, so the scan
  order is the same on every run, an old and a new directory for one day
  included. `merge` adds with saturation, `stages_json` counts in `u64`,
  the export's folded total saturates with them, and `bucket_label` past
  the last bucket is the last bucket's label.
- Jams and stamped rows cannot hang a fold. `read_jams` reads through
  the regular-file reader with no cap and keeps its shape and its skipped
  unparseable lines; absence, a pipe, a link or another owner's file is
  no jams. That read is a snapshot of exactly the opened length, with
  only a short read refused, because the operator's `chat jam` appends
  in place outside a fold's lock, so an append racing the read is ignored
  rather than turning every jam into none; a partly visible final line
  is skipped as unparseable. `append_line` opens
  `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK` and requires a regular file of this
  account before writing, so a pipe at
  the jam file or a day's rows is an error naming the path. No jam cap:
  the file is 90 days of blocked deliveries and operator notes, and no
  writer bounds it, so a number here would be invented.
- `day_number` is a real date. Exactly ten bytes, `YYYY-MM-DD`, digits
  and the two hyphens, year 1 to 9999, real month lengths with the
  Gregorian leap rule. The CLI's `0000-01-01` default is already
  exempted there and still windows a scan by string; `et_date`,
  `iso_week` and the ET offset do not move.

No lock, and no state lock import: the fold callers hold the state lock,
the listing and upkeep hold none, and a latency lock is a lock-order
question through held callers. The atomic rename is what a scan races
with. No migration command and no rename of old directories, no
private-mode or link-count requirement on summaries, and no new cap on
jams, rows, directories or files in a scan.

# Acceptance Criteria

- Identity, through `fold` and the scan, not the name alone:
  `Claude Opus 4.5` beside `claude-opus-4-5` under the same stamps, an
  empty beside an all-non-ASCII beside an `unknown` model, two models
  differing past 48 characters, a stamp pair a NUL separator would join,
  and a jammed beside an unjammed key are separate summaries with their
  own raw values and counts, grouped apart by model. Five long key parts
  fold, with the component at most 255 bytes. An old-name summary for the
  same day and profile, and a six-stage summary with no #897
  chat-latency-stamps stamps, still read and merge with a new fold.
- Refusals, each leaving the bytes alone: a truncated summary, a wrong
  schema, another profile's and another day's summary in the directory
  asked for, a short and a long stage vector, counts past `folded`, a
  duplicate stage key, a FIFO on a thread with a receive timeout, a
  symlink to a valid summary, a directory, and one byte over 1 MiB with
  the cap named. A summary padded in an unknown field to the cap still
  reads, an unknown stage survives a fold, a maximum bucket and a maximum
  `folded` are errors rather than panics, an encoded summary past the cap
  is not written, and a day that is not a date writes nothing.
- Scan and export: the listing skips a corrupt, pipe, wrong-day and
  not-a-date file and reads the rest; the export refuses a corrupt summary
  in its week, names it and writes no export, succeeds with the same file
  outside the week, errors on a summary directory it cannot list, and a
  missing `latency/` exports empty. A pipe at the export's path is
  replaced by `maintain`. A pipe or link at the jam file reads as no jams
  and refuses an append without hanging, a pipe at a day's rows refuses
  the row, and ordinary jams, rows and unparseable jam lines behave as
  before. Merged counts saturate and a stage total is `u64`.
- Days: a table with 2000-02-29, 0001-01-01, 9999-12-31 and 2026-11-05
  at the probed numbers, and 31 February, 29 February 1900 and 2026, 31
  April, `0000-01-01`, `10000-01-01`, `2026-2-3`, `+2026-02-03`,
  `2026-+2-+3`, month 00 and day 00 refused; prune leaves a 31 February
  file alone. Only the exact-name assertion in the slug test moves, to the
  readable part plus a digest; if a runtime test moves, that is a finding,
  not a reason to weaken a refusal.

# Notes

[spacecraft-preview] Resolution: a summary directory carries a digest of
the whole raw key in a name that always fits, a present summary that is
corrupt, of another profile or day, or past its cap is refused with its
bytes left alone, the weekly export refuses an in-window summary it
cannot read, the jam and row files cannot hang a fold, and a day is a real
date; agentctl 0.3.12, the patch from this base, in every copy. No guide or
harness-matrix change: the guide groups summaries by their stamps and
names no directory form or looser file contract, the CLI help already
says `YYYY-MM-DD`, and no harness support moves.

Residuals, named rather than hidden. The request is marked folded before
the summary is written, by design, so a crash cannot double-count; a
corrupt summary therefore costs that request its summary and its stamped
row, and every later request for the same profile and day until an
operator deals with the file, where the old code reset the day and kept
going. That ordering is in held runtime code. An old colliding directory
stays misattributed under the first profile that wrote it, a summary
copied into a second directory is counted twice because a scan cannot
judge an old name, and the listing still skips a corrupt summary in
silence where the export refuses it, so a corrupt in-window summary stops
the weekly export and its prune, logging each cycle, until it is fixed or
removed. A regular but corrupt export still counts as written, and a
directory at the due export's path errors loudly on every upkeep,
because the atomic rename cannot replace it, so that export and the
prune behind it stop until an operator removes it.

Weekly `prune` still rewrites the jam file from the lines that parsed,
outside any lock the operator's `chat jam` takes, so a concurrent append
and every unparseable line go; `maintain` still writes only the last full
week, so weeks missed while the bridge was down are never exported and
their summaries can be pruned at 90 days; a jam line is not revalidated,
an unknown cause or an end before its start; and a huge regular jam file,
a latency root with very many directories, a symlinked `latency/` root, a
same-length in-place rewrite during a read, an unknown top-level key
dropped by the next fold, `write_atomic`'s unsynced directory and stale
temporaries, and the CLI's `u32` stage total over saturated buckets and
its unchecked `u64` group `folded` sum in held `cli.rs` all stay. The
first residual wants the lock, the second a decision on empty weeks
before the state existed, and a `Result` through
`read_window` and `read_jams` wants the held CLI and runtime, so none is
bundled here. The digest is 128 bits of a hash, not the key itself.

Evidence is recorded in the commit that closes this issue.
