//! The single source of truth for the agent-queue on-disk JSON formats.
//!
//! The structs in this module define the queue item, the cancellation
//! tombstone and the quarantine sidecar. The JSON Schemas under
//! `schemas/` are generated from these types (see
//! `examples/generate_schemas.rs`) and checked in; no other definition
//! of these formats may be maintained. Readers stay permissive: an item
//! may carry sender fields not listed here, and the schema says so.

use std::borrow::Cow;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Delivery state recorded on an item as it moves through the queue.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Written when an item returns to a pending lane.
    Pending,
    /// Past the at-most-once barrier.
    Inflight,
    /// Delivery confirmed.
    Processed,
    /// Set aside untyped: cancelled or expired.
    Cancelled,
}

/// Why an item was set aside in `cancelled/`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    /// A tombstone named the item.
    Cancelled,
    /// Its `not_after` deadline passed.
    Expired,
    /// A newer queued item with the same `supersede_key` replaced it.
    Superseded,
}

/// The schema description of [`SendKind`], word for word its own.
const SEND_KIND_DESCRIPTION: &str = "What kind of prompt a producer queued, stamped at enqueue.\n\nThe producer mapping is this table, not a habit. A CLI send is `ordinary`, team routing and timers included, and only the CLI defaults to it. Tier-0 digests, direct safety notices and every other watcher notice and the wrapper's denial notes are `watcher-notice`, and restore's notices are `restore` while its fresh-lane, resume and catch-up prompts are `brief`. Start, delegate and harness-switch briefs, a replace's first prompt and a fresh revive's auto-fresh notice are `brief` too, since that notice tells the lane to continue its previous task rather than only explaining the fresh start. A turnover's handoff request is `status-request` while its handoff prompt is `handoff`. The bridge's owner prompts are `owner-prompt`, its validated infrastructure definition requests are `system-request` (real work, never the owner's place in the queue), and its parent notices, reply reminders, mid-turn notices, stranded notice and bridge alerts are `bridge-notice`. Goal commands are `goal`, raw slash commands are `raw`, a transient-recovery continue is `recovery-continue`, the wrapper's restart notice is `restart-notice`, and a grant charter is `charter`. The tool's own teaching is `orientation` when it travels as its own item: a fresh revive's teaching barrier and the teaching ordered behind a slash or goal brief, neither of which carries a task of its own. Teaching embedded in another prompt rides that prompt's kind instead, so a combined brief or a replace's first prompt stays `brief` and a turnover's handoff prompt stays `handoff`, while the bare slash or goal brief in a pair is `brief` too rather than `raw` or `goal`. Cloud is a transport, never a kind: a cloud record carries the kind of the prompt it transports. The set is open: a stamp this build doesn't know reads as unknown work rather than making the document unreadable, so the schema accepts any string and lists the known kinds as examples.";

/// What kind of prompt a producer queued, stamped at enqueue.
///
/// The producer mapping is this table, not a habit. A CLI send is `ordinary`, team routing and timers included, and only the CLI defaults to it. Tier-0 digests, direct safety notices and every other watcher notice and the wrapper's denial notes are `watcher-notice`, and restore's notices are `restore` while its fresh-lane, resume and catch-up prompts are `brief`. Start, delegate and harness-switch briefs, a replace's first prompt and a fresh revive's auto-fresh notice are `brief` too, since that notice tells the lane to continue its previous task rather than only explaining the fresh start. A turnover's handoff request is `status-request` while its handoff prompt is `handoff`. The bridge's owner prompts are `owner-prompt`, its validated infrastructure definition requests are `system-request` (real work, never the owner's place in the queue), and its parent notices, reply reminders, mid-turn notices, stranded notice and bridge alerts are `bridge-notice`. Goal commands are `goal`, raw slash commands are `raw`, a transient-recovery continue is `recovery-continue`, the wrapper's restart notice is `restart-notice`, and a grant charter is `charter`. The tool's own teaching is `orientation` when it travels as its own item: a fresh revive's teaching barrier and the teaching ordered behind a slash or goal brief, neither of which carries a task of its own. Teaching embedded in another prompt rides that prompt's kind instead, so a combined brief or a replace's first prompt stays `brief` and a turnover's handoff prompt stays `handoff`, while the bare slash or goal brief in a pair is `brief` too rather than `raw` or `goal`. Cloud is a transport, never a kind: a cloud record carries the kind of the prompt it transports. The set is open: a stamp this build doesn't know reads as unknown work rather than making the document unreadable, so the schema accepts any string and lists the known kinds as examples.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SendKind {
    /// An ordinary CLI send, team routing and timers included.
    Ordinary,
    /// A watcher digest, tier-0 digest or direct safety notice.
    WatcherNotice,
    /// A restore notice, never a restore brief or catch-up prompt.
    Restore,
    /// A grant charter.
    Charter,
    /// The tool's own teaching as its own item. The auto-fresh
    /// notice behind a teaching barrier isn't one, since it tells
    /// the lane to continue its previous task, and teaching
    /// embedded in another prompt rides that prompt's kind.
    Orientation,
    /// A raw slash command.
    Raw,
    /// A request for status, a turnover's handoff request included.
    StatusRequest,
    /// A transient-recovery continue.
    RecoveryContinue,
    /// The wrapper's restart notice.
    RestartNotice,
    /// A handoff prompt.
    Handoff,
    /// A start, delegate, harness-switch or restore brief or catch-up prompt.
    Brief,
    /// A goal command.
    Goal,
    /// A bridge notice, reminder, stranded notice or bridge alert.
    BridgeNotice,
    /// An owner's prompt through the chat bridge or console.
    OwnerPrompt,
    /// A validated infrastructure request through the chat bridge.
    SystemRequest,
    /// A kind this build doesn't know, or a stamp that isn't a
    /// string at all. Readers produce it and producers never do:
    /// it isn't in [`SendKind::ALL`], it counts as work, and it
    /// writes back as `unknown` rather than claiming a producer
    /// nobody proved.
    Unknown,
}

/// The open reading of a stamp: a known name is that kind, and
/// anything else a document may carry there is
/// [`SendKind::Unknown`] instead of an error that would make the
/// whole item unreadable. A `null` never reaches here through an
/// optional field, where it means no stamp.
impl<'de> Deserialize<'de> for SendKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Ok(value
            .as_str()
            .and_then(Self::parse)
            .unwrap_or(Self::Unknown))
    }
}

/// Any string, with the known kinds as examples, because the set
/// is open. Written by hand rather than derived so the schema
/// says exactly what the reader accepts; the description mirrors
/// the enum's own documentation and the examples come from
/// [`SendKind::ALL`], so they can't drift from the producers.
impl JsonSchema for SendKind {
    fn schema_name() -> Cow<'static, str> {
        "SendKind".into()
    }

    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::SendKind").into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        serde_json::from_value(serde_json::json!({
            "description": SEND_KIND_DESCRIPTION,
            "examples": SendKind::ALL.map(SendKind::as_str),
            "type": "string"
        }))
        .expect("send-kind schema is valid")
    }
}

impl SendKind {
    /// Every kind a producer may stamp, in declaration order.
    pub const ALL: [Self; 15] = [
        Self::Ordinary,
        Self::WatcherNotice,
        Self::Restore,
        Self::Charter,
        Self::Orientation,
        Self::Raw,
        Self::StatusRequest,
        Self::RecoveryContinue,
        Self::RestartNotice,
        Self::Handoff,
        Self::Brief,
        Self::Goal,
        Self::BridgeNotice,
        Self::OwnerPrompt,
        Self::SystemRequest,
    ];

    /// The kebab-case string the document carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ordinary => "ordinary",
            Self::WatcherNotice => "watcher-notice",
            Self::Restore => "restore",
            Self::Charter => "charter",
            Self::Orientation => "orientation",
            Self::Raw => "raw",
            Self::StatusRequest => "status-request",
            Self::RecoveryContinue => "recovery-continue",
            Self::RestartNotice => "restart-notice",
            Self::Handoff => "handoff",
            Self::Brief => "brief",
            Self::Goal => "goal",
            Self::BridgeNotice => "bridge-notice",
            Self::OwnerPrompt => "owner-prompt",
            Self::SystemRequest => "system-request",
            Self::Unknown => "unknown",
        }
    }

    /// The known kind `text` names, or `None` when it names none.
    /// `unknown` names none on purpose, so a stamp written back
    /// from [`SendKind::Unknown`] reads as unknown again.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// Whether this kind is real work. This is the one work-bearing
    /// set: it cancels a verdict stamp, clears one, and backs contact
    /// proof, so nobody copies the list. Notices, charters,
    /// orientations, status requests, restart notices and raw
    /// commands aren't work: a lesson carries no task, so it mustn't
    /// clear a finished stamp where the work beside it never landed.
    /// An unknown stamp is work, because work may be waiting behind it and
    /// a guess shouldn't bury it.
    #[must_use]
    pub const fn work_bearing(self) -> bool {
        matches!(
            self,
            Self::Ordinary
                | Self::OwnerPrompt
                | Self::SystemRequest
                | Self::Brief
                | Self::Goal
                | Self::Handoff
                | Self::RecoveryContinue
                | Self::Unknown
        )
    }

    /// The kind a document counts as. An explicit kind wins, whether
    /// the caller passes it or the stamps carry `send_kind`.
    ///
    /// UNSTAMPED EXCEPTION, delete it once no unstamped queue
    /// survives: an absent kind counts as ordinary unless the ID or
    /// stamps name a watcher digest or a restore notice, in the
    /// shapes the old producers wrote. A `null` is absent, as an
    /// optional field reads it, so a typed item and its document
    /// can't answer differently. A `send_kind` that's present but
    /// unknown, or isn't a string at all, is
    /// [`SendKind::Unknown`], which counts as work.
    #[must_use]
    pub fn effective(
        kind: Option<SendKind>,
        id: Option<&str>,
        stamps: &Map<String, Value>,
    ) -> SendKind {
        if let Some(kind) = kind {
            return kind;
        }
        if let Some(stamped) = stamps.get("send_kind").filter(|value| !value.is_null()) {
            return stamped
                .as_str()
                .and_then(Self::parse)
                .unwrap_or(Self::Unknown);
        }
        let id = id.or_else(|| stamps.get("id").and_then(Value::as_str));
        unstamped_kind(id, stamps).unwrap_or(Self::Ordinary)
    }
}

/// The watcher or restore kind a document without `send_kind`
/// names in its ID or stamps, or `None`. See the unstamped
/// exception in [`SendKind::effective`]; delete both together.
///
/// The shapes are the producers' own, not their prefixes. The
/// watcher queued every digest and notice family under
/// `agent-watch-` with something after it (tier-0 included, with a
/// `pacing-tier0:<recipient>` supersede key and
/// `pacing_tier: "status"`, which only its tier-0 flush wrote,
/// since a CLI send could ask for `update` or `blocker` alone).
/// The failed-queue digest carried a `failed_digest: true` flag
/// and a `failed-digest` supersede key, and its ID alone counts
/// only in the generated shape, `failed-digest-<nanoseconds>-<pid>`,
/// because a caller could name a raw command after the prefix.
/// The restore watch daemon alerted as `watch-<seconds>` and
/// `watch-duplicate-<milliseconds>-<index>`, so `watch-settings-…`
/// and the like stay work. Restore's coordinator notice was
/// exactly `restore-<epoch>` under a `restore-notice` supersede
/// key, where an epoch is the boot ID's first eight hex digits,
/// plus twelve lowercase hex when the user manager was known, and
/// its "I'm back" summary was `restore-imback-<epoch>-<agent>`
/// under `restore-imback`. Its `restore-fresh-*`,
/// `restore-catchup-*` and `restore-brief-*` prompts are work, and
/// so is every other `restore-` ID nobody produced.
fn unstamped_kind(id: Option<&str>, stamps: &Map<String, Value>) -> Option<SendKind> {
    /// A counter or clock as integer formatting writes it.
    fn digits(text: &str) -> bool {
        !text.is_empty()
            && text.bytes().all(|byte| byte.is_ascii_digit())
            && (text == "0" || !text.starts_with('0'))
    }
    /// One restore epoch key, whole: eight hex, or eight hex and
    /// the twelve the manager hash added.
    fn epoch_key(text: &str) -> bool {
        let hex = |part: &str, length| {
            part.len() == length && part.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        match text.split_once('-') {
            None => hex(text, 8),
            Some((boot, manager)) => {
                hex(boot, 8)
                    && manager.len() == 12
                    && manager
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }
        }
    }
    /// Whether `text` opens with an epoch key and a hyphen, with an
    /// agent name after it. Either key length may be the boundary,
    /// since a name may itself start with hex.
    fn epoch_before_name(text: &str) -> bool {
        [8, 21].iter().any(|&length| {
            text.get(..length).is_some_and(epoch_key)
                && text[length..].starts_with('-')
                && text.len() > length + 1
        })
    }
    let string = |key: &str| stamps.get(key).and_then(Value::as_str);
    let supersede = string("supersede_key").unwrap_or_default();
    if stamps.get("failed_digest") == Some(&Value::Bool(true))
        || supersede == "failed-digest"
        || supersede
            .strip_prefix("pacing-tier0:")
            .is_some_and(|recipient| !recipient.is_empty())
        || string("pacing_tier") == Some("status")
    {
        return Some(SendKind::WatcherNotice);
    }
    if matches!(supersede, "restore-notice" | "restore-imback") {
        return Some(SendKind::Restore);
    }
    let id = id?;
    if id
        .strip_prefix("agent-watch-")
        .is_some_and(|rest| !rest.is_empty())
        || id
            .strip_prefix("failed-digest-")
            .and_then(|rest| rest.rsplit_once('-'))
            .is_some_and(|(nanoseconds, pid)| {
                // Twenty digits at least, zero-padded, so a leading
                // zero is the producer's own here.
                nanoseconds.len() >= 20
                    && nanoseconds.bytes().all(|byte| byte.is_ascii_digit())
                    && digits(pid)
            })
        || id.strip_prefix("watch-").is_some_and(|rest| {
            digits(rest)
                || rest
                    .strip_prefix("duplicate-")
                    .and_then(|rest| rest.rsplit_once('-'))
                    .is_some_and(|(millis, index)| digits(millis) && digits(index))
        })
    {
        return Some(SendKind::WatcherNotice);
    }
    if id.strip_prefix("restore-").is_some_and(|rest| {
        epoch_key(rest) || rest.strip_prefix("imback-").is_some_and(epoch_before_name)
    }) {
        return Some(SendKind::Restore);
    }
    None
}

/// Stamp `kind` on a queue or cloud-input document. A document that
/// isn't an object is left alone; its writer owns that refusal.
pub fn stamp_send_kind(doc: &mut Value, kind: SendKind) {
    if let Some(object) = doc.as_object_mut() {
        object.insert("send_kind".to_owned(), Value::from(kind.as_str()));
    }
}

/// The kind a JSON document counts as, by [`SendKind::effective`].
/// A document that isn't an object counts as ordinary.
#[must_use]
pub fn document_send_kind(doc: &Value) -> SendKind {
    doc.as_object().map_or(SendKind::Ordinary, map_send_kind)
}

/// The kind a loaded document map counts as, by
/// [`SendKind::effective`], reading the ID from the map itself.
#[must_use]
pub fn map_send_kind(document: &Map<String, Value>) -> SendKind {
    SendKind::effective(None, None, document)
}

/// One recorded delivery misroute.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Misroute {
    /// Unix seconds of the misroute.
    pub at: f64,
    /// What went wrong.
    pub error: String,
}

/// A queue item: the JSON object in one phase file of a queue.
///
/// Only `text` is required. The writers in [`crate::queue`] add `id`,
/// `queued_at` and `delivery_attempts` at enqueue; drainers add the
/// delivery fields. Sender fields not listed here are allowed and
/// ignored by readers, so the schema allows additional properties.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct QueueItem {
    /// The prompt text; never empty.
    #[schemars(length(min = 1))]
    pub text: String,
    /// The message identifier; equals the file name without `.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Unix seconds, fractional, when the item was queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<f64>,
    /// How many delivery attempts have been made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_attempts: Option<u64>,
    /// The item's delivery state, when a drainer has recorded one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_state: Option<DeliveryState>,
    /// The last delivery error, when one was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_error: Option<String>,
    /// Unix seconds when delivery was found blocked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_blocked_at: Option<f64>,
    /// Whether the item may have been typed already.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub possibly_submitted: Option<bool>,
    /// Unix seconds when the item entered `inflight/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_at: Option<f64>,
    /// Whether a tracking drainer stamped the item at the barrier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste_tracking: Option<bool>,
    /// The lane the item entered `inflight/` from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_from: Option<String>,
    /// Unix seconds immediately before the first terminal input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste_started_at: Option<f64>,
    /// Unix seconds when delivery was confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<f64>,
    /// Unix seconds when delivery failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_failed_at: Option<f64>,
    /// Alias of `delivery_attempts` written by some drainers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_delivery_attempts: Option<u64>,
    /// Last terminal-delivery error recorded by a drainer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_delivery_error: Option<String>,
    /// When terminal delivery last failed, as an ISO timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_delivery_failed_at: Option<String>,
    /// Recorded misroutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub misroutes: Option<Vec<Misroute>>,
    /// Whether the item probably reached the wrong terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probable_misroute: Option<bool>,
    /// The text actually typed, when it is not `text`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typed_as: Option<String>,
    /// The exact original text, kept when the stored `text` is the text rule's shown form of it
    /// (control and direction characters written as `\u{hex}`, line breaks as line feeds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    /// The numbered placeholder the harness drew for the paste, without its blanks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste_label: Option<String>,
    /// Whether the drainer that filed the item processed proved the submission: the
    /// prompt was typed and submitted with its composer checked, a screen-proving
    /// working wait saw it taken, or the harness transcript recorded it accepted.
    /// Absent on an unproven delivery and on records older drainers wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_submission: Option<bool>,
    /// What kind of proof filed the item processed (#3160
    /// delivered-transcript-proof): `harness_transcript` when the harness's
    /// own record names the prompt, `screen` when the composer was checked
    /// and the prompt left it, and `lifecycle` when the pane only reported
    /// working. Absent on records older drainers wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_proof: Option<String>,
    /// The evidence behind `delivery_proof`, in words a receipt can quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_evidence: Option<String>,
    /// Unix seconds when the prompt was first left stranded at the bottom of a TUI's screen
    /// after its Enter presses; it stays pending, and later passes only press Enter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stranded_at: Option<f64>,
    /// Drain passes that found the prompt still stranded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stranded_passes: Option<u64>,
    /// Unix seconds when the second Enter was pressed (#1691).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second_enter_at: Option<f64>,
    /// Why the second Enter was skipped, when it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second_enter_skipped: Option<String>,
    /// Unix seconds when an unsent draft was recovered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_recovered_at: Option<f64>,
    /// How a recovered draft was evidenced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_recovered_evidence: Option<String>,
    /// Unix time in milliseconds after which no drainer types the
    /// item; only an `inbox.v2` item may carry one. `null` is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_after: Option<u64>,
    /// Sender-chosen key naming what this item is the latest word on, within
    /// its queue: enqueueing an item sets aside every still-pending item
    /// with the same key (see `superseded_by`). Items without a key are
    /// never superseded and supersede nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersede_key: Option<String>,
    /// The identifier of the newer item that superseded this one, recorded
    /// when it was set aside with reason `superseded`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// How a drainer must order this item against the rest of its queue:
    /// a barrier only the lowest sequence of which may type, or a
    /// dependency on one named item. Absent is absent, but `null` is a
    /// malformed order a drainer files invalid, so the schema doesn't
    /// offer it. Writers put it on an ordinary `inbox/` item; a drainer
    /// older than the field ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "crate::queue::DeliveryOrder")]
    pub delivery_order: Option<crate::queue::DeliveryOrder>,
    /// Unix seconds when an operator cancelled a failed barrier, releasing
    /// the queue it was holding. The failure and its stamps stay as filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_order_released_at: Option<f64>,
    /// Why the operator released a failed barrier. Writers keep at most
    /// 2,400 bytes, truncating with a marker; readers accept older text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_order_release_reason: Option<String>,
    /// Unix seconds when a drainer first recorded a barrier holding
    /// this ordinary item. The stamp exempts it from the pending bound
    /// for good, so releasing the barrier can't expire work whose
    /// receipt promised no deadline; its own `not_after` still ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_order_held_at: Option<f64>,
    /// Why the item was set aside, when it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<CancelReason>,
    /// Detail for the set-aside, bounded as a cancel reason is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_detail: Option<String>,
    /// Unix seconds when the item was set aside.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_at: Option<f64>,
    /// Original send time recorded by a sender, in its own units.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<Value>,
    /// Opening text recorded by a sender.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opening: Option<String>,
    /// What kind of prompt the producer queued; absent only on a queue from before the field existed, where `SendKind::effective` reads the unstamped shapes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_kind: Option<SendKind>,
    /// Pacing tier; absent means update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_tier: Option<crate::pacing::Tier>,
    /// Why a blocker is time-sensitive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_reason: Option<String>,
    /// When a tier0 digest's oldest entry became owed (#3131).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_owed_since: Option<f64>,
    /// Sender fields not defined here; readers ignore them.
    #[serde(flatten)]
    #[schemars(schema_with = "extra_fields_schema")]
    pub extra: Map<String, Value>,
}

impl QueueItem {
    /// The document [`crate::queue::plain_item`] writes at enqueue.
    #[must_use]
    pub fn plain(identifier: &str, text: &str) -> Self {
        Self {
            text: text.to_owned(),
            id: Some(identifier.to_owned()),
            queued_at: Some(crate::queue::unix_seconds()),
            delivery_attempts: Some(0),
            delivery_state: None,
            delivery_error: None,
            delivery_blocked_at: None,
            possibly_submitted: None,
            inflight_at: None,
            paste_tracking: None,
            inflight_from: None,
            paste_started_at: None,
            confirmed_at: None,
            delivery_failed_at: None,
            tui_delivery_attempts: None,
            tui_delivery_error: None,
            tui_delivery_failed_at: None,
            misroutes: None,
            probable_misroute: None,
            typed_as: None,
            raw_text: None,
            paste_label: None,
            verified_submission: None,
            delivery_proof: None,
            delivery_evidence: None,
            second_enter_at: None,
            second_enter_skipped: None,
            stranded_at: None,
            stranded_passes: None,
            draft_recovered_at: None,
            draft_recovered_evidence: None,
            not_after: None,
            supersede_key: None,
            superseded_by: None,
            delivery_order: None,
            delivery_order_released_at: None,
            delivery_order_release_reason: None,
            delivery_order_held_at: None,
            cancel_reason: None,
            cancel_detail: None,
            cancelled_at: None,
            sent_at: None,
            opening: None,
            send_kind: None,
            pacing_tier: None,
            pacing_reason: None,
            pacing_owed_since: None,
            extra: Map::new(),
        }
    }

    /// The kind this item counts as, by [`SendKind::effective`].
    /// The typed stamps the unstamped exception reads ride back into a
    /// map beside the sender fields, so a typed item and its
    /// document can't answer differently.
    #[must_use]
    pub fn effective_send_kind(&self) -> SendKind {
        if let Some(kind) = self.send_kind {
            return kind;
        }
        let mut stamps = self.extra.clone();
        if let Some(key) = &self.supersede_key {
            stamps.insert("supersede_key".to_owned(), Value::from(key.as_str()));
        }
        if let Some(tier) = self.pacing_tier {
            let tier = serde_json::to_value(tier).expect("a pacing tier serializes");
            stamps.insert("pacing_tier".to_owned(), tier);
        }
        SendKind::effective(None, self.id.as_deref(), &stamps)
    }
}

fn extra_fields_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    serde_json::from_value(serde_json::json!({
        "type": "object",
        "additionalProperties": true
    }))
    .expect("extra-fields schema is valid")
}

/// A cancellation tombstone: `cancel/<id>.json`.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Tombstone {
    /// The message identifier not to type.
    pub id: String,
    /// Why it was cancelled. Writers keep at most 2,400 bytes,
    /// truncating with a marker; readers accept older text.
    pub reason: String,
    /// Unix seconds when it was cancelled.
    pub cancelled_at: f64,
}

/// Outcome recorded in a quarantine sidecar.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineOutcome {
    /// The item may have been typed; never replay it.
    PossiblySubmitted,
    /// The item is not a valid queue item.
    InvalidMessage,
}

/// The quarantine sidecar `failed/<id>.json.error`.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct QuarantineSidecar {
    /// The failed item's file name.
    pub artifact: String,
    /// Why it was quarantined.
    pub outcome: QuarantineOutcome,
    /// What went wrong.
    pub error: String,
    /// Unix seconds when it was quarantined.
    pub failed_at: f64,
}

/// The generated schema of each format, keyed by file stem.
#[must_use]
pub fn generated_schemas() -> Vec<(&'static str, Value)> {
    vec![
        (
            "queue-item",
            serde_json::to_value(schemars::schema_for!(QueueItem))
                .expect("queue item schema serializes"),
        ),
        (
            "tombstone",
            serde_json::to_value(schemars::schema_for!(Tombstone))
                .expect("tombstone schema serializes"),
        ),
        (
            "quarantine-sidecar",
            serde_json::to_value(schemars::schema_for!(QuarantineSidecar))
                .expect("quarantine sidecar schema serializes"),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_item_allows_sender_fields_and_rejects_empty_text() {
        let item: QueueItem = serde_json::from_value(serde_json::json!({
            "id": "a", "text": "hello", "queued_at": 1.5,
            "delivery_attempts": 0, "sender_field": {"x": 1}
        }))
        .unwrap();
        assert_eq!(item.text, "hello");
        assert!(item.extra.contains_key("sender_field"));
        let schema = schemars::schema_for!(QueueItem);
        let text = serde_json::to_value(&schema).unwrap()["properties"]["text"].clone();
        assert_eq!(text["minLength"], 1);
    }

    #[test]
    fn every_format_generates_a_schema() {
        assert_eq!(generated_schemas().len(), 3);
    }

    #[test]
    fn every_send_kind_round_trips_under_its_kebab_name() {
        let names = [
            "ordinary",
            "watcher-notice",
            "restore",
            "charter",
            "orientation",
            "raw",
            "status-request",
            "recovery-continue",
            "restart-notice",
            "handoff",
            "brief",
            "goal",
            "bridge-notice",
            "owner-prompt",
            "system-request",
        ];
        assert_eq!(SendKind::ALL.len(), names.len());
        for (kind, name) in SendKind::ALL.into_iter().zip(names) {
            assert_eq!(kind.as_str(), name);
            assert_eq!(SendKind::parse(name), Some(kind));
            assert_eq!(serde_json::to_value(kind).unwrap(), serde_json::json!(name));
            assert_eq!(
                serde_json::from_value::<SendKind>(serde_json::json!(name)).unwrap(),
                kind
            );
            let mut document = serde_json::json!({"id": "x", "text": "t"});
            stamp_send_kind(&mut document, kind);
            assert_eq!(document["send_kind"], name);
            assert_eq!(document_send_kind(&document), kind);
            assert_eq!(map_send_kind(document.as_object().unwrap()), kind);
            let item: QueueItem = serde_json::from_value(document).unwrap();
            assert_eq!(item.send_kind, Some(kind));
            assert_eq!(item.effective_send_kind(), kind);
            assert!(!item.extra.contains_key("send_kind"));
        }
        assert_eq!(SendKind::parse("cloud"), None, "cloud is a transport");
        assert_eq!(SendKind::parse("watcher_notice"), None);
        assert_eq!(SendKind::parse(""), None);
    }

    #[test]
    fn the_work_bearing_set_is_exactly_the_seven() {
        let work: Vec<&str> = SendKind::ALL
            .into_iter()
            .filter(|kind| kind.work_bearing())
            .map(SendKind::as_str)
            .collect();
        assert_eq!(
            work,
            [
                "ordinary",
                "recovery-continue",
                "handoff",
                "brief",
                "goal",
                "owner-prompt",
                "system-request"
            ]
        );
        for kind in [
            SendKind::WatcherNotice,
            SendKind::Restore,
            SendKind::Charter,
            SendKind::Orientation,
            SendKind::Raw,
            SendKind::StatusRequest,
            SendKind::RestartNotice,
            SendKind::BridgeNotice,
        ] {
            assert!(!kind.work_bearing(), "{kind:?} isn't work");
        }
    }

    #[test]
    fn an_absent_kind_loads_and_counts_by_the_unstamped_shapes() {
        // A queue from before the field existed loads unchanged, and
        // an ordinary item in it keeps counting as work, so an old
        // backlog still cancels a verdict.
        let item: QueueItem = serde_json::from_value(serde_json::json!({
            "id": "17800000000000000000-1234", "text": "hello", "queued_at": 1.5,
            "delivery_attempts": 0
        }))
        .unwrap();
        assert_eq!(item.send_kind, None);
        assert_eq!(item.effective_send_kind(), SendKind::Ordinary);
        let written = serde_json::to_value(&item).unwrap();
        assert!(!written.as_object().unwrap().contains_key("send_kind"));

        let kind_of = |document: Value| {
            let item: QueueItem = serde_json::from_value(document.clone()).unwrap();
            assert_eq!(item.send_kind, None);
            assert_eq!(item.effective_send_kind(), document_send_kind(&document));
            item.effective_send_kind()
        };
        // Watcher digests and notices, by ID and by stamps alone: an
        // old digest mustn't cancel a verdict at upgrade.
        for document in [
            serde_json::json!({"id": "agent-watch-0123456789abcdef", "text": "d"}),
            serde_json::json!({"id": "agent-watch-tier0-0123456789abcdef-r1", "text": "d"}),
            serde_json::json!({"id": "agent-watch-jam-lane-1360", "text": "d", "supersede_key": "jam:lane"}),
            serde_json::json!({"id": "failed-digest-17800000000000000000-9", "text": "d", "failed_digest": true, "supersede_key": "failed-digest"}),
            serde_json::json!({"id": "x", "text": "d", "failed_digest": true}),
            serde_json::json!({"id": "x", "text": "d", "supersede_key": "pacing-tier0:lane", "pacing_tier": "status"}),
            serde_json::json!({"id": "x", "text": "d", "pacing_tier": "status"}),
            serde_json::json!({"id": "failed-digest-17800000000000000000-9", "text": "d"}),
            serde_json::json!({"id": "watch-duplicate-1780000000000-0", "text": "d"}),
            serde_json::json!({"id": "watch-1780000000", "text": "d"}),
            // A null stamp is no stamp, in the typed item and in its
            // document alike.
            serde_json::json!({"id": "agent-watch-0123456789abcdef", "text": "d", "send_kind": null}),
        ] {
            assert_eq!(kind_of(document), SendKind::WatcherNotice);
        }
        // Restore notices, by ID and by stamps alone.
        for document in [
            serde_json::json!({"id": "restore-abcd1234-0123456789ab", "text": "n", "supersede_key": "restore-notice"}),
            serde_json::json!({"id": "restore-abcd1234", "text": "n"}),
            serde_json::json!({"id": "restore-imback-abcd1234-coordinator", "text": "n", "supersede_key": "restore-imback"}),
            serde_json::json!({"id": "restore-imback-abcd1234-0123456789ab-coordinator", "text": "n"}),
            serde_json::json!({"id": "restore-abcd1234-0123456789ab", "text": "n"}),
            serde_json::json!({"id": "x", "text": "n", "supersede_key": "restore-notice"}),
        ] {
            assert_eq!(kind_of(document), SendKind::Restore);
        }
        // Restore's own work stays work, and so does everything else
        // the exception doesn't name.
        for document in [
            serde_json::json!({"id": "restore-fresh-abcdef12", "text": "w"}),
            serde_json::json!({"id": "restore-catchup-abcd1234-lane", "text": "w", "supersede_key": "restore-catchup"}),
            serde_json::json!({"id": "restore-brief-abcd1234-lane", "text": "w", "supersede_key": "restore-brief"}),
            // Prefixes nobody produced, however close they sit to
            // one that somebody did.
            serde_json::json!({"id": "restore-teams", "text": "w"}),
            serde_json::json!({"id": "restore-unknown-lane", "text": "w"}),
            serde_json::json!({"id": "restore-abcd123", "text": "w"}),
            serde_json::json!({"id": "restore-abcd1234-xyz", "text": "w"}),
            serde_json::json!({"id": "restore-imback-coordinator", "text": "w"}),
            serde_json::json!({"id": "watch-settings-1780000000", "text": "w"}),
            serde_json::json!({"id": "watch-duplicate-x-0", "text": "w"}),
            serde_json::json!({"id": "watch-", "text": "w"}),
            serde_json::json!({"id": "agent-watch-", "text": "w"}),
            serde_json::json!({"id": "failed-digest-raw", "text": "w"}),
            serde_json::json!({"id": "failed-digest-123-4", "text": "w"}),
            serde_json::json!({"id": "x", "text": "w", "supersede_key": "pacing-tier0:"}),
            serde_json::json!({"id": "chat-abc", "text": "w"}),
            serde_json::json!({"id": "tick-1", "text": "w", "supersede_key": "tick-hub:harness", "pacing_tier": "update"}),
            serde_json::json!({"text": "w"}),
        ] {
            assert_eq!(kind_of(document), SendKind::Ordinary);
        }
        // An explicit kind beats every unstamped shape, and an
        // unknown one counts as unknown work rather than a guess.
        assert_eq!(
            document_send_kind(&serde_json::json!({
                "id": "agent-watch-x", "send_kind": "brief"
            })),
            SendKind::Brief
        );
        assert_eq!(
            document_send_kind(&serde_json::json!({
                "id": "agent-watch-x", "send_kind": "from-the-future"
            })),
            SendKind::Unknown
        );
        assert_eq!(
            SendKind::effective(Some(SendKind::Goal), Some("agent-watch-x"), &Map::new()),
            SendKind::Goal
        );
    }

    #[test]
    fn an_unknown_stamp_never_makes_an_item_unreadable() {
        // A kind a newer build adds, and every shape that isn't a
        // string: the item loads, counts as work, and its document
        // answers the same way, so no reader can bury it.
        for stamp in [
            serde_json::json!("from-the-future"),
            serde_json::json!(""),
            serde_json::json!(7),
            serde_json::json!(true),
            serde_json::json!(["brief"]),
            serde_json::json!({"kind": "brief"}),
        ] {
            let document = serde_json::json!({
                "id": "agent-watch-0123456789abcdef", "text": "t", "send_kind": stamp
            });
            let item: QueueItem = serde_json::from_value(document.clone())
                .unwrap_or_else(|error| panic!("{document} must load: {error}"));
            assert_eq!(item.send_kind, Some(SendKind::Unknown), "{document}");
            assert_eq!(item.effective_send_kind(), SendKind::Unknown);
            assert!(item.effective_send_kind().work_bearing(), "{document}");
            assert_eq!(document_send_kind(&document), SendKind::Unknown);
            assert_eq!(
                serde_json::from_value::<SendKind>(document["send_kind"].clone()).unwrap(),
                SendKind::Unknown
            );
            // Writing it back claims no producer, and the written
            // word reads as unknown again instead of settling into
            // a kind nobody proved.
            let written = serde_json::to_value(&item).unwrap();
            assert_eq!(written["send_kind"], "unknown", "{document}");
            let again: QueueItem = serde_json::from_value(written).unwrap();
            assert_eq!(again.send_kind, Some(SendKind::Unknown));
        }
        // Producers still have exactly the fifteen to choose from.
        assert_eq!(SendKind::ALL.len(), 15);
        assert!(!SendKind::ALL.contains(&SendKind::Unknown));
        assert_eq!(SendKind::parse("unknown"), None);
        assert_eq!(SendKind::Unknown.as_str(), "unknown");
        // The schema says what the reader does: any string, with
        // the known kinds documented as examples and no closed
        // list a newer stamp could fall out of.
        let schema = generated_schemas()
            .into_iter()
            .find(|(stem, _)| *stem == "queue-item")
            .unwrap()
            .1;
        assert_eq!(
            schema["$defs"]["SendKind"],
            serde_json::json!({
                "description": SEND_KIND_DESCRIPTION,
                "examples": SendKind::ALL.map(SendKind::as_str),
                "type": "string",
            })
        );
        assert_eq!(
            schema["properties"]["send_kind"]["anyOf"][0]["$ref"],
            "#/$defs/SendKind"
        );
    }

    #[test]
    fn the_delivery_order_schema_is_as_strict_as_the_runtime() {
        let schema = generated_schemas()
            .into_iter()
            .find(|(stem, _)| *stem == "queue-item")
            .unwrap()
            .1;
        let field = &schema["properties"]["delivery_order"];
        assert!(
            field.get("anyOf").is_none(),
            "null is malformed, not absent: {field}"
        );
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("delivery_order")));
        for variant in schema["$defs"]["DeliveryOrder"]["oneOf"]
            .as_array()
            .unwrap()
        {
            assert_eq!(variant["additionalProperties"], serde_json::json!(false));
        }
        let order = &schema["$defs"]["DeliveryOrder"]["oneOf"];
        assert_eq!(
            order[0]["properties"]["sequence"]["maximum"],
            4294967295_u64
        );
        assert!(order[1]["properties"]["id"]["pattern"]
            .as_str()
            .is_some_and(|pattern| pattern.contains("A-Za-z0-9")));
    }
}
