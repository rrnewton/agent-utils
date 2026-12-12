//! Durable local credential ownership for a mediated chat transport.
//!
//! The state contains bot and process identities only. A trusted adapter
//! owns credential access. No executable or provider is wired to this module.

/// Local Linux socket mediator for synthetic transport adapters.
#[cfg(target_os = "linux")]
pub mod mediator;

use agent_queue::fsio::{
    atomic_json, open_private_lock, read_private_json, sync_directory, validate_private_directory,
};
use agent_queue::identity::{liveness, ProcessIdentity, ProcessLiveness};
use agent_queue::queue::{directory_identity, verify_queue_lock, DirectoryIdentity};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{DirBuilder, File};
use std::num::NonZeroU64;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

const SCHEMA: u32 = 1;
const LOCK: &str = "credential lease lock";

/// A transport permitted to request this bot's credential through an adapter.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// A Claude session with its Discord plugin.
    ClaudePlugin,
    /// An agentctl Discord bridge.
    Bridge,
}

/// The exact process generations that may hold this lease.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Holder {
    /// The credential consumer.
    pub transport: Transport,
    /// The controlling process.
    pub process: ProcessIdentity,
    /// Complete inventory of other credential-bearing processes, in adapter order.
    pub helpers: Vec<ProcessIdentity>,
}

impl Holder {
    fn processes(&self) -> impl Iterator<Item = &ProcessIdentity> {
        std::iter::once(&self.process).chain(&self.helpers)
    }

    fn valid(&self) -> bool {
        let mut generations = BTreeSet::new();
        self.processes().all(|process| {
            process.valid()
                && process.boot_id == self.process.boot_id
                && generations.insert((&process.boot_id, process.pid, process.starttime_ticks))
        })
    }
}

/// Generation and exact holder of an attempted or completed grant.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// Stable public bot identity. This is never a credential or its hash.
    pub bot: NonZeroU64,
    /// Monotonically increasing generation, beginning at one.
    pub generation: u64,
    /// Exact generation of the transport and its helpers.
    pub holder: Holder,
}

/// Observation from the credential mediator, covering the entire bot scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Access {
    /// Neither transport can use this bot. All access through this generation
    /// is fenced, including outstanding provider connections and helper work.
    Fenced(u64),
    /// This is the only grant authorized by the mediator for the bot.
    Exclusive(Box<Grant>),
    /// The exact prior grant is closing. Remaining access or connections
    /// have not yet been proved gone.
    Closing(Box<Grant>),
    /// Ownership, connections, helper work or the credential fence is unproved.
    Uncertain,
}

/// An adapter operation failed or its outcome is uncertain.
#[derive(Clone, Copy, Debug)]
pub struct AdapterUnavailable;

/// The only component allowed to provision or withdraw credentials for this bot.
///
/// Callbacks run under the bot's local lease lock. An adapter must use durable,
/// generation-bound compare-and-set effects, account for every credential
/// bearer and reject stale operations itself. It must verify exact identities
/// immediately before admitting access. An exclusive readback attests to one
/// grant and one transport, and fencing attests that no holder or helper
/// retains access. Neither observation can be inferred from a missing PID,
/// an elapsed timeout or a successful stop/launch request alone.
///
/// This trait receives process and grant metadata only. It does not take or
/// return credential bytes, free-form errors or raw provider output.
pub trait Adapter {
    /// Query authoritative mediation for this bot without changing it.
    fn observe(&self, bot: NonZeroU64) -> std::result::Result<Access, AdapterUnavailable>;

    /// Grant only from a proved fence at the preceding generation.
    fn grant(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable>;

    /// Fence access through this grant and initiate quiescence of its holders.
    /// A successful call acknowledges the request. Subsequent observation and
    /// exact process exit checks are needed to prove release.
    fn fence(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable>;
}

/// Durable progress of the local lease.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    /// No grant is active. Real access still depends on the mediator.
    Fenced,
    /// Intent is durable. The mediator may already have applied this grant.
    Granting,
    /// The adapter confirmed this exclusive grant.
    Held,
    /// Release intent is durable. The adapter and recorded processes may still be settling.
    Releasing {
        /// Release began before grant readback. The mediator may still be at the preceding fence.
        activation_unconfirmed: bool,
    },
}

/// Local journal record. Reading it has no effect on credential authority.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    schema: u32,
    bot: NonZeroU64,
    /// Last allocated generation, including after a release.
    pub generation: u64,
    /// Persisted phase, before any new reconciliation.
    pub phase: Phase,
    /// The exact attempted or active grant, if present.
    pub active: Option<Grant>,
    /// The most recent proved release. Retained across the next grant attempt.
    pub last_release: Option<Grant>,
}

impl Status {
    fn valid(&self, bot: NonZeroU64) -> bool {
        if self.schema != SCHEMA || self.bot != bot {
            return false;
        }
        let (active, released_generation) = match self.phase {
            Phase::Fenced => (None, self.generation),
            _ if self.generation > 0 => (Some(self.generation), self.generation - 1),
            _ => return false,
        };
        self.active.as_ref().map(|grant| grant.generation) == active
            && self
                .active
                .as_ref()
                .into_iter()
                .chain(&self.last_release)
                .all(|grant| grant.bot == bot && grant.holder.valid())
            && self.last_release.as_ref().map(|grant| grant.generation)
                == (released_generation > 0).then_some(released_generation)
    }
}

/// A refusal or a durable operation that needs reconciliation.
#[derive(Debug, Eq, PartialEq)]
pub struct LeaseError(&'static str);

impl fmt::Display for LeaseError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(self.0)
    }
}

impl std::error::Error for LeaseError {}

type Result<T> = std::result::Result<T, LeaseError>;

/// A bot's local journal and lock on the supervisor's persistent filesystem.
pub struct Lease {
    directory: PathBuf,
    identity: DirectoryIdentity,
    bot: NonZeroU64,
}

impl Lease {
    /// Bootstrap a new bot directory under an existing private, stable root.
    /// The adapter must already prove an initial generation-zero fence.
    /// An existing bot directory always requires reopening its original journal.
    pub fn create(root: &Path, bot: NonZeroU64, adapter: &impl Adapter) -> Result<Self> {
        let root = Self::checked_root(root)?;
        if !matches!(adapter.observe(bot), Ok(Access::Fenced(0))) {
            return Err(LeaseError(
                "the mediator has not proved the initial credential fence",
            ));
        }
        let directory = root.join(bot.to_string());
        DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|_| {
                LeaseError("cannot create a new bot lease directory; inspect or reopen it")
            })?;
        let lease = Self::at(directory, bot)?;
        let lock = lease.lock()?;
        lease.expect_fence(adapter, 0)?;
        lease.save(
            &lock,
            &Status {
                schema: SCHEMA,
                bot,
                generation: 0,
                phase: Phase::Fenced,
                active: None,
                last_release: None,
            },
        )?;
        sync_directory(&root).map_err(|_| LeaseError("cannot sync the lease root"))?;
        Ok(lease)
    }

    /// Open existing durable state. A missing or invalid journal prevents use.
    pub fn open(root: &Path, bot: NonZeroU64) -> Result<Self> {
        let lease = Self::at(Self::checked_root(root)?.join(bot.to_string()), bot)?;
        lease.status()?;
        Ok(lease)
    }

    /// Inspect the private journal under its lock, without reconciling effects.
    pub fn status(&self) -> Result<Status> {
        let _lock = self.lock()?;
        self.read()
    }

    /// Grant one successor from a proved fenced generation. The exact retry
    /// uses the original predecessor and holder. It cannot acquire a second grant.
    pub fn grant(
        &self,
        predecessor: u64,
        holder: &Holder,
        adapter: &mut impl Adapter,
    ) -> Result<Grant> {
        let lock = self.lock()?;
        let mut state = self.read()?;
        let generation = predecessor
            .checked_add(1)
            .ok_or(LeaseError("credential lease generation exhausted"))?;
        let grant = Grant {
            bot: self.bot,
            generation,
            holder: holder.clone(),
        };
        if !holder.valid() {
            return Err(LeaseError("invalid or duplicate holder process identities"));
        }
        match state.phase {
            Phase::Fenced if state.generation == predecessor => {
                self.expect_fence(adapter, predecessor)?;
                self.require_processes(holder, ProcessLiveness::Alive)?;
                state.generation = generation;
                state.phase = Phase::Granting;
                state.active = Some(grant.clone());
                self.save(&lock, &state)?;
            }
            Phase::Granting if state.active.as_ref() == Some(&grant) => {}
            Phase::Held if state.active.as_ref() == Some(&grant) => {
                self.expect_exclusive(adapter, &grant)?;
                self.require_processes(holder, ProcessLiveness::Alive)?;
                return Ok(grant);
            }
            _ => {
                return Err(LeaseError(
                    "credential lease is busy or the grant generation is stale",
                ))
            }
        }
        self.require_processes(holder, ProcessLiveness::Alive)?;
        match self.observe(adapter)? {
            Access::Fenced(observed) if observed == predecessor => {
                self.verify_lock(&lock)?;
                adapter
                    .grant(&grant)
                    .map_err(|_| LeaseError("grant outcome needs reconciliation"))?;
            }
            Access::Exclusive(current) if *current == grant => {}
            _ => {
                return Err(LeaseError(
                    "cannot prove the expected fence or exact in-flight grant",
                ))
            }
        }
        self.expect_exclusive(adapter, &grant)?;
        self.require_processes(holder, ProcessLiveness::Alive)?;
        state.phase = Phase::Held;
        self.save(&lock, &state)?;
        Ok(grant)
    }

    /// Persist and resume release of the exact grant. The next grant remains
    /// barred until the mediator proves the fence and all recorded generations
    /// are positively dead. A failed start is released the same way.
    pub fn release(&self, grant: &Grant, adapter: &mut impl Adapter) -> Result<()> {
        let lock = self.lock()?;
        let mut state = self.read()?;
        if state.phase == Phase::Fenced && state.last_release.as_ref() == Some(grant) {
            return self.expect_fence(adapter, grant.generation);
        }
        if state.active.as_ref() != Some(grant) {
            return Err(LeaseError(
                "cannot release a different or stale credential grant",
            ));
        }
        let activation_unconfirmed = match state.phase {
            Phase::Releasing {
                activation_unconfirmed,
            } => activation_unconfirmed,
            Phase::Granting | Phase::Held => {
                let pending = state.phase == Phase::Granting;
                state.phase = Phase::Releasing {
                    activation_unconfirmed: pending,
                };
                self.save(&lock, &state)?;
                pending
            }
            Phase::Fenced => return Err(LeaseError("the requested credential grant is fenced")),
        };
        let must_fence = match self.observe(adapter)? {
            Access::Fenced(observed) if observed == grant.generation => false,
            Access::Fenced(observed)
                if activation_unconfirmed && observed == grant.generation - 1 =>
            {
                true
            }
            Access::Exclusive(current) | Access::Closing(current) if *current == *grant => true,
            _ => {
                return Err(LeaseError(
                    "cannot prove the active grant or its release boundary",
                ))
            }
        };
        if must_fence {
            self.verify_lock(&lock)?;
            adapter
                .fence(grant)
                .map_err(|_| LeaseError("release outcome needs reconciliation"))?;
        }
        self.expect_fence(adapter, grant.generation)?;
        self.require_processes(&grant.holder, ProcessLiveness::Dead)?;
        self.expect_fence(adapter, grant.generation)?;
        state.phase = Phase::Fenced;
        state.last_release = state.active.take();
        self.save(&lock, &state)
    }

    fn checked_root(root: &Path) -> Result<PathBuf> {
        validate_private_directory(root, "lease root", false)
            .map_err(|_| LeaseError("lease root must be an existing private directory"))?;
        root.canonicalize()
            .map_err(|_| LeaseError("cannot resolve the lease root"))
    }

    fn at(directory: PathBuf, bot: NonZeroU64) -> Result<Self> {
        let identity = directory_identity(&directory)
            .map_err(|_| LeaseError("bot lease directory is missing or unsafe"))?;
        Ok(Self {
            directory,
            identity,
            bot,
        })
    }

    fn lock(&self) -> Result<File> {
        let lock = open_private_lock(&self.directory.join("lease.lock"), LOCK)
            .map_err(|_| LeaseError("cannot open the private credential lease lock"))?;
        lock.lock_exclusive()
            .map_err(|_| LeaseError("cannot lock the credential lease"))?;
        self.verify_lock(&lock)?;
        Ok(lock)
    }

    fn verify_lock(&self, lock: &File) -> Result<()> {
        verify_queue_lock(
            &self.directory,
            self.identity,
            &self.directory.join("lease.lock"),
            lock,
            LOCK,
        )
        .map_err(|_| LeaseError("credential lease directory or lock changed"))
    }

    fn read(&self) -> Result<Status> {
        let value = read_private_json(&self.directory.join("state.json"))
            .map_err(|_| LeaseError("credential lease journal is missing or unreadable"))?;
        let state: Status = serde_json::from_value(value)
            .map_err(|_| LeaseError("credential lease journal has an unsupported structure"))?;
        if !state.valid(self.bot) {
            return Err(LeaseError(
                "credential lease journal has inconsistent ownership",
            ));
        }
        Ok(state)
    }

    fn save(&self, lock: &File, state: &Status) -> Result<()> {
        self.verify_lock(lock)?;
        let value = serde_json::to_value(state)
            .map_err(|_| LeaseError("cannot encode the credential lease journal"))?;
        atomic_json(&self.directory.join("state.json"), &value)
            .map_err(|_| LeaseError("cannot persist the credential lease journal"))
    }

    fn observe(&self, adapter: &impl Adapter) -> Result<Access> {
        adapter
            .observe(self.bot)
            .map_err(|_| LeaseError("credential ownership observation is unavailable"))
    }

    fn expect_fence(&self, adapter: &impl Adapter, generation: u64) -> Result<()> {
        if self.observe(adapter)? == Access::Fenced(generation) {
            Ok(())
        } else {
            Err(LeaseError(
                "the mediator has not proved the expected credential fence",
            ))
        }
    }

    fn expect_exclusive(&self, adapter: &impl Adapter, grant: &Grant) -> Result<()> {
        if matches!(self.observe(adapter)?, Access::Exclusive(current) if *current == *grant) {
            Ok(())
        } else {
            Err(LeaseError(
                "the mediator has not proved exclusive ownership for this grant",
            ))
        }
    }

    fn require_processes(&self, holder: &Holder, expected: ProcessLiveness) -> Result<()> {
        for process in holder.processes() {
            if liveness(process) != expected {
                return Err(LeaseError(match expected {
                    ProcessLiveness::Alive => "the holder or a helper is not proved live",
                    _ => "the prior holder or a helper is not proved exited",
                }));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
