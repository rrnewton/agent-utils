//! The message cache's lifecycle: always on, always answering (`#2846
//! serve-off-upstream-first`).
//!
//! The cache opens at startup and answers eligible reads from the copy. Where
//! the copy lives is the configuration's storage: beside `[storage] path`, at
//! an explicit `message_cache.path`, or in memory only when neither is named.
//! There is no off state: the owner's verbs are ERASE (throw the copy away,
//! keep caching) and the bounds. An erase is recorded pending in the sidecar
//! before anything is erased, so a crash still erases at the next start; a
//! sidecar that cannot be written keeps the pending erase in memory and says
//! so. Trouble opening the file degrades to an in-memory copy with the reason
//! in status — except a file another instance holds, which stays cacheless:
//! a second instance must not diverge into its own copy.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use super::marker::{self, EraseOne, Load, Sidecar};
use super::{file, schema, CacheError, CacheOptions, Limits, MessageCache, Sink};
use crate::config::{Config, MessageCacheConfig};
use crate::contract::MessageCacheStatus;
use crate::store::now_ms;

/// How often a file in trouble is retried while the server runs.
pub const RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Why no file cache is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Another process holds the cache file's lock.
    Locked,
    /// The linked SQLite cannot run the cache.
    SqliteUnsupported,
    /// SQLite refused the file or the memory database.
    Sqlite,
    /// The filesystem refused (a directory, a permission, a rename).
    Filesystem,
    /// The file at the cache path is not one this code made.
    ForeignFile,
    /// The sidecar cannot be read (IO), so nothing was guessed from it.
    SwitchUnreadable,
    /// The sidecar cannot be written, so nothing was opened from it.
    SwitchUnwritable,
}

impl Trouble {
    /// The code status answers with.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Trouble::Locked => "locked",
            Trouble::SqliteUnsupported => "sqlite_unsupported",
            Trouble::Sqlite => "sqlite",
            Trouble::Filesystem => "filesystem",
            Trouble::ForeignFile => "foreign_file",
            Trouble::SwitchUnreadable => "switch_unreadable",
            Trouble::SwitchUnwritable => "switch_unwritable",
        }
    }
}

/// What startup did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    /// The file cache is open.
    Opened,
    /// An in-memory cache is open (by configuration, or degraded from trouble).
    Ephemeral,
    /// No cache is open; status says why, and a retry may open one.
    Failed,
}

/// The cache's files: where the sidecar lives and which cache file it governs.
/// With a store, the sidecar is store-anchored as it always was; an explicit
/// cache path with no store anchors the sidecar beside the cache file
/// (`#2846` W1), with identical registry and pending semantics.
#[derive(Clone, Debug)]
struct Files {
    store: Option<PathBuf>,
    sidecar: PathBuf,
    cache: PathBuf,
}

impl Files {
    fn new(store: Option<PathBuf>, table: &MessageCacheConfig) -> Option<Self> {
        let cache = match (&table.path, &store) {
            (Some(path), _) => path.clone(),
            (None, Some(store)) => default_cache_path(store),
            (None, None) => return None,
        };
        let sidecar = match &store {
            Some(store) => marker::sidecar_path(store),
            None => marker::sidecar_path(&cache),
        };
        Some(Self {
            store,
            sidecar,
            cache,
        })
    }

    /// Whether discovery applies: cache-anchored sidecars only (`#2846` X1).
    fn cache_anchored(&self) -> bool {
        self.store.is_none()
    }
}

/// What a switch operation refused with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchError {
    /// The erase was carried out on the open copy, but its pending record
    /// could not be written: the erase is held in memory for this process's
    /// life and must be retried before a restart (`#2846` D2).
    EraseUnsaved,
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SwitchError::EraseUnsaved => {
                "the erase was carried out on the open copy, but its record \
                 could not be written: retry the erase before restarting"
            }
        })
    }
}

/// The cache's lifecycle state, shared between startup, the switch routes and
/// the status read.
pub struct Lifecycle {
    table: MessageCacheConfig,
    /// How bodies are rendered for the index of every cache this opens.
    search_text: Arc<dyn super::SearchTextSource>,
    /// Local time, for the caches this opens.
    clock: Arc<dyn super::Clock>,
    files: Option<Files>,
    trouble: RwLock<Option<Trouble>>,
    /// An erase pending only in this process's memory: its record could not be
    /// written. Status says so until a PUT persists it.
    pending_memory: AtomicBool,
    serial: tokio::sync::Mutex<()>,
    /// The last status measured, and when.
    memo: Mutex<Memo>,
}

/// The last status measured. `round` moves whenever what it says may have
/// changed, so a measurement that started before a switch is answered once
/// but never kept.
#[derive(Debug, Default)]
struct Memo {
    round: u64,
    kept: Option<(tokio::time::Instant, MessageCacheStatus)>,
}

/// How long a measured status is kept.
const STATUS_FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(1);

impl std::fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifecycle")
            .field("ephemeral_by_config", &self.files.is_none())
            .field(
                "trouble",
                &*self.trouble.read().unwrap_or_else(PoisonError::into_inner),
            )
            .finish_non_exhaustive()
    }
}

impl Lifecycle {
    /// Govern a cache a caller already opened and installed (tests): the
    /// lifecycle records where its files are and attaches, without opening
    /// anything itself.
    pub fn adopt(config: &Config, sink: &Sink, cache_path: PathBuf) -> Arc<Self> {
        let table = config.message_cache.clone();
        let store = config.storage.path.clone();
        let sidecar = match &store {
            Some(store) => marker::sidecar_path(store),
            None => marker::sidecar_path(&cache_path),
        };
        let lifecycle = Arc::new(Self {
            table,
            search_text: Arc::new(crate::render::SearchText::from_config(config)),
            clock: Arc::new(super::SystemClock),
            files: Some(Files {
                store,
                sidecar,
                cache: cache_path,
            }),
            trouble: RwLock::new(None),
            pending_memory: AtomicBool::new(false),
            serial: tokio::sync::Mutex::new(()),
            memo: Mutex::new(Memo::default()),
        });
        sink.attach_lifecycle(Arc::clone(&lifecycle));
        lifecycle
    }

    /// Whether a lifecycle with files stands behind this one (a
    /// deployment with a store or an explicit cache path): what the
    /// backfill and the hourly log are started for.
    pub fn has_files(&self) -> bool {
        self.files.is_some()
    }

    /// Start the cache: honour what the sidecar records, then open.
    pub fn start(config: &Config, sink: &Sink) -> (Started, Arc<Self>) {
        Self::start_with(config, sink, Arc::new(super::SystemClock))
    }

    /// [`Lifecycle::start`] with the clock the caches it opens read
    /// (tests).
    pub fn start_with(
        config: &Config,
        sink: &Sink,
        clock: Arc<dyn super::Clock>,
    ) -> (Started, Arc<Self>) {
        let table = config.message_cache.clone();
        let files = Files::new(config.storage.path.clone(), &table);
        let lifecycle = Arc::new(Self {
            table,
            search_text: Arc::new(crate::render::SearchText::from_config(config)),
            clock,
            files,
            trouble: RwLock::new(None),
            pending_memory: AtomicBool::new(false),
            serial: tokio::sync::Mutex::new(()),
            memo: Mutex::new(Memo::default()),
        });
        sink.attach_lifecycle(Arc::clone(&lifecycle));
        let started = lifecycle.open_at_start(sink);
        (started, lifecycle)
    }

    /// The status the routes answer with, measured at most once per
    /// [`STATUS_FRESH_FOR`] on the blocking pool.
    pub async fn status(&self, sink: &Sink) -> MessageCacheStatus {
        let round = {
            let memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((at, status)) = &memo.kept {
                if at.elapsed() < STATUS_FRESH_FOR {
                    return status.clone();
                }
            }
            memo.round
        };
        let cache = sink.cache().filter(|cache| cache.is_open());
        let available = cache.is_some();
        let ephemeral = cache.as_ref().is_some_and(|cache| cache.is_ephemeral());
        let trouble = *self.trouble.read().unwrap_or_else(PoisonError::into_inner);
        let reason = reason_for(available, ephemeral, trouble);
        let config = self.table.clone();
        let (bytes, counts, oldest, history) = match cache {
            Some(cache) => tokio::task::spawn_blocking(move || {
                (
                    cache.bytes_on_disk(),
                    cache.counts().served().unwrap_or_default(),
                    cache.oldest_covered().served().flatten(),
                    Some(crate::backfill::history_of(&config, &cache).summary()),
                )
            })
            .await
            .unwrap_or_default(),
            None => (0, super::Counts::default(), None, None),
        };
        let status = MessageCacheStatus {
            available,
            reason,
            bytes,
            messages: counts.messages,
            channels: counts.channels,
            oldest_covered: oldest.map(crate::clock::iso_from_ms),
            max_days: self.table.max_days,
            max_megabytes: self.table.max_megabytes,
            history,
            ephemeral,
            erase_pending: self.erase_pending(),
        };
        let mut memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.round == round {
            memo.kept = Some((tokio::time::Instant::now(), status.clone()));
        }
        status
    }

    /// Measure afresh at the next status: called whenever what it says may
    /// have changed.
    fn forget_status(&self) {
        let mut memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        memo.round += 1;
        memo.kept = None;
    }

    /// The trouble the file side is in, if any.
    #[must_use]
    pub fn trouble(&self) -> Option<Trouble> {
        *self.trouble.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why no cache is open, or why an open one is degraded, in the words
    /// the status uses (`#2846` W2 mapping).
    #[must_use]
    pub fn reason(&self, available: bool, ephemeral: bool) -> Option<&'static str> {
        reason_for(
            available,
            ephemeral,
            *self.trouble.read().unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Whether an erase is pending: held in memory, or recorded in the
    /// sidecar (a legacy off record counts, as it is honoured as one).
    #[must_use]
    pub fn erase_pending(&self) -> bool {
        if self.pending_memory.load(Ordering::SeqCst) {
            return true;
        }
        let Some(files) = &self.files else {
            return false;
        };
        match marker::load_classified(&files.sidecar) {
            Ok(Load::Loaded(sidecar)) => sidecar.erase_owed(),
            Ok(Load::Damaged) => true,
            _ => false,
        }
    }

    /// The owner's "on": honour what the sidecar records, then (re)open. A
    /// no-op status when the file cache is already open.
    ///
    /// # Errors
    ///
    /// [`SwitchError::EraseUnsaved`] when an honoured erase's record could
    /// not be persisted.
    pub async fn switch_on(&self, sink: &Sink) -> Result<MessageCacheStatus, SwitchError> {
        // A pending erase is honoured first, open file or not: the
        // retry after an unsaved erase persists and sweeps it (`#2846`
        // D2). A cacheless deployment (Locked at startup) has no open
        // copy for the erase to reopen, so the file side opens after the
        // honoured erase, before anything serves from it.
        if self.erase_pending() {
            let status = self.erase(sink).await?;
            if sink
                .cache()
                .is_some_and(|cache| cache.is_open() && !cache.is_ephemeral())
            {
                return Ok(status);
            }
            let _serial = self.serial.lock().await;
            self.open_file_side(sink, false)?;
            return Ok(self.status(sink).await);
        }
        let _serial = self.serial.lock().await;
        if sink
            .cache()
            .is_some_and(|cache| cache.is_open() && !cache.is_ephemeral())
        {
            return Ok(self.status(sink).await);
        }
        self.open_file_side(sink, false)?;
        Ok(self.status(sink).await)
    }

    /// The owner's erase: record it pending first, erase, clear on success.
    /// `PUT {enabled: false}` and DELETE both land here (`#2846` decision 1).
    ///
    /// # Errors
    ///
    /// [`SwitchError::EraseUnsaved`] when the pending record could not be
    /// written: the open copy was still erased in place.
    pub async fn switch_off(&self, sink: &Sink) -> Result<MessageCacheStatus, SwitchError> {
        self.erase(sink).await
    }

    /// Erase now: [`Lifecycle::switch_off`]'s operation, named for DELETE.
    ///
    /// # Errors
    ///
    /// As [`Lifecycle::switch_off`].
    pub async fn erase_now(&self, sink: &Sink) -> Result<MessageCacheStatus, SwitchError> {
        self.erase(sink).await
    }

    async fn erase(&self, sink: &Sink) -> Result<MessageCacheStatus, SwitchError> {
        let _serial = self.serial.lock().await;
        let Some(files) = self.files.clone() else {
            // Ephemeral by configuration: no sidecar, no pending write — the
            // erase is the memory reopen, and a restart is itself the erase.
            self.erase_open(sink);
            return Ok(self.status(sink).await);
        };
        // (1) The pending record first, crash-safely.
        let recorded = marker::write_pending(&files.sidecar, &files.cache, now_ms());
        if recorded.is_err() {
            self.pending_memory.store(true, Ordering::SeqCst);
            self.set_trouble(Some(Trouble::SwitchUnwritable));
            self.erase_open(sink);
            return Err(SwitchError::EraseUnsaved);
        }
        // (2) Erase the open cache and every registered file.
        let (_, skipped) = self.erase_everything(sink, &files);
        tracing::info!("erased the message cache");
        self.forget_status();
        // (3) Clear the record only when nothing was skipped.
        if skipped.is_empty() {
            match marker::clear_pending(&files.sidecar, &files.cache) {
                Ok(_) => {
                    self.pending_memory.store(false, Ordering::SeqCst);
                    if self.trouble() == Some(Trouble::SwitchUnwritable) {
                        self.set_trouble(None);
                    }
                }
                Err(_) => {
                    // The erase happened; the stale record re-honours harmlessly
                    // at the next start. The pending stays visible until then.
                    self.pending_memory.store(true, Ordering::SeqCst);
                }
            }
        }
        Ok(self.status(sink).await)
    }

    /// Erase the open cache (reopening it fresh) and every registered file
    /// this deployment made, skipping paths another instance holds. Returns
    /// the skipped paths.
    fn erase_everything(&self, sink: &Sink, files: &Files) -> (u64, Vec<PathBuf>) {
        let mut bytes = 0;
        let mut skipped = Vec::new();
        let open = sink.cache().filter(|cache| cache.is_open());
        let held = open
            .as_ref()
            .filter(|cache| !cache.is_ephemeral())
            .map(|cache| cache.path().to_owned());
        if let Some(cache) = &open {
            match cache.erase_file(true) {
                Ok(report) => {
                    bytes += report.bytes;
                    // The fresh file has no account recorded: check the
                    // providers against it again before anything fills.
                    sink.reverify();
                }
                Err(_) => skipped.push(cache.path().to_owned()),
            }
        }
        let sidecar = marker::load(&files.sidecar).unwrap_or_default();
        let (registry_bytes, mut registry_skipped) =
            marker::erase_registered_report(&sidecar, files.store.as_deref(), held.as_deref());
        bytes += registry_bytes;
        skipped.append(&mut registry_skipped);
        // The cache path itself, when it is not the held open file: a locked
        // or cacheless deployment's file is erased under its lock, or skipped.
        if held.as_deref() != Some(files.cache.as_path()) && !sidecar.paths.contains(&files.cache) {
            match marker::erase_one_report(&files.cache) {
                EraseOne::Locked | EraseOne::Failed => skipped.push(files.cache.clone()),
                _ => {}
            }
        }
        (bytes, skipped)
    }

    /// Erase just the open cache, reopening it fresh. With files behind
    /// the lifecycle the erase is not fully durable until the pending
    /// record is written and the registry swept, so an in-memory pending
    /// stands (`#2846` R2); ephemeral by configuration has nothing
    /// pending beyond the reopen itself.
    fn erase_open(&self, sink: &Sink) {
        if let Some(cache) = sink.cache().filter(|cache| cache.is_open()) {
            if cache.erase_file(true).is_ok() {
                sink.reverify();
                if self.files.is_none() {
                    self.pending_memory.store(false, Ordering::SeqCst);
                }
            }
        }
    }

    /// Forget everything: the open cache and every registered file, as one
    /// operation under the serial lock. Returns the bytes erased.
    pub async fn purge(&self, sink: &Sink) -> u64 {
        let _serial = self.serial.lock().await;
        let Some(files) = self.files.clone() else {
            let bytes = sink.cache().map_or(0, |cache| cache.bytes_on_disk());
            self.erase_open(sink);
            return bytes;
        };
        // Pending first, as an erase: a crash mid-purge still erases.
        let recorded = marker::write_pending(&files.sidecar, &files.cache, now_ms()).is_ok();
        if !recorded {
            self.pending_memory.store(true, Ordering::SeqCst);
        }
        let before = sink.cache().map_or(0, |cache| cache.bytes_on_disk());
        let (erased, skipped) = self.erase_everything(sink, &files);
        let before = before + erased.saturating_sub(before);
        if skipped.is_empty()
            && recorded
            && marker::clear_pending(&files.sidecar, &files.cache).is_ok()
        {
            self.pending_memory.store(false, Ordering::SeqCst);
        }
        self.forget_status();
        before
    }

    fn set_trouble(&self, trouble: Option<Trouble>) {
        *self.trouble.write().unwrap_or_else(PoisonError::into_inner) = trouble;
    }

    fn open_at_start(&self, sink: &Sink) -> Started {
        match &self.files {
            None => self.open_memory(sink, None),
            Some(_files) => {
                if self.open_file_side(sink, true).is_err() {
                    // The erase record could not be written at startup: the
                    // open copy (memory) was still erased in place inside.
                }
                if sink
                    .cache()
                    .is_some_and(|cache| cache.is_open() && !cache.is_ephemeral())
                {
                    Started::Opened
                } else if sink.cache().is_some_and(|cache| cache.is_open()) {
                    Started::Ephemeral
                } else {
                    Started::Failed
                }
            }
        }
    }

    /// Honour the sidecar, then open the file cache — degrading to memory on
    /// trouble, staying cacheless only when ruled (Locked, unsupported, or
    /// the memory open itself failing).
    fn open_file_side(&self, sink: &Sink, discover: bool) -> Result<(), SwitchError> {
        let Some(files) = self.files.clone() else {
            return Ok(());
        };
        // B's own lock first, held across honouring and discovery: a starter
        // at this path during the window sees Locked (`#2846` Z1).
        let own_lock = match file::PathLock::acquire(&files.cache) {
            Ok(lock) => lock,
            Err(file::LockError::Held(_)) => {
                self.set_trouble(Some(Trouble::Locked));
                return Ok(());
            }
            Err(file::LockError::Io(_)) => {
                self.open_memory(sink, Some(Trouble::Filesystem));
                return Ok(());
            }
        };
        // Register-before-open: the sidecar write that names this cache path.
        match self.register_own(&files) {
            Ok(()) => {}
            Err(trouble) => {
                drop(own_lock);
                self.open_memory(sink, Some(trouble));
                return Ok(());
            }
        }
        if discover && files.cache_anchored() {
            self.discover(&files);
        }
        // Honour what the sidecar records (legacy off, pending, damaged).
        if let Err(error) = self.honour(&files, &own_lock) {
            drop(own_lock);
            self.open_memory(sink, Some(Trouble::SwitchUnwritable));
            return Err(error);
        }
        drop(own_lock);
        // Open the file itself.
        match MessageCache::open(self.file_options(&files)) {
            Ok(cache) => {
                tracing::info!("the message cache is open");
                sink.install(Arc::new(cache));
                self.set_trouble(None);
                self.forget_status();
                self.pending_memory.store(false, Ordering::SeqCst);
                Ok(())
            }
            Err(error) => {
                let trouble = trouble_of(&error);
                match trouble {
                    Trouble::Locked | Trouble::SqliteUnsupported => {
                        self.set_trouble(Some(trouble));
                        Ok(())
                    }
                    _ => {
                        self.open_memory(sink, Some(trouble));
                        Ok(())
                    }
                }
            }
        }
    }

    /// Register this cache path in its sidecar, preserving a damaged sidecar
    /// aside first. A write failure is SwitchUnwritable (the file stays
    /// unopened); a read failure is SwitchUnreadable.
    fn register_own(&self, files: &Files) -> Result<(), Trouble> {
        match marker::load_classified(&files.sidecar) {
            Ok(Load::Damaged) => {
                marker::preserve_damaged(&files.sidecar, now_ms())
                    .map_err(|_| Trouble::SwitchUnwritable)?;
                // The damage is honoured in `honour` below via the fresh
                // sidecar's pending record: write it now.
                marker::write_pending(&files.sidecar, &files.cache, now_ms())
                    .map(|_| ())
                    .map_err(|_| Trouble::SwitchUnwritable)
            }
            Ok(_) => marker::register(&files.sidecar, &files.cache)
                .map_err(|_| Trouble::SwitchUnwritable),
            Err(_) => Err(Trouble::SwitchUnreadable),
        }
    }

    /// Honour the sidecar's record: a legacy off or a pending erase erases the
    /// registered files (the caller holds this cache path's lock; other paths
    /// are erased under their own locks, locked ones skipped and left
    /// pending). Clears the record when nothing was skipped.
    fn honour(&self, files: &Files, own_lock: &file::PathLock) -> Result<(), SwitchError> {
        // An erase held only in memory (its record could not be written)
        // is persisted now that a retry reaches here (`#2846` R2): write
        // the pending record first, then honour it like any other.
        if self.pending_memory.load(Ordering::SeqCst)
            && marker::write_pending(&files.sidecar, &files.cache, now_ms()).is_err()
        {
            return Err(SwitchError::EraseUnsaved);
        }
        let sidecar = match marker::load_classified(&files.sidecar) {
            Ok(Load::Loaded(sidecar)) => sidecar,
            Ok(Load::Missing) => return Ok(()),
            Ok(Load::Damaged) => {
                // register_own preserved and replaced it; nothing to honour.
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        if !sidecar.erase_owed() {
            return Ok(());
        }
        let mut skipped = Vec::new();
        // The current file first, under the lock already held.
        match erase_held(&files.cache, own_lock) {
            EraseOne::Locked | EraseOne::Failed => skipped.push(files.cache.clone()),
            _ => {}
        }
        let (_, mut registry_skipped) =
            marker::erase_registered_report(&sidecar, files.store.as_deref(), Some(&files.cache));
        skipped.append(&mut registry_skipped);
        if skipped.is_empty() {
            match marker::clear_pending(&files.sidecar, &files.cache) {
                Ok(_) => self.pending_memory.store(false, Ordering::SeqCst),
                Err(_) => {
                    self.pending_memory.store(true, Ordering::SeqCst);
                    return Err(SwitchError::EraseUnsaved);
                }
            }
        }
        Ok(())
    }

    /// Registry continuity for a changed explicit path (`#2846` X1/Y1/Y2/Z1/Z2):
    /// adopt a single orphaned sibling sidecar, honouring its pending erase.
    fn discover(&self, files: &Files) {
        let Some(dir) = files.cache.parent().filter(|d| !d.as_os_str().is_empty()) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut candidates: Vec<Candidate> = Vec::new();
        for entry in entries.flatten() {
            let sidecar = entry.path();
            if sidecar == files.sidecar
                || !sidecar
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".message-cache.json"))
            {
                continue;
            }
            let paired = PathBuf::from(
                sidecar
                    .as_os_str()
                    .to_string_lossy()
                    .trim_end_matches(".message-cache.json")
                    .to_owned(),
            );
            if paired == files.cache {
                continue;
            }
            candidates.push(Candidate { sidecar, paired });
        }
        // Count first (Z2): damaged and unreadable siblings count too.
        let mut adoptable: Vec<(Candidate, CandidateKind)> = Vec::new();
        let mut counted: Vec<PathBuf> = Vec::new();
        for candidate in candidates {
            match classify_candidate(&candidate) {
                CandidateKind::NotOurs => {}
                kind => {
                    counted.push(candidate.sidecar.clone());
                    if kind.adoptable() {
                        adoptable.push((candidate, kind));
                    }
                }
            }
        }
        if counted.len() != 1 || adoptable.len() != 1 {
            if counted.len() > 1 {
                tracing::warn!(
                    candidates = ?counted,
                    "several orphaned message cache sidecars stand beside this cache; none is adopted"
                );
            }
            return;
        }
        let (candidate, kind) = adoptable.remove(0);
        self.adopt_candidate(files, candidate, kind);
    }

    /// Adopt one orphaned sibling: hold its cache file's lock through merge,
    /// honouring erase, and sidecar removal (`#2846` Z1).
    fn adopt_candidate(&self, files: &Files, candidate: Candidate, kind: CandidateKind) {
        let Ok(lock) = file::PathLock::acquire(&candidate.paired) else {
            tracing::warn!(
                sidecar = %candidate.sidecar.display(),
                "an orphaned message cache sidecar's file is held by another process; it is not adopted"
            );
            return;
        };
        match kind {
            CandidateKind::Loaded(sidecar) => {
                // Merge the registry and any pending record into our sidecar.
                let merged = {
                    let mut own = marker::load(&files.sidecar).unwrap_or_default();
                    for path in &sidecar.paths {
                        own.register(path);
                    }
                    own.register(&files.cache);
                    if sidecar.erase_owed() {
                        own.erase_pending = true;
                        own.erase_pending_at_ms = Some(now_ms());
                    }
                    marker::store(&files.sidecar, &own)
                };
                if merged.is_err() {
                    self.pending_memory.store(true, Ordering::SeqCst);
                    return;
                }
                if sidecar.erase_owed() {
                    let mut skipped = Vec::new();
                    match erase_held(&candidate.paired, &lock) {
                        EraseOne::Locked | EraseOne::Failed => {
                            skipped.push(candidate.paired.clone())
                        }
                        _ => {}
                    }
                    let (_, mut registry_skipped) =
                        marker::erase_registered_report(&sidecar, None, Some(&candidate.paired));
                    skipped.append(&mut registry_skipped);
                    if !skipped.is_empty() {
                        // The merged pending stands in our sidecar; the
                        // candidate's sidecar stays for the next attempt.
                        return;
                    }
                    let _ = marker::clear_pending(&files.sidecar, &files.cache);
                }
                let _ = std::fs::remove_file(&candidate.sidecar);
            }
            CandidateKind::DamagedAsPending => {
                // Erase the paired file, preserve the damaged sidecar aside,
                // merge nothing: its registry is unreadable.
                match erase_held(&candidate.paired, &lock) {
                    EraseOne::Locked | EraseOne::Failed => return,
                    _ => {}
                }
                let _ = marker::preserve_damaged(&candidate.sidecar, now_ms());
            }
            CandidateKind::NotOurs => {}
        }
        drop(lock);
    }

    /// Open the in-memory cache, recording `trouble` as the reason.
    fn open_memory(&self, sink: &Sink, trouble: Option<Trouble>) -> Started {
        match MessageCache::open(self.memory_options()) {
            Ok(cache) => {
                tracing::info!(
                    reason = trouble.map_or("by_configuration", Trouble::as_str),
                    "the message cache is open in memory only"
                );
                sink.install(Arc::new(cache));
                self.set_trouble(trouble);
                self.forget_status();
                Started::Ephemeral
            }
            Err(error) => {
                self.set_trouble(Some(trouble_of(&error)));
                Started::Failed
            }
        }
    }

    fn file_options(&self, files: &Files) -> CacheOptions {
        CacheOptions {
            backing: super::Backing::File(files.cache.clone()),
            path: files.cache.clone(),
            store_path: files.store.clone(),
            limits: Limits::from_config(&self.table),
            search_text: Arc::clone(&self.search_text),
            clock: Arc::clone(&self.clock),
        }
    }

    fn memory_options(&self) -> CacheOptions {
        CacheOptions {
            limits: Limits::from_config(&self.table),
            search_text: Arc::clone(&self.search_text),
            clock: Arc::clone(&self.clock),
            ..CacheOptions::memory()
        }
    }
}

/// The status reason for a state (`#2846` W2): the mapping table in one place.
fn reason_for(available: bool, ephemeral: bool, trouble: Option<Trouble>) -> Option<&'static str> {
    if available {
        if ephemeral {
            match trouble {
                Some(Trouble::SwitchUnwritable) => Some("switch_unwritable"),
                Some(_) => Some("ephemeral_trouble"),
                None => None,
            }
        } else if trouble == Some(Trouble::SwitchUnwritable) {
            // An erase whose record could not be written, held in memory
            // while the file serves: the page keys its
            // retry-before-restart line on this (`#2846` W2).
            Some("switch_unwritable")
        } else {
            None
        }
    } else {
        Some(trouble.map_or("not_open", Trouble::as_str))
    }
}

/// Erase a path whose lock the caller already holds (`#2846` Z1).
fn erase_held(path: &Path, _lock: &file::PathLock) -> EraseOne {
    match schema::read_header(path) {
        Ok(schema::Header::Ours | schema::Header::Empty) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return EraseOne::Absent;
        }
        Ok(_) => return EraseOne::Foreign,
        Err(_) => return EraseOne::Failed,
    }
    let bytes = file::unlink_family(path);
    if path.exists() {
        EraseOne::Failed
    } else if bytes == 0 {
        EraseOne::Absent
    } else {
        EraseOne::Erased(bytes)
    }
}

/// One sibling sidecar found by discovery.
struct Candidate {
    sidecar: PathBuf,
    paired: PathBuf,
}

/// How a sibling sidecar classifies for adoption (`#2846` Y2/Z2).
enum CandidateKind {
    Loaded(Sidecar),
    DamagedAsPending,
    NotOurs,
}

impl CandidateKind {
    fn adoptable(&self) -> bool {
        !matches!(self, CandidateKind::NotOurs)
    }
}

/// Classify a sibling: a store-anchored sidecar never registers its store
/// path, so a paired path absent from its own registry is not a cache-anchored
/// orphan. Damaged sidecars with an ours-header paired file count as
/// adoptable-as-pending; unreadable ones count but cannot be adopted.
fn classify_candidate(candidate: &Candidate) -> CandidateKind {
    match marker::load_classified(&candidate.sidecar) {
        Ok(Load::Loaded(sidecar)) => {
            // A cache-anchored sidecar registers its own cache path; a
            // store-anchored one never registers the store. Registered
            // paths now holding something foreign do not disqualify:
            // honouring leaves them alone and counts them done.
            if sidecar.paths.contains(&candidate.paired) {
                CandidateKind::Loaded(sidecar)
            } else {
                CandidateKind::NotOurs
            }
        }
        Ok(Load::Damaged) => {
            if schema::read_header(&candidate.paired).is_ok_and(|h| h == schema::Header::Ours) {
                CandidateKind::DamagedAsPending
            } else {
                CandidateKind::NotOurs
            }
        }
        Ok(Load::Missing) => CandidateKind::NotOurs,
        Err(_) => {
            // IO-unreadable: counts toward the single-candidate rule (Z2) but
            // its registry cannot be verified, so it is not itself adopted.
            if schema::read_header(&candidate.paired).is_ok_and(|h| h == schema::Header::Ours) {
                CandidateKind::DamagedAsPending
            } else {
                CandidateKind::NotOurs
            }
        }
    }
}

/// The cache's default file for a store: beside it, named for the store and this host.
fn default_cache_path(store_path: &Path) -> PathBuf {
    file::default_path(store_path, &file::host_name())
}

/// Which trouble a cache error is.
fn trouble_of(error: &CacheError) -> Trouble {
    match error {
        CacheError::Locked(_) => Trouble::Locked,
        CacheError::Unavailable(_) => Trouble::SqliteUnsupported,
        CacheError::Filesystem(_) => Trouble::Filesystem,
        CacheError::Foreign(_) => Trouble::ForeignFile,
        CacheError::Sqlite(_) => Trouble::Sqlite,
    }
}

#[cfg(test)]
mod tests;
