//! Moving a registry from layout 1 to layout 2 (#593 registry-agents-subdir).
//!
//! The layouts themselves are described by the shared registry resolver. This module moves agents
//! between them: `agentctl migrate-layout` on request, and [`auto_migrate`] before any command that
//! writes.
//!
//! **One agent at a time, atomically.** Each agent moves by one no-replace `renameat2` of its
//! directory from `REGISTRY/<name>` to `REGISTRY/agents/<name>`, while this process holds the
//! agent's layout-1 lifecycle lock (the one older builds take), its layout-2 lock, and the
//! registry's identity lock, so no build that honours either lock sees it half-moved. A crash
//! leaves each agent wholly in one layout, and a rerun continues.
//!
//! **Agents in use stay.** A directory that another process has open, or works in (a headless
//! wrapper serving its socket, a drain holding its queue lock, an older build's long-running
//! process), is left in layout 1 and reported: moving it would leave that process writing to
//! paths that no longer exist. A later run moves it once it is idle. Whether a lock file is held
//! is decided by taking it, without waiting (#2636): the migration takes every lock file in the
//! directory and holds them through the rename, so a wrapper or drain that starts meanwhile is
//! refused instead of running in a directory that is moving. A move first creates the lock files
//! a starter would create itself (`headless.lock`, the queue's), inside the directory it moves.
//!
//! **Lock files.** The migration takes both lifecycle locks in one
//! acquisition as ordinary ranked work within its own wait
//! (#2834 agentctl-delivery-lag), checking both layouts' gates across both
//! lock attempts and holding neither lock while it sleeps. A waiter that
//! resolved layout 1 registers on both layouts' gates in its one acquisition
//! the same way, so neither this migration nor a lower-ranked participant
//! that resolves layout 2 after the move can pass it before the deference
//! cap; when the move went first, that waiter already holds the layout-2
//! lock its set included, so there is no retake for a lower waiter to slip
//! into. The identity lock has no ranks. After an agent moves, its layout-1 lock files are deleted while they are held,
//! the watcher companion with the rest, and so are layout-1 lock files no agent uses any more.
//! Only files that were there before the move count as removed. A lock file someone holds is kept. The
//! registry-wide `.coordinator.lock` is always kept: layout 1 also used it for an agent named
//! `coordinator`, but it is the designation lock.
//!
//! **Older builds** cannot see a moved agent, and the tripwire `agents/agent.json` makes them
//! refuse to start, adopt, or deliver in the registry (see the user guide's Registry layout): they fail
//! closed, and never write into `agents/`. Upgrade every agentctl that uses a registry (the chat
//! bridge, the agent watcher, restore units, the slot manager's liveness probe) before migrating it.

use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use agent_queue::fsio::HeldLock;
use agent_queue::registry::{self, Location};
use fs2::FileExt;
use serde_json::{json, Value};

use crate::agent::{self, AgentError};

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// The environment variable that turns [`auto_migrate`] off (`0`, `false`, `no` or `off`).
pub const AUTO_MIGRATE_VARIABLE: &str = "AGENTCTL_LAYOUT_AUTO_MIGRATE";

/// How [`migrate`] runs.
#[derive(Clone, Copy, Debug)]
pub struct MigrateOptions {
    /// Move agents and delete lock files; without it, only report what would happen.
    pub apply: bool,
    /// How long to wait for a busy lock before leaving that agent where it is.
    pub wait: Duration,
}

/// After taking `location`'s lifecycle lock `file` at `path` for `agent`: is that still the lock
/// that guards the agent? Not when a migration moved the agent meanwhile, or deleted the lock
/// file this process was waiting on.
///
/// # Errors
///
/// The agent cannot be located, or the lock cannot be inspected.
pub(crate) fn lock_still_current(
    registry: &Path,
    agent: &str,
    location: Location,
    file: &File,
    path: &Path,
) -> Result<bool> {
    if registry::locate(registry, agent)? != location {
        return Ok(false);
    }
    let held = file
        .metadata()
        .map_err(|error| fail(format!("cannot inspect agent lifecycle lock: {error}")))?;
    Ok(match fs::symlink_metadata(path) {
        Ok(named) => named.dev() == held.dev() && named.ino() == held.ino(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect agent lifecycle lock {}: {error}",
                path.display()
            )))
        }
    })
}

/// Lock `file` exclusively, trying until `wait` has passed; `false` when it stayed busy. The
/// caller holds the lock in a [`HeldLock::unregistered`], so it is unlocked explicitly: released
/// by close alone, it would stay held until any child another thread forked meanwhile execs.
fn lock_within(file: &File, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if FileExt::try_lock_exclusive(file).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// One layout's opened lifecycle lock and rank gates, in the set
/// [`open_lifecycle_locks`] names for one acquisition (#2834).
pub(crate) struct LifecycleLockFiles {
    location: Location,
    lock: File,
    path: PathBuf,
    urgent_gate: File,
    watcher_gate: File,
}

impl LifecycleLockFiles {
    fn ranked(&self) -> agent_queue::fsio::RankedLock<'_> {
        agent_queue::fsio::RankedLock {
            lock: &self.lock,
            path: &self.path,
            gates: agent_queue::fsio::LockGates {
                urgent: &self.urgent_gate,
                watcher: &self.watcher_gate,
            },
        }
    }
}

/// The lifecycle locks an agent at `location` is taken through, opened in
/// lock order: a layout-1 agent through its layout-1 lock, the one older
/// builds take, and then its layout-2 lock; a layout-2 agent through that
/// lock alone. Every current participant takes the set in one ranked
/// acquisition, so a layout-1 waiter registers on, or checks, both layouts'
/// gates at once instead of meeting the layout-2 gates only after the layout-1
/// lock (#2834). It creates the lock files, never `locks/` itself.
pub(crate) fn open_lifecycle_locks(
    registry: &Path,
    agent: &str,
    location: Location,
) -> Result<Vec<LifecycleLockFiles>> {
    let locations: &[Location] = match location {
        Location::Legacy => &[Location::Legacy, Location::Current],
        Location::Current => &[Location::Current],
    };
    locations
        .iter()
        .map(|&location| {
            let paths = registry::lock_paths(registry, agent, location);
            Ok(LifecycleLockFiles {
                location,
                lock: agent::open_private_lock(&paths.lifecycle, "agent lifecycle lock")?,
                path: paths.lifecycle,
                urgent_gate: agent::open_private_lock(
                    &paths.urgent_gate,
                    "agent lifecycle rank lock",
                )?,
                watcher_gate: agent::open_private_lock(
                    &paths.watcher_gate,
                    "agent lifecycle watcher lock",
                )?,
            })
        })
        .collect()
}

/// `files` as the ranked set the queue library takes in one acquisition.
pub(crate) fn ranked_lifecycle_locks(
    files: &[LifecycleLockFiles],
) -> Vec<agent_queue::fsio::RankedLock<'_>> {
    files.iter().map(LifecycleLockFiles::ranked).collect()
}

/// The held locks of `files` that still guard `agent`, or `None` when none
/// of the set does and the caller must start again. A set whose first lock
/// is still current is kept whole. A layout-1 set whose agent a migration
/// moved meanwhile already holds the layout-2 lock, so only the stale
/// layout-1 lock is let go: retaking the current lock would reopen exactly
/// the window one acquisition closed, for a lower waiter to pass a ranked
/// waiter whose gates the acquisition has just released (#2834). A lock let
/// go here is unlocked explicitly, never by close alone.
pub(crate) fn current_lifecycle_locks(
    registry: &Path,
    agent: &str,
    files: Vec<LifecycleLockFiles>,
) -> Result<Option<Vec<File>>> {
    let still = |file: &LifecycleLockFiles| {
        lock_still_current(registry, agent, file.location, &file.lock, &file.path)
    };
    let outcome = (|| -> Result<Option<usize>> {
        if still(&files[0])? {
            Ok(Some(0))
        } else if files.len() > 1 && still(&files[1])? {
            Ok(Some(1))
        } else {
            Ok(None)
        }
    })();
    let unlock = |files: &[LifecycleLockFiles]| {
        for file in files {
            let _ = FileExt::unlock(&file.lock);
        }
    };
    match outcome {
        Ok(Some(start)) => {
            unlock(&files[..start]);
            Ok(Some(
                files
                    .into_iter()
                    .skip(start)
                    .map(|file| file.lock)
                    .collect(),
            ))
        }
        Ok(None) => {
            unlock(&files);
            Ok(None)
        }
        Err(error) => {
            unlock(&files);
            Err(error)
        }
    }
}

/// Both of a layout-1 agent's lifecycle locks in one acquisition at ordinary
/// rank within `wait` (#2834): the files, held exclusive in lock order, or
/// `None` when a lock or a gate stayed busy for the whole wait. The ranked
/// wait's own 300 s deference cap still applies inside a longer wait.
fn lifecycle_locks_within(
    registry: &Path,
    agent: &str,
    wait: Duration,
) -> Result<Option<Vec<File>>> {
    struct Until(Instant);
    impl agent_queue::fsio::Waiter for Until {
        fn cancelled(&self) -> bool {
            Instant::now() >= self.0
        }
        fn sleep(&self, duration: Duration) {
            thread::sleep(duration);
        }
    }
    let files = open_lifecycle_locks(registry, agent, Location::Legacy)?;
    match agent_queue::fsio::lock_exclusive_ranked_all(
        &ranked_lifecycle_locks(&files),
        "agent lifecycle",
        &Until(Instant::now() + wait),
        agent_queue::fsio::LockRank::Ordinary,
    ) {
        Ok(()) => Ok(Some(files.into_iter().map(|file| file.lock).collect())),
        Err(error) if error.kind() == agent_queue::ErrorKind::Cancelled => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A process other than this one whose working directory is inside `directory`, as
/// `{pid, comm}` (#2217: a report never carries a raw command line). Only working directories are read: listing every process's open files costs
/// seconds on a busy host, and the lock files inside the directory ([`take_locks_inside`]) cover
/// the programs that keep it open. Another user's processes cannot use a private registry.
fn working_inside(directory: &Path) -> Option<Value> {
    let canonical = fs::canonicalize(directory).ok()?;
    let own = std::process::id();
    for process in fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|pid| pid.parse::<u64>().ok())
        else {
            continue;
        };
        if pid == u64::from(own) {
            continue;
        }
        if fs::read_link(process.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(&canonical)) {
            return Some(json!({
                "pid": pid,
                "comm": crate::lock_wait::comm_of(pid).unwrap_or_default(),
            }));
        }
    }
    None
}

/// The lock files a starter creates while it holds no other lock in the agent directory: a
/// headless wrapper's, and the queue's own (the queue's only when its directory exists). A move
/// creates them ahead (#2636), so a starter that comes mid-move opens the lock the migration
/// holds and is refused, where a lock file it created after the listing would slip through.
/// Every other lock file in the directory, an item's claim lock, is created only under the
/// queue's delivery lock.
const STARTER_LOCKS: [&str; 1] = ["headless.lock"];
const QUEUE_LOCKS: [&str; 2] = [".delivery.lock", ".binding.lock"];
/// Listings of the agent directory's lock files before the migration gives up on an agent whose
/// lock files keep appearing.
const LISTING_PASSES: usize = 4;

/// The lock files inside agent directory `directory`, sorted: every `*.lock` at its top level and
/// one level down (a headless wrapper's `headless.lock`, a drain's `queue/.delivery.lock`), and
/// the claim lock of each item a drain is delivering (`queue/inflight/*.claim`). A symlinked
/// subdirectory is not descended (its lock files would live outside the agent directory).
///
/// An error listing the agent directory, a subdirectory or `queue/inflight`, or inspecting an
/// entry, is returned; an entry or subdirectory that went away meanwhile is skipped.
fn lock_files_inside(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut candidates = Vec::new();
    for entry in listing(directory, false)? {
        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if kind.is_dir() {
            candidates.extend(listing(&path, true)?.iter().map(fs::DirEntry::path));
        } else {
            candidates.push(path);
        }
    }
    candidates.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "lock")
    });
    let inflight = directory.join("queue").join("inflight");
    if is_real_directory(&inflight)? {
        candidates.extend(
            listing(&inflight, true)?
                .iter()
                .map(fs::DirEntry::path)
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "claim")
                }),
        );
    }
    candidates.sort();
    Ok(candidates)
}

/// Whether `path` is a directory, not a symlink to one; `false` when it is gone. Any other error
/// is returned: a directory that cannot be inspected must not read as absent.
fn is_real_directory(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The entries of `directory`. Any error is returned, the error of an entry included, except,
/// with `gone_ok`, a directory that is gone: an unreadable listing must never read as "no lock
/// files" (#2636).
fn listing(directory: &Path, gone_ok: bool) -> std::io::Result<Vec<fs::DirEntry>> {
    #[cfg(test)]
    if tests::UNLISTABLE.with(|unlistable| unlistable.borrow().as_deref() == Some(directory)) {
        return Err(std::io::Error::from_raw_os_error(libc::EMFILE));
    }
    match fs::read_dir(directory) {
        Ok(entries) => entries.collect(),
        Err(error) if gone_ok && error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Create the lock files a starter would create itself, when missing (see [`STARTER_LOCKS`]),
/// inside the directory being moved; why not, if one cannot be.
fn create_starter_locks(directory: &Path) -> Option<String> {
    let mut paths: Vec<PathBuf> = STARTER_LOCKS
        .iter()
        .map(|name| directory.join(name))
        .collect();
    let queue = directory.join("queue");
    match is_real_directory(&queue) {
        Ok(true) => paths.extend(QUEUE_LOCKS.iter().map(|name| queue.join(name))),
        Ok(false) => {}
        Err(error) => return Some(format!("cannot inspect {}: {error}", queue.display())),
    }
    paths.iter().find_map(|path| {
        agent::open_private_lock(path, "agent lock file")
            .err()
            .map(|error| error.to_string())
    })
}

/// The process `/proc/locks` names as the holder of the lock file at `path`. Naming only: a read
/// of `/proc/locks` can miss a held lock's line on a busy host (#2636), so whether a lock is held
/// is decided by taking it ([`take_locks_inside`]).
fn holder_named(path: &Path) -> Option<u64> {
    #[cfg(test)]
    if tests::HIDE_HOLDERS.with(std::cell::Cell::get) {
        return None;
    }
    crate::lock_wait::holder_of(path)
}

/// Take every lock file inside agent directory `directory` without waiting, adding each to
/// `taken`; the reason the directory is in use when one is held.
///
/// Whether a lock is held is decided by the lock itself (#2636
/// agentctl-layout-migration-held-check-fails-open): a read of `/proc/locks` can miss a held
/// lock's line on a busy host, which let a check that only read it move a wrapper-held agent.
/// `/proc/locks` only names the holder. The caller keeps `taken` across the move, so no one can
/// take a lock mid-move; each lock is unlocked explicitly when it drops. When `moving`, the
/// starters' lock files are created first (a report writes nothing); any other lock file that
/// has gone is skipped, never recreated. The directory is listed again after each pass, until a
/// listing finds nothing new.
fn take_locks_inside(directory: &Path, taken: &mut Vec<HeldLock>, moving: bool) -> Option<String> {
    if moving {
        if let Some(reason) = create_starter_locks(directory) {
            return Some(reason);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for _ in 0..LISTING_PASSES {
        let listed = match lock_files_inside(directory) {
            Ok(listed) => listed,
            Err(error) => return Some(format!("cannot list its lock files: {error}")),
        };
        let fresh: Vec<PathBuf> = listed
            .into_iter()
            .filter(|path| !seen.contains(path))
            .collect();
        if fresh.is_empty() {
            return None;
        }
        #[cfg(test)]
        tests::AFTER_LISTING.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });
        seen.extend(fresh.iter().cloned());
        if let Some(reason) = take_lock_files(directory, &fresh, taken) {
            return Some(reason);
        }
    }
    Some("its lock files kept changing while it was checked".to_owned())
}

/// Take each lock file in `paths` without waiting (see [`take_locks_inside`]).
fn take_lock_files(
    directory: &Path,
    paths: &[PathBuf],
    taken: &mut Vec<HeldLock>,
) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;

    for path in paths {
        let file = match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if error.raw_os_error() == Some(libc::EISDIR) => continue,
            Err(error) => {
                return Some(format!(
                    "cannot open its lock file {}: {error}",
                    path.display()
                ))
            }
        };
        if let Err(error) = FileExt::try_lock_exclusive(&file) {
            if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Some(format!(
                    "cannot lock its lock file {}: {error}",
                    path.display()
                ));
            }
            let held = path.strip_prefix(directory).unwrap_or(path).display();
            return Some(match holder_named(path) {
                Some(pid) => format!(
                    "in use by process {pid} ({}), which holds {held}",
                    crate::lock_wait::comm_of(pid).unwrap_or_default()
                ),
                None => format!("in use: another process holds {held}"),
            });
        }
        taken.push(HeldLock::unregistered(file));
    }
    None
}

/// Why agent directory `directory` must stay where it is, when its record names a path inside it
/// (a turn runner's runtime home, say): moving the directory would leave that path dangling.
fn record_names_its_directory(directory: &Path) -> Option<String> {
    let text = fs::read_to_string(directory.join("agent.json")).ok()?;
    let mut spellings = vec![directory.display().to_string()];
    if let Ok(canonical) = fs::canonicalize(directory) {
        spellings.push(canonical.display().to_string());
    }
    spellings
        .iter()
        .any(|spelling| {
            text.contains(&format!("{spelling}/")) || text.contains(&format!("{spelling}\""))
        })
        .then(|| {
            "its record names paths inside its directory (a turn runner's runtime home); retire \
             or restart it to move it"
                .to_owned()
        })
}

/// Why a layout-1 directory cannot move now, if it cannot: a process works in it or
/// holds a lock file in it, or its record names paths inside it. Its lock files are taken
/// (#2636): into `taken` when the caller holds them across the move, else released before this
/// returns, so a report takes the same view as a move.
fn unmovable(legacy: &Path, taken: Option<&mut Vec<HeldLock>>) -> Option<String> {
    if let Some(user) = working_inside(legacy) {
        return Some(format!(
            "in use by process {} ({})",
            user["pid"],
            user["comm"].as_str().unwrap_or("")
        ));
    }
    let moving = taken.is_some();
    let mut released = Vec::new();
    let held = taken.unwrap_or(&mut released);
    if let Some(reason) = take_locks_inside(legacy, held, moving) {
        held.clear();
        return Some(reason);
    }
    record_names_its_directory(legacy)
}

/// Delete the lock file at `path` if nobody holds it, holding it while it goes so no other
/// process can be granted it in between; `Ok(false)` when it was already gone. `already_held` is
/// this process's own locked handle on it.
fn remove_lock_file(path: &Path, already_held: Option<&File>) -> std::result::Result<bool, String> {
    let opened;
    let _held = match already_held {
        Some(file) => file,
        None => {
            if !path.exists() {
                return Ok(false);
            }
            let file = agent::open_private_lock(path, "layout-1 lock file")
                .map_err(|error| error.to_string())?;
            if FileExt::try_lock_exclusive(&file).is_err() {
                return Err("held by another process".to_owned());
            }
            opened = HeldLock::unregistered(file);
            &*opened
        }
    };
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// Move one layout-1 agent; `Ok(None)` when it moved, `Ok(Some(reason))` when it was left.
fn move_agent(
    registry: &Path,
    name: &str,
    wait: Duration,
    removed: &mut Vec<String>,
    kept: &mut Vec<Value>,
) -> Result<Option<String>> {
    let legacy = registry::legacy_directory(registry, name);
    // Belt to legacy_agents' braces: never move a directory that is not
    // positively an agent, whatever a future caller hands us (#1425).
    if !legacy.join("agent.json").is_file() {
        return Ok(Some(
            "no agent record; not positively identified as a legacy agent directory".to_owned(),
        ));
    }
    let legacy_paths = registry::lock_paths(registry, name, Location::Legacy);
    let legacy_lock_path = legacy_paths.lifecycle.clone();
    // The ranked attempt creates a gate that was absent; only a file that
    // was there before the move counts as removed below, so an applied
    // migration reports what its dry run promised (#2834).
    let legacy_existed: Vec<PathBuf> = [
        &legacy_paths.lifecycle,
        &legacy_paths.urgent_gate,
        &legacy_paths.watcher_gate,
    ]
    .into_iter()
    .filter(|path| fs::symlink_metadata(path).is_ok())
    .cloned()
    .collect();
    // Both locks in one ordinary acquisition, so the move neither races a
    // waiter registered on either layout's gates nor holds the legacy lock
    // while it defers on the current one (#2834).
    let Some(mut locks) = lifecycle_locks_within(registry, name, wait)? else {
        return Ok(Some("its lifecycle lock is busy".to_owned()));
    };
    let legacy_lock = HeldLock::unregistered(locks.remove(0));
    let _current_lock = HeldLock::unregistered(locks.pop().expect("the layout-2 lock"));
    // Layout 1 gave an agent named `identity` the registry identity lock as its own lock, which
    // this process already holds.
    let identity_path = registry.join(".identity.lock");
    let _identity = if legacy_lock_path == identity_path {
        None
    } else {
        let identity = agent::open_private_lock(&identity_path, "agent identity lock")?;
        if !lock_within(&identity, wait) {
            return Ok(Some("the registry identity lock is busy".to_owned()));
        }
        Some(HeldLock::unregistered(identity))
    };
    // The agent directory's own lock files, held from the in-use check until the move is done;
    // declared after the locks above, so they are released first.
    let mut inside: Vec<HeldLock> = Vec::new();
    // Everything is held: check again what is where, and whether anything uses it now.
    let metadata = match fs::symlink_metadata(&legacy) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some("it disappeared before it could be moved".to_owned()))
        }
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect {}: {error}",
                legacy.display()
            )))
        }
    };
    if !metadata.file_type().is_dir() {
        return Ok(Some("it is not a directory".to_owned()));
    }
    if let Err(error) = agent::validate_private_directory(&legacy, "agent directory", false) {
        return Ok(Some(error.to_string()));
    }
    if let Some(reason) = unmovable(&legacy, Some(&mut inside)) {
        return Ok(Some(reason));
    }
    let current = registry::current_directory(registry, name);
    if fs::symlink_metadata(&current).is_ok() {
        return Ok(Some(format!(
            "{} already exists; keep one of the two directories",
            current.display()
        )));
    }
    let agents = registry::agents_directory(registry);
    let source = open_directory(registry)?;
    let destination = open_directory(&agents)?;
    #[cfg(test)]
    tests::BEFORE_RENAME.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    crate::subagents::rename_agent_directory(&source, name, &destination, name).map_err(
        |error| {
            fail(format!(
                "cannot move agent directory {} to {}: {error}",
                legacy.display(),
                current.display()
            ))
        },
    )?;
    for parent in [&destination, &source] {
        parent
            .sync_all()
            .map_err(|error| fail(format!("cannot sync agent registry: {error}")))?;
    }
    // The layout-1 locks guard nothing now. The designation lock shares the name of agent
    // `coordinator`'s layout-1 lock and stays, like the identity and restore locks.
    for (path, held) in [
        (legacy_paths.watcher_gate, None),
        (legacy_paths.urgent_gate, None),
        (legacy_lock_path, Some(&*legacy_lock)),
    ] {
        if is_fixed_lock(&path) {
            continue;
        }
        match remove_lock_file(&path, held) {
            Ok(true) if legacy_existed.contains(&path) => {
                removed.push(path.display().to_string());
            }
            Ok(_) => {}
            Err(reason) => kept.push(json!({"path": path.display().to_string(), "reason": reason})),
        }
    }
    Ok(None)
}

fn is_fixed_lock(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix('.'))
        .and_then(|name| name.strip_suffix(".lock"))
        .is_some_and(|stem| registry::FIXED_LOCK_STEMS.contains(&stem))
}

fn open_directory(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| fail(format!("cannot open {}: {error}", path.display())))
}

/// The layout a registry is in: `"empty"`, `"1"`, `"2"` or `"mixed"`.
fn layout_of(legacy: usize, current: usize, legacy_locks: usize) -> &'static str {
    match (legacy > 0 || legacy_locks > 0, current > 0) {
        (false, false) => "empty",
        (true, false) => "1",
        (false, true) => "2",
        (true, true) => "mixed",
    }
}

/// The layout-1 names that are agents (not strays) and the strays, both sorted.
///
/// Only a directory holding an agent record is positively an agent. A
/// recordless top-level directory is a stray — reported, never moved —
/// whether or not a layout-2 agent shares its name, so an unknown
/// directory a newer build created (`restore/` before it was reserved)
/// can never be swept into `agents/` as if it were one (#1425).
fn legacy_agents(registry: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let mut strays = registry::stray_names(registry)?;
    let mut agents = Vec::new();
    for name in registry::legacy_names(registry)? {
        if strays.contains(&name) {
            continue;
        }
        if registry::legacy_directory(registry, &name)
            .join("agent.json")
            .is_file()
        {
            agents.push(name);
        } else {
            strays.push(name);
        }
    }
    strays.sort();
    Ok((agents, strays))
}

/// The layout-2 registry this path nests inside, if it is that registry's `agents/` dir.
/// Pointing a registry at `REGISTRY/agents` makes every agent look like a layout-1 agent
/// of a registry rooted there; migrating would move each into `agents/agents/<name>`.
fn nested_agents_registry(registry: &Path) -> Option<PathBuf> {
    if registry.file_name().and_then(|name| name.to_str()) != Some(registry::AGENTS) {
        return None;
    }
    let parent = registry.parent()?;
    let markers = [
        parent.join(registry::AGENTS).join(registry::TRIPWIRE),
        parent.join(".renames").join(registry::RENAMES_TRIPWIRE),
        parent.join("profiles.json"),
        parent.join("coordinator.json"),
    ];
    markers
        .iter()
        .any(|marker| marker.exists())
        .then(|| parent.to_path_buf())
}

/// Move every layout-1 agent of `registry` to layout 2 and delete the layout-1 lock files
/// nobody holds; with `apply` off, only report. Running it again does nothing more.
///
/// The report: `registry`, `apply`, `layout_before` and `layout` (`empty`, `1`, `2` or `mixed`),
/// `moved` (or `would_move`), `left` (`[{name, reason}]`), `conflicts` (names with an agent in
/// both layouts), `strays` (top-level directories without an agent record, so never positively
/// identified as agents: queue-by-path leftovers beside a layout-2 agent and unknown directories
/// alike; reported, never moved), `removed_lock_files`
/// (count; `would_remove_lock_files` without `apply`), `kept_lock_files` (`[{path, reason}]`),
/// `legacy_support_ends` and `removal_issue`.
///
/// # Errors
///
/// The registry is unsafe or cannot be listed, or layout 2 cannot be prepared.
pub fn migrate(registry: &Path, options: MigrateOptions) -> Result<Value> {
    let mut report = json!({
        "registry": registry.display().to_string(),
        "apply": options.apply,
        "legacy_support_ends": registry::LEGACY_SUPPORT_ENDS,
        "removal_issue": registry::REMOVAL_ISSUE,
    });
    let (moved_key, removed_key) = if options.apply {
        ("moved", "removed_lock_files")
    } else {
        ("would_move", "would_remove_lock_files")
    };
    if let Some(nested) = nested_agents_registry(registry) {
        return Err(fail(format!(
            "{} is the agents/ subdirectory of the registry at {}; refusing to migrate a registry nested inside another registry",
            registry.display(),
            nested.display()
        )));
    }
    if !registry.exists() {
        report["layout_before"] = json!("empty");
        report["layout"] = json!("empty");
        report[moved_key] = json!([]);
        report["left"] = json!([]);
        report["conflicts"] = json!([]);
        report["strays"] = json!([]);
        report[removed_key] = json!(0);
        report["kept_lock_files"] = json!([]);
        return Ok(report);
    }
    agent::validate_private_directory(registry, "agent registry", false)?;
    let (legacy, strays) = legacy_agents(registry)?;
    let current = registry::current_names(registry)?;
    let legacy_locks = registry::legacy_lock_files(registry)?;
    let layout_before = layout_of(legacy.len(), current.len(), legacy_locks.len());
    let conflicts: Vec<String> = legacy
        .iter()
        .filter(|name| current.contains(name))
        .cloned()
        .collect();
    let candidates: Vec<String> = legacy
        .iter()
        .filter(|name| !conflicts.contains(name))
        .cloned()
        .collect();
    let mut moved = Vec::new();
    let mut left = Vec::new();
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    if options.apply {
        if !candidates.is_empty() || !current.is_empty() {
            registry::prepare(registry)?;
        }
        for name in &candidates {
            // One agent's failure leaves that agent where it is, not the rest.
            match move_agent(registry, name, options.wait, &mut removed, &mut kept) {
                Ok(None) => moved.push(name.clone()),
                Ok(Some(reason)) => left.push(json!({"name": name, "reason": reason})),
                Err(error) => left.push(json!({"name": name, "reason": error.to_string()})),
            }
        }
        // Lock files whose agent is no longer in layout 1.
        for (agent_name, path) in registry::legacy_lock_files(registry)? {
            if registry::locate(registry, &agent_name).ok() == Some(Location::Legacy)
                || conflicts.contains(&agent_name)
            {
                continue;
            }
            match remove_lock_file(&path, None) {
                Ok(true) => removed.push(path.display().to_string()),
                Ok(false) => {}
                Err(reason) => {
                    kept.push(json!({"path": path.display().to_string(), "reason": reason}));
                }
            }
        }
        let (after_legacy, _) = legacy_agents(registry)?;
        report["layout"] = json!(layout_of(
            after_legacy.len(),
            registry::current_names(registry)?.len(),
            registry::legacy_lock_files(registry)?.len()
        ));
        report[removed_key] = json!(removed.len());
    } else {
        for name in &candidates {
            match unmovable(&registry::legacy_directory(registry, name), None) {
                Some(reason) => left.push(json!({"name": name, "reason": reason})),
                None => moved.push(name.clone()),
            }
        }
        report["layout"] = json!(layout_before);
        report[removed_key] = json!(legacy_locks
            .iter()
            .filter(|(_, path)| !is_fixed_lock(path))
            .count());
    }
    report["layout_before"] = json!(layout_before);
    report[moved_key] = json!(moved);
    report["left"] = json!(left);
    report["conflicts"] = json!(conflicts);
    report["strays"] = json!(strays);
    report["kept_lock_files"] = json!(kept);
    Ok(report)
}

fn auto_migrate_disabled(environment: &dyn Fn(&str) -> Option<String>) -> bool {
    environment(AUTO_MIGRATE_VARIABLE).is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// Before a command that writes: move whatever layout-1 agents are idle, without waiting for
/// any lock, and return the one-line notice to print when anything moved.
/// Costs one directory listing when the registry is already in layout 2. Turned off by
/// [`AUTO_MIGRATE_VARIABLE`]; never fails the command.
pub fn auto_migrate(
    registry: &Path,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if auto_migrate_disabled(environment) || !registry.is_dir() {
        return None;
    }
    let pending = legacy_agents(registry).and_then(|(legacy, _)| {
        Ok(!legacy.is_empty() || !registry::legacy_lock_files(registry)?.is_empty())
    });
    match pending {
        Ok(false) => return None,
        Ok(true) => {}
        Err(error) => {
            return Some(format!(
                "agentctl: could not move {} to registry layout 2 ({error}); run `agentctl \
                 migrate-layout` to see why",
                registry.display()
            ))
        }
    }
    let report = match migrate(
        registry,
        MigrateOptions {
            apply: true,
            wait: Duration::ZERO,
        },
    ) {
        Ok(report) => report,
        Err(error) => {
            return Some(format!(
                "agentctl: could not move {} to registry layout 2 ({error}); run `agentctl \
                 migrate-layout` to see why",
                registry.display()
            ))
        }
    };
    notice(&report)
}

/// The one-line notice for an automatic migration's `report`, or `None` when nothing moved.
fn notice(report: &Value) -> Option<String> {
    let names = |key: &str| -> Vec<String> {
        report[key]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| {
                        value
                            .as_str()
                            .or_else(|| value["name"].as_str())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let moved = names("moved");
    let left = names("left");
    let conflicts = names("conflicts");
    // An agent left behind is retried by the next command that writes, and a conflict stops any
    // command that uses its name with its own explanation, so only a move is news.
    if moved.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !moved.is_empty() {
        parts.push(format!(
            "moved {} agent(s) to {}/agents/ ({})",
            moved.len(),
            report["registry"].as_str().unwrap_or(""),
            moved.join(", ")
        ));
    }
    if !left.is_empty() {
        parts.push(format!(
            "left {} in the old layout for now, in use or locked ({})",
            left.len(),
            left.join(", ")
        ));
    }
    if !conflicts.is_empty() {
        parts.push(format!(
            "found {} in both layouts, which needs a person ({})",
            conflicts.len(),
            conflicts.join(", ")
        ));
    }
    Some(format!(
        "agentctl: registry layout 2 (#593 registry-agents-subdir): {}. Older agentctl builds \
         cannot use this registry; the old layout stays readable until {}. See `agentctl \
         migrate-layout --help`.",
        parts.join("; "),
        registry::LEGACY_SUPPORT_ENDS
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    thread_local! {
        /// Hide every `/proc/locks` line from [`holder_named`], as a busy host's read can (#2636).
        pub(super) static HIDE_HOLDERS: Cell<bool> = const { Cell::new(false) };
        /// Run just before the move renames the agent directory.
        pub(super) static BEFORE_RENAME: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
        /// Run after each listing of the agent directory's lock files, before they are taken.
        pub(super) static AFTER_LISTING: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
        /// A directory whose listing fails, as one can on a host out of descriptors or memory.
        pub(super) static UNLISTABLE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Clears the test hooks of this thread when dropped, even when the test fails.
    struct HookReset;

    impl Drop for HookReset {
        fn drop(&mut self) {
            HIDE_HOLDERS.with(|hide| hide.set(false));
            BEFORE_RENAME.with(|hook| hook.borrow_mut().take());
            AFTER_LISTING.with(|hook| hook.borrow_mut().take());
            UNLISTABLE.with(|unlistable| unlistable.borrow_mut().take());
        }
    }

    /// Create each of `names` (in order) under `directory`, mode 0700.
    fn private_directories(directory: &Path, names: &[&str]) {
        for name in names {
            fs::create_dir(directory.join(name)).unwrap();
            fs::set_permissions(directory.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    /// A fresh descriptor's non-blocking exclusive lock on `path`, given back at once; whether it
    /// was granted.
    fn free_now(path: &Path) -> bool {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
        let granted = FileExt::try_lock_exclusive(&file).is_ok();
        if granted {
            FileExt::unlock(&file).unwrap();
        }
        granted
    }

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "agentctl-layout-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn legacy_agent(registry: &Path, name: &str) {
        let directory = registry.join(name);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            directory.join("agent.json"),
            format!("{{\"name\": \"{name}\"}}"),
        )
        .unwrap();
        for lock in [format!(".{name}.lock"), format!(".{name}.rank.lock")] {
            agent::open_private_lock(&registry.join(lock), "lock").unwrap();
        }
    }

    /// A short wait: a child another test forks briefly holds a copy of every open lock until it
    /// execs, so a lock this test just released can still look busy for an instant.
    const APPLY: MigrateOptions = MigrateOptions {
        apply: true,
        wait: Duration::from_secs(5),
    };
    const APPLY_NOW: MigrateOptions = MigrateOptions {
        apply: true,
        wait: Duration::ZERO,
    };

    #[test]
    fn migration_moves_every_idle_agent_and_is_idempotent() {
        let registry = scratch("idempotent");
        legacy_agent(&registry, "alpha");
        legacy_agent(&registry, "beta");
        fs::write(registry.join("profiles.json"), "{}").unwrap();
        agent::open_private_lock(&registry.join(".identity.lock"), "lock").unwrap();
        agent::open_private_lock(&registry.join(".coordinator.lock"), "lock").unwrap();
        agent::open_private_lock(&registry.join(".gone.lock"), "lock").unwrap();

        let dry = migrate(
            &registry,
            MigrateOptions {
                apply: false,
                wait: Duration::ZERO,
            },
        )
        .unwrap();
        assert_eq!(dry["would_move"], json!(["alpha", "beta"]));
        assert_eq!(dry["would_remove_lock_files"], 5);
        assert!(
            registry.join("alpha/agent.json").exists(),
            "a dry run moves nothing"
        );

        let first = migrate(&registry, APPLY).unwrap();
        assert_eq!(first["layout_before"], "1");
        assert_eq!(first["layout"], "2", "{first:#}");
        assert_eq!(first["moved"], json!(["alpha", "beta"]));
        assert_eq!(first["removed_lock_files"], 5);
        assert!(registry.join("agents/alpha/agent.json").exists());
        assert!(registry::is_tripwire(&registry.join("agents/agent.json")));
        let mut top: Vec<String> = fs::read_dir(&registry)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        top.sort();
        assert_eq!(
            top,
            [
                ".coordinator.lock",
                ".identity.lock",
                ".renames",
                "agents",
                "aliases",
                "locks",
                "profiles.json"
            ]
        );

        let second = migrate(&registry, APPLY).unwrap();
        assert_eq!(second["moved"], json!([]));
        assert_eq!(second["removed_lock_files"], 0);
        assert_eq!(second["layout"], "2");
        assert!(auto_migrate(&registry, &|_| None).is_none());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_busy_or_conflicting_agent_stays_where_it_is() {
        let registry = scratch("busy");
        legacy_agent(&registry, "busy");
        legacy_agent(&registry, "twice");
        legacy_agent(&registry, "idle");
        registry::prepare(&registry).unwrap();
        fs::create_dir(registry.join("agents/twice")).unwrap();
        let held = agent::open_private_lock(&registry.join(".busy.lock"), "lock").unwrap();
        FileExt::try_lock_exclusive(&held).unwrap();
        // A second open file description conflicts with `held`, as another process would.
        let report = migrate(&registry, APPLY_NOW).unwrap();
        assert_eq!(report["moved"], json!(["idle"]));
        assert_eq!(report["conflicts"], json!(["twice"]));
        assert_eq!(report["left"][0]["name"], "busy");
        assert!(registry.join("busy/agent.json").exists());
        assert!(registry.join(".busy.lock").exists());
        assert!(registry.join("twice/agent.json").exists());
        assert_eq!(report["layout"], "mixed");
        let notice = notice(&report).unwrap();
        assert!(notice.contains("moved 1 agent(s)"), "{notice}");
        assert!(notice.contains("both layouts"), "{notice}");
        assert!(notice.contains("left 1"), "{notice}");
        drop(held);
        let again = migrate(&registry, APPLY).unwrap();
        assert_eq!(again["moved"], json!(["busy"]));
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn migration_defers_to_either_gate_and_removes_the_watcher_companion() {
        // #2834: migration is ordinary ranked work in both layouts. A
        // registered watcher or urgent waiter leaves the agent where it is
        // within the migration's wait, and the legacy watcher companion is
        // removed with the other legacy locks once it moves.
        let registry = scratch("gates");
        for name in ["alpha", "beta", "gamma"] {
            legacy_agent(&registry, name);
            agent::open_private_lock(&registry.join(format!(".{name}.watcher.lock")), "lock")
                .unwrap();
        }
        registry::prepare(&registry).unwrap();
        let dry = migrate(
            &registry,
            MigrateOptions {
                apply: false,
                wait: Duration::ZERO,
            },
        )
        .unwrap();
        assert_eq!(dry["would_remove_lock_files"], 9, "{dry:#}");
        let mut registered = Vec::new();
        for gate in [
            registry.join(".alpha.watcher.lock"),
            registry.join(".beta.rank.lock"),
            registry.join("locks/gamma.watcher.lock"),
        ] {
            let file = agent::open_private_lock(&gate, "lock").unwrap();
            FileExt::try_lock_shared(&file).unwrap();
            registered.push(file);
        }
        let report = migrate(&registry, APPLY_NOW).unwrap();
        assert_eq!(report["moved"], json!([]), "{report:#}");
        assert_eq!(report["left"].as_array().unwrap().len(), 3, "{report:#}");
        assert!(
            report["left"]
                .as_array()
                .unwrap()
                .iter()
                .all(|left| left["reason"] == "its lifecycle lock is busy"),
            "{report:#}"
        );
        for file in &registered {
            FileExt::unlock(file).unwrap();
        }
        drop(registered);
        let again = migrate(&registry, APPLY).unwrap();
        assert_eq!(
            again["moved"],
            json!(["alpha", "beta", "gamma"]),
            "{again:#}"
        );
        assert_eq!(again["removed_lock_files"], 9, "{again:#}");
        for name in ["alpha", "beta", "gamma"] {
            assert!(!registry.join(format!(".{name}.watcher.lock")).exists());
            assert!(!registry.join(format!(".{name}.rank.lock")).exists());
            assert!(!registry.join(format!(".{name}.lock")).exists());
        }
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn an_agent_another_process_works_in_is_left_alone() {
        let registry = scratch("in-use");
        legacy_agent(&registry, "served");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir(registry.join("served"))
            .spawn()
            .unwrap();
        // Wait until the child's working directory is visible in /proc.
        let cwd = PathBuf::from(format!("/proc/{}/cwd", child.id()));
        let target = fs::canonicalize(registry.join("served")).unwrap();
        for _ in 0..100 {
            if fs::read_link(&cwd).is_ok_and(|path| path == target) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let report = migrate(&registry, APPLY).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(report["moved"], json!([]));
        let reason = report["left"][0]["reason"].as_str().unwrap();
        assert!(reason.starts_with("in use by process"), "{reason}");
        assert!(registry.join("served/agent.json").exists());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn an_agent_whose_record_names_its_own_directory_is_left_alone() {
        let registry = scratch("self-named");
        legacy_agent(&registry, "runner");
        let home = registry.join("runner/runtime");
        fs::write(
            registry.join("runner/agent.json"),
            json!({"name": "runner", "runtime_home": home}).to_string(),
        )
        .unwrap();
        let report = migrate(&registry, APPLY).unwrap();
        assert_eq!(report["moved"], json!([]));
        assert!(report["left"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("runtime home"));
        assert!(registry.join("runner/agent.json").exists());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn an_agent_whose_wrapper_holds_its_lock_is_left_and_an_identity_agent_moves() {
        let registry = scratch("held-inside");
        legacy_agent(&registry, "served");
        legacy_agent(&registry, "identity");
        let wrapper =
            agent::open_private_lock(&registry.join("served/headless.lock"), "lock").unwrap();
        FileExt::try_lock_exclusive(&wrapper).unwrap();
        let report = migrate(&registry, APPLY).unwrap();
        assert_eq!(report["moved"], json!(["identity"]), "{report:#}");
        let reason = report["left"][0]["reason"].as_str().unwrap();
        // The holder is named when /proc/locks shows it; whether the lock is held never depends
        // on that read (#2636).
        assert!(reason.starts_with("in use"), "{reason}");
        // The identity lock is the registry's, so it stays.
        assert!(registry.join(".identity.lock").exists());
        FileExt::unlock(&wrapper).unwrap();
        drop(wrapper);
        assert_eq!(
            migrate(&registry, APPLY).unwrap()["moved"],
            json!(["served"])
        );
        fs::remove_dir_all(registry).unwrap();
    }

    /// #2636 agentctl-layout-migration-held-check-fails-open: a read of /proc/locks can miss a
    /// held lock's line on a busy host. With every line hidden, the held lock must still keep the
    /// agent where it is, in the report and in the move, and the reason says no holder was named.
    #[test]
    fn a_held_lock_keeps_its_agent_even_when_proc_locks_misses_the_holder() {
        let _reset = HookReset;
        HIDE_HOLDERS.with(|hide| hide.set(true));
        let registry = scratch("hidden-holder");
        legacy_agent(&registry, "served");
        legacy_agent(&registry, "idle");
        private_directories(&registry.join("served"), &["queue", "queue/inflight"]);
        for held_name in [
            "headless.lock",
            "queue/.delivery.lock",
            "queue/inflight/item.json.claim",
        ] {
            let held =
                agent::open_private_lock(&registry.join("served").join(held_name), "lock").unwrap();
            FileExt::try_lock_exclusive(&held).unwrap();
            let dry = migrate(
                &registry,
                MigrateOptions {
                    apply: false,
                    wait: Duration::ZERO,
                },
            )
            .unwrap();
            assert_eq!(dry["would_move"], json!(["idle"]), "{held_name}: {dry:#}");
            assert_eq!(
                dry["left"],
                json!([{"name": "served", "reason": format!("in use: another process holds {held_name}")}]),
                "{dry:#}"
            );
            FileExt::unlock(&held).unwrap();
        }
        // A report writes nothing: the lock files a move creates ahead are not there.
        assert!(!registry.join("idle/headless.lock").exists());
        let held = agent::open_private_lock(&registry.join("served/queue/.delivery.lock"), "lock")
            .unwrap();
        FileExt::try_lock_exclusive(&held).unwrap();
        let report = migrate(&registry, APPLY_NOW).unwrap();
        assert_eq!(report["moved"], json!(["idle"]), "{report:#}");
        assert_eq!(
            report["left"],
            json!([{"name": "served", "reason": "in use: another process holds queue/.delivery.lock"}]),
            "{report:#}"
        );
        assert_eq!(
            registry::locate(&registry, "served").unwrap(),
            Location::Legacy
        );
        FileExt::unlock(&held).unwrap();
        // A report takes the locks and gives them back: once the holder is gone, it moves.
        assert_eq!(
            migrate(&registry, APPLY).unwrap()["moved"],
            json!(["served"])
        );
        fs::remove_dir_all(registry).unwrap();
    }

    /// #2636: a directory of the agent that cannot be listed (out of descriptors, out of memory)
    /// must not read as "no lock files": the lock held in it keeps the agent, in the report and
    /// the move, and the reason says the listing failed.
    #[test]
    fn an_agent_whose_lock_files_cannot_be_listed_is_left() {
        let _reset = HookReset;
        for (unlistable, held_name) in [
            ("", "headless.lock"),
            ("queue", "queue/.delivery.lock"),
            ("queue/inflight", "queue/inflight/item.json.claim"),
        ] {
            let registry = scratch("unlistable");
            legacy_agent(&registry, "served");
            private_directories(&registry.join("served"), &["queue", "queue/inflight"]);
            let target = if unlistable.is_empty() {
                registry.join("served")
            } else {
                registry.join("served").join(unlistable)
            };
            let held =
                agent::open_private_lock(&registry.join("served").join(held_name), "lock").unwrap();
            FileExt::try_lock_exclusive(&held).unwrap();
            UNLISTABLE.with(|path| *path.borrow_mut() = Some(target));
            let dry = migrate(
                &registry,
                MigrateOptions {
                    apply: false,
                    wait: Duration::ZERO,
                },
            )
            .unwrap();
            let report = migrate(&registry, APPLY_NOW).unwrap();
            UNLISTABLE.with(|path| path.borrow_mut().take());
            FileExt::unlock(&held).unwrap();
            for outcome in [&dry, &report] {
                assert_eq!(
                    outcome["left"].as_array().map(Vec::len),
                    Some(1),
                    "{held_name}: {outcome:#}"
                );
                let reason = outcome["left"][0]["reason"].as_str().unwrap();
                assert!(
                    reason.starts_with("cannot list its lock files:"),
                    "{held_name}: {reason}"
                );
            }
            assert_eq!(
                registry::locate(&registry, "served").unwrap(),
                Location::Legacy
            );
            fs::remove_dir_all(registry).unwrap();
        }
    }

    /// #2636 (c): a lock file that appears after the first listing (taken by a process that came
    /// while the migration was taking the others) is found by the next listing and keeps the
    /// agent.
    #[test]
    fn a_lock_file_that_appears_after_the_listing_is_found_by_the_next_one() {
        let _reset = HookReset;
        let registry = scratch("late-lock");
        legacy_agent(&registry, "served");
        let late = std::rc::Rc::new(RefCell::new(None));
        let (hook_registry, hook_late) = (registry.clone(), late.clone());
        AFTER_LISTING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if hook_late.borrow().is_none() {
                    let file =
                        agent::open_private_lock(&hook_registry.join("served/late.lock"), "lock")
                            .unwrap();
                    FileExt::try_lock_exclusive(&file).unwrap();
                    *hook_late.borrow_mut() = Some(file);
                }
            }));
        });
        let report = migrate(&registry, APPLY_NOW).unwrap();
        assert_eq!(report["moved"], json!([]), "{report:#}");
        let reason = report["left"][0]["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("in use") && reason.ends_with("holds late.lock"),
            "{reason}"
        );
        assert_eq!(
            registry::locate(&registry, "served").unwrap(),
            Location::Legacy
        );
        if let Some(file) = late.borrow_mut().take() {
            FileExt::unlock(&file).unwrap();
        }
        fs::remove_dir_all(registry).unwrap();
    }

    /// #2636: the migration takes every lock file in the agent directory and holds it through the
    /// rename, so a wrapper or drain starting mid-move is refused instead of running in a
    /// directory that is moving. Every lock is free once the move is done, even while a child
    /// forked mid-move (sharing the locks' open file descriptions) has not exec'd: each is
    /// unlocked explicitly, not released by close alone (#2604).
    #[test]
    fn the_agent_locks_are_held_across_the_move_and_released_explicitly() {
        /// Closes the go pipe and reaps the parked child when dropped, even when the test fails.
        struct ParkedChild {
            go_write: libc::c_int,
            pid: std::rc::Rc<Cell<libc::pid_t>>,
        }
        impl Drop for ParkedChild {
            fn drop(&mut self) {
                // SAFETY: closes this test's own pipe end once; waits for its own child.
                unsafe {
                    libc::close(self.go_write);
                    let pid = self.pid.get();
                    if pid > 0 {
                        let mut status = 0;
                        libc::waitpid(pid, &mut status, 0);
                    }
                }
            }
        }

        let _reset = HookReset;
        let registry = scratch("held-across");
        legacy_agent(&registry, "served");
        private_directories(&registry.join("served"), &["queue", "queue/inflight"]);
        let names = [
            "headless.lock",
            "queue/.binding.lock",
            "queue/.delivery.lock",
            "queue/inflight/item.json.claim",
        ];
        // The agent never ran headless and its queue locks were never made: a starter would
        // create them, so the move creates them first, inside the directory it moves (#2636 (c)).
        agent::open_private_lock(
            &registry.join("served/queue/inflight/item.json.claim"),
            "lock",
        )
        .unwrap();
        let mut pipe = [0; 2];
        // SAFETY: pipe2 writes two descriptors into the array it is given.
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let [go_read, go_write] = pipe;
        let pid = std::rc::Rc::new(Cell::new(0));
        let _child = ParkedChild {
            go_write,
            pid: pid.clone(),
        };
        let refused = std::rc::Rc::new(RefCell::new(Vec::new()));
        let (hook_registry, hook_refused, hook_pid) =
            (registry.clone(), refused.clone(), pid.clone());
        BEFORE_RENAME.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                // A wrapper starting now opens (creating if missing) and tries its lock: refused,
                // so it exits 75.
                let served = hook_registry.join("served");
                match crate::headless::wrapper::try_lock(&served) {
                    Ok(None) => hook_refused.borrow_mut().push("headless.lock"),
                    Ok(Some(_)) => {}
                    Err(error) => panic!("a starting wrapper failed: {error}"),
                }
                for name in &names[1..] {
                    let file =
                        agent::open_private_lock(&served.join(name), "starter lock").unwrap();
                    if FileExt::try_lock_exclusive(&file).is_err() {
                        hook_refused.borrow_mut().push(name);
                    }
                }
                // SAFETY: the child calls only async-signal-safe functions (close, read, _exit)
                // and never returns into the test.
                let child = unsafe { libc::fork() };
                if child == 0 {
                    let mut byte = 0u8;
                    unsafe {
                        libc::close(go_write);
                        libc::read(go_read, std::ptr::addr_of_mut!(byte).cast(), 1);
                        libc::_exit(0);
                    }
                }
                assert!(child > 0, "fork failed");
                hook_pid.set(child);
            }));
        });
        let report = migrate(&registry, APPLY_NOW).unwrap();
        // SAFETY: closes this test's own read end once, after the child has its copy.
        unsafe { libc::close(go_read) };
        assert_eq!(report["moved"], json!(["served"]), "{report:#}");
        assert_eq!(*refused.borrow(), names.to_vec());
        assert!(pid.get() > 0);
        for path in names
            .iter()
            .map(|name| registry.join("agents/served").join(name))
            .chain([
                registry.join("locks/served.lock"),
                registry.join(".identity.lock"),
            ])
        {
            assert!(
                free_now(&path),
                "{} is still held after the move",
                path.display()
            );
        }
        drop(_child);
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_stray_left_by_an_older_queue_writer_is_reported_not_moved() {
        let registry = scratch("stray");
        legacy_agent(&registry, "coordinator");
        migrate(&registry, APPLY).unwrap();
        // An older agent-teams enqueues by path and recreates REGISTRY/coordinator/queue.
        fs::create_dir_all(registry.join("coordinator/queue/inbox")).unwrap();
        assert_eq!(
            registry::locate(&registry, "coordinator").unwrap(),
            Location::Current
        );
        let report = migrate(&registry, APPLY).unwrap();
        assert_eq!(report["strays"], json!(["coordinator"]));
        assert_eq!(report["conflicts"], json!([]));
        assert_eq!(report["moved"], json!([]));
        assert!(auto_migrate(&registry, &|_| None).is_none());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn auto_migration_can_be_turned_off() {
        let registry = scratch("off");
        legacy_agent(&registry, "alpha");
        let off = |name: &str| (name == AUTO_MIGRATE_VARIABLE).then(|| "0".to_owned());
        assert!(auto_migrate(&registry, &off).is_none());
        assert!(registry.join("alpha").exists());
        let notice = auto_migrate(&registry, &|_| None).unwrap();
        assert!(notice.contains("moved 1 agent(s)"), "{notice}");
        assert!(registry.join("agents/alpha").exists());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn a_lock_taken_before_a_migration_is_known_to_be_stale() {
        let registry = scratch("stale-lock");
        legacy_agent(&registry, "alpha");
        let path = registry::lock_paths(&registry, "alpha", Location::Legacy).lifecycle;
        let file = agent::open_private_lock(&path, "lock").unwrap();
        assert!(lock_still_current(&registry, "alpha", Location::Legacy, &file, &path).unwrap());
        migrate(&registry, APPLY).unwrap();
        assert!(!lock_still_current(&registry, "alpha", Location::Legacy, &file, &path).unwrap());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn migration_never_moves_known_or_unknown_directories() {
        // #1425: restore/reports is a known registry directory and an
        // unknown top-level directory is unidentified: only the directory
        // positively holding a record moves, the rest stay put.
        let registry = scratch("known-dirs");
        legacy_agent(&registry, "alpha");
        let reports = registry.join("restore/reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(
            reports.join("11111111-2222-3333-4444-555555555555.json"),
            "{\"complete\": true}",
        )
        .unwrap();
        let mystery = registry.join("mystery");
        fs::create_dir(&mystery).unwrap();
        fs::write(mystery.join("notes.txt"), "not an agent").unwrap();

        let report = migrate(&registry, APPLY).unwrap();
        assert_eq!(report["moved"], json!(["alpha"]), "{report:#}");
        assert_eq!(report["strays"], json!(["mystery"]), "{report:#}");
        assert!(reports
            .join("11111111-2222-3333-4444-555555555555.json")
            .exists());
        assert!(!registry.join("agents/restore").exists());
        assert!(mystery.join("notes.txt").exists());
        assert!(!registry.join("agents/mystery").exists());
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn migrate_refuses_the_agents_subdirectory_of_a_layout_two_registry() {
        // Regression 2026-10-31: REGISTRY=<registry>/agents nested the whole fleet.
        let registry = scratch("nested-refusal");
        let agents = registry.join("agents");
        fs::create_dir(&agents).unwrap();
        fs::write(agents.join("agent.json"), "\"sentinel\"").unwrap();
        fs::create_dir(agents.join("lane-a")).unwrap();
        let error = migrate(&agents, APPLY_NOW).unwrap_err();
        assert!(
            error.to_string().contains("agents/ subdirectory"),
            "{error}"
        );
        assert!(agents.join("lane-a").is_dir());
        assert!(!agents.join("agents").exists());
        let _ = fs::remove_dir_all(&registry);
    }
}
