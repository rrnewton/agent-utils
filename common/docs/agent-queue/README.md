# Durable prompt queues for interactive coding agents

A program that types prompts into a coding agent's terminal must never type one
prompt twice, must never lose one, and must be able to say afterwards what
happened to each. This Rust library holds the file and process half of that
contract, so that several programs (a drainer that types, a sender that only
enqueues, a status reader) share one on-disk format:

- `queue`: the queue directory and its phases (`inbox/`, `inflight/`,
  `processed/`, `failed/`), message identifiers, enqueue with a duplicate check
  across every phase, state lookup, withdrawal, queue order and quarantine.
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
second paste: an item found there afterwards is quarantined, not replayed.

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
holds everything; otherwise pending and failed barriers rank together, so a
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
keeps its ordinary bound, and an item's own `not_after` still ends it. The
attempt bound and the arrival recheck aren't the crate's, since they need a
pane, so the consuming program's guide states which filings may requeue.

The queue item, cancellation tombstone and quarantine sidecar formats are
defined once by the types in `src/schema.rs`; the JSON Schemas generated
from them are checked in under `validation/schemas/` in the source
repository, and other languages validate against those schemas.

Typing into a terminal, readiness checks and cross-queue typist locks belong to
the program that drains the queue. The crate documentation describes the
on-disk format in full.

Linux only: process identity reads `/proc` and uses pidfds.
