---
title: 'redact-false-clean: redact never calls a scanned history clean while the literal stands'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- redact
created_at: 2026-12-13T20:13:34+00:00
updated_at: 2026-12-13T20:13:34+00:00
closed_at: 2026-12-13T20:13:34+00:00
---

# Description

[spacecraft-preview] `agentctl redact` (#1963 agentctl-redact) is the tool
an operator reaches for after a leak, and its `clean: true` was false on
ordinary state in both editions. This closes the follow-ups #1963
agentctl-redact recorded and worse cases found since. Every case was
probed on the base with the real Python method and verified in the Rust
code before the fix, with synthetic literals only.

A retired agent meant one archive. The load fallback took the lexically
last archive, the included-archive pass then excluded the rest because
that directory's parent is `archive`, and the census accepted only
`<name>-<digits>-<digits>`. A generation's `-adopt-failed` archive and a
whole retired registration at `<name>-stale-<64 lowercase hex>`, queue
and events included, did not exist. Four archives holding the literal
cleaned one and said clean, with or without `--include-archived`.
Python's digit class also matched non-ASCII digits.

Retired was any load error, judged before the lock. A corrupt or unsafe
live record, a wrong terminal backend or a pending rename fell back to
an archive and returned its result as the agent's, the live bytes
untouched. An agent archived, revived or replaced between load and lock
could give a false clean or, with a stale `stopped`, rewrite a live
generation's events. Rust discarded queue-lock failure and Python took
no queue locks at all, so a drain could move work after the inflight
check and scan. Python's archive search also captured the requested
name, so a live alias resolved the record and then searched the old
name's archives.

Archived events were gated on the live agent. Any planned `.jsonl`
refused while the live record was not stopped, so a literal only in an
immutable archived segment could not be removed without stopping the
running agent, and it blocked live processed files too.

Names leaked and were not counted. A caller message identifier may be
the literal itself, so a processed file named for it, carrying it as
`id` and in its text, is ordinary. Both editions rewrote the `id` value
to `[redacted]`, breaking the queue rule that a stored identifier equals
its file name, left the file name, put the raw relative path in the
result and in both audit lines, and said clean. The same held for a
generation token in an archive directory name and for a literal in the
agent name or `USER`, which ride in the audit and the backup directory
name. Rust's invalid-JSON error also used the raw path, and `clean`
judged only keys and unparseable lines.

Parsed-document rewriting hid bytes and rewrote the rest. Duplicate keys
are last-wins in both parsers, so a shadowed literal was no matches,
clean, and still in the file; when another value matched, the duplicate,
key order, whitespace and number spellings were silently normalised and
a large number could lose its value. Replacement was one pass, so a
literal recreated across the replacement boundary was left clean, and a
matched JSONL file gained a final newline it did not have. Python
accepted `NaN` and `Infinity` JSON that Rust calls unparseable, its
number refusal took padded, underscored and non-ASCII-digit literals
Rust accepted, and the common-word list was dead under the
12-character minimum in both.

Unreadable or wrong-shaped state was empty. Any directory listing error
became no files and per-entry errors were dropped, so a mode-000, file
or link `processed/`, a directory or pipe named as a target, and an
unreadable `inflight/` all read as nothing there and not mid-delivery,
though an unreadable real directory escaped Python as a raw permission
error. A symlink target was followed, backed up and rename-replaced by
a regular file while the outside bytes kept the literal; a hard link was
the same. Reads were plain and the backup reread the file, so the backup
need not be the bytes that were planned.

Backups and audit were not as private or durable as promised. Rust
accepted an existing `backups/` whatever it was, created it loosely on
the `--no-backup` audit path, appended the audit through a link or into
a pipe under the locks with no sync and no mode repair, and never synced
a backup before rewriting its original. Its events temporary was
predictable, so a planted link was truncated and renamed into place and
a pipe hung. Python chmodded a symlinked backups root's target, followed
an audit link or pipe, did not sync backups, and its exclusive temporary
carried the target file name, the literal itself in the name case, while
a stale one blocked the run. Files were backed up and rewritten one at a
time, so a later backup failure left earlier files changed.

# Design

[spacecraft-preview] One contract in both editions, in
`rs/agentctl/src/subagents/redact.rs` and the `redact` method in
`py/agentctl/subagents.py`. No new flag, lock name, directory, transport,
schema or harness support, and no guide or matrix change: the CLI help
already promises what this restores. The added result fields are
`left_behind.names` and `left_behind.raw`.

Resolve under the lock, fall back only on absence. The lifecycle lock is
taken by the requested name first, so it resolves a live alias, the
effective name is re-resolved under it, and a name that moved while the
lock was taken refuses for a retry. Alias resolution, the lock and the
load are quiet for redact, so no alias note reaches stderr and no
`alias` row the result, whatever the old name holds. A pending rename
or revive reserving the requested or effective name refuses under the
lock before absence is judged, so a rename that crashed after the
directory move, the old name record-absent beside a clean old archive,
never falls back to that archive. Only a missing record is retired,
judged by Rust `record_absent` and the same lstat-plus-private-directory
check in Python; every other load failure propagates. A live agent then
takes its queue locks in lifecycle-then-queue order, errors propagated,
after its queue is known to be a real directory so a link never receives
lock files; a retired agent takes none. Archives always use the
effective name, and a dead alias refuses with its remedy rather than
guessing an archive name.

One archive census. The three exact forms, ASCII digits and lowercase
hex only, in deterministic name order. A missing archive root is empty;
a wrong-shaped or unreadable root, or a matching entry that is not a
real directory, is a named error, and non-matching entries are ignored.
A retired agent scans every archive with or without
`--include-archived` and is unknown only when there are none; a live one
adds them only with the flag. Each target is tagged live processed, live
events or archived, and only the live agent's own events are gated on
`stopped`. Only the live agent's inflight gates the run, because an
archive is immutable and no delivery moves it.

A checked scan, with no silent shapes. A missing base is empty; an
existing base, and the queue above it, must be a real directory and list
without error, per-entry errors included. Only `.json` and `.jsonl`
entries are targets, and each must be one owner regular file at one link,
read without following a link or waiting on a pipe and refused if it
changes during the read. Other names, the events index, temporaries and
claim locks included, stay ignored. Inflight likewise: missing is empty,
wrong-shaped or unreadable refuses, and any `.json` entry is
mid-delivery. The planned bytes, mode and device, inode, length and
modification identity are kept, every identity is rechecked before the
first rewrite, and each file's before its own.

Rewrite string tokens, not documents. The text is syntax-validated first
with the existing parser, Python refusing JSON constants and lone
surrogates as Rust does; a processed file that is invalid still refuses
before anything is written, and an invalid JSONL line stays and counts
its raw literal occurrences. The valid text's string tokens are then
scanned: a string followed by `:` is a key, everything else a value.
Only each token is decoded, keys are counted, a processed item's
top-level `id` values stand, duplicates and escaped keys included, and
only changed value strings are re-encoded, replacing to a fixpoint. Each
replacement shrinks the string, since a literal is at least 12 characters
and `[redacted]` is 10, so it terminates; the replacements made are the
count. Every other byte stands: duplicates, order, numbers, whitespace,
unmatched escapes and a missing final newline. Decoded values are not
the whole file, so each scanned target's final planned or standing text
is raw-scanned as well: `left_behind.raw` counts the literal standing
in quotes, numbers and punctuation, whitespace, keywords, escape
spellings or across a token boundary a re-encoding recreated, apart
from the exact raw spans of occurrences already counted as keys,
preserved identifiers or unparseable lines, which are mapped from the
decoded match to its token bytes so an escaped key stays counted once
and a separate raw spelling beside it still counts. An occurrence
overlapping a counted raw span is not counted separately, the counted
one already refusing clean. `clean` requires `raw` zero too, so a
clean scanned file holds the literal nowhere in its final bytes, dry
run included. A non-UTF-8 target name is shown lossily in both
editions, never an uncaught encode error.

Names are left behind, never printed. `left_behind.names` counts the
literal in each scanned root's registry-relative path once, in each base
and target path only what it adds to its parent's, so a literal spanning
components counts too, and in preserved processed identifiers; `clean`
requires it zero as well. The literal is scrubbed to a fixpoint out of
every displayed relative path, error path, audit string field, uncovered
area and backup directory name, and out of any helper refusal the command
returns, its recovery advice included. The canonical result `name`
may stand. An audit line that would still hold the literal across its own syntax is refused before anything
is backed up or rewritten, so the audit never holds it anywhere.

Private, synced, all backups first. The backups root goes through the
private directory helper with tightening. The audit is opened create,
append, no-follow and nonblocking, required to be one owner regular file
at one link, tightened 0600, written and synced with its directory. The
backup directory is claimed by create-new retry at 0700; every backup is
exclusive, fchmodded 0600 whatever the umask, from the planned bytes
and synced with its directory, and the started audit is synced, before the first rewrite. One atomic-bytes
writer serves both kinds: a private temporary in the directory, the
original mode on the descriptor, sync, rename, sync the directory.

One literal grammar. At least 12 characters, not a plain ASCII decimal
number by one shared grammar, and not containing `[redacted]`; the dead
common-word list goes.

# Acceptance Criteria

- A retired agent with two token archives, a stale registration and an
  adopt-failed archive cleans all four with and without the flag, while
  non-matching names stay ignored; a live agent's same set is opt-in.
- A corrupt live record beside an archive refuses with both sets of
  bytes alone and no backups; an alias searches its agent's own archives
  in both editions. A rename journal with the directory moved and a
  clean old archive refuses with bytes alone, and a literal in the old
  alias name appears on no stderr note and in no result or alias row.
- A quoted token, a number with its punctuation, twelve spaces, a
  key-and-colon boundary and keywords count one `raw` and are not clean
  in processed and events alike, as is a literal a re-encoded value
  recreates across its closing quote; plain and escaped keys,
  identifiers and unparseable lines are not counted again as raw, and a
  raw escape spelling beside a decoded key still counts.
- Archived events clean while the live agent runs; its own events still
  refuse with nothing in the run written.
- A literal file name and identifier keep both, clean the text, count
  two names, are not clean, and appear in no result row or audit line,
  `USER` included in Python; a token-named archive directory and a
  clean-content literal name count one each and are not clean.
- A shadowed duplicate literal is rewritten with the duplicate, order,
  big number, whitespace, untouched escape and missing final newline
  byte-identical elsewhere; a boundary literal counts its two
  replacements; duplicate and escaped top-level identifiers stand while
  nested ones rewrite; key, `NaN` and unparseable counts stand.
- A processed file where its directory belongs, directory, pipe, link
  and hard-link targets, a matching archive file, an archive root file
  and an unreadable inflight refuse with bytes alone.
- An audit link and pipe and a linked backups root refuse before any
  rewrite; a loose backups root and audit tighten to 0700 and 0600;
  backup bytes equal the planned originals; in Python a second backup
  failure leaves the first file unrewritten, by a test seam on the open
  and not a sleep. File modes are preserved.
- The number grammar agrees in both editions: signed, fractional and
  exponent decimals and a literal holding `[redacted]` refuse, while
  underscored, padded, non-ASCII-digit, hexadecimal and infinity-shaped
  literals are ordinary. Existing tests stand except the Python exact
  `left_behind` dicts gain `names` and `raw`.

# Notes

[spacecraft-preview] Filed and closed here: #3040 redact-false-clean was
free at every local ref tip and worktree head when rechecked on
`3d142c4c9`, the local `origin/main` at dispatch, detached worktrees
included, with no such issue file, ref name or tip message. agentctl
0.3.25, the patch from this base, in every copy.

Residuals, named not hidden. Coverage stays the processed queue plus
events: failed and cancelled, inbox and inflight contents, `agent.json`,
`output.json`, `stop.json`, revive and runtime artifacts, misroutes and
readback, the events index and other non-target names, chat and harness
transcripts, and a recordless queue-by-path leftover under a retired
name are not scanned; the archive census takes only the digits-digits
tokens every current producer mints, so a hand-edited or legacy record
whose token is another `[a-z0-9-]` spelling has no archive here, so
`clean` is only ever about the scanned scope, and the result keeps naming the uncovered areas. The CLI, held by other
lanes, still strips only a trailing newline from `--literal-file` and
stdin, so a CRLF literal keeps its carriage return, and its summary says
archived processed queues where the flag also covers events. A corrupt
processed file blocks the whole run; an invalid JSONL line counts raw
occurrences only, so a JSON-escaped literal in a line readers skip is
not counted. Parser limits stay the validators': number range such as
`1e999`, nesting depth and a very long integer may be judged invalid by
one edition and not the other. Reads stay unbounded in memory across
many segments; modification time is refreshed, so event retention
restarts, and ACLs and extended attributes are not carried. An archive
or base is required to be a real directory, not a private one, because
the registry around it is private and old archives were not all made
0700. A multi-file run can still fail between rewrites, with the started
audit and the synced backups saying what was planned; a non-cooperating
writer can move a file between its identity check and the rename, or
swap a directory the scan already judged; scrubbed paths can be
ambiguous, backups hold the literal by design, and a dry run still
creates lock files. The sync order is by construction and the Python
backup-failure seam, not by a Rust failure hook, for which there is no
cheap seam in this module.

Verification is recorded in the commit body.
