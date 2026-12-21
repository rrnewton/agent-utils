//! How an agent's `agentctl chat` command finds the bridge that serves it (#707
//! chat-prompt-anatomy).
//!
//! A request prompt used to print `chat reply --bridge-state DIR --request KEY --reply-id ID`,
//! with the service's absolute executable path. Now a marker prompt prints only its short
//! `chat help` and thread commands, a command-only prompt the short `agentctl chat reply ID
//! --file FILE` where lookup works (#3055), and agentctl finds the bridge the way `git`
//! finds its repository:
//!
//! 1. `--bridge-state DIR`, or `--bridge NAME` for the registry's `bridges/NAME`, when given;
//! 2. else `AGENTCTL_CHAT_BRIDGE`, a state directory, when set;
//! 3. else every bridge registered for discovery: the registry's `bridges/<name>/` entries and the
//!    per-user index `$XDG_STATE_HOME/agentctl/chat-bridges/` (one JSON file per state directory,
//!    which `chat run` writes when it starts). Of those, the bridges whose `bridge.json` targets
//!    the calling agent are kept (the registered agent whose pinned harness is the caller's
//!    nearest ancestor, else `AGENTCTL_AGENT`), and with a reply ID only those that gave it.
//!
//! Exactly one bridge must remain. The index only says where to look: each state's own
//! `bridge.json` and its registry decide. Discovery proves its pool (#3049
//! chat-lookup-state-failures): absence is empty, but damaged, unreadable, conflicting or
//! crowded-out evidence is named unchecked, never as empty, and a lookup refuses rather than
//! prove uniqueness from a partial pool. A reply ID outranks liveness, which only narrows
//! several bridges that fit.

use std::collections::VecDeque;
use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::io::{self, Read as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::chat_runtime::BridgeState;

/// The registry's directory of bridges, one subdirectory (or link to a state directory) each;
/// no agent may take its name.
pub const BRIDGES: &str = agent_queue::registry::BRIDGES;
/// The environment variable naming one bridge state directory for every `chat` command.
pub const BRIDGE_VARIABLE: &str = "AGENTCTL_CHAT_BRIDGE";
/// The environment variable naming the index directory in place of the default; `off` turns
/// registration and index lookup off.
pub const INDEX_VARIABLE: &str = "AGENTCTL_CHAT_BRIDGE_INDEX";
/// The schema of an index entry.
pub const INDEX_SCHEMA: &str = "agentctl-chat-bridge-index/v1";
/// Index `.json` entries read at most, so a flooded directory cannot stall a command. Names
/// are enumerated and sorted first, so a flood past this is a deterministic proved part and a
/// named truncation, never an exact pool; other names (a writer's temporary files) are noise.
const MAX_INDEX_ENTRIES: usize = 256;
/// `bridges/` entries inspected at most, sorted first like the index. Every entry is evidence,
/// a `README` included: no name policy may hide a state a direct `--bridge-state` can name.
const MAX_BRIDGE_ENTRIES: usize = 256;
/// Largest index entry read, in bytes.
const MAX_INDEX_ENTRY_BYTES: u64 = 16 * 1_024;

/// This user's effective uid, which every private index, lock and link here must belong to.
fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// What one path is, for equality: a present path is its (device, inode), so bind-mount, link
/// and hard-link spellings of one directory or file are one thing; an absent path is its
/// longest present ancestor's identity and the rest below it, after links are resolved
/// lexically, so two dangling links to one gone state are one thing too (#3049).
#[derive(Clone, Debug, Eq, PartialEq)]
enum PathKey {
    Present(u64, u64),
    Absent(Option<(u64, u64)>, PathBuf),
}

fn path_key(path: &Path) -> PathKey {
    if let Ok(metadata) = fs::metadata(path) {
        return PathKey::Present(metadata.dev(), metadata.ino());
    }
    let resolved = resolved_lexical(path);
    if let Ok(metadata) = fs::metadata(&resolved) {
        return PathKey::Present(metadata.dev(), metadata.ino());
    }
    for ancestor in resolved.ancestors().skip(1) {
        if let Ok(metadata) = fs::metadata(ancestor) {
            let rest = resolved
                .strip_prefix(ancestor)
                .unwrap_or(&resolved)
                .to_path_buf();
            return PathKey::Absent(Some((metadata.dev(), metadata.ino())), rest);
        }
    }
    PathKey::Absent(None, resolved)
}

/// `path` absolute, with the links that stand resolved component by component and `.` and `..`
/// folded, whether or not the end exists. Only identity reads this; nothing is opened by it.
pub(crate) fn resolved_lexical(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut pending: VecDeque<OsString> = VecDeque::new();
    let push = |pending: &mut VecDeque<OsString>, path: &Path, front: bool| {
        let mut words: Vec<OsString> = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir => words.push(OsString::from("/")),
                Component::ParentDir => words.push(OsString::from("..")),
                Component::Normal(word) => words.push(word.to_owned()),
                Component::CurDir | Component::Prefix(_) => {}
            }
        }
        if front {
            for word in words.into_iter().rev() {
                pending.push_front(word);
            }
        } else {
            pending.extend(words);
        }
    };
    push(&mut pending, &absolute, false);
    let mut resolved = PathBuf::new();
    let mut expansions = 0;
    while let Some(word) = pending.pop_front() {
        if word == "/" {
            resolved = PathBuf::from("/");
        } else if word == ".." {
            resolved.pop();
        } else {
            let candidate = resolved.join(&word);
            let link = (expansions < 40)
                .then(|| fs::symlink_metadata(&candidate).ok())
                .flatten()
                .filter(|metadata| metadata.file_type().is_symlink())
                .and_then(|_| fs::read_link(&candidate).ok());
            match link {
                Some(target) => {
                    expansions += 1;
                    push(&mut pending, &target, true);
                }
                None => resolved = candidate,
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        resolved
    }
}

/// One index entry: where a bridge's state is, and the registry its service runs with.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// [`INDEX_SCHEMA`].
    pub schema: String,
    /// The bridge's state directory, canonical.
    pub state: PathBuf,
    /// The registry its `chat run` runs with, canonical when it exists.
    pub registry: PathBuf,
    /// When `chat run` last wrote the entry, in Unix milliseconds.
    pub updated_at_millis: u64,
}

/// The index directory: `AGENTCTL_CHAT_BRIDGE_INDEX`, else `$XDG_STATE_HOME/agentctl/chat-bridges`,
/// else `$HOME/.local/state/agentctl/chat-bridges`; `None` when it is turned off or no home is
/// known.
#[must_use]
pub fn index_directory() -> Option<PathBuf> {
    index_directory_from(
        std::env::var_os(INDEX_VARIABLE),
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
    )
}

/// [`index_directory`] from the three variables, so tests need not move the process
/// environment. A derived index needs an absolute base: the XDG specification says a
/// relative `XDG_STATE_HOME` is to be ignored, and an empty or relative `HOME` is no
/// home; a relative index is a different index per working directory (#3049).
fn index_directory_from(
    index: Option<OsString>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(value) = index {
        if value == "off" || value.is_empty() {
            return None;
        }
        return Some(PathBuf::from(value));
    }
    let state = xdg
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|value| Path::new(value).is_absolute())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("agentctl").join("chat-bridges"))
}

fn entry_name(state: &Path) -> String {
    let digest = Sha256::digest(state.as_os_str().as_encoded_bytes());
    let hex = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{hex}.json")
}

/// Whose unchecked evidence one item is: every registry's, when no proved entry can
/// attribute it (a corrupt index entry, a truncation), or the registries its proved
/// claims name.
#[derive(Clone, Debug)]
enum Attribution {
    Any,
    Registries(Vec<PathBuf>),
}

impl Attribution {
    fn covers(&self, registry: &Path) -> bool {
        match self {
            Self::Any => true,
            Self::Registries(paths) => paths.iter().any(|path| same_registry(path, registry)),
        }
    }
}

/// One piece of discovery evidence that could not be checked, with why. `gone` is a state
/// proved absent: a rename still names it, but it cannot serve a lookup, so it alone does
/// not make a pool partial.
#[derive(Clone, Debug)]
pub(crate) struct Unchecked {
    pub(crate) path: PathBuf,
    attribution: Attribution,
    pub(crate) reason: String,
    pub(crate) gone: bool,
    /// Closed code for the watcher (#3059); `reason` words stay internal.
    pub(crate) code: &'static str,
    pub(crate) entry_name: Option<String>,
    pub(crate) source: Option<&'static str>,
    pub(crate) deregistration_stage: Option<String>,
    pub(crate) destination: Option<PathBuf>,
    /// A valid journal's old bridge id (#3085), never the
    /// recomputed id of the archive destination. It names the old
    /// place for an opt-out; it is not the episode identity.
    pub(crate) journal_bridge_id: Option<String>,
    /// A valid journal's deregistration id: the identity after
    /// the journal stands, so the archive and a new bridge at the
    /// old place never share a watcher episode.
    pub(crate) deregistration_id: Option<String>,
}

impl Unchecked {
    fn any(path: PathBuf, reason: String) -> Self {
        Self::coded(path, reason, "index_entry_unreadable")
    }

    fn coded(path: PathBuf, reason: String, code: &'static str) -> Self {
        Self {
            path,
            attribution: Attribution::Any,
            reason,
            gone: false,
            code,
            entry_name: None,
            source: None,
            deregistration_stage: None,
            destination: None,
            journal_bridge_id: None,
            deregistration_id: None,
        }
    }

    fn describe(&self) -> String {
        format!("{} ({})", self.path.display(), self.reason)
    }
}

/// One proved claim that the state at `state` serves `registry`: a `bridges/` entry or a
/// proved index entry.
#[derive(Clone, Debug)]
pub(crate) struct Claim {
    pub(crate) state: PathBuf,
    pub(crate) registry: PathBuf,
    pub(crate) source: &'static str,
    pub(crate) entry_name: Option<String>,
    /// The `bridges/` entry or index file itself (#3085).
    pub(crate) claim_path: PathBuf,
    /// Its `lstat` device and inode, where it stood to be read.
    pub(crate) identity: Option<(u64, u64)>,
    pub(crate) link_target: Option<PathBuf>,
    pub(crate) index_bytes_sha256: Option<String>,
}

/// One physical state group of a discovery scan, with every claim
/// discovery proved and the outcome it judged (#3085).
#[derive(Clone, Debug)]
pub(crate) struct DiscoveryGroup {
    pub(crate) claims: Vec<Claim>,
    pub(crate) registries: Vec<PathBuf>,
    pub(crate) canonical: Option<PathBuf>,
    pub(crate) gone: bool,
    pub(crate) candidate: Option<Candidate>,
    pub(crate) unchecked: Option<Unchecked>,
}

/// Discovery with its groups kept, for deregister.
#[derive(Clone, Debug)]
pub(crate) struct DiscoveryScan {
    pub(crate) groups: Vec<DiscoveryGroup>,
    pub(crate) unchecked: Vec<Unchecked>,
    pub(crate) index: Option<PathBuf>,
}

/// The names in one evidence directory, sorted, with what could not be listed named.
/// Absence is empty; a link, a file, a dangling link or an unreadable listing is one
/// unchecked directory, and an entry the listing itself cannot read is named too.
/// `private` also requires this user's own directory with no group or other access, the
/// shape the writer makes; `bridges/` keeps only the real-directory rule, because each
/// state inside it proves its own privacy.
fn listed_names(
    directory: &Path,
    private: bool,
    attribution: &Attribution,
    unchecked: &mut Vec<Unchecked>,
) -> Option<Vec<OsString>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(error) => {
            unchecked.push(Unchecked {
                path: directory.to_path_buf(),
                attribution: attribution.clone(),
                reason: format!("cannot inspect it: {error}"),
                gone: false,
                code: if private {
                    "index_unreadable"
                } else {
                    "bridges_unreadable"
                },
                entry_name: None,
                source: None,
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            });
            return None;
        }
    };
    if !metadata.file_type().is_dir()
        || (private && (metadata.uid() != euid() || metadata.mode() & 0o077 != 0))
    {
        unchecked.push(Unchecked {
            path: directory.to_path_buf(),
            attribution: attribution.clone(),
            reason: if private {
                "not a private real directory of this user; a link is never followed".to_owned()
            } else {
                "not a real directory; a link is never followed".to_owned()
            },
            gone: false,
            code: if private {
                "index_unreadable"
            } else {
                "bridges_unreadable"
            },
            entry_name: None,
            source: None,
            deregistration_stage: None,
            destination: None,
            journal_bridge_id: None,
            deregistration_id: None,
        });
        return None;
    }
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) => {
            unchecked.push(Unchecked {
                path: directory.to_path_buf(),
                attribution: attribution.clone(),
                reason: format!("cannot list it: {error}"),
                gone: false,
                code: if private {
                    "index_unreadable"
                } else {
                    "bridges_unreadable"
                },
                entry_name: None,
                source: None,
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            });
            return None;
        }
    };
    let mut names = Vec::new();
    for entry in listing {
        match entry {
            Ok(entry) => names.push(entry.file_name()),
            Err(error) => unchecked.push(Unchecked {
                path: directory.to_path_buf(),
                attribution: attribution.clone(),
                reason: format!("cannot read an entry of it: {error}"),
                gone: false,
                code: if private {
                    "index_unreadable"
                } else {
                    "bridges_unreadable"
                },
                entry_name: None,
                source: None,
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            }),
        }
    }
    names.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    Some(names)
}

/// Record in the index that the bridge whose state is `state` runs with `registry`, and remove
/// proved entries whose state is proved gone. Both paths are made absolute and canonical
/// first, the state must inspect as a bridge, and the entry is read back through discovery:
/// prompts may print the short commands only when a lookup will really use this entry, so a
/// corrupt, conflicting, crowded-out or otherwise unchecked pool is an error here, with the
/// entry left written for when the pool is repaired (#3049).
///
/// # Errors
///
/// The index is turned off, the state is not a bridge, its directory or entry cannot be
/// written, or discovery cannot prove the entry.
pub fn register(state: &Path, registry: &Path) -> io::Result<PathBuf> {
    let directory = index_directory().ok_or_else(|| {
        io::Error::other(format!("the bridge index is turned off ({INDEX_VARIABLE})"))
    })?;
    register_in(&directory, state, registry)
}

/// [`register`] in the index directory `directory`.
fn register_in(directory: &Path, state: &Path, registry: &Path) -> io::Result<PathBuf> {
    let state = fs::canonicalize(state)?;
    // The shared gate for the whole registration, not a point
    // check: a deregistration cannot journal or rename the state
    // between the fence and the index entry naming it. A caller
    // already holding the gate takes a second shared descriptor.
    let _gate = crate::chat_runtime::deregister::begin_mutation_at(&state)
        .map_err(|error| io::Error::other(error.to_string()))?;
    BridgeState::inspect(&state).map_err(|error| {
        io::Error::other(format!(
            "{} is not a bridge state directory: {error}",
            state.display()
        ))
    })?;
    if fs::metadata(registry).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(io::Error::other(format!(
            "the registry {} is not a directory",
            registry.display()
        )));
    }
    let registry = fs::canonicalize(registry).or_else(|_| std::path::absolute(registry))?;
    if let Some(parent) = directory.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    // The index must be this user's own private directory, not a link to another.
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.uid() != euid() || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "the bridge index {} is not a private directory of this user (mode 0700)",
            directory.display()
        )));
    }
    prune(directory);
    let entry = IndexEntry {
        schema: INDEX_SCHEMA.to_owned(),
        state: state.clone(),
        registry: registry.clone(),
        updated_at_millis: crate::chat_runtime::unix_millis(),
    };
    let path = directory.join(entry_name(&state));
    // One temporary per attempt in this process, never a PID-only name threads of one
    // process collide on, and never another writer's file removed to reuse its name.
    static ATTEMPTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (temporary, mut file) = loop {
        let attempt = ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = directory.join(format!(
            ".{}.{}.{attempt}.tmp",
            entry_name(&state),
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let written = (|| -> io::Result<()> {
        serde_json::to_writer_pretty(&mut file, &entry).map_err(io::Error::other)?;
        io::Write::write_all(&mut file, b"\n")?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&temporary, &path)) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    sync_directory(directory)?;
    // Read it back as a lookup will: this entry proved, this state one candidate serving
    // this registry, and nothing unchecked that could make the pool partial. A proved-gone
    // state a `bridges/` link names is the one unchecked item that cannot serve anyone.
    // Bounded second looks while a concurrent registration can explain a torn read; what
    // still stands after them is the answer.
    let look = || {
        let mut unchecked = Vec::new();
        let entries = index_entries_in(directory, &mut unchecked);
        let recorded = entries.iter().any(|(found, found_entry)| {
            *found == path
                && path_key(&found_entry.state) == path_key(&state)
                && same_registry(&found_entry.registry, &registry)
        });
        let (found, pool_unchecked) = discovery_with_index(&registry, Some(directory));
        let partial: Vec<String> = pool_unchecked
            .iter()
            .filter(|item| !item.gone)
            .map(Unchecked::describe)
            .collect();
        let usable = found.iter().any(|candidate| {
            path_key(&candidate.state) == path_key(&state)
                && same_registry(&candidate.registry, &registry)
        });
        (recorded, usable, partial)
    };
    let (mut recorded, mut usable, mut partial) = look();
    for _ in 0..5 {
        if recorded && usable && partial.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        (recorded, usable, partial) = look();
    }
    if !recorded || !usable || !partial.is_empty() {
        return Err(io::Error::other(format!(
            "the bridge index entry {} was written, but discovery cannot prove it{}; \
             short chat commands would refuse, so explicit commands stand until it is repaired",
            path.display(),
            if partial.is_empty() {
                String::new()
            } else {
                format!(": unchecked {}", partial.join("; "))
            }
        )));
    }
    Ok(path)
}

/// Make a directory's entries durable, without following a link at its path.
pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(directory)?
        .sync_all()
}

/// The registry the index records for the bridge whose state directory is `state`, if any
/// (#791 chat-health-wrong-registry).
#[must_use]
pub fn registry_for_state(state: &Path) -> Option<PathBuf> {
    let directory = index_directory()?;
    registry_for_state_in(&directory, state)
}

/// [`registry_for_state`] in the index directory `directory`: the one registry every proved
/// entry for this physical state names. A conflict, or index evidence no entry can be
/// attributed from, is unknown, never first in filename order (#3049).
fn registry_for_state_in(directory: &Path, state: &Path) -> Option<PathBuf> {
    let mut unchecked = Vec::new();
    let entries = index_entries_in(directory, &mut unchecked);
    if !unchecked.is_empty() {
        return None;
    }
    let key = path_key(state);
    let mut registry: Option<PathBuf> = None;
    for (_, entry) in entries {
        if path_key(&entry.state) != key {
            continue;
        }
        match &registry {
            None => registry = Some(entry.registry),
            Some(known) if same_registry(known, &entry.registry) => {}
            Some(_) => return None,
        }
    }
    registry
}

/// Remove proved index entries whose state is proved gone: no file at its path at all. A
/// state whose `bridge.json` is momentarily absent or a pipe, a dangling link, and every
/// unproved or crowded-out entry stand for a reader to name (#3049).
fn prune(directory: &Path) {
    let mut unchecked = Vec::new();
    for (path, entry) in index_entries_in(directory, &mut unchecked) {
        if fs::symlink_metadata(&entry.state)
            .err()
            .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// The proved entries of one index, with every other `.json` name, a damaged directory and
/// a truncation past [`MAX_INDEX_ENTRIES`] in `unchecked`, attributed to every registry:
/// no corrupt entry can be assigned to nobody. Neither the hash filename nor a fresh time
/// is required, because neither is documented and a copy would break.
fn index_entries_in(
    directory: &Path,
    unchecked: &mut Vec<Unchecked>,
) -> Vec<(PathBuf, IndexEntry)> {
    index_facts_in(directory, unchecked)
        .into_iter()
        .map(|(path, entry, _, _)| (path, entry))
        .collect()
}

/// [`index_entries_in`] with each file's identity and bytes hash
/// from the same open (#3085).
fn index_facts_in(
    directory: &Path,
    unchecked: &mut Vec<Unchecked>,
) -> Vec<(PathBuf, IndexEntry, (u64, u64), String)> {
    let Some(names) = listed_names(directory, true, &Attribution::Any, unchecked) else {
        return Vec::new();
    };
    let names: Vec<OsString> = names
        .into_iter()
        .filter(|name| name.as_bytes().ends_with(b".json"))
        .collect();
    if names.len() > MAX_INDEX_ENTRIES {
        unchecked.push(Unchecked::coded(
            directory.to_path_buf(),
            format!(
                "{} index entries, over the {MAX_INDEX_ENTRIES} read; the rest are not checked",
                names.len()
            ),
            "crowded_index",
        ));
    }
    let mut entries = Vec::new();
    for name in names.into_iter().take(MAX_INDEX_ENTRIES) {
        let path = directory.join(&name);
        match read_index_entry_fact(&path) {
            Ok((entry, identity, hash)) => entries.push((path, entry, identity, hash)),
            Err(reason) => unchecked.push(Unchecked::any(path, reason)),
        }
    }
    entries
}

/// One index entry in the shape [`register`] writes: this user's private regular file, no
/// link followed and no pipe waited on, the whole file at most the bound and unchanged in
/// length while read, strict JSON with no duplicate key at any depth, this schema, absolute
/// paths with no NUL, and a `u64` time. The other edition reads the same contract, so an
/// unknown field a newer build added stands in both and damaged JSON is unchecked in both.
fn read_index_entry(path: &Path) -> Result<IndexEntry, String> {
    read_index_entry_fact(path).map(|(entry, _, _)| entry)
}

fn read_index_entry_fact(path: &Path) -> Result<(IndexEntry, (u64, u64), String), String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("cannot open it: {error}"))?;
    let before = file
        .metadata()
        .map_err(|error| format!("cannot inspect it: {error}"))?;
    if !before.is_file() || before.uid() != euid() || before.mode() & 0o077 != 0 {
        return Err("not a private regular file of this user".to_owned());
    }
    if before.len() > MAX_INDEX_ENTRY_BYTES {
        return Err(format!(
            "{} bytes, over the {MAX_INDEX_ENTRY_BYTES}-byte entry bound",
            before.len()
        ));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_INDEX_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read it: {error}"))?;
    let after = file
        .metadata()
        .map_err(|error| format!("cannot inspect it again: {error}"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != before.len()
        || after.len() != before.len()
        || (after.dev(), after.ino()) != (before.dev(), before.ino())
    {
        return Err("it changed length while it was read".to_owned());
    }
    // The strict reader, never a plain derive: serde alone refuses a
    // duplicate known field but ignores a duplicate unknown one.
    let entry: IndexEntry = chat_subscription_plugin::decode_strict_json(&bytes)
        .map_err(|error| format!("not one bridge index entry: {}", error.detail()))?;
    if entry.schema != INDEX_SCHEMA {
        return Err(format!("schema {:?}, not {INDEX_SCHEMA}", entry.schema));
    }
    for (label, value) in [("state", &entry.state), ("registry", &entry.registry)] {
        if !value.is_absolute() || value.as_os_str().as_bytes().contains(&0) {
            return Err(format!("its {label} is not an absolute path"));
        }
    }
    Ok((
        entry,
        (before.dev(), before.ino()),
        format!("{:x}", Sha256::digest(&bytes)),
    ))
}

/// The environment variable naming the registry when `--registry` is not given. It outranks
/// ancestor discovery but never an explicit `--registry`; the wrkslots liveness probe already
/// reads the same variable, so one setting steers every reader of a registry.
pub const REGISTRY_VARIABLE: &str = "AGENTCTL_REGISTRY";

/// The registry a `chat` command uses: `given` when it exists; otherwise, when it is the relative
/// default `.agentctl`, the nearest `.agentctl` directory in the working directory's ancestors,
/// as `git` finds `.git`; otherwise `given`.
#[must_use]
pub fn find_registry(given: &Path) -> PathBuf {
    let Ok(start) = std::env::current_dir() else {
        return given.to_path_buf();
    };
    find_registry_from(
        &start,
        given,
        home_from(std::env::var_os("HOME")).as_deref(),
    )
}

/// The user's home directory, when `HOME` names one. The ancestor walk stops before it:
/// `~/.agentctl` is the plugin home (the `AGENTCTL_HOME` default), never a project registry,
/// so a command anywhere under home must not silently join it (#1169).
fn home_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|home| !home.is_empty()).map(PathBuf::from)
}

/// [`find_registry`] from an explicit start directory, so tests need not move the process.
/// The walk is lexical — `ancestors` never consults mounts or the Git worktree a directory
/// belongs to — so it crosses the bind mount and worktree boundaries of a wrkslots slot and
/// reaches the harness registry above it (#1169 slot-registry-discovery). A Git-root lookup
/// could not: a slot is its own worktree, so its toplevel is the slot itself. The walk stops
/// before `home` (see [`home_from`]), comparing physical identity so a trailing slash, a
/// symlink or a bind-mount spelling of `HOME` still stops it, and a nearer `.agentctl` link
/// to the home plugin home never joins it; with no home to stop at it checks only `start`
/// itself rather than walking to the filesystem root and picking up a stray `/.agentctl`.
/// The resolver is infallible and pervasive, so its damaged shapes are deliberate (#3049):
/// a nearer `.agentctl` that is a file or cannot be inspected does not stop the walk, a
/// sealed `.agentctl` directory is the registry and its commands name the refusal, and the
/// bare spelling `.agentctl` is the unset default however it was given — `./.agentctl`
/// names this directory's own.
#[must_use]
pub fn find_registry_from(start: &Path, given: &Path, home: Option<&Path>) -> PathBuf {
    if given != Path::new(".agentctl") {
        return given.to_path_buf();
    }
    let stop = home.map(path_key);
    let plugin = home.map(|home| path_key(&home.join(".agentctl")));
    for (depth, directory) in start.ancestors().enumerate() {
        match &stop {
            Some(home) if path_key(directory) == *home => break,
            Some(_) => {}
            None if depth > 0 => break,
            None => {}
        }
        let candidate = directory.join(".agentctl");
        if candidate.is_dir() && plugin.as_ref() != Some(&path_key(&candidate)) {
            return candidate;
        }
    }
    given.to_path_buf()
}

/// The registry every command uses, with one precedence: an explicit `--registry` other than
/// the bare unset spelling wins; then `AGENTCTL_REGISTRY` when set and nonempty; then, for
/// the unset default `.agentctl`, the nearest `.agentctl` in the working directory's
/// ancestors ([`find_registry_from`]); with no registry in any ancestor the default stands,
/// exactly as before discovery existed. A deleted working directory decides nothing: the
/// explicit and environment registries still answer, and the bare default stands (#3049).
#[must_use]
pub fn resolve_registry(given: &Path, environment: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let home = home_from(environment("HOME").map(std::ffi::OsString::from));
    resolve_registry_with_start(
        std::env::current_dir().ok().as_deref(),
        given,
        environment(REGISTRY_VARIABLE).as_deref(),
        home.as_deref(),
    )
}

/// [`resolve_registry`] with no working directory standing for a deleted one.
fn resolve_registry_with_start(
    start: Option<&Path>,
    given: &Path,
    environment: Option<&str>,
    home: Option<&Path>,
) -> PathBuf {
    match start {
        Some(start) => resolve_registry_from(start, given, environment, home),
        None if given != Path::new(".agentctl") => given.to_path_buf(),
        None => environment
            .filter(|value| !value.is_empty())
            .map_or_else(|| given.to_path_buf(), PathBuf::from),
    }
}

/// [`resolve_registry`] from an explicit start directory and environment value.
#[must_use]
pub fn resolve_registry_from(
    start: &Path,
    given: &Path,
    environment: Option<&str>,
    home: Option<&Path>,
) -> PathBuf {
    if given != Path::new(".agentctl") {
        return given.to_path_buf();
    }
    if let Some(value) = environment {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    find_registry_from(start, given, home)
}

/// A bridge that a lookup considered: its state directory, the registry it serves, where it was
/// found, and the agent its `bridge.json` targets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    /// The state directory, canonical.
    pub state: PathBuf,
    /// The registry whose agent the bridge targets.
    pub registry: PathBuf,
    /// Where it was found: `registry` or `index`.
    pub source: &'static str,
    /// The agent its `bridge.json` targets.
    pub agent: String,
    /// The registry `bridges/` entry name, when discovery proved one
    /// (#3059); never a basename or a target name.
    pub entry_name: Option<String>,
}

/// One discovery fact the watcher may publish (#3059
/// chat-bridge-down-alert): a closed code and scope, with the path
/// kept for internal use only. Reason words stay in this module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryEvidence {
    /// Closed code: `gone`, `conflict`, `crowded_bridges`,
    /// `crowded_index`, `bridges_unreadable`, `index_unreadable`,
    /// `index_entry_unreadable`, `state_unreadable`, or a journal
    /// code (`deregistered`, `deregistration_incomplete`,
    /// `deregistration_unreadable`) for a state the watcher rows as
    /// a bridge when it owns it.
    pub code: &'static str,
    /// `own`, `any`, or `conflict`.
    pub scope: &'static str,
    /// The evidence path. Internal: no watcher row carries it.
    pub path: PathBuf,
    /// Bridge id where one state is named. A valid journal keeps
    /// its old id, never the destination's recomputed one.
    pub bridge_id: Option<String>,
    /// Registry entry name, when proved.
    pub entry_name: Option<String>,
    /// `registry` or `index`, when a claim proved one.
    pub source: Option<&'static str>,
    /// Deregistration stage (#3085), for journal evidence.
    pub deregistration_stage: Option<String>,
    /// Archive destination (#3085), for journal evidence.
    pub destination: Option<PathBuf>,
    /// A valid journal's deregistration id (#3085).
    pub deregistration_id: Option<String>,
}

/// The path [`bridge_id`] hashes: canonical where the state
/// stands, and for a gone one its dangling links followed, then
/// the nearest ancestor that still stands canonicalised with the
/// rest kept, so a symlinked spelling of a removed bridge keeps
/// the id its episode was opened under. A link cycle and a path
/// with no standing ancestor keep their absolute spelling.
fn bridge_id_path(state: &Path) -> PathBuf {
    let mut path = state.to_path_buf();
    for _ in 0..8 {
        if let Ok(canonical) = fs::canonicalize(&path) {
            return canonical;
        }
        let Ok(target) = fs::read_link(&path) else {
            break;
        };
        path = if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or(Path::new("")).join(target)
        };
    }
    let absolute = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
    let mut ancestor = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(mut canonical) = fs::canonicalize(ancestor) {
            for name in rest.iter().rev() {
                canonical.push(name);
            }
            return canonical;
        }
        let (Some(parent), Some(name)) = (ancestor.parent(), ancestor.file_name()) else {
            return absolute;
        };
        rest.push(name.to_os_string());
        ancestor = parent;
    }
}

/// A bridge's stable id (#3059): the first 16 hex characters of the
/// SHA-256 of its canonical state path bytes, the index entry rule.
/// A gone state keeps that id under a symlinked spelling.
#[must_use]
pub fn bridge_id(state: &Path) -> String {
    let path = bridge_id_path(state);
    Sha256::digest(path.as_os_str().as_encoded_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Every proved bridge registered for discovery: the registry's `bridges/` entries, then the
/// index's, each physical state once. Display facts read these alone; a caller that must not
/// act on a partial pool reads the unchecked evidence beside them.
#[must_use]
pub fn candidates(registry: &Path) -> Vec<Candidate> {
    candidates_with_index(registry, index_directory().as_deref())
}

/// [`candidates`] with the index directory given, so tests need not move
/// the process environment.
fn candidates_with_index(registry: &Path, index: Option<&Path>) -> Vec<Candidate> {
    discovery_with_index(registry, index).0
}

/// Discovery with its unchecked evidence kept (#2818 agentctl-rename-binding-guard, #3049):
/// absence is empty, but a `bridges/` or index directory that is sealed, a file, a link or
/// past its cap, a corrupt, public, linked, pipe or oversize index entry, a state that is
/// gone or cannot be inspected, and one physical state claimed for two registries are all
/// named, never silently dropped or resolved by read order. Each physical state appears
/// once, found or unchecked.
fn discovery_with_index(registry: &Path, index: Option<&Path>) -> (Vec<Candidate>, Vec<Unchecked>) {
    let scan = scan_with_index(registry, index);
    let mut found = Vec::new();
    let mut unchecked = scan.unchecked;
    for group in scan.groups {
        if let Some(candidate) = group.candidate {
            found.push(candidate);
        }
        if let Some(item) = group.unchecked {
            unchecked.push(item);
        }
    }
    (found, unchecked)
}

/// The scan deregister reads (#3085), with the index resolved once.
pub(crate) fn discovery_scan(registry: &Path, index: Option<&Path>) -> DiscoveryScan {
    scan_with_index(registry, index)
}

fn scan_with_index(registry: &Path, index: Option<&Path>) -> DiscoveryScan {
    let mut claims: Vec<Claim> = Vec::new();
    let mut unchecked: Vec<Unchecked> = Vec::new();
    let bridges = registry.join(BRIDGES);
    let own = Attribution::Registries(vec![registry.to_path_buf()]);
    if let Some(names) = listed_names(&bridges, false, &own, &mut unchecked) {
        if names.len() > MAX_BRIDGE_ENTRIES {
            unchecked.push(Unchecked {
                path: bridges.clone(),
                attribution: own,
                reason: format!(
                    "{} bridges entries, over the {MAX_BRIDGE_ENTRIES} inspected; \
                     the rest are not checked",
                    names.len()
                ),
                gone: false,
                code: "crowded_bridges",
                entry_name: None,
                source: None,
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            });
        }
        for name in names.into_iter().take(MAX_BRIDGE_ENTRIES) {
            let state = bridges.join(&name);
            let metadata = fs::symlink_metadata(&state).ok();
            claims.push(Claim {
                entry_name: name.to_str().map(str::to_owned),
                claim_path: state.clone(),
                identity: metadata
                    .as_ref()
                    .map(|metadata| (metadata.dev(), metadata.ino())),
                link_target: metadata
                    .filter(|metadata| metadata.file_type().is_symlink())
                    .and_then(|_| fs::read_link(&state).ok()),
                index_bytes_sha256: None,
                state,
                registry: registry.to_path_buf(),
                source: "registry",
            });
        }
    }
    if let Some(directory) = index {
        for (path, entry, identity, hash) in index_facts_in(directory, &mut unchecked) {
            claims.push(Claim {
                state: entry.state,
                registry: entry.registry.clone(),
                source: "index",
                entry_name: None,
                claim_path: path,
                identity: Some(identity),
                link_target: None,
                index_bytes_sha256: Some(hash),
            });
        }
    }
    DiscoveryScan {
        groups: judge_claims(claims),
        unchecked,
        index: index.map(Path::to_path_buf),
    }
}

/// Group proved claims by physical state and judge each group: two registries is a named
/// conflict, a state proved absent is gone, and a state that cannot be inspected is
/// unchecked with the inspection's reason.
fn judge_claims(claims: Vec<Claim>) -> Vec<DiscoveryGroup> {
    let mut groups: Vec<(PathKey, Vec<Claim>)> = Vec::new();
    for claim in claims {
        let key = path_key(&claim.state);
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, group)) => group.push(claim),
            None => groups.push((key, vec![claim])),
        }
    }
    let mut judged = Vec::new();
    for (_, group) in groups {
        // A registry claim outranks an index claim (#3059): only it
        // proves an entry name.
        let first = group
            .iter()
            .find(|claim| claim.source == "registry")
            .unwrap_or(&group[0])
            .clone();
        let mut registries: Vec<PathBuf> = Vec::new();
        for claim in &group {
            if !registries
                .iter()
                .any(|known| same_registry(known, &claim.registry))
            {
                registries.push(claim.registry.clone());
            }
        }
        // Gone only when every spelling proves absence; a sealed ancestor proves nothing.
        let gone = group.iter().all(|claim| {
            fs::metadata(&claim.state)
                .err()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
        });
        let canonical = (!gone)
            .then(|| {
                group
                    .iter()
                    .find_map(|claim| fs::canonicalize(&claim.state).ok())
            })
            .flatten();
        let journal = canonical
            .as_deref()
            .map(crate::chat_runtime::deregister::deregistration);
        let attribution = Attribution::Registries(registries.clone());
        let mut candidate = None;
        let mut unchecked = None;
        if let Some((journal, code)) = journal
            .as_ref()
            .and_then(|journal| journal.code().map(|code| (journal, code)))
        {
            // Any journal makes the state no live candidate, and a
            // corrupt bridge.json cannot hide it (#3085).
            unchecked = Some(Unchecked {
                path: canonical.clone().unwrap_or_else(|| first.state.clone()),
                attribution,
                reason: format!("a deregistration journal stands ({code})"),
                gone: false,
                code,
                entry_name: first.entry_name.clone(),
                source: Some(first.source),
                deregistration_stage: journal.stage(),
                destination: journal.destination(),
                journal_bridge_id: match journal {
                    crate::chat_runtime::deregister::Deregistration::Valid(value) => {
                        value["plan"]["bridge_id"].as_str().map(str::to_owned)
                    }
                    _ => None,
                },
                deregistration_id: journal.deregistration_id(),
            });
        } else if registries.len() > 1 {
            unchecked = Some(Unchecked {
                path: first.state.clone(),
                reason: format!(
                    "claimed for {} registries ({}); no read order may choose one",
                    registries.len(),
                    registries
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                attribution,
                gone,
                code: "conflict",
                entry_name: first.entry_name.clone(),
                source: Some(first.source),
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            });
        } else if gone {
            unchecked = Some(Unchecked {
                path: first.state.clone(),
                attribution,
                reason: "the state is gone".to_owned(),
                gone: true,
                code: "gone",
                entry_name: first.entry_name.clone(),
                source: Some(first.source),
                deregistration_stage: None,
                destination: None,
                journal_bridge_id: None,
                deregistration_id: None,
            });
        } else {
            let place = canonical.clone().unwrap_or_else(|| first.state.clone());
            match BridgeState::inspect(&place) {
                Ok(bridge) => {
                    candidate = Some(Candidate {
                        state: place,
                        registry: first.registry.clone(),
                        source: first.source,
                        agent: bridge.config().agent_name.clone(),
                        entry_name: first.entry_name.clone(),
                    });
                }
                Err(error) => {
                    unchecked = Some(Unchecked {
                        path: first.state.clone(),
                        attribution,
                        reason: format!("cannot inspect the bridge: {error}"),
                        gone: false,
                        code: "state_unreadable",
                        entry_name: first.entry_name.clone(),
                        source: Some(first.source),
                        deregistration_stage: None,
                        destination: None,
                        journal_bridge_id: None,
                        deregistration_id: None,
                    });
                }
            }
        }
        judged.push(DiscoveryGroup {
            claims: group,
            registries,
            canonical,
            gone,
            candidate,
            unchecked,
        });
    }
    judged
}

/// Whether two registry paths name the same registry: physical identity,
/// so a symlinked or bind-mount spelling still matches, with the absent
/// rule of [`PathKey`] for a registry that does not stand.
pub(crate) fn same_registry(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

/// The discovered bridges that serve `registry`: [`candidates`] filtered
/// to those whose recorded registry is this one (physical identity).
/// Ordering facts read only these, so a bridge serving another registry
/// cannot mark a same-named local agent as lead or pin it with its
/// thread bindings (#2950 agentctl-tab-ordering-policy).
#[must_use]
pub fn candidates_for_registry(registry: &Path) -> Vec<Candidate> {
    serving_registry(candidates(registry), registry)
}

/// The bridges serving `registry`, with the evidence discovery could not
/// check for it (#2818 agentctl-rename-binding-guard, #3049): a damaged
/// `bridges/` or index, an unattributable index entry, a truncation, a
/// conflict naming this registry, or a state of this registry gone or
/// unreadable is unchecked, while another registry's proved bridge is not
/// this registry's to report. The public shape stays paths, each once;
/// a lookup refusal names the reasons from the same evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegistryDiscovery {
    /// Inspectable bridges serving the registry.
    pub candidates: Vec<Candidate>,
    /// Evidence of this registry not checked: a state, entry or directory.
    pub unchecked: Vec<PathBuf>,
    /// The same evidence with closed codes and scopes (#3059).
    pub evidence: Vec<DiscoveryEvidence>,
    /// Whether the per-user index was in scope at all.
    pub index_on: bool,
}

/// [`RegistryDiscovery`] for `registry`.
#[must_use]
pub fn discovery_for_registry(registry: &Path) -> RegistryDiscovery {
    discovery_for_registry_with_index(registry, index_directory().as_deref())
}

pub(crate) fn discovery_for_registry_with_index(
    registry: &Path,
    index: Option<&Path>,
) -> RegistryDiscovery {
    let (found, items) = discovery_with_index(registry, index);
    let mut unchecked: Vec<PathBuf> = Vec::new();
    let mut evidence = Vec::new();
    for item in items {
        if !item.attribution.covers(registry) {
            continue;
        }
        if !unchecked.contains(&item.path) {
            unchecked.push(item.path.clone());
        }
        let scope = match &item.attribution {
            Attribution::Any => "any",
            Attribution::Registries(paths) if paths.len() > 1 => "conflict",
            Attribution::Registries(_) => "own",
        };
        let row = DiscoveryEvidence {
            code: item.code,
            scope,
            bridge_id: matches!(
                item.code,
                "gone"
                    | "conflict"
                    | "state_unreadable"
                    | "deregistration_incomplete"
                    | "deregistered"
                    | "deregistration_unreadable"
            )
            .then(|| {
                item.journal_bridge_id
                    .clone()
                    .unwrap_or_else(|| bridge_id(&item.path))
            }),
            path: item.path,
            entry_name: item.entry_name,
            source: item.source,
            deregistration_stage: item.deregistration_stage,
            destination: item.destination,
            deregistration_id: item.deregistration_id,
        };
        if !evidence.contains(&row) {
            evidence.push(row);
        }
    }
    RegistryDiscovery {
        candidates: serving_registry(found, registry),
        unchecked,
        evidence,
        index_on: index.is_some(),
    }
}

/// The candidates in `found` that serve `registry`.
fn serving_registry(found: Vec<Candidate>, registry: &Path) -> Vec<Candidate> {
    found
        .into_iter()
        .filter(|candidate| same_registry(&candidate.registry, registry))
        .collect()
}

/// What a lookup settled on: the state directory and, when a reply ID was given, the key of the
/// request that gave it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resolved {
    /// The bridge's state directory.
    pub state: PathBuf,
    /// The key of the request that gave the reply ID, when one was given.
    pub request: Option<String>,
    /// The registry the bridge serves, as far as the lookup knows it.
    pub registry: Option<PathBuf>,
}

/// What a lookup was asked.
pub struct Query<'a> {
    /// `--bridge-state`.
    pub state: Option<&'a Path>,
    /// `--bridge NAME`.
    pub name: Option<&'a str>,
    /// The reply ID, when the command names one.
    pub reply_id: Option<&'a str>,
    /// `--registry`, before [`find_registry`].
    pub registry: &'a Path,
}

/// Find the bridge for `query`: see the module documentation. `caller` names the registered
/// agent whose pinned harness is the caller's nearest ancestor in a registry, `None` for
/// nobody there, or an error when that registry cannot be proved; `agent_variable` is
/// `AGENTCTL_AGENT`, which names the caller only in the working registry ([`find_registry`]),
/// and only when `caller` names nobody there, however well known the caller is elsewhere;
/// `environment` is `AGENTCTL_CHAT_BRIDGE`.
///
/// When the caller is known in any registry, only bridges that target it are considered; only
/// when it is known nowhere are all of them. Unchecked evidence that could target the caller
/// refuses the lookup rather than prove uniqueness from a partial pool, a proved-gone state
/// alone excepted. A reply ID is asked first, so a stopped bridge's request still answers
/// beside a running bridge; liveness, an exclusive runner lease, only narrows several
/// bridges that fit, and a request or alias record that cannot be read refuses naming it
/// (#3049 chat-lookup-state-failures).
///
/// # Errors
///
/// Discovery or a caller registry is incomplete, no bridge or more than one fits, a fitting
/// pool cannot be read, or the reply ID names no request of the bridge named.
pub fn resolve(
    query: &Query<'_>,
    environment: Option<PathBuf>,
    agent_variable: Option<&str>,
    caller: &dyn Fn(&Path) -> Result<Option<String>, String>,
) -> Result<Resolved, String> {
    resolve_with_index(
        query,
        environment,
        agent_variable,
        caller,
        index_directory().as_deref(),
    )
}

/// [`resolve`] with the index directory given, so tests need not move the environment.
fn resolve_with_index(
    query: &Query<'_>,
    environment: Option<PathBuf>,
    agent_variable: Option<&str>,
    caller: &dyn Fn(&Path) -> Result<Option<String>, String>,
    index: Option<&Path>,
) -> Result<Resolved, String> {
    let registry = find_registry(query.registry);
    if let Some(name) = query.name {
        if !is_bridge_name(name) {
            return Err(format!(
                "--bridge {name:?} must name an entry of {}: a lowercase letter or digit, then \
                 lowercase letters, digits or hyphens",
                registry.join(BRIDGES).display()
            ));
        }
    }
    let by_name = query.state.is_none() && query.name.is_some();
    let named = query
        .state
        .map(Path::to_path_buf)
        .or_else(|| {
            // A registry entry may be a link to a state directory kept elsewhere.
            query.name.map(|name| named_state(&registry, name))
        })
        .or(environment);
    if let Some(state) = named {
        let request = match query.reply_id {
            Some(reply_id) => Some(request_in(&state, reply_id)?.ok_or_else(|| {
                format!(
                    "bridge state {} gave no request the reply ID {reply_id:?}",
                    state.display()
                )
            })?),
            None => None,
        };
        return Ok(Resolved {
            registry: named_registry(&state, &registry, by_name, index),
            state,
            request,
        });
    }
    let (all, evidence) = discovery_with_index(&registry, index);
    // Who the caller is in the working registry, every candidate's, and every registry
    // unchecked evidence is attributed to, by physical identity. A registry that cannot
    // be proved refuses: nobody there is an answer, an unreadable registry is not.
    let mut asked: Vec<PathBuf> = vec![registry.clone()];
    asked.extend(all.iter().map(|candidate| candidate.registry.clone()));
    for item in evidence.iter().filter(|item| !item.gone) {
        if let Attribution::Registries(paths) = &item.attribution {
            asked.extend(paths.iter().cloned());
        }
    }
    let mut callers: Vec<(PathKey, Option<String>)> = Vec::new();
    for path in asked {
        let key = path_key(&path);
        if callers.iter().any(|(known, _)| *known == key) {
            continue;
        }
        let who = caller(&path).map_err(|error| {
            format!(
                "cannot tell who you are in registry {}: {error}; pass --bridge-state DIR \
                 to name the bridge",
                path.display()
            )
        })?;
        callers.push((key, who));
    }
    if let Some(name) = agent_variable {
        let working = path_key(&registry);
        if let Some((_, who)) = callers.iter_mut().find(|(key, _)| *key == working) {
            if who.is_none() {
                *who = Some(name.to_owned());
            }
        }
    }
    let caller_named = |path: &Path| {
        let key = path_key(path);
        callers
            .iter()
            .find(|(known, _)| *known == key)
            .and_then(|(_, who)| who.clone())
    };
    let caller_in = |candidate: &Candidate| caller_named(&candidate.registry);
    let known = callers.iter().any(|(_, who)| who.is_some());
    // Evidence that could target the caller: unattributable always; attributed when the
    // caller is known nowhere, or named in one of its registries. A proved bridge of a
    // registry the caller is nobody in could not have served them either.
    let partial: Vec<String> = evidence
        .iter()
        .filter(|item| !item.gone)
        .filter(|item| match &item.attribution {
            Attribution::Any => true,
            Attribution::Registries(paths) => {
                !known || paths.iter().any(|path| caller_named(path).is_some())
            }
        })
        .map(Unchecked::describe)
        .collect();
    if !partial.is_empty() {
        return Err(format!(
            "chat bridge discovery is incomplete, so no bridge can be proved the one \
             serving you: unchecked {}; repair it or pass --bridge-state DIR (the \
             --bridge-state of the bridge's `chat run`)",
            partial.join("; ")
        ));
    }
    if all.is_empty() {
        return Err(format!(
            "no chat bridge is registered for discovery: none under {} and none in the index {}; \
             pass --bridge-state DIR (the --bridge-state of the bridge's `chat run`)",
            registry.join(BRIDGES).display(),
            index.map_or_else(|| "(off)".to_owned(), |path| path.display().to_string()),
        ));
    }
    let targeted = all
        .iter()
        .filter(|candidate| caller_in(candidate).as_deref() == Some(candidate.agent.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let describe = |candidates: &[Candidate]| {
        candidates
            .iter()
            .map(|candidate| {
                format!(
                    "{} (agent {}, from the {})",
                    candidate.state.display(),
                    candidate.agent,
                    candidate.source
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    if known && targeted.is_empty() {
        let names = callers
            .iter()
            .filter_map(|(_, who)| who.clone())
            .collect::<std::collections::BTreeSet<_>>();
        return Err(format!(
            "no chat bridge targets you ({}); bridges considered: {}; pass --bridge-state DIR to \
             name one",
            names.into_iter().collect::<Vec<_>>().join(", "),
            describe(&all)
        ));
    }
    let pool = if known { targeted } else { all.clone() };
    // The reply ID first: a stopped bridge that gave it outranks every running one, and
    // a record that cannot be read is that bridge's error, never no such ID.
    let mut fitting = Vec::new();
    for candidate in &pool {
        let request = match query.reply_id {
            Some(reply_id) => match request_in(&candidate.state, reply_id) {
                Ok(Some(key)) => Some(key),
                Ok(None) => continue,
                Err(error) => {
                    return Err(format!(
                        "{error}; no other bridge can be proved the one that gave the \
                         reply ID {reply_id:?}, so repair it or pass --bridge-state DIR"
                    ));
                }
            },
            None => None,
        };
        fitting.push((candidate.clone(), request));
    }
    if fitting.len() > 1 {
        // Liveness only narrows several that fit, so a kept stopped state never takes a
        // command a running bridge serves, and never hides one only it gave an ID for.
        let mut live = Vec::new();
        for (candidate, request) in &fitting {
            let bridge = BridgeState::inspect(&candidate.state).map_err(|error| {
                format!(
                    "cannot read bridge state {}: {error}; pass --bridge-state DIR",
                    candidate.state.display()
                )
            })?;
            if bridge.runner_lease_held() {
                live.push((candidate.clone(), request.clone()));
            }
        }
        if !live.is_empty() {
            fitting = live;
        }
    }
    match fitting.len() {
        1 => {
            let (candidate, request) = fitting.remove(0);
            Ok(Resolved {
                state: candidate.state,
                request,
                registry: Some(candidate.registry),
            })
        }
        0 => Err(match query.reply_id {
            Some(reply_id) => format!(
                "no chat bridge {}gave the reply ID {reply_id:?}; bridges considered: {}",
                if known { "serving you " } else { "" },
                describe(&pool)
            ),
            None => "no chat bridge fits".to_owned(),
        }),
        _ => Err(format!(
            "{} chat bridges fit{}; pass --bridge NAME or --bridge-state DIR: {}",
            fitting.len(),
            if known {
                ""
            } else {
                " and agentctl cannot tell which agent you are"
            },
            describe(
                &fitting
                    .into_iter()
                    .map(|(candidate, _)| candidate)
                    .collect::<Vec<_>>()
            )
        )),
    }
}

/// The registry a named or environment state serves, as far as proved evidence knows it:
/// its placement under the working registry's `bridges/` (or `--bridge NAME`), the proved
/// index, or unknown when neither stands or they conflict. The working registry alone is
/// never a guess a `chat help` reply mode may be decided from (#3049).
fn named_registry(
    state: &Path,
    registry: &Path,
    by_name: bool,
    index: Option<&Path>,
) -> Option<PathBuf> {
    let placed = by_name
        || state
            .parent()
            .is_some_and(|parent| path_key(parent) == path_key(&registry.join(BRIDGES)));
    let recorded = index.and_then(|directory| registry_for_state_in(directory, state));
    match (placed, recorded) {
        (true, Some(recorded)) if same_registry(&recorded, registry) => {
            Some(registry.to_path_buf())
        }
        (true, Some(_)) => None,
        (true, None) => Some(registry.to_path_buf()),
        (false, recorded) => recorded,
    }
}

fn request_in(state: &Path, reply_id: &str) -> Result<Option<String>, String> {
    let bridge = BridgeState::inspect(state)
        .map_err(|error| format!("cannot read bridge state {}: {error}", state.display()))?;
    bridge
        .request_for_reply_id(reply_id)
        .map_err(|error| format!("cannot read bridge state {}: {error}", state.display()))
}

/// Whether the `agentctl` that this process's `PATH` finds first is this build: the same file, or
/// a program (such as a wrapper) whose `--version` output is this build's, when this build names
/// its commit. A request prompt prints plain `agentctl` only then, so an older build on `PATH`
/// never receives syntax it does not know.
#[must_use]
pub fn agentctl_on_path_is_this_build() -> bool {
    let Some(found) = on_path("agentctl") else {
        return false;
    };
    if std::env::current_exe().is_ok_and(|this| path_key(&found) == path_key(&this)) {
        return true;
    }
    if crate::build_info::SOURCE_COMMIT.is_none() {
        return false;
    }
    version_output(&found, Duration::from_secs(3)).is_some_and(|output| {
        output.trim_end() == format!("agentctl {}", crate::build_info::version_text()).trim_end()
    })
}

/// How long [`agentctl_on_path_is_this_build_cached`] trusts its last answer.
const PATH_CHECK_TTL: Duration = Duration::from_secs(60);

/// [`agentctl_on_path_is_this_build`], asked again once its last answer is older than a minute,
/// so a running bridge follows a `PATH` program that is replaced or rolled back.
#[must_use]
pub fn agentctl_on_path_is_this_build_cached() -> bool {
    static LAST: std::sync::Mutex<Option<(Instant, bool)>> = std::sync::Mutex::new(None);
    cached_path_answer(&LAST, PATH_CHECK_TTL, agentctl_on_path_is_this_build)
}

/// One cached `PATH` answer. No lock is held across the probe, so a slow
/// wrapper stalls only its own caller; the time stored is when the probe
/// started, never when it finished, so an older-started probe that ends
/// last can neither overwrite a later probe's answer nor look fresher
/// than the `PATH` it saw.
fn cached_path_answer(
    cache: &std::sync::Mutex<Option<(Instant, bool)>>,
    ttl: Duration,
    probe: impl FnOnce() -> bool,
) -> bool {
    let started = Instant::now();
    {
        let last = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, answer)) = *last {
            if at.elapsed() < ttl {
                return answer;
            }
        }
    }
    let answer = probe();
    let mut last = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, standing)) = *last {
        if at >= started {
            return standing;
        }
    }
    *last = Some((started, answer));
    answer
}

fn on_path(program: &str) -> Option<PathBuf> {
    on_path_in(program, &std::env::var_os("PATH")?)
}

/// The first absolute `PATH` program a shell would certainly run: a relative or empty
/// entry before it is read in the agent's working directory, which the bridge cannot
/// know, so it disqualifies plain spelling altogether. The candidate is a regular file
/// this user can execute, not any execute bit (#3049).
fn on_path_in(program: &str, path: &OsStr) -> Option<PathBuf> {
    for directory in std::env::split_paths(path) {
        if !directory.is_absolute() {
            return None;
        }
        let candidate = directory.join(program);
        if fs::metadata(&candidate).is_ok_and(|metadata| metadata.is_file())
            && executable(&candidate)
        {
            return Some(candidate);
        }
    }
    None
}

fn executable(path: &Path) -> bool {
    let Ok(word) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: word is one NUL-terminated path for the length of the call.
    unsafe { libc::access(word.as_ptr(), libc::X_OK) == 0 }
}

/// One `--version` probe inside one deadline, in its own process group: stdout is drained
/// while the child runs, bounded, so a wrapper that fills the pipe is answered rather than
/// blocked, a descendant holding stdout after the child exits cannot hang the read, and
/// the whole group is ended on every way out (#3049).
fn version_output(program: &Path, timeout: Duration) -> Option<String> {
    const BOUND: usize = 64 * 1_024;
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let group = i32::try_from(child.id()).unwrap_or(0);
    let end_group = |child: &mut std::process::Child| {
        if group > 0 {
            // SAFETY: the probe's own process group, made at spawn above.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        let _ = child.wait();
    };
    let Some(mut stdout) = child.stdout.take() else {
        end_group(&mut child);
        return None;
    };
    // SAFETY: F_GETFL and F_SETFL on the pipe this process owns.
    unsafe {
        let flags = libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let deadline = Instant::now() + timeout;
    let mut output: Vec<u8> = Vec::new();
    let mut status: Option<std::process::ExitStatus> = None;
    loop {
        let mut chunk = [0_u8; 8 * 1_024];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    output.extend_from_slice(&chunk[..read]);
                    if output.len() > BOUND {
                        end_group(&mut child);
                        return None;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    end_group(&mut child);
                    return None;
                }
            }
        }
        if let Some(status) = status {
            // One drain ran after the exit was seen, so the pipe holds all the child
            // wrote; anything a descendant writes later is not its version.
            end_group(&mut child);
            return status
                .success()
                .then(|| String::from_utf8(output).ok())
                .flatten();
        }
        match child.try_wait() {
            Ok(found) => status = found,
            Err(_) => {
                end_group(&mut child);
                return None;
            }
        }
        if status.is_some() {
            continue;
        }
        if Instant::now() >= deadline {
            end_group(&mut child);
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The page `agentctl chat help` prints without a request to describe: with no reply ID, or when
/// the bridge for one cannot be found (`problem` says why).
#[must_use]
pub fn generic_help(reply_id: Option<&str>, problem: Option<&str>) -> String {
    let mut page = String::new();
    if let (Some(reply_id), Some(problem)) = (reply_id, problem) {
        page.push_str(&format!(
            "agentctl could not find the bridge for reply ID {reply_id}: {problem}\n\n"
        ));
    }
    let id = reply_id.unwrap_or("ID");
    page.push_str(&format!(
        "Answering a chat request. A request prompt opens with a header line, `[from SENDER via \
PROVIDER CHANNEL · sent: TIME · reply: ...]`, then the message between its tag lines, \
`<chat_message>` and `</chat_message>`, then how to reply. ID below is the request's reply ID.\n\n\
The normal way to reply: print the reply as ordinary text between two marker lines, each alone \
on its line and outside code fences. The opening line is `<CHAT_REPLY_`, then the reply ID, then \
`>`; the closing line is `</CHAT_REPLY_`, then the reply ID, then `>`. The text between them \
reaches the chat and stays in your terminal; a reply written only in your thinking is not \
delivered. Use the same two lines for every reply (for a long \
ID ending in a number, add one to that number for each later reply), make no tool call between \
them, and give each reply new wording.\n\n\
A bound-thread or operator-forced command-only prompt gives only the command; follow it. \
Otherwise, when the marker lines cannot do the job (a reply before your turn ends, or one that \
did not reach the chat), write the reply to a file and run:\n  agentctl chat reply {id} --file FILE\n\
Send each reply one way only. If the command fails twice, print the reply between the lines at \
the end of your turn instead.\n\n\
What reached the chat:            agentctl chat sent {id}\n\
Earlier messages in the thread:   agentctl chat thread {id}\n\
This page for one request:        agentctl chat help {id}\n\
Chat commands:                    agentctl chat --help\n\
Bridge administration:            agentctl adv chat\n\n\
These find the bridge that serves you by caller lookup; when that fails, add --bridge-state DIR \
(and --request KEY to `chat reply`). The whole protocol: agentctl chat userguide\n"
    ));
    page
}

/// Whether `name` can name an entry of `REGISTRY/bridges`: a lowercase letter or digit, then up
/// to 63 lowercase letters, digits or hyphens.
#[must_use]
pub fn is_bridge_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// The state directory of the bridge `name`: `REGISTRY/bridges/NAME` of the registry
/// [`find_registry`] gives for `registry`, through a link that the current user owns.
#[must_use]
pub fn named_state(registry: &Path, name: &str) -> PathBuf {
    follow_own_link(&find_registry(registry).join(BRIDGES).join(name))
}

/// `path` with a link that the current user owns followed to the directory it names; any other
/// path as given, so the state's own checks refuse a link someone else planted.
#[must_use]
pub fn follow_own_link(path: &Path) -> PathBuf {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() && metadata.uid() == uid => {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// The schema of the report `agentctl chat migrate-state` prints.
pub const MIGRATE_SCHEMA: &str = "agentctl-chat-migrate-state/v1";

/// Move the bridge state directory `old` to `REGISTRY/bridges/NAME` and leave a link at `old`
/// pointing there (#707 chat-prompt-anatomy). `name` defaults to the agent the bridge targets.
/// Without `apply` it only reports the plan, creates nothing, and proves the same
/// `bridges/`, target, filesystem and stopped runner the move will; the link is absolute
/// and canonical, so a relative registry still leaves a working old path (#3049
/// chat-lookup-state-failures). Refused while a `chat run` holds the state (its runner lock,
/// which an applied move takes and holds through the index update), when the target exists,
/// or when the move would cross filesystems: a no-replace rename keeps every file, lock
/// inode and permission as it was. Returns the report and the exit status: 0 for a proved
/// plan or a move made (or already made, an inspected bridge under a valid name), 1 for a
/// refusal or a partial move, whose report says where the state stands.
#[must_use]
pub fn migrate_state(
    old: &Path,
    registry: &Path,
    name: Option<&str>,
    apply: bool,
) -> (serde_json::Value, i32) {
    migrate_state_with_index(old, registry, name, apply, index_directory().as_deref())
}

/// [`migrate_state`] with the index directory given; `None` is the index turned off.
fn migrate_state_with_index(
    old: &Path,
    registry: &Path,
    name: Option<&str>,
    apply: bool,
    index: Option<&Path>,
) -> (serde_json::Value, i32) {
    let registry = find_registry(registry);
    let refuse = |reason: String, target: Option<&Path>| {
        (
            serde_json::json!({
                "schema": MIGRATE_SCHEMA,
                "state": old,
                "target": target,
                "applied": false,
                "refused": reason,
            }),
            1,
        )
    };
    let already = |target: &Path| {
        (
            serde_json::json!({
                "schema": MIGRATE_SCHEMA,
                "state": old,
                "target": target,
                "applied": false,
                "already_migrated": true,
            }),
            0,
        )
    };
    let bridges = registry.join(BRIDGES);
    let old_metadata = match fs::symlink_metadata(old) {
        Ok(metadata) => metadata,
        Err(error) => return refuse(format!("cannot inspect {}: {error}", old.display()), None),
    };
    if let Ok(resolved) = fs::canonicalize(old) {
        if let Err(error) = crate::chat_runtime::deregister::check_deregistration_fence(&resolved) {
            return refuse(error.to_string(), None);
        }
    }
    if old_metadata.file_type().is_symlink() {
        let recorded = fs::read_link(old).unwrap_or_else(|_| old.to_path_buf());
        if old_metadata.uid() == euid() {
            if let Ok(resolved) = fs::canonicalize(old) {
                if resolved
                    .parent()
                    .is_some_and(|parent| path_key(parent) == path_key(&bridges))
                {
                    if let Err(reason) = proved_bridges(&bridges) {
                        return refuse(reason, Some(&resolved));
                    }
                    let standing =
                        resolved
                            .file_name()
                            .and_then(OsStr::to_str)
                            .filter(|standing| {
                                is_bridge_name(standing)
                                    && name.is_none_or(|wanted| wanted == *standing)
                            });
                    return match standing {
                        Some(_) => match BridgeState::inspect(&resolved) {
                            Ok(_) => already(&resolved),
                            Err(error) => refuse(
                                format!(
                                    "{} links into {} but {} is not a bridge state \
                                     directory: {error}",
                                    old.display(),
                                    bridges.display(),
                                    resolved.display()
                                ),
                                Some(&resolved),
                            ),
                        },
                        None => refuse(
                            format!(
                                "{} links to {}, which is not the valid bridge name asked for",
                                old.display(),
                                resolved.display()
                            ),
                            Some(&resolved),
                        ),
                    };
                }
            }
        }
        return refuse(
            format!(
                "{} is a link to {}, not a state directory to move",
                old.display(),
                recorded.display()
            ),
            None,
        );
    }
    let bridge = match BridgeState::inspect(old) {
        Ok(bridge) => bridge,
        Err(error) => {
            return refuse(
                format!("{} is not a bridge state directory: {error}", old.display()),
                None,
            )
        }
    };
    let name = name.map_or_else(|| bridge.config().agent_name.clone(), str::to_owned);
    if !is_bridge_name(&name) {
        return refuse(
            format!("{name:?} cannot name a bridge; pass --name with a lowercase letter or digit, then lowercase letters, digits or hyphens"),
            None,
        );
    }
    let target = bridges.join(&name);
    let registry_metadata = match fs::metadata(&registry) {
        Ok(metadata) if metadata.is_dir() => metadata,
        Ok(_) => {
            return refuse(
                format!("the registry {} is not a directory", registry.display()),
                Some(&target),
            )
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return refuse(
                format!(
                    "the registry {} does not exist; pass --registry",
                    registry.display()
                ),
                Some(&target),
            )
        }
        Err(error) => {
            return refuse(
                format!(
                    "cannot inspect the registry {}: {error}",
                    registry.display()
                ),
                Some(&target),
            )
        }
    };
    let bridges_metadata = match proved_bridges(&bridges) {
        Ok(metadata) => metadata,
        Err(reason) => return refuse(reason, Some(&target)),
    };
    // Absence alone is an absent target: a private bridges/ with no
    // search bit fails this lstat whether or not a target stands, so
    // every other error refuses the plan and the move alike.
    match fs::symlink_metadata(&target) {
        Ok(_) if path_key(&target) == path_key(old) => return already(&target),
        Ok(_) => {
            return refuse(
                format!("{} already exists", target.display()),
                Some(&target),
            )
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return refuse(
                format!(
                    "cannot inspect the target {}: {error}; a move needs an absent \
                     target it can prove",
                    target.display()
                ),
                Some(&target),
            )
        }
    }
    let destination_device = bridges_metadata
        .as_ref()
        .map_or_else(|| registry_metadata.dev(), fs::Metadata::dev);
    if destination_device != old_metadata.dev() {
        return refuse(
            format!(
                "{} and {} are on different filesystems; stop the bridge, copy the directory \
                 with its permissions (cp -a), check it with `agentctl chat status --bridge-state \
                 NEW`, and point the service at the copy",
                old.display(),
                bridges.display()
            ),
            Some(&target),
        );
    }
    // The link an applied move leaves, made now so the plan promises the same path: the
    // canonical registry, never a relative spelling read from the old state's directory.
    let canonical_target = match fs::canonicalize(&registry) {
        Ok(registry) => registry.join(BRIDGES).join(&name),
        Err(error) => {
            return refuse(
                format!(
                    "cannot resolve the registry {}: {error}",
                    registry.display()
                ),
                Some(&target),
            )
        }
    };
    // A dry run creates nothing: an absent runner lock is a stopped bridge, never a file
    // made to ask. An applied move takes the lease whether the lock stood or not.
    let lease = if !apply
        && fs::symlink_metadata(old.join(".run.lock"))
            .err()
            .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        None
    } else {
        match bridge.acquire_runner_lease() {
            Ok(lease) => Some(lease),
            Err(error) => {
                return refuse(
                    format!("stop the bridge's `chat run` first: {error}"),
                    Some(&target),
                )
            }
        }
    };
    let plan = serde_json::json!({
        "schema": MIGRATE_SCHEMA,
        "state": old,
        "target": target,
        "agent": bridge.config().agent_name,
        "applied": false,
        "steps": [
            format!("create {} (mode 0700) if it is missing", bridges.display()),
            format!("rename {} to {}", old.display(), target.display()),
            format!("link {} to {}", old.display(), canonical_target.display()),
            if index.is_some() {
                "record the new place in the per-user bridge index".to_owned()
            } else {
                "the per-user bridge index is off, so no entry is recorded".to_owned()
            },
        ],
        "next": "start the bridge again: a unit's --bridge-state OLD keeps working through the \
    link, or use --bridge NAME",
    });
    if !apply {
        drop(lease);
        return (plan, 0);
    }
    let _gate = match bridge.begin_mutation() {
        Ok(gate) => gate,
        Err(error) => return refuse(error.to_string(), Some(&target)),
    };
    let old_canonical = fs::canonicalize(old).ok();
    if bridges_metadata.is_none() {
        match fs::DirBuilder::new().mode(0o700).create(&bridges) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return refuse(
                    format!("the move failed and nothing moved: {error}"),
                    Some(&target),
                )
            }
        }
    }
    if let Err(reason) = proved_bridges(&bridges) {
        return refuse(reason, Some(&target));
    }
    // The inspected directory itself, still, at the rename.
    if !fs::symlink_metadata(old).is_ok_and(|metadata| {
        !metadata.file_type().is_symlink()
            && (metadata.dev(), metadata.ino()) == (old_metadata.dev(), old_metadata.ino())
    }) {
        return refuse(
            format!(
                "{} is no longer the bridge state directory inspected; nothing moved",
                old.display()
            ),
            Some(&target),
        );
    }
    if let Err(error) = rename_no_replace(old, &target) {
        return refuse(
            format!("the move failed and nothing moved: {error}"),
            Some(&target),
        );
    }
    let mut report = plan;
    report["applied"] = serde_json::json!(true);
    if let Err(link_error) = std::os::unix::fs::symlink(&canonical_target, old) {
        // Without the link, units naming the old path would not find the state: put it
        // back, or say exactly where it stands.
        return match rename_no_replace(&target, old) {
            Ok(()) => refuse(
                format!("the move failed and nothing moved: {link_error}"),
                Some(&target),
            ),
            Err(rollback) => {
                report["partial"] = serde_json::json!(format!(
                    "the state stands at {} with no link at {} ({link_error}), and putting \
                     it back failed too ({rollback}); point the service at the target or \
                     link the old path to it by hand",
                    target.display(),
                    old.display()
                ));
                (report, 1)
            }
        };
    }
    let parent = old
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    if let Err(error) = sync_directory(&bridges).and_then(|()| sync_directory(&parent)) {
        report["partial"] = serde_json::json!(format!(
            "the state stands at {} and the link at {} stands, but a directory could \
             not be made durable: {error}",
            target.display(),
            old.display()
        ));
        return (report, 1);
    }
    let mut code = 0;
    match index {
        Some(directory) => {
            // The entry `chat run` wrote names the old place; the new
            // one replaces it. The hash filename is no proof, though:
            // only a proved entry naming that exact old state goes, so
            // a copy for another state or corrupt evidence at the name
            // stands for registration's read-back to judge.
            if let Some(canonical) = &old_canonical {
                let old_entry = directory.join(entry_name(canonical));
                if read_index_entry(&old_entry).is_ok_and(|entry| entry.state == *canonical) {
                    let _ = fs::remove_file(&old_entry);
                }
            }
            report["index"] = match register_in(directory, &target, &registry) {
                Ok(entry) => serde_json::json!(entry),
                Err(error) => {
                    code = 1;
                    serde_json::json!(format!(
                        "not updated: {error}; the state stands at {} and the old link works",
                        target.display()
                    ))
                }
            };
        }
        None => {
            report["index"] = serde_json::json!("off: no per-user bridge index entry was recorded");
        }
    }
    drop(lease);
    (report, code)
}

/// `bridges/` proved for a move: absent, or this user's own private real directory. A link
/// elsewhere, a file and a public directory are refusals in a plan and a move alike.
fn proved_bridges(bridges: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(bridges) {
        Ok(metadata)
            if metadata.file_type().is_dir()
                && metadata.uid() == euid()
                && metadata.mode() & 0o077 == 0 =>
        {
            Ok(Some(metadata))
        }
        Ok(_) => Err(format!(
            "{} is not a private real directory of this user (mode 0700); a link is never \
             followed, so check what stands there and repair it by hand",
            bridges.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot inspect {}: {error}", bridges.display())),
    }
}

/// Rename without replacing anything at the target, so a directory created between the
/// plan and the move is a refusal, never silently replaced.
pub(crate) fn rename_no_replace(old: &Path, new: &Path) -> io::Result<()> {
    let old_word = CString::new(old.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("the old state path holds a NUL byte"))?;
    let new_word = CString::new(new.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("the target path holds a NUL byte"))?;
    // SAFETY: both words are NUL-terminated paths for the length of the call;
    // RENAME_NOREPLACE is 1, and AT_FDCWD reads both from the working directory.
    let answer = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            old_word.as_ptr(),
            libc::AT_FDCWD,
            new_word.as_ptr(),
            1_u32,
        )
    };
    if answer == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn scratch(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agentctl-lookup-3049-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn bridge(state: &Path, agent: &str) -> BridgeState {
        let mut config = crate::chat_runtime::tests::config();
        config.agent_name = agent.to_owned();
        BridgeState::initialize(state, config).unwrap()
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn private_index(index: &Path) {
        fs::create_dir_all(index).unwrap();
        chmod(index, 0o700);
    }

    fn put_entry(index: &Path, name: &str, state: &Path, registry: &Path) -> PathBuf {
        private_index(index);
        let path = index.join(name);
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "schema": INDEX_SCHEMA,
                "state": state,
                "registry": registry,
                "updated_at_millis": 1,
            }))
            .unwrap(),
        )
        .unwrap();
        chmod(&path, 0o600);
        path
    }

    fn put_raw(index: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        private_index(index);
        let path = index.join(name);
        fs::write(&path, bytes).unwrap();
        chmod(&path, 0o600);
        path
    }

    fn proved(index: &Path) -> Vec<(PathBuf, IndexEntry)> {
        let mut unchecked = Vec::new();
        let entries = index_entries_in(index, &mut unchecked);
        assert!(unchecked.is_empty(), "{unchecked:?}");
        entries
    }

    #[test]
    fn the_index_names_the_registry_a_bridge_state_runs_with() {
        // #791: `chat health` takes the bridge's registry from here when no service runs.
        let root = std::env::temp_dir().join(format!("agentctl-lookup-791-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let index = root.join("index");
        let state = root.join("state");
        bridge(&state, "coordinator");
        fs::create_dir_all(root.join("team/.agentctl")).unwrap();
        assert_eq!(registry_for_state_in(&index, &state), None);
        register_in(&index, &state, &root.join("team/.agentctl")).unwrap();
        assert_eq!(
            registry_for_state_in(&index, &state),
            Some(fs::canonicalize(root.join("team/.agentctl")).unwrap())
        );
        assert_eq!(registry_for_state_in(&index, &root.join("other")), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registering_writes_one_private_entry_per_state_and_prunes_gone_ones() {
        let root =
            std::env::temp_dir().join(format!("agentctl-chat-lookup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (index, state, gone) = (root.join("index"), root.join("state"), root.join("gone"));
        for directory in [&state, &gone] {
            bridge(directory, "coordinator");
        }
        let first = register_in(&index, &state, &root.join("registry")).expect("register");
        let again = register_in(&index, &state, &root.join("registry")).expect("register again");
        assert_eq!(first, again, "one entry per state directory");
        register_in(&index, &gone, &root.join("registry")).expect("register another");
        assert_eq!(proved(&index).len(), 2);
        let mode = fs::metadata(&index).expect("index").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let mode = fs::metadata(&first).expect("entry").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let (_, entry) = &proved(&index)
            .into_iter()
            .find(|(path, _)| *path == first)
            .expect("the entry");
        assert_eq!(entry.state, fs::canonicalize(&state).expect("canonical"));
        assert_eq!(entry.schema, INDEX_SCHEMA);
        // The next registration removes the entry of a state directory that is gone.
        fs::remove_dir_all(&gone).expect("remove a state");
        register_in(&index, &state, &root.join("registry")).expect("register once more");
        assert_eq!(proved(&index).len(), 1);
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn registry_discovery_walks_from_a_slot_to_the_harness_registry() {
        // #1169 slot-registry-discovery: a slot is a nested Git worktree (its own `.git`
        // file) bind-mounted under the harness root. The walk is lexical, so neither
        // boundary stops it; a Git-toplevel lookup would stop at the slot itself.
        let root =
            std::env::temp_dir().join(format!("agentctl-discovery-1169-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let harness = root.join("harness/.agentctl");
        let slot = root.join("harness/worktrees/slots/slot1");
        fs::create_dir_all(&harness).expect("harness registry");
        fs::create_dir_all(&slot).expect("slot");
        fs::write(slot.join(".git"), "gitdir: ../elsewhere\n").expect("worktree marker");
        let deep = slot.join("rs/agentctl/src");
        fs::create_dir_all(&deep).expect("deep directory");
        let default = Path::new(".agentctl");
        assert_eq!(
            resolve_registry_from(&slot, default, None, Some(&root)),
            harness
        );
        assert_eq!(
            resolve_registry_from(&deep, default, None, Some(&root)),
            harness
        );
        // The environment outranks discovery, and an explicit registry outranks both.
        let env_registry = root.join("elsewhere/.agentctl");
        assert_eq!(
            resolve_registry_from(&slot, default, Some(env_registry.to_str().unwrap()), None),
            env_registry
        );
        assert_eq!(
            resolve_registry_from(&slot, &env_registry, Some("/ignored"), None),
            env_registry
        );
        // An empty environment value is unset, so discovery still applies.
        assert_eq!(
            resolve_registry_from(&slot, default, Some(""), Some(&root)),
            harness
        );
        // No registry in any ancestor keeps the default `.agentctl` (a /tmp fixture).
        let bare = root.join("bare/sub");
        fs::create_dir_all(&bare).expect("bare directory");
        assert_eq!(
            resolve_registry_from(&bare, default, None, None),
            PathBuf::from(".agentctl")
        );
        // The walk stops before home: ~/.agentctl is the plugin home, never a project
        // registry, so a checkout under home keeps the default `.agentctl` — while a
        // harness below home is still found.
        let home = root.join("home");
        let repo = home.join("work/some-repo");
        let project = home.join("work/project");
        fs::create_dir_all(home.join(".agentctl")).expect("home registry");
        fs::create_dir_all(&repo).expect("repo");
        fs::create_dir_all(project.join(".agentctl")).expect("project registry");
        assert_eq!(
            resolve_registry_from(&repo, default, None, Some(&home)),
            PathBuf::from(".agentctl")
        );
        assert_eq!(
            resolve_registry_from(&project.join("sub"), default, None, Some(&home)),
            project.join(".agentctl")
        );
        // With no home to stop at, discovery checks only the start directory instead
        // of walking to the root: an ancestor registry is not picked up, while one
        // in the start directory itself is.
        let outer = root.join("outer/.agentctl");
        let inner = root.join("outer/inner");
        fs::create_dir_all(&outer).expect("outer registry");
        fs::create_dir_all(&inner).expect("inner directory");
        assert_eq!(
            resolve_registry_from(&inner, default, None, None),
            PathBuf::from(".agentctl")
        );
        fs::create_dir_all(inner.join(".agentctl")).expect("inner registry");
        assert_eq!(
            resolve_registry_from(&inner, default, None, None),
            inner.join(".agentctl")
        );
        // A home spelled with a trailing slash, or through a symlink, still stops
        // the walk: comparison is by canonical path.
        let slashed = PathBuf::from(format!("{}/", home.display()));
        assert_eq!(
            resolve_registry_from(&repo, default, None, Some(&slashed)),
            PathBuf::from(".agentctl")
        );
        let alias = root.join("home-alias");
        std::os::unix::fs::symlink(&home, &alias).expect("home symlink");
        assert_eq!(
            resolve_registry_from(&repo, default, None, Some(&alias)),
            PathBuf::from(".agentctl")
        );
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn only_bridges_serving_this_registry_count_for_ordering() {
        // #2950 agentctl-tab-ordering-policy: discovery finds bridges
        // serving other registries through the index, but ordering
        // facts read only this registry's bridges, so a foreign bridge
        // targeting a same-named agent cannot mark or pin the local
        // one. A symlinked spelling of this registry still counts.
        let root =
            std::env::temp_dir().join(format!("agentctl-lookup-serving-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let own = root.join("own/.agentctl");
        let other = root.join("other/.agentctl");
        let index = root.join("index");
        fs::create_dir_all(&own).unwrap();
        fs::create_dir_all(&other).unwrap();
        let mut config = crate::chat_runtime::tests::config();
        config.agent_name = "shared".to_owned();
        let own_state = own.join("bridges/slack");
        crate::chat_runtime::BridgeState::initialize(&own_state, config.clone()).unwrap();
        let other_state = root.join("other-state");
        crate::chat_runtime::BridgeState::initialize(&other_state, config).unwrap();
        register_in(&index, &other_state, &other).unwrap();
        let found = candidates_with_index(&own, Some(&index));
        assert_eq!(found.len(), 2, "discovery finds both bridges: {found:?}");
        let serving = serving_registry(found.clone(), &own);
        assert_eq!(serving.len(), 1, "only the own bridge serves: {serving:?}");
        assert_eq!(serving[0].state, fs::canonicalize(&own_state).unwrap());
        assert_eq!(serving[0].agent, "shared");
        assert_eq!(serving[0].entry_name.as_deref(), Some("slack"));
        assert_eq!(bridge_id(&own_state).len(), 16);
        // Canonical equality: a symlinked spelling of the registry is
        // the same registry.
        let alias = root.join("own-alias");
        std::os::unix::fs::symlink(&own, &alias).unwrap();
        assert!(same_registry(&alias, &own));
        assert!(!same_registry(&other, &own));
        assert_eq!(serving_registry(found, &alias).len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_gone_bridge_keeps_its_id_under_a_symlinked_spelling() {
        // #3059 chat-bridge-down-alert: an episode opened under the
        // canonical id must be the one a gone row ends, whether the
        // link is a parent or the entry itself.
        let root = scratch("bridge-id");
        let state = root.join("real/bridge");
        fs::create_dir_all(&state).unwrap();
        let id = bridge_id(&state);
        let parent = root.join("alias");
        std::os::unix::fs::symlink(root.join("real"), &parent).unwrap();
        let entry = root.join("entry");
        std::os::unix::fs::symlink("real/bridge", &entry).unwrap();
        assert_eq!(bridge_id(&parent.join("bridge")), id);
        assert_eq!(bridge_id(&entry), id);
        fs::remove_dir_all(&state).unwrap();
        assert_eq!(bridge_id(&parent.join("bridge")), id, "gone, linked parent");
        assert_eq!(bridge_id(&entry), id, "gone, dangling entry");
        assert_ne!(bridge_id(&root.join("real/other")), id);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skipped_bridges_of_this_registry_are_unchecked_never_dropped() {
        // #2818: a bridges/ entry and an index entry naming this
        // registry that discovery cannot inspect both stand unchecked;
        // another registry's skipped bridge is not this one's.
        let root =
            std::env::temp_dir().join(format!("agentctl-lookup-skipped-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let own = root.join("own/.agentctl");
        let other = root.join("other/.agentctl");
        let index = root.join("index");
        fs::create_dir_all(own.join("bridges/broken")).unwrap();
        fs::create_dir_all(&other).unwrap();
        for (label, state, registry) in [
            ("own.json", root.join("own-indexed"), &own),
            ("other.json", root.join("other-indexed"), &other),
        ] {
            fs::create_dir_all(&state).unwrap();
            fs::write(state.join("bridge.json"), "{}").unwrap();
            put_entry(&index, label, &state, registry);
        }
        let discovery = discovery_for_registry_with_index(&own, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        assert_eq!(discovery.unchecked.len(), 2, "{discovery:?}");
        assert!(discovery
            .unchecked
            .iter()
            .any(|path| path.ends_with("bridges/broken")));
        assert!(discovery
            .unchecked
            .iter()
            .any(|path| path.ends_with("own-indexed")));
        assert!(!discovery
            .unchecked
            .iter()
            .any(|path| path.ends_with("other-indexed")));
        // #3059: closed codes and scopes, reason words internal.
        assert!(discovery.index_on);
        assert!(discovery
            .evidence
            .iter()
            .all(|item| item.code == "state_unreadable" && item.scope == "own"));
        assert!(discovery
            .evidence
            .iter()
            .any(|item| item.entry_name.as_deref() == Some("broken")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bridge_name_is_one_entry_of_the_registrys_bridges() {
        for name in ["", ".", "..", "a/b", ".hidden"] {
            let query = Query {
                state: None,
                name: Some(name),
                reply_id: None,
                registry: Path::new("/nonexistent-registry"),
            };
            assert!(
                resolve(&query, None, None, &|_| Ok(None)).is_err(),
                "{name:?}"
            );
        }
    }

    fn case(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = scratch(label);
        let registry = root.join("registry");
        fs::create_dir_all(&registry).unwrap();
        (root.clone(), registry, root.join("index"))
    }

    #[test]
    fn damaged_discovery_evidence_is_unchecked_never_empty() {
        // #3049: every probed damaged shape names its path; absence alone is empty.
        let named = |registry: &Path, index: &Path, path: &Path| {
            let discovery = discovery_for_registry_with_index(registry, Some(index));
            assert!(
                discovery.unchecked.iter().any(|found| found == path),
                "{path:?} in {discovery:?}"
            );
            discovery
        };
        let (root, registry, index) = case("absent");
        assert_eq!(
            discovery_for_registry_with_index(&registry, Some(&index)),
            RegistryDiscovery {
                candidates: Vec::new(),
                unchecked: Vec::new(),
                evidence: Vec::new(),
                index_on: true
            }
        );
        let _ = fs::remove_dir_all(&root);
        // bridges/: sealed over a valid bridge, a file, a dangling link, a link elsewhere.
        for label in ["sealed", "file", "dangling", "linked"] {
            let (root, registry, index) = case(label);
            let bridges = registry.join("bridges");
            match label {
                "sealed" => {
                    bridge(&bridges.join("slack"), "coordinator");
                    chmod(&bridges, 0o000);
                }
                "file" => fs::write(&bridges, b"x").unwrap(),
                "dangling" => {
                    std::os::unix::fs::symlink(root.join("gone"), &bridges).unwrap();
                }
                _ => {
                    fs::create_dir_all(root.join("elsewhere")).unwrap();
                    std::os::unix::fs::symlink(root.join("elsewhere"), &bridges).unwrap();
                }
            }
            assert!(named(&registry, &index, &bridges).candidates.is_empty());
            let _ = fs::set_permissions(&bridges, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&root);
        }
        // The index directory itself: sealed, a file, linked, public.
        for label in ["index-sealed", "index-file", "index-linked", "index-public"] {
            let (root, registry, index) = case(label);
            match label {
                "index-sealed" => {
                    private_index(&index);
                    chmod(&index, 0o000);
                }
                "index-file" => fs::write(&index, b"x").unwrap(),
                "index-linked" => {
                    let real = root.join("real");
                    fs::create_dir_all(&real).unwrap();
                    chmod(&real, 0o755);
                    std::os::unix::fs::symlink(&real, &index).unwrap();
                }
                _ => {
                    fs::create_dir_all(&index).unwrap();
                    chmod(&index, 0o755);
                }
            }
            named(&registry, &index, &index);
            let _ = fs::set_permissions(&index, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&root);
        }
        // Entries: corrupt, wrong schema, relative, NUL, a time past u64, trailing
        // garbage at and past the bound, public and sealed.
        let (root, registry, index) = case("entries");
        let state = root.join("state");
        bridge(&state, "coordinator");
        let whole = |state: serde_json::Value, time: serde_json::Value| {
            serde_json::json!({"schema": INDEX_SCHEMA, "state": state,
                "registry": registry, "updated_at_millis": time})
            .to_string()
        };
        let mut paths = vec![
            put_raw(&index, "a.json", b"{"),
            put_raw(
                &index,
                "b.json",
                br#"{"schema":"x/v1","state":"/s","registry":"/r","updated_at_millis":1}"#,
            ),
            put_raw(
                &index,
                "c.json",
                whole("relative".into(), 1.into()).as_bytes(),
            ),
            put_raw(
                &index,
                "d.json",
                whole("/s\u{0}x".into(), 1.into()).as_bytes(),
            ),
            put_raw(
                &index,
                "e.json",
                whole(state.to_str().unwrap().into(), 1.into())
                    .replace(":1}", ":36893488147419103232}")
                    .as_bytes(),
            ),
        ];
        let valid = whole(state.to_str().unwrap().into(), 1.into());
        paths.push(put_raw(
            &index,
            "f.json",
            format!("{valid} GARBAGE").as_bytes(),
        ));
        let padded = format!("{valid}{}GARBAGE", " ".repeat(16_384 - valid.len()));
        paths.push(put_raw(&index, "g.json", padded.as_bytes()));
        let public = put_entry(&index, "h.json", &state, &registry);
        chmod(&public, 0o644);
        paths.push(public);
        let sealed = put_entry(&index, "i.json", &state, &registry);
        chmod(&sealed, 0o000);
        paths.push(sealed);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        for path in &paths {
            assert!(
                discovery.unchecked.contains(path),
                "{path:?} in {discovery:?}"
            );
        }
        // A pipe and a link are named, never waited on or followed.
        let pipe = index.join("j.json");
        let word = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: one NUL-terminated scratch path.
        assert_eq!(unsafe { libc::mkfifo(word.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(&paths[0], index.join("k.json")).unwrap();
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.unchecked.contains(&pipe), "{discovery:?}");
        assert!(discovery.unchecked.contains(&index.join("k.json")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_entry_json_is_one_strict_cross_edition_contract() {
        // #3049: the same fixtures as the Python edition. Unknown fields
        // stand for a newer build, but neither edition may prove an
        // entry the other calls unchecked: duplicate keys at any depth
        // (an escaped spelling included), non-standard or out-of-range
        // numbers, a lone surrogate, nesting past serde's limit, and a
        // time that is no u64 are all one refusal.
        let (root, registry, index) = case("entries-strict");
        let state = root.join("state");
        bridge(&state, "coordinator");
        let valid = serde_json::json!({"schema": INDEX_SCHEMA, "state": state,
            "registry": registry, "updated_at_millis": 1})
        .to_string();
        let with = |extra: &str| format!("{},{extra}}}", &valid[..valid.len() - 1]);
        for (label, raw) in [
            ("unknown", with(r#""x":{"y":[1,2.5,true,null]}"#)),
            ("past-u64-unknown", with(r#""x":36893488147419103232"#)),
            ("minus-zero-unknown", with(r#""x":-0"#)),
            (
                "deepest",
                with(&format!(r#""x":{}1{}"#, "[".repeat(126), "]".repeat(126))),
            ),
        ] {
            let path = put_raw(&index, &format!("ok-{label}.json"), raw.as_bytes());
            assert!(read_index_entry(&path).is_ok(), "{label}");
            fs::remove_file(&path).unwrap();
        }
        let damaged = [
            ("duplicate-unknown", with(r#""x":1,"x":2"#)),
            ("duplicate-escaped", with(r#""x":1,"\u0078":2"#)),
            ("duplicate-nested", with(r#""x":{"y":1,"y":2}"#)),
            ("duplicate-known", with(r#""state":"/other""#)),
            ("nan", with(r#""x":NaN"#)),
            ("infinity", with(r#""x":Infinity"#)),
            ("minus-infinity", with(r#""x":-Infinity"#)),
            ("surrogate-value", with(r#""x":"\ud800""#)),
            ("surrogate-key", with(r#""\ud800":1"#)),
            ("out-of-range", with(r#""x":1e999"#)),
            (
                "huge-integer",
                with(&format!(r#""x":1{}"#, "0".repeat(400))),
            ),
            (
                "too-deep",
                with(&format!(r#""x":{}1{}"#, "[".repeat(127), "]".repeat(127))),
            ),
            (
                "minus-zero-time",
                valid.replace("\"updated_at_millis\":1", "\"updated_at_millis\":-0"),
            ),
            (
                "float-time",
                valid.replace("\"updated_at_millis\":1", "\"updated_at_millis\":1.0"),
            ),
        ];
        let mut paths = Vec::new();
        for (label, raw) in damaged {
            assert_ne!(raw, valid, "{label} fixture");
            let path = put_raw(&index, &format!("{label}.json"), raw.as_bytes());
            assert!(read_index_entry(&path).is_err(), "{label}");
            paths.push(path);
        }
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        for path in &paths {
            assert!(
                discovery.unchecked.contains(path),
                "{path:?} in {discovery:?}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn caps_are_sorted_named_and_registration_reads_itself_back() {
        // Temporary names are noise however many stand; one valid entry is found.
        let (root, registry, index) = case("flood-tmp");
        private_index(&index);
        for number in 0..600 {
            fs::write(index.join(format!(".t{number}.tmp")), b"x").unwrap();
        }
        let state = root.join("state");
        bridge(&state, "coordinator");
        put_entry(&index, "zzzz.json", &state, &registry);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert_eq!(discovery.candidates.len(), 1, "{discovery:?}");
        assert!(discovery.unchecked.is_empty(), "{discovery:?}");
        let _ = fs::remove_dir_all(&root);
        // Past either cap the directory itself is unchecked, and registration into a
        // flooded index errors instead of printing short commands nobody can resolve.
        let (root, registry, index) = case("flood-json");
        for number in 0..300 {
            put_raw(&index, &format!("a{number:04}.json"), b"{");
        }
        let state = root.join("state");
        bridge(&state, "coordinator");
        put_entry(&index, "zzzz.json", &state, &registry);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        assert!(discovery.unchecked.contains(&index), "{discovery:?}");
        let error = register_in(&index, &state, &registry).unwrap_err();
        assert!(error.to_string().contains("cannot prove it"), "{error}");
        let _ = fs::remove_dir_all(&root);
        let (root, registry, index) = case("flood-bridges");
        for number in 0..300 {
            fs::create_dir_all(registry.join(format!("bridges/a{number:04}"))).unwrap();
        }
        fs::write(registry.join("bridges/README"), b"x").unwrap();
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(
            discovery.unchecked.contains(&registry.join("bridges")),
            "{discovery:?}"
        );
        assert_eq!(discovery.unchecked.len(), MAX_BRIDGE_ENTRIES + 1);
        let _ = fs::remove_dir_all(&root);
        // A regular file is no state; threads of one process register one state cleanly.
        let (root, registry, index) = case("register");
        fs::write(root.join("file"), b"x").unwrap();
        assert!(register_in(&index, &root.join("file"), &registry).is_err());
        let state = root.join("state");
        bridge(&state, "coordinator");
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let (index, state, registry) = (index.clone(), state.clone(), registry.clone());
                std::thread::spawn(move || register_in(&index, &state, &registry))
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        assert_eq!(proved(&index).len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_removes_only_proved_gone_states() {
        let (root, registry, index) = case("prune");
        let broken = root.join("broken");
        fs::create_dir_all(&broken).unwrap();
        let kept = put_entry(&index, "a.json", &broken, &registry);
        let corrupt = put_raw(&index, "b.json", b"{");
        let gone = put_entry(&index, "c.json", &root.join("gone"), &registry);
        let dangling_state = root.join("dangling");
        std::os::unix::fs::symlink(root.join("nowhere"), &dangling_state).unwrap();
        let dangling = put_entry(&index, "d.json", &dangling_state, &registry);
        let state = root.join("state");
        bridge(&state, "coordinator");
        // The pool is unchecked, so registration errors; pruning still proved only one.
        assert!(register_in(&index, &state, &registry).is_err());
        assert!(!gone.exists() && kept.exists() && corrupt.exists() && dangling.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn conflicts_are_named_and_identity_is_physical() {
        let (root, registry, index) = case("conflict");
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        let state = root.join("state");
        bridge(&state, "coordinator");
        put_entry(&index, "000.json", &state, &other);
        put_entry(&index, "zzz.json", &state, &registry);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        assert_eq!(discovery.unchecked, vec![state.clone()]);
        assert_eq!(registry_for_state_in(&index, &state), None);
        assert!(register_in(&index, &state, &registry).is_err());
        // Placement against the index is a conflict too, never read order.
        let _ = fs::remove_dir_all(&index);
        fs::create_dir_all(registry.join("bridges")).unwrap();
        std::os::unix::fs::symlink(&state, registry.join("bridges/slack")).unwrap();
        put_entry(&index, "a.json", &state, &other);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert!(discovery.candidates.is_empty(), "{discovery:?}");
        assert_eq!(discovery.unchecked.len(), 1, "{discovery:?}");
        // One registry through a link spelling of the state and of itself is one bridge,
        // and health finds the registry by the canonical path.
        let _ = fs::remove_dir_all(&index);
        let alias = root.join("state-alias");
        std::os::unix::fs::symlink(&state, &alias).unwrap();
        let registry_alias = root.join("registry-alias");
        std::os::unix::fs::symlink(&registry, &registry_alias).unwrap();
        put_entry(&index, "a.json", &alias, &registry_alias);
        let discovery = discovery_for_registry_with_index(&registry, Some(&index));
        assert_eq!(discovery.candidates.len(), 1, "{discovery:?}");
        assert!(discovery.unchecked.is_empty(), "{discovery:?}");
        assert!(registry_for_state_in(&index, &state)
            .is_some_and(|found| same_registry(&found, &registry)));
        // The identity seam a bind mount exercises: hard links are one present thing,
        // and every spelling of one gone state is one absent thing.
        fs::write(root.join("one"), b"x").unwrap();
        fs::hard_link(root.join("one"), root.join("two")).unwrap();
        assert_eq!(path_key(&root.join("one")), path_key(&root.join("two")));
        let (found, unchecked) = {
            let _ = fs::remove_dir_all(&index);
            let _ = fs::remove_dir_all(registry.join("bridges"));
            fs::create_dir_all(registry.join("bridges")).unwrap();
            for name in ["a", "b"] {
                std::os::unix::fs::symlink(root.join("gone"), registry.join("bridges").join(name))
                    .unwrap();
            }
            put_entry(&index, "a.json", &root.join("gone"), &registry);
            discovery_with_index(&registry, Some(&index))
        };
        assert!(found.is_empty());
        assert_eq!(unchecked.len(), 1, "{unchecked:?}");
        assert!(unchecked[0].gone);
        let _ = fs::remove_dir_all(&root);
    }

    fn request_bridge(state: &Path, alias: u64, number: u64) -> (BridgeState, String) {
        let bridge = bridge(state, "coordinator");
        let key = bridge
            .admit_batch(&crate::chat_runtime::tests::indexed_delivery(1, number))
            .unwrap()
            .new_request_keys
            .remove(0);
        let path = state.join("reply-aliases.json");
        fs::write(
            &path,
            serde_json::json!({"version": 1, "next_alias": alias + 1,
                "aliases": [{"alias": alias, "request_key": key}]})
            .to_string(),
        )
        .unwrap();
        chmod(&path, 0o600);
        (bridge, key)
    }

    fn lookup(
        registry: &Path,
        index: &Path,
        reply_id: Option<&str>,
        caller: &dyn Fn(&Path) -> Result<Option<String>, String>,
    ) -> Result<Resolved, String> {
        resolve_with_index(
            &Query {
                state: None,
                name: None,
                reply_id,
                registry,
            },
            None,
            None,
            caller,
            Some(index),
        )
    }

    #[test]
    fn a_reply_id_outranks_liveness_and_read_errors_refuse() {
        let (root, registry, index) = case("reply-first");
        let stopped = registry.join("bridges/a");
        let running = registry.join("bridges/b");
        let (_a, key) = request_bridge(&stopped, 1, 1);
        let (b, _) = request_bridge(&running, 501, 2);
        let lease = b.acquire_runner_lease().unwrap();
        let caller = |_: &Path| Ok(Some("coordinator".to_owned()));
        let found = lookup(&registry, &index, Some("001"), &caller).unwrap();
        assert_eq!(found.state, fs::canonicalize(&stopped).unwrap());
        assert_eq!(found.request.as_deref(), Some(key.as_str()));
        assert_eq!(
            lookup(&registry, &index, Some("501"), &caller)
                .unwrap()
                .state,
            fs::canonicalize(&running).unwrap()
        );
        assert_eq!(
            lookup(&registry, &index, None, &caller).unwrap().state,
            fs::canonicalize(&running).unwrap(),
            "liveness narrows several that fit"
        );
        drop(lease);
        // A corrupt alias record beside the bridge that gave the ID, then alone, is its
        // own unusable-record error, never another bridge proved unique or no such ID.
        fs::write(running.join("reply-aliases.json"), b"{").unwrap();
        chmod(&running.join("reply-aliases.json"), 0o600);
        let error = lookup(&registry, &index, Some("001"), &caller).unwrap_err();
        assert!(error.contains("unusable"), "{error}");
        let _ = fs::remove_dir_all(&stopped);
        let error = lookup(&registry, &index, Some("501"), &caller).unwrap_err();
        assert!(error.contains("unusable"), "{error}");
        let _ = fs::remove_dir_all(&root);
        // Shared and linked runner locks are stopped: two bridges stay ambiguous.
        for label in ["shared", "linked-lock"] {
            let (root, registry, index) = case(label);
            let first = registry.join("bridges/a");
            bridge(&first, "coordinator");
            bridge(&registry.join("bridges/b"), "coordinator");
            let held = if label == "shared" {
                let path = first.join(".run.lock");
                fs::write(&path, b"").unwrap();
                chmod(&path, 0o600);
                let file = fs::File::open(&path).unwrap();
                fs2::FileExt::try_lock_shared(&file).unwrap();
                file
            } else {
                let elsewhere = root.join("locked");
                fs::write(&elsewhere, b"").unwrap();
                chmod(&elsewhere, 0o600);
                let file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&elsewhere)
                    .unwrap();
                fs2::FileExt::try_lock_exclusive(&file).unwrap();
                std::os::unix::fs::symlink(&elsewhere, first.join(".run.lock")).unwrap();
                file
            };
            let error = lookup(&registry, &index, None, &caller).unwrap_err();
            assert!(error.contains("2 chat bridges fit"), "{label}: {error}");
            drop(held);
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_partial_pool_or_unproved_caller_refuses_and_env_names_the_working_registry() {
        let (root, registry, index) = case("partial");
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        bridge(&registry.join("bridges/slack"), "coordinator");
        fs::create_dir_all(registry.join("bridges/broken")).unwrap();
        let caller = |_: &Path| Ok(Some("coordinator".to_owned()));
        let error = lookup(&registry, &index, None, &caller).unwrap_err();
        assert!(
            error.contains("incomplete")
                && error.contains("broken")
                && error.contains("--bridge-state"),
            "{error}"
        );
        // A proved-gone link cannot serve anyone, and another registry's broken bridge
        // cannot target a caller who is nobody there.
        let _ = fs::remove_dir_all(registry.join("bridges/broken"));
        std::os::unix::fs::symlink(root.join("gone"), registry.join("bridges/gone")).unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        put_entry(&index, "a.json", &elsewhere, &other);
        let own = registry.clone();
        let caller = move |path: &Path| Ok((path == own).then(|| "coordinator".to_owned()));
        assert!(lookup(&registry, &index, None, &caller).is_ok());
        // A caller registry that cannot be proved is named.
        let other_again = other.clone();
        let caller = move |path: &Path| {
            if path == other_again {
                Err("a record cannot be read".to_owned())
            } else {
                Ok(Some("coordinator".to_owned()))
            }
        };
        let error = lookup(&registry, &index, None, &caller).unwrap_err();
        assert!(error.contains("cannot tell who you are"), "{error}");
        let _ = fs::remove_dir_all(&root);
        // AGENTCTL_AGENT names the working registry when ancestry names nobody there,
        // although the caller is a stranger in another registry.
        let (root, registry, index) = case("env-caller");
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        bridge(&registry.join("bridges/slack"), "coordinator");
        let elsewhere = root.join("elsewhere");
        bridge(&elsewhere, "other-agent");
        put_entry(&index, "a.json", &elsewhere, &other);
        let other_path = other.clone();
        let caller = move |path: &Path| Ok((path == other_path).then(|| "stranger".to_owned()));
        let found = resolve_with_index(
            &Query {
                state: None,
                name: None,
                reply_id: None,
                registry: &registry,
            },
            None,
            Some("coordinator"),
            &caller,
            Some(&index),
        )
        .unwrap();
        assert_eq!(
            found.state,
            fs::canonicalize(registry.join("bridges/slack")).unwrap()
        );
        // A named or environment state is attributed by evidence or not at all.
        fn query<'a>(
            registry: &'a Path,
            state: Option<&'a Path>,
            name: Option<&'a str>,
        ) -> Query<'a> {
            Query {
                state,
                name,
                reply_id: None,
                registry,
            }
        }
        let nobody = |_: &Path| Ok(None);
        let found = resolve_with_index(
            &query(&registry, None, None),
            Some(elsewhere.clone()),
            None,
            &nobody,
            Some(&index),
        )
        .unwrap();
        assert!(found
            .registry
            .is_some_and(|found| same_registry(&found, &other)));
        let _ = fs::remove_dir_all(&index);
        let found = resolve_with_index(
            &query(&registry, Some(&elsewhere), None),
            None,
            None,
            &nobody,
            Some(&index),
        )
        .unwrap();
        assert_eq!(found.registry, None);
        let found = resolve_with_index(
            &query(&registry, None, Some("slack")),
            None,
            None,
            &nobody,
            Some(&index),
        )
        .unwrap();
        assert_eq!(found.registry, Some(registry.clone()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_path_answer_is_dated_by_its_probe_start() {
        // #3049: a later probe that answered while an older one ran
        // stands, and a slow probe is no fresher than its start.
        let cache = std::sync::Mutex::new(None);
        let answer = cached_path_answer(&cache, Duration::from_secs(60), || {
            std::thread::sleep(Duration::from_millis(5));
            *cache.lock().unwrap() = Some((Instant::now(), false));
            true
        });
        assert!(!answer, "the later-started probe stands");
        assert!(!cached_path_answer(&cache, Duration::from_secs(60), || {
            panic!("a fresh answer is not probed again")
        }));
        let cache = std::sync::Mutex::new(None);
        assert!(cached_path_answer(
            &cache,
            Duration::from_millis(40),
            || {
                std::thread::sleep(Duration::from_millis(70));
                true
            }
        ));
        assert!(
            !cached_path_answer(&cache, Duration::from_millis(40), || false),
            "the ttl runs from the probe start, not its finish"
        );
    }

    #[test]
    fn the_path_probe_is_bounded_and_proves_the_program_a_shell_runs() {
        let root = scratch("path");
        let absolute = root.join("bin");
        fs::create_dir_all(&absolute).unwrap();
        let program = absolute.join("agentctl");
        fs::write(&program, "#!/bin/sh\necho 'agentctl 1'\n").unwrap();
        chmod(&program, 0o755);
        // A relative or empty entry before the absolute one is another cwd's answer.
        for spelling in [
            format!("rel:{}", absolute.display()),
            format!(":{}", absolute.display()),
        ] {
            assert_eq!(on_path_in("agentctl", OsStr::new(&spelling)), None);
        }
        assert_eq!(
            on_path_in("agentctl", absolute.as_os_str()),
            Some(program.clone())
        );
        // A mode only others can execute is not executable by this user.
        chmod(&program, 0o001);
        assert_eq!(on_path_in("agentctl", absolute.as_os_str()), None);
        chmod(&program, 0o755);
        let wrapper = |name: &str, body: &str| {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            chmod(&path, 0o755);
            path
        };
        // A descendant holding stdout cannot hang the read past the child's exit.
        let held = wrapper("held", "echo 'agentctl 1'; sleep 6 & exit 0");
        let started = Instant::now();
        assert_eq!(
            version_output(&held, Duration::from_secs(3)).as_deref(),
            Some("agentctl 1\n")
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // More than the pipe and the bound is drained and refused, never blocked.
        let big = wrapper(
            "big",
            "i=0; while [ $i -lt 5000 ]; do echo 0123456789012345678901234567890123456789; \
             i=$((i+1)); done",
        );
        let started = Instant::now();
        assert_eq!(version_output(&big, Duration::from_secs(3)), None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // A timeout ends the whole group, background sleep included.
        let pid_file = root.join("sleep.pid");
        let slow = wrapper(
            "slow",
            &format!("sleep 30 & echo $! > {}; sleep 30", pid_file.display()),
        );
        assert_eq!(version_output(&slow, Duration::from_millis(300)), None);
        let pid: u32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Path::new(&format!("/proc/{pid}")).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "sleep {pid} stands"
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn relative_to_cwd(path: &Path) -> PathBuf {
        let cwd = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let path = fs::canonicalize(path).unwrap();
        let here: Vec<_> = cwd.components().collect();
        let there: Vec<_> = path.components().collect();
        let shared = here
            .iter()
            .zip(&there)
            .take_while(|(left, right)| left == right)
            .count();
        let mut relative = PathBuf::new();
        for _ in shared..here.len() {
            relative.push("..");
        }
        for component in &there[shared..] {
            relative.push(component.as_os_str());
        }
        relative
    }

    #[test]
    fn migrate_state_proves_its_plan_and_leaves_a_working_link() {
        // A relative registry and a state elsewhere: the link is absolute and works.
        let (root, registry, _index) = case("migrate-relative");
        let state = root.join("other/state");
        bridge(&state, "coordinator");
        let (plan, code) = migrate_state_with_index(
            &relative_to_cwd(&state),
            &relative_to_cwd(&registry),
            Some("slack"),
            false,
            None,
        );
        assert_eq!(code, 0, "{plan}");
        assert!(
            !state.join(".run.lock").exists(),
            "a dry run creates nothing"
        );
        assert!(!registry.join("bridges").exists());
        let (report, code) = migrate_state_with_index(
            &relative_to_cwd(&state),
            &relative_to_cwd(&registry),
            Some("slack"),
            true,
            None,
        );
        assert_eq!(code, 0, "{report}");
        assert_eq!(report["applied"], serde_json::json!(true));
        assert!(
            report["index"].as_str().unwrap().contains("off"),
            "{report}"
        );
        let link = fs::read_link(&state).unwrap();
        assert!(link.is_absolute(), "{link:?}");
        assert!(state.join("bridge.json").is_file());
        // Again is already migrated; the real state there is too.
        let (report, code) = migrate_state_with_index(&state, &registry, Some("slack"), true, None);
        assert_eq!(
            (code, &report["already_migrated"]),
            (0, &serde_json::json!(true))
        );
        let (report, code) = migrate_state_with_index(
            &registry.join("bridges/slack"),
            &registry,
            Some("slack"),
            true,
            None,
        );
        assert_eq!(
            (code, &report["already_migrated"]),
            (0, &serde_json::json!(true))
        );
        let _ = fs::remove_dir_all(&root);
        // A file, a broken directory and a dangling link are refusals naming the target.
        let (root, registry, _) = case("migrate-already");
        fs::create_dir_all(registry.join("bridges")).unwrap();
        chmod(&registry.join("bridges"), 0o700);
        fs::write(registry.join("bridges/Not_A_Bridge"), b"x").unwrap();
        fs::create_dir_all(registry.join("bridges/broken")).unwrap();
        for (label, target) in [
            ("file", registry.join("bridges/Not_A_Bridge")),
            ("broken", registry.join("bridges/broken")),
            ("dangling", root.join("gone-state")),
        ] {
            let old = root.join(label);
            std::os::unix::fs::symlink(&target, &old).unwrap();
            let (report, code) = migrate_state_with_index(&old, &registry, None, false, None);
            assert_eq!(code, 1, "{label}: {report}");
            assert!(
                report["refused"]
                    .as_str()
                    .unwrap()
                    .contains(target.file_name().unwrap().to_str().unwrap()),
                "{label}: {report}"
            );
        }
        let _ = fs::remove_dir_all(&root);
        // bridges/ as a link, a public directory or a file refuses the dry run itself.
        for label in ["bridges-link", "bridges-public", "bridges-file"] {
            let (root, registry, _) = case(label);
            let state = root.join("state");
            bridge(&state, "coordinator");
            match label {
                "bridges-link" => {
                    fs::create_dir_all(root.join("elsewhere")).unwrap();
                    chmod(&root.join("elsewhere"), 0o755);
                    std::os::unix::fs::symlink(root.join("elsewhere"), registry.join("bridges"))
                        .unwrap();
                }
                "bridges-public" => {
                    fs::create_dir_all(registry.join("bridges")).unwrap();
                    chmod(&registry.join("bridges"), 0o755);
                }
                _ => fs::write(registry.join("bridges"), b"x").unwrap(),
            }
            for apply in [false, true] {
                let (report, code) = migrate_state_with_index(&state, &registry, None, apply, None);
                assert_eq!(code, 1, "{label} apply={apply}: {report}");
                assert!(state.join("bridge.json").is_file());
            }
            let _ = fs::remove_dir_all(&root);
        }
        // No-replace is the rename itself; an index failure is a partial truth, exit 1.
        let (root, registry, index) = case("migrate-partial");
        fs::create_dir_all(root.join("standing")).unwrap();
        assert!(rename_no_replace(&root.join("standing"), &registry).is_err());
        let state = root.join("state");
        bridge(&state, "coordinator");
        put_raw(&index, "a.json", b"{");
        let (report, code) =
            migrate_state_with_index(&state, &registry, Some("slack"), true, Some(&index));
        assert_eq!(code, 1, "{report}");
        assert_eq!(report["applied"], serde_json::json!(true));
        assert!(
            report["index"].as_str().unwrap().contains("not updated"),
            "{report}"
        );
        assert!(state.join("bridge.json").is_file(), "the old link works");
        let _ = fs::remove_dir_all(&root);
        // Another filesystem gets the copy remedy in the plan, where one stands.
        let (root, registry, _) = case("migrate-cross");
        let shm = Path::new("/dev/shm");
        if shm.is_dir() && fs::metadata(shm).unwrap().dev() != fs::metadata(&root).unwrap().dev() {
            // Shared memory outlives a PID namespace, so no PID-only
            // name and nothing standing removed to reuse one: a unique
            // name made create-new, or the next attempt.
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let state = (0_u64..)
                .find_map(|attempt| {
                    let state = shm.join(format!(
                        "agentctl-3049-{}-{unique}-{attempt}",
                        std::process::id()
                    ));
                    match fs::DirBuilder::new().mode(0o700).create(&state) {
                        Ok(()) => Some(state),
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                        Err(error) => panic!("cross-filesystem state: {error}"),
                    }
                })
                .unwrap();
            bridge(&state, "coordinator");
            let (report, code) = migrate_state_with_index(&state, &registry, None, false, None);
            assert_eq!(code, 1, "{report}");
            assert!(
                report["refused"].as_str().unwrap().contains("cp -a"),
                "{report}"
            );
            let _ = fs::remove_dir_all(&state);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_state_proves_the_target_absent_and_keeps_other_index_evidence() {
        // #3049: a private bridges/ with no search bit cannot prove its
        // target absent, however the lstat fails, in a plan or a move.
        for mode in [0o000, 0o400] {
            let (root, registry, _) = case(&format!("migrate-sealed-{mode:o}"));
            let state = root.join("state");
            bridge(&state, "coordinator");
            let bridges = registry.join("bridges");
            fs::create_dir_all(bridges.join("slack")).unwrap();
            chmod(&bridges, mode);
            for apply in [false, true] {
                let (report, code) =
                    migrate_state_with_index(&state, &registry, Some("slack"), apply, None);
                assert_eq!(code, 1, "mode {mode:o} apply={apply}: {report}");
                assert!(
                    report["refused"]
                        .as_str()
                        .unwrap()
                        .contains(&bridges.join("slack").display().to_string()),
                    "mode {mode:o} apply={apply}: {report}"
                );
                assert!(state.join("bridge.json").is_file(), "nothing moved");
            }
            chmod(&bridges, 0o700);
            let _ = fs::remove_dir_all(&root);
        }
        // The old hash name is no proof: a proved entry for the old state
        // is the one replaced, while a copied entry for another state
        // and corrupt evidence stand for registration to judge.
        let (root, registry, index) = case("migrate-index-own");
        let state = root.join("state");
        bridge(&state, "coordinator");
        let old_entry = register_in(&index, &state, &registry).unwrap();
        let (report, code) =
            migrate_state_with_index(&state, &registry, Some("slack"), true, Some(&index));
        assert_eq!(code, 0, "{report}");
        assert!(!old_entry.exists(), "its own old entry was replaced");
        assert_eq!(proved(&index).len(), 1);
        let _ = fs::remove_dir_all(&root);

        let (root, registry, index) = case("migrate-index-copied");
        let (state, other) = (root.join("state"), root.join("other"));
        bridge(&state, "coordinator");
        bridge(&other, "other");
        let copied = put_entry(
            &index,
            &entry_name(&fs::canonicalize(&state).unwrap()),
            &fs::canonicalize(&other).unwrap(),
            &registry,
        );
        let copy = fs::read(&copied).unwrap();
        let (report, code) =
            migrate_state_with_index(&state, &registry, Some("slack"), true, Some(&index));
        assert_eq!(code, 0, "{report}");
        assert_eq!(
            fs::read(&copied).unwrap(),
            copy,
            "another state's entry stands"
        );
        let _ = fs::remove_dir_all(&root);

        let (root, registry, index) = case("migrate-index-corrupt");
        let state = root.join("state");
        bridge(&state, "coordinator");
        let corrupt = put_raw(
            &index,
            &entry_name(&fs::canonicalize(&state).unwrap()),
            b"{",
        );
        let (report, code) =
            migrate_state_with_index(&state, &registry, Some("slack"), true, Some(&index));
        assert_eq!(code, 1, "{report}");
        assert!(
            report["index"].as_str().unwrap().contains("not updated"),
            "{report}"
        );
        assert_eq!(fs::read(&corrupt).unwrap(), b"{", "corrupt evidence stands");
        assert!(state.join("bridge.json").is_file(), "the old link works");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registry_and_index_location_edges_are_deliberate() {
        // A deleted working directory: environment and explicit answer, default stands.
        assert_eq!(
            resolve_registry_with_start(None, Path::new(".agentctl"), Some("/env/reg"), None),
            PathBuf::from("/env/reg")
        );
        assert_eq!(
            resolve_registry_with_start(None, Path::new(".agentctl"), None, None),
            PathBuf::from(".agentctl")
        );
        assert_eq!(
            resolve_registry_with_start(None, Path::new("/given"), Some("/env"), None),
            PathBuf::from("/given")
        );
        // No derived index from an empty or relative home.
        for home in ["", "relative-home"] {
            assert_eq!(
                index_directory_from(None, None, Some(OsString::from(home))),
                None
            );
        }
        assert_eq!(
            index_directory_from(None, Some(OsString::from("rel")), None),
            None
        );
        let root = scratch("registry-edges");
        let home = root.join("home");
        let work = home.join("work");
        fs::create_dir_all(home.join(".agentctl")).unwrap();
        fs::create_dir_all(work.join(".agentctl")).unwrap();
        let project = work.join("project");
        fs::create_dir_all(&project).unwrap();
        // A nearer link to the plugin home never joins it; the outer registry answers.
        std::os::unix::fs::symlink(home.join(".agentctl"), project.join(".agentctl")).unwrap();
        assert_eq!(
            find_registry_from(&project, Path::new(".agentctl"), Some(&home)),
            work.join(".agentctl")
        );
        // A nearer file does not stop the infallible walk, as documented.
        let _ = fs::remove_file(project.join(".agentctl"));
        fs::write(project.join(".agentctl"), b"x").unwrap();
        assert_eq!(
            find_registry_from(&project, Path::new(".agentctl"), Some(&home)),
            work.join(".agentctl")
        );
        // The bare spelling is unset; ./.agentctl is explicit.
        assert_eq!(
            find_registry_from(&project, Path::new("./.agentctl"), Some(&home)),
            PathBuf::from("./.agentctl")
        );
        let _ = fs::remove_dir_all(&root);
    }
}
