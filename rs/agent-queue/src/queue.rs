//! The queue directory: its phases, message identifiers, enqueue with its duplicate check, and
//! the reads and moves every drainer shares.
//!
//! The format itself is described in the crate documentation.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{io_error, Error, ErrorKind, Result};
use crate::fsio::{
    atomic_json, atomic_json_create, create_private_directory, lock_exclusive, open_private_lock,
    read_json, repair_private_directory, sync_directory, transition, validate_private_directory,
    HeldLock, Waiter,
};
use fs2::FileExt;

/// Longest message identifier, in bytes.
pub const MESSAGE_ID_MAX: usize = 255;
/// Longest cancel reason a tombstone, a release stamp or a set-aside
/// record keeps, in bytes. A longer reason truncates with a marker
/// rather than failing the cancel that carries it, because stopping
/// the prompt is the point and the reason is a note beside it. The
/// bound sits above every reason a caller can validly build, so it
/// only ever cuts an operator's unbounded note: chat retire, the
/// longest, validates its author at 200 bytes and its reason at
/// 2,000, and its tombstone adds the "retired by" prefix and stamp for
/// at most 2,238 bytes altogether.
pub const CANCEL_REASON_MAX_BYTES: usize = 2400;

/// `reason` within [`CANCEL_REASON_MAX_BYTES`], cut on a character
/// boundary and marked when it didn't fit.
#[must_use]
pub fn bounded_cancel_reason(reason: &str) -> String {
    const MARKER: &str = "… [truncated]";
    if reason.len() <= CANCEL_REASON_MAX_BYTES {
        return reason.to_owned();
    }
    let mut end = CANCEL_REASON_MAX_BYTES - MARKER.len();
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MARKER}", &reason[..end])
}
/// Pending items, never typed.
pub const INBOX: &str = "inbox";
/// Items past the at-most-once barrier whose outcome is not settled.
pub const INFLIGHT: &str = "inflight";
/// Items whose delivery was confirmed.
pub const PROCESSED: &str = "processed";
/// Quarantined items: malformed, or possibly typed and never to be replayed.
pub const FAILED: &str = "failed";
/// Pending items that only a drainer which honours tombstones and `not_after` may type.
pub const INBOX_V2: &str = "inbox.v2";
/// Tombstones: `cancel/<id>.json` asks every drainer not to type item `<id>`.
pub const CANCEL: &str = "cancel";
/// Items a drainer set aside untyped: cancelled by a tombstone, or expired.
pub const CANCELLED: &str = "cancelled";
/// The lock that serializes drains, explicit-identifier enqueues and withdrawals.
pub const DELIVERY_LOCK: &str = ".delivery.lock";
/// The lock that serializes changes to the target binding.
pub const BINDING_LOCK: &str = ".binding.lock";
/// The target binding, written by the first send.
pub const TARGET_BINDING: &str = "target.json";
/// Item field: Unix time in milliseconds after which no drainer types the item.
pub const NOT_AFTER: &str = "not_after";
/// Item field: sender-chosen key naming what the item is the latest word on.
pub const SUPERSEDE_KEY: &str = "supersede_key";
/// Item field: identifier of the newer item that superseded this one.
pub const SUPERSEDED_BY: &str = "superseded_by";
/// Longest supersede key, in bytes.
pub const SUPERSEDE_KEY_MAX: usize = 255;
/// Item field: how a drainer must order this item against the rest of its
/// queue (see [`DeliveryOrder`]). Writers put it on an ordinary `inbox/`
/// item, never `inbox.v2/`, so every current drainer of either edition can
/// see and honour it; a drainer older than the field ignores it, which is
/// the named cost of a rollback.
pub const DELIVERY_ORDER: &str = "delivery_order";
/// Item field: Unix seconds when an operator cancelled a failed barrier,
/// releasing the queue it was holding without relabelling the failure.
pub const DELIVERY_ORDER_RELEASED_AT: &str = "delivery_order_released_at";
/// Item field: why the operator released a failed barrier.
pub const DELIVERY_ORDER_RELEASE_REASON: &str = "delivery_order_release_reason";
/// Item field: Unix seconds when a drainer first recorded a barrier
/// holding this ordinary item. The stamp is the item's durable
/// exemption from the pending bound: without it, cancelling the
/// barrier (or a priority drain, a limited drain, or a blocked pane
/// after the teaching lands) would let the next drain expire work
/// whose receipt had promised no deadline.
pub const DELIVERY_ORDER_HELD_AT: &str = "delivery_order_held_at";

/// A delivery order a drainer enforces, however the item arrived.
///
/// Timestamps cannot express either case. A fresh conversation's teaching
/// is queued after the work carried over beside it was, so queue order
/// types it last, and the carried items name nothing that could hold them.
/// A slash brief's teaching names the brief, but ordinary work may pass a
/// held slash, so the teaching needs a dependency of its own rather than a
/// place in line. The gate therefore lives in the drain, rechecked at
/// claim time; this crate only defines and validates the field.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(deny_unknown_fields)]
pub enum DeliveryOrder {
    /// An in-flight barrier holds everything. Otherwise pending and
    /// failed barriers rank together by sequence (ties in queue order, a
    /// malformed order ahead of every valid one), so only a pending head
    /// may type, a pending sequence 0 still goes before a failed
    /// sequence 1, and nothing types behind a failed head. Everything
    /// else is held, owner and urgent work included. A barrier filed
    /// failed isn't settled: it keeps holding until transcript proof
    /// reclassifies it delivered, a same-id resend proves it never
    /// arrived, or an operator cancels it, because a filing that
    /// released the queue would type the backlog into a conversation
    /// nobody taught.
    Barrier {
        /// Barriers type in this order: a revive's orientation is 0 and
        /// its auto-fresh notice is 1.
        #[schemars(range(min = 0, max = 4294967295_u64))]
        sequence: u32,
    },
    /// Held only while the named item is pending or inflight. A processed,
    /// failed, cancelled, expired, superseded or missing dependency all
    /// release it, because teaching a fresh lane beats wedging it; a
    /// barrier holds it like anything else.
    After {
        /// The message identifier that must settle first.
        #[schemars(regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,254}$"))]
        id: String,
    },
}

/// The [`DeliveryOrder`] `document` carries: `None` when the field is
/// absent, an error when it is present but not exactly one of the two
/// shapes. The check is stricter than serde's tagged enum on purpose —
/// extra keys, a fractional or oversized sequence, an `id` that is not a
/// valid message identifier, and an item waiting on itself are all
/// malformed, because a drainer must be able to file such an item invalid
/// at its own turn instead of guessing what its writer meant. `null` is
/// present, so it is malformed rather than absent.
#[must_use]
pub fn delivery_order(
    document: &Map<String, Value>,
) -> Option<std::result::Result<DeliveryOrder, String>> {
    delivery_order_named(document, document.get("id").and_then(Value::as_str))
}

/// [`delivery_order`] for an item whose identity is its file name, which is
/// what a dependency names and what a claim moves. Drainers use this form:
/// judging a self-dependency against the document's own `id` would let
/// `teach.json` carrying `"id": "other"` and `after: teach` hold forever
/// waiting for itself instead of filing invalid at its turn.
#[must_use]
pub fn delivery_order_for(
    document: &Map<String, Value>,
    filename_id: &str,
) -> Option<std::result::Result<DeliveryOrder, String>> {
    delivery_order_named(document, Some(filename_id))
}

fn delivery_order_named(
    document: &Map<String, Value>,
    identifier: Option<&str>,
) -> Option<std::result::Result<DeliveryOrder, String>> {
    let value = document.get(DELIVERY_ORDER)?;
    Some(parse_delivery_order(value).and_then(|order| {
        if let DeliveryOrder::After { id } = &order {
            if identifier == Some(id.as_str()) {
                return Err(
                    "delivery_order after names the item itself, so it could never settle"
                        .to_owned(),
                );
            }
        }
        Ok(order)
    }))
}

/// How a barrier ranks among barriers, or `None` when the item isn't one.
/// A malformed order ranks ahead of every valid barrier, because it counts
/// as a barrier head for the others and no ordering beside it can be
/// trusted until an operator has seen it. That includes a malformed item
/// already filed failed: an orientation carrying `"sequence": "0"` is
/// still the teaching, so filing it invalid mustn't release the queue.
#[must_use]
pub fn delivery_barrier_rank(
    document: &Map<String, Value>,
    filename_id: &str,
) -> Option<(u8, u32)> {
    match delivery_order_for(document, filename_id) {
        Some(Err(_)) => Some((0, 0)),
        Some(Ok(DeliveryOrder::Barrier { sequence })) => Some((1, sequence)),
        _ => None,
    }
}

/// One barrier filed failed, with the file that holds it.
#[derive(Clone, Debug)]
pub struct FailedBarrier {
    /// The file name, which is the identifier a dependency names.
    pub id: String,
    /// `failed/<id>.json`, or a dated `failed-archive-*/` copy.
    pub path: PathBuf,
    /// The filing, whole: its order, its error and its reach verdict.
    pub document: Map<String, Value>,
}

/// Every directory a failed filing can sit in: `failed/` and the dated
/// archives `failed ack` moves acknowledged entries to. Acknowledging a
/// digest is tidying, not an operator's word about the teaching, so an
/// archived barrier holds exactly as an unacknowledged one does.
#[must_use]
pub fn failed_directories(directories: &QueueDirectories) -> Vec<PathBuf> {
    let mut found = vec![directories.failed.clone()];
    if let Some(root) = directories.inbox.parent() {
        let mut archives: Vec<PathBuf> = fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("failed-archive-")
            })
            .map(|entry| entry.path())
            .collect();
        archives.sort();
        found.extend(archives);
    }
    found
}

fn failed_barrier_copies(directories: &QueueDirectories) -> Vec<FailedBarrier> {
    let mut copies = Vec::new();
    for directory in failed_directories(directories) {
        for path in json_paths(&directory).unwrap_or_default() {
            let Ok(id) = message_id_from_path(&path) else {
                continue;
            };
            let Ok(document) = load_message(&path) else {
                continue;
            };
            if delivery_barrier_rank(&document, &id).is_some() {
                copies.push(FailedBarrier { id, path, document });
            }
        }
    }
    copies
}

/// Whether an operator already released this failed barrier: the release
/// stamp [`cancel`] records on the filing, a tombstone a contended cancel
/// left for the next drain to settle, or a copy already in `cancelled/`.
#[must_use]
pub fn failed_barrier_released(
    directories: &QueueDirectories,
    identifier: &str,
    document: &Map<String, Value>,
) -> bool {
    document
        .get(DELIVERY_ORDER_RELEASED_AT)
        .is_some_and(Value::is_number)
        || fs::symlink_metadata(directories.cancel.join(format!("{identifier}.json"))).is_ok()
        || fs::symlink_metadata(directories.cancelled.join(format!("{identifier}.json"))).is_ok()
}

/// The failed barriers still holding this queue. A drainer ranks these
/// beside its pending barriers and types nothing behind one: the filing
/// says the teaching didn't land (or can't be proved to have landed), so
/// only a requeue, an explicit cancel, or transcript proof that it did
/// arrive may end the hold. A failed item that isn't a barrier never
/// appears here, which is why a failed slash dependency still releases
/// its teaching. An unreadable filing can't appear either, since no order
/// can be read from it; atomic writes make that a hand-edit residual.
#[must_use]
pub fn holding_failed_barriers(directories: &QueueDirectories) -> Vec<FailedBarrier> {
    failed_barrier_copies(directories)
        .into_iter()
        .filter(|barrier| !failed_barrier_released(directories, &barrier.id, &barrier.document))
        .collect()
}

/// Whether a barrier has been recorded holding this item, which
/// exempts it from the pending bound for good. Only a number is a
/// stamp, as with the release stamp: a hand-written string mustn't
/// become an exemption only one edition keeps.
#[must_use]
pub fn delivery_order_held(document: &Map<String, Value>) -> bool {
    document
        .get(DELIVERY_ORDER_HELD_AT)
        .is_some_and(Value::is_number)
}

/// The pending ordinary items a standing barrier holds without a
/// [`DELIVERY_ORDER_HELD_AT`] stamp yet, as `(path, document)`. An
/// ordinary item is held exactly when some barrier stands — inflight,
/// pending, or a failed filing still holding, malformed orders
/// included — because the gate ranks every barrier ahead of it, so
/// this needs no per-item gate. Ordering items never appear: the
/// pending bound already exempts them by their own field.
fn unrecorded_holds(directories: &QueueDirectories) -> Vec<(PathBuf, Map<String, Value>)> {
    let readable = |directory: &Path| {
        json_paths(directory)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|path| {
                let id = message_id_from_path(&path).ok()?;
                let document = load_message(&path).ok()?;
                Some((id, path, document))
            })
            .collect::<Vec<_>>()
    };
    let pending: Vec<_> = readable(&directories.inbox)
        .into_iter()
        .chain(readable(&directories.inbox_v2))
        .collect();
    let standing = pending
        .iter()
        .chain(readable(&directories.inflight).iter())
        .any(|(id, _, document)| delivery_barrier_rank(document, id).is_some())
        || !holding_failed_barriers(directories).is_empty();
    if !standing {
        return Vec::new();
    }
    pending
        .into_iter()
        .filter(|(_, _, document)| {
            !document.contains_key(DELIVERY_ORDER) && !delivery_order_held(document)
        })
        .map(|(_, path, document)| (path, document))
        .collect()
}

/// Whether a standing barrier holds pending work no stamp records
/// yet, so a frequent scanner takes the delivery lock only when
/// [`record_delivery_order_holds`] has something to write.
#[must_use]
pub fn unrecorded_delivery_order_holds(directories: &QueueDirectories) -> bool {
    !unrecorded_holds(directories).is_empty()
}

/// Stamp every pending ordinary item a standing barrier holds, and
/// return the identifiers stamped. The caller holds the delivery
/// lock, and drainers call this before recovery, tombstone settling,
/// expiry or typing can settle the barrier: the exemption has to be
/// durable before the hold it answers can end, or the timing of the
/// drain that releases the queue decides whether ancient carried
/// work types or expires.
pub fn record_delivery_order_holds(directories: &QueueDirectories) -> Result<Vec<String>> {
    stamp_delivery_order_holds(unrecorded_holds(directories), unix_seconds())
}

fn stamp_delivery_order_holds(
    items: Vec<(PathBuf, Map<String, Value>)>,
    at: f64,
) -> Result<Vec<String>> {
    let mut stamped = Vec::new();
    for (path, mut document) in items {
        document.insert(DELIVERY_ORDER_HELD_AT.to_owned(), json!(at));
        atomic_json(&path, &Value::Object(document))?;
        if let Ok(id) = message_id_from_path(&path) {
            stamped.push(id);
        }
    }
    Ok(stamped)
}

/// Stamp the pending ordinary items that were queued no later than
/// `settled_at`, for a release whose tombstone already ended the
/// gate hold before any drainer could record it. Work queued after
/// the release was never held, so it keeps its ordinary bound; an
/// item with no numeric `queued_at` can't expire under that bound
/// either way, and the stamp only says what happened.
fn record_holds_until(directories: &QueueDirectories, settled_at: f64) -> Result<Vec<String>> {
    let items = [&directories.inbox, &directories.inbox_v2]
        .into_iter()
        .flat_map(|directory| json_paths(directory).unwrap_or_default())
        .filter_map(|path| {
            let document = load_message(&path).ok()?;
            let queued_at = document.get("queued_at").and_then(Value::as_f64);
            (!document.contains_key(DELIVERY_ORDER)
                && !delivery_order_held(&document)
                && queued_at.is_none_or(|queued_at| queued_at <= settled_at))
            .then_some((path, document))
        })
        .collect();
    stamp_delivery_order_holds(items, unix_seconds())
}

/// When the latest barrier in this queue settled — delivered,
/// cancelled, or a failed filing an operator released (its tombstone
/// included) — or `None` when no settled barrier records a time.
/// Expiry asks this only for work it would otherwise set aside, so a
/// queue whose barrier settled under a build that wrote no held stamp
/// still keeps the work that barrier held; ordinary drains never pay
/// for the settled scan.
#[must_use]
pub fn latest_settled_barrier(directories: &QueueDirectories) -> Option<f64> {
    let mut latest: Option<f64> = None;
    let mut note = |at: Option<f64>| {
        if let Some(at) = at.filter(|at| at.is_finite()) {
            latest = Some(latest.map_or(at, |seen: f64| seen.max(at)));
        }
    };
    for (directory, field) in [
        (&directories.processed, "confirmed_at"),
        (&directories.cancelled, "cancelled_at"),
    ] {
        for path in json_paths(directory).unwrap_or_default() {
            let (Ok(id), Ok(document)) = (message_id_from_path(&path), load_message(&path)) else {
                continue;
            };
            if delivery_barrier_rank(&document, &id).is_some() {
                note(document.get(field).and_then(Value::as_f64));
            }
        }
    }
    for barrier in failed_barrier_copies(directories) {
        note(
            barrier
                .document
                .get(DELIVERY_ORDER_RELEASED_AT)
                .and_then(Value::as_f64),
        );
        let tombstone = directories.cancel.join(format!("{}.json", barrier.id));
        note(
            read_json(&tombstone)
                .ok()
                .and_then(|value| value.get("cancelled_at").and_then(Value::as_f64)),
        );
    }
    latest
}

/// Whether a barrier that settled at `settled` held this ordinary
/// item, judged only by when the item queued. This is the one
/// question expiry and receipts share for a queue an older build
/// left without a held stamp, so a receipt can't promise a bound
/// expiry then refuses to enforce.
#[must_use]
pub fn settled_barrier_held(document: &Map<String, Value>, settled: Option<f64>) -> bool {
    !document.contains_key(DELIVERY_ORDER)
        && document
            .get("queued_at")
            .and_then(Value::as_f64)
            .zip(settled)
            .is_some_and(|(queued_at, settled_at)| queued_at <= settled_at)
}

/// Whether a barrier has held this ordinary item at some point: its
/// durable stamp, or a settled barrier's artifact for work queued
/// before the stamp existed. A barrier standing now isn't asked
/// here, because the gate answers that case with its reason.
#[must_use]
pub fn barrier_has_held(directories: &QueueDirectories, document: &Map<String, Value>) -> bool {
    delivery_order_held(document)
        || settled_barrier_held(document, latest_settled_barrier(directories))
}

/// The failed barrier copies of one identifier, in `failed/` and the
/// dated archives, read directly rather than by scanning every
/// filing: a caller judging one identifier mustn't hang or fail on an
/// unrelated corrupt item.
#[must_use]
pub fn failed_barrier_copies_for(
    directories: &QueueDirectories,
    identifier: &str,
) -> Vec<FailedBarrier> {
    failed_directories(directories)
        .into_iter()
        .map(|directory| directory.join(format!("{identifier}.json")))
        .filter_map(|path| {
            let document = load_message(&path).ok()?;
            delivery_barrier_rank(&document, identifier).map(|_| FailedBarrier {
                id: identifier.to_owned(),
                path,
                document,
            })
        })
        .collect()
}

/// One copy of a queue item, with the file that holds it. Older
/// queues can hold several copies of one identifier — a resend that
/// wrote `failed/` beside an archive, two archives, an in-flight
/// claim beside a filing — so a decisive settlement has to name
/// every copy it judged rather than move the first one it found.
#[derive(Clone, Debug)]
pub struct QueueCopy {
    /// The phase the copy stands in; a dated archive is `Failed`.
    pub state: MessageState,
    /// The file that holds the copy.
    pub path: PathBuf,
    /// The copy as read from `path`.
    pub document: Map<String, Value>,
}

/// Every copy of `identifier`: each phase in lifecycle order, then
/// the dated failed archives in name order. A copy that can't be
/// read is an error rather than an absence, because a settlement
/// that can't read a duplicate mustn't delete or outrun it.
///
/// # Errors
/// A copy stands in a lane but isn't a readable queue item, or its
/// document names a different identifier than its file.
pub fn queue_copies_for(
    directories: &QueueDirectories,
    identifier: &str,
) -> Result<Vec<QueueCopy>> {
    queue_copy_paths(directories, identifier)
        .into_iter()
        .map(|(path, state)| load_queue_copy(path, state, identifier))
        .collect()
}

/// The files holding copies of `identifier`, in [`queue_copies_for`]'s
/// order, with the phase each stands in. Presence alone, for a caller
/// deciding whether a duplicate stands before it reads anything: a
/// lone item keeps its established path (a quarantine, a claim), and
/// only a set of copies is judged as one prompt.
#[must_use]
pub fn queue_copy_paths(
    directories: &QueueDirectories,
    identifier: &str,
) -> Vec<(PathBuf, MessageState)> {
    let filename = format!("{identifier}.json");
    let mut lanes: Vec<(PathBuf, MessageState)> = directories
        .states()
        .into_iter()
        .map(|(directory, state)| (directory.to_owned(), state))
        .collect();
    lanes.extend(
        failed_directories(directories)
            .into_iter()
            .skip(1)
            .map(|directory| (directory, MessageState::Failed)),
    );
    lanes
        .into_iter()
        .map(|(directory, state)| (directory.join(&filename), state))
        .filter(|(path, _)| fs::symlink_metadata(path).is_ok())
        .collect()
}

/// One copy as the copies readers read it. A document naming a
/// different identifier than its file isn't this prompt, whatever
/// else it carries, so a settlement mustn't merge or remove it under
/// this name. A missing `id` stays allowed: the file name wins, as it
/// does for a dependency and a claim.
fn load_queue_copy(path: PathBuf, state: MessageState, identifier: &str) -> Result<QueueCopy> {
    let document = load_message(&path)?;
    if let Some(found) = document.get("id").and_then(Value::as_str) {
        if found != identifier {
            return Err(Error::invalid(format!(
                "queue artifact {} contains a different message id \"{found}\" than its \
                 file name \"{identifier}\"; nothing was moved, so inspect the copy and \
                 remove or rename the one that isn't this prompt",
                path.display()
            )));
        }
    }
    Ok(QueueCopy {
        state,
        path,
        document,
    })
}

/// Whether a copy other than `path`, or a tombstone, also stands for
/// `identifier`, by presence alone. A batch candidate in that shape
/// ends the batch, because its own turn is where the set gets judged.
#[must_use]
pub fn other_copy_or_tombstone(
    directories: &QueueDirectories,
    identifier: &str,
    path: &Path,
) -> bool {
    fs::symlink_metadata(directories.cancel.join(format!("{identifier}.json"))).is_ok()
        || queue_copy_paths(directories, identifier)
            .iter()
            .any(|(copy, _)| copy != path)
}

/// The failed filings of `identifier`, `failed/` first and then the
/// dated archives, as [`queue_copies_for`] reads them.
///
/// # Errors
/// A filing can't be read. Copies in other lanes aren't read, so an
/// unreadable item on its way to quarantine keeps its own error.
pub fn failed_filings_for(
    directories: &QueueDirectories,
    identifier: &str,
) -> Result<Vec<QueueCopy>> {
    let filename = format!("{identifier}.json");
    let mut copies = Vec::new();
    for directory in failed_directories(directories) {
        let path = directory.join(&filename);
        if fs::symlink_metadata(&path).is_ok() {
            copies.push(load_queue_copy(path, MessageState::Failed, identifier)?);
        }
    }
    Ok(copies)
}

fn duplicate_conflict(identifier: &str, copies: &[QueueCopy], field: &str) -> Error {
    Error::new(
        ErrorKind::Duplicate,
        format!(
            "message {identifier} has duplicate queue copies that disagree on {field} ({}); \
             nothing was moved, so inspect the copies and remove the one that isn't this \
             prompt",
            copies
                .iter()
                .map(|copy| copy.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )
}

/// The one document several copies of `identifier` settle as. The
/// first copy is the base, and the rest can only make the record
/// more careful: typing stamps and possibly-submitted flags join,
/// attempt counts take their maximum, an operator's release stands,
/// and the reach verdict keeps the answer that bars the most (a
/// proven arrival over an unproven one, an unproven one over a
/// proven non-arrival). Copies that disagree on the prompt itself
/// — its identifier, its text, its delivery order, its raw-slash
/// provenance, or a `send_kind` both copies carry — aren't one
/// prompt, so they refuse rather than lose a copy. A kind only one
/// copy carries wins over an absent or `null` one, since the other
/// copy may simply predate the field.
///
/// # Errors
/// The copies disagree on the prompt itself, or no copy was given.
pub fn merge_queue_copies(identifier: &str, copies: &[QueueCopy]) -> Result<Map<String, Value>> {
    let Some(first) = copies.first() else {
        return Err(Error::invalid(format!(
            "message {identifier} has no queue copy to settle"
        )));
    };
    // `typed_as` isn't identity, and neither is the sender: a batch's
    // composition legitimately changes what one copy was typed as,
    // and a sender stamp is provenance beside the prompt, not the
    // prompt itself.
    for field in ["id", "text", "raw_text", DELIVERY_ORDER, "raw_slash"] {
        let mut seen: Option<&Value> = None;
        for copy in copies {
            if let Some(value) = copy.document.get(field) {
                if seen.is_some_and(|seen| seen != value) {
                    return Err(duplicate_conflict(identifier, copies, field));
                }
                seen = Some(value);
            }
        }
    }
    // The kind is identity only where a copy actually carries one.
    // Two different raw values refuse, unknown strings and values
    // that aren't strings included, because different producers
    // aren't provably one prompt and decoding both to `unknown`
    // would hide that. An absent or `null` kind loses instead: a
    // legacy copy beside a stamped one is still that prompt, and
    // no copy carrying a kind leaves the field absent rather than
    // inventing `ordinary` for it.
    let mut send_kind: Option<&Value> = None;
    for copy in copies {
        if let Some(value) = copy
            .document
            .get("send_kind")
            .filter(|value| !value.is_null())
        {
            if send_kind.is_some_and(|seen| seen != value) {
                return Err(duplicate_conflict(identifier, copies, "send_kind"));
            }
            send_kind = Some(value);
        }
    }
    let mut merged = first.document.clone();
    // A field only another copy carries still belongs to the prompt:
    // a barrier's order, a sender stamp and a writer's bound can't
    // vanish because the base copy predates them.
    for copy in &copies[1..] {
        for (field, value) in &copy.document {
            merged.entry(field.clone()).or_insert_with(|| value.clone());
        }
    }
    // The fill above can only add a kind the base lacked, so a base
    // carrying `null` needs the judged kind written over it, and a
    // set where no copy carried one drops the field whole.
    match send_kind {
        Some(kind) => {
            merged.insert("send_kind".to_owned(), kind.clone());
        }
        None => {
            merged.remove("send_kind");
        }
    }
    // One copy saying typing may have reached the prompt settles it
    // for every copy, whatever the base recorded.
    for field in [
        "possibly_submitted",
        "typing_began",
        "probable_misroute",
        "recipient_changed",
    ] {
        if copies
            .iter()
            .any(|copy| copy.document.get(field) == Some(&Value::Bool(true)))
        {
            merged.insert(field.to_owned(), Value::Bool(true));
        }
    }
    for field in [
        "delivery_attempts",
        "tui_delivery_attempts",
        "stranded_passes",
        "blocked_passes",
        "requeues",
    ] {
        if let Some(most) = copies
            .iter()
            .filter_map(|copy| copy.document.get(field).and_then(Value::as_u64))
            .max()
        {
            merged.insert(field.to_owned(), json!(most));
        }
    }
    // The earliest queueing and held stamp, the latest failure and
    // requeue, and a writer's earliest bound: the base copy's clocks
    // don't outrank a duplicate's just by standing first.
    for (field, earliest) in [
        ("queued_at", true),
        (DELIVERY_ORDER_HELD_AT, true),
        ("delivery_failed_at", false),
        ("requeued_at", false),
    ] {
        let times = copies
            .iter()
            .filter_map(|copy| copy.document.get(field).and_then(Value::as_f64))
            .filter(|at| at.is_finite());
        if let Some(at) = if earliest {
            times.reduce(f64::min)
        } else {
            times.reduce(f64::max)
        } {
            merged.insert(field.to_owned(), json!(at));
        }
    }
    if let Some(bound) = copies
        .iter()
        .filter_map(|copy| copy.document.get(NOT_AFTER).and_then(Value::as_u64))
        .min()
    {
        merged.insert(NOT_AFTER.to_owned(), json!(bound));
    }
    // An operator's release is a word about the prompt, so the latest
    // word decides it, with its reason beside the time; a tie keeps
    // the first copy, so the editions can't pick different reasons.
    let mut released: Option<(&QueueCopy, f64)> = None;
    for copy in copies {
        if let Some(at) = copy
            .document
            .get(DELIVERY_ORDER_RELEASED_AT)
            .and_then(Value::as_f64)
            .filter(|at| at.is_finite())
        {
            if released.is_none_or(|(_, seen)| at > seen) {
                released = Some((copy, at));
            }
        }
    }
    if let Some((released, _)) = released {
        merged.insert(
            DELIVERY_ORDER_RELEASED_AT.to_owned(),
            released.document[DELIVERY_ORDER_RELEASED_AT].clone(),
        );
        match released.document.get(DELIVERY_ORDER_RELEASE_REASON) {
            Some(reason) => {
                merged.insert(DELIVERY_ORDER_RELEASE_REASON.to_owned(), reason.clone());
            }
            None => {
                merged.remove(DELIVERY_ORDER_RELEASE_REASON);
            }
        }
    }
    if let Some(most) = copies
        .iter()
        .filter_map(|copy| copy.document.get("misroutes").and_then(Value::as_array))
        .max_by_key(|misroutes| misroutes.len())
    {
        merged.insert("misroutes".to_owned(), Value::Array(most.clone()));
    }
    // The reach verdict that bars the most wins, with its evidence:
    // a proven arrival means a retype would duplicate the prompt,
    // and an unproven copy means another copy's proven non-arrival
    // can't be trusted for the prompt as a whole.
    let rank = |copy: &QueueCopy| match ReachedTarget::from_document(&copy.document) {
        Some(ReachedTarget::Proven) => 3,
        Some(ReachedTarget::Unproven) => 2,
        Some(ReachedTarget::ProvenNot) => 1,
        None => 0,
    };
    let winner = copies
        .iter()
        .enumerate()
        .max_by_key(|(at, copy)| (rank(copy), std::cmp::Reverse(*at)))
        .map(|(_, copy)| copy)
        .filter(|copy| rank(copy) > 0);
    if let Some(winner) = winner {
        for field in [
            "reached_target",
            "reached_pane",
            "reached_pane_evidence",
            "reached_other",
        ] {
            match winner.document.get(field) {
                Some(value) => {
                    merged.insert(field.to_owned(), value.clone());
                }
                None => {
                    merged.remove(field);
                }
            }
        }
        // Materialise a two-state verdict the winner only implied,
        // so the surviving record says what the merge decided.
        if let Some(verdict) = ReachedTarget::from_document(&winner.document) {
            merged
                .entry("reached_target".to_owned())
                .or_insert_with(|| json!(verdict.as_str()));
            merged
                .entry("reached_pane".to_owned())
                .or_insert_with(|| json!(verdict.legacy_pane_value()));
        }
        if copies.iter().any(|copy| {
            ReachedTarget::from_document(&copy.document).is_some()
                && ReachedTarget::is_legacy(&copy.document)
        }) {
            merged.insert("reached_legacy".to_owned(), Value::Bool(true));
        } else {
            merged.remove("reached_legacy");
        }
    }
    // The error follows the careful record too: an attempt-bound
    // filing stays one, and a possibly-submitted copy's error
    // outranks a blocked copy's promise that nothing was typed.
    let error = copies
        .iter()
        .find(|copy| {
            copy.document
                .get("delivery_error")
                .and_then(Value::as_str)
                .is_some_and(crate::text::is_out_of_attempts)
        })
        .or_else(|| {
            copies.iter().find(|copy| {
                copy.document.get("possibly_submitted") == Some(&Value::Bool(true))
                    && copy.document.contains_key("delivery_error")
            })
        });
    if let Some(copy) = error {
        merged.insert(
            "delivery_error".to_owned(),
            copy.document["delivery_error"].clone(),
        );
    } else if merged.get("possibly_submitted") == Some(&Value::Bool(true)) {
        merged.remove("delivery_error");
    }
    Ok(merged)
}

/// Remove one queue copy and its quarantine sidecar, syncing the
/// directory. A copy already gone is done, so a settlement a crash
/// cut short can finish its removals on a rerun.
///
/// # Errors
/// The copy or its directory can't be changed.
pub fn remove_queue_copy(path: &Path) -> Result<()> {
    let sidecar = path.with_extension("json.error");
    let mut changed = false;
    for target in [path, &sidecar] {
        match fs::remove_file(target) {
            Ok(()) => changed = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("remove duplicate queue copy", target, error)),
        }
    }
    if changed {
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    }
    Ok(())
}

/// File the item at `path` in `failed/`, consolidating every filing
/// copy an older queue may already hold, and return the filing's
/// path. The caller wrote the item's final document to `path`
/// first. A plain rename would refuse the destination forever when
/// `failed/` already holds the identifier, and would leave an
/// archive holding beside a new filing when it doesn't; instead the
/// copies merge by [`merge_queue_copies`] before anything moves, the
/// merged record lands in `failed/`, and only then do the other
/// copies go. An unreadable item with no duplicate keeps the old
/// quarantine exactly, since its bytes are the record.
///
/// The caller holds the delivery lock.
///
/// # Errors
/// The copies disagree on the prompt, a duplicate can't be read, or
/// a move can't be done. Nothing moves on a disagreement.
pub fn transition_into_failed(directories: &QueueDirectories, path: &Path) -> Result<PathBuf> {
    let identifier = message_id_from_path(path)?;
    let filename = format!("{identifier}.json");
    let destination = directories.failed.join(&filename);
    let filings: Vec<QueueCopy> = failed_filings_for(directories, &identifier)?
        .into_iter()
        .filter(|copy| copy.path != path)
        .collect();
    if filings.is_empty() {
        transition(path, &destination)?;
        return Ok(destination);
    }
    let source = QueueCopy {
        state: MessageState::Failed,
        document: load_message(path)?,
        path: path.to_owned(),
    };
    // An existing `failed/` copy is the base, so its release and its
    // filing survive; beside archives alone the incoming item is.
    let mut copies = filings.clone();
    if copies[0].path == destination {
        copies.push(source);
    } else {
        copies.insert(0, source);
    }
    let merged = merge_queue_copies(&identifier, &copies)?;
    if destination.is_file() {
        atomic_json(&destination, &Value::Object(merged))?;
        remove_queue_copy(path)?;
    } else {
        atomic_json(path, &Value::Object(merged))?;
        transition(path, &destination)?;
    }
    for copy in &filings {
        if copy.path != destination {
            remove_queue_copy(&copy.path)?;
        }
    }
    Ok(destination)
}

/// Stamp the work a barrier held before a consolidation removes
/// the copies that proved it. A standing barrier's hold isn't the
/// whole story here: a tombstone or a cancelled copy already ended
/// the gate hold, so [`record_delivery_order_holds`] sees nothing to
/// stamp, and the settled artifact that rescues the work at expiry
/// is exactly what the move deletes. The work queued by the latest
/// settled barrier therefore takes its stamp first, with a
/// tombstone that records no usable time counting as now, as
/// [`settle_cancelled_failed_barriers`] has it.
fn record_holds_before_consolidation(
    directories: &QueueDirectories,
    identifier: &str,
    copies: &[QueueCopy],
) -> Result<()> {
    record_delivery_order_holds(directories)?;
    let mut settled = latest_settled_barrier(directories);
    let tombstone = directories.cancel.join(format!("{identifier}.json"));
    if fs::symlink_metadata(&tombstone).is_ok()
        && copies.iter().any(|copy| {
            copy.state == MessageState::Failed
                && delivery_barrier_rank(&copy.document, identifier).is_some()
        })
    {
        let at = read_json(&tombstone)
            .ok()
            .and_then(|value| value.get("cancelled_at").and_then(Value::as_f64))
            .filter(|at| at.is_finite())
            .unwrap_or_else(unix_seconds);
        settled = Some(settled.map_or(at, |seen: f64| seen.max(at)));
    }
    if let Some(at) = settled {
        record_holds_until(directories, at)?;
    }
    Ok(())
}

/// File the delivered item at `path` in `processed/`, removing every
/// stale copy of the identifier, and return the record's path. The
/// caller wrote the delivered document to `path` first. A confirmed
/// delivery outranks a filing, a pending duplicate and a cancelled
/// copy, and leaving any of them would hold the queue behind work
/// that already landed or type it again; the copies are checked
/// against the delivered record before anything moves, though, so a
/// duplicate that isn't this prompt refuses rather than vanishing.
/// A copy already in `processed/` is the record, and the incoming
/// copy goes with the stale ones. An in-flight copy other than
/// `path` refuses, because a drain may be typing it now.
///
/// The caller holds the delivery lock.
///
/// # Errors
/// The copies disagree on the prompt, another copy is in flight, a
/// duplicate can't be read, or a move can't be done.
pub fn transition_into_processed(directories: &QueueDirectories, path: &Path) -> Result<PathBuf> {
    let identifier = message_id_from_path(path)?;
    let filename = format!("{identifier}.json");
    let destination = directories.processed.join(&filename);
    // A lone delivery moves without a reread, as a rename always did.
    let standing: Vec<PathBuf> = directories
        .states()
        .iter()
        .map(|(directory, _)| directory.join(&filename))
        .chain(
            failed_directories(directories)
                .into_iter()
                .skip(1)
                .map(|directory| directory.join(&filename)),
        )
        .filter(|candidate| fs::symlink_metadata(candidate).is_ok())
        .collect();
    if standing == [path.to_owned()]
        && fs::symlink_metadata(directories.cancel.join(&filename)).is_err()
    {
        transition(path, &destination)?;
        return Ok(destination);
    }
    let copies = queue_copies_for(directories, &identifier)?;
    let source = copies
        .iter()
        .find(|copy| copy.path == path)
        .cloned()
        .unwrap_or(QueueCopy {
            state: MessageState::Processed,
            document: load_message(path)?,
            path: path.to_owned(),
        });
    if let Some(inflight) = copies
        .iter()
        .find(|copy| copy.state == MessageState::Inflight && copy.path != path)
    {
        return Err(Error::new(
            ErrorKind::Duplicate,
            format!(
                "message {identifier} also stands in flight at {}, so its delivery can't \
                 settle the other copies yet; nothing was moved",
                inflight.path.display()
            ),
        ));
    }
    let mut judged = vec![source];
    judged.extend(copies.iter().filter(|copy| copy.path != path).cloned());
    merge_queue_copies(&identifier, &judged)?;
    record_holds_before_consolidation(directories, &identifier, &copies)?;
    if destination.is_file() && destination != path {
        remove_queue_copy(path)?;
    } else if destination != path {
        transition(path, &destination)?;
    }
    for copy in &copies {
        if copy.path != path && copy.path != destination {
            remove_queue_copy(&copy.path)?;
        }
    }
    // Only the processed record stands now, so the tombstone is
    // spent; the state check is what keeps a copy that arrived
    // meanwhile from losing its tombstone to this move.
    consume_spent_tombstone(directories, &identifier)?;
    Ok(destination)
}

/// Whether the failed filings of one prompt decide its fate, so no
/// pending copy beside them may type. A copy in `failed/` itself
/// always decides it, and so does a barrier in any filing, released
/// or not: a drain mustn't invent a requeue for a teaching an
/// operator already answered. An ordinary dated archive decides it
/// only when the merged filings are unsafe — an attempt-bound error,
/// a proven or unproven reach verdict, or typing that may have
/// reached the prompt without a proven non-arrival beside it. A safe
/// archive alone (proven not to have arrived, or blocked with nothing
/// typed) doesn't bar a fresh pending copy, and the delivery that
/// types that copy consolidates the archive away.
///
/// # Errors
/// The filings disagree on the prompt itself.
pub fn failed_filings_decisive(
    directories: &QueueDirectories,
    identifier: &str,
    filings: &[QueueCopy],
) -> Result<bool> {
    if filings.is_empty() {
        return Ok(false);
    }
    if filings.iter().any(|copy| {
        copy.path.parent() == Some(directories.failed.as_path())
            || delivery_barrier_rank(&copy.document, identifier).is_some()
    }) {
        return Ok(true);
    }
    let merged = merge_queue_copies(identifier, filings)?;
    let verdict = ReachedTarget::from_document(&merged);
    Ok(merged
        .get("delivery_error")
        .and_then(Value::as_str)
        .is_some_and(crate::text::is_out_of_attempts)
        || matches!(
            verdict,
            Some(ReachedTarget::Proven | ReachedTarget::Unproven)
        )
        || (typing_may_have_reached(&merged) && verdict != Some(ReachedTarget::ProvenNot)))
}

/// What a drainer may do with a pending item once every copy of its
/// identifier has been judged as one prompt.
#[derive(Clone, Debug)]
pub enum PendingClaim {
    /// No other copy stands, so the item keeps its established path
    /// exactly: a lone torn item still quarantines, and a lone
    /// malformed order still files at its own turn.
    Alone,
    /// The pending copy may proceed, at its canonical path with the
    /// document the pending copies merged into. A safe archive may
    /// still stand beside it; the delivery consolidates that away.
    Clear {
        /// The canonical pending path.
        path: PathBuf,
        /// The merged pending document.
        document: Map<String, Value>,
    },
    /// A tombstone or a cancelled copy retired the prompt, at its
    /// canonical pending path. The caller sets it aside as it would a
    /// lone retirement, which is what keeps a cancel the escape
    /// beside a filing.
    Retired {
        /// The canonical pending path.
        path: PathBuf,
        /// The merged pending document.
        document: Map<String, Value>,
    },
    /// A processed record proved the delivery and the whole set has
    /// settled against it, so there's nothing left to type.
    Settled,
    /// Another copy bars typing this one, in words the drain result
    /// names. The item stays pending where it stands.
    Held(String),
}

enum ClaimClass {
    Alone,
    Clear(Vec<QueueCopy>),
    Retired(Vec<QueueCopy>),
    Processed(QueueCopy),
    Held(String),
}

fn copy_paths_words(copies: &[QueueCopy]) -> String {
    copies
        .iter()
        .map(|copy| copy.path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// [`judge_pending_claim`]'s reading, with nothing written or moved:
/// every copy read and the whole set merged for identity first, then
/// the copies weighed in the one order.
fn classify_pending_claim(directories: &QueueDirectories, path: &Path) -> Result<ClaimClass> {
    let identifier = message_id_from_path(path)?;
    let standing = queue_copy_paths(directories, &identifier);
    if standing.iter().all(|(copy, _)| copy == path) {
        return Ok(ClaimClass::Alone);
    }
    let copies = queue_copies_for(directories, &identifier)?;
    merge_queue_copies(&identifier, &copies)?;
    let in_state = |state: MessageState| {
        copies
            .iter()
            .filter(|copy| copy.state == state)
            .cloned()
            .collect::<Vec<_>>()
    };
    let pending = in_state(MessageState::Pending);
    if pending.is_empty() {
        return Ok(ClaimClass::Alone);
    }
    let inflight = in_state(MessageState::Inflight);
    if inflight.is_empty() {
        if let Some(processed) = in_state(MessageState::Processed).into_iter().next() {
            return Ok(ClaimClass::Processed(processed));
        }
    }
    if fs::symlink_metadata(directories.cancel.join(format!("{identifier}.json"))).is_ok()
        || !in_state(MessageState::Cancelled).is_empty()
    {
        return Ok(ClaimClass::Retired(pending));
    }
    if let Some(claim) = inflight.first() {
        return Ok(ClaimClass::Held(format!(
            "held by duplicate queue copies: {identifier} also stands in flight ({}), so \
             this drain won't type its pending copy; wait for that claim to settle, then \
             drain again",
            claim.path.display()
        )));
    }
    let filings = in_state(MessageState::Failed);
    if failed_filings_decisive(directories, &identifier, &filings)? {
        return Ok(ClaimClass::Held(format!(
            "held by duplicate queue copies: {identifier} also stands filed failed ({}), \
             so this drain won't type its pending copy; resend under the same id to \
             recheck arrival, or cancel it with the Rust edition's cancel verb",
            copy_paths_words(&filings)
        )));
    }
    Ok(ClaimClass::Clear(pending))
}

/// The canonical pending copy of `pending`, merged from the pending
/// copies alone so no filing stamp is ever imported into work that's
/// about to type. One copy isn't rewritten at all. Two lanes merge
/// into `inbox/` when the item carries a delivery order, since only
/// that lane is visible to every drainer, and into `inbox.v2/`
/// otherwise, since one copy already needed that lane's rules.
fn canonical_pending(
    directories: &QueueDirectories,
    identifier: &str,
    pending: Vec<QueueCopy>,
    enforce_order_lane: bool,
) -> Result<(PathBuf, Map<String, Value>)> {
    if let [only] = pending.as_slice() {
        return Ok((only.path.clone(), only.document.clone()));
    }
    let mut merged = merge_queue_copies(identifier, &pending)?;
    if enforce_order_lane && merged.contains_key(DELIVERY_ORDER) {
        for field in [NOT_AFTER, SUPERSEDE_KEY, "raw_slash"] {
            if merged.get(field).is_some_and(|value| !value.is_null()) {
                return Err(Error::new(
                    ErrorKind::Duplicate,
                    format!(
                        "message {identifier} has pending queue copies that merge into a \
                         delivery_order item carrying {field} ({}); nothing was moved, so \
                         inspect the copies and remove the one that isn't this prompt",
                        copy_paths_words(&pending)
                    ),
                ));
            }
        }
    }
    let lane = if merged.contains_key(DELIVERY_ORDER) {
        &directories.inbox
    } else {
        &directories.inbox_v2
    };
    let path = lane.join(format!("{identifier}.json"));
    merged.insert("delivery_state".to_owned(), json!("pending"));
    atomic_json(&path, &Value::Object(merged.clone()))?;
    for copy in &pending {
        if copy.path != path {
            remove_queue_copy(&copy.path)?;
        }
    }
    Ok((path, merged))
}

/// Judge the pending item at `path` against every copy of its
/// identifier, with the delivery lock held, before a drainer types,
/// files or expires anything of it.
///
/// The whole set merges for identity first, so a torn, disagreeing or
/// misnamed duplicate refuses by name with nothing written or moved.
/// Then, in order: a processed record with no claim in flight settles
/// the set against itself (the work a barrier held takes its stamp
/// first); a tombstone or a cancelled copy retires it; a claim in
/// flight, or a decisive filing, holds just this item while other
/// work may pass an ordinary hold; and anything left is clear, its
/// pending copies merged into their canonical lane. A retirement
/// canonicalizes its pending copies too, without the order's lane
/// rule, because selection offers an identifier once and setting one
/// lane aside would leave the other queued.
///
/// # Errors
/// A duplicate can't be read, the copies disagree on the prompt, two
/// pending lanes merge into an ordering item carrying a deadline, a
/// supersede key or raw-slash provenance, or a move can't be done.
pub fn judge_pending_claim(directories: &QueueDirectories, path: &Path) -> Result<PendingClaim> {
    let identifier = message_id_from_path(path)?;
    Ok(match classify_pending_claim(directories, path)? {
        ClaimClass::Alone => PendingClaim::Alone,
        ClaimClass::Processed(processed) => {
            transition_into_processed(directories, &processed.path)?;
            PendingClaim::Settled
        }
        ClaimClass::Held(detail) => PendingClaim::Held(detail),
        ClaimClass::Clear(pending) => {
            let (path, document) = canonical_pending(directories, &identifier, pending, true)?;
            PendingClaim::Clear { path, document }
        }
        ClaimClass::Retired(pending) => {
            let (path, document) = canonical_pending(directories, &identifier, pending, false)?;
            PendingClaim::Retired { path, document }
        }
    })
}

/// Why a duplicate bars the pending item at `path`, when one does,
/// reading without writing or moving anything. A retry choice asks
/// this so it doesn't spend itself on a prompt the drain it starts
/// would hold; a set the drain would settle, retire or refuse by name
/// still counts, because that drain has work to do there.
#[must_use]
pub fn pending_duplicate_hold(directories: &QueueDirectories, path: &Path) -> Option<String> {
    match classify_pending_claim(directories, path) {
        Ok(ClaimClass::Held(detail)) => Some(detail),
        _ => None,
    }
}

/// Settle every failed barrier a processed record already proves
/// delivered, released or not, and return their identifiers. A pane
/// drain's transcript scan covers some of this when its target
/// resolves, but a headless wrapper runs no proof scan and an
/// unresolved target proves nothing, so both drainers ask here at
/// the start of a scan. A claim in flight is left to its drain, and
/// every copy is judged before anything moves. The caller holds the
/// delivery lock.
///
/// # Errors
/// A duplicate can't be read, the copies disagree, or a move can't
/// be done.
pub fn settle_processed_failed_barriers(directories: &QueueDirectories) -> Result<Vec<String>> {
    let mut settled: Vec<String> = Vec::new();
    for barrier in failed_barrier_copies(directories) {
        let identifier = barrier.id;
        if settled.contains(&identifier) {
            continue;
        }
        let filename = format!("{identifier}.json");
        let processed = directories.processed.join(&filename);
        if fs::symlink_metadata(&processed).is_err()
            || fs::symlink_metadata(directories.inflight.join(&filename)).is_ok()
        {
            continue;
        }
        let copies = queue_copies_for(directories, &identifier)?;
        merge_queue_copies(&identifier, &copies)?;
        transition_into_processed(directories, &processed)?;
        settled.push(identifier);
    }
    Ok(settled)
}

/// Whether a processed record stands beside a failed barrier no
/// claim is in flight for, by presence alone, so a frequent scanner
/// takes the delivery lock only when
/// [`settle_processed_failed_barriers`] has something to settle.
#[must_use]
pub fn processed_failed_barrier_standing(directories: &QueueDirectories) -> bool {
    failed_barrier_copies(directories).iter().any(|barrier| {
        let filename = format!("{}.json", barrier.id);
        fs::symlink_metadata(directories.processed.join(&filename)).is_ok()
            && fs::symlink_metadata(directories.inflight.join(&filename)).is_err()
    })
}

/// Record an operator's release on every failed copy of `identifier`,
/// keeping the failure, its reach verdict and its typing stamps exactly
/// as filed. Moving the item through `set_aside` would strip those stamps
/// and relabel a possibly-submitted prompt untyped, and leaving the
/// tombstone as the only record would make the other edition refuse the
/// queue for a waiting cancellation.
fn stamp_failed_barrier_release(
    directories: &QueueDirectories,
    identifier: &str,
    reason: &str,
) -> Result<bool> {
    let copies: Vec<FailedBarrier> = failed_barrier_copies(directories)
        .into_iter()
        .filter(|barrier| barrier.id == identifier)
        .collect();
    for copy in &copies {
        if copy
            .document
            .get(DELIVERY_ORDER_RELEASED_AT)
            .is_some_and(Value::is_number)
        {
            continue;
        }
        let mut document = copy.document.clone();
        document.insert(DELIVERY_ORDER_RELEASED_AT.to_owned(), json!(unix_seconds()));
        document.insert(
            DELIVERY_ORDER_RELEASE_REASON.to_owned(),
            json!(bounded_cancel_reason(reason)),
        );
        atomic_json(&copy.path, &Value::Object(document))?;
    }
    Ok(!copies.is_empty())
}

/// The acknowledged failure `message_id` in a dated archive, when one
/// stands there. Archives aren't a phase in [`QueueDirectories::states`],
/// so a caller deciding whether an identifier already exists has to ask
/// here too, or an acknowledged filing reads as absent.
#[must_use]
pub fn archived_failed(
    directories: &QueueDirectories,
    message_id: &str,
) -> Option<(PathBuf, Map<String, Value>)> {
    failed_directories(directories)
        .into_iter()
        .skip(1)
        .map(|directory| directory.join(format!("{message_id}.json")))
        .find(|path| path.is_file())
        .and_then(|path| load_message(&path).ok().map(|document| (path, document)))
}

/// Settle the tombstones a contended [`cancel`] left on failed barriers:
/// the release moves onto the filing, and the tombstone goes, so no
/// drainer has to refuse the queue for a cancellation that's already
/// done its work. A pending or inflight copy beside the filing keeps
/// its tombstone, since the tombstone is what stops that copy, but
/// the filing still takes the release: setting the live copy aside
/// consumes the tombstone, and the barrier mustn't hold again
/// afterwards. The caller holds the delivery lock.
pub fn settle_cancelled_failed_barriers(directories: &QueueDirectories) -> Result<Vec<String>> {
    let mut settled = Vec::new();
    let mut seen = Vec::new();
    for barrier in failed_barrier_copies(directories) {
        if seen.contains(&barrier.id) {
            continue;
        }
        seen.push(barrier.id.clone());
        let tombstone = directories.cancel.join(format!("{}.json", barrier.id));
        if fs::symlink_metadata(&tombstone).is_err() {
            continue;
        }
        // A pending or inflight copy beside the filing is the tombstone's
        // real work, and the drain sets that aside itself.
        let live = [
            &directories.inbox,
            &directories.inbox_v2,
            &directories.inflight,
        ]
        .iter()
        .any(|lane| fs::symlink_metadata(lane.join(format!("{}.json", barrier.id))).is_ok());
        let tombstone_document = read_json(&tombstone).ok();
        let reason = tombstone_document
            .as_ref()
            .and_then(|value| {
                value
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        // The tombstone ended the gate hold when the contended cancel
        // wrote it, before any drainer could record that hold, so the
        // work queued by then takes its exemption here.
        let cancelled_at = tombstone_document
            .as_ref()
            .and_then(|value| value.get("cancelled_at").and_then(Value::as_f64))
            .filter(|at| at.is_finite())
            .unwrap_or_else(unix_seconds);
        record_holds_until(directories, cancelled_at)?;
        stamp_failed_barrier_release(directories, &barrier.id, &reason)?;
        if live {
            continue;
        }
        if fs::remove_file(&tombstone).is_ok() {
            sync_directory(&directories.cancel)?;
        }
        settled.push(barrier.id);
    }
    Ok(settled)
}

/// What work a tombstone still has in one queue, judged against
/// every copy of its identifier. The checks run in the order the
/// variants stand, and the order is the safety argument: a live
/// copy outranks everything, and a barrier filing outranks the
/// settled copies beside it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TombstoneState {
    /// A copy stands pending or inflight, in either inbox or past
    /// the barrier. The tombstone is what stops that copy, so it
    /// stays until a drain settles the copy itself.
    Live,
    /// A readable barrier filing stands in `failed/` or a dated
    /// archive, a malformed order included. The tombstone may be
    /// the operator's only release record, and a cancelled copy
    /// beside the filing doesn't change that:
    /// [`settle_cancelled_failed_barriers`] still has to stamp the
    /// release and the work the barrier held.
    FailedBarrier,
    /// Only settled copies stand — cancelled, processed, or an
    /// ordinary or unreadable failure. Nothing there can type and
    /// nothing holds a gate, since no gate ranks a filing it can't
    /// read, so the tombstone has done its work.
    Spent,
    /// No directory holds the identifier yet. The tombstone waits,
    /// because an item that arrives later is set aside by it too.
    Unknown,
}

/// Classify the tombstone for `message_id` against this queue, as
/// [`TombstoneState`] describes. Presence decides everything but
/// the barrier filing, which is the one copy whose document says
/// what it is; an unreadable pending item is still something a
/// drain quarantines at its own turn.
#[must_use]
pub fn tombstone_state(directories: &QueueDirectories, message_id: &str) -> TombstoneState {
    let filename = format!("{message_id}.json");
    let present = |directory: &Path| fs::symlink_metadata(directory.join(&filename)).is_ok();
    if [
        &directories.inbox,
        &directories.inbox_v2,
        &directories.inflight,
    ]
    .into_iter()
    .any(|lane| present(lane))
    {
        return TombstoneState::Live;
    }
    if !failed_barrier_copies_for(directories, message_id).is_empty() {
        return TombstoneState::FailedBarrier;
    }
    if present(&directories.processed)
        || present(&directories.cancelled)
        || failed_directories(directories)
            .iter()
            .any(|directory| present(directory))
    {
        return TombstoneState::Spent;
    }
    TombstoneState::Unknown
}

/// Remove the tombstones that have no work left in this queue, and
/// return their identifiers. An older revive copied tombstones
/// beside the cancelled and failed copies it had just made, expiry
/// and a supersede could leave the same shape, and no drain had an
/// item left to clear any of them with, so a drainer that doesn't
/// honour tombstones refused such a queue for good.
///
/// The caller holds the delivery lock. A cancel that couldn't take
/// that lock can still write a tombstone while this runs, but the
/// sweep only removes one whose settled copy already stands, and
/// that copy blocks every same-identifier enqueue from recreating
/// the live item afterward. Waiting tombstones stay exactly as
/// they are.
pub fn sweep_spent_tombstones(directories: &QueueDirectories) -> Result<Vec<String>> {
    let mut swept = Vec::new();
    for path in json_paths(&directories.cancel).unwrap_or_default() {
        let Ok(id) = message_id_from_path(&path) else {
            continue;
        };
        if tombstone_state(directories, &id) == TombstoneState::Spent
            && fs::remove_file(&path).is_ok()
        {
            swept.push(id);
        }
    }
    if !swept.is_empty() {
        sync_directory(&directories.cancel)?;
    }
    Ok(swept)
}

/// Consume one tombstone, but only once nothing in the queue still
/// needs it. A path that just settled one copy can't tell that from
/// the copy alone: a live duplicate in another lane, or a barrier
/// filing whose release hasn't settled, keeps the tombstone
/// waiting. The caller holds the delivery lock.
fn consume_spent_tombstone(directories: &QueueDirectories, message_id: &str) -> Result<()> {
    if tombstone_state(directories, message_id) == TombstoneState::Spent
        && fs::remove_file(directories.cancel.join(format!("{message_id}.json"))).is_ok()
    {
        sync_directory(&directories.cancel)?;
    }
    Ok(())
}

/// [`delivery_order`] for a whole document a writer just built, which the
/// enqueue validates before anything reaches a lane.
fn document_delivery_order(document: &Value) -> Option<std::result::Result<DeliveryOrder, String>> {
    delivery_order(document.as_object()?)
}

fn parse_delivery_order(value: &Value) -> std::result::Result<DeliveryOrder, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "delivery_order must be an object".to_owned())?;
    let exact_keys = |allowed: &[&str]| {
        object.len() == allowed.len() && allowed.iter().all(|key| object.contains_key(*key))
    };
    match object.get("kind").and_then(Value::as_str) {
        Some("barrier") => {
            if !exact_keys(&["kind", "sequence"]) {
                return Err(
                    "delivery_order barrier must carry exactly kind and sequence".to_owned(),
                );
            }
            let sequence = object
                .get("sequence")
                .and_then(Value::as_u64)
                .and_then(|sequence| u32::try_from(sequence).ok())
                .ok_or_else(|| {
                    "delivery_order barrier sequence must be a whole number that fits u32"
                        .to_owned()
                })?;
            Ok(DeliveryOrder::Barrier { sequence })
        }
        Some("after") => {
            if !exact_keys(&["kind", "id"]) {
                return Err("delivery_order after must carry exactly kind and id".to_owned());
            }
            let id = object
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "delivery_order after id must be a string".to_owned())?;
            validate_message_id(id).map_err(|error| format!("delivery_order after id: {error}"))?;
            Ok(DeliveryOrder::After { id: id.to_owned() })
        }
        Some(other) => Err(format!(
            "delivery_order kind {} is not barrier or after",
            serde_json::to_string(other).expect("a string serializes")
        )),
        None => Err("delivery_order kind must be barrier or after".to_owned()),
    }
}

/// Exact durable location of one caller-selected queue message identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    /// The message is known not to have crossed the injection barrier.
    Pending,
    /// The message crossed the barrier and its outcome remains unsettled.
    Inflight,
    /// The native working transition confirmed delivery.
    Processed,
    /// Delivery may have occurred and automatic replay is unsafe.
    Failed,
    /// Set aside untyped: cancelled by a tombstone, or expired.
    Cancelled,
}

/// The phase directories of one queue.
#[derive(Clone, Debug)]
pub struct QueueDirectories {
    /// `inbox/`.
    pub inbox: PathBuf,
    /// `inflight/`.
    pub inflight: PathBuf,
    /// `processed/`.
    pub processed: PathBuf,
    /// `failed/`.
    pub failed: PathBuf,
    /// `inbox.v2/`, created by the first item that needs it.
    pub inbox_v2: PathBuf,
    /// `cancel/`, created by the first tombstone.
    pub cancel: PathBuf,
    /// `cancelled/`, created by the first item set aside.
    pub cancelled: PathBuf,
}

impl QueueDirectories {
    /// The phase directories under the queue `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            inbox: root.join(INBOX),
            inflight: root.join(INFLIGHT),
            processed: root.join(PROCESSED),
            failed: root.join(FAILED),
            inbox_v2: root.join(INBOX_V2),
            cancel: root.join(CANCEL),
            cancelled: root.join(CANCELLED),
        }
    }

    /// The four phase directories every queue has, in lifecycle order. The lanes
    /// ([`Self::lanes`]) exist only once something needed them, so a queue that never used one
    /// stays readable by drainers that know only these four.
    #[must_use]
    pub fn all(&self) -> [&Path; 4] {
        [&self.inbox, &self.inflight, &self.processed, &self.failed]
    }

    /// The directories a drainer must understand before it may touch the queue at all:
    /// `inbox.v2/`, `cancel/` and `cancelled/`.
    #[must_use]
    pub fn lanes(&self) -> [&Path; 3] {
        [&self.inbox_v2, &self.cancel, &self.cancelled]
    }

    /// Every directory that can hold an item, with the state an item in it has.
    #[must_use]
    pub fn states(&self) -> [(&Path, MessageState); 6] {
        [
            (&self.inbox, MessageState::Pending),
            (&self.inbox_v2, MessageState::Pending),
            (&self.inflight, MessageState::Inflight),
            (&self.processed, MessageState::Processed),
            (&self.failed, MessageState::Failed),
            (&self.cancelled, MessageState::Cancelled),
        ]
    }

    /// Whether any lane directory exists.
    #[must_use]
    pub fn uses_lanes(&self) -> bool {
        self.lanes()
            .iter()
            .any(|lane| fs::symlink_metadata(lane).is_ok())
    }
}

/// Which pending directory an enqueue writes to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lane {
    /// `inbox/`: every drainer types it.
    Inbox,
    /// `inbox.v2/`: only drainers that honour tombstones and `not_after` see it.
    InboxV2,
}

/// Create the lane directory `path` of the queue `root` if it is absent.
pub fn prepare_lane(root: &Path, path: &Path) -> Result<()> {
    let existed = fs::symlink_metadata(path).is_ok();
    create_private_directory(path, "queue lane directory", false, true)?;
    if !existed {
        sync_directory(root)?;
    }
    Ok(())
}

/// Create the queue `root` and its phase directories, private to the caller, and sync them.
pub fn prepare(root: &Path) -> Result<QueueDirectories> {
    let root_existed = fs::symlink_metadata(root).is_ok();
    create_private_directory(root, "queue directory", true, true)?;
    if !root_existed {
        if let Some(parent) = root.parent().filter(|path| !path.as_os_str().is_empty()) {
            sync_directory(parent)?;
        }
    }
    let directories = QueueDirectories::new(root);
    for path in directories.all() {
        create_private_directory(path, "queue state directory", true, true)?;
    }
    // A lane is created only when needed, sometimes by another program; one made under a 022
    // umask would stop every read-only lookup, so a writer repairs it here.
    for path in directories.lanes() {
        if fs::symlink_metadata(path).is_ok() {
            repair_private_directory(path, "queue lane directory")?;
        }
    }
    sync_directory(root)?;
    Ok(directories)
}

/// Require an existing queue and its existing phase directories to be private; a queue or
/// phase that does not exist yet passes. Nothing is changed: a status read stays read-only, and
/// the error names the mode and the repair. Any send, drain, enqueue or cancel ([`prepare`])
/// repairs a directory only its owner can write to.
pub fn validate_existing_queue(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Ok(_) => validate_private_directory(root, "queue directory", false)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error("inspect queue directory", root, error)),
    }
    let directories = QueueDirectories::new(root);
    for directory in directories.all().into_iter().chain(directories.lanes()) {
        match fs::symlink_metadata(directory) {
            Ok(_) => validate_private_directory(directory, "queue state directory", false)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect queue state directory", directory, error)),
        }
    }
    Ok(())
}

/// The device and inode of a queue directory, so a lock holder can tell the directory was not
/// replaced while it waited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

/// The identity of the queue directory `root`, which must be a private directory owned by the
/// caller.
pub fn directory_identity(root: &Path) -> Result<DirectoryIdentity> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|error| io_error("inspect queue directory", root, error))?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !metadata.file_type().is_dir() || metadata.uid() != uid {
        return Err(Error::unsafe_path(format!(
            "unsafe queue directory: {}",
            root.display()
        )));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::unsafe_path(format!(
            "queue directory is not private: {}",
            root.display()
        )));
    }
    Ok(DirectoryIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

/// After `lock` (opened at `path`) was taken, require the queue directory to be the one
/// identified before waiting, and the lock file to be the private file still at `path`.
pub fn verify_queue_lock(
    root: &Path,
    identity: DirectoryIdentity,
    path: &Path,
    lock: &File,
    purpose: &str,
) -> Result<()> {
    if directory_identity(root)? != identity {
        return Err(Error::unsafe_path(format!(
            "queue directory changed while waiting for {purpose}: {}",
            root.display()
        )));
    }
    let current = fs::symlink_metadata(path)
        .map_err(|error| io_error(&format!("inspect {purpose} after locking"), path, error))?;
    let opened = lock
        .metadata()
        .map_err(|error| io_error(&format!("inspect {purpose} after locking"), path, error))?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    for metadata in [&current, &opened] {
        if !metadata.file_type().is_file()
            || metadata.uid() != uid
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(Error::unsafe_path(format!(
                "unsafe {purpose}: {}",
                path.display()
            )));
        }
    }
    if (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
        return Err(Error::unsafe_path(format!(
            "{purpose} changed while waiting: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Take the queue's delivery lock, waiting through `waiter`, and verify it against `identity`.
/// The lock is held until the returned guard is dropped, which unlocks it explicitly before
/// the file closes (#2604, #2487): released by close alone, a child that another thread forked
/// meanwhile would hold the lock until its exec, and the next try without waiting would find
/// it busy.
pub fn lock_delivery(
    root: &Path,
    identity: DirectoryIdentity,
    waiter: &dyn Waiter,
) -> Result<HeldLock> {
    let lock_path = root.join(DELIVERY_LOCK);
    let lock = open_private_lock(&lock_path, "queue delivery lock")?;
    lock_exclusive(&lock, &lock_path, "queue delivery", waiter)?;
    let lock = HeldLock::unregistered(lock);
    verify_queue_lock(root, identity, &lock_path, &lock, "queue delivery lock")?;
    Ok(lock)
}

/// Require `identifier` to be a valid message identifier: 1-255 ASCII letters, digits, dots,
/// underscores or hyphens, starting with a letter or digit.
pub fn validate_message_id(identifier: &str) -> Result<()> {
    let bytes = identifier.as_bytes();
    let first_ok = bytes.first().is_some_and(u8::is_ascii_alphanumeric);
    let rest_ok = bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !first_ok || !rest_ok || bytes.len() > MESSAGE_ID_MAX {
        return Err(Error::invalid(
            "message id must be 1-255 ASCII letters, digits, dots, underscores, or hyphens and must start with a letter or digit",
        ));
    }
    Ok(())
}

/// Require `key` to be a valid supersede key: 1-255 bytes with no control characters.
/// Keys name a subject within one queue (`status-request:lane:hash`), so punctuation such as
/// colons is fine; they are compared byte for byte.
pub fn validate_supersede_key(key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > SUPERSEDE_KEY_MAX
        || key.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(Error::invalid(
            "supersede key must be 1-255 bytes with no control characters",
        ));
    }
    Ok(())
}

/// A fresh message identifier: the wall-clock time in nanoseconds, twenty digits, then the
/// process identifier.
#[must_use]
pub fn generated_message_id() -> String {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{nanoseconds:020}-{}", std::process::id())
}

/// The per-item claim lock of an inflight item (#1480): the drain that claimed
/// the item holds this file's flock while it waits or types without the queue
/// lock. The flock dies with its holder, so start-of-drain recovery can tell a
/// live claim (leave it for its owner — never lost, never typed twice) from a
/// dead drainer's claim (recover exactly as before), with no wall-clock wait.
pub fn claim_lock_path(directories: &QueueDirectories, filename: &std::ffi::OsStr) -> PathBuf {
    directories
        .inflight
        .join(format!("{}.claim", filename.to_string_lossy()))
}

/// Take the claim lock for an inflight item. `Ok(None)` when a live drain
/// already holds it.
pub fn take_claim_lock(
    directories: &QueueDirectories,
    filename: &std::ffi::OsStr,
) -> Result<Option<HeldLock>> {
    let path = claim_lock_path(directories, filename);
    let file = open_private_lock(&path, "delivery claim lock")?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(HeldLock::new(file))),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(io_error("lock delivery claim", &path, error)),
    }
}

/// Whether a live drain holds the claim lock of an inflight item.
#[must_use]
pub fn claim_owner_alive(directories: &QueueDirectories, filename: &std::ffi::OsStr) -> bool {
    let path = claim_lock_path(directories, filename);
    let Ok(file) = File::open(&path) else {
        return false;
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

/// Remove an inflight item's claim lock file once the item has left `inflight/`.
pub fn remove_claim_lock(directories: &QueueDirectories, filename: &std::ffi::OsStr) {
    let _ = fs::remove_file(claim_lock_path(directories, filename));
}

/// Seconds since the Unix epoch, as the queue's timestamps record them.
#[must_use]
pub fn unix_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Persist one item in `inbox/` and return its identifier.
///
/// The queue is created if absent. `message_id` is used when given, else a generated one. With
/// `serialize`, the delivery lock is held across the duplicate check and the write, so the check
/// is exact against a drain moving items between phases; generated identifiers can skip it,
/// since the no-replace create below refuses a name that exists in the inbox. An identifier
/// already present in any phase is refused with [`ErrorKind::Duplicate`]. `document` builds the
/// item from its identifier once the check has passed; it must be an object with a nonempty
/// string `text` and, if it has an `id`, the same identifier, or nothing is written.
pub fn enqueue(
    root: &Path,
    message_id: Option<&str>,
    serialize: bool,
    waiter: &dyn Waiter,
    document: impl FnOnce(&str) -> Value,
) -> Result<String> {
    enqueue_into(root, Lane::Inbox, message_id, serialize, waiter, document)
}

/// What one enqueue did: the new item's identifier, and the identifiers of the
/// still-pending items its `supersede_key` set aside (empty without a key).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Enqueued {
    /// The new item's identifier.
    pub id: String,
    /// Identifiers set aside as superseded by this enqueue, oldest first.
    pub superseded: Vec<String>,
}

/// [`enqueue`] into `lane`. An item for [`Lane::InboxV2`] may also carry `not_after`, a Unix time
/// in milliseconds after which no drainer types it; that lane is created when first used.
pub fn enqueue_into(
    root: &Path,
    lane: Lane,
    message_id: Option<&str>,
    serialize: bool,
    waiter: &dyn Waiter,
    document: impl FnOnce(&str) -> Value,
) -> Result<String> {
    Ok(enqueue_into_outcome(root, lane, message_id, serialize, waiter, document)?.id)
}

/// [`enqueue_into`], also reporting which pending items were superseded.
///
/// When the new item carries a `supersede_key`, every still-pending item in the queue (`inbox/`
/// or `inbox.v2/`) with the same key is set aside untyped into `cancelled/` with
/// `cancel_reason: superseded` and `superseded_by` naming the new item, so at most one pending
/// item per key survives. Delivered history is never touched: items in `inflight/`,
/// `processed/`, `failed/` or `cancelled/` keep their state, items without a key are never
/// superseded, and an item already stranded in a composer (`stranded_at` or `paste_started_at`
/// recorded) is left for the drain paths that own composers. The new item keeps its own fresh
/// `queued_at`: it takes its place at the back of the queue, it does not inherit the replaced
/// item's position. A key requires `serialize`: the scan, the set-asides and the write must be
/// exact against a drain moving items between phases.
pub fn enqueue_into_outcome(
    root: &Path,
    lane: Lane,
    message_id: Option<&str>,
    serialize: bool,
    waiter: &dyn Waiter,
    document: impl FnOnce(&str) -> Value,
) -> Result<Enqueued> {
    let directories = prepare(root)?;
    let identifier = message_id.map_or_else(generated_message_id, str::to_owned);
    validate_message_id(&identifier)?;
    let filename = format!("{identifier}.json");
    let directory = match lane {
        Lane::Inbox => &directories.inbox,
        Lane::InboxV2 => {
            prepare_lane(root, &directories.inbox_v2)?;
            &directories.inbox_v2
        }
    };
    let path = directory.join(&filename);
    let _lock = if serialize {
        Some(lock_delivery(root, directory_identity(root)?, waiter)?)
    } else {
        None
    };
    if directories
        .states()
        .iter()
        .any(|(directory, _)| fs::symlink_metadata(directory.join(&filename)).is_ok())
    {
        return Err(duplicate(&identifier));
    }
    let document = document(&identifier);
    let lane_fields_ok = match lane {
        Lane::Inbox => document.get(NOT_AFTER).is_none_or(Value::is_null),
        Lane::InboxV2 => document
            .get(NOT_AFTER)
            .is_none_or(|value| value.is_null() || value.as_u64().is_some()),
    };
    if !lane_fields_ok {
        return Err(Error::invalid(format!(
            "queued message {identifier}: not_after must be a Unix time in milliseconds, and only an inbox.v2 item may carry one"
        )));
    }
    let supersede_key = match document.get(SUPERSEDE_KEY) {
        None | Some(Value::Null) => None,
        Some(value) => {
            let Some(key) = value.as_str() else {
                return Err(Error::invalid(format!(
                    "queued message {identifier}: supersede_key must be a string"
                )));
            };
            validate_supersede_key(key)
                .map_err(|error| Error::invalid(format!("queued message {identifier}: {error}")))?;
            if !serialize {
                return Err(Error::invalid(format!(
                    "queued message {identifier}: supersede_key requires a serialized enqueue"
                )));
            }
            Some(key.to_owned())
        }
    };
    // A malformed order is refused at enqueue, where its writer can learn
    // of it. The drain still files one it finds on disk (a hand edit, a
    // carried copy), because no enqueue check can see those.
    if let Some(Err(why)) = document_delivery_order(&document) {
        return Err(Error::invalid(format!(
            "queued message {identifier}: {why}"
        )));
    }
    // The crate holds the lane rule itself, not only its callers: an
    // ordering item in `inbox.v2/`, or one carrying a deadline, a
    // supersede key or raw slash provenance, is teaching only one
    // edition could ever drain.
    if document.get(DELIVERY_ORDER).is_some()
        && (matches!(lane, Lane::InboxV2)
            || document
                .get(NOT_AFTER)
                .is_some_and(|value| !value.is_null())
            || supersede_key.is_some()
            || document.get("raw_slash").is_some())
    {
        return Err(Error::invalid(
            "a delivery_order item stays in inbox/: it cannot also carry not_after, \
             a supersede key or raw slash provenance"
                .to_owned(),
        ));
    }
    if document
        .get("text")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
        || document
            .get("id")
            .is_some_and(|id| id.as_str() != Some(identifier.as_str()))
    {
        return Err(Error::invalid(format!(
            "queued message {identifier} must be an object with a nonempty string text field and its own id"
        )));
    }
    atomic_json_create(&path, &document).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            duplicate(&identifier)
        } else {
            io_error("persist queued message", &path, error)
        }
    })?;
    // The new item is durable before anything is set aside, so a failure here can duplicate a
    // notice but never lose one; the delivery lock (required above) keeps a drain from typing
    // either copy in between.
    let mut superseded = Vec::new();
    if let Some(key) = supersede_key {
        let mut matches: Vec<(Option<f64>, PathBuf, Map<String, Value>)> = Vec::new();
        for inbox in [&directories.inbox, &directories.inbox_v2] {
            if fs::symlink_metadata(inbox).is_err() {
                continue;
            }
            for candidate in json_paths(inbox)? {
                if candidate == path {
                    continue;
                }
                let Ok(raw) = read_json(&candidate) else {
                    continue;
                };
                if raw.get(SUPERSEDE_KEY).and_then(Value::as_str) != Some(key.as_str()) {
                    continue;
                }
                // An item a drain already pasted into a composer stays with the stale-draft
                // paths; setting it aside here would misattribute that draft.
                if raw.get("stranded_at").is_some_and(|v| !v.is_null())
                    || raw.get("paste_started_at").is_some_and(|v| !v.is_null())
                {
                    continue;
                }
                let Ok(mut old) = load_message(&candidate) else {
                    continue;
                };
                // #2838: nor a raw slash command with any other typing stamp.
                if raw_slash_typing_may_have_reached(&old) {
                    continue;
                }
                let queued_at = old.get("queued_at").and_then(Value::as_f64);
                old.insert(SUPERSEDED_BY.to_owned(), json!(identifier));
                matches.push((queued_at, candidate, old));
            }
        }
        matches.sort_by(|(a, _, _), (b, _, _)| match (a, b) {
            (Some(x), Some(y)) => x.total_cmp(y),
            _ => a.is_some().cmp(&b.is_some()),
        });
        for (_, candidate, old) in matches {
            let detail = format!("superseded by {identifier}");
            superseded.push(set_aside(
                root,
                &directories,
                &candidate,
                old,
                "superseded",
                &detail,
            )?);
        }
    }
    Ok(Enqueued {
        id: identifier,
        superseded,
    })
}

fn duplicate(identifier: &str) -> Error {
    Error::new(
        ErrorKind::Duplicate,
        format!("message id already exists: {identifier}"),
    )
}

/// The document of the most common item: `id`, `text`, `queued_at` and `delivery_attempts`.
#[must_use]
pub fn plain_item(identifier: &str, text: &str) -> Value {
    serde_json::to_value(crate::schema::QueueItem::plain(identifier, text))
        .expect("plain queue item serializes")
}

/// Locate one message identifier without scanning a queue directory.
///
/// `None` proves that no artifact with this identifier exists in any queue phase, as far as a
/// caller that excludes concurrent writers can tell. An item whose stored `id` differs from its
/// file name, or one present in two phases, is an error.
pub fn message_state(root: &Path, message_id: &str) -> Result<Option<MessageState>> {
    Ok(message_artifact(root, message_id)?.map(|(state, _)| state))
}

/// One look for `message_id`, as [`message_state`] describes, keeping the
/// document that look read. A caller holding the delivery lock wants this
/// form rather than [`settled_message`], whose retries exist for a drain
/// moving items meanwhile.
pub fn message_artifact(
    root: &Path,
    message_id: &str,
) -> Result<Option<(MessageState, Map<String, Value>)>> {
    validate_message_id(message_id)?;
    if fs::symlink_metadata(root).is_err() {
        return Ok(None);
    }
    validate_existing_queue(root)?;
    let filename = format!("{message_id}.json");
    let directories = QueueDirectories::new(root);
    let mut observed = None;
    for (directory, state) in directories.states() {
        let path = directory.join(&filename);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                let document = load_message(&path)?;
                if document.get("id").and_then(Value::as_str) != Some(message_id) {
                    return Err(Error::invalid(format!(
                        "queue artifact {} contains a different message id",
                        path.display()
                    )));
                }
                if observed.replace((state, document)).is_some() {
                    return Err(Error::invalid(format!(
                        "message id {message_id:?} exists in multiple queue phases"
                    )));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect queue message", &path, error)),
        }
    }
    Ok(observed)
}

/// `read`, looked at again a few times while a drain moving the item
/// between directories can explain what it saw (#3041
/// headless-turnover-state-failures): the item in two phases, gone between
/// listing and reading (both [`ErrorKind::Invalid`]), or moved into a phase
/// the look had already passed (no item at all). What still stands after
/// the bounded looks is the answer, so a genuinely duplicated or damaged
/// identifier still fails and a genuinely absent one still reads absent.
fn settled<T>(mut read: impl FnMut() -> Result<Option<T>>) -> Result<Option<T>> {
    let mut attempt = 0;
    loop {
        match read() {
            Ok(None) if attempt < 5 => {}
            Err(error) if attempt < 5 && error.kind() == ErrorKind::Invalid => {}
            answer => return answer,
        }
        attempt += 1;
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// [`message_state`] for a queue a drain may be moving items in: an ordinary
/// move between phases is waited out under a bound, and a duplicated or
/// damaged identifier that still stands then is an error.
pub fn settled_message_state(root: &Path, message_id: &str) -> Result<Option<MessageState>> {
    settled(|| message_state(root, message_id))
}

/// The state and document of `message_id` in a queue a drain may be moving
/// items in, under [`settled_message_state`]'s bound: the document is the
/// one the settled look itself read, so a caller proving an item's text is
/// not handed a move to report as damage.
pub fn settled_message(
    root: &Path,
    message_id: &str,
) -> Result<Option<(MessageState, Map<String, Value>)>> {
    settled(|| message_artifact(root, message_id))
}

/// The identifiers waiting in the queue's inbox and `inbox.v2/`, sorted by name; empty when the
/// queue does not exist.
pub fn pending_identifiers(root: &Path) -> Result<Vec<String>> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(Vec::new());
    }
    validate_existing_queue(root)?;
    let directories = QueueDirectories::new(root);
    let mut identifiers = identifiers_if_directory(&directories.inbox)?;
    identifiers.extend(identifiers_if_directory(&directories.inbox_v2)?);
    identifiers.sort();
    identifiers.dedup();
    Ok(identifiers)
}

/// Take the item `message_id` back out of the inbox, untyped, and say whether it was there.
///
/// The delivery lock is held, so an item is either withdrawn or typed, never both. Every pending
/// copy an older queue holds goes, judged first, while an item in any other phase is left alone.
/// The files are removed, so the identifier can be queued again.
pub fn withdraw(root: &Path, message_id: &str, waiter: &dyn Waiter) -> Result<bool> {
    validate_message_id(message_id)?;
    if fs::symlink_metadata(root).is_err() {
        return Ok(false);
    }
    validate_existing_queue(root)?;
    let _lock = lock_delivery(root, directory_identity(root)?, waiter)?;
    let directories = QueueDirectories::new(root);
    let mut found = Vec::new();
    for inbox in [&directories.inbox, &directories.inbox_v2] {
        let path = inbox.join(format!("{message_id}.json"));
        match fs::symlink_metadata(&path) {
            Ok(_) => found.push((inbox.clone(), path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect queue message", &path, error)),
        }
    }
    if found.is_empty() {
        return Ok(false);
    }
    // Every pending copy an older queue holds goes, judged first:
    // removing one lane alone would leave the prompt queued.
    for (_, path) in &found {
        let document = load_message(path)?;
        if document.get("id").and_then(Value::as_str) != Some(message_id) {
            return Err(Error::invalid(format!(
                "queue artifact {} contains a different message id",
                path.display()
            )));
        }
    }
    // Withdrawing a barrier leaves no artifact behind, so the work
    // it held takes its exemption while the barrier still stands.
    record_delivery_order_holds(&directories)?;
    for (inbox, path) in &found {
        fs::remove_file(path).map_err(|error| io_error("withdraw queued message", path, error))?;
        sync_directory(inbox)?;
    }
    Ok(true)
}
/// Read one item: a JSON object with a nonempty string `text` and, if present, a string `id`.
pub fn load_message(path: &Path) -> Result<Map<String, Value>> {
    let value = read_json(path).map_err(|error| {
        Error::invalid(format!(
            "cannot read queued message {}: {error}",
            path.display()
        ))
    })?;
    let document = value.as_object().cloned().ok_or_else(|| {
        Error::invalid(format!(
            "queued message {} has no string text field",
            path.display()
        ))
    })?;
    if document
        .get("text")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(Error::invalid(format!(
            "queued message {} must have a nonempty string text field",
            path.display()
        )));
    }
    if document.get("id").is_some_and(|value| !value.is_string()) {
        return Err(Error::invalid(format!(
            "queued message {} has a non-string id field",
            path.display()
        )));
    }
    Ok(document)
}

/// An item's recorded delivery attempts: `delivery_attempts`, else `tui_delivery_attempts`,
/// else zero.
pub fn delivery_attempts(document: &Map<String, Value>, path: &Path) -> Result<u64> {
    let (key, value) = if let Some(value) = document.get("delivery_attempts") {
        ("delivery_attempts", Some(value))
    } else {
        (
            "tui_delivery_attempts",
            document.get("tui_delivery_attempts"),
        )
    };
    match value {
        None => Ok(0),
        Some(value) => value.as_u64().ok_or_else(|| {
            Error::invalid(format!(
                "queued message {} has an invalid nonnegative integer {key} field",
                path.display()
            ))
        }),
    }
}

/// Write the quarantine sidecar `<file>.error` beside `failed_path`.
pub fn failed_metadata(failed_path: &Path, outcome: &str, error: &str) -> Result<()> {
    let filename = failed_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::invalid("failed artifact name is not valid UTF-8"))?;
    atomic_json(
        &failed_path.with_file_name(format!("{filename}.error")),
        &serde_json::to_value(crate::schema::QuarantineSidecar {
            artifact: filename.to_owned(),
            outcome: if outcome == "invalid_message" {
                crate::schema::QuarantineOutcome::InvalidMessage
            } else {
                crate::schema::QuarantineOutcome::PossiblySubmitted
            },
            error: error.to_owned(),
            failed_at: unix_seconds(),
        })
        .expect("quarantine sidecar serializes"),
    )
}

/// Move the file at `path` into `failed` as it is, with a sidecar recording `outcome` and
/// `error`, and return its identifier.
pub fn quarantine_raw(path: &Path, failed: &Path, outcome: &str, error: &str) -> Result<String> {
    path.file_name().ok_or_else(|| {
        Error::invalid(format!(
            "queued message has no filename: {}",
            path.display()
        ))
    })?;
    let root = failed.parent().unwrap_or(Path::new("."));
    let destination = transition_into_failed(&QueueDirectories::new(root), path)?;
    failed_metadata(&destination, outcome, error)?;
    message_id_from_path(path)
}

/// Return the cleaned in-flight `document` at `path` to `lane`,
/// merging it into a pending copy an older queue already holds
/// there. A plain rename would refuse that destination on every
/// recovery, and deleting either copy alone could lose the stranded
/// stamps that keep the drain from typing the prompt again.
fn repend_into_lane(
    directories: &QueueDirectories,
    path: &Path,
    lane: &Path,
    document: Map<String, Value>,
) -> Result<()> {
    let filename = path.file_name().expect("listed path has filename");
    let destination = lane.join(filename);
    if fs::symlink_metadata(&destination).is_ok() {
        let identifier = message_id_from_path(path)?;
        let mut merged = merge_queue_copies(
            &identifier,
            &[
                QueueCopy {
                    state: MessageState::Pending,
                    document: load_message(&destination)?,
                    path: destination.clone(),
                },
                QueueCopy {
                    state: MessageState::Pending,
                    document,
                    path: path.to_owned(),
                },
            ],
        )?;
        merged.insert("delivery_state".to_owned(), json!("pending"));
        atomic_json(&destination, &Value::Object(merged))?;
        remove_queue_copy(path)?;
    } else {
        atomic_json(path, &Value::Object(document))?;
        transition(path, &destination)?;
    }
    remove_claim_lock(directories, filename);
    Ok(())
}

/// Every copy of the in-flight claim at `path`, judged from the
/// bytes as they stand, or `None` when the claim is alone. Recovery
/// asks this before it rewrites anything: the old order stripped the
/// claim's stranded proof first and merged afterwards, so an operator
/// who removed the wrong filing, as the refusal instructs, got a
/// quarantine where the claim could have gone back as stranded. A
/// claim that can't be read beside other copies refuses by name for
/// the same reason; a lone torn claim keeps its raw quarantine,
/// since its bytes are the record.
///
/// # Errors
/// The claim is unreadable beside other copies, a duplicate can't be
/// read, or the copies disagree on the prompt. Nothing is written.
pub fn judged_inflight_copies(
    directories: &QueueDirectories,
    path: &Path,
) -> Result<Option<Vec<QueueCopy>>> {
    let identifier = message_id_from_path(path)?;
    let others: Vec<PathBuf> = queue_copy_paths(directories, &identifier)
        .into_iter()
        .map(|(copy, _)| copy)
        .filter(|copy| copy != path)
        .collect();
    if others.is_empty() {
        return Ok(None);
    }
    if load_message(path).is_err() {
        return Err(Error::invalid(format!(
            "message {identifier} has an unreadable in-flight copy at {} beside other \
             queue copies ({}); nothing was moved, so inspect the copies and remove the \
             one that isn't this prompt",
            path.display(),
            others
                .iter()
                .map(|copy| copy.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let copies = queue_copies_for(directories, &identifier)?;
    merge_queue_copies(&identifier, &copies)?;
    Ok(Some(copies))
}

/// Whether another copy bars returning the in-flight claim
/// `identifier` to a pending lane: a cancelled or processed copy,
/// or a decisive filing. Returning it beside any of
/// those would queue work that's already typed, retired or filed in
/// a shape only an operator may answer, which is how a clean claim
/// beside a possibly-submitted barrier used to type the teaching
/// again. A safe archive doesn't bar it, exactly as it doesn't bar a
/// pending copy, and the delivery consolidates that archive away. A
/// tombstone alone isn't asked here, because the callers read it
/// differently: a pane pass leaves a cancelled claim for recovery,
/// while a transcript that proves a headless input unread returns
/// it to its lane, where the next scan sets it aside as cancelled.
///
/// # Errors
/// A duplicate can't be read, or the copies disagree on the prompt.
pub fn inflight_copies_block_repend(
    directories: &QueueDirectories,
    identifier: &str,
) -> Result<bool> {
    let claim = directories.inflight.join(format!("{identifier}.json"));
    let Some(copies) = judged_inflight_copies(directories, &claim)? else {
        return Ok(false);
    };
    if copies.iter().any(|copy| {
        matches!(
            copy.state,
            MessageState::Processed | MessageState::Cancelled
        )
    }) {
        return Ok(true);
    }
    let filings: Vec<QueueCopy> = copies
        .into_iter()
        .filter(|copy| copy.state == MessageState::Failed)
        .collect();
    failed_filings_decisive(directories, identifier, &filings)
}

/// A pre-typing refusal on an item with no delivery attempt recorded:
/// provably untyped, even if a stale paste stamp survived.
fn never_typed_error(document: &Map<String, Value>) -> bool {
    document
        .get("delivery_attempts")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 0
        && document
            .get("delivery_error")
            .and_then(Value::as_str)
            .is_some_and(|e| {
                e.contains("nothing was typed") || e.contains("does not show a recognisable")
            })
}

/// Whether an inflight item's stamps prove no input began: a tracking
/// drainer stamped the barrier but not `paste_started_at`, which it
/// writes immediately before its first terminal input, or a
/// [`never_typed_error`]. Anything else is ambiguous, untracked
/// items included. One definition, so repending an item and setting
/// a cancelled one aside cannot disagree about the proof.
fn provably_never_typed(document: &Map<String, Value>) -> bool {
    never_typed_error(document)
        || (document.get("paste_tracking") == Some(&Value::Bool(true))
            && !document.contains_key("paste_started_at"))
}

/// Return an inflight item that provably never reached the terminal to the
/// pending lane it came from, and say whether that happened. The proof is
/// two stamps a tracking drainer leaves: `paste_tracking: true` plus the
/// origin lane (`inflight_from`), written with the at-most-once barrier,
/// and `paste_started_at`, written immediately before its first terminal
/// input. Tracked with no paste started means input provably never began,
/// so the item may be typed by a later drain; anything else (an untracked
/// item from an older drainer, a paste that started, an unreadable item)
/// stays quarantined. The false-positive window this closes - a drainer
/// that died between the barrier and its first input - stranded live
/// trial messages as `possibly_submitted` although nothing was ever typed.
fn repend_never_typed(directories: &QueueDirectories, path: &Path) -> Result<bool> {
    // A cancelled item is never written back to a pending lane (#1775 (c)).
    if path.file_name().is_some_and(|filename| {
        directories
            .cancel
            .join(filename.to_string_lossy().into_owned())
            .exists()
    }) {
        return Ok(false);
    }
    let Ok(mut document) = load_message(path) else {
        return Ok(false);
    };
    // A pre-typing refusal must be retried, never "possibly submitted".
    if !provably_never_typed(&document) {
        return Ok(false);
    }
    // No repend beside a decisive filing, a processed record or a
    // cancelled copy, as the stranded pass has it: this claim's own
    // stamps prove it never typed, but the other copy says the
    // prompt may already have landed, and recovery consolidates the
    // pair instead of queueing it again.
    if inflight_copies_block_repend(directories, &message_id_from_path(path)?)? {
        return Ok(false);
    }
    if never_typed_error(&document) {
        document.remove("paste_started_at");
    }
    let lane = match document.get("inflight_from").and_then(Value::as_str) {
        Some("inbox") => &directories.inbox,
        Some("inbox.v2") => &directories.inbox_v2,
        _ => return Ok(false),
    };
    if !lane.is_dir() {
        return Ok(false);
    }
    for field in [
        "possibly_submitted",
        "inflight_at",
        "paste_tracking",
        "inflight_from",
        "delivery_claimed_at",
    ] {
        document.remove(field);
    }
    document.insert("delivery_state".to_owned(), json!("pending"));
    repend_into_lane(directories, path, lane, document)?;
    Ok(true)
}

/// Return every inflight item a tracking drainer may have typed (its paste
/// started) to the pending lane it came from, marked stranded, and return
/// their identifiers (#884 item 4 (D)).
///
/// Such an item's paste may still sit in the agent's composer — a service
/// that stopped right after pasting, or crashed, leaves it there. Filing it
/// as possibly submitted strands that paste in the composer and abandons a
/// prompt the agent never saw. As a stranded pending item the next drain
/// presses Enter on the paste if the composer still holds it, and never
/// types the prompt again; if the paste is gone, the ordinary stranded
/// bounds report it possibly submitted. Untracked items (older drainers)
/// are left for [`recover_inflight`] to quarantine.
pub fn repend_stranded_inflight(directories: &QueueDirectories) -> Result<Vec<String>> {
    let mut repended = Vec::new();
    for path in json_paths(&directories.inflight)? {
        let Ok(mut document) = load_message(&path) else {
            continue;
        };
        // A cancelled item is never written back to a pending lane (#1775 (c)).
        if path.file_name().is_some_and(|filename| {
            directories
                .cancel
                .join(filename.to_string_lossy().into_owned())
                .exists()
        }) {
            continue;
        }
        // A live claim by a concurrent drain (#1480): leave it for its owner.
        if path
            .file_name()
            .is_some_and(|filename| claim_owner_alive(directories, filename))
        {
            continue;
        }
        if document.get("paste_tracking") != Some(&Value::Bool(true))
            || !document.contains_key("paste_started_at")
        {
            continue;
        }
        let lane = match document.get("inflight_from").and_then(Value::as_str) {
            Some("inbox") => &directories.inbox,
            Some("inbox.v2") => &directories.inbox_v2,
            _ => continue,
        };
        if !lane.is_dir() {
            continue;
        }
        // A decisive filing, a processed record or a cancelled copy
        // beside the claim already answers the prompt, so recovery
        // settles or quarantines the set as one record below rather
        // than this pass returning a stranded copy that can only
        // collide with it later. A set that can't be judged stays
        // for recovery too, which refuses it by name with the claim's
        // bytes identical.
        match inflight_copies_block_repend(directories, &message_id_from_path(&path)?) {
            Ok(false) => {}
            Ok(true) | Err(_) => continue,
        }
        if !document.contains_key("stranded_at") {
            let stranded_at = document
                .get("paste_started_at")
                .cloned()
                .unwrap_or_else(|| json!(unix_seconds()));
            document.insert("stranded_at".to_owned(), stranded_at);
        }
        for field in [
            "possibly_submitted",
            "inflight_at",
            "paste_tracking",
            "inflight_from",
            "paste_started_at",
            "delivery_claimed_at",
        ] {
            document.remove(field);
        }
        document.insert("delivery_state".to_owned(), json!("pending"));
        let identifier = message_id_from_path(&path)?;
        repend_into_lane(directories, &path, lane, document)?;
        repended.push(identifier);
    }
    Ok(repended)
}

/// Whether a filed prompt reached its target pane, in three states: `proven`
/// (its text is in the target pane, so a resend would duplicate it),
/// `proven_not` (it never reached the target, so a resend is safe), or
/// `unproven` (neither is proved; only a same-id recheck may decide).
/// Persisted additively as `reached_target`; the two-state `reached_pane`
/// field maps `unproven` to `yes` so a reader of only that field, which
/// treats every non-`yes` answer as "send it again", never invites a blind
/// resend of an unproven prompt. New readers read `reached_target` first.
/// Reading the two-state field back is conservative the other way: a `yes`
/// is proven, but a `no` with no `reached_target` is only unproven, because
/// the binary writers that wrote it collapsed unproven into `no` — treating
/// it as proven-not would invite the duplicate resend the three-state
/// verdict exists to prevent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReachedTarget {
    /// The prompt's text is proved in the target pane.
    Proven,
    /// The prompt is proved never to have reached the target pane.
    ProvenNot,
    /// Neither arrival nor non-arrival is proved.
    Unproven,
}

impl ReachedTarget {
    /// The `reached_target` field value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proven => "proven",
            Self::ProvenNot => "proven_not",
            Self::Unproven => "unproven",
        }
    }

    /// The sender-facing `reached_pane` answer: `yes`, `no`, or `unproven`.
    #[must_use]
    pub const fn pane_answer(self) -> &'static str {
        match self {
            Self::Proven => "yes",
            Self::ProvenNot => "no",
            Self::Unproven => "unproven",
        }
    }

    /// The two-state `reached_pane` field value a two-state reader interprets safely: `unproven`
    /// reads as `yes`, because older readers invite a resend on every other answer.
    #[must_use]
    pub const fn legacy_pane_value(self) -> &'static str {
        match self {
            Self::Proven | Self::Unproven => "yes",
            Self::ProvenNot => "no",
        }
    }

    /// Read a document's verdict: `reached_target` when present, else the two-state
    /// `reached_pane` (`yes` is proven; `no` and anything else are unproven, because a
    /// two-state `no` also covered the unproven cases), else `None` for a filing that
    /// records no verdict.
    #[must_use]
    pub fn from_document(document: &Map<String, Value>) -> Option<Self> {
        match document.get("reached_target").and_then(Value::as_str) {
            Some("proven") => return Some(Self::Proven),
            Some("proven_not") => return Some(Self::ProvenNot),
            Some("unproven") => return Some(Self::Unproven),
            _ => {}
        }
        match document.get("reached_pane").and_then(Value::as_str) {
            Some("yes") => Some(Self::Proven),
            Some(_) => Some(Self::Unproven),
            None => None,
        }
    }

    /// Whether a document's reach record carries no three-state verdict: no valid
    /// `reached_target`, or a recheck's verdict recorded over such a filing, which
    /// carries `reached_legacy` so the provenance survives the recording. Such a
    /// record's recheck may prove arrival but never non-arrival: its stamps were not
    /// recorded to the three-state standard, so absence of evidence on it is not
    /// evidence of absence.
    #[must_use]
    pub fn is_legacy(document: &Map<String, Value>) -> bool {
        if document.get("reached_legacy") == Some(&Value::Bool(true)) {
            return true;
        }
        !matches!(
            document.get("reached_target").and_then(Value::as_str),
            Some("proven" | "proven_not" | "unproven")
        )
    }

    /// Record this verdict on a failed item with its evidence, in both the three-state
    /// field and the two-state field (see the pane-value mapping above).
    pub fn record(self, document: &mut Map<String, Value>, evidence: &str) {
        document.insert("reached_target".to_owned(), json!(self.as_str()));
        document.insert("reached_pane".to_owned(), json!(self.legacy_pane_value()));
        document.insert("reached_pane_evidence".to_owned(), json!(evidence));
    }
}

/// The verdict an item's own stamps prove:
/// a confirmed input stamp (`paste_written_at`, `key_sent_at`, `prompt_written_at`, as a
/// drain's `note_input_written` records) proves the text reached the pane; a paste that
/// started with no confirmed write, or an untracked item, proves neither way. Read by
/// inflight recovery and by the out-of-attempts filing, whose earlier attempts left the
/// same stamps. A provably untyped item never reaches this in recovery: it is repended.
#[must_use]
pub fn recovered_reach(document: &Map<String, Value>) -> (ReachedTarget, String) {
    if document.contains_key("prompt_written_at") {
        (
            ReachedTarget::Proven,
            "the delivery that died recorded Herdr confirming the prompt and its submission \
             key in the target pane before it stopped"
                .to_owned(),
        )
    } else if document.contains_key("paste_written_at") {
        let key = if document.contains_key("key_sent_at") {
            " and a key after it"
        } else {
            ""
        };
        (
            ReachedTarget::Proven,
            format!(
                "the delivery that died recorded Herdr confirming the paste{key} in the \
                 target pane before it stopped"
            ),
        )
    } else if document.contains_key("key_sent_at") {
        (
            ReachedTarget::Proven,
            "the delivery that died recorded Herdr confirming a key in the target pane on the \
             prompt an earlier pass typed there"
                .to_owned(),
        )
    } else if document.contains_key("paste_started_at") {
        (
            ReachedTarget::Unproven,
            "typing began and the delivery died before Herdr confirmed the write, so whether \
             the text reached the pane is unproven"
                .to_owned(),
        )
    } else {
        (
            ReachedTarget::Unproven,
            "the delivery died in flight with no record of what it typed, so whether the text \
             reached the pane is unproven"
                .to_owned(),
        )
    }
}

/// The stamps [`typing_evidence`] reads, beside `typing_began` itself.
pub const TYPING_EVIDENCE_KEYS: [&str; 8] = [
    "paste_started_at",
    "paste_written_at",
    "key_sent_at",
    "prompt_written_at",
    "stranded_at",
    "second_enter_at",
    "typed_as",
    "paste_label",
];

/// Whether `document` records that typing may already have begun: the
/// reach record's `typing_began` and confirmed-write stamps, the paste
/// stamps, a stranded paste, a second Enter, or the text or placeholder an
/// earlier pass typed. One definition, so a drain, a recheck and recovery
/// cannot disagree about a typed item (#2838).
#[must_use]
pub fn typing_evidence(document: &Map<String, Value>) -> bool {
    document.get("typing_began") == Some(&Value::Bool(true))
        || TYPING_EVIDENCE_KEYS
            .iter()
            .any(|key| document.contains_key(*key))
}

/// Whether typing may already have reached `document`: its
/// [`typing_evidence`] stamps, or the `possibly_submitted` flag alone.
/// A pending item can carry the flag with no stamp beside it — an
/// earlier pass recorded the outcome and nothing else, or a hand edit
/// did — and it is no more typeable, expirable as untyped, or requeueable
/// for lacking the stamps (#2838). [`typing_evidence`] stays the stamps
/// alone, for the filings that record what their own pass wrote.
#[must_use]
pub fn typing_may_have_reached(document: &Map<String, Value>) -> bool {
    typing_evidence(document) || document.get("possibly_submitted") == Some(&Value::Bool(true))
}

/// Whether `document` is a `raw_slash` command typing may already have
/// reached ([`typing_may_have_reached`], the flag alone included): the
/// one guard every path that would set an item aside untyped — cancel,
/// supersede, recovery, a rebind, the archive sweep — takes first,
/// because `set_aside` deletes the flag and the stamps and would
/// relabel a possibly-submitted command untyped (#2838). An ordinary
/// prompt is not covered here: its stranded filing keeps its own
/// notice, and inflight recovery judges its stamps separately.
#[must_use]
pub fn raw_slash_typing_may_have_reached(document: &Map<String, Value>) -> bool {
    document.contains_key("raw_slash") && typing_may_have_reached(document)
}

/// Whether a cancelled inflight item may already have been delivered,
/// so recovery must quarantine it rather than set it aside untyped.
/// The current barrier must prove no input began
/// ([`provably_never_typed`]), and no earlier stamp may contradict
/// that proof: a headless harness's queued stamp, `typing_began`, or
/// a typing stamp other than the paste stamp a pre-typing refusal
/// disproves and `typed_as`, which a drainer records with the barrier
/// before its first input. A `raw_slash` command typing may already
/// have reached keeps its stricter guard, the flag alone included.
fn ambiguous_cancelled_inflight(document: &Map<String, Value>) -> bool {
    raw_slash_typing_may_have_reached(document)
        || document.contains_key("harness_queued_at")
        || !provably_never_typed(document)
        || document.get("typing_began") == Some(&Value::Bool(true))
        || TYPING_EVIDENCE_KEYS
            .iter()
            .filter(|key| !matches!(**key, "paste_started_at" | "typed_as"))
            .any(|key| document.contains_key(*key))
}

/// Quarantine every item left in `inflight/` as `possibly_submitted`, never replaying it, and
/// return their identifiers. An item a tracking drainer provably never
/// typed is returned to its pending lane instead ([`repend_never_typed`]),
/// or set aside when a tombstone names it, and is not returned. A
/// tombstone is no recall: a cancelled item whose delivery is ambiguous,
/// and a `raw_slash` command typing may already have reached, quarantine
/// like the rest. Every copy of a claim is judged from its original
/// bytes before anything is rewritten, so a torn or disagreeing set
/// refuses by name with the claim identical; a processed copy settles
/// the set against itself, and a claim beside a filing an older queue
/// already holds consolidates with it through
/// [`transition_into_failed`] rather than refusing its destination on
/// every drain. Only the holder of the
/// delivery lock may call this.
pub fn recover_inflight(directories: &QueueDirectories) -> Result<Vec<String>> {
    // An inflight barrier holds everything pending until this
    // recovery settles it, and setting a cancelled copy aside
    // consumes its tombstone. Record the hold and any tombstoned
    // failed barrier's release first, so neither fact is lost with
    // the copy that carried it.
    record_delivery_order_holds(directories)?;
    settle_cancelled_failed_barriers(directories)?;
    let mut recovered = Vec::new();
    for path in json_paths(&directories.inflight)? {
        // A live claim by a concurrent drain (#1480): leave it for its owner.
        if path
            .file_name()
            .is_some_and(|filename| claim_owner_alive(directories, filename))
        {
            continue;
        }
        // Judge the set before any rewrite, and let a processed
        // record settle it: recovery alone used to leave a processed
        // barrier holding beside the claim it had just quarantined.
        let judged = judged_inflight_copies(directories, &path)?;
        if judged.is_some_and(|copies| {
            copies
                .iter()
                .any(|copy| copy.state == MessageState::Processed)
        }) {
            transition_into_processed(directories, &path)?;
            if let Some(filename) = path.file_name() {
                let filename = filename.to_owned();
                remove_claim_lock(directories, &filename);
            }
            continue;
        }
        // A cancelled item is never written back to a pending lane
        // (#1775 (c)). It is set aside only when its stamps prove no
        // input began (#1312 headless-cancel-queue): `set_aside`
        // deletes the flag and the paste stamp, so a written, untracked
        // or otherwise ambiguous item, and a `raw_slash` item typing
        // may already have reached (#2838, the flag alone included),
        // files failed below and its tombstone is consumed there,
        // rather than being relabelled untyped. A copy already in
        // `cancelled/` stays authoritative, as `set_aside` has it,
        // rather than leaving the id in two phases.
        let mut ambiguous_cancelled = false;
        if let Ok(document) = load_message(&path) {
            if let Some((reason, detail)) = set_aside_reason(
                directories,
                &message_id_from_path(&path).unwrap_or_default(),
                &document,
                (unix_seconds() * 1000.0) as u64,
            ) {
                if reason == "cancelled" {
                    ambiguous_cancelled = ambiguous_cancelled_inflight(&document)
                        && path.file_name().is_some_and(|filename| {
                            fs::symlink_metadata(directories.cancelled.join(filename)).is_err()
                        });
                    if !ambiguous_cancelled {
                        let root = directories
                            .inbox
                            .parent()
                            .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf);
                        set_aside(&root, directories, &path, document, reason, &detail)?;
                        continue;
                    }
                }
            }
        }
        if !ambiguous_cancelled && repend_never_typed(directories, &path)? {
            continue;
        }
        let filename = path
            .file_name()
            .expect("listed path has filename")
            .to_owned();
        // The filing records whether the text reached the pane, from the dead delivery's
        // own stamps, as every other possibly-submitted filing does (#2874): without it the
        // sender cannot decide a resend. The stamps themselves stay on the record so a
        // same-id recheck can weigh them again.
        let filing = load_message(&path).ok().map(|mut document| {
            let (reach, evidence) = recovered_reach(&document);
            reach.record(&mut document, &evidence);
            document.insert("possibly_submitted".to_owned(), Value::Bool(true));
            document.insert(
                "delivery_error".to_owned(),
                json!(
                    "recovered an inflight prompt after process restart; refusing automatic \
                     resubmission"
                ),
            );
            document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
            if typing_evidence(&document) {
                document.insert("typing_began".to_owned(), Value::Bool(true));
            }
            for stamp in [
                "paste_tracking",
                "inflight_from",
                "paste_started_at",
                "delivery_claimed_at",
            ] {
                document.remove(stamp);
            }
            document
        });
        if let Some(document) = filing {
            atomic_json(&path, &Value::Object(document))?;
        }
        // A filing an older queue already holds — in `failed/` or an
        // archive, released or not — merges with the claim instead
        // of refusing its destination on every drain from now on.
        let destination = transition_into_failed(directories, &path)?;
        remove_claim_lock(directories, &filename);
        failed_metadata(
            &destination,
            "possibly_submitted",
            "recovered an inflight prompt after process restart; refusing automatic resubmission",
        )?;
        if ambiguous_cancelled {
            // A barrier's tombstone is the operator's release of the queue
            // it would otherwise keep holding, so it moves onto the filing
            // instead of just being consumed.
            settle_cancelled_failed_barriers(directories)?;
            // Whatever the settle left standing may still be waiting
            // on a live duplicate, so only a spent tombstone goes.
            if let Ok(id) = message_id_from_path(&path) {
                consume_spent_tombstone(directories, &id)?;
            }
        }
        recovered.push(message_id_from_path(&path)?);
    }
    Ok(recovered)
}

/// The `*.json` files in `directory`, sorted by name.
pub fn json_paths(directory: &Path) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(directory)
        .map_err(|error| io_error("list durable queue directory", directory, error))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| io_error("read durable queue directory entry", directory, error))?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".json"))
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

/// The inbox's items in the order they were queued: by `queued_at`, then by file name.
///
/// A file named for a hash says nothing about arrival, so name order alone is not queue order.
/// An entry without a numeric `queued_at` comes first, by name: one written in a shape that
/// numbers its file names in sequence and records `queued_at` as text, if at all, or one that
/// cannot be read, which a drain then quarantines.
pub fn inbox_in_queue_order(inbox: &Path) -> Result<Vec<PathBuf>> {
    in_queue_order(&[inbox])
}

/// Every pending item of the queue, `inbox/` and `inbox.v2/` merged, in the order of
/// [`inbox_in_queue_order`]; for one `queued_at` and file name, the `inbox/` item first.
/// An identifier standing in both lanes appears once, at the copy queue order puts first:
/// selection must never offer both lanes of one prompt, because its one turn is where the
/// copies are judged and merged into their canonical lane.
pub fn pending_in_queue_order(directories: &QueueDirectories) -> Result<Vec<PathBuf>> {
    let paths = if fs::symlink_metadata(&directories.inbox_v2).is_ok() {
        // A second inbox another writer created with a wider mode is made private here, as
        // `prepare` does for the four phases.
        validate_private_directory(&directories.inbox_v2, "queue lane directory", true)?;
        in_queue_order(&[&directories.inbox, &directories.inbox_v2])?
    } else {
        in_queue_order(&[&directories.inbox])?
    };
    let mut seen: Vec<std::ffi::OsString> = Vec::new();
    Ok(paths
        .into_iter()
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_owned();
            if seen.contains(&name) {
                false
            } else {
                seen.push(name);
                true
            }
        })
        .collect())
}

fn in_queue_order(directories: &[&Path]) -> Result<Vec<PathBuf>> {
    let mut entries: Vec<(Option<f64>, std::ffi::OsString, usize, PathBuf)> = Vec::new();
    for (lane, directory) in directories.iter().enumerate() {
        for path in json_paths(directory)? {
            let queued_at = read_json(&path)
                .ok()
                .and_then(|document| document.get("queued_at").and_then(Value::as_f64))
                // `total_cmp` puts -0.0 before 0.0; make them one time.
                .map(|seconds| if seconds == 0.0 { 0.0 } else { seconds });
            let name = path.file_name().unwrap_or_default().to_owned();
            entries.push((queued_at, name, lane, path));
        }
    }
    entries.sort_by(
        |(left_at, left, left_lane, _), (right_at, right, right_lane, _)| {
            match (left_at, right_at) {
                (Some(left_time), Some(right_time)) => left_time.total_cmp(right_time),
                _ => left_at.is_some().cmp(&right_at.is_some()),
            }
            .then_with(|| left.cmp(right))
            .then_with(|| left_lane.cmp(right_lane))
        },
    );
    Ok(entries.into_iter().map(|(_, _, _, path)| path).collect())
}

/// The current time as a Unix time in milliseconds, the unit of `not_after`.
#[must_use]
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// What [`cancel`] found.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    /// The item was waiting and is now in `cancelled/`, or it was a failed
    /// barrier whose filing now carries the operator's release: no drainer
    /// can type it, and a queue it was holding may proceed.
    SetAside,
    /// The item still waits: a drain holds the queue, or it is a `raw_slash` command typing
    /// may already have reached, which stays even with the lock free. The next drain that
    /// honours tombstones sets an ordinary item aside instead of typing it, and files that
    /// raw slash command `possibly_submitted`. A drainer that knows only the four phases
    /// does not read tombstones.
    Pending,
    /// No item has the identifier yet; the tombstone stays, so one that arrives later is set
    /// aside too.
    Unknown,
    /// A drain has taken the item and may already be typing it: the tombstone stops it before
    /// its last check, if it returns to a lane, or when its stamps prove no input began.
    /// Recovery quarantines an ambiguous item as `possibly_submitted`.
    Inflight,
    /// Too late: the item was typed, or quarantined after typing may have begun.
    TooLate,
    /// The item was already set aside.
    AlreadyCancelled,
}

/// A [`Waiter`] that never waits: a contended lock is given up at once.
struct NoWait;

impl Waiter for NoWait {
    fn cancelled(&self) -> bool {
        true
    }
    fn sleep(&self, _duration: std::time::Duration) {}
}

/// Ask every drainer not to type item `message_id`, never waiting for a lock: write the tombstone
/// `cancel/<id>.json` (`id`, `reason`, `cancelled_at`), then, if no drain holds the queue, set a
/// waiting item aside at once ([`CancelOutcome::SetAside`]), except a `raw_slash` command typing
/// may already have reached. A failed barrier is the other item a cancel
/// still reaches, in `failed/` or a dated archive and even beside a
/// processed copy an older resend left there: it keeps holding its queue
/// until an operator cancels it, so the cancel records the release on
/// every filing (or leaves the tombstone for the next drain to settle
/// when a drain holds the lock) rather than answering too late. A
/// pending or inflight copy beside the filing keeps its tombstone, since
/// the tombstone is what stops that copy. Otherwise report where the
/// item is. The reason keeps at most [`CANCEL_REASON_MAX_BYTES`] bytes,
/// truncated with a marker rather than failing the cancel. A drain checks
/// for the tombstone after it moves an item to
/// `inflight/` and before it types, so an item reported
/// [`CancelOutcome::Pending`] is never typed again by a drainer that
/// honours tombstones.
pub fn cancel(root: &Path, message_id: &str, reason: &str) -> Result<CancelOutcome> {
    validate_message_id(message_id)?;
    let reason = &bounded_cancel_reason(reason);
    let directories = prepare(root)?;
    let filename = format!("{message_id}.json");
    let present = |directories: &QueueDirectories| -> Vec<MessageState> {
        directories
            .states()
            .iter()
            .filter(|(directory, _)| fs::symlink_metadata(directory.join(&filename)).is_ok())
            .map(|(_, state)| *state)
            .collect()
    };
    let copies = failed_barrier_copies_for(&directories, message_id);
    let failed_barrier = !copies.is_empty();
    // A tombstone already standing is this cancel in progress, not a
    // release: only the stamp on the filing (or a cancelled copy,
    // below) says an operator's word already landed there.
    let unreleased = copies.iter().any(|barrier| {
        !barrier
            .document
            .get(DELIVERY_ORDER_RELEASED_AT)
            .is_some_and(Value::is_number)
    });
    let initial = present(&directories);
    let had_cancelled = initial.contains(&MessageState::Cancelled);
    // The release is this cancel's whole work when no live copy needs
    // the tombstone and no cancelled copy already released the barrier.
    // A processed copy doesn't change that while a filing still holds:
    // an older resend could reclassify one copy and leave the archived
    // barrier holding, and cancel is the promised escape from exactly
    // that shape. A released filing beside a processed copy holds
    // nothing, so that cancel stays too late below.
    let releasing_barrier = failed_barrier
        && !had_cancelled
        && !initial
            .iter()
            .any(|state| matches!(state, MessageState::Pending | MessageState::Inflight))
        && (unreleased || !initial.contains(&MessageState::Processed));
    match settled_message_state(root, message_id) {
        Ok(Some(MessageState::Cancelled)) => return Ok(CancelOutcome::AlreadyCancelled),
        Ok(Some(MessageState::Processed)) if !unreleased => return Ok(CancelOutcome::TooLate),
        Ok(Some(MessageState::Failed)) if !failed_barrier => {
            return Ok(CancelOutcome::TooLate);
        }
        Ok(_) => {}
        Err(_) if present(&directories).len() > 1 => {}
        Err(error) => return Err(error),
    }
    // The lock is tried before the tombstone, never waited for: with it
    // free, the work a barrier holds takes its pending-bound exemption
    // while the barrier still stands, since the tombstone itself ends
    // the gate hold. Under contention the tombstone goes out at once as
    // before, and the drain that settles it records the exemption from
    // the tombstone's own time.
    let lock = lock_delivery(root, directory_identity(root)?, &NoWait).ok();
    if lock.is_some() {
        record_delivery_order_holds(&directories)?;
    }
    prepare_lane(root, &directories.cancel)?;
    let path = directories.cancel.join(&filename);
    let tombstone = serde_json::to_value(crate::schema::Tombstone {
        id: message_id.to_owned(),
        reason: reason.to_owned(),
        cancelled_at: unix_seconds(),
    })
    .expect("queue tombstone serializes");
    let write_tombstone = |path: &Path| -> Result<()> {
        match atomic_json_create(path, &tombstone) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(io_error("write queue tombstone", path, error)),
        }
    };
    write_tombstone(&path)?;
    // With the delivery lock free, no drain is between its last check and its paste, so the item
    // can be set aside now, out of reach of every drainer.
    let mut set_aside_pending = false;
    if lock.is_some() {
        for inbox in [&directories.inbox, &directories.inbox_v2] {
            let item = inbox.join(&filename);
            if fs::symlink_metadata(&item).is_ok() {
                let document = load_message(&item)?;
                // #2838: a raw slash command typing may have reached is
                // never relabelled untyped; the tombstone stays and the
                // next drain files it possibly-submitted.
                if raw_slash_typing_may_have_reached(&document) {
                    continue;
                }
                set_aside(root, &directories, &item, document, "cancelled", reason)?;
                set_aside_pending = true;
            }
        }
        let live = present(&directories)
            .iter()
            .any(|state| matches!(state, MessageState::Pending | MessageState::Inflight));
        if failed_barrier {
            stamp_failed_barrier_release(&directories, message_id, reason)?;
            if !live && fs::remove_file(&path).is_ok() {
                sync_directory(&directories.cancel)?;
            }
            if releasing_barrier && !live {
                return Ok(CancelOutcome::SetAside);
            }
        }
        if live {
            // Setting one pending copy aside consumed the tombstone,
            // but a copy still live — inflight, or a raw slash command
            // in the other lane — is exactly what the tombstone stops,
            // so it goes back before this cancel answers.
            write_tombstone(&path)?;
        }
        if set_aside_pending && !had_cancelled && present(&directories).len() <= 1 {
            return Ok(CancelOutcome::SetAside);
        }
    }
    if releasing_barrier {
        // A drain holds the lock, so the tombstone stands: the gate already
        // honours it, and the next drain moves the release onto the filing.
        return Ok(CancelOutcome::Pending);
    }
    // An id in several phases (#2022 cancel-resurrection): the terminal
    // record wins, a pending copy was retired above (or the tombstone
    // retires it at the drain holding the queue), and the ambiguity is
    // resolved instead of refused.
    let states = present(&directories);
    if states.len() > 1 {
        return Ok(if had_cancelled {
            CancelOutcome::AlreadyCancelled
        } else if failed_barrier && states.contains(&MessageState::Inflight) {
            // The filing took the release and the tombstone still
            // stops the inflight copy, so this isn't too late: the
            // copy may already have typed, which is what inflight says.
            CancelOutcome::Inflight
        } else if set_aside_pending {
            CancelOutcome::SetAside
        } else if states.contains(&MessageState::Pending) {
            CancelOutcome::Pending
        } else {
            CancelOutcome::TooLate
        });
    }
    Ok(match settled_message_state(root, message_id)? {
        Some(MessageState::Pending) => CancelOutcome::Pending,
        Some(MessageState::Inflight) => CancelOutcome::Inflight,
        Some(MessageState::Processed | MessageState::Failed) => CancelOutcome::TooLate,
        Some(MessageState::Cancelled) => CancelOutcome::AlreadyCancelled,
        None => CancelOutcome::Unknown,
    })
}

/// Why the item `message_id`, whose document is `document`, must not be typed at `now_millis`:
/// `("cancelled", reason)` when a tombstone names it or a copy already sits in `cancelled/`
/// (a prompt retired by hand, with no tombstone written: #2022
/// cancel-resurrection), `("expired", detail)` when its `not_after` has passed, or
/// `None`. Drainers ask this just before typing, and every writer of an inbox entry asks it
/// before writing one back, so a retired prompt is never resurrected as pending.
pub fn set_aside_reason(
    directories: &QueueDirectories,
    message_id: &str,
    document: &Map<String, Value>,
    now_millis: u64,
) -> Option<(&'static str, String)> {
    if fs::symlink_metadata(directories.cancelled.join(format!("{message_id}.json"))).is_ok() {
        return Some(("cancelled", "already retired".to_owned()));
    }
    let tombstone = directories.cancel.join(format!("{message_id}.json"));
    if fs::symlink_metadata(&tombstone).is_ok() {
        let reason = read_json(&tombstone)
            .ok()
            .and_then(|value| {
                value
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        return Some(("cancelled", reason));
    }
    // A `null` not_after is no deadline, as an absent one is.
    let not_after = document.get(NOT_AFTER).filter(|value| !value.is_null())?;
    match not_after.as_u64() {
        Some(deadline) if deadline > now_millis => None,
        Some(deadline) => Some((
            "expired",
            format!("not_after {deadline} passed at {now_millis}"),
        )),
        None => Some(("expired", format!("invalid not_after {not_after}"))),
    }
}

/// Move the untyped item at `path` to `cancelled/` with `delivery_state: cancelled`,
/// `cancel_reason`, `cancel_detail` and `cancelled_at` added, and return its identifier.
pub fn set_aside(
    root: &Path,
    directories: &QueueDirectories,
    path: &Path,
    mut document: Map<String, Value>,
    reason: &str,
    detail: &str,
) -> Result<String> {
    prepare_lane(root, &directories.cancelled)?;
    let filename = path.file_name().ok_or_else(|| {
        Error::invalid(format!(
            "queued message has no filename: {}",
            path.display()
        ))
    })?;
    document.remove("possibly_submitted");
    document.remove("inflight_at");
    document.remove("paste_tracking");
    document.remove("inflight_from");
    document.remove("paste_started_at");
    document.remove("delivery_claimed_at");
    document.insert("delivery_state".to_owned(), json!("cancelled"));
    document.insert("cancel_reason".to_owned(), json!(reason));
    document.insert(
        "cancel_detail".to_owned(),
        json!(bounded_cancel_reason(detail)),
    );
    document.insert("cancelled_at".to_owned(), json!(unix_seconds()));
    atomic_json(path, &Value::Object(document))?;
    let destination = directories.cancelled.join(filename);
    if fs::symlink_metadata(&destination).is_ok() {
        // A copy of this item already sits in cancelled/ (it was retired,
        // and this pending copy is a resurrection or a leftover duplicate):
        // the cancelled copy is authoritative, so this copy is removed
        // rather than replacing it (#2022 cancel-resurrection).
        fs::remove_file(path)
            .map_err(|error| io_error("remove resurrected queue item", path, error))?;
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    } else {
        transition(path, &destination)?;
    }
    remove_claim_lock(directories, filename);
    let identifier = message_id_from_path(path)?;
    // The tombstone's work may be done now, whatever reason set
    // this copy aside: expiry, a supersede and the archived sweep
    // used to leave it standing beside the cancelled copy they'd
    // just made. Only a spent one goes, since a live duplicate in
    // another lane, or a barrier filing whose release hasn't
    // settled, still needs it.
    consume_spent_tombstone(directories, &identifier)?;
    Ok(identifier)
}

/// The identifiers of the items in `directory`, sorted by name.
pub fn identifiers(directory: &Path) -> Result<Vec<String>> {
    json_paths(directory)?
        .iter()
        .map(|path| message_id_from_path(path))
        .collect()
}

/// [`identifiers`], or none when `directory` does not exist.
pub fn identifiers_if_directory(directory: &Path) -> Result<Vec<String>> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_dir() => identifiers(directory),
        Ok(_) => Err(Error::unsafe_path(format!(
            "unsafe queue state directory: {}",
            directory.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(io_error("inspect queue state directory", directory, error)),
    }
}

/// Format Unix seconds as an America/New_York wall time
/// (`YYYY-MM-DD HH:MM ET`), with the US DST rule (second Sunday of
/// March to first Sunday of November). Used only for the human header
/// on a re-targeted item, never for ordering.
fn format_eastern(unix_secs: f64) -> String {
    let secs = unix_secs as i64;
    let days = secs.div_euclid(86_400);
    // Day of week: 1970-01-01 was a Thursday (4 with Sunday = 0).
    let dow = (days + 4).rem_euclid(7);
    let (year, _month, _day) = civil_from_days(days);
    let nth_sunday = |y: i64, m: u32, n: i64| -> i64 {
        let first = days_from_civil(y, m, 1);
        let first_dow = (first + 4).rem_euclid(7);
        first + (7 - first_dow) % 7 + (n - 1) * 7
    };
    let dst = days >= nth_sunday(year, 3, 2) && days < nth_sunday(year, 11, 1);
    let _ = dow;
    let offset: i64 = if dst { -4 * 3600 } else { -5 * 3600 };
    let local = secs + offset;
    let ldays = local.div_euclid(86_400);
    let lsecs = local.rem_euclid(86_400);
    let (ly, lm, ld) = civil_from_days(ldays);
    format!(
        "{ly:04}-{lm:02}-{ld:02} {:02}:{:02} ET",
        lsecs / 3600,
        (lsecs % 3600) / 60
    )
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// One undelivered item set aside when its queue was archived (#2028 v2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StrandedItem {
    /// Message identifier.
    pub id: String,
    /// Sender as recorded on the item, when known.
    pub sender: String,
    /// First line of the item text.
    pub first_line: String,
    /// First queued time in ET.
    pub queued_et: String,
    /// `stranded-archived`, `stranded-expired` or `possibly_submitted`.
    pub outcome: String,
}

/// Outcome of one archive set-aside sweep (#2028 v2).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArchiveSetAsideReport {
    /// Every item set aside or quarantined, oldest first.
    pub items: Vec<StrandedItem>,
}

fn stranded_item(document: &Map<String, Value>, id: &str, outcome: &str) -> StrandedItem {
    let sender = document
        .get("sender")
        .and_then(Value::as_str)
        .or_else(|| {
            document
                .get("envelope")
                .and_then(|e| e.get("from"))
                .and_then(|f| f.get("team"))
                .and_then(Value::as_str)
        })
        .unwrap_or("unknown")
        .to_string();
    let text = document.get("text").and_then(Value::as_str).unwrap_or("");
    let first_line = text.lines().next().unwrap_or("").chars().take(80).collect();
    let queued_at = document
        .get("queued_at")
        .and_then(Value::as_f64)
        .unwrap_or_else(unix_seconds);
    StrandedItem {
        id: id.to_string(),
        sender,
        first_line,
        queued_et: format_eastern(queued_at),
        outcome: outcome.to_string(),
    }
}

/// File one archived item typing may already have reached in `failed/`
/// as `possibly_submitted`, its flag and every typing stamp kept and
/// the ordinary quarantine sidecar beside it (#2838): the one filing
/// the archive sweep's pending and inflight halves share, never
/// `set_aside`, which deletes the flag and the stamps.
fn file_archived_possibly_submitted(
    root: &Path,
    directories: &QueueDirectories,
    path: &Path,
    mut document: Map<String, Value>,
    error: &str,
) -> Result<()> {
    prepare_lane(root, &directories.failed)?;
    let filename = path
        .file_name()
        .ok_or_else(|| {
            Error::invalid(format!(
                "queued message has no filename: {}",
                path.display()
            ))
        })?
        .to_owned();
    document.insert("possibly_submitted".to_owned(), Value::Bool(true));
    document.insert("delivery_state".to_owned(), json!("failed"));
    document.insert("delivery_error".to_owned(), json!(error));
    document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
    atomic_json(path, &Value::Object(document))?;
    let failed_path = transition_into_failed(directories, path)?;
    // The item is filed either way; a sidecar that cannot be written
    // must not keep it out of the sweep's raised report.
    let _ = failed_metadata(&failed_path, "possibly_submitted", error);
    remove_claim_lock(directories, &filename);
    Ok(())
}

/// Set aside the undelivered items of a queue whose record is being
/// archived, replaced or retired (#2028 v2: NO re-targeting). Pending
/// items are cancelled `stranded-archived` (or `stranded-expired` past
/// `not_after`), except a `raw_slash` command typing may already have
/// reached ([`raw_slash_typing_may_have_reached`], expired or not),
/// which is quarantined in `failed/` as `possibly_submitted` (#2838);
/// `inflight` items with no live claim owner follow, and one typing
/// may already have reached ([`typing_may_have_reached`]) is
/// quarantined the same way. Nothing is ever filed `processed` and nothing
/// is re-enqueued: the caller raises the returned items in one
/// coalesced notice and a human re-sends. The queue's delivery lock is
/// taken without waiting; when a drain holds it, items are left for
/// that drain and the report is empty. Live claims are respected.
pub fn set_aside_archived_queue(root: &Path, now_ms: u64) -> ArchiveSetAsideReport {
    let mut report = ArchiveSetAsideReport::default();
    if fs::symlink_metadata(root).is_err() {
        return report;
    }
    let directories = QueueDirectories::new(root);
    let Ok(identity) = directory_identity(root) else {
        return report;
    };
    // Retry briefly once the current holder releases instead of
    // abandoning the sweep: a drain holds this lock only while it
    // moves items between phases.
    struct DeadlineWaiter(std::time::Instant);
    impl Waiter for DeadlineWaiter {
        fn cancelled(&self) -> bool {
            std::time::Instant::now() >= self.0
        }
        fn sleep(&self, duration: std::time::Duration) {
            std::thread::sleep(duration.min(std::time::Duration::from_millis(50)));
        }
    }
    let waiter = DeadlineWaiter(std::time::Instant::now() + std::time::Duration::from_secs(5));
    let Ok(_lock) = lock_delivery(root, identity, &waiter) else {
        return report;
    };
    let mut pending: Vec<(PathBuf, String)> = Vec::new();
    for directory in [&directories.inbox, &directories.inbox_v2] {
        if let Ok(ids) = identifiers_if_directory(directory) {
            for id in ids {
                pending.push((directory.join(format!("{id}.json")), id));
            }
        }
    }
    for (path, id) in pending {
        let Ok(document) = load_message(&path) else {
            continue;
        };
        // #2838, before expiry: a slash command typing may have
        // reached is never stranded-archived/-expired "not delivered".
        if raw_slash_typing_may_have_reached(&document) {
            let item = stranded_item(&document, &id, "possibly_submitted");
            if file_archived_possibly_submitted(
                root,
                &directories,
                &path,
                document,
                "archived while pending; typing may already have reached this raw slash \
                 command, never replayed",
            )
            .is_ok()
            {
                report.items.push(item);
            }
            continue;
        }
        let expired = document
            .get(NOT_AFTER)
            .filter(|value| !value.is_null())
            .and_then(Value::as_u64)
            .is_some_and(|deadline| deadline <= now_ms);
        let (reason, outcome) = if expired {
            ("stranded-expired", "stranded-expired")
        } else {
            ("stranded-archived", "stranded-archived")
        };
        let item = stranded_item(&document, &id, outcome);
        if set_aside(
            root,
            &directories,
            &path,
            document,
            reason,
            "coordinator archived; raised, not delivered",
        )
        .is_ok()
        {
            report.items.push(item);
        }
    }
    if let Ok(ids) = identifiers_if_directory(&directories.inflight) {
        for id in ids {
            let path = directories.inflight.join(format!("{id}.json"));
            let filename = path.file_name().expect("item filename").to_owned();
            if claim_owner_alive(&directories, &filename) {
                continue;
            }
            let Ok(document) = load_message(&path) else {
                continue;
            };
            if typing_may_have_reached(&document) {
                let item = stranded_item(&document, &id, "possibly_submitted");
                if file_archived_possibly_submitted(
                    root,
                    &directories,
                    &path,
                    document,
                    "archived while inflight; may have been typed, never replayed",
                )
                .is_ok()
                {
                    report.items.push(item);
                }
            } else {
                let item = stranded_item(&document, &id, "stranded-archived");
                if set_aside(
                    root,
                    &directories,
                    &path,
                    document,
                    "stranded-archived",
                    "coordinator archived while inflight untyped; raised, not delivered",
                )
                .is_ok()
                {
                    report.items.push(item);
                }
            }
        }
    }
    report
}

/// The identifier an item's file name carries: the name without `.json`.
pub fn message_id_from_path(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".json"))
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::invalid(format!(
                "queued message name is not valid UTF-8 JSON: {}",
                path.display()
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::fsio::Blocking;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestQueue(PathBuf);

    impl TestQueue {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agent-queue-test-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            Self(path.join("queue"))
        }
    }

    impl Drop for TestQueue {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = fs::remove_dir_all(parent);
            }
        }
    }

    fn put(root: &Path, id: &str, serialize: bool) -> Result<String> {
        enqueue(root, Some(id), serialize, &Blocking, |id| {
            plain_item(id, "hello")
        })
    }

    #[test]
    fn a_settled_look_waits_out_a_move_and_still_refuses_a_duplicate() {
        // #3041: a drain moving an item can make one look see it twice,
        // lose it between listing and reading, or pass the phase it moved
        // into. None of those is damage; what stands after the bound is.
        let mut looks = 0;
        let answer = settled(|| {
            looks += 1;
            match looks {
                1 => Err(Error::invalid("exists in multiple queue phases")),
                2 => Ok(None),
                _ => Ok(Some(MessageState::Inflight)),
            }
        })
        .unwrap();
        assert_eq!(answer, Some(MessageState::Inflight));
        assert_eq!(looks, 3);
        let mut looks = 0;
        assert!(settled::<()>(|| {
            looks += 1;
            Err(Error::invalid("exists in multiple queue phases"))
        })
        .is_err());
        assert_eq!(looks, 6, "a bound, not a wait");
        let mut looks = 0;
        assert_eq!(
            settled::<()>(|| {
                looks += 1;
                Ok(None)
            })
            .unwrap(),
            None
        );
        assert_eq!(looks, 6);
        let mut looks = 0;
        assert!(settled::<()>(|| {
            looks += 1;
            Err(Error::unsafe_path("not private"))
        })
        .is_err());
        assert_eq!(looks, 1, "only a move is looked at again");

        let queue = TestQueue::new();
        let root = &queue.0;
        put(root, "a-1", true).unwrap();
        fs::copy(root.join("inbox/a-1.json"), root.join("inflight/a-1.json")).unwrap();
        let error = settled_message_state(root, "a-1").unwrap_err().to_string();
        assert!(error.contains("multiple queue phases"), "{error}");
        assert!(settled_message(root, "a-1").is_err());
        fs::remove_file(root.join("inbox/a-1.json")).unwrap();
        let (state, document) = settled_message(root, "a-1").unwrap().unwrap();
        assert_eq!(state, MessageState::Inflight);
        assert_eq!(document["text"], "hello");
    }

    #[test]
    fn a_legacy_reached_pane_no_without_reached_target_reads_unproven() {
        // #2874/#2875 G1: the binary writers collapsed unproven into `no`, so a legacy
        // `no` must never read as proven-not (safe to resend); a legacy `yes` was only
        // ever written on proof and stays proven. `reached_target`, when present, wins.
        let document = |value: Value| value.as_object().unwrap().clone();
        assert_eq!(
            ReachedTarget::from_document(&document(json!({"reached_pane": "no"}))),
            Some(ReachedTarget::Unproven)
        );
        assert_eq!(
            ReachedTarget::from_document(&document(json!({"reached_pane": "yes"}))),
            Some(ReachedTarget::Proven)
        );
        assert_eq!(
            ReachedTarget::from_document(&document(
                json!({"reached_target": "proven_not", "reached_pane": "yes"})
            )),
            Some(ReachedTarget::ProvenNot)
        );
        assert_eq!(
            ReachedTarget::from_document(&document(json!({"text": "no verdict"}))),
            None
        );
        assert!(ReachedTarget::is_legacy(&document(
            json!({"reached_pane": "no"})
        )));
        assert!(ReachedTarget::is_legacy(&document(
            json!({"reached_target": "unproven", "reached_legacy": true})
        )));
        assert!(!ReachedTarget::is_legacy(&document(
            json!({"reached_target": "unproven"})
        )));
    }

    #[test]
    fn a_lane_another_program_made_under_umask_022_is_reported_then_repaired_by_a_writer() {
        // As agent-teams once did: cancel/ created 0755 with a 0644 tombstone in it.
        let queue = TestQueue::new();
        let root = &queue.0;
        put(root, "a-1", true).unwrap();
        let cancel = root.join(CANCEL);
        fs::create_dir(&cancel).unwrap();
        fs::set_permissions(&cancel, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(cancel.join("other.json"), b"{}").unwrap();

        // A read-only lookup changes nothing and says what to do.
        let error = message_state(root, "a-1").unwrap_err().to_string();
        assert!(
            error.contains("queue state directory is not private"),
            "{error}"
        );
        assert!(error.contains("mode 0755"), "{error}");
        assert!(error.contains("chmod 700"), "{error}");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&cancel), 0o755);

        // The next writer repairs it, and lookups work again.
        put(root, "a-2", false).unwrap();
        assert_eq!(mode(&cancel), 0o700);
        assert_eq!(
            message_state(root, "a-1").unwrap(),
            Some(MessageState::Pending)
        );

        // A lane others can write to is never repaired silently.
        fs::set_permissions(&cancel, fs::Permissions::from_mode(0o777)).unwrap();
        let error = put(root, "a-3", false).unwrap_err().to_string();
        assert!(error.contains("group or others can write"), "{error}");
        assert_eq!(mode(&cancel), 0o777);
    }

    #[test]
    fn archive_set_aside_raises_pending_and_expired_never_processed() {
        // #2028 v2: pending items are set aside raised, expired apart,
        // nothing re-enqueued, nothing processed.
        let queue = TestQueue::new();
        let root = &queue.0;
        enqueue_into(root, Lane::InboxV2, Some("keep-1"), true, &Blocking, |id| {
            let mut doc = plain_item(id, "hello world");
            doc["not_after"] = json!(4_102_444_800_000u64);
            doc
        })
        .unwrap();
        enqueue_into(root, Lane::InboxV2, Some("old-1"), true, &Blocking, |id| {
            let mut doc = plain_item(id, "stale");
            doc["not_after"] = json!(1u64);
            doc
        })
        .unwrap();
        let report = set_aside_archived_queue(root, 1_700_000_000_000);
        assert_eq!(report.items.len(), 2, "{report:?}");
        assert_eq!(
            message_state(root, "keep-1").unwrap(),
            Some(MessageState::Cancelled)
        );
        assert_eq!(
            message_state(root, "old-1").unwrap(),
            Some(MessageState::Cancelled)
        );
        let kept = load_message(&root.join("cancelled/keep-1.json")).unwrap();
        assert_eq!(kept["cancel_reason"], "stranded-archived");
        let old = load_message(&root.join("cancelled/old-1.json")).unwrap();
        assert_eq!(old["cancel_reason"], "stranded-expired");
        assert!(report
            .items
            .iter()
            .all(|item| item.outcome.starts_with("stranded")));
    }

    #[test]
    fn enqueue_creates_a_private_queue_and_refuses_an_identifier_in_any_phase() {
        let queue = TestQueue::new();
        let root = &queue.0;
        assert_eq!(put(root, "a-1", true).unwrap(), "a-1");
        let mode = fs::metadata(root).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let item = load_message(&root.join("inbox/a-1.json")).unwrap();
        assert_eq!(item["id"], "a-1");
        assert_eq!(item["delivery_attempts"], 0);
        assert!(item["queued_at"].as_f64().is_some());
        assert_eq!(
            message_state(root, "a-1").unwrap(),
            Some(MessageState::Pending)
        );

        for (phase, state) in [
            (INFLIGHT, MessageState::Inflight),
            (PROCESSED, MessageState::Processed),
            (FAILED, MessageState::Failed),
        ] {
            let id = format!("in-{phase}");
            put(root, &id, false).unwrap();
            transition(
                &root.join(INBOX).join(format!("{id}.json")),
                &root.join(phase).join(format!("{id}.json")),
            )
            .unwrap();
            assert_eq!(message_state(root, &id).unwrap(), Some(state));
            for serialize in [true, false] {
                let error = put(root, &id, serialize).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::Duplicate, "{error}");
                assert_eq!(
                    error.to_string(),
                    format!("message id already exists: {id}")
                );
            }
        }
        assert_eq!(message_state(root, "never").unwrap(), None);
        assert_eq!(pending_identifiers(root).unwrap(), vec!["a-1"]);
    }

    #[test]
    fn invalid_identifiers_and_missing_queues_are_handled_without_writing() {
        let queue = TestQueue::new();
        for bad in ["", ".hidden", "a/b", "a b", &"x".repeat(MESSAGE_ID_MAX + 1)] {
            assert_eq!(
                validate_message_id(bad).unwrap_err().kind(),
                ErrorKind::Invalid
            );
        }
        validate_message_id(&"x".repeat(MESSAGE_ID_MAX)).unwrap();
        let generated = generated_message_id();
        validate_message_id(&generated).unwrap();
        assert_eq!(message_state(&queue.0, "a").unwrap(), None);
        for document in [
            json!({"text": ""}),
            json!({"id": "other", "text": "t"}),
            json!("t"),
        ] {
            let error =
                enqueue(&queue.0, Some("a"), true, &Blocking, |_| document.clone()).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Invalid, "{error}");
        }
        assert!(pending_identifiers(&queue.0).unwrap().is_empty());
        std::fs::remove_dir_all(&queue.0).unwrap();
        assert!(pending_identifiers(&queue.0).unwrap().is_empty());
        assert!(!withdraw(&queue.0, "a", &Blocking).unwrap());
        assert!(!queue.0.exists());
    }

    #[test]
    fn withdraw_removes_only_an_inbox_item_so_its_identifier_can_be_reused() {
        let queue = TestQueue::new();
        let root = &queue.0;
        put(root, "w", true).unwrap();
        assert!(withdraw(root, "w", &Blocking).unwrap());
        assert!(!withdraw(root, "w", &Blocking).unwrap());
        put(root, "w", true).unwrap();
        transition(&root.join("inbox/w.json"), &root.join("processed/w.json")).unwrap();
        assert!(!withdraw(root, "w", &Blocking).unwrap());
        assert_eq!(
            message_state(root, "w").unwrap(),
            Some(MessageState::Processed)
        );
    }

    /// Lets a child parked between fork and exec go on to exec (and exit) when dropped, so a
    /// failing assertion never leaves it holding a copy of the delivery lock's description. It
    /// owns the write end of the child's go pipe and closes it after the go.
    struct ReleaseChild(std::os::fd::OwnedFd);

    impl Drop for ReleaseChild {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd as _;
            // SAFETY: a plain write of one byte to a pipe this guard owns.
            unsafe {
                libc::write(self.0.as_raw_fd(), [1_u8].as_ptr().cast(), 1);
            }
        }
    }

    /// The pipe ends the spawning thread hands to the child (its ready pipe's write end and its
    /// go pipe's read end), closed in this process once the spawn has returned, however it
    /// returned: after a failed spawn the parent's read of the ready pipe then sees end-of-file
    /// at once instead of waiting for a write that will never come.
    struct ChildEnds([libc::c_int; 2]);

    impl Drop for ChildEnds {
        fn drop(&mut self) {
            // SAFETY: closing descriptors only this guard closes.
            unsafe {
                for descriptor in self.0 {
                    libc::close(descriptor);
                }
            }
        }
    }

    #[test]
    fn a_released_delivery_lock_is_free_at_once_while_a_forked_child_has_not_execd() {
        // #2604 / #2487: a flock belongs to the open file description, and a child forked by
        // any thread while the lock is held shares that description until its exec closes it.
        // A holder that releases only by closing its descriptor leaves the lock held for that
        // window, and a try without waiting right after the release finds it busy. The child
        // here parks in pre_exec on a pipe, so the window stays open for as long as the test
        // needs it, with no clock.
        use std::os::unix::process::CommandExt as _;
        let queue = TestQueue::new();
        let root = &queue.0;
        prepare(root).unwrap();
        let identity = directory_identity(root).unwrap();
        let held = lock_delivery(root, identity, &Blocking).unwrap();
        let mut ready = [0 as libc::c_int; 2];
        let mut go = [0 as libc::c_int; 2];
        // SAFETY: pipe(2) fills two descriptors this test owns.
        unsafe {
            assert_eq!(libc::pipe(ready.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(go.as_mut_ptr()), 0);
        }
        let (ready_read, ready_write, go_read, go_write) = (ready[0], ready[1], go[0], go[1]);
        // SAFETY: each descriptor was just made by pipe(2) and is owned here alone.
        let (ready_read, release) = unsafe {
            use std::os::fd::FromRawFd as _;
            (
                std::os::fd::OwnedFd::from_raw_fd(ready_read),
                ReleaseChild(std::os::fd::OwnedFd::from_raw_fd(go_write)),
            )
        };
        let spawner = std::thread::spawn(move || {
            let _child_ends = ChildEnds([ready_write, go_read]);
            let mut command = std::process::Command::new("true");
            // SAFETY: the closure makes only async-signal-safe calls (write and read on pipes)
            // and allocates nothing.
            unsafe {
                command.pre_exec(move || {
                    libc::write(ready_write, [1_u8].as_ptr().cast(), 1);
                    let mut byte = [0_u8; 1];
                    libc::read(go_read, byte.as_mut_ptr().cast(), 1);
                    Ok(())
                });
            }
            // spawn returns only once the child has exec'd, so this thread waits for the go.
            command.status()
        });
        let mut byte = [0_u8; 1];
        // SAFETY: a plain read of one byte from a pipe this test owns. If the spawn fails, the
        // spawning thread closes the write end and this read returns 0 (end-of-file).
        let readied = unsafe {
            use std::os::fd::AsRawFd as _;
            libc::read(ready_read.as_raw_fd(), byte.as_mut_ptr().cast(), 1)
        };
        assert_eq!(readied, 1, "the child reached pre_exec");
        // The child now holds copies of every descriptor, the delivery lock's included.
        drop(held);
        let retaken = lock_delivery(root, identity, &NoWait);
        let freed = retaken.is_ok();
        drop(retaken);
        drop(release);
        let status = spawner.join().unwrap().unwrap();
        assert!(status.success(), "{status}");
        assert!(
            freed,
            "the released delivery lock stayed held by a child between fork and exec"
        );
    }

    #[test]
    fn a_held_delivery_lock_blocks_a_serialized_enqueue_until_the_waiter_gives_up() {
        struct GiveUp;
        impl Waiter for GiveUp {
            fn cancelled(&self) -> bool {
                true
            }
            fn sleep(&self, _duration: std::time::Duration) {}
        }
        let queue = TestQueue::new();
        let root = &queue.0;
        prepare(root).unwrap();
        let _held = lock_delivery(root, directory_identity(root).unwrap(), &Blocking).unwrap();
        // flock is per open file description, so a second open in this process contends.
        let error = enqueue(root, Some("x"), true, &GiveUp, |id| plain_item(id, "t")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        assert!(enqueue(root, None, false, &GiveUp, |id| plain_item(id, "t")).is_ok());
        let error = withdraw(root, "x", &GiveUp).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }

    #[test]
    fn queue_order_is_by_queued_at_then_name_with_untimed_items_first() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let write = |name: &str, queued_at: Value| {
            atomic_json(
                &directories.inbox.join(format!("{name}.json")),
                &json!({"text": "t", "queued_at": queued_at}),
            )
            .unwrap();
        };
        write("c", json!(2.0));
        write("a", json!(3.0));
        write("b", json!(2.0));
        write("z", json!("text"));
        write("y", Value::Null);
        write("n", json!(-0.0));
        write("m", json!(0.0));
        let order: Vec<String> = inbox_in_queue_order(&directories.inbox)
            .unwrap()
            .iter()
            .map(|path| message_id_from_path(path).unwrap())
            .collect();
        assert_eq!(order, ["y", "z", "m", "n", "b", "c", "a"]);
    }

    #[test]
    fn the_second_lane_is_created_on_first_use_and_shares_the_identifier_space() {
        let queue = TestQueue::new();
        let root = &queue.0;
        put(root, "old", true).unwrap();
        let directories = QueueDirectories::new(root);
        assert!(
            !directories.uses_lanes(),
            "a v1 queue grows no lane directories"
        );
        let error = enqueue_into(
            root,
            Lane::Inbox,
            Some("x"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "not_after": 5}),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Invalid, "{error}");
        let error = enqueue_into(
            root,
            Lane::InboxV2,
            Some("x"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "not_after": "soon"}),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Invalid, "{error}");
        enqueue_into(
            root,
            Lane::InboxV2,
            Some("new"),
            false,
            &Blocking,
            |id| json!({"id": id, "text": "t", "queued_at": 0.5, "not_after": 9}),
        )
        .unwrap();
        assert!(directories.uses_lanes());
        let mode = fs::metadata(&directories.inbox_v2)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        assert_eq!(
            message_state(root, "new").unwrap(),
            Some(MessageState::Pending)
        );
        for (lane, id) in [(Lane::Inbox, "new"), (Lane::InboxV2, "old")] {
            let error = enqueue_into(root, lane, Some(id), false, &Blocking, |id| {
                plain_item(id, "t")
            })
            .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Duplicate);
        }
        assert_eq!(pending_identifiers(root).unwrap(), ["new", "old"]);
        let order: Vec<String> = pending_in_queue_order(&directories)
            .unwrap()
            .iter()
            .map(|path| message_id_from_path(path).unwrap())
            .collect();
        assert_eq!(order, ["new", "old"], "merged by queued_at across lanes");
        assert!(withdraw(root, "new", &Blocking).unwrap());
        assert_eq!(message_state(root, "new").unwrap(), None);
    }

    #[test]
    fn a_named_id_in_a_terminal_phase_is_never_reenqueued_and_cancel_resolves_phases() {
        // #2022 cancel-resurrection, named-id form: a re-send with an
        // explicit id whose record is already cancelled is refused, and
        // cancel on an id in several phases retires the pending copy
        // instead of refusing on the ambiguity.
        let queue = TestQueue::new();
        let root = &queue.0;
        let directories = prepare(root).unwrap();
        put(root, "named-1", true).unwrap();
        assert_eq!(
            cancel(root, "named-1", "delivered by hand").unwrap(),
            CancelOutcome::SetAside
        );
        assert_eq!(
            put(root, "named-1", true).unwrap_err().kind(),
            ErrorKind::Duplicate,
            "a cancelled named id is never re-enqueued"
        );
        // A resurrected pending copy beside the cancelled record: cancel
        // resolves it, keeping the terminal record.
        let pending = directories.inbox.join("named-1.json");
        fs::copy(directories.cancelled.join("named-1.json"), &pending).unwrap();
        assert_eq!(
            cancel(root, "named-1", "again").unwrap(),
            CancelOutcome::AlreadyCancelled
        );
        assert!(!pending.exists(), "the pending copy was retired");
        assert!(directories.cancelled.join("named-1.json").exists());
        // Cancelled (via set_aside, tombstone consumed) plus a revived
        // pending copy: cancel keeps the terminal record and retires it.
        put(root, "named-2", true).unwrap();
        let claimed = directories.inbox.join("named-2.json");
        let document = load_message(&claimed).unwrap();
        set_aside(root, &directories, &claimed, document, "cancelled", "x").unwrap();
        let revived = directories.inbox.join("named-2.json");
        fs::copy(directories.cancelled.join("named-2.json"), &revived).unwrap();
        assert_eq!(
            cancel(root, "named-2", "again").unwrap(),
            CancelOutcome::AlreadyCancelled
        );
        assert!(!revived.exists());
    }

    #[test]
    fn a_tombstone_or_a_passed_deadline_sets_an_item_aside_untyped() {
        let queue = TestQueue::new();
        let root = &queue.0;
        let directories = prepare(root).unwrap();
        enqueue_into(
            root,
            Lane::InboxV2,
            Some("late"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "not_after": 1_000}),
        )
        .unwrap();
        put(root, "kept", true).unwrap();
        let item = |id: &str, lane: &Path| load_message(&lane.join(format!("{id}.json"))).unwrap();
        assert_eq!(
            set_aside_reason(
                &directories,
                "late",
                &item("late", &directories.inbox_v2),
                999
            ),
            None
        );
        enqueue_into(
            root,
            Lane::InboxV2,
            Some("open"),
            false,
            &Blocking,
            |id| json!({"id": id, "text": "t", "not_after": null}),
        )
        .unwrap();
        assert_eq!(
            set_aside_reason(
                &directories,
                "open",
                &item("open", &directories.inbox_v2),
                u64::MAX
            ),
            None,
            "a null not_after is no deadline"
        );
        let (reason, detail) = set_aside_reason(
            &directories,
            "late",
            &item("late", &directories.inbox_v2),
            1_000,
        )
        .unwrap();
        assert_eq!(reason, "expired");
        assert!(detail.contains("1000"), "{detail}");

        // While a drain holds the queue the tombstone is all cancel can write.
        let held = lock_delivery(root, directory_identity(root).unwrap(), &Blocking).unwrap();
        assert_eq!(
            cancel(root, "kept", "superseded").unwrap(),
            CancelOutcome::Pending
        );
        assert_eq!(
            cancel(root, "kept", "again").unwrap(),
            CancelOutcome::Pending
        );
        drop(held);
        assert_eq!(
            set_aside_reason(&directories, "kept", &item("kept", &directories.inbox), 0),
            Some(("cancelled", "superseded".to_owned()))
        );
        let path = directories.inbox.join("kept.json");
        let document = item("kept", &directories.inbox);
        assert_eq!(
            set_aside(
                root,
                &directories,
                &path,
                document,
                "cancelled",
                "superseded"
            )
            .unwrap(),
            "kept"
        );
        assert_eq!(
            message_state(root, "kept").unwrap(),
            Some(MessageState::Cancelled)
        );
        let moved = load_message(&directories.cancelled.join("kept.json")).unwrap();
        assert_eq!(moved["delivery_state"], "cancelled");
        assert_eq!(moved["cancel_reason"], "cancelled");
        assert_eq!(
            cancel(root, "kept", "x").unwrap(),
            CancelOutcome::AlreadyCancelled
        );
        // A copy already in cancelled/ (retired by hand, no tombstone:
        // #2022) sets a same-id pending item aside too.
        assert_eq!(
            set_aside_reason(
                &directories,
                "kept",
                &item("kept", &directories.cancelled),
                0
            ),
            Some(("cancelled", "already retired".to_owned()))
        );
        assert_eq!(
            put(root, "kept", true).unwrap_err().kind(),
            ErrorKind::Duplicate
        );

        assert_eq!(
            cancel(root, "future", "retract").unwrap(),
            CancelOutcome::Unknown
        );
        // A later item under that identifier is set aside by the waiting tombstone.
        assert!(directories.cancel.join("future.json").exists());
        // With no drain holding the queue, a waiting item is set aside at once and its
        // tombstone is consumed.
        put(root, "now", true).unwrap();
        assert_eq!(
            cancel(root, "now", "lifted").unwrap(),
            CancelOutcome::SetAside
        );
        assert_eq!(
            message_state(root, "now").unwrap(),
            Some(MessageState::Cancelled)
        );
        assert!(!directories.cancel.join("now.json").exists());
        put(root, "done", true).unwrap();
        transition(
            &directories.inbox.join("done.json"),
            &directories.processed.join("done.json"),
        )
        .unwrap();
        assert_eq!(cancel(root, "done", "x").unwrap(), CancelOutcome::TooLate);
        assert!(!directories.cancel.join("done.json").exists());
    }

    #[test]
    fn a_supersede_key_replaces_only_pending_items_with_the_same_key() {
        let queue = TestQueue::new();
        let root = &queue.0;
        let directories = prepare(root).unwrap();
        let keyed = |id: &str, queued_at: f64, extra: Value| {
            let mut document = json!({
                "id": id, "text": "t", "queued_at": queued_at, "delivery_attempts": 0,
                "supersede_key": "notice:lane-a",
            });
            document
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().cloned().unwrap_or_default());
            enqueue_into_outcome(root, Lane::InboxV2, Some(id), true, &Blocking, move |_| {
                document
            })
            .unwrap()
        };
        // Settled history and a composer-owned copy with the same key, one plain pending
        // copy, and an unkeyed neighbour. Setup enqueues go settled-first: each keyed
        // enqueue supersedes plain pending copies, so order builds the intended set.
        keyed("inflight-keyed", 101.0, json!({}));
        transition(
            &directories.inbox_v2.join("inflight-keyed.json"),
            &directories.inflight.join("inflight-keyed.json"),
        )
        .unwrap();
        keyed("done-keyed", 102.0, json!({}));
        transition(
            &directories.inbox_v2.join("done-keyed.json"),
            &directories.processed.join("done-keyed.json"),
        )
        .unwrap();
        keyed("stranded-keyed", 103.0, json!({"stranded_at": 103.5}));
        enqueue_into(
            root,
            Lane::Inbox,
            Some("unkeyed"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "queued_at": 150.0, "delivery_attempts": 0}),
        )
        .unwrap();
        keyed("first", 100.0, json!({}));

        let outcome = keyed("newest", 200.0, json!({}));
        assert_eq!(outcome.id, "newest");
        assert_eq!(
            outcome.superseded,
            vec!["first"],
            "only the plain pending copy"
        );
        assert_eq!(
            message_state(root, "first").unwrap(),
            Some(MessageState::Cancelled)
        );
        let replaced = load_message(&directories.cancelled.join("first.json")).unwrap();
        assert_eq!(replaced["cancel_reason"], "superseded");
        assert_eq!(replaced["superseded_by"], "newest");
        assert_eq!(replaced["cancel_detail"], "superseded by newest");
        // Delivered history and composer-owned items are never touched.
        assert_eq!(
            message_state(root, "done-keyed").unwrap(),
            Some(MessageState::Processed)
        );
        assert_eq!(
            message_state(root, "inflight-keyed").unwrap(),
            Some(MessageState::Inflight)
        );
        assert_eq!(
            message_state(root, "stranded-keyed").unwrap(),
            Some(MessageState::Pending)
        );
        assert_eq!(
            message_state(root, "unkeyed").unwrap(),
            Some(MessageState::Pending)
        );
        // The replacement keeps its own fresh position: last by queued_at.
        let order: Vec<String> = pending_in_queue_order(&directories)
            .unwrap()
            .iter()
            .map(|path| message_id_from_path(path).unwrap())
            .collect();
        assert_eq!(
            order.last().map(String::as_str),
            Some("newest"),
            "{order:?}"
        );
        assert!(!order.contains(&"first".to_owned()), "{order:?}");

        // A key without the serializing lock, or of the wrong shape, writes nothing.
        let error = enqueue_into_outcome(
            root,
            Lane::InboxV2,
            Some("loose"),
            false,
            &Blocking,
            |id| json!({"id": id, "text": "t", "supersede_key": "notice:lane-a"}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("serialized"), "{error}");
        assert_eq!(message_state(root, "loose").unwrap(), None);
        let error = enqueue_into_outcome(
            root,
            Lane::InboxV2,
            Some("bad-key"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "supersede_key": "with\nnewline"}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("supersede key"), "{error}");
        assert_eq!(message_state(root, "bad-key").unwrap(), None);
        // An entry whose key field is not a string never matches and is left alone.
        enqueue_into(
            root,
            Lane::Inbox,
            Some("odd"),
            true,
            &Blocking,
            |id| json!({"id": id, "text": "t", "supersede_key": 7}),
        )
        .unwrap_err();
        assert_eq!(message_state(root, "odd").unwrap(), None);
    }

    #[test]
    fn recovery_quarantines_every_inflight_item_as_possibly_submitted() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        put(&queue.0, "r", true).unwrap();
        transition(
            &directories.inbox.join("r.json"),
            &directories.inflight.join("r.json"),
        )
        .unwrap();
        assert_eq!(recover_inflight(&directories).unwrap(), vec!["r"]);
        assert_eq!(
            message_state(&queue.0, "r").unwrap(),
            Some(MessageState::Failed)
        );
        let sidecar = read_json(&directories.failed.join("r.json.error")).unwrap();
        assert_eq!(sidecar["outcome"], "possibly_submitted");
        assert_eq!(sidecar["artifact"], "r.json");
        let error = transition(
            &directories.failed.join("r.json"),
            &directories.failed.join("r.json"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Duplicate);
    }

    #[test]
    fn recovery_repends_tracked_items_that_were_never_typed() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        // A tracked item from inbox.v2 whose paste never started goes back.
        enqueue_into(
            &queue.0,
            Lane::InboxV2,
            Some("never"),
            true,
            &Blocking,
            |id| plain_item(id, "text"),
        )
        .unwrap();
        let path = directories.inbox_v2.join("never.json");
        let mut document = load_message(&path).unwrap();
        document.insert("possibly_submitted".to_owned(), json!(true));
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("inflight_from".to_owned(), json!("inbox.v2"));
        atomic_json(&path, &Value::Object(document)).unwrap();
        transition(&path, &directories.inflight.join("never.json")).unwrap();
        // A tracked item whose paste started stays quarantined.
        put(&queue.0, "pasted", true).unwrap();
        let path = directories.inbox.join("pasted.json");
        let mut document = load_message(&path).unwrap();
        document.insert("possibly_submitted".to_owned(), json!(true));
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("inflight_from".to_owned(), json!("inbox"));
        document.insert("paste_started_at".to_owned(), json!(1.0));
        atomic_json(&path, &Value::Object(document)).unwrap();
        transition(&path, &directories.inflight.join("pasted.json")).unwrap();

        assert_eq!(recover_inflight(&directories).unwrap(), vec!["pasted"]);
        assert_eq!(
            message_state(&queue.0, "never").unwrap(),
            Some(MessageState::Pending)
        );
        let back = load_message(&directories.inbox_v2.join("never.json")).unwrap();
        assert!(back.get("possibly_submitted").is_none(), "{back:?}");
        assert!(back.get("paste_tracking").is_none(), "{back:?}");
        assert_eq!(
            message_state(&queue.0, "pasted").unwrap(),
            Some(MessageState::Failed)
        );
    }

    #[test]
    fn a_fresh_claim_is_left_for_its_owner_and_a_stale_one_recovers() {
        // #1480: a drain claims an item (inflight + fresh delivery_claimed_at)
        // then releases the queue lock to type. A concurrent drain's recovery
        // must leave that live claim alone — never lost, never typed twice —
        // while a stale claim (its drainer died between claim and type)
        // recovers exactly as before: never-typed back to pending, pasted to
        // failed as possibly_submitted.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let claim = |id: &str, claimed_at: f64, pasted: bool| {
            put(&queue.0, id, true).unwrap();
            let path = directories.inbox.join(format!("{id}.json"));
            let mut document = load_message(&path).unwrap();
            document.insert("possibly_submitted".to_owned(), json!(true));
            document.insert("paste_tracking".to_owned(), json!(true));
            document.insert("inflight_from".to_owned(), json!("inbox"));
            document.insert("inflight_at".to_owned(), json!(claimed_at));
            document.insert("delivery_claimed_at".to_owned(), json!(claimed_at));
            if pasted {
                document.insert("paste_started_at".to_owned(), json!(claimed_at));
            }
            atomic_json(&path, &Value::Object(document)).unwrap();
            transition(&path, &directories.inflight.join(format!("{id}.json"))).unwrap();
        };
        let now = unix_seconds();
        claim("fresh", now, false);
        // The live owner holds the fresh item's claim lock; stale claims have none.
        let _fresh_owner = take_claim_lock(
            &directories,
            directories.inflight.join("fresh.json").file_name().unwrap(),
        )
        .unwrap()
        .expect("the fresh claim lock is free to take for its owner");
        claim("stale-new", now - 3600.0, false);
        claim("stale-pasted", now - 3600.0, true);
        assert_eq!(
            recover_inflight(&directories).unwrap(),
            vec!["stale-pasted"]
        );
        assert_eq!(
            message_state(&queue.0, "fresh").unwrap(),
            Some(MessageState::Inflight)
        );
        assert_eq!(
            message_state(&queue.0, "stale-new").unwrap(),
            Some(MessageState::Pending)
        );
        assert_eq!(
            message_state(&queue.0, "stale-pasted").unwrap(),
            Some(MessageState::Failed)
        );
        // The fresh claim is still its owner's to finish: once its owner is
        // gone (claim lock released) it recovers as never-typed, not as
        // possibly submitted.
        drop(_fresh_owner);
        assert_eq!(
            recover_inflight(&directories).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            message_state(&queue.0, "fresh").unwrap(),
            Some(MessageState::Pending)
        );
    }

    #[test]
    fn stranded_recovery_repends_items_whose_paste_started() {
        // #884 item 4 (D): an item a drainer may have typed goes back to
        // pending as stranded — its paste may still be in the composer for
        // the next drain to flush with Enter — never straight to failed/.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        put(&queue.0, "pasted", true).unwrap();
        let path = directories.inbox.join("pasted.json");
        let mut document = load_message(&path).unwrap();
        document.insert("possibly_submitted".to_owned(), json!(true));
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("inflight_from".to_owned(), json!("inbox"));
        document.insert("paste_started_at".to_owned(), json!(123.0));
        atomic_json(&path, &Value::Object(document)).unwrap();
        transition(&path, &directories.inflight.join("pasted.json")).unwrap();
        // An untracked item is left for the ordinary quarantine.
        put(&queue.0, "legacy", true).unwrap();
        transition(
            &directories.inbox.join("legacy.json"),
            &directories.inflight.join("legacy.json"),
        )
        .unwrap();

        assert_eq!(
            repend_stranded_inflight(&directories).unwrap(),
            vec!["pasted"]
        );
        assert_eq!(
            message_state(&queue.0, "pasted").unwrap(),
            Some(MessageState::Pending)
        );
        let back = load_message(&directories.inbox.join("pasted.json")).unwrap();
        assert_eq!(back["stranded_at"], json!(123.0), "{back:?}");
        assert!(back.get("paste_started_at").is_none(), "{back:?}");
        assert!(back.get("possibly_submitted").is_none(), "{back:?}");
        assert_eq!(recover_inflight(&directories).unwrap(), vec!["legacy"]);
    }

    #[test]
    fn a_typed_raw_slash_cancellation_files_possibly_submitted_not_untyped() {
        // #2838: `set_aside` deletes the typing stamps, so a cancelled
        // bare slash command typing may have reached must not go through
        // it, inflight or pending; an untyped one still sets aside.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let raw = |id: &str, typed: bool| {
            put(&queue.0, id, true).unwrap();
            let path = directories.inbox.join(format!("{id}.json"));
            let mut document = load_message(&path).unwrap();
            document.insert("text".to_owned(), json!("/compact"));
            document.insert(
                "raw_slash".to_owned(),
                json!({"sender": "lead", "proof": "manager", "sender_token": "g"}),
            );
            if typed {
                document.insert("possibly_submitted".to_owned(), json!(true));
                document.insert("paste_tracking".to_owned(), json!(true));
                document.insert("inflight_from".to_owned(), json!("inbox"));
                document.insert("paste_started_at".to_owned(), json!(123.0));
            }
            atomic_json(&path, &Value::Object(document)).unwrap();
            path
        };
        let path = raw("typed", true);
        transition(&path, &directories.inflight.join("typed.json")).unwrap();
        assert_eq!(
            cancel(&queue.0, "typed", "retract").unwrap(),
            CancelOutcome::Inflight
        );
        raw("stranded", true);
        // Pending and typed: cancel writes the tombstone and sets nothing aside.
        assert_eq!(
            cancel(&queue.0, "stranded", "retract").unwrap(),
            CancelOutcome::Pending
        );
        assert_eq!(
            message_state(&queue.0, "stranded").unwrap(),
            Some(MessageState::Pending)
        );
        raw("untyped", false);
        assert_eq!(
            cancel(&queue.0, "untyped", "retract").unwrap(),
            CancelOutcome::SetAside
        );

        assert_eq!(recover_inflight(&directories).unwrap(), vec!["typed"]);
        assert_eq!(
            message_state(&queue.0, "typed").unwrap(),
            Some(MessageState::Failed)
        );
        let filed = load_message(&directories.failed.join("typed.json")).unwrap();
        assert_eq!(filed["possibly_submitted"], json!(true), "{filed:?}");
        assert_eq!(filed["typing_began"], json!(true), "{filed:?}");
        assert!(filed.get("cancel_reason").is_none(), "{filed:?}");
        let sidecar = read_json(&directories.failed.join("typed.json.error")).unwrap();
        assert_eq!(sidecar["outcome"], "possibly_submitted");
        assert!(!directories.cancel.join("typed.json").exists());
        assert_eq!(
            message_state(&queue.0, "untyped").unwrap(),
            Some(MessageState::Cancelled)
        );
    }

    #[test]
    fn recovery_quarantines_a_cancelled_inflight_item_earlier_stamps_make_ambiguous() {
        // #1312 headless-cancel-queue: the current barrier alone is
        // not proof an item was never delivered. A stranded paste
        // claimed again, a confirmed write, and a headless harness's
        // queued stamp all contradict it. `typed_as` is recorded with
        // the barrier before the first input, and a pre-typing refusal
        // disproves a stale paste stamp, so those two still set aside.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let tracked = json!({"possibly_submitted": true, "paste_tracking": true,
                             "inflight_from": "inbox"});
        for (id, extra) in [
            (
                "stranded-again",
                json!({"stranded_at": 123.0, "typed_as": "hello"}),
            ),
            ("confirmed", json!({"paste_written_at": 123.0})),
            ("harness-queued", json!({"harness_queued_at": 123.0})),
            ("typed-as-only", json!({"typed_as": "hello"})),
            (
                "refused",
                json!({"paste_started_at": 123.0,
                       "delivery_error": "composer blocked; nothing was typed"}),
            ),
            ("retired-copy", json!({"paste_started_at": 123.0})),
        ] {
            put(&queue.0, id, true).unwrap();
            let path = directories.inbox.join(format!("{id}.json"));
            let mut document = load_message(&path).unwrap();
            document.extend(tracked.as_object().unwrap().clone());
            document.extend(extra.as_object().unwrap().clone());
            atomic_json(&path, &Value::Object(document)).unwrap();
            transition(&path, &directories.inflight.join(format!("{id}.json"))).unwrap();
        }
        // A copy already cancelled stays authoritative, however
        // ambiguous the inflight copy is.
        prepare_lane(&queue.0, &directories.cancelled).unwrap();
        atomic_json(
            &directories.cancelled.join("retired-copy.json"),
            &json!({"id": "retired-copy", "text": "hello",
                    "cancel_reason": "cancelled", "cancel_detail": "by hand"}),
        )
        .unwrap();
        for id in [
            "stranded-again",
            "confirmed",
            "harness-queued",
            "typed-as-only",
            "refused",
        ] {
            assert_eq!(
                cancel(&queue.0, id, "retract").unwrap(),
                CancelOutcome::Inflight,
                "{id}"
            );
        }
        assert_eq!(
            cancel(&queue.0, "retired-copy", "retract").unwrap(),
            CancelOutcome::AlreadyCancelled
        );

        assert_eq!(
            recover_inflight(&directories).unwrap(),
            vec!["confirmed", "harness-queued", "stranded-again"]
        );
        for id in ["confirmed", "harness-queued", "stranded-again"] {
            assert_eq!(
                message_state(&queue.0, id).unwrap(),
                Some(MessageState::Failed),
                "{id}"
            );
            let filed = load_message(&directories.failed.join(format!("{id}.json"))).unwrap();
            assert_eq!(filed["possibly_submitted"], json!(true), "{id}: {filed:?}");
            assert!(filed.get("cancel_reason").is_none(), "{id}: {filed:?}");
            let sidecar = read_json(&directories.failed.join(format!("{id}.json.error"))).unwrap();
            assert_eq!(sidecar["outcome"], "possibly_submitted", "{id}: {sidecar}");
            assert!(
                !directories.cancel.join(format!("{id}.json")).exists(),
                "{id}"
            );
        }
        for id in ["typed-as-only", "refused", "retired-copy"] {
            assert_eq!(
                message_state(&queue.0, id).unwrap(),
                Some(MessageState::Cancelled),
                "{id}"
            );
        }
        let retired = load_message(&directories.cancelled.join("retired-copy.json")).unwrap();
        assert_eq!(retired["cancel_detail"], "by hand", "{retired:?}");
    }

    #[test]
    fn archive_quarantines_a_typed_raw_slash_and_every_inflight_typing_stamp() {
        // #2838: the archive sweep set a pending slash command typing
        // may have reached aside stranded-archived/-expired, deleting
        // its flag and stamps and raising it "not delivered"; inflight
        // it read only part of the stamps. Both take the shared
        // predicate and filing now, stamps kept.
        let queue = TestQueue::new();
        let root = &queue.0;
        let directories = prepare(root).unwrap();
        let put_document = |id: &str, extra: Value| {
            put(root, id, true).unwrap();
            let path = directories.inbox.join(format!("{id}.json"));
            let mut document = load_message(&path).unwrap();
            document.extend(extra.as_object().unwrap().clone());
            atomic_json(&path, &Value::Object(document)).unwrap();
            path
        };
        let raw = json!({"sender": "lead", "proof": "manager", "sender_token": "g"});
        // Pending: flag-only and expired, stamped, and an untyped control.
        put_document(
            "raw-flag",
            json!({"text": "/compact", "raw_slash": raw,
                   "possibly_submitted": true, NOT_AFTER: 1}),
        );
        put_document(
            "raw-stamped",
            json!({"text": "/compact", "raw_slash": raw, "paste_started_at": 123.0}),
        );
        put_document("raw-untyped", json!({"text": "/compact", "raw_slash": raw}));
        // Inflight: every typing mark the old partial list missed, alone.
        let missed = [
            ("inflight-typing-began", "typing_began", json!(true)),
            ("inflight-paste-written", "paste_written_at", json!(1.0)),
            ("inflight-key-sent", "key_sent_at", json!(1.0)),
            ("inflight-prompt-written", "prompt_written_at", json!(1.0)),
            ("inflight-second-enter", "second_enter_at", json!(1.0)),
            ("inflight-paste-label", "paste_label", json!("[Pasted]")),
        ];
        for (id, key, value) in &missed {
            let path = put_document(id, json!({*key: value}));
            transition(&path, &directories.inflight.join(format!("{id}.json"))).unwrap();
        }

        let report = set_aside_archived_queue(root, 1_700_000_000_000);
        let outcome = |id: &str| {
            report
                .items
                .iter()
                .find(|item| item.id == id)
                .unwrap_or_else(|| panic!("{id} not raised: {report:?}"))
                .outcome
                .as_str()
        };
        let mut quarantined = vec![
            ("raw-flag", "possibly_submitted", json!(true)),
            ("raw-stamped", "paste_started_at", json!(123.0)),
        ];
        quarantined.extend(missed.iter().cloned());
        for (id, key, value) in quarantined {
            assert_eq!(outcome(id), "possibly_submitted", "{id}");
            assert_eq!(
                message_state(root, id).unwrap(),
                Some(MessageState::Failed),
                "{id}"
            );
            let filed = load_message(&directories.failed.join(format!("{id}.json"))).unwrap();
            assert_eq!(filed[key], value, "{id}: {filed:?}");
            assert_eq!(filed["possibly_submitted"], json!(true), "{id}: {filed:?}");
            assert!(filed.get("cancel_reason").is_none(), "{id}: {filed:?}");
            let sidecar = read_json(&directories.failed.join(format!("{id}.json.error"))).unwrap();
            assert_eq!(sidecar["outcome"], "possibly_submitted", "{id}: {sidecar}");
        }
        assert_eq!(outcome("raw-untyped"), "stranded-archived");
        assert_eq!(
            message_state(root, "raw-untyped").unwrap(),
            Some(MessageState::Cancelled)
        );
    }

    #[test]
    fn delivery_order_is_exactly_one_of_two_shapes_and_enqueue_refuses_the_rest() {
        let document = |order: Value| {
            json!({"id": "teach-1", "text": "teaching", DELIVERY_ORDER: order})
                .as_object()
                .unwrap()
                .clone()
        };
        assert_eq!(
            delivery_order(&document(json!({"kind": "barrier", "sequence": 0}))),
            Some(Ok(DeliveryOrder::Barrier { sequence: 0 }))
        );
        assert_eq!(
            delivery_order(&document(json!({"kind": "after", "id": "brief-1"}))),
            Some(Ok(DeliveryOrder::After {
                id: "brief-1".to_owned()
            }))
        );
        // The serde spelling is the contract's, so the other edition can
        // write the same bytes by hand.
        assert_eq!(
            serde_json::to_value(DeliveryOrder::Barrier { sequence: 1 }).unwrap(),
            json!({"kind": "barrier", "sequence": 1})
        );
        assert_eq!(
            delivery_order(json!({"id": "x", "text": "t"}).as_object().unwrap()),
            None,
            "absent is absent"
        );
        for bad in [
            json!(null),
            json!("barrier"),
            json!({"kind": "first"}),
            json!({"sequence": 0}),
            json!({"kind": "barrier"}),
            json!({"kind": "barrier", "sequence": 0, "id": "x"}),
            json!({"kind": "barrier", "sequence": 0.5}),
            json!({"kind": "barrier", "sequence": -1}),
            json!({"kind": "barrier", "sequence": 4294967296_u64}),
            json!({"kind": "after"}),
            json!({"kind": "after", "id": "a/b"}),
            json!({"kind": "after", "id": ""}),
            json!({"kind": "after", "id": 7}),
            json!({"kind": "after", "id": "brief-1", "sequence": 0}),
            json!({"kind": "after", "id": "teach-1"}),
        ] {
            assert!(
                matches!(delivery_order(&document(bad.clone())), Some(Err(_))),
                "{bad} must be malformed, never absent"
            );
        }
        let queue = TestQueue::new();
        let refused = enqueue(&queue.0, Some("bad-1"), true, &Blocking, |id| {
            let mut item = plain_item(id, "teaching");
            item[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": "0"});
            item
        });
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(message_state(&queue.0, "bad-1").unwrap(), None);
        enqueue(&queue.0, Some("teach-1"), true, &Blocking, |id| {
            let mut item = plain_item(id, "teaching");
            item[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": 0});
            item
        })
        .unwrap();
        let stored = load_message(&queue.0.join("inbox/teach-1.json")).unwrap();
        assert_eq!(
            delivery_order(&stored),
            Some(Ok(DeliveryOrder::Barrier { sequence: 0 }))
        );
        // The file name is the identity a dependency names.
        assert!(matches!(
            delivery_order_for(
                json!({"id": "other", "text": "t",
                       DELIVERY_ORDER: {"kind": "after", "id": "teach-1"}})
                .as_object()
                .unwrap(),
                "teach-1"
            ),
            Some(Err(_))
        ));
        // The crate holds the lane rule itself, not only its callers.
        for (lane, extra) in [
            (Lane::InboxV2, json!({})),
            (Lane::Inbox, json!({"supersede_key": "k"})),
            (
                Lane::Inbox,
                json!({"raw_slash": {"sender": "a", "proof": "owner-console"}}),
            ),
        ] {
            let refused = enqueue_into(&queue.0, lane, Some("v2-1"), true, &Blocking, |id| {
                let mut item = plain_item(id, "teaching");
                item[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": 0});
                item.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                item
            });
            assert!(refused.is_err(), "{lane:?} {extra}: {refused:?}");
        }
    }

    #[test]
    fn a_failed_barrier_holds_until_a_cancel_releases_the_filing() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let mut item = plain_item("teach-1", "teaching");
        item[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": 0});
        item["possibly_submitted"] = json!(true);
        item["delivery_error"] = json!("out_of_attempts: it will not be retried");
        atomic_json(&directories.failed.join("teach-1.json"), &item).unwrap();
        // An ordinary failure beside it holds nothing.
        atomic_json(
            &directories.failed.join("goal-1.json"),
            &plain_item("goal-1", "/goal finish it"),
        )
        .unwrap();
        let holding = holding_failed_barriers(&directories);
        assert_eq!(holding.len(), 1);
        assert_eq!(holding[0].id, "teach-1");
        assert_eq!(
            cancel(&queue.0, "goal-1", "no").unwrap(),
            CancelOutcome::TooLate
        );
        assert_eq!(
            cancel(&queue.0, "teach-1", "operator said go").unwrap(),
            CancelOutcome::SetAside
        );
        assert!(holding_failed_barriers(&directories).is_empty());
        let filed = load_message(&directories.failed.join("teach-1.json")).unwrap();
        assert_eq!(filed["possibly_submitted"], json!(true), "{filed:?}");
        assert!(filed.contains_key(DELIVERY_ORDER_RELEASED_AT), "{filed:?}");
        assert!(!directories.cancel.join("teach-1.json").exists());
    }

    fn barrier_item(id: &str) -> Value {
        let mut item = plain_item(id, "teaching");
        item[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": 0});
        item["possibly_submitted"] = json!(true);
        item["delivery_error"] = json!("out_of_attempts: it will not be retried");
        item
    }

    #[test]
    fn a_cancel_releases_a_holding_barrier_beside_any_other_copy() {
        // Older queues may already hold the shapes a duplicated
        // resend left. A processed copy doesn't make the escape too
        // late, and a live copy keeps the tombstone that stops it
        // while the filing still takes the release.
        for label in ["processed-archive", "processed-failed", "inflight-archive"] {
            let queue = TestQueue::new();
            let directories = prepare(&queue.0).unwrap();
            let mut older = plain_item("older", "carried work");
            older["queued_at"] = json!(1.0);
            atomic_json(&directories.inbox.join("older.json"), &older).unwrap();
            let archive = queue.0.join("failed-archive-2026-12-16");
            fs::create_dir_all(&archive).unwrap();
            fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
            let filing = if label == "processed-failed" {
                directories.failed.join("teach-1.json")
            } else {
                archive.join("teach-1.json")
            };
            atomic_json(&filing, &barrier_item("teach-1")).unwrap();
            if label.starts_with("processed") {
                atomic_json(
                    &directories.processed.join("teach-1.json"),
                    &barrier_item("teach-1"),
                )
                .unwrap();
            } else {
                let mut inflight = barrier_item("teach-1");
                inflight["paste_tracking"] = json!(true);
                inflight
                    .as_object_mut()
                    .unwrap()
                    .remove("possibly_submitted");
                atomic_json(&directories.inflight.join("teach-1.json"), &inflight).unwrap();
            }
            let outcome = cancel(&queue.0, "teach-1", "operator said go").unwrap();
            assert_eq!(
                outcome,
                if label == "inflight-archive" {
                    CancelOutcome::Inflight
                } else {
                    CancelOutcome::SetAside
                },
                "{label}"
            );
            let filed = load_message(&filing).unwrap();
            assert!(
                filed[DELIVERY_ORDER_RELEASED_AT].is_number(),
                "{label}: {filed:?}"
            );
            assert_eq!(
                directories.cancel.join("teach-1.json").exists(),
                label == "inflight-archive",
                "{label}: only a live copy keeps its tombstone"
            );
            let older = load_message(&directories.inbox.join("older.json")).unwrap();
            assert!(
                older[DELIVERY_ORDER_HELD_AT].is_number(),
                "{label}: {older:?}"
            );
            assert!(holding_failed_barriers(&directories).is_empty(), "{label}");
        }

        // A released filing beside a processed copy holds nothing.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let mut item = barrier_item("teach-1");
        item[DELIVERY_ORDER_RELEASED_AT] = json!(1.0);
        atomic_json(&directories.failed.join("teach-1.json"), &item).unwrap();
        atomic_json(
            &directories.processed.join("teach-1.json"),
            &barrier_item("teach-1"),
        )
        .unwrap();
        assert_eq!(
            cancel(&queue.0, "teach-1", "again").unwrap(),
            CancelOutcome::TooLate
        );
    }

    #[test]
    fn a_contended_cancel_records_the_hold_when_its_tombstone_settles() {
        // The tombstone ends the gate hold before any drainer could
        // stamp the backlog, so settling it stamps the work queued by
        // then — and only that work.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let mut older = plain_item("older", "carried work");
        older["queued_at"] = json!(1.0);
        atomic_json(&directories.inbox.join("older.json"), &older).unwrap();
        let mut later = plain_item("later", "later work");
        later["queued_at"] = json!(unix_seconds() + 3600.0);
        atomic_json(&directories.inbox.join("later.json"), &later).unwrap();
        atomic_json(
            &directories.failed.join("teach-1.json"),
            &barrier_item("teach-1"),
        )
        .unwrap();
        let held =
            lock_delivery(&queue.0, directory_identity(&queue.0).unwrap(), &Blocking).unwrap();
        assert_eq!(
            cancel(&queue.0, "teach-1", "operator said go").unwrap(),
            CancelOutcome::Pending
        );
        assert!(directories.cancel.join("teach-1.json").exists());
        drop(held);
        assert_eq!(
            settle_cancelled_failed_barriers(&directories).unwrap(),
            ["teach-1"]
        );
        let older = load_message(&directories.inbox.join("older.json")).unwrap();
        assert!(older[DELIVERY_ORDER_HELD_AT].is_number(), "{older:?}");
        let later = load_message(&directories.inbox.join("later.json")).unwrap();
        assert!(!later.contains_key(DELIVERY_ORDER_HELD_AT), "{later:?}");
        assert!(!directories.cancel.join("teach-1.json").exists());

        // Recovery sets a never-typed inflight copy aside and consumes
        // its tombstone, so it records the failed barrier's release
        // first rather than letting the barrier hold again.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let mut older = plain_item("older", "carried work");
        older["queued_at"] = json!(1.0);
        atomic_json(&directories.inbox.join("older.json"), &older).unwrap();
        atomic_json(
            &directories.failed.join("teach-1.json"),
            &barrier_item("teach-1"),
        )
        .unwrap();
        let mut inflight = barrier_item("teach-1");
        inflight["paste_tracking"] = json!(true);
        inflight
            .as_object_mut()
            .unwrap()
            .remove("possibly_submitted");
        atomic_json(&directories.inflight.join("teach-1.json"), &inflight).unwrap();
        let held =
            lock_delivery(&queue.0, directory_identity(&queue.0).unwrap(), &Blocking).unwrap();
        assert_eq!(
            cancel(&queue.0, "teach-1", "operator said go").unwrap(),
            CancelOutcome::Inflight
        );
        drop(held);
        recover_inflight(&directories).unwrap();
        assert!(directories.cancelled.join("teach-1.json").exists());
        let filed = load_message(&directories.failed.join("teach-1.json")).unwrap();
        assert!(filed[DELIVERY_ORDER_RELEASED_AT].is_number(), "{filed:?}");
        assert!(holding_failed_barriers(&directories).is_empty());
        let older = load_message(&directories.inbox.join("older.json")).unwrap();
        assert!(older[DELIVERY_ORDER_HELD_AT].is_number(), "{older:?}");
    }

    #[test]
    fn a_spent_tombstone_sweeps_and_a_waiting_one_stays() {
        // The table both the carry and every drain lean on. Asserting
        // the exact swept list is what keeps a future simplification
        // from widening it: a failed barrier's tombstone is the
        // operator's only release record, a cancelled copy beside
        // the filing included, and an unknown id's sets a later
        // arrival aside too.
        let queue = TestQueue::new();
        let root = &queue.0;
        let directories = prepare(root).unwrap();
        for lane in [
            &directories.inbox_v2,
            &directories.cancel,
            &directories.cancelled,
        ] {
            prepare_lane(root, lane).unwrap();
        }
        let acked = root.join("failed-archive-2026-12-16");
        prepare_lane(root, &acked).unwrap();
        let put = |lane: &Path, id: &str, document: &Value| {
            atomic_json(&lane.join(format!("{id}.json")), document).unwrap();
        };
        let plain = |id: &str| plain_item(id, "work");
        put(
            &directories.cancelled,
            "spent-cancelled",
            &plain("spent-cancelled"),
        );
        put(&directories.failed, "spent-failed", &plain("spent-failed"));
        put(
            &directories.processed,
            "spent-processed",
            &plain("spent-processed"),
        );
        put(&acked, "spent-acked", &plain("spent-acked"));
        // No gate ranks a filing it can't read, so it holds nothing.
        fs::write(directories.failed.join("spent-unreadable.json"), "not json").unwrap();
        put(&directories.inbox, "live-pending", &plain("live-pending"));
        put(&directories.inbox_v2, "live-v2", &plain("live-v2"));
        put(
            &directories.inflight,
            "live-inflight",
            &plain("live-inflight"),
        );
        put(
            &directories.cancelled,
            "live-duplicate",
            &plain("live-duplicate"),
        );
        put(
            &directories.inbox,
            "live-duplicate",
            &plain("live-duplicate"),
        );
        put(&directories.failed, "barrier", &barrier_item("barrier"));
        put(&acked, "barrier-acked", &barrier_item("barrier-acked"));
        put(
            &directories.failed,
            "barrier-cancelled",
            &barrier_item("barrier-cancelled"),
        );
        put(
            &directories.cancelled,
            "barrier-cancelled",
            &plain("barrier-cancelled"),
        );
        let mut malformed = plain("barrier-malformed");
        malformed[DELIVERY_ORDER] = json!({"kind": "barrier", "sequence": "0"});
        put(&directories.failed, "barrier-malformed", &malformed);
        let ids = [
            "spent-cancelled",
            "spent-failed",
            "spent-processed",
            "spent-acked",
            "spent-unreadable",
            "live-pending",
            "live-v2",
            "live-inflight",
            "live-duplicate",
            "barrier",
            "barrier-acked",
            "barrier-cancelled",
            "barrier-malformed",
            "future-1",
        ];
        for id in ids {
            put(
                &directories.cancel,
                id,
                &json!({"id": id, "reason": "lifted", "cancelled_at": 1.0}),
            );
        }
        let state = |id: &str| tombstone_state(&directories, id);
        assert_eq!(state("live-duplicate"), TombstoneState::Live);
        assert_eq!(state("barrier-cancelled"), TombstoneState::FailedBarrier);
        assert_eq!(state("spent-unreadable"), TombstoneState::Spent);
        assert_eq!(state("future-1"), TombstoneState::Unknown);
        let mut swept = sweep_spent_tombstones(&directories).unwrap();
        swept.sort();
        assert_eq!(
            swept,
            [
                "spent-acked",
                "spent-cancelled",
                "spent-failed",
                "spent-processed",
                "spent-unreadable"
            ]
        );
        for id in ids {
            assert_eq!(
                directories.cancel.join(format!("{id}.json")).exists(),
                !id.starts_with("spent-"),
                "{id}"
            );
        }

        // Setting one copy aside consumes the tombstone only once
        // nothing needs it, whatever the reason: expiry used to
        // leave a spent one standing, and blind consumption would
        // take the one a live duplicate still needs.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        prepare_lane(&queue.0, &directories.cancel).unwrap();
        for id in ["expired-1", "dup-1"] {
            atomic_json(&directories.inbox.join(format!("{id}.json")), &plain(id)).unwrap();
            atomic_json(
                &directories.cancel.join(format!("{id}.json")),
                &json!({"id": id, "reason": "lifted", "cancelled_at": 1.0}),
            )
            .unwrap();
        }
        atomic_json(&directories.inflight.join("dup-1.json"), &plain("dup-1")).unwrap();
        for id in ["expired-1", "dup-1"] {
            let path = directories.inbox.join(format!("{id}.json"));
            let document = load_message(&path).unwrap();
            set_aside(&queue.0, &directories, &path, document, "expired", "old").unwrap();
        }
        assert!(!directories.cancel.join("expired-1.json").exists());
        assert!(directories.cancel.join("dup-1.json").exists());
    }

    #[test]
    fn recovery_consolidates_a_claim_beside_every_filing_copy() {
        // The escape a cancelled barrier opened used to close at
        // recovery: the destination already stood, so every drain
        // died on the same refusal. Untracked and ordinary claims
        // collided the same way.
        for label in [
            "cancelled-barrier",
            "untracked-barrier",
            "ordinary",
            "stranded",
        ] {
            let queue = TestQueue::new();
            let directories = prepare(&queue.0).unwrap();
            let barrier = label != "ordinary";
            let mut filed = if barrier {
                barrier_item("teach-1")
            } else {
                let mut item = plain_item("teach-1", "teaching");
                item["reached_target"] = json!("proven_not");
                item["reached_pane"] = json!("no");
                item["delivery_error"] = json!("blocked: nothing was typed");
                item
            };
            filed["queued_at"] = json!(1.0);
            atomic_json(&directories.failed.join("teach-1.json"), &filed).unwrap();
            let archive = queue.0.join("failed-archive-2026-12-16");
            fs::create_dir_all(&archive).unwrap();
            fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
            atomic_json(&archive.join("teach-1.json"), &filed).unwrap();
            let mut inflight = filed.clone();
            inflight.as_object_mut().unwrap().remove("delivery_error");
            inflight.as_object_mut().unwrap().remove("reached_target");
            inflight.as_object_mut().unwrap().remove("reached_pane");
            match label {
                "untracked-barrier" => {}
                "stranded" => {
                    inflight["paste_tracking"] = json!(true);
                    inflight["paste_started_at"] = json!(2.0);
                    inflight["inflight_from"] = json!("inbox");
                }
                _ => {
                    inflight["paste_written_at"] = json!(2.0);
                }
            }
            atomic_json(&directories.inflight.join("teach-1.json"), &inflight).unwrap();
            if label == "cancelled-barrier" {
                cancel(&queue.0, "teach-1", "operator said go").unwrap();
                assert!(directories.cancel.join("teach-1.json").exists(), "{label}");
            }
            if label == "stranded" {
                assert!(repend_stranded_inflight(&directories).unwrap().is_empty());
            }
            assert_eq!(
                recover_inflight(&directories).unwrap(),
                ["teach-1"],
                "{label}"
            );
            let copies = queue_copies_for(&directories, "teach-1").unwrap();
            assert_eq!(copies.len(), 1, "{label}: {copies:?}");
            assert_eq!(copies[0].state, MessageState::Failed, "{label}");
            let document = &copies[0].document;
            assert_eq!(document["possibly_submitted"], true, "{label}");
            if label == "ordinary" {
                // The claim's stamp outranks the filing's proven
                // non-arrival, so a resend can't requeue typed work.
                assert_eq!(document["reached_target"], "proven");
                assert_eq!(document["paste_written_at"], 2.0);
                assert!(
                    document["delivery_error"]
                        .as_str()
                        .unwrap()
                        .contains("recovered an inflight"),
                    "{document:?}"
                );
            }
            if label == "cancelled-barrier" {
                assert!(document[DELIVERY_ORDER_RELEASED_AT].is_number());
                assert!(!directories.cancel.join("teach-1.json").exists());
                assert!(holding_failed_barriers(&directories).is_empty());
            }
            // A rerun finds nothing to do rather than dying again.
            assert!(
                recover_inflight(&directories).unwrap().is_empty(),
                "{label}"
            );
        }
    }

    #[test]
    fn duplicate_copies_that_are_not_one_prompt_refuse_where_they_stand() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        atomic_json(
            &directories.failed.join("teach-1.json"),
            &barrier_item("teach-1"),
        )
        .unwrap();
        let mut other = barrier_item("teach-1");
        other["text"] = json!("a different prompt");
        other["paste_written_at"] = json!(2.0);
        atomic_json(&directories.inflight.join("teach-1.json"), &other).unwrap();
        let error = recover_inflight(&directories).unwrap_err();
        assert!(error.to_string().contains("disagree on text"), "{error}");
        assert!(directories.inflight.join("teach-1.json").exists());
        assert!(directories.failed.join("teach-1.json").exists());

        // A pending copy in the destination lane merges with a
        // stranded claim, stamps and all, instead of refusing it.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        atomic_json(
            &directories.inbox.join("teach-1.json"),
            &plain_item("teach-1", "teaching"),
        )
        .unwrap();
        let mut inflight = plain_item("teach-1", "teaching");
        inflight["paste_tracking"] = json!(true);
        inflight["paste_started_at"] = json!(2.0);
        inflight["inflight_from"] = json!("inbox");
        atomic_json(&directories.inflight.join("teach-1.json"), &inflight).unwrap();
        assert_eq!(repend_stranded_inflight(&directories).unwrap(), ["teach-1"]);
        let pending = load_message(&directories.inbox.join("teach-1.json")).unwrap();
        assert!(pending["stranded_at"].is_number(), "{pending:?}");
        assert!(!directories.inflight.join("teach-1.json").exists());
    }

    #[test]
    fn consolidation_stamps_held_work_before_it_removes_the_settled_artifact() {
        // A resend that settles stale copies beside a processed
        // record doesn't run a drain first. The tombstone or the
        // cancelled copy already ended the gate hold, so nothing
        // standing stamps the work, and deleting that artifact
        // would leave expiry only the older processed time.
        for label in ["tombstone", "cancelled"] {
            let queue = TestQueue::new();
            let directories = prepare(&queue.0).unwrap();
            for lane in [&directories.cancel, &directories.cancelled] {
                prepare_lane(&queue.0, lane).unwrap();
            }
            let mut teach = barrier_item("teach-1");
            teach["queued_at"] = json!(1000.0);
            let mut processed = teach.clone();
            processed["confirmed_at"] = json!(2000.0);
            atomic_json(&directories.processed.join("teach-1.json"), &processed).unwrap();
            let archive = queue.0.join("failed-archive-2026-12-16");
            prepare_lane(&queue.0, &archive).unwrap();
            atomic_json(&archive.join("teach-1.json"), &teach).unwrap();
            if label == "tombstone" {
                atomic_json(
                    &directories.cancel.join("teach-1.json"),
                    &json!({"id": "teach-1", "reason": "lifted", "cancelled_at": 4000.0}),
                )
                .unwrap();
            } else {
                let mut copy = teach.clone();
                copy["cancelled_at"] = json!(4000.0);
                atomic_json(&directories.cancelled.join("teach-1.json"), &copy).unwrap();
            }
            for (id, at) in [("older", 3000.0), ("later", 5000.0)] {
                let mut work = plain_item(id, "work");
                work["queued_at"] = json!(at);
                atomic_json(&directories.inbox.join(format!("{id}.json")), &work).unwrap();
            }
            transition_into_processed(&directories, &directories.processed.join("teach-1.json"))
                .unwrap();
            let older = load_message(&directories.inbox.join("older.json")).unwrap();
            let later = load_message(&directories.inbox.join("later.json")).unwrap();
            assert!(
                older[DELIVERY_ORDER_HELD_AT].is_number(),
                "{label}: {older:?}"
            );
            assert!(
                !later.contains_key(DELIVERY_ORDER_HELD_AT),
                "{label}: {later:?}"
            );
            assert_eq!(
                queue_copies_for(&directories, "teach-1").unwrap().len(),
                1,
                "{label}"
            );
            assert!(!directories.cancel.join("teach-1.json").exists(), "{label}");
        }
    }

    #[test]
    fn a_cancel_reason_is_bounded_and_withdraw_takes_every_pending_copy() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        atomic_json(
            &directories.failed.join("teach-1.json"),
            &barrier_item("teach-1"),
        )
        .unwrap();
        // The longest tombstone chat retire can validly build
        // (200-byte author, 2,000-byte reason, its prefix) survives
        // whole, so the bound only cuts an unbounded note.
        let retire = format!(
            "retired by {} at Thu 12-31 12:59 PM ET: {}",
            "a".repeat(200),
            "r".repeat(2000)
        );
        assert_eq!(retire.len(), 2238);
        assert_eq!(bounded_cancel_reason(&retire), retire);
        cancel(&queue.0, "teach-1", &"é".repeat(100_000)).unwrap();
        let filed = load_message(&directories.failed.join("teach-1.json")).unwrap();
        let reason = filed[DELIVERY_ORDER_RELEASE_REASON].as_str().unwrap();
        assert!(reason.len() <= CANCEL_REASON_MAX_BYTES, "{}", reason.len());
        assert!(reason.ends_with("[truncated]"), "{reason:.80}");
        assert!(
            fs::metadata(directories.failed.join("teach-1.json"))
                .unwrap()
                .len()
                < 4096
        );

        for lane in [&directories.inbox, &directories.inbox_v2] {
            fs::create_dir_all(lane).unwrap();
            fs::set_permissions(lane, fs::Permissions::from_mode(0o700)).unwrap();
            atomic_json(&lane.join("work.json"), &plain_item("work", "work")).unwrap();
        }
        assert!(withdraw(&queue.0, "work", &Blocking).unwrap());
        assert!(queue_copies_for(&directories, "work").unwrap().is_empty());
    }
    #[test]
    fn copies_name_their_file_and_the_latest_release_wins() {
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        let mut wrong = barrier_item("teach-1");
        wrong["id"] = json!("other");
        atomic_json(&directories.failed.join("teach-1.json"), &wrong).unwrap();
        for error in [
            queue_copies_for(&directories, "teach-1").unwrap_err(),
            failed_filings_for(&directories, "teach-1").unwrap_err(),
        ] {
            assert_eq!(
                error.to_string(),
                format!(
                    "queue artifact {} contains a different message id \"other\" than its \
                     file name \"teach-1\"; nothing was moved, so inspect the copy and \
                     remove or rename the one that isn't this prompt",
                    directories.failed.join("teach-1.json").display()
                )
            );
        }
        // A missing id stays allowed, and identity still refuses two
        // copies naming different prompts when a caller merges them
        // directly. What a batch typed one copy as isn't identity.
        let mut unnamed = barrier_item("teach-1");
        unnamed.as_object_mut().unwrap().remove("id");
        atomic_json(&directories.failed.join("teach-1.json"), &unnamed).unwrap();
        assert_eq!(queue_copies_for(&directories, "teach-1").unwrap().len(), 1);
        let copy = |lane: &str, document: Value| QueueCopy {
            state: MessageState::Failed,
            path: PathBuf::from(format!("/{lane}/teach-1.json")),
            document: document.as_object().unwrap().clone(),
        };
        let mut a = barrier_item("teach-1");
        a["typed_as"] = json!("teaching");
        a[DELIVERY_ORDER_RELEASED_AT] = json!(9000.0);
        a[DELIVERY_ORDER_RELEASE_REASON] = json!("the later word");
        let mut b = barrier_item("teach-1");
        b["typed_as"] = json!("2 queued messages: teaching");
        b["sender_agent"] = json!("someone-else");
        b[DELIVERY_ORDER_RELEASED_AT] = json!(1000.0);
        b[DELIVERY_ORDER_RELEASE_REASON] = json!("the earlier word");
        let merged = merge_queue_copies(
            "teach-1",
            &[copy("archive", b.clone()), copy("failed", a.clone())],
        )
        .unwrap();
        assert_eq!(merged[DELIVERY_ORDER_RELEASED_AT], 9000.0);
        assert_eq!(merged[DELIVERY_ORDER_RELEASE_REASON], "the later word");
        b[DELIVERY_ORDER_RELEASED_AT] = json!(9000.0);
        let merged =
            merge_queue_copies("teach-1", &[copy("archive", b), copy("failed", a)]).unwrap();
        assert_eq!(
            merged[DELIVERY_ORDER_RELEASE_REASON], "the earlier word",
            "a tie keeps the first copy"
        );
        let mut other = barrier_item("teach-1");
        other["id"] = json!("other");
        assert!(merge_queue_copies(
            "teach-1",
            &[
                copy("failed", barrier_item("teach-1")),
                copy("archive", other)
            ],
        )
        .unwrap_err()
        .to_string()
        .contains("disagree on id"));

        // Selection offers an identifier in both lanes once, at the
        // copy queue order puts first.
        prepare_lane(&queue.0, &directories.inbox_v2).unwrap();
        let mut later = plain_item("work", "work");
        later["queued_at"] = json!(9.0);
        atomic_json(&directories.inbox.join("work.json"), &later).unwrap();
        let mut earlier = plain_item("work", "work");
        earlier["queued_at"] = json!(1.0);
        atomic_json(&directories.inbox_v2.join("work.json"), &earlier).unwrap();
        assert_eq!(
            pending_in_queue_order(&directories).unwrap(),
            [directories.inbox_v2.join("work.json")]
        );
        assert_eq!(pending_identifiers(&queue.0).unwrap(), ["work"]);
    }

    #[test]
    fn recovery_judges_the_set_before_it_rewrites_the_claim() {
        // A disagreeing filing and a torn one both refuse with the
        // claim's bytes identical, stranded proof and all; a torn
        // claim beside other copies names them, while a lone torn
        // claim keeps its raw quarantine.
        for label in ["disagree", "torn-filing", "torn-claim", "lone-torn"] {
            let queue = TestQueue::new();
            let directories = prepare(&queue.0).unwrap();
            let claim = directories.inflight.join("teach-1.json");
            let mut document = barrier_item("teach-1");
            document["paste_tracking"] = json!(true);
            document["paste_started_at"] = json!(2.0);
            document["inflight_from"] = json!("inbox");
            if matches!(label, "torn-claim" | "lone-torn") {
                fs::write(&claim, "{torn").unwrap();
            } else {
                atomic_json(&claim, &document).unwrap();
            }
            if label == "disagree" {
                let mut filing = barrier_item("teach-1");
                filing["text"] = json!("a different prompt");
                atomic_json(&directories.failed.join("teach-1.json"), &filing).unwrap();
            } else if label != "lone-torn" {
                if label == "torn-filing" {
                    fs::write(directories.failed.join("teach-1.json"), "{torn").unwrap();
                } else {
                    atomic_json(
                        &directories.failed.join("teach-1.json"),
                        &barrier_item("teach-1"),
                    )
                    .unwrap();
                }
            }
            let before = fs::read(&claim).unwrap();
            let outcome = recover_inflight(&directories);
            if label == "lone-torn" {
                assert_eq!(outcome.unwrap(), ["teach-1"]);
                assert!(directories.failed.join("teach-1.json").exists());
                continue;
            }
            let error = outcome.unwrap_err().to_string();
            assert_eq!(fs::read(&claim).unwrap(), before, "{label}: {error}");
            if label == "torn-claim" {
                assert_eq!(
                    error,
                    format!(
                        "message teach-1 has an unreadable in-flight copy at {} beside \
                         other queue copies ({}); nothing was moved, so inspect the \
                         copies and remove the one that isn't this prompt",
                        claim.display(),
                        directories.failed.join("teach-1.json").display()
                    )
                );
            }
        }

        // A processed record settles the claim and its filing, rather
        // than recovery quarantining typed work beside the proof.
        let queue = TestQueue::new();
        let directories = prepare(&queue.0).unwrap();
        for lane in [
            &directories.processed,
            &directories.inflight,
            &directories.failed,
        ] {
            atomic_json(&lane.join("teach-1.json"), &barrier_item("teach-1")).unwrap();
        }
        assert!(recover_inflight(&directories).unwrap().is_empty());
        assert_eq!(queue_copies_for(&directories, "teach-1").unwrap().len(), 1);
        assert!(directories.processed.join("teach-1.json").exists());

        // The decisive rule in one table: failed/ and barriers always,
        // an ordinary archive only when its merged record is unsafe.
        let archive = |document: Value| QueueCopy {
            state: MessageState::Failed,
            path: queue.0.join("failed-archive-1/teach-1.json"),
            document: document.as_object().unwrap().clone(),
        };
        let ordinary = |extra: Value| {
            let mut document = json!({"id": "teach-1", "text": "teaching"});
            document
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            document
        };
        for (label, document, decisive) in [
            (
                "blocked",
                ordinary(json!({"delivery_error": "blocked"})),
                false,
            ),
            (
                "proven-not-typed",
                ordinary(json!({"possibly_submitted": true, "reached_target": "proven_not"})),
                false,
            ),
            (
                "unproven",
                ordinary(json!({"reached_target": "unproven"})),
                true,
            ),
            (
                "proven",
                ordinary(json!({"reached_target": "proven"})),
                true,
            ),
            (
                "attempt-bound",
                ordinary(json!({"delivery_error": "out_of_attempts: bound",
                                "reached_target": "proven_not"})),
                true,
            ),
            (
                "typing-no-verdict",
                ordinary(json!({"paste_written_at": 2.0})),
                true,
            ),
            ("barrier", barrier_item("teach-1"), true),
        ] {
            assert_eq!(
                failed_filings_decisive(&directories, "teach-1", &[archive(document)]).unwrap(),
                decisive,
                "{label}"
            );
        }
        let mut safe = archive(ordinary(json!({"delivery_error": "blocked"})));
        safe.path = directories.failed.join("teach-1.json");
        assert!(failed_filings_decisive(&directories, "teach-1", &[safe]).unwrap());
    }

    #[test]
    fn a_send_kind_both_copies_carry_is_identity() {
        let copy = |lane: &str, kind: Option<Value>| {
            let mut document = barrier_item("teach-1");
            if let Some(kind) = kind {
                document["send_kind"] = kind;
            }
            QueueCopy {
                state: MessageState::Failed,
                path: PathBuf::from(format!("/{lane}/teach-1.json")),
                document: document.as_object().unwrap().clone(),
            }
        };
        let merged = |a: Option<Value>, b: Option<Value>| {
            merge_queue_copies("teach-1", &[copy("failed", a), copy("archive", b)])
        };
        // A carried kind wins over a legacy copy in either order,
        // whether that copy predates the field or spells it `null`,
        // and copies naming the same kind agree even where this
        // build doesn't know it.
        for (label, a, b, expected) in [
            ("absent-first", None, Some(json!("brief")), json!("brief")),
            ("absent-second", Some(json!("brief")), None, json!("brief")),
            (
                "null-first",
                Some(Value::Null),
                Some(json!("orientation")),
                json!("orientation"),
            ),
            (
                "null-second",
                Some(json!("orientation")),
                Some(Value::Null),
                json!("orientation"),
            ),
            (
                "same-unknown",
                Some(json!("from-the-future")),
                Some(json!("from-the-future")),
                json!("from-the-future"),
            ),
            ("same-raw", Some(json!(3)), Some(json!(3)), json!(3)),
            ("raw-over-null", Some(Value::Null), Some(json!(3)), json!(3)),
        ] {
            assert_eq!(merged(a, b).unwrap()["send_kind"], expected, "{label}");
        }
        // No copy carrying a kind leaves it absent, `null` spellings
        // included, rather than materialising the ordinary default.
        for (a, b) in [
            (None, None),
            (Some(Value::Null), None),
            (None, Some(Value::Null)),
        ] {
            assert!(!merged(a, b).unwrap().contains_key("send_kind"));
        }
        // Different raw values refuse by name with every path, and
        // comparing decoded kinds wouldn't do: two unknown strings
        // both decode to `unknown`, as a number does.
        let error = merged(Some(json!("brief")), Some(json!("orientation")))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "message teach-1 has duplicate queue copies that disagree on send_kind \
             (/failed/teach-1.json, /archive/teach-1.json); nothing was moved, so inspect \
             the copies and remove the one that isn't this prompt"
        );
        for (label, a, b) in [
            (
                "unknown-pair",
                json!("from-the-future"),
                json!("other-future"),
            ),
            ("unknown-known", json!("from-the-future"), json!("brief")),
            ("number-string", json!(3), json!("3")),
            ("number-pair", json!(3), json!(4)),
            ("bool-known", json!(true), json!("brief")),
        ] {
            let error = merged(Some(a), Some(b)).unwrap_err().to_string();
            assert!(error.contains("disagree on send_kind"), "{label}: {error}");
        }
    }
}
