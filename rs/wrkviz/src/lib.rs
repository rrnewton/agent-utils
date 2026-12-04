//! The Rust edition of `wrkviz`, the durable agent-team timeline
//! archive tool.
//!
//! The Python edition (`py/wrkviz`, ~60k lines) is the oracle.
//! This crate grows subcommand by subcommand at differential
//! parity, the way `rs/wrkslotsd` grew behind wrkslots. Slice 1
//! (#706 rust-primary-wrkviz) ports `inspect` only: the schema-3
//! generation acceptance rules, the six collection counts, the
//! schema-1 fallback, and the snapshot pointer summary, over a
//! corpus the synthetic generator builds deterministically.
//!
//! Format ownership rule for the milestone: the archive record
//! types defined here (the schema-3 bootstrap and shard
//! catalogue first) are the single source of truth; the Python
//! mirror validates against them rather than re-deriving them.

#![forbid(unsafe_code)]

/// Token-free activity bins.
pub mod activity_bins;
/// Which of a team's agents a summarize run reads.
pub mod agent_scope;
/// Deterministic work-output artifact extraction.
pub mod artifacts;
/// Deterministic gzip sidecars, glossary rendering, GitHub refs.
pub mod build_assets;
pub mod build_pipeline;
pub mod build_render;
/// Where a team's build state lives.
pub mod build_store;
/// Claude Code session lineage ingestion.
pub mod claude;
/// The CLI surface: `wrkviz inspect --output <archive>`.
pub mod cli;
/// Codex rollout lineage ingestion.
pub mod codex;
/// Upstream sources compressed in place.
pub mod compressed;
/// Agent-tree discovery from coordinator logs and registries.
pub mod discover;
/// The `inspect` subcommand and the schema-3 archive reader it
/// is built on.
pub mod formats;
pub mod gc;
pub mod github_enrich;
pub mod github_metadata;
/// Read-only audit of retired glossary projections.
pub mod glossary_audit;
/// Claude Code prompt-history ingestion.
pub mod history;
/// Site identity records.
pub mod identity;
/// The shared ingest writer and ingest commands.
pub mod ingest;
pub mod inspect;
/// The archive JSON value domain and the Python-shaped readers
/// over it.
pub mod json;
/// Read-only losslessness audit of vendor snapshots against the
/// archive.
pub mod losslessness;
/// Combined multi-team export composition.
pub mod multi_team;
/// Muse session lineage ingestion.
pub mod muse;
/// The headless Muse CLI as a summary backend.
pub mod muse_backend;
/// Hindsight agent naming.
pub mod naming;
/// Orc SQLite session lineage ingestion (staged port).
pub mod orc;
/// Content-addressed tool payload storage.
pub mod payloads;
/// Archive transactions: writer lock, team loading, run records.
pub mod pipeline;
/// The `ingest-project` manifest: strict schema-v1 config
/// and multi-team dispatch.
pub mod project_config;
/// One weekly summary for a whole project, from its teams' weeklies.
pub mod project_rollup;
/// The `query list` subcommand over schema-3 and schema-1
/// timelines.
pub mod query;
/// Parent-child responsiveness from registry and harness logs.
pub mod responsiveness;
/// Trigram Bloom filters for search shards.
pub mod search_bloom;
/// Transcript search records.
pub mod search_index;
/// The seekable JSONL writer.
pub mod seekable;
/// The `serve` subcommand: a loopback static server for a
/// built archive.
pub mod serve;
/// Snapshot writes that share the upstream file's blocks.
pub mod snapshot_copy;
/// The snapshot pointer (`snapshot-root.json`) and the legacy
/// in-archive snapshot layout.
pub mod snapshot_store;
/// The summarize engine: jobs, cache, backends, accounting.
pub mod summarize_core;
/// The summarize tree: plan, run, writers, report.
pub mod summarize_pipeline;
/// Summary artifact provenance envelopes.
pub mod summary_artifacts;
/// Summarize spend planning and run state.
pub mod summary_budget;
/// The logical-key summary artifact catalog.
pub mod summary_catalog;
/// Calendar rollup periods.
pub mod summary_periods;
/// Phase windows and transcript views for summaries.
pub mod summary_phases;
/// Registered summarizer contracts and context coverage.
pub mod summary_registry;
/// The normalized team snapshot (`raw/team.json`) reader.
pub mod team_data;
/// Schema 3 timeline shards and bootstrap.
pub mod timeline_v3;
/// Token-usage records and batch receipts.
pub mod token_usage;
/// The extract-transcripts projection.
pub mod transcript_export;
/// Archive file IO (replace-if-changed writes, JSONL).
pub mod transcript_io;
/// Counts-only model token usage.
pub mod usage_query;
/// Calendar-date and exact-time windows.
pub mod window;
