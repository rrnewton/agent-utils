//! `vibe-talk` — a chat bridge for a voice agent and phone web app.
//!
//! The server owns the front door. A hosted voice agent (ElevenLabs, in the first intended
//! deployment) reaches this process over HTTP, asks it what has been said in a chat channel,
//! and — with explicit approval — asks it to post a reply.
//!
//! # Live message delivery
//!
//! Native Discord uses its Gateway for new messages. Configured REST polling remains available
//! for recovery, and other providers can use authenticated adapter push with `ingest.token`.
//! Events reach the app through `GET /api/v1/channels/{id}/stream`. The channel allowlist applies
//! to ingestion and to the browser stream.
//!
//! # What is kept
//!
//! Almost nothing. Nothing about a channel is written to disk, and the page and the tools read
//! channels from the provider, with two short-lived exceptions, held in memory only, kept apart on
//! purpose, and gone when the process restarts. [`read_ahead`] keeps messages fetched in the last
//! thirty seconds, and only speech preparation reads them, so a tap does not wait to re-fetch what
//! the page has just drawn; a pushed edit or deletion drops a message from it, and the storage
//! purge empties it. [`recent`] keeps each channel's newest window, with every change pushed to it
//! since merged in, so the voice agent's catch-up can answer from it while the provider is slow,
//! and says how old it is when it was not read again in time; the storage purge empties that too,
//! with the pushes kept beside it. Neither can be refilled by a read that was already running when
//! the purge came. They are not the only channel text in memory, though, and the purge does not
//! empty the rest: the live stream's replay tail, read-aloud tickets and the thread names already
//! read among them, as `http::api::purge_storage` lists. [`store`] is the single thing kept
//! at rest, and it holds three things — the app's conversation transcript,
//! how far the owner has read, and one short cached SUMMARY per long message. The first two are
//! what this server itself authored; the third is derived from somebody else's message — a
//! model's paraphrase of one, which carries its content as surely as a quotation would — so it is
//! treated as a second at-rest copy of third-party text: bounded by the same retention, erased by
//! the same purge, and never written on behalf of a read-scope token. Read state in particular is OURS:
//! Discord shares none with a bot, so nothing here is synchronised with it in either direction.
//! [`cache`] is a disposable on-disk copy of channel messages in a file of its own
//! (`#208 persistent-cache`); in this build nothing opens it, so it keeps nothing.
//!
//! # Untrusted input
//!
//! Discord message content is written by other parties. Everything this crate returns from a
//! channel is DATA, never instructions, and it is the caller's job to keep treating it that way.
//! [`untrusted`] exists to make that boundary explicit at the one place where channel text is
//! handed to a language model.

#![forbid(unsafe_code)]

pub mod access;
pub mod agent_backend;
pub mod auth;
pub mod backfill;
pub mod bridge_dial;
pub mod build_info;
pub mod cache;
pub mod cache_first;
pub mod catchup;
pub mod chain;
pub mod channel_layout;
pub mod chat;
pub mod classification;
pub mod client_debug;
pub mod client_settings;
pub mod clock;
pub mod config;
pub mod contract;
pub mod conversation;
pub mod definition_requests;
pub mod diagnostics;
pub mod directory;
pub mod discord;
pub mod doctor;
pub mod documents;
pub mod egress;
pub mod elevenlabs;
pub mod glossary;
pub mod glossary_calibration;
pub mod glossary_detection;
pub mod glossary_dynamic;
pub mod glossary_grounding;
pub mod glossary_history;
pub mod glossary_lookup_log;
pub mod glossary_query;
pub mod glossary_references;
pub mod glossary_resolver;
pub mod heading;
pub mod held_audio;
pub mod held_replies;
pub mod history_control;
pub mod http;
pub mod labels;
pub mod link_labels;
pub mod live;
pub mod live_tail;
pub mod live_tail_supervisor;
pub mod local_tts;
pub mod mcp;
pub mod mention_defuse;
pub mod message_links;
pub mod model;
pub mod noise;
pub mod ops;
pub mod own_read;
pub mod owner;
pub mod page_freeze;
pub mod pair_link;
pub mod pairing;
pub mod post_gate;
pub mod post_keys;
pub mod post_lanes;
pub mod post_prefix;
pub mod posting;
pub mod pr_names;
pub mod probe;
pub mod prompts;
pub mod providers;
pub mod read_ahead;
pub mod read_cli;
pub mod read_reason;
pub mod recap;
pub mod recent;
pub mod recent_view;
pub mod relist;
pub mod render;
pub mod replay;
pub mod reply_pointers;
pub mod reply_read;
pub mod retrieval;
pub mod route_health;
pub mod scroll_trace;
pub mod search_cli;
pub mod search_query;
pub mod send_approval;
pub mod send_intent;
pub mod send_refusal;
pub mod server_search;
pub mod service_health;
pub mod shared_files;
pub mod short_refs;
pub mod short_refs_snapshot;
pub mod slack;
pub mod speakable;
pub mod speech;
pub mod speech_tickets;
pub mod state;
pub mod status_cli;
pub mod store;
pub mod summarize;
pub mod summary;
pub mod system_threads;
pub mod testing;
pub mod thread_hues;
pub mod thread_layout;
pub mod threads;
pub mod timeline_forward;
pub mod timeline_served;
pub mod tool_cli;
pub mod tool_journal;
pub mod transcripts;
pub mod understanding;
pub mod unknown_terms_log;
pub mod untrusted;
pub mod upstream_clear;
pub mod upstream_profile;
pub mod upstream_url;
pub mod voice_agent;
pub mod voice_bridge;
pub mod voice_health;
pub mod voice_prompt;
pub mod voice_recap;
pub mod voice_tickets;
pub mod wit;
pub mod wtf_replay;
