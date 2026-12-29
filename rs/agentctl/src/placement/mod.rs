//! Remote-lane placement (#3484 remote-lane-placement), first slice: a fake backend that
//! proves the contract a cloud lane must carry (slot, lease, census, teardown) before any real
//! backend exists. The design is `ai_docs/plans/2026-12-28-remote-lane-placement.md`.
//!
//! The whole module is compiled only under `cfg(test)`: nothing here spawns a process, opens a
//! connection, reads a credential or is reachable from a shipped binary, so the fake cannot be
//! selected by accident. Time comes from injected clocks, never from the wall clock, and every
//! number comes from a [`policy::PlacementPolicy`].

pub(crate) mod adapter;
pub(crate) mod backend;
pub(crate) mod census;
pub(crate) mod channel;
pub(crate) mod clock;
pub(crate) mod export;
pub(crate) mod fake;
pub(crate) mod fakehost;
pub(crate) mod geometry;
pub(crate) mod host;
pub(crate) mod lease;
pub(crate) mod nodefiles;
pub(crate) mod policy;
pub(crate) mod reconcile;
pub(crate) mod reaper;
pub(crate) mod store;
pub(crate) mod types;

#[cfg(test)]
mod channel_tests;
#[cfg(test)]
mod tests;
