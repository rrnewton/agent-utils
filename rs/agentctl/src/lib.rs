//! Persistent coding-agent sessions, independent of shell execution.
//!
//! The Herdr adapter provides native interactive sessions and durable prompt delivery.
//! Chat and headless adapters are supplied by the optional runtime extensions.

pub mod agent;
pub(crate) mod agent_scope;
pub mod agent_watch;
pub mod blank_working;
pub(crate) mod build_info;
pub(crate) mod chat_context;
pub mod chat_event_sink;
pub(crate) mod chat_events;
pub(crate) mod chat_history;
pub mod chat_launch;
pub(crate) mod chat_links;
pub mod chat_lookup;
pub mod chat_runtime;
pub mod chat_service;
pub(crate) mod chat_stranded;
pub mod chat_trace;
mod chat_transcript;
pub mod cli;
pub(crate) mod cli_help;
pub(crate) mod cli_tier;
pub mod client;
pub mod codex_goal;
pub(crate) mod command_guard;
pub mod console;
pub(crate) mod credentials;
pub mod error;
pub mod failed_digest;
pub mod foreign;
pub mod forward_compat;
pub mod goal_command;
pub mod harness;
pub mod harness_tui;
pub mod headless;
pub mod idle;
pub(crate) mod inbox;
pub mod kill_pid;
pub mod landing_queue;
pub(crate) mod lean;
pub mod legacy_cli;
pub mod lineage;
pub mod lock_wait;
pub(crate) mod masked;
pub(crate) mod mcp;
pub mod pacing;
pub mod pane_admission;
pub(crate) mod paste_backstop;
pub mod plugins;
pub(crate) mod profiles;
pub mod progress_metric;
pub(crate) mod prompt_time;
pub mod queue_retire;
pub mod recovery_ladder;
pub mod registry_layout;
pub mod relay;
pub mod restore;
pub mod restore_notice;
pub mod restore_teams;
pub mod screen_heuristics;
pub mod sender_header;
pub mod services;
pub(crate) mod skill_install;
pub mod stale_composer;
pub(crate) mod stale_draft;
pub mod status_requests;
pub(crate) mod strict_disk;
pub mod stuck;
pub mod subagents;
pub mod submission;
pub mod tab_gardening;
pub(crate) mod tab_order;
pub mod tabs;
pub mod team_driver;
pub mod team_escalate;
pub mod team_manifest;
pub mod team_model;
pub mod team_shepherd;
pub mod team_verify;
pub mod term;
pub(crate) mod trampoline;
pub mod tui_prompts;
pub mod turn_state;
pub(crate) mod unit_cleanup;
pub mod units;
pub mod unknown_harness;
pub mod work_state;
#[path = "../../wrkslotsd/src/yamlconfig.rs"]
#[allow(dead_code)] // agentctl reads documents; wrkslots owns the emitter half
pub(crate) mod yamlconfig;

/// Reference for the canonical command and its supported adapters.
pub const USER_GUIDE: &str = include_str!("embedded_userguide.md");
/// One-screen introduction to managing visible workers.
pub const QUICKSTART: &str = include_str!("embedded_quickstart.md");
/// Compatibility reference for the former messaging command.
pub const AGENT_USER_GUIDE: &str = include_str!("embedded_agent_userguide.md");
/// Operator reference for the Rust chat subscription service.
pub const CHAT_USER_GUIDE: &str = include_str!("embedded_chat_userguide.md");
/// One-screen setup for the Rust chat subscription service.
pub const CHAT_QUICKSTART: &str = include_str!("embedded_chat_quickstart.md");
/// Operator guide for building snapshots and refreshing long-running services.
pub const SERVICES_USER_GUIDE: &str = include_str!("embedded_services_userguide.md");
/// Harness skill installed by `agentctl skill install`.
pub const AGENTCTL_SKILL: &str = include_str!("embedded_agentctl_skill.md");
/// Operator reference for the coordinator inbox.
pub const INBOX_USER_GUIDE: &str = include_str!("embedded_inbox_userguide.md");
/// One-screen introduction to the coordinator inbox.
pub const INBOX_QUICKSTART: &str = include_str!("embedded_inbox_quickstart.md");

pub mod chat_latency;
