//! Durable on-disk prompt queues and process identity for interactive coding agents.
//!
//! A program that types prompts into an agent's terminal composer must never type one prompt
//! twice, must never lose one, and must be able to say afterwards exactly what happened to each.
//! This library holds the parts of that contract that are about files and processes, not about
//! terminals, so that several programs (a drainer that types, an enqueuer that only writes, a
//! status reader) agree on one format:
//!
//! - [`queue`]: the queue directory, its phases, message identifiers, enqueue with its
//!   duplicate check, state lookup, withdrawal, queue order, and quarantine.
//! - [`fsio`]: owner-only directories and locks, crash-safe JSON writes and no-replace renames.
//! - [`identity`]: a process generation's identity, whether it is still alive, and whether it is
//!   an ancestor of the caller.
//! - [`registry`]: where an agent registry keeps each agent's directory and locks, in both
//!   registry layouts, so every program that reads a registry finds the same agents.
//!
//! Typing into a terminal, readiness checks and the target lock that serializes typists across
//! queues belong to the drainer, not to this library.
//!
//! # On-disk format
//!
//! A queue is one directory, mode 0700 and owned by the user. Apart from the two empty lock
//! files, every file in it is JSON written by [`fsio::atomic_json`] or
//! [`fsio::atomic_json_create`] (mode 0600, synced, renamed or linked into place, directory
//! synced):
//!
//! ```text
//! QUEUE/
//!   target.json          the binding: which terminal this queue types into
//!   .delivery.lock       flock: drains, withdrawals, binding moves, serialized enqueues
//!   .binding.lock        flock: changes to target.json
//!   inbox/<id>.json      pending: never typed
//!   inflight/<id>.json   past the at-most-once barrier, outcome unsettled
//!   processed/<id>.json  delivery confirmed
//!   failed/<id>.json     quarantined, with failed/<id>.json.error beside it
//!   inbox.v2/<id>.json   pending, for drainers that honour the lanes (below)
//!   cancel/<id>.json     tombstone: do not type <id>
//!   cancelled/<id>.json  set aside untyped: cancelled or expired
//!   .message.<pid>.<n>   temporaries of an atomic write in progress, here or in a phase
//! ```
//!
//! **Identifiers.** `<id>` is 1-255 ASCII letters, digits, `.`, `_` or `-`, starting with a
//! letter or digit ([`queue::validate_message_id`]). A generated identifier is the wall-clock
//! time in nanoseconds (20 digits), `-`, and the process identifier. An item's `id` field, when
//! present, equals its file name without `.json`.
//!
//! **One identifier, one phase, and duplicates settle as one prompt.** Enqueue
//! refuses an identifier present in any phase ([`queue::enqueue`]). A serialized enqueue holds the
//! delivery lock across that check, which makes it exact against a drain moving items; an
//! unserialized one can miss an item in the middle of a move, and is safe only for a fresh
//! generated identifier, which the inbox's no-replace create protects. An ordinary move is a
//! no-replace rename ([`fsio::transition`]), but older writers could still leave copies of one
//! identifier behind, so a plain rename isn't the whole story any more. A decisive settlement
//! reads every copy, dated archives included ([`queue::queue_copies_for`],
//! [`queue::failed_filings_for`]), and merges them into the record that can only get more
//! careful ([`queue::merge_queue_copies`]): typing stamps join, attempt counts take their
//! maximum, the latest operator release stands with its own reason, and the reach verdict
//! keeps the answer that bars the most. Copies that disagree on the prompt itself — its
//! identifier, text, original text, delivery order, raw-slash provenance or a `send_kind`
//! both carry — refuse by name with nothing written or moved, as an unreadable duplicate and
//! a copy naming a different id than its file do, whenever a caller asks those readers for a
//! named identifier; a kind only one copy carries wins over an
//! absent or `null` one, and a lone torn filing stays forensic material while a lone delivery
//! moves without a reread. [`queue::judge_pending_claim`] asks about other copies by presence
//! first and answers `Alone` for a lone item, so a lone misnamed pending item keeps its
//! drainer's established path instead of meeting that refusal. Recovery judges every copy on the claim's original bytes before
//! any rewrite ([`queue::judged_inflight_copies`]), settles a claim a processed record
//! answers, and otherwise consolidates through [`queue::transition_into_failed`]; a confirmed
//! delivery removes the stale copies through [`queue::transition_into_processed`] and refuses
//! an in-flight copy another drain may be typing. A claim another copy bars from returning
//! stays for recovery ([`queue::inflight_copies_block_repend`]), and one that does return
//! merges with the copy in its lane. The claim judges the set before typing
//! ([`queue::judge_pending_claim`]): a processed record with no claim in flight settles it, a
//! retirement sets it aside, a claim in flight or a decisive filing
//! ([`queue::failed_filings_decisive`]) holds just that prompt, and clear pending copies merge
//! into their canonical lane without filing stamps, so a duplicate of work that's already
//! typed never types again while a safe ordinary archive alone doesn't bar a fresh copy. The
//! single-phase lookup keeps its own contract, and no wider claim covers it:
//! [`queue::message_artifact`], and [`queue::message_state`] and [`queue::settled_message`]
//! over it, still error with no paths on
//! several ordinary phases or a document whose id isn't its file name, so a caller answering
//! duplicates reads the copies itself while one asking the lookup still meets that limit. The delivery move stamps the work a settled barrier held before it deletes the tombstone or
//! cancelled copy proving that hold, then consumes only a tombstone
//! [`queue::tombstone_state`] calls spent. Withdrawal judges and deletes every pending copy,
//! so its identifier may be queued again: the queue is not a permanent record of every
//! identifier.
//!
//! **Lifecycle.** A drainer holds the delivery lock to claim and commit items, releasing it
//! across its target-lock, readiness and typing waits (see the lock order below). For each
//! inbox item, in queue order, it waits for the target to be ready, renames the item to `inflight/` and records
//! `possibly_submitted: true` **before** typing, then types it. A confirmed delivery moves it to
//! `processed/`; an outcome that may have reached the terminal moves it to `failed/`, never back
//! to the inbox; a refusal proven to precede any input moves it back to `inbox/`. A drain that
//! finds items left in `inflight/` by a crashed drainer quarantines them as
//! `possibly_submitted` ([`queue::recover_inflight`]): no item is ever replayed automatically.
//! One exception is provable: a tracking drainer stamps `paste_tracking: true` and its origin
//! lane as `inflight_from` with the barrier, and `paste_started_at` immediately before its first
//! terminal input; a tracked item with no `paste_started_at` was never typed, so recovery
//! returns it to its origin lane (stamps stripped) instead of quarantining it, unless a
//! decisive filing, a processed record or a cancelled copy already answers the prompt, in
//! which case recovery settles or files the set as one record.
//!
//! **Queue order** ([`queue::inbox_in_queue_order`]): ascending numeric `queued_at`, then file
//! name; items without a numeric `queued_at` (or unreadable ones, which the drain quarantines)
//! come first, by name. A drain takes every `*.json` file in `inbox/`, whoever wrote it, so a
//! file name outside the identifier rules can still reach `failed/`.
//!
//! **Item fields.** The item, tombstone and quarantine sidecar are defined once by the types in [`crate::schema`], from which the checked-in JSON Schemas are generated; other-language mirrors validate against those schemas in their tests. Required: `text` (nonempty string). Written at enqueue: `id`, `queued_at`
//! (Unix seconds, fractional) and `delivery_attempts` (0). A drainer may add `delivery_state`
//! (`pending`, `inflight`, `processed`, `cancelled`), `delivery_error`, `delivery_blocked_at`,
//! `possibly_submitted`, `inflight_at`, `paste_tracking`, `inflight_from`, `paste_started_at`,
//! `confirmed_at`, `delivery_failed_at`,
//! `delivery_attempts` and its alias `tui_delivery_attempts`, `misroutes` (array of
//! `{at, error}`) and `probable_misroute`; and, as the audit trail of a prompt typed into an
//! editor that can hold it unsent, `typed_as` (the text typed, when it is not `text`: a batch,
//! a prompt whose opening was retimed, or one whose control characters were shown), `paste_label` (the numbered placeholder the harness
//! drew for the paste, such as `[Pastedtext#3+12lines]`, without its blanks), `draft_recovered_at`
//! and `draft_recovered_evidence` (when and how a prompt found left unsent in the editor was
//! submitted again), and `stranded_at` and `stranded_passes` (a pending prompt left at the bottom
//! of a TUI's screen after its Enter presses, whose `typed_as` holds the text left there; later
//! drains only press Enter and never type it again). A sender may add fields of its own, such as the
//! original send time of a chat request (`sent_at`, `opening`), or the exact original of a text
//! stored shown (`raw_text`, see the text rule below). Readers ignore fields they do not
//! know, so a field cannot make an older reader refuse an item.
//!
//! **Quarantine sidecar** `failed/<id>.json.error`: `{artifact, outcome, error, failed_at}`, where
//! `outcome` is `possibly_submitted` or `invalid_message`. An `error` that opens with
//! `undeliverable:` ([`text::UNDELIVERABLE_KIND`], outcome `invalid_message`) names an item that
//! can never be typed (blank, or too large once shown) and was filed without typing anything; one
//! that opens with `out_of_attempts:` ([`text::OUT_OF_ATTEMPTS_KIND`]) names an item whose
//! recorded delivery attempts reached the drainer's bound.
//!
//! **Text rule** ([`text`]). A drainer never types a control character or a direction control
//! as it is: it types [`text::show_controls`] of the text, which writes them as `\u{hex}` and
//! turns carriage returns and Unicode line breaks into line feeds. A writer that stores a shown
//! text keeps the exact original in `raw_text`; [`text::original`] reads it back.
//!
//! **Target binding** `target.json`, written once by the first send and changed only under both
//! locks when the terminal provably moved: `{"kind": "pane", "pane_id", "expected_agent",
//! "expected_workspace", "expected_cwd"}` or `{"kind": "session", "agent", "value",
//! "expected_agent", "expected_workspace", "expected_cwd"}`, absent expectations being `null`.
//! A drainer refuses a queue bound to a different target.
//!
//! **Lock order.** One process waits for these locks in one order only: registry lifecycle
//! lock, registry identity lock, queue delivery lock, queue binding lock, host-wide pane
//! (target) lock. A nonblocking try is not a wait and adds no edge to that order: the
//! layout migration try-locks the lock files inside an agent directory and never takes a
//! pane lock, a per-item claim lock is only ever tried, and a drain retaking delivery
//! tries it first, as follows. A drainer releases delivery across its pane-lock,
//! readiness and typing waits, so a concurrent send never waits out a delivery it is not
//! part of. To retake delivery it tries the lock under the pane; when another holder has
//! it, it releases the exact pane, waits for delivery, retakes that pane after it, and
//! rechecks readiness before claiming, while a typed item stays its own under its claim
//! lock for the commit (#2640). The yield is not optional and no bound saves a wait in
//! its place: delivery-then-pane paths exist in both editions (a pane move, rename,
//! presentation repair, revive and a new-conversation rebind, and in Rust a stop that
//! locked its queue first), a Rust drain with no lock timeout and no deadline waits
//! without a bound, a drain in the other edition with no deadline does the same, and that
//! edition's commit after typing is never abandoned at a deadline. A countermand's second
//! pane is the one pane waited for under another, and only for two seconds. Binding is only ever
//! waited for alone (the first send's bind, which acquires nothing while holding it) or
//! after delivery (queue lock pairs, binding moves) — never while holding the pane lock,
//! and no path waits for delivery while holding binding. The registry direct-report
//! lock (`.direct_reports.lock`, #3015) is a leaf outside that chain: it is waited for
//! only after any lifecycle locks, with identity, chat-binding, or the coordinator
//! designation lock where that path already holds them, never under delivery, binding, or a
//! pane lock; nothing inside it waits for or tries a lifecycle, identity, queue, pane,
//! chat-binding, or designation lock, and it is dropped before any launch, brief, delegate
//! send, or drain. The tree writers take one global order (#3129, #3135): chat-binding,
//! designation, sorted lifecycle locks, identity where a path takes it, then this leaf, with
//! one exception. A finished stamp judges its subject's queue as well as its span, and work a
//! drain delivered after the pass classified the lane is invisible to a scan of the waiting
//! lanes, so that transaction's narrow rounds try the subject's queue delivery lock between
//! identity and the leaf — the chain's own lifecycle, identity, delivery position — whenever
//! the judgement produced a plan that would write. Every lock in a round is a nonblocking try,
//! a busy one drops the whole set before the round sleeps and rejudges, and the rounds refuse
//! after two minutes, so nothing in a round ever waits while holding anything and the set adds
//! no wait edge in either direction. The leaf is therefore tried, never waited for, under
//! delivery in that one set; a queue that does not exist yet needs no delivery lock there,
//! since the lane's lifecycle lock already stands before any managed sender can create it. No
//! other tree set tries a queue lock — departure preparation, an archived repeat, and the
//! evicted-token transaction ask for no delivery lock at all — and once any set stands,
//! nothing inside the leaf waits for or tries another lock. A drainer holding delivery across a
//! claim or a commit only sends a stamp round around again, exactly as a busy lifecycle lock
//! does. A
//! coordinator replacement or a repair apply locks its target and lanes and drops the leaf
//! once its edge writes and, for a replacement, the designation write land, before any
//! declarations work; an org move or a team-speaker grant or revoke locks every record by
//! exact name and keeps the set through its saves, the designation's own declaration and
//! host-index side effects, and (for a move) its read-back. No queue, pane, or bridge lock is
//! waited for or tried inside either, so a tree move holding binding while it waits for
//! designation cannot deadlock against a set, and an org move never re-takes a lock the set
//! holds through a shared designation half. The paths that take designation alone wait for
//! nothing inside it, so that edge cannot cycle either. A drain's delivery yield and pane retake, a
//! countermand's second pane, and the nonblocking tries above therefore add no edge
//! to or from it — layout migration tries only lock files inside an agent directory,
//! and the cap lock is a fixed registry file — so a cap waiter waits only on a holder
//! that itself waits for no lock. A queue
//! lock this thread already holds is held, never re-taken: flock belongs to the open file
//! description, so re-taking through a second `open()` blocks the thread on itself
//! (#1723); [`fsio::already_held`] and [`fsio::HeldLock::reentrant`] make queue-lock
//! acquisition re-entrant instead. The lifecycle lock is the exception: distinct
//! operations exclude each other through it even in one thread, and no path re-takes it. One
//! path needs naming here because it looks like an exception: a revive that has published its
//! candidate queues the fresh conversation's teaching, and carries the old queue, inside its
//! journal, which means taking the new queue's binding and delivery locks (in that order, and
//! released before the drain) while the lifecycle, identity, old queue and old pane locks still
//! stand. It cannot cycle, because the lifecycle lock excludes every managed drain of either
//! queue, the new queue's locks are fresh with the candidate, and a bare drain by path yields
//! its pane when delivery is held rather than waiting under it.
//!
//! **Lanes.** `inbox.v2/`, `cancel/` and `cancelled/` exist only once something needed them, so
//! a queue that never used them is the original four-phase format. A drainer that knows only
//! that format never types an `inbox.v2/` item, but it does not read tombstones either: until
//! every drainer of a queue honours the lanes, only an item [`queue::cancel`] reports set aside
//! is certain never to be typed. An `inbox.v2/` item may carry
//! `not_after`, a Unix time in milliseconds (`null` is no deadline); an `inbox/` item never
//! does, because a drainer that knows only `inbox/` would type it whatever its age. Drainers
//! that honour the lanes take
//! `inbox/` and `inbox.v2/` together in queue order. A tombstone `cancel/<id>.json` (`id`,
//! `reason`, `cancelled_at`) is written without any lock ([`queue::cancel`]) and applies to an
//! item in either pending directory, including one that arrives later; when no drain holds the
//! queue, `cancel` also sets a waiting item aside at once, under the delivery lock, which every
//! drainer respects. A tombstone waits while a live copy stands pending or inflight, while a
//! barrier filing in `failed/` or a dated archive still needs its release settled, or while no
//! directory holds its identifier yet; it's spent once nothing live stands and no barrier filing does either — a released barrier filing still counts there, until a drain settles its tombstone — since nothing
//! there can type and nothing holds a gate ([`queue::tombstone_state`]). Setting an item aside
//! consumes a spent tombstone whatever the reason, and drains sweep the spent ones an older
//! writer left standing ([`queue::sweep_spent_tombstones`]), because a drainer that doesn't
//! honour tombstones would otherwise refuse that queue for good. A queue carry copies a
//! tombstone only when the new queue still gives it work, or when neither queue has seen its
//! identifier. After a drainer moves an
//! item to `inflight/`, and before it types, it checks the tombstone and `not_after` once more
//! ([`queue::set_aside_reason`]); an item that fails either check goes to `cancelled/` untyped,
//! with `delivery_state: cancelled`, `cancel_reason` (`cancelled` or `expired`), `cancel_detail`
//! and `cancelled_at` ([`queue::set_aside`]). Because the check follows the move, a tombstone
//! written while the item was still pending is always seen. An item may also carry
//! `supersede_key`: enqueueing it (serialized, under the delivery lock) sets aside every
//! still-pending item in either inbox with the same key, with `cancel_reason: superseded`
//! and `superseded_by` naming the new item, so only the newest copy of a periodic notice
//! is typed; settled history and composer-stranded items are never superseded, and the
//! replacement keeps its own fresh queue position.
//!
//! **Delivery order.** An ordinary `inbox/` item may carry `delivery_order`,
//! exactly one of `{"kind": "barrier", "sequence": N}` or
//! `{"kind": "after", "id": ID}` ([`queue::DeliveryOrder`], read through
//! [`queue::delivery_order`] so a present-but-malformed value is never taken
//! for an absent one). An in-flight barrier holds everything; otherwise
//! pending and failed barriers rank together by sequence, so only a
//! pending head may type and nothing types behind a failed one. An
//! `after` item is held only while its named item is pending or inflight, and
//! a settled or missing dependency releases it. A barrier filed failed
//! isn't settled: a drainer ranks [`queue::holding_failed_barriers`] beside
//! its pending barriers, whether the filing came from the attempt bound,
//! a proven non-arrival, crash recovery, or a malformed order filing
//! invalid at its own turn. Acknowledging the failure doesn't end the
//! hold either. Only a same-id resend that proves non-arrival, an explicit
//! [`queue::cancel`] (which records the release on every filing rather
//! than relabelling it untyped, an archived barrier beside a processed
//! copy included), or transcript proof reclassifying it delivered
//! does, because every other ending would type the backlog into a
//! conversation nobody taught. A pending or inflight copy beside the
//! filing keeps its tombstone, since the tombstone is what stops that
//! copy. The field stays out of `inbox.v2/`
//! deliberately, because both editions must drain their own pair; a drainer
//! older than the field ignores it and types in its own order, and it can
//! also expire or blocked-file the teaching outright, since the exemptions
//! live in the new code. That's the rollback cost. Ordering items are
//! exempt from the pending bound, and ordinary work takes a durable
//! `delivery_order_held_at` stamp the first time a drainer records a
//! barrier holding it, so releasing the barrier can't expire work whose
//! receipt promised no deadline. [`queue::barrier_has_held`] and
//! [`queue::settled_barrier_held`] are the one question expiry and a receipt
//! share for a barrier that settled under a build that wrote no stamp, so
//! neither promises a bound the other refuses, pending or in flight; a
//! barrier an older build withdrew leaves no artifact for either. A cancel
//! reason keeps at most [`queue::CANCEL_REASON_MAX_BYTES`] bytes
//! ([`queue::bounded_cancel_reason`]), above every reason a caller can
//! validly build. An item's own `not_after`
//! still ends it either way. Ordering items are
//! also exempt from blocked-pass filing, pacing passes them, and they never
//! join a batch, since a lane that is paused or blocked for a while still
//! needs its teaching when it resumes. An item no drainer can parse holds
//! nothing, because no order can be read from it.
//!
//! **Timestamps** in items and sidecars are Unix seconds as JSON numbers, except `not_after`.

pub mod error;
pub mod fsio;
pub mod identity;
pub mod pacing;
pub mod pane;
pub mod queue;
pub mod registry;
pub mod schema;
pub mod text;

pub use error::{Error, ErrorKind, Result};
pub use schema::SendKind;
