//! A bridge's event sinks: a small JSON record of every message it posts, every reaction it
//! adds, and, where a sink asks for it, a wake when its published binding health changes or
//! a snapshot of its short references, delivered to configured HTTP endpoints.
//! `#708 vt-live-push`, `#3060 chat-authorship-events`, `#3196 chat-short-refs-push`.
//!
//! # Why
//!
//! A reader of the conversation through another program (a web client keeping its own copy, a
//! search index) learns of the bridge's own posts only by reading the provider, and a reader whose
//! provider reads are rate-limited learns of them minutes late. A provider's event stream, tailed
//! as a person, leaves other bots' posts out. The bridge knows the instant it posted: it tells
//! each sink, which applies the record as the provider's own event would be applied, and keeps
//! reading the provider only to reconcile.
//!
//! # Configuration
//!
//! `event-sinks.json` in the bridge's state directory, private to its owner. Absent means no
//! sinks. `chat run` loads it once at start for its transport, delivery worker, and
//! binding-health and short-reference publishers, so an edit alone wakes nobody; kinds, names,
//! URL, token path, and caps change at restart. Token contents at the startup path are read
//! per delivery. A later command, bang, relay, or trace transport opened beside it can still read an edited
//! file for posts, which the startup worker may not serve until restart.
//!
//! ```json
//! {
//!   "version": 1,
//!   "sender": {"id": "U0BRIDGE01", "name": "bridge", "bot": true},
//!   "sinks": [{
//!     "name": "reader",
//!     "url": "https://reader.example:8422/api/v1/live/tail",
//!     "token_file": "event-sink-reader.token",
//!     "kinds": ["message.posted", "reaction.added"]
//!   }]
//! }
//! ```
//!
//! `sender` is the bridge's own identity at the provider, as a reader of the provider would name
//! the author of its posts; a sink may need it to file a post under the same author a later read
//! will name. `token_file` is relative to the state directory and must be private (mode 0600): its
//! one line is sent as `Authorization: Bearer`, never in an argument a process listing shows.
//! `kinds` chooses the records: `message.posted` (every post: replies, top-level fallbacks, root
//! messages) and `reaction.added` (every reaction the bridge ensured, its ✅ and ❌ as much as its
//! 👀, also when the provider found it already there, since an earlier attempt may have added it
//! and lost the answer; a sink takes it as present, not as one more), and `binding.changed` (one
//! wake per changed binding-health revision the running bridge publishes), and
//! `short_refs.snapshot` (the whole short-reference document of one channel, offered by the
//! running bridge at its first check, on a change, and on a slow heartbeat). The wake and the
//! snapshot are explicit opt-in with no default change: a sink takes one only where its `kinds`
//! list names it, so an older configuration simply takes neither. Optional per sink:
//! `max_queued` (records kept while the sink cannot be reached; default 1000, oldest dropped),
//! `max_age_seconds` (older records are dropped; default 900, which is as
//! long as a reader applying pushes usually takes one as news), and `curl` (`executable` and extra
//! `arguments`, for a CA bundle or a proxy; default `curl` on `PATH`).
//!
//! # The record
//!
//! ```json
//! {"schema": "agentctl.chat-event.v1", "event_id": "message.posted:<uuid>",
//!  "kind": "message.posted", "at": "2026-10-30T16:25:17.953Z", "bridge": "coordinator",
//!  "channel_id": "C0CHANNEL1", "message_id": "C0CHANNEL1/messages/1793377517.953000",
//!  "thread_id": "C0CHANNEL1/threads/1793377304.077519", "text": "…", "text_format": "markdown",
//!  "sender": {"id": "U0BRIDGE01", "name": "bridge", "bot": true},
//!  "author": {"kind": "agent", "origin": "command_reply", "agent": "lane-a",
//!             "generation": "sha256:0123456789ab"},
//!  "binding_id": null, "reply_ordinal": 2,
//!  "replied_to_message_id": "C0CHANNEL1/messages/1793377304.077519"
//! }
//! ```
//!
//! The four authorship keys are additive in this schema (#3060): a new producer always sends
//! `author`, `binding_id`, `reply_ordinal`, and `replied_to_message_id`, null where nothing was
//! proved, and their absence means an older producer and reads unknown. The stamp is the proof
//! in hand where the words were written, never the current binding or the bridge label, which
//! stays a current target name and no identity. Queue proof for a message does not judge the
//! stamp, so author keys, and a future key beside them, ride through in the proved bytes; the
//! consumer checks the stamp and refuses at most the stamp. A reaction record carries `emoji`
//! (the configured reaction) in place of `text` and `thread_id`, and no author. `event_id` is
//! stable across the bridge's own retries of the operation, so a sink deduplicates by it.
//!
//! A wake is the whole of its shape, and only the running bridge's binding-health publisher
//! queues one, after it writes a revision that differs from the one this process last wrote:
//!
//! ```json
//! {"schema": "agentctl.chat-event.v1", "event_id": "binding.changed:<fresh uuid>",
//!  "kind": "binding.changed", "at": "2026-12-15T10:00:00.000Z", "bridge": "lane-a",
//!  "channel_ids": ["C0CHANNEL1"], "revision": "sha256:<64 lowercase hex>"}
//! ```
//!
//! No rows, paths, tokens, text, or sender ride in it. The channels, revision, and label come
//! from the document just written, never a config reread; outside 1 to 256 channels of 1 to
//! 2048 bytes each, or the label and revision bounds, the sink logs and queues no wake, and it
//! never truncates a list. The wake is only a knock to reread `binding-health.json`: poll stays
//! truth, and one queue and its count and age bounds serve every kind. Health is written
//! before queueing. Queueing is synchronous on the owner loop: per opted-in sink, one synced
//! file, one queue listing, any cap removals, and at most one dropped-count rewrite. A wake
//! never waits for the dropped-count lock; if it is busy the wake stands and trimming waits
//! for a later enqueue. A lock that cannot be taken for any other reason (a link, a pipe, a
//! wrong owner, an unopenable file) disables no cap: the excess oldest still go, logged
//! uncounted, for a post as for a wake. A stalled filesystem, a huge queue, or many sinks
//! can still delay the loop, so no wall-time bound stands. Upgrade the consumer first, then
//! each bridge (author keys need no config), then add `binding.changed` to a sink and restart that
//! bridge: an edit alone wakes nobody, and the new kind in an older bridge's
//! config fails the whole sinks file, with a log line and every sink off.
//!
//! A short-reference snapshot is the one record that carries state rather than news, and only
//! the running bridge's short-reference publisher queues one (#3196 chat-short-refs-push):
//!
//! ```json
//! {"schema": "agentctl.chat-event.v1", "event_id": "short_refs.snapshot:<fresh uuid>",
//!  "kind": "short_refs.snapshot", "at": "2026-12-16T10:00:00.000Z", "bridge": "lane-a",
//!  "channel_id": "C0CHANNEL1", "revision": "sha256:<64 lowercase hex>",
//!  "document": {"schema": "agentctl-short-refs/v1",
//!    "threads": [{"n": 60, "channel": "C0CHANNEL1", "root_ts": "1793377304.077519",
//!                 "root_message": "1793377304.077519"}],
//!    "messages": [{"n": 120, "channel": "C0CHANNEL1", "message": "1793377517.953000",
//!                  "thread_root_ts": "1793377304.077519"}]}
//! }
//! ```
//!
//! The document is the bridge's published `agentctl-short-refs/v1` for that one channel, built
//! field by field, so no text, sender, request key, token or unknown key can ride in it; an
//! empty channel sends an empty document, which is how a consumer learns what to clear. Whole
//! is what makes this queue safe for it: a snapshot dropped past the age or count bound is
//! healed by the next check's change or heartbeat, where an incremental record would leave a
//! hole nothing fills. The channel is the key, because the bridge label is a current target
//! name and no identity, arrival order wins within one sink's queue, and the revision is only
//! there so a consumer can skip a rewrite. A record past 1 MiB, a damaged document, a
//! duplicate number or an entry outside its bound logs and queues nothing; nothing is ever
//! truncated to fit. A snapshot queues on the owner loop and never waits for the dropped-count
//! lock, as a wake doesn't. It's far larger than a message record, so the intended shape is a
//! second sink on its own route with its own caps. Upgrade the consumer first, then the bridge,
//! then add the kind and restart: the new kind in an older bridge's config fails the whole sinks
//! file, which would take a live message sink down with it.
//!
//! # Delivery
//!
//! Recording never fails the operation it records, but local queueing is synchronous and
//! can delay it; HTTP delivery runs in the worker. The record is written to
//! `event-sinks/<sink>/queue/` (one file each, oldest first) and the running bridge's delivery
//! worker posts it with `curl`, one at a time per sink, in order. A 2xx answer delivers it; a
//! 400, 413, 415 or 422 refuses it for good, and it is dropped; anything else (no
//! answer, 401, 403, 404, 429, 5xx, or a `curl` that exits nonzero or outlives its bound) is
//! retried with a growing pause, up to five minutes. Agentctl, not `curl`, reads a queued record
//! (#3047 chat-event-sink-state-failures): only a file with a name this module writes, regular,
//! unlinked and holding a record of this schema is posted, from the proved bytes, so a record
//! that vanished from a snapshot is skipped, never empty-posted, and a damaged entry is logged
//! once beside the good records behind it. A drop is counted in
//! `event-sinks/<sink>/dropped.json` only when its removal succeeded and the short per-sink
//! count lock could be taken, so a reader of the sink can tell a gap from a quiet bridge.
//! Where it cannot be taken for a reason other than a wake finding it busy, the removal
//! still stands and is logged uncounted, and a crash between cap removals and their count
//! rewrite can lose that batch, so the count can understate a gap.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::chat_runtime::PostContext;

/// The configuration file, in the bridge's state directory.
pub const SINKS_FILE: &str = "event-sinks.json";
/// The directory of every sink's queue and counts, in the bridge's state directory.
pub const SINKS_DIRECTORY: &str = "event-sinks";
/// The record's schema name.
pub const SCHEMA: &str = "agentctl.chat-event.v1";

const DEFAULT_MAX_QUEUED: usize = 1000;
const DEFAULT_MAX_AGE_SECONDS: u64 = 900;
const MAX_TOKEN_BYTES: u64 = 4096;
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_DROPPED_BYTES: u64 = 64 * 1024;
const CURL_MAX_TIME_SECONDS: u64 = 15;
/// The delivery child's whole bound, past `--max-time`: real `curl` can outlive that flag
/// (a pipe for a body did), and a configured wrapper may ignore it altogether (#3047).
const CURL_WAIT: Duration = Duration::from_secs(CURL_MAX_TIME_SECONDS + 5);
/// `curl` is asked for a three-digit code and at most a short error; more is drained and dropped.
const CURL_OUTPUT_BYTES: usize = 64 * 1024;
/// How often the worker looks for records another process queued.
const POLL: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// A `binding.changed` wake's channel bound (#3060): the configured list whole, or no wake.
const MAX_WAKE_CHANNELS: usize = 256;
const MAX_WAKE_CHANNEL_BYTES: usize = 2048;
/// The schema of the short-reference document a snapshot carries (#3196).
const SHORT_REFS_SCHEMA: &str = "agentctl-short-refs/v1";
/// The most bytes one `short_refs.snapshot` record may hold (#3196). A bridge retaining its
/// whole request bound publishes well under half of this, and the consumer's own body cap is
/// the same bound, so a record this module queues is never refused for its size alone.
const MAX_SHORT_REFS_RECORD_BYTES: usize = 1024 * 1024;
/// The most entries one list of a snapshot's document may hold (#3196): past the requests and
/// aliases a bridge can retain, so a real document never meets it.
const MAX_SHORT_REFS_ENTRIES: usize = 8192;

/// Which records a sink takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Kind {
    /// Every message the bridge posted.
    #[serde(rename = "message.posted")]
    MessagePosted,
    /// Every reaction the bridge ensured.
    #[serde(rename = "reaction.added")]
    ReactionAdded,
    /// One wake per changed binding-health revision the running
    /// bridge publishes. Explicit opt-in only (#3060): no default
    /// names it, so an older configuration takes none.
    #[serde(rename = "binding.changed")]
    BindingChanged,
    /// The whole short-reference document of one channel, offered
    /// by the running bridge's publisher. Explicit opt-in only
    /// (#3196): no default names it, so an older configuration
    /// takes none.
    #[serde(rename = "short_refs.snapshot")]
    ShortRefsSnapshot,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::MessagePosted => "message.posted",
            Self::ReactionAdded => "reaction.added",
            Self::BindingChanged => "binding.changed",
            Self::ShortRefsSnapshot => "short_refs.snapshot",
        }
    }
}

/// One nonempty bounded word holding no control, as a wake's `at`
/// and `bridge` must stand, at the producer and in the queue alike.
fn bounded_no_control(value: &str, maximum: usize) -> bool {
    (1..=maximum).contains(&value.len()) && !value.chars().any(char::is_control)
}

/// A wake's channel list whole: 1 to [`MAX_WAKE_CHANNELS`] ids of 1
/// to [`MAX_WAKE_CHANNEL_BYTES`] bytes each. Nothing is truncated
/// to fit, because a shortened list would wake the wrong readers.
fn wake_channels_in_bound(channels: &[&str]) -> bool {
    (1..=MAX_WAKE_CHANNELS).contains(&channels.len())
        && channels.iter().collect::<BTreeSet<_>>().len() == channels.len()
        && channels.iter().all(|channel| {
            (1..=MAX_WAKE_CHANNEL_BYTES).contains(&channel.len())
                && !channel.chars().any(char::is_control)
        })
}

/// A binding-health revision in its published form: `sha256:` and
/// 64 lowercase hex digits, never a free-form word.
fn revision_in_form(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// Whether `value` is a timestamp in its canonical form, as the
/// bridge publishes one: a merely parseable one isn't a document
/// this module wrote.
fn canonical_ts_in_form(value: &str) -> bool {
    crate::chat_links::canonical_ts(value).as_deref() == Some(value)
}

/// A message id as `short-refs.json` holds it: a canonical Slack `ts`, or a Discord snowflake (#694).
/// The publisher rebuilds its entries by this same rule (#3510
/// discord-short-links), so a document it offers is one this proof and
/// the consumer both take — they once disagreed, and Discord snapshots
/// went nowhere.
pub(crate) fn short_ref_id_in_form(value: &str) -> bool {
    canonical_ts_in_form(value) || crate::chat_links::is_snowflake(value)
}

/// Prove one list of a short-reference document (#3196): at most
/// [`MAX_SHORT_REFS_ENTRIES`] entries, each an object naming a
/// number from 1, the record's own channel, and ids in form
/// under `timestamps`, with no number twice. Unknown
/// keys aren't read here and ride through in the proved bytes, as
/// they do for every kind. A refusal names the field and the rule,
/// never a value.
fn prove_short_refs_entries(
    document: &serde_json::Map<String, Value>,
    list: &str,
    channel: &str,
    timestamps: [&str; 2],
) -> Result<(), String> {
    let entries = document
        .get(list)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("its document {list} is not one list"))?;
    if entries.len() > MAX_SHORT_REFS_ENTRIES {
        return Err(format!("its document {list} is outside its bound"));
    }
    let mut numbers = BTreeSet::new();
    for entry in entries {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("its document {list} holds an entry that is not one object"))?;
        let number = entry
            .get("n")
            .and_then(Value::as_u64)
            .filter(|number| *number >= 1)
            .ok_or_else(|| format!("its document {list} holds a number outside its bound"))?;
        if !numbers.insert(number) {
            return Err(format!("its document {list} holds one number twice"));
        }
        if entry.get("channel").and_then(Value::as_str) != Some(channel) {
            return Err(format!(
                "its document {list} holds an entry of another channel"
            ));
        }
        for field in timestamps {
            if !entry
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(short_ref_id_in_form)
            {
                return Err(format!(
                    "its document {list} holds a {field} that is neither a canonical timestamp nor a snowflake"
                ));
            }
        }
    }
    Ok(())
}

/// Prove the v1 document a snapshot of `channel` carries (#3196),
/// at the producer and in the queue alike, so a record this module
/// queues is one its own worker would post.
fn prove_short_refs_document(channel: &str, document: &Value) -> Result<(), String> {
    let document = document
        .as_object()
        .ok_or_else(|| "its document is not one object".to_owned())?;
    if document.get("schema").and_then(Value::as_str) != Some(SHORT_REFS_SCHEMA) {
        return Err(format!("its document schema is not {SHORT_REFS_SCHEMA}"));
    }
    prove_short_refs_entries(document, "threads", channel, ["root_ts", "root_message"])?;
    prove_short_refs_entries(document, "messages", channel, ["message", "thread_root_ts"])
}

/// The bridge's own identity at the provider, as the configuration names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Sender {
    /// The provider's id of the account the bridge posts as.
    #[serde(default)]
    pub id: Option<String>,
    /// The name a reader shows for it.
    #[serde(default)]
    pub name: Option<String>,
    /// Whether that account is a bot.
    #[serde(default = "yes")]
    pub bot: bool,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

fn yes() -> bool {
    true
}

/// How a sink is reached with `curl`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Curl {
    /// The `curl` executable; `curl` on `PATH` when absent.
    #[serde(default)]
    pub executable: Option<PathBuf>,
    /// Extra arguments, before the ones the worker gives.
    #[serde(default)]
    pub arguments: Vec<String>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

/// One configured sink.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SinkConfig {
    /// Lowercase letters, digits and hyphens: the name of its directory.
    pub name: String,
    /// Where each record is posted.
    pub url: String,
    /// The bearer token's file, relative to the state directory.
    pub token_file: PathBuf,
    /// The records it takes.
    pub kinds: Vec<Kind>,
    /// Records kept while it cannot be reached.
    #[serde(default = "default_max_queued")]
    pub max_queued: usize,
    /// How old a record may grow before it is dropped, in seconds.
    #[serde(default = "default_max_age_seconds")]
    pub max_age_seconds: u64,
    /// How it is reached.
    #[serde(default)]
    pub curl: Curl,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

fn default_max_queued() -> usize {
    DEFAULT_MAX_QUEUED
}

fn default_max_age_seconds() -> u64 {
    DEFAULT_MAX_AGE_SECONDS
}

/// `event-sinks.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SinksFile {
    /// Always 1.
    pub version: u32,
    /// The bridge's own identity at the provider.
    #[serde(default)]
    pub sender: Sender,
    /// The sinks.
    #[serde(default)]
    pub sinks: Vec<SinkConfig>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

impl SinksFile {
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("version {} is not 1", self.version));
        }
        let mut names = std::collections::BTreeSet::new();
        for sink in &self.sinks {
            let slug = !sink.name.is_empty()
                && sink.name.len() <= 64
                && sink
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !slug {
                return Err(format!(
                    "sink name {:?} is not lowercase letters, digits and hyphens",
                    sink.name
                ));
            }
            if !names.insert(sink.name.as_str()) {
                return Err(format!("sink name {:?} is used twice", sink.name));
            }
            if !http_url(&sink.url) {
                return Err(format!("sink {:?}: url must be an http(s) URL", sink.name));
            }
            if sink.token_file.as_os_str().is_empty()
                || sink.token_file.is_absolute()
                || sink
                    .token_file
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return Err(format!(
                    "sink {:?}: token_file must be a plain path inside the state directory",
                    sink.name
                ));
            }
            if sink.kinds.is_empty() {
                return Err(format!("sink {:?}: kinds is empty", sink.name));
            }
            if sink.max_queued == 0 {
                return Err(format!(
                    "sink {:?}: max_queued must be at least 1",
                    sink.name
                ));
            }
        }
        Ok(())
    }
}

/// An http(s) URL with a host and nothing `curl`'s configuration or a request line cannot carry
/// as written (#3047). Deliberately no more: the port, path and query are `curl`'s to judge, so
/// a URL this module used to accept and `curl` can use still loads.
fn http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\\')
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // The host is what follows any user information, without its port.
    let host = authority.rsplit('@').next().unwrap_or_default();
    match host.strip_prefix('[') {
        // A bracketed literal names a host only when something stands inside the brackets.
        Some(literal) => literal
            .split(']')
            .next()
            .is_some_and(|inside| !inside.is_empty() && literal.len() > inside.len()),
        None => !host.split(':').next().unwrap_or_default().is_empty(),
    }
}

/// A bridge's sinks, as its state directory configures them.
#[derive(Debug)]
pub struct EventSink {
    root: PathBuf,
    bridge: String,
    config: SinksFile,
    /// Each sink's standing queue problems, as last reported, so a damaged entry the worker
    /// looks at every second is logged once and again only when it goes and returns (#3047).
    reported: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

/// The one name counter of this process, however many times it
/// loads its sinks. A per-load counter would start again at zero,
/// so a wake the publisher queued through a fresh load could name
/// the file a post queued in the same millisecond and rename over
/// it (#3060).
static WRITER_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The pid and a per-process counter keep two writers' file names apart.
fn unique_suffix(counter: &AtomicU64) -> String {
    format!(
        "{:010}-{:020}",
        std::process::id(),
        counter.fetch_add(1, Ordering::Relaxed)
    )
}

impl EventSink {
    /// The sinks `root`'s `event-sinks.json` configures for the bridge `bridge`, or `None` when it
    /// configures none. A file that cannot be read or is malformed is reported on stderr and
    /// configures none: recording must never stop the bridge.
    pub fn load(root: &Path, bridge: &str) -> Option<Arc<Self>> {
        let path = root.join(SINKS_FILE);
        let config = match read_config(&path) {
            Ok(Some(config)) => config,
            Ok(None) => return None,
            Err(error) => {
                eprintln!(
                    "agentctl: chat event sinks are off: {} could not be used: {error}",
                    path.display()
                );
                return None;
            }
        };
        if config.sinks.is_empty() {
            return None;
        }
        Some(Arc::new(Self {
            root: root.to_path_buf(),
            bridge: bridge.to_owned(),
            config,
            reported: Mutex::new(BTreeMap::new()),
        }))
    }

    /// The configuration in use.
    #[must_use]
    pub fn config(&self) -> &SinksFile {
        &self.config
    }

    fn sink_dir(&self, sink: &SinkConfig) -> PathBuf {
        self.root.join(SINKS_DIRECTORY).join(&sink.name)
    }

    fn sender_json(&self) -> Value {
        let sender = &self.config.sender;
        json!({"id": sender.id, "name": sender.name, "bot": sender.bot})
    }

    /// Record that the bridge posted `message_id` in `channel_id` (in `thread_id`, when it
    /// answered in a thread) with `text`, under the operation's stable `request_id`. The
    /// four authorship keys always stand (#3060), null where `context` proved nothing, so
    /// their absence means an older producer alone. One shape for every provider: no
    /// provider is guessed from an id, and the bridge label and sender stay as they were.
    pub fn record_posted(
        &self,
        channel_id: &str,
        message_id: &str,
        thread_id: Option<&str>,
        text: &str,
        request_id: &str,
        context: &PostContext,
    ) {
        let mut record = self.record(Kind::MessagePosted, request_id, channel_id, message_id);
        record["thread_id"] = json!(thread_id);
        record["text"] = json!(text);
        record["text_format"] = json!("markdown");
        record["sender"] = self.sender_json();
        record["author"] = context.author_value();
        record["binding_id"] = json!(context.binding_id());
        record["reply_ordinal"] = json!(context.reply_ordinal());
        record["replied_to_message_id"] = json!(context.replied_to_message_id());
        self.enqueue(Kind::MessagePosted, &record);
    }

    /// Queue one `binding.changed` wake for each sink that asked for it, naming the
    /// `label`, `channel_ids`, and `revision` of the document just written (#3060),
    /// never this startup sink's target. Duplicate channels stand once.
    /// Only the running bridge's publisher calls this, once per changed revision it
    /// wrote; no CLI write does. A label outside 1 to 128 bytes or holding a control, a
    /// channel list outside its bound, a revision outside its form, or no fresh UUID to
    /// mint logs and queues nothing: the list is never truncated, a revision alone is
    /// never the id, because facts can leave and return to an earlier revision, and
    /// health never fails for a sink. No sink opted in is quiet, and mints nothing.
    /// An enqueue failure logs and loses that wake; poll catches it.
    pub fn record_binding_changed(&self, label: &str, channel_ids: &[String], revision: &str) {
        if !self
            .config
            .sinks
            .iter()
            .any(|sink| sink.kinds.contains(&Kind::BindingChanged))
        {
            return;
        }
        // Bound the list as written first, then stand duplicates
        // once, in configured order.
        let mut seen = BTreeSet::new();
        let channels: Vec<&str> = channel_ids
            .iter()
            .map(String::as_str)
            .filter(|channel| seen.insert(*channel))
            .collect();
        if channel_ids.len() > MAX_WAKE_CHANNELS
            || !bounded_no_control(label, 128)
            || !wake_channels_in_bound(&channels)
            || !revision_in_form(revision)
        {
            eprintln!(
                "agentctl: chat event sinks queued no binding.changed wake: the bridge \
                 label, the channel list ({} ids), or the revision is outside its bound",
                channel_ids.len()
            );
            return;
        }
        let operation = match crate::chat_runtime::random_operation_uuid() {
            Ok(operation) => operation,
            Err(error) => {
                eprintln!(
                    "agentctl: chat event sinks queued no binding.changed wake: no fresh \
                     operation id could be minted: {error}"
                );
                return;
            }
        };
        let record = json!({
            "schema": SCHEMA,
            "event_id": format!("{}:{operation}", Kind::BindingChanged.as_str()),
            "kind": Kind::BindingChanged.as_str(),
            "at": rfc3339_millis(crate::chat_runtime::unix_millis()),
            "bridge": label,
            "channel_ids": channels,
            "revision": revision,
        });
        self.enqueue(Kind::BindingChanged, &record);
    }

    /// Whether any configured sink asked for short-reference snapshots, so the
    /// publisher can do no work at all where none did (#3196).
    pub(crate) fn takes_short_refs(&self) -> bool {
        self.config
            .sinks
            .iter()
            .any(|sink| sink.kinds.contains(&Kind::ShortRefsSnapshot))
    }

    /// Queue one `short_refs.snapshot` for each sink that asked for it, naming the
    /// `label` the bridge serves now, the `channel` the document belongs to, its
    /// `revision`, and the v1 `document` itself (#3196). Only the running bridge's
    /// publisher calls this; no CLI write does. A label or channel outside its bound,
    /// a revision outside its form, a document the queue proof wouldn't accept, a
    /// record past [`MAX_SHORT_REFS_RECORD_BYTES`], or no fresh UUID to mint logs and
    /// queues nothing, and nothing is ever truncated to fit. Neither refusal nor an
    /// enqueue failure is the bridge's problem: the publisher's next change or
    /// heartbeat offers the whole document again. No sink opted in is quiet, and
    /// mints nothing.
    pub fn record_short_refs_snapshot(
        &self,
        label: &str,
        channel: &str,
        revision: &str,
        document: &Value,
    ) {
        if !self.takes_short_refs() {
            return;
        }
        if !bounded_no_control(label, 128)
            || !bounded_no_control(channel, MAX_WAKE_CHANNEL_BYTES)
            || !revision_in_form(revision)
        {
            eprintln!(
                "agentctl: chat event sinks queued no short_refs.snapshot: the bridge \
                 label, the channel, or the revision is outside its bound"
            );
            return;
        }
        if let Err(why) = prove_short_refs_document(channel, document) {
            eprintln!("agentctl: chat event sinks queued no short_refs.snapshot: {why}");
            return;
        }
        let operation = match crate::chat_runtime::random_operation_uuid() {
            Ok(operation) => operation,
            Err(error) => {
                eprintln!(
                    "agentctl: chat event sinks queued no short_refs.snapshot: no fresh \
                     operation id could be minted: {error}"
                );
                return;
            }
        };
        let record = json!({
            "schema": SCHEMA,
            "event_id": format!("{}:{operation}", Kind::ShortRefsSnapshot.as_str()),
            "kind": Kind::ShortRefsSnapshot.as_str(),
            "at": rfc3339_millis(crate::chat_runtime::unix_millis()),
            "bridge": label,
            "channel_id": channel,
            "revision": revision,
            "document": document,
        });
        let bytes = record.to_string().len();
        if bytes > MAX_SHORT_REFS_RECORD_BYTES {
            eprintln!(
                "agentctl: chat event sinks queued no short_refs.snapshot: the record is \
                 {bytes} bytes, past {MAX_SHORT_REFS_RECORD_BYTES}"
            );
            return;
        }
        self.enqueue(Kind::ShortRefsSnapshot, &record);
    }

    /// Record that the bridge added `emoji` to `message_id` in `channel_id`.
    pub fn record_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
        request_id: &str,
    ) {
        let mut record = self.record(Kind::ReactionAdded, request_id, channel_id, message_id);
        record["emoji"] = json!(emoji);
        record["sender"] = self.sender_json();
        self.enqueue(Kind::ReactionAdded, &record);
    }

    fn record(&self, kind: Kind, operation: &str, channel_id: &str, message_id: &str) -> Value {
        json!({
            "schema": SCHEMA,
            "event_id": format!("{}:{operation}", kind.as_str()),
            "kind": kind.as_str(),
            "at": rfc3339_millis(crate::chat_runtime::unix_millis()),
            "bridge": self.bridge,
            "channel_id": channel_id,
            "message_id": message_id,
        })
    }

    fn enqueue(&self, kind: Kind, record: &Value) {
        for sink in self
            .config
            .sinks
            .iter()
            .filter(|sink| sink.kinds.contains(&kind))
        {
            if let Err(error) = self.enqueue_one(sink, record, kind) {
                eprintln!(
                    "agentctl: chat event sink {:?} could not queue a {} record: {error}",
                    sink.name,
                    kind.as_str()
                );
            }
        }
    }

    fn enqueue_one(&self, sink: &SinkConfig, record: &Value, kind: Kind) -> io::Result<()> {
        let queue = made_dirs(&self.root, &[SINKS_DIRECTORY, &sink.name, "queue"])?;
        let name = format!(
            "{:020}-{}.json",
            crate::chat_runtime::unix_millis(),
            unique_suffix(&WRITER_COUNTER)
        );
        let temporary = queue.join(format!(".{name}.tmp"));
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode_private()
                .open(&temporary)?;
            file.write_all(record.to_string().as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&temporary, queue.join(&name))?;
        let queued = queued(&queue)?;
        let excess = queued.len().saturating_sub(sink.max_queued);
        if excess == 0 {
            return Ok(());
        }
        // One lock and at most one count rewrite for the whole trim
        // (#3060). A wake never waits for it, so a busy lock alone
        // leaves the queue past the cap for a later enqueue; posts
        // keep the blocking lock. Any other lock error (a link, a
        // pipe, a wrong owner, an unopenable file) must not disable
        // the cap for good, so the excess oldest still go and that
        // batch is logged uncounted. A crash between removals and the
        // count loses that batch count too.
        let directory = self.sink_dir(sink);
        let (_lock, lock_error) = match sink_lock(
            &directory.join(".dropped.lock"),
            !matches!(kind, Kind::BindingChanged | Kind::ShortRefsSnapshot),
        ) {
            Ok(Some(lock)) => (Some(lock), None),
            Ok(None) => {
                eprintln!(
                    "agentctl: chat event sink {:?} left its queue past max_queued: \
                     the dropped-count lock is busy and a wake never waits for it",
                    sink.name
                );
                return Ok(());
            }
            Err(error) => (None, Some(error)),
        };
        let mut dropped = 0_u64;
        for oldest in queued.iter().take(excess) {
            // Only a removal that happened is a drop (#3047).
            match fs::remove_file(oldest) {
                Ok(()) => dropped = dropped.saturating_add(1),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => eprintln!(
                    "agentctl: chat event sink {:?} could not drop {} past max_queued: {error}",
                    sink.name,
                    oldest.display()
                ),
            }
        }
        if dropped > 0 {
            match lock_error {
                Some(error) => eprintln!(
                    "agentctl: chat event sink {:?} dropped {dropped} record(s) past \
                     max_queued uncounted: {error}",
                    sink.name
                ),
                None => {
                    if let Err(error) =
                        Self::count_dropped_under_lock(&directory, "the queue was full", dropped)
                    {
                        eprintln!(
                            "agentctl: chat event sink {:?} could not count {dropped} \
                             dropped record(s): {error}",
                            sink.name
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// Count one drop whose removal already succeeded. The worker and every command that
    /// queues past the cap write this count, so the read and the write stand under one short
    /// per-sink lock, taken for nothing else and holding no other lock's work: twenty
    /// concurrent counters used to leave two (#3047). A count file that is present but is not
    /// one object with a whole `dropped` is logged and left exactly as it stands, never
    /// rewritten as one, and the count saturates rather than panicking the worker or wrapping.
    /// Keys a newer agentctl added ride through.
    fn count_dropped(&self, sink: &SinkConfig, why: &str) {
        if let Err(error) = self.count_dropped_locked(sink, why) {
            eprintln!(
                "agentctl: chat event sink {:?} could not count a dropped record: {error}",
                sink.name
            );
        }
    }

    fn count_dropped_locked(&self, sink: &SinkConfig, why: &str) -> Result<(), String> {
        let directory =
            made_dirs(&self.root, &[SINKS_DIRECTORY, &sink.name]).map_err(|e| e.to_string())?;
        let Some(_lock) = sink_lock(&directory.join(".dropped.lock"), true)? else {
            return Err("the dropped-count lock is busy".to_owned());
        };
        Self::count_dropped_under_lock(&directory, why, 1)
    }

    fn count_dropped_under_lock(directory: &Path, why: &str, added: u64) -> Result<(), String> {
        let path = directory.join("dropped.json");
        let mut value = match read_regular(&path, Some(MAX_DROPPED_BYTES), false, None)? {
            None => json!({"dropped": 0}),
            Some(bytes) => {
                let held: Value =
                    chat_subscription_plugin::decode_strict_json(&bytes).map_err(|error| {
                        format!("{} is damaged and left in place: {error}", path.display())
                    })?;
                if !held.is_object() || held.get("dropped").and_then(Value::as_u64).is_none() {
                    return Err(format!(
                        "{} does not hold one whole dropped count and is left in place",
                        path.display()
                    ));
                }
                held
            }
        };
        let count = value["dropped"].as_u64().unwrap_or(0).saturating_add(added);
        value["dropped"] = json!(count);
        value["last_dropped_at"] = json!(rfc3339_millis(crate::chat_runtime::unix_millis()));
        value["last_reason"] = json!(why);
        crate::agent::atomic_json(&path, &value).map_err(|error| error.to_string())
    }

    /// Log `problems` for `sink` that the last look did not already name, and remember this
    /// look, so standing damage is said once and a repaired queue can be said again (#3047).
    fn report_problems(&self, sink: &SinkConfig, problems: BTreeSet<String>, log: &dyn Fn(String)) {
        let mut reported = self
            .reported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = reported.get(&sink.name).cloned().unwrap_or_default();
        let new: Vec<String> = problems.difference(&before).cloned().collect();
        reported.insert(sink.name.clone(), problems);
        drop(reported);
        for problem in new {
            log(problem);
        }
    }

    /// Post each due sink's oldest queued record, and as many after it as are delivered or
    /// refused for good, until one waits for a retry. `retry` holds each sink's pause and when it
    /// is next due, so a sink that cannot be reached holds back no other. Returns how long until
    /// the next sink is due, at most [`POLL`].
    pub fn deliver(&self, retry: &mut [Retry], log: &dyn Fn(String)) -> Duration {
        let now = std::time::Instant::now();
        for (index, sink) in self.config.sinks.iter().enumerate() {
            let state = &mut retry[index];
            if state.due.is_some_and(|due| due > now) {
                continue;
            }
            let queue = self.sink_dir(sink).join("queue");
            let mut problems = BTreeSet::new();
            let listed = state_dirs(&self.root, &[SINKS_DIRECTORY, &sink.name, "queue"], false)
                .and_then(|found| found.map_or(Ok(Vec::new()), |queue| queued(&queue)));
            let queued = match listed {
                Ok(queued) => queued,
                Err(error) => {
                    // An unreadable queue is not an empty one, and never a silent second
                    // repeated for ever (#3047).
                    problems.insert(format!(
                        "agentctl: chat event sink {:?} could not list {}: {error}",
                        sink.name,
                        queue.display()
                    ));
                    self.report_problems(sink, problems, log);
                    continue;
                }
            };
            for path in queued {
                if record_age(&path)
                    .is_some_and(|age| age > Duration::from_secs(sink.max_age_seconds))
                {
                    match fs::remove_file(&path) {
                        Ok(()) => {
                            self.count_dropped(sink, "it grew older than max_age_seconds");
                        }
                        // Gone from the snapshot is a move, counted by whoever moved it.
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => {
                            problems.insert(format!(
                                "agentctl: chat event sink {:?} could not drop the aged {}: {error}; not counted",
                                sink.name,
                                path.display()
                            ));
                        }
                    }
                    continue;
                }
                // Agentctl reads the record (#3047): `curl` empty-posts a missing, sealed or
                // directory body with the sink's own 2xx, and blocks on a pipe past its own
                // `--max-time`, so a path handed over is no proof at all.
                let record = match read_record(&path, sink) {
                    Ok(Some(record)) => record,
                    Ok(None) => continue,
                    Err(error) => {
                        problems.insert(format!(
                            "agentctl: chat event sink {:?} will not post the damaged {}: {error}",
                            sink.name,
                            path.display()
                        ));
                        continue;
                    }
                };
                match self.post(sink, &record) {
                    Posted::Delivered => {
                        match fs::remove_file(&path) {
                            Ok(()) => {}
                            // The cap may have counted it while its proved bytes were posting.
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                            Err(error) => {
                                problems.insert(format!(
                                    "agentctl: chat event sink {:?} delivered {} but could not remove it: {error}; it will be posted again and deduplicated by event_id",
                                    sink.name,
                                    path.display()
                                ));
                            }
                        }
                        *state = Retry::default();
                    }
                    Posted::Refused(status) => {
                        match fs::remove_file(&path) {
                            Ok(()) => {
                                self.count_dropped(sink, "the sink refused it");
                                log(format!(
                                    "agentctl: chat event sink {:?} refused a record for good (HTTP {status}); dropped",
                                    sink.name
                                ));
                            }
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                            Err(error) => {
                                problems.insert(format!(
                                    "agentctl: chat event sink {:?} refused {} for good (HTTP {status}) but could not remove it: {error}; not counted",
                                    sink.name,
                                    path.display()
                                ));
                            }
                        }
                        *state = Retry::default();
                    }
                    Posted::Retry(why) => {
                        if state.pause.is_zero() {
                            log(format!(
                                "agentctl: chat event sink {:?} could not take a record ({why}); retrying",
                                sink.name
                            ));
                        }
                        state.pause = if state.pause.is_zero() {
                            Duration::from_secs(1)
                        } else {
                            (state.pause * 2).min(MAX_BACKOFF)
                        };
                        state.due = Some(std::time::Instant::now() + state.pause);
                        break;
                    }
                }
            }
            self.report_problems(sink, problems, log);
        }
        let now = std::time::Instant::now();
        retry
            .iter()
            .filter_map(|state| state.due)
            .map(|due| due.saturating_duration_since(now))
            .fold(POLL, Duration::min)
    }

    fn post(&self, sink: &SinkConfig, record: &[u8]) -> Posted {
        self.post_within(sink, record, CURL_WAIT)
    }

    /// Post the proved `record` bytes, never a queue path `curl` would re-read (#3047). They
    /// are staged private under the sink's own `posting/`, where the cap (which removes only
    /// canonical queue names) cannot take them, and removed whatever the answer. A nonzero
    /// exit is a retry whatever code was printed, because a transfer `curl` itself calls
    /// failed may have printed a 2xx or a refusal on its way.
    fn post_within(&self, sink: &SinkConfig, record: &[u8], wait: Duration) -> Posted {
        let token = match read_token(&self.root.join(&sink.token_file)) {
            Ok(token) => token,
            Err(error) => return Posted::Retry(format!("the token file: {error}")),
        };
        let staged = match self.stage(sink, record) {
            Ok(staged) => staged,
            Err(error) => {
                return Posted::Retry(format!("the proved record could not be staged: {error}"))
            }
        };
        let posted = self.post_staged(sink, &token, &staged, wait);
        let _ = fs::remove_file(&staged);
        posted
    }

    fn stage(&self, sink: &SinkConfig, record: &[u8]) -> io::Result<PathBuf> {
        let directory = made_dirs(&self.root, &[SINKS_DIRECTORY, &sink.name, "posting"])?;
        let path = directory.join(format!(
            ".{:020}-{}.json.tmp",
            crate::chat_runtime::unix_millis(),
            unique_suffix(&WRITER_COUNTER)
        ));
        let written = (|| -> io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode_private()
                .open(&path)?;
            file.write_all(record)?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(path)
    }

    fn post_staged(&self, sink: &SinkConfig, token: &str, staged: &Path, wait: Duration) -> Posted {
        // A configuration names the staged file as text, so only a path it can name exactly
        // may ride in one (#3047). A registry or a followed link can put the state outside
        // UTF-8 however `--bridge-state` arrives, and real `curl` empty-posts the missing
        // file a replacement character names, and the truncated file a newline names, each
        // with exit 0: a 2xx would then delete a record it never read. The record waits.
        let Some(staged_path) = staged.to_str() else {
            return Posted::Retry(format!(
                "the staged record's path {staged:?} is not UTF-8, so a curl configuration cannot name it exactly"
            ));
        };
        if staged_path.contains('\n') {
            return Posted::Retry(format!(
                "the staged record's path {staged:?} holds a newline, so a curl configuration cannot name it exactly"
            ));
        }
        let executable = sink
            .curl
            .executable
            .clone()
            .unwrap_or_else(|| PathBuf::from("curl"));
        // The URL, the token and the staged record's path go to curl on its standard input as
        // its configuration, never as arguments a process listing shows.
        let config = format!(
            "url = \"{}\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"Content-Type: application/json\"\ndata-binary = \"@{}\"\noutput = \"/dev/null\"\nwrite-out = \"%{{http_code}}\"\n",
            sink.url,
            curl_quote(staged_path),
        );
        let mut command = Command::new(&executable);
        command.args(&sink.curl.arguments).args([
            "--silent",
            "--show-error",
            "--max-time",
            &CURL_MAX_TIME_SECONDS.to_string(),
            "--config",
            "-",
        ]);
        let output = match run_curl(command, config.as_bytes(), wait) {
            Ok(output) => output,
            Err(error) => return Posted::Retry(error),
        };
        if !output.status.success() {
            return Posted::Retry(format!(
                "curl exited {}: {}",
                output.status,
                first_line(&output.stderr)
            ));
        }
        let status: u16 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        match status {
            200..=299 => Posted::Delivered,
            400 | 413 | 415 | 422 => Posted::Refused(status),
            0 => Posted::Retry(format!("no answer: {}", first_line(&output.stderr))),
            other => Posted::Retry(format!("HTTP {other}")),
        }
    }
}

/// One sink's retry state: its current pause, and when it is next due.
#[derive(Clone, Copy, Debug, Default)]
pub struct Retry {
    pause: Duration,
    due: Option<std::time::Instant>,
}

#[derive(Debug)]
enum Posted {
    Delivered,
    Refused(u16),
    Retry(String),
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .unwrap_or("curl failed")
        .chars()
        .take(200)
        .collect()
}

struct CurlOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run one delivery child on `input` for at most `wait`, in its own process group (#3047).
/// `client::bounded_output` drops stdin, and the configuration on stdin is what keeps the
/// token and URL off the command line, so this is the small runner that call needs. Every
/// pipe is nonblocking and drained in the wait loop: a wrapper that spews cannot fill a pipe
/// or memory (past [`CURL_OUTPUT_BYTES`] a stream is drained and dropped), one that never
/// reads its configuration cannot block the write, a grandchild holding a pipe after the
/// child exits cannot hold the worker (the child's own bytes are already in the pipe), and
/// past the bound the whole group is killed, wrapper children included, and the child reaped.
fn run_curl(mut command: Command, input: &[u8], wait: Duration) -> Result<CurlOutput, String> {
    use std::os::unix::process::CommandExt as _;
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("{program} did not start: {error}"))?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let pipes = (|| -> io::Result<()> {
        if let Some(pipe) = &stdin {
            set_nonblocking(pipe)?;
        }
        if let Some(pipe) = &stdout {
            set_nonblocking(pipe)?;
        }
        if let Some(pipe) = &stderr {
            set_nonblocking(pipe)?;
        }
        Ok(())
    })();
    if let Err(error) = pipes {
        kill_group(&mut child);
        let _ = child.wait();
        return Err(format!("curl's pipes could not be used: {error}"));
    }
    let mut written = 0;
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let deadline = std::time::Instant::now() + wait;
    loop {
        drain(&mut stdout, &mut out);
        drain(&mut stderr, &mut errors);
        if written >= input.len() {
            stdin = None;
        } else if let Some(pipe) = &mut stdin {
            match pipe.write(&input[written..]) {
                Ok(0) => {}
                Ok(count) => written += count,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    kill_group(&mut child);
                    let _ = child.wait();
                    return Err(format!(
                        "curl's configuration could not be written: {error}"
                    ));
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                drain(&mut stdout, &mut out);
                drain(&mut stderr, &mut errors);
                return Ok(CurlOutput {
                    status,
                    stdout: out,
                    stderr: errors,
                });
            }
            Ok(None) => {}
            Err(error) => {
                kill_group(&mut child);
                let _ = child.wait();
                return Err(format!("curl did not finish: {error}"));
            }
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            kill_group(&mut child);
            let _ = child.wait();
            return Err(format!("curl did not finish within {wait:?}; killed"));
        }
        std::thread::sleep(Duration::from_millis(5).min(deadline - now));
    }
}

fn set_nonblocking(pipe: &impl std::os::fd::AsRawFd) -> io::Result<()> {
    // SAFETY: fcntl receives a live descriptor and F_GETFL has no third argument.
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL accepts the retrieved flags plus O_NONBLOCK for the same descriptor.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What a nonblocking pipe holds now, up to [`CURL_OUTPUT_BYTES`] kept.
fn drain<T: io::Read>(pipe: &mut Option<T>, kept: &mut Vec<u8>) {
    let mut done = false;
    if let Some(reader) = pipe.as_mut() {
        let mut buffer = [0_u8; 8192];
        // One burst, so a child or grandchild spewing without pause cannot keep
        // this loop from the deadline or the exit it already has.
        for _ in 0..128 {
            match reader.read(&mut buffer) {
                Ok(0) => {
                    done = true;
                    break;
                }
                Ok(count) => {
                    let room = CURL_OUTPUT_BYTES.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..count.min(room)]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    done = true;
                    break;
                }
            }
        }
    }
    if done {
        *pipe = None;
    }
}

/// Kill the group `child` leads, while it stands unreaped.
fn kill_group(child: &mut std::process::Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        if pid > 0 {
            // SAFETY: kill has no memory-safety preconditions; the group is the one spawned
            // here, and its leader stands unreaped.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            return;
        }
    }
    let _ = child.kill();
}

/// A held count lock. Dropping it unlocks explicitly: closing alone does not while a child
/// another thread is starting still has a copy of the descriptor, between fork and exec, and
/// a wake that finds the lock busy skips its trim.
struct SinkLock(fs::File);

impl Drop for SinkLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd as _;
        // SAFETY: the descriptor is this file's own and still open.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The sink's count lock, held exclusive until dropped: one regular private file of this
/// account, no link followed, so a pipe or a link where it belongs refuses instead of
/// locking something else (#3047).
fn sink_lock(path: &Path, blocking: bool) -> Result<Option<SinkLock>, String> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(format!(
            "{} is not a regular file of this account",
            path.display()
        ));
    }
    let operation = if blocking {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    loop {
        // SAFETY: flock takes the descriptor of the open lock file.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(Some(SinkLock(file)));
        }
        let error = io::Error::last_os_error();
        if !blocking && error.kind() == io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(format!("{}: {error}", path.display()));
        }
    }
}

/// Run `sink`'s delivery until `stop` is set, waking at least every second for records another
/// process queued.
pub fn spawn_worker(
    sink: Arc<EventSink>,
    stop: Arc<AtomicBool>,
    log: impl Fn(String) + Send + 'static,
) -> io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("chat-event-sinks".to_owned())
        .spawn(move || {
            let mut retry = vec![Retry::default(); sink.config.sinks.len()];
            while !stop.load(Ordering::SeqCst) {
                // The worker is never joined, so it holds the shared
                // mutation gate for its own pass (#3085): a pass in
                // flight refuses a deregistration instead of
                // unlinking into an archive after the run gate drops,
                // and a journal that stands meanwhile fences the
                // next pass and ends the worker.
                let gate = match crate::chat_runtime::deregister::begin_mutation_at(&sink.root) {
                    Ok(gate) => gate,
                    Err(error) => {
                        log(format!(
                            "agentctl: chat event sink worker stopped: {error}; records wait \
                             in the queue"
                        ));
                        break;
                    }
                };
                let wait = sink.deliver(&mut retry, &log);
                drop(gate);
                let deadline = std::time::Instant::now() + wait;
                while !stop.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
}

trait PrivateMode {
    fn mode_private(&mut self) -> &mut Self;
}

impl PrivateMode for fs::OpenOptions {
    fn mode_private(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        self.mode(0o600)
    }
}

fn private_dirs(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// The directories this module writes under the state root, each proved a directory of this
/// account itself and never a link (#3047), so a linked `event-sinks/`, sink, queue or
/// posting directory cannot send a record, a count or a staged copy outside the state. The
/// root itself may be a link, as a bridge state may. No mode claim: an existing directory
/// keeps the mode it has. A directory swapped after this look, by this account, is not
/// detected.
fn state_dirs(root: &Path, parts: &[&str], create: bool) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let mut directory = root.to_path_buf();
    for part in parts {
        directory.push(part);
        loop {
            match fs::symlink_metadata(&directory) {
                // SAFETY: geteuid takes no arguments and cannot fail.
                Ok(metadata)
                    if metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() } =>
                {
                    break;
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{} is not a directory of this account", directory.display()),
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound && !create => {
                    return Ok(None);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    match fs::DirBuilder::new().mode(0o700).create(&directory) {
                        Ok(()) => break,
                        // Another writer made it; prove what stands there now.
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(Some(directory))
}

fn made_dirs(root: &Path, parts: &[&str]) -> io::Result<PathBuf> {
    state_dirs(root, parts, true)?.ok_or_else(|| io::Error::other("a sink directory vanished"))
}

/// The queue's records, oldest first: the one name shape this module writes,
/// `{:020}-{:010}-{:020}.json`, and nothing else (#3047). A temporary, a hand-named file, a
/// name whose stamp no writer here could have made and a non-UTF-8 name are not records, so
/// they are never posted, aged or counted past the cap; a listing error is the caller's to
/// name, never an empty queue or a quietly skipped entry.
fn queued(queue: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(queue) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(record_name) {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Whether `name` is one [`EventSink::enqueue_one`] writes: a whole millisecond stamp, a
/// writer and a count, at the widths it writes them.
fn record_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let parts: Vec<&str> = stem.split('-').collect();
    let [millis, writer, count] = parts.as_slice() else {
        return false;
    };
    let digits = |part: &str, width: usize| {
        part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    digits(millis, 20)
        && digits(writer, 10)
        && digits(count, 20)
        && millis.parse::<u64>().is_ok()
        && writer.parse::<u32>().is_ok()
        && count.parse::<u64>().is_ok()
}

/// How long ago the record at `path` was queued, by the time its canonical name begins with.
/// A future stamp, after a clock step, reads as age zero.
fn record_age(path: &Path) -> Option<Duration> {
    let millis: u64 = path
        .file_name()?
        .to_str()?
        .split('-')
        .next()?
        .parse()
        .ok()?;
    Some(Duration::from_millis(
        crate::chat_runtime::unix_millis().saturating_sub(millis),
    ))
}

/// Prove one queued `binding.changed` wake (#3060), whose schema
/// and taken kind stand already: a `binding.changed:` operation
/// UUID, an RFC 3339 `at` of 1 to 64 bytes and `bridge` of 1 to 128, neither
/// holding a control, the channel bound whole, and the revision
/// form. The label is bounded, never judged as identity, so a
/// renamed bridge still owes its queued wake. Unknown keys are
/// not read here and ride through in the proved bytes.
fn prove_binding_changed(object: &serde_json::Map<String, Value>) -> Result<(), String> {
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    if !text("event_id")
        .and_then(|event| event.strip_prefix("binding.changed:"))
        .is_some_and(crate::chat_runtime::valid_operation_uuid)
    {
        return Err("its event_id does not name one binding.changed operation".to_owned());
    }
    if !text("at").is_some_and(|at| {
        bounded_no_control(at, 64) && crate::chat_runtime::parse_rfc3339_millis(at).is_some()
    }) || !text("bridge").is_some_and(|bridge| bounded_no_control(bridge, 128))
    {
        return Err("its at or bridge is outside its bound".to_owned());
    }
    let channels = object
        .get("channel_ids")
        .and_then(Value::as_array)
        .and_then(|channels| {
            (channels.len() <= MAX_WAKE_CHANNELS)
                .then(|| {
                    channels
                        .iter()
                        .map(Value::as_str)
                        .collect::<Option<Vec<_>>>()
                })
                .flatten()
        });
    if !channels.as_deref().is_some_and(wake_channels_in_bound) {
        return Err("its channel_ids is outside its bound".to_owned());
    }
    if !text("revision").is_some_and(revision_in_form) {
        return Err("its revision is not a binding-health revision".to_owned());
    }
    Ok(())
}

/// Prove one queued `short_refs.snapshot` (#3196), whose schema
/// and taken kind stand already: a `short_refs.snapshot:` operation
/// UUID, an RFC 3339 `at` of 1 to 64 bytes and `bridge` of 1 to
/// 128, neither holding a control, one bounded channel, the
/// revision form, and the v1 document of that channel whole. The
/// label is bounded, never judged as identity. Unknown keys ride
/// through in the proved bytes.
fn prove_short_refs_snapshot(
    object: &serde_json::Map<String, Value>,
    bytes: usize,
) -> Result<(), String> {
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    if bytes > MAX_SHORT_REFS_RECORD_BYTES {
        return Err("the record is past its byte bound".to_owned());
    }
    if !text("event_id")
        .and_then(|event| event.strip_prefix("short_refs.snapshot:"))
        .is_some_and(crate::chat_runtime::valid_operation_uuid)
    {
        return Err("its event_id does not name one short_refs.snapshot operation".to_owned());
    }
    if !text("at").is_some_and(|at| {
        bounded_no_control(at, 64) && crate::chat_runtime::parse_rfc3339_millis(at).is_some()
    }) || !text("bridge").is_some_and(|bridge| bounded_no_control(bridge, 128))
    {
        return Err("its at or bridge is outside its bound".to_owned());
    }
    let Some(channel) =
        text("channel_id").filter(|channel| bounded_no_control(channel, MAX_WAKE_CHANNEL_BYTES))
    else {
        return Err("its channel_id is outside its bound".to_owned());
    };
    if !text("revision").is_some_and(revision_in_form) {
        return Err("its revision is not a short-reference revision".to_owned());
    }
    let Some(document) = object.get("document") else {
        return Err("its document is missing".to_owned());
    };
    prove_short_refs_document(channel, document)
}

/// The proved bytes of the queued record at `path`, or `None` when it vanished (#3047). No
/// link is followed and no size cap is invented for a message, because its text has no bounded
/// writer here; what is proved is one regular file of this account holding one strict JSON
/// object of this schema, of a kind `sink` takes, with the fields this module writes. Proof
/// branches on kind before the message fields (#3060, #3196), because a wake and a snapshot
/// carry none of them, and a snapshot keeps its own byte bound;
/// a message's author keys are not judged at all, so a stamp this build does not know rides
/// through to the consumer that checks it. Keys a newer agentctl added ride through in the
/// bytes, so a record it queued is still posted by an older running bridge. The bridge name
/// is not judged as identity: a renamed bridge still owes its queued records.
fn read_record(path: &Path, sink: &SinkConfig) -> Result<Option<Vec<u8>>, String> {
    let Some(bytes) = read_regular(path, None, false, None)? else {
        return Ok(None);
    };
    let record: Value =
        chat_subscription_plugin::decode_strict_json(&bytes).map_err(|error| error.to_string())?;
    let Some(object) = record.as_object() else {
        return Err("it is not one JSON object".to_owned());
    };
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    if text("schema") != Some(SCHEMA) {
        return Err(format!("its schema is not {SCHEMA}"));
    }
    let Some(kind) = [
        Kind::MessagePosted,
        Kind::ReactionAdded,
        Kind::BindingChanged,
        Kind::ShortRefsSnapshot,
    ]
    .into_iter()
    .find(|kind| text("kind") == Some(kind.as_str())) else {
        return Err("its kind is not one this module writes".to_owned());
    };
    if !sink.kinds.contains(&kind) {
        return Err(format!("this sink does not take {} records", kind.as_str()));
    }
    // A wake has no channel, message, or sender to prove, so it
    // branches here, before any of them is needed (#3060).
    if kind == Kind::BindingChanged {
        prove_binding_changed(object)?;
        return Ok(Some(bytes));
    }
    if kind == Kind::ShortRefsSnapshot {
        prove_short_refs_snapshot(object, bytes.len())?;
        return Ok(Some(bytes));
    }
    let event = text("event_id").unwrap_or_default();
    if event
        .strip_prefix(kind.as_str())
        .and_then(|rest| rest.strip_prefix(':'))
        .is_none_or(str::is_empty)
    {
        return Err("its event_id does not name one operation of its kind".to_owned());
    }
    for key in ["at", "bridge", "channel_id", "message_id"] {
        if text(key).is_none_or(str::is_empty) {
            return Err(format!("its {key} is not one nonempty string"));
        }
    }
    let sender = object.get("sender").and_then(Value::as_object);
    let sender_ok = sender.is_some_and(|sender| {
        ["id", "name"].iter().all(|key| {
            sender
                .get(*key)
                .is_some_and(|value| value.is_null() || value.as_str().is_some())
        }) && sender.get("bot").and_then(Value::as_bool).is_some()
    });
    if !sender_ok {
        return Err("its sender is not the identity this module writes".to_owned());
    }
    match kind {
        Kind::MessagePosted => {
            let thread = object.get("thread_id");
            if !thread.is_some_and(|value| value.is_null() || value.as_str().is_some())
                || text("text").is_none()
                || text("text_format") != Some("markdown")
            {
                return Err("it is not a whole message.posted record".to_owned());
            }
        }
        Kind::ReactionAdded => {
            if text("emoji").is_none_or(str::is_empty) {
                return Err("it is not a whole reaction.added record".to_owned());
            }
        }
        // Returned above, before the message fields.
        Kind::BindingChanged => return Err("a wake carries no message fields".to_owned()),
        Kind::ShortRefsSnapshot => return Err("a snapshot carries no message fields".to_owned()),
    }
    Ok(Some(bytes))
}

/// What [`carry_over`] brought from a previous state directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarriedSinks {
    /// State-relative files copied, `event-sinks.json` first.
    pub copied: Vec<String>,
    /// Sink names whose token file the previous state did not hold.
    pub missing_tokens: Vec<String>,
}

/// Copy `from`'s sink configuration into the fresh state `to`, tokens included.
///
/// A bridge re-initialised after its state was moved aside (an outage gap, a
/// corrupted record) keeps its bridge configuration, which is an init argument,
/// but its sinks were configured in the state itself: without this the new
/// bridge silently stops telling its sinks while everything else looks
/// restored. The previous configuration is validated exactly as a running
/// bridge validates it, an existing configuration in `to` is never replaced,
/// and every copied file is private (mode 0600). A token the previous state
/// names but does not hold is reported, not invented.
///
/// The configuration and every present token are proved once and those bytes
/// are what is copied (#3047): a nested token gets private parents, sinks
/// sharing one token copy it once, and a present token a running bridge would
/// refuse, readable by others, too large, not one token, a pipe or a dangling
/// link, refuses the carry before anything is written, rather than being
/// laundered into a private copy or reported missing. The configuration is
/// written last and a failed carry takes back the tokens it wrote, so no
/// partial configuration blocks the retry its own error invites. A token
/// destination already present is refused, never replaced.
pub fn carry_over(from: &Path, to: &Path) -> Result<CarriedSinks, String> {
    let mut carried = CarriedSinks::default();
    let Some((config, config_bytes)) = read_config_bytes(&from.join(SINKS_FILE))? else {
        return Ok(carried);
    };
    let destination = to.join(SINKS_FILE);
    // Not `exists()`: a dangling link already configures this state, badly.
    if present(&destination)? {
        return Err(format!(
            "{} already configures event sinks; refusing to replace it",
            destination.display()
        ));
    }
    let mut tokens: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for sink in &config.sinks {
        if tokens.iter().any(|(path, _)| path == &sink.token_file) {
            continue;
        }
        let source = from.join(&sink.token_file);
        let bytes = read_token_file(&source)
            .map_err(|error| format!("sink {:?}: token {}: {error}", sink.name, source.display()))?
            .map(|(_token, bytes)| bytes);
        tokens.push((sink.token_file.clone(), bytes));
    }
    for (relative, bytes) in &tokens {
        if bytes.is_some() && present(&to.join(relative))? {
            return Err(format!(
                "{} already exists; refusing to replace it",
                to.join(relative).display()
            ));
        }
    }
    let mut written: Vec<PathBuf> = Vec::new();
    let copied = (|| -> Result<(), String> {
        private_dirs(to).map_err(|error| format!("cannot write {}: {error}", to.display()))?;
        for (relative, bytes) in &tokens {
            if let Some(bytes) = bytes {
                private_parents(to, relative)?;
                let path = to.join(relative);
                write_private(&path, bytes)?;
                written.push(path);
            }
        }
        write_private(&destination, &config_bytes)
    })();
    if let Err(error) = copied {
        for path in &written {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }
    carried.copied.push(SINKS_FILE.to_owned());
    for (relative, bytes) in &tokens {
        if bytes.is_some() {
            carried.copied.push(relative.display().to_string());
        }
    }
    for sink in &config.sinks {
        if tokens
            .iter()
            .any(|(path, bytes)| path == &sink.token_file && bytes.is_none())
        {
            carried.missing_tokens.push(sink.name.clone());
        }
    }
    Ok(carried)
}

/// Whether anything stands at `path`, a dangling link included.
fn present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// The private directories a nested `relative` file needs under `root`. A component already
/// standing must be a directory itself, never a link out of the fresh state.
fn private_parents(root: &Path, relative: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let parts: Vec<_> = relative.components().collect();
    let mut directory = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        directory.push(part.as_os_str());
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(format!("{} is not a directory", directory.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&directory)
                    .map_err(|error| format!("cannot write {}: {error}", directory.display()))?;
            }
            Err(error) => return Err(format!("cannot read {}: {error}", directory.display())),
        }
    }
    Ok(())
}

/// `bytes` as a new private file; a failed write leaves no partial file.
fn write_private(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode_private()
        .open(destination)
        .map_err(|error| format!("cannot write {}: {error}", destination.display()))?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(destination);
        return Err(format!("cannot write {}: {error}", destination.display()));
    }
    Ok(())
}

/// One regular file of this account through one descriptor, or `None` when it is missing
/// (#3047). The configuration, a token, the counts and a record all come through here, so
/// none of them is a metadata check on one path read and an unbounded read of another.
/// `O_NONBLOCK` means a pipe is refused by the type check instead of hanging a load, a post
/// or the operation recording a drop, and the type, owner, mode and size are the opened
/// file's own. A file that changes length while it is read is refused rather than returned
/// in part. Links are decided per caller: the operator's configuration and token may be
/// links to a file that passes every check (a dangling one is present and refused, never
/// missing), and what this module wrote itself is never followed. No mode claim is made
/// where the caller makes none; a same-length in-place rewrite during a read is not detected.
fn read_regular(
    path: &Path,
    maximum: Option<u64>,
    follow: bool,
    forbidden_mode: Option<(u32, &str)>,
) -> Result<Option<Vec<u8>>, String> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let mut flags = libc::O_CLOEXEC | libc::O_NONBLOCK;
    if !follow {
        flags |= libc::O_NOFOLLOW;
    }
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    Err(format!("{} is a dangling link", path.display()))
                }
                _ => Ok(None),
            };
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(format!(
            "{} is not a regular file of this account",
            path.display()
        ));
    }
    if let Some((forbidden, why)) = forbidden_mode {
        if metadata.permissions().mode() & forbidden != 0 {
            return Err(why.to_owned());
        }
    }
    if let Some(maximum) = maximum.filter(|maximum| metadata.len() > *maximum) {
        return Err(format!("it is larger than {maximum} bytes"));
    }
    let mut bytes = Vec::new();
    io::Read::by_ref(&mut file)
        .take(metadata.len().saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(format!("{} changed while it was read", path.display()));
    }
    Ok(Some(bytes))
}

fn read_config(path: &Path) -> Result<Option<SinksFile>, String> {
    Ok(read_config_bytes(path)?.map(|(config, _bytes)| config))
}

/// The configuration and the exact bytes it was proved from, so a carry copies those.
fn read_config_bytes(path: &Path) -> Result<Option<(SinksFile, Vec<u8>)>, String> {
    // It chooses an executable to run: nobody but its owner may have written it. That is the
    // stated rule, so a 0644 configuration still loads (#3047).
    let Some(bytes) = read_regular(
        path,
        Some(MAX_CONFIG_BYTES),
        true,
        Some((0o022, "others than its owner may write it (chmod 600)")),
    )?
    else {
        return Ok(None);
    };
    let document: Value =
        chat_subscription_plugin::decode_strict_json(&bytes).map_err(|error| error.to_string())?;
    // A key a newer agentctl added is named once and ignored (#809
    // chat-bridge-json-forward-compat).
    let (config, unknown): (SinksFile, _) =
        crate::forward_compat::decode_kept(&document).map_err(|error| error.to_string())?;
    crate::forward_compat::warn_unknown(path, &unknown);
    config.validate()?;
    Ok(Some((config, bytes)))
}

fn read_token(path: &Path) -> Result<String, String> {
    read_token_file(path)?
        .map(|(token, _bytes)| token)
        .ok_or_else(|| "it does not exist".to_owned())
}

/// The token and its proved bytes, or `None` when no file stands there.
fn read_token_file(path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
    let Some(bytes) = read_regular(
        path,
        Some(MAX_TOKEN_BYTES),
        true,
        Some((0o077, "it is readable by others than its owner (chmod 600)")),
    )?
    else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| "it is not UTF-8".to_owned())?;
    let token = text.trim();
    if token.is_empty()
        || token
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return Err("it does not hold one token on one line".to_owned());
    }
    Ok(Some((token.to_owned(), bytes)))
}

/// `text` inside a curl configuration's double quotes.
fn curl_quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// `millis` as an RFC 3339 instant in UTC, to the millisecond.
fn rfc3339_millis(millis: u64) -> String {
    format!(
        "{}T{}.{:03}Z",
        crate::inbox::utc_date(millis),
        crate::inbox::utc_clock(millis).trim_end_matches('Z'),
        millis % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agentctl-event-sink-{tag}-{}-{}",
            std::process::id(),
            crate::chat_runtime::unix_millis()
        ));
        private_dirs(&dir).expect("a directory");
        dir
    }

    fn write_private(path: &Path, text: &str) {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode_private()
            .open(path)
            .expect("a file");
        file.write_all(text.as_bytes()).expect("written");
    }

    /// A fake `curl` that appends its standard input (its configuration) and the record it
    /// names to `log`, and answers `status`.
    fn fake_curl(dir: &Path, status: u16) -> PathBuf {
        let path = dir.join("fake-curl");
        let log = dir.join("curl.log");
        let script = format!(
            "printf 'args:' >> '{log}'\nfor arg in \"$@\"; do printf ' %s' \"$arg\" >> '{log}'; done\nprintf '\\n' >> '{log}'\nconfig=$(cat)\nrecord=$(printf '%s\\n' \"$config\" | sed -n 's/^data-binary = \"@\\(.*\\)\"$/\\1/p')\nprintf '%s\\n' \"$config\" >> '{log}'\ncat \"$record\" >> '{log}'\nprintf '\\n' >> '{log}'\nprintf '{status}'\n",
            log = log.display()
        );
        script_curl(&path, &script)
    }

    fn script_curl(path: &Path, script: &str) -> PathBuf {
        fs::write(path, script).expect("the fake");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("private");
        path.to_path_buf()
    }

    fn queue_dir(dir: &Path) -> PathBuf {
        dir.join(SINKS_DIRECTORY).join("reader").join("queue")
    }

    fn canonical(millis: u64, count: u64) -> String {
        format!("{millis:020}-{:010}-{count:020}.json", 1)
    }

    fn record_text(text: &str, operation: &str) -> String {
        json!({
            "schema": SCHEMA, "event_id": format!("message.posted:{operation}"),
            "kind": "message.posted", "at": "2026-12-13T00:00:00.000Z",
            "bridge": "coordinator", "channel_id": "C1", "message_id": "C1/messages/1",
            "thread_id": null, "text": text, "text_format": "markdown",
            "sender": {"id": "U1", "name": "bridge", "bot": true}
        })
        .to_string()
    }

    fn fifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("a path");
        // SAFETY: the name is NUL-terminated and outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "a pipe");
    }

    /// `work` on a timed thread, so a pipe or a hung child fails this test instead of the suite.
    fn promptly<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(work());
        });
        receive
            .recv_timeout(Duration::from_secs(5))
            .expect("promptly, never a hang")
    }

    fn deliver_logged(sink: &EventSink, retry: &mut [Retry]) -> Vec<String> {
        let logs = Mutex::new(Vec::new());
        sink.deliver(retry, &|line| {
            logs.lock().expect("logs").push(line);
        });
        logs.into_inner().expect("logs")
    }

    fn dropped_count(dir: &Path) -> Option<Value> {
        fs::read(
            dir.join(SINKS_DIRECTORY)
                .join("reader")
                .join("dropped.json"),
        )
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).expect("counts"))
    }

    fn configured(tag: &str, status: u16) -> (PathBuf, Arc<EventSink>) {
        let dir = temp_dir(tag);
        let curl = fake_curl(&dir, status);
        configure(&dir, &curl, "");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        (dir, sink)
    }

    /// #2792 test-fake-exe-etxtbsy: a written script is read by its interpreter,
    /// never executed, so a concurrent fork holding it open cannot make it busy.
    fn fake_curl_config(script: &Path) -> String {
        json!({"executable": "/bin/sh", "arguments": [script]}).to_string()
    }

    fn configure(dir: &Path, curl: &Path, extra: &str) {
        configure_kinds(dir, curl, r#"["message.posted", "reaction.added"]"#, extra);
    }

    fn configure_kinds(dir: &Path, curl: &Path, kinds: &str, extra: &str) {
        write_private(&dir.join("sink.token"), "secret-token-1\n");
        write_private(
            &dir.join(SINKS_FILE),
            &format!(
                r#"{{"version": 1, "sender": {{"id": "U0BRIDGE01", "name": "bridge"}},
                    "sinks": [{{"name": "reader", "url": "https://reader.example/api/v1/live/tail",
                    "token_file": "sink.token", "kinds": {kinds},
                    "curl": {}{extra}}}]}}"#,
                fake_curl_config(curl)
            ),
        );
    }

    /// The queued records of `dir`'s reader, oldest first, read
    /// back from the bytes a worker would post.
    fn queued_records(dir: &Path) -> Vec<Value> {
        queued(&queue_dir(dir))
            .expect("listed")
            .iter()
            .map(|path| serde_json::from_slice(&fs::read(path).expect("a record")).expect("JSON"))
            .collect()
    }

    #[test]
    fn a_post_and_a_reaction_are_queued_and_delivered_in_order_with_the_token_off_the_command_line()
    {
        let dir = temp_dir("deliver");
        let curl = fake_curl(&dir, 202);
        configure(&dir, &curl, "");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1793377517.953000",
            Some("C0CHANNEL1/threads/1793377304.077519"),
            "a reply",
            "req-1",
            &PostContext::unknown(),
        );
        sink.record_reaction(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1793377304.077519",
            "✅",
            "req-2",
        );
        let queue = dir.join(SINKS_DIRECTORY).join("reader").join("queue");
        assert_eq!(queued(&queue).expect("listed").len(), 2);
        let mut backoff = vec![Retry::default()];
        sink.deliver(&mut backoff, &|_| {});
        assert!(queued(&queue).expect("listed").is_empty(), "both delivered");
        let log = fs::read_to_string(dir.join("curl.log")).expect("curl ran");
        assert!(log.contains("header = \"Authorization: Bearer secret-token-1\""));
        for args in log.lines().filter(|line| line.starts_with("args:")) {
            assert!(
                !args.contains("secret-token-1"),
                "the token is off argv: {args}"
            );
            assert!(
                !args.contains("reader.example"),
                "the URL is off argv: {args}"
            );
        }
        assert!(
            log.contains("/posting/."),
            "curl read staged proved bytes: {log}"
        );
        assert!(
            fs::read_dir(dir.join(SINKS_DIRECTORY).join("reader").join("posting"))
                .expect("posting")
                .next()
                .is_none(),
            "no staged copy stands"
        );
        let records: Vec<Value> = log
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).expect("a record"))
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["schema"], SCHEMA);
        assert_eq!(records[0]["kind"], "message.posted");
        assert_eq!(records[0]["event_id"], "message.posted:req-1");
        assert_eq!(
            records[0]["thread_id"],
            "C0CHANNEL1/threads/1793377304.077519"
        );
        assert_eq!(records[0]["text"], "a reply");
        assert_eq!(records[0]["sender"]["id"], "U0BRIDGE01");
        assert_eq!(records[0]["bridge"], "coordinator");
        // #3060: all four keys stand even unproved; a reaction gains none.
        assert_eq!(
            records[0]["author"],
            json!({"kind": "unknown", "origin": "unknown", "agent": null, "generation": null})
        );
        for key in ["binding_id", "reply_ordinal", "replied_to_message_id"] {
            assert_eq!(records[0][key], Value::Null, "{key} stands, null");
            assert!(records[0].get(key).is_some(), "{key} is a key, not absent");
        }
        assert!(records[1].get("author").is_none());
        assert_eq!(records[1]["kind"], "reaction.added");
        assert_eq!(records[1]["emoji"], "✅");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sink_that_cannot_take_records_keeps_them_and_drops_the_oldest_past_its_bound_counting_them(
    ) {
        let dir = temp_dir("bound");
        let curl = fake_curl(&dir, 503);
        configure(&dir, &curl, r#", "max_queued": 2"#);
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        for n in 0..3 {
            sink.record_posted(
                "C0CHANNEL1",
                &format!("C0CHANNEL1/messages/1.00000{n}"),
                None,
                "x",
                &format!("r{n}"),
                &PostContext::unknown(),
            );
        }
        let queue = dir.join(SINKS_DIRECTORY).join("reader").join("queue");
        assert_eq!(queued(&queue).expect("listed").len(), 2, "bounded");
        let mut backoff = vec![Retry::default()];
        let wait = sink.deliver(&mut backoff, &|_| {});
        assert!(wait <= Duration::from_secs(1));
        assert!(backoff[0].due.is_some(), "due again after a pause");
        assert_eq!(queued(&queue).expect("listed").len(), 2, "kept for a retry");
        let dropped: Value = serde_json::from_slice(
            &fs::read(
                dir.join(SINKS_DIRECTORY)
                    .join("reader")
                    .join("dropped.json"),
            )
            .expect("counted"),
        )
        .expect("json");
        assert_eq!(dropped["dropped"], 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_the_sink_refuses_for_good_is_dropped_and_the_next_is_still_sent() {
        let dir = temp_dir("refused");
        let curl = fake_curl(&dir, 400);
        configure(&dir, &curl, "");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1.000001",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1.000002",
            None,
            "y",
            "r2",
            &PostContext::unknown(),
        );
        let mut backoff = vec![Retry::default()];
        sink.deliver(&mut backoff, &|_| {});
        let queue = dir.join(SINKS_DIRECTORY).join("reader").join("queue");
        assert!(queued(&queue).expect("listed").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_others_can_read_or_a_malformed_file_turns_nothing_on_and_breaks_nothing() {
        let dir = temp_dir("guards");
        let curl = fake_curl(&dir, 202);
        configure(&dir, &curl, "");
        fs::set_permissions(dir.join("sink.token"), fs::Permissions::from_mode(0o644))
            .expect("chmod");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1.000001",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        let mut backoff = vec![Retry::default()];
        sink.deliver(&mut backoff, &|_| {});
        let queue = dir.join(SINKS_DIRECTORY).join("reader").join("queue");
        assert_eq!(
            queued(&queue).expect("listed").len(),
            1,
            "never sent with that token"
        );
        assert!(!dir.join("curl.log").exists());
        write_private(
            &dir.join(SINKS_FILE),
            r#"{"version": 1, "sinks": [{"name": "Bad Name"}]}"#,
        );
        assert!(EventSink::load(&dir, "coordinator").is_none());
        write_private(
            &dir.join(SINKS_FILE),
            r#"{"version": 1, "sinks": [{"name": "x", "url": "https://h/", "token_file": "../t", "kinds": ["message.posted"]}]}"#,
        );
        assert!(
            EventSink::load(&dir, "coordinator").is_none(),
            "a token outside the state directory"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// #809 chat-bridge-json-forward-compat: a key a newer agentctl added, at the top, in a sink
    /// or in its curl settings, is read around and named.
    #[test]
    fn keys_a_newer_agentctl_added_to_the_sinks_file_are_read_around() {
        let dir = temp_dir("newer-sinks");
        let path = dir.join(SINKS_FILE);
        write_private(&dir.join("sink.token"), "secret-token-1\n");
        write_private(
            &path,
            r#"{"version": 1, "future": 1, "sinks": [
                {"name": "reader", "url": "https://reader.example/", "token_file": "sink.token",
                 "kinds": ["message.posted"], "later": true, "curl": {"newer": "x"}}]}"#,
        );
        let document: Value =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("JSON");
        let (config, mut unknown): (SinksFile, _) =
            crate::forward_compat::decode_kept(&document).expect("read around");
        unknown.sort();
        assert_eq!(unknown, ["future", "later", "newer"]);
        assert_eq!(config.sinks.len(), 1);
        assert!(read_config(&path).expect("loads").is_some());
        assert!(EventSink::load(&dir, "coordinator").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sink_that_cannot_be_reached_holds_back_no_other() {
        let dir = temp_dir("two-sinks");
        let down = fake_curl(&dir, 503);
        let up_dir = dir.join("up");
        private_dirs(&up_dir).expect("a directory");
        let up = fake_curl(&up_dir, 202);
        write_private(&dir.join("sink.token"), "secret-token-1\n");
        write_private(
            &dir.join(SINKS_FILE),
            &format!(
                r#"{{"version": 1, "sinks": [
                    {{"name": "down", "url": "https://down.example/", "token_file": "sink.token",
                      "kinds": ["message.posted"], "curl": {}}},
                    {{"name": "up", "url": "https://up.example/", "token_file": "sink.token",
                      "kinds": ["message.posted"], "curl": {}}}]}}"#,
                fake_curl_config(&down),
                fake_curl_config(&up)
            ),
        );
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        let mut retry = vec![Retry::default(); 2];
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1.000001",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        sink.deliver(&mut retry, &|_| {});
        sink.record_posted(
            "C0CHANNEL1",
            "C0CHANNEL1/messages/1.000002",
            None,
            "y",
            "r2",
            &PostContext::unknown(),
        );
        // The first sink is not due yet; the second takes the new record at once.
        sink.deliver(&mut retry, &|_| {});
        let queue = |name: &str| dir.join(SINKS_DIRECTORY).join(name).join("queue");
        assert_eq!(queued(&queue("down")).expect("listed").len(), 2);
        assert!(queued(&queue("up")).expect("listed").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_configuration_others_may_write_turns_nothing_on() {
        let dir = temp_dir("config-mode");
        let curl = fake_curl(&dir, 202);
        configure(&dir, &curl, "");
        assert!(EventSink::load(&dir, "coordinator").is_some());
        fs::set_permissions(dir.join(SINKS_FILE), fs::Permissions::from_mode(0o664))
            .expect("chmod");
        assert!(EventSink::load(&dir, "coordinator").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_names_order_by_time_then_writer_then_count() {
        let counter = AtomicU64::new(9);
        let ninth = unique_suffix(&counter);
        let tenth = unique_suffix(&counter);
        assert!(ninth < tenth, "{ninth} sorts before {tenth}");
    }

    #[test]
    fn carry_over_brings_the_sinks_and_tokens_into_a_fresh_state() {
        let old = temp_dir("carry-old");
        let curl = fake_curl(&old, 202);
        configure(&old, &curl, "");
        let fresh = temp_dir("carry-fresh");
        let carried = carry_over(&old, &fresh).expect("carry");
        assert_eq!(carried.copied, [SINKS_FILE, "sink.token"]);
        assert!(carried.missing_tokens.is_empty(), "{carried:?}");
        assert!(EventSink::load(&fresh, "coordinator").is_some());
        for file in [SINKS_FILE, "sink.token"] {
            let mode = fs::metadata(fresh.join(file))
                .expect("copied")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{file} stays private");
        }
        // A state that already configures sinks is never overwritten.
        assert!(carry_over(&old, &fresh).is_err());
        // A missing token is reported under its sink's name, not invented.
        let partial = temp_dir("carry-partial");
        fs::remove_file(partial.join("sink.token")).ok();
        configure(&partial, &curl, "");
        fs::remove_file(partial.join("sink.token")).expect("token removed");
        let fresh2 = temp_dir("carry-fresh2");
        let carried = carry_over(&partial, &fresh2).expect("carry");
        assert_eq!(carried.copied, [SINKS_FILE]);
        assert_eq!(carried.missing_tokens, ["reader"]);
        // No sinks configured: nothing carried, no error.
        let empty = temp_dir("carry-empty");
        assert_eq!(
            carry_over(&empty, &temp_dir("carry-fresh3")).expect("carry"),
            CarriedSinks::default()
        );
        for dir in [old, fresh, partial, fresh2, empty] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn instants_are_rfc3339_utc_to_the_millisecond() {
        assert_eq!(
            rfc3339_millis(1_793_377_517_953),
            "2026-10-30T16:25:17.953Z"
        );
    }

    /// #3047: a sink posts only a record it proved. Every damaged shape stands
    /// ahead of a good record; none is posted, none stops or hangs it, each is
    /// named once, and names this module never writes are not records at all.
    #[test]
    fn damaged_queue_entries_post_nothing_and_never_stop_the_good_record() {
        let (dir, sink) = configured("damaged-queue", 202);
        sink.record_posted(
            "C1",
            "C1/messages/2",
            None,
            "good",
            "good-1",
            &PostContext::unknown(),
        );
        let queue = queue_dir(&dir);
        let then = crate::chat_runtime::unix_millis() - 60_000;
        let outside = dir.join("outside.json");
        write_private(&outside, &record_text("OUTSIDE-SECRET", "outside"));
        std::os::unix::fs::symlink(&outside, queue.join(canonical(then, 0))).expect("a link");
        write_private(&queue.join(canonical(then, 1)), "{not json");
        private_dirs(&queue.join(canonical(then, 2))).expect("a directory entry");
        fifo(&queue.join(canonical(then, 3)));
        let sealed = queue.join(canonical(then, 4));
        write_private(&sealed, &record_text("sealed", "sealed"));
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).expect("sealed");
        let mut wrong: Value =
            serde_json::from_str(&record_text("wrong", "wrong")).expect("a record");
        wrong["schema"] = json!("other.v1");
        write_private(&queue.join(canonical(then, 5)), &wrong.to_string());
        // Not records: a hand name, a stamp no writer could make, a crashed temporary.
        write_private(
            &queue.join("00000000000000000001x.json"),
            &record_text("hand", "hand"),
        );
        write_private(
            &queue.join(format!("99999999999999999999-{:010}-{:020}.json", 1, 0)),
            &record_text("overflow", "overflow"),
        );
        write_private(
            &queue.join(format!(".{}.tmp", canonical(then, 9))),
            &record_text("temporary", "temporary"),
        );
        let worker = Arc::clone(&sink);
        let (mut retry, logs) = promptly(move || {
            let mut retry = vec![Retry::default()];
            let logs = deliver_logged(&worker, &mut retry);
            (retry, logs)
        });
        assert_eq!(logs.len(), 6, "each damaged entry named: {logs:?}");
        assert!(logs
            .iter()
            .all(|line| line.contains("will not post the damaged")));
        let log = fs::read_to_string(dir.join("curl.log")).expect("curl ran");
        assert_eq!(log.lines().filter(|line| line.starts_with('{')).count(), 1);
        assert!(log.contains("\"good\""), "{log}");
        for never in [
            "OUTSIDE-SECRET",
            "sealed",
            "wrong",
            "hand",
            "overflow",
            "temporary",
        ] {
            assert!(!log.contains(never), "{never} was never posted");
        }
        assert!(
            dropped_count(&dir).is_none(),
            "damage is not a counted drop"
        );
        // Standing damage is said once, and nothing is posted again.
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        assert_eq!(fs::read_to_string(dir.join("curl.log")).expect("log"), log);
        assert_eq!(
            queued(&queue).expect("listed").len(),
            6,
            "the damaged stand"
        );
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o600)).expect("unsealed");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3047: the record proof itself, with a newer key riding through.
    #[test]
    fn a_record_is_one_whole_object_of_this_schema_and_a_taken_kind() {
        let (dir, sink) = configured("record-shape", 202);
        let queue = queue_dir(&dir);
        private_dirs(&queue).expect("a queue");
        let config = sink.config.sinks[0].clone();
        let at = |count: u64, text: &str| {
            let path = queue.join(canonical(crate::chat_runtime::unix_millis(), count));
            write_private(&path, text);
            path
        };
        let whole: Value = serde_json::from_str(&record_text("x", "r1")).expect("a record");
        let mut newer = whole.clone();
        newer["future"] = json!({"kept": true});
        let bytes = read_record(&at(0, &newer.to_string()), &config)
            .expect("proved")
            .expect("present");
        assert!(String::from_utf8(bytes).expect("utf8").contains("future"));
        let mut reaction = whole.clone();
        reaction["kind"] = json!("reaction.added");
        reaction["event_id"] = json!("reaction.added:r2");
        reaction["emoji"] = json!("✅");
        assert!(read_record(&at(1, &reaction.to_string()), &config)
            .expect("proved")
            .is_some());
        let mut messages_only = config.clone();
        messages_only.kinds = vec![Kind::MessagePosted];
        assert!(read_record(&at(2, &reaction.to_string()), &messages_only).is_err());
        let mut cases: Vec<String> = vec![
            "[]".to_owned(),
            record_text("x", "r1").replace("\"kind\"", "\"kind\":\"message.posted\",\"kind\""),
        ];
        for (key, value) in [
            ("kind", json!("message.deleted")),
            ("event_id", json!("reaction.added:r1")),
            ("event_id", json!("message.posted:")),
            ("channel_id", json!("")),
            ("text_format", json!("plain")),
            ("thread_id", json!(7)),
            ("sender", json!({"id": "U1", "name": "b", "bot": "yes"})),
            ("text", json!(null)),
        ] {
            let mut broken = whole.clone();
            broken[key] = value;
            cases.push(broken.to_string());
        }
        let mut no_emoji = reaction;
        no_emoji["emoji"] = json!("");
        cases.push(no_emoji.to_string());
        for (index, case) in cases.iter().enumerate() {
            let count = 10 + u64::try_from(index).expect("a count");
            assert!(
                read_record(&at(count, case), &config).is_err(),
                "refused: {case}"
            );
        }
        assert!(read_record(&queue.join(canonical(1, 99)), &config)
            .expect("a move")
            .is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3047: a snapshot entry the cap took while a post was slow posts no
    /// empty body and counts nothing here.
    #[test]
    fn a_record_gone_from_the_snapshot_posts_and_counts_nothing() {
        let dir = temp_dir("gone-snapshot");
        let queue = queue_dir(&dir);
        let log = dir.join("curl.log");
        let script = format!(
            "config=$(cat)\nrecord=$(printf '%s\\n' \"$config\" | sed -n 's/^data-binary = \"@\\(.*\\)\"$/\\1/p')\ncat \"$record\" >> '{}'\nprintf '\\n' >> '{}'\nrm -f '{}'/*.json\nprintf 202\n",
            log.display(),
            log.display(),
            queue.display()
        );
        let curl = script_curl(&dir.join("fake-curl"), &script);
        configure(&dir, &curl, "");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        sink.record_posted(
            "C1",
            "C1/messages/1",
            None,
            "first",
            "r1",
            &PostContext::unknown(),
        );
        sink.record_posted(
            "C1",
            "C1/messages/2",
            None,
            "second",
            "r2",
            &PostContext::unknown(),
        );
        let mut retry = vec![Retry::default()];
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        let posted = fs::read_to_string(&log).expect("curl ran");
        assert_eq!(
            posted.lines().filter(|line| line.starts_with('{')).count(),
            1
        );
        assert!(dropped_count(&dir).is_none());
        assert!(queued(&queue).expect("listed").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_queue_is_logged_once_and_is_not_an_empty_one() {
        let (dir, sink) = configured("unreadable-queue", 202);
        sink.record_posted(
            "C1",
            "C1/messages/1",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        let queue = queue_dir(&dir);
        fs::set_permissions(&queue, fs::Permissions::from_mode(0o000)).expect("sealed");
        let mut retry = vec![Retry::default()];
        let logs = deliver_logged(&sink, &mut retry);
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert!(logs[0].contains("could not list"), "{logs:?}");
        assert!(deliver_logged(&sink, &mut retry).is_empty(), "said once");
        fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).expect("opened");
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        assert!(queued(&queue).expect("listed").is_empty(), "then delivered");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3047: a `curl` that calls its own transfer failed retries whatever it
    /// printed, a hanging one is killed with its group past the bound, and a
    /// grandchild holding a pipe cannot hold the worker.
    #[test]
    fn a_failed_or_hanging_curl_retries_and_is_bounded() {
        for status in [200, 400] {
            let dir = temp_dir(&format!("curl-exit-{status}"));
            let curl = script_curl(
                &dir.join("fake-curl"),
                &format!("cat >/dev/null\nprintf {status}\nexit 56\n"),
            );
            configure(&dir, &curl, "");
            let sink = EventSink::load(&dir, "coordinator").expect("configured");
            sink.record_posted(
                "C1",
                "C1/messages/1",
                None,
                "x",
                "r1",
                &PostContext::unknown(),
            );
            let mut retry = vec![Retry::default()];
            let logs = deliver_logged(&sink, &mut retry);
            assert!(
                logs.iter().any(|line| line.contains("curl exited")),
                "{logs:?}"
            );
            assert!(retry[0].due.is_some(), "a retry, with backoff");
            assert_eq!(queued(&queue_dir(&dir)).expect("listed").len(), 1, "kept");
            assert!(dropped_count(&dir).is_none(), "never counted");
            let _ = fs::remove_dir_all(&dir);
        }
        let dir = temp_dir("curl-hangs");
        let curl = script_curl(&dir.join("fake-curl"), "cat >/dev/null\nsleep 30\n");
        configure(&dir, &curl, "");
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        let config = sink.config.sinks[0].clone();
        let started = std::time::Instant::now();
        let posted = sink.post_within(
            &config,
            record_text("x", "r1").as_bytes(),
            Duration::from_millis(300),
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bounded: {posted:?}"
        );
        assert!(
            matches!(&posted, Posted::Retry(why) if why.contains("killed")),
            "{posted:?}"
        );
        assert!(
            fs::read_dir(dir.join(SINKS_DIRECTORY).join("reader").join("posting"))
                .expect("posting")
                .next()
                .is_none(),
            "the staged copy was taken back"
        );
        script_curl(
            &dir.join("fake-curl"),
            "cat >/dev/null\nsleep 3 &\nprintf 202\n",
        );
        let started = std::time::Instant::now();
        let posted = sink.post_within(
            &config,
            record_text("x", "r1").as_bytes(),
            Duration::from_secs(10),
        );
        assert!(matches!(posted, Posted::Delivered), "{posted:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no pipe held it"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3047: a staged path a `curl` configuration cannot name exactly is
    /// never handed over lossily. Real `curl` empty-posts the missing file a
    /// replacement character names, and the truncated file a newline names,
    /// each with exit 0, so a 2xx would delete a record it never read.
    #[test]
    fn a_state_path_a_curl_configuration_cannot_name_keeps_its_record() {
        use std::os::unix::ffi::OsStringExt as _;
        for (tag, name, why) in [
            (
                "non-utf8-root",
                std::ffi::OsString::from_vec(b"state-\xff".to_vec()),
                "is not UTF-8",
            ),
            (
                "newline-root",
                std::ffi::OsString::from("state-\nroot"),
                "holds a newline",
            ),
        ] {
            // The fake and its log stay outside the state, so only the
            // staged path is the one that cannot be named.
            let dir = temp_dir(tag);
            let curl = fake_curl(&dir, 202);
            let root = dir.join(name);
            private_dirs(&root).expect("a state");
            configure(&root, &curl, "");
            let sink = EventSink::load(&root, "coordinator").expect("configured");
            sink.record_posted(
                "C1",
                "C1/messages/1",
                None,
                "x",
                "r1",
                &PostContext::unknown(),
            );
            let mut retry = vec![Retry::default()];
            let logs = deliver_logged(&sink, &mut retry);
            assert!(logs.iter().any(|line| line.contains(why)), "{logs:?}");
            assert!(retry[0].due.is_some(), "a retry, with backoff");
            assert!(!dir.join("curl.log").exists(), "curl never ran");
            assert_eq!(queued(&queue_dir(&root)).expect("listed").len(), 1, "kept");
            assert!(dropped_count(&root).is_none(), "never counted");
            assert!(
                fs::read_dir(root.join(SINKS_DIRECTORY).join("reader").join("posting"))
                    .expect("posting")
                    .next()
                    .is_none(),
                "the staged copy was taken back"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// #3047: only a removal that happened is counted, however often the
    /// worker looks at an aged, refused or delivered record it cannot remove.
    #[test]
    fn an_unremovable_record_is_logged_once_and_counted_never() {
        let (dir, sink) = configured("aged-directory", 202);
        private_dirs(&queue_dir(&dir).join(canonical(1, 0))).expect("an aged directory");
        let mut retry = vec![Retry::default()];
        let mut logs = Vec::new();
        for _ in 0..3 {
            logs.extend(deliver_logged(&sink, &mut retry));
        }
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert!(logs[0].contains("could not drop the aged"), "{logs:?}");
        assert!(dropped_count(&dir).is_none());
        assert!(!dir.join("curl.log").exists());
        let _ = fs::remove_dir_all(&dir);
        for (status, why) in [(400, "refused"), (200, "delivered")] {
            let (dir, sink) = configured(&format!("unremovable-{why}"), status);
            sink.record_posted(
                "C1",
                "C1/messages/1",
                None,
                "x",
                "r1",
                &PostContext::unknown(),
            );
            let queue = queue_dir(&dir);
            fs::set_permissions(&queue, fs::Permissions::from_mode(0o555)).expect("read-only");
            let mut retry = vec![Retry::default()];
            let mut logs = Vec::new();
            for _ in 0..3 {
                logs.extend(deliver_logged(&sink, &mut retry));
            }
            assert_eq!(logs.len(), 1, "{why}: {logs:?}");
            assert!(logs[0].contains("could not remove it"), "{logs:?}");
            assert!(dropped_count(&dir).is_none(), "{why} was never counted");
            assert_eq!(queued(&queue).expect("listed").len(), 1);
            fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).expect("opened");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// #3047: concurrent counters lose none, damage is left in place, the
    /// count saturates, and a pipe refuses a post's count promptly.
    #[test]
    fn dropped_counts_lose_none_and_damage_is_never_reset() {
        use std::os::unix::fs::FileTypeExt as _;
        let (dir, sink) = configured("counts", 202);
        let config = sink.config.sinks[0].clone();
        let threads: Vec<_> = (0..20)
            .map(|_| {
                let sink = Arc::clone(&sink);
                let config = config.clone();
                std::thread::spawn(move || sink.count_dropped(&config, "the queue was full"))
            })
            .collect();
        for thread in threads {
            thread.join().expect("a counter");
        }
        assert_eq!(dropped_count(&dir).expect("counted")["dropped"], 20);
        let path = dir
            .join(SINKS_DIRECTORY)
            .join("reader")
            .join("dropped.json");
        for damaged in [
            "{corrupt",
            r#"{"dropped":"9"}"#,
            r#"{"dropped":-9}"#,
            r#"{"dropped":1.5}"#,
            r#"{"dropped":1,"dropped":2}"#,
            "[]",
            "{}",
        ] {
            write_private(&path, damaged);
            sink.count_dropped(&config, "the sink refused it");
            assert_eq!(fs::read_to_string(&path).expect("left"), damaged);
        }
        fs::remove_file(&path).expect("removed");
        let outside = dir.join("outside-counts.json");
        write_private(&outside, r#"{"dropped":9}"#);
        std::os::unix::fs::symlink(&outside, &path).expect("a link");
        sink.count_dropped(&config, "the sink refused it");
        assert_eq!(
            fs::read_to_string(&outside).expect("left"),
            r#"{"dropped":9}"#
        );
        fs::remove_file(&path).expect("removed");
        fifo(&path);
        let worker = Arc::clone(&sink);
        let counted = config.clone();
        promptly(move || worker.count_dropped(&counted, "the queue was full"));
        assert!(fs::symlink_metadata(&path)
            .expect("the pipe")
            .file_type()
            .is_fifo());
        fs::remove_file(&path).expect("removed");
        write_private(
            &path,
            &json!({"dropped": u64::MAX, "future": 1}).to_string(),
        );
        sink.count_dropped(&config, "the sink refused it");
        let counts = dropped_count(&dir).expect("counted");
        assert_eq!(counts["dropped"], u64::MAX, "saturating, no panic or wrap");
        assert_eq!(counts["future"], 1, "a newer key rides through");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cap_counts_only_canonical_records() {
        let dir = temp_dir("cap-names");
        let curl = fake_curl(&dir, 503);
        configure(&dir, &curl, r#", "max_queued": 2"#);
        let sink = EventSink::load(&dir, "coordinator").expect("configured");
        let queue = queue_dir(&dir);
        private_dirs(&queue).expect("a queue");
        write_private(&queue.join(".0001-x.json.tmp"), "temporary");
        write_private(&queue.join("1x.json"), &record_text("hand", "hand"));
        for n in 0..2 {
            sink.record_posted(
                "C1",
                &format!("C1/messages/{n}"),
                None,
                "x",
                &format!("r{n}"),
                &PostContext::unknown(),
            );
        }
        assert_eq!(queued(&queue).expect("listed").len(), 2);
        assert!(dropped_count(&dir).is_none(), "a temporary costs no record");
        sink.record_posted(
            "C1",
            "C1/messages/3",
            None,
            "x",
            "r3",
            &PostContext::unknown(),
        );
        assert_eq!(queued(&queue).expect("listed").len(), 2);
        assert_eq!(dropped_count(&dir).expect("counted")["dropped"], 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3047: the small acceptances worth refusing, the links decided, and
    /// pipes where the configuration or token belongs.
    #[test]
    fn a_hostless_url_an_empty_token_and_pipes_refuse_promptly() {
        for url in [
            "https://",
            "https:///x",
            "https://reader.example/a b",
            "https://user@/",
            "https://[]/",
            "https://:8422/",
            "ftp://reader.example/",
        ] {
            assert!(!http_url(url), "refused: {url}");
        }
        for url in [
            "https://reader.example:8422/api/v1/live/tail",
            "http://127.0.0.1:8422/",
            "https://[::1]:8422/x?y=1",
            "https://user@reader.example/",
        ] {
            assert!(http_url(url), "kept: {url}");
        }
        let (dir, _sink) = configured("config-guards", 202);
        let refuse = |text: String| {
            write_private(&dir.join(SINKS_FILE), &text);
            assert!(EventSink::load(&dir, "coordinator").is_none(), "{text}");
        };
        let one = |url: &str, token: &str| {
            json!({"version": 1, "sinks": [{"name": "reader", "url": url,
                "token_file": token, "kinds": ["message.posted"]}]})
            .to_string()
        };
        refuse(one("https://reader.example/", ""));
        refuse(one("https://", "sink.token"));
        refuse(r#"{"version":1,"version":1,"sinks":[]}"#.to_owned());
        // The stated configuration rule is that others may not write it, and the
        // operator's own links to files that pass every check still load.
        write_private(
            &dir.join(SINKS_FILE),
            &one("https://reader.example/", "sink.token"),
        );
        fs::set_permissions(dir.join(SINKS_FILE), fs::Permissions::from_mode(0o644)).expect("0644");
        assert!(
            EventSink::load(&dir, "coordinator").is_some(),
            "0644 still loads"
        );
        let linked = temp_dir("config-linked");
        std::os::unix::fs::symlink(dir.join(SINKS_FILE), linked.join(SINKS_FILE)).expect("a link");
        std::os::unix::fs::symlink(dir.join("sink.token"), linked.join("sink.token"))
            .expect("a token link");
        assert!(EventSink::load(&linked, "coordinator").is_some());
        assert!(read_token(&linked.join("sink.token")).is_ok());
        let piped = temp_dir("config-pipe");
        fifo(&piped.join(SINKS_FILE));
        let at = piped.clone();
        assert!(promptly(move || EventSink::load(&at, "coordinator")).is_none());
        let (dir, sink) = configured("token-pipe", 202);
        fs::remove_file(dir.join("sink.token")).expect("removed");
        fifo(&dir.join("sink.token"));
        sink.record_posted(
            "C1",
            "C1/messages/1",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        let worker = Arc::clone(&sink);
        let logs = promptly(move || deliver_logged(&worker, &mut [Retry::default()]));
        assert!(
            logs.iter().any(|line| line.contains("the token file")),
            "{logs:?}"
        );
        assert_eq!(queued(&queue_dir(&dir)).expect("listed").len(), 1);
        assert!(!dir.join("curl.log").exists());
        for dir in [dir, linked, piped] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn carry_config(dir: &Path, sinks: &[(&str, &str)]) {
        let sinks: Vec<Value> = sinks
            .iter()
            .map(|(name, token)| {
                json!({"name": name, "url": "https://reader.example/",
                    "token_file": token, "kinds": ["message.posted"]})
            })
            .collect();
        write_private(
            &dir.join(SINKS_FILE),
            &json!({"version": 1, "sinks": sinks}).to_string(),
        );
    }

    /// #3047: ordinary valid carries work, and the report is the old one.
    #[test]
    fn a_carry_brings_a_nested_shared_token_once_and_names_a_missing_one() {
        let old = temp_dir("carry-nested-old");
        carry_config(&old, &[("one", "sub/tok"), ("two", "sub/tok")]);
        private_dirs(&old.join("sub")).expect("nested");
        write_private(&old.join("sub/tok"), "secret-token-1\n");
        let fresh = temp_dir("carry-nested-fresh");
        let carried = carry_over(&old, &fresh).expect("carry");
        assert_eq!(carried.copied, [SINKS_FILE, "sub/tok"], "shared, once");
        assert!(carried.missing_tokens.is_empty());
        assert_eq!(
            fs::metadata(fresh.join("sub"))
                .expect("parent")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(fresh.join("sub/tok"))
                .expect("token")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(EventSink::load(&fresh, "coordinator").is_some());
        let partial = temp_dir("carry-missing-old");
        carry_config(&partial, &[("one", "tok"), ("two", "tok")]);
        let fresh2 = temp_dir("carry-missing-fresh");
        let carried = carry_over(&partial, &fresh2).expect("carry");
        assert_eq!(carried.copied, [SINKS_FILE]);
        assert_eq!(carried.missing_tokens, ["one", "two"]);
        for dir in [old, fresh, partial, fresh2] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// #3047: a present token a bridge would refuse refuses the whole carry
    /// before a file is written, so the retry its error invites can succeed.
    #[test]
    fn a_refused_carry_leaves_no_configuration_to_block_its_retry() {
        let old = temp_dir("carry-unsafe-old");
        carry_config(&old, &[("one", "good.tok"), ("two", "bad.tok")]);
        write_private(&old.join("good.tok"), "secret-token-1\n");
        write_private(&old.join("bad.tok"), "secret-token-2\n");
        fs::set_permissions(old.join("bad.tok"), fs::Permissions::from_mode(0o644))
            .expect("readable by others");
        let fresh = temp_dir("carry-unsafe-fresh");
        assert!(carry_over(&old, &fresh).is_err());
        assert_eq!(
            fs::read_dir(&fresh).expect("fresh").count(),
            0,
            "nothing copied"
        );
        fs::set_permissions(old.join("bad.tok"), fs::Permissions::from_mode(0o600))
            .expect("repaired");
        let carried = carry_over(&old, &fresh).expect("the retry");
        assert_eq!(carried.copied, [SINKS_FILE, "good.tok", "bad.tok"]);
        // A linked readable token, a damaged one and a dangling one are present
        // and refused, never laundered and never missing.
        for (tag, make) in [("linked", 0), ("damaged", 1), ("dangling", 2), ("pipe", 3)] {
            let old = temp_dir(&format!("carry-{tag}-old"));
            carry_config(&old, &[("one", "tok")]);
            match make {
                0 => {
                    let outside = old.join("outside.tok");
                    write_private(&outside, "outside-token\n");
                    fs::set_permissions(&outside, fs::Permissions::from_mode(0o644))
                        .expect("readable");
                    std::os::unix::fs::symlink(&outside, old.join("tok")).expect("a link");
                }
                1 => write_private(&old.join("tok"), "two tokens\n"),
                2 => {
                    std::os::unix::fs::symlink(old.join("gone"), old.join("tok")).expect("a link");
                }
                _ => fifo(&old.join("tok")),
            }
            let fresh = temp_dir(&format!("carry-{tag}-fresh"));
            let (from, to) = (old.clone(), fresh.clone());
            assert!(promptly(move || carry_over(&from, &to)).is_err(), "{tag}");
            assert_eq!(fs::read_dir(&fresh).expect("fresh").count(), 0, "{tag}");
            let _ = fs::remove_dir_all(&old);
            let _ = fs::remove_dir_all(&fresh);
        }
        // An existing destination, dangling configuration or standing token, stands.
        let old = temp_dir("carry-existing-old");
        carry_config(&old, &[("one", "tok")]);
        write_private(&old.join("tok"), "secret-token-1\n");
        let dangling = temp_dir("carry-dangling-fresh");
        std::os::unix::fs::symlink(dangling.join("gone"), dangling.join(SINKS_FILE))
            .expect("a link");
        assert!(carry_over(&old, &dangling).is_err());
        let standing = temp_dir("carry-standing-fresh");
        write_private(&standing.join("tok"), "someone-else\n");
        assert!(carry_over(&old, &standing).is_err());
        assert!(!standing.join(SINKS_FILE).exists());
        assert_eq!(
            fs::read_to_string(standing.join("tok")).expect("left"),
            "someone-else\n"
        );
        for dir in [old, fresh, dangling, standing] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// #3047: a linked queue directory sends nothing outside the state, and a
    /// child spewing without pause still meets its bound.
    #[test]
    fn a_linked_queue_and_a_spewing_curl_go_nowhere() {
        let (dir, sink) = configured("linked-queue", 202);
        let outside = dir.join("outside");
        private_dirs(&outside).expect("outside");
        write_private(
            &outside.join(canonical(crate::chat_runtime::unix_millis(), 0)),
            &record_text("OUTSIDE-SECRET", "outside"),
        );
        private_dirs(&dir.join(SINKS_DIRECTORY).join("reader")).expect("a sink");
        std::os::unix::fs::symlink(&outside, queue_dir(&dir)).expect("a linked queue");
        let logs = deliver_logged(&sink, &mut [Retry::default()]);
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert!(
            logs[0].contains("not a directory of this account"),
            "{logs:?}"
        );
        sink.record_posted(
            "C1",
            "C1/messages/1",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        assert_eq!(
            fs::read_dir(&outside).expect("outside").count(),
            1,
            "nothing queued there"
        );
        assert!(!dir.join("curl.log").exists());
        script_curl(
            &dir.join("fake-curl"),
            "cat >/dev/null\nwhile :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; done\n",
        );
        let config = sink.config.sinks[0].clone();
        let started = std::time::Instant::now();
        let posted = sink.post_within(
            &config,
            record_text("x", "r1").as_bytes(),
            Duration::from_millis(300),
        );
        assert!(matches!(posted, Posted::Retry(_)), "{posted:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "bounded");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3060: a proved context rides whole, and only where proved.
    #[test]
    fn a_posted_record_always_carries_the_four_authorship_keys() {
        use crate::chat_runtime::AuthorOrigin;
        let (dir, sink) = configured("authorship-wire", 202);
        let reply = PostContext::agent(
            AuthorOrigin::CommandReply,
            "lane-a",
            Some("sha256:0123456789ab"),
        )
        .with_stored_reply(2, "C1/messages/1");
        sink.record_posted(
            "C1",
            "C1/messages/2",
            Some("C1/threads/1"),
            "an answer",
            "r1",
            &reply,
        );
        let binding = format!("sha256:{}", "a".repeat(64));
        let notice =
            PostContext::bridge(AuthorOrigin::BindingNotice).with_binding_id(Some(binding.clone()));
        sink.record_posted("C1", "C1/messages/3", None, "bound", "r2", &notice);
        let records = queued_records(&dir);
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0]["author"],
            json!({"kind": "agent", "origin": "command_reply", "agent": "lane-a",
                   "generation": "sha256:0123456789ab"})
        );
        assert_eq!(records[0]["binding_id"], Value::Null);
        assert_eq!(records[0]["reply_ordinal"], 2);
        assert_eq!(records[0]["replied_to_message_id"], "C1/messages/1");
        // The label is the current target, never the stamped agent.
        assert_eq!(records[0]["bridge"], "coordinator");
        assert_eq!(
            records[1]["author"],
            json!({"kind": "bridge", "origin": "binding_notice", "agent": null,
                   "generation": null})
        );
        assert_eq!(records[1]["binding_id"], binding);
        assert_eq!(records[1]["reply_ordinal"], Value::Null);
        assert_eq!(records[1]["replied_to_message_id"], Value::Null);
        for record in &records {
            for key in [
                "author",
                "binding_id",
                "reply_ordinal",
                "replied_to_message_id",
            ] {
                assert!(record.get(key).is_some(), "{key} always stands: {record}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3060: opt-in, the exact wake shape, its producer bounds,
    /// and one queue whose count and age bounds serve every kind.
    #[test]
    fn a_wake_is_opt_in_bounded_whole_and_shares_the_queue_bounds() {
        let revision = format!("sha256:{}", "a".repeat(64));
        let channels = vec!["C1".to_owned()];
        // An older configuration takes no wake, however valid.
        let (dir, sink) = configured("wake-not-opted", 202);
        sink.record_binding_changed("lane-a", &channels, &revision);
        assert!(queued_records(&dir).is_empty(), "no opt-in, no wake");
        // Kinds stay closed, which is why the new kind in an older
        // bridge's config fails its whole sinks file, every sink
        // off with a log line, rather than being read around.
        let curl = fake_curl(&dir, 202);
        configure_kinds(&dir, &curl, r#"["message.posted", "future.kind"]"#, "");
        assert!(EventSink::load(&dir, "lane-a").is_none());
        let _ = fs::remove_dir_all(&dir);

        let dir = temp_dir("wake-opted");
        let curl = fake_curl(&dir, 202);
        configure_kinds(
            &dir,
            &curl,
            r#"["message.posted", "binding.changed"]"#,
            r#", "max_queued": 2"#,
        );
        let sink = EventSink::load(&dir, "lane-a").expect("configured");
        // Outside a bound the whole wake is refused, never cut.
        sink.record_binding_changed("lane-a", &[], &revision);
        sink.record_binding_changed("lane-a", &vec!["C1".to_owned(); 257], &revision);
        sink.record_binding_changed("lane-a", &[String::new()], &revision);
        sink.record_binding_changed("lane-a", &["c".repeat(2049)], &revision);
        sink.record_binding_changed("lane-a", &channels, &format!("sha256:{}", "A".repeat(64)));
        sink.record_binding_changed("lane-a", &channels, &format!("sha256:{}", "a".repeat(63)));
        sink.record_binding_changed("lane-a", &channels, &"a".repeat(64));
        let long = "x".repeat(129);
        for label in ["", "a\nb", long.as_str()] {
            sink.record_binding_changed(label, &channels, &revision);
        }
        assert!(queued_records(&dir).is_empty(), "a bad bound queues none");

        sink.record_binding_changed("lane-a", &channels, &revision);
        // The bounds themselves stand whole, and the same revision
        // again is a fresh id: a revision alone is never the id.
        let mut whole: Vec<String> = (0..256).map(|n| format!("C{n}")).collect();
        whole[0] = "c".repeat(2048);
        sink.record_binding_changed("lane-a", &whole, &revision);
        let records = queued_records(&dir);
        assert_eq!(records.len(), 2);
        let mut keys: Vec<&str> = records[0]
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "at",
                "bridge",
                "channel_ids",
                "event_id",
                "kind",
                "revision",
                "schema"
            ],
            "the record is the whole shape: no rows, sender, or text"
        );
        assert_eq!(records[0]["schema"], SCHEMA);
        assert_eq!(records[0]["kind"], "binding.changed");
        assert_eq!(records[0]["bridge"], "lane-a");
        assert_eq!(records[0]["channel_ids"], json!(["C1"]));
        assert_eq!(records[0]["revision"], revision);
        assert!(records[0]["at"]
            .as_str()
            .is_some_and(|at| bounded_no_control(at, 64)));
        for record in &records {
            assert!(
                record["event_id"]
                    .as_str()
                    .and_then(|event| event.strip_prefix("binding.changed:"))
                    .is_some_and(crate::chat_runtime::valid_operation_uuid),
                "a fresh operation uuid: {record}"
            );
        }
        assert_ne!(records[0]["event_id"], records[1]["event_id"]);
        assert_eq!(
            records[1]["channel_ids"]
                .as_array()
                .expect("channels")
                .len(),
            256,
            "never truncated"
        );
        assert_eq!(
            records[1]["channel_ids"][0]
                .as_str()
                .expect("a channel")
                .len(),
            2048
        );
        let wake = records[0].clone();
        // One queue for every kind: a post past the cap drops the
        // oldest wake, counted.
        sink.record_posted(
            "C1",
            "C1/messages/1",
            None,
            "x",
            "r1",
            &PostContext::unknown(),
        );
        let records = queued_records(&dir);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], "binding.changed");
        assert_eq!(records[1]["kind"], "message.posted");
        assert_eq!(dropped_count(&dir).expect("counted")["dropped"], 1);
        // The worker proves and posts a wake as it stands.
        let mut retry = vec![Retry::default()];
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        assert!(queued_records(&dir).is_empty());
        assert!(fs::read_to_string(dir.join("curl.log"))
            .expect("curl ran")
            .contains(r#""kind":"binding.changed""#));
        // Age drops a wake too, counted, never posted as news.
        let then = crate::chat_runtime::unix_millis() - 1_000_000;
        write_private(&queue_dir(&dir).join(canonical(then, 0)), &wake.to_string());
        let mut retry = vec![Retry::default()];
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        assert!(queued_records(&dir).is_empty());
        assert_eq!(dropped_count(&dir).expect("counted")["dropped"], 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3060: queue proof branches on kind. An older message, a
    /// stamp this build does not know, and an unknown wake key
    /// ride through in their exact bytes; a wake outside its
    /// bounds, or one this sink never asked for, is damaged.
    #[test]
    fn queue_proof_branches_on_kind_and_never_judges_a_stamp() {
        let (dir, sink) = configured("wake-proof", 202);
        let queue = queue_dir(&dir);
        private_dirs(&queue).expect("a queue");
        let mut config = sink.config.sinks[0].clone();
        config.kinds = vec![
            Kind::MessagePosted,
            Kind::ReactionAdded,
            Kind::BindingChanged,
        ];
        let at = |count: u64, text: &str| {
            let path = queue.join(canonical(crate::chat_runtime::unix_millis(), count));
            write_private(&path, text);
            path
        };
        // Absent authorship is an older producer, still posted.
        let older = record_text("x", "r1");
        assert_eq!(
            read_record(&at(0, &older), &config)
                .expect("proved")
                .expect("present"),
            older.as_bytes()
        );
        // A future or bad stamp is the consumer's to refuse, at
        // most as a stamp: the queue reads none of it.
        let mut future: Value = serde_json::from_str(&older).expect("a record");
        future["author"] =
            json!({"kind": "later", "origin": "future_path", "agent": 7, "newer": true});
        future["binding_id"] = json!(7);
        future["reply_ordinal"] = json!("two");
        future["replied_to_message_id"] = json!(["x"]);
        future["future"] = json!({"kept": true});
        let future = future.to_string();
        assert_eq!(
            read_record(&at(1, &future), &config)
                .expect("proved")
                .expect("present"),
            future.as_bytes()
        );

        let uuid = "01234567-89ab-4cde-8f01-23456789abcd";
        assert!(
            crate::chat_runtime::valid_operation_uuid(uuid),
            "the fixture"
        );
        let wake = json!({
            "schema": SCHEMA, "event_id": format!("binding.changed:{uuid}"),
            "kind": "binding.changed", "at": "2026-12-15T10:00:00.000Z",
            "bridge": "lane-a", "channel_ids": ["C1"],
            "revision": format!("sha256:{}", "a".repeat(64)),
        });
        let mut newer = wake.clone();
        newer["future"] = json!({"kept": true});
        let newer = newer.to_string();
        assert_eq!(
            read_record(&at(2, &newer), &config)
                .expect("proved")
                .expect("present"),
            newer.as_bytes(),
            "no channel, message, or sender is needed, and unknown keys ride"
        );
        // The bounds themselves stand.
        let mut whole = wake.clone();
        whole["bridge"] = json!("x".repeat(128));
        whole["channel_ids"] = json!((0..256)
            .map(|n| format!("{}{n:03}", "c".repeat(2045)))
            .collect::<Vec<_>>());
        assert!(read_record(&at(3, &whole.to_string()), &config)
            .expect("proved")
            .is_some());
        let mut messages_only = config.clone();
        messages_only.kinds = vec![Kind::MessagePosted];
        assert!(
            read_record(&at(4, &wake.to_string()), &messages_only).is_err(),
            "a sink that never asked takes no wake"
        );

        let revision = format!("sha256:{}", "a".repeat(64));
        let mut cases: Vec<(&str, Value)> = Vec::new();
        for (why, key, value) in [
            ("schema", "schema", json!("agentctl.chat-event.v2")),
            (
                "a word, not a uuid",
                "event_id",
                json!("binding.changed:r1"),
            ),
            (
                "another kind's id",
                "event_id",
                json!(format!("message.posted:{uuid}")),
            ),
            (
                "the revision as id",
                "event_id",
                json!(format!("binding.changed:{revision}")),
            ),
            ("empty at", "at", json!("")),
            ("a word at", "at", json!("today")),
            ("duplicate channels", "channel_ids", json!(["C1", "C1"])),
            ("long at", "at", json!("x".repeat(65))),
            ("a control in at", "at", json!("a\nb")),
            ("empty bridge", "bridge", json!("")),
            ("long bridge", "bridge", json!("x".repeat(129))),
            ("a control in bridge", "bridge", json!("a\u{7f}b")),
            ("no channels", "channel_ids", json!([])),
            ("too many channels", "channel_ids", json!(vec!["C1"; 257])),
            ("an empty channel", "channel_ids", json!([""])),
            ("a long channel", "channel_ids", json!([("c".repeat(2049))])),
            ("a channel not a string", "channel_ids", json!([7])),
            ("channels not a list", "channel_ids", json!("C1")),
            (
                "a short revision",
                "revision",
                json!(format!("sha256:{}", "a".repeat(63))),
            ),
            (
                "an upper revision",
                "revision",
                json!(format!("sha256:{}", "A".repeat(64))),
            ),
            ("a revision word", "revision", json!("changed")),
        ] {
            let mut broken = wake.clone();
            broken[key] = value;
            cases.push((why, broken));
        }
        let mut missing = wake.clone();
        missing
            .as_object_mut()
            .expect("an object")
            .remove("revision");
        cases.push(("no revision", missing));
        for (index, (why, case)) in cases.iter().enumerate() {
            let count = 10 + u64::try_from(index).expect("a count");
            assert!(
                read_record(&at(count, &case.to_string()), &config).is_err(),
                "refused, {why}: {case}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
    /// #3060: a wake never waits for a wedged count lock, and the
    /// deferred trim drops and counts the whole batch at once.
    #[test]
    fn a_wake_never_waits_for_the_dropped_lock_and_trims_in_one_batch() {
        let dir = temp_dir("wake-lock");
        let curl = fake_curl(&dir, 202);
        configure_kinds(
            &dir,
            &curl,
            r#"["binding.changed"]"#,
            r#", "max_queued": 1"#,
        );
        let sink = EventSink::load(&dir, "lane-a").expect("configured");
        let revision = format!("sha256:{}", "a".repeat(64));
        // The written document's label, not the startup target, and
        // duplicate channels once.
        sink.record_binding_changed("repointed", &["C1".to_owned(), "C1".to_owned()], &revision);
        assert_eq!(queued_records(&dir)[0]["bridge"], "repointed");
        assert_eq!(queued_records(&dir)[0]["channel_ids"], json!(["C1"]));
        let lock = sink_lock(
            &dir.join(SINKS_DIRECTORY)
                .join("reader")
                .join(".dropped.lock"),
            true,
        )
        .expect("a lock")
        .expect("held");
        let queued_sink = Arc::clone(&sink);
        let queued_revision = revision.clone();
        promptly(move || {
            queued_sink.record_binding_changed("repointed", &["C1".to_owned()], &queued_revision);
        });
        assert_eq!(
            queued_records(&dir).len(),
            2,
            "past the cap, nothing waited"
        );
        assert!(dropped_count(&dir).is_none());
        drop(lock);
        sink.record_binding_changed("repointed", &["C1".to_owned()], &revision);
        assert_eq!(queued_records(&dir).len(), 1);
        assert_eq!(dropped_count(&dir).expect("counted")["dropped"], 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A copy of the descriptor, as a child between fork and exec holds one, keeps nothing
    /// locked once the holder is done.
    #[test]
    fn a_dropped_count_lock_is_free_while_a_copy_of_its_descriptor_lives() {
        let dir = temp_dir("lock-copy");
        fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join(".dropped.lock");
        let lock = sink_lock(&path, true).expect("a lock").expect("held");
        let copy = lock.0.try_clone().expect("a copy");
        assert!(sink_lock(&path, false).expect("readable").is_none());
        drop(lock);
        assert!(sink_lock(&path, false).expect("readable").is_some());
        drop(copy);
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3060: a lock that cannot be taken for a reason other than
    /// a wake finding it busy disables no cap. The excess oldest
    /// go uncounted, for a post as for a wake, on every enqueue.
    #[test]
    fn a_damaged_dropped_lock_still_trims_posts_and_wakes_to_the_cap() {
        use std::os::unix::fs::FileTypeExt as _;
        for damage in ["link", "pipe"] {
            let dir = temp_dir(&format!("damaged-lock-{damage}"));
            let curl = fake_curl(&dir, 202);
            configure_kinds(
                &dir,
                &curl,
                r#"["message.posted", "binding.changed"]"#,
                r#", "max_queued": 1"#,
            );
            let sink = EventSink::load(&dir, "lane-a").expect("configured");
            let queue = queue_dir(&dir);
            private_dirs(&queue).expect("a queue");
            let lock = dir
                .join(SINKS_DIRECTORY)
                .join("reader")
                .join(".dropped.lock");
            let outside = dir.join("outside-lock");
            if damage == "link" {
                write_private(&outside, "outside\n");
                std::os::unix::fs::symlink(&outside, &lock).expect("a link");
            } else {
                fifo(&lock);
            }
            // Stamped at millisecond one, so each enqueue must drop
            // the whole excess, never itself.
            let plant_old = |queue: &Path| {
                for count in 0..2 {
                    write_private(
                        &queue.join(canonical(1, count)),
                        &record_text("old", &format!("old-{count}")),
                    );
                }
            };
            plant_old(&queue);
            let posted = Arc::clone(&sink);
            promptly(move || {
                posted.record_posted(
                    "C1",
                    "C1/messages/9",
                    None,
                    "new",
                    "r9",
                    &PostContext::unknown(),
                );
            });
            let records = queued_records(&dir);
            assert_eq!(records.len(), 1, "{damage}: a post stays at the cap");
            assert_eq!(records[0]["kind"], "message.posted", "{damage}");
            assert_eq!(records[0]["text"], "new", "{damage}");
            assert!(dropped_count(&dir).is_none(), "{damage}: uncounted");
            for path in queued(&queue).expect("listed") {
                fs::remove_file(path).expect("removed");
            }
            plant_old(&queue);
            let woken = Arc::clone(&sink);
            let revision = format!("sha256:{}", "a".repeat(64));
            promptly(move || {
                woken.record_binding_changed("lane-a", &["C1".to_owned()], &revision);
            });
            let records = queued_records(&dir);
            assert_eq!(records.len(), 1, "{damage}: a wake stays at the cap");
            assert_eq!(records[0]["kind"], "binding.changed", "{damage}");
            assert!(dropped_count(&dir).is_none(), "{damage}: still uncounted");
            let kind = fs::symlink_metadata(&lock).expect("the lock").file_type();
            if damage == "link" {
                assert!(kind.is_symlink());
                assert_eq!(fs::read_to_string(&outside).expect("left"), "outside\n");
            } else {
                assert!(kind.is_fifo());
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    fn short_refs_document() -> Value {
        json!({
            "schema": SHORT_REFS_SCHEMA,
            "threads": [{"n": 60, "channel": "C0CHANNEL1",
                         "root_ts": "1793377304.077519", "root_message": "1793377304.077519"}],
            "messages": [{"n": 120, "channel": "C0CHANNEL1",
                          "message": "1793377517.953000",
                          "thread_root_ts": "1793377304.077519"}],
        })
    }

    /// #3196: a snapshot is opt-in, whole, and delivered like every
    /// other record, with the token off the command line.
    #[test]
    fn a_snapshot_is_opt_in_and_the_worker_posts_it_whole() {
        let revision = format!("sha256:{}", "a".repeat(64));
        let (dir, sink) = configured("snapshot-off", 202);
        sink.record_short_refs_snapshot("lane-a", "C0CHANNEL1", &revision, &short_refs_document());
        assert!(
            queued_records(&dir).is_empty(),
            "an older config takes none"
        );
        let _ = fs::remove_dir_all(&dir);

        let dir = temp_dir("snapshot-deliver");
        let curl = fake_curl(&dir, 202);
        configure_kinds(&dir, &curl, r#"["short_refs.snapshot"]"#, "");
        let sink = EventSink::load(&dir, "lane-a").expect("configured");
        sink.record_short_refs_snapshot("lane-a", "C0CHANNEL1", &revision, &short_refs_document());
        let records = queued_records(&dir);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["kind"], "short_refs.snapshot");
        assert_eq!(records[0]["channel_id"], "C0CHANNEL1");
        assert_eq!(records[0]["revision"], revision);
        assert_eq!(records[0]["document"], short_refs_document());
        assert!(records[0].get("sender").is_none(), "no sender rides");
        assert!(records[0].get("text").is_none(), "no text rides");
        let mut retry = vec![Retry::default()];
        assert!(deliver_logged(&sink, &mut retry).is_empty());
        assert!(queued_records(&dir).is_empty(), "delivered");
        let log = fs::read_to_string(dir.join("curl.log")).expect("curl ran");
        assert!(log.contains(r#""kind":"short_refs.snapshot""#), "{log}");
        for args in log.lines().filter(|line| line.starts_with("args:")) {
            assert!(!args.contains("secret-token-1"), "the token is off argv");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3196: the producer queues nothing it couldn't prove, and it
    /// never truncates a document to fit the byte bound.
    #[test]
    fn a_snapshot_outside_its_bounds_queues_nothing() {
        let dir = temp_dir("snapshot-bounds");
        let curl = fake_curl(&dir, 202);
        configure_kinds(&dir, &curl, r#"["short_refs.snapshot"]"#, "");
        let sink = EventSink::load(&dir, "lane-a").expect("configured");
        let revision = format!("sha256:{}", "a".repeat(64));
        let mut other = short_refs_document();
        other["messages"][0]["channel"] = json!("C0CHANNEL2");
        let mut duplicate = short_refs_document();
        duplicate["messages"] = json!([
            duplicate["messages"][0].clone(),
            duplicate["messages"][0].clone()
        ]);
        let mut loose = short_refs_document();
        loose["messages"][0]["message"] = json!("1793377517.953");
        // A retained bound's worth of entries still fits, so the
        // byte bound needs a document no bridge could publish.
        let huge = json!({
            "schema": SHORT_REFS_SCHEMA, "threads": [],
            "messages": (1..=8192).map(|n| json!({
                "n": n, "channel": "C0CHANNEL1", "message": "1793377517.953000",
                "thread_root_ts": "1793377304.077519", "padding": "x".repeat(64),
            })).collect::<Vec<_>>(),
        });
        for (label, channel, held, document) in [
            ("", "C0CHANNEL1", revision.as_str(), short_refs_document()),
            ("lane-a", "", revision.as_str(), short_refs_document()),
            ("lane-a", "C0CHANNEL1", "changed", short_refs_document()),
            ("lane-a", "C0CHANNEL1", revision.as_str(), other),
            ("lane-a", "C0CHANNEL1", revision.as_str(), duplicate),
            ("lane-a", "C0CHANNEL1", revision.as_str(), loose),
            (
                "lane-a",
                "C0CHANNEL1",
                revision.as_str(),
                json!({"schema": "other", "threads": [], "messages": []}),
            ),
            ("lane-a", "C0CHANNEL1", revision.as_str(), huge),
        ] {
            sink.record_short_refs_snapshot(label, channel, held, &document);
            assert!(queued_records(&dir).is_empty(), "a refused document");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// #3196: queue proof takes a whole snapshot in its exact
    /// bytes, unknown keys and all, and refuses a damaged one or
    /// one this sink never asked for.
    #[test]
    fn queue_proof_proves_a_snapshot_whole() {
        let dir = temp_dir("snapshot-proof");
        let curl = fake_curl(&dir, 202);
        configure_kinds(&dir, &curl, r#"["short_refs.snapshot"]"#, "");
        let sink = EventSink::load(&dir, "lane-a").expect("configured");
        let queue = queue_dir(&dir);
        private_dirs(&queue).expect("a queue");
        let config = sink.config.sinks[0].clone();
        let at = |count: u64, text: &str| {
            let path = queue.join(canonical(crate::chat_runtime::unix_millis(), count));
            write_private(&path, text);
            path
        };
        let uuid = "01234567-89ab-4cde-8f01-23456789abcd";
        let snapshot = json!({
            "schema": SCHEMA, "event_id": format!("short_refs.snapshot:{uuid}"),
            "kind": "short_refs.snapshot", "at": "2026-12-16T10:00:00.000Z",
            "bridge": "lane-a", "channel_id": "C0CHANNEL1",
            "revision": format!("sha256:{}", "a".repeat(64)),
            "document": short_refs_document(),
        });
        let mut newer = snapshot.clone();
        newer["future"] = json!({"kept": true});
        let newer = newer.to_string();
        assert_eq!(
            read_record(&at(0, &newer), &config)
                .expect("proved")
                .expect("present"),
            newer.as_bytes(),
            "no message or sender is needed, and unknown keys ride"
        );
        let mut messages_only = config.clone();
        messages_only.kinds = vec![Kind::MessagePosted];
        assert!(
            read_record(&at(1, &snapshot.to_string()), &messages_only).is_err(),
            "a sink that never asked takes no snapshot"
        );
        let mut cases: Vec<(&str, Value)> = Vec::new();
        for (why, key, value) in [
            (
                "a word, not a uuid",
                "event_id",
                json!("short_refs.snapshot:r1"),
            ),
            (
                "another kind's id",
                "event_id",
                json!(format!("binding.changed:{uuid}")),
            ),
            ("a word at", "at", json!("today")),
            ("empty bridge", "bridge", json!("")),
            ("an empty channel", "channel_id", json!("")),
            ("a revision word", "revision", json!("changed")),
            ("a document word", "document", json!("whole")),
        ] {
            let mut broken = snapshot.clone();
            broken[key] = value;
            cases.push((why, broken));
        }
        let mut missing = snapshot.clone();
        missing
            .as_object_mut()
            .expect("an object")
            .remove("document");
        cases.push(("no document", missing));
        let mut wrong = snapshot.clone();
        wrong["document"]["schema"] = json!("agentctl-short-refs/v2");
        cases.push(("another document schema", wrong));
        let mut mixed = snapshot.clone();
        mixed["document"]["threads"][0]["channel"] = json!("C0CHANNEL2");
        cases.push(("an entry of another channel", mixed));
        let mut zero = snapshot.clone();
        zero["document"]["messages"][0]["n"] = json!(0);
        cases.push(("a number from zero", zero));
        for (index, (why, case)) in cases.iter().enumerate() {
            let count = 10 + u64::try_from(index).expect("a count");
            assert!(
                read_record(&at(count, &case.to_string()), &config).is_err(),
                "refused, {why}"
            );
        }
        // The byte bound stands in the queue as at the producer.
        let mut padded = snapshot.clone();
        padded["future"] = json!("x".repeat(MAX_SHORT_REFS_RECORD_BYTES));
        assert!(read_record(&at(99, &padded.to_string()), &config).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
