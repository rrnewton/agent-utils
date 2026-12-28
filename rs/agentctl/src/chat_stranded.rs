//! `chat stranded` (#2809 chat-bridge-rename-strands-requests): the requests a chat bridge holds
//! untyped past a bound, each with what the agent registry says about the agent it is for.
//!
//! A request admitted in a bound thread names its agent by name and by generation token. When
//! that agent is renamed, revived, stopped, or its name is taken by another generation, the
//! bridge can keep the request `submitting`, with an error, on every pass. This listing is the
//! observer's view of that state, for this team's bridge or another team's.
//!
//! It is read-only by construction, so it can run against any bridge state and registry with
//! any build:
//!
//! * It never opens the bridge state the way the bridge does (opening recovers and writes), and
//!   it does not use the bridge's strict reader, which refuses a state written by another
//!   version. Request records are read as plain JSON and each field is taken by name: a field it
//!   does not know is ignored, and a missing one is reported as unknown.
//! * It never goes through the managed-agent layer, whose lifecycle lock creates files and whose
//!   rename-alias lookup removes expired aliases. Agent records, archived records, alias records
//!   and journals are read as plain files.
//! * It takes no lock of any kind, so it never waits for the bridge or holds it up. Every file
//!   it reads is replaced whole by its writer, so each is read whole; the listing as a whole is
//!   a snapshot that may be a moment out of date, and it says so.
//! * Queue entries are looked up by exact path, read-only.
//!
//! A structural test checks that this file names none of the filesystem calls that write, and
//! no lock or managed-agent API. A behavioural test runs it over a write-protected tree and
//! compares the tree before and after.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// How long a request may wait untyped before it counts as stranded: half an hour. A prompt
/// that is going to reach its agent does so within seconds, or at the agent's next idle moment.
pub(crate) const STRANDED_AFTER: Duration = Duration::from_secs(30 * 60);

/// `--older-than`'s default, as `chat stranded --help` prints it; a test pins it to
/// [`STRANDED_AFTER`].
pub(crate) const STRANDED_AFTER_ARGUMENT: &str = "30m";

/// The schema of `chat stranded --json`.
pub(crate) const SCHEMA: &str = "agentctl-chat-stranded/v1";

/// Exit status when at least one request is stranded.
pub(crate) const EXIT_STRANDED: i32 = 3;

/// Exit status when the bridge state's requests cannot be listed.
pub(crate) const EXIT_UNREADABLE: i32 = 1;

/// The largest file this listing reads; a larger one is reported, not read.
const MAX_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;

/// Revive generations followed from a request's token before the chain counts as unresolved.
const MAX_REVIVE_HOPS: usize = 16;

/// Characters of a request's listing text an entry quotes.
const EXCERPT_CHARS: usize = 80;

/// Characters of a delivery error an entry quotes.
const ERROR_CHARS: usize = 300;

/// The phases a request record can have. A record with any other phase cannot be judged.
const KNOWN_PHASES: [&str; 4] = ["pending", "submitting", "delivered", "delivery_uncertain"];

/// What one listing is asked for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Options {
    /// The age past which a request waiting untyped counts as stranded.
    pub(crate) older_than: Duration,
    /// Also list the requests that are not stranded.
    pub(crate) all: bool,
    /// The time the listing is made at, Unix milliseconds.
    pub(crate) now_millis: u64,
}

/// One listing, as text and as a JSON document, with its exit status.
#[derive(Debug)]
pub(crate) struct Report {
    /// The listing as `--json` prints it.
    pub(crate) document: Value,
    /// The listing as text.
    pub(crate) text: String,
    /// 0 when nothing is stranded, [`EXIT_STRANDED`] when something is, [`EXIT_UNREADABLE`] when
    /// the requests cannot be listed.
    pub(crate) exit_code: i32,
}

// ---------------------------------------------------------------------------------------------
// Plain reads.

/// A JSON file read whole, or why not. Only a regular file is read (never a link), and only up
/// to [`MAX_DOCUMENT_BYTES`].
fn read_document(path: &Path) -> Result<Value, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "{}: larger than {MAX_DOCUMENT_BYTES} bytes",
            path.display()
        ));
    }
    // The stat above keeps a link from counting, and the bounded
    // regular-file reader closes the swap after it (#3437
    // review): a regular file replaced by a FIFO between the two
    // steps is reported instead of hanging the listing, and one
    // that grew past the cap in that window is reported too,
    // since the cap applies during the read and not only to the
    // metadata this started from.
    let bytes = crate::subagents::read_regular_file_up_to(path, MAX_DOCUMENT_BYTES + 1)
        .and_then(|bytes| {
            bytes.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "no file stands there")
            })
        })
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "{}: larger than {MAX_DOCUMENT_BYTES} bytes",
            path.display()
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// The entry names of `directory`, sorted; none when it does not exist.
fn entry_names(directory: &Path) -> Result<Vec<String>, String> {
    let listing = match std::fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", directory.display())),
    };
    let mut names = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|error| format!("{}: {error}", directory.display()))?;
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The `.json` file names of `directory` that are records: never a dot-file, so never an atomic
/// writer's temporary.
fn record_names(directory: &Path) -> Result<Vec<String>, String> {
    Ok(entry_names(directory)?
        .into_iter()
        .filter(|name| {
            !name.starts_with('.')
                && name.ends_with(".json")
                && !agent_queue::fsio::atomic_temporary_name(std::ffi::OsStr::new(name))
        })
        .collect())
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

/// `text` made safe to print on one line: its whitespace runs, line breaks included, collapse to
/// single spaces, and every other control character and every direction control is written as
/// `\u{hex}` by the queue's text rule, so text taken from a record or the registry cannot move
/// the cursor, recolour the terminal, reorder what is shown, or forge a line.
fn shown(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    agent_queue::text::show_controls(&words).text.into_owned()
}

/// [`shown`], cut to `limit` characters with `…`.
fn one_line(text: &str, limit: usize) -> String {
    let words = shown(text);
    let mut cut: String = words.chars().take(limit).collect();
    if words.chars().count() > limit {
        cut.push('…');
    }
    cut
}

/// The first 12 characters of a key, for text.
fn short(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

/// A generation token as text may show it (#2743): its marker by
/// default, the value itself only under `--show-tokens`.
fn generation_label(token: &str) -> String {
    if crate::cli::tokens_shown() {
        token.to_owned()
    } else {
        crate::subagents::token_marker(token)
    }
}

/// Replace boundary-delimited occurrences of a known token with its
/// marker, whatever its length (a short generation like 200-2 is a
/// token when the document carries it).
fn replace_known_token(text: &str, token: &str) -> String {
    if token.is_empty() || !text.contains(token) {
        return text.to_owned();
    }
    // '-' delimits (worker-<token> replaces); alphanumerics do not.
    let boundary =
        |c: Option<char>| !matches!(c, Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit());
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(token) {
        let before = rest[..at].chars().next_back();
        let after = rest[at + token.len()..].chars().next();
        out.push_str(&rest[..at]);
        if boundary(before) && boundary(after) {
            out.push_str(&crate::subagents::token_marker(token));
        } else {
            out.push_str(token);
        }
        rest = &rest[at + token.len()..];
    }
    out.push_str(rest);
    out
}

/// An archive entry (`NAME-<token>`) as text may show it: the token
/// part masks fail-closed (a `stale-<record sha256>` entry holds a
/// digest and stays readable), the value itself only under
/// `--show-tokens`.
fn archive_entry_label(name: &str, entry: &str) -> String {
    if crate::cli::tokens_shown() {
        return entry.to_owned();
    }
    let Some(rest) = entry.strip_prefix(&format!("{name}-")) else {
        return crate::subagents::display_token_shapes(entry);
    };
    if let Some(digest) = rest.strip_prefix("stale-") {
        if digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return entry.to_owned();
        }
    }
    let (token, suffix) = match rest.strip_suffix("-adopt-failed") {
        Some(token) => (token, "-adopt-failed"),
        None => (rest, ""),
    };
    if token.is_empty() || token.starts_with("sha256:") {
        return entry.to_owned();
    }
    format!("{name}-{}{suffix}", crate::subagents::token_marker(token))
}

// ---------------------------------------------------------------------------------------------
// Requests.

/// One retained request, as its record says, each field taken by name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Request {
    /// The request key (its file name).
    pub(crate) key: String,
    /// `pending`, `submitting`, `delivered`, `delivery_uncertain`, or what else the record says.
    pub(crate) phase: String,
    pub(crate) admitted_at_millis: Option<u64>,
    pub(crate) delivery_started_at_millis: Option<u64>,
    pub(crate) delivery_error: Option<String>,
    /// How an operator settled it (`delivered` or `abandoned`), when one did.
    pub(crate) settled_as: Option<String>,
    /// The agent the request is for when it is not the bridge's own target.
    pub(crate) target_agent: Option<String>,
    /// That agent's generation token when the request was admitted.
    pub(crate) target_token: Option<String>,
    /// The queue identifier its prompt is queued under.
    pub(crate) message_id: String,
    pub(crate) message_number: Option<u64>,
    pub(crate) thread_id: Option<String>,
    /// The start of what a listing may quote, on one line: the message, or the bridge's
    /// synthetic summary for a definition request (#3454).
    pub(crate) excerpt: String,
}

impl Request {
    /// The request recorded in `value` under file key `key`.
    pub(crate) fn from_document(key: &str, value: &Value) -> Self {
        let message = value.get("message").cloned().unwrap_or(Value::Null);
        Self {
            key: key.to_owned(),
            phase: text(value, "phase").unwrap_or("unknown").to_owned(),
            admitted_at_millis: number(value, "admitted_at_millis"),
            delivery_started_at_millis: number(value, "delivery_started_at_millis"),
            delivery_error: text(value, "delivery_error").map(str::to_owned),
            settled_as: value
                .get("settlement")
                .and_then(|settlement| text(settlement, "as"))
                .map(str::to_owned),
            target_agent: text(value, "target_agent").map(str::to_owned),
            target_token: text(value, "target_token").map(str::to_owned),
            message_id: text(value, "delivery_message_id")
                .map_or_else(|| format!("chat-{key}"), str::to_owned),
            message_number: number(value, "message_number"),
            thread_id: text(&message, "thread_id").map(str::to_owned),
            // Presence alone classifies the record (#3454). The writer leaves the field off an
            // ordinary request, so one standing here in any shape — null, a string, a damaged
            // envelope — means another build or a damaged record, and the summary fails closed
            // to a fixed line rather than trusting the unvalidated human line beside the fence.
            // Only an absent field reads the message.
            excerpt: match value.get("definition_request") {
                Some(envelope) => one_line(
                    &crate::chat_runtime::definition_request::synthetic_summary_of_saved(envelope),
                    EXCERPT_CHARS,
                ),
                None => one_line(text(&message, "text").unwrap_or(""), EXCERPT_CHARS),
            },
        }
    }

    /// Whether its prompt still waits to be typed: `pending` or `submitting`, not settled.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self.phase.as_str(), "pending" | "submitting") && self.settled_as.is_none()
    }

    /// Whether its delivery is uncertain and no operator has settled it.
    pub(crate) fn unsettled_uncertain(&self) -> bool {
        self.phase == "delivery_uncertain" && self.settled_as.is_none()
    }

    /// How long ago it was admitted, at `now_millis`; `None` when the record has no time.
    pub(crate) fn age_millis(&self, now_millis: u64) -> Option<u64> {
        self.admitted_at_millis
            .map(|admitted| now_millis.saturating_sub(admitted))
    }

    /// Whether its last attempt says it waits only because its agent is busy, which is no fault
    /// (the owner alarm's rule). A request with no recorded attempt is not counted as busy here:
    /// past the bound, no attempt at all is itself worth listing.
    pub(crate) fn busy(&self) -> bool {
        self.delivery_error.is_some()
            && crate::chat_service::owner_alarm::waiting_on_busy_agent(
                self.delivery_error.as_deref(),
            )
    }

    /// Whether it is stranded at `now_millis` past `older_than`: waiting, admitted that long ago
    /// or longer, and not waiting only on a busy agent.
    pub(crate) fn stranded(&self, now_millis: u64, older_than: Duration) -> bool {
        let bound = u64::try_from(older_than.as_millis()).unwrap_or(u64::MAX);
        self.waiting()
            && self.age_millis(now_millis).is_some_and(|age| age >= bound)
            && !self.busy()
    }
}

// ---------------------------------------------------------------------------------------------
// The registry.

/// One agent generation: a registered agent, or one in the registry's archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Generation {
    pub(crate) name: String,
    pub(crate) token: String,
    pub(crate) lifecycle: String,
    /// The record's adapter: queue-backed agents are looked up in their queue directory.
    pub(crate) adapter: String,
    /// The token of the generation this one was revived from, when it was.
    pub(crate) revived_from: Option<String>,
    /// Earlier tokens the record keeps for the edges that name them.
    pub(crate) former_tokens: Vec<String>,
    /// Its queue directory; `None` for an archived record kept as a single file, with no queue.
    pub(crate) queue: Option<PathBuf>,
    /// The archive entry it was read from; `None` for a registered agent.
    pub(crate) archive_entry: Option<String>,
}

impl Generation {
    fn from_document(
        value: &Value,
        queue: Option<PathBuf>,
        archive_entry: Option<String>,
    ) -> Option<Self> {
        let strings = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            name: text(value, "name")?.to_owned(),
            token: text(value, "token")?.to_owned(),
            lifecycle: text(value, "lifecycle").unwrap_or("unknown").to_owned(),
            adapter: text(value, "adapter").unwrap_or("unknown").to_owned(),
            revived_from: text(value, "revived_from").map(str::to_owned),
            former_tokens: strings("former_tokens"),
            queue,
            archive_entry,
        })
    }

    /// Whether its queue directory holds its prompts: not a headless agent (whose wrapper keeps
    /// its own journal) or an agentcloud session (journaled by its orchestrator).
    pub(crate) fn queue_backed(&self) -> bool {
        self.adapter != crate::headless::ADAPTER && self.adapter != "agentcloud"
    }

    /// Where it is, for text: `NAME (LIFECYCLE)` or `NAME (archived as ENTRY)`.
    /// The entry names its generation token, so it shows the marker
    /// form unless `--show-tokens` was given (#2743).
    pub(crate) fn place(&self) -> String {
        match &self.archive_entry {
            Some(entry) => format!(
                "{} (archived as {})",
                self.name,
                archive_entry_label(&self.name, entry)
            ),
            None => format!("{} ({})", self.name, self.lifecycle),
        }
    }
}

/// Every token value a record document carries, classified by
/// meaning exactly as the JSON redactor classifies (#2743 r10,
/// mirroring `redact_token_value_tree`): a key whose normalized
/// form ends in `token` holds a token, one ending in `tokens`
/// holds a token list, a `chain` list holds generation tokens, and
/// any other token-naming key holds one when its value has the
/// loader-valid token charset. The walk covers the whole document,
/// so nested marks (`headless.takeover.token`) and extension token
/// fields collect like top-level generation tokens, parsed or not.
/// The revive edge (`revived_from`) names a generation too.
fn document_tokens(value: &Value) -> Vec<String> {
    fn normalized(key: &str) -> String {
        key.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }
    fn loader_valid(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 80
            && !value.starts_with("sha256:")
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }
    fn collect(value: &Value, tokens: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    let name = normalized(key);
                    if name.ends_with("token") || key == "revived_from" {
                        if let Some(token) = item.as_str().filter(|t| !t.is_empty()) {
                            tokens.push(token.to_owned());
                        }
                    } else if name.ends_with("tokens") {
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| !t.is_empty()) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    } else if key == "chain" {
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    } else if name.contains("token") {
                        if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                            tokens.push(token.to_owned());
                        }
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    }
                    collect(item, tokens);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, tokens);
                }
            }
            _ => {}
        }
    }
    let mut tokens = Vec::new();
    collect(value, &mut tokens);
    tokens
}

/// One rename alias record: `old` reaches `new` (generation `token`) until `expires`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Alias {
    pub(crate) old: String,
    pub(crate) new: String,
    pub(crate) token: String,
    /// Unix seconds.
    pub(crate) expires: f64,
}

/// What the registry held when it was read, and what could not be read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Registry {
    pub(crate) live: Vec<Generation>,
    pub(crate) archived: Vec<Generation>,
    pub(crate) aliases: Vec<Alias>,
    /// Incomplete renames: (old name, new name, token).
    pub(crate) rename_journals: Vec<(String, String, String)>,
    /// Incomplete revives: (agent name, old token).
    pub(crate) revive_journals: Vec<(String, String)>,
    /// Incomplete restarts: (agent name, old token).
    pub(crate) restart_journals: Vec<(String, String)>,
    /// Token values collected by meaning from every record document
    /// the snapshot reads (#2743 r9/r10, see [`document_tokens`]):
    /// nested marks and extension fields included, parsed or not.
    pub(crate) loose_tokens: Vec<String>,
    /// Whether the registry directory does not exist, so no agent can be resolved.
    pub(crate) missing_root: bool,
    /// What could not be read, one line each.
    pub(crate) problems: Vec<String>,
}

impl Registry {
    /// Every token value this snapshot carries (#2743 r8-r10): live
    /// and archived generations with their former and revive-edge
    /// tokens, journal tokens (old and new), abandoned attempts'
    /// tokens, alias tokens, and every token value collected by
    /// meaning from the record documents themselves (nested marks
    /// and extension fields included). Stored error text masks
    /// against all of them, so a candidate's token cannot print
    /// raw. Longest first, so a dashed token replaces before any
    /// shorter token it contains.
    fn known_tokens(&self) -> Vec<String> {
        let mut tokens: Vec<String> = Vec::new();
        for generation in self.live.iter().chain(&self.archived) {
            tokens.push(generation.token.clone());
            tokens.extend(generation.former_tokens.iter().cloned());
            tokens.extend(generation.revived_from.iter().cloned());
        }
        tokens.extend(
            self.rename_journals
                .iter()
                .map(|(_, _, token)| token.clone()),
        );
        tokens.extend(self.revive_journals.iter().map(|(_, token)| token.clone()));
        tokens.extend(self.restart_journals.iter().map(|(_, token)| token.clone()));
        tokens.extend(self.aliases.iter().map(|alias| alias.token.clone()));
        tokens.extend(self.loose_tokens.iter().cloned());
        tokens.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        tokens.dedup();
        tokens
    }

    /// Read the registry at `root`. Nothing that cannot be read stops the reading; it is listed
    /// in [`Self::problems`].
    pub(crate) fn read(root: &Path) -> Self {
        let mut registry = Self::default();
        if !root.is_dir() {
            registry.missing_root = true;
            return registry;
        }
        match agent_queue::registry::names(root) {
            Ok(names) => {
                for name in names {
                    let directory = match agent_queue::registry::directory(root, &name) {
                        Ok(directory) => directory,
                        Err(error) => {
                            registry.problems.push(format!("agent {name}: {error}"));
                            continue;
                        }
                    };
                    match read_document(&directory.join("agent.json")) {
                        Ok(value) => {
                            registry.loose_tokens.extend(document_tokens(&value));
                            match Generation::from_document(
                                &value,
                                Some(directory.join("queue")),
                                None,
                            ) {
                                Some(generation) => registry.live.push(generation),
                                None => registry
                                    .problems
                                    .push(format!("agent {name}: its record has no name or token")),
                            }
                        }
                        Err(error) => registry.problems.push(format!("agent {name}: {error}")),
                    }
                }
            }
            Err(error) => registry
                .problems
                .push(format!("the registry's agents cannot be listed: {error}")),
        }
        let archive = root.join("archive");
        match entry_names(&archive) {
            Ok(entries) => {
                for entry in entries {
                    if entry == "bridges" {
                        // Deregistered chat bridges (#3085), not an
                        // agent archive entry.
                        continue;
                    }
                    let path = archive.join(&entry);
                    // An entry is a directory holding the record and the queue; a few older
                    // entries are the record itself, with no queue.
                    let (record, queue) = if path.is_dir() {
                        (path.join("agent.json"), Some(path.join("queue")))
                    } else {
                        (path.clone(), None)
                    };
                    // An unreadable archived record could hold the
                    // generation a queue judgment needs, so it is a
                    // problem, never a silent absence. The entry
                    // name carries a token and stays out of the text.
                    match read_document(&record) {
                        Ok(value) => {
                            registry.loose_tokens.extend(document_tokens(&value));
                            match Generation::from_document(&value, queue, Some(entry.clone())) {
                                Some(generation) => registry.archived.push(generation),
                                None => registry.problems.push(
                                    "an archived agent record has no name or token".to_owned(),
                                ),
                            }
                        }
                        Err(_) => registry
                            .problems
                            .push("an archived agent record cannot be read".to_owned()),
                    }
                }
            }
            Err(error) => registry
                .problems
                .push(format!("the registry's archive cannot be listed: {error}")),
        }
        let aliases = agent_queue::registry::aliases_directory(root);
        match record_names(&aliases) {
            Ok(names) => {
                for name in names {
                    match read_document(&aliases.join(&name)) {
                        Ok(value) => {
                            registry.loose_tokens.extend(document_tokens(&value));
                            if let (Some(old), Some(new), Some(token), Some(expires)) = (
                                text(&value, "old"),
                                text(&value, "new"),
                                text(&value, "token"),
                                value.get("expires").and_then(Value::as_f64),
                            ) {
                                registry.aliases.push(Alias {
                                    old: old.to_owned(),
                                    new: new.to_owned(),
                                    token: token.to_owned(),
                                    expires,
                                });
                            } else {
                                registry
                                    .problems
                                    .push("an alias record cannot be read".to_owned());
                            }
                        }
                        Err(error) => registry.problems.push(format!("alias {error}")),
                    }
                }
            }
            Err(error) => registry
                .problems
                .push(format!("the registry's aliases cannot be listed: {error}")),
        }
        let renames = root.join(".renames");
        match record_names(&renames) {
            Ok(names) => {
                for name in names {
                    // A journal that cannot be formed could be hiding
                    // the rename a queue judgment must wait for.
                    match read_document(&renames.join(&name)) {
                        Ok(value) => {
                            registry.loose_tokens.extend(document_tokens(&value));
                            if let (Some(old), Some(new), Some(token)) = (
                                text(&value, "old"),
                                text(&value, "new"),
                                text(&value, "token"),
                            ) {
                                registry.rename_journals.push((
                                    old.to_owned(),
                                    new.to_owned(),
                                    token.to_owned(),
                                ));
                            } else {
                                registry
                                    .problems
                                    .push("a rename journal cannot be read".to_owned());
                            }
                        }
                        Err(_) => registry
                            .problems
                            .push("a rename journal cannot be read".to_owned()),
                    }
                }
            }
            Err(error) => registry.problems.push(format!(
                "the registry's rename journals cannot be listed: {error}"
            )),
        }
        for (directory, kind) in [(".revives", "revive"), (".restarts", "restart")] {
            let journals = root.join(directory);
            match record_names(&journals) {
                Ok(names) => {
                    for name in names {
                        match read_document(&journals.join(&name)) {
                            Ok(value) => {
                                // The candidate generation is `new_token`; the
                                // document walk collects it (and `old_token`)
                                // even when the structured journal entry cannot
                                // be formed (#2743 r9/r10).
                                registry.loose_tokens.extend(document_tokens(&value));
                                // A switch or replace journal in
                                // `.restarts/` carries `token`, not
                                // `old_token`, and it's an incomplete
                                // restart here rather than damage.
                                if let (Some(agent), Some(old_token)) = (
                                    text(&value, "name"),
                                    text(&value, "old_token").or_else(|| text(&value, "token")),
                                ) {
                                    let entry = (agent.to_owned(), old_token.to_owned());
                                    if kind == "revive" {
                                        registry.revive_journals.push(entry);
                                    } else {
                                        registry.restart_journals.push(entry);
                                    }
                                } else {
                                    registry
                                        .problems
                                        .push(format!("a {kind} journal cannot be read"));
                                }
                            }
                            Err(_) => registry
                                .problems
                                .push(format!("a {kind} journal cannot be read")),
                        }
                    }
                }
                Err(error) => registry.problems.push(format!(
                    "the registry's {kind} journals cannot be listed: {error}"
                )),
            }
        }
        // Abandoned revive/restart attempts keep their journal and candidate
        // record as evidence; their old and new tokens are generations a
        // stored error may quote, so collect them for masking (#2743 r9).
        for (directory, kind) in [(".revives", "revive"), (".restarts", "restart")] {
            let abandoned = root.join(directory).join(".abandoned");
            if !abandoned.is_dir() {
                continue;
            }
            match entry_names(&abandoned) {
                Ok(entries) => {
                    for entry in entries {
                        let attempt = abandoned.join(&entry);
                        if !attempt.is_dir() {
                            continue;
                        }
                        for file in ["abandoned.json", "journal.json"] {
                            if let Ok(value) = read_document(&attempt.join(file)) {
                                registry.loose_tokens.extend(document_tokens(&value));
                            }
                        }
                        if let Ok(value) = read_document(&attempt.join("operation/new/agent.json"))
                        {
                            registry.loose_tokens.extend(document_tokens(&value));
                        }
                    }
                }
                Err(error) => registry.problems.push(format!(
                    "the registry's abandoned {kind} attempts cannot be listed: {error}"
                )),
            }
        }
        if registry.live.is_empty() {
            registry.problems.push(
                "the registry holds no agents, so every bound request resolves as gone".to_owned(),
            );
        }
        registry
    }

    pub(crate) fn live_named(&self, name: &str) -> Option<&Generation> {
        self.live.iter().find(|generation| generation.name == name)
    }

    /// The live alias of `name` at `now_seconds`: the name it reaches. As agentctl itself
    /// resolves one, an alias counts only while its token still names the agent registered at
    /// the name it reaches.
    pub(crate) fn alias_of(&self, name: &str, now_seconds: f64) -> Option<&Alias> {
        self.aliases.iter().find(|alias| {
            alias.old == name
                && alias.expires > now_seconds
                && self
                    .live_named(&alias.new)
                    .is_some_and(|generation| generation.token == alias.token)
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Resolution.

/// What the registry says about the agent a request is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Resolution {
    /// No generation token is recorded (the bridge's own target, or a record older than bound
    /// threads): the request is delivered by name. `registered` says whether the name is.
    Untracked {
        name: String,
        registered: bool,
        alias_of: Option<String>,
    },
    /// The registered agent of that name is the recorded generation.
    Same { name: String },
    /// The recorded generation is registered under another name: it was renamed.
    Renamed { from: String, to: String },
    /// The recorded generation was revived; `successor` is the registered agent it became.
    Revived {
        from: String,
        successor: String,
        chain: Vec<String>,
    },
    /// The name is registered to a different generation, and no revive leads there from the
    /// recorded one.
    NameReused {
        name: String,
        recorded_token: String,
        current_token: String,
    },
    /// No registered agent answers to the recorded generation.
    Gone { name: String },
    /// More than one registered agent answers to the recorded generation.
    Ambiguous {
        name: String,
        candidates: Vec<String>,
    },
    /// A rename or revive that involves the agent is incomplete.
    JournalWait { name: String, detail: String },
}

impl Resolution {
    /// The class name, as `--json` gives it.
    pub(crate) fn class(&self) -> &'static str {
        match self {
            Self::Untracked { .. } => "untracked",
            Self::Same { .. } => "same",
            Self::Renamed { .. } => "renamed",
            Self::Revived { .. } => "revived",
            Self::NameReused { .. } => "name-reused",
            Self::Gone { .. } => "gone",
            Self::Ambiguous { .. } => "ambiguous",
            Self::JournalWait { .. } => "journal-wait",
        }
    }

    /// The registered agent whose queue may hold the request's prompt, when there is exactly
    /// one.
    pub(crate) fn live_target(&self) -> Option<&str> {
        match self {
            Self::Untracked {
                name,
                registered: true,
                alias_of,
            } => Some(alias_of.as_deref().unwrap_or(name)),
            Self::Untracked { alias_of, .. } => alias_of.as_deref(),
            Self::Same { name } => Some(name),
            Self::Renamed { to, .. } => Some(to),
            Self::Revived { successor, .. } => Some(successor),
            Self::NameReused { name, .. } => Some(name),
            Self::Gone { .. } | Self::Ambiguous { .. } | Self::JournalWait { .. } => None,
        }
    }

    /// One line for text.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Untracked {
                name,
                registered,
                alias_of,
            } => match (registered, alias_of) {
                (_, Some(new)) => {
                    format!("{name} (no generation recorded; a live alias of {new})")
                }
                (true, None) => format!("{name} (no generation recorded; registered)"),
                (false, None) => {
                    format!("{name} (no generation recorded; no agent is registered by that name)")
                }
            },
            Self::Same { name } => format!("{name} (the recorded generation)"),
            Self::Renamed { from, to } => {
                format!("{from} was renamed to {to} (the same generation, the same queue)")
            }
            Self::Revived {
                from,
                successor,
                chain,
            } => format!(
                "{from} was revived as {successor} ({} generation(s) on; a new queue)",
                chain.len()
            ),
            Self::NameReused {
                name,
                recorded_token,
                current_token,
            } => format!(
                "{name} is registered to another generation ({}), not the recorded one ({})",
                generation_label(current_token),
                generation_label(recorded_token)
            ),
            Self::Gone { name } => {
                format!("{name}: no registered agent answers to the recorded generation")
            }
            Self::Ambiguous { name, candidates } => format!(
                "{name}: more than one registered agent answers to the recorded generation: {}",
                candidates.join(", ")
            ),
            Self::JournalWait { name, detail } => format!("{name}: {detail}"),
        }
    }

    fn document(&self) -> Value {
        let mut document = match self {
            Self::Untracked {
                name,
                registered,
                alias_of,
            } => json!({"agent": name, "registered": registered, "alias_of": alias_of}),
            Self::Same { name } => json!({"agent": name}),
            Self::Renamed { from, to } => json!({"from": from, "to": to}),
            Self::Revived {
                from,
                successor,
                chain,
            } => json!({"from": from, "successor": successor, "chain": chain}),
            Self::NameReused {
                name,
                recorded_token,
                current_token,
            } => {
                json!({"agent": name, "recorded_token": recorded_token, "current_token": current_token})
            }
            Self::Gone { name } => json!({"agent": name}),
            Self::Ambiguous { name, candidates } => {
                json!({"agent": name, "candidates": candidates})
            }
            Self::JournalWait { name, detail } => json!({"agent": name, "detail": detail}),
        };
        document["class"] = json!(self.class());
        document
    }
}

/// What `registry` says about agent `name`, recorded with generation `token` (none for a request
/// delivered by name), at `now_seconds`. The order is fixed: an incomplete journal first; then
/// the exact token (the same name, or a rename); then the revive chain; then a name that another
/// generation holds; then gone.
pub(crate) fn classify(
    name: &str,
    token: Option<&str>,
    registry: &Registry,
    now_seconds: f64,
) -> Resolution {
    let journal = registry
        .rename_journals
        .iter()
        .find(|(old, new, journal_token)| {
            old == name || new == name || token.is_some_and(|token| token == journal_token)
        })
        .map(|(old, new, _)| format!("a rename of {old} to {new} is incomplete"))
        .or_else(|| {
            registry
                .revive_journals
                .iter()
                .find(|(agent, old_token)| {
                    agent == name || token.is_some_and(|token| token == old_token)
                })
                .map(|(agent, _)| format!("a revive of {agent} is incomplete"))
        })
        .or_else(|| {
            registry
                .restart_journals
                .iter()
                .find(|(agent, old_token)| {
                    agent == name || token.is_some_and(|token| token == old_token)
                })
                .map(|(agent, _)| format!("a restart of {agent} is incomplete"))
        });
    if let Some(detail) = journal {
        return Resolution::JournalWait {
            name: name.to_owned(),
            detail,
        };
    }
    let Some(token) = token else {
        return Resolution::Untracked {
            name: name.to_owned(),
            registered: registry.live_named(name).is_some(),
            alias_of: registry
                .alias_of(name, now_seconds)
                .map(|alias| alias.new.clone()),
        };
    };
    let exact: Vec<&Generation> = registry
        .live
        .iter()
        .filter(|generation| generation.token == token)
        .collect();
    match exact.as_slice() {
        [only] if only.name == name => {
            return Resolution::Same {
                name: name.to_owned(),
            }
        }
        [only] => {
            return Resolution::Renamed {
                from: name.to_owned(),
                to: only.name.clone(),
            }
        }
        [] => {}
        many => {
            return Resolution::Ambiguous {
                name: name.to_owned(),
                candidates: many
                    .iter()
                    .map(|generation| generation.name.clone())
                    .collect(),
            }
        }
    }
    // The revive chain: a registered successor revived from the token (or keeping it among its
    // former tokens), else exactly one archived generation revived from it, followed again.
    let mut current = token.to_owned();
    let mut chain = Vec::new();
    for _ in 0..MAX_REVIVE_HOPS {
        let successors: Vec<&Generation> = registry
            .live
            .iter()
            .filter(|generation| {
                generation.revived_from.as_deref() == Some(current.as_str())
                    || generation.former_tokens.contains(&current)
            })
            .collect();
        match successors.as_slice() {
            [only] => {
                chain.push(only.token.clone());
                return Resolution::Revived {
                    from: name.to_owned(),
                    successor: only.name.clone(),
                    chain,
                };
            }
            [] => {}
            many => {
                return Resolution::Ambiguous {
                    name: name.to_owned(),
                    candidates: many
                        .iter()
                        .map(|generation| generation.name.clone())
                        .collect(),
                }
            }
        }
        // One generation can have more than one archive entry (an `-adopt-failed` variant, say):
        // it is one successor, not two.
        let mut archived: Vec<&Generation> = registry
            .archived
            .iter()
            .filter(|generation| generation.revived_from.as_deref() == Some(current.as_str()))
            .collect();
        archived.sort_by(|left, right| left.token.cmp(&right.token));
        archived.dedup_by(|left, right| left.token == right.token);
        match archived.as_slice() {
            [only] => {
                chain.push(only.token.clone());
                current.clone_from(&only.token);
            }
            [] => break,
            many => {
                return Resolution::Ambiguous {
                    name: name.to_owned(),
                    candidates: many.iter().map(|generation| generation.place()).collect(),
                }
            }
        }
    }
    if let Some(holder) = registry.live_named(name) {
        return Resolution::NameReused {
            name: name.to_owned(),
            recorded_token: token.to_owned(),
            current_token: holder.token.clone(),
        };
    }
    Resolution::Gone {
        name: name.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// Queue evidence.

/// One queue's answer for a request's prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Evidence {
    /// Whose queue: `NAME` or `NAME (archived as ENTRY)`.
    pub(crate) queue: String,
    /// `absent`, `pending`, `inflight`, `processed`, `failed`, `cancelled`, `not read (...)`, or
    /// `unreadable: ...`.
    pub(crate) state: String,
}

fn queue_state(generation: &Generation, message_id: &str) -> String {
    if !generation.queue_backed() {
        return format!("not read ({} keeps no queue directory)", generation.adapter);
    }
    let Some(queue) = &generation.queue else {
        return "not read (an archived record kept with no queue)".to_owned();
    };
    match agent_queue::queue::message_state(queue, message_id) {
        Ok(None) => "absent".to_owned(),
        Ok(Some(state)) => match state {
            agent_queue::queue::MessageState::Pending => "pending",
            agent_queue::queue::MessageState::Inflight => "inflight",
            agent_queue::queue::MessageState::Processed => "processed",
            agent_queue::queue::MessageState::Failed => "failed",
            agent_queue::queue::MessageState::Cancelled => "cancelled",
        }
        .to_owned(),
        Err(error) => {
            // The queue error names the masked path; under
            // --show-tokens the text form shows the raw one, like
            // every other field (#2743 r7).
            let shown = if crate::cli::tokens_shown() {
                error.to_string().replace(
                    &agent_queue::error::display_path(queue),
                    &queue.display().to_string(),
                )
            } else {
                error.to_string()
            };
            format!("unreadable: {shown}")
        }
    }
}

/// The queues that may hold `request`'s prompt, given `resolution`: the registered agent it
/// resolves to, the archived generations of its token and of each revive on the chain, and, for
/// a reused name, the queue of the agent that holds the name now.
fn evidence(request: &Request, resolution: &Resolution, registry: &Registry) -> Vec<Evidence> {
    let mut tokens: Vec<&str> = request.target_token.iter().map(String::as_str).collect();
    if let Resolution::Revived { chain, .. } = resolution {
        tokens.extend(chain.iter().map(String::as_str));
    }
    let mut found = Vec::new();
    for generation in registry
        .archived
        .iter()
        .filter(|generation| tokens.contains(&generation.token.as_str()))
    {
        found.push(Evidence {
            queue: generation.place(),
            state: queue_state(generation, &request.message_id),
        });
    }
    if let Some(name) = resolution.live_target() {
        if let Some(generation) = registry.live_named(name) {
            found.push(Evidence {
                queue: generation.place(),
                state: queue_state(generation, &request.message_id),
            });
        }
    }
    if let Resolution::Ambiguous { candidates, .. } = resolution {
        for name in candidates {
            if let Some(generation) = registry.live_named(name) {
                found.push(Evidence {
                    queue: generation.place(),
                    state: queue_state(generation, &request.message_id),
                });
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------
// The listing.

/// One listed request.
#[derive(Clone, Debug)]
struct Entry {
    request: Request,
    reply_id: Option<String>,
    /// The agent the request is for, and whether that is the bridge's own target.
    agent: String,
    from_bridge: bool,
    resolution: Resolution,
    evidence: Vec<Evidence>,
    /// Every generation token in the registry snapshot, for masking
    /// stored error text (#2743 r8).
    known_tokens: Vec<String>,
}

impl Entry {
    /// Stored error text as it may be shown (#2743 r7/r8): every
    /// generation token in the registry snapshot replaces
    /// boundary-delimited (any length), then the shared scan masks
    /// token-shaped runs — unless --show-tokens was given. The JSON
    /// redactor then sees the same masked text the operator reads.
    fn masked_error(&self, error: &str) -> String {
        if crate::cli::tokens_shown() {
            return error.to_owned();
        }
        let mut masked = error.to_owned();
        let mut known: Vec<&str> = self
            .request
            .target_token
            .iter()
            .map(String::as_str)
            .collect();
        known.extend(self.known_tokens.iter().map(String::as_str));
        known.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        known.dedup();
        for token in known {
            masked = replace_known_token(&masked, token);
        }
        crate::subagents::display_token_shapes(&masked)
    }

    fn document(&self, now_millis: u64) -> Value {
        json!({
            "key": self.request.key,
            "reply_id": self.reply_id,
            "message_number": self.request.message_number,
            "thread_id": self.request.thread_id,
            "phase": self.request.phase,
            "admitted_at_millis": self.request.admitted_at_millis,
            "age_seconds": self.request.age_millis(now_millis).map(|age| age / 1_000),
            "delivery_started_at_millis": self.request.delivery_started_at_millis,
            "busy": self.request.busy(),
            "target": {
                "agent": self.agent,
                "token": self.request.target_token,
                "bridge_target": self.from_bridge,
            },
            "resolution": self.resolution.document(),
            "evidence": self.evidence.iter().map(|found| json!({"queue": found.queue, "state": found.state})).collect::<Vec<_>>(),
            "last_error": self.request.delivery_error.as_deref().map(|error| {
                one_line(
                    &self.masked_error(error),
                    ERROR_CHARS,
                )
            }),
            "excerpt": self.request.excerpt,
        })
    }

    fn lines(&self, now_millis: u64) -> Vec<String> {
        let mut head = format!("- {}", shown(short(&self.request.key)));
        if let Some(id) = &self.reply_id {
            head.push_str(&format!(" (reply id {id})"));
        }
        if let Some(number) = self.request.message_number {
            head.push_str(&format!(" :email:{number}"));
        }
        head.push_str(&format!(", {}", shown(&self.request.phase)));
        match (
            self.request.admitted_at_millis,
            self.request.age_millis(now_millis),
        ) {
            (Some(admitted), Some(age)) => head.push_str(&format!(
                ", admitted {} ({} ago)",
                crate::chat_trace::et_stamp(admitted as f64 / 1_000.0),
                crate::chat_service::age_text(age)
            )),
            _ => head.push_str(", admission time unknown"),
        }
        let mut lines = vec![head];
        if let Some(thread) = &self.request.thread_id {
            lines.push(format!("  thread: {}", shown(thread)));
        }
        lines.push(format!(
            "  for: {}{}",
            shown(&self.agent),
            match (&self.request.target_token, self.from_bridge) {
                (Some(token), _) => {
                    format!(" (generation {})", generation_label(token))
                }
                (None, true) => " (the bridge's own target)".to_owned(),
                (None, false) => String::new(),
            }
        ));
        lines.push(format!(
            "  registry: {}",
            shown(&self.resolution.describe())
        ));
        for found in &self.evidence {
            lines.push(format!(
                "  queue of {}: {}",
                shown(&found.queue),
                shown(&found.state)
            ));
        }
        if let Some(error) = &self.request.delivery_error {
            let error = self.masked_error(error);
            lines.push(format!("  last error: {}", one_line(&error, ERROR_CHARS)));
        } else if self.request.waiting() {
            lines.push("  last error: none recorded (no delivery attempt yet)".to_owned());
        }
        if !self.request.excerpt.is_empty() {
            lines.push(format!("  message: \"{}\"", self.request.excerpt));
        }
        lines
    }
}

/// The reply aliases the bridge assigned, by request key, as the bridge writes them.
fn reply_ids(state_root: &Path) -> std::collections::BTreeMap<String, String> {
    let Ok(value) = read_document(&state_root.join("reply-aliases.json")) else {
        return std::collections::BTreeMap::new();
    };
    value
        .get("aliases")
        .and_then(Value::as_array)
        .map(|aliases| {
            aliases
                .iter()
                .filter_map(|entry| {
                    Some((
                        text(entry, "request_key")?.to_owned(),
                        crate::chat_runtime::format_reply_alias(number(entry, "alias")?),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The registry the bridge state lives in, when it lives under `REGISTRY/bridges/NAME`.
pub(crate) fn registry_of_state(state_root: &Path) -> Option<PathBuf> {
    let parent = state_root.parent()?;
    (parent.file_name()? == "bridges").then(|| parent.parent().map(Path::to_path_buf))?
}

pub(crate) fn same_directory(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// List the requests of the bridge state at `state_root`, resolved against the registry at
/// `registry_root`, as `options` asks. Reads only; see the module documentation.
pub(crate) fn report(state_root: &Path, registry_root: &Path, options: &Options) -> Report {
    let now = options.now_millis;
    let header_context = format!(
        "{} (registry {}; bound {}{}; {}; read without locks, so a moment may separate its parts)",
        shown(&state_root.display().to_string()),
        shown(&registry_root.display().to_string()),
        crate::chat_service::age_text(
            u64::try_from(options.older_than.as_millis()).unwrap_or(u64::MAX)
        ),
        if options.older_than == STRANDED_AFTER {
            ", the default"
        } else {
            ""
        },
        crate::chat_trace::et_stamp(now as f64 / 1_000.0),
    );
    let requests_directory = state_root.join("requests");
    let names = match record_names(&requests_directory) {
        Ok(names) if requests_directory.is_dir() => names,
        Ok(_) => {
            let reason = format!("{} does not exist", requests_directory.display());
            return unreadable(state_root, registry_root, now, &reason);
        }
        Err(reason) => return unreadable(state_root, registry_root, now, &reason),
    };
    let mut problems = Vec::new();
    if let Some(home) = registry_of_state(state_root) {
        if !same_directory(&home, registry_root) {
            problems.push(format!(
                "this bridge state lives under the registry {}, but {} was given: pass --registry {} to resolve its agents there",
                home.display(),
                registry_root.display(),
                home.display()
            ));
        }
    }
    let bridge_agent = read_document(&state_root.join("bridge.json"))
        .ok()
        .and_then(|value| {
            value
                .get("config")
                .and_then(|config| text(config, "agent_name"))
                .map(str::to_owned)
        });
    let registry = Registry::read(registry_root);
    problems.extend(
        registry
            .problems
            .iter()
            .map(|problem| format!("registry: {problem}")),
    );
    let ids = reply_ids(state_root);
    let mut requests = Vec::new();
    // Records this listing cannot judge make it incomplete: it never reports "nothing stranded"
    // over a record it could not read or place.
    let mut unjudged: Vec<(String, String)> = Vec::new();
    for name in &names {
        let key = name.strip_suffix(".json").unwrap_or(name);
        match read_document(&requests_directory.join(name)) {
            Ok(value) => requests.push(Request::from_document(key, &value)),
            Err(error) => unjudged.push((
                key.to_owned(),
                format!("its record cannot be read: {error}"),
            )),
        }
    }
    for request in &requests {
        if !KNOWN_PHASES.contains(&request.phase.as_str()) {
            unjudged.push((
                request.key.clone(),
                format!(
                    "its phase {:?} is not one this listing knows",
                    request.phase
                ),
            ));
        } else if request.waiting() && request.admitted_at_millis.is_none() {
            unjudged.push((
                request.key.clone(),
                "it waits, but its record has no admission time".to_owned(),
            ));
        }
    }
    if registry.missing_root {
        unjudged.push((
            "registry".to_owned(),
            format!(
                "{} does not exist, so no agent can be resolved: pass --registry",
                registry_root.display()
            ),
        ));
    }
    let incomplete = !unjudged.is_empty();
    requests.sort_by_key(|request| (request.admitted_at_millis.unwrap_or(0), request.key.clone()));
    let now_seconds = now as f64 / 1_000.0;
    let entry = |request: &Request| {
        let (agent, from_bridge) = match (&request.target_agent, &bridge_agent) {
            (Some(agent), _) => (agent.clone(), false),
            (None, Some(agent)) => (agent.clone(), true),
            (None, None) => ("the bridge's own target (unreadable)".to_owned(), true),
        };
        let resolution = classify(
            &agent,
            request.target_token.as_deref(),
            &registry,
            now_seconds,
        );
        let evidence = evidence(request, &resolution, &registry);
        Entry {
            request: request.clone(),
            reply_id: ids.get(&request.key).cloned(),
            agent,
            from_bridge,
            resolution,
            evidence,
            known_tokens: registry.known_tokens(),
        }
    };
    let stranded: Vec<Entry> = requests
        .iter()
        .filter(|request| request.stranded(now, options.older_than))
        .map(entry)
        .collect();
    let waiting: Vec<Entry> = if options.all {
        requests
            .iter()
            .filter(|request| request.waiting() && !request.stranded(now, options.older_than))
            .map(entry)
            .collect()
    } else {
        Vec::new()
    };
    let uncertain: Vec<Entry> = if options.all {
        requests
            .iter()
            .filter(|request| request.unsettled_uncertain())
            .map(entry)
            .collect()
    } else {
        Vec::new()
    };
    let count = |phase: &str| {
        requests
            .iter()
            .filter(|request| request.phase == phase)
            .count()
    };
    let journal_place =
        std::fs::canonicalize(state_root).unwrap_or_else(|_| state_root.to_path_buf());
    let journal = crate::chat_runtime::deregister::deregistration(&journal_place);
    if let Some(code) = journal.code() {
        problems.push(format!(
            "{code} stage {}; this is not a live bridge and no repair command applies",
            journal.stage().unwrap_or_default()
        ));
    }
    let document = json!({
        "schema": SCHEMA,
        "deregistration": crate::chat_runtime::deregister::deregistration_status(&journal_place),
        "state": state_root.display().to_string(),
        "registry": registry_root.display().to_string(),
        "complete": !incomplete,
        "unjudged": unjudged
            .iter()
            .map(|(record, why)| json!({"record": record, "why": why}))
            .collect::<Vec<_>>(),
        "bridge_agent": bridge_agent,
        "now_millis": now,
        "older_than_seconds": options.older_than.as_secs(),
        "snapshot": "read without locks; a moment may separate its parts",
        "counts": {
            "retained": requests.len(),
            "pending": count("pending"),
            "submitting": count("submitting"),
            "stranded": stranded.len(),
        },
        "stranded": stranded.iter().map(|entry| entry.document(now)).collect::<Vec<_>>(),
        "waiting": options.all.then(|| waiting.iter().map(|entry| entry.document(now)).collect::<Vec<_>>()),
        "uncertain": options.all.then(|| uncertain.iter().map(|entry| entry.document(now)).collect::<Vec<_>>()),
        "problems": problems,
    });
    let summary = if stranded.is_empty() {
        format!(
            "none of the {} retained request(s) is stranded",
            requests.len()
        )
    } else {
        format!("{} stranded request(s)", stranded.len())
    };
    let mut lines = vec![if incomplete {
        format!(
            "chat stranded: INCOMPLETE: {} record(s) could not be judged, so this is not the whole \
             picture; of the rest, {summary} in {header_context}",
            unjudged.len()
        )
    } else {
        format!("chat stranded: {summary} in {header_context}")
    }];
    for (record, why) in &unjudged {
        lines.push(format!("- cannot judge {}: {}", shown(record), shown(why)));
    }
    for entry in &stranded {
        lines.extend(entry.lines(now));
    }
    if options.all {
        lines.push(format!(
            "waiting, not stranded (younger than the bound, or waiting on a busy agent): {}",
            waiting.len()
        ));
        for entry in &waiting {
            lines.extend(entry.lines(now));
        }
        lines.push(format!(
            "uncertain delivery, not settled (settle with `agentctl chat settle`): {}",
            uncertain.len()
        ));
        for entry in &uncertain {
            lines.extend(entry.lines(now));
        }
    }
    for problem in &problems {
        lines.push(format!("note: {}", shown(problem)));
    }
    Report {
        document,
        text: lines.join("\n"),
        exit_code: if incomplete {
            EXIT_UNREADABLE
        } else if stranded.is_empty() {
            0
        } else {
            EXIT_STRANDED
        },
    }
}

fn unreadable(state_root: &Path, registry_root: &Path, now: u64, reason: &str) -> Report {
    Report {
        document: json!({
            "schema": SCHEMA,
            "state": state_root.display().to_string(),
            "registry": registry_root.display().to_string(),
            "complete": false,
            "now_millis": now,
            "error": format!("the requests of this bridge state cannot be listed: {reason}"),
        }),
        text: format!(
            "chat stranded: the requests of {} cannot be listed: {}",
            shown(&state_root.display().to_string()),
            shown(reason)
        ),
        exit_code: EXIT_UNREADABLE,
    }
}

#[cfg(test)]
mod tests;
