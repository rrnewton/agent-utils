# Durable prompt queues for interactive coding agents

A program that types prompts into a coding agent's terminal must never type one
prompt twice, must never lose one, and must be able to say afterwards what
happened to each. This Rust library holds the file and process half of that
contract, so that several programs (a drainer that types, a sender that only
enqueues, a status reader) share one on-disk format:

- `queue`: the queue directory and its phases (`inbox/`, `inflight/`,
  `processed/`, `failed/`), message identifiers, enqueue with a duplicate check
  across every phase, state lookup, withdrawal, queue order, quarantine, and
  the claim judgement and settlement that consolidate duplicate copies an
  older queue may hold.
- `fsio`: owner-only directories and locks, crash-safe JSON writes, and renames
  that never replace a file.
- `identity`: the identity of a process generation (`boot_id`, `pid`,
  `starttime_ticks` and executable image), whether it is still alive, and
  whether it is an ancestor of the calling process.
- `registry`: where an agent registry keeps each agent's directory and
  lifecycle locks (`agents/<name>/`, `locks/<name>.lock`, and the older
  layout's `<name>/` and `.<name>.lock`), so every program reading a registry
  finds the same agents in either layout.

An item moves to `inflight/` before it is typed, so a crash can never cause a
second paste: an item found there afterwards is quarantined, not replayed,
unless its stamps prove no input began and no other copy answers it first.

One identifier should stand in one phase, and enqueue refuses a second one,
but older writers could leave copies behind — a resend that wrote `failed/`
beside a dated archive, two archives, an in-flight claim beside a filing.
A decisive settlement therefore reads every copy (`queue_copies_for`,
`failed_filings_for`) and merges them into the record that can only get more
careful (`merge_queue_copies`): typing stamps and possibly-submitted flags
join, attempt counts take their maximum, the latest operator release stands
with its own reason, and the reach verdict keeps the answer that bars the
most. Copies that disagree on the prompt itself — its identifier, text,
original text, delivery order, raw-slash provenance, or a `send_kind` both
carry — refuse by name with nothing written or moved, as an unreadable
duplicate and a copy naming a different id than its file do, whenever a
caller asks those copies readers for a named identifier. A kind only
one copy carries wins over an absent or `null` one, `typed_as` isn't
identity, and a missing `id` leaves the file name in charge. A drain
claim isn't that reading, though: `judge_pending_claim` asks about other
copies by presence first and answers `Alone` for a lone item, so a lone
misnamed pending item keeps the drainer's established path and types
under its document's own id in agentctl's editions.

`judge_pending_claim` is the piece a drainer calls before typing, with the
delivery lock held. A processed record with no claim in flight settles the
set, a tombstone or a cancelled copy retires it, and a claim in flight or a
decisive filing (`failed_filings_decisive`) holds just that item in words
the result can name. Decisive means any copy in `failed/`, any barrier
filing released or not, or an ordinary archive that's unsafe; a safe
ordinary archive alone doesn't bar a fresh pending copy, whose pending
copies merge without filing stamps into their canonical lane. A merged
ordering item carrying `not_after`, a supersede key or raw-slash provenance
refuses instead. `pending_duplicate_hold` reads that hold without writing,
`other_copy_or_tombstone` lets a batch end before a candidate whose own turn
must judge it, and `settle_processed_failed_barriers` clears a failed
barrier a processed record answers where no proof scan runs.

Recovery judges every copy on the claim's original bytes before any rewrite
(`judged_inflight_copies`), so a refusal leaves the claim identical and an
unreadable claim beside other copies refuses by name, while a lone torn
claim keeps its raw quarantine. A processed copy settles the claim against
itself; otherwise recovery consolidates it with `failed/` and every archive
through `transition_into_failed` instead of refusing its destination on
every drain. `inflight_copies_block_repend` keeps a never-typed, stranded
or provably unread claim for recovery beside a decisive filing, a processed
record or a cancelled copy, and a claim that does return to a pending lane
merges with the copy there. `transition_into_processed` removes the stale
filing, pending and cancelled copies beside a confirmed delivery, refusing an
in-flight copy another drain may be typing. Before that move deletes anything
it stamps the work a settled barrier held, since the tombstone or cancelled
copy proving the hold is what the move takes away, and only a tombstone the
state check calls spent goes with it. A lone torn filing stays forensic
material, a lone delivery moves without a reread, and withdrawal judges and
removes every pending copy. The single-phase lookup hasn't changed its
contract, though, and no wider claim covers it: `message_artifact`, and
`message_state`, `settled_message_state` and `settled_message` over it,
still error with no paths
on an identifier in several ordinary phases, or on a document whose id
isn't its file name. A caller that has to answer
duplicates — agentctl's resend and receipt do — reads the copies itself
rather than asking there, while agent-teams still asks the lookup and
still meets that limit. The crate is at 0.2.0 for this stack, and that
unlanded minor carries the claim judgement too rather than earning another
bump: `QueueItem` grew public delivery-order fields, cancel, recovery and
withdrawal changed behaviour, and this machinery is new public API. It's an
internal library, so it keeps no changelog of its own and its consumers
record the effects.

Prompts can also expire, be cancelled, or supersede an older copy. An item in
the second pending directory, `inbox.v2/`, may carry `not_after`; a tombstone
in `cancel/`, written without waiting for any lock, asks every drainer not
to type an item. A tombstone waits while a live copy stands pending or in
flight, while a barrier filing stands in `failed/` or a dated
archive, its released stamp notwithstanding, or while no directory holds its identifier yet; it's
spent once only processed, cancelled or ordinary failed copies stand, since
nothing there can type and nothing holds a gate. Setting an item aside
consumes a spent tombstone whatever the reason, drains sweep the spent ones
an older writer left standing, and a queue carry copies a tombstone only
when the new queue still gives it work or when neither queue has seen its
identifier. That split is what keeps a spent tombstone from refusing a queue
to a drainer that can't settle one, while a waiting one still does. An item with a `supersede_key` replaces every still-pending item with
the same key when it is enqueued (under the delivery lock), so only the
newest copy of a periodic notice is typed. A drainer checks expiry and
tombstones after it moves an item to `inflight/` and before it types, and
sets such an item aside in `cancelled/` untyped; superseded items land there
too, marked `superseded`. These directories exist only once something used
them, so a drainer that knows only the first four can tell a queue it must not
touch.

An `inbox/` item may also carry a delivery order: a barrier with a sequence,
or a dependency on a named item. Writers can't combine an order with
`not_after`, and the crate's lane rule refuses the shape. An in-flight barrier
holds everything; otherwise pending and failed barriers rank together, a
pending copy beside its own holding filing ranking as the filing, so a
failed head — in `failed/` or a dated archive, a malformed order included —
means nothing types until transcript proof, a proven non-arrival, or an
operator's cancel ends the hold. Only barriers join the gate from `failed/`,
which is why a failed ordinary dependency releases what waited on it.
Cancelling a failed barrier stamps `delivery_order_released_at` and its reason
on every filing where it stands rather than moving it, and a holding filing
is released beside any other copy: an archived barrier beside a processed
copy isn't too late, while a pending or in-flight copy beside it keeps the
tombstone that stops that copy. A tombstone a contended cancel leaves is
honoured by the gate at once, then settled onto the copies by the next Rust
drain or wrapper scan, which removes it unless a live copy still needs it.
Acknowledging a failure only archives it, so it releases nothing. The crate
also records what a barrier held: `delivery_order_held_at` on the pending
ordinary work a standing barrier holds, written before recovery, a tombstone,
expiry or typing can settle the barrier, and `latest_settled_barrier` for a
queue whose barrier settled under a build that wrote no stamp. That stamp is
the item's durable exemption from a pending bound, so releasing the barrier
can't expire the work it was meant to release; work queued after the release
keeps its ordinary bound, and an item's own `not_after` still ends it.
`barrier_has_held` and `settled_barrier_held` are the one question expiry and
a receipt share for work queued before the stamp existed, so a receipt can't
promise a bound expiry then refuses to enforce, pending or in flight. A
barrier an older build withdrew or deleted leaves no artifact for either of
them, though. Cancel reasons keep at most 2,400 bytes
(`CANCEL_REASON_MAX_BYTES`, `bounded_cancel_reason`), truncated with a marker
on a character boundary on the tombstone, the release stamp and the set-aside
detail alike; the longest reason a caller can validly build is 2,238 bytes,
so the bound cuts only an operator's unbounded note. The attempt bound and
the arrival recheck aren't the crate's, since they need a pane, so the
consuming program's guide states which filings may requeue. That bound
does have to follow the claim, though: a drainer that reloads and merges
copies after a readiness wait re-derives the count from the merged
document and judges it again, as agentctl's editions do, or a copy
arriving during the wait could type work whose attempts are spent. A
retirement has to fall through the claim judgement to that count and
then the set-aside reading, at the item's turn and the reload alike, or
a tombstone loses the operator's reason to hardcoded words and a count
that isn't a count never quarantines its raw bytes. A deadline that
reaches the bound likewise wins over it, but the sites order the
delivery-order gate differently: expiry and the turn ask the reading
before the gate, while the reload asks it for a remembered retirement
before the gate and then runs the gate before a deadline alone, so a
spent, expired document can expire standing yet file malformed or stay
held when the edit lands during the wait. A readiness refusal that
judges the stale pre-wait document, and an occupied claim lock that
returns the prompt pending, don't end that deadline expired either.
Selection still has to agree with the reading, or the standing
document gets no answer where the racing one does: a drainer that won't
take the lane writers use, `inbox.v2/`, a waiting tombstone, an
`inbox/` `raw_slash`, or a valid future hand edit in `inbox/` — a whole
number of unsigned milliseconds within 64 bits, since a future float
is invalid — still judges a readable passed or invalid deadline there
once the claim judgement leaves it clear: a clean copy expiry reaches
ends expired there, its count unparsed, while a copy that reaches its
turn instead, carrying typing evidence or in a drain that doesn't run
expiry, meets the count parse first and quarantines its raw bytes
where the count isn't a count. A document its reader won't read at
all, a lone surrogate or very deep nesting included, gets the torn
file's answer at its site rather than expiring — a lone standing
prompt quarantines raw at its turn, a damaged copy in a judged
duplicate set errors with nothing moved, and a scan that skips what it
can't read skips this too. An unreadable tombstone says nothing in the
reading, where an invalid count still quarantines first and a
cancelled copy answers "already retired". The readers outside a drain
follow the same rule: its carry reads the prompts through the queue
reader itself, their order included, so a FIFO can't block it under
the delivery lock and a symlink or a document with no text stays in
the archive, while tombstones and failure sidecars copy as their
exact bytes and a sidecar that isn't UTF-8 simply doesn't count in
status. Its archived-queue sweep skips what the queue reader won't
read, guards the notice row for a field the reader accepted, and
keeps a row only where the destination holds the filing. The
publication is the line: a directory fsync that fails after the
replace, or a source that can't be unlinked from a read-only lane,
keeps its row, since the item is filed and nothing sweeps the
archive again on its own, and a sidecar that can't be written
doesn't unfile the item beside it. The closing
duplicate-hold rescan is the drainer's too, over the paths it selected,
since only it knows what that drain was asked to take.

The queue item, cancellation tombstone and quarantine sidecar formats are
defined once by the types in `src/schema.rs`; the JSON Schemas generated
from them are checked in under `validation/schemas/` in the source
repository, and other languages validate against those schemas.

Typing into a terminal, readiness checks and cross-queue typist locks belong to
the program that drains the queue. The crate documentation describes the
on-disk format in full.

Linux only: process identity reads `/proc` and uses pidfds.
