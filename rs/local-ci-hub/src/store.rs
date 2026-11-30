//! Fan-out `Store` contract, cursor rules, and connectors.
//!
//! Several connectors are active at once; writes fan out and are acked
//! independently, while exactly one connector is the deployment's read
//! authority. The in-process trait mirrors `ci-hub-store-wire/v1` (see
//! `common/docs/local-ci-hub/ci-hub-store-wire-v1.md`): per-event acks,
//! byte-exact duplicate identity, strictly sequential paging by cursor,
//! and bounded, streaming, digest-verified object fetch. Refusals are
//! disjoint from validation results: none is ever a test red or green.

use crate::digest::sha256_of;
use crate::index::{Cursor, ShardPos};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Clear the inherited `GIT_*` location and configuration
/// variables for a child. An inherited `GIT_DIR` (say from a
/// bisect session in the caller's shell) overrides `-C <repo>`
/// discovery and would silently point the child's git work at a
/// different repository; inherited config injection
/// (`GIT_CONFIG_COUNT`/`KEY_*`/`VALUE_*`, `GIT_CONFIG_PARAMETERS`,
/// `GIT_CONFIG_GLOBAL`/`SYSTEM`) could carry a
/// `url.<base>.insteadOf` rewrite that points a push — and the
/// fetch meant to prove it — at a different remote altogether,
/// and `GIT_SSH_COMMAND` could substitute the transport.
/// `GIT_TEMPLATE_DIR` could seed a fresh clone's `.git` with
/// caller-chosen config and hooks.
pub fn clear_git_env(command: &mut Command) {
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_LOCAL",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_SSH_VARIANT",
        "GIT_EXEC_PATH",
        "GIT_REPLACE_REF_BASE",
        "GIT_PROXY_COMMAND",
        "GIT_ALLOW_PROTOCOL",
        "GIT_GRAFT_FILE",
        "GIT_TEMPLATE_DIR",
    ] {
        command.env_remove(var);
    }
    // The numbered config pairs have no fixed names to remove:
    // clear every one present in this process's environment.
    for (key, _) in std::env::vars_os() {
        let Some(name) = key.to_str() else {
            continue;
        };
        if name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_") {
            command.env_remove(&key);
        }
    }
}

/// Connector role in a deployment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Durable record; its ack set is the visibility boundary.
    Record,
    /// Publication route; acks never stand in for the record ack.
    Publish,
    /// Single-host local store.
    Local,
}

impl Role {
    /// Wire name.
    pub fn as_wire(self) -> &'static str {
        match self {
            Role::Record => "record",
            Role::Publish => "publish",
            Role::Local => "local",
        }
    }
}

/// Frozen wire refusal classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalClass {
    /// Connector unreachable, timed out, or connection lost.
    Unavailable,
    /// Credentials missing or rejected.
    Auth,
    /// Throttled; back off and retry.
    RateLimited,
    /// Malformed request or negotiated-bound violation.
    BadRequest,
    /// Unknown protocol major version.
    VersionUnsupported,
    /// Same event_id, different line bytes.
    ConflictingEventId,
    /// Cursor cannot be honoured or rebound.
    CursorInvalid,
    /// Append-only violation under a fast-forward head.
    StoreRewrite,
    /// No object for the requested digest.
    ObjectMissing,
    /// Declared length above max_bytes; refused unread.
    ObjectTooLarge,
    /// Streamed bytes fail length or SHA-256 check.
    ObjectDigestMismatch,
}

impl RefusalClass {
    /// Wire class string.
    pub fn as_wire(self) -> &'static str {
        match self {
            RefusalClass::Unavailable => "unavailable",
            RefusalClass::Auth => "auth",
            RefusalClass::RateLimited => "rate-limited",
            RefusalClass::BadRequest => "bad-request",
            RefusalClass::VersionUnsupported => "version-unsupported",
            RefusalClass::ConflictingEventId => "conflicting-event-id",
            RefusalClass::CursorInvalid => "cursor-invalid",
            RefusalClass::StoreRewrite => "store-rewrite",
            RefusalClass::ObjectMissing => "object-missing",
            RefusalClass::ObjectTooLarge => "object-too-large",
            RefusalClass::ObjectDigestMismatch => "object-digest-mismatch",
        }
    }
}

/// One store refusal with its frozen class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreRefusal {
    /// Frozen refusal class.
    pub class: RefusalClass,
    /// Human-readable detail.
    pub message: String,
}

impl StoreRefusal {
    /// Build a refusal.
    pub fn new(class: RefusalClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }
}

impl fmt::Display for StoreRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.class.as_wire(), self.message)
    }
}

impl std::error::Error for StoreRefusal {}

/// Result alias for store operations.
pub type Result<T> = std::result::Result<T, StoreRefusal>;

/// One event line in an append batch (exact bytes are the identity).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchLine {
    /// Event identity named by the line.
    pub event_id: String,
    /// Exact event line bytes as text (no trailing newline).
    pub line: String,
}

/// Per-event acknowledgement status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AckStatus {
    /// Newly stored on this connector.
    Stored,
    /// Already stored with identical bytes.
    Duplicate,
    /// Refused on this connector; stays spooled upstream.
    Refused {
        /// Frozen refusal class.
        class: RefusalClass,
        /// Human-readable detail.
        message: String,
    },
}

/// One event's acknowledgement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventAck {
    /// The event this ack answers.
    pub event_id: String,
    /// What happened to it on this connector.
    pub status: AckStatus,
}

/// Why a cursor was reset during a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    /// Head does not descend from the cursor head (squash or rewrite).
    HeadRewrite,
    /// A shard prefix no longer verifies under the new head.
    PrefixMismatch,
    /// A previously indexed shard is gone.
    ShardRemoved,
}

impl ResetReason {
    /// Wire reason string.
    pub fn as_wire(self) -> &'static str {
        match self {
            ResetReason::HeadRewrite => "head-rewrite",
            ResetReason::PrefixMismatch => "prefix-mismatch",
            ResetReason::ShardRemoved => "shard-removed",
        }
    }
}

/// One stored line with its shard position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShardEvent {
    /// Shard path the line lives in.
    pub shard: String,
    /// Byte offset of the line's first byte in its shard.
    pub offset: u64,
    /// The stored line text (no trailing newline).
    pub line: String,
}

/// One `read_from` page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadPage {
    /// Events in shard path order.
    pub events: Vec<ShardEvent>,
    /// Cursor advanced past exactly the returned bytes.
    pub next_cursor: Cursor,
    /// Whether another page is available.
    pub more: bool,
    /// Set when the read rebound a stale cursor; never a silent skip.
    pub cursor_reset: Option<ResetReason>,
}

/// Read limits for one page: whichever bound hits first ends the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadLimits {
    /// Maximum events in the page.
    pub max_events: usize,
    /// Maximum returned line bytes in the page.
    pub max_bytes: u64,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_events: 1000,
            max_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Bounded, streaming, digest-verified object reader.
///
/// The declared length is known before the first byte. Callers read the
/// stream, then call [`FetchStream::verify`]; bytes from an unverified or
/// aborted stream must be discarded.
pub struct FetchStream {
    inner: Box<dyn Read>,
    declared_len: u64,
    expected_sha256: String,
    hasher: Sha256,
    read: u64,
}

impl FetchStream {
    /// Wrap a reader of exactly `declared_len` bytes for `sha256`.
    pub fn new(inner: Box<dyn Read>, declared_len: u64, sha256: impl Into<String>) -> Self {
        Self {
            inner,
            declared_len,
            expected_sha256: sha256.into(),
            hasher: Sha256::new(),
            read: 0,
        }
    }

    /// Length declared before the first byte.
    pub fn declared_len(&self) -> u64 {
        self.declared_len
    }

    /// Read the rest of the stream (at most the declared length plus one
    /// overrun-probe byte) and verify length and digest.
    pub fn verify(mut self) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = self.read(&mut chunk).map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("object read failed: {e}"),
                )
            })?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
            if self.read > self.declared_len {
                return Err(StoreRefusal::new(
                    RefusalClass::ObjectDigestMismatch,
                    "object overruns its declared length",
                ));
            }
        }
        if self.read != self.declared_len {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectDigestMismatch,
                "object is shorter than its declared length",
            ));
        }
        let digest = format!("{:x}", self.hasher.finalize());
        if digest != self.expected_sha256 {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectDigestMismatch,
                "object sha256 differs",
            ));
        }
        Ok(data)
    }
}

impl fmt::Debug for FetchStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchStream")
            .field("declared_len", &self.declared_len)
            .field("expected_sha256", &self.expected_sha256)
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

impl Read for FetchStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

/// The store contract every connector implements.
pub trait Store {
    /// This connector's role.
    fn role(&self) -> Role;
    /// Stable connector id used as cursor authority.
    fn connector_id(&self) -> &str;
    /// Append one batch; acks are per event and independent.
    fn append(&mut self, batch: &[BatchLine]) -> Result<Vec<EventAck>>;
    /// Current head cursor.
    fn head(&self) -> Result<Cursor>;
    /// Read one page after `cursor`.
    fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage>;
    /// Fetch one object by digest, bounded by `max_bytes` (refused unread
    /// above the bound).
    fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream>;
}

/// Shared tail logic over lazily loaded shards. At most one shard's
/// bytes are held at a time: prefixes verify shard by shard (verified
/// prefixes are remembered in `verified` for the caller's head), and
/// shards the page never reaches are never loaded.
///
/// `descends` says whether `current_head` descends from `cursor.head`
/// (fresh cursors with an empty head always descend trivially). Returns
/// the page plus reset bookkeeping per the contract's cursor rules.
#[allow(clippy::too_many_arguments)]
fn tail_shards(
    authority: &str,
    current_head: &str,
    paths: &[String],
    sizes: &BTreeMap<String, u64>,
    cursor: &Cursor,
    descends: bool,
    limits: ReadLimits,
    load: &dyn Fn(&str) -> Result<Vec<u8>>,
    verified: &mut std::collections::HashSet<(String, u64, String)>,
) -> Result<ReadPage> {
    let fresh = cursor.head.is_empty();
    let mut reset: Option<ResetReason> = None;
    let mut starts: BTreeMap<String, u64> = BTreeMap::new();
    for path in paths {
        let Some(pos) = cursor.shards.get(path) else {
            starts.insert(path.clone(), 0);
            continue;
        };
        let size = sizes.get(path).copied().unwrap_or(0);
        let prefix_ok = if verified.contains(&(path.clone(), pos.offset, pos.prefix_sha256.clone()))
        {
            true
        } else if pos.offset == 0 {
            sha256_of(&[]) == pos.prefix_sha256
        } else if pos.offset > size {
            false
        } else {
            let bytes = load(path)?;
            let offset = pos.offset as usize;
            offset <= bytes.len() && sha256_of(&bytes[..offset]) == pos.prefix_sha256
        };
        if prefix_ok {
            verified.insert((path.clone(), pos.offset, pos.prefix_sha256.clone()));
            starts.insert(path.clone(), pos.offset);
        } else if descends && !fresh {
            return Err(StoreRefusal::new(
                RefusalClass::StoreRewrite,
                format!("shard {path} prefix changed under a fast-forward head"),
            ));
        } else {
            reset = Some(ResetReason::PrefixMismatch);
            starts.insert(path.clone(), 0);
        }
    }
    if !fresh && !descends && reset.is_none() {
        // Pure squash: every prefix verified; rebind with an explicit reset.
        reset = Some(ResetReason::HeadRewrite);
    }
    for path in cursor.shards.keys() {
        if !sizes.contains_key(path) {
            if descends && !fresh {
                return Err(StoreRefusal::new(
                    RefusalClass::StoreRewrite,
                    format!("shard {path} removed under a fast-forward head"),
                ));
            }
            if reset.is_none() {
                reset = Some(ResetReason::ShardRemoved);
            }
        }
    }
    let mut events: Vec<ShardEvent> = Vec::new();
    let mut spent_bytes: u64 = 0;
    let mut more = false;
    let mut next_shards: BTreeMap<String, ShardPos> = BTreeMap::new();
    for path in paths {
        let start = starts.get(path).copied().unwrap_or(0);
        let size = sizes.get(path).copied().unwrap_or(0);
        if more || start >= size {
            // Page already full, or nothing unread: never load the shard.
            // The position stays at its start and its prefix hash is the
            // one already verified for that offset (empty at offset 0).
            let prefix_sha256 = match cursor.shards.get(path) {
                Some(pos) if pos.offset == start => pos.prefix_sha256.clone(),
                _ => sha256_of(&[]),
            };
            next_shards.insert(
                path.clone(),
                ShardPos {
                    offset: start,
                    prefix_sha256,
                },
            );
            continue;
        }
        let bytes = load(path)?;
        let mut position = start as usize;
        while position < bytes.len() {
            // Lines are LF-terminated; a trailing partial line is not
            // yet a stored event and stays unread.
            let Some(newline) = bytes[position..].iter().position(|b| *b == b'\n') else {
                break;
            };
            let end = position + newline;
            let line_bytes = &bytes[position..end];
            let line = String::from_utf8_lossy(line_bytes).into_owned();
            let cost = line.len() as u64;
            if !events.is_empty()
                && (events.len() >= limits.max_events || spent_bytes + cost > limits.max_bytes)
            {
                more = true;
                break;
            }
            if events.len() >= limits.max_events {
                more = true;
                break;
            }
            events.push(ShardEvent {
                shard: path.clone(),
                offset: position as u64,
                line,
            });
            spent_bytes += cost;
            position = end + 1;
        }
        // A shard with unread complete lines left means more pages.
        if !more && position < bytes.len() && bytes[position..].contains(&b'\n') {
            // Only reachable when the byte budget stopped the page on
            // its first line of this shard after prior shards filled it.
            more = events.len() >= limits.max_events;
        }
        next_shards.insert(
            path.clone(),
            ShardPos {
                offset: position as u64,
                prefix_sha256: sha256_of(&bytes[..position]),
            },
        );
        // `bytes` drops here: one shard at a time.
    }
    Ok(ReadPage {
        events,
        next_cursor: Cursor {
            authority: authority.to_owned(),
            head: current_head.to_owned(),
            shards: next_shards,
        },
        more,
        cursor_reset: reset,
    })
}

/// In-memory connector: full contract semantics for tests and fan-out
/// composition. Head tokens are `mem-<n>` bumped on every mutation;
/// ancestry is token order, with [`MemoryStore::squash_to`] simulating a
/// non-descendant head.
pub struct MemoryStore {
    id: String,
    role: Role,
    head_seq: u64,
    squashed: bool,
    shards: BTreeMap<String, Vec<u8>>,
    by_id: BTreeMap<String, String>,
    objects: BTreeMap<String, Vec<u8>>,
}

impl MemoryStore {
    /// Empty store with one default shard.
    pub fn new(id: impl Into<String>, role: Role) -> Self {
        let mut shards = BTreeMap::new();
        shards.insert("ledger/local/local.jsonl".to_owned(), Vec::new());
        Self {
            id: id.into(),
            role,
            head_seq: 0,
            squashed: false,
            shards,
            by_id: BTreeMap::new(),
            objects: BTreeMap::new(),
        }
    }

    fn head_token(&self) -> String {
        format!("mem-{}", self.head_seq)
    }

    /// Simulate a squash: same shard bytes, non-descendant head token.
    pub fn squash(&mut self) {
        self.head_seq += 1000;
        self.squashed = true;
    }

    /// Store one evidence object under its digest.
    pub fn put_object(&mut self, data: Vec<u8>) -> String {
        let digest = sha256_of(&data);
        self.objects.insert(digest.clone(), data);
        digest
    }

    fn descends(&self, cursor: &Cursor) -> bool {
        if cursor.head.is_empty() || self.squashed {
            return cursor.head.is_empty();
        }
        match cursor
            .head
            .strip_prefix("mem-")
            .and_then(|n| n.parse::<u64>().ok())
        {
            Some(seq) => seq <= self.head_seq,
            None => false,
        }
    }
}

impl Store for MemoryStore {
    fn role(&self) -> Role {
        self.role
    }

    fn connector_id(&self) -> &str {
        &self.id
    }

    fn append(&mut self, batch: &[BatchLine]) -> Result<Vec<EventAck>> {
        let mut acks = Vec::with_capacity(batch.len());
        let shard = "ledger/local/local.jsonl".to_owned();
        for line in batch {
            match self.by_id.get(&line.event_id) {
                Some(existing) if *existing == line.line => {
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Duplicate,
                    });
                }
                Some(_) => {
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Refused {
                            class: RefusalClass::ConflictingEventId,
                            message: format!(
                                "event_id {} already stored with different bytes",
                                line.event_id
                            ),
                        },
                    });
                }
                None => {
                    self.by_id.insert(line.event_id.clone(), line.line.clone());
                    let bytes = self.shards.entry(shard.clone()).or_default();
                    bytes.extend_from_slice(line.line.as_bytes());
                    bytes.push(b'\n');
                    self.head_seq += 1;
                    self.squashed = false;
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Stored,
                    });
                }
            }
        }
        Ok(acks)
    }

    fn head(&self) -> Result<Cursor> {
        let shards = self
            .shards
            .iter()
            .map(|(path, bytes)| {
                (
                    path.clone(),
                    ShardPos {
                        offset: bytes.len() as u64,
                        prefix_sha256: sha256_of(bytes),
                    },
                )
            })
            .collect();
        Ok(Cursor {
            authority: self.id.clone(),
            head: self.head_token(),
            shards,
        })
    }

    fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        let paths: Vec<String> = self.shards.keys().cloned().collect();
        let sizes: BTreeMap<String, u64> = self
            .shards
            .iter()
            .map(|(path, bytes)| (path.clone(), bytes.len() as u64))
            .collect();
        let shards = &self.shards;
        let load =
            |path: &str| -> Result<Vec<u8>> { Ok(shards.get(path).cloned().unwrap_or_default()) };
        let mut verified = std::collections::HashSet::new();
        tail_shards(
            &self.id,
            &self.head_token(),
            &paths,
            &sizes,
            cursor,
            self.descends(cursor),
            limits,
            &load,
            &mut verified,
        )
    }

    fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream> {
        let Some(data) = self.objects.get(sha256) else {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectMissing,
                "no object for this digest",
            ));
        };
        if data.len() as u64 > max_bytes {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectTooLarge,
                format!(
                    "declared length {} exceeds max_bytes {max_bytes}",
                    data.len()
                ),
            ));
        }
        Ok(FetchStream::new(
            Box::new(std::io::Cursor::new(data.clone())),
            data.len() as u64,
            sha256.to_owned(),
        ))
    }
}

/// Fan-out composition: writes go to every connector, reads come from the
/// one designated authority.
pub struct FanOut {
    stores: Vec<Box<dyn Store>>,
    authority: String,
}

impl FanOut {
    /// Compose connectors; `authority` must name one of their ids.
    pub fn new(stores: Vec<Box<dyn Store>>, authority: impl Into<String>) -> Self {
        Self {
            stores,
            authority: authority.into(),
        }
    }

    /// Append to every connector, returning each ack set by connector id.
    /// The record authority's ack set is the visibility boundary; other
    /// results never stand in for it.
    pub fn append_all(&mut self, batch: &[BatchLine]) -> Vec<(String, Result<Vec<EventAck>>)> {
        self.stores
            .iter_mut()
            .map(|store| (store.connector_id().to_owned(), store.append(batch)))
            .collect()
    }

    /// The read authority connector.
    pub fn authority_store(&self) -> Result<&dyn Store> {
        self.stores
            .iter()
            .find(|store| store.connector_id() == self.authority)
            .map(|store| store.as_ref() as &dyn Store)
            .ok_or_else(|| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "read authority is not configured",
                )
            })
    }

    /// Head cursor of the read authority.
    pub fn head(&self) -> Result<Cursor> {
        self.authority_store()?.head()
    }

    /// Read one page from the read authority.
    pub fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        self.authority_store()?.read_from(cursor, limits)
    }

    /// Fetch one object from the read authority.
    pub fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream> {
        self.authority_store()?.fetch_object(sha256, max_bytes)
    }
}

/// Per-head read cache for [`GitStore`]: shard inventory and sizes are
/// discovered once per head, and verified prefixes stay verified while
/// paging, so a sequential tail loads each shard's bytes at most once
/// (plus one verification load on resume) instead of reloading every
/// shard for every page.
#[derive(Default)]
struct GitCache {
    head: String,
    paths: Vec<String>,
    sizes: BTreeMap<String, u64>,
    verified: std::collections::HashSet<(String, u64, String)>,
    descends: std::collections::HashMap<(String, String), bool>,
}

/// Git least-common-denominator connector (read side).
///
/// Shards are read from git objects at one pinned ref, never from a working
/// tree. Appends refuse in this slice: git publication (spool, flock,
/// ancestry ack) is runner work, and a refused append keeps the spool
/// upstream instead of pretending durability.
pub struct GitStore {
    id: String,
    role: Role,
    repo: PathBuf,
    git_ref: String,
    shard_roots: Vec<String>,
    evidence_root: Option<PathBuf>,
    cache: std::cell::RefCell<GitCache>,
}

impl GitStore {
    /// Read shards under `shard_roots` from `git_ref` in `repo`.
    pub fn new(
        id: impl Into<String>,
        role: Role,
        repo: PathBuf,
        git_ref: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            role,
            repo,
            git_ref: git_ref.into(),
            shard_roots: vec!["ledger".to_owned(), "ledger-recovery".to_owned()],
            evidence_root: None,
            cache: std::cell::RefCell::new(GitCache::default()),
        }
    }

    /// Evidence archive root for [`Store::fetch_object`].
    pub fn with_evidence_root(mut self, root: PathBuf) -> Self {
        self.evidence_root = Some(root);
        self
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new("git");
        clear_git_env(&mut command);
        let output = command
            .arg("-C")
            .arg(&self.repo)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                StoreRefusal::new(RefusalClass::Unavailable, format!("git unavailable: {e}"))
            })?;
        if !output.status.success() {
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                format!(
                    "git {} failed: {}",
                    args.first().unwrap_or(&""),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ));
        }
        Ok(output.stdout)
    }

    fn head_commit(&self) -> Result<String> {
        let out = self.git(&["rev-parse", &format!("{}^{{commit}}", self.git_ref)])?;
        Ok(String::from_utf8_lossy(&out).trim().to_owned())
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        if ancestor.is_empty() {
            return true;
        }
        let mut command = Command::new("git");
        clear_git_env(&mut command);
        command
            .arg("-C")
            .arg(&self.repo)
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    fn shard_paths(&self, head: &str) -> Result<Vec<String>> {
        let mut args: Vec<String> = vec![
            "ls-tree".into(),
            "-r".into(),
            "-z".into(),
            "--name-only".into(),
            head.to_owned(),
            "--".into(),
        ];
        args.extend(self.shard_roots.iter().cloned());
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.git(&arg_refs)?;
        let mut paths: Vec<String> = out
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .filter(|path| is_shard_path(path))
            .collect();
        paths.sort();
        Ok(paths)
    }

    fn shard_bytes(&self, head: &str, paths: &[String]) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut shards = BTreeMap::new();
        for path in paths {
            let bytes = self.git(&["cat-file", "blob", &format!("{head}:{path}")])?;
            shards.insert(path.clone(), bytes);
        }
        Ok(shards)
    }

    fn shard_size(&self, head: &str, path: &str) -> Result<u64> {
        let out = self.git(&["cat-file", "-s", &format!("{head}:{path}")])?;
        String::from_utf8_lossy(&out)
            .trim()
            .parse::<u64>()
            .map_err(|_| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("git cat-file -s failed for {path}"),
                )
            })
    }

    /// `(head, paths, sizes)` for the current head, discovered once and
    /// reused while the head stands.
    fn inventory(&self) -> Result<(String, Vec<String>, BTreeMap<String, u64>)> {
        let head = self.head_commit()?;
        {
            let cache = self.cache.borrow();
            if cache.head == head && !cache.paths.is_empty() {
                return Ok((head, cache.paths.clone(), cache.sizes.clone()));
            }
        }
        let paths = self.shard_paths(&head)?;
        let mut sizes = BTreeMap::new();
        for path in &paths {
            sizes.insert(path.clone(), self.shard_size(&head, path)?);
        }
        let mut cache = self.cache.borrow_mut();
        if cache.head != head {
            cache.verified.clear();
            cache.descends.clear();
        }
        cache.head = head.clone();
        cache.paths = paths.clone();
        cache.sizes = sizes.clone();
        Ok((head, paths, sizes))
    }

    fn descends_cached(&self, cursor_head: &str, head: &str) -> bool {
        let key = (cursor_head.to_owned(), head.to_owned());
        if let Some(value) = self.cache.borrow().descends.get(&key) {
            return *value;
        }
        let value = self.is_ancestor(cursor_head, head);
        self.cache.borrow_mut().descends.insert(key, value);
        value
    }
}

/// Whether `path` names a ledger shard (`YYYY-MM[.part-NNNN].jsonl` under
/// a team/host directory, or a recovery shard under a month directory).
pub fn is_shard_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let Some(file) = parts.last() else {
        return false;
    };
    let Some(stem) = file.strip_suffix(".jsonl") else {
        return false;
    };
    let is_month = |text: &str| {
        text.len() == 7
            && text.as_bytes()[4] == b'-'
            && text
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || b.is_ascii_digit())
    };
    let month_like = match stem.split_once(".part-") {
        Some((month, part)) => {
            is_month(month) && part.len() == 4 && part.bytes().all(|b| b.is_ascii_digit())
        }
        None => is_month(stem),
    };
    if !month_like {
        // Recovery shards carry an opaque file name under a month directory.
        return parts.len() >= 5 && is_month(parts[parts.len() - 2]);
    }
    parts.len() >= 4
}

impl Store for GitStore {
    fn role(&self) -> Role {
        self.role
    }

    fn connector_id(&self) -> &str {
        &self.id
    }

    fn append(&mut self, batch: &[BatchLine]) -> Result<Vec<EventAck>> {
        Ok(batch
            .iter()
            .map(|line| EventAck {
                event_id: line.event_id.clone(),
                status: AckStatus::Refused {
                    class: RefusalClass::BadRequest,
                    message: "git connector is read-only in this slice; event stays spooled"
                        .to_owned(),
                },
            })
            .collect())
    }

    fn head(&self) -> Result<Cursor> {
        let head = self.head_commit()?;
        let paths = self.shard_paths(&head)?;
        let shards_bytes = self.shard_bytes(&head, &paths)?;
        let shards = shards_bytes
            .iter()
            .map(|(path, bytes)| {
                (
                    path.clone(),
                    ShardPos {
                        offset: bytes.len() as u64,
                        prefix_sha256: sha256_of(bytes),
                    },
                )
            })
            .collect();
        Ok(Cursor {
            authority: self.id.clone(),
            head,
            shards,
        })
    }

    fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        let (head, paths, sizes) = self.inventory()?;
        let descends = self.descends_cached(&cursor.head, &head);
        let load_head = head.clone();
        let load = |path: &str| -> Result<Vec<u8>> {
            self.git(&["cat-file", "blob", &format!("{load_head}:{path}")])
        };
        let mut verified = {
            let mut cache = self.cache.borrow_mut();
            if cache.head != head {
                cache.verified.clear();
            }
            std::mem::take(&mut cache.verified)
        };
        let page = tail_shards(
            &self.id,
            &head,
            &paths,
            &sizes,
            cursor,
            descends,
            limits,
            &load,
            &mut verified,
        );
        self.cache.borrow_mut().verified = verified;
        page
    }

    fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream> {
        let Some(root) = &self.evidence_root else {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectMissing,
                "no evidence root configured",
            ));
        };
        // Objects live at run-evidence/<host>/<sha256>.json.zst; the host is
        // part of the address, so search the host directories.
        let evidence_dir = root.join("run-evidence");
        let mut found: Option<PathBuf> = None;
        if let Ok(hosts) = std::fs::read_dir(&evidence_dir) {
            for host in hosts.flatten() {
                let candidate = host.path().join(format!("{sha256}.json.zst"));
                if candidate.is_file() {
                    found = Some(candidate);
                    break;
                }
            }
        }
        let Some(path) = found else {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectMissing,
                "no object for this digest",
            ));
        };
        let compressed = std::fs::read(&path).map_err(|e| {
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("evidence unreadable: {e}"),
            )
        })?;
        // The stored object is zstd-compressed with an unknown expanded
        // length; decompress bounded by max_bytes (+1 probe) up front so the
        // declared length is known before streaming, per contract. An
        // object above the bound refuses before any byte is delivered.
        let data = decompress_bounded(&compressed, max_bytes)?;
        if sha256_of(&data) != sha256 {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectDigestMismatch,
                "evidence object sha256 differs",
            ));
        }
        let len = data.len() as u64;
        Ok(FetchStream::new(
            Box::new(std::io::Cursor::new(data)),
            len,
            sha256.to_owned(),
        ))
    }
}

/// Ceiling for one ledger shard part file: publishers roll to the
/// next part before a part crosses it (half the hard hosting refusal).
pub const SHARD_CEILING_BYTES: u64 = 48 * 1024 * 1024;

/// Canonical shard path for `part` of one month (part 0 is the
/// month's first file).
pub fn shard_part_path(team: &str, host: &str, month: &str, part: u32) -> String {
    if part == 0 {
        format!("ledger/{team}/{host}/{month}.jsonl")
    } else {
        format!("ledger/{team}/{host}/{month}.part-{part:04}.jsonl")
    }
}

/// Parse a canonical ledger shard path into (team, host, month, part).
pub fn parse_shard_part_path(path: &str) -> Option<(String, String, String, u32)> {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 4 || parts[0] != "ledger" {
        return None;
    }
    if parts[1].is_empty() || parts[2].is_empty() || parts[1] == ".." || parts[2] == ".." {
        return None;
    }
    let file = parts[3].strip_suffix(".jsonl")?;
    let (month, part) = match file.split_once(".part-") {
        Some((month, digits)) => {
            if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits == "0000"
            {
                return None;
            }
            (month, digits.parse().ok()?)
        }
        None => (file, 0),
    };
    let month_ok = month.len() == 7
        && month.as_bytes()[4] == b'-'
        && month
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 4 || b.is_ascii_digit());
    if !month_ok {
        return None;
    }
    Some((
        parts[1].to_owned(),
        parts[2].to_owned(),
        month.to_owned(),
        part,
    ))
}

/// Enumerate shard files under a filesystem root (both roots the git
/// connector reads), in path order.
pub fn list_shard_files(root: &std::path::Path) -> Vec<String> {
    let mut paths = Vec::new();
    fn walk(dir: &std::path::Path, prefix: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if path.is_dir() {
                walk(&path, &format!("{rel}/"), out);
            } else if is_shard_path(&rel) {
                out.push(rel);
            }
        }
    }
    for shard_root in ["ledger", "ledger-recovery"] {
        walk(
            &root.join(shard_root),
            &format!("{shard_root}/"),
            &mut paths,
        );
    }
    paths.sort();
    paths
}

/// Event id parsed from a stored line, for identity indexing without
/// full validation (malformed lines stay in shards, never indexed).
pub(crate) fn event_id_of_line(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    value
        .get("event_id")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

/// Local-filesystem connector: shards as plain files under a root,
/// appended with one `O_APPEND` write per line so concurrent
/// producers interleave whole lines and never tear one. Reads share
/// the lazy one-shard-at-a-time tail with every other connector.
/// Head tokens are `local-<total-bytes>`; ancestry is prefix
/// verification, exactly as for the git connector's read rules.
pub struct LocalStore {
    id: String,
    role: Role,
    root: PathBuf,
    by_id: BTreeMap<String, String>,
    evidence_root: Option<PathBuf>,
}

impl LocalStore {
    /// Open (creating if needed) a local store rooted at `root`,
    /// indexing identities from the shards already present.
    pub fn open(id: impl Into<String>, role: Role, root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root).map_err(|e| {
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("local store root {} unusable: {e}", root.display()),
            )
        })?;
        let mut store = Self {
            id: id.into(),
            role,
            root,
            by_id: BTreeMap::new(),
            evidence_root: None,
        };
        store.reindex()?;
        Ok(store)
    }

    /// Evidence archive root for [`Store::fetch_object`].
    pub fn with_evidence_root(mut self, root: PathBuf) -> Self {
        self.evidence_root = Some(root);
        self
    }

    /// The store root on disk.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    fn reindex(&mut self) -> Result<()> {
        self.by_id.clear();
        for rel in list_shard_files(&self.root) {
            let bytes = std::fs::read(self.root.join(&rel)).map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("local shard {rel} unreadable: {e}"),
                )
            })?;
            for line in String::from_utf8_lossy(&bytes).lines() {
                if let Some(event_id) = event_id_of_line(line) {
                    self.by_id
                        .entry(event_id)
                        .or_insert_with(|| line.to_owned());
                }
            }
        }
        Ok(())
    }

    fn head_token(&self, sizes: &BTreeMap<String, u64>) -> String {
        format!("local-{}", sizes.values().sum::<u64>())
    }

    fn sizes(&self) -> BTreeMap<String, u64> {
        list_shard_files(&self.root)
            .into_iter()
            .map(|rel| {
                let size = std::fs::metadata(self.root.join(&rel))
                    .map(|m| m.len())
                    .unwrap_or(0);
                (rel, size)
            })
            .collect()
    }

    /// Highest existing part path for `(team, host, month)` and its size.
    fn append_target(&self, team: &str, host: &str, month: &str) -> (String, u64) {
        let mut best: Option<(u32, String, u64)> = None;
        for rel in list_shard_files(&self.root) {
            if let Some((t, h, m, part)) = parse_shard_part_path(&rel) {
                if t == team && h == host && m == month {
                    let size = std::fs::metadata(self.root.join(&rel))
                        .map(|meta| meta.len())
                        .unwrap_or(0);
                    if best.as_ref().is_none_or(|(p, _, _)| part >= *p) {
                        best = Some((part, rel, size));
                    }
                }
            }
        }
        match best {
            Some((_part, rel, size)) => (rel, size),
            None => (shard_part_path(team, host, month, 0), 0),
        }
    }

    fn append_line_bytes(&self, rel: &str, line: &str) -> Result<()> {
        use std::io::Write;
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("local shard parent uncreatable: {e}"),
                )
            })?;
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("local shard {rel} unopenable: {e}"),
                )
            })?;
        let mut payload = line.as_bytes().to_vec();
        payload.push(b'\n');
        file.write_all(&payload).map_err(|e| {
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("local shard {rel} write failed: {e}"),
            )
        })
    }
}

/// (team, host, month) routing for one event line, from the parsed
/// envelope; refusal text when a routing field is unusable.
fn route_of(line: &str) -> std::result::Result<(String, String, String), String> {
    let event = crate::event::parse_line(line).map_err(|r| format!("{r}"))?;
    let clean = |key: &str| -> std::result::Result<String, String> {
        match event.get_str(key) {
            Some(value) if crate::publish::valid_route_component(value) => Ok(value.to_owned()),
            _ => Err(format!("event has no usable {key} for shard routing")),
        }
    };
    let team = clean("team")?;
    let host = clean("host")?;
    let emitted = event.get_str("emitted_at").unwrap_or("");
    let month = emitted.get(..7).filter(|m| crate::publish::valid_month(m));
    match month {
        Some(month) => Ok((team, host, month.to_owned())),
        None => Err("event has no usable emitted_at month for shard routing".to_owned()),
    }
}

impl Store for LocalStore {
    fn role(&self) -> Role {
        self.role
    }

    fn connector_id(&self) -> &str {
        &self.id
    }

    fn append(&mut self, batch: &[BatchLine]) -> Result<Vec<EventAck>> {
        let refused = |id: &str, message: String| EventAck {
            event_id: id.to_owned(),
            status: AckStatus::Refused {
                class: RefusalClass::BadRequest,
                message,
            },
        };
        let mut acks = Vec::with_capacity(batch.len());
        for line in batch {
            match self.by_id.get(&line.event_id) {
                Some(existing) if *existing == line.line => {
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Duplicate,
                    });
                    continue;
                }
                Some(_) => {
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Refused {
                            class: RefusalClass::ConflictingEventId,
                            message: format!(
                                "event_id {} already stored with different bytes",
                                line.event_id
                            ),
                        },
                    });
                    continue;
                }
                None => {}
            }
            let (team, host, month) = match route_of(&line.line) {
                Ok(route) => route,
                Err(message) => {
                    acks.push(refused(&line.event_id, message));
                    continue;
                }
            };
            let (mut rel, mut size) = self.append_target(&team, &host, &month);
            let width = line.line.len() as u64 + 1;
            if width > SHARD_CEILING_BYTES {
                acks.push(refused(
                    &line.event_id,
                    format!("one row is {width} bytes, over the shard ceiling"),
                ));
                continue;
            }
            if size + width > SHARD_CEILING_BYTES {
                let next = parse_shard_part_path(&rel).map_or(1, |(_, _, _, p)| p + 1);
                rel = shard_part_path(&team, &host, &month, next);
                size = 0;
            }
            match self.append_line_bytes(&rel, &line.line) {
                Ok(()) => {
                    let _ = size;
                    self.by_id.insert(line.event_id.clone(), line.line.clone());
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Stored,
                    });
                }
                Err(error) => {
                    acks.push(EventAck {
                        event_id: line.event_id.clone(),
                        status: AckStatus::Refused {
                            class: error.class,
                            message: error.message.clone(),
                        },
                    });
                }
            }
        }
        Ok(acks)
    }

    fn head(&self) -> Result<Cursor> {
        let sizes = self.sizes();
        let mut shards = BTreeMap::new();
        for rel in list_shard_files(&self.root) {
            let bytes = std::fs::read(self.root.join(&rel)).map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("local shard {rel} unreadable: {e}"),
                )
            })?;
            shards.insert(
                rel,
                ShardPos {
                    offset: bytes.len() as u64,
                    prefix_sha256: sha256_of(&bytes),
                },
            );
        }
        Ok(Cursor {
            authority: self.id.clone(),
            head: self.head_token(&sizes),
            shards,
        })
    }

    fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        let paths = list_shard_files(&self.root);
        let sizes = self.sizes();
        let head = self.head_token(&sizes);
        let root = self.root.clone();
        let load = |path: &str| -> Result<Vec<u8>> {
            std::fs::read(root.join(path)).map_err(|e| {
                StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("local shard {path} unreadable: {e}"),
                )
            })
        };
        // Local appends are fast-forwards by construction; a cursor
        // minted under another authority never descends.
        let descends = cursor.head.is_empty() || cursor.authority == self.id;
        let mut verified = std::collections::HashSet::new();
        tail_shards(
            &self.id,
            &head,
            &paths,
            &sizes,
            cursor,
            descends,
            limits,
            &load,
            &mut verified,
        )
    }

    fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream> {
        let git = GitStore::new(self.id.clone(), self.role, self.root.clone(), "HEAD");
        let git = match &self.evidence_root {
            Some(root) => git.with_evidence_root(root.clone()),
            None => git,
        };
        git.fetch_object(sha256, max_bytes)
    }
}

/// Hard ceiling for one wire line, whatever hello negotiates:
/// the reader accumulates a whole line in memory, so an
/// unbounded negotiated `max_line_bytes` must never become an
/// unbounded allocation. This was the fixed reader cap before
/// it became negotiated; negotiation can only lower it.
const MAX_WIRE_LINE_BYTES: u64 = 67_108_864;

/// Negotiated bounds from the wire `hello` exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireLimits {
    /// `max_events_per_append`.
    pub max_events_per_append: u64,
    /// `max_append_bytes`.
    pub max_append_bytes: u64,
    /// `max_events_per_read`.
    pub max_events_per_read: u64,
    /// `max_read_bytes`.
    pub max_read_bytes: u64,
    /// `max_line_bytes`.
    pub max_line_bytes: u64,
    /// `max_event_line_bytes`.
    pub max_event_line_bytes: u64,
    /// `max_object_bytes`.
    pub max_object_bytes: u64,
}

impl WireLimits {
    fn from_json(value: &serde_json::Value) -> Result<Self> {
        let get = |key: &str| -> Result<u64> {
            value
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| {
                    StoreRefusal::new(
                        RefusalClass::BadRequest,
                        format!("wire hello limits missing {key}"),
                    )
                })
        };
        Ok(Self {
            max_events_per_append: get("max_events_per_append")?,
            max_append_bytes: get("max_append_bytes")?,
            max_events_per_read: get("max_events_per_read")?,
            max_read_bytes: get("max_read_bytes")?,
            max_line_bytes: get("max_line_bytes")?.min(MAX_WIRE_LINE_BYTES),
            max_event_line_bytes: get("max_event_line_bytes")?,
            max_object_bytes: get("max_object_bytes")?,
        })
    }
}

fn b64_decode(text: &str) -> std::result::Result<Vec<u8>, String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [255_u8; 256];
    for (i, b) in ALPHABET.iter().enumerate() {
        table[*b as usize] = i as u8;
    }
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length".to_owned());
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks(4) {
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        if pad > 2 || (pad > 0 && &chunk[4 - pad..] != vec![b'='; pad].as_slice()) {
            return Err("invalid base64 padding".to_owned());
        }
        let mut acc: u32 = 0;
        for (i, b) in chunk.iter().enumerate() {
            let value = if *b == b'=' {
                0
            } else {
                let digit = table[*b as usize];
                if digit == 255 {
                    return Err("invalid base64 character".to_owned());
                }
                u32::from(digit)
            };
            acc |= value << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

fn refusal_from_wire(value: &serde_json::Value) -> StoreRefusal {
    let class = match value.get("class").and_then(|v| v.as_str()) {
        Some("unavailable") => RefusalClass::Unavailable,
        Some("auth") => RefusalClass::Auth,
        Some("rate-limited") => RefusalClass::RateLimited,
        Some("version-unsupported") => RefusalClass::VersionUnsupported,
        Some("conflicting-event-id") => RefusalClass::ConflictingEventId,
        Some("cursor-invalid") => RefusalClass::CursorInvalid,
        Some("store-rewrite") => RefusalClass::StoreRewrite,
        Some("object-missing") => RefusalClass::ObjectMissing,
        Some("object-too-large") => RefusalClass::ObjectTooLarge,
        Some("object-digest-mismatch") => RefusalClass::ObjectDigestMismatch,
        _ => RefusalClass::BadRequest,
    };
    let message = value
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("wire refusal")
        .to_owned();
    StoreRefusal::new(class, message)
}

fn cursor_to_json(cursor: &Cursor) -> serde_json::Value {
    let shards: serde_json::Map<String, serde_json::Value> = cursor
        .shards
        .iter()
        .map(|(path, pos)| {
            (
                path.clone(),
                serde_json::json!({"offset": pos.offset, "prefix_sha256": pos.prefix_sha256}),
            )
        })
        .collect();
    serde_json::json!({"authority": cursor.authority, "head": cursor.head, "shards": shards})
}

fn cursor_from_json(value: &serde_json::Value) -> Result<Cursor> {
    let bad = || StoreRefusal::new(RefusalClass::BadRequest, "wire cursor is malformed");
    let authority = value
        .get("authority")
        .and_then(|v| v.as_str())
        .ok_or_else(bad)?
        .to_owned();
    let head = value
        .get("head")
        .and_then(|v| v.as_str())
        .ok_or_else(bad)?
        .to_owned();
    let mut shards = BTreeMap::new();
    if let Some(map) = value.get("shards").and_then(|v| v.as_object()) {
        for (path, pos) in map {
            shards.insert(
                path.clone(),
                ShardPos {
                    offset: pos
                        .get("offset")
                        .and_then(serde_json::Value::as_u64)
                        .ok_or_else(bad)?,
                    prefix_sha256: pos
                        .get("prefix_sha256")
                        .and_then(|v| v.as_str())
                        .ok_or_else(bad)?
                        .to_owned(),
                },
            );
        }
    }
    Ok(Cursor {
        authority,
        head,
        shards,
    })
}

/// Subprocess connector speaking `ci-hub-store-wire/v1`.
///
/// One long-lived child, strictly sequential JSONL requests. The
/// connector honours negotiated limits by splitting batches before
/// sending; an event line above the negotiated bound refuses
/// locally with `bad-request` and is never sent (it stays spooled
/// upstream, per contract §3.1).
/// Per-request wire deadline: a silent or dribbling plugin is a
/// refused connector, never an unbounded wait.
const WIRE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Kill a wire plugin child and, on Unix, its whole process
/// group. The direct child may be a launcher shim that forked
/// the real plugin; killing only the shim leaves the plugin
/// alive holding the pipes. The group is the one created for
/// this child at spawn (`process_group(0)`, so its id is the
/// child's pid, and the child is not reaped before this call).
fn kill_wire_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        if pid > 0 {
            // SAFETY: kill(2) has no memory-safety preconditions;
            // the negative pid targets exactly the process group
            // spawned for this connector. The no-reuse argument
            // assumes the host process keeps the default SIGCHLD
            // disposition: with SIGCHLD set to SIG_IGN the child
            // would auto-reap and its pid/pgid could be reused
            // before this call. Nothing in this crate or binary
            // sets that disposition.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
    let _ = child.kill();
}

struct WireSession {
    child: std::process::Child,
    reader: Option<std::thread::JoinHandle<()>>,
    stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    next_id: u64,
    poisoned: bool,
}

/// A live wire connector with negotiated limits. Reads borrow the
/// session through interior mutability: the protocol is strictly
/// sequential, so one borrow at a time is the whole discipline.
pub struct WireStore {
    id: String,
    role: Role,
    session: std::cell::RefCell<WireSession>,
    limits: WireLimits,
    // Live per-line cap shared with the reader thread: seeded
    // with the pre-negotiation default, then set to the
    // negotiated max_line_bytes when hello completes.
    line_cap: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl WireStore {
    /// Spawn `argv` and negotiate `hello` for `role`.
    pub fn spawn(id: impl Into<String>, role: Role, argv: &[String]) -> Result<Self> {
        let unavailable = |e: std::io::Error| {
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("wire connector spawn failed: {e}"),
            )
        };
        let (program, rest) = argv
            .split_first()
            .ok_or_else(|| StoreRefusal::new(RefusalClass::BadRequest, "wire command is empty"))?;
        let mut command = Command::new(program);
        // The plugin may do its own git work; it must not inherit a
        // caller-shell GIT_DIR pointing at some other repository.
        clear_git_env(&mut command);
        #[cfg(unix)]
        {
            // Own process group (not the terminal's foreground
            // group): the plugin is a pipe-only protocol child,
            // so it must not receive terminal job-control
            // signals; its lifecycle is the pipes plus
            // kill_wire_child. Group leadership is also what
            // lets a kill reach the real plugin behind a
            // launcher shim.
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .args(rest)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(unavailable)?;
        let stdin = child.stdin.take().expect("stdin piped");
        let mut stdout = std::io::BufReader::new(child.stdout.take().expect("stdout piped"));
        // Bounded queue: at most two unread response lines wait
        // here (plus the one the reader is accumulating), so a
        // flooding or never-newline plugin backs up against the
        // pipe instead of piling lines into memory between
        // requests. The protocol is strictly sequential, so a
        // small queue costs nothing.
        let (tx, lines) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(2);
        let line_cap = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(MAX_WIRE_LINE_BYTES));
        let reader_cap = line_cap.clone();
        let reader = std::thread::spawn(move || {
            use std::io::BufRead;
            // Ceiling per line is the negotiated max_line_bytes
            // (seeded with the pre-hello default and updated when
            // hello completes): a plugin that never sends a
            // newline cannot grow this buffer past that bound; an
            // over-long line still arrives (truncated at the cap)
            // and the session refuses it by name.
            'lines: loop {
                let mut buf: Vec<u8> = Vec::new();
                loop {
                    match stdout.fill_buf() {
                        // EOF: deliver any unterminated final line
                        // below; the empty next pass ends the loop.
                        Ok([]) => break,
                        Ok(chunk) => {
                            // Load the cap here, after fill_buf
                            // returns: the negotiated value lands
                            // while the reader is parked in that
                            // fill_buf for the first post-hello
                            // chunk, and even that chunk must be
                            // bounded by the negotiated cap.
                            let max_wire_line =
                                reader_cap.load(std::sync::atomic::Ordering::Relaxed);
                            let cap = usize::try_from(max_wire_line).unwrap_or(usize::MAX);
                            let room = cap.saturating_add(2).saturating_sub(buf.len());
                            match chunk.iter().position(|b| *b == b'\n') {
                                Some(pos) => {
                                    let take = (pos + 1).min(room);
                                    buf.extend_from_slice(&chunk[..take]);
                                    stdout.consume(pos + 1);
                                    break;
                                }
                                None => {
                                    let take = room.min(chunk.len());
                                    buf.extend_from_slice(&chunk[..take]);
                                    let consumed = chunk.len();
                                    stdout.consume(consumed);
                                    if buf.len() as u64 > max_wire_line.saturating_add(1) {
                                        // Over-long line: deliver what
                                        // we have; the session refuses
                                        // it by name and poisons.
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            break 'lines;
                        }
                    }
                }
                if buf.is_empty() {
                    break;
                }
                if tx.send(Ok(buf)).is_err() {
                    break;
                }
            }
        });
        let mut store = Self {
            id: id.into(),
            role,
            session: std::cell::RefCell::new(WireSession {
                child,
                reader: Some(reader),
                stdin: Some(stdin),
                lines,
                next_id: 0,
                poisoned: false,
            }),
            limits: WireLimits {
                max_events_per_append: 1000,
                max_append_bytes: 67_108_864,
                max_events_per_read: 1000,
                max_read_bytes: 16_777_216,
                max_line_bytes: MAX_WIRE_LINE_BYTES,
                max_event_line_bytes: 67_108_864,
                max_object_bytes: 50_331_648,
            },
            line_cap,
        };
        let hello = store.request(serde_json::json!({
            "op": "hello",
            "protocol": "ci-hub-store-wire/v1",
            "role": role.as_wire(),
            "client": format!("local-ci-hub/{}", env!("CARGO_PKG_VERSION")),
        }))?;
        let version = hello.get("protocol").and_then(|v| v.as_str()).unwrap_or("");
        if version != "ci-hub-store-wire/v1" {
            return Err(StoreRefusal::new(
                RefusalClass::VersionUnsupported,
                format!("wire hello answered unsupported protocol {version:?}"),
            ));
        }
        if hello.get("role").and_then(|v| v.as_str()) != Some(role.as_wire()) {
            return Err(StoreRefusal::new(
                RefusalClass::BadRequest,
                "wire hello role mismatch",
            ));
        }
        store.limits = WireLimits::from_json(hello.get("limits").ok_or_else(|| {
            StoreRefusal::new(RefusalClass::BadRequest, "wire hello missing limits")
        })?)?;
        store.line_cap.store(
            store.limits.max_line_bytes,
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(store)
    }

    /// The negotiated limits.
    pub fn limits(&self) -> WireLimits {
        self.limits
    }

    /// Mark the session unusable: after a protocol error the byte
    /// stream can no longer be trusted to be aligned to requests,
    /// so every later call refuses by name instead of guessing.
    fn poison(&self) {
        self.session.borrow_mut().poisoned = true;
    }

    /// Poison, and kill the child so a stream still in flight (a
    /// fetch body the client has stopped consuming) cannot pile
    /// up against a full pipe behind our back.
    fn poison_and_kill(&self) {
        let mut session = self.session.borrow_mut();
        session.poisoned = true;
        kill_wire_child(&mut session.child);
    }

    fn send_line(&self, line: &str) -> Result<()> {
        if self.session.borrow().poisoned {
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire session is poisoned by an earlier timeout or protocol error",
            ));
        }
        if line.len() as u64 + 1 > self.limits.max_line_bytes {
            return Err(StoreRefusal::new(
                RefusalClass::BadRequest,
                "wire request line exceeds the negotiated max_line_bytes",
            ));
        }
        // The write runs on a helper thread that OWNS stdin for the
        // call and returns it through the done channel: a plugin
        // that stops reading fills the pipe (~64 KiB) and would
        // block a direct write forever; the deadline turns that into
        // a refusal, the child is killed, and the blocked writer
        // dies with it (its handle is simply never reclaimed).
        let stdin = {
            let mut session = self.session.borrow_mut();
            match session.stdin.take() {
                Some(stdin) => stdin,
                None => {
                    return Err(StoreRefusal::new(
                        RefusalClass::Unavailable,
                        "wire session stdin already moved (poisoned)",
                    ))
                }
            }
        };
        let mut payload = line.as_bytes().to_vec();
        payload.push(b'\n');
        let (done_tx, done_rx) =
            std::sync::mpsc::sync_channel::<std::io::Result<std::process::ChildStdin>>(1);
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            let mut stdin = stdin;
            let result = stdin
                .write_all(&payload)
                .and_then(|()| stdin.flush())
                .map(|()| stdin);
            let _ = done_tx.send(result);
        });
        match done_rx.recv_timeout(WIRE_REQUEST_TIMEOUT) {
            Ok(Ok(stdin)) => {
                self.session.borrow_mut().stdin = Some(stdin);
                let _ = writer.join();
                Ok(())
            }
            Ok(Err(e)) => {
                self.session.borrow_mut().poisoned = true;
                Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("wire write failed: {e}"),
                ))
            }
            Err(_) => {
                let mut session = self.session.borrow_mut();
                session.poisoned = true;
                kill_wire_child(&mut session.child);
                Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire write timed out; connector killed",
                ))
            }
        }
    }

    fn read_line(&self) -> Result<String> {
        let received = {
            let mut session = self.session.borrow_mut();
            if session.poisoned {
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire session is poisoned by an earlier timeout or protocol error",
                ));
            }
            let received = session.lines.recv_timeout(WIRE_REQUEST_TIMEOUT);
            if received.is_err() {
                session.poisoned = true;
                kill_wire_child(&mut session.child);
            }
            received
        };
        let bytes = match received {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                self.session.borrow_mut().poisoned = true;
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("wire read failed: {e}"),
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire request timed out; connector killed",
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.session.borrow_mut().poisoned = true;
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire connector closed the connection",
                ));
            }
        };
        if bytes.len() as u64 > self.limits.max_line_bytes.saturating_add(1) {
            let mut session = self.session.borrow_mut();
            session.poisoned = true;
            kill_wire_child(&mut session.child);
            return Err(StoreRefusal::new(
                RefusalClass::BadRequest,
                "wire response line exceeds the negotiated max_line_bytes",
            ));
        }
        if bytes.is_empty() {
            self.session.borrow_mut().poisoned = true;
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire connector closed the connection",
            ));
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => {
                self.poison_and_kill();
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("wire response line is not UTF-8: {e}"),
                ));
            }
        };
        Ok(text.trim_end_matches(['\n', '\r']).to_owned())
    }

    fn request(&self, mut body: serde_json::Value) -> Result<serde_json::Value> {
        let id = {
            let mut session = self.session.borrow_mut();
            session.next_id += 1;
            session.next_id.to_string()
        };
        body["id"] = serde_json::json!(id);
        let line = serde_json::to_string(&body).map_err(|e| {
            StoreRefusal::new(
                RefusalClass::BadRequest,
                format!("request not serializable: {e}"),
            )
        })?;
        self.send_line(&line)?;
        let raw = self.read_line()?;
        let value: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(e) => {
                self.session.borrow_mut().poisoned = true;
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("wire response is not JSON: {e}"),
                ));
            }
        };
        if value.get("id").and_then(|v| v.as_str()) != Some(id.as_str()) {
            self.session.borrow_mut().poisoned = true;
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire response id mismatch; connection is unusable",
            ));
        }
        if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            Ok(value)
        } else {
            Err(refusal_from_wire(&value))
        }
    }
}

impl Drop for WireStore {
    fn drop(&mut self) {
        let mut session = self.session.borrow_mut();
        kill_wire_child(&mut session.child);
        let _ = session.child.wait();
        // The reader thread is deliberately detached, never joined:
        // a double-forking launcher shim can leave the real plugin
        // orphaned holding stdout open after our direct child dies,
        // and a join would then hang Drop forever. The reader exits
        // on its own at EOF or when the dropped channel receiver
        // rejects its next line; at worst it idles in read() until
        // process exit. One thread per store, no shared state.
        drop(session.reader.take());
    }
}

impl Store for WireStore {
    fn role(&self) -> Role {
        self.role
    }

    fn connector_id(&self) -> &str {
        &self.id
    }

    fn append(&mut self, batch: &[BatchLine]) -> Result<Vec<EventAck>> {
        // Split accounting counts the whole request line, not bare
        // event lines: each event travels as a serialized
        // {"event_id":...,"line":...} object inside the
        // {"id":...,"op":"append","events":[...]} wrapper. Counting
        // only the escaped line undercounts by the id, the keys and
        // the wrapper, so a strict connector would refuse the same
        // chunk on every retry and wedge the spool. The estimate
        // (a maximal-width id, one comma per event, which also
        // covers the trailing newline) is never below the bytes
        // actually sent.
        let request_overhead = serde_json::to_string(&serde_json::json!({
            "id": "00000000000000000000", "op": "append", "events": [],
        }))
        .map(|s| s.len() as u64)
        .unwrap_or(u64::MAX);
        let request_bound = self.limits.max_append_bytes.min(self.limits.max_line_bytes);
        let wrapped_len = |line: &BatchLine| -> u64 {
            serde_json::to_string(&serde_json::json!({
                "event_id": line.event_id, "line": line.line,
            }))
            .map(|s| s.len() as u64)
            .unwrap_or(u64::MAX)
        };
        // Precheck EVERY event before anything is sent: an event
        // whose own wrapped request cannot fit the bound refuses
        // here by name, so it can never abort a later chunk after
        // earlier chunks were stored (dropping their acks) on
        // every retry. The rest of the batch still sends.
        let mut results: Vec<Option<EventAck>> = vec![None; batch.len()];
        let mut pending: Vec<usize> = Vec::new();
        for (index, line) in batch.iter().enumerate() {
            let escaped_len = serde_json::to_string(&line.line)
                .map(|s| s.len() as u64)
                .unwrap_or(u64::MAX);
            let refused = |message: String| EventAck {
                event_id: line.event_id.clone(),
                status: AckStatus::Refused {
                    class: RefusalClass::BadRequest,
                    message,
                },
            };
            if escaped_len > self.limits.max_event_line_bytes {
                results[index] = Some(refused(
                    "event line exceeds the negotiated max_event_line_bytes; refused before send"
                        .to_owned(),
                ));
            } else if request_overhead
                .saturating_add(wrapped_len(line))
                .saturating_add(1)
                > request_bound
            {
                results[index] = Some(refused(format!(
                    "event {} exceeds the negotiated append bound once wrapped (event_id and request counted); refused before send",
                    line.event_id
                )));
            } else {
                pending.push(index);
            }
        }
        let mut start = 0_usize;
        while start < pending.len() {
            let mut end = start;
            let mut bytes: u64 = request_overhead;
            while end < pending.len() {
                let item = &batch[pending[end]];
                let width = wrapped_len(item).saturating_add(1);
                if end > start
                    && ((end - start) as u64 >= self.limits.max_events_per_append
                        || bytes + width > request_bound)
                {
                    break;
                }
                bytes += width;
                end += 1;
            }
            let chunk = &pending[start..end];
            let events: Vec<serde_json::Value> = chunk
                .iter()
                .map(
                    |i| serde_json::json!({"event_id": batch[*i].event_id, "line": batch[*i].line}),
                )
                .collect();
            let response = self.request(serde_json::json!({"op": "append", "events": events}))?;
            let acks = match response.get("acks").and_then(|v| v.as_array()) {
                Some(acks) => acks,
                None => {
                    self.poison();
                    return Err(StoreRefusal::new(
                        RefusalClass::Unavailable,
                        "wire append acks missing; connection is unusable",
                    ));
                }
            };
            if acks.len() != chunk.len() {
                self.poison();
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire append ack count differs from the batch; connection is unusable",
                ));
            }
            for (slot, ack) in chunk.iter().zip(acks.iter()) {
                if ack.get("event_id").and_then(|v| v.as_str())
                    != Some(batch[*slot].event_id.as_str())
                {
                    self.poison();
                    return Err(StoreRefusal::new(
                        RefusalClass::Unavailable,
                        "wire ack event_id does not name the event it answers; connection is unusable",
                    ));
                }
                let status = match ack.get("status").and_then(|v| v.as_str()) {
                    Some("stored") => AckStatus::Stored,
                    Some("duplicate") => AckStatus::Duplicate,
                    _ => {
                        let refusal = refusal_from_wire(ack);
                        AckStatus::Refused {
                            class: refusal.class,
                            message: refusal.message,
                        }
                    }
                };
                results[*slot] = Some(EventAck {
                    event_id: batch[*slot].event_id.clone(),
                    status,
                });
            }
            start = end;
        }
        Ok(results
            .into_iter()
            .map(|ack| ack.expect("every slot acked"))
            .collect())
    }

    fn head(&self) -> Result<Cursor> {
        self.wire_head()
    }

    fn read_from(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        self.read_page(cursor, limits)
    }

    fn fetch_object(&self, sha256: &str, max_bytes: u64) -> Result<FetchStream> {
        // The trait streams; the wire fetch completes into memory
        // here (bounded by the negotiated cap), then streams from it.
        let data = self.fetch(sha256, max_bytes)?;
        let len = data.len() as u64;
        Ok(FetchStream::new(
            Box::new(std::io::Cursor::new(data)),
            len,
            sha256.to_owned(),
        ))
    }
}

impl WireStore {
    /// `head()` over the mutable session (the trait's `head` is
    /// `&self`; the wire protocol is stateful, so callers that need
    /// wire reads use these inherent methods).
    pub fn wire_head(&self) -> Result<Cursor> {
        let response = self.request(serde_json::json!({"op": "head"}))?;
        let cursor = match response.get("cursor") {
            Some(cursor) => cursor,
            None => {
                self.poison();
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire head cursor missing; connection is unusable",
                ));
            }
        };
        cursor_from_json(cursor).inspect_err(|_| self.poison())
    }

    /// One `read_from` page over the mutable session.
    pub fn read_page(&self, cursor: &Cursor, limits: ReadLimits) -> Result<ReadPage> {
        let limit = limits
            .max_events
            .min(self.limits.max_events_per_read as usize);
        let response = self.request(serde_json::json!({
            "op": "read_from",
            "cursor": cursor_to_json(cursor),
            "limit": limit,
        }))?;
        let mut events = Vec::new();
        let malformed = |what: &str| {
            self.session.borrow_mut().poisoned = true;
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("wire read page malformed: {what}"),
            )
        };
        let list = response
            .get("events")
            .and_then(|v| v.as_array())
            .ok_or_else(|| malformed("events missing"))?;
        for event in list {
            let shard = event
                .get("shard")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| malformed("event shard missing"))?;
            let offset = event
                .get("offset")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| malformed("event offset missing"))?;
            let line = event
                .get("line")
                .and_then(|v| v.as_str())
                .ok_or_else(|| malformed("event line missing"))?;
            events.push(ShardEvent {
                shard: shard.to_owned(),
                offset,
                line: line.to_owned(),
            });
        }
        let cursor_reset = response
            .get("cursor_reset")
            .and_then(|v| v.get("reason"))
            .and_then(|v| v.as_str())
            .map(|reason| match reason {
                "prefix-mismatch" => ResetReason::PrefixMismatch,
                "shard-removed" => ResetReason::ShardRemoved,
                _ => ResetReason::HeadRewrite,
            });
        if events.len()
            > limits
                .max_events
                .min(self.limits.max_events_per_read as usize)
        {
            self.poison();
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire page exceeds the requested event limit; connection is unusable",
            ));
        }
        let page_bytes: u64 = events.iter().map(|e| e.line.len() as u64).sum();
        if page_bytes > limits.max_bytes.min(self.limits.max_read_bytes) {
            self.poison();
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire page exceeds the requested byte budget; connection is unusable",
            ));
        }
        let next = match response.get("next_cursor") {
            Some(next) => next,
            None => {
                self.poison();
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire next_cursor missing; connection is unusable",
                ));
            }
        };
        let next_cursor = cursor_from_json(next).inspect_err(|_| self.poison())?;
        let more = response
            .get("more")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| malformed("more missing"))?;
        Ok(ReadPage {
            events,
            next_cursor,
            more,
            cursor_reset,
        })
    }

    /// One bounded `fetch` over the mutable session, verified.
    pub fn fetch(&self, sha256: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let cap = max_bytes.min(self.limits.max_object_bytes);
        let id = {
            let mut session = self.session.borrow_mut();
            session.next_id += 1;
            session.next_id.to_string()
        };
        let request = serde_json::json!({
            "id": id, "op": "fetch", "sha256": sha256, "max_bytes": cap,
        });
        self.send_line(&serde_json::to_string(&request).expect("serializable"))?;
        let begin: serde_json::Value = match serde_json::from_str(&self.read_line()?) {
            Ok(value) => value,
            Err(e) => {
                self.session.borrow_mut().poisoned = true;
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    format!("wire fetch response is not JSON: {e}"),
                ));
            }
        };
        if begin.get("id").and_then(|v| v.as_str()) != Some(id.as_str()) {
            self.session.borrow_mut().poisoned = true;
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire response id mismatch; connection is unusable",
            ));
        }
        if begin.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(refusal_from_wire(&begin));
        }
        if begin.get("phase").and_then(|v| v.as_str()) != Some("begin") {
            self.poison_and_kill();
            return Err(StoreRefusal::new(
                RefusalClass::Unavailable,
                "wire fetch begin phase missing or unknown; connection is unusable",
            ));
        }
        let declared = match begin
            .get("declared_len")
            .and_then(serde_json::Value::as_u64)
        {
            Some(declared) => declared,
            None => {
                self.poison_and_kill();
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire fetch declared_len missing; connection is unusable",
                ));
            }
        };
        if declared > cap {
            // The body is already on its way; not consuming it
            // would leave the stream misaligned for the next call.
            self.poison_and_kill();
            return Err(StoreRefusal::new(
                RefusalClass::ObjectTooLarge,
                format!("declared length {declared} exceeds max_bytes {cap}"),
            ));
        }
        let mut data: Vec<u8> = Vec::new();
        // No-progress cap: each read_line has its own deadline,
        // so a plugin streaming empty chunks just inside it could
        // otherwise keep this fetch alive forever without ever
        // delivering a byte. A progressing one-byte trickle is
        // still bounded only by declared_len lines times that
        // deadline; an overall bound needs a minimum-throughput
        // term in the wire contract first (#2560).
        const MAX_CONSECUTIVE_EMPTY_FETCH_CHUNKS: usize = 3;
        let mut empty_chunks = 0_usize;
        loop {
            let line: serde_json::Value = match serde_json::from_str(&self.read_line()?) {
                Ok(value) => value,
                Err(e) => {
                    self.session.borrow_mut().poisoned = true;
                    return Err(StoreRefusal::new(
                        RefusalClass::Unavailable,
                        format!("wire fetch line is not JSON: {e}"),
                    ));
                }
            };
            if line.get("id").and_then(|v| v.as_str()) != Some(id.as_str()) {
                self.session.borrow_mut().poisoned = true;
                return Err(StoreRefusal::new(
                    RefusalClass::Unavailable,
                    "wire response id mismatch; connection is unusable",
                ));
            }
            match line.get("phase").and_then(|v| v.as_str()) {
                Some("chunk") => {
                    let b64 = match line.get("data_b64").and_then(|v| v.as_str()) {
                        Some(b64) => b64,
                        None => {
                            self.poison_and_kill();
                            return Err(StoreRefusal::new(
                                RefusalClass::Unavailable,
                                "wire fetch chunk data_b64 missing; connection is unusable",
                            ));
                        }
                    };
                    let decoded = match b64_decode(b64) {
                        Ok(decoded) => decoded,
                        Err(e) => {
                            self.poison_and_kill();
                            return Err(StoreRefusal::new(RefusalClass::ObjectDigestMismatch, e));
                        }
                    };
                    if decoded.len() > 1024 * 1024 {
                        self.poison_and_kill();
                        return Err(StoreRefusal::new(
                            RefusalClass::ObjectDigestMismatch,
                            "fetch chunk exceeds 1 MiB decoded",
                        ));
                    }
                    if decoded.is_empty() {
                        empty_chunks += 1;
                        if empty_chunks > MAX_CONSECUTIVE_EMPTY_FETCH_CHUNKS {
                            self.poison_and_kill();
                            return Err(StoreRefusal::new(
                                RefusalClass::Unavailable,
                                "wire fetch made no progress (empty chunks); connection is unusable",
                            ));
                        }
                    } else {
                        empty_chunks = 0;
                    }
                    data.extend_from_slice(&decoded);
                    if data.len() as u64 > declared {
                        self.poison_and_kill();
                        return Err(StoreRefusal::new(
                            RefusalClass::ObjectDigestMismatch,
                            "object overruns its declared length",
                        ));
                    }
                }
                Some("end") => break,
                Some("abort") => return Err(refusal_from_wire(&line)),
                _ => {
                    self.poison_and_kill();
                    return Err(StoreRefusal::new(
                        RefusalClass::Unavailable,
                        "wire fetch phase missing or unknown; connection is unusable",
                    ));
                }
            }
        }
        if data.len() as u64 != declared || sha256_of(&data) != sha256 {
            return Err(StoreRefusal::new(
                RefusalClass::ObjectDigestMismatch,
                "object sha256 or length differs",
            ));
        }
        Ok(data)
    }
}

fn decompress_bounded(compressed: &[u8], max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut child = Command::new("zstd")
        .args(["--quiet", "--decompress", "--stdout", "--memory=128MB"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            StoreRefusal::new(RefusalClass::Unavailable, format!("zstd unavailable: {e}"))
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(compressed);
    }
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut out = Vec::new();
    stdout
        .by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| {
            StoreRefusal::new(
                RefusalClass::Unavailable,
                format!("evidence unreadable: {e}"),
            )
        })?;
    if out.len() as u64 > max_bytes {
        let _ = child.kill();
        let _ = child.wait();
        return Err(StoreRefusal::new(
            RefusalClass::ObjectTooLarge,
            format!("object expands past max_bytes {max_bytes}"),
        ));
    }
    let status = child
        .wait()
        .map_err(|e| StoreRefusal::new(RefusalClass::Unavailable, format!("zstd failed: {e}")))?;
    if !status.success() {
        return Err(StoreRefusal::new(
            RefusalClass::ObjectDigestMismatch,
            "evidence is not a valid zstd object",
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_git_env_removes_template_dir() {
        let mut command = Command::new("git");
        command.env("GIT_TEMPLATE_DIR", "/caller-chosen-template");
        clear_git_env(&mut command);
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key.to_str() == Some("GIT_TEMPLATE_DIR") && value.is_none()),
            "GIT_TEMPLATE_DIR must be removed, not inherited"
        );
    }
}
