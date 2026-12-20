//! Signed self-upgrade for long-running runners, as a dark core:
//! nothing in this repository depends on this crate, no runner calls
//! it, and no release source exists for it to talk to.
//!
//! The crate owns the part that's the same for every runner and the
//! part that's easiest to get dangerously wrong. A release arrives as
//! a signed manifest naming its runner, target triple, commit,
//! version, monotonic sequence, wire and every file's digest. The
//! engine verifies the signature and all of local policy before it
//! fetches a file, hashes each file as it lands in an immutable
//! version directory, and only then lets a supervisor adapter execute
//! anything. The pointer flips in one atomic move, the candidate has
//! to prove its health, and the old version isn't deleted until it
//! does. A candidate that fails rolls back to a directory that was
//! never touched, while the floor keeps its sequence so the same
//! release can't be retried in a loop and nothing older can follow a
//! rollback in.
//!
//! What the crate refuses to do matters as much. It ships no network
//! fetcher, because a source must present a peer it authenticated
//! against a pin. It won't move a runner the inventory hasn't judged
//! safe, which today includes the farm worker and launcher, whose
//! startup kills predecessors rather than adopting them. And it won't
//! move a runner across a wire version, because an exact wire makes
//! that a coordinated fleet upgrade, not a self-upgrade.
//!
//! The design document beside this crate in `ai_docs/plans/` carries
//! the runner-by-runner survey, the no-downgrade model stated
//! honestly, and the operator decisions that have to happen before
//! any of this is wired — who holds the release key first among them.

mod eligibility;
mod engine;
mod manifest;
mod source;
mod store;

pub use eligibility::{builtin_eligibility, Eligibility, Mode};
pub use engine::{
    recover, retry_pending_cleanup, upgrade, Ancestry, Outcome, Policy, Recovery, Supervisor,
};
pub use manifest::{
    ArtifactFile, Manifest, ReleaseKey, ReleaseKeyring, MANIFEST_SCHEMA,
};
pub use source::{peer_challenge_message, AuthenticatedPeer, AuthenticatedSource};
pub use store::{
    InstalledRelease, Journal, Layout, Phase, State, Store, STATE_SCHEMA,
};

/// The target triple this binary was built for, compiled in by the
/// crate's build script from Cargo's own `TARGET`. A deployed binary
/// can't assume a compiler is present to ask, and a file name isn't
/// evidence, so the triple a manifest is judged against comes from
/// the build itself.
#[must_use]
pub fn current_target() -> &'static str {
    env!("RUNNER_UPGRADE_TARGET")
}

#[cfg(test)]
mod tests;
