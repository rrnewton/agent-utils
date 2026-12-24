//! Whether a restored team really came back: the VERIFY health checks a
//! restore must pass before anyone calls it done.
//!
//! `agentctl team verify` runs these checks standalone, read-only apart from
//! dismissing a dialog the allowlist names (check `pane-at-prompt`), and the
//! team driver runs the same [`verify_team`] as its VERIFY state. Every row
//! names the agent or unit, the evidence, and the fix, because a row is what
//! a HANDOFF checklist quotes to the team lead. A check with no evidence
//! fails; a check that cannot apply is `skipped` and says why.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::agent::{AgentError, QueueMessageState};
use crate::harness_tui::State as TuiState;
use crate::restore::{
    derived_lifecycle, registered_names, team_driver_dir, CommandOutcome, Host, RestoreConfig,
    RestoreEpoch,
};
use crate::subagents::{ManagedAgents, ManagedApi};

/// Schema of a verify report.
pub const VERIFY_SCHEMA: &str = "agentctl-team-verify/v1";
/// Default coordinator-ack deadline; the driver's HANDOFF timeout shares it.
pub const DEFAULT_ACK_TIMEOUT_SECONDS: u64 = 1800;
/// Watch health older than this, or from another boot, proves nothing.
const WATCH_FRESH_SECONDS: f64 = 900.0;
/// The first allowlisted benign dialog: revived panes sat behind it on
/// 2026-11-12 with owner messages queued behind them.
pub use crate::harness_tui::TEACH_AUTO_MODE_DIALOG;
/// Screen rows read per pane for `pane-at-prompt`.
const PANE_LINES: usize = 60;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// How a verify runs.
#[derive(Clone, Debug)]
pub struct VerifyOptions {
    /// Agentctl state root holding `watch/health.json` and `team-drivers/`;
    /// `None` derives the XDG state home, as watch does.
    pub state_dir: Option<PathBuf>,
    /// Age past which an unprocessed outage notice fails `coordinator-ack`.
    pub ack_timeout_seconds: u64,
    /// Dismiss an allowlisted dialog instead of only reporting it.
    pub dismiss_allowlisted: bool,
    /// The guarded Herdr socket the `tab-hygiene` check reads tab
    /// order through (#2878); `None` leaves tab order unproven.
    pub tab_socket: Option<PathBuf>,
}
impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            state_dir: None,
            ack_timeout_seconds: DEFAULT_ACK_TIMEOUT_SECONDS,
            dismiss_allowlisted: true,
            tab_socket: None,
        }
    }
}

/// One check row, the unit HANDOFF quotes.
fn row(
    name: &str,
    status: &str,
    subject: Option<&str>,
    evidence: String,
    fix: Option<String>,
) -> Value {
    json!({
        "name": name,
        "status": status,
        "subject": subject,
        "evidence": one_line(&evidence),
        "fix": fix.map(|text| one_line(&text)),
    })
}

fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > 300 {
        format!("{}...", joined.chars().take(300).collect::<String>())
    } else if joined.is_empty() {
        "no evidence recorded".to_owned()
    } else {
        joined
    }
}

/// The desired pool, derived exactly as restore derives it: the coordinator
/// always, then the pinned list when one is configured, else every record
/// that was running at shutdown. Undecidable records return as rows.
pub(crate) struct DesiredSet {
    pub(crate) names: Vec<String>,
    pub(crate) excluded: Vec<String>,
    pub(crate) undecidable: Vec<Value>,
}

/// One coherent probe pass shared by verify and the manifest, so both
/// describe the same instant and no agent or unit is probed twice.
pub(crate) struct TeamProbeSnapshot {
    pub epoch: RestoreEpoch,
    pub now: f64,
    pub desired: DesiredSet,
    pub statuses: Vec<(String, std::result::Result<Value, String>)>,
    pub pins: std::result::Result<Pins, String>,
    pub unit_outcomes: Vec<(String, CommandOutcome)>,
    pub boot_report: Option<Value>,
    /// The `tabs check` verdict of the same probe pass (#2878): the
    /// `tab-hygiene` row delegates to it, so verify and `tabs check`
    /// cannot disagree.
    pub tabs_check: crate::tab_gardening::CheckReport,
}

pub(crate) fn desired_set(registry: &Path, config: &RestoreConfig) -> Result<DesiredSet> {
    let registered = registered_names(registry)?;
    let mut names: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut undecidable: Vec<Value> = Vec::new();
    if let Some(coordinator) = config.coordinator.as_deref() {
        names.push(coordinator.to_owned());
    }
    for name in &registered {
        if config.coordinator.as_deref() == Some(name.as_str()) {
            continue;
        }
        if config.exclude.contains(name) {
            excluded.push(name.clone());
            continue;
        }
        if let Some(pinned) = config.agents.as_ref() {
            if pinned.contains(name) {
                names.push(name.clone());
            } else {
                excluded.push(name.clone());
            }
            continue;
        }
        match derived_lifecycle(registry, name) {
            Ok(lifecycle) if lifecycle == "running" || lifecycle == "launch_failed" => {
                names.push(name.clone());
            }
            Ok(_) => excluded.push(name.clone()),
            Err(evidence) => undecidable.push(row(
                "desired-live",
                "fail",
                Some(name),
                format!("cannot derive desired state for {name}: {evidence}"),
                Some(format!(
                    "inspect the record of {name}, then restore or exclude it"
                )),
            )),
        }
    }
    Ok(DesiredSet {
        names,
        excluded,
        undecidable,
    })
}

/// `desired-live` rows from per-agent status results (pure, so fixtures need
/// no live client). Live means the probe answered and the record is still
/// running; a blocked prompt is live here and fails `pane-at-prompt` instead.
pub(crate) fn desired_live_rows(
    desired: &[String],
    statuses: &[(String, std::result::Result<Value, String>)],
) -> Vec<Value> {
    desired
        .iter()
        .map(|name| {
            let status = statuses
                .iter()
                .find(|(known, _)| known == name)
                .map(|(_, found)| found);
            match status {
                None => row(
                    "desired-live",
                    "fail",
                    Some(name),
                    format!("{name} is desired but has no status (not registered?)"),
                    Some(format!("restore {name} or remove it from the desired set")),
                ),
                Some(Err(error)) => row(
                    "desired-live",
                    "fail",
                    Some(name),
                    format!("status of {name} unreadable: {error}"),
                    Some(format!(
                        "read `agentctl status {name}` and fix what it names"
                    )),
                ),
                Some(Ok(value)) => {
                    if let Some(drift) = value.get("profile_drift").filter(|found| !found.is_null())
                    {
                        return row(
                            "desired-live",
                            "fail",
                            Some(name),
                            format!("{name} runs with profile drift: {drift}"),
                            Some(format!(
                                "restart {name} from its recorded profile at a safe point"
                            )),
                        );
                    }
                    let probe_error = value["probe_error"].as_str().unwrap_or_default();
                    let lifecycle = value["lifecycle"].as_str().unwrap_or("unknown");
                    let agent_status = value["agent_status"].as_str().unwrap_or("unknown");
                    // Cloud rows carry no Herdr status vocabulary: the probe
                    // and the lifecycle are their whole liveness evidence.
                    let cloud = value["adapter"].as_str() == Some("agentcloud");
                    if !probe_error.is_empty()
                        || lifecycle != "running"
                        || (!cloud
                            && matches!(agent_status, "unknown" | "dead" | "missing" | "stopped"))
                    {
                        let detail = if probe_error.is_empty() {
                            format!("lifecycle {lifecycle}, status {agent_status}")
                        } else {
                            probe_error.to_owned()
                        };
                        row(
                            "desired-live",
                            "fail",
                            Some(name),
                            format!("{name} is not live: {detail}"),
                            Some(format!("revive {name} (`agentctl revive {name}`)")),
                        )
                    } else {
                        let profile = value["profile"].as_str().unwrap_or("its recorded profile");
                        // Names only, as status prints them: the recorded
                        // launch environment revive now replays.
                        let env_keys = value["launch_env_keys"]
                            .as_array()
                            .map(Vec::len)
                            .unwrap_or_default();
                        let env_note = if env_keys > 0 {
                            format!(", {env_keys} launch env key(s) recorded")
                        } else {
                            String::new()
                        };
                        row(
                            "desired-live",
                            "pass",
                            Some(name),
                            format!(
                                "{name} live ({}) as {profile}, no profile drift{env_note}",
                                if cloud {
                                    "agentcloud session"
                                } else {
                                    agent_status
                                }
                            ),
                            None,
                        )
                    }
                }
            }
        })
        .collect()
}

/// Turnover pins for one registry, read exactly as turnover reads them:
/// trimmed contents are the reason, an empty pin names no reason.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Pins {
    registry: Option<String>,
    units: std::collections::BTreeMap<String, String>,
    global: Option<String>,
}
impl Pins {
    /// The hold reason for one unit: its own pin, else the registry pin.
    pub(crate) fn reason_for(&self, unit: &str) -> Option<&str> {
        self.units
            .get(unit)
            .map(String::as_str)
            .or(self.registry.as_deref())
    }
}

fn pin_reason(path: &Path) -> std::result::Result<Option<String>, String> {
    // Refuse, on the terms an empty or unreadable pin already had
    // (#3437 review): a pipe can't hang the verify behind a kick,
    // and a dangling link isn't an absent pin, since calling it
    // absent would unhold a unit somebody pinned. Only true
    // absence answers `None`.
    let bytes = match crate::subagents::read_regular_file(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return crate::services::prune::absent_pin(path),
        Err(error) => return Err(format!("cannot read pin {}: {error}", path.display())),
    };
    let reason = String::from_utf8_lossy(&bytes).trim().to_owned();
    if reason.is_empty() {
        return Err(format!(
            "pin {} names no reason; write why it is pinned or remove it",
            path.display()
        ));
    }
    Ok(Some(reason))
}

fn registry_pin_path(registry: &Path) -> PathBuf {
    registry.join("turnover.pin")
}

fn unit_pin_path(registry: &Path, unit: &str) -> PathBuf {
    registry.join("turnover-pins").join(format!("{unit}.pin"))
}

/// One turnover pin: the file that holds it and its trimmed reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pin {
    pub(crate) path: PathBuf,
    pub(crate) reason: String,
}

/// The fresh pin for one unit (#1422 watch-unit-repair-honours-pins):
/// `REGISTRY/turnover.pin` or `REGISTRY/turnover-pins/<unit>.pin`, the
/// per-unit pin winning. Both files are read, so an empty or unreadable
/// one is an error whichever would have won; another unit's pin is
/// never read, and neither is the services `global.pin`, which pins
/// only the global binary. Callers name a plain unit name (the watch
/// config and `Triggers` both pass `unit_name`), so the per-unit path
/// cannot traverse.
pub(crate) fn pin_for(registry: &Path, unit: &str) -> std::result::Result<Option<Pin>, String> {
    let registry_path = registry_pin_path(registry);
    let registry_reason = pin_reason(&registry_path)?;
    let unit_path = unit_pin_path(registry, unit);
    let unit_reason = pin_reason(&unit_path)?;
    Ok(match unit_reason {
        Some(reason) => Some(Pin {
            path: unit_path,
            reason,
        }),
        None => registry_reason.map(|reason| Pin {
            path: registry_path,
            reason,
        }),
    })
}

/// Every pin verify honours: registry, per-unit for `units`, and the global
/// binary pin under the services root (`<state root>/services` by default).
pub(crate) fn read_pins(
    registry: &Path,
    units: &[String],
    state_dir: Option<&Path>,
) -> std::result::Result<Pins, String> {
    let mut pins = Pins {
        registry: pin_reason(&registry_pin_path(registry))?,
        ..Pins::default()
    };
    for unit in units {
        if let Some(reason) = pin_reason(&unit_pin_path(registry, unit))? {
            pins.units.insert(unit.clone(), reason);
        }
    }
    let services_root = match state_dir {
        Some(root) => Some(root.join("services")),
        None => crate::restore::default_report_dir()
            .and_then(|dir| dir.parent().map(|parent| parent.join("services"))),
    };
    if let Some(root) = services_root {
        pins.global = pin_reason(&root.join("global.pin"))?;
    }
    Ok(pins)
}

/// One `units-bridges` row from a `systemctl is-active` outcome (pure). A
/// pinned unit is deliberately held, never unhealthy.
pub(crate) fn unit_row(unit: &str, outcome: &CommandOutcome, pin: Option<&str>) -> Value {
    let printed = outcome.stdout.trim();
    if outcome.status == Some(0) && printed == "active" {
        let evidence = match pin {
            Some(reason) => format!("{unit} active; pinned: {reason}"),
            None => format!("{unit} active"),
        };
        row("units-bridges", "pass", Some(unit), evidence, None)
    } else if let Some(reason) = pin {
        row(
            "units-bridges",
            "held",
            Some(unit),
            format!("held (pin: {reason})"),
            None,
        )
    } else {
        let detail = if !printed.is_empty() {
            printed.to_owned()
        } else if !outcome.stderr.trim().is_empty() {
            outcome.stderr.trim().to_owned()
        } else {
            format!("is-active exited {:?}", outcome.status)
        };
        row(
            "units-bridges",
            "fail",
            Some(unit),
            format!("{unit} not active: {detail}"),
            Some(format!(
                "reset and start it (systemctl --user reset-failed {unit}; systemctl --user start {unit})"
            )),
        )
    }
}

/// What a pane screen means for `pane-at-prompt` before any dismiss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaneVerdict {
    Pass(String),
    Dismiss(String),
    Fail(String),
    Skipped(String),
}

/// Why `pane-at-prompt` does not apply, by record backend first: a cloud
/// agent's viewer pane shows agentterm, not a harness prompt, so backend
/// wins over pane presence. `None` means read and judge the pane.
pub(crate) fn pane_skip_reason(
    name: &str,
    cloud: bool,
    headless: bool,
    has_pane: bool,
) -> Option<String> {
    if cloud {
        Some(format!(
            "{name} is an agentcloud agent: no Herdr pane prompt to judge"
        ))
    } else if headless {
        Some(format!("{name} is headless: no pane prompt to judge"))
    } else if !has_pane {
        Some(format!("{name} has no interactive pane to read"))
    } else {
        None
    }
}

/// One `pane-at-prompt` row from a verdict that needed no dismiss.
fn pane_row(name: &str, verdict: &PaneVerdict) -> Value {
    match verdict {
        PaneVerdict::Pass(evidence) => {
            row("pane-at-prompt", "pass", Some(name), evidence.clone(), None)
        }
        PaneVerdict::Skipped(evidence) => row(
            "pane-at-prompt",
            "skipped",
            Some(name),
            evidence.clone(),
            None,
        ),
        PaneVerdict::Fail(evidence) | PaneVerdict::Dismiss(evidence) => row(
            "pane-at-prompt",
            "fail",
            Some(name),
            format!("{name}: {evidence}"),
            Some(format!(
                "look at {name} (`agentctl read {name}`) and answer or clear what blocks it"
            )),
        ),
    }
}

/// The row after a dismiss attempt, judged by the re-read's own
/// classification (#3012): the heading may stay quoted in the
/// transcript above an idle or working composer, which passes; only
/// the strictly classified dialog again is still up.
fn after_dismiss_row(name: &str, evidence: &str, verdict: &PaneVerdict) -> Value {
    match verdict {
        PaneVerdict::Dismiss(_) => row(
            "pane-at-prompt",
            "fail",
            Some(name),
            format!("{name}: {evidence}; still up after a dismiss attempt"),
            Some(format!("clear the dialog in {name} by hand")),
        ),
        _ => pane_row(name, verdict),
    }
}

/// The `watcher-dead-agents` row from watch health (pure): fresh, this
/// boot, and itself ok. Dead desired agents are `desired-live` rows; this
/// row proves the watcher that would notice them is running at all.
pub(crate) fn watcher_row(health: Option<&Value>, boot_id: &str, now: f64, path: &Path) -> Value {
    let Some(health) = health else {
        return row(
            "watcher-dead-agents",
            "fail",
            None,
            format!("no readable watch health at {}", path.display()),
            Some("start the watcher (`agentctl watch`) or its unit".to_owned()),
        );
    };
    if health["boot_id"].as_str() != Some(boot_id) {
        return row(
            "watcher-dead-agents",
            "fail",
            None,
            format!(
                "watch health belongs to boot {:?}, not this boot",
                health["boot_id"]
            ),
            Some("restart the watcher for this boot".to_owned()),
        );
    }
    let checked = health["checked_at"].as_f64().unwrap_or_default();
    if now - checked > WATCH_FRESH_SECONDS {
        return row(
            "watcher-dead-agents",
            "fail",
            None,
            format!("watch health is {:.0}s old", (now - checked).max(0.0)),
            Some("restart the watcher; its last pass is stale".to_owned()),
        );
    }
    if health["ok"] != json!(true) {
        return row(
            "watcher-dead-agents",
            "fail",
            None,
            "watcher runs but reports not ok; see its findings".to_owned(),
            Some(format!("read {}", path.display())),
        );
    }
    row(
        "watcher-dead-agents",
        "pass",
        None,
        "watcher fresh this boot and ok".to_owned(),
        None,
    )
}

/// The `coordinator-ack` row for one coordinator (pure). `Processed` is the
/// strongest receipt the queue gives (delivery confirmed); there is no read
/// receipt, and the row says so instead of claiming one.
pub(crate) fn ack_row(
    name: &str,
    state: Option<QueueMessageState>,
    notice_age_seconds: Option<f64>,
    ack_timeout_seconds: u64,
) -> Value {
    match state {
        None => row(
            "coordinator-ack",
            "skipped",
            Some(name),
            format!("no restore notice for {name} this epoch"),
            None,
        ),
        Some(QueueMessageState::Processed) => row(
            "coordinator-ack",
            "pass",
            Some(name),
            format!("{name} outage notice delivery confirmed (queue processed)"),
            None,
        ),
        Some(state) => {
            let age = notice_age_seconds.map_or_else(
                || "age unknown".to_owned(),
                |seconds| format!("{seconds:.0}s old, deadline {ack_timeout_seconds}s"),
            );
            row(
                "coordinator-ack",
                "fail",
                Some(name),
                format!("{name} outage notice {state:?}, {age}"),
                Some(format!(
                    "check {name} can read its queue (`agentctl drain {name}`)"
                )),
            )
        }
    }
}

/// `.stranded-notices`: the registry's `.stranded-notices/` collection
/// holds one coalesced notice per coordinator archived while it was
/// itself the designated coordinator (#2028). Any file there is an
/// undelivered-item raise a human has not cleared, so it fails until
/// the items are re-sent and the notice removed.
pub(crate) fn stranded_notices_row(registry: &Path) -> Value {
    let dir = registry.join(".stranded-notices");
    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json") {
                names.push(name);
            }
        }
    }
    names.sort();
    if names.is_empty() {
        row(
            ".stranded-notices",
            "pass",
            None,
            "no stranded coordinator notices".to_owned(),
            None,
        )
    } else {
        row(
            ".stranded-notices",
            "fail",
            None,
            format!(
                "{} stranded notice(s) in .stranded-notices/ ({}); their items were set aside undelivered",
                names.len(),
                names.join(", ")
            ),
            Some("read each notice, re-send its items, then remove the notice file".to_owned()),
        )
    }
}

/// `queued-not-archived` from the fields revive itself records: status
/// carries `queued_archived_undelivered` per agent (cancelled plus
/// revive-quarantined failed items), and this boot's restore report rows
/// carry per-agent `queued_delivered`/`queued_archived`/
/// `queued_uncertain`/`queued_pending` counts. Status is primary (it
/// survives later restarts); the report catches agents whose queues were
/// since cleaned. Pure over collected statuses and the parsed report.
pub(crate) fn queued_rows(
    desired: &[String],
    statuses: &[(String, std::result::Result<Value, String>)],
    report: Option<&Value>,
) -> Vec<Value> {
    let mut fails: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut failed_agents: Vec<&str> = Vec::new();
    let mut sourced = false;
    for name in desired {
        let status = statuses
            .iter()
            .find(|(known, _)| known == name)
            .and_then(|(_, found)| found.as_ref().ok());
        match status.and_then(|value| value["queued_archived_undelivered"].as_u64()) {
            Some(0) => sourced = true,
            Some(count) => {
                sourced = true;
                failed_agents.push(name);
                fails.push(row(
                    "queued-not-archived",
                    "fail",
                    Some(name),
                    format!(
                        "{name}: {count} queued item(s) archived undelivered by revive (status queued_archived_undelivered)"
                    ),
                    Some(format!(
                        "recover them from the queue of {name} (cancelled/ and failed/) and send again"
                    )),
                ));
            }
            None => skipped.push(row(
                "queued-not-archived",
                "skipped",
                Some(name),
                format!("{name} status carries no queued_archived_undelivered"),
                None,
            )),
        }
    }
    let mut delivered = 0_u64;
    if let Some(report) = report {
        sourced = true;
        let mut report_rows: Vec<&Value> = report["agents"]
            .as_array()
            .map(|rows| rows.iter().collect())
            .unwrap_or_default();
        if report["coordinator"].is_object() {
            report_rows.push(&report["coordinator"]);
        }
        for found in report_rows {
            let Some(name) = found["name"].as_str() else {
                continue;
            };
            if !desired.iter().any(|wanted| wanted == name) {
                continue;
            }
            delivered += found["queued_delivered"].as_u64().unwrap_or_default();
            let archived = found["queued_archived"].as_u64().unwrap_or_default();
            let uncertain = found["queued_uncertain"].as_u64().unwrap_or_default();
            if (archived > 0 || uncertain > 0) && !failed_agents.contains(&name) {
                fails.push(row(
                    "queued-not-archived",
                    "fail",
                    Some(name),
                    format!(
                        "{name}: restore report counts {archived} queued archived, {uncertain} uncertain ({} delivered, {} pending)",
                        found["queued_delivered"].as_u64().unwrap_or_default(),
                        found["queued_pending"].as_u64().unwrap_or_default()
                    ),
                    Some(format!(
                        "recover them from the queue of {name} (cancelled/ and failed/) and send again"
                    )),
                ));
            }
        }
    }
    if !fails.is_empty() {
        fails.extend(skipped);
        return fails;
    }
    if !sourced {
        return vec![row(
            "queued-not-archived",
            "fail",
            None,
            "no queued evidence: no status counts and no restore report this boot".to_owned(),
            Some("read `agentctl status NAME` for queued_archived_undelivered".to_owned()),
        )];
    }
    let mut rows = vec![row(
        "queued-not-archived",
        "pass",
        None,
        if delivered > 0 {
            format!("no queued items archived undelivered; restore report delivered {delivered}")
        } else {
            "no queued items archived undelivered".to_owned()
        },
        None,
    )];
    rows.extend(skipped);
    rows
}

/// Classify one interactive pane's visible screen (pure).
pub(crate) fn classify_pane(harness: Option<&str>, screen: &str) -> PaneVerdict {
    if let Some(adapter) = crate::harness_tui::harness_tui(harness) {
        let view = adapter.classify(screen);
        // Dismissal is offered only for Claude's strictly classified
        // dialog (#3012), never a heading substring: another harness,
        // a quoted heading, or a near miss is judged as the pane it is.
        if harness == Some("claude")
            && view.state == TuiState::BlockingQuestion
            && view
                .question
                .as_ref()
                .is_some_and(|found| found.text == TEACH_AUTO_MODE_DIALOG)
        {
            return PaneVerdict::Dismiss(format!(
                "allowlisted dialog {TEACH_AUTO_MODE_DIALOG:?} is up"
            ));
        }
        return match view.state {
            TuiState::IdleComposer => PaneVerdict::Pass("pane at an input prompt".to_owned()),
            TuiState::Working => {
                PaneVerdict::Pass("pane mid-turn with a follow-up editor".to_owned())
            }
            TuiState::BlockingQuestion => {
                let question = view
                    .question
                    .map(|found| found.text)
                    .unwrap_or_else(|| "a question".to_owned());
                PaneVerdict::Fail(format!("blocked behind a question: {question}"))
            }
            TuiState::MenuOrPicker => {
                PaneVerdict::Fail("blocked behind a menu or picker".to_owned())
            }
            TuiState::Unknown => match crate::stuck::classify(screen) {
                Some(cause) => PaneVerdict::Fail(format!("pane looks stuck: {cause:?}")),
                None => PaneVerdict::Fail("pane layout not recognized as a prompt".to_owned()),
            },
        };
    }
    match crate::stuck::classify(screen) {
        Some(cause) => PaneVerdict::Fail(format!("pane looks stuck: {cause:?}")),
        None => PaneVerdict::Skipped(format!(
            "no TUI adapter for harness {}",
            harness.unwrap_or("unknown")
        )),
    }
}

/// The watch health file for a state root (watch's own default layout).
fn watch_health_path(state_dir: Option<&Path>) -> Option<PathBuf> {
    let root = match state_dir {
        Some(dir) => dir.to_path_buf(),
        None => crate::restore::default_report_dir()?
            .parent()?
            .to_path_buf(),
    };
    Some(root.join("watch/health.json"))
}

/// Read the driver's alarm projection, when one is active.
fn read_alarm(registry: &Path, state_dir: Option<&Path>) -> Value {
    let Some(dir) = team_driver_dir(registry, state_dir) else {
        return Value::Null;
    };
    crate::restore::read_report(&dir.join("alarm.json")).unwrap_or(Value::Null)
}

/// Bridge rows: every state directory under `REGISTRY/bridges` plus
/// every bridge discovery proves for this registry, index-only ones
/// included, through the same library `chat health` prints, target
/// presence included. A missing `bridges/` never skips discovery,
/// and a journal is an unchecked failure, a complete archive a
/// claim still names included (#3085).
fn bridge_rows<A: ManagedApi + ?Sized>(client: &A, registry: &Path, pins: &Pins) -> Vec<Value> {
    let bridges = registry.join("bridges");
    let (mut dirs, bridges_missing): (Vec<(PathBuf, Option<String>)>, bool) =
        match fs::read_dir(&bridges) {
            Ok(entries) => (
                entries
                    .filter_map(|entry| entry.ok().map(|found| found.path()))
                    .filter(|path| path.is_dir())
                    .map(|path| {
                        let name = path
                            .file_name()
                            .and_then(|found| found.to_str())
                            .map(str::to_owned);
                        (path, name)
                    })
                    .collect(),
                false,
            ),
            Err(_) => (Vec::new(), true),
        };
    let discovery = crate::chat_lookup::discovery_for_registry(registry);
    for candidate in discovery.candidates {
        dirs.push((candidate.state, candidate.entry_name));
    }
    for item in discovery.evidence {
        if matches!(
            item.code,
            "deregistered" | "deregistration_incomplete" | "deregistration_unreadable"
        ) {
            dirs.push((item.path, item.entry_name));
        }
    }
    // One row per physical state: a bridges/ link and the canonical
    // state discovery names are the same bridge, and the entry name
    // a pin uses stands because that row came first.
    let mut seen: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    dirs.retain(|(dir, _)| seen.insert(fs::canonicalize(dir).unwrap_or_else(|_| dir.clone())));
    dirs.sort_by(|left, right| left.0.cmp(&right.0));
    if dirs.is_empty() {
        return vec![row(
            "units-bridges",
            "skipped",
            None,
            if bridges_missing {
                format!(
                    "no bridges directory at {} and no discovered bridge",
                    bridges.display()
                )
            } else {
                "no bridge state directories".to_owned()
            },
            None,
        )];
    }
    dirs.iter()
        .map(|(dir, entry_name)| {
            let name = entry_name.as_deref().unwrap_or_else(|| {
                dir.file_name()
                    .and_then(|found| found.to_str())
                    .unwrap_or("bridge")
            });
            let subject = format!("bridge {name}");
            let journal = crate::chat_runtime::deregister::deregistration(dir);
            if let Some(code) = journal.code() {
                let destination = journal
                    .destination()
                    .map(|path| format!("{path:?}"))
                    .unwrap_or_else(|| "unknown".to_owned());
                let fix = match code {
                    "deregistration_incomplete" => {
                        "rerun the original chat deregister apply command"
                    }
                    "deregistered" => "remove the discovery claim naming the complete archive",
                    _ => "repair or move aside the deregistration journal",
                };
                return row(
                    "units-bridges",
                    "fail",
                    Some(&subject),
                    format!(
                        "{subject} unchecked: {code} stage {} destination {destination}",
                        journal.stage().as_deref().unwrap_or("unreadable")
                    ),
                    Some(fix.to_owned()),
                );
            }
            // A held bridge is not probed: its health would only report the
            // deliberate stop back as down.
            if let Some(reason) = pins.reason_for(&format!("agentctl-bridge-{name}.service")) {
                return row(
                    "units-bridges",
                    "held",
                    Some(&subject),
                    format!("held (pin: {reason})"),
                    None,
                );
            }
            let choice = crate::chat_service::health::choose_registry(
                registry,
                crate::chat_service::health::bridge_registry(dir),
            );
            let probed = ManagedAgents::new(client, &choice.probe).and_then(|manager| {
                crate::chat_service::health::health(
                    dir,
                    &manager,
                    crate::chat_service::health::HealthOptions {
                        stale_after: Duration::from_secs(300),
                    },
                    choice,
                )
                .map_err(|error| fail(error.to_string()))
            });
            match probed {
                Ok(health) if health.verdict == "ok" => row(
                    "units-bridges",
                    "pass",
                    Some(&subject),
                    format!("{subject} chat health ok, target present"),
                    None,
                ),
                Ok(health) => row(
                    "units-bridges",
                    "fail",
                    Some(&subject),
                    format!(
                        "{subject} chat health {}: {}",
                        health.verdict,
                        health.text.lines().next().unwrap_or_default()
                    ),
                    Some(format!(
                        "read `agentctl chat health --bridge-state {}`",
                        dir.display()
                    )),
                ),
                Err(error) => row(
                    "units-bridges",
                    "fail",
                    Some(&subject),
                    format!("{subject} health unreadable: {error}"),
                    Some(format!(
                        "read `agentctl chat health --bridge-state {}`",
                        dir.display()
                    )),
                ),
            }
        })
        .collect()
}

/// Run every check for one team's registry and build the report. Read-only
/// apart from an allowlisted dialog dismiss. An `Err` return means the
/// registry or epoch itself could not be read, never a failed check.
pub fn verify_team<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &VerifyOptions,
) -> Result<Value> {
    let snapshot = collect_team_probe_snapshot(client, registry, host, config, options)?;
    verify_team_from_snapshot(client, registry, config, options, &snapshot)
}

/// [`verify_team`], also returning the probe snapshot it judged from, for a
/// caller such as the manifest that must describe the same pass.
pub(crate) fn verify_team_with_snapshot<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &VerifyOptions,
) -> Result<(Value, TeamProbeSnapshot)> {
    let snapshot = collect_team_probe_snapshot(client, registry, host, config, options)?;
    let report = verify_team_from_snapshot(client, registry, config, options, &snapshot)?;
    Ok((report, snapshot))
}

/// The one status/unit probe pass shared by verify and the manifest.
pub(crate) fn collect_team_probe_snapshot<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &VerifyOptions,
) -> Result<TeamProbeSnapshot> {
    let epoch = host.epoch()?;
    let boot_id = epoch.boot_id.clone();
    let now = host.now();
    // This boot's restore report, through restore's own candidate order
    // (current restore/reports/ first, earlier locations after); a
    // shared-directory report counts only when proved to be this
    // registry's (#2218), on the strict readers' whole terms (#3437
    // review): a shared explicit directory proves nothing either, and
    // a report naming another boot counts for nobody wherever it
    // stands, so verify never judges live lanes against another
    // boot's or another team's outcome.
    let boot_report =
        crate::restore::read_boot_report(registry, config, &boot_id).map(|(_, report)| report);
    let manager = ManagedAgents::new(client, registry)?;
    let mut desired = desired_set(registry, config)?;
    // Team surfaces enumerate agents in the owner ordering (#2950
    // agentctl-tab-ordering-policy): lead, coordinators by transitive
    // report count, thread-pinned workers, then workers. Membership is
    // unchanged; only the presentation order moves.
    desired.names = manager
        .ordering_facts_with_designated(config.coordinator.as_deref())
        .sort_names(&desired.names);
    let statuses: Vec<(String, std::result::Result<Value, String>)> = desired
        .names
        .iter()
        .map(|name| {
            (
                name.clone(),
                manager.status(name).map_err(|error| error.to_string()),
            )
        })
        .collect();
    let configured = config.configured_units();
    let pins = read_pins(registry, &configured, options.state_dir.as_deref());
    let unit_outcomes: Vec<(String, CommandOutcome)> = configured
        .iter()
        .map(|unit| {
            let outcome = host.run(
                &[
                    crate::restore::systemctl_program(),
                    "--user".to_owned(),
                    "is-active".to_owned(),
                    unit.clone(),
                ],
                None,
                Duration::from_secs(30),
            );
            (unit.clone(), outcome)
        })
        .collect();
    // The tab-gardening verdict of this same pass (#2878): the census
    // runs under the effective watch configuration, as `tabs check`
    // runs it standalone. An absent `watch.json` defaults inside the
    // loader, but a file that stands there unreadable, damaged or in
    // conflict takes the standalone check's own config-error report
    // (#3437 review). Falling back to the restore config judged live
    // tabs under defaults an operator may have turned off, and in a
    // manifest that verdict rode beside facts a recovery acts on.
    // The rest of the probe still stands, since a failed check was
    // never a registry nobody could read.
    let health_path = watch_health_path(options.state_dir.as_deref());
    let mut tabs_check = match RestoreConfig::load_for_watch(registry) {
        Ok(check_config) => crate::tab_gardening::tabs_check(
            client,
            registry,
            &check_config,
            host,
            options.tab_socket.as_deref(),
            health_path.as_deref(),
        ),
        Err(error) => crate::tab_gardening::tabs_check_config_error(
            registry,
            host,
            health_path.as_deref(),
            error.to_string(),
        ),
    };
    crate::cli::note_unchecked_journals_in_tabs_check(&mut tabs_check, registry);
    Ok(TeamProbeSnapshot {
        epoch,
        now,
        desired,
        statuses,
        pins,
        unit_outcomes,
        boot_report,
        tabs_check,
    })
}

pub(crate) fn verify_team_from_snapshot<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    options: &VerifyOptions,
    snapshot: &TeamProbeSnapshot,
) -> Result<Value> {
    let epoch = &snapshot.epoch;
    let boot_id = epoch.boot_id.clone();
    let now = snapshot.now;
    let boot_report = &snapshot.boot_report;
    let manager = ManagedAgents::new(client, registry)?;
    let desired = &snapshot.desired;
    let statuses = &snapshot.statuses;
    let mut checks: Vec<Value> = Vec::new();
    checks.extend(desired.undecidable.iter().cloned());
    checks.extend(desired_live_rows(&desired.names, statuses));
    let pins = match &snapshot.pins {
        Ok(pins) => pins.clone(),
        Err(error) => {
            checks.push(row(
                "units-bridges",
                "fail",
                None,
                error.clone(),
                Some("write the pin's reason or remove the pin".to_owned()),
            ));
            Pins::default()
        }
    };
    for (unit, outcome) in &snapshot.unit_outcomes {
        checks.push(unit_row(unit, outcome, pins.reason_for(unit)));
    }
    if let Some(reason) = pins.global.as_deref() {
        checks.push(row(
            "units-bridges",
            "held",
            Some("global binary"),
            format!("held (pin: {reason})"),
            None,
        ));
    }
    if config.configured_units().is_empty() {
        checks.push(row(
            "units-bridges",
            "skipped",
            None,
            "no units configured".to_owned(),
            None,
        ));
    }
    checks.extend(bridge_rows(client, registry, &pins));
    checks.extend(queued_rows(&desired.names, statuses, boot_report.as_ref()));
    checks.push(stranded_notices_row(registry));
    let health_path = watch_health_path(options.state_dir.as_deref());
    let health = health_path.as_deref().and_then(crate::restore::read_report);
    checks.push(watcher_row(
        health.as_ref(),
        &boot_id,
        now,
        health_path
            .as_deref()
            .unwrap_or(Path::new("watch/health.json")),
    ));
    // Tab gardening (#2878): delegated to the `tabs check` evaluator
    // of this snapshot, rewrapped so evidence stays one bounded line.
    let tab_row = crate::tab_gardening::verify_row(&snapshot.tabs_check);
    checks.push(row(
        "tab-hygiene",
        tab_row["status"].as_str().unwrap_or("fail"),
        None,
        tab_row["evidence"].as_str().unwrap_or_default().to_owned(),
        tab_row["fix"].as_str().map(str::to_owned),
    ));
    for name in &desired.names {
        let status = statuses
            .iter()
            .find(|(known, _)| known == name)
            .and_then(|(_, found)| found.as_ref().ok());
        let has_pane = status.is_some_and(|value| {
            value["pane_id"]
                .as_str()
                .is_some_and(|pane| !pane.is_empty())
        });
        // Backend from the record, never from pane presence: a cloud
        // agent's viewer pane must not be judged as a harness prompt.
        let cloud = manager.is_cloud(name).unwrap_or(false);
        let headless = manager.is_headless(name).unwrap_or(false);
        if let Some(reason) = pane_skip_reason(name, cloud, headless, has_pane) {
            checks.push(row("pane-at-prompt", "skipped", Some(name), reason, None));
            continue;
        }
        let harness = status.and_then(|value| value["harness"].as_str());
        let screen = manager.watch_visible(name, PANE_LINES);
        let verdict = match screen {
            Ok((_, text)) => classify_pane(harness, &text),
            Err(error) => {
                checks.push(row(
                    "pane-at-prompt",
                    "fail",
                    Some(name),
                    format!("{name} pane unreadable: {error}"),
                    Some(format!("inspect {name} in Herdr directly")),
                ));
                continue;
            }
        };
        if let PaneVerdict::Dismiss(evidence) = &verdict {
            if options.dismiss_allowlisted {
                // The one write verify may do: answer the allowlisted
                // dialog with its explicit dismissal, then prove it gone
                // by re-reading. The question and label are pinned on the
                // screen the answering flow itself re-reads (#3012: the
                // old call passed neither an option nor text, so it
                // always refused and dismissed nothing); a changed or
                // unrecognised form is left alone and reported.
                let dismissed = manager
                    .answer_question_label(
                        name,
                        TEACH_AUTO_MODE_DIALOG,
                        crate::harness_tui::TEACH_AUTO_MODE_DISMISSAL,
                    )
                    .map_err(|error| error.to_string())
                    .and_then(|_| {
                        manager
                            .watch_visible(name, PANE_LINES)
                            .map_err(|error| error.to_string())
                    });
                match dismissed {
                    Ok((_, text)) => {
                        checks.push(after_dismiss_row(
                            name,
                            evidence,
                            &classify_pane(harness, &text),
                        ));
                    }
                    Err(error) => checks.push(row(
                        "pane-at-prompt",
                        "fail",
                        Some(name),
                        format!("{name}: {evidence}; dismiss refused: {error}"),
                        Some(format!("clear the dialog in {name} by hand")),
                    )),
                }
                continue;
            }
        }
        checks.push(pane_row(name, &verdict));
    }
    match config.coordinator.as_deref() {
        None => checks.push(row(
            "coordinator-ack",
            "skipped",
            None,
            "no coordinator configured".to_owned(),
            None,
        )),
        Some(coordinator) => {
            // #3039: this epoch's notice, or the ID this epoch's own
            // report records for a pre-upgrade one; an earlier epoch's
            // processed notice and finish time prove nothing here.
            let notice_id = epoch.notice_message_id(boot_report.as_ref());
            let finished = boot_report
                .as_ref()
                .filter(|found| epoch.matches_report(found))
                .and_then(|found| found["finished_at"].as_f64());
            let age = finished.map(|when| (now - when).max(0.0));
            match manager.message_state(coordinator, &notice_id) {
                Ok(state) => checks.push(ack_row(
                    coordinator,
                    state,
                    age,
                    options.ack_timeout_seconds,
                )),
                Err(error) => checks.push(row(
                    "coordinator-ack",
                    "fail",
                    Some(coordinator),
                    format!("notice state for {coordinator} unreadable: {error}"),
                    Some(format!("inspect the queue of {coordinator}")),
                )),
            }
        }
    }
    let ok = checks.iter().all(|check| check["status"] != "fail");
    Ok(json!({
        "schema": VERIFY_SCHEMA,
        "registry": registry,
        "epoch": epoch.as_json(),
        "boot_id": boot_id,
        "checked_at": now,
        "ok": ok,
        "desired": &desired.names,
        "excluded": &desired.excluded,
        "alarm": read_alarm(registry, options.state_dir.as_deref()),
        "checks": checks,
    }))
}

/// Whether a verify report passed (no failed row).
pub fn verify_ok(report: &Value) -> bool {
    report["ok"] == json!(true)
}

/// The per-team YES judgement recovery completion requires: the lead is
/// in the desired set and its desired-live row explicitly passes, every
/// row for the team's bridge(s) explicitly passes, and the
/// coordinator-ack row explicitly passes. Held and skipped rows never
/// count, so this is stricter than [`verify_ok`] on exactly those rows.
/// A team with no bridge state directories has no bridge to pass; its
/// skipped no-evidence row does not block YES.
pub fn explicit_yes(report: &Value, coordinator: &str) -> bool {
    if coordinator.is_empty()
        || !report["desired"]
            .as_array()
            .is_some_and(|desired| desired.iter().any(|name| name == coordinator))
    {
        return false;
    }
    let Some(checks) = report["checks"].as_array() else {
        return false;
    };
    let passes = |name: &str, subject: &str| {
        checks
            .iter()
            .any(|row| row["name"] == name && row["subject"] == subject && row["status"] == "pass")
    };
    if !passes("desired-live", coordinator) || !passes("coordinator-ack", coordinator) {
        return false;
    }
    let bridges: Vec<&Value> = checks
        .iter()
        .filter(|row| {
            row["name"] == "units-bridges"
                && row["subject"]
                    .as_str()
                    .is_some_and(|subject| subject.starts_with("bridge "))
        })
        .collect();
    if !bridges.is_empty() {
        return bridges.iter().all(|row| row["status"] == "pass");
    }
    checks.iter().any(|row| {
        row["name"] == "units-bridges"
            && row["status"] == "skipped"
            && row["evidence"]
                .as_str()
                .is_some_and(|evidence| evidence.starts_with("no bridge state directories"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp_registry(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("team-verify-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("agents")).unwrap();
        dir
    }

    fn write_record(registry: &Path, name: &str, lifecycle: &str) {
        let dir = registry.join("agents").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("agent.json"),
            format!("{{\"name\": \"{name}\", \"lifecycle\": \"{lifecycle}\"}}"),
        )
        .unwrap();
    }

    fn config(registry: &Path, body: &str) -> RestoreConfig {
        fs::write(registry.join("restore.json"), body).unwrap();
        RestoreConfig::load(registry).unwrap()
    }

    #[test]
    fn desired_set_derives_running_and_skips_stopped_and_excluded() {
        let registry = temp_registry("desired");
        write_record(&registry, "coord", "running");
        write_record(&registry, "lane-a", "running");
        write_record(&registry, "lane-b", "stopped");
        write_record(&registry, "lane-c", "launch_failed");
        let found = config(
            &registry,
            r#"{"schema": "agentctl-restore/v1", "coordinator": "coord", "exclude": ["lane-c"]}"#,
        );
        let desired = desired_set(&registry, &found).unwrap();
        assert_eq!(desired.names, ["coord", "lane-a"]);
        assert!(desired.excluded.contains(&"lane-b".to_owned()));
        assert!(desired.excluded.contains(&"lane-c".to_owned()));
        assert!(desired.undecidable.is_empty());
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn desired_live_fails_dead_drifted_and_missing() {
        let desired = vec![
            "up".to_owned(),
            "down".to_owned(),
            "drift".to_owned(),
            "gone".to_owned(),
        ];
        let statuses = vec![
            (
                "up".to_owned(),
                Ok(json!({"lifecycle": "running", "agent_status": "idle", "profile": "p1"})),
            ),
            (
                "down".to_owned(),
                Ok(
                    json!({"lifecycle": "running", "agent_status": "unknown", "probe_error": "pane gone"}),
                ),
            ),
            (
                "drift".to_owned(),
                Ok(
                    json!({"lifecycle": "running", "agent_status": "idle", "profile_drift": "effort differs"}),
                ),
            ),
        ];
        let rows = desired_live_rows(&desired, &statuses);
        assert_eq!(rows[0]["status"], "pass");
        assert_eq!(rows[1]["status"], "fail");
        assert!(rows[1]["evidence"].as_str().unwrap().contains("pane gone"));
        assert_eq!(rows[2]["status"], "fail");
        assert_eq!(rows[3]["status"], "fail");
    }

    #[test]
    fn unit_row_needs_active() {
        let active = CommandOutcome {
            status: Some(0),
            stdout: "active\n".to_owned(),
            stderr: String::new(),
        };
        assert_eq!(unit_row("bridge.service", &active, None)["status"], "pass");
        // A bridge whose target is missing restart-loops: never active.
        let looping = CommandOutcome {
            status: Some(3),
            stdout: "activating\n".to_owned(),
            stderr: String::new(),
        };
        let found = unit_row("bridge.service", &looping, None);
        assert_eq!(found["status"], "fail");
        assert!(found["fix"].as_str().unwrap().contains("reset-failed"));
    }

    #[test]
    fn pinned_units_are_held_never_unhealthy() {
        let down = CommandOutcome {
            status: Some(3),
            stdout: "inactive\n".to_owned(),
            stderr: String::new(),
        };
        let held = unit_row("bridge.service", &down, Some("window until Friday"));
        assert_eq!(held["status"], "held");
        assert_eq!(held["evidence"], "held (pin: window until Friday)");
        // An active pinned unit passes, with the hold still visible.
        let up = CommandOutcome {
            status: Some(0),
            stdout: "active\n".to_owned(),
            stderr: String::new(),
        };
        let noted = unit_row("bridge.service", &up, Some("window until Friday"));
        assert_eq!(noted["status"], "pass");
        assert!(noted["evidence"].as_str().unwrap().contains("pinned"));
        // Pins read from disk: per-unit wins, empty refuses, global rides.
        let registry = temp_registry("pins");
        let state = temp_registry("pin-state");
        fs::create_dir_all(registry.join("turnover-pins")).unwrap();
        fs::write(
            registry.join("turnover-pins/bridge.service.pin"),
            "  held for the window\n",
        )
        .unwrap();
        fs::create_dir_all(state.join("services")).unwrap();
        fs::write(state.join("services/global.pin"), "binary frozen").unwrap();
        let pins = read_pins(&registry, &["bridge.service".to_owned()], Some(&state)).unwrap();
        assert_eq!(
            pins.reason_for("bridge.service"),
            Some("held for the window")
        );
        assert_eq!(pins.global.as_deref(), Some("binary frozen"));
        fs::write(registry.join("turnover-pins/bridge.service.pin"), "  \n").unwrap();
        assert!(read_pins(&registry, &["bridge.service".to_owned()], Some(&state)).is_err());
        let _ = fs::remove_dir_all(&registry);
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn pin_for_reads_one_unit_fresh_and_fails_closed() {
        // #1422: the watch's per-subject reader. It takes no state
        // directory, so the services global.pin cannot enter.
        let registry = temp_registry("pin-for");
        fs::create_dir_all(registry.join("turnover-pins")).unwrap();
        // Another unit's malformed pin blocks nobody else.
        fs::write(registry.join("turnover-pins/other.service.pin"), "").unwrap();
        assert_eq!(pin_for(&registry, "bridge.service").unwrap(), None);

        fs::write(registry.join("turnover.pin"), "  registry window\n").unwrap();
        assert_eq!(
            pin_for(&registry, "bridge.service").unwrap(),
            Some(Pin {
                path: registry.join("turnover.pin"),
                reason: "registry window".to_owned(),
            })
        );
        fs::write(
            registry.join("turnover-pins/bridge.service.pin"),
            "bridge window\n",
        )
        .unwrap();
        assert_eq!(
            pin_for(&registry, "bridge.service").unwrap(),
            Some(Pin {
                path: registry.join("turnover-pins/bridge.service.pin"),
                reason: "bridge window".to_owned(),
            }),
            "the per-unit pin wins, with its own path"
        );

        // An empty file is an error whichever pin would have won.
        fs::write(registry.join("turnover.pin"), "  \n").unwrap();
        let error = pin_for(&registry, "bridge.service").unwrap_err();
        assert!(error.contains("turnover.pin names no reason"), "{error}");
        fs::write(registry.join("turnover.pin"), "registry window").unwrap();
        fs::write(registry.join("turnover-pins/bridge.service.pin"), "").unwrap();
        let error = pin_for(&registry, "bridge.service").unwrap_err();
        assert!(
            error.contains("bridge.service.pin names no reason"),
            "{error}"
        );

        // Unreadable, deterministically: a directory at the pin path.
        fs::remove_file(registry.join("turnover-pins/bridge.service.pin")).unwrap();
        fs::create_dir(registry.join("turnover-pins/bridge.service.pin")).unwrap();
        let error = pin_for(&registry, "bridge.service").unwrap_err();
        assert!(error.contains("cannot read pin"), "{error}");
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn a_dangling_pin_elsewhere_cant_erase_a_valid_registry_pin() {
        // #3437 review, final round. Detect used to read every pin
        // at once and default the error, so a dangling global pin it
        // doesn't use erased a valid registry pin into a forced
        // restore. The per-unit reader never opens the global file,
        // while a dangling collection above its own leaf fails closed
        // rather than reading as no pin.
        let registry = temp_registry("dangling-pins");
        let state = temp_registry("dangling-pin-state");
        fs::create_dir_all(registry.join("turnover-pins")).unwrap();
        fs::write(
            registry.join("turnover-pins/bridge.service.pin"),
            "held for the window\n",
        )
        .unwrap();
        fs::create_dir_all(state.join("services")).unwrap();
        std::os::unix::fs::symlink(state.join("moved"), state.join("services/global.pin")).unwrap();
        assert!(
            read_pins(&registry, &["bridge.service".to_owned()], Some(&state)).is_err(),
            "the fixture's global pin isn't dangling"
        );
        assert_eq!(
            pin_for(&registry, "bridge.service")
                .unwrap()
                .unwrap()
                .reason,
            "held for the window"
        );

        fs::remove_dir_all(registry.join("turnover-pins")).unwrap();
        std::os::unix::fs::symlink(registry.join("moved"), registry.join("turnover-pins")).unwrap();
        let error = pin_for(&registry, "bridge.service").unwrap_err();
        assert!(error.contains("does not resolve to a directory"), "{error}");
        assert!(
            read_pins(&registry, &["bridge.service".to_owned()], Some(&state)).is_err(),
            "verify read a dangling collection as no pin"
        );
        let _ = fs::remove_dir_all(&registry);
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn cloud_coordinator_passes_live_and_skips_pane() {
        // No Herdr status words and no probe error: live by lifecycle alone,
        // where the same row without the cloud adapter fails above.
        let desired = vec!["coord".to_owned()];
        let statuses = vec![(
            "coord".to_owned(),
            Ok(json!({"adapter": "agentcloud", "lifecycle": "running", "pane_id": "w1:p1"})),
        )];
        let rows = desired_live_rows(&desired, &statuses);
        assert_eq!(rows[0]["status"], "pass");
        // The viewer pane exists, but backend wins: never judged as a prompt.
        let skip = pane_skip_reason("coord", true, false, true).unwrap();
        assert!(skip.contains("agentcloud"));
        assert!(pane_skip_reason("lane", false, true, true).is_some());
        assert!(pane_skip_reason("lane", false, false, false).is_some());
        assert_eq!(pane_skip_reason("lane", false, false, true), None);
    }

    #[test]
    fn pane_behind_teach_dialog_is_dismiss_never_pass() {
        // The one drawn form Claude's adapter recognises exactly.
        let screen = format!(
            "● earlier\n──────\n{TEACH_AUTO_MODE_DIALOG}\nAuto mode can learn this environment.\n❯ 1. Yes, teach auto mode\n  2. Not now\nEnter to select · ↑/↓ to navigate · Esc to cancel\n"
        );
        assert!(matches!(
            classify_pane(Some("claude"), &screen),
            PaneVerdict::Dismiss(_)
        ));
        // Without a dismiss the row fails and names the dialog.
        let verdict = classify_pane(Some("claude"), &screen);
        let found = pane_row("lane-a", &verdict);
        assert_eq!(found["status"], "fail");
        assert!(found["evidence"]
            .as_str()
            .unwrap()
            .contains("Teach auto mode"));
        // No substring dismissal (#3012): the same screen is not
        // Claude's to dismiss on another or unknown harness, a near
        // miss with no cursor or footer is not offered, and a heading
        // quoted above an idle or working composer passes as that pane.
        for harness in [Some("codex"), Some("muse"), None] {
            assert!(
                !matches!(classify_pane(harness, &screen), PaneVerdict::Dismiss(_)),
                "{harness:?}"
            );
        }
        let near_miss = format!("...\n{TEACH_AUTO_MODE_DIALOG}\n1. Yes\n2. No\n");
        assert!(!matches!(
            classify_pane(Some("claude"), &near_miss),
            PaneVerdict::Dismiss(_)
        ));
        let idle = format!("{TEACH_AUTO_MODE_DIALOG}\n──────\n❯\n──────\n  ? for shortcuts\n");
        let working = format!("{TEACH_AUTO_MODE_DIALOG}\n──────\n❯\n──────\n  esc to interrupt\n");
        for quoted in [&idle, &working] {
            assert!(
                matches!(classify_pane(Some("claude"), quoted), PaneVerdict::Pass(_)),
                "{quoted}"
            );
            // And after a dismissal that quoted heading is not still up.
            assert_eq!(
                after_dismiss_row(
                    "lane-a",
                    "allowlisted dialog is up",
                    &classify_pane(Some("claude"), quoted),
                )["status"],
                "pass"
            );
        }
        let still = after_dismiss_row(
            "lane-a",
            "allowlisted dialog is up",
            &classify_pane(Some("claude"), &screen),
        );
        assert_eq!(still["status"], "fail");
        assert!(still["evidence"].as_str().unwrap().contains("still up"));
    }
    #[test]
    fn stranded_notices_row_fails_while_a_notice_is_filed() {
        // #2028: a .stranded-notices file is a raise until re-sent.
        let dir =
            std::env::temp_dir().join(format!("agentctl-verify-stranded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".stranded-notices")).unwrap();
        assert_eq!(stranded_notices_row(&dir)["status"], "pass");
        std::fs::write(
            dir.join(".stranded-notices/coord-1.json"),
            "{\"agent\": \"coord\", \"items\": []}",
        )
        .unwrap();
        let found = stranded_notices_row(&dir);
        assert_eq!(found["status"], "fail", "{found}");
        assert!(found["evidence"].as_str().unwrap().contains("coord-1.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_row_needs_this_boot_and_fresh() {
        let path = Path::new("/state/watch/health.json");
        let fresh = json!({"boot_id": "b1", "checked_at": 1000.0, "ok": true});
        assert_eq!(
            watcher_row(Some(&fresh), "b1", 1100.0, path)["status"],
            "pass"
        );
        let old_boot = json!({"boot_id": "b0", "checked_at": 1000.0, "ok": true});
        assert_eq!(
            watcher_row(Some(&old_boot), "b1", 1100.0, path)["status"],
            "fail"
        );
        assert_eq!(
            watcher_row(Some(&fresh), "b1", 5000.0, path)["status"],
            "fail"
        );
        assert_eq!(watcher_row(None, "b1", 1100.0, path)["status"], "fail");
    }

    #[test]
    fn ack_row_maps_queue_states() {
        assert_eq!(
            ack_row("coord", Some(QueueMessageState::Processed), Some(5.0), 1800)["status"],
            "pass"
        );
        assert_eq!(
            ack_row("coord", Some(QueueMessageState::Pending), Some(5.0), 1800)["status"],
            "fail"
        );
        assert_eq!(ack_row("coord", None, None, 1800)["status"], "skipped");
    }

    #[test]
    fn an_earlier_epochs_notice_never_acknowledges_this_one() {
        // #3039: the ID verify judges is this epoch's, through the
        // real queue state; a pre-upgrade boot-only ID counts only
        // when this epoch's own report records it.
        let registry = temp_registry("epoch-ack");
        let queue = registry.join("queue");
        crate::agent::create_private_directory(&queue.join("processed"), "test queue", true, false)
            .unwrap();
        for id in ["restore-11111111-fbf4ca933315", "restore-11111111"] {
            fs::write(
                queue.join("processed").join(format!("{id}.json")),
                json!({"id": id, "text": "earlier notice"}).to_string(),
            )
            .unwrap();
        }
        let epoch = |manager: &str| RestoreEpoch {
            boot_id: "11111111-2222-3333-4444-555555555555".to_owned(),
            user_manager: Some(manager.to_owned()),
        };
        let earlier = epoch("invocation:manager-a");
        let current = epoch("invocation:manager-b");
        let ack = |epoch: &RestoreEpoch, report: Option<&Value>| {
            let id = epoch.notice_message_id(report);
            let state = crate::agent::message_state(&queue, &id).unwrap();
            ack_row("coord", state, None, 1800)
        };
        assert_eq!(ack(&earlier, None)["status"], "pass");
        let earlier_report = json!({
            "boot_id": earlier.boot_id.clone(), "epoch": earlier.as_json(),
            "notice": {"message_id": "restore-11111111-fbf4ca933315"},
        });
        assert_eq!(ack(&current, Some(&earlier_report))["status"], "skipped");
        assert_eq!(ack(&current, None)["status"], "skipped");
        // The same boot-only filing, recorded by this epoch's own
        // report, is the pre-upgrade notice and still passes.
        let own_report = json!({
            "boot_id": current.boot_id.clone(), "epoch": current.as_json(),
            "notice": {"message_id": "restore-11111111"},
        });
        assert_eq!(ack(&current, Some(&own_report))["status"], "pass");
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn queued_rows_read_status_counts_then_report_counts() {
        let desired = vec![
            "lane-a".to_owned(),
            "lane-b".to_owned(),
            "lane-c".to_owned(),
        ];
        // lane-a is clean in status but archived in the report (queue since
        // cleaned); lane-b archived in both (one row, status wins); lane-c
        // clean everywhere with deliveries counted.
        let statuses = vec![
            (
                "lane-a".to_owned(),
                Ok(json!({"queued_archived_undelivered": 0})),
            ),
            (
                "lane-b".to_owned(),
                Ok(json!({"queued_archived_undelivered": 2})),
            ),
            (
                "lane-c".to_owned(),
                Ok(json!({"queued_archived_undelivered": 0})),
            ),
        ];
        let report = json!({"agents": [
            {"name": "lane-a", "queued_delivered": 3, "queued_archived": 1, "queued_uncertain": 0, "queued_pending": 0},
            {"name": "lane-b", "queued_delivered": 0, "queued_archived": 2, "queued_uncertain": 1, "queued_pending": 0},
            {"name": "lane-c", "queued_delivered": 5, "queued_archived": 0, "queued_uncertain": 0, "queued_pending": 1},
        ]});
        let rows = queued_rows(&desired, &statuses, Some(&report));
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().all(|found| found["status"] == "fail"));
        assert!(rows[0]["evidence"]
            .as_str()
            .unwrap()
            .contains("queued_archived_undelivered"));
        // Clean everywhere passes once, deliveries named.
        let clean = vec![
            (
                "lane-a".to_owned(),
                Ok(json!({"queued_archived_undelivered": 0})),
            ),
            (
                "lane-b".to_owned(),
                Ok(json!({"queued_archived_undelivered": 0})),
            ),
            (
                "lane-c".to_owned(),
                Ok(json!({"queued_archived_undelivered": 0})),
            ),
        ];
        let rows = queued_rows(
            &desired,
            &clean,
            Some(&json!({"agents": [
                {"name": "lane-c", "queued_delivered": 5, "queued_archived": 0, "queued_uncertain": 0, "queued_pending": 1},
            ]})),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "pass");
        assert!(rows[0]["evidence"]
            .as_str()
            .unwrap()
            .contains("delivered 5"));
        // No evidence at all never passes.
        let rows = queued_rows(&desired, &[], None);
        assert_eq!(rows[0]["status"], "fail");
    }

    #[test]
    fn wake_argv_is_one_transient_timer_per_team() {
        let request = crate::restore::WakeRequest {
            team_key: "0123abcd".to_owned(),
            registry: PathBuf::from("/team/.agentctl"),
            deadline_unix: 1900.0,
            argv: vec![
                "/bin/agentctl".to_owned(),
                "--registry".to_owned(),
                "/team/.agentctl".to_owned(),
                "team".to_owned(),
                "kick".to_owned(),
            ],
        };
        let argv = crate::restore::wake_argv(&request, 1000.0);
        assert_eq!(
            argv[..5],
            [
                "systemd-run",
                "--user",
                "--on-active=900s",
                "--unit",
                "agentctl-team-wake@0123abcd"
            ]
        );
        assert_eq!(argv[5..], request.argv[..]);
        // A past deadline still wakes promptly.
        assert!(crate::restore::wake_argv(&request, 5000.0).contains(&"--on-active=1s".to_owned()));
    }

    #[test]
    fn wake_argv_doubles_dollars_in_wake_arguments_only() {
        let mut request = crate::restore::WakeRequest {
            team_key: "0123abcd".to_owned(),
            registry: PathBuf::from("/team/${HOME}/.agentctl"),
            deadline_unix: 1900.0,
            argv: vec![
                "/opt/$bin/agentctl".to_owned(),
                "--registry".to_owned(),
                "/team/${HOME}/.agentctl".to_owned(),
                "--state-dir".to_owned(),
                "/team/$$/state".to_owned(),
                "$PROBE".to_owned(),
                "A:${PROBE}".to_owned(),
                "B:$$".to_owned(),
                "C:${x%% *}".to_owned(),
                "D:$PROBE".to_owned(),
            ],
        };
        // The whole vec, not a contains: the timer words and the executable
        // stay exact, and every later argument has every `$` doubled, so
        // the manager hands each one back literal.
        assert_eq!(
            crate::restore::wake_argv(&request, 1000.0),
            [
                "systemd-run",
                "--user",
                "--on-active=900s",
                "--unit",
                "agentctl-team-wake@0123abcd",
                "/opt/$bin/agentctl",
                "--registry",
                "/team/$${HOME}/.agentctl",
                "--state-dir",
                "/team/$$$$/state",
                "$$PROBE",
                "A:$${PROBE}",
                "B:$$$$",
                "C:$${x%% *}",
                "D:$$PROBE",
            ]
        );
        // An empty wake argv stays the bare timer options.
        request.argv.clear();
        assert_eq!(
            crate::restore::wake_argv(&request, 1000.0),
            [
                "systemd-run",
                "--user",
                "--on-active=900s",
                "--unit",
                "agentctl-team-wake@0123abcd",
            ]
        );
    }

    struct CountingHost {
        runs: std::cell::Cell<usize>,
    }

    impl Host for CountingHost {
        fn boot_id(&self) -> Result<String> {
            Ok("boot-a".to_owned())
        }

        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }

        fn now(&self) -> f64 {
            1000.0
        }

        fn sleep(&self, _duration: Duration) {}

        fn run(&self, argv: &[String], _cwd: Option<&Path>, _timeout: Duration) -> CommandOutcome {
            if argv.iter().any(|value| value == "is-active") {
                self.runs.set(self.runs.get() + 1);
            }
            CommandOutcome {
                status: Some(0),
                stdout: "active\n".to_owned(),
                stderr: String::new(),
            }
        }
    }

    #[test]
    fn snapshot_verify_reuses_one_unit_probe_pass() {
        let registry = temp_registry("snapshot-units");
        let found = config(
            &registry,
            r#"{"schema": "agentctl-restore/v1", "units": ["a.service", "b.service"]}"#,
        );
        let options = VerifyOptions {
            state_dir: Some(registry.join("state")),
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
            tab_socket: None,
        };
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let snapshot =
            collect_team_probe_snapshot(&client, &registry, &host, &found, &options).unwrap();
        // Two configured units plus the tab-gardening runner's two
        // exact units (keeper and timer, #2878), each probed once.
        assert_eq!(host.runs.get(), 4);
        assert_eq!(snapshot.unit_outcomes.len(), 2);
        let report =
            verify_team_from_snapshot(&client, &registry, &found, &options, &snapshot).unwrap();
        assert_eq!(host.runs.get(), 4, "verify probed units a second time");
        let unit_rows: Vec<&Value> = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                row["name"] == "units-bridges"
                    && matches!(row["subject"].as_str(), Some("a.service" | "b.service"))
            })
            .collect();
        assert_eq!(unit_rows.len(), 2, "{report}");
        assert!(unit_rows.iter().all(|row| row["status"] == "pass"));
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn snapshot_checks_early_units_once_with_their_pins() {
        // #1975: manifest reuses this snapshot, so an early-only
        // unit keeps its verify and manifest facts.
        let registry = temp_registry("snapshot-early-units");
        let found = config(
            &registry,
            r#"{"schema": "agentctl-restore/v1", "early_units": ["a.service"], "units": ["a.service", "b.service"]}"#,
        );
        fs::create_dir_all(registry.join("turnover-pins")).unwrap();
        fs::write(registry.join("turnover-pins/a.service.pin"), "window\n").unwrap();
        let options = VerifyOptions {
            state_dir: Some(registry.join("state")),
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
            tab_socket: None,
        };
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let snapshot =
            collect_team_probe_snapshot(&client, &registry, &host, &found, &options).unwrap();
        assert_eq!(
            snapshot
                .unit_outcomes
                .iter()
                .map(|(unit, _)| unit.as_str())
                .collect::<Vec<_>>(),
            ["a.service", "b.service"]
        );
        let report =
            verify_team_from_snapshot(&client, &registry, &found, &options, &snapshot).unwrap();
        let checks = report["checks"].as_array().unwrap();
        let early: Vec<&Value> = checks
            .iter()
            .filter(|row| row["name"] == "units-bridges" && row["subject"] == "a.service")
            .collect();
        assert_eq!(early.len(), 1, "{report}");
        assert!(
            early[0]["evidence"]
                .as_str()
                .unwrap()
                .contains("pinned: window"),
            "{report}"
        );
        assert!(
            checks
                .iter()
                .all(|row| row["evidence"] != "no units configured"),
            "{report}"
        );
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn snapshot_desired_names_order_by_the_owner_policy() {
        // #2950: team surfaces enumerate coordinators before workers,
        // by transitive report count, whatever the name order.
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let registry = temp_registry("snapshot-order");
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        let registry_text = fs::canonicalize(&registry).unwrap().display().to_string();
        let write_agent = |name: &str, managed_by: Option<&str>, granted: bool| {
            let dir = registry.join("agents").join(name);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let edge = managed_by.map(|parent| {
                json!({"agent": parent, "registry": registry_text,
                       "token": format!("t-{parent}"), "proof": "assigned"})
            });
            let mut record = json!({
                "name": name, "token": format!("t-{name}"), "harness": "claude",
                "cwd": "/tmp", "created_at": 0, "schema": 1,
                "lifecycle": "running", "arguments": [],
            });
            if let Some(edge) = edge {
                record["managed_by"] = edge;
            }
            if granted {
                record["manager_role"] = json!({
                    "schema": "agentctl-manager-role/v1", "state": "granted",
                    "grant_id": "0123456789abcdef0123456789abcdef",
                    "charter_message_id":
                        "manager-charter-0123456789abcdef0123456789abcdef-1",
                    "charter_attempt": 1,
                    "root": {"name": "coord", "registry": registry_text,
                             "token": "t-coord"},
                    "changed_at": 1.0,
                    "proof": {"kind": "designated-coordinator", "agent": "coord",
                              "token": "t-coord"},
                });
            }
            let path = dir.join("agent.json");
            fs::write(&path, record.to_string()).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        // `sub` holds its span by a grant, since an assigned edge
        // alone makes nobody a coordinator. `nominal` is that case
        // kept beside it: `stray` names it, nobody granted it, so
        // stray rolls up to coord and nominal orders as a worker.
        write_agent("coord", None, false);
        write_agent("sub", Some("coord"), true);
        write_agent("leaf", Some("sub"), false);
        write_agent("aardvark", Some("coord"), false);
        write_agent("nominal", Some("coord"), false);
        write_agent("stray", Some("nominal"), false);
        let found = config(
            &registry,
            r#"{"schema": "agentctl-restore/v1", "coordinator": "coord"}"#,
        );
        let options = VerifyOptions {
            state_dir: Some(registry.join("state")),
            tab_socket: None,
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
        };
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let snapshot =
            collect_team_probe_snapshot(&client, &registry, &host, &found, &options).unwrap();
        assert_eq!(
            snapshot.desired.names,
            ["coord", "sub", "aardvark", "leaf", "nominal", "stray"],
            "lead, then the granted subcoord, then workers by name; \
             a nominal manager earns no coordinator place"
        );
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn explicit_yes_needs_lead_bridge_and_ack_to_pass() {
        let report = |bridge: &str, ack: &str| {
            json!({
                "ok": true,
                "desired": ["coord", "lane"],
                "checks": [
                    {"name": "desired-live", "status": "pass", "subject": "coord"},
                    {"name": "units-bridges", "status": bridge, "subject": "bridge chat"},
                    {"name": "coordinator-ack", "status": ack, "subject": "coord"},
                ],
            })
        };
        assert!(explicit_yes(&report("pass", "pass"), "coord"));
        // verify_ok alone would pass these (ok=true is the fixture's
        // claim); held/skipped rows never count toward YES.
        assert!(!explicit_yes(&report("held", "pass"), "coord"));
        assert!(!explicit_yes(&report("skipped", "pass"), "coord"));
        assert!(!explicit_yes(&report("pass", "skipped"), "coord"));
        assert!(!explicit_yes(&report("pass", "pass"), "other"));
        assert!(!explicit_yes(&report("pass", "pass"), ""));
        // A team with no bridge state directories needs no bridge row.
        let bridgeless = json!({
            "ok": true,
            "desired": ["coord"],
            "checks": [
                {"name": "desired-live", "status": "pass", "subject": "coord"},
                {"name": "units-bridges", "status": "skipped", "subject": null,
                 "evidence": "no bridge state directories under the registry"},
                {"name": "coordinator-ack", "status": "pass", "subject": "coord"},
            ],
        });
        assert!(explicit_yes(&bridgeless, "coord"));
    }

    #[test]
    fn run_stdin_pipes_the_incident() {
        let host = crate::restore::SystemHost;
        let outcome = host.run_stdin(
            &["cat".to_owned()],
            None,
            Duration::from_secs(10),
            "incident text",
        );
        assert_eq!(outcome.status, Some(0));
        assert_eq!(outcome.stdout, "incident text");
        // Plain run keeps a null stdin: cat sees EOF at once.
        let outcome = host.run(&["cat".to_owned()], None, Duration::from_secs(10));
        assert_eq!(outcome.status, Some(0));
        assert_eq!(outcome.stdout, "");
    }

    #[test]
    fn a_piped_boot_report_and_alarm_dont_hang_verify() {
        // #3437 review: a waiting `team act` reaches both files
        // through its kick, and unreadable keeps meaning no
        // report and no alarm rather than a hang. The turnover
        // pin beside them refuses instead, as an empty pin always
        // did, so the verify names it in a failing row.
        let registry = temp_registry("piped-report-alarm");
        let state = registry.join("state");
        let reports = registry.join("reports");
        let found = config(
            &registry,
            &json!({"schema": "agentctl-restore/v1",
                    "report_dir": reports})
            .to_string(),
        );
        let report_pipe = reports.join("boot-a.json");
        crate::restore::pipe_at(&report_pipe);
        let driver = team_driver_dir(&registry, Some(&state)).unwrap();
        let alarm_pipe = driver.join("alarm.json");
        crate::restore::pipe_at(&alarm_pipe);
        let pin_pipe = registry.join("turnover.pin");
        crate::restore::pipe_at(&pin_pipe);
        let options = VerifyOptions {
            state_dir: Some(state),
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
            tab_socket: None,
        };
        // One budget per operation that could hang (#3437 review):
        // the probe meets the report and pin pipes, and only the
        // report built from it meets the alarm.
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let probe_registry = registry.clone();
        let probe_found = found.clone();
        let probe_options = options.clone();
        let probe_client = client.clone();
        let snapshot = crate::restore::without_hanging(
            "team verify probe",
            &[report_pipe, pin_pipe],
            move || {
                collect_team_probe_snapshot(
                    &probe_client,
                    &probe_registry,
                    &host,
                    &probe_found,
                    &probe_options,
                )
                .unwrap()
            },
        );
        let boot_report = snapshot.boot_report.clone();
        let read_registry = registry.clone();
        let report = crate::restore::without_hanging(
            "team verify report",
            std::slice::from_ref(&alarm_pipe),
            move || {
                verify_team_from_snapshot(&client, &read_registry, &found, &options, &snapshot)
                    .unwrap()
            },
        );
        assert_eq!(boot_report, None);
        assert!(report["alarm"].is_null(), "{report}");
        assert!(
            report["checks"].as_array().unwrap().iter().any(|row| {
                row["name"] == "units-bridges"
                    && row["status"] == "fail"
                    && row["evidence"]
                        .as_str()
                        .is_some_and(|text| text.contains("cannot read pin"))
            }),
            "a piped pin didn't refuse by name: {report}"
        );
        // A dangling pin isn't an absent one, in either reader.
        fs::remove_file(registry.join("turnover.pin")).unwrap();
        std::os::unix::fs::symlink(registry.join("gone"), registry.join("turnover.pin")).unwrap();
        assert!(pin_for(&registry, "bridge.service").is_err());
        assert!(read_pins(&registry, &[], Some(&registry.join("state"))).is_err());
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn a_piped_or_damaged_watch_config_refuses_tabs_in_verify_and_manifest() {
        // #3437 review: the probe fell back to the restore config
        // when the effective watch configuration wouldn't load, so
        // verify and the manifest judged live tabs under defaults
        // while standalone `tabs check` named the file. Absence
        // still defaults in the loader; a file that stands there
        // unreadable or damaged refuses the tab judgement by name,
        // with the rest of the probe standing.
        let registry = temp_registry("watch-config");
        let found = config(&registry, r#"{"schema": "agentctl-restore/v1"}"#);
        let options = VerifyOptions {
            state_dir: Some(registry.join("state")),
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
            tab_socket: None,
        };
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let tab_row = |report: &Value| {
            report["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "tab-hygiene")
                .expect("tab-hygiene row")
                .clone()
        };
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let report = verify_team(&client, &registry, &host, &found, &options).unwrap();
        assert!(
            !tab_row(&report)["evidence"]
                .as_str()
                .unwrap()
                .contains("watch.json"),
            "an absent watch.json stopped defaulting: {report}"
        );

        let watch = registry.join("watch.json");
        crate::restore::pipe_at(&watch);
        let verify_registry = registry.clone();
        let verify_found = found.clone();
        let verify_options = options.clone();
        let verify_client = client.clone();
        let verify_host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let report = crate::restore::without_hanging(
            "team verify watch pipe",
            std::slice::from_ref(&watch),
            move || {
                verify_team(
                    &verify_client,
                    &verify_registry,
                    &verify_host,
                    &verify_found,
                    &verify_options,
                )
                .unwrap()
            },
        );
        assert_eq!(report["ok"], false, "{report}");
        let row = tab_row(&report);
        assert_eq!(row["status"], "fail", "{report}");
        assert!(
            row["evidence"].as_str().unwrap().contains(&format!(
                "the watch configuration cannot be read: cannot read {}: not a regular file",
                watch.display()
            )),
            "{report}"
        );
        assert!(
            row["fix"]
                .as_str()
                .unwrap()
                .contains("fix watch.json or restore.json"),
            "{report}"
        );

        // The manifest shares the probe, so its bounded verify
        // carries the same refusal rather than a tab verdict.
        let manifest_registry = registry.clone();
        let manifest_found = found.clone();
        let manifest_options = options.clone();
        let manifest_client = client.clone();
        let manifest_host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let manifest = crate::restore::without_hanging(
            "team manifest watch pipe",
            std::slice::from_ref(&watch),
            move || {
                crate::team_manifest::manifest_team(
                    &manifest_client,
                    &manifest_registry,
                    &manifest_host,
                    &manifest_found,
                    &manifest_options,
                )
                .unwrap()
            },
        );
        assert_eq!(manifest["ok"], false, "{manifest}");
        let row = tab_row(&manifest["verify"]);
        assert_eq!(row["status"], "fail", "{manifest}");
        // The manifest carries the refusal as a class (#3437
        // review), never the loader's own line: that line can quote
        // the configuration file, as the shapes below plant.
        assert_eq!(
            row["evidence"], "the watch configuration cannot be read; no live tabs judged",
            "{manifest}"
        );
        assert_eq!(
            row["fix"],
            "fix watch.json or restore.json in the registry, then rerun agentctl tabs check",
            "{manifest}"
        );

        // Damaged JSON takes the same report, and the snapshot
        // itself proves no census ran under defaults.
        fs::remove_file(&watch).unwrap();
        fs::write(&watch, "{not json").unwrap();
        let host = CountingHost {
            runs: std::cell::Cell::new(0),
        };
        let snapshot =
            collect_team_probe_snapshot(&client, &registry, &host, &found, &options).unwrap();
        assert!(
            snapshot.tabs_check.document["unproven"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "config-unreadable"),
            "{}",
            snapshot.tabs_check.document
        );
        assert!(snapshot.tabs_check.document["own_workspace"].is_null());
        let report =
            verify_team_from_snapshot(&client, &registry, &found, &options, &snapshot).unwrap();
        let row = tab_row(&report);
        assert_eq!(row["status"], "fail", "{report}");
        assert!(
            row["evidence"]
                .as_str()
                .unwrap()
                .contains(&format!("invalid {}", watch.display())),
            "{report}"
        );

        // #3437 review: the loader quotes the file in several of
        // these errors, so standalone verify names the file and the
        // reason while the whole manifest carries none of it. The
        // restore shapes change that file after `found` loaded it,
        // as a long-lived caller or an edit during the probe
        // presents them; the loader parses `restore.json` first,
        // so they reach the tab row the same way. A duplicate and a
        // conflict quote no value — the loader names the field or
        // the key — but their markers stand in the files all the
        // same, and the manifest mustn't find another way to them.
        // One probe per shape: the manifest returns the raw verify
        // it projected from.
        let restore = registry.join("restore.json");
        let clean_restore = r#"{"schema": "agentctl-restore/v1"}"#;
        let shapes = [
            (
                "an unknown watch key",
                None,
                Some(
                    r#"{"schema": "agentctl-watch/v1", "WATCH-KEY-MARKER; also hygiene-daemon-dead": true}"#
                        .to_owned(),
                ),
                "WATCH-KEY-MARKER",
                &watch,
                "unknown field `WATCH-KEY-MARKER; also hygiene-daemon-dead`",
            ),
            (
                "a string where a boolean belongs",
                None,
                Some(
                    r#"{"schema": "agentctl-watch/v1", "close_bare_shells": "MISTYPED-STRING-MARKER"}"#
                        .to_owned(),
                ),
                "MISTYPED-STRING-MARKER",
                &watch,
                "MISTYPED-STRING-MARKER",
            ),
            (
                "an unknown restore duty",
                Some(
                    r#"{"schema": "agentctl-restore/v1", "duties": {"RESTORE-DUTY-MARKER": true}}"#
                        .to_owned(),
                ),
                None,
                "RESTORE-DUTY-MARKER",
                &restore,
                "unknown field `RESTORE-DUTY-MARKER`",
            ),
            (
                "an unknown resume-brief variable",
                Some(
                    r#"{"schema": "agentctl-restore/v1", "resume_brief": "resume {{RESUME-VARIABLE-MARKER}}"}"#
                        .to_owned(),
                ),
                None,
                "RESUME-VARIABLE-MARKER",
                &restore,
                "resume_brief names unknown variable {{RESUME-VARIABLE-MARKER}}",
            ),
            (
                "a duplicated watch key",
                None,
                Some(
                    r#"{"schema": "agentctl-watch/v1", "close_bare_shells": true, "close_bare_shells": "DUPLICATE-MARKER"}"#
                        .to_owned(),
                ),
                "DUPLICATE-MARKER",
                &watch,
                "duplicate field `close_bare_shells`",
            ),
            (
                "a watch key in both files",
                Some(
                    r#"{"schema": "agentctl-restore/v1", "herdr_unit": "CONFLICT-MARKER.service"}"#
                        .to_owned(),
                ),
                Some(
                    r#"{"schema": "agentctl-watch/v1", "herdr_unit": "CONFLICT-MARKER.service"}"#
                        .to_owned(),
                ),
                "CONFLICT-MARKER",
                &watch,
                "herdr_unit is set in both",
            ),
        ];
        for (tag, restore_body, watch_body, marker, file, reason) in shapes {
            fs::write(&restore, restore_body.as_deref().unwrap_or(clean_restore)).unwrap();
            match &watch_body {
                Some(body) => fs::write(&watch, body).unwrap(),
                None => {
                    let _ = fs::remove_file(&watch);
                }
            }
            let host = CountingHost {
                runs: std::cell::Cell::new(0),
            };
            let (manifest, report) = crate::team_manifest::manifest_team_with_verify(
                &client, &registry, &host, &found, &options,
            )
            .unwrap();
            let row = tab_row(&report);
            assert_eq!(row["status"], "fail", "{tag}: {report}");
            let evidence = row["evidence"].as_str().unwrap();
            assert!(
                evidence.contains(&file.display().to_string()) && evidence.contains(reason),
                "{tag}: standalone verify lost the file or the reason: {evidence}"
            );
            assert!(
                row["fix"]
                    .as_str()
                    .unwrap()
                    .contains("fix watch.json or restore.json"),
                "{tag}: {report}"
            );
            assert_eq!(manifest["ok"], false, "{tag}: {manifest}");
            let row = tab_row(&manifest["verify"]);
            assert_eq!(row["status"], "fail", "{tag}: {manifest}");
            assert_eq!(
                row["evidence"], "the watch configuration cannot be read; no live tabs judged",
                "{tag}: {manifest}"
            );
            assert_eq!(
                row["fix"],
                "fix watch.json or restore.json in the registry, then rerun agentctl tabs check",
                "{tag}: {manifest}"
            );
            assert!(
                !manifest.to_string().contains(marker),
                "{tag}: {marker} rode into the manifest: {manifest}"
            );
        }
        let _ = fs::remove_dir_all(&registry);
    }
    #[test]
    fn the_probe_takes_no_misfiled_or_foreign_boot_report() {
        // #3437 review: the probe applied only the registry proof,
        // and an explicit report_dir used to count outright even
        // there, so verify (and the manifest sharing this probe)
        // could judge live lanes against another boot's outcome or
        // the report whichever team wrote last into a shared
        // directory. The strict readers' whole filter answers now.
        let registry = temp_registry("misfiled-report");
        let reports = registry.join("shared-reports");
        fs::create_dir_all(&reports).unwrap();
        let found = config(
            &registry,
            &json!({"schema": "agentctl-restore/v1", "report_dir": reports}).to_string(),
        );
        let options = VerifyOptions {
            state_dir: Some(registry.join("state")),
            ack_timeout_seconds: 1800,
            dismiss_allowlisted: false,
            tab_socket: None,
        };
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let path = reports.join("boot-a.json");
        let own = crate::restore::team_key(&registry);
        let probe = |document: Value| {
            fs::write(&path, document.to_string()).unwrap();
            let host = CountingHost {
                runs: std::cell::Cell::new(0),
            };
            collect_team_probe_snapshot(&client, &registry, &host, &found, &options)
                .unwrap()
                .boot_report
        };
        let document = |extra: Value| {
            let mut report = json!({
                "schema": "agentctl-restore-report/v1", "boot_id": "boot-a",
                "registry_id": own, "complete": true,
                "agents": [{"name": "theirs", "action": "revived"}],
            });
            for (key, value) in extra.as_object().unwrap() {
                if value.is_null() {
                    report.as_object_mut().unwrap().remove(key);
                } else {
                    report[key] = value.clone();
                }
            }
            report
        };
        assert_eq!(
            probe(document(json!({"boot_id": "boot-b"}))),
            None,
            "a report naming another boot counted from this boot's file"
        );
        assert_eq!(
            probe(document(json!({"epoch": {"boot_id": "boot-b"}}))),
            None,
            "an epoch naming another boot counted"
        );
        assert_eq!(
            probe(document(json!({"boot_id": Value::Null}))),
            None,
            "a report naming no boot counted"
        );
        assert_eq!(
            probe(document(json!({"registry_id": "another-team"}))),
            None,
            "another team's report counted through the shared directory"
        );
        let accepted = probe(document(json!({}))).expect("this registry's own report");
        assert_eq!(accepted["boot_id"], "boot-a");
        let _ = fs::remove_dir_all(&registry);
    }
}
