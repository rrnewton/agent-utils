//! `agent-teams`: message another team's coordinator, across hosts, exactly once.
//!
//! A team is one host's agents under one coordinator; a fleet is all the
//! teams across hosts on the same repository (`FLEET@HOST`). Only
//! coordinators, lieutenants with a current team-speaker grant and
//! registered services send team messages, addressed to another team's
//! coordinator or to one of its current speakers. Delivery is behind the
//! [`deliver::Deliverer`] trait and transport behind the
//! [`route::Route`] trait, so the tool is independent of Herdr and agentctl:
//! a hook-inbox team needs neither.
//!
//! Design: `ai_docs/transient/2026-10-24-agentctl-team-messaging.md`.

pub mod cli;
pub mod deliver;
pub mod envelope;
pub mod health;
pub mod hostindex;
pub mod jsonfile;
pub mod ledger;
pub mod machine;
pub mod model;
pub mod proof;
pub mod relay;
pub mod route;
pub mod sender;
pub mod serve;
pub mod timeutil;
pub mod topology;
pub mod uplink;
