//! Session lineage: the harness sessions one agent name has run, in order (#686 agent-turnover;
//! design in `ai_docs/transient/2026-10-29-agent-turnover/README.md`).
//!
//! ```text
//! REGISTRY/.lineage/<name>/entries.jsonl   append-only, one JSON object per line
//! ```
//!
//! The directory sits beside the records, not inside an agent's directory, because `stop` and
//! `revive` archive and replace that directory at every generation while the lineage outlives
//! them. Its leading dot keeps it out of every build's scan for layout-1 agents, so no build
//! mistakes it for an agent named `lineage`.
//!
//! The lineage is advisory. Routing, liveness and locks read `agent.json` alone; an entry that
//! cannot be written is a warning and changes no command's outcome, and `history` fills any gap
//! from `REGISTRY/archive/` and the live record, marking those generations `derived`.
//!
//! Entries are written after a lifecycle command ([`Observation`]): the records the command can
//! touch are read before it runs and again after, and a proved difference of a shape that action
//! can cause becomes entries (#3053 lineage-state-failures). A record is absent, present or
//! unreadable; unreadable is never absent, plans nothing for its name and warns. A generation
//! (`kind: generation`) has a `relation` to the one before it: `start`, `adopt`, `resume`
//! (revived on the same session), `fresh` (revived on another or no session), `revived` (a named
//! revive brought an absent name back, with no predecessor proved), `rebound` (the record's
//! session changed in place), `turnover`, `replaced` (a new task in a fresh session, which begins a new line), `fresh-after-restore`, `session-transferred`,
//! `takeover` or `handback`. A `line` groups the generations of one continuous piece of work;
//! `start` begins a new one, so a reused name does not run two unrelated agents together, and
//! the current line is the last usable entry of the name's own file in append order, never the
//! clock. `ended` closes a generation and `renamed` links two names. A change two commands
//! record at once is written once, judged against the latest state, so a rename or rebind that
//! happens again is new again and a concurrent end keeps the first writer's reason.
//!
//! Readers ignore keys and kinds they do not know. Foreign and unknown lines are shown raw and
//! decide nothing; only a usable v1 entry of a known kind decides a repeat, line, end, gap or
//! session owner, and a known kind that is not usable is unreadable. A writer refuses to append
//! to a file holding a line of another major schema (`agentctl-lineage/v2`), and says so. State
//! is read as bounded regular files, with no link followed below the registry and no pipe waited
//! on. History shows what it can with the damage in `problems`; a session search refuses a
//! partial census by name rather than answer nobody.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde_json::{json, Map, Value};

use agent_queue::registry;

/// The lineage directory inside a registry.
pub const DIRECTORY: &str = ".lineage";
/// The schema every entry this build writes carries.
pub const SCHEMA: &str = "agentctl-lineage/v1";
const SCHEMA_FAMILY: &str = "agentctl-lineage/";
const ENTRIES: &str = "entries.jsonl";
/// The one generous cap on a lineage or record file: 16 MiB of entries is
/// tens of thousands of lifecycle changes, and a file past it is a problem
/// to report, not a file to truncate.
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
/// How many names one `history` rename walk loads. Entries are taken once
/// and the walk is iterative, so a cycle needs no call depth to end; this
/// bound only stops a planted chain of files, and it is reported when it bites.
const MAX_LINEAGE_NAMES: usize = 256;
/// How long an append waits for another writer's lock before giving up with a warning.
const LOCK_WAIT: Duration = Duration::from_secs(5);

type Result<T> = std::result::Result<T, String>;

/// `REGISTRY/.lineage/<name>/entries.jsonl`.
#[must_use]
pub fn entries_path(registry_root: &Path, name: &str) -> PathBuf {
    registry_root.join(DIRECTORY).join(name).join(ENTRIES)
}

/// `REGISTRY/.lineage/<name>/turnover.json`: the journal of a turnover in progress.
#[must_use]
pub fn turnover_path(registry_root: &Path, name: &str) -> PathBuf {
    registry_root
        .join(DIRECTORY)
        .join(name)
        .join("turnover.json")
}

/// `REGISTRY/.lineage/<name>`, created (mode 0700) when missing.
///
/// # Errors
///
/// An invalid name, or a directory that cannot be created safely.
pub fn name_directory(registry_root: &Path, name: &str) -> Result<PathBuf> {
    if !registry::is_agent_name(name) {
        return Err(format!("{name:?} is not an agent name"));
    }
    let directory = registry_root.join(DIRECTORY);
    agent_queue::fsio::create_private_directory(&directory, "agent lineage", false, true)
        .map_err(|error| error.to_string())?;
    let own = directory.join(name);
    agent_queue::fsio::create_private_directory(&own, "agent lineage", false, true)
        .map_err(|error| error.to_string())?;
    Ok(own)
}

/// `REGISTRY/.lineage/<name>/handoffs`, created (mode 0700) when missing: one handoff per
/// turnover, `<seq>.md`.
///
/// # Errors
///
/// As for [`name_directory`].
pub fn handoffs_directory(registry_root: &Path, name: &str) -> Result<PathBuf> {
    let handoffs = name_directory(registry_root, name)?.join("handoffs");
    agent_queue::fsio::create_private_directory(&handoffs, "agent handoffs", false, true)
        .map_err(|error| error.to_string())?;
    Ok(handoffs)
}

/// One generation of an agent as its record shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Generation {
    /// The record's token, which names the generation.
    pub token: String,
    /// The harness (`claude`, `codex`, ...).
    pub harness: Option<String>,
    /// The model, when recorded.
    pub model: Option<String>,
    /// The harness's conversation ID, when recorded.
    pub session: Option<String>,
    /// The agent's working directory.
    pub cwd: Option<String>,
    /// When the record was created (Unix seconds).
    pub created_at: Option<f64>,
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The conversation a record names: a headless agent's session, else its native session, else
/// its flat session or resume value, else a session bound in place (`goal_session_id`), else
/// the one its launch specification names.
#[must_use]
pub fn session_of(record: &Value) -> Option<String> {
    [
        "/headless/session",
        "/native_session/value",
        "/session_value",
        "/resume",
        "/goal_session_id",
        "/launch_spec/native_session/value",
        "/launch/resume",
    ]
    .iter()
    .find_map(|pointer| text(record, pointer))
}

/// The generation a record (flat or nested row) describes, or `None` without a token.
#[must_use]
pub fn generation_of(record: &Value) -> Option<Generation> {
    Some(Generation {
        token: text(record, "/token")?,
        harness: text(record, "/harness").or_else(|| text(record, "/launch/harness")),
        model: text(record, "/model").or_else(|| text(record, "/launch/model")),
        session: session_of(record),
        cwd: text(record, "/cwd").or_else(|| text(record, "/launch/cwd")),
        created_at: record
            .get("created_at")
            .and_then(Value::as_f64)
            .filter(|at| at.is_finite()),
    })
}

/// Untrusted text on one terminal line: every control or direction
/// character as a `\u{hex}` escape, so a planted session cannot clear the
/// screen or forge the next line.
fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() || agent_queue::text::is_direction_control(character) {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(character)));
        } else {
            out.push(character);
        }
    }
    out
}

/// A path as an error may show it: token-bearing components masked, then
/// controls escaped.
fn shown_path(path: &Path) -> String {
    shown(&agent_queue::error::display_path(path))
}

fn over_cap(path: &Path, bytes: u64) -> String {
    format!(
        "{} is {bytes} bytes, over the {MAX_STATE_BYTES}-byte (16 MiB) lineage state limit",
        shown_path(path)
    )
}

/// Whether every directory of `path` below the registry the caller named
/// is a directory and no link. `false` is a missing one; the registry
/// itself is the caller's to name, a link there included.
fn proved_directories(registry_root: &Path, path: &Path) -> Result<bool> {
    let Ok(relative) = path.strip_prefix(registry_root) else {
        return Err(format!(
            "{} is not below the registry {}",
            shown_path(path),
            shown_path(registry_root)
        ));
    };
    let mut current = registry_root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(format!("{} is not a plain registry path", shown_path(path)));
        };
        current.push(name);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(format!("cannot inspect {}: {error}", shown_path(&current)));
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "{} is a link, which is not followed",
                shown_path(&current)
            ));
        }
        if !metadata.is_dir() {
            return Err(format!("{} is not a directory", shown_path(&current)));
        }
    }
    Ok(true)
}

/// The one bounded regular-file reader for entries and records: no link
/// below the registry, no blocking on a pipe, at most [`MAX_STATE_BYTES`].
/// Only a file that is not there is `None`.
fn read_state(registry_root: &Path, path: &Path) -> Result<Option<Vec<u8>>> {
    let parent = path.parent().unwrap_or(registry_root);
    if !proved_directories(registry_root, parent)? {
        return Ok(None);
    }
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", shown_path(path))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", shown_path(path)))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", shown_path(path)));
    }
    if metadata.len() > MAX_STATE_BYTES {
        return Err(over_cap(path, metadata.len()));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {}: {error}", shown_path(path)))?;
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if length > MAX_STATE_BYTES {
        return Err(over_cap(path, length));
    }
    Ok(Some(bytes))
}

/// One directory listed in name order, with every error a problem: an
/// absent directory is empty, and nothing else is.
struct Listing {
    entries: Vec<(OsString, PathBuf)>,
    problems: Vec<String>,
}

fn list_state(registry_root: &Path, path: &Path) -> Listing {
    let mut listing = Listing {
        entries: Vec::new(),
        problems: Vec::new(),
    };
    match proved_directories(registry_root, path) {
        Ok(true) => {}
        Ok(false) => return listing,
        Err(problem) => {
            listing.problems.push(problem);
            return listing;
        }
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return listing,
        Err(error) => {
            listing
                .problems
                .push(format!("cannot list {}: {error}", shown_path(path)));
            return listing;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) => listing.entries.push((entry.file_name(), entry.path())),
            Err(error) => listing.problems.push(format!(
                "cannot list an entry of {}: {error}",
                shown_path(path)
            )),
        }
    }
    listing
        .entries
        .sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    listing
}

/// What one record proved. Only `agent.json` not found is absent.
#[derive(Clone, Debug, PartialEq)]
enum RecordState {
    Absent,
    Present(Generation),
    Unreadable(String),
}

fn parse_record(bytes: &[u8], path: &Path) -> Result<Value> {
    let record: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("{} is not JSON: {error}", shown_path(path)))?;
    if !record.is_object() {
        return Err(format!("{} is not a JSON object", shown_path(path)));
    }
    Ok(record)
}

/// The name and generation a record proves: a name mismatch, a name that
/// is no agent name and a missing token are all unreadable, never absent.
fn record_generation(
    record: &Value,
    path: &Path,
    expected: Option<&str>,
) -> Result<(String, Generation)> {
    let Some(name) = text(record, "/name") else {
        return Err(format!("{} has no agent name", shown_path(path)));
    };
    if let Some(expected) = expected {
        if name != expected {
            return Err(format!(
                "{} names {name:?}, not {expected:?}",
                shown_path(path)
            ));
        }
    } else if !registry::is_agent_name(&name) {
        return Err(format!(
            "{} names {name:?}, which is not an agent name",
            shown_path(path)
        ));
    }
    let generation =
        generation_of(record).ok_or_else(|| format!("{} has no token", shown_path(path)))?;
    Ok((name, generation))
}

/// The live record of `name`, read without a lock (records are replaced
/// atomically): both layouts, a link, a pipe, damage and another name's
/// record are unreadable with a reason.
fn live_state(registry_root: &Path, name: &str) -> RecordState {
    let directory = match registry::directory(registry_root, name) {
        Ok(directory) => directory,
        Err(error) => return RecordState::Unreadable(shown(&error.to_string())),
    };
    let path = directory.join("agent.json");
    match read_state(registry_root, &path) {
        Ok(None) => RecordState::Absent,
        Ok(Some(bytes)) => match parse_record(&bytes, &path)
            .and_then(|record| record_generation(&record, &path, Some(name)))
        {
            Ok((_, generation)) => RecordState::Present(generation),
            Err(problem) => RecordState::Unreadable(problem),
        },
        Err(problem) => RecordState::Unreadable(problem),
    }
}

/// A lifecycle command whose effect on the records becomes lineage entries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// `start NAME`.
    Start(String),
    /// `adopt NAME`.
    Adopt(String),
    /// `stop NAME`.
    Stop(String),
    /// `revive NAME`, or `revive --all` when `None`.
    Revive(Option<String>),
    /// `rename FROM TO`.
    Rename(String, String),
    /// `restore`: revives any agent.
    Restore,
    /// `takeover NAME`.
    Takeover(String),
    /// `handback NAME`.
    Handback(String),
    /// `bind-session`, `bind-profile`, `rebind-slot` or `anchor`: the session may change in place.
    Bind(String),
    /// `retire-stale-registration NAME`: the record is archived without stopping anything.
    Retire(String),
    /// `replace NAME`: the session ends and a fresh one starts a new task (#3137).
    Replace(String, Option<String>),
}

impl Action {
    /// The names whose records the command can change; `None` means every agent.
    fn scope(&self) -> Option<Vec<String>> {
        match self {
            Self::Start(name)
            | Self::Adopt(name)
            | Self::Stop(name)
            | Self::Takeover(name)
            | Self::Handback(name)
            | Self::Bind(name)
            | Self::Retire(name)
            | Self::Revive(Some(name)) => Some(vec![name.clone()]),
            Self::Rename(from, to) => Some(vec![from.clone(), to.clone()]),
            Self::Replace(name, new) => {
                Some(std::iter::once(name.clone()).chain(new.clone()).collect())
            }
            Self::Revive(None) | Self::Restore => None,
        }
    }
}

/// The records a command can touch, read before it runs; [`Observation::after`] writes the
/// difference as entries.
#[derive(Debug)]
pub struct Observation {
    registry: PathBuf,
    action: Action,
    before: Snapshot,
}

/// What one look at the records proved: a state per name, or a registry
/// that could not be listed at all. A scoped look names its absent records
/// too; an unscoped one holds only the names the listing showed, so a name
/// that appears afterwards is another process's.
#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    states: BTreeMap<String, RecordState>,
    problem: Option<String>,
}

fn snapshot(registry_root: &Path, scope: Option<&[String]>) -> Snapshot {
    let names = match scope {
        Some(names) => names.to_vec(),
        None => match registry::names(registry_root) {
            Ok(names) => names,
            Err(error) => {
                return Snapshot {
                    states: BTreeMap::new(),
                    problem: Some(format!(
                        "cannot list the registry {}: {}",
                        shown_path(registry_root),
                        shown(&error.to_string())
                    )),
                };
            }
        },
    };
    Snapshot {
        states: names
            .into_iter()
            .filter(|name| registry::is_agent_name(name))
            .map(|name| {
                let state = live_state(registry_root, &name);
                (name, state)
            })
            .collect(),
        problem: None,
    }
}

/// One entry to append, before [`append`] gives it a sequence number, a time and a line.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    /// The name whose file receives it.
    pub name: String,
    /// The entry's fields.
    pub entry: Map<String, Value>,
}

fn generation_fields(generation: &Generation) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("token".to_owned(), json!(generation.token));
    for (key, value) in [
        ("harness", &generation.harness),
        ("model", &generation.model),
        ("session", &generation.session),
        ("cwd", &generation.cwd),
    ] {
        if let Some(value) = value {
            fields.insert(key.to_owned(), json!(value));
        }
    }
    fields
}

fn generation_entry(
    name: &str,
    generation: &Generation,
    relation: &str,
    predecessor: Option<&Generation>,
) -> Planned {
    let mut entry = generation_fields(generation);
    entry.insert("kind".to_owned(), json!("generation"));
    entry.insert("relation".to_owned(), json!(relation));
    if let Some(previous) = predecessor {
        entry.insert(
            "predecessor".to_owned(),
            json!({"token": previous.token, "session": previous.session}),
        );
    }
    Planned {
        name: name.to_owned(),
        entry,
    }
}

fn ended_entry(name: &str, generation: &Generation, reason: &str) -> Planned {
    let mut entry = generation_fields(generation);
    entry.insert("kind".to_owned(), json!("ended"));
    entry.insert("reason".to_owned(), json!(reason));
    Planned {
        name: name.to_owned(),
        entry,
    }
}

impl Observation {
    /// Read the records `action` can touch.
    #[must_use]
    pub fn before(registry_root: &Path, action: Action) -> Self {
        let before = snapshot(registry_root, action.scope().as_deref());
        Self {
            registry: registry_root.to_path_buf(),
            action,
            before,
        }
    }

    /// Read the records again and append what changed. `succeeded` says whether the command
    /// reported success: a takeover or handback changes no record field, so it is recorded only
    /// then. No blanket success gate stands over the rest, because restore and `revive --all`
    /// record the lanes they did revive on a nonzero exit and a failed start can leave a real
    /// record; the proved state difference is the design. Returns one warning per unreadable
    /// name, unlistable registry and entry that could not be written; the lineage is advisory,
    /// so the caller only prints them.
    #[must_use]
    pub fn after(self, succeeded: bool) -> Vec<String> {
        let after = snapshot(&self.registry, self.action.scope().as_deref());
        let mut warnings = Vec::new();
        for (when, look) in [("before", &self.before), ("after", &after)] {
            if let Some(problem) = &look.problem {
                warnings.push(format!(
                    "agentctl: lineage not recorded: {when} the command, {problem}"
                ));
            }
        }
        let names: BTreeSet<&String> = self
            .before
            .states
            .keys()
            .chain(after.states.keys())
            .collect();
        for name in names {
            let reasons: Vec<String> = [("before", &self.before), ("after", &after)]
                .into_iter()
                .filter_map(|(when, look)| match look.states.get(name) {
                    Some(RecordState::Unreadable(problem)) => {
                        Some(format!("{when} the command: {problem}"))
                    }
                    _ => None,
                })
                .collect();
            if !reasons.is_empty() {
                warnings.push(format!(
                    "agentctl: lineage of {name} not recorded: its record was unreadable {}",
                    reasons.join("; ")
                ));
            }
        }
        for planned in self.plan_snapshot(&after, succeeded) {
            if let Err(error) = append(&self.registry, &planned.name, planned.entry) {
                warnings.push(format!(
                    "agentctl: lineage of {} not recorded: {error}",
                    planned.name
                ));
            }
        }
        warnings
    }

    /// The entries the change from `self.before` to the present records in
    /// `after` calls for, in the order to write. A name the first look
    /// held and `after` does not is absent.
    #[must_use]
    pub fn plan(&self, after: &BTreeMap<String, Generation>, succeeded: bool) -> Vec<Planned> {
        let mut states: BTreeMap<String, RecordState> = self
            .before
            .states
            .keys()
            .map(|name| (name.clone(), RecordState::Absent))
            .collect();
        for (name, generation) in after {
            states.insert(name.clone(), RecordState::Present(generation.clone()));
        }
        self.plan_snapshot(
            &Snapshot {
                states,
                problem: None,
            },
            succeeded,
        )
    }

    /// One transition table. Start and adopt take absent to present; stop
    /// and retire present to absent; bind a session change on one token;
    /// takeover and handback the same token and session on success;
    /// revive and restore the token and session changes of a name they
    /// saw, a named revive also absent to present as `revived`, and new
    /// names in `revive --all` and restore stay another process's. Rename
    /// requires the target absent before and the same token after. An
    /// unreadable name, or an unlistable registry, plans nothing for it.
    fn plan_snapshot(&self, after: &Snapshot, succeeded: bool) -> Vec<Planned> {
        if self.before.problem.is_some() || after.problem.is_some() {
            return Vec::new();
        }
        if let Action::Replace(from, Some(to)) = &self.action {
            return match (
                self.before.states.get(from),
                after.states.get(from),
                after.states.get(to),
            ) {
                (
                    Some(RecordState::Present(old)),
                    Some(RecordState::Absent),
                    Some(RecordState::Present(new)),
                ) if old.token != new.token => {
                    vec![
                        ended_entry(from, old, "replaced"),
                        generation_entry(to, new, "replaced", Some(old)),
                    ]
                }
                _ => Vec::new(),
            };
        }
        if let Action::Rename(from, to) = &self.action {
            return match (
                self.before.states.get(from),
                self.before.states.get(to),
                after.states.get(from),
                after.states.get(to),
            ) {
                (
                    Some(RecordState::Present(old)),
                    Some(RecordState::Absent),
                    Some(RecordState::Absent),
                    Some(RecordState::Present(new)),
                ) if old.token == new.token => {
                    let mut away = generation_fields(old);
                    away.insert("kind".to_owned(), json!("renamed"));
                    away.insert("to".to_owned(), json!(to));
                    let mut here = generation_fields(new);
                    here.insert("kind".to_owned(), json!("renamed"));
                    here.insert("from".to_owned(), json!(from));
                    vec![
                        Planned {
                            name: from.clone(),
                            entry: away,
                        },
                        Planned {
                            name: to.clone(),
                            entry: here,
                        },
                    ]
                }
                _ => Vec::new(),
            };
        }
        let mut planned = Vec::new();
        for (name, before) in &self.before.states {
            // A name an unscoped listing no longer shows has no record.
            let after = after.states.get(name).unwrap_or(&RecordState::Absent);
            let revive = |planned: &mut Vec<Planned>, old: &Generation, new: &Generation| {
                if old.token != new.token {
                    // Revive replaces only a dead generation.
                    planned.push(ended_entry(name, old, "died"));
                    let relation = if old.session.is_some() && old.session == new.session {
                        "resume"
                    } else if matches!(self.action, Action::Restore) {
                        // Restore writes this entry itself, with its reason; this one repeats it.
                        "fresh-after-restore"
                    } else {
                        "fresh"
                    };
                    planned.push(generation_entry(name, new, relation, Some(old)));
                } else if old.session != new.session {
                    planned.push(generation_entry(name, new, "rebound", Some(old)));
                }
            };
            match (&self.action, before, after) {
                (Action::Start(_), RecordState::Absent, RecordState::Present(new)) => {
                    planned.push(generation_entry(name, new, "start", None));
                }
                (Action::Adopt(_), RecordState::Absent, RecordState::Present(new)) => {
                    planned.push(generation_entry(name, new, "adopt", None));
                }
                (Action::Stop(_), RecordState::Present(old), RecordState::Absent) => {
                    planned.push(ended_entry(name, old, "stopped"));
                }
                (Action::Retire(_), RecordState::Present(old), RecordState::Absent) => {
                    planned.push(ended_entry(name, old, "retired"));
                }
                (Action::Bind(_), RecordState::Present(old), RecordState::Present(new))
                    if old.token == new.token && old.session != new.session =>
                {
                    planned.push(generation_entry(name, new, "rebound", Some(old)));
                }
                (Action::Takeover(_), RecordState::Present(old), RecordState::Present(new))
                    if succeeded && old.token == new.token && old.session == new.session =>
                {
                    planned.push(generation_entry(name, new, "takeover", Some(old)));
                }
                (Action::Handback(_), RecordState::Present(old), RecordState::Present(new))
                    if succeeded && old.token == new.token && old.session == new.session =>
                {
                    planned.push(generation_entry(name, new, "handback", Some(old)));
                }
                (Action::Revive(Some(_)), RecordState::Absent, RecordState::Present(new)) => {
                    planned.push(generation_entry(name, new, "revived", None));
                }
                (
                    Action::Revive(_) | Action::Restore,
                    RecordState::Present(old),
                    RecordState::Present(new),
                ) => revive(&mut planned, old, new),
                (Action::Replace(_, _), RecordState::Present(old), RecordState::Present(new))
                    if old.token != new.token =>
                {
                    // The old session was ended on purpose, not lost, and
                    // the new one is another task rather than a revival.
                    planned.push(ended_entry(name, old, "replaced"));
                    planned.push(generation_entry(name, new, "replaced", Some(old)));
                }
                _ => {}
            }
        }
        planned
    }
}

/// What a lineage file holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recorded {
    /// Every JSON object, in file order: usable, foreign, unknown and
    /// damaged lines alike, so history can show what stands there.
    pub entries: Vec<Value>,
    /// Lines no reader can use: not a JSON object (a torn last line), a
    /// missing, untyped or other-family schema, or a known kind without
    /// the fields that decide anything.
    pub unreadable: usize,
    /// Schemas of another major version found in the file.
    pub foreign: BTreeSet<String>,
}

fn entry_field<'a>(entry: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// Whether the fields a known kind decides by all stand: a token, a
/// session that is text when it is there, a relation, a reason, or one
/// rename end that is an agent name.
fn decision_fields(entry: &Map<String, Value>) -> bool {
    if entry_field(entry, "token").is_none()
        || entry
            .get("session")
            .is_some_and(|session| session.as_str().is_none_or(str::is_empty))
    {
        return false;
    }
    match entry_field(entry, "kind") {
        Some("generation") => entry_field(entry, "relation").is_some(),
        Some("ended") => entry_field(entry, "reason").is_some(),
        Some("renamed") => match (entry.get("from"), entry.get("to")) {
            (Some(_), None) => entry_field(entry, "from").is_some_and(registry::is_agent_name),
            (None, Some(_)) => entry_field(entry, "to").is_some_and(registry::is_agent_name),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `entry` is a usable v1 entry of `name`'s file: this schema and
/// name, a positive sequence, a readable time, a line, and the decision
/// fields of a known kind. Only such an entry decides a repeat, a line,
/// an end, a derived gap or a session owner.
fn usable(entry: &Value, name: &str) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    entry_field(entry, "schema") == Some(SCHEMA)
        && entry_field(entry, "name") == Some(name)
        && entry
            .get("seq")
            .and_then(Value::as_u64)
            .is_some_and(|seq| seq > 0)
        && entry
            .get("at")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite)
        && entry_field(entry, "line").is_some()
        && decision_fields(entry)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineKind {
    Usable,
    /// A v1 kind this build does not know, kept raw by the compatibility
    /// rule and deciding nothing.
    Unknown,
    /// Another major schema, kept raw; a writer refuses to add to it and
    /// a session census cannot read it.
    Foreign,
    Damaged,
}

fn classify(entry: &Value, name: &str) -> LineKind {
    let Some(object) = entry.as_object() else {
        return LineKind::Damaged;
    };
    let schema = entry_field(object, "schema");
    if schema.is_some_and(|schema| schema.starts_with(SCHEMA_FAMILY) && schema != SCHEMA) {
        return LineKind::Foreign;
    }
    if schema != Some(SCHEMA) {
        return LineKind::Damaged;
    }
    match entry_field(object, "kind") {
        Some("generation" | "ended" | "renamed") if usable(entry, name) => LineKind::Usable,
        Some("generation" | "ended" | "renamed") | None => LineKind::Damaged,
        Some(_) => LineKind::Unknown,
    }
}

fn parse(bytes: &[u8], name: &str) -> Recorded {
    let mut recorded = Recorded::default();
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(line) {
            Ok(value) if value.is_object() => {
                match classify(&value, name) {
                    LineKind::Foreign => {
                        if let Some(schema) = value.get("schema").and_then(Value::as_str) {
                            recorded.foreign.insert(schema.to_owned());
                        }
                    }
                    LineKind::Damaged => recorded.unreadable += 1,
                    LineKind::Usable | LineKind::Unknown => {}
                }
                recorded.entries.push(value);
            }
            _ => recorded.unreadable += 1,
        }
    }
    recorded
}

/// Read `name`'s lineage file; an absent file is an empty lineage.
///
/// # Errors
///
/// An invalid name, or a file that stands there but is a link, no regular
/// file, over the 16 MiB state limit or otherwise unreadable.
pub fn read(registry_root: &Path, name: &str) -> Result<Recorded> {
    if !registry::is_agent_name(name) {
        return Err(format!("{name:?} is not an agent name"));
    }
    match read_state(registry_root, &entries_path(registry_root, name))? {
        Some(bytes) => Ok(parse(&bytes, name)),
        None => Ok(Recorded::default()),
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// A new line identifier, `ln-` and twelve hexadecimal digits.
fn new_line() -> String {
    let mut bytes = [0_u8; 6];
    let random = fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    if random.is_err() {
        let seed = now().to_bits() ^ u64::from(std::process::id()).rotate_left(32);
        bytes.copy_from_slice(&seed.to_le_bytes()[..6]);
    }
    let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("ln-{digits}")
}

/// The line of a file's last usable entry, in file order: append order is
/// the one causal fact the file has, and a boot clock chooses nothing.
fn last_line(entries: &[Value], name: &str) -> Option<String> {
    entries
        .iter()
        .rev()
        .find(|entry| usable(entry, name))
        .and_then(|entry| text(entry, "/line"))
}

/// The line a new entry joins: a `start` begins one; an `adopt` continues the last line only
/// when it adopts the session that line last ran; a `renamed` entry continues the old name's
/// line; anything else continues the current line, or begins one when the name has none.
fn line_for(
    registry_root: &Path,
    name: &str,
    entries: &[Value],
    entry: &Map<String, Value>,
) -> String {
    let kind = entry
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let relation = entry
        .get("relation")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "renamed" {
        if let Some(from) = entry.get("from").and_then(Value::as_str) {
            if let Ok(previous) = read(registry_root, from) {
                if let Some(line) = last_line(&previous.entries, from) {
                    return line;
                }
            }
        }
    }
    match (kind, relation) {
        // A replaced lane is working on something else, so its history
        // must not run the two tasks together (#3137).
        ("generation", "start" | "replaced") => new_line(),
        ("generation", "adopt") => {
            let last_session = entries
                .iter()
                .rev()
                .find(|entry| {
                    usable(entry, name)
                        && entry.get("kind").and_then(Value::as_str) == Some("generation")
                })
                .and_then(|entry| text(entry, "/session"));
            match last_session {
                Some(session) if entry.get("session").and_then(Value::as_str) == Some(&session) => {
                    last_line(entries, name).unwrap_or_else(new_line)
                }
                _ => new_line(),
            }
        }
        _ => last_line(entries, name).unwrap_or_else(new_line),
    }
}

/// The sequence number of an entry that already records the change `entry` describes. Two
/// commands acting on one agent at once (a boot restore and a manual revive) each see the same
/// change and would otherwise record it twice, in either interleaving and however far apart, so
/// no time window decides it. A repeat is a statement about the latest state, not about
/// history: a generation repeats only while no later generation of its token ran another
/// session, an end only while that token and session ran no more (the first end's reason
/// stands), and a rename only while it is still that token's newest rename in this file. A
/// takeover or handback can recur on one generation, so those are never repeats, and a damaged
/// entry proves none.
fn already_recorded(entries: &[Value], name: &str, entry: &Map<String, Value>) -> Option<u64> {
    let field = |key: &str| entry_field(entry, key);
    let usable: Vec<&Value> = entries.iter().filter(|entry| usable(entry, name)).collect();
    fn of<'a>(existing: &'a Value, key: &str) -> Option<&'a str> {
        existing
            .as_object()
            .and_then(|object| entry_field(object, key))
    }
    let seq = |existing: &Value| existing.get("seq").and_then(Value::as_u64);
    let token = field("token")?;
    match field("kind")? {
        "generation" => {
            if matches!(field("relation"), Some("takeover" | "handback")) {
                return None;
            }
            let (index, existing) = usable.iter().enumerate().rev().find(|(_, existing)| {
                of(existing, "kind") == Some("generation")
                    && of(existing, "relation") == field("relation")
                    && of(existing, "token") == Some(token)
                    && of(existing, "session") == field("session")
            })?;
            let moved = usable[index + 1..].iter().any(|later| {
                of(later, "kind") == Some("generation")
                    && of(later, "token") == Some(token)
                    && of(later, "session") != field("session")
            });
            (!moved).then(|| seq(existing)).flatten()
        }
        "ended" => {
            let (index, existing) = usable.iter().enumerate().rev().find(|(_, existing)| {
                of(existing, "kind") == Some("ended")
                    && of(existing, "token") == Some(token)
                    && of(existing, "session") == field("session")
            })?;
            let ran_again = usable[index + 1..].iter().any(|later| {
                of(later, "kind") == Some("generation")
                    && of(later, "token") == Some(token)
                    && of(later, "session") == field("session")
            });
            (!ran_again).then(|| seq(existing)).flatten()
        }
        "renamed" => usable
            .iter()
            .rev()
            .find(|existing| {
                of(existing, "kind") == Some("renamed") && of(existing, "token") == Some(token)
            })
            .filter(|existing| {
                of(existing, "from") == field("from") && of(existing, "to") == field("to")
            })
            .and_then(|existing| seq(existing)),
        _ => None,
    }
}

/// Append `entry` to `name`'s lineage, giving it the schema, a sequence number, a time, a line
/// and the writing build. Returns the sequence number, or that of an entry already recording the
/// same change.
///
/// # Errors
///
/// An invalid name or entry, a lineage directory that cannot be created safely, a link, pipe or
/// over-cap file, a file holding entries of another major schema or no next sequence, or a
/// failed write. Append-only is the contract: nothing is rewritten, compacted or renumbered.
pub fn append(registry_root: &Path, name: &str, mut entry: Map<String, Value>) -> Result<u64> {
    if !registry::is_agent_name(name) {
        return Err(format!("{name:?} is not an agent name"));
    }
    if !decision_fields(&entry) {
        return Err(format!(
            "a lineage entry for {name} without the fields a known kind decides by is not written"
        ));
    }
    let path = name_directory(registry_root, name)?.join(ENTRIES);
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| format!("cannot open {}: {error}", shown_path(&path)))?;
    // A FIFO or device here would block the read below and hold up a finished command.
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("{} is not a regular file", shown_path(&path)));
    }
    let deadline = Instant::now() + LOCK_WAIT;
    while let Err(error) = file.try_lock_exclusive() {
        if Instant::now() >= deadline {
            return Err(format!(
                "{} stayed locked for {} s ({error})",
                shown_path(&path),
                LOCK_WAIT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let length = file
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", shown_path(&path)))?
        .len();
    if length > MAX_STATE_BYTES {
        return Err(over_cap(&path, length));
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0))
        .and_then(|_| {
            (&mut file)
                .take(MAX_STATE_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| format!("cannot read {}: {error}", shown_path(&path)))?;
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if length > MAX_STATE_BYTES {
        return Err(over_cap(&path, length));
    }
    let recorded = parse(&bytes, name);
    if let Some(schema) = recorded.foreign.iter().next() {
        return Err(format!(
            "{} holds {} entries, which this build does not write beside; upgrade agentctl",
            shown_path(&path),
            shown(schema)
        ));
    }
    if let Some(seq) = already_recorded(&recorded.entries, name, &entry) {
        return Ok(seq);
    }
    // A v1 unknown kind keeps its sequence, so no number is reused; a
    // line of no schema this file owns gives none.
    let last = recorded
        .entries
        .iter()
        .filter(|entry| entry.get("schema").and_then(Value::as_str) == Some(SCHEMA))
        .filter_map(|entry| entry.get("seq").and_then(Value::as_u64))
        .max()
        .unwrap_or(0);
    let seq = last.checked_add(1).ok_or_else(|| {
        format!(
            "{} holds sequence {last}, so no next sequence can be given without renumbering it",
            shown_path(&path)
        )
    })?;
    let line = line_for(registry_root, name, &recorded.entries, &entry);
    entry.insert("schema".to_owned(), json!(SCHEMA));
    entry.insert("seq".to_owned(), json!(seq));
    entry.insert("at".to_owned(), json!(now()));
    entry.insert("name".to_owned(), json!(name));
    entry.insert("line".to_owned(), json!(line));
    entry.insert(
        "by".to_owned(),
        json!(format!("agentctl {}", env!("CARGO_PKG_VERSION"))),
    );
    let mut text = serde_json::to_vec(&Value::Object(entry)).map_err(|error| error.to_string())?;
    text.push(b'\n');
    // A torn last line would swallow this entry; end it first.
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        text.insert(0, b'\n');
    }
    let grown = length.saturating_add(u64::try_from(text.len()).unwrap_or(u64::MAX));
    if grown > MAX_STATE_BYTES {
        return Err(format!(
            "appending to {} would make it {grown} bytes, over the {MAX_STATE_BYTES}-byte (16 MiB) lineage state limit",
            shown_path(&path)
        ));
    }
    file.write_all(&text)
        .and_then(|()| file.sync_data())
        .map_err(|error| format!("cannot append to {}: {error}", shown_path(&path)))?;
    // The directory too, so a crash cannot lose the name of a synced
    // first entry.
    agent_queue::fsio::sync_directory(path.parent().unwrap_or(registry_root))
        .map_err(|error| shown(&error.to_string()))?;
    Ok(seq)
}

/// One archived generation a record proved.
struct Archived {
    name: String,
    generation: Generation,
    queue: PathBuf,
}

struct ArchiveScan {
    records: Vec<Archived>,
    problems: Vec<String>,
}

/// `REGISTRY/archive/` in entry-name order, for the prefixes of `wanted`
/// or for every name. A recordless directory is not damage and a failed
/// adoption diagnostic, by its `-adopt-failed` suffix or its lifecycle,
/// is explicitly not a generation; a link, a file, a pipe, an over-cap,
/// corrupt or tokenless record and an unlistable archive are problems,
/// so no directory error is dropped by `flatten`.
fn archive_scan(registry_root: &Path, wanted: Option<&[String]>) -> ArchiveScan {
    let listing = list_state(registry_root, &registry_root.join("archive"));
    let mut scan = ArchiveScan {
        records: Vec::new(),
        problems: listing.problems,
    };
    for (entry, path) in listing.entries {
        if wanted.is_some_and(|wanted| {
            !wanted
                .iter()
                .any(|name| entry.as_bytes().starts_with(format!("{name}-").as_bytes()))
        }) {
            continue;
        }
        match proved_directories(registry_root, &path) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(problem) => {
                scan.problems.push(problem);
                continue;
            }
        }
        if entry.as_bytes().ends_with(b"-adopt-failed") {
            continue;
        }
        let record_path = path.join("agent.json");
        let bytes = match read_state(registry_root, &record_path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(problem) => {
                scan.problems.push(problem);
                continue;
            }
        };
        let record = match parse_record(&bytes, &record_path) {
            Ok(record) => record,
            Err(problem) => {
                scan.problems.push(problem);
                continue;
            }
        };
        if record.get("lifecycle").and_then(Value::as_str) == Some("adopt_failed") {
            continue;
        }
        match record_generation(&record, &record_path, None) {
            Ok((name, generation)) => scan.records.push(Archived {
                name,
                generation,
                queue: path.join("queue"),
            }),
            Err(problem) => scan.problems.push(problem),
        }
    }
    scan
}

/// Every archived generation's queue by name, with the scan's
/// problems beside them: the one definition of what an archive is,
/// shared with readers outside lineage (#3131 pacing). A recordless
/// directory and a failed adoption diagnostic contribute neither a
/// queue nor a problem, and a problem means the census is partial,
/// which a caller must not read as a shorter complete one.
pub(crate) fn archived_queues(
    registry_root: &Path,
) -> (BTreeMap<String, Vec<PathBuf>>, Vec<String>) {
    let scan = archive_scan(registry_root, None);
    let mut queues: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for archived in scan.records {
        queues
            .entry(archived.name)
            .or_default()
            .push(archived.queue);
    }
    (queues, scan.problems)
}

fn transcript(generation_entry: &Value) -> Option<String> {
    let harness = text(generation_entry, "/harness")?;
    let session = text(generation_entry, "/session")?;
    let cwd = text(generation_entry, "/cwd").map(PathBuf::from);
    let home = crate::harness::home();
    let hints = crate::harness::transcript::Hints {
        session: Some(&session),
        cwd: cwd.as_deref(),
        home: home.as_deref(),
        pid: None,
        proc: None,
    };
    crate::harness::adapter(&harness)?
        .transcript_path(&hints)
        .map(|path| path.display().to_string())
}

/// What one history item may decide.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ItemKind {
    Usable,
    /// A foreign, unknown or damaged line, shown raw.
    Raw,
    DerivedArchived,
    DerivedLive,
}

struct Item {
    entry: Value,
    kind: ItemKind,
}

impl Item {
    fn decides(&self) -> bool {
        self.kind != ItemKind::Raw
    }

    fn is_generation(&self) -> bool {
        self.decides() && self.entry.get("kind").and_then(Value::as_str) == Some("generation")
    }
}

/// A generation is its token and session: a turnover keeps a headless
/// agent's token, and a rename is not a generation.
type GenerationKey = (Option<String>, Option<String>);

fn generation_key(entry: &Value) -> GenerationKey {
    (text(entry, "/token"), text(entry, "/session"))
}

/// One loaded lineage file and its rename cuts.
struct LoadedLineage {
    entries: Vec<Value>,
    /// Usable `renamed` entries by `(from, token)`, in file order.
    renamed_from: BTreeMap<(String, String), Vec<usize>>,
    /// Usable `renamed` entries by `(to, token)`, in file order.
    renamed_to: BTreeMap<(String, String), Vec<usize>>,
}

impl LoadedLineage {
    fn new(name: &str, entries: Vec<Value>) -> Self {
        let mut renamed_from: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        let mut renamed_to: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (index, entry) in entries.iter().enumerate() {
            if !usable(entry, name) || entry.get("kind").and_then(Value::as_str) != Some("renamed")
            {
                continue;
            }
            let Some(token) = text(entry, "/token") else {
                continue;
            };
            if let Some(from) = text(entry, "/from") {
                renamed_from.entry((from, token)).or_default().push(index);
            } else if let Some(to) = text(entry, "/to") {
                renamed_to.entry((to, token)).or_default().push(index);
            }
        }
        Self {
            entries,
            renamed_from,
            renamed_to,
        }
    }
}

/// Recorded entries with what each proved former name ran before its
/// rename, in causal order. Each file keeps its relative order and a
/// former segment is spliced in before the entry that renamed from it,
/// so a cycle reads there, back and there again without the clock. An
/// entry is taken once, which ends a cycle with no depth; the names
/// loaded are bounded and the bound is reported.
///
/// The walk is iterative, because two files can alternate rename pairs
/// so each segment exposes another, and nesting then grows with the
/// entry count, not the names loaded. A segment always starts at a
/// file's first entry, so its taken entries are always a prefix and a
/// resumed segment skips straight past them; rename occurrences and
/// away entries are indexed when a file loads. Each loaded entry is
/// indexed once, each taken entry cloned and emitted once and each
/// rename cut one indexed lookup, so no segment rescans a file and the
/// work and heap-held stack grow only with the loaded entries --
/// themselves bounded by the name bound and the file cap -- however
/// deep a planted chain runs.
struct RenameWalk {
    registry: PathBuf,
    max_names: usize,
    files: BTreeMap<String, LoadedLineage>,
    /// How much of each file's prefix has been taken.
    taken: BTreeMap<String, usize>,
    refused: BTreeSet<String>,
    proved: Vec<String>,
    problems: Vec<String>,
    items: Vec<Item>,
}

impl RenameWalk {
    fn new(registry_root: &Path, max_names: usize) -> Self {
        Self {
            registry: registry_root.to_path_buf(),
            max_names,
            files: BTreeMap::new(),
            taken: BTreeMap::new(),
            refused: BTreeSet::new(),
            proved: Vec::new(),
            problems: Vec::new(),
            items: Vec::new(),
        }
    }

    fn load(&mut self, name: &str) -> bool {
        if self.files.contains_key(name) {
            return true;
        }
        if self.files.len() >= self.max_names {
            if self.refused.insert(name.to_owned()) {
                self.problems.push(format!(
                    "the rename walk loaded {} names, its bound, so {name} is not followed",
                    self.max_names
                ));
            }
            return false;
        }
        let recorded = match read(&self.registry, name) {
            Ok(recorded) => recorded,
            Err(problem) => {
                self.problems.push(problem);
                Recorded::default()
            }
        };
        if recorded.unreadable > 0 {
            self.problems.push(format!(
                "{} unreadable line(s) in {}",
                recorded.unreadable,
                shown_path(&entries_path(&self.registry, name))
            ));
        }
        for schema in &recorded.foreign {
            self.problems.push(format!(
                "{} holds {} entries, shown raw and deciding nothing",
                shown_path(&entries_path(&self.registry, name)),
                shown(schema)
            ));
        }
        self.files
            .insert(name.to_owned(), LoadedLineage::new(name, recorded.entries));
        true
    }

    /// Take `name`'s entries before `end`, each once, splicing a proved
    /// former segment in before the rename that names it. The stack
    /// holds a segment's remainder below the entry it is on and that
    /// entry's former segment above it, which is the order a recursive
    /// walk would emit, with no call depth.
    fn expand(&mut self, name: &str, end: usize) {
        enum Work {
            Segment {
                name: String,
                end: usize,
                index: usize,
            },
            Emit(Item),
        }
        let mut stack = vec![Work::Segment {
            name: name.to_owned(),
            end,
            index: 0,
        }];
        while let Some(work) = stack.pop() {
            let (name, end, index) = match work {
                Work::Emit(item) => {
                    self.items.push(item);
                    continue;
                }
                Work::Segment { name, end, index } => (name, end, index),
            };
            let end = end.min(self.files.get(&name).map_or(0, |file| file.entries.len()));
            let index = index.max(self.taken.get(&name).copied().unwrap_or(0));
            if index >= end {
                continue;
            }
            self.taken.insert(name.clone(), index + 1);
            stack.push(Work::Segment {
                name: name.clone(),
                end,
                index: index + 1,
            });
            let Some(entry) = self
                .files
                .get(&name)
                .and_then(|file| file.entries.get(index))
                .cloned()
            else {
                continue;
            };
            if entry.get("kind").and_then(Value::as_str) == Some("renamed") {
                for key in ["from", "to"] {
                    if let Some(value) = entry.get(key) {
                        if value
                            .as_str()
                            .is_none_or(|other| !registry::is_agent_name(other))
                        {
                            self.problems.push(format!(
                                "a renamed entry in {} names {} as its {key}, which is not an agent name, so it is not followed",
                                shown_path(&entries_path(&self.registry, &name)),
                                shown(&value.to_string())
                            ));
                        }
                    }
                }
            }
            let usable = usable(&entry, &name);
            let mut segment = None;
            if usable && entry.get("kind").and_then(Value::as_str) == Some("renamed") {
                if let Some(from) = text(&entry, "/from") {
                    segment = self.follow(&name, index, &from, &entry);
                }
            }
            stack.push(Work::Emit(Item {
                entry,
                kind: if usable {
                    ItemKind::Usable
                } else {
                    ItemKind::Raw
                },
            }));
            if let Some((from, end)) = segment {
                stack.push(Work::Segment {
                    name: from,
                    end,
                    index: 0,
                });
            }
        }
    }

    /// The segment `from` ran until the away entry matching this rename's
    /// token and occurrence, as its name and end. A missing away entry,
    /// either append having failed alone, is named instead of taking the
    /// whole former file and a reused name's later agent with it.
    fn follow(
        &mut self,
        name: &str,
        index: usize,
        from: &str,
        here: &Value,
    ) -> Option<(String, usize)> {
        let token = text(here, "/token")?;
        if !self.load(from) {
            return None;
        }
        let occurrence = self
            .files
            .get(name)?
            .renamed_from
            .get(&(from.to_owned(), token.clone()))?
            .binary_search(&index)
            .ok()?;
        let cut = self
            .files
            .get(from)
            .and_then(|file| file.renamed_to.get(&(name.to_owned(), token)))
            .and_then(|away| away.get(occurrence))
            .copied();
        match cut {
            Some(cut) => {
                if !self.proved.iter().any(|proved| proved == from) {
                    self.proved.push(from.to_owned());
                }
                Some((from.to_owned(), cut + 1))
            }
            None => {
                self.problems.push(format!(
                    "{name} was renamed from {from} but {from} has no matching renamed-to entry for that token, so its earlier file is not taken"
                ));
                None
            }
        }
    }
}

/// One unrecorded generation. Its record's creation is not when its
/// session began, so it stands as `record_created_at` and never as `at`;
/// a time that cannot be read is a problem, not zero.
fn derived_item(
    generation: &Generation,
    ran_as: &str,
    live: bool,
    problems: &mut Vec<String>,
) -> Item {
    if generation.created_at.is_none() {
        problems.push(format!(
            "the {} record of {ran_as} (token {}) has no readable created_at, so its unrecorded generation cannot be dated",
            if live { "live" } else { "archived" },
            crate::subagents::token_marker(&generation.token)
        ));
    }
    let mut entry = generation_fields(generation);
    entry.insert("kind".to_owned(), json!("generation"));
    entry.insert("relation".to_owned(), json!("unknown"));
    entry.insert("derived".to_owned(), json!(true));
    entry.insert("name".to_owned(), json!(ran_as));
    if let Some(at) = generation.created_at {
        entry.insert("record_created_at".to_owned(), json!(at));
    }
    Item {
        entry: Value::Object(entry),
        kind: if live {
            ItemKind::DerivedLive
        } else {
            ItemKind::DerivedArchived
        },
    }
}

/// Recorded entries in their causal order, archived generations placed
/// by record time around them -- after the last usable entry no later
/// than the record, undated ones at the end -- and the live generation
/// last, because it is current by construction whatever its record's
/// clock says.
fn place_derived(recorded: Vec<Item>, mut archived: Vec<Item>, live: Vec<Item>) -> Vec<Item> {
    let created = |item: &Item| item.entry.get("record_created_at").and_then(Value::as_f64);
    archived.sort_by(|left, right| {
        match (created(left), created(right)) {
            (Some(left), Some(right)) => left.total_cmp(&right),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| generation_key(&left.entry).cmp(&generation_key(&right.entry)))
        .then_with(|| text(&left.entry, "/name").cmp(&text(&right.entry, "/name")))
    });
    let mut groups: BTreeMap<usize, Vec<Item>> = BTreeMap::new();
    for item in archived {
        let anchor = created(&item).map_or(recorded.len(), |at| {
            recorded
                .iter()
                .rposition(|recorded| {
                    recorded.kind == ItemKind::Usable
                        && recorded
                            .entry
                            .get("at")
                            .and_then(Value::as_f64)
                            .is_some_and(|recorded| recorded <= at)
                })
                .map_or(0, |index| index + 1)
        });
        groups.entry(anchor).or_default().push(item);
    }
    let mut items = Vec::new();
    for (index, item) in recorded.into_iter().enumerate() {
        items.extend(groups.remove(&index).unwrap_or_default());
        items.push(item);
    }
    items.extend(groups.into_values().flatten());
    items.extend(live);
    items
}

/// `name`'s history: recorded entries in causal order, generations derived by token and session
/// from the archive and the live record where no usable generation recorded them, each
/// generation's status and transcript, and every damage in `problems`. Without `all`, only the
/// current line -- this file's last usable entry, not the clock -- with raw lines, the live
/// generation and archived ones since it began, unless that line did not begin with `start` or
/// `adopt` (its earlier history is then unknown, and everything is shown).
///
/// # Errors
///
/// An invalid name.
pub fn history(registry_root: &Path, name: &str, all: bool) -> Result<Value> {
    if !registry::is_agent_name(name) {
        return Err(format!(
            "invalid agent name {name:?}: use 1-32 lowercase letters, digits, and hyphens"
        ));
    }
    let mut walk = RenameWalk::new(registry_root, MAX_LINEAGE_NAMES);
    walk.load(name);
    let own = walk.files.get(name).map_or(0, |file| file.entries.len());
    // The current line is this file's last usable entry, whatever a
    // former file, a derived record or the clock says.
    let current_line = walk
        .files
        .get(name)
        .and_then(|file| last_line(&file.entries, name));
    walk.expand(name, own);
    let mut problems = walk.problems;
    let recorded = walk.items;
    let mut wanted = vec![name.to_owned()];
    wanted.extend(walk.proved);
    // Only a usable generation suppresses a derived one.
    let recorded_keys: BTreeSet<GenerationKey> = recorded
        .iter()
        .filter(|item| item.is_generation())
        .map(|item| generation_key(&item.entry))
        .collect();
    // Live generations: this name's first, and those of names a usable
    // rename took it to. An unreadable one is a problem, not an absence.
    let mut live_as: BTreeMap<GenerationKey, String> = BTreeMap::new();
    let mut targets = vec![name.to_owned()];
    targets.extend(
        recorded
            .iter()
            .filter(|item| {
                item.kind == ItemKind::Usable
                    && item.entry.get("kind").and_then(Value::as_str) == Some("renamed")
            })
            .filter_map(|item| text(&item.entry, "/to"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|target| target != name),
    );
    let mut own_live = None;
    for target in targets {
        match live_state(registry_root, &target) {
            RecordState::Present(generation) => {
                if target == name {
                    own_live = Some(generation.clone());
                }
                live_as
                    .entry((Some(generation.token), generation.session))
                    .or_insert(target);
            }
            RecordState::Absent => {}
            RecordState::Unreadable(problem) => problems.push(problem),
        }
    }
    // Derived candidates by token and session, in archive entry order,
    // this name over a former one and the live record over the archive.
    let scan = archive_scan(registry_root, Some(&wanted));
    problems.extend(scan.problems);
    let mut candidates: BTreeMap<GenerationKey, (Generation, String, bool)> = BTreeMap::new();
    for archived in scan
        .records
        .into_iter()
        .filter(|archived| wanted.contains(&archived.name))
    {
        let key = (
            Some(archived.generation.token.clone()),
            archived.generation.session.clone(),
        );
        let replace = candidates
            .get(&key)
            .is_none_or(|(_, ran_as, _)| ran_as != name && archived.name == name);
        if replace {
            candidates.insert(key, (archived.generation, archived.name, false));
        }
    }
    if let Some(generation) = own_live {
        candidates.insert(
            (Some(generation.token.clone()), generation.session.clone()),
            (generation, name.to_owned(), true),
        );
    }
    let mut statuses: BTreeMap<GenerationKey, &str> = candidates
        .iter()
        .map(|(key, (_, _, live))| (key.clone(), if *live { "live" } else { "archived" }))
        .collect();
    let (mut archived, mut live) = (Vec::new(), Vec::new());
    for (key, (generation, ran_as, is_live)) in candidates {
        if recorded_keys.contains(&key) {
            continue;
        }
        let item = derived_item(&generation, &ran_as, is_live, &mut problems);
        if is_live {
            live.push(item);
        } else {
            archived.push(item);
        }
    }
    let mut items = place_derived(recorded, archived, live);
    let first = current_line.as_ref().and_then(|line| {
        items.iter().find(|item| {
            item.kind == ItemKind::Usable && text(&item.entry, "/line").as_deref() == Some(line)
        })
    });
    let began = first.and_then(|item| item.entry.get("at").and_then(Value::as_f64));
    let line_begins_fresh = first.is_some_and(|item| {
        matches!(
            item.entry.get("relation").and_then(Value::as_str),
            Some("start" | "adopt")
        )
    });
    // A status by token and session, and by place: an end ends the
    // generation before it, not one that ran again afterwards, and a
    // live or archived record is consumed by the latest occurrence no
    // end closed. Scanning back, an end drops that record's evidence,
    // so a revival being live, under this name or a renamed one, never
    // makes the ended occurrence before it live too.
    let mut shown_statuses: Vec<Option<String>> = vec![None; items.len()];
    let mut ended: BTreeMap<GenerationKey, Option<String>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate().rev() {
        if item.kind == ItemKind::Usable
            && item.entry.get("kind").and_then(Value::as_str) == Some("ended")
        {
            let key = generation_key(&item.entry);
            live_as.remove(&key);
            statuses.remove(&key);
            ended.insert(key, text(&item.entry, "/reason"));
        } else if item.is_generation() {
            let key = generation_key(&item.entry);
            let reason = ended.remove(&key).flatten();
            shown_statuses[index] = Some(if let Some(reason) = reason {
                reason
            } else if let Some(target) = live_as.remove(&key) {
                statuses.remove(&key);
                if target == name {
                    "live".to_owned()
                } else {
                    format!("live as {target}")
                }
            } else {
                statuses.remove(&key).unwrap_or("unknown").to_owned()
            });
        }
    }
    for (item, status) in items.iter_mut().zip(shown_statuses) {
        let Some(status) = status else { continue };
        let transcript = transcript(&item.entry);
        if let Some(object) = item.entry.as_object_mut() {
            object.insert("status".to_owned(), json!(status));
            if let Some(path) = transcript {
                object.insert("transcript".to_owned(), json!(path));
            }
        }
    }
    if !all && line_begins_fresh {
        // The current line, raw lines no line was proved for, the live
        // generation whatever its record's clock says, and what a build
        // without lineage archived since the line began.
        items.retain(|item| match item.kind {
            ItemKind::Usable => text(&item.entry, "/line") == current_line,
            ItemKind::Raw | ItemKind::DerivedLive => true,
            ItemKind::DerivedArchived => item
                .entry
                .get("record_created_at")
                .and_then(Value::as_f64)
                .is_some_and(|at| began.is_some_and(|began| at >= began)),
        });
    }
    let sessions = items
        .iter()
        .filter(|item| item.is_generation())
        .filter_map(|item| text(&item.entry, "/session"))
        .collect::<BTreeSet<_>>()
        .len();
    let entries: Vec<Value> = items.into_iter().map(|item| item.entry).collect();
    Ok(json!({
        "name": name,
        "line": current_line,
        "all": all,
        "sessions": sessions,
        "entries": entries,
        "problems": problems,
    }))
}

/// Every agent that ran conversation `session`, from the lineage files, the archive and the live
/// records. A v1 unknown kind owns nothing by the compatibility rule and a recordless archive
/// entry is not damage; everything else this build cannot read makes the census partial.
///
/// # Errors
///
/// An unlistable lineage, archive or registry, an unreadable, torn,
/// damaged or foreign lineage file, a corrupt archive record or an
/// unreadable live record, each named: nobody is the one answer partial
/// evidence does not support.
pub fn session_owners(registry_root: &Path, session: &str) -> Result<Value> {
    let mut owners: BTreeMap<(String, String), Value> = BTreeMap::new();
    let mut problems = Vec::new();
    let mut add = |name: &str, token: String, source: &str| {
        owners
            .entry((name.to_owned(), token.clone()))
            .or_insert_with(|| json!({"name": name, "token": token, "source": source}));
    };
    let listing = list_state(registry_root, &registry_root.join(DIRECTORY));
    problems.extend(listing.problems);
    for (entry, path) in listing.entries {
        let Some(name) = entry
            .to_str()
            .filter(|name| registry::is_agent_name(name))
            .map(str::to_owned)
        else {
            problems.push(format!("{} is not an agent name", shown_path(&path)));
            continue;
        };
        let recorded = match read(registry_root, &name) {
            Ok(recorded) => recorded,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        if recorded.unreadable > 0 {
            problems.push(format!(
                "{} unreadable line(s) in {}",
                recorded.unreadable,
                shown_path(&entries_path(registry_root, &name))
            ));
        }
        for schema in &recorded.foreign {
            problems.push(format!(
                "{} holds {} entries this build cannot read",
                shown_path(&entries_path(registry_root, &name)),
                shown(schema)
            ));
        }
        for recorded in recorded.entries {
            if usable(&recorded, &name) && text(&recorded, "/session").as_deref() == Some(session) {
                if let Some(token) = text(&recorded, "/token") {
                    add(&name, token, "lineage");
                }
            }
        }
    }
    let scan = archive_scan(registry_root, None);
    problems.extend(scan.problems);
    for archived in scan.records {
        if archived.generation.session.as_deref() == Some(session) {
            add(&archived.name, archived.generation.token, "archive");
        }
    }
    match registry::names(registry_root) {
        Ok(names) => {
            for name in names {
                match live_state(registry_root, &name) {
                    RecordState::Present(generation) => {
                        if generation.session.as_deref() == Some(session) {
                            add(&name, generation.token, "live");
                        }
                    }
                    RecordState::Absent => {}
                    RecordState::Unreadable(problem) => problems.push(problem),
                }
            }
        }
        Err(error) => problems.push(format!(
            "cannot list the registry {}: {}",
            shown_path(registry_root),
            shown(&error.to_string())
        )),
    }
    if !problems.is_empty() {
        return Err(format!(
            "cannot say who ran session {session:?}: the census is partial: {}",
            problems.join("; ")
        ));
    }
    Ok(json!({"session": session, "owners": owners.into_values().collect::<Vec<_>>()}))
}

/// Local `YYYY-MM-DD HH:MM ZONE` of a Unix time.
fn local_time(seconds: f64) -> String {
    let time = seconds as libc::time_t;
    // SAFETY: localtime_r writes only into the zeroed `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return "????-??-?? ??:??".to_owned();
    }
    let zone = crate::prompt_time::process_zone(seconds as i64)
        .map(|zone| format!(" {}", zone.name))
        .unwrap_or_default();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}{zone}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

fn short(token: &str) -> String {
    if token == "-" || token.is_empty() {
        token.to_owned()
    } else {
        crate::subagents::token_marker(token)
    }
}

/// `history` as text: one line per entry, oldest first, with each generation's transcript under
/// it.
#[must_use]
pub fn render(history: &Value) -> String {
    render_showing(history, false)
}

/// [`render`], optionally showing exact token values (`--show-tokens`).
#[must_use]
pub fn render_showing(history: &Value, show_tokens: bool) -> String {
    let mut out = String::new();
    let name = shown(history["name"].as_str().unwrap_or_default());
    let entries = history["entries"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!(
        "{name}: {} session(s){}{}\n",
        history["sessions"].as_u64().unwrap_or(0),
        history["line"]
            .as_str()
            .map(|line| format!(", line {}", shown(line)))
            .unwrap_or_default(),
        if history["all"] == true {
            ", all lines"
        } else {
            ""
        },
    ));
    if entries.is_empty() {
        out.push_str("  no lineage entries, archived generations or live record\n");
    }
    for entry in &entries {
        let seq = entry["seq"]
            .as_u64()
            .map_or_else(|| "-".to_owned(), |seq| format!("#{seq}"));
        let when = entry["at"]
            .as_f64()
            .map_or_else(|| "?".to_owned(), local_time);
        let kind = entry["kind"].as_str().unwrap_or("?");
        let token = shown(&if show_tokens {
            entry["token"].as_str().unwrap_or("-").to_owned()
        } else {
            short(entry["token"].as_str().unwrap_or("-"))
        });
        let session = shown(entry["session"].as_str().unwrap_or("-"));
        let field = |key: &str| shown(entry[key].as_str().unwrap_or("?"));
        let detail = match kind {
            "generation" => format!(
                "{:<8} {} {session}  token {token}  {}{}",
                field("relation"),
                field("harness"),
                field("status"),
                if entry["derived"] == true {
                    match entry["record_created_at"].as_f64() {
                        Some(at) => format!(" (unrecorded) record created {}", local_time(at)),
                        None => " (unrecorded)".to_owned(),
                    }
                } else {
                    String::new()
                },
            ),
            "ended" => format!("ended    {session}  token {token}  {}", field("reason")),
            "renamed" => match (entry["from"].as_str(), entry["to"].as_str()) {
                (Some(from), _) => format!("renamed  from {}", shown(from)),
                (_, Some(to)) => format!("renamed  to {}", shown(to)),
                _ => "renamed".to_owned(),
            },
            other => shown(other),
        };
        out.push_str(&format!("  {seq:>4}  {when}  {detail}\n"));
        if let Some(path) = entry["transcript"].as_str() {
            out.push_str(&format!("               transcript {}\n", shown(path)));
        }
        if let Some(path) = entry["handoff"]["path"].as_str() {
            out.push_str(&format!("               handoff {}\n", shown(path)));
        }
    }
    for problem in history["problems"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "  warning: {}\n",
            shown(problem.as_str().unwrap_or("?"))
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "agentctl-lineage-{label}-{}-{}",
            std::process::id(),
            new_line()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn generation(token: &str, session: Option<&str>) -> Generation {
        Generation {
            token: token.to_owned(),
            harness: Some("claude".to_owned()),
            model: None,
            session: session.map(str::to_owned),
            cwd: Some("/work".to_owned()),
            created_at: Some(100.0),
        }
    }

    fn observation(action: Action, before: &[(&str, Generation)]) -> Observation {
        let mut states: BTreeMap<String, RecordState> = action
            .scope()
            .unwrap_or_default()
            .into_iter()
            .map(|name| (name, RecordState::Absent))
            .collect();
        for (name, generation) in before {
            states.insert((*name).to_owned(), RecordState::Present(generation.clone()));
        }
        Observation {
            registry: PathBuf::from("/nonexistent"),
            action,
            before: Snapshot {
                states,
                problem: None,
            },
        }
    }

    fn kinds(planned: &[Planned]) -> Vec<String> {
        planned
            .iter()
            .map(|planned| {
                format!(
                    "{}:{}:{}",
                    planned.name,
                    planned.entry["kind"].as_str().unwrap(),
                    planned
                        .entry
                        .get("relation")
                        .or_else(|| planned.entry.get("reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                )
            })
            .collect()
    }

    fn map(pairs: &[(&str, Generation)]) -> BTreeMap<String, Generation> {
        pairs
            .iter()
            .map(|(name, generation)| ((*name).to_owned(), generation.clone()))
            .collect()
    }

    #[test]
    fn plans_follow_what_each_command_changed() {
        let a = generation("t1", Some("s1"));
        let start = observation(Action::Start("to-a".to_owned()), &[]);
        assert_eq!(
            kinds(&start.plan(&map(&[("to-a", a.clone())]), true)),
            ["to-a:generation:start"]
        );
        // A failed start that left nothing behind records nothing.
        assert!(start.plan(&BTreeMap::new(), false).is_empty());

        let stop = observation(Action::Stop("to-a".to_owned()), &[("to-a", a.clone())]);
        assert_eq!(
            kinds(&stop.plan(&BTreeMap::new(), true)),
            ["to-a:ended:stopped"]
        );

        let revive = observation(Action::Revive(None), &[("to-a", a.clone())]);
        let resumed = generation("t2", Some("s1"));
        let planned = revive.plan(&map(&[("to-a", resumed)]), true);
        assert_eq!(
            kinds(&planned),
            ["to-a:ended:died", "to-a:generation:resume"]
        );
        assert_eq!(
            planned[1].entry["predecessor"],
            json!({"token": "t1", "session": "s1"})
        );
        let fresh = generation("t3", Some("s9"));
        assert_eq!(
            kinds(&revive.plan(&map(&[("to-a", fresh)]), true)),
            ["to-a:ended:died", "to-a:generation:fresh"]
        );
        // A name another process started during `revive --all` is not this command's.
        assert!(revive
            .plan(
                &map(&[("to-a", a.clone()), ("to-b", generation("t4", None))]),
                true
            )
            .is_empty());

        let bind = observation(
            Action::Bind("to-a".to_owned()),
            &[("to-a", generation("t1", None))],
        );
        assert_eq!(
            kinds(&bind.plan(&map(&[("to-a", a.clone())]), true)),
            ["to-a:generation:rebound"]
        );

        let takeover = observation(Action::Takeover("to-a".to_owned()), &[("to-a", a.clone())]);
        assert_eq!(
            kinds(&takeover.plan(&map(&[("to-a", a.clone())]), true)),
            ["to-a:generation:takeover"]
        );
        assert!(takeover
            .plan(&map(&[("to-a", a.clone())]), false)
            .is_empty());

        let rename = observation(
            Action::Rename("to-a".to_owned(), "to-b".to_owned()),
            &[("to-a", a.clone())],
        );
        let planned = rename.plan(&map(&[("to-b", a)]), true);
        assert_eq!(kinds(&planned), ["to-a:renamed:", "to-b:renamed:"]);
        assert_eq!(planned[0].entry["to"], "to-b");
        assert_eq!(planned[1].entry["from"], "to-a");
    }

    fn entry(kind: &str, relation: &str, token: &str, session: &str) -> Map<String, Value> {
        let mut entry = generation_fields(&generation(token, Some(session)));
        entry.insert("kind".to_owned(), json!(kind));
        entry.insert("relation".to_owned(), json!(relation));
        entry
    }

    #[test]
    fn appends_number_entries_keep_lines_and_survive_a_torn_line() {
        let registry = scratch("append");
        assert_eq!(
            append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap(),
            1
        );
        let path = entries_path(&registry, "to-a");
        let mode = fs::metadata(&path).unwrap().permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        // A crash left half a line.
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"schema\":\"agentctl-li").unwrap();
        assert_eq!(
            append(&registry, "to-a", entry("generation", "resume", "t2", "s1")).unwrap(),
            2
        );
        let recorded = read(&registry, "to-a").unwrap();
        assert_eq!(recorded.unreadable, 1);
        assert_eq!(recorded.entries.len(), 2);
        assert_eq!(recorded.entries[0]["line"], recorded.entries[1]["line"]);
        assert_eq!(recorded.entries[1]["schema"], SCHEMA);
        // A new start begins a new line; adopting the session the line last ran continues it.
        append(&registry, "to-a", entry("generation", "start", "t3", "s3")).unwrap();
        append(&registry, "to-a", entry("generation", "adopt", "t4", "s3")).unwrap();
        let recorded = read(&registry, "to-a").unwrap();
        assert_ne!(recorded.entries[2]["line"], recorded.entries[1]["line"]);
        assert_eq!(recorded.entries[3]["line"], recorded.entries[2]["line"]);
        assert!(append(
            &registry,
            "Bad Name",
            entry("generation", "start", "t", "s")
        )
        .is_err());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_newer_major_schema_stops_writers_but_not_readers() {
        let registry = scratch("foreign");
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        let path = entries_path(&registry, "to-a");
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"schema\":\"agentctl-lineage/v2\",\"seq\":2,\"kind\":\"novel\"}\n")
            .unwrap();
        let error =
            append(&registry, "to-a", entry("generation", "resume", "t2", "s1")).unwrap_err();
        assert!(error.contains("agentctl-lineage/v2"), "{error}");
        let shown = history(&registry, "to-a", true).unwrap();
        assert_eq!(shown["entries"].as_array().unwrap().len(), 2);
        assert!(render(&shown).contains("novel"));
        fs::remove_dir_all(registry).unwrap();
    }

    fn write_record(directory: &Path, name: &str, token: &str, session: &str, created: f64) {
        fs::create_dir_all(directory).unwrap();
        fs::write(
            directory.join("agent.json"),
            serde_json::to_vec(&json!({
                "name": name, "token": token, "harness": "claude", "cwd": "/nowhere",
                "created_at": created, "schema": 1,
                "native_session": {"schema": "agentctl-native-session/v1", "agent": "claude",
                                   "source": "asserted", "value": session},
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn history_fills_gaps_from_the_archive_and_follows_renames() {
        let registry = scratch("history");
        // Before lineage existed: one archived generation, and a similar name that is not it.
        write_record(&registry.join("archive/to-a-t0"), "to-a", "t0", "s0", 10.0);
        write_record(
            &registry.join("archive/to-a-b-t9"),
            "to-a-b",
            "t9",
            "s9",
            11.0,
        );
        // A rename keeps the token.
        write_record(&registry.join("agents/to-b"), "to-b", "t1", "s1", 30.0);
        append(&registry, "to-a", entry("generation", "resume", "t1", "s1")).unwrap();
        append(&registry, "to-a", {
            let mut away = generation_fields(&generation("t1", Some("s1")));
            away.insert("kind".to_owned(), json!("renamed"));
            away.insert("to".to_owned(), json!("to-b"));
            away
        })
        .unwrap();
        append(&registry, "to-b", {
            let mut here = generation_fields(&generation("t1", Some("s1")));
            here.insert("kind".to_owned(), json!("renamed"));
            here.insert("from".to_owned(), json!("to-a"));
            here
        })
        .unwrap();
        let shown = history(&registry, "to-b", false).unwrap();
        let entries = shown["entries"].as_array().unwrap();
        let kinds: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry["kind"].as_str().unwrap(),
                    entry["token"].as_str().unwrap(),
                )
            })
            .collect();
        // The line began with a resume, so its earlier, unrecorded history is shown too.
        assert!(kinds.contains(&("generation", "t0")), "{kinds:?}");
        assert!(kinds.contains(&("generation", "t1")), "{kinds:?}");
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| **kind == ("renamed", "t1"))
                .count(),
            2
        );
        assert_eq!(
            kinds
                .iter()
                .filter(|(kind, _)| *kind == "generation")
                .count(),
            2
        );
        assert!(!kinds.iter().any(|(_, token)| *token == "t9"), "{kinds:?}");
        let derived = entries.iter().find(|entry| entry["token"] == "t0").unwrap();
        assert_eq!(derived["derived"], true);
        assert_eq!(derived["status"], "archived");
        let live = entries
            .iter()
            .find(|entry| entry["token"] == "t1" && entry["kind"] == "generation")
            .unwrap();
        assert_eq!(live["status"], "live");
        assert_eq!(live["name"], "to-a");
        assert_eq!(shown["line"], live["line"]);
        let text = render(&shown);
        assert!(text.starts_with("to-b: 2 session(s), line ln-"), "{text}");
        assert!(text.contains("(unrecorded)"), "{text}");

        let owners = session_owners(&registry, "s1").unwrap();
        let names: BTreeSet<_> = owners["owners"]
            .as_array()
            .unwrap()
            .iter()
            .map(|owner| owner["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            BTreeSet::from(["to-a".to_owned(), "to-b".to_owned()])
        );
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_fresh_start_hides_the_previous_line_unless_all() {
        let registry = scratch("lines");
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        append(&registry, "to-a", {
            let mut ended = generation_fields(&generation("t1", Some("s1")));
            ended.insert("kind".to_owned(), json!("ended"));
            ended.insert("reason".to_owned(), json!("stopped"));
            ended
        })
        .unwrap();
        append(&registry, "to-a", entry("generation", "start", "t2", "s2")).unwrap();
        let current = history(&registry, "to-a", false).unwrap();
        assert_eq!(current["entries"].as_array().unwrap().len(), 1);
        let every = history(&registry, "to-a", true).unwrap();
        let entries = every["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["status"], "stopped");
        assert_eq!(entries[2]["status"], "unknown");
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn observations_write_entries_for_real_records() {
        let registry = scratch("observe");
        let observed = Observation::before(&registry, Action::Start("to-a".to_owned()));
        write_record(&registry.join("agents/to-a"), "to-a", "t1", "s1", 5.0);
        assert!(observed.after(true).is_empty());
        let observed = Observation::before(&registry, Action::Stop("to-a".to_owned()));
        fs::rename(registry.join("agents/to-a"), registry.join("archive-to-a")).unwrap();
        assert!(observed.after(true).is_empty());
        let recorded = read(&registry, "to-a").unwrap();
        let kinds: Vec<_> = recorded
            .entries
            .iter()
            .map(|entry| entry["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["generation", "ended"]);
        assert_eq!(recorded.entries[0]["session"], "s1");
        assert_eq!(recorded.entries[1]["line"], recorded.entries[0]["line"]);
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn sessions_are_found_in_headless_and_bound_records() {
        let headless = json!({"token": "t", "headless": {"schema": "x", "session": "h1"},
                              "launch_spec": {"native_session": {"value": "other"}}});
        assert_eq!(session_of(&headless).as_deref(), Some("h1"));
        let bound = json!({"token": "t", "goal_session_id": "g1"});
        assert_eq!(session_of(&bound).as_deref(), Some("g1"));
        let retire = observation(
            Action::Retire("to-a".to_owned()),
            &[("to-a", generation("t1", None))],
        );
        assert_eq!(
            kinds(&retire.plan(&BTreeMap::new(), true)),
            ["to-a:ended:retired"]
        );
    }

    #[test]
    fn a_change_recorded_twice_is_written_once_and_odd_files_are_refused() {
        let registry = scratch("repeat");
        let ended = || {
            let mut ended = generation_fields(&generation("t1", Some("s1")));
            ended.insert("kind".to_owned(), json!("ended"));
            ended.insert("reason".to_owned(), json!("died"));
            ended
        };
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        assert_eq!(append(&registry, "to-a", ended()).unwrap(), 2);
        assert_eq!(append(&registry, "to-a", ended()).unwrap(), 2);
        assert_eq!(
            append(&registry, "to-a", entry("generation", "resume", "t2", "s1")).unwrap(),
            3
        );
        assert_eq!(
            append(&registry, "to-a", entry("generation", "resume", "t2", "s1")).unwrap(),
            3
        );
        // A takeover can happen to one generation more than once.
        append(
            &registry,
            "to-a",
            entry("generation", "takeover", "t2", "s1"),
        )
        .unwrap();
        append(
            &registry,
            "to-a",
            entry("generation", "takeover", "t2", "s1"),
        )
        .unwrap();
        assert_eq!(read(&registry, "to-a").unwrap().entries.len(), 5);
        // A FIFO in place of the file would block the read: refused at once.
        let fifo_dir = registry.join(DIRECTORY).join("to-f");
        fs::create_dir_all(&fifo_dir).unwrap();
        let fifo = std::ffi::CString::new(fifo_dir.join(ENTRIES).to_str().unwrap()).unwrap();
        // SAFETY: mkfifo reads the NUL-terminated path only.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let error = append(&registry, "to-f", entry("generation", "start", "t", "s")).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn the_default_view_keeps_what_an_unrecording_build_did_since_the_line_began() {
        let registry = scratch("mixed");
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        // Another build revived the agent: archived old generation, a new live record, no entries.
        write_record(&registry.join("archive/to-a-t1"), "to-a", "t1", "s1", 1.0);
        write_record(
            &registry.join("agents/to-a"),
            "to-a",
            "t2",
            "s1",
            now() + 10.0,
        );
        let shown = history(&registry, "to-a", false).unwrap();
        let entries = shown["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{shown:#}");
        assert_eq!(entries[1]["token"], "t2");
        assert_eq!(entries[1]["status"], "live");
        fs::remove_dir_all(registry).unwrap();
    }

    fn renamed(token: &str, key: &str, other: &str) -> Map<String, Value> {
        let mut entry = generation_fields(&generation(token, Some("s1")));
        entry.insert("kind".to_owned(), json!("renamed"));
        entry.insert(key.to_owned(), json!(other));
        entry
    }

    #[test]
    fn renames_back_and_forth_and_reused_names_read_correctly() {
        let registry = scratch("renames");
        // to-a becomes to-b and back again.
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        append(&registry, "to-a", renamed("t1", "to", "to-b")).unwrap();
        append(&registry, "to-b", renamed("t1", "from", "to-a")).unwrap();
        append(&registry, "to-b", renamed("t1", "to", "to-a")).unwrap();
        append(&registry, "to-a", renamed("t1", "from", "to-b")).unwrap();
        write_record(&registry.join("agents/to-a"), "to-a", "t1", "s1", 1.0);
        let shown = history(&registry, "to-a", false).unwrap();
        let entries = shown["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5, "{shown:#}");
        assert_eq!(entries[0]["status"], "live");

        // to-x became to-y and stopped; later to-z became to-y.
        append(&registry, "to-x", entry("generation", "start", "tx", "sx")).unwrap();
        append(&registry, "to-x", renamed("tx", "to", "to-y")).unwrap();
        append(&registry, "to-y", renamed("tx", "from", "to-x")).unwrap();
        append(&registry, "to-z", entry("generation", "start", "tz", "sz")).unwrap();
        append(&registry, "to-z", renamed("tz", "to", "to-y")).unwrap();
        append(&registry, "to-y", renamed("tz", "from", "to-z")).unwrap();
        write_record(&registry.join("agents/to-y"), "to-y", "tz", "sz", 2.0);
        let shown = history(&registry, "to-y", false).unwrap();
        let generations: Vec<_> = shown["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "generation")
            .map(|entry| {
                (
                    entry["token"].as_str().unwrap(),
                    entry["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(generations, [("tz", "live")], "{shown:#}");
        // Under its former name the generation shows where it lives now.
        let former = history(&registry, "to-z", false).unwrap();
        assert_eq!(former["entries"][0]["status"], "live as to-y", "{former:#}");
        fs::remove_dir_all(registry).unwrap();
    }

    fn ended(token: &str, session: &str, reason: &str) -> Map<String, Value> {
        let mut entry = generation_fields(&generation(token, Some(session)));
        entry.insert("kind".to_owned(), json!("ended"));
        entry.insert("reason".to_owned(), json!(reason));
        entry
    }

    /// One stored v1 entry, with `fields` over the common decision fields.
    fn stored(name: &str, seq: u64, at: f64, line: &str, kind: &str, fields: Value) -> Value {
        let mut entry = json!({
            "schema": SCHEMA, "seq": seq, "at": at, "line": line,
            "name": name, "kind": kind, "by": "agentctl test",
        });
        entry
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        entry
    }

    fn write_lines(registry: &Path, name: &str, lines: &[String]) {
        let path = entries_path(registry, name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    fn write_entries(registry: &Path, name: &str, entries: &[Value]) {
        write_lines(
            registry,
            name,
            &entries.iter().map(Value::to_string).collect::<Vec<_>>(),
        );
    }

    fn shown_entries(shown: &Value) -> &Vec<Value> {
        shown["entries"].as_array().unwrap()
    }

    fn problems(shown: &Value) -> String {
        shown["problems"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn tokens(shown: &Value) -> Vec<&str> {
        shown_entries(shown)
            .iter()
            .filter_map(|entry| entry["token"].as_str())
            .collect()
    }

    #[test]
    fn a_change_that_happens_again_is_new_again_and_a_concurrent_one_is_once() {
        let registry = scratch("again");
        // There, back and there again: the second rename each way is not
        // the first one, in either file.
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        for seq in [2, 4] {
            assert_eq!(
                append(&registry, "to-a", renamed("t1", "to", "to-b")).unwrap(),
                seq
            );
            assert!(append(&registry, "to-b", renamed("t1", "from", "to-a")).unwrap() > 0);
            if seq == 2 {
                append(&registry, "to-b", renamed("t1", "to", "to-a")).unwrap();
                append(&registry, "to-a", renamed("t1", "from", "to-b")).unwrap();
            }
        }
        assert_eq!(read(&registry, "to-a").unwrap().entries.len(), 4);
        assert_eq!(read(&registry, "to-b").unwrap().entries.len(), 3);
        // The rename standing now is still written once.
        assert_eq!(
            append(&registry, "to-a", renamed("t1", "to", "to-b")).unwrap(),
            4
        );

        // One token bound A, B, A, B, and an end after it ran in place.
        append(&registry, "to-c", entry("generation", "start", "t1", "sa")).unwrap();
        for (session, seq) in [("sb", 2), ("sa", 3), ("sb", 4)] {
            assert_eq!(
                append(
                    &registry,
                    "to-c",
                    entry("generation", "rebound", "t1", session)
                )
                .unwrap(),
                seq
            );
        }
        assert_eq!(
            append(
                &registry,
                "to-c",
                entry("generation", "rebound", "t1", "sb")
            )
            .unwrap(),
            4
        );
        assert_eq!(
            append(&registry, "to-c", ended("t1", "sb", "stopped")).unwrap(),
            5
        );
        // A concurrent end keeps the first writer's reason, named here.
        assert_eq!(
            append(&registry, "to-c", ended("t1", "sb", "died")).unwrap(),
            5
        );
        assert_eq!(
            read(&registry, "to-c").unwrap().entries[4]["reason"],
            "stopped"
        );
        append(
            &registry,
            "to-c",
            entry("generation", "revived", "t1", "sb"),
        )
        .unwrap();
        assert_eq!(
            append(&registry, "to-c", ended("t1", "sb", "died")).unwrap(),
            7
        );

        // Both interleavings of two commands that each planned an end and
        // a resume, restore's direct entry beside its observation, and a
        // turnover rerun: each change once.
        for (name, interleaved) in [("to-d", true), ("to-e", false)] {
            append(&registry, name, entry("generation", "start", "t1", "s1")).unwrap();
            append(&registry, name, ended("t1", "s1", "died")).unwrap();
            if interleaved {
                append(&registry, name, entry("generation", "resume", "t2", "s1")).unwrap();
            }
            append(&registry, name, ended("t1", "s1", "died")).unwrap();
            append(&registry, name, entry("generation", "resume", "t2", "s1")).unwrap();
            append(&registry, name, entry("generation", "resume", "t2", "s1")).unwrap();
            assert_eq!(read(&registry, name).unwrap().entries.len(), 3, "{name}");
        }
        append(&registry, "to-f", entry("generation", "start", "t1", "s1")).unwrap();
        append(
            &registry,
            "to-f",
            entry("generation", "fresh-after-restore", "t2", "s2"),
        )
        .unwrap();
        append(&registry, "to-f", ended("t1", "s1", "died")).unwrap();
        append(
            &registry,
            "to-f",
            entry("generation", "fresh-after-restore", "t2", "s2"),
        )
        .unwrap();
        assert_eq!(read(&registry, "to-f").unwrap().entries.len(), 3);
        append(&registry, "to-g", entry("generation", "start", "t1", "s1")).unwrap();
        for _ in 0..2 {
            append(&registry, "to-g", ended("t1", "s1", "turned-over")).unwrap();
            append(
                &registry,
                "to-g",
                entry("generation", "turnover", "t1", "s2"),
            )
            .unwrap();
        }
        assert_eq!(read(&registry, "to-g").unwrap().entries.len(), 3);

        // A matching entry with no usable seq proves no repeat.
        write_entries(
            &registry,
            "to-h",
            &[json!({
                "schema": SCHEMA, "at": 1.0, "line": "ln-x", "name": "to-h",
                "kind": "generation", "relation": "rebound", "token": "t1", "session": "s1",
            })],
        );
        assert_eq!(
            append(
                &registry,
                "to-h",
                entry("generation", "rebound", "t1", "s1")
            )
            .unwrap(),
            1
        );
        assert_eq!(read(&registry, "to-h").unwrap().entries.len(), 2);
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_generation_is_its_token_and_session_in_the_gap_fill() {
        let registry = scratch("gaps");
        // A turnover whose appends both failed: the token ran s1 in the
        // file and s2 in the live record, created before the start entry
        // was written. The live generation is current anyway, dated as a
        // record and not as a session.
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        write_record(&registry.join("agents/to-a"), "to-a", "t1", "s2", 1.0);
        let shown = history(&registry, "to-a", false).unwrap();
        let entries = shown_entries(&shown);
        assert_eq!(entries.len(), 2, "{shown:#}");
        assert_eq!(entries[1]["session"], "s2");
        assert_eq!(entries[1]["status"], "live");
        assert_eq!(entries[1]["derived"], true);
        assert_eq!(entries[1]["record_created_at"], 1.0);
        assert!(entries[1].get("at").is_none(), "{shown:#}");
        assert!(
            render(&shown).contains("record created"),
            "{}",
            render(&shown)
        );

        // A rename whose start append failed is a rename of somebody.
        append(&registry, "to-b", renamed("t1", "to", "to-c")).unwrap();
        append(&registry, "to-c", renamed("t1", "from", "to-b")).unwrap();
        write_record(&registry.join("agents/to-c"), "to-c", "t1", "s1", 2.0);
        let shown = history(&registry, "to-c", false).unwrap();
        assert!(
            shown_entries(&shown)
                .iter()
                .any(|entry| entry["kind"] == "generation" && entry["status"] == "live"),
            "{shown:#}"
        );

        // A failed adoption diagnostic, by suffix or by lifecycle, is no
        // generation and no session owner.
        write_record(
            &registry.join("archive/to-d-t9-adopt-failed"),
            "to-d",
            "t9",
            "s9",
            3.0,
        );
        write_record(&registry.join("archive/to-d-t8"), "to-d", "t8", "s8", 4.0);
        let path = registry.join("archive/to-d-t8/agent.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["lifecycle"] = json!("adopt_failed");
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let shown = history(&registry, "to-d", true).unwrap();
        assert!(shown_entries(&shown).is_empty(), "{shown:#}");
        assert!(session_owners(&registry, "s9").unwrap()["owners"]
            .as_array()
            .unwrap()
            .is_empty());

        // Two archive entries for one token and session show one, and a
        // live copy outranks an archived one.
        write_record(&registry.join("archive/to-e-1"), "to-e", "t1", "s1", 5.0);
        write_record(&registry.join("archive/to-e-2"), "to-e", "t1", "s1", 6.0);
        let shown = history(&registry, "to-e", true).unwrap();
        assert_eq!(shown_entries(&shown).len(), 1, "{shown:#}");
        write_record(&registry.join("agents/to-e"), "to-e", "t1", "s1", 5.0);
        let shown = history(&registry, "to-e", true).unwrap();
        assert_eq!(shown_entries(&shown).len(), 1, "{shown:#}");
        assert_eq!(shown_entries(&shown)[0]["status"], "live");

        // Statuses follow token and session: s2 in the archive does not
        // archive the recorded s1, and an end before a generation ran
        // again does not end the later one.
        write_entries(
            &registry,
            "to-f",
            &[
                stored(
                    "to-f",
                    1,
                    10.0,
                    "ln-a",
                    "generation",
                    json!({"relation": "start", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-f",
                    2,
                    20.0,
                    "ln-a",
                    "ended",
                    json!({"reason": "died", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-f",
                    3,
                    30.0,
                    "ln-a",
                    "generation",
                    json!({"relation": "revived", "token": "t1", "session": "s1"}),
                ),
            ],
        );
        write_record(&registry.join("archive/to-f-t1"), "to-f", "t1", "s2", 40.0);
        let shown = history(&registry, "to-f", true).unwrap();
        let by_session = |shown: &Value, session: &str| {
            shown_entries(shown)
                .iter()
                .filter(|entry| entry["kind"] == "generation" && entry["session"] == session)
                .map(|entry| entry["status"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(by_session(&shown, "s1"), ["died", "unknown"], "{shown:#}");
        assert_eq!(by_session(&shown, "s2"), ["archived"], "{shown:#}");
        // A live record belongs to the revival alone: the occurrence an
        // intervening end closed stays ended, under its own name and
        // after a rename alike, and an end after the latest occurrence
        // leaves the record claimed by none of them.
        write_record(&registry.join("agents/to-f"), "to-f", "t1", "s1", 50.0);
        let shown = history(&registry, "to-f", true).unwrap();
        assert_eq!(by_session(&shown, "s1"), ["died", "live"], "{shown:#}");
        for (name, tail) in [
            (
                "to-g",
                Some(json!({"to": "to-h", "token": "t1", "session": "s1"})),
            ),
            ("to-i", None),
        ] {
            let mut entries = vec![
                stored(
                    name,
                    1,
                    10.0,
                    "ln-a",
                    "generation",
                    json!({"relation": "start", "token": "t1", "session": "s1"}),
                ),
                stored(
                    name,
                    2,
                    20.0,
                    "ln-a",
                    "ended",
                    json!({"reason": "died", "token": "t1", "session": "s1"}),
                ),
                stored(
                    name,
                    3,
                    30.0,
                    "ln-a",
                    "generation",
                    json!({"relation": "revived", "token": "t1", "session": "s1"}),
                ),
            ];
            if let Some(tail) = tail {
                entries.push(stored(name, 4, 40.0, "ln-a", "renamed", tail));
            } else {
                entries.push(stored(
                    name,
                    4,
                    40.0,
                    "ln-a",
                    "ended",
                    json!({"reason": "stopped", "token": "t1", "session": "s1"}),
                ));
            }
            write_entries(&registry, name, &entries);
        }
        write_record(&registry.join("agents/to-h"), "to-h", "t1", "s1", 50.0);
        let shown = history(&registry, "to-g", true).unwrap();
        assert_eq!(
            by_session(&shown, "s1"),
            ["died", "live as to-h"],
            "{shown:#}"
        );
        write_record(&registry.join("agents/to-i"), "to-i", "t1", "s1", 50.0);
        let shown = history(&registry, "to-i", true).unwrap();
        assert_eq!(by_session(&shown, "s1"), ["died", "stopped"], "{shown:#}");
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn one_transition_table_by_action() {
        let a = generation("t1", Some("s1"));
        let other = generation("t2", Some("s2"));
        let rebound = generation("t1", Some("s2"));
        let named = |action: Action| observation(action, &[("to-a", a.clone())]);
        // Start and adopt take absent to present, even on a failed start
        // that left a real record, and no change of a standing record.
        for action in [Action::Start("to-a".into()), Action::Adopt("to-a".into())] {
            let absent = observation(action.clone(), &[]);
            assert_eq!(absent.plan(&map(&[("to-a", a.clone())]), false).len(), 1);
            assert!(named(action)
                .plan(&map(&[("to-a", other.clone())]), true)
                .is_empty());
        }
        // Stop and retire take present to absent: a stop that races a
        // fresh start records neither agent on the old line.
        for action in [Action::Stop("to-a".into()), Action::Retire("to-a".into())] {
            assert_eq!(named(action.clone()).plan(&BTreeMap::new(), true).len(), 1);
            assert!(named(action.clone())
                .plan(&map(&[("to-a", other.clone())]), true)
                .is_empty());
            assert!(named(action)
                .plan(&map(&[("to-a", rebound.clone())]), true)
                .is_empty());
        }
        // Bind takes a session change on one token and nothing else.
        let bind = named(Action::Bind("to-a".into()));
        assert_eq!(
            kinds(&bind.plan(&map(&[("to-a", rebound.clone())]), true)),
            ["to-a:generation:rebound"]
        );
        assert!(bind.plan(&map(&[("to-a", other.clone())]), true).is_empty());
        assert!(bind.plan(&BTreeMap::new(), true).is_empty());
        assert!(observation(Action::Bind("to-a".into()), &[])
            .plan(&map(&[("to-a", a.clone())]), true)
            .is_empty());
        // Takeover and handback take the same token and session on
        // success; a changed session loses neither to a rebound.
        for action in [
            Action::Takeover("to-a".into()),
            Action::Handback("to-a".into()),
        ] {
            let seen = named(action);
            assert_eq!(seen.plan(&map(&[("to-a", a.clone())]), true).len(), 1);
            assert!(seen.plan(&map(&[("to-a", a.clone())]), false).is_empty());
            assert!(seen
                .plan(&map(&[("to-a", rebound.clone())]), true)
                .is_empty());
            assert!(seen.plan(&map(&[("to-a", other.clone())]), true).is_empty());
        }
        // A named revive also takes an archived name back, with no
        // predecessor invented; present to absent is not its change.
        let revive = observation(Action::Revive(Some("to-a".into())), &[]);
        let planned = revive.plan(&map(&[("to-a", a.clone())]), true);
        assert_eq!(kinds(&planned), ["to-a:generation:revived"]);
        assert!(planned[0].entry.get("predecessor").is_none());
        let revive = named(Action::Revive(Some("to-a".into())));
        assert_eq!(
            kinds(&revive.plan(&map(&[("to-a", rebound.clone())]), true)),
            ["to-a:generation:rebound"]
        );
        assert!(revive.plan(&BTreeMap::new(), true).is_empty());
        // Revive --all and restore take the lanes they saw, on a nonzero
        // exit too, and a new name stays another process's.
        for action in [Action::Revive(None), Action::Restore] {
            let seen = named(action.clone());
            let after = map(&[("to-a", other.clone()), ("to-b", generation("t4", None))]);
            let planned = seen.plan(&after, false);
            assert_eq!(planned.len(), 2, "{action:?}");
            assert!(planned.iter().all(|planned| planned.name == "to-a"));
            assert_eq!(
                kinds(&seen.plan(&map(&[("to-a", rebound.clone())]), false)),
                ["to-a:generation:rebound"]
            );
            assert!(seen.plan(&BTreeMap::new(), false).is_empty());
        }
        let restore = named(Action::Restore);
        assert_eq!(
            kinds(&restore.plan(&map(&[("to-a", other.clone())]), false)),
            ["to-a:ended:died", "to-a:generation:fresh-after-restore"]
        );
        // Rename requires the target absent before and the same token
        // after, with the source gone.
        let rename = |before: &[(&str, Generation)]| {
            observation(Action::Rename("to-a".into(), "to-b".into()), before)
        };
        assert!(rename(&[("to-a", a.clone()), ("to-b", other.clone())])
            .plan(&map(&[("to-b", a.clone())]), true)
            .is_empty());
        assert!(rename(&[("to-a", a.clone())])
            .plan(&map(&[("to-b", other)]), true)
            .is_empty());
        assert!(rename(&[("to-a", a.clone())])
            .plan(&map(&[("to-a", a.clone()), ("to-b", a.clone())]), true)
            .is_empty());
        assert_eq!(
            rename(&[("to-a", a.clone())])
                .plan(&map(&[("to-b", a)]), true)
                .len(),
            2
        );
    }

    #[test]
    fn an_unreadable_record_is_not_an_absent_one() {
        fn clear(registry: &Path, name: &str) {
            let _ = fs::remove_dir_all(registry.join("agents").join(name));
            let _ = fs::remove_dir_all(registry.join(name));
        }
        fn damage(registry: &Path, name: &str, kind: &str) {
            let directory = registry.join("agents").join(name);
            fs::create_dir_all(&directory).unwrap();
            match kind {
                "corrupt" => fs::write(directory.join("agent.json"), "{").unwrap(),
                "tokenless" => {
                    fs::write(
                        directory.join("agent.json"),
                        json!({"name": name}).to_string(),
                    )
                    .unwrap();
                }
                "both-layouts" => {
                    write_record(&directory, name, "t1", "s1", 1.0);
                    write_record(&registry.join(name), name, "t1", "s1", 1.0);
                }
                "mismatched" => write_record(&directory, "to-other", "t1", "s1", 1.0),
                "linked" => {
                    write_record(&registry.join("elsewhere"), name, "t1", "s1", 1.0);
                    std::os::unix::fs::symlink(
                        registry.join("elsewhere/agent.json"),
                        directory.join("agent.json"),
                    )
                    .unwrap();
                }
                "directory" => fs::create_dir(directory.join("agent.json")).unwrap(),
                "over-cap" => {
                    let file = fs::File::create(directory.join("agent.json")).unwrap();
                    file.set_len(16 * 1024 * 1024 + 1).unwrap();
                }
                other => panic!("{other}"),
            }
        }
        for kind in [
            "corrupt",
            "tokenless",
            "both-layouts",
            "mismatched",
            "linked",
            "directory",
            "over-cap",
        ] {
            // Unreadable before a start that then stands, and after a
            // stop of a record that stood: nothing is planned either
            // way, and the warning names the agent.
            let registry = scratch(&format!("unreadable-{kind}"));
            damage(&registry, "to-a", kind);
            let seen = Observation::before(&registry, Action::Start("to-a".into()));
            clear(&registry, "to-a");
            write_record(&registry.join("agents/to-a"), "to-a", "t1", "s1", 1.0);
            let warnings = seen.after(true);
            assert_eq!(warnings.len(), 1, "{kind} before: {warnings:?}");
            assert!(warnings[0].contains("to-a"), "{kind}: {warnings:?}");
            assert!(
                read(&registry, "to-a").unwrap().entries.is_empty(),
                "{kind}"
            );
            let seen = Observation::before(&registry, Action::Stop("to-a".into()));
            clear(&registry, "to-a");
            damage(&registry, "to-a", kind);
            let warnings = seen.after(true);
            assert_eq!(warnings.len(), 1, "{kind} after: {warnings:?}");
            assert!(
                read(&registry, "to-a").unwrap().entries.is_empty(),
                "{kind}"
            );
            fs::remove_dir_all(registry).unwrap();
        }
        // An unlistable registry plans nothing at all and warns, before
        // or after; a nonzero restore beside it is the table's case.
        let registry = scratch("unlistable");
        fs::write(registry.join("agents"), "not a directory").unwrap();
        let warnings = Observation::before(&registry, Action::Restore).after(false);
        assert!(!warnings.is_empty(), "{warnings:?}");
        assert!(warnings.join(" ").contains("cannot list"), "{warnings:?}");
        fs::remove_dir_all(registry).unwrap();
        let registry = scratch("unlistable-after");
        write_record(&registry.join("agents/to-a"), "to-a", "t1", "s1", 1.0);
        let seen = Observation::before(&registry, Action::Restore);
        fs::remove_dir_all(registry.join("agents")).unwrap();
        fs::write(registry.join("agents"), "not a directory").unwrap();
        let warnings = seen.after(false);
        assert!(warnings.join(" ").contains("cannot list"), "{warnings:?}");
        assert!(read(&registry, "to-a").unwrap().entries.is_empty());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn the_clock_chooses_no_line_and_a_rename_cut_matches_its_token() {
        let registry = scratch("order");
        // A boot clock set back dates the new line before the old one;
        // append order still makes it current, and foreign and unknown
        // lines carrying a line decide nothing.
        write_entries(
            &registry,
            "to-a",
            &[
                stored(
                    "to-a",
                    1,
                    200.0,
                    "ln-old",
                    "generation",
                    json!({"relation": "start", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-a",
                    2,
                    210.0,
                    "ln-old",
                    "ended",
                    json!({"reason": "stopped", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-a",
                    3,
                    100.0,
                    "ln-new",
                    "generation",
                    json!({"relation": "start", "token": "t2", "session": "s2"}),
                ),
                json!({"schema": "agentctl-lineage/v2", "seq": 4, "at": 999.0, "line": "ln-foreign", "name": "to-a", "kind": "generation", "relation": "start", "token": "t9", "session": "s9"}),
                json!({"schema": SCHEMA, "seq": 5, "at": 999.0, "line": "ln-unknown", "name": "to-a", "kind": "novel", "token": "t8"}),
            ],
        );
        let shown = history(&registry, "to-a", false).unwrap();
        assert_eq!(shown["line"], "ln-new", "{shown:#}");
        let generations: Vec<_> = shown_entries(&shown)
            .iter()
            .filter(|entry| entry["kind"] == "generation" && entry["schema"] == SCHEMA)
            .map(|entry| entry["token"].as_str().unwrap())
            .collect();
        assert_eq!(generations, ["t2"], "{shown:#}");
        let every = history(&registry, "to-a", true).unwrap();
        assert_eq!(tokens(&every), ["t1", "t1", "t2", "t9", "t8"], "{every:#}");
        assert!(problems(&every).contains("v2"), "{}", problems(&every));

        // Missing and untyped times are problems, not zero, and decide
        // no line.
        write_entries(
            &registry,
            "to-b",
            &[
                json!({"schema": SCHEMA, "seq": 1, "line": "ln-x", "name": "to-b", "kind": "generation", "relation": "start", "token": "t1", "session": "s1"}),
                json!({"schema": SCHEMA, "seq": 2, "at": "soon", "line": "ln-x", "name": "to-b", "kind": "ended", "reason": "died", "token": "t1", "session": "s1"}),
            ],
        );
        let shown = history(&registry, "to-b", true).unwrap();
        assert!(shown["line"].is_null(), "{shown:#}");
        assert!(
            problems(&shown).contains("2 unreadable"),
            "{}",
            problems(&shown)
        );
        assert_eq!(shown_entries(&shown).len(), 2);

        // An invalid and a traversing source are problems and are not
        // followed, whatever stands at the path they name.
        write_entries(
            &registry,
            "elsewhere",
            &[stored(
                "elsewhere",
                1,
                1.0,
                "ln-e",
                "generation",
                json!({"relation": "start", "token": "te", "session": "se"}),
            )],
        );
        fs::create_dir_all(registry.join("elsewhere")).unwrap();
        fs::copy(
            entries_path(&registry, "elsewhere"),
            registry.join("elsewhere/entries.jsonl"),
        )
        .unwrap();
        write_entries(
            &registry,
            "to-c",
            &[
                stored(
                    "to-c",
                    1,
                    10.0,
                    "ln-c",
                    "renamed",
                    json!({"from": "../elsewhere", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-c",
                    2,
                    20.0,
                    "ln-c",
                    "renamed",
                    json!({"from": "Bad Name", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-c",
                    3,
                    30.0,
                    "ln-c",
                    "renamed",
                    json!({"to": "../elsewhere", "token": "t1", "session": "s1"}),
                ),
            ],
        );
        let shown = history(&registry, "to-c", true).unwrap();
        assert!(!tokens(&shown).contains(&"te"), "{shown:#}");
        assert!(
            problems(&shown).contains("not an agent name"),
            "{}",
            problems(&shown)
        );

        // The cut is this token's rename: to-x later became to-y again
        // under another token, and only the first agent is taken.
        write_entries(
            &registry,
            "to-x",
            &[
                stored(
                    "to-x",
                    1,
                    10.0,
                    "ln-x",
                    "generation",
                    json!({"relation": "start", "token": "tx", "session": "sx"}),
                ),
                stored(
                    "to-x",
                    2,
                    20.0,
                    "ln-x",
                    "renamed",
                    json!({"to": "to-y", "token": "tx", "session": "sx"}),
                ),
                stored(
                    "to-x",
                    3,
                    30.0,
                    "ln-z",
                    "generation",
                    json!({"relation": "start", "token": "tz", "session": "sz"}),
                ),
                stored(
                    "to-x",
                    4,
                    40.0,
                    "ln-z",
                    "renamed",
                    json!({"to": "to-y", "token": "tz", "session": "sz"}),
                ),
            ],
        );
        write_entries(
            &registry,
            "to-y",
            &[stored(
                "to-y",
                1,
                20.0,
                "ln-x",
                "renamed",
                json!({"from": "to-x", "token": "tx", "session": "sx"}),
            )],
        );
        let shown = history(&registry, "to-y", true).unwrap();
        assert_eq!(tokens(&shown), ["tx", "tx", "tx"], "{shown:#}");

        // A missing away entry is named instead of taking the reused
        // name's later agent.
        write_entries(
            &registry,
            "to-p",
            &[
                stored(
                    "to-p",
                    1,
                    10.0,
                    "ln-p",
                    "generation",
                    json!({"relation": "start", "token": "tp", "session": "sp"}),
                ),
                stored(
                    "to-p",
                    2,
                    30.0,
                    "ln-q",
                    "generation",
                    json!({"relation": "start", "token": "tq", "session": "sq"}),
                ),
            ],
        );
        write_entries(
            &registry,
            "to-q",
            &[stored(
                "to-q",
                1,
                20.0,
                "ln-p",
                "renamed",
                json!({"from": "to-p", "token": "tp", "session": "sp"}),
            )],
        );
        let shown = history(&registry, "to-q", true).unwrap();
        assert_eq!(tokens(&shown), ["tp"], "{shown:#}");
        assert!(
            problems(&shown).contains("no matching"),
            "{}",
            problems(&shown)
        );

        // A ninth rename is followed.
        let names: Vec<String> = (0..10).map(|index| format!("n{index}")).collect();
        append(
            &registry,
            &names[0],
            entry("generation", "start", "t1", "s1"),
        )
        .unwrap();
        for pair in names.windows(2) {
            append(&registry, &pair[0], renamed("t1", "to", &pair[1])).unwrap();
            append(&registry, &pair[1], renamed("t1", "from", &pair[0])).unwrap();
        }
        let shown = history(&registry, &names[9], true).unwrap();
        assert_eq!(shown_entries(&shown).len(), 19, "{shown:#}");
        assert_eq!(shown_entries(&shown)[0]["relation"], "start");
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn state_reads_are_bounded_and_only_a_usable_entry_decides() {
        let registry = scratch("state");
        // A link, a directory and an over-cap file in place of entries,
        // for readers and writers alike; the cap is named.
        write_entries(
            &registry,
            "to-a",
            &[stored(
                "to-a",
                1,
                1.0,
                "ln-a",
                "generation",
                json!({"relation": "start", "token": "t1", "session": "s1"}),
            )],
        );
        let path = entries_path(&registry, "to-b");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(entries_path(&registry, "to-a"), &path).unwrap();
        assert!(read(&registry, "to-b").is_err());
        assert!(append(&registry, "to-b", entry("generation", "start", "t", "s")).is_err());
        let path = entries_path(&registry, "to-c");
        fs::create_dir_all(&path).unwrap();
        assert!(read(&registry, "to-c").is_err());
        assert!(append(&registry, "to-c", entry("generation", "start", "t", "s")).is_err());
        let path = entries_path(&registry, "to-d");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::File::create(&path)
            .unwrap()
            .set_len(16 * 1024 * 1024 + 1)
            .unwrap();
        let error = read(&registry, "to-d").unwrap_err();
        assert!(error.contains("16 MiB"), "{error}");
        let error = append(&registry, "to-d", entry("generation", "start", "t", "s")).unwrap_err();
        assert!(error.contains("16 MiB"), "{error}");
        // History shows the damage in problems and still fills what it can.
        write_record(&registry.join("agents/to-d"), "to-d", "t1", "s1", 1.0);
        let shown = history(&registry, "to-d", true).unwrap();
        assert_eq!(shown_entries(&shown).len(), 1, "{shown:#}");
        assert!(problems(&shown).contains("16 MiB"), "{}", problems(&shown));

        // `{}`, a known kind with no seq, time, line or token, and a
        // missing or other-family schema are unreadable and decide no
        // repeat, line, end or gap; a v1 unknown kind is kept raw.
        write_lines(
            &registry,
            "to-e",
            &[
                "{}".into(),
                json!({"schema": SCHEMA, "name": "to-e", "kind": "generation", "relation": "start"}).to_string(),
                json!({"seq": 3, "at": 3.0, "line": "ln-x", "name": "to-e", "kind": "generation", "relation": "start", "token": "t1", "session": "s1"}).to_string(),
                json!({"schema": "other/v1", "seq": 4, "at": 4.0, "line": "ln-x", "name": "to-e", "kind": "ended", "reason": "died", "token": "t1", "session": "s1"}).to_string(),
                json!({"schema": SCHEMA, "seq": 5, "kind": "novel", "token": "t9"}).to_string(),
                "{\"schema\":\"agentctl-li".into(),
            ],
        );
        let recorded = read(&registry, "to-e").unwrap();
        assert_eq!(recorded.unreadable, 5, "{recorded:?}");
        assert_eq!(recorded.entries.len(), 5);
        write_record(&registry.join("agents/to-e"), "to-e", "t1", "s1", 1.0);
        let shown = history(&registry, "to-e", true).unwrap();
        assert!(shown["line"].is_null(), "{shown:#}");
        let derived: Vec<_> = shown_entries(&shown)
            .iter()
            .filter(|entry| entry["derived"] == true)
            .collect();
        assert_eq!(derived.len(), 1, "{shown:#}");
        assert_eq!(derived[0]["status"], "live");
        assert!(render(&shown).contains("novel"));
        // Appending past the torn line still works, and the damaged
        // start above is no repeat of this one.
        assert!(append(&registry, "to-e", entry("generation", "start", "t1", "s1")).unwrap() > 5);
        assert_eq!(read(&registry, "to-e").unwrap().unreadable, 5);

        // A planted maximum sequence is refused, never wrapped or
        // renumbered.
        write_entries(
            &registry,
            "to-f",
            &[stored(
                "to-f",
                u64::MAX,
                1.0,
                "ln-f",
                "generation",
                json!({"relation": "start", "token": "t1", "session": "s1"}),
            )],
        );
        let error = append(&registry, "to-f", ended("t1", "s1", "died")).unwrap_err();
        assert!(error.contains("sequence"), "{error}");

        // Terminal controls in a session are exact in JSON and escapes
        // in text.
        let session = "s\u{1b}[2J\n\u{202e}x";
        write_entries(
            &registry,
            "to-g",
            &[stored(
                "to-g",
                1,
                1.0,
                "ln-g",
                "generation",
                json!({"relation": "start", "token": "t1", "session": session, "harness": "claude"}),
            )],
        );
        let shown = history(&registry, "to-g", true).unwrap();
        assert_eq!(shown_entries(&shown)[0]["session"], session);
        let text = render(&shown);
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
        assert!(text.contains("\\u{1b}"), "{text:?}");
        assert!(!text.contains('\u{202e}'), "{text:?}");

        // A writer writes no entry a reader would call damaged.
        assert!(append(&registry, "to-h", entry("generation", "start", "", "s")).is_err());
        assert!(append(&registry, "to-h", renamed("t1", "from", "../to-a")).is_err());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_session_search_refuses_a_partial_census_by_name() {
        // Each damage alone, in its own registry: the answer is never
        // nobody, and the damage is named.
        type Damage = (&'static str, &'static dyn Fn(&Path));
        let cases: &[Damage] =
            &[
                ("lineage-file", &|registry| {
                    fs::write(registry.join(DIRECTORY), "not a directory").unwrap();
                }),
                ("archive-file", &|registry| {
                    fs::write(registry.join("archive"), "not a directory").unwrap();
                }),
                ("torn", &|registry| {
                    write_lines(registry, "to-a", &["{\"schema\":\"agentctl-li".into()]);
                }),
                ("damaged", &|registry| {
                    write_lines(registry, "to-a", &["{}".into()]);
                }),
                ("foreign", &|registry| {
                    write_lines(
                    registry,
                    "to-a",
                    &[json!({"schema": "agentctl-lineage/v2", "seq": 1, "kind": "generation"})
                        .to_string()],
                );
                }),
                ("invalid-name", &|registry| {
                    fs::create_dir_all(registry.join(DIRECTORY).join("Bad")).unwrap();
                }),
                ("corrupt-archive", &|registry| {
                    fs::create_dir_all(registry.join("archive/to-a-t1")).unwrap();
                    fs::write(registry.join("archive/to-a-t1/agent.json"), "{").unwrap();
                }),
                ("tokenless-archive", &|registry| {
                    fs::create_dir_all(registry.join("archive/to-a-t1")).unwrap();
                    fs::write(
                        registry.join("archive/to-a-t1/agent.json"),
                        json!({"name": "to-a"}).to_string(),
                    )
                    .unwrap();
                }),
                ("unlistable", &|registry| {
                    fs::write(registry.join("agents"), "not a directory").unwrap();
                }),
                ("unreadable-live", &|registry| {
                    fs::create_dir_all(registry.join("agents/to-a")).unwrap();
                    fs::write(registry.join("agents/to-a/agent.json"), "{").unwrap();
                }),
            ];
        for (kind, damage) in cases {
            let registry = scratch(&format!("census-{kind}"));
            damage(&registry);
            let error = session_owners(&registry, "s1").unwrap_err();
            assert!(error.contains("partial"), "{kind}: {error}");
            assert!(
                error.contains("to-a")
                    || error.contains("archive")
                    || error.contains("agents")
                    || error.contains(DIRECTORY)
                    || error.contains("Bad"),
                "{kind}: {error}"
            );
            fs::remove_dir_all(registry).unwrap();
        }
        // A recordless archive entry is not damage; owners still come
        // from the lineage, the archive and the live records, and an
        // unknown v1 kind owns nothing.
        let registry = scratch("census-clean");
        fs::create_dir_all(registry.join("archive/to-z-queue")).unwrap();
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        write_lines(
            &registry,
            "to-b",
            &[json!({"schema": SCHEMA, "seq": 1, "kind": "novel", "token": "t9", "session": "s1"})
                .to_string()],
        );
        write_record(&registry.join("archive/to-c-t2"), "to-c", "t2", "s1", 1.0);
        write_record(&registry.join("agents/to-d"), "to-d", "t3", "s1", 2.0);
        let owners = session_owners(&registry, "s1").unwrap();
        let names: Vec<_> = owners["owners"]
            .as_array()
            .unwrap()
            .iter()
            .map(|owner| owner["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["to-a", "to-c", "to-d"], "{owners:#}");
        assert!(session_owners(&registry, "nobody").unwrap()["owners"]
            .as_array()
            .unwrap()
            .is_empty());
        fs::remove_dir_all(registry).unwrap();

        // History keeps showing what it can of the same damage, with a
        // torn line, a corrupt archive record and an unreadable live
        // record all in problems.
        let registry = scratch("census-history");
        append(&registry, "to-a", entry("generation", "start", "t1", "s1")).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(entries_path(&registry, "to-a"))
            .unwrap();
        file.write_all(b"{\"schema\":\"agentctl-li").unwrap();
        drop(file);
        fs::create_dir_all(registry.join("archive/to-a-t2")).unwrap();
        fs::write(registry.join("archive/to-a-t2/agent.json"), "{").unwrap();
        fs::create_dir_all(registry.join("agents/to-a")).unwrap();
        fs::write(registry.join("agents/to-a/agent.json"), "{").unwrap();
        let shown = history(&registry, "to-a", true).unwrap();
        assert_eq!(shown_entries(&shown).len(), 1, "{shown:#}");
        assert_eq!(shown["problems"].as_array().unwrap().len(), 3, "{shown:#}");
        assert!(session_owners(&registry, "s1").is_err());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_created_entries_file_syncs_its_directory() {
        let registry = scratch("sync");
        let synced = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&synced);
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |path| {
                recorded.lock().unwrap().push(path.to_path_buf());
                Ok(())
            }));
        });
        let outcome = append(&registry, "to-a", entry("generation", "start", "t1", "s1"));
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| *hook.borrow_mut() = None);
        outcome.unwrap();
        assert!(
            synced
                .lock()
                .unwrap()
                .contains(&registry.join(DIRECTORY).join("to-a")),
            "{:?}",
            synced.lock().unwrap()
        );
        fs::remove_dir_all(registry).unwrap();
    }

    fn fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo reads the NUL-terminated path only.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn a_pipe_or_a_linked_parent_blocks_no_command_or_history() {
        let registry = scratch("pipes");
        fifo(&entries_path(&registry, "to-a"));
        assert!(read(&registry, "to-a").unwrap_err().contains("regular"));
        assert!(problems(&history(&registry, "to-a", true).unwrap()).contains("regular"));
        assert!(session_owners(&registry, "s1")
            .unwrap_err()
            .contains("partial"));
        // The observation in front of a lifecycle command, before and
        // after, and an archived record.
        fifo(&registry.join("agents/to-b/agent.json"));
        let warnings = Observation::before(&registry, Action::Start("to-b".into())).after(true);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        write_record(&registry.join("agents/to-c"), "to-c", "t1", "s1", 1.0);
        let seen = Observation::before(&registry, Action::Stop("to-c".into()));
        fs::remove_file(registry.join("agents/to-c/agent.json")).unwrap();
        fifo(&registry.join("agents/to-c/agent.json"));
        assert_eq!(seen.after(true).len(), 1);
        assert!(read(&registry, "to-c").unwrap().entries.is_empty());
        fifo(&registry.join("archive/to-d-t1/agent.json"));
        assert!(problems(&history(&registry, "to-d", true).unwrap()).contains("regular"));
        // A link at a parent below the registry is no more followed than
        // a link at the file.
        write_entries(
            &registry,
            "to-e",
            &[stored(
                "to-e",
                1,
                1.0,
                "ln-e",
                "generation",
                json!({"relation": "start", "token": "t1", "session": "s1"}),
            )],
        );
        std::os::unix::fs::symlink(
            registry.join(DIRECTORY).join("to-e"),
            registry.join(DIRECTORY).join("to-f"),
        )
        .unwrap();
        assert!(read(&registry, "to-f").unwrap_err().contains("link"));
        write_record(&registry.join("elsewhere"), "to-g", "t1", "s1", 1.0);
        fs::create_dir_all(registry.join("agents")).unwrap();
        std::os::unix::fs::symlink(registry.join("elsewhere"), registry.join("agents/to-g"))
            .unwrap();
        let warnings = Observation::before(&registry, Action::Start("to-g".into())).after(true);
        assert!(warnings.join(" ").contains("link"), "{warnings:?}");
        std::os::unix::fs::symlink(registry.join("elsewhere"), registry.join("archive/to-h-t1"))
            .unwrap();
        assert!(problems(&history(&registry, "to-h", true).unwrap()).contains("link"));
        fs::remove_dir_all(registry).unwrap();

        // One unreadable lane warns and plans nothing for itself, while a
        // nonzero restore still records the lane it did revive.
        let registry = scratch("pipes-restore");
        write_record(&registry.join("agents/to-a"), "to-a", "t1", "s1", 1.0);
        fs::create_dir_all(registry.join("agents/to-b")).unwrap();
        fs::write(registry.join("agents/to-b/agent.json"), "{").unwrap();
        let seen = Observation::before(&registry, Action::Restore);
        write_record(&registry.join("agents/to-a"), "to-a", "t2", "s2", 2.0);
        write_record(&registry.join("agents/to-c"), "to-c", "t3", "s3", 3.0);
        let warnings = seen.after(false);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("to-b"), "{warnings:?}");
        assert_eq!(read(&registry, "to-a").unwrap().entries.len(), 2);
        assert!(read(&registry, "to-c").unwrap().entries.is_empty());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_deep_two_name_rename_chain_needs_no_call_depth() {
        let registry = scratch("deep-renames");
        // Two files, far inside the name bound, alternating distinct
        // tokens so every former segment exposes one more untaken
        // rename: nesting grows with the entry count, and a recursive
        // walk cloning each file per segment would run out of call
        // stack and rescan both files per level. The iterative walk
        // takes every entry once, in the same order.
        let pairs = 10_000_usize;
        let rename = |name: &str, seq: usize, fields: Value| {
            stored(
                name,
                u64::try_from(seq).unwrap(),
                1.0,
                "ln-a",
                "renamed",
                fields,
            )
        };
        let mut first = vec![rename(
            "to-a",
            1,
            json!({"from": "to-b", "token": "x1", "session": "s1"}),
        )];
        let mut second = Vec::new();
        for pair in 1..pairs {
            first.push(rename(
                "to-a",
                2 * pair,
                json!({"from": "to-b", "token": format!("x{}", 2 * pair + 1), "session": "s1"}),
            ));
            first.push(rename(
                "to-a",
                2 * pair + 1,
                json!({"to": "to-b", "token": format!("x{}", 2 * pair), "session": "s1"}),
            ));
            second.push(rename(
                "to-b",
                2 * pair - 1,
                json!({"from": "to-a", "token": format!("x{}", 2 * pair), "session": "s1"}),
            ));
            second.push(rename(
                "to-b",
                2 * pair,
                json!({"to": "to-a", "token": format!("x{}", 2 * pair - 1), "session": "s1"}),
            ));
        }
        second.push(rename(
            "to-b",
            2 * pairs - 1,
            json!({"to": "to-a", "token": format!("x{}", 2 * pairs - 1), "session": "s1"}),
        ));
        write_entries(&registry, "to-a", &first);
        write_entries(&registry, "to-b", &second);
        let mut walk = RenameWalk::new(&registry, MAX_LINEAGE_NAMES);
        walk.load("to-a");
        walk.expand("to-a", first.len());
        assert!(walk.problems.is_empty(), "{:?}", walk.problems);
        assert_eq!(walk.files.len(), 2);
        assert_eq!(walk.items.len(), 4 * pairs - 2);
        let place = |item: &Item| {
            (
                item.entry["name"].as_str().unwrap().to_owned(),
                item.entry["seq"].as_u64().unwrap(),
            )
        };
        // The first untaken away entry a nested segment reaches reads
        // first and the rename that opened the chain last, as splicing
        // each segment in before its rename requires.
        assert_eq!(place(walk.items.first().unwrap()), ("to-b".to_owned(), 2));
        assert_eq!(place(walk.items.last().unwrap()), ("to-a".to_owned(), 1));
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn cycles_read_causally_a_bound_is_named_and_undated_is_not_zero() {
        let registry = scratch("causal");
        // There, back and there again, with every clock running backwards.
        write_entries(
            &registry,
            "to-a",
            &[
                stored(
                    "to-a",
                    1,
                    90.0,
                    "ln-a",
                    "generation",
                    json!({"relation": "start", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-a",
                    2,
                    80.0,
                    "ln-a",
                    "renamed",
                    json!({"to": "to-b", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-a",
                    3,
                    50.0,
                    "ln-a",
                    "renamed",
                    json!({"from": "to-b", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-a",
                    4,
                    40.0,
                    "ln-a",
                    "renamed",
                    json!({"to": "to-b", "token": "t1", "session": "s1"}),
                ),
            ],
        );
        write_entries(
            &registry,
            "to-b",
            &[
                stored(
                    "to-b",
                    1,
                    70.0,
                    "ln-a",
                    "renamed",
                    json!({"from": "to-a", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-b",
                    2,
                    60.0,
                    "ln-a",
                    "renamed",
                    json!({"to": "to-a", "token": "t1", "session": "s1"}),
                ),
                stored(
                    "to-b",
                    3,
                    30.0,
                    "ln-a",
                    "renamed",
                    json!({"from": "to-a", "token": "t1", "session": "s1"}),
                ),
            ],
        );
        let shown = history(&registry, "to-b", true).unwrap();
        let order: Vec<_> = shown_entries(&shown)
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap(),
                    entry["seq"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            order,
            [
                ("to-a", 1),
                ("to-a", 2),
                ("to-b", 1),
                ("to-b", 2),
                ("to-a", 3),
                ("to-a", 4),
                ("to-b", 3)
            ],
            "{shown:#}"
        );

        // The visited-name bound, at a size a test can reach, is named.
        append(&registry, "n0", entry("generation", "start", "t1", "s1")).unwrap();
        for pair in [("n0", "n1"), ("n1", "n2")] {
            append(&registry, pair.0, renamed("t1", "to", pair.1)).unwrap();
            append(&registry, pair.1, renamed("t1", "from", pair.0)).unwrap();
        }
        let mut walk = RenameWalk::new(&registry, 2);
        walk.load("n2");
        walk.expand("n2", 1);
        assert!(
            walk.problems.join(" ").contains("bound"),
            "{:?}",
            walk.problems
        );
        assert!(!walk.files.contains_key("n0"));

        // An undated archived generation is a problem at the end, never
        // zero at the front, and no default view claims it since the line
        // began; an undated live one is current anyway.
        write_entries(
            &registry,
            "to-c",
            &[stored(
                "to-c",
                1,
                100.0,
                "ln-c",
                "generation",
                json!({"relation": "start", "token": "t1", "session": "s1"}),
            )],
        );
        write_record(&registry.join("archive/to-c-t0"), "to-c", "t0", "s0", 50.0);
        write_record(&registry.join("archive/to-c-t2"), "to-c", "t2", "s2", 150.0);
        write_record(&registry.join("archive/to-c-t3"), "to-c", "t3", "s3", 1.0);
        let path = registry.join("archive/to-c-t3/agent.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["created_at"] = json!("soon");
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let shown = history(&registry, "to-c", false).unwrap();
        assert_eq!(tokens(&shown), ["t1", "t2"], "{shown:#}");
        assert!(
            problems(&shown).contains("created_at"),
            "{}",
            problems(&shown)
        );
        let every = history(&registry, "to-c", true).unwrap();
        assert_eq!(tokens(&every), ["t0", "t1", "t2", "t3"], "{every:#}");
        write_record(&registry.join("agents/to-c"), "to-c", "t4", "s4", 1.0);
        let path = registry.join("agents/to-c/agent.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record.as_object_mut().unwrap().remove("created_at");
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let shown = history(&registry, "to-c", false).unwrap();
        assert_eq!(tokens(&shown), ["t1", "t2", "t4"], "{shown:#}");
        fs::remove_dir_all(registry).unwrap();
    }
}
