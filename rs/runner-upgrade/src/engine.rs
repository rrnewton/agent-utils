//! The transaction: verify, stage, move the runner, flip, prove
//! health, and only then let the old version go.
//!
//! The order is the design, so it stands in one function a reviewer
//! can read top to bottom, and the tests count executions to prove the
//! early refusals really are early. Nothing the source sent runs —
//! not a version probe, not a plugin check, not the candidate itself —
//! until the manifest signature, the target, the wire, the floor and
//! every file's digest have all passed. That deliberately breaks with
//! the services snapshot builder, which asks a freshly built binary
//! for its commit before it records the hashes: a binary this host
//! just compiled from a named commit is a different trust story from
//! bytes that arrived over a channel.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use sha2::{Digest, Sha256};

use crate::eligibility::{builtin_eligibility, Eligibility, Mode};
use crate::manifest::{hex, Manifest, ReleaseKeyring};
use crate::source::AuthenticatedSource;
use crate::store::{
    create_private_dir, delete_version, prove_staged, seal_file, sync_dir, InstalledRelease,
    Journal, Layout, Phase, State, Store,
};

/// Largest manifest the engine will parse. Real ones are a few
/// kilobytes; the cap keeps a source from making the parser the
/// interesting part.
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// What this runner accepts. The caller builds it from compiled-in
/// facts and pinned configuration, never from anything the source
/// said.
#[derive(Clone, Debug)]
pub struct Policy {
    /// This runner's stable slug.
    pub runner: String,
    /// The target triple compiled into this binary. See
    /// [`crate::current_target`].
    pub target_triple: String,
    /// The exact wire protocol this runner's peers require, when it
    /// has one. `Some` means a release naming any other wire, or
    /// none, refuses: self-upgrade moves a runner within a wire
    /// version, and a wire bump stays a coordinated fleet move.
    pub wire: Option<String>,
    /// The pinned release keys and revocations.
    pub keys: ReleaseKeyring,
    /// Most bytes one release may total.
    pub max_total_bytes: u64,
    /// The durable-state schema the running version writes, when the
    /// runner has one.
    pub state_schema: Option<String>,
    /// Whether this runner's adapter makes a state-schema change
    /// survivable — a proved backup before the flip and a restore on
    /// rollback, or a schema the old binary provably still reads.
    /// The engine can't check that claim, so setting it is the
    /// adapter's reviewable promise.
    pub allow_state_schema_change: bool,
}

impl Policy {
    /// A policy for this binary, with room for a large daemon and its
    /// helpers. Runners with smaller artifacts should say so.
    #[must_use]
    pub fn new(runner: &str, keys: ReleaseKeyring) -> Self {
        Self {
            runner: runner.to_owned(),
            target_triple: crate::current_target().to_owned(),
            wire: None,
            keys,
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            state_schema: None,
            allow_state_schema_change: false,
        }
    }
}

/// What a local ancestry check could prove about two commits. A
/// runner that carries a repository, or can ask one it trusts, answers
/// honestly; a runner that can't says [`Ancestry::Unknown`] and the
/// signed sequence carries the decision alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ancestry {
    /// The current commit is an ancestor of the candidate.
    Proven,
    /// It isn't. The candidate refuses however high its sequence,
    /// because a side branch with a fresh number is still a side
    /// branch.
    NotAncestor,
    /// Nothing local could judge. Commit hashes don't order
    /// themselves, so this is the honest answer for a bare binary.
    Unknown,
}

/// The runner-specific half: how this daemon drains, hands off,
/// restarts and proves it's healthy. Adapters implement it per runner;
/// the engine owns the order and the disk.
///
/// Every method here may execute the candidate, so the engine calls
/// none of them until verification and staging have passed. `Err`
/// from [`Supervisor::drain`] or [`Supervisor::handoff`] means the
/// adapter left the old version serving, because the engine then
/// aborts without flipping anything.
pub trait Supervisor {
    /// Optionally ask the staged, verified candidate about itself —
    /// a version line, a plugin inventory. The default asks nothing:
    /// the signature already said what these bytes are, and a probe
    /// is only worth the execution when it can catch a builder's
    /// mistake the signer repeated.
    fn probe_staged(&mut self, _directory: &Path, _manifest: &Manifest) -> Result<(), String> {
        Ok(())
    }

    /// Stop taking new work and finish what's in flight, within the
    /// adapter's own bound.
    fn drain(&mut self) -> Result<(), String>;

    /// Start the candidate with the old process's listening socket, so
    /// no connection is refused in between. Only an adapter that
    /// really passes the socket may implement this.
    fn handoff(&mut self, directory: &Path) -> Result<(), String>;

    /// Start (or restart) the version in `directory`, which the
    /// pointer already names.
    fn restart(&mut self, directory: &Path) -> Result<(), String>;

    /// Block until the version in `directory` has proved its health —
    /// a completed pass, a serving listener, whatever this runner's
    /// real signal is — or until the adapter's bound says it won't.
    /// A process that merely started isn't healthy.
    fn health(&mut self, directory: &Path) -> Result<(), String>;

    /// Let the old process go after a handoff proved healthy. The
    /// default does nothing, for adapters whose handoff already ended
    /// it.
    fn retire_old(&mut self, _directory: &Path) -> Result<(), String> {
        Ok(())
    }
}

/// How an upgrade attempt ended, when it didn't refuse outright.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The source offered nothing for this runner and target.
    NothingOffered,
    /// The source offers the release already running.
    AlreadyCurrent,
    /// The candidate is current and healthy. The old directory is
    /// gone, or queued for the next start where the platform locks a
    /// running executable.
    Upgraded {
        /// The release now running.
        new: InstalledRelease,
        /// Whether deleting the old version waits for the next start.
        cleanup_deferred: bool,
        /// What the ancestry check could prove, so a report can say
        /// when the sequence decided alone.
        ancestry: Ancestry,
    },
    /// The candidate didn't prove healthy and the old version is
    /// running again, at its old directory, which was never deleted.
    /// The floor still moved: this release won't be retried.
    RolledBack {
        /// Why the candidate didn't stay.
        reason: String,
        /// The release running again.
        current: InstalledRelease,
    },
}

/// Offer one runner whatever its source holds, and carry the whole
/// transaction if the release earns it.
///
/// Runners the built-in table refuses — a farm worker or launcher
/// before adoption exists, anything unrecognized, anything whose
/// adapter hasn't been written — refuse here before the source is
/// even asked, so wiring a source to a runner can't quietly enable
/// it. `ancestry` judges (current commit, candidate commit).
pub fn upgrade(
    store: &Store,
    policy: &Policy,
    source: &mut dyn AuthenticatedSource,
    supervisor: &mut dyn Supervisor,
    ancestry: &dyn Fn(&str, &str) -> Ancestry,
) -> Result<Outcome, String> {
    match builtin_eligibility(&policy.runner) {
        Eligibility::Eligible(mode) => {
            upgrade_in_mode(store, policy, mode, source, supervisor, ancestry)
        }
        Eligibility::Refuse(reason) => Err(format!(
            "{} does not self-upgrade: {reason}",
            policy.runner
        )),
    }
}

/// The transaction itself, with the mode already decided. Private,
/// because the mode must come from the inventory rather than from a
/// caller who'd like a worker to drain.
pub(crate) fn upgrade_in_mode(
    store: &Store,
    policy: &Policy,
    mode: Mode,
    source: &mut dyn AuthenticatedSource,
    supervisor: &mut dyn Supervisor,
    ancestry: &dyn Fn(&str, &str) -> Ancestry,
) -> Result<Outcome, String> {
    if policy
        .keys
        .active
        .iter()
        .any(|key| key.public_bytes() == source.peer().public_bytes())
    {
        return Err(format!(
            "source peer {} holds a release key, and the transport and the signer must be different principals",
            source.peer().name()
        ));
    }
    let _lock = lock_store(store)?;
    let mut state = store.load()?;
    if let Some(journal) = &state.journal {
        return Err(format!(
            "an earlier upgrade stopped at {:?}; run recovery before offering another release",
            journal.phase
        ));
    }
    let Some(manifest_bytes) = source.fetch_manifest(&policy.runner, &policy.target_triple)?
    else {
        return Ok(Outcome::NothingOffered);
    };
    let (manifest, proved) = verify_offer(&manifest_bytes, policy, &state, ancestry)?;
    let Some(manifest) = manifest else {
        return Ok(Outcome::AlreadyCurrent);
    };

    let old = state.current.clone();
    let new = InstalledRelease::from(&manifest);
    journal(store, &mut state, Phase::Verified, &old, &new)?;
    let staged = match stage(store, source, &manifest, &manifest_bytes) {
        Ok(staged) => staged,
        Err(error) => {
            state.journal = None;
            store.save(&state)?;
            return Err(error);
        }
    };
    journal(store, &mut state, Phase::Staged, &old, &new)?;
    if mode != Mode::ReplaceBetweenRuns {
        // Preflight, the way services refresh does it, and after
        // verification on purpose: a fault that was already there
        // mustn't be blamed on the candidate, while a refused offer
        // still executes nothing at all.
        if let Err(error) = supervisor.health(&store.version_dir(&old.directory)) {
            state.journal = None;
            store.save(&state)?;
            return Err(format!(
                "the running version isn't healthy, so nothing moves: {error}"
            ));
        }
    }

    // The first execution of anything the source sent happens here,
    // after every signature, digest and policy check above.
    if let Err(error) = supervisor.probe_staged(&staged, &manifest) {
        state.journal = None;
        store.save(&state)?;
        return Err(format!("the staged candidate failed its probe: {error}"));
    }
    match mode {
        Mode::DrainThenRestart => {
            journal(store, &mut state, Phase::Draining, &old, &new)?;
            if let Err(error) = supervisor.drain() {
                state.journal = None;
                store.save(&state)?;
                return Err(format!("the runner did not drain: {error}"));
            }
        }
        Mode::ListenerHandoff => {
            journal(store, &mut state, Phase::HandingOff, &old, &new)?;
            if let Err(error) = supervisor.handoff(&staged) {
                state.journal = None;
                store.save(&state)?;
                return Err(format!("the listener handoff failed: {error}"));
            }
        }
        Mode::RestartOnly | Mode::ReplaceBetweenRuns => {}
    }
    finish(
        store, &mut state, mode, supervisor, &old, &new, &staged, proved,
    )
}

/// Everything that must pass before a file is fetched: shape,
/// signature, then local policy. `Ok((None, _))` means the running
/// release itself.
fn verify_offer(
    manifest_bytes: &[u8],
    policy: &Policy,
    state: &State,
    ancestry: &dyn Fn(&str, &str) -> Ancestry,
) -> Result<(Option<Manifest>, Ancestry), String> {
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "the offered manifest holds {} bytes, past the {MAX_MANIFEST_BYTES} cap",
            manifest_bytes.len()
        ));
    }
    let manifest: Manifest = serde_json::from_slice(manifest_bytes)
        .map_err(|error| format!("the offered manifest does not parse strictly: {error}"))?;
    manifest.validate_shape()?;
    policy.keys.verify(&manifest)?;
    if manifest.runner != policy.runner {
        return Err(format!(
            "the manifest replaces {}, not {}",
            manifest.runner, policy.runner
        ));
    }
    if manifest.target_triple != policy.target_triple {
        return Err(format!(
            "the manifest was built for {}, and this binary is {}",
            manifest.target_triple, policy.target_triple
        ));
    }
    match (&policy.wire, &manifest.wire) {
        (Some(required), Some(offered)) if required == offered => {}
        (Some(required), offered) => {
            return Err(format!(
                "the manifest speaks {}, and this runner's peers require exactly {required}; a wire move is a coordinated fleet upgrade, not a self-upgrade",
                offered.as_deref().unwrap_or("no wire at all")
            ));
        }
        (None, Some(offered)) => {
            return Err(format!(
                "the manifest names wire {offered}, and {} has no wire to match it against",
                policy.runner
            ));
        }
        (None, None) => {}
    }
    if !policy.allow_state_schema_change && manifest.state_schema != policy.state_schema {
        return Err(format!(
            "the candidate writes state schema {} and the running version writes {}, and no adapter here backs state up before a schema change",
            manifest.state_schema.as_deref().unwrap_or("(none)"),
            policy.state_schema.as_deref().unwrap_or("(none)")
        ));
    }
    if manifest.release_sequence == state.current.release_sequence
        && manifest.commit == state.current.commit
    {
        return Ok((None, Ancestry::Unknown));
    }
    if manifest.release_sequence <= state.floor {
        return Err(format!(
            "release sequence {} is at or below this runner's floor of {} (running {} at {}), so installing it would move the runner backwards or retry a release that already failed here",
            manifest.release_sequence, state.floor, state.current.version, state.current.commit
        ));
    }
    let proved = ancestry(&state.current.commit, &manifest.commit);
    if proved == Ancestry::NotAncestor {
        return Err(format!(
            "the running commit {} is not an ancestor of the candidate {}, so a higher sequence does not make it a successor",
            state.current.commit, manifest.commit
        ));
    }
    if manifest.total_size() > policy.max_total_bytes {
        return Err(format!(
            "the release totals {} bytes, past this runner's {} cap",
            manifest.total_size(),
            policy.max_total_bytes
        ));
    }
    Ok((Some(manifest), proved))
}

/// Record one transaction step before taking it.
fn journal(
    store: &Store,
    state: &mut State,
    phase: Phase,
    old: &InstalledRelease,
    new: &InstalledRelease,
) -> Result<(), String> {
    state.journal = Some(Journal {
        phase,
        old: old.clone(),
        new: new.clone(),
    });
    store.save(state)
}

/// Fetch and stage every file under a staging name, prove each
/// digest as it lands, then rename the whole directory into place.
/// A version directory that already stands is proved and reused or
/// refused; it's never written into.
fn stage(
    store: &Store,
    source: &mut dyn AuthenticatedSource,
    manifest: &Manifest,
    manifest_bytes: &[u8],
) -> Result<PathBuf, String> {
    create_private_dir(&store.versions_dir())?;
    let destination = store.version_dir(&manifest.directory_name());
    if destination.exists() {
        prove_staged(&destination, manifest, manifest_bytes)?;
        return Ok(destination);
    }
    let staging = store.versions_dir().join(format!(
        ".staging-{}-{}",
        manifest.directory_name(),
        std::process::id()
    ));
    let _ = delete_version(&staging);
    let result = (|| -> Result<(), String> {
        create_private_dir(&staging)?;
        for file in &manifest.files {
            let path = staging.join(&file.path);
            if let Some(parent) = path.parent() {
                create_private_dir(parent)?;
            }
            let opened = fs::File::create(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let mut sink = HashingSink {
                file: opened,
                digest: Sha256::new(),
                size: 0,
                cap: file.size,
            };
            source.fetch_file(file, &mut sink)?;
            let HashingSink {
                file: opened,
                digest,
                size,
                ..
            } = sink;
            opened
                .sync_all()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            drop(opened);
            if size != file.size {
                return Err(format!(
                    "{} arrived with {size} bytes, not the {} its manifest signed",
                    file.path, file.size
                ));
            }
            if hex(&digest.finalize()) != file.sha256 {
                return Err(format!(
                    "{} does not match the SHA-256 its manifest signed, so the bytes the source sent are not the bytes the signer released",
                    file.path
                ));
            }
            seal_file(&path, file.executable)?;
        }
        let stored = staging.join("manifest.json");
        fs::write(&stored, manifest_bytes).and_then(|()| {
            fs::OpenOptions::new()
                .write(true)
                .open(&stored)
                .and_then(|file| file.sync_all())
        })
            .map_err(|error| format!("{}: {error}", stored.display()))?;
        seal_file(&stored, false)?;
        sync_dir(&staging)?;
        fs::rename(&staging, &destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        sync_dir(&store.versions_dir())
    })();
    if result.is_err() {
        let _ = delete_version(&staging);
    }
    result.map(|()| destination)
}

/// A sink that hashes and counts as bytes arrive, and refuses the
/// moment a file outgrows its signed size.
struct HashingSink {
    file: fs::File,
    digest: Sha256,
    size: u64,
    cap: u64,
}

impl Write for HashingSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let next = self.size.saturating_add(bytes.len() as u64);
        if next > self.cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the file grew past its signed {} bytes", self.cap),
            ));
        }
        self.file.write_all(bytes)?;
        self.digest.update(bytes);
        self.size = next;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Flip, restart, prove health, and settle the transaction either
/// way. The old directory survives every path through here except a
/// proved-healthy candidate, and the state records that completion
/// before the deletion starts, so a crash mid-cleanup can't leave
/// recovery trying to roll back to a version that's already gone.
#[allow(clippy::too_many_arguments)]
fn finish(
    store: &Store,
    state: &mut State,
    mode: Mode,
    supervisor: &mut dyn Supervisor,
    old: &InstalledRelease,
    new: &InstalledRelease,
    staged: &Path,
    ancestry: Ancestry,
) -> Result<Outcome, String> {
    journal(store, state, Phase::Flipping, old, new)?;
    store.flip_pointer(&new.directory)?;
    state.floor = state.floor.max(new.release_sequence);
    state.current = new.clone();
    journal(store, state, Phase::Restarting, old, new)?;

    let started = if mode == Mode::ListenerHandoff {
        // The candidate already holds the listener; restarting it
        // here would throw the handoff away.
        Ok(())
    } else {
        supervisor.restart(staged)
    };
    let health = started.and_then(|()| {
        journal(store, state, Phase::HealthChecking, old, new)?;
        supervisor.health(staged)
    });
    if let Err(reason) = health {
        rollback(store, state, supervisor, old, new)?;
        return Ok(Outcome::RolledBack {
            reason,
            current: old.clone(),
        });
    }
    if mode == Mode::ListenerHandoff {
        supervisor.retire_old(&store.version_dir(&old.directory))?;
    }
    state.journal = None;
    if old.directory != new.directory && !state.pending_cleanup.contains(&old.directory) {
        state.pending_cleanup.push(old.directory.clone());
    }
    store.save(state)?;
    let deferred = store.layout() == Layout::PointerFile || !drain_cleanup(store, state);
    Ok(Outcome::Upgraded {
        new: new.clone(),
        cleanup_deferred: deferred,
        ancestry,
    })
}

/// Put the old version back and prove it's the one serving. A
/// rollback that can't prove the old version healthy keeps its
/// journal and says so loudly, because that state wants a person.
fn rollback(
    store: &Store,
    state: &mut State,
    supervisor: &mut dyn Supervisor,
    old: &InstalledRelease,
    new: &InstalledRelease,
) -> Result<(), String> {
    journal(store, state, Phase::RollingBack, old, new)?;
    store.flip_pointer(&old.directory)?;
    state.current = old.clone();
    store.save(state)?;
    let directory = store.version_dir(&old.directory);
    supervisor
        .restart(&directory)
        .and_then(|()| supervisor.health(&directory))
        .map_err(|error| {
            format!(
                "the candidate didn't stay and the old version at {} hasn't proved healthy either: {error}; the journal stands for recovery",
                directory.display()
            )
        })?;
    state.journal = None;
    store.save(state)
}

/// Delete what's queued, where the platform allows it now. Returns
/// whether the queue emptied; a directory something still holds open
/// stays queued rather than failing the upgrade that proved healthy.
fn drain_cleanup(store: &Store, state: &mut State) -> bool {
    let mut remaining = Vec::new();
    for directory in state.pending_cleanup.drain(..) {
        if directory == state.current.directory {
            continue;
        }
        if delete_version(&store.version_dir(&directory)).is_err() {
            remaining.push(directory);
        }
    }
    state.pending_cleanup = remaining;
    let _ = store.save(state);
    state.pending_cleanup.is_empty()
}

/// Finish deletions an earlier upgrade owed. Call this at startup,
/// before serving: it's the whole Windows cleanup story, and on Unix
/// it collects whatever a crash left queued.
pub fn retry_pending_cleanup(store: &Store) -> Result<Vec<String>, String> {
    let _lock = lock_store(store)?;
    let mut state = store.load()?;
    drain_cleanup(store, &mut state);
    Ok(state.pending_cleanup)
}

/// What recovery found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// No transaction was unfinished.
    Nothing,
    /// The transaction stopped before the pointer moved, so the old
    /// version never stopped being current.
    ClearedBeforeFlip,
    /// The pointer named an unproved candidate, and the old version
    /// is running again. The floor kept the candidate's sequence.
    RolledBack,
}

/// Settle an unfinished transaction at startup. The pointer decides
/// which side of the flip the crash landed on; a candidate nobody
/// proved healthy never keeps the job just because the process that
/// doubted it died.
pub fn recover(store: &Store, supervisor: &mut dyn Supervisor) -> Result<Recovery, String> {
    let _lock = lock_store(store)?;
    let mut state = store.load()?;
    let Some(journal) = state.journal.clone() else {
        return Ok(Recovery::Nothing);
    };
    match store.pointer()?.as_deref() {
        Some(directory)
            if directory == journal.old.directory && journal.phase == Phase::RollingBack =>
        {
            // The flip back happened and the proof didn't. Finish the
            // rollback rather than clearing it as if nothing had moved.
            state.floor = state.floor.max(journal.new.release_sequence);
            rollback(store, &mut state, supervisor, &journal.old, &journal.new)?;
            Ok(Recovery::RolledBack)
        }
        Some(directory) if directory == journal.old.directory => {
            state.current = journal.old;
            state.journal = None;
            store.save(&state)?;
            Ok(Recovery::ClearedBeforeFlip)
        }
        Some(directory) if directory == journal.new.directory => {
            state.floor = state.floor.max(journal.new.release_sequence);
            rollback(store, &mut state, supervisor, &journal.old, &journal.new)?;
            Ok(Recovery::RolledBack)
        }
        other => Err(format!(
            "the pointer names {}, which is neither side of the unfinished upgrade, so recovery won't guess",
            other.unwrap_or("nothing")
        )),
    }
}

/// One upgrade transaction at a time per store. The lock is the
/// operating system's, so a crashed holder releases it and recovery
/// isn't blocked by a stale file.
fn lock_store(store: &Store) -> Result<fs::File, String> {
    create_private_dir(store.root())?;
    let path = store.root().join(".upgrade.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.try_lock_exclusive()
        .map_err(|_| format!("another upgrade transaction holds {}", path.display()))?;
    Ok(file)
}
