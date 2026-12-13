---
title: 'chat-event-sink-state-failures: an event sink posts only a record it proved and counts a drop once'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T23:35:33+00:00
updated_at: 2026-12-13T23:35:33+00:00
closed_at: 2026-12-13T23:35:33+00:00
---

# Description

[spacecraft-preview] `chat_event_sink.rs` is the #708 vt-live-push sink:
a bridge queues a JSON record of every post and reaction and its worker
posts each one with `curl`. It is Rust-only, and no Python event sink
exists. The substance is that module, the chat guide's sink section,
the changelog and version copies. Its callers need no signature change.
No new flag, configuration key, record schema, harness support or
matrix cell, and this does not claim #708 vt-live-push thread
completeness. The audit probed every case below on the base, with real
`curl` against a loopback server for the empty-body and pipe cases,
and a static red probe named each shape again before the fix. Held
#3043 shepherd-state-failures, #3044 worker-repair-registry-parity,
#3045 headless-control-stale-requests and #3046
turn-state-state-failures are excluded. They touch neither this module
nor the chat guide, so only the changelog and version copies overlap.

Ordinary carry broke. `chat init --from` accepted a nested token path
in validation, copied `event-sinks.json`, and then failed because no
parent was made. Two sinks sharing one token copied it and failed on
the second `create_new`. Both retries then refused the partial
configuration the first attempt had left, and the first error failed
the whole init after bridge state was created. Carry also re-read what
it had validated, unbounded, and a token linked outside the state at
mode 0644 was copied in at 0600 with no note, although a running
bridge would have refused it in place. Token size and one-token shape
were unchecked, and `exists()` could not see a dangling destination.

The module never read a record. Any digit-led `.json` name went to
`curl` as a path, and only the printed HTTP code was judged. Real
`curl` posted an empty body with exit 0 for a missing, directory or
mode-0000 body, and a pipe outlived `--max-time`. The missing case is
an ordinary race, because delivery snapshots the queue once and the
unlocked cap deletes the oldest entries in that snapshot, including
the one being posted. A 2xx therefore lost a counted record silently
and a 400 counted it again. A queue link posted an outside file with
the bearer token, corrupt JSON posted as `application/json`, an
unageable name never aged out, and an unreadable queue was a silent
`continue` every second. `curl`'s exit was ignored, so 200 and 400
with exit 56 both acted for good, and the child wait was unbounded. A
state path a `curl` configuration cannot name exactly did the same
silent loss: a registry or a followed link can put it outside UTF-8
however `--bridge-state` arrives, and real `curl` empty-posted the
missing file a replacement character named, and the truncated file a
newline named, each with exit 0.

`dropped.json` counted repeats, lost races, reset damage and could
hang a post. An aged directory and a read-only queue answering 400
each counted three drops in three passes. Twenty concurrent counters
left two, because the worker and commands queueing past the cap shared
an unlocked read-modify-write. Corrupt, string and negative counts
each became one, the largest count panicked the worker or wrapped,
and a pipe count file blocked the operation recording a drop. Pipe
configuration and token files hung load and delivery the same way,
because a path was metadata-checked and then read. An empty token
path and a hostless or spaced URL also loaded.

# Design

One descriptor reader proves the configuration, token, counts and a
record. It opens nonblocking, requires a regular file of this account
through the descriptor, applies the caller's cap and mode rule, and
refuses a file that changes length while it is read. The
configuration's stated rule stands, so others may not write it and
0644 still loads. Links are decided per file: the operator's
configuration and token may link to a file that passes every check,
a dangling link is present and refused, and what this module wrote is
never followed. Strict JSON refuses duplicated keys. A URL must have
a host and no whitespace, quote, backslash or control; no more is
judged, and an empty token path is refused. A zero age, a hyphen name
and duplicated kinds stay harmless.

A carry proves the configuration and every unique present token once
and copies those bytes. Nested tokens get private parents that are
directories themselves, sinks sharing a token copy it once, and a
missing token stays missing under every sink that names it. A present
unsafe, damaged, dangling or pipe token refuses before a file is
written. An existing configuration or token destination, a dangling
link included, stands. The configuration is written last and a failed
carry takes back tokens it wrote, so the report is unchanged and the
retry can succeed.

Only the name shape this module writes is a record, at the widths it
writes, with a stamp, writer and count a writer could have made.
Temporaries and hand names are never posted, aged or charged past the
cap. The sink directories under the state root are proved directories
of this account, never links. A record is one regular unlinked file
holding one strict object of this schema, a kind the sink takes, its
operation, the common fields and the kind's own fields. No size cap is
invented, because message text has no bounded writer here. Newer keys
ride through in the proved bytes and the bridge name is not judged, so
a newer command's record and a renamed bridge's queue still post. A
vanished snapshot entry is a move. Damage and an unreadable queue are
named once, as standing problems, beside the good records behind
them, and again only when they go and return.

The proved bytes are staged private under the sink's `posting/`, where
the cap cannot take them, and removed whatever the answer. The URL,
token and staged path stay on `curl`'s standard input, and only a path
that configuration can name exactly rides in it: a staged path that is
not UTF-8, or holds a newline, retries by name and keeps its record
rather than naming some other, missing file lossily. A small runner
owns that input, because the shared bounded runner drops stdin. Every
pipe is nonblocking, output is drained in bursts and kept only to a
bound, the child leads its own group, and the whole delivery is
bounded at 20 seconds, past `--max-time` 15. A grandchild holding a
pipe cannot hold the worker, a spewing child cannot starve the
deadline, and a child past the bound is killed with its group and
reaped. A nonzero exit retries whatever code was printed. Order,
answers and backoff otherwise stand.

A drop is counted only when its removal succeeded. Aged, refused and
delivered records that cannot be removed are logged once and counted
never, and a vanished one is counted by whoever moved it. Counts stand
under one short per-sink lock, taken for the count read and write and
nothing else, so concurrent counters lose none. The count saturates,
newer keys ride through, and a present file that is not one object
with a whole count is logged and left exactly as it stands. The guide
and changelog name these terms. Agentctl 0.4.4, the patch from this
base, in every copy.

# Acceptance Criteria

- Carry brings a nested shared token once with private parents, names
  a missing shared token under both sinks, and keeps the old report.
  A readable, linked-readable, damaged, dangling or pipe token leaves
  the fresh state empty on a timed thread, a repaired retry succeeds,
  and a dangling configuration or standing token destination stands.
- A link, corrupt file, directory, pipe, sealed file and wrong schema
  ahead of a good record post nothing and do not stop or hang it, each
  named once. Hand, overflow and temporary names are not records, a
  linked queue sends nothing, and the shape table refuses an array,
  duplicated keys, a bad kind, operation, fields, sender and reaction
  while newer keys pass.
- A snapshot entry taken during a slow post posts no second body and
  counts nothing. An unreadable queue is logged once and delivers
  when opened. The cap charges only canonical records.
- A state root that is not UTF-8, and one holding a newline, run no
  `curl` at all, name the path, keep the record and count nothing.
  `curl` exit 56 with 200 and with 400 both retry and keep the record.
  A hanging or spewing child is bounded and its staging taken back, a
  grandchild holding a pipe does not hold a delivered post, and the
  token and URL stay off argv. Order and backoff tests stand.
- Aged, refused and delivered unremovable records are logged once in
  three looks and counted never. Twenty counters leave twenty,
  damaged, linked and pipe counts stand, the largest count saturates
  with a newer key, and pipe configuration and token refuse promptly.
- Hostless and spaced URLs, an empty token and duplicated
  configuration keys refuse, while 0644 and valid operator links load.

# Notes

[spacecraft-preview] Resolution: a sink proves its configuration,
tokens, directories, records and counts through descriptors, posts
only staged proved bytes under a bounded child, and counts only a
removal that happened, once, under a short lock; agentctl 0.4.4 in
every copy.

Residuals, named rather than hidden. #708 vt-live-push completeness
is untouched. The cap can still delete a record whose proved bytes
are being posted, counting a drop that was in fact delivered, because
there is no claim step; a delivered record that cannot be removed is
reposted and deduplicated by `event_id`, and a refused unremovable
one is offered again each pass. An unremovable canonical entry keeps
a queue past `max_queued` rather than costing a good record behind
it. Future-dated names after a clock step read as no age, crashed
enqueue and posting temporaries are not cleaned, and same-millisecond
order across processes is by writer, not arrival. A huge regular
record is read into memory, damaged records are proved again on every
look although they are logged once, and a same-length rewrite or a
directory swapped after its look, by this account, is not detected.
The count lock waits if its holder is stopped, a state path that is
not UTF-8 or holds a newline still cannot ride in a `curl`
configuration, so nothing is delivered from it rather than an empty
body being delivered in a record's place, and `deliver`
panics on a retry slice shorter than the sinks, which its one caller
sizes correctly.
