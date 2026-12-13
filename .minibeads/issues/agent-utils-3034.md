---
title: 'failed-digest-state-failures: a failed digest records exactly what its text names'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T18:50:38+00:00
updated_at: 2026-12-13T18:50:38+00:00
closed_at: 2026-12-13T18:50:38+00:00
---

# Description

[spacecraft-preview] The failed-queue digest (#903 queue-failed-digest)
is the one thing that tells an agent a delivery was parked in `failed/`
as possibly submitted and will never be retried. It is Rust-only, in
`rs/agentctl/src/failed_digest.rs`. The worst defects needed no damage
at all: a successfully delivered digest could record entries it never
named, a filing that failed again was never digested again, an entry
that aged past a day was dropped by one global boolean, two legal
caller-chosen identifiers were invisible, and `failed ack` could
overwrite an earlier archived filing. State damage then added a panic
after a move, a hang under the digest lock, and a digest queued before
its shown record could be written. Every case below was probed on the
base with the real module and the real queue crate, and verified in the
code before the fix.

Named was not shown in the text. `digest_text` dropped whole lines once
1,000 characters would be exceeded, the `+N more` line included, but
`pending_digest_at` recorded the first five identifiers regardless,
then appended the backlog summary and truncated the whole text.
Caller identifiers may be 255 bytes, the first line is 80 characters,
and the sender was unbounded, so nine legal 233-byte identifiers named
five, showed two, and lost `+4 more`. A summary could likewise be cut
after its identifiers were added to the named set. A delivered digest
therefore recorded three entries nobody was told about, and no later
digest would name them.

A refiling under the same identifier was suppressed for ever. Shown
state is `id -> shown_at`, but only key presence was tested and
`record_shown` never updated an existing key. The designed proven-not
resend requeues a failed filing under its same identifier; if it failed
again, no digest named it. The same held for an identifier reused after
`failed ack`. Entries also aged out silently: everything older than
the later of enablement and 24 hours ago was backlog, gated by one
global `backlog_summarised` boolean, so an entry filed after enablement
and then left for 25 hours while no digest ran was pending nowhere once
the flag was set, and overflow past five per interval aged out the same
way. Shown filings already were the truth; the boolean only lost
unshown entries.

A backlog digest left in a composer was not agentctl's own draft.
`digest_draft_entries` stripped the header and a count trailer, but not
the backlog summary, so a digest with one new and one old entry was not
recognised where the plain control was. That defeats the #989
agentctl-own-draft-submit recovery exactly when a summary rode along,
and the draft could wedge the pane as foreign text.

Legal identifiers were invisible. Any name ending `.error.json` was
dropped, yet sidecars are `<id>.json.error`, so `review.error` never
listed, digested or acknowledged under `--all`. Every `failed-digest-`
identifier was dropped too, while the drain deliberately keeps a raw
slash command under a caller-chosen digest-shaped identifier filed
failed; the listing, digest and acknowledgement then could not see that
filing.

`failed ack` destroyed and misreported. A plain rename overwrote a
same-day `failed-archive-<date>/<id>.json`, so acknowledge, reuse,
refail, acknowledge kept only the second filing. A duplicated
identifier archived first and then errored, with shown never recorded.
A nonexistent digest-prefixed identifier answered success and created
the archive, against the CLI help's exit 1 for an identifier naming no
entry. Sidecar rename failures were dropped, one stray invalid filename
blocked `--all` with no name worth acting on, and no digest or delivery
lock was taken, so the unlocked read-modify-write of shown state could
lose a concurrent digest's shown and interval update (inferred from
the code, not raced). One digest call also scanned `failed/` three
times and reread state between, so a pre-enable entry arriving between
the second and third scans could set the flag without being summarised
or shown (inferred; no hook stages it deterministically).

Any present state was trusted or defaulted. The reader was a plain
`read_to_string`, defaulting on every error and parse failure, with no
schema, type, duplicate-key, mode, link, size or timestamp check.
`shown: []` made `record_shown` answer success recording nothing, so
the same entry digested again every interval. `[]` panicked, in an
acknowledgement after the move. A wrong schema with a string shown time
read as shown at zero and suppressed the entry, and a planted
`../../x` key reached path joins. Corrupt bytes were overwritten with
shown emptied and the write error dropped. An `enabled_at` or
`last_digest_at` of `1e100` stopped digests effectively for ever, and
`AGENTCTL_FAILED_DIGEST_MIN_MINUTES=inf` passed the positive filter. A
pipe at the state blocked a digest under the digest lock; pipes at an
item or sidecar blocked the same plain reads.

The digest was queued before it could be recorded: enqueue, then
`record_shown`, then a reread and a second write for the interval and
flag, with shown stamped at real time even for a fixed-clock caller.
With a directory at the state, each call errored yet left a live digest
and superseded the previous one; the watcher caller takes
`.ok().flatten()`, so it never learned the identifier and never
discarded that digest as unconfirmed, and no interval was recorded
either. A crash between the two writes kept shown but lost the
interval.

Items were read whole and quoted raw. No cap, no-follow, owner, type or
document-identifier check: a symlinked entry listed outside text under
the link's identifier, `failed_at: 1e100` saturated to the newest entry
for ever, and only the first line went through the queue's text rule.
Sender text reached the digest and the plain `requests` listing raw and
unbounded, a raw escape and an injected line of its own in the probe,
and the failure detail was likewise raw. Directory errors were
flattened away, and `discard_unconfirmed` plain-read the pending item,
counted a null `stranded_at` as typed, plain-renamed to `cancelled/`
and dropped sidecar failures.

# Design

One snapshot and one plan, substantively in
`rs/agentctl/src/failed_digest.rs`, with every public signature kept, so
the status, CLI, watcher and stale-draft callers do not move. No new
flag, config, schema field, lock name, directory, cadence, label or
transport. The sender and first-line helpers the rest of the crate
shares keep their behaviour; bounding is at the digest's own showing
edge. Two test fixtures outside the file, in `stale_draft.rs` and
`submission.rs`, wrote shown state with no schema in a public file and
now write it as its writer leaves it; that is the only move outside the
module, beside this issue, the changelog and the version copies.

Checked bounded reads are file-local, in the #3028
landing-queue-state-failures pattern. A missing file alone is absent.
The state is one private owner regular file through
`O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, at most one link, the 64 MiB cap
refused from the opened length naming size and cap, a changed length
refused, and strict JSON for duplicate keys. The cap is generous
because shown grows legitimately, and the exact document to be written
is refused past it before anything is queued or moved. Items and
sidecars take the same open as owner regular files, 4 MiB and 1 MiB,
with no private-mode rule, so the other edition's queue files still
read. A damaged, oversize, linked, pipe or unreadable valid-identifier
item stays listed by its filename identifier with a bounded reason and
no quoted text, never skipped and never blocking the scan, because
skipping it would hide a failure; corrupt regular JSON keeps its
raw-first-line listing within the cap, a document whose `id` is present
and differs from the filename is distrusted the same way, and a sidecar
that cannot be trusted quotes nothing and names its reason only when
the item carries no detail of its own.

The state is strict under the same schema: the schema exactly, `shown`
an object of valid message identifiers to sane times, `enabled_at` and
`last_digest_at` sane when present, `backlog_summarised` a boolean when
present, and unknown keys kept as today for forward compatibility.
Sane is finite and between the epoch and the end of 9999, not relative
to `now`, so a clock step and the fixed-clock tests still load.
Mutators (`queue_digest`, `record_shown`, `ack_failed`) refuse
present-but-invalid state with bytes alone and nothing queued or moved;
the infallible readers degrade to empty or `None` and never overwrite.
That asymmetry is the price of the held signatures, and the watcher
swallowing the mutator error is a named residual, not a reason to
default. A baseline first recorded by a reader is established under
the digest lock from state re-read there, so it can clobber no digest
recorded meanwhile.

Selection is by filings, not identifiers. The snapshot keeps each
entry's precise failure time beside the public whole seconds: the
first sane of the sidecar's `failed_at`, `delivery_failed_at`,
`queued_at`, then modification time. Unshown means no shown key or a
filing later than its shown time. Recording writes the later of `now`
and the filing time per identifier, updates an existing key and never
moves one backwards, so a future-stamped filing does not repeat. The
public `record_shown` validates identifiers and stamps now.

One plan's named set is its text. From one validated state and one
`failed/` scan, unshown in-window filings stand newest first and all
other unshown filings as one older summary, with `backlog_summarised`
written for compatibility but never deciding. The shown sender is
bounded on one line under the text rule, the failure detail likewise,
the count and older-summary lines are reserved first, and then the
longest prefix of at most five whole item lines that fits 1,000
characters beside them is taken, the count judged from what actually
fit. Named is exactly the itemised filings, plus the older filings only
when their summary line is in the text. `digest_text` is a wrapper over
the plan. `digest_draft_entries` judges what follows the known lines
exactly: only the count and summary trailers the plan can write, in
that order, whole or cut where the composer stopped drawing them, so a
trailer's number is never read into a line ending in digits and a
person's extra line still fails.

Legal identifiers are visible: the `.error.json` filter is gone, and a
digest item is its flag, or its prefix without a `raw_slash` record,
mirroring the drain. All state mutators take the existing
`.failed-digest.lock` through the queue library, with the path still
naming the locked file at one link after the wait; internal locked
variants do the work, because the plain flock is unregistered and a
second description on one thread would wait on itself. An
acknowledgement then takes the delivery lock, the same
digest-then-delivery order a serialized enqueue already uses; its only
caller holds neither. A missing queue or entry is refused before
anything is created, lock files included.

A digest is queued once and written once. `now`, state and the exact
outgoing state are validated before the enqueue; then one atomic write
carries shown, `last_digest_at` and the flag, all at the supplied
`now`, a baseline first recorded by the call standing even when no
digest follows. If that write still fails, the unrecorded digest is
withdrawn best-effort and the error answered, never an identifier the
caller cannot discard and never silent success. Non-finite environment
intervals fall back to the defaults, and an insane clock is refused
before anything is created.

`failed ack` prechecks everything: identifiers deduplicated in order,
an invalid, missing or digest identifier, an invalid filename under
`--all` by name (UTF-8 or not), any existing archive item or sidecar
destination, and the outgoing state, all before creating the archive
or moving a byte, and again under both locks. Moves are the queue
library's transitions, which refuse replacement and sync both
directories, sidecar failures are propagated by name, and shown is
written once. `discard_unconfirmed` reads the pending item through the
queue library, counts only numeric typing stamps, judges both
destinations first and transitions rather than renames.

No guide or harness-matrix change: no harness support moves, no guide
names the state file, a size cap or a looser file contract, and the
`failed ack` help already promises the exit status this restores. The
embedded guides were checked again at implementation time.

# Acceptance Criteria

- Nine legal 233-byte identifiers: the named set equals the identifiers
  in the text and the rest count is exact, with an older summary riding
  and at the 1,000-character cap itself.
- Aged-out post-enable and overflow entries are summarised once; a
  refiling after shown and after acknowledgement digests again, a
  same-instant filing does not, and a future filing is shown once.
- `review.error` and a raw slash digest-shaped filing are listed,
  digested and acknowledged; a flagged and an unflagged digest stay
  excluded.
- A summary digest draft, and both trailers together, are recognised,
  cut or whole; a person's lookalike with an extra line is refused.
- The state table (`[]`, `shown: []`, a string time, a planted key, a
  wrong schema, duplicate keys, huge stamps, a string flag, corrupt, a
  directory, a pipe on a thread, a link, a hard link, a public mode,
  over cap) is refused by every mutator with bytes alone, nothing queued
  and nothing moved; unknown keys load and are kept.
- Pipe, link, directory, oversize and identifier-mismatched items are
  listed by identifier beside a healthy entry, a corrupt item keeps its
  raw first line, a pipe sidecar quotes nothing, and sender controls and
  a newline show on one bounded line.
- A duplicate acknowledgement archives once, a same-day collision is
  refused with both filings kept, a sidecar destination alone is judged
  first, digest-only and missing identifiers create nothing, and a stray
  `--all` name is refused by name.
- A state write failure after the enqueue leaves no live digest, through
  a write seam and not a sleep; a null typing stamp is withdrawn,
  non-finite intervals fall back, an insane clock creates nothing, a
  lock replaced while a writer waits is refused, two concurrent drainers
  still show each entry once, and the existing thirteen tests stand
  except the fixture modes and schema the strict reader requires.

# Notes

[spacecraft-preview] Filed and closed here: the next free number under
3200, free at every local and remote branch tip when rechecked on
`9ae63f25e`, the local `origin/main` at dispatch. agentctl 0.3.20, the
patch from this base, in every copy.

Residuals, named not hidden. A digest recorded shown but unconfirmed,
expired or superseded is not retried: that is the deliberate best-effort
flood fix in the held watcher caller, and changing it wants a
delivery-proof identity and that caller, a separate slice; this slice
only makes a delivered digest tell what it records. The watcher
swallows `queue_digest` errors, so refused state stops digests while
`status` and `requests` still list the entries, and state already
oversize, public or corrupt is unrepairable through the tool. The
infallible listing cannot name an unreadable `failed/` directory or a
non-UTF-8 filename; mutators refuse the first and an acknowledgement
names the second. A summary alone in a composer names no record that
could vouch for it, and a digest the old code truncated with an ellipsis
is still not recognised. A plain caller identifier under
`failed-digest-` with no `raw_slash`, and a digest-shaped record that
cannot be read at all, are still indistinguishable from an unflagged old
digest; reserving the namespace at enqueue belongs to the drain or the
queue library, and the status identifier list and revive path still
filter the prefix, where `failed_entries` now shows the filing. A
stampless refiling that falls back to the original `queued_at`, a
same-instant refiling, and a wall clock stepped backwards past a shown
time can still suppress one digest; a filing-instance field would close
it and is not needed here. Shown state grows for ever and a digest's
`failed_ids` grows with the older set; the state cap refuses loudly
rather than pruning, because archived identifiers are still draft
evidence. Entry count is not capped, since a count cap would hide
failures; each file is capped and one scan replaces three. An entry can
leave `failed/` between the snapshot and the enqueue, since the delivery
lock cannot be held across a serialized enqueue that takes it again; a
non-cooperating swap after a descriptor check, unvalidated parents of
the queue root, explicit huge finite intervals, a torn same-length
rewrite, and a multi-file acknowledgement failing between item and
sidecar remain. Identifiers of 251-255 bytes validate but cannot be
filenames; that is the queue library's bound, not this file's.

Verification is recorded in the commit body.
