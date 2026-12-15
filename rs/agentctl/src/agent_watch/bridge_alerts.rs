//! The bridge-down alert (#3059 chat-bridge-down-alert), notify only.
//!
//! `watch-agents` checks its own registry's discovered bridges on
//! every full pass, right after the owner-queue check and even when
//! the agent probe failed, because bridge state does not need Herdr.
//! It alerts on a proved missing target, owner work held in bridge
//! state past its bound, and an attributable bridge it cannot read.
//! Target truth is record state, exactly as binding health states
//! it: no pane, cloud, Herdr, or provider probe is added, so a dead
//! pane or gone cloud session surfaces as old work, not liveness.
//! One deduped episode per bridge goes to a proved-live agent, else
//! the configured owner-alarm bridge, else a visibly failing report.
//! Scope damage no one watcher owns fails the report and pages
//! nobody. Nothing here restarts, repoints, or repairs anything.
//! This edition only; bridge state written elsewhere reads, or is
//! `state_unreadable`, never a skip.

use super::*;

/// Episode file beside the watcher state, never in it, so an older
/// watcher rewriting the shared state cannot drop an episode.
const STATE_FILE: &str = "bridge-alerts.json";
const EPISODE_SCHEMA: &str = "agentctl-bridge-alerts/v1";
const MAX_STATE_BYTES: u64 = 1 << 20;
/// A failed round of sends is tried again after this, advancing no
/// backoff step.
const RETRY_SECONDS: f64 = 300.0;

/// The registry settings one pass read (#3059), reread every pass.
#[derive(Clone, Debug)]
pub struct BridgeAlertSettings {
    /// The watcher's one registry.
    pub registry: PathBuf,
    /// `bridge_alerts: false` stands.
    pub off: bool,
    /// A settings value could not be used: check on, no opt-outs.
    pub config_error: bool,
    /// `bridge_alerts_opt_out` ids or registry entry names.
    pub opt_out: Vec<String>,
}

/// One registry record, narrowed for target kind and route proof.
#[derive(Clone, Debug)]
pub struct BridgeRecordFact {
    /// Current registered name.
    pub name: String,
    /// Raw lifecycle word.
    pub lifecycle: String,
    /// Recorded adapter.
    pub adapter: String,
    /// Recorded harness.
    pub harness: String,
    /// Whether the record is paused.
    pub paused: bool,
}

/// One agent as this pass's roster saw it, cloud listing included.
#[derive(Clone, Debug)]
pub struct BridgeRosterFact {
    /// Registered name.
    pub name: String,
    /// Adapter, when the row named one.
    pub adapter: Option<String>,
    /// Lifecycle, when the row named one.
    pub lifecycle: Option<String>,
    /// Whether it is paused.
    pub paused: bool,
    /// Whether a move is pending.
    pub move_pending: bool,
    /// Agent status, when proved.
    pub status: Option<String>,
    /// Whether a probe error stands. Its words never ride.
    pub probe_error: bool,
    /// Whether its record could not be read.
    pub record_error: bool,
    /// Whether the agent budget cut it off.
    pub unchecked: bool,
}

/// One retained request: phase, settled, admission, closed reason.
#[derive(Clone, Debug)]
pub struct BridgeRequestFact {
    /// `pending`, `submitting`, `delivery_uncertain`, or `delivered`.
    pub phase: String,
    /// Whether an operator settled it.
    pub settled: bool,
    /// Admission, Unix milliseconds.
    pub admitted_at_millis: u64,
    /// The shared busy rule.
    pub busy: bool,
    /// Closed reason code. Raw reason words never leave the reader.
    pub code: String,
}

/// One readable bridge state.
#[derive(Clone, Debug)]
pub struct BridgeStateFact {
    /// Configured target name.
    pub target: String,
    /// Configured channel count only.
    pub channels: u64,
    /// Retained request facts.
    pub requests: Vec<BridgeRequestFact>,
    /// Bridge-down acknowledgement stamp, Unix milliseconds.
    pub acked_at_millis: Option<u64>,
    /// A silence file stands but cannot be read.
    pub ack_unreadable: bool,
    /// Whether the runner lease is held.
    pub runner_running: bool,
}

/// What reading one bridge did.
#[derive(Clone, Debug)]
pub enum BridgeRead {
    /// Fresh state.
    State(BridgeStateFact),
    /// Busy state lock: advances and ends nothing.
    Deferred,
    /// The budget cut the pass before it: advances and ends nothing.
    Unchecked,
    /// Attributable state that cannot be read.
    Unreadable,
    /// Opted out after discovery; its state was not read.
    OptOut,
}

/// One discovered bridge and this pass's read of it.
#[derive(Clone, Debug)]
pub struct BridgeFact {
    /// Stable bridge id.
    pub bridge_id: String,
    /// Entry name, else `bridge-<first 8 of the id>`.
    pub bridge: String,
    /// `registry` or `index`.
    pub source: String,
    /// State directory, for operator commands only.
    pub state_dir: PathBuf,
    /// This pass's read.
    pub read: BridgeRead,
    /// Target record after a live alias, when state and registry prove one.
    pub target_record: Option<BridgeRecordFact>,
}

/// One closed discovery row.
#[derive(Clone, Debug)]
pub struct BridgeDiscoveryFact {
    /// Closed code.
    pub code: String,
    /// `own`, `any`, or `conflict`.
    pub scope: String,
    /// Bridge id where one state is named.
    pub bridge_id: Option<String>,
}

/// Everything one bridge pass read, facts only.
#[derive(Clone, Debug)]
pub struct BridgeAlertFacts {
    /// Whether the per-user index was in scope.
    pub index_on: bool,
    /// Discovery and reads, milliseconds.
    pub elapsed_ms: u64,
    /// `ok`, `partial`, or `unavailable`, from one snapshot.
    pub registry_status: String,
    /// Discovered bridges.
    pub bridges: Vec<BridgeFact>,
    /// Scope evidence no bridge row owns.
    pub discovery: Vec<BridgeDiscoveryFact>,
    /// Route candidates and standing notice recipients resolved in
    /// the same snapshot.
    pub records: BTreeMap<String, Option<BridgeRecordFact>>,
    /// Asked names proved gone in that snapshot: the registry
    /// listed, the name is not registered, and no live alias
    /// reaches a record. A partial read can prove this, because
    /// its name list stands; an unreadable registered record and
    /// an unavailable registry prove nothing.
    pub gone: BTreeSet<String>,
    /// This pass's agent roster.
    pub roster: Vec<BridgeRosterFact>,
    /// Last attempted id when the budget cut the pass.
    pub cursor: Option<String>,
    /// Bridges deferred by a busy lock.
    pub deferred: Vec<String>,
    /// Opt-out words that matched nothing.
    pub opt_out_unknown: Vec<String>,
}

/// What the pass asks its probe to read.
pub struct BridgeAlertRequest<'a> {
    /// Settings already read this pass.
    pub settings: &'a BridgeAlertSettings,
    /// Rotation cursor from the last cut pass.
    pub cursor: Option<&'a str>,
    /// Bridges deferred last pass, read first.
    pub deferred: &'a [String],
    /// Budget for bridge state reads alone.
    pub budget: Duration,
    /// Pass time, Unix seconds.
    pub now: f64,
    /// Route candidate and standing recipient names to resolve in
    /// the snapshot.
    pub candidates: &'a [String],
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct BridgeEpisode {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    since: f64,
    /// Kind or reason changes so far. A change restarts `step`, so
    /// the notice id carries this too: the restarted first notice
    /// must never reuse the cancelled or delivered id of the kind
    /// before it, a return to that kind included. Saved before
    /// the send, so a crash retries under the same id.
    #[serde(default)]
    generation: u32,
    #[serde(default)]
    step: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_at: Option<f64>,
    next_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    #[serde(default)]
    alarmed: bool,
    /// The last successful speech was the owner alarm, so an agent
    /// route appearing later is due at once: a person was told,
    /// but no agent owns the repair yet.
    #[serde(default)]
    alarm_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acked_stamp: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acked_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spent_ack_stamp: Option<u64>,
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct BridgeSaved {
    schema: String,
    #[serde(default)]
    episodes: BTreeMap<String, BridgeEpisode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
    #[serde(default)]
    deferred: Vec<String>,
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

impl Default for BridgeSaved {
    fn default() -> Self {
        Self {
            schema: EPISODE_SCHEMA.to_owned(),
            episodes: BTreeMap::new(),
            cursor: None,
            deferred: Vec::new(),
            unknown: crate::forward_compat::KeptKeys::default(),
        }
    }
}

/// Episode memory loaded lazily on the first on pass. An unreadable
/// file is tried again each pass and never cached, so moving it
/// aside needs no restart.
#[derive(Clone, Debug, Default)]
pub(super) struct BridgeMemory {
    saved: Option<BridgeSaved>,
    word: String,
}

/// Settings for the production probe, through the standing reader.
/// An unusable value fails loud: the check stays on with no
/// opt-outs, because a damaged file must not kill an alarm. The log
/// names the key only; the reader's words can carry a path.
pub(super) fn managed_settings<A: ManagedApi + ?Sized>(
    probe: &ManagedProbe<'_, A>,
) -> BridgeAlertSettings {
    use crate::profiles::{setting_value, SettingValue};
    let mut settings = BridgeAlertSettings {
        registry: probe.registry.clone(),
        off: false,
        config_error: false,
        opt_out: Vec::new(),
    };
    match setting_value(&probe.registry, "bridge_alerts") {
        SettingValue::Absent => {}
        SettingValue::Value(Value::Bool(false)) => {
            settings.off = true;
            return settings;
        }
        SettingValue::Value(Value::Bool(true)) => {}
        SettingValue::Value(_) | SettingValue::Problem(_) => {
            log("bridge_alerts in settings.json cannot be used; bridge alerts stay on");
            settings.config_error = true;
            return settings;
        }
    }
    match setting_value(&probe.registry, "bridge_alerts_opt_out") {
        SettingValue::Absent => {}
        SettingValue::Value(Value::Array(items)) if items.iter().all(Value::is_string) => {
            settings.opt_out = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        SettingValue::Value(_) | SettingValue::Problem(_) => {
            log("bridge_alerts_opt_out in settings.json cannot be used; no bridge is opted out");
            settings.config_error = true;
        }
    }
    settings
}

/// Read order: bridges deferred last pass first, then sorted id,
/// rotated past the last attempted bridge when the budget cut the
/// last pass, so a fixed order cannot starve the tail.
fn read_order(mut ids: Vec<String>, deferred: &[String], cursor: Option<&str>) -> Vec<String> {
    ids.sort();
    ids.dedup();
    let (first, mut rest): (Vec<String>, Vec<String>) =
        ids.into_iter().partition(|id| deferred.contains(id));
    if let Some(cursor) = cursor {
        let at = rest
            .iter()
            .position(|id| id.as_str() > cursor)
            .unwrap_or(rest.len());
        rest.rotate_left(at);
    }
    first.into_iter().chain(rest).collect()
}

/// Serial reads under one budget. The deadline is checked before
/// each bridge, the first is always attempted, and one synchronous
/// read may overrun: no per-bridge cap is claimed.
fn budgeted<T>(
    items: Vec<T>,
    budget: Duration,
    elapsed: &mut dyn FnMut() -> Duration,
    read: &mut dyn FnMut(&T) -> BridgeRead,
) -> Vec<(T, BridgeRead)> {
    let mut out = Vec::new();
    for item in items {
        let state = if !out.is_empty() && elapsed() >= budget {
            BridgeRead::Unchecked
        } else {
            read(&item)
        };
        out.push((item, state));
    }
    out
}

struct PoolEntry {
    bridge_id: String,
    bridge: String,
    source: String,
    state_dir: PathBuf,
    entry_name: Option<String>,
}

fn record_fact(agent: crate::subagents::BindingRegistryAgent) -> BridgeRecordFact {
    BridgeRecordFact {
        name: agent.name,
        lifecycle: agent.lifecycle,
        adapter: agent.adapter,
        harness: agent.harness,
        paused: agent.paused,
    }
}

/// Production facts: this registry's discovery, opt-out, serial
/// narrow reads, then one registry snapshot for every target and
/// candidate. A registry edit between the bridge reads and the
/// snapshot is the stated coherence limit, as binding health
/// states it. No bridge causes a second cloud listing: the roster
/// is the one the pass already made.
pub(super) fn managed_facts<A: ManagedApi + ?Sized>(
    probe: &ManagedProbe<'_, A>,
    request: &BridgeAlertRequest<'_>,
) -> BridgeAlertFacts {
    let started = Instant::now();
    let discovery = crate::chat_lookup::discovery_for_registry(&probe.registry);
    managed_facts_from(probe, request, discovery, started)
}

/// [`managed_facts`] from one discovery, so a fixture can discover
/// its own registry with no per-user index in scope.
fn managed_facts_from<A: ManagedApi + ?Sized>(
    probe: &ManagedProbe<'_, A>,
    request: &BridgeAlertRequest<'_>,
    discovery: crate::chat_lookup::RegistryDiscovery,
    started: Instant,
) -> BridgeAlertFacts {
    let mut pool: Vec<PoolEntry> = discovery
        .candidates
        .iter()
        .map(|candidate| {
            let id = crate::chat_lookup::bridge_id(&candidate.state);
            PoolEntry {
                bridge: candidate
                    .entry_name
                    .clone()
                    .unwrap_or_else(|| format!("bridge-{}", &id[..8])),
                bridge_id: id,
                source: candidate.source.to_owned(),
                state_dir: candidate.state.clone(),
                entry_name: candidate.entry_name.clone(),
            }
        })
        .collect();
    for item in &discovery.evidence {
        // An attributable unreadable state is a bridge row, never
        // also a discovery row.
        if item.code == "state_unreadable" && item.scope == "own" {
            let id = item
                .bridge_id
                .clone()
                .unwrap_or_else(|| crate::chat_lookup::bridge_id(&item.path));
            pool.push(PoolEntry {
                bridge: item
                    .entry_name
                    .clone()
                    .unwrap_or_else(|| format!("bridge-{}", &id[..8])),
                bridge_id: id,
                source: item.source.unwrap_or("registry").to_owned(),
                state_dir: item.path.clone(),
                entry_name: item.entry_name.clone(),
            });
        }
    }
    pool.sort_by(|left, right| left.bridge_id.cmp(&right.bridge_id));
    pool.dedup_by(|left, right| left.bridge_id == right.bridge_id);
    let opted = |entry: &PoolEntry| {
        request.settings.opt_out.iter().any(|word| {
            word == &entry.bridge_id || entry.entry_name.as_deref() == Some(word.as_str())
        })
    };
    let opt_out_unknown: Vec<String> = request
        .settings
        .opt_out
        .iter()
        .filter(|word| {
            !pool.iter().any(|entry| {
                &entry.bridge_id == *word || entry.entry_name.as_deref() == Some(word.as_str())
            })
        })
        .cloned()
        .collect();
    let (out, live): (Vec<PoolEntry>, Vec<PoolEntry>) = pool.into_iter().partition(&opted);
    let order = read_order(
        live.iter().map(|entry| entry.bridge_id.clone()).collect(),
        request.deferred,
        request.cursor,
    );
    let mut live = live;
    live.sort_by_key(|entry| {
        order
            .iter()
            .position(|id| id == &entry.bridge_id)
            .unwrap_or(usize::MAX)
    });
    let reads_started = Instant::now();
    let mut elapsed = || reads_started.elapsed();
    let mut read = |entry: &PoolEntry| match crate::chat_runtime::binding_health::bridge_alert_state(
        &entry.state_dir,
    ) {
        Ok(Some(state)) => BridgeRead::State(BridgeStateFact {
            target: state.target,
            channels: state.channels,
            requests: state
                .requests
                .into_iter()
                .map(|item| BridgeRequestFact {
                    phase: match item.phase {
                        crate::chat_runtime::RequestPhase::Pending => "pending",
                        crate::chat_runtime::RequestPhase::Submitting => "submitting",
                        crate::chat_runtime::RequestPhase::DeliveryUncertain => {
                            "delivery_uncertain"
                        }
                        crate::chat_runtime::RequestPhase::Delivered => "delivered",
                    }
                    .to_owned(),
                    settled: item.settled,
                    admitted_at_millis: item.admitted_at_millis,
                    busy: item.busy,
                    code: item.code.to_owned(),
                })
                .collect(),
            acked_at_millis: state.acked_at_millis,
            ack_unreadable: state.ack_unreadable,
            runner_running: state.runner_running,
        }),
        Ok(None) => BridgeRead::Deferred,
        Err(_) => BridgeRead::Unreadable,
    };
    let reads = budgeted(live, request.budget, &mut elapsed, &mut read);
    let cut = reads
        .iter()
        .any(|(_, state)| matches!(state, BridgeRead::Unchecked));
    let cursor = cut.then(|| {
        reads
            .iter()
            .rev()
            .find(|(_, state)| !matches!(state, BridgeRead::Unchecked))
            .map(|(entry, _)| entry.bridge_id.clone())
            .unwrap_or_default()
    });
    let deferred: Vec<String> = reads
        .iter()
        .filter(|(_, state)| matches!(state, BridgeRead::Deferred))
        .map(|(entry, _)| entry.bridge_id.clone())
        .collect();
    let snapshot = crate::subagents::binding_registry_snapshot(&probe.registry);
    let as_of = (request.now.max(0.0) * 1000.0) as u64;
    let mut bridges: Vec<BridgeFact> = reads
        .into_iter()
        .map(|(entry, state)| BridgeFact {
            target_record: match &state {
                BridgeRead::State(fact) => snapshot
                    .record(&probe.registry, &fact.target, as_of)
                    .map(record_fact),
                _ => None,
            },
            bridge_id: entry.bridge_id,
            bridge: entry.bridge,
            source: entry.source,
            state_dir: entry.state_dir,
            read: state,
        })
        .chain(out.into_iter().map(|entry| BridgeFact {
            bridge_id: entry.bridge_id,
            bridge: entry.bridge,
            source: entry.source,
            state_dir: entry.state_dir,
            read: BridgeRead::OptOut,
            target_record: None,
        }))
        .collect();
    bridges.sort_by(|left, right| left.bridge_id.cmp(&right.bridge_id));
    let records: BTreeMap<String, Option<BridgeRecordFact>> = request
        .candidates
        .iter()
        .map(|name| {
            (
                name.clone(),
                snapshot
                    .record(&probe.registry, name, as_of)
                    .map(record_fact),
            )
        })
        .collect();
    // Gone is a listed registry, no such registered name, and no
    // live alias: an unreadable record is still in `names`, and an
    // unavailable registry lists nothing it can judge from.
    let gone: BTreeSet<String> =
        if snapshot.completeness == crate::subagents::RegistryCompleteness::Unavailable {
            BTreeSet::new()
        } else {
            records
                .iter()
                .filter(|(name, record)| record.is_none() && !snapshot.names.contains(name))
                .map(|(name, _)| name.clone())
                .collect()
        };
    BridgeAlertFacts {
        index_on: discovery.index_on,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        registry_status: crate::chat_runtime::binding_health::registry_status(
            snapshot.completeness,
        )
        .to_owned(),
        bridges,
        discovery: discovery
            .evidence
            .iter()
            .filter(|item| !(item.code == "state_unreadable" && item.scope == "own"))
            .map(|item| BridgeDiscoveryFact {
                code: item.code.to_owned(),
                scope: item.scope.to_owned(),
                bridge_id: item.bridge_id.clone(),
            })
            .collect(),
        records,
        gone,
        roster: probe.bridge_roster.clone(),
        cursor: cursor.filter(|id| !id.is_empty()),
        deferred,
        opt_out_unknown,
    }
}

/// Target kind from record state alone. Kind changes the row and
/// the route proof, never the alert rule (#3059).
fn target_kind(record: &BridgeRecordFact) -> &'static str {
    if record.adapter == "agentcloud" {
        "cloud"
    } else if record.adapter == crate::headless::ADAPTER {
        "headless"
    } else if crate::unknown_harness::is_unknown(&record.harness) {
        "unknown_harness"
    } else if pane_adapter(&record.adapter) {
        "pane"
    } else {
        "unknown"
    }
}

fn pane_adapter(adapter: &str) -> bool {
    matches!(
        adapter,
        "herdr" | "herdr-pane" | "herdr-foreign" | "herdr-relay" | "tmux" | "tmux-foreign"
    )
}

/// The kind a notice recipient can be proved as, or `None` for an
/// adapter this build has no queue or journal for. Unlike the row's
/// [`target_kind`], an unknown harness on an unknown adapter is no
/// recipient: nothing here could send to it or withdraw from it.
fn recipient_kind(record: &BridgeRecordFact) -> Option<&'static str> {
    if record.adapter == "agentcloud" {
        Some("cloud")
    } else if record.adapter == crate::headless::ADAPTER {
        Some("headless")
    } else if pane_adapter(&record.adapter) {
        Some(if crate::unknown_harness::is_unknown(&record.harness) {
            "unknown_harness"
        } else {
            "pane"
        })
    } else {
        None
    }
}

/// Whether one roster status proves a recipient of `kind` live,
/// with no probe error beside it. The words are each producer's
/// own. A headless wrapper answering `stopped`, or a word this
/// build does not know, is not serving its queue however running
/// its record is, and turnover is not live either. A cloud
/// listing's other activity words prove nothing here, as in
/// `chat health`. A pane status stands only where the probe
/// resolved and validated that pane, so `unknown` there is a live
/// pane whose state no rule named, an unknown TUI's included;
/// `done`, `staged`, `blocked`, and a hooks-trust wait are live
/// panes too. Anything else is unproved, never a route.
fn live_status(kind: &str, status: &str) -> bool {
    match kind {
        "headless" => matches!(status, "idle" | "working" | "starting"),
        "cloud" => matches!(status, "idle" | "working" | "starting" | "waiting"),
        "pane" | "unknown_harness" => {
            matches!(
                status,
                "idle"
                    | "working"
                    | "starting"
                    | "blocked"
                    | "done"
                    | "staged"
                    | "waiting"
                    | "unknown"
            ) || status.starts_with("waiting: ")
        }
        _ => false,
    }
}

/// One proved recipient and the kind that decides whether its
/// notice can be withdrawn.
struct ProvedCandidate {
    name: String,
    kind: &'static str,
}

#[derive(Default)]
struct Judged {
    status: &'static str,
    kind: Option<String>,
    code: Option<String>,
    target: Option<String>,
    target_current: Option<String>,
    health: Option<String>,
    lifecycle: Option<String>,
    target_kind: Option<String>,
    runner: Option<String>,
    channels: Option<u64>,
    waiting: Option<u64>,
    alerting: Option<u64>,
    uncertain: Option<u64>,
    oldest_waiting_seconds: Option<u64>,
    oldest_alerting_minutes: Option<u64>,
    ack_stamp: Option<u64>,
    warnings: Vec<String>,
    covered: bool,
}

/// One bridge judged (#3059). Precedence is a proved missing
/// target, then old work, then unreadable state. Missing has no
/// grace time and a pending repoint does not suppress it. Non-busy
/// work alerts at the bound, busy or never-tried work at the later
/// of 10 minutes and twice the bound; uncertain never alerts here
/// and a future admission never does. Not-running with no old
/// work, a stopped runner with a standing target, a dead pane, no
/// harness, a stalled loop, a full store, provider gaps, reply
/// backlog, and binding anomalies are out of the predicate: a
/// running bridge admits work, so the fault becomes old work.
fn judge(
    fact: &BridgeFact,
    registry_status: &str,
    now: f64,
    bound_seconds: f64,
    jammed: &BTreeSet<String>,
) -> Judged {
    let state = match &fact.read {
        BridgeRead::Deferred => {
            return Judged {
                status: "deferred",
                code: Some("lock_busy".to_owned()),
                ..Judged::default()
            }
        }
        BridgeRead::Unchecked => {
            return Judged {
                status: "unchecked",
                code: Some("budget".to_owned()),
                ..Judged::default()
            }
        }
        BridgeRead::OptOut => {
            return Judged {
                status: "opt_out",
                ..Judged::default()
            }
        }
        BridgeRead::Unreadable => {
            return Judged {
                status: "could_not_check",
                kind: Some("could_not_check".to_owned()),
                code: Some("state_unreadable".to_owned()),
                ..Judged::default()
            }
        }
        BridgeRead::State(state) => state,
    };
    let now_ms = (now.max(0.0) * 1000.0) as u64;
    let waiting: Vec<&BridgeRequestFact> = state
        .requests
        .iter()
        .filter(|item| !item.settled && matches!(item.phase.as_str(), "pending" | "submitting"))
        .collect();
    let alerting: Vec<&BridgeRequestFact> = waiting
        .iter()
        .copied()
        .filter(|item| {
            if item.admitted_at_millis > now_ms {
                return false;
            }
            let age = (now_ms - item.admitted_at_millis) as f64 / 1000.0;
            let bound = if item.busy {
                (2.0 * bound_seconds).max(600.0)
            } else {
                bound_seconds
            };
            age >= bound
        })
        .collect();
    let oldest_alerting = alerting.iter().min_by_key(|item| item.admitted_at_millis);
    let record = fact.target_record.as_ref();
    let health = match (record, registry_status) {
        (Some(record), _) => {
            crate::chat_runtime::binding_health::lifecycle_health(&record.lifecycle)
        }
        (None, "ok") => "missing",
        (None, _) => "unknown",
    };
    let mut judged = Judged {
        status: "ok",
        target: Some(state.target.clone()),
        target_current: record.map(|record| record.name.clone()),
        health: Some(health.to_owned()),
        lifecycle: record.and_then(|record| {
            crate::chat_runtime::binding_health::shown_lifecycle(&record.lifecycle)
        }),
        target_kind: record.map(|record| target_kind(record).to_owned()),
        runner: Some(
            if state.runner_running {
                "running"
            } else {
                "stopped"
            }
            .to_owned(),
        ),
        channels: Some(state.channels),
        waiting: Some(waiting.len() as u64),
        alerting: Some(alerting.len() as u64),
        uncertain: Some(
            state
                .requests
                .iter()
                .filter(|item| !item.settled && item.phase == "delivery_uncertain")
                .count() as u64,
        ),
        oldest_waiting_seconds: waiting
            .iter()
            .map(|item| item.admitted_at_millis)
            .min()
            .map(|at| now_ms.saturating_sub(at) / 1000),
        oldest_alerting_minutes: oldest_alerting
            .map(|item| now_ms.saturating_sub(item.admitted_at_millis) / 60_000),
        ack_stamp: state.acked_at_millis,
        warnings: if state.ack_unreadable {
            vec!["ack_unreadable".to_owned()]
        } else {
            Vec::new()
        },
        ..Judged::default()
    };
    if health == "missing" {
        judged.status = "down";
        judged.kind = Some("target_missing".to_owned());
    } else if let Some(oldest) = oldest_alerting {
        judged.status = "down";
        judged.kind = Some("work_undelivered".to_owned());
        judged.code = Some(oldest.code.clone());
        // The queue notice already speaks for this target this pass.
        judged.covered = judged
            .target_current
            .as_ref()
            .is_some_and(|name| jammed.contains(name));
    } else if health == "unknown" {
        // Unknown health is not a kind: no missing claim, no
        // notice, and never recovery.
        judged.status = "could_not_check";
        judged.code = Some(
            if registry_status == "partial" {
                "registry_partial"
            } else {
                "registry_unavailable"
            }
            .to_owned(),
        );
    }
    judged
}

fn state_path(state: &WatchState, options: &WatchAgentsOptions) -> Option<PathBuf> {
    state
        .state_path
        .as_ref()
        .map(|path| path.with_file_name(STATE_FILE))
        .or_else(|| options.state_dir.as_ref().map(|dir| dir.join(STATE_FILE)))
}

/// Load episodes. Absent is empty. An unreadable, wrong-schema,
/// newer-schema, unknown-kind, or oversized file is never
/// overwritten and sends no notice: a parse failure must not reset
/// an acknowledgement into spam.
fn load_saved(path: Option<&Path>) -> (Option<BridgeSaved>, &'static str) {
    let Some(path) = path else {
        return (Some(BridgeSaved::default()), "absent");
    };
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Some(BridgeSaved::default()), "absent")
        }
        Err(_) => return (None, "unreadable"),
    };
    if metadata.len() > MAX_STATE_BYTES {
        return (None, "unreadable");
    }
    let saved = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<BridgeSaved>(&text).ok())
        .filter(|saved| {
            saved.schema == EPISODE_SCHEMA
                && saved.episodes.values().all(|episode| {
                    matches!(
                        episode.kind.as_str(),
                        "target_missing" | "work_undelivered" | "could_not_check"
                    )
                })
        });
    match saved {
        Some(saved) => (Some(saved), "ok"),
        None => (None, "unreadable"),
    }
}

fn save_saved(path: Option<&Path>, saved: &BridgeSaved) -> bool {
    let Some(path) = path else { return true };
    match serde_json::to_value(saved) {
        Ok(value) => write_json_file(path, &value).is_ok(),
        Err(_) => false,
    }
}

/// Proved agent candidates, in order, duplicates removed (#3059).
/// A candidate is proved, not named: it resolves in this pass's
/// snapshot, live alias included, to a running or starting
/// unpaused record of a recipient kind this pass's roster saw
/// under the same adapter, with a [`live_status`] for that kind
/// and no record error, pending move, or probe error. It is never
/// the bridge target, a jammed agent, an agent that takes no
/// notices, or a coordinator this pass found blocked. An agent
/// absent from the roster or unchecked by the agent budget is
/// unproved this pass; a stopped headless wrapper, a cloud
/// candidate with an unreadable listing, and an unknown adapter
/// are unproved, and an unknown-harness pane a successful probe
/// validated is proved.
#[allow(clippy::too_many_arguments)]
fn proved_candidates(
    names: &[String],
    facts: &BridgeAlertFacts,
    judged: &Judged,
    state: &WatchState,
    jammed: &BTreeSet<String>,
    blocked: Option<&str>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<ProvedCandidate> {
    let mut out: Vec<ProvedCandidate> = Vec::new();
    for name in names {
        let Some(Some(record)) = facts.records.get(name) else {
            continue;
        };
        let Some(kind) = recipient_kind(record) else {
            continue;
        };
        let current = &record.name;
        if out.iter().any(|proved| &proved.name == current)
            || !matches!(record.lifecycle.as_str(), "running" | "starting")
            || record.paused
            || judged.target.as_deref() == Some(current.as_str())
            || judged.target_current.as_deref() == Some(current.as_str())
            || jammed.contains(current)
            || blocked == Some(current.as_str())
            || !state
                .agents
                .get(current)
                .is_none_or(|memory| takes_notices(memory, now, options))
        {
            continue;
        }
        let Some(row) = facts.roster.iter().find(|row| &row.name == current) else {
            continue;
        };
        if row.unchecked
            || row.record_error
            || row.move_pending
            || row.paused
            || row.probe_error
            || row.adapter.as_deref() != Some(record.adapter.as_str())
            || !matches!(row.lifecycle.as_deref(), Some("running" | "starting"))
            || !row
                .status
                .as_deref()
                .is_some_and(|status| live_status(kind, status))
        {
            continue;
        }
        out.push(ProvedCandidate {
            name: current.clone(),
            kind,
        });
    }
    out
}

/// Whether a standing notice to `recipient` has a queue this build
/// can withdraw it from. A recipient proved gone, a cloud
/// recipient (its notice was journaled, and an episode written
/// before cloud ids were dropped may still carry one), and an
/// adapter with no queue here are nothing to withdraw, never a
/// reason to silence every reminder behind a refusal that can
/// only repeat. Anything unresolved is left to the withdrawal
/// itself: `inflight` and a genuinely unknown queue state hold
/// the reminder back.
fn notice_withdrawable(facts: &BridgeAlertFacts, recipient: &str) -> bool {
    if facts.gone.contains(recipient) {
        return false;
    }
    match facts.records.get(recipient) {
        Some(Some(record)) => recipient_kind(record).is_some_and(|kind| kind != "cloud"),
        _ => true,
    }
}

/// One template, facts only (#3059). A fact that does not stand is
/// left out, never filled in. Paths appear only inside operator
/// commands, shell-quoted; no text, key, token, channel id, raw
/// reason, error words, pane, or actor appears. Record running is
/// never written as live, connected, or healthy. The bridge entry
/// name is an arbitrary file-system name and the target a config
/// word, so both ride escaped, never as raw lines or controls in
/// the prose. `replaces_unread` is true only for a queue notice;
/// a journaled cloud copy and an owner alarm promise no such thing.
fn alert_text(
    settings: &BridgeAlertSettings,
    fact: &BridgeFact,
    judged: &Judged,
    now: f64,
    wait_seconds: f64,
    replaces_unread: bool,
) -> String {
    let registry = crate::lean::shell_quote(&settings.registry.to_string_lossy());
    let dir = crate::lean::shell_quote(&fact.state_dir.to_string_lossy());
    let kind = judged.kind.as_deref().unwrap_or_default();
    let words = match kind {
        "target_missing" => "its target is missing",
        "work_undelivered" => "owner work is undelivered past its bound",
        _ => "its state could not be checked",
    };
    let mut text = format!(
        "[agentctl watch-agents] {}: chat bridge {:?} ({}) is down: {words}.",
        crate::chat_trace::et_clock(now),
        fact.bridge,
        fact.bridge_id
    );
    if let (Some(target), Some(health)) = (&judged.target, &judged.health) {
        text.push_str(&format!(" Target {target:?} is {health}"));
        if let Some(target_kind) = &judged.target_kind {
            text.push_str(&format!(" ({target_kind})"));
        }
        text.push(';');
    }
    if let Some(runner) = &judged.runner {
        text.push_str(&format!(" runner {runner};"));
    }
    if let Some(channels) = judged.channels {
        text.push_str(&format!(" {channels} channel(s);"));
    }
    if let Some(alerting) = judged.alerting {
        text.push_str(&format!(
            " {alerting} owner request(s) held in bridge state"
        ));
        if let Some(minutes) = judged.oldest_alerting_minutes.filter(|_| alerting > 0) {
            text.push_str(&format!(", the oldest for {minutes} min"));
        }
        text.push(';');
    }
    if let Some(uncertain) = judged.uncertain {
        text.push_str(&format!(" {uncertain} uncertain."));
    }
    text.push_str(&format!(
        " Check: `agentctl --registry {registry} chat health --bridge-state {dir}`."
    ));
    match kind {
        "target_missing" => text.push_str(&format!(
            " Repoint it at a live agent you choose: `agentctl --registry {registry} chat \
             repoint --bridge-state {dir} --agent NAME`, or restore the target. New provider \
             work may not be admitted while the target is missing, so the held count can be zero."
        )),
        "work_undelivered" => text.push_str(
            " The health report names the unit, pane, and delivery reasons. No restart command \
             is printed here, because the watcher does not know the unit.",
        ),
        _ => text.push_str(&format!(
            " The bridge state could not be read. Nothing was changed or skipped in silence. \
             Its escape is the per-bridge opt-out: add {} to bridge_alerts_opt_out in the \
             registry settings.",
            fact.bridge_id
        )),
    }
    if kind != "could_not_check" {
        text.push_str(&format!(
            " Acknowledge: `agentctl --registry {registry} chat alarm ack --bridge-down \
             --bridge-state {dir}`."
        ));
    }
    text.push_str(&format!(
        " The next reminder comes in {} min unless it recovers{}.",
        (wait_seconds / 60.0).round() as u64,
        if replaces_unread {
            ", and replaces this one if it is still unread"
        } else {
            ""
        }
    ));
    text
}

fn envelope_off(off_by: &str, options: &WatchAgentsOptions) -> Value {
    json!({
        "status": "off", "off_by": off_by, "index": Value::Null,
        "bound_minutes": options.bridge_undelivered.as_secs() / 60,
        "budget_seconds": options.bridge_check_budget.as_secs(),
        "elapsed_ms": 0, "config_error": false, "state": Value::Null,
        "opt_out_unknown": [], "bridges": [], "discovery": [],
    })
}

/// The check in one full pass (#3059), or `None` when the probe has
/// no bridge source, so the report then has no field at all.
/// Returns the envelope and whether bridges leave the pass ok.
/// Off reads no episode file, withdraws nothing, and fails nothing;
/// on return, clocks stand as left and a notice whose time passed
/// while off is due on the first checked pass. `--check-only` reads
/// and reports due rows, sends nothing, and leaves the file alone.
pub(super) fn report_bridge_alerts(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    owner_waits: &[Value],
    blocked: Option<&str>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<(Value, bool)> {
    if !probe.has_bridge_alert_source() {
        return None;
    }
    if options.no_bridge_alerts {
        return Some((envelope_off("flag", options), true));
    }
    let settings = probe.bridge_alert_settings()?;
    if settings.off {
        return Some((envelope_off("settings", options), true));
    }
    let path = state_path(state, options);
    let (mut saved, word, unreadable) = match &state.bridge_memory.saved {
        Some(saved) => (saved.clone(), state.bridge_memory.word.clone(), false),
        None => {
            let (saved, word) = load_saved(path.as_deref());
            match saved {
                Some(saved) => (saved, word.to_owned(), false),
                None => {
                    log(
                        "bridge-alerts.json cannot be used; rows stand, no notice is sent, \
                         and the file is never overwritten",
                    );
                    (BridgeSaved::default(), word.to_owned(), true)
                }
            }
        }
    };
    let first = probe
        .designated_coordinator()
        .unwrap_or_else(|| options.coordinator.clone());
    let mut names: Vec<String> = Vec::new();
    for name in std::iter::once(first)
        .chain(options.notice_fallback.iter().cloned())
        .chain(options.health_monitor.iter().cloned())
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    // Standing recipients ride the same snapshot ask, route order
    // untouched: a due reminder must know whether the agent its
    // last copy went to is gone, cloud, or still queue-owning,
    // even when no route names it any more.
    let mut asked = names.clone();
    for recipient in saved
        .episodes
        .values()
        .filter_map(|episode| episode.recipient.as_ref())
    {
        if !asked.contains(recipient) {
            asked.push(recipient.clone());
        }
    }
    let facts = probe.bridge_alert_facts(&BridgeAlertRequest {
        settings: &settings,
        cursor: saved.cursor.as_deref(),
        deferred: &saved.deferred,
        budget: options.bridge_check_budget,
        now,
        candidates: &asked,
    })?;
    let jammed: BTreeSet<String> = owner_waits
        .iter()
        .filter(|row| row["stuck"] == true)
        .filter_map(|row| row["agent"].as_str().map(str::to_owned))
        .collect();
    let bound = options.bridge_undelivered.as_secs_f64();
    let base = bound.max(RETRY_SECONDS);
    let judged: Vec<Judged> = facts
        .bridges
        .iter()
        .map(|fact| judge(fact, &facts.registry_status, now, bound, &jammed))
        .collect();
    let existed: BTreeSet<String> = saved.episodes.keys().cloned().collect();
    let mut withdrawals: Vec<(String, String, String)> = Vec::new();
    let mut queue_withdraw = |episode: &BridgeEpisode, id: &str| {
        if let (Some(recipient), Some(message)) = (&episode.recipient, &episode.message_id) {
            if notice_withdrawable(&facts, recipient) {
                withdrawals.push((recipient.clone(), message.clone(), id.to_owned()));
            }
        }
    };
    for (fact, row) in facts.bridges.iter().zip(&judged) {
        let Some(kind) = &row.kind else {
            // Recovery is a checked pass with no kind; opt-out ends
            // clean. Unknown, deferred, and unchecked never do.
            if matches!(row.status, "ok" | "opt_out") {
                if let Some(episode) = saved.episodes.remove(&fact.bridge_id) {
                    queue_withdraw(&episode, &fact.bridge_id);
                }
            }
            continue;
        };
        let episode = saved
            .episodes
            .entry(fact.bridge_id.clone())
            .or_insert_with(|| BridgeEpisode {
                kind: kind.clone(),
                code: row.code.clone(),
                target: row.target.clone(),
                since: now,
                next_at: now,
                ..BridgeEpisode::default()
            });
        if existed.contains(&fact.bridge_id)
            && (episode.kind != *kind || (kind == "work_undelivered" && episode.code != row.code))
        {
            // A kind or reason change restarts the backoff one base
            // after the last notice and spends the acknowledgement.
            episode.spent_ack_stamp = row.ack_stamp.or(episode.acked_stamp);
            episode.acked_stamp = None;
            episode.acked_kind = None;
            episode.generation = episode.generation.saturating_add(1);
            episode.step = 0;
            episode.alarmed = false;
            episode.alarm_only = false;
            episode.next_at = episode.last_at.map_or(now, |at| at + base);
        }
        episode.kind.clone_from(kind);
        episode.code.clone_from(&row.code);
        episode.target.clone_from(&row.target);
        match row.ack_stamp {
            None => {
                episode.acked_stamp = None;
                episode.acked_kind = None;
            }
            Some(stamp)
                if existed.contains(&fact.bridge_id)
                    && episode.spent_ack_stamp != Some(stamp)
                    && (stamp as f64) >= episode.since * 1000.0 =>
            {
                episode.acked_stamp = Some(stamp);
                episode.acked_kind = Some(kind.clone());
            }
            Some(_) => {}
        }
    }
    // A bridge that leaves a clean discovery, or is proved gone,
    // ends its episode. While non-gone evidence stands an unseen
    // bridge may be hidden by it, so its episode stands.
    let present: BTreeSet<&str> = facts
        .bridges
        .iter()
        .map(|fact| fact.bridge_id.as_str())
        .collect();
    let gone: BTreeSet<&str> = facts
        .discovery
        .iter()
        .filter(|item| item.code == "gone")
        .filter_map(|item| item.bridge_id.as_deref())
        .collect();
    let hidden = facts.discovery.iter().any(|item| item.code != "gone");
    let ending: Vec<String> = saved
        .episodes
        .keys()
        .filter(|id| !present.contains(id.as_str()) && (gone.contains(id.as_str()) || !hidden))
        .cloned()
        .collect();
    for id in ending {
        if let Some(episode) = saved.episodes.remove(&id) {
            queue_withdraw(&episode, &id);
        }
    }
    saved.cursor.clone_from(&facts.cursor);
    saved.deferred.clone_from(&facts.deferred);
    let real = !options.check_only && !unreadable;
    let mut save_failed = real && !save_saved(path.as_deref(), &saved);
    if real {
        for (recipient, message, id) in &withdrawals {
            if let Err(error) = notifier.withdraw(recipient, message) {
                log(format_args!(
                    "the bridge-down notice for {id} could not be withdrawn: {error}"
                ));
            }
        }
    }
    let mut rows = Vec::new();
    for (fact, row) in facts.bridges.iter().zip(&judged) {
        let mut warnings = row.warnings.clone();
        let episode = saved.episodes.get(&fact.bridge_id).cloned();
        let acked = episode
            .as_ref()
            .is_some_and(|episode| episode.acked_stamp.is_some());
        let mut due = false;
        let mut route = json!({"kind": "not_attempted", "to": Value::Null, "attempts": []});
        if let (Some(_), Some(before)) = (&row.kind, &episode) {
            if !acked && !row.covered {
                let candidates =
                    proved_candidates(&names, &facts, row, state, &jammed, blocked, now, options);
                due = before.next_at <= now || (before.alarm_only && !candidates.is_empty());
                if due && real && !save_failed {
                    send_bridge_notice(
                        &settings,
                        &facts,
                        fact,
                        row,
                        before,
                        &candidates,
                        notifier,
                        &mut saved,
                        path.as_deref(),
                        now,
                        base,
                        options,
                        &mut due,
                        &mut route,
                        &mut warnings,
                        &mut save_failed,
                    );
                } else if due && save_failed {
                    warnings.push("state_unwritable".to_owned());
                }
            }
        }
        let episode = saved.episodes.get(&fact.bridge_id);
        rows.push(json!({
            "bridge_id": fact.bridge_id, "bridge": fact.bridge, "source": fact.source,
            "status": row.status, "kind": row.kind, "code": row.code,
            "target": row.target, "target_current": row.target_current,
            "target_health": row.health, "target_lifecycle": row.lifecycle,
            "target_kind": row.target_kind, "registry_status": facts.registry_status,
            "runner": row.runner, "channels": row.channels, "waiting": row.waiting,
            "alerting": row.alerting, "uncertain": row.uncertain,
            "oldest_waiting_seconds": row.oldest_waiting_seconds,
            "due": due,
            "reported": episode.is_some_and(|e| e.step > 0 || e.alarmed),
            "acked": acked,
            "covered_by": row.covered.then_some("owner_waits"),
            "warnings": warnings,
            "next_notice_in_seconds": episode.map(|e| (e.next_at - now).max(0.0).round() as u64),
            "route": route,
        }));
    }
    if real && !save_failed && !save_saved(path.as_deref(), &saved) {
        save_failed = true;
    }
    if !options.check_only && !unreadable {
        state.bridge_memory.word = if path.is_some() {
            "ok".to_owned()
        } else {
            word.clone()
        };
        state.bridge_memory.saved = Some(saved);
    }
    let ok = !settings.config_error
        && !unreadable
        && !save_failed
        && rows
            .iter()
            .all(|row| matches!(row["status"].as_str(), Some("ok" | "opt_out")))
        && facts.discovery.iter().all(|item| item.code == "gone");
    Some((
        json!({
            "status": "on", "off_by": Value::Null,
            "index": if facts.index_on { "on" } else { "off" },
            "bound_minutes": options.bridge_undelivered.as_secs() / 60,
            "budget_seconds": options.bridge_check_budget.as_secs(),
            "elapsed_ms": facts.elapsed_ms, "config_error": settings.config_error,
            "state": word, "opt_out_unknown": facts.opt_out_unknown,
            "bridges": rows,
            "discovery": facts.discovery.iter().map(|item| json!({
                "code": item.code, "scope": item.scope, "bridge_id": item.bridge_id,
            })).collect::<Vec<_>>(),
        }),
        ok,
    ))
}

/// One due notice (#3059): withdraw the unread queue copy first,
/// then fall through proved agents on send error, then the
/// configured owner-alarm bridge, then no route. A cloud copy is
/// journaled and a gone recipient has no queue, so neither holds
/// a reminder back; only a copy in flight or a queue state this
/// pass cannot judge does. Notices go at watcher rank, direct,
/// never in a digest and never behind the notice interval. A
/// failed round advances no backoff step and is tried again in
/// five minutes, or the next pass if that is later. Error words go
/// to the log only, because they can carry paths.
#[allow(clippy::too_many_arguments)]
fn send_bridge_notice(
    settings: &BridgeAlertSettings,
    facts: &BridgeAlertFacts,
    fact: &BridgeFact,
    row: &Judged,
    before: &BridgeEpisode,
    candidates: &[ProvedCandidate],
    notifier: &mut dyn Notifier,
    saved: &mut BridgeSaved,
    path: Option<&Path>,
    now: f64,
    base: f64,
    options: &WatchAgentsOptions,
    due: &mut bool,
    route: &mut Value,
    warnings: &mut Vec<String>,
    save_failed: &mut bool,
) {
    if before.alarmed && candidates.is_empty() {
        // One owner alarm stands for this kind; nobody new can be told.
        *due = false;
        *route = json!({"kind": "owner_alarm", "to": Value::Null, "attempts": []});
        return;
    }
    if let (Some(recipient), Some(message)) = (&before.recipient, &before.message_id) {
        if notice_withdrawable(facts, recipient) {
            match notifier.withdraw(recipient, message) {
                Ok(outcome) if outcome != "inflight" => {}
                Ok(_) => {
                    warnings.push("notice_held_back".to_owned());
                    return;
                }
                Err(error) => {
                    // A queue state this pass cannot judge: no second
                    // copy beside one that may still be typed.
                    log(format_args!(
                        "the bridge-down notice for {} could not be withdrawn: {error}",
                        fact.bridge_id
                    ));
                    warnings.push("notice_held_back".to_owned());
                    return;
                }
            }
        }
    }
    let step = before.step.saturating_add(1);
    let backoff = crate::chat_service::owner_alarm::BACKOFF;
    let wait = base * backoff[((step - 1) as usize).min(backoff.len() - 1)] as f64;
    let text = |replaces_unread| alert_text(settings, fact, row, now, wait, replaces_unread);
    let message_id = format!(
        "agent-watch-bridge-{}-{}-{}-{step}",
        fact.bridge_id,
        (before.since.max(0.0) * 1000.0).round() as u64,
        before.generation
    );
    enum Sent {
        Agent {
            recipient: String,
            message_id: Option<String>,
        },
        Alarm,
    }
    let mut attempts: Vec<Value> = Vec::new();
    let mut sent: Option<Sent> = None;
    for candidate in candidates {
        let cloud = candidate.kind == "cloud";
        match notifier.notify_urgent_identified(&candidate.name, &text(!cloud), &message_id) {
            Ok((_, queued_id)) => {
                attempts.push(json!({"name": candidate.name, "outcome": "sent"}));
                sent = Some(Sent::Agent {
                    recipient: candidate.name.clone(),
                    // Cloud journals at submission and has no queue
                    // to cancel in; storing its id would make every
                    // later reminder wait on that refusal. A queue
                    // copy keeps the exact id it stands under, a
                    // `-rN` requeue's included.
                    message_id: (!cloud).then_some(queued_id),
                });
                break;
            }
            Err(error) => {
                log(format_args!(
                    "the bridge-down notice for {} could not be queued to {}: {error}",
                    fact.bridge_id, candidate.name
                ));
                attempts.push(json!({"name": candidate.name, "outcome": "error"}));
            }
        }
    }
    if sent.is_none() && options.owner_alarm_bridge.is_some() && !before.alarmed {
        // Only the configured alarm bridge is posted to, its own
        // failed channel included: its outbound helper needs
        // neither the bridge running nor the target alive.
        match notifier.owner_alarm(&text(false), &message_id) {
            Ok(_) => {
                attempts.push(json!({"name": "owner_alarm", "outcome": "sent"}));
                sent = Some(Sent::Alarm);
            }
            Err(error) => {
                log(format_args!(
                    "the bridge-down owner alarm for {} was not raised: {error}",
                    fact.bridge_id
                ));
                attempts.push(json!({"name": "owner_alarm", "outcome": "error"}));
            }
        }
    }
    let Some(episode) = saved.episodes.get_mut(&fact.bridge_id) else {
        return;
    };
    match sent {
        Some(Sent::Agent {
            recipient,
            message_id,
        }) => {
            episode.step = step;
            episode.last_at = Some(now);
            episode.next_at = now + wait;
            episode.message_id = message_id;
            episode.recipient = Some(recipient.clone());
            episode.alarm_only = false;
            *due = false;
            *route = json!({"kind": "agent", "to": recipient, "attempts": attempts});
            if !save_saved(path, saved) {
                *save_failed = true;
            }
        }
        Some(Sent::Alarm) => {
            episode.last_at = Some(now);
            episode.next_at = now + wait;
            episode.message_id = None;
            episode.recipient = None;
            episode.alarmed = true;
            episode.alarm_only = true;
            *due = false;
            *route = json!({"kind": "owner_alarm", "to": Value::Null, "attempts": attempts});
            if !save_saved(path, saved) {
                *save_failed = true;
            }
        }
        None => {
            episode.next_at = now + RETRY_SECONDS;
            log(format_args!(
                "no route for the bridge-down notice for {} ({}): {}",
                fact.bridge_id,
                row.kind.as_deref().unwrap_or_default(),
                text(false)
            ));
            *route = json!({"kind": "none", "to": Value::Null, "attempts": attempts});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 2_000_000.0;

    #[derive(Clone)]
    struct FakeProbe {
        settings: BridgeAlertSettings,
        facts: BridgeAlertFacts,
        settings_calls: usize,
        asked: Vec<Vec<String>>,
    }

    impl Probe for FakeProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn has_bridge_alert_source(&self) -> bool {
            true
        }
        fn bridge_alert_settings(&mut self) -> Option<BridgeAlertSettings> {
            self.settings_calls += 1;
            Some(self.settings.clone())
        }
        fn bridge_alert_facts(
            &mut self,
            request: &BridgeAlertRequest<'_>,
        ) -> Option<BridgeAlertFacts> {
            self.asked.push(request.candidates.to_vec());
            Some(self.facts.clone())
        }
    }

    #[derive(Default)]
    struct FakeNotifier {
        sent: Vec<(String, String, String)>,
        alarms: Vec<String>,
        withdrawn: Vec<String>,
        fail_agents: BTreeSet<String>,
        alarm_fails: bool,
        inflight: bool,
        /// Recipients whose withdrawal refuses, as production
        /// `cancel_message` does for cloud and for a name it
        /// cannot load.
        fail_withdrawals: BTreeSet<String>,
        /// The copy stands under a `-r1` requeue id.
        requeued: bool,
    }

    impl Notifier for FakeNotifier {
        fn notify(&mut self, to: &str, text: &str, id: &str) -> Result<String> {
            if self.fail_agents.contains(to) {
                return Err(fail("queue refused /private/path"));
            }
            self.sent
                .push((to.to_owned(), text.to_owned(), id.to_owned()));
            Ok("queued".to_owned())
        }
        fn notify_urgent_identified(
            &mut self,
            to: &str,
            text: &str,
            id: &str,
        ) -> Result<(String, String)> {
            let outcome = self.notify(to, text, id)?;
            Ok((
                outcome,
                if self.requeued {
                    format!("{id}-r1")
                } else {
                    id.to_owned()
                },
            ))
        }
        fn owner_alarm(&mut self, text: &str, _id: &str) -> Result<String> {
            if self.alarm_fails {
                return Err(fail("helper failed"));
            }
            self.alarms.push(text.to_owned());
            Ok("posted".to_owned())
        }
        fn withdraw(&mut self, to: &str, id: &str) -> Result<String> {
            self.withdrawn.push(id.to_owned());
            if self.fail_withdrawals.contains(to) {
                return Err(fail("there is no queue to cancel in /private/path"));
            }
            Ok(if self.inflight {
                "inflight"
            } else {
                "cancelled"
            }
            .to_owned())
        }
    }

    fn record(name: &str, lifecycle: &str, adapter: &str, harness: &str) -> BridgeRecordFact {
        BridgeRecordFact {
            name: name.to_owned(),
            lifecycle: lifecycle.to_owned(),
            adapter: adapter.to_owned(),
            harness: harness.to_owned(),
            paused: false,
        }
    }

    fn running(name: &str) -> BridgeRecordFact {
        record(name, "running", "herdr", "codex")
    }

    fn live(name: &str) -> BridgeRosterFact {
        BridgeRosterFact {
            name: name.to_owned(),
            adapter: Some("herdr".to_owned()),
            lifecycle: Some("running".to_owned()),
            paused: false,
            move_pending: false,
            status: Some("idle".to_owned()),
            probe_error: false,
            record_error: false,
            unchecked: false,
        }
    }

    fn roster_row(name: &str, adapter: &str, status: &str) -> BridgeRosterFact {
        let mut row = live(name);
        row.adapter = Some(adapter.to_owned());
        row.status = Some(status.to_owned());
        row
    }

    fn request(age_seconds: f64, busy: bool, code: &str) -> BridgeRequestFact {
        BridgeRequestFact {
            phase: "pending".to_owned(),
            settled: false,
            admitted_at_millis: ((NOW - age_seconds) * 1000.0) as u64,
            busy,
            code: code.to_owned(),
        }
    }

    fn state_fact(requests: Vec<BridgeRequestFact>) -> BridgeStateFact {
        BridgeStateFact {
            target: "target".to_owned(),
            channels: 2,
            requests,
            acked_at_millis: None,
            ack_unreadable: false,
            runner_running: false,
        }
    }

    fn bridge(read: BridgeRead, target: Option<BridgeRecordFact>) -> BridgeFact {
        BridgeFact {
            bridge_id: "0123456789abcdef".to_owned(),
            bridge: "main-bridge".to_owned(),
            source: "registry".to_owned(),
            state_dir: PathBuf::from("/state/bridge"),
            read,
            target_record: target,
        }
    }

    fn fake_probe(bridges: Vec<BridgeFact>) -> FakeProbe {
        FakeProbe {
            settings: BridgeAlertSettings {
                registry: PathBuf::from("/registry"),
                off: false,
                config_error: false,
                opt_out: Vec::new(),
            },
            facts: BridgeAlertFacts {
                index_on: true,
                elapsed_ms: 3,
                registry_status: "ok".to_owned(),
                bridges,
                discovery: Vec::new(),
                records: BTreeMap::from([("coordinator".to_owned(), Some(running("coordinator")))]),
                gone: BTreeSet::new(),
                roster: vec![live("coordinator")],
                cursor: None,
                deferred: Vec::new(),
                opt_out_unknown: Vec::new(),
            },
            settings_calls: 0,
            asked: Vec::new(),
        }
    }

    fn options() -> WatchAgentsOptions {
        super::super::tests::options()
    }

    fn pass(
        probe: &mut FakeProbe,
        notifier: &mut FakeNotifier,
        state: &mut WatchState,
        now: f64,
        options: &WatchAgentsOptions,
    ) -> (Value, bool) {
        report_bridge_alerts(probe, notifier, state, &[], None, now, options).expect("source")
    }

    #[test]
    fn incident_missing_stopped_and_empty_alerts_once_then_recovers() {
        // The proved failure: never-admitted work, no local work.
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(Vec::new())),
            None,
        )]);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok);
        assert_eq!(report["bridges"][0]["kind"], "target_missing");
        assert_eq!(report["bridges"][0]["runner"], "stopped");
        assert_eq!(report["bridges"][0]["alerting"], 0);
        assert_eq!(notifier.sent.len(), 1);
        let text = &notifier.sent[0].1;
        assert!(text.contains("chat repoint"), "{text}");
        assert!(text.contains("may not be admitted"), "{text}");
        assert!(text.contains("--bridge-down"), "{text}");
        assert!(!report["bridges"][0].to_string().contains("/state"));
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 60.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 1, "one episode does not spam");
        probe.facts.bridges[0].target_record = Some(running("target"));
        let (report, ok) = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 120.0,
            &options(),
        );
        assert!(ok && report["bridges"][0]["status"] == "ok");
        assert_eq!(
            notifier.withdrawn.len(),
            1,
            "recovery withdraws, sends none"
        );
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn quiet_work_rules_and_every_target_kind() {
        let jammed = BTreeSet::new();
        let judged = |requests, record, bound| {
            judge(
                &bridge(BridgeRead::State(state_fact(requests)), record),
                "ok",
                NOW,
                bound,
                &jammed,
            )
        };
        // Stopped runner, standing target; not-running, fresh work.
        assert_eq!(
            judged(Vec::new(), Some(running("target")), 300.0).status,
            "ok"
        );
        assert_eq!(
            judged(
                vec![request(60.0, false, "other")],
                Some(record("target", "stopped", "herdr", "codex")),
                300.0
            )
            .status,
            "ok"
        );
        assert!(judged(
            vec![request(300.0, false, "other")],
            Some(running("target")),
            300.0
        )
        .kind
        .is_some());
        assert!(judged(
            vec![request(540.0, true, "busy_or_unattempted")],
            Some(running("target")),
            300.0
        )
        .kind
        .is_none());
        let busy = judged(
            vec![request(600.0, true, "busy_or_unattempted")],
            Some(running("target")),
            300.0,
        );
        assert_eq!(busy.code.as_deref(), Some("busy_or_unattempted"));
        assert!(judged(
            vec![request(0.0, false, "other")],
            Some(running("target")),
            0.0
        )
        .kind
        .is_some());
        let mut future = request(-60.0, false, "other");
        future.phase = "submitting".to_owned();
        assert!(judged(vec![future], Some(running("target")), 0.0)
            .kind
            .is_none());
        let mut uncertain = request(3600.0, false, "other");
        uncertain.phase = "delivery_uncertain".to_owned();
        let row = judged(vec![uncertain], Some(running("target")), 300.0);
        assert!(row.kind.is_none() && row.uncertain == Some(1));
        let mut settled = request(3600.0, false, "other");
        settled.settled = true;
        assert!(judged(vec![settled], Some(running("target")), 300.0)
            .kind
            .is_none());
        for (adapter, harness, kind) in [
            ("herdr", "codex", "pane"),
            (crate::headless::ADAPTER, "codex", "headless"),
            ("agentcloud", "agentcloud", "cloud"),
            ("herdr", "unknown", "unknown_harness"),
            ("future-adapter", "codex", "unknown"),
        ] {
            let row = judged(
                vec![request(300.0, false, "other")],
                Some(record("target", "running", adapter, harness)),
                300.0,
            );
            assert_eq!(row.target_kind.as_deref(), Some(kind));
            assert_eq!(row.kind.as_deref(), Some("work_undelivered"), "{kind}");
        }
        // A future lifecycle is not_running and stays visible; a
        // free-form one is null.
        let row = judged(
            Vec::new(),
            Some(record("target", "hibernating", "herdr", "codex")),
            300.0,
        );
        assert_eq!(row.health.as_deref(), Some("not_running"));
        assert_eq!(row.lifecycle.as_deref(), Some("hibernating"));
        let row = judged(
            Vec::new(),
            Some(record("target", "two words", "herdr", "codex")),
            300.0,
        );
        assert!(row.lifecycle.is_none());
    }

    #[test]
    fn unknown_registry_unreadable_and_queue_cover() {
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(Vec::new())),
            None,
        )]);
        probe.facts.registry_status = "partial".to_owned();
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok && notifier.sent.is_empty());
        assert_eq!(report["bridges"][0]["status"], "could_not_check");
        assert_eq!(report["bridges"][0]["kind"], Value::Null);
        assert_eq!(report["bridges"][0]["code"], "registry_partial");
        probe.facts.bridges = vec![bridge(
            BridgeRead::State(state_fact(vec![request(300.0, false, "other")])),
            None,
        )];
        let (report, _) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert_eq!(report["bridges"][0]["target_health"], "unknown");
        assert_eq!(notifier.sent.len(), 1, "old work still alerts");

        let mut probe = fake_probe(vec![bridge(BridgeRead::Unreadable, None)]);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok);
        assert_eq!(report["bridges"][0]["code"], "state_unreadable");
        assert!(!notifier.sent[0].1.contains("--bridge-down"));
        assert!(notifier.sent[0].1.contains("bridge_alerts_opt_out"));

        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(vec![request(300.0, false, "other")])),
            Some(running("target")),
        )]);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let waits = vec![json!({"agent": "target", "stuck": true})];
        let (report, ok) = report_bridge_alerts(
            &mut probe,
            &mut notifier,
            &mut state,
            &waits,
            None,
            NOW,
            &options(),
        )
        .expect("source");
        assert!(!ok && notifier.sent.is_empty());
        assert_eq!(report["bridges"][0]["covered_by"], "owner_waits");
    }

    #[test]
    fn proved_route_fall_through_alarm_and_no_route() {
        let mut options = options();
        options.notice_fallback = vec!["fallback".to_owned()];
        options.health_monitor = Some("monitor".to_owned());
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(Vec::new())),
            None,
        )]);
        probe.facts.records.insert(
            "coordinator".to_owned(),
            Some(record("coordinator", "stopped", "herdr", "codex")),
        );
        for name in ["fallback", "monitor"] {
            probe
                .facts
                .records
                .insert(name.to_owned(), Some(running(name)));
            probe.facts.roster.push(live(name));
        }
        let mut notifier = FakeNotifier {
            fail_agents: BTreeSet::from(["fallback".to_owned()]),
            ..FakeNotifier::default()
        };
        let mut state = WatchState::default();
        let (report, _) = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert_eq!(report["bridges"][0]["route"]["to"], "monitor");
        assert_eq!(
            report["bridges"][0]["route"]["attempts"][0]["outcome"],
            "error"
        );
        assert!(!report.to_string().contains("/private/path"));

        // No route is visible and due; an alarm stands for the kind,
        // and an agent appearing later is still due at once.
        options.notice_fallback = Vec::new();
        options.health_monitor = None;
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(Vec::new())),
            None,
        )]);
        probe.facts.records.insert("coordinator".to_owned(), None);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert!(!ok);
        assert_eq!(report["bridges"][0]["route"]["kind"], "none");
        assert_eq!(report["bridges"][0]["due"], true);

        options.owner_alarm_bridge = Some(PathBuf::from("/state/bridge"));
        let mut state = WatchState::default();
        let (report, _) = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert_eq!(report["bridges"][0]["route"]["kind"], "owner_alarm");
        assert_eq!(notifier.alarms.len(), 1);
        probe
            .facts
            .records
            .insert("coordinator".to_owned(), Some(running("coordinator")));
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW + 60.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert_eq!(notifier.alarms.len(), 1);
    }

    #[test]
    fn off_opt_out_scope_and_empty_are_four_facts() {
        let mut off = options();
        off.no_bridge_alerts = true;
        let mut probe = fake_probe(Vec::new());
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &off);
        assert!(ok && report["off_by"] == "flag" && probe.settings_calls == 0);
        probe.settings.off = true;
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(ok && report["off_by"] == "settings");
        probe.settings.off = false;
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(ok && report["status"] == "on" && report["bridges"] == json!([]));
        probe.facts.bridges = vec![bridge(BridgeRead::OptOut, None)];
        probe.facts.opt_out_unknown = vec!["typo".to_owned()];
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(ok && report["bridges"][0]["status"] == "opt_out");
        assert_eq!(report["opt_out_unknown"], json!(["typo"]));
        probe.facts.bridges = Vec::new();
        probe.facts.discovery = vec![BridgeDiscoveryFact {
            code: "conflict".to_owned(),
            scope: "conflict".to_owned(),
            bridge_id: Some("0123456789abcdef".to_owned()),
        }];
        let (_, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok && notifier.sent.is_empty(), "scope damage pages nobody");
        probe.facts.discovery[0].code = "gone".to_owned();
        probe.settings.config_error = true;
        let (_, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok, "config error fails loud");
    }

    #[test]
    fn ack_reason_change_held_copy_and_hidden_episode() {
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(vec![request(300.0, false, "other")])),
            Some(running("target")),
        )]);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert_eq!(notifier.sent.len(), 1);
        if let BridgeRead::State(fact) = &mut probe.facts.bridges[0].read {
            fact.acked_at_millis = Some(((NOW + 10.0) * 1000.0) as u64);
        }
        let (report, ok) = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 400.0,
            &options(),
        );
        assert!(!ok && report["bridges"][0]["acked"] == true);
        assert_eq!(notifier.sent.len(), 1, "ack silences speech, not truth");
        if let BridgeRead::State(fact) = &mut probe.facts.bridges[0].read {
            fact.requests[0].code = "foreign-draft".to_owned();
        }
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 400.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 2, "a reason change spends the stamp");
        assert_ne!(
            notifier.sent[0].2, notifier.sent[1].2,
            "a restarted step never reuses the cancelled or delivered id before it"
        );
        notifier.inflight = true;
        let (report, _) = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 800.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 2, "a typed copy holds the repeat back");
        assert_eq!(
            report["bridges"][0]["warnings"],
            json!(["notice_held_back"])
        );
        // Hidden by crowding stands; clean removal ends it.
        notifier.inflight = false;
        probe.facts.bridges = Vec::new();
        probe.facts.discovery = vec![BridgeDiscoveryFact {
            code: "crowded_bridges".to_owned(),
            scope: "own".to_owned(),
            bridge_id: None,
        }];
        let before = notifier.withdrawn.len();
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 900.0,
            &options(),
        );
        assert_eq!(notifier.withdrawn.len(), before);
        probe.facts.discovery = Vec::new();
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 900.0,
            &options(),
        );
        assert_eq!(notifier.withdrawn.len(), before + 1);
    }

    #[test]
    fn budget_order_check_only_and_episode_file() {
        assert_eq!(
            read_order(
                vec!["a".into(), "b".into(), "c".into(), "d".into()],
                &["c".to_owned()],
                Some("a")
            ),
            ["c", "b", "d", "a"]
        );
        let mut calls = 0;
        let mut elapsed = || {
            calls += 1;
            if calls > 1 {
                Duration::from_secs(30)
            } else {
                Duration::ZERO
            }
        };
        let mut read = |_: &i32| BridgeRead::Deferred;
        let reads = budgeted(
            vec![1, 2, 3],
            Duration::from_secs(20),
            &mut elapsed,
            &mut read,
        );
        assert!(matches!(reads[0].1, BridgeRead::Deferred));
        assert!(matches!(reads[2].1, BridgeRead::Unchecked));

        let dir = std::env::temp_dir().join(format!(
            "agentctl-bridge-alerts-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        let mut options = options();
        options.state_dir = Some(dir.clone());
        options.check_only = true;
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(Vec::new())),
            None,
        )]);
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, _) = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert_eq!(report["bridges"][0]["due"], true);
        assert!(!dir.join(STATE_FILE).exists(), "check-only writes nothing");
        options.check_only = false;
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert!(dir.join(STATE_FILE).exists());
        // A restart reads the episode and does not spam.
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW + 60.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        // Corrupt state: rows, no notice, never overwritten.
        fs::write(dir.join(STATE_FILE), "{bad").expect("corrupt");
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert!(!ok && report["state"] == "unreadable");
        assert_eq!(notifier.sent.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.join(STATE_FILE)).expect("read"),
            "{bad"
        );
        // Unknown keys survive, top and per episode; a newer schema
        // is unreadable.
        let saved: BridgeSaved = serde_json::from_value(json!({
            "schema": EPISODE_SCHEMA, "future": 1,
            "episodes": {"x": {"kind": "target_missing", "since": 1.0,
                               "next_at": 2.0, "later": true}}
        }))
        .expect("saved");
        let value = serde_json::to_value(&saved).expect("value");
        assert_eq!(value["future"], 1);
        assert_eq!(value["episodes"]["x"]["later"], true);
        fs::write(
            dir.join(STATE_FILE),
            json!({"schema": "agentctl-bridge-alerts/v2"}).to_string(),
        )
        .expect("newer");
        assert_eq!(load_saved(Some(&dir.join(STATE_FILE))).1, "unreadable");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_unchecked_and_alias_route() {
        let mut probe = fake_probe(vec![
            bridge(BridgeRead::Deferred, None),
            bridge(BridgeRead::Unchecked, None),
        ]);
        probe.facts.bridges[1].bridge_id = "fedcba9876543210".to_owned();
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok && notifier.sent.is_empty());
        assert_eq!(report["bridges"][0]["code"], "lock_busy");
        assert_eq!(report["bridges"][1]["code"], "budget");
        assert_eq!(report["bridges"][0]["kind"], Value::Null);
        // A live alias target stands under its current name, and a
        // candidate alias sends to the current name.
        let mut probe = fake_probe(vec![bridge(
            BridgeRead::State(state_fact(vec![request(300.0, false, "other")])),
            Some(running("renamed-target")),
        )]);
        probe.facts.records.insert(
            "coordinator".to_owned(),
            Some(running("renamed-coordinator")),
        );
        probe.facts.roster = vec![live("renamed-coordinator")];
        let mut state = WatchState::default();
        let (report, _) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert_eq!(report["bridges"][0]["target_current"], "renamed-target");
        assert_eq!(notifier.sent[0].0, "renamed-coordinator");
    }

    #[test]
    fn cloud_and_gone_recipients_never_silence_a_reminder() {
        // Production refuses a cloud withdrawal, because the copy
        // was journaled, and a deleted name because it cannot be
        // loaded. Neither refusal may be waited on: the first
        // notice to either must still get its reminder.
        let refusing = |name: &str| FakeNotifier {
            fail_withdrawals: BTreeSet::from([name.to_owned()]),
            ..FakeNotifier::default()
        };
        let missing = || {
            fake_probe(vec![bridge(
                BridgeRead::State(state_fact(Vec::new())),
                None,
            )])
        };
        let mut probe = missing();
        probe.facts.records.insert(
            "coordinator".to_owned(),
            Some(record("coordinator", "running", "agentcloud", "agentcloud")),
        );
        probe.facts.roster = vec![roster_row("coordinator", "agentcloud", "idle")];
        let mut notifier = refusing("coordinator");
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            !notifier.sent[0].1.contains("replaces this one"),
            "a journaled copy promises no replacement: {}",
            notifier.sent[0].1
        );
        let (report, _) = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 300.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 2, "the cloud reminder speaks");
        assert_eq!(report["bridges"][0]["route"]["to"], "coordinator");
        assert!(notifier.withdrawn.is_empty(), "cloud is never withdrawn");
        probe.facts.bridges[0].target_record = Some(running("target"));
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 360.0,
            &options(),
        );
        assert!(
            notifier.withdrawn.is_empty(),
            "recovery withdraws no cloud copy"
        );

        // An episode carrying a cloud id, as one written before
        // cloud ids were dropped does, is not waited on either.
        let mut probe = missing();
        let mut notifier = refusing("coordinator");
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        probe.facts.records.insert(
            "coordinator".to_owned(),
            Some(record("coordinator", "running", "agentcloud", "agentcloud")),
        );
        probe.facts.roster = vec![roster_row("coordinator", "agentcloud", "working")];
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 300.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 2);
        assert!(notifier.withdrawn.is_empty());

        // Deleted since the notice, and no route names it any
        // more: the recipient still rides the snapshot ask, the
        // fallback is told, and nothing is withdrawn from a name
        // that cannot be loaded.
        let mut options = options();
        options.notice_fallback = vec!["fallback".to_owned()];
        let mut probe = missing();
        probe
            .facts
            .records
            .insert("fallback".to_owned(), Some(running("fallback")));
        probe.facts.roster.push(live("fallback"));
        let mut notifier = refusing("coordinator");
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert_eq!(notifier.sent[0].0, "coordinator");
        options.coordinator = "fallback".to_owned();
        options.notice_fallback = Vec::new();
        probe.facts.records.insert("coordinator".to_owned(), None);
        probe.facts.gone.insert("coordinator".to_owned());
        probe.facts.roster = vec![live("fallback")];
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW + 300.0, &options);
        assert_eq!(
            probe.asked.last().expect("asked"),
            &vec!["fallback".to_owned(), "coordinator".to_owned()]
        );
        assert_eq!(notifier.sent.len(), 2);
        assert_eq!(notifier.sent[1].0, "fallback");
        assert!(
            notifier.withdrawn.is_empty(),
            "a gone recipient has no queue"
        );
    }

    #[test]
    fn an_unknown_queue_holds_and_a_requeue_withdraws_its_own_id() {
        let missing = || {
            fake_probe(vec![bridge(
                BridgeRead::State(state_fact(Vec::new())),
                None,
            )])
        };
        // A queue-owning recipient whose queue cannot be judged is
        // the one refusal that holds a reminder back.
        let mut probe = missing();
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        notifier.fail_withdrawals.insert("coordinator".to_owned());
        let (report, _) = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 300.0,
            &options(),
        );
        assert_eq!(notifier.sent.len(), 1);
        assert_eq!(
            report["bridges"][0]["warnings"],
            json!(["notice_held_back"])
        );
        assert!(!report.to_string().contains("/private/path"));

        // A copy requeued past a failed one is withdrawn under its
        // `-r1` id, and an arbitrary entry name rides escaped.
        let mut probe = missing();
        probe.facts.bridges[0].bridge = "bad\n\u{1b}[31m`name`".to_owned();
        let mut notifier = FakeNotifier {
            requeued: true,
            ..FakeNotifier::default()
        };
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        let text = &notifier.sent[0].1;
        assert!(!text.contains('\n') && !text.contains('\u{1b}'), "{text}");
        assert!(text.contains("\\n"), "{text}");
        let first = notifier.sent[0].2.clone();
        let _ = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            NOW + 300.0,
            &options(),
        );
        assert_eq!(notifier.withdrawn, [format!("{first}-r1")]);
        assert_eq!(notifier.sent.len(), 2);

        // Route names dedup in order, not only where they touch.
        let mut options = options();
        options.notice_fallback = vec!["fallback".to_owned(), "coordinator".to_owned()];
        options.health_monitor = Some("fallback".to_owned());
        let mut probe = missing();
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
        assert_eq!(
            probe.asked.last().expect("asked"),
            &vec!["coordinator".to_owned(), "fallback".to_owned()]
        );
    }

    #[test]
    fn a_stopped_headless_agent_is_never_the_route() {
        // A running record is not proof: its wrapper may answer
        // `stopped`, or a word this build does not know, with no
        // probe error beside it. Each kind's live words are its
        // producer's, and everything else falls through.
        let headless = crate::headless::ADAPTER;
        let routed = |adapter: &str, harness: &str, status: &str, probe_error: bool| {
            let mut options = options();
            options.notice_fallback = vec!["fallback".to_owned()];
            let mut probe = fake_probe(vec![bridge(
                BridgeRead::State(state_fact(Vec::new())),
                None,
            )]);
            probe.facts.records.insert(
                "coordinator".to_owned(),
                Some(record("coordinator", "running", adapter, harness)),
            );
            probe
                .facts
                .records
                .insert("fallback".to_owned(), Some(running("fallback")));
            let mut row = roster_row("coordinator", adapter, status);
            row.probe_error = probe_error;
            probe.facts.roster = vec![row, live("fallback")];
            let mut notifier = FakeNotifier::default();
            let mut state = WatchState::default();
            let _ = pass(&mut probe, &mut notifier, &mut state, NOW, &options);
            assert_eq!(notifier.sent.len(), 1, "{adapter} {status}");
            notifier.sent[0].0.clone()
        };
        for (adapter, harness, status, probe_error) in [
            (headless, "codex", "stopped", false),
            (headless, "codex", "unknown", false),
            (headless, "codex", "dead", false),
            (headless, "codex", "unreachable", false),
            (headless, "codex", "turning-over", false),
            (headless, "codex", "taken-over", false),
            (headless, "codex", "idle", true),
            ("agentcloud", "agentcloud", "unknown", true),
            ("agentcloud", "agentcloud", "provisioning", false),
            ("herdr", "codex", "unknown", true),
            ("herdr", "codex", "dead", false),
            ("future-adapter", "codex", "idle", false),
            ("future-adapter", "unknown", "unknown", false),
        ] {
            assert_eq!(
                routed(adapter, harness, status, probe_error),
                "fallback",
                "{adapter} {status} is unproved"
            );
        }
        for (adapter, harness, status) in [
            (headless, "codex", "idle"),
            (headless, "codex", "working"),
            (headless, "codex", "starting"),
            ("agentcloud", "agentcloud", "waiting"),
            ("herdr", "codex", "unknown"),
            ("herdr", "codex", "staged"),
            ("herdr", "codex", "done"),
            ("herdr", "muse", "waiting: hooks trust"),
            ("herdr", "unknown", "unknown"),
        ] {
            assert_eq!(
                routed(adapter, harness, status, false),
                "coordinator",
                "{adapter} {status} is proved"
            );
        }
    }

    #[test]
    fn production_discovery_and_facts_reach_a_notice() {
        // No faked facts: a registry on disk, its `bridges/` entry
        // discovered with no per-user index, the narrow state read,
        // one snapshot, then the notice. Only the roster row is the
        // one a pass would have kept, and the sink records.
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!(
            "agentctl-bridge-alerts-production-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        let registry = root.join("registry");
        let agent = registry.join("agents/coordinator");
        fs::create_dir_all(&agent).expect("registry");
        for dir in [&root, &registry, &registry.join("agents"), &agent] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("private");
        }
        let record_path = agent.join("agent.json");
        fs::write(
            &record_path,
            json!({"schema": 1, "name": "coordinator", "token": "t-coord",
                   "harness": "claude", "cwd": "/tmp", "created_at": 0,
                   "lifecycle": "running", "arguments": []})
            .to_string(),
        )
        .expect("record");
        fs::set_permissions(&record_path, fs::Permissions::from_mode(0o600)).expect("private");
        let mut config = crate::chat_runtime::tests::config();
        config.agent_name = "target".to_owned();
        crate::chat_runtime::BridgeState::initialize(&registry.join("bridges/main"), config)
            .expect("bridge");
        let client =
            crate::client::HerdrClient::with_executable("direct", Path::new("/missing/herdr"))
                .expect("client");
        let mut managed = ManagedProbe::new(&client, &client, &registry, "coordinator");
        managed.bridge_roster = vec![live("coordinator")];
        let settings = managed_settings(&managed);
        let ask = |names: &[String]| {
            managed_facts_from(
                &managed,
                &BridgeAlertRequest {
                    settings: &settings,
                    cursor: None,
                    deferred: &[],
                    budget: Duration::from_secs(20),
                    now: NOW,
                    candidates: names,
                },
                crate::chat_lookup::discovery_for_registry_with_index(&registry, None),
                Instant::now(),
            )
        };
        let facts = ask(&["coordinator".to_owned(), "ghost".to_owned()]);
        assert!(!facts.index_on);
        assert_eq!(facts.registry_status, "ok");
        assert_eq!(facts.bridges.len(), 1, "{facts:?}");
        assert_eq!(facts.bridges[0].bridge, "main");
        assert_eq!(facts.bridges[0].source, "registry");
        assert!(facts.bridges[0].target_record.is_none());
        assert!(facts.gone.contains("ghost"));
        let mut probe = fake_probe(Vec::new());
        probe.settings = settings.clone();
        probe.facts = facts;
        let mut notifier = FakeNotifier::default();
        let mut state = WatchState::default();
        let (report, ok) = pass(&mut probe, &mut notifier, &mut state, NOW, &options());
        assert!(!ok);
        assert_eq!(report["bridges"][0]["kind"], "target_missing");
        assert_eq!(report["bridges"][0]["route"]["to"], "coordinator");
        assert_eq!(notifier.sent.len(), 1);
        assert!(notifier.sent[0].1.contains("chat repoint"));
        // A partial registry still proves an unregistered name
        // gone, and never its unreadable registered record.
        let broken = registry.join("agents/broken");
        fs::create_dir_all(&broken).expect("broken");
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).expect("private");
        fs::write(broken.join("agent.json"), "{bad").expect("bad record");
        fs::set_permissions(broken.join("agent.json"), fs::Permissions::from_mode(0o600))
            .expect("private");
        let facts = ask(&[
            "coordinator".to_owned(),
            "ghost".to_owned(),
            "broken".to_owned(),
        ]);
        assert_eq!(facts.registry_status, "partial");
        assert!(facts.gone.contains("ghost"));
        assert!(!facts.gone.contains("broken"));
        let _ = fs::remove_dir_all(&root);
    }
}
