//! Durable, private file primitives: owner-only directories and locks, crash-safe JSON writes,
//! no-replace renames, and directory syncs.
//!
//! Every file this library writes is created mode 0600 in a directory of mode 0700 owned by the
//! calling user, and every read refuses a symbolic link or a file owned by someone else.

use std::ffi::{CString, OsStr};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde_json::Value;

use crate::error::{display_path, io_error, Error, ErrorKind, Result};

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How a caller waits for a contended lock: it may stop waiting, and it decides how to sleep.
pub trait Waiter {
    /// Whether the caller wants to stop waiting.
    fn cancelled(&self) -> bool {
        false
    }
    /// Pause for at most `duration`.
    fn sleep(&self, duration: Duration);
}

/// A [`Waiter`] that waits in real time and is never cancelled.
#[derive(Clone, Copy, Debug, Default)]
pub struct Blocking;

impl Waiter for Blocking {
    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Create `path` (and, when `recursive`, its parents) with mode 0700 if it is absent, then
/// require it to be a directory owned by the caller. A group- or world-accessible directory is
/// made private when `tighten`, and refused otherwise.
pub fn create_private_directory(
    path: &Path,
    purpose: &str,
    recursive: bool,
    tighten: bool,
) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(recursive).mode(0o700);
    if let Err(error) = builder.create(path) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(io_error(&format!("prepare {purpose}"), path, error));
        }
    }
    validate_private_directory(path, purpose, tighten)
}

/// Require `path` to be a directory owned by the caller and private; see
/// [`create_private_directory`] for `tighten`.
pub fn validate_private_directory(path: &Path, purpose: &str, tighten: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| io_error(&format!("inspect {purpose}"), path, error))?;
    if !metadata.file_type().is_dir() || metadata.uid() != uid() {
        return Err(Error::unsafe_path(format!(
            "unsafe {purpose}: {}",
            display_path(path)
        )));
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o077 != 0 {
        if !tighten {
            return Err(Error::unsafe_path(format!(
                "{purpose} is not private: {} has mode {mode:04o}; {}",
                display_path(path),
                private_remedy(path, mode)
            )));
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| io_error(&format!("make {purpose} private"), path, error))?;
    }
    Ok(())
}

/// Require `path` to be a directory owned by the caller, making it private (mode 0700) when it
/// is only readable or searchable by others: nobody else could have written into it, so the
/// repair is safe. A directory group or others can write to is refused, because someone else may
/// have put files in it; the error says how to check and repair it by hand. A writer uses this
/// to recover from a program that created a queue directory under the usual 022 umask.
pub fn repair_private_directory(path: &Path, purpose: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| io_error(&format!("inspect {purpose}"), path, error))?;
    if !metadata.file_type().is_dir() || metadata.uid() != uid() {
        return Err(Error::unsafe_path(format!(
            "unsafe {purpose}: {}",
            display_path(path)
        )));
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(());
    }
    if mode & 0o022 != 0 {
        return Err(Error::unsafe_path(format!(
            "{purpose} is not private: {} has mode {mode:04o}; {}",
            display_path(path),
            private_remedy(path, mode)
        )));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| io_error(&format!("make {purpose} private"), path, error))
}

/// How to repair the directory `path` of mode `mode`, which is not private.
fn private_remedy(path: &Path, mode: u32) -> String {
    if mode & 0o022 != 0 {
        format!(
            "group or others can write to it, so check that every file in it is yours, then run: \
             chmod 700 {}",
            display_path(path)
        )
    } else {
        format!(
            "only its owner can write to it, so it is safe to run: chmod 700 {}",
            display_path(path)
        )
    }
}

/// Open (creating it, mode 0600, if absent) the lock file at `path` without following a link,
/// and require it to be a private regular file owned by the caller. The file is not locked.
pub fn open_private_lock(path: &Path, purpose: &str) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| io_error(&format!("open {purpose}"), path, error))?;
    let metadata = file
        .metadata()
        .map_err(|error| io_error(&format!("inspect {purpose}"), path, error))?;
    if !metadata.file_type().is_file()
        || metadata.uid() != uid()
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(Error::unsafe_path(format!(
            "unsafe {purpose}: {}",
            display_path(path)
        )));
    }
    Ok(file)
}

/// The locks this thread holds, by (thread, device, inode) of the lock file, with
/// how many guards hold each. A `flock` belongs to the open file description, so a
/// second `open()` of a file this thread already holds and a fresh flock on it
/// blocks the thread on itself — the revive self-deadlock of #1723, where a
/// lifecycle path that already held a queue's locks called back into a path that
/// took them again. Every flock acquisition in this library checks this registry
/// first and treats a lock the calling thread already holds as held, never as
/// contended; a lock another thread holds still contends normally, because its
/// flock is a different open file description.
type HeldKey = (std::thread::ThreadId, u64, u64);
static HELD_LOCKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<HeldKey, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn held_locks() -> std::sync::MutexGuard<'static, std::collections::HashMap<HeldKey, usize>> {
    HELD_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_key(file: &File) -> Option<HeldKey> {
    file.metadata()
        .ok()
        .map(|metadata| (std::thread::current().id(), metadata.dev(), metadata.ino()))
}

/// Whether the calling thread already holds an exclusive flock on `lock`'s file.
/// Callers about to flock must check this first: flocking a file the thread
/// already holds, through a new description, waits for ever.
pub fn already_held(lock: &File) -> bool {
    lock_key(lock).is_some_and(|key| held_locks().contains_key(&key))
}

fn register_held(file: &File) -> Option<HeldKey> {
    let key = lock_key(file)?;
    *held_locks().entry(key).or_insert(0) += 1;
    Some(key)
}

fn deregister_held(key: Option<HeldKey>) {
    let Some(key) = key else { return };
    let mut held = held_locks();
    if let Some(depth) = held.get_mut(&key) {
        *depth -= 1;
        if *depth == 0 {
            held.remove(&key);
        }
    }
}

/// A lock file this process holds a `flock` on, unlocked explicitly when dropped.
///
/// A `flock` belongs to the open file description, and a child process forked by any thread
/// shares every descriptor until its exec closes them. A holder that releases only by closing
/// its descriptor therefore keeps the lock held for as long as such a child sits between fork and
/// exec, and a caller that tries the lock without waiting right after the release finds it busy.
/// Unlocking releases it for every copy of the descriptor at once. Wrap a file in this as soon as
/// its lock is taken.
#[derive(Debug)]
pub struct HeldLock {
    file: File,
    key: Option<HeldKey>,
    release: bool,
}

impl HeldLock {
    /// Hold `file`, whose lock the caller has just taken, until this value is dropped.
    #[must_use]
    pub fn new(file: File) -> Self {
        let key = register_held(&file);
        Self {
            file,
            key,
            release: true,
        }
    }

    /// Hold `file`, whose lock the caller has just taken, until this value is dropped, without
    /// entering it in the thread's held-lock registry (#2604): dropping it unlocks the
    /// description explicitly, before the file closes, so a child between fork and exec no
    /// longer holds the lock; but a second description opened by the same thread still
    /// contends, as a plain file's lock does. The queue delivery lock's callers rely on that.
    #[must_use]
    pub fn unregistered(file: File) -> Self {
        Self {
            file,
            key: None,
            release: true,
        }
    }

    /// Hold one more guard on a lock this process already holds (#1723): `file` is a
    /// fresh, unflocked description of the same lock file, so dropping this guard
    /// unlocks nothing — the outer guard keeps the lock until it drops.
    #[must_use]
    pub fn reentrant(file: File) -> Self {
        let key = register_held(&file);
        Self {
            file,
            key,
            release: false,
        }
    }
}

impl std::ops::Deref for HeldLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        deregister_held(self.key);
        if self.release {
            let _ = FileExt::unlock(&self.file);
        }
    }
}

/// Take an exclusive `flock` on `lock`, polling every 10 ms through `waiter` until it is free or
/// the waiter is cancelled. A lock this process already holds is already taken (#1723):
/// flocking it again through this new description would wait on the process itself.
pub fn lock_exclusive(lock: &File, path: &Path, purpose: &str, waiter: &dyn Waiter) -> Result<()> {
    if already_held(lock) {
        return Ok(());
    }
    loop {
        match FileExt::try_lock_exclusive(lock) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if waiter.cancelled() {
                    return Err(Error::new(
                        ErrorKind::Cancelled,
                        format!(
                            "cancelled while waiting to lock {purpose}: {}",
                            display_path(path)
                        ),
                    ));
                }
                waiter.sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(io_error(&format!("lock {purpose}"), path, error)),
        }
    }
}

/// Longest a waiter defers to higher-ranked waiters without a break before it tries the
/// locks anyway: see [`lock_exclusive_ranked_all`]. Longer than a slow delivery.
pub const PRIORITY_DEFERENCE: Duration = Duration::from_secs(300);

/// One of the three ranks a waiter for a ranked lock can hold
/// (#2834), lowest first.
///
/// The rank belongs to the operation, not to the process: a watcher drain is
/// ordinary work even though an urgent watcher notice is not, and an urgent
/// send is urgent whoever's manager carries it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LockRank {
    /// Ordinary work: drains, lifecycle operations, and plain sends.
    Ordinary,
    /// An urgent watcher notice: ahead of ordinary work, behind urgent work.
    Watcher,
    /// Urgent work: a person's bridge messages and urgent sends.
    Urgent,
}

impl LockRank {
    /// The rank's name in a waiter record: `ordinary`, `watcher`, or `urgent`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ordinary => "ordinary",
            Self::Watcher => "watcher",
            Self::Urgent => "urgent",
        }
    }

    /// The rank a waiter record names, or `None` for a name this build does not know.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ordinary" => Some(Self::Ordinary),
            "watcher" => Some(Self::Watcher),
            "urgent" => Some(Self::Urgent),
            _ => None,
        }
    }
}

/// The two companion lock files that rank waiters for one lock: one gate per
/// ranked rank. Ordinary work has no gate of its own. Neither gate is ever
/// held across the work the lock itself guards.
#[derive(Clone, Copy, Debug)]
pub struct LockGates<'a> {
    /// The urgent gate: a registered urgent waiter holds it shared.
    pub urgent: &'a File,
    /// The watcher gate: a registered watcher waiter holds it shared.
    pub watcher: &'a File,
}

/// One lock and its gates, in a set taken in one ranked acquisition
/// ([`lock_exclusive_ranked_all`]). The set's order is the order its locks
/// are tried, so every caller that takes the same set names it in the same
/// order.
#[derive(Clone, Copy, Debug)]
pub struct RankedLock<'a> {
    /// The lock itself, taken exclusive.
    pub lock: &'a File,
    /// The lock's path, for errors.
    pub path: &'a Path,
    /// The gates that rank this lock's waiters.
    pub gates: LockGates<'a>,
}

/// Take a blocking exclusive `flock` on `lock` and hold it in a [`HeldLock`], or, when
/// this process already holds that lock, hold one more guard on it instead of waiting
/// on itself (#1723). This is the acquisition lifecycle paths that hold a queue's
/// locks while calling back into queue code must use.
pub fn lock_exclusive_blocking(lock: File, path: &Path, purpose: &str) -> Result<HeldLock> {
    if already_held(&lock) {
        return Ok(HeldLock::reentrant(lock));
    }
    lock.lock_exclusive()
        .map_err(|error| io_error(&format!("lock {purpose}"), path, error))?;
    Ok(HeldLock::new(lock))
}

/// Take `gate` without waiting, shared or exclusive; `false` when another
/// description holds it the other way.
fn try_gate(gate: &File, shared: bool, path: &Path, purpose: &str) -> Result<bool> {
    let taken = if shared {
        FileExt::try_lock_shared(gate)
    } else {
        FileExt::try_lock_exclusive(gate)
    };
    match taken {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(io_error(&format!("check {purpose} rank"), path, error)),
    }
}

fn unlock_gates(gates: &[&File]) {
    for &gate in gates {
        let _ = FileExt::unlock(gate);
    }
}

/// Hold every gate above `rank` exclusive, for every lock in `locks`, or
/// `None` when one is held: a watcher attempt holds every urgent gate, an
/// ordinary attempt those and then every watcher gate, and an urgent attempt
/// neither. Urgent gates always come before watcher gates, and each rank's
/// gates in the set's order, whatever subset of the set a caller takes. A
/// gate taken before a later one refuses is released before this returns, so
/// a failed attempt holds no exclusive gate while it sleeps (#2834).
fn hold_higher_gates<'a>(
    locks: &[RankedLock<'a>],
    rank: LockRank,
    purpose: &str,
) -> Result<Option<Vec<&'a File>>> {
    let urgent = locks.iter().map(|lock| (lock.gates.urgent, lock.path));
    let watcher = locks.iter().map(|lock| (lock.gates.watcher, lock.path));
    let wanted: Vec<(&File, &Path)> = match rank {
        LockRank::Urgent => Vec::new(),
        LockRank::Watcher => urgent.collect(),
        LockRank::Ordinary => urgent.chain(watcher).collect(),
    };
    let mut held = Vec::new();
    for (gate, path) in wanted {
        match try_gate(gate, false, path, purpose) {
            Ok(true) => held.push(gate),
            Ok(false) => {
                unlock_gates(&held);
                return Ok(None);
            }
            Err(error) => {
                unlock_gates(&held);
                return Err(error);
            }
        }
    }
    Ok(Some(held))
}

/// Try every lock in `locks` exclusive, in the set's order, without waiting:
/// `true` when all are held. A lock taken before a later one refuses is
/// unlocked before this returns, so no attempt holds one lock while it waits
/// or defers on another (#2834).
fn try_ranked_locks(locks: &[RankedLock<'_>], purpose: &str) -> Result<bool> {
    let mut held = Vec::new();
    for lock in locks {
        match FileExt::try_lock_exclusive(lock.lock) {
            Ok(()) => held.push(lock.lock),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                unlock_gates(&held);
                return Ok(false);
            }
            Err(error) => {
                unlock_gates(&held);
                return Err(io_error(&format!("lock {purpose}"), lock.path, error));
            }
        }
    }
    Ok(true)
}

/// Take an exclusive `flock` on `lock` only when it is free now, and hold it in a
/// [`HeldLock`]; `None` when another thread or process holds it. Opportunistic work
/// that a later round can do uses this instead of waiting however long the holder
/// takes. A lock the calling thread already holds is one more guard on it, as in
/// [`lock_exclusive_blocking`]; only contention is `None`, so a real lock failure
/// still reaches the caller.
pub fn try_lock_exclusive(lock: File, path: &Path, purpose: &str) -> Result<Option<HeldLock>> {
    if already_held(&lock) {
        return Ok(Some(HeldLock::reentrant(lock)));
    }
    match FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(Some(HeldLock::new(lock))),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(io_error(&format!("lock {purpose}"), path, error)),
    }
}

/// [`lock_exclusive_ranked_all`] for one lock.
pub fn lock_exclusive_ranked(
    lock: &File,
    path: &Path,
    purpose: &str,
    waiter: &dyn Waiter,
    gates: LockGates<'_>,
    rank: LockRank,
) -> Result<()> {
    lock_exclusive_ranked_all(&[RankedLock { lock, path, gates }], purpose, waiter, rank)
}

/// [`lock_exclusive`], ranked by companion gates (private lock files, never
/// held long) and taking every lock in `locks` in one acquisition: urgent
/// work goes before watcher work, and watcher work before ordinary work
/// (#2834).
///
/// A ranked waiter holds its own gate of every lock in its set shared while
/// it waits, and drops them once it has every lock; registration is the
/// moment the last of those gates is taken, a gate a lower attempt holds
/// for an instant being retried on a later poll. Every other attempt holds
/// the higher gates of its whole set exclusive across its non-blocking
/// attempts on the locks — a watcher attempt every urgent gate, an ordinary
/// attempt every urgent and then every watcher gate — and a failed attempt
/// releases those gates and any lock it took before sleeping. Holding the
/// gates across the attempts closes the check-then-act race a check released
/// first leaves open: no registered higher waiter on a lock in the set
/// exists at the instant of a lower attempt on it, so a higher waiter that
/// registers before the locks free cannot be passed by a ranked lower waiter
/// whose set shares a lock with it. Sets may differ, as a layout-1 agent's
/// two lifecycle locks and the one lock it keeps after a migration do: the
/// wider set registered on the narrower set's gates too. An urgent waiter
/// may try the locks before its shared gates are all registered, while a
/// lower attempt holds one for an instant; a watcher's registration is
/// retried each poll the same way, and it attempts only under the urgent
/// gates, or at the cap below. The guarantee starts at successful
/// registration on every gate of the waiter's set, and promises no
/// first-in-first-out order inside one rank: same-rank waiters race by
/// polling.
///
/// One acquisition is also what keeps a set from deadlocking or stalling
/// until the cap. Every flock here is non-blocking, a failed attempt holds
/// no lock and no exclusive gate while it sleeps, and the only gates held
/// across a sleep are the waiter's own, shared: a higher rank never waits
/// for a lower gate, and same-rank shared gates are compatible. So a waiter
/// that could take the first lock but not the second lets the first go
/// instead of holding it against the registered waiter it defers to.
///
/// Plain [`lock_exclusive`] waiters and programs that flock a lock file
/// directly are outside the guarantee, as is any participant that knows only
/// one gate or registers on a set that shares no lock with the waiter's.
///
/// A higher waiter that keeps arriving (a busy chat bridge) can keep lower
/// waiters waiting as long as it does; that is the point. But one that stops
/// while it waits (a stopped or stuck process holding a gate) must not hold
/// them off free locks for ever, so a waiter that has deferred for
/// [`PRIORITY_DEFERENCE`] without a break tries the locks again anyway. The
/// cap is the one explicit exception to the rank rule.
pub fn lock_exclusive_ranked_all(
    locks: &[RankedLock<'_>],
    purpose: &str,
    waiter: &dyn Waiter,
    rank: LockRank,
) -> Result<()> {
    lock_exclusive_ranked_all_with_deference(locks, purpose, waiter, rank, PRIORITY_DEFERENCE)
}

/// [`lock_exclusive_ranked_all`] with its deference cap named, so a test can
/// prove the cap in milliseconds instead of five minutes.
fn lock_exclusive_ranked_all_with_deference(
    locks: &[RankedLock<'_>],
    purpose: &str,
    waiter: &dyn Waiter,
    rank: LockRank,
    deference: Duration,
) -> Result<()> {
    let Some(first) = locks.first() else {
        return Ok(());
    };
    // No already-held shortcut here, unlike [`lock_exclusive`]: the ranked
    // lifecycle lock is how distinct operations in one thread (a sender
    // against a holder) exclude each other, and no lifecycle path re-takes
    // it while holding it — revive drops it before draining (#1723).
    let own_gates: Vec<(&File, &Path)> = match rank {
        LockRank::Urgent => locks
            .iter()
            .map(|lock| (lock.gates.urgent, lock.path))
            .collect(),
        LockRank::Watcher => locks
            .iter()
            .map(|lock| (lock.gates.watcher, lock.path))
            .collect(),
        LockRank::Ordinary => Vec::new(),
    };
    let release_own = |registered: &[bool]| {
        for ((gate, _), registered) in own_gates.iter().zip(registered) {
            if *registered {
                unlock_gates(&[gate]);
            }
        }
    };
    let mut registered = vec![false; own_gates.len()];
    let mut deferring_since: Option<Instant> = None;
    loop {
        // The higher gates first, every urgent gate before every watcher
        // gate, held across the attempts below; only then this waiter's own
        // gates, so a watcher never tries its gates before the urgent ones.
        let held = match hold_higher_gates(locks, rank, purpose) {
            Ok(held) => held,
            Err(error) => {
                release_own(&registered);
                return Err(error);
            }
        };
        for index in 0..own_gates.len() {
            if !registered[index] {
                // A refusal means a lower attempt holds the gate for an
                // instant; register on a later poll.
                let (gate, path) = own_gates[index];
                match try_gate(gate, true, path, purpose) {
                    Ok(taken) => registered[index] = taken,
                    Err(error) => {
                        unlock_gates(held.as_deref().unwrap_or_default());
                        release_own(&registered);
                        return Err(error);
                    }
                }
            }
        }
        let turn = match &held {
            Some(_) => {
                deferring_since = None;
                true
            }
            None => deferring_since.get_or_insert_with(Instant::now).elapsed() >= deference,
        };
        let held = held.unwrap_or_default();
        if turn {
            match try_ranked_locks(locks, purpose) {
                Ok(true) => {
                    unlock_gates(&held);
                    release_own(&registered);
                    return Ok(());
                }
                Ok(false) => {}
                Err(error) => {
                    unlock_gates(&held);
                    release_own(&registered);
                    return Err(error);
                }
            }
        }
        unlock_gates(&held);
        if waiter.cancelled() {
            release_own(&registered);
            return Err(Error::new(
                ErrorKind::Cancelled,
                format!(
                    "cancelled while waiting to lock {purpose}: {}",
                    display_path(first.path)
                ),
            ));
        }
        waiter.sleep(Duration::from_millis(10));
    }
}

/// [`try_lock_exclusive_ordinary_all`] for one lock.
pub fn try_lock_exclusive_ordinary(
    lock: &File,
    path: &Path,
    purpose: &str,
    gates: LockGates<'_>,
) -> Result<bool> {
    try_lock_exclusive_ordinary_all(&[RankedLock { lock, path, gates }], purpose)
}

/// One ordinary attempt on every lock in `locks`, without waiting: `true`
/// when all are now held exclusive, `false` when a lock or a gate is held,
/// with any lock taken first let go again. Every urgent gate and then every
/// watcher gate is held exclusive across the attempts, so a try-only caller
/// defers to a registered urgent or watcher waiter on any lock in its set
/// instead of racing it for locks that have just freed
/// (#2834). There is no deference cap here: a try-only
/// caller is retried by its own caller, and each retry is a fresh attempt.
pub fn try_lock_exclusive_ordinary_all(locks: &[RankedLock<'_>], purpose: &str) -> Result<bool> {
    let Some(held) = hold_higher_gates(locks, LockRank::Ordinary, purpose)? else {
        return Ok(false);
    };
    let taken = try_ranked_locks(locks, purpose);
    unlock_gates(&held);
    taken
}

/// Replace `path` with pretty-printed `value` and a final newline: write a private temporary in
/// the same directory, sync it, rename it over `path`, and sync the directory.
pub fn atomic_json(path: &Path, value: &Value) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        Error::invalid(format!("JSON path has no parent: {}", display_path(path)))
    })?;
    let (temporary, mut file) = temporary_file(parent)?;
    let write_result = (|| -> io::Result<()> {
        {
            let mut writer = BufWriter::new(&mut file);
            serde_json::to_writer_pretty(&mut writer, value).map_err(io::Error::other)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        sync_directory_io(parent)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result.map_err(|error| io_error("write durable JSON", path, error))
}

/// Create `path` holding `value`, failing with [`io::ErrorKind::AlreadyExists`] if any file
/// already has that name: the temporary is hard-linked to `path`, which never replaces.
pub fn atomic_json_create(path: &Path, value: &Value) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("JSON path has no parent"))?;
    let (temporary, mut file) = temporary_file_io(parent)?;
    let result = (|| {
        {
            let mut writer = BufWriter::new(&mut file);
            serde_json::to_writer_pretty(&mut writer, value).map_err(io::Error::other)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
        file.sync_all()?;
        fs::hard_link(&temporary, path)?;
        fs::remove_file(&temporary)?;
        sync_directory_io(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Whether `name` has the shape of a temporary that [`atomic_json`] writes:
/// `.message.<pid>.<sequence>`.
pub fn atomic_temporary_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(suffix) = name.strip_prefix(".message.") else {
        return false;
    };
    let Some((process, sequence)) = suffix.split_once('.') else {
        return false;
    };
    !process.is_empty()
        && !sequence.is_empty()
        && process.bytes().all(|byte| byte.is_ascii_digit())
        && sequence.bytes().all(|byte| byte.is_ascii_digit())
}

fn open_atomic_temporary_at(directory: &File, name: &OsStr) -> Result<Option<File>> {
    let name = CString::new(name.as_bytes())
        .map_err(|_| Error::invalid("durable JSON temporary name contains NUL".to_owned()))?;
    // SAFETY: `name` is NUL-terminated and outlives the call; the descriptor is checked below.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(io_error(
            "open durable JSON temporary without following links",
            Path::new(name.to_str().unwrap_or("<non-UTF8>")),
            error,
        ));
    }
    // SAFETY: openat returned a new descriptor that this call owns.
    Ok(Some(unsafe { File::from_raw_fd(descriptor) }))
}

fn validate_atomic_temporary(file: &File, path: &Path) -> Result<()> {
    let metadata = file
        .metadata()
        .map_err(|error| io_error("inspect durable JSON temporary", path, error))?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_file()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.permissions().mode() & 0o777 != 0o600
    {
        return Err(Error::unsafe_path(format!(
            "unsafe durable JSON temporary: {}",
            display_path(path)
        )));
    }
    Ok(())
}

/// Recognize one securely owned named temporary created by [`atomic_json`].
pub fn is_atomic_json_temporary(path: &Path) -> Result<bool> {
    let Some(name) = path.file_name().filter(|name| atomic_temporary_name(name)) else {
        return Ok(false);
    };
    let parent = path.parent().ok_or_else(|| {
        Error::invalid(format!(
            "durable JSON temporary has no parent: {}",
            display_path(path)
        ))
    })?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)
        .map_err(|error| io_error("open durable JSON temporary directory", parent, error))?;
    let Some(file) = open_atomic_temporary_at(&directory, name)? else {
        return Ok(false);
    };
    validate_atomic_temporary(&file, path)?;
    Ok(true)
}

/// Remove only securely recognized atomic-write residue and fsync the containing directory.
///
/// The containing state directory is private mode 0700 and the same UID is trusted. Linux has no
/// inode-conditional unlink, so the held descriptor plus immediate `fstatat` identity comparison
/// prevents traversal and accidental foreign-artifact removal but cannot defeat a malicious
/// same-UID process that swaps the pathname after that comparison.
pub fn cleanup_atomic_json_temporaries(directory: &Path) -> Result<()> {
    let directory_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(directory)
        .map_err(|error| io_error("open durable JSON temporary directory", directory, error))?;
    let mut removed = false;
    for entry in fs::read_dir(directory)
        .map_err(|error| io_error("scan durable JSON temporaries", directory, error))?
    {
        let entry = entry
            .map_err(|error| io_error("read durable JSON temporary entry", directory, error))?;
        let name = entry.file_name();
        if !atomic_temporary_name(&name) {
            continue;
        }
        let Some(file) = open_atomic_temporary_at(&directory_file, &name)? else {
            continue;
        };
        validate_atomic_temporary(&file, &entry.path())?;
        let metadata = file
            .metadata()
            .map_err(|error| io_error("inspect durable JSON temporary", &entry.path(), error))?;
        let name_c = CString::new(name.as_bytes())
            .map_err(|_| Error::invalid("durable JSON temporary name contains NUL".to_owned()))?;
        let mut current = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `name_c` is NUL-terminated and `current` is a writable stat buffer.
        let status = unsafe {
            libc::fstatat(
                directory_file.as_raw_fd(),
                name_c.as_ptr(),
                current.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(io_error(
                "revalidate durable JSON temporary",
                &entry.path(),
                error,
            ));
        }
        // SAFETY: fstatat succeeded, so it initialized the buffer.
        let current = unsafe { current.assume_init() };
        if current.st_dev != metadata.dev() || current.st_ino != metadata.ino() {
            return Err(Error::unsafe_path(format!(
                "durable JSON temporary changed before cleanup: {}",
                display_path(&entry.path())
            )));
        }
        // SAFETY: `name_c` is NUL-terminated and names an entry of the open directory.
        let status = unsafe { libc::unlinkat(directory_file.as_raw_fd(), name_c.as_ptr(), 0) };
        if status < 0 {
            return Err(io_error(
                "remove durable JSON temporary",
                &entry.path(),
                io::Error::last_os_error(),
            ));
        }
        removed = true;
    }
    if removed {
        directory_file
            .sync_all()
            .map_err(|error| io_error("sync durable JSON temporary directory", directory, error))?;
    }
    Ok(())
}

/// Create a new private temporary file in `parent`, named as [`atomic_temporary_name`] expects.
pub fn temporary_file(parent: &Path) -> Result<(PathBuf, File)> {
    temporary_file_io(parent)
        .map_err(|error| io_error("create durable JSON temporary", parent, error))
}

fn temporary_file_io(parent: &Path) -> io::Result<(PathBuf, File)> {
    for _ in 0..100 {
        let path = parent.join(format!(
            ".message.{}.{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique JSON temporary file",
    ))
}

/// Read and parse a JSON regular file owned by the caller, without following a link.
pub fn read_json(path: &Path) -> Result<Value> {
    read_json_with_policy(path, false)
}

/// [`read_json`], also requiring the file to be private to its owner.
pub fn read_private_json(path: &Path) -> Result<Value> {
    read_json_with_policy(path, true)
}

fn read_json_with_policy(path: &Path, require_private: bool) -> Result<Value> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| io_error("read JSON", path, error))?;
    let metadata = file
        .metadata()
        .map_err(|error| io_error("inspect JSON", path, error))?;
    if !metadata.file_type().is_file()
        || metadata.uid() != uid()
        || require_private && metadata.permissions().mode() & 0o077 != 0
    {
        return Err(Error::unsafe_path(format!(
            "unsafe JSON artifact: {}",
            display_path(path)
        )));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|error| io_error("read JSON", path, error))?;
    serde_json::from_str(&contents).map_err(|error| {
        Error::invalid(format!("cannot read JSON {}: {error}", display_path(path)))
    })
}

/// Move `source` to `destination`, refusing to replace an existing file, then sync both
/// directories.
///
/// The existence check and the rename are two steps; callers that race on one destination hold
/// a lock across them.
pub fn transition(source: &Path, destination: &Path) -> Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            return Err(Error::new(
                ErrorKind::Duplicate,
                format!(
                    "refusing to replace durable queue artifact {}",
                    display_path(destination)
                ),
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(io_error(
                "inspect durable queue destination",
                destination,
                error,
            ))
        }
    }
    fs::rename(source, destination)
        .map_err(|error| io_error("transition durable queue artifact", source, error))?;
    let destination_parent = destination.parent().expect("queue destination has parent");
    sync_directory(destination_parent)?;
    let source_parent = source.parent().expect("queue source has parent");
    if source_parent != destination_parent {
        sync_directory(source_parent)?;
    }
    Ok(())
}

/// Sync the directory at `path`, so the entries created or renamed in it are durable.
pub fn sync_directory(path: &Path) -> Result<()> {
    sync_directory_io(path).map_err(|error| io_error("sync durable queue directory", path, error))
}

/// A test's hook for [`DIRECTORY_SYNC_HOOK`].
#[cfg(any(test, feature = "test-hooks"))]
pub type DirectorySyncHook = Box<dyn FnMut(&Path) -> io::Result<()>>;

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Called on this thread with each directory just before it is synced, so a test can record
    /// the syncs or make one fail.
    pub static DIRECTORY_SYNC_HOOK: std::cell::RefCell<Option<DirectorySyncHook>> =
        const { std::cell::RefCell::new(None) };
}

fn sync_directory_io(path: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    DIRECTORY_SYNC_HOOK
        .with(|hook| hook.borrow_mut().as_mut().map_or(Ok(()), |hook| hook(path)))?;
    // The sync follows a link that names the directory itself
    // (#3158), exactly as the temporary and the rename already
    // do. Refusing it here protected nothing: the write had
    // landed, and the caller could only call that landed write a
    // failure. No ownership
    // check belongs here either, because callers also sync the
    // unowned parent of a directory they just created. The
    // boundaries stay where they were: private directories are
    // proved without following links before anything is written,
    // entries inside keep `O_NOFOLLOW`, and temporary cleanup,
    // the one path here that deletes, still refuses a linked
    // directory.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)?
        .sync_all()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_dropped_held_lock_is_free_while_a_forked_copy_of_its_descriptor_lives() {
        let directory = std::env::temp_dir().join(format!(
            "agent-queue-held-lock-{}-{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        create_private_directory(&directory, "test directory", true, false).unwrap();
        let path = directory.join("held.lock");
        let file = open_private_lock(&path, "test lock").unwrap();
        FileExt::try_lock_exclusive(&file).unwrap();
        // A child forked by another thread holds a copy of the descriptor until its exec.
        let forked = file.try_clone().unwrap();
        drop(HeldLock::new(file));
        let other = open_private_lock(&path, "test lock").unwrap();
        FileExt::try_lock_exclusive(&other).expect("the lock is free once its holder is dropped");
        drop((forked, other));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_lock_this_process_holds_is_never_taken_again() {
        // #1723: flock belongs to the open file description, so a second flock on a
        // file this process holds — through a fresh open, as a lifecycle path that
        // already holds a queue's locks calling back into queue code does — blocks
        // the process on itself. Every acquisition must see the held lock instead.
        let directory = std::env::temp_dir().join(format!(
            "agent-queue-reentrant-{}-{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        create_private_directory(&directory, "test directory", true, false).unwrap();
        let path = directory.join(".binding.lock");
        let outer = lock_exclusive_blocking(
            open_private_lock(&path, "test lock").unwrap(),
            &path,
            "test lock",
        )
        .unwrap();
        // The blocking acquisition and both polling acquisitions return at once.
        let nested = lock_exclusive_blocking(
            open_private_lock(&path, "test lock").unwrap(),
            &path,
            "test lock",
        )
        .unwrap();
        let polled = open_private_lock(&path, "test lock").unwrap();
        lock_exclusive(&polled, &path, "test lock", &Blocking).unwrap();
        // Another description still cannot take it while any guard lives.
        let contender = open_private_lock(&path, "test lock").unwrap();
        assert!(FileExt::try_lock_exclusive(&contender).is_err());
        drop(polled);
        drop(nested);
        // The nested guard's drop released nothing: the outer guard still holds.
        assert!(FileExt::try_lock_exclusive(&contender).is_err());
        drop(outer);
        FileExt::try_lock_exclusive(&contender).expect("free once the outer guard drops");
        drop(contender);
        fs::remove_dir_all(&directory).unwrap();
    }

    /// A waiter a test can park between polls and then pace, so registration
    /// is proved by gate state and the sleep count, never by sleeping alone
    /// (#2834). A parked waiter has made exactly the attempts its sleep count
    /// names, and holds only its own gate, shared.
    #[derive(Clone)]
    struct PacedWaiter {
        every_millis: Arc<AtomicU64>,
        sleeps: Arc<std::sync::atomic::AtomicUsize>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    }

    impl PacedWaiter {
        fn parked() -> Self {
            Self {
                every_millis: Arc::new(AtomicU64::new(60_000)),
                sleeps: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }
        }
        fn pace(&self, every_millis: u64) {
            self.every_millis.store(every_millis, Ordering::SeqCst);
        }
        fn wait_sleeps(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while self.sleeps.load(Ordering::SeqCst) < count {
                assert!(Instant::now() < deadline, "a ranked waiter never polled");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Waiter for PacedWaiter {
        fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }
        fn sleep(&self, _duration: Duration) {
            self.sleeps.fetch_add(1, Ordering::SeqCst);
            let started = Instant::now();
            while started.elapsed()
                < Duration::from_millis(self.every_millis.load(Ordering::SeqCst))
            {
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn a_tried_lock_defers_to_another_thread_and_holds_for_its_own() {
        let directory = std::env::temp_dir().join(format!(
            "agent-queue-tried-{}-{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        create_private_directory(&directory, "test directory", true, false).unwrap();
        let path = directory.join(".binding.lock");
        let outer = lock_exclusive_blocking(
            open_private_lock(&path, "test lock").unwrap(),
            &path,
            "test lock",
        )
        .unwrap();
        // This thread already holds it: one more guard, never a deferral.
        assert!(try_lock_exclusive(
            open_private_lock(&path, "test lock").unwrap(),
            &path,
            "test lock",
        )
        .unwrap()
        .is_some());
        let elsewhere = path.clone();
        let tried = thread::spawn(move || {
            try_lock_exclusive(
                open_private_lock(&elsewhere, "test lock").unwrap(),
                &elsewhere,
                "test lock",
            )
            .unwrap()
            .is_some()
        });
        assert!(
            !tried.join().unwrap(),
            "a held lock is deferred, not waited on"
        );
        drop(outer);
        assert!(try_lock_exclusive(
            open_private_lock(&path, "test lock").unwrap(),
            &path,
            "test lock",
        )
        .unwrap()
        .is_some());
        fs::remove_dir_all(&directory).unwrap();
    }

    fn ranked_scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-queue-ranked-{label}-{}-{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        create_private_directory(&dir, "test directory", true, true).unwrap();
        dir
    }

    /// Whether a fresh description finds the file at `path` flocked.
    fn flock_held(path: &Path) -> bool {
        let file = open_private_lock(path, "test probe").unwrap();
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                FileExt::unlock(&file).unwrap();
                false
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => true,
            Err(error) => panic!("probe {}: {error}", path.display()),
        }
    }

    fn spawn_ranked(
        dir: &Path,
        name: &'static str,
        rank: LockRank,
        pace: PacedWaiter,
        order: &Arc<Mutex<Vec<&'static str>>>,
    ) -> thread::JoinHandle<()> {
        let (dir, order) = (dir.to_owned(), Arc::clone(order));
        thread::spawn(move || {
            let lock_path = dir.join(".lock");
            let lock = open_private_lock(&lock_path, "test lock").unwrap();
            let urgent = open_private_lock(&dir.join(".urgent"), "test gate").unwrap();
            let watcher = open_private_lock(&dir.join(".watcher"), "test gate").unwrap();
            lock_exclusive_ranked(
                &lock,
                &lock_path,
                "test lock",
                &pace,
                LockGates {
                    urgent: &urgent,
                    watcher: &watcher,
                },
                rank,
            )
            .unwrap();
            let _held = HeldLock::unregistered(lock);
            order.lock().unwrap().push(name);
            thread::sleep(Duration::from_millis(30));
        })
    }

    #[test]
    fn urgent_then_watcher_then_ordinary_whatever_the_arrival_order() {
        // #2834: a watcher registers first, an ordinary waiter waits, and an
        // urgent waiter registers after both. The lower waiters then poll far
        // faster than the higher ones, so only rank can decide the order.
        let dir = ranked_scratch("order");
        let holder = open_private_lock(&dir.join(".lock"), "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));

        let watcher_pace = PacedWaiter::parked();
        let watcher = spawn_ranked(
            &dir,
            "watcher",
            LockRank::Watcher,
            watcher_pace.clone(),
            &order,
        );
        watcher_pace.wait_sleeps(1);
        assert!(flock_held(&dir.join(".watcher")), "the watcher registered");
        assert!(!flock_held(&dir.join(".urgent")), "its attempt let go");

        let ordinary_pace = PacedWaiter::parked();
        let ordinary = spawn_ranked(
            &dir,
            "ordinary",
            LockRank::Ordinary,
            ordinary_pace.clone(),
            &order,
        );
        ordinary_pace.wait_sleeps(1);
        assert!(
            !flock_held(&dir.join(".urgent")),
            "a failed ordinary attempt releases the gate it took"
        );

        let urgent_pace = PacedWaiter::parked();
        let urgent = spawn_ranked(
            &dir,
            "urgent",
            LockRank::Urgent,
            urgent_pace.clone(),
            &order,
        );
        urgent_pace.wait_sleeps(1);
        assert!(
            flock_held(&dir.join(".urgent")),
            "the urgent waiter registered"
        );
        assert!(flock_held(&dir.join(".watcher")));

        FileExt::unlock(&holder).unwrap();
        ordinary_pace.pace(5);
        watcher_pace.pace(20);
        urgent_pace.pace(50);
        for handle in [urgent, watcher, ordinary] {
            handle.join().unwrap();
        }
        assert_eq!(
            order.lock().unwrap().as_slice(),
            ["urgent", "watcher", "ordinary"]
        );
        assert!(!flock_held(&dir.join(".urgent")));
        assert!(!flock_held(&dir.join(".watcher")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_rank_waiters_all_complete_with_no_order_promised() {
        let dir = ranked_scratch("same-rank");
        let holder = open_private_lock(&dir.join(".lock"), "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut paces = Vec::new();
        let mut handles = Vec::new();
        for name in ["one", "two", "three"] {
            let pace = PacedWaiter::parked();
            handles.push(spawn_ranked(
                &dir,
                name,
                LockRank::Watcher,
                pace.clone(),
                &order,
            ));
            pace.wait_sleeps(1);
            paces.push(pace);
        }
        assert!(flock_held(&dir.join(".watcher")));
        FileExt::unlock(&holder).unwrap();
        for pace in &paces {
            pace.pace(5);
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let mut done = order.lock().unwrap().clone();
        done.sort_unstable();
        assert_eq!(done, ["one", "three", "two"]);
        assert!(!flock_held(&dir.join(".watcher")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_ranked_waiter_releases_its_gate() {
        let dir = ranked_scratch("cancel");
        let holder = open_private_lock(&dir.join(".lock"), "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        for (rank, gate) in [
            (LockRank::Watcher, ".watcher"),
            (LockRank::Urgent, ".urgent"),
        ] {
            let pace = PacedWaiter::parked();
            let waiting = {
                let (dir, pace) = (dir.clone(), pace.clone());
                thread::spawn(move || {
                    let lock_path = dir.join(".lock");
                    let lock = open_private_lock(&lock_path, "test lock").unwrap();
                    let urgent = open_private_lock(&dir.join(".urgent"), "test gate").unwrap();
                    let watcher = open_private_lock(&dir.join(".watcher"), "test gate").unwrap();
                    lock_exclusive_ranked(
                        &lock,
                        &lock_path,
                        "test lock",
                        &pace,
                        LockGates {
                            urgent: &urgent,
                            watcher: &watcher,
                        },
                        rank,
                    )
                })
            };
            pace.wait_sleeps(1);
            assert!(flock_held(&dir.join(gate)), "{rank:?} registered");
            pace.cancelled.store(true, Ordering::SeqCst);
            pace.pace(5);
            let error = waiting.join().unwrap().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Cancelled, "{error}");
            assert!(!flock_held(&dir.join(gate)), "{rank:?} gate released");
            assert!(flock_held(&dir.join(".lock")), "the holder still holds");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_deference_cap_lets_a_lower_waiter_try_anyway() {
        // #2834: a stopped gate holder must not hold lower work off a free
        // lock for ever. The internal duration proves the 300 s cap in
        // milliseconds; the sleep count proves the waiter deferred first.
        for (rank, stopped_gate) in [
            (LockRank::Ordinary, ".watcher"),
            (LockRank::Watcher, ".urgent"),
        ] {
            let dir = ranked_scratch(rank.as_str());
            let stopped = open_private_lock(&dir.join(stopped_gate), "test gate").unwrap();
            FileExt::try_lock_shared(&stopped).unwrap();
            let lock_path = dir.join(".lock");
            let lock = open_private_lock(&lock_path, "test lock").unwrap();
            let urgent = open_private_lock(&dir.join(".urgent"), "test gate").unwrap();
            let watcher = open_private_lock(&dir.join(".watcher"), "test gate").unwrap();
            let pace = PacedWaiter::parked();
            pace.pace(5);
            lock_exclusive_ranked_all_with_deference(
                &[RankedLock {
                    lock: &lock,
                    path: &lock_path,
                    gates: LockGates {
                        urgent: &urgent,
                        watcher: &watcher,
                    },
                }],
                "test lock",
                &pace,
                rank,
                Duration::from_millis(40),
            )
            .unwrap();
            assert!(
                pace.sleeps.load(Ordering::SeqCst) > 0,
                "{rank:?} deferred before the cap"
            );
            assert!(flock_held(&lock_path), "{rank:?} took the lock at the cap");
            drop((lock, urgent, watcher, stopped));
            let _ = fs::remove_dir_all(&dir);
        }
        assert_eq!(PRIORITY_DEFERENCE, Duration::from_secs(300));
    }

    #[test]
    fn a_try_only_ordinary_attempt_defers_to_either_gate() {
        let dir = ranked_scratch("try-only");
        let lock_path = dir.join(".lock");
        let attempt = || {
            let lock = open_private_lock(&lock_path, "test lock").unwrap();
            let urgent = open_private_lock(&dir.join(".urgent"), "test gate").unwrap();
            let watcher = open_private_lock(&dir.join(".watcher"), "test gate").unwrap();
            let taken = try_lock_exclusive_ordinary(
                &lock,
                &lock_path,
                "test lock",
                LockGates {
                    urgent: &urgent,
                    watcher: &watcher,
                },
            )
            .unwrap();
            if taken {
                FileExt::unlock(&lock).unwrap();
            }
            taken
        };
        assert!(attempt(), "a free lock and free gates");
        for gate in [".urgent", ".watcher"] {
            let registered = open_private_lock(&dir.join(gate), "test gate").unwrap();
            FileExt::try_lock_shared(&registered).unwrap();
            assert!(!attempt(), "a registered {gate} waiter is deferred to");
            FileExt::unlock(&registered).unwrap();
            assert!(!flock_held(&dir.join(".urgent")), "no gate stays held");
            assert!(!flock_held(&dir.join(".watcher")));
        }
        let holder = open_private_lock(&lock_path, "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        assert!(!attempt(), "a held lock");
        assert!(!flock_held(&dir.join(".urgent")));
        assert!(!flock_held(&dir.join(".watcher")));
        let _ = fs::remove_dir_all(&dir);
    }
    /// The two lock sets of one agent in two layouts, opened fresh.
    fn opened_sets(dir: &Path) -> Vec<(File, PathBuf, File, File)> {
        ["one", "two"]
            .iter()
            .map(|name| {
                let path = dir.join(format!("{name}.lock"));
                (
                    open_private_lock(&path, "test lock").unwrap(),
                    path,
                    open_private_lock(&dir.join(format!("{name}.urgent")), "test gate").unwrap(),
                    open_private_lock(&dir.join(format!("{name}.watcher")), "test gate").unwrap(),
                )
            })
            .collect()
    }

    fn ranked_sets(sets: &[(File, PathBuf, File, File)]) -> Vec<RankedLock<'_>> {
        sets.iter()
            .map(|(lock, path, urgent, watcher)| RankedLock {
                lock,
                path,
                gates: LockGates { urgent, watcher },
            })
            .collect()
    }

    #[test]
    fn one_acquisition_registers_every_gate_and_holds_no_partial_lock() {
        // #2834: the second lock is held, so an ordinary attempt on the set
        // can take the first lock and every gate, and a ranked attempt after
        // it the first lock too. Neither may sleep holding the first lock:
        // held, it would stall the registered waiter it defers to until the
        // cap. The ranked waiter registers on both sets' gates, so it takes
        // both locks first however fast the ordinary waiter then polls.
        let dir = ranked_scratch("one-acquisition");
        let holder = open_private_lock(&dir.join("two.lock"), "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let spawn = |name: &'static str, rank, pace: PacedWaiter| {
            let (dir, order) = (dir.clone(), Arc::clone(&order));
            thread::spawn(move || {
                let sets = opened_sets(&dir);
                lock_exclusive_ranked_all(&ranked_sets(&sets), "test lock", &pace, rank).unwrap();
                let _held: Vec<HeldLock> = sets
                    .into_iter()
                    .map(|(lock, ..)| HeldLock::unregistered(lock))
                    .collect();
                order.lock().unwrap().push(name);
                thread::sleep(Duration::from_millis(30));
            })
        };

        // Cancellation releases every gate of the set, and no lock with them.
        let cancelled_pace = PacedWaiter::parked();
        let cancelled = {
            let (dir, pace) = (dir.clone(), cancelled_pace.clone());
            thread::spawn(move || {
                let sets = opened_sets(&dir);
                lock_exclusive_ranked_all(
                    &ranked_sets(&sets),
                    "test lock",
                    &pace,
                    LockRank::Watcher,
                )
            })
        };
        cancelled_pace.wait_sleeps(1);
        assert!(flock_held(&dir.join("one.watcher")));
        assert!(flock_held(&dir.join("two.watcher")));
        cancelled_pace.cancelled.store(true, Ordering::SeqCst);
        cancelled_pace.pace(5);
        assert_eq!(
            cancelled.join().unwrap().unwrap_err().kind(),
            ErrorKind::Cancelled
        );
        assert!(!flock_held(&dir.join("one.watcher")));
        assert!(!flock_held(&dir.join("two.watcher")));
        assert!(!flock_held(&dir.join("one.lock")));

        let ordinary_pace = PacedWaiter::parked();
        let ordinary = spawn("ordinary", LockRank::Ordinary, ordinary_pace.clone());
        ordinary_pace.wait_sleeps(1);
        assert!(
            !flock_held(&dir.join("one.lock")),
            "a failed attempt let the first lock go before sleeping"
        );
        for gate in ["one.urgent", "two.urgent", "one.watcher", "two.watcher"] {
            assert!(!flock_held(&dir.join(gate)), "{gate} stayed held");
        }

        let urgent_pace = PacedWaiter::parked();
        let urgent = spawn("urgent", LockRank::Urgent, urgent_pace.clone());
        urgent_pace.wait_sleeps(1);
        assert!(flock_held(&dir.join("one.urgent")), "the first gate");
        assert!(flock_held(&dir.join("two.urgent")), "the second gate too");
        assert!(
            !flock_held(&dir.join("one.lock")),
            "the registered waiter holds no partial lock either"
        );

        FileExt::unlock(&holder).unwrap();
        ordinary_pace.pace(5);
        urgent_pace.pace(50);
        urgent.join().unwrap();
        ordinary.join().unwrap();
        assert_eq!(order.lock().unwrap().as_slice(), ["urgent", "ordinary"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_try_only_set_defers_to_a_later_gate_and_lets_an_earlier_lock_go() {
        // #2834: a try-only attempt on both layouts checks every gate across
        // both lock attempts, and a busy second lock leaves the first free.
        let dir = ranked_scratch("try-only-set");
        let attempt = || {
            let sets = opened_sets(&dir);
            let taken = try_lock_exclusive_ordinary_all(&ranked_sets(&sets), "test lock").unwrap();
            if taken {
                for (lock, ..) in &sets {
                    FileExt::unlock(lock).unwrap();
                }
            }
            taken
        };
        assert!(attempt(), "free locks and gates");
        let registered = open_private_lock(&dir.join("two.watcher"), "test gate").unwrap();
        FileExt::try_lock_shared(&registered).unwrap();
        assert!(!attempt(), "a waiter on the second set is deferred to");
        assert!(!flock_held(&dir.join("one.lock")));
        assert!(!flock_held(&dir.join("one.urgent")), "no gate stays held");
        FileExt::unlock(&registered).unwrap();

        let holder = open_private_lock(&dir.join("two.lock"), "test lock").unwrap();
        FileExt::try_lock_exclusive(&holder).unwrap();
        assert!(!attempt(), "the second lock is held");
        assert!(
            !flock_held(&dir.join("one.lock")),
            "the first lock was let go again"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_directory_named_through_a_symlink_still_writes() {
        // #3158, in the shape the first live helper carry met:
        // the unit names `bridge`, and that name is a symlink to
        // the real state directory. The temporary and the rename
        // followed it, then the sync refused it with ENOTDIR, so
        // a landed write read as a failure. Discovery resolves
        // the bridge's own link before the deploy writes, and
        // the writer keeps no second copy of that trap for the
        // callers discovery doesn't cover.
        let root = ranked_scratch("symlinked-state");
        let real = root.join("bridges/coordinator");
        create_private_directory(&real, "test directory", true, false).unwrap();
        let named = root.join("bridge");
        std::os::unix::fs::symlink(&real, &named).unwrap();
        atomic_json(
            &named.join("bridge.json"),
            &serde_json::json!({"config": {"outbound_command": {"executable": "/pinned/helper"}}}),
        )
        .unwrap();
        let written = fs::read_to_string(real.join("bridge.json")).unwrap();
        assert!(written.contains("/pinned/helper"), "{written}");
        assert_eq!(
            fs::metadata(real.join("bridge.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // Entries keep their boundary, and so does deletion. A
        // link planted inside isn't read through, a write over
        // its name replaces the link rather than its target, and
        // temporary cleanup still refuses the linked directory.
        let outside = root.join("outside.json");
        fs::write(&outside, "{}\n").unwrap();
        std::os::unix::fs::symlink(&outside, real.join("planted.json")).unwrap();
        assert!(read_json(&named.join("planted.json")).is_err());
        atomic_json(
            &named.join("planted.json"),
            &serde_json::json!({"replaced": true}),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "{}\n");
        assert!(fs::symlink_metadata(real.join("planted.json"))
            .unwrap()
            .file_type()
            .is_file());
        assert!(cleanup_atomic_json_temporaries(&named).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
