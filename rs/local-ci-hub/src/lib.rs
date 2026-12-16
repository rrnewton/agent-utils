//! Rust CI hub ledger core: typed events, one fold, one predicate, one digest.
//!
//! The crate is storage-agnostic. [`pyjson`] carries Python-compatible JSON
//! values so byte identity is decidable, [`event`] defines the append-only
//! vocabulary with its refusing union, [`expand`] restores stored codec
//! lines to logical events, [`fold`] folds admitted events into terminal
//! rows, [`digest`] owns the single canonical serializers, and [`verdict`]
//! owns the single qualifying predicate. [`index`] is the disposable
//! derived index over the read authority. [`transfer`] is the pure policy
//! half of bulk transfer — immutable manifests and classification-gated
//! route selection — and moves no bytes. Storage connectors and the CLI
//! build on this core without re-implementing any of those.

pub mod cli;
pub mod commit_verdict;
pub mod deployment;
pub mod digest;
pub mod event;
pub mod expand;
pub mod fold;
pub mod full_cover;
pub mod green_hours;
pub mod history;
pub mod host_limits;
pub mod index;
pub mod project_config;
pub mod publish;
pub mod pyjson;
pub mod run_engine;
pub mod run_handle;
pub mod store;
pub mod transfer;
pub mod verdict;
