---
title: 'queue-retire-state-failures: queue retire lists in queue order and never calls incomplete or unreadable evidence settled'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T18:18:53+00:00
updated_at: 2026-12-13T18:18:53+00:00
closed_at: 2026-12-13T18:18:53+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/queue_retire.rs` is the operator's
cleanup tool for a prompt delivered outside the queue while delivery was
broken: `agentctl queue retire` lists the pending copies and moves them
to `cancelled/` through the same tombstone primitive as `agentctl
cancel`, so no drain types a duplicate later. The command has no Python
twin, so there is no second edition to move. Open #1995
agentctl-muse-working-delivery only originated the command, and #2739
agentctl-headless-queue-items-vanish and #2804
agentctl-queue-undeliverable-head-blocks do not cover this.

Ordinary order was wrong, with no corruption at all. `pending_entries`
truncated a fractional `queued_at` to `i64` seconds, sorted by
identifier and put untimed items last, where the queue contract is the
exact numeric `queued_at`, then file name, untimed first, as
`pending_in_queue_order` drains it. Probed on the base, `z-early` at
10.1 and `a-late` at 10.9 listed backwards — two ordinary prompts in
one second — behind which an untimed and a string-timed item came last
instead of first. One identifier in both lanes listed twice,
dry-ran twice, and really reported `retired` and then
`already_cancelled` for one prompt.

A pipe hung even an unrelated named retire. `retire` scanned every
pending file with a plain `read_to_string` before it looked at its
targets, so the tool used while delivery is broken waited for ever on
a FIFO it was not asked about; the probe needed an outer timeout. A
symlinked pending item was followed and listed with the outside file's
time, and a directory item listed untimed; both dry-ran `would_retire`
and really errored. Device behaviour was inferred only; `/dev/zero`
was not read.

Enumeration failure was absence. With `inbox.v2` at mode 000, a hidden
item there and a good one in `inbox`, the listing and the all-pending
dry run showed only the good item and called it `would_retire`. The
real run did error inside `cancel` when it inspected the other lane,
so there was no false real success, but the evidence an operator
decides from was silently shorter. A lane that was a file was skipped
in listing and dry run, a symlinked lane listed and dry-ran the
outside item and then really refused the unsafe directory, and a
queue root that was a file listed empty and dry-ran a named item
`unknown`.

A dry run invented its own phase rules with `is_file`, so it disagreed
with the primitive in ordinary and damaged states alike. An inflight
item dry-ran `unknown` and really reported `inflight`. A sole corrupt
cancelled, inflight or processed artifact dry-ran `already_cancelled`,
`unknown` or `too_late` and really errored; a cancelled symlink
dry-ran settled and a processed directory `unknown`. A corrupt,
mismatched-identifier, absent-identifier, directory or symlinked
pending item all dry-ran `would_retire` and really errored. Worse,
`--all-pending` had no preflight beyond identifier shape: with a good
item first in its order and a corrupt one second it cancelled the
good item, then returned only the corrupt item's error, so the caller
got no outcomes for the mutation that happened. A corrupt second lane
of one identifier, and a corrupt cancelled copy beside a pending one,
were likewise found only after a copy had moved, by the primitive's
own reading order.

Empty `--all-pending`, real and dry, errored `nothing to retire: name
at least one --entry or --all-pending`, although `--all-pending` was
named. An invalid ASCII identifier was listed and already blocked
all-pending before any mutation. A non-UTF-8 name listed lossily here,
while the canonical `json_paths`, and therefore the drain, skips it.
Several phases were probed for the design: pending beside cancelled
really `already_cancelled`, pending beside failed, inflight or
processed really `retired`, inflight and cancelled
`already_cancelled`, inflight and processed `too_late`, cancelled and
processed `already_cancelled`; and a held delivery lock and a
possibly-submitted `raw_slash` item dry-ran `would_retire` and really
reported `tombstoned`.

# Design

`rs/agentctl/src/queue_retire.rs` and one caller line in
`rs/agentctl/src/subagents.rs`, plus this issue, the changelog and the
version copies. No `agent-queue` change: the queue primitive is the
contract this reads, not this slice's to move. No flag, schema, field,
outcome, lock or transport change, and `PendingEntry.queued_at` stays
whole seconds; only the order becomes exact. `pending_entries`
becomes `Result<Vec<PendingEntry>, String>` and `pending_queue_entries`
maps it with `fail`, because keeping a lossy `Vec` wrapper would keep
the false listing.

- A listing matches the drain. A missing root or lane is empty; a
  present root or lane that is a link or not a directory is an error
  by name, judged by `symlink_metadata` so no lane is taken from
  elsewhere. `agent_queue::queue::json_paths` propagates list and
  entry errors and skips non-UTF-8 names as the drain does, and the
  identifier is the drain's own `message_id_from_path`, so `.json`
  itself lists under the empty identifier and then blocks all-pending
  as invalid. Each item is read once through
  `agent_queue::fsio::read_json` — `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`,
  a regular file owned by the caller — and a read or parse failure is
  an untimed entry, exactly as `pending_in_queue_order` treats it, so
  a pipe, link, directory or corrupt item is visible and never hangs
  the list, and no outside time is taken from a link. The order is
  untimed first, then `f64::total_cmp` with `-0.0` made `0.0`, then
  file name rather than identifier (`d-.json` precedes `d.json`),
  then lane, and the first copy of an identifier in that order is the
  one row. Invalid identifiers stay listed, because the drain
  quarantines them. No size cap: no queue writer bounds an item, and
  the canonical reader has none. No new directory mode or owner
  policy: on a write the primitive repairs a public directory or, for
  a lane others can write to, refuses it, and it accepts public
  regular items, so a private-directory refusal here would be a new
  legacy break, not this slice.
- One inspection behind a dry run and a real preflight. Every target
  identifier is validated first; then, for one identifier, the root,
  the six phase directories and `cancel/` are checked for type when
  present, and presence is taken by `symlink_metadata`, propagating
  every error but not-found, so a phase directory that cannot be
  searched errors because the item cannot be proved absent there.
  Every pending copy is loaded through `queue::load_message` and must
  store the identifier its file name says, which is the strictness the
  primitive's own state lookup applies. A cancelled copy that would
  be the sole survivor of setting the pending copies aside is loaded
  too, because the primitive reads it again at the end and a corrupt
  one otherwise removes the pending copy and then errors; a copy in
  any other phase beside a pending one is not, because `cancel`
  resolves it by presence. With no pending copy a sole present
  artifact is loaded the same strict way, and several artifacts are
  judged by presence, as `cancel` resolves them without loading them.
  A tombstone in `cancel/` is no artifact: it holds no text, and the
  primitive keeps a sole one unknown or consumes it setting an item
  aside, a pipe there included. The dry outcome is pending
  `would_retire`, else cancelled `already_cancelled`, else processed
  or failed `too_late`, else inflight `inflight`, else `unknown`.
- No unrelated scan, and no unreported partial run. A named retire
  validates and inspects only its named identifiers, so an unrelated
  pipe or corrupt item cannot hang or block it. All-pending lists,
  validates every identifier and inspects every target before the
  first `cancel`, and named targets are preflighted whole too, so the
  probed good-then-corrupt case, a damaged item queue order puts
  after a good one, a corrupt second lane and a corrupt sole-survivor
  cancelled copy all change nothing. Empty all-pending is `Ok([])`,
  real and dry, and creates no queue; empty named input keeps today's
  error. Repeated named identifiers stay repeated rows, `retired`
  then `already_cancelled` for real, because deduplication is only
  proved for the two lanes. A failure inspection could not see — a
  race, or a lane that lists and reads but will take no write — names
  the outcomes already completed in its error, so no completed
  mutation is left unreported; with nothing completed the error
  is today's, word for word.

Deliberately not done: no lock probe and no `raw_slash` reading of its
own, because taking or trying the delivery lock here would be a new
lock edge to answer a listing; no repairing, deleting or quarantining
a damaged artifact, which is the drain's and the operator's; no
directory mode, owner or item-size policy, for the reasons above; no
change to the primitive's presence resolution of several phases; and
no guide or harness-matrix change, because no guide states the loose
behaviour — the CLI help's outcomes, repeated `--entry` and exit
status all stay true, an empty all-pending now exiting 0 — and no
harness support moves.

# Acceptance Criteria

- Exact order in the module only: untimed and string-timed first by
  name, `-0.0` and `0.0` one time by name, 10.1 before 10.9 across
  lanes with both reported as 10, one time by file name where file
  name and identifier disagree, both lanes one row as the first copy,
  an invalid identifier listed and blocking all-pending whole, a
  non-UTF-8 name skipped, and a missing root and missing lanes empty.
- A pipe, directory, symlink and corrupt pending item list untimed
  promptly on a thread with a receive timeout, no outside time taken
  from the link; dry and real named runs error by name for each; and
  an unrelated pipe does not block retiring a good named item.
- A mode-000 lane, a lane file, a lane symlink and a root file or
  link error in listing and dry run, with modes restored in the test,
  and a processed or `cancel/` file errors for a named item although
  a pending listing does not read it.
- Dry inflight with no tombstone written; a sole corrupt cancelled,
  inflight, processed and failed artifact errors dry and real;
  a cancelled symlink and a processed directory error; a mismatched
  and an absent stored identifier error; a sole tombstone stays
  unknown; the probed good-then-corrupt all-pending, a damaged item
  after a good one named and all-pending, a corrupt second lane and
  a corrupt sole-survivor cancelled copy leave every copy pending;
  and a lane that will take no write fails naming the item already
  retired beside it.
- Empty all-pending real and dry `Ok([])` creating no queue, empty
  named input still an error, and a repeated named identifier
  repeated dry and real. Several phases: pending with each other
  phase dry `would_retire`, inflight and cancelled and cancelled and
  processed already cancelled, inflight or processed with a terminal
  copy too late, a pending copy beside a cancelled one really set
  aside as `already_cancelled`, and both lanes one real row.
- The existing three tests, updated only for
  `pending_entries(...).unwrap()`, and existing CLI and caller tests
  should not move beyond the one caller line: an honest queue lists
  in the order it always drained in, and its artifacts load.

# Notes

[spacecraft-preview] Resolution: queue retire lists the pending
entries a drain would take, in its exact order and one row per
identifier, through the checked reader, with incomplete enumeration
an error by name; one strict inspection of an identifier's own
artifacts stands behind a dry run and a whole-run preflight, empty
all-pending is empty, and a failure after preflight names what
already completed; agentctl 0.3.18 in every copy. No guide or
harness-matrix change, for the reasons above.

Residuals, named rather than hidden. A dry run cannot predict a held
delivery lock, a `raw_slash` quarantine or a race, so `would_retire`
may really be `tombstoned`, as a held lock and a possibly-submitted
raw slash both probed, or `inflight`, `too_late`, `already_cancelled`
or `unknown` if the item moves first; a new item after the scan is
not in an all-pending run, an item that vanishes between listing and
reading lists untimed as the drain sees it, a lane that vanishes
between its type check and its listing errors, and a race after
preflight can still leave the failing identifier's own primitive move
to its error alone, although every earlier outcome is named. A
corrupt, invalid, mismatched, absent-identifier, empty-text, pipe,
link or directory pending item still cannot be retired through the
primitive: it is listed, and all-pending refuses before mutating,
until an operator or a drain quarantine deals with it, so one damaged
item blocks an all-pending cleanup a named retire can still do around
it. A cancelled copy that would be left alone is refused unreadable
even when a held lock or a `raw_slash` copy would have kept the
primitive from reading it. Copies the primitive resolves by presence
stay presence: pending beside a corrupt processed copy probed
`retired`, although a processed copy was typed, corrupt inflight and
cancelled copies probed `already_cancelled` dry and real, an ordinary
lane beside a possibly-submitted `raw_slash` lane reports `retired`
with the raw copy still pending beside the cancelled record and its
tombstone consumed, and a failed item's sidecar is not read. Non-UTF-8
names are invisible, as to the drain. Checked reads stay unbounded in
memory, a huge `queued_at` saturates its reported whole seconds while
its order stays exact, and a negative one truncates toward zero.
Public directories still list: a mode-755 lane and item probed listed,
repaired and retired, a lane others can write to dry-runs
`would_retire` and really refuses by name with the primitive's remedy,
a searchable but unlistable lane answers a named item and errors a
listing, and foreign-owned directories are the primitive's refusal on
a write, a foreign item an untimed listing and a named error. An
empty all-pending does not type the phases it never reads, an unknown
named item really still creates its queue and tombstone as `cancel`
does, hard links, in-place rewrites and a linked ancestor above the
root are not caught, and nothing here repairs a queue.


