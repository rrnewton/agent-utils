//! Bring a coordinator team back after the host restarts, in one idempotent command.
//!
//! `agentctl restore` runs these steps in order and writes what each one did to a JSON report
//! named for the boot:
//!
//! 1. Hold `<registry>/.restore.lock`, so a boot unit and a manual run never overlap: the
//!    second real run waits for the first, then finds its completed report. A dry run only
//!    try-locks it and refuses by name while a restore holds it (#2893), so a diagnostic
//!    never parks behind a hung restore or plans from records a live one is rewriting.
//! 2. Replay this epoch's recorded report when it already says the restore completed. The
//!    epoch is the kernel boot plus the user manager's identity (#1405), so a user-manager
//!    restart in the same boot runs a real restore instead of replaying the old report.
//! 3. Run each lane's slot manager once per wrkslots project it covers (`wrkslots image
//!    status` in the restore project and in every distinct project recorded by a slotted
//!    agent, through the manager that agent's record settled on), which remounts every
//!    image-backed slot before any agent starts in one. The Eden restart, the reboot
//!    hold, the bind check, the transfer and the hold's release ask that same manager.
//! 4. Wait for the Herdr server to answer. A dry run's readiness gate samples it once and
//!    never waits for the configured interval, as it already does for the certificate;
//!    planning against a live Herdr queries it more, but a down one is not probed again.
//! 5. Revive the coordinator from its launch spec, then register its new pane in every other
//!    registry that names it (for example a chat bridge's).
//! 6. Revive every other dead agent one at a time with a startup delay; promote a live
//!    `launch_failed` record; record every refusal with its reason.
//! 7. `systemctl --user reset-failed` and `start` each configured unit (the chat bridge).
//! 8. Queue one deterministic recovery notice for the coordinator, once per epoch.
//!
//! A live harness is skipped and a published revive is never repeated, so a rerun only does
//! what is still missing. The configuration is `<registry>/restore.json`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::agent::{AgentError, DrainOptions, SendKind};
use crate::profiles::UnknownKeys;
use crate::subagents::{
    composed_custody_from_row, merge_retired, name_composed_in_error, name_custody_in_result,
    queue_drain_row_ok, read_regular_file, read_regular_file_up_to, token_marker,
    trim_reported_orphan_custody, unrestored_ids, AdoptOptions, ComposedCustody, CustodyJudgement,
    ManagedAgents, ManagedApi, ReportedOrphanCustody, RetiredJournal, StopOptions,
    INFLIGHT_BOUND_SECONDS,
};
use crate::team_verify::{pin_for, Pin};

/// File name of the restore configuration inside the agent registry.
pub const CONFIG_FILE: &str = "restore.json";
/// Schema of the restore configuration.
pub const CONFIG_SCHEMA: &str = "agentctl-restore/v1";
/// Schema of the per-boot report.
pub const REPORT_SCHEMA: &str = "agentctl-restore-report/v1";
/// Watch settings file inside the registry, loaded when the watch starts (#1145).
pub const WATCH_CONFIG_FILE: &str = "watch.json";
/// Schema of the watch configuration.
pub const WATCH_CONFIG_SCHEMA: &str = "agentctl-watch/v1";
/// Keys whose home is `watch.json`; still read from `restore.json` as fallback.
pub const WATCH_KEYS: [&str; 6] = [
    "duties",
    "herdr_unit",
    "timers",
    "bare_shell_grace_seconds",
    "close_bare_shells",
    "daily_turnover_source_max_age_seconds",
];
/// File a watch daemon writes at pass start and heartbeats while it runs (#1900):
/// a standalone `pass-progress.json` in its state directory. Older builds ignore it.
pub(crate) const PASS_PROGRESS_FILE: &str = "pass-progress.json";
/// Schema of `pass-progress.json`.
pub(crate) const PASS_PROGRESS_SCHEMA: &str = "agentctl-watch-progress/v1";

/// A watch daemon's progress (#1900, #1914): written at daemon start, before any
/// pass, and a background thread keeps `heartbeat_at` advancing (every 5 s) until
/// this is dropped, so a services health check can prove a daemon that is still
/// in startup, waiting on a lock, or in a long first pass is alive instead of
/// waiting for a pass to complete. `phase` is `starting` until `begin` records
/// the first pass, then `pass`; `daemon_started_at` is when this process's
/// heartbeat began and `pass_started_at` carries it until a pass begins.
/// Best-effort: a failed write is never a watch failure.
pub(crate) struct PassProgress {
    path: Option<PathBuf>,
    daemon_started: f64,
    pass_started: std::sync::Arc<std::sync::Mutex<f64>>,
    phase: std::sync::Arc<std::sync::Mutex<&'static str>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PassProgress {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        let daemon_started = unix_now();
        let pass_started = std::sync::Arc::new(std::sync::Mutex::new(daemon_started));
        let phase = std::sync::Arc::new(std::sync::Mutex::new("starting"));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = path.as_ref().map(|path| {
            Self::write(
                path,
                daemon_started,
                daemon_started,
                daemon_started,
                "starting",
            );
            let thread_pass_started = pass_started.clone();
            let thread_phase = phase.clone();
            let thread_stop = stop.clone();
            let thread_path = path.clone();
            std::thread::spawn(move || {
                while !thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for _ in 0..20 {
                        if thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    let at = *thread_pass_started
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    let phase = *thread_phase
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    Self::write(&thread_path, daemon_started, at, unix_now(), phase);
                }
            })
        });
        Self {
            path,
            daemon_started,
            pass_started,
            phase,
            stop,
            thread,
        }
    }

    /// Record that a pass began at `at` (seconds since the epoch, the caller's clock).
    pub(crate) fn begin(&self, at: f64) {
        *self
            .pass_started
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = at;
        *self
            .phase
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = "pass";
        if let Some(path) = &self.path {
            Self::write(path, self.daemon_started, at, at, "pass");
        }
    }

    fn write(
        path: &Path,
        daemon_started_at: f64,
        pass_started_at: f64,
        heartbeat_at: f64,
        phase: &str,
    ) {
        let report = json!({
            "schema": PASS_PROGRESS_SCHEMA,
            "daemon_started_at": daemon_started_at,
            "pass_started_at": pass_started_at,
            "heartbeat_at": heartbeat_at,
            "phase": phase,
        });
        let _ = write_report(path, &report);
    }
}

impl Drop for PassProgress {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The `pass-progress.json` path for `agentctl watch` with state directory
/// `state_dir` (its default when `None`), beside its `health.json`.
pub(crate) fn watch_progress_path(state_dir: &Option<PathBuf>) -> Option<PathBuf> {
    let directory = state_dir.clone().or_else(|| {
        default_report_dir().and_then(|dir| dir.parent().map(|parent| parent.join("watch")))
    })?;
    Some(directory.join(PASS_PROGRESS_FILE))
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// Per-duty switches for `agentctl watch` (#1145 Phase 1).
pub const DUTY_NAMES: [&str; 8] = [
    "notify",
    "status_requests",
    "tab_hygiene",
    "unit_repair",
    "herdr",
    "slot_images",
    "restore_check",
    "queue_drain",
];

/// Parse one `--duty NAME=on|off` override; unknown names refused.
pub fn parse_duty_override(spec: &str) -> Result<(String, bool)> {
    let (name, value) = spec
        .split_once('=')
        .ok_or_else(|| fail(format!("duty override {spec:?} is not NAME=on|off")))?;
    if !DUTY_NAMES.contains(&name) {
        return Err(fail(format!(
            "unknown duty {name:?}; duties are {}",
            DUTY_NAMES.join(", ")
        )));
    }
    match value {
        "on" => Ok((name.to_owned(), true)),
        "off" => Ok((name.to_owned(), false)),
        _ => Err(fail(format!(
            "duty override {spec:?}: value must be on or off"
        ))),
    }
}

/// Watch duties, each defaulting on (today's behaviour). Unknown keys refused.
/// `status_requests` is accepted but owned by the notifier (`watch-agents`) in
/// Phase 1: it gates nothing `watch` itself does yet.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WatchDuties {
    /// Coordinator alerting about unrepaired findings.
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Status-request pages; notifier-owned in Phase 1 (see type docs).
    #[serde(default = "default_true")]
    pub status_requests: bool,
    /// Canonical tab order and bare-shell closing.
    #[serde(default = "default_true")]
    pub tab_hygiene: bool,
    /// Reset/start configured units and restart/start timers.
    #[serde(default = "default_true")]
    pub unit_repair: bool,
    /// Herdr server check and start of `herdr_unit`.
    #[serde(default = "default_true")]
    pub herdr: bool,
    /// Slot image status/remount.
    #[serde(default = "default_true")]
    pub slot_images: bool,
    /// This boot's restore report check.
    #[serde(default = "default_true")]
    pub restore_check: bool,
    /// Typing queued prompts and stale-queue findings.
    #[serde(default = "default_true")]
    pub queue_drain: bool,
}
impl Default for WatchDuties {
    fn default() -> Self {
        Self {
            notify: true,
            status_requests: true,
            tab_hygiene: true,
            unit_repair: true,
            herdr: true,
            slot_images: true,
            restore_check: true,
            queue_drain: true,
        }
    }
}
impl WatchDuties {
    /// Whether duty `name` is on.
    pub fn enabled(&self, name: &str) -> bool {
        match name {
            "notify" => self.notify,
            "status_requests" => self.status_requests,
            "tab_hygiene" => self.tab_hygiene,
            "unit_repair" => self.unit_repair,
            "herdr" => self.herdr,
            "slot_images" => self.slot_images,
            "restore_check" => self.restore_check,
            "queue_drain" => self.queue_drain,
            _ => false,
        }
    }
    /// Apply one `NAME=on|off` override.
    pub fn apply_override(&mut self, spec: &str) -> Result<()> {
        let (name, on) = parse_duty_override(spec)?;
        match name.as_str() {
            "notify" => self.notify = on,
            "status_requests" => self.status_requests = on,
            "tab_hygiene" => self.tab_hygiene = on,
            "unit_repair" => self.unit_repair = on,
            "herdr" => self.herdr = on,
            "slot_images" => self.slot_images = on,
            "restore_check" => self.restore_check = on,
            "queue_drain" => self.queue_drain = on,
            _ => unreachable!(),
        }
        Ok(())
    }
    /// Duties as a JSON object for `health.json`.
    pub fn as_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// `<registry>/watch.json` (schema `agentctl-watch/v1`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct WatchFile {
    schema: String,
    #[serde(default)]
    duties: Option<WatchDuties>,
    #[serde(default)]
    herdr_unit: Option<String>,
    #[serde(default)]
    timers: Option<Vec<TimerWatch>>,
    #[serde(default)]
    bare_shell_grace_seconds: Option<u64>,
    #[serde(default)]
    close_bare_shells: Option<bool>,
    #[serde(default)]
    daily_turnover_source_max_age_seconds: Option<u64>,
}

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// Another registry that names the coordinator, such as a chat bridge's.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct AlsoRegistered {
    /// The other agent registry directory.
    pub registry: PathBuf,
    /// The coordinator's name in that registry.
    pub name: String,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

/// A timer the watch keeps firing.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TimerWatch {
    /// The user timer unit, for example `health-tick.timer`.
    pub unit: String,
    /// Alarm when the timer last fired longer ago than this many seconds.
    pub max_age_seconds: u64,
    /// Restart this timer even when an operator has stopped it (default false:
    /// an inactive timer is a deliberate stop, reported once and never started
    /// by the watch; #1277 watch-honour-stopped-timer).
    #[serde(default)]
    pub repair_stopped: bool,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

/// One scheduled command from the team spec (#743): `agentctl install-units
/// --scheduled` renders it as a persistent `agentctl-scheduled-NAME.service` plus
/// `.timer` user unit pair, so a team's periodic job survives a reboot instead of
/// living in a `systemd-run` transient.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ScheduledUnit {
    /// Slug naming the unit pair (lowercase letters, digits, hyphens).
    pub name: String,
    /// systemd `OnCalendar=` value, for example `daily` or `Mon 06:00`.
    pub on_calendar: String,
    /// The command the timer runs, as an argv whose first element is absolute.
    pub command: Vec<String>,
    /// `TimeoutStartSec=` for the oneshot, in seconds: long enough for a cold
    /// snapshot build plus per-unit health windows on a turnover entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_start_seconds: Option<u64>,
    /// `Environment=` pairs the service needs, such as PATH, HOME and a
    /// designed notify identity (`AGENTCTL_AGENT`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub environment: std::collections::BTreeMap<String, String>,
    /// Units this service is ordered after (`After=`), such as the local
    /// mirror sync job a turnover must not race.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// Exit codes systemd counts as success (`SuccessExitStatus=`): a
    /// turnover's 0 and 74 are both completed outcomes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub success_exit_status: Vec<i32>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

/// Whether `value` is a calendar schedule systemd can take literally: one line of
/// letters, digits, and the punctuation calendar syntax uses, with no specifier,
/// quote, or command separator.
pub(crate) fn calendar_schedule(value: &str) -> bool {
    // `_` and `+` appear in timezone names (`America/New_York`,
    // `Etc/GMT+5`); `/` separates the area from the locality.
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" -,.:/*_+".contains(&byte))
}

fn default_startup_delay() -> u64 {
    20
}

fn default_herdr_wait() -> u64 {
    300
}

fn default_bare_shell_grace() -> u64 {
    600
}

fn default_true() -> bool {
    true
}

/// `<registry>/restore.json`. An unknown top-level key is warned about and ignored rather than
/// refused (see [`RestoreConfig::load`]), so a key a newer agentctl adds never stops an older one
/// restoring the registry; keys inside `also_registered` and `timers` entries stay strict.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RestoreConfig {
    /// Always `agentctl-restore/v1`.
    pub schema: String,
    /// The coordinator's name in this registry; revived first.
    #[serde(default)]
    pub coordinator: Option<String>,
    /// Other registries that name the coordinator.
    #[serde(default)]
    pub also_registered: Vec<AlsoRegistered>,
    /// User units to reset and start right after the Herdr wait (and any
    /// `herdr_unit` start), before any agent revive (#1975). A unit named
    /// here must tolerate dead lanes; restore cannot prove that.
    #[serde(default)]
    pub early_units: Vec<String>,
    /// User units to reset and start after the agents, for example the chat bridge.
    #[serde(default)]
    pub units: Vec<String>,
    /// Registered names restore leaves alone and does not count, for example a stale record.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Desired state (#742): when present, only these agents (plus the coordinator) are
    /// restored; every other registered name stays retired, for example finished lanes.
    /// When absent, the desired set is registry-derived (#1129): every record that was
    /// running at shutdown, with `exclude` as the only hand-kept control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
    /// User certificate file that must exist before any agent can start (#742): restore
    /// checks it first and, when missing, names the fetch command instead of reviving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_file: Option<PathBuf>,
    /// Command that fetches the user certificate, printed verbatim when it is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_fetch: Option<String>,
    /// Seconds to wait for a usable user certificate before reviving nothing
    /// (#1137; default: `herdr_wait_seconds`). At boot the certificate is
    /// often renewed moments after the restore unit starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_wait_seconds: Option<u64>,
    /// Expected Herdr version (#742): restore reports a mismatch against the version
    /// the configured Herdr binary prints, so an in-place update cannot lie silently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_version: Option<String>,
    /// Seconds between two lane launches (default 20).
    #[serde(default = "default_startup_delay")]
    pub startup_delay_seconds: u64,
    /// Seconds to wait for the Herdr server (default 300).
    #[serde(default = "default_herdr_wait")]
    pub herdr_wait_seconds: u64,
    /// Directory for per-boot reports (default `REGISTRY/restore/reports`).
    #[serde(default)]
    pub report_dir: Option<PathBuf>,
    /// The unit that runs the Herdr server, which the watch starts when Herdr is down.
    #[serde(default)]
    pub herdr_unit: Option<String>,
    /// Timers the watch keeps firing.
    #[serde(default)]
    pub timers: Vec<TimerWatch>,
    /// Scheduled commands `install-units --scheduled` renders as persistent
    /// timer/service user unit pairs (#743).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scheduled: Vec<ScheduledUnit>,
    /// Seconds an unclaimed bare shell may idle before the watch closes it
    /// (workspace hygiene; default 600).
    #[serde(default = "default_bare_shell_grace")]
    pub bare_shell_grace_seconds: u64,
    /// Whether the watch closes idle bare shells at all (default true;
    /// hand-opened shells are included when true).
    #[serde(default = "default_true")]
    pub close_bare_shells: bool,
    /// Longest age, in seconds, of the commit the daily turnover's source
    /// names before the watch reports it (#3083). Absent (the default)
    /// judges no age and runs no Git probe: a feed that froze and a quiet
    /// repository look alike from a committer time, so only the operator
    /// who knows the repository's cadence can name a bound, as a timer's
    /// `max_age_seconds` is named per timer. Home is `watch.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_turnover_source_max_age_seconds: Option<u64>,
    /// Optional per-lane resume brief template (#1131): rendered once per
    /// revived or promoted lane and queued under a per-epoch message ID.
    /// Variables are double-curly-braced names drawn only from the facts
    /// restore knows (see the resume-brief variable list); an unknown one
    /// refuses the configuration at load. Absent or blank means no briefs,
    /// exactly as before this key existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_brief: Option<String>,
    /// Watch duties (#1145 Phase 1); home is `watch.json`, read here as fallback.
    #[serde(default)]
    pub duties: WatchDuties,
    /// Top-level keys this build does not know, named in a warning and otherwise ignored.
    #[serde(flatten)]
    pub(crate) unknown: UnknownKeys,
}

/// One configuration file's text, or `None` when nothing stands
/// there (#3437 review). The custody reader's terms, since these
/// files are reached by commands that run no restore at all: a
/// pipe at `restore.json` used to block `team act --enqueue-only`,
/// a terminal replay and even the invalid-id refusal, because the
/// preparation that loads it runs before the ledger and only its
/// error is held back. A dangling link refuses by name too, rather
/// than reading as an empty configuration.
pub(crate) fn read_config_text(path: &Path) -> Result<Option<String>> {
    let bytes = read_regular_file(path)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    bytes
        .map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))
        })
        .transpose()
}

impl RestoreConfig {
    /// Every configured team unit, early units first and a name kept
    /// only once (#1975). Restore starts each list as written; every
    /// other reader (watch repair, verify, manifest, driver) uses
    /// this set, so an early-only unit keeps its configured facts.
    #[must_use]
    pub fn configured_units(&self) -> Vec<String> {
        let mut units = Vec::new();
        for unit in self.early_units.iter().chain(&self.units) {
            if !units.contains(unit) {
                units.push(unit.clone());
            }
        }
        units
    }

    /// Read and validate `<registry>/restore.json`; an absent file is an empty configuration.
    pub fn load(registry: &Path) -> Result<Self> {
        Self::load_inner(registry, true)
    }

    /// [`Self::load`] without the unknown-keys warning, for the
    /// headless wrapper's periodic reload (#2733): a warning every
    /// tick from every wrapper says nothing the commands that load
    /// the same file loudly have not said.
    pub(crate) fn load_quiet(registry: &Path) -> Result<Self> {
        Self::load_inner(registry, false)
    }

    fn load_inner(registry: &Path, warn_unknown: bool) -> Result<Self> {
        let path = registry.join(CONFIG_FILE);
        match read_config_text(&path)? {
            Some(text) => Self::parse(&text, &path, warn_unknown),
            None => Ok(Self::empty()),
        }
    }

    /// Parse and validate one `restore.json` document already read.
    pub(crate) fn parse(text: &str, path: &Path, warn_unknown: bool) -> Result<Self> {
        let config: Self = serde_json::from_str(text)
            .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
        let unknown = config.unknown_paths();
        if warn_unknown && !unknown.is_empty() {
            eprintln!(
                "agentctl: warning: {} has key(s) this agentctl does not know: {}; ignoring \
                 them (a newer agentctl may use them)",
                path.display(),
                unknown.join(", ")
            );
        }
        config.validate(path)?;
        Ok(config)
    }

    /// Parse one `watch.json` document: its schema, no unknown key,
    /// and every value of the type its key takes. What the values may
    /// name (a plain unit, a `.timer`) is [`Self::validate`] on the
    /// effective configuration, as in [`Self::load_for_watch`].
    fn parse_watch(text: &str, path: &Path) -> Result<WatchFile> {
        let watch: WatchFile = serde_json::from_str(text)
            .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
        if watch.schema != WATCH_CONFIG_SCHEMA {
            return Err(fail(format!(
                "invalid {} (schema must be {WATCH_CONFIG_SCHEMA})",
                path.display()
            )));
        }
        Ok(watch)
    }

    /// Take the watch keys `keys` names from `watch`. Presence comes
    /// from the raw document, so a key set to null in `watch.json`
    /// still answers for itself where null is a value.
    fn apply_watch(&mut self, watch: WatchFile, keys: &[&str]) {
        if keys.contains(&"duties") {
            if let Some(duties) = watch.duties {
                self.duties = duties;
            }
        }
        if keys.contains(&"herdr_unit") {
            self.herdr_unit = watch.herdr_unit;
        }
        if keys.contains(&"timers") {
            if let Some(timers) = watch.timers {
                self.timers = timers;
            }
        }
        if keys.contains(&"bare_shell_grace_seconds") {
            if let Some(seconds) = watch.bare_shell_grace_seconds {
                self.bare_shell_grace_seconds = seconds;
            }
        }
        if keys.contains(&"close_bare_shells") {
            if let Some(close) = watch.close_bare_shells {
                self.close_bare_shells = close;
            }
        }
        if keys.contains(&"daily_turnover_source_max_age_seconds") {
            if let Some(seconds) = watch.daily_turnover_source_max_age_seconds {
                self.daily_turnover_source_max_age_seconds = Some(seconds);
            }
        }
    }

    /// Effective configuration: `restore.json` plus `watch.json`
    /// (#1145). `watch.json` wins per key; a watch key set in both
    /// files is refused naming both paths; keys only in
    /// `restore.json` still work with one warning naming the command
    /// that moves them. `watch` loads it when it starts and `restore`
    /// reads it too (#3071): restore starts `herdr_unit` and follows
    /// the tab duty, the bare-shell switch and the grace, so a
    /// setting that moved home must not change what a boot does. A
    /// `watch.json` that cannot be read therefore refuses a restore
    /// as a broken `restore.json` does, rather than closing tabs
    /// under defaults an operator turned off.
    pub fn load_for_watch(registry: &Path) -> Result<Self> {
        Self::load_for_watch_warnings(registry, true)
    }

    /// [`Self::load_for_watch`] without the migration warning, for a
    /// caller that already had its loud load, or must not warn at
    /// all on a start or a watcher pass.
    pub(crate) fn load_for_watch_quiet(registry: &Path) -> Result<Self> {
        Self::load_for_watch_warnings(registry, false)
    }

    fn load_for_watch_warnings(registry: &Path, warn: bool) -> Result<Self> {
        let restore_path = registry.join(CONFIG_FILE);
        let watch_path = registry.join(WATCH_CONFIG_FILE);
        // Each file is read once, on the config reader's terms
        // (#3437 review): asking which watch keys a file holds used
        // to be a second plain read of both files, so fixing the
        // loaders alone would have left the pipe hanging here.
        let keys_in = |text: Option<&str>| -> Vec<&'static str> {
            let Some(Ok(doc)) = text.map(serde_json::from_str::<Value>) else {
                return Vec::new();
            };
            WATCH_KEYS
                .iter()
                .copied()
                .filter(|k| doc.get(*k).is_some())
                .collect()
        };
        let restore_text = read_config_text(&restore_path)?;
        let restore_keys = keys_in(restore_text.as_deref());
        let mut config = match &restore_text {
            Some(text) => Self::parse(text, &restore_path, warn)?,
            None => Self::empty(),
        };
        let watch_text = read_config_text(&watch_path)?;
        let Some(watch_text) = watch_text else {
            if warn && !restore_keys.is_empty() {
                eprintln!("agentctl: warning: watch settings ({}) are in {}; their home is now {} (schema {WATCH_CONFIG_SCHEMA}); agentctl restore --migrate-watch-settings previews the move for this registry, and --apply makes it", restore_keys.join(", "), restore_path.display(), watch_path.display());
            }
            return Ok(config);
        };
        let watch_keys = keys_in(Some(&watch_text));
        for key in &watch_keys {
            if restore_keys.contains(key) {
                return Err(fail(format!("{key} is set in both {} and {}; keep it in one file ({WATCH_CONFIG_FILE} is its home; agentctl restore --migrate-watch-settings drops an identical copy and refuses differing values)", watch_path.display(), restore_path.display())));
            }
        }
        if warn && !restore_keys.is_empty() {
            eprintln!("agentctl: warning: watch settings ({}) are in {}; their home is now {} (schema {WATCH_CONFIG_SCHEMA}); agentctl restore --migrate-watch-settings previews the move for this registry, and --apply makes it", restore_keys.join(", "), restore_path.display(), watch_path.display());
        }
        let watch = Self::parse_watch(&watch_text, &watch_path)?;
        config.apply_watch(watch, &watch_keys);
        config.validate(&watch_path)?;
        Ok(config)
    }

    /// The dotted paths of the keys this build does not know, at the top and inside each of
    /// `also_registered`, `scheduled` and `timers` (#809 chat-bridge-json-forward-compat), sorted.
    fn unknown_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.unknown.keys().cloned().collect();
        for (index, entry) in self.also_registered.iter().enumerate() {
            paths.extend(
                entry
                    .unknown
                    .0
                    .keys()
                    .map(|key| format!("also_registered[{index}].{key}")),
            );
        }
        for (index, entry) in self.scheduled.iter().enumerate() {
            paths.extend(
                entry
                    .unknown
                    .0
                    .keys()
                    .map(|key| format!("scheduled[{index}].{key}")),
            );
        }
        for (index, timer) in self.timers.iter().enumerate() {
            paths.extend(
                timer
                    .unknown
                    .0
                    .keys()
                    .map(|key| format!("timers[{index}].{key}")),
            );
        }
        paths.sort();
        paths
    }

    /// Resolve a configured coordinator that is a live rename alias of the
    /// designated agent to the agent's current name (#1777), so a renamed
    /// coordinator does not make restore refuse its own configuration.
    /// Anything else is left for [`Self::follow_designation`] to judge.
    pub fn resolve_coordinator_alias<A: ManagedApi + ?Sized>(
        &mut self,
        manager: &ManagedAgents<'_, A>,
        designated: Option<&str>,
    ) {
        if let (Some(named), Some(current)) = (&self.coordinator, designated) {
            if let Ok(resolved) = manager.canonical_name(named) {
                if resolved == current {
                    self.coordinator = Some(resolved);
                }
            }
        }
    }

    /// Take the registry's designated coordinator (`agentctl coordinator set`) when
    /// `restore.json` names none. A `restore.json` coordinator that disagrees with it, or a
    /// designated coordinator that `exclude` lists, is an error, and the configuration keeps its
    /// own coordinator (or none), so a caller can report the problem and carry on.
    pub fn follow_designation(&mut self, designated: Option<String>) -> Result<()> {
        match (&self.coordinator, designated) {
            (None, Some(designated)) if self.exclude.contains(&designated) => Err(fail(format!(
                "{CONFIG_FILE} excludes {designated:?}, the designated coordinator"
            ))),
            (None, designated) => {
                self.coordinator = designated;
                Ok(())
            }
            (Some(named), Some(designated)) if *named != designated => Err(fail(format!(
                "{CONFIG_FILE} names coordinator {named:?} but the registry designates \
                 {designated:?}; make them agree (agentctl coordinator set {named}), or drop the \
                 coordinator key from {CONFIG_FILE}"
            ))),
            _ => Ok(()),
        }
    }
}

/// Make `config` follow the registry's coordinator designation, or say
/// why it cannot. A designation that cannot be read, or that disagrees
/// with `restore.json`, never stops `restore`, `watch`, or `tabs`
/// (list, apply, check, or enable): they go on with `restore.json`'s
/// own coordinator and report the problem (#2733). Generic over the
/// client so tests drive the same code the commands run.
pub(crate) fn designation_problem<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &mut RestoreConfig,
) -> Option<String> {
    let manager = match ManagedAgents::new(client, registry) {
        Ok(manager) => manager,
        Err(error) => {
            return Some(format!(
                "the coordinator designation is unreadable: {error}"
            ));
        }
    };
    let designated = match manager.designated_coordinator() {
        Ok(designated) => designated,
        Err(error) => {
            return Some(format!(
                "the coordinator designation is unreadable: {error}"
            ));
        }
    };
    config.resolve_coordinator_alias(&manager, designated.as_deref());
    config
        .follow_designation(designated)
        .err()
        .map(|error| error.to_string())
}

/// The protected coordinators (#2733): the configured coordinator
/// (restore.json's, after designation following) and the registry's
/// designated coordinator, resolved by token. When the two disagree
/// — or `exclude` lists the designated name — both are protected, so
/// a confused configuration never exposes either to a close, a
/// stale-tail heal, or a retire offer. The one set the planner, the
/// viewer heals, the restore sweeps and gardening all judge by.
pub(crate) fn protected_coordinators<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    config: &RestoreConfig,
) -> std::collections::BTreeSet<String> {
    let mut candidates = std::collections::BTreeSet::new();
    if let Some(name) = &config.coordinator {
        candidates.insert(name.clone());
    }
    if let Ok(Some(name)) = manager.designated_coordinator() {
        candidates.insert(name);
    }
    candidates
}

/// [`protected_coordinators`] for a caller holding no config (the
/// headless wrapper's periodic viewer ensure, #2733): load
/// `restore.json` quietly, follow the designation as the commands
/// do, and judge by the same set. An unreadable or invalid config
/// is an error, never an empty one: the other commands refuse that
/// file, and a restore-only coordinator must not lose protection
/// to a periodic tick that guessed the set.
pub(crate) fn protected_coordinators_in_registry<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
) -> Result<std::collections::BTreeSet<String>> {
    let mut config = RestoreConfig::load_quiet(registry)?;
    let _ = designation_problem(client, registry, &mut config);
    Ok(protected_coordinators(manager, &config))
}

impl RestoreConfig {
    fn empty() -> Self {
        Self {
            schema: CONFIG_SCHEMA.to_owned(),
            coordinator: None,
            also_registered: Vec::new(),
            early_units: Vec::new(),
            units: Vec::new(),
            exclude: Vec::new(),
            agents: None,
            certificate_file: None,
            certificate_fetch: None,
            certificate_wait_seconds: None,
            herdr_version: None,
            startup_delay_seconds: default_startup_delay(),
            herdr_wait_seconds: default_herdr_wait(),
            report_dir: None,
            herdr_unit: None,
            timers: Vec::new(),
            scheduled: Vec::new(),
            bare_shell_grace_seconds: default_bare_shell_grace(),
            close_bare_shells: default_true(),
            daily_turnover_source_max_age_seconds: None,
            resume_brief: None,
            duties: WatchDuties::default(),
            unknown: UnknownKeys::default(),
        }
    }

    fn validate(&self, path: &Path) -> Result<()> {
        let invalid = |detail: &str| fail(format!("invalid {} ({detail})", path.display()));
        if self.schema != CONFIG_SCHEMA {
            return Err(invalid("schema must be agentctl-restore/v1"));
        }
        if self
            .coordinator
            .as_deref()
            .is_some_and(|name| !agent_name(name))
        {
            return Err(invalid("coordinator is not an agent name"));
        }
        if self
            .exclude
            .iter()
            .any(|name| !agent_name(name) || self.coordinator.as_deref() == Some(name.as_str()))
        {
            return Err(invalid("exclude names agents, and never the coordinator"));
        }
        if let Some(agents) = self.agents.as_ref() {
            if agents.iter().any(|name| !agent_name(name)) {
                return Err(invalid("agents names agents"));
            }
        }
        if self
            .also_registered
            .iter()
            .any(|other| !agent_name(&other.name) || !other.registry.is_absolute())
        {
            return Err(invalid(
                "also_registered needs an absolute registry and an agent name",
            ));
        }
        if self
            .early_units
            .iter()
            .chain(&self.units)
            .chain(self.herdr_unit.iter())
            .chain(self.timers.iter().map(|timer| &timer.unit))
            .any(|unit| !unit_name(unit))
        {
            return Err(invalid("a unit name is not a plain systemd unit name"));
        }
        if self
            .timers
            .iter()
            .any(|timer| !timer.unit.ends_with(".timer") || timer.max_age_seconds == 0)
        {
            return Err(invalid(
                "timers need a .timer unit and a positive max_age_seconds",
            ));
        }
        if self.daily_turnover_source_max_age_seconds == Some(0) {
            return Err(invalid(
                "daily_turnover_source_max_age_seconds is positive, or absent for no age check",
            ));
        }
        let mut scheduled_names = std::collections::BTreeSet::new();
        for entry in &self.scheduled {
            if !agent_name(&entry.name) || !scheduled_names.insert(&entry.name) {
                return Err(invalid("scheduled entries need unique agent-style names"));
            }
            if !calendar_schedule(&entry.on_calendar) {
                return Err(invalid(
                    "scheduled on_calendar is not a plain calendar schedule",
                ));
            }
            let Some(program) = entry.command.first() else {
                return Err(invalid("scheduled command must not be empty"));
            };
            if !Path::new(program).is_absolute()
                || entry.command.iter().any(|argument| {
                    argument.is_empty()
                        || argument
                            .chars()
                            .any(|c| c.is_control() || c == '\n' || c == '\r')
                })
            {
                return Err(invalid(
                    "scheduled command needs an absolute program and plain arguments",
                ));
            }
            if entry
                .timeout_start_seconds
                .is_some_and(|seconds| seconds == 0 || seconds > 86_400)
            {
                return Err(invalid(
                    "scheduled timeout_start_seconds is between 1 and 86400",
                ));
            }
            if entry.after.iter().any(|unit| !unit_name(unit))
                || entry
                    .success_exit_status
                    .iter()
                    .any(|code| !(0..=255).contains(code))
                || entry.environment.iter().any(|(name, value)| {
                    name.is_empty()
                        || !name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                        || value
                            .chars()
                            .any(|c| c.is_control() || c == '"' || c == '\\')
                })
            {
                return Err(invalid(
                    "scheduled after, success_exit_status and environment must be plain unit names, exit codes 0-255, and NAME=value pairs systemd can carry",
                ));
            }
        }
        if self.startup_delay_seconds > 600
            || self.herdr_wait_seconds > 3600
            || self
                .certificate_wait_seconds
                .is_some_and(|wait| wait > 3600)
        {
            return Err(invalid(
                "startup_delay_seconds is at most 600, herdr_wait_seconds and certificate_wait_seconds at most 3600",
            ));
        }
        if self
            .report_dir
            .as_ref()
            .is_some_and(|dir| !dir.is_absolute())
        {
            return Err(invalid("report_dir must be absolute"));
        }
        if let Some(template) = self.resume_brief.as_deref() {
            resume_brief_variables(template).map_err(|detail| invalid(&detail))?;
        }
        Ok(())
    }
}

/// The only variables a `resume_brief` template may name (#1131): the facts
/// restore itself knows. `report` is the per-boot report's path.
pub(crate) const RESUME_BRIEF_VARIABLES: [&str; 8] = [
    "boot_id",
    "boot_time",
    "finished_at",
    "agent",
    "coordinator",
    "slot",
    "slot_outcome",
    "report",
];

/// Every double-curly-braced variable in a resume-brief template, in order.
///
/// An unclosed opening or a variable outside `RESUME_BRIEF_VARIABLES` is an
/// error naming the variable, so a bad template is refused at configuration
/// load instead of being delivered half-rendered.
pub(crate) fn resume_brief_variables(template: &str) -> std::result::Result<Vec<String>, String> {
    let mut variables = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            return Err("resume_brief has an unclosed {{variable}}".to_owned());
        };
        let name = after[..close].trim();
        if !RESUME_BRIEF_VARIABLES.contains(&name) {
            return Err(format!(
                "resume_brief names unknown variable {{{{{name}}}}}; the variables are {}",
                RESUME_BRIEF_VARIABLES.join(", ")
            ));
        }
        variables.push(name.to_owned());
        rest = &after[close + 2..];
    }
    Ok(variables)
}

/// The resume-brief template in force, when configured and not blank.
pub(crate) fn resume_brief_template(config: &RestoreConfig) -> Option<&str> {
    config
        .resume_brief
        .as_deref()
        .filter(|template| !template.trim().is_empty())
}

fn agent_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && value != "archive"
}

/// A unit name systemctl takes literally: no path, option, or glob.
pub(crate) fn unit_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.starts_with('-')
        && value.contains('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@._-:\\".contains(&byte))
}

/// What a command printed and how it ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandOutcome {
    /// Exit status, or `None` when it could not run or ran out of time.
    pub status: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error, or why the command could not run.
    pub stderr: String,
}

/// One restore epoch (#1405 restore-epoch-manager-restart): the kernel boot
/// plus the systemd user manager running in it. A user-manager restart stops
/// every user unit without changing the boot id, so the boot id alone replays
/// a report recorded before the restart and revives nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreEpoch {
    /// `/proc/sys/kernel/random/boot_id`.
    pub boot_id: String,
    /// The user manager's identity in this boot (`invocation:<id>` from
    /// `user@UID.service`, else `pid:<pid>:<start-ticks>`); `None` when no
    /// manager identity can be read (no systemd, or a test host).
    pub user_manager: Option<String>,
}

impl RestoreEpoch {
    /// The epoch as recorded in a report under `epoch`.
    pub fn as_json(&self) -> Value {
        json!({"boot_id": self.boot_id, "user_manager": self.user_manager})
    }

    /// The epoch a report records. A report written before epochs were
    /// recorded has only its top-level `boot_id`, so its manager identity
    /// reads as unknown rather than as any current manager.
    pub fn from_report(report: &Value) -> Option<Self> {
        if let Some(epoch) = report.get("epoch").filter(|epoch| epoch.is_object()) {
            return Some(Self {
                boot_id: epoch["boot_id"].as_str()?.to_owned(),
                user_manager: epoch["user_manager"].as_str().map(str::to_owned),
            });
        }
        Some(Self {
            boot_id: report["boot_id"].as_str()?.to_owned(),
            user_manager: None,
        })
    }

    /// Whether a recorded report belongs to this epoch and may be replayed.
    /// An unknown manager identity on either side matches only an unknown
    /// one on the other, so a report that cannot prove it was recorded
    /// under this manager is never replayed under a known one.
    pub fn matches_report(&self, report: &Value) -> bool {
        Self::from_report(report).is_some_and(|recorded| recorded == *self)
    }

    /// The epoch's key in a restore message ID (#3039
    /// restore-epoch-message-ids): the first eight characters of the
    /// boot, plus, when the user manager is known, the first twelve hex
    /// of the SHA-256 of the full boot and the manager, NUL-separated.
    /// An unknown manager keeps the boot-only key exactly, so a
    /// manager-less host sees no identity change; a known one gives a
    /// user-manager restart in the same boot (and a boot that merely
    /// shares the first eight characters) identities of its own, so an
    /// earlier epoch's delivered, pending, failed or cancelled item can
    /// never answer for the new epoch's text before its supersede key
    /// runs. The manager identity itself never rides in an ID.
    pub(crate) fn message_key(&self) -> String {
        let boot: String = self.boot_id.chars().take(8).collect();
        let Some(manager) = &self.user_manager else {
            return boot;
        };
        let mut hasher = Sha256::new();
        hasher.update(self.boot_id.as_bytes());
        hasher.update([0]);
        hasher.update(manager.as_bytes());
        format!("{boot}-{}", &format!("{:x}", hasher.finalize())[..12])
    }

    /// The coordinator notice's message ID for this epoch (#3039). A
    /// report that provably belongs to this epoch and records the ID
    /// its notice was queued under wins, so a notice an earlier build
    /// queued under the boot-only ID is still the one verify and the
    /// driver judge; a report from another epoch, or one recording no
    /// usable ID, falls back to this epoch's own key, so an earlier
    /// epoch's processed notice can never acknowledge this one.
    pub(crate) fn notice_message_id(&self, report: Option<&Value>) -> String {
        report
            .filter(|report| self.matches_report(report))
            .and_then(|report| report["notice"]["message_id"].as_str())
            .filter(|id| agent_queue::queue::validate_message_id(id).is_ok())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("restore-{}", self.message_key()))
    }

    /// As [`RestoreEpoch::matches_report`], plus the manager-start proof: a
    /// report written before epochs were recorded (no manager identity)
    /// belongs to this epoch when the current manager had already started
    /// when the report finished, which proves it was written under this
    /// manager. Answers `Miss` when the report finished before this
    /// manager started (a restart has happened since), and
    /// `PredatesKeying` when neither can be proven (start or finish time
    /// unknown), so watch can say so distinctly instead of alarming.
    pub fn legacy_match(&self, report: &Value, manager_started: Option<f64>) -> LegacyMatch {
        let Some(recorded) = Self::from_report(report) else {
            return LegacyMatch::Miss;
        };
        if recorded == *self {
            return LegacyMatch::Matches;
        }
        if recorded.boot_id != self.boot_id {
            return LegacyMatch::Miss;
        }
        if recorded.user_manager.is_some() {
            return if recorded == *self {
                LegacyMatch::Matches
            } else {
                LegacyMatch::Miss
            };
        }
        match (manager_started, report["finished_at"].as_f64()) {
            (Some(started), Some(finished)) if finished > started => LegacyMatch::Matches,
            (Some(started), Some(finished)) if finished < started => LegacyMatch::Miss,
            _ => LegacyMatch::PredatesKeying,
        }
    }
}

/// How a recorded report stands against the current epoch, reports
/// written before manager identity was recorded
/// (written before manager identity was recorded) included.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyMatch {
    /// Proven to belong to this epoch.
    Matches,
    /// A pre-epoch report for this boot that nothing can prove either way.
    PredatesKeying,
    /// A different boot or epoch, or no readable epoch at all.
    Miss,
}

/// A one-shot re-entry wake for a team-driver deadline: run `argv` (an absolute
/// agentctl kick) at `deadline_unix` on the [`Host::now`] clock.
#[derive(Clone, Debug, PartialEq)]
pub struct WakeRequest {
    /// Opaque per-team key (a hash prefix); names no team, host, or person.
    pub team_key: String,
    /// The team's canonical registry directory.
    pub registry: PathBuf,
    /// When the wake must fire, in Unix seconds.
    pub deadline_unix: f64,
    /// The command the wake runs, first element absolute.
    pub argv: Vec<String>,
}

/// How arming a [`WakeRequest`] ended. Anything but `Armed` means the caller
/// must wait resident instead of exiting (team-restore liveness).
#[derive(Clone, Debug, PartialEq)]
pub enum WakeOutcome {
    /// A timer will fire, including one already armed for this deadline.
    Armed {
        /// The transient timer unit that will fire.
        unit: String,
    },
    /// No user manager answers, so no timer can be armed against it.
    NoManager,
    /// This host cannot arm timers (the trait default, used by fakes).
    Unsupported,
    /// Arming was attempted and failed; says why.
    Failed {
        /// Why arming failed.
        detail: String,
    },
}

/// The host facts and effects restore and watch use, injectable for tests.
pub trait Host {
    /// `/proc/sys/kernel/random/boot_id`.
    fn boot_id(&self) -> Result<String>;
    /// The current user manager's identity (see [`RestoreEpoch`]), when one
    /// can be read. Defaults to unknown, which keys the epoch on the boot
    /// alone, exactly as builds before #1405 did.
    fn user_manager_id(&self) -> Option<String> {
        None
    }
    /// When the current user manager started, in Unix seconds, when that
    /// can be read. It is the proof a pre-epoch report was (or was not)
    /// written under this manager (see [`RestoreEpoch::legacy_match`]).
    /// Defaults to unknown.
    fn user_manager_started(&self) -> Option<f64> {
        None
    }
    /// The user manager's `/proc` start ticks (field 22), when a
    /// manager process can be found. This is the single epoch-key
    /// derivation (S3): never systemctl, never btime. The default
    /// scans `/proc` for this uid's `systemd --user` process; test
    /// hosts override it to pin an epoch without a real manager.
    fn manager_start_ticks(&self) -> Option<String> {
        let uid = unsafe { libc::getuid() };
        manager_pid_start(uid)
            .and_then(|id| id.rsplit(':').next().map(str::to_owned))
            .filter(|ticks| !ticks.is_empty())
    }
    /// Whether this process runs in the initial (host) PID namespace.
    /// Scope-creating recovery work requires it; test hosts run there by
    /// default.
    fn in_initial_pid_namespace(&self) -> bool {
        true
    }
    /// The current restore epoch: this boot under its current user manager.
    /// The team driver records it with [`RestoreEpoch::as_json`] and compares
    /// by equality only.
    fn epoch(&self) -> Result<RestoreEpoch> {
        Ok(RestoreEpoch {
            boot_id: self.boot_id()?,
            user_manager: self.user_manager_id(),
        })
    }
    /// The kernel boot time in Unix seconds (`btime` in `/proc/stat`).
    fn boot_time(&self) -> Option<u64>;
    /// Seconds since the Unix epoch.
    fn now(&self) -> f64;
    /// Pause; ended early once termination is requested (`terminated`).
    fn sleep(&self, duration: Duration);
    /// Whether this process was asked to stop (SIGTERM or SIGINT): the watch starts no other pass
    /// (#909 watch-sigterm-stop). Never, unless the host says so.
    fn terminated(&self) -> bool {
        false
    }
    /// Run a program with a deadline, never through a shell.
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome;
    /// Whether `program` isn't installed where this host would run it
    /// from (#3402). A missing tool and a tool that ran and failed
    /// aren't the same fact: an ordinary command owes the first no
    /// line at all, while the second may be exactly what somebody
    /// needs to see. Test hosts answer present, so their recorded
    /// failures keep meaning what they meant.
    fn program_missing(&self, _program: &str) -> bool {
        false
    }
    /// Like [`Host::run`], but a timeout keeps the stdout drained so
    /// far (with `status: None`): for callers that stream complete
    /// records and can salvage the finished ones from a killed
    /// producer (#2758). The default delegates to `run`, whose
    /// timeout discards stdout.
    fn run_partial(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> CommandOutcome {
        self.run(argv, cwd, timeout)
    }
    /// Run a program with `stdin` piped to it (escalation commands read the
    /// incident that way; plain [`Host::run`] gives a null stdin). The default
    /// fails closed, so a fake must opt in before its escalation cases mean
    /// anything.
    fn run_stdin(
        &self,
        _argv: &[String],
        _cwd: Option<&Path>,
        _timeout: Duration,
        _stdin: &str,
    ) -> CommandOutcome {
        CommandOutcome {
            stderr: "this host cannot run a command with stdin".to_owned(),
            ..CommandOutcome::default()
        }
    }
    /// Arm a one-shot timer that runs `request.argv` at its deadline, so a
    /// driver that exits with a pending deadline is woken at it. Arming the
    /// same team and deadline twice is still `Armed`. Default: unsupported.
    fn arm_wake(&self, _request: &WakeRequest) -> WakeOutcome {
        WakeOutcome::Unsupported
    }
}

/// The `systemctl` program every unit operation launches through:
/// `AGENTCTL_SYSTEMCTL` when set (tests point it at a recording
/// fake so no drill ever reaches a real user manager), else the
/// plain name resolved on PATH.
pub fn systemctl_program() -> String {
    resolve_program(
        std::env::var("AGENTCTL_SYSTEMCTL").ok().as_deref(),
        std::env::var_os("AGENTCTL_TEST_HARNESS").is_some(),
        "systemctl",
    )
}

/// The `systemd-run` program wake timers are armed through:
/// `AGENTCTL_SYSTEMD_RUN` when set, else `systemd-run`.
pub fn systemd_run_program() -> String {
    resolve_program(
        std::env::var("AGENTCTL_SYSTEMD_RUN").ok().as_deref(),
        std::env::var_os("AGENTCTL_TEST_HARNESS").is_some(),
        "systemd-run",
    )
}

/// Resolve one launcher program: the explicit seam value wins; under
/// a test harness (`AGENTCTL_TEST_HARNESS` set) an unset seam refuses
/// by resolving to a path that cannot run, so no test can ever reach
/// a real user manager by forgetting the seam.
pub fn resolve_program(seam: Option<&str>, test_harness: bool, default: &str) -> String {
    match seam {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ if test_harness => "/nonexistent/agentctl-test-harness-refusal".to_owned(),
        _ => default.to_owned(),
    }
}

/// Whether `program` resolves to no executable: a path is judged
/// where it stands, and a bare name on PATH, exactly as spawning it
/// would judge both.
pub(crate) fn program_missing(program: &str) -> bool {
    let executable = |path: &Path| {
        fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return !executable(Path::new(program));
    }
    !std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| executable(&directory.join(program)))
    })
}

/// The real host.
pub struct SystemHost;

impl Host for SystemHost {
    fn boot_id(&self) -> Result<String> {
        let text = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_err(|error| fail(format!("cannot read the boot id: {error}")))?;
        let value = text.trim();
        if value.len() == 36
            && value
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            Ok(value.to_owned())
        } else {
            Err(fail("the boot id is malformed"))
        }
    }

    fn boot_time(&self) -> Option<u64> {
        fs::read_to_string("/proc/stat")
            .ok()?
            .lines()
            .find_map(|line| {
                line.strip_prefix("btime ")
                    .and_then(|value| value.trim().parse().ok())
            })
    }

    fn user_manager_id(&self) -> Option<String> {
        // The manager's own unit in the system instance carries a fresh
        // invocation id at every manager start.
        let uid = unsafe { libc::getuid() };
        let outcome = self.run(
            &strings(&[
                &systemctl_program(),
                "show",
                &format!("user@{uid}.service"),
                "--property=InvocationID",
                "--value",
            ]),
            None,
            Duration::from_secs(10),
        );
        if outcome.status == Some(0) {
            let value = outcome.stdout.trim();
            if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Some(format!("invocation:{value}"));
            }
        }
        manager_pid_start(uid)
    }

    fn user_manager_started(&self) -> Option<f64> {
        // Monotonic microseconds since boot, placed on the wall clock
        // with the kernel boot time: no timestamp parsing involved.
        let uid = unsafe { libc::getuid() };
        let outcome = self.run(
            &strings(&[
                &systemctl_program(),
                "show",
                &format!("user@{uid}.service"),
                "--property=ActiveEnterTimestampMonotonic",
                "--value",
            ]),
            None,
            Duration::from_secs(10),
        );
        if outcome.status != Some(0) {
            return None;
        }
        let micros: u64 = outcome.stdout.trim().parse().ok()?;
        if micros == 0 {
            return None;
        }
        Some(self.boot_time()? as f64 + micros as f64 / 1_000_000.0)
    }

    fn in_initial_pid_namespace(&self) -> bool {
        fs::read_to_string("/proc/self/status")
            .is_ok_and(|status| initial_pid_namespace_status(&status))
    }

    fn now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    fn sleep(&self, duration: Duration) {
        // A plain sleep resumes after the signal that sets the termination flag, so the watch
        // slept out its interval through SIGTERM (#909 watch-sigterm-stop).
        crate::agent::sleep_unless_terminated(duration);
    }

    fn terminated(&self) -> bool {
        crate::agent::termination_requested()
    }

    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome {
        run_captured(argv, cwd, timeout, None, false)
    }

    fn program_missing(&self, program: &str) -> bool {
        program_missing(program)
    }

    fn run_partial(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> CommandOutcome {
        run_captured(argv, cwd, timeout, None, true)
    }

    fn run_stdin(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        timeout: Duration,
        stdin: &str,
    ) -> CommandOutcome {
        run_captured(argv, cwd, timeout, Some(stdin), false)
    }

    fn arm_wake(&self, request: &WakeRequest) -> WakeOutcome {
        if request.team_key.is_empty()
            || !request
                .team_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return WakeOutcome::Failed {
                detail: "team key is not a plain unit suffix".to_owned(),
            };
        }
        // No answering bus means no timer can be armed; the caller waits
        // resident, which is always safe, instead of exiting unwoken.
        let probe = self.run(
            &strings(&[&systemctl_program(), "--user", "show-environment"]),
            None,
            Duration::from_secs(15),
        );
        if probe.status != Some(0) {
            return WakeOutcome::NoManager;
        }
        let stem = wake_unit_stem(&request.team_key);
        let timer = format!("{stem}.timer");
        let service = format!("{stem}.service");
        // One wake per team: retiring any previous deadline first is what
        // makes re-arming idempotent instead of cumulative.
        let _ = self.run(
            &strings(&[&systemctl_program(), "--user", "stop", &timer]),
            None,
            Duration::from_secs(30),
        );
        let _ = self.run(
            &strings(&[
                &systemctl_program(),
                "--user",
                "reset-failed",
                &timer,
                &service,
            ]),
            None,
            Duration::from_secs(30),
        );
        let mut argv = wake_argv(request, self.now());
        argv[0] = systemd_run_program();
        let outcome = self.run(&argv, None, Duration::from_secs(30));
        match outcome.status {
            Some(0) => WakeOutcome::Armed { unit: timer },
            _ => WakeOutcome::Failed {
                detail: first_error_lines(&outcome.stderr),
            },
        }
    }
}

/// The transient wake unit stem for one team key; the timer is `{stem}.timer`.
pub(crate) fn wake_unit_stem(team_key: &str) -> String {
    format!("agentctl-team-wake@{team_key}")
}

/// `arg` written so the user manager hands it to the wake command unchanged
/// (#2358 systemd-run-expand-environment-lint).
///
/// The wake timer starts a transient service, whose command line the manager
/// expands when it starts the process: `${NAME}` anywhere and a whole-word
/// `$NAME` become the unit's environment values (an unknown name becomes the
/// empty string) and `$$` becomes `$`. Doubling every `$` makes each one
/// literal on every systemd version, so this needs no probe for
/// `--expand-environment=no` (systemd 254 and later); an older manager still
/// expands a service, so that flag's fallback would not protect the wake
/// command. #2316 systemd-run-expands-environment-in-args settled a
/// service-mode site the same way.
fn manager_literal(arg: &str) -> String {
    arg.replace('$', "$$")
}

/// The `systemd-run` argv that arms `request`, pure so tests pin it exactly.
/// The delay is whole seconds from `now`, at least one: a past deadline
/// still wakes promptly instead of never. The request's executable word
/// stays exact, because it names the program to execute and is not an
/// environment-substitution site; every later argument goes through
/// [`manager_literal`].
pub(crate) fn wake_argv(request: &WakeRequest, now: f64) -> Vec<String> {
    let delay = ((request.deadline_unix - now).ceil() as i64).max(1);
    let mut argv = vec![
        "systemd-run".to_owned(),
        "--user".to_owned(),
        format!("--on-active={delay}s"),
        "--unit".to_owned(),
        wake_unit_stem(&request.team_key),
    ];
    if let Some((executable, arguments)) = request.argv.split_first() {
        argv.push(executable.clone());
        argv.extend(arguments.iter().map(|argument| manager_literal(argument)));
    }
    argv
}

/// The outcome of a timed-out capture (#2758): no status, the
/// did-not-finish stderr, and the drained stdout only for a
/// partial-stdout caller, which salvages complete records from
/// what was drained before the kill. Pure, so the keep/drop
/// decision is unit-tested with no process and no wall clock.
fn timeout_outcome(
    program: &str,
    timeout: Duration,
    drained: Option<(Vec<u8>, bool)>,
    keep_partial_stdout: bool,
) -> CommandOutcome {
    let stdout = if keep_partial_stdout {
        String::from_utf8_lossy(&drained.unwrap_or_default().0).into_owned()
    } else {
        String::new()
    };
    CommandOutcome {
        stdout,
        stderr: format!("{program} did not finish within {}s", timeout.as_secs()),
        ..CommandOutcome::default()
    }
}

fn run_captured(
    argv: &[String],
    cwd: Option<&Path>,
    timeout: Duration,
    stdin: Option<&str>,
    keep_partial_stdout: bool,
) -> CommandOutcome {
    let Some((program, arguments)) = argv.split_first() else {
        return CommandOutcome {
            stderr: "empty command".to_owned(),
            ..CommandOutcome::default()
        };
    };
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return CommandOutcome {
                stderr: format!("cannot run {program}: {error}"),
                ..CommandOutcome::default()
            }
        }
    };
    // Feed stdin from its own thread for the same reason both outputs
    // are drained below: a child that fills a pipe before reading must
    // never deadlock the writer. A broken pipe just ends the feed.
    let stdin_writer = match (stdin, child.stdin.take()) {
        (Some(text), Some(mut pipe)) => {
            let owned = text.to_owned();
            Some(std::thread::spawn(move || {
                let _ = pipe.write_all(owned.as_bytes());
            }))
        }
        _ => None,
    };
    // Drain both pipes while the child runs. Reading only after exit
    // deadlocks a child that fills a pipe buffer, and keeping only a
    // tail of the capture corrupts the documents callers parse from
    // stdout (#1322 slot-bind-status-parse).
    let stdout_reader = child
        .stdout
        .take()
        .map(|mut pipe| std::thread::spawn(move || drain_capped(&mut pipe)));
    let stderr_reader = child
        .stderr
        .take()
        .map(|mut pipe| std::thread::spawn(move || drain_capped(&mut pipe)));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdin_writer.map(|writer| writer.join());
                let stdout = stdout_reader.and_then(|reader| reader.join().ok());
                let _ = stderr_reader.map(|reader| reader.join());
                return timeout_outcome(program, timeout, stdout, keep_partial_stdout);
            }
        }
    };
    let _ = stdin_writer.map(|writer| writer.join());
    let stdout = stdout_reader.and_then(|reader| reader.join().ok());
    let stderr = stderr_reader.and_then(|reader| reader.join().ok());
    let (stdout, stdout_overflow) = stdout.unwrap_or_default();
    let (stderr, stderr_overflow) = stderr.unwrap_or_default();
    if stdout_overflow || stderr_overflow {
        let stream = if stdout_overflow { "stdout" } else { "stderr" };
        return CommandOutcome {
                stderr: format!(
                    "{program} printed more than {MAX_CAPTURED_OUTPUT} bytes on {stream}; output not captured"
                ),
                ..CommandOutcome::default()
            };
    }
    CommandOutcome {
        status: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

/// Whether `/proc/self/status` places this process in the initial PID
/// namespace: `NSpid` lists the process ID at every namespace level, so
/// exactly one entry means the host namespace and more than one means a
/// descendant team namespace.
fn initial_pid_namespace_status(status: &str) -> bool {
    status.lines().find_map(|line| {
        line.strip_prefix("NSpid:")
            .map(|pids| pids.split_whitespace().count() == 1)
    }) == Some(true)
}

/// Fallback user-manager identity (#1405): the `systemd --user` process
/// owned by `uid`, as `pid:<pid>:<start-ticks>` from `/proc/<pid>/stat`, so
/// a restarted manager reads differently even if its PID is reused.
fn manager_pid_start(uid: u32) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u64>() else {
            continue;
        };
        let path = entry.path();
        if path.metadata().map(|meta| meta.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(cmdline) = fs::read(path.join("cmdline")) else {
            continue;
        };
        let mut argv = cmdline.split(|byte| *byte == 0);
        let program = argv.next().unwrap_or_default();
        if !program.ends_with(b"systemd") || argv.next() != Some(b"--user".as_slice()) {
            continue;
        }
        // Field 22 of the stat line; the comm in parentheses may itself
        // hold spaces or parentheses, so count from the last ')': the
        // remainder starts at field 3, making start time index 19.
        let Ok(stat) = fs::read_to_string(path.join("stat")) else {
            continue;
        };
        let Some(start) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(19).map(str::to_owned))
        else {
            continue;
        };
        return Some(format!("pid:{pid}:{start}"));
    }
    None
}

/// Most bytes one captured stream may hold. Past it the run fails loudly
/// (see `SystemHost::run`) instead of silently keeping a tail that callers
/// then misparse (#1322). Mirrors the Herdr control capture's stdout cap.
const MAX_CAPTURED_OUTPUT: usize = 8 * 1024 * 1024;

/// Read `pipe` to end, retaining at most [`MAX_CAPTURED_OUTPUT`] bytes and
/// reporting whether the stream ran past that. Draining never stops at the
/// cap, so the child never blocks on a full pipe.
fn drain_capped(pipe: &mut impl Read) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut overflow = false;
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return (kept, overflow),
            Ok(count) => {
                let room = MAX_CAPTURED_OUTPUT.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..count.min(room)]);
                overflow |= count > room;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return (kept, overflow),
        }
    }
}

/// How restore was asked to run.
#[derive(Clone, Debug, Default)]
pub struct RestoreOptions {
    /// Run even when this boot's report says a restore completed.
    pub force: bool,
    /// Report the plan without reviving, promoting, registering, starting units, or notifying.
    pub dry_run: bool,
    /// Startup deadline for each revived harness.
    pub startup_timeout: Duration,
    /// The registry-wide slot manager, when the project configures one
    /// (see `profiles.json` `wrkslots`). A fallback only: each lane's
    /// record settles its own manager first (#3328 review), so `None`
    /// here doesn't mean no lane has one.
    pub wrkslots: Option<PathBuf>,
    /// The Herdr binary whose `--version` the version pin checks.
    pub herdr_bin: PathBuf,
}

/// The last day on which readers accept reports at the pre-#1359 locations
/// (`REGISTRY/restore-reports/`, `REGISTRY/agents/restore-reports/` and the
/// shared XDG state directory below).
pub const LEGACY_REPORT_SUPPORT_ENDS: &str = "2027-02-12";

/// Where new reports live by default (#1359 restore-report-under-agents):
/// `REGISTRY/restore/reports/`, the reports' own collection directory,
/// outside `agents/` (the agent collection, whose every entry `list` reads
/// as an agent) and off the registry's top level.
pub fn reports_directory(registry: &Path) -> PathBuf {
    registry.join("restore").join("reports")
}

/// The report directories older builds wrote to, in read order after the
/// current one: the #975 registry subdirectory, the directory found inside
/// `agents/` in the wild (#1359), then the shared XDG state directory.
/// Readers accept these until [`LEGACY_REPORT_SUPPORT_ENDS`]; an explicit
/// `report_dir` names the one location, so there are no fallback reads.
/// The earlier report directories, with the shared directory named, so
/// tests never depend on the host's real state home.
fn legacy_report_directories_in(
    registry: &Path,
    config: &RestoreConfig,
    shared: Option<PathBuf>,
) -> Vec<PathBuf> {
    if config.report_dir.is_some() {
        return Vec::new();
    }
    let mut directories = vec![
        registry.join("restore-reports"),
        registry.join("agents").join("restore-reports"),
    ];
    if let Some(directory) = shared {
        directories.push(directory);
    }
    directories
}

/// The XDG state report directory: `$XDG_STATE_HOME/agentctl/restore`, else under
/// the home. New reports default to the registry's own `restore/reports/` instead
/// (#975 boot-restore-retry: one host state directory shared by every registry made
/// two teams' same-boot reports overwrite each other, and the boot evidence belonged
/// with the registry it describes); this location is still read so a report written
/// by an older build in the same boot counts, and the watch/health state paths are
/// derived from its parent.
pub fn default_report_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })
        .map(|state| state.join("agentctl/restore"))
}

/// The per-team driver key: first 16 hex of the canonical registry path's
/// SHA-256. It names state directories and wake units without naming any
/// team, host, or person.
pub fn team_key(registry: &Path) -> String {
    let canonical = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    let digest = format!(
        "{:x}",
        Sha256::digest(canonical.to_string_lossy().as_bytes())
    );
    digest[..16].to_owned()
}

/// One team's driver state directory, `<state>/agentctl/team-drivers/<key>`,
/// a collection directory of its own. `state_dir` overrides the XDG state
/// home (fixtures and the driver's `--state-dir`); `None` derives it the
/// same way as the report directory.
pub fn team_driver_dir(registry: &Path, state_dir: Option<&Path>) -> Option<PathBuf> {
    let base = match state_dir {
        Some(dir) => dir.to_path_buf(),
        None => default_report_dir()?.parent()?.to_path_buf(),
    };
    Some(base.join("team-drivers").join(team_key(registry)))
}

fn report_path(registry: &Path, config: &RestoreConfig, boot_id: &str) -> PathBuf {
    let directory = config
        .report_dir
        .clone()
        .unwrap_or_else(|| reports_directory(registry));
    directory.join(format!("{boot_id}.json"))
}

/// Every path a report for this boot may live at, in read order: the
/// configured or current default location first, then each earlier one
/// (#1359). `restore-teams` reads the same order.
///
/// Read order is location precedence, not recency, and every reader
/// shares that assumption (#3437 review): `read_boot_report` takes
/// the first report that counts, `boot_report_state` keeps the first
/// completed and incomplete picks it meets, and display custody lets
/// the first document answer each lane. That is right for the move
/// these locations exist for, where an older build wrote the older
/// directory and a newer one writes the current directory afterwards.
/// It isn't right for a downgrade in the same boot: a build old enough
/// to write an older location again, after a current report already
/// exists, leaves the stale current report answering first, so its
/// rows can shadow the downgrade's and a lane the downgrade retracted
/// can come back in display custody.
///
/// Sorting the candidates by `started_at` doesn't soundly repair
/// that, which is why this order still stands. `started_at` is the
/// wall clock, and boot is exactly when that clock gets corrected:
/// a pre-identity report written before a backward correction can carry a
/// later stamp than the current report written after it, so sorting
/// would break the ordinary upgrade to fix the rarer downgrade. A
/// report whose stamp is missing or hand-edited has nothing sound
/// to sort by either. The completed pick also isn't a
/// recency question at all, since an incomplete newer attempt
/// deliberately doesn't shadow a completed older one, and giving
/// display custody its own order would let the strict rows and the
/// rows beside them come from different attempts. Repairing the
/// downgrade needs a durable per-boot attempt order that older
/// builds already wrote, and no field in the report is one.
pub fn candidate_report_paths(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
) -> Vec<PathBuf> {
    candidate_report_paths_in(registry, config, boot_id, default_report_dir())
}

/// [`candidate_report_paths`] with the shared directory named (tests).
fn candidate_report_paths_in(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
    shared: Option<PathBuf>,
) -> Vec<PathBuf> {
    let file = format!("{boot_id}.json");
    let mut paths = vec![report_path(registry, config, boot_id)];
    for directory in legacy_report_directories_in(registry, config, shared) {
        let path = directory.join(&file);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The registry identity every new restore report records (#2218): the
/// stable per-team key ([`team_key`]) and the registry's canonical path.
/// It names no team, host, or person beyond the path the registry already
/// lives at, and it is what lets a later reader prove a report found
/// outside the registry (the shared state directory) belongs to it.
fn registry_identity(registry: &Path) -> (String, String) {
    let canonical = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    (team_key(registry), canonical.display().to_string())
}

/// Every agent name a report names: its coordinator row, its lane rows,
/// and its refused lanes (#2218 attribution evidence).
fn report_agent_names(report: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |name: Option<&str>| {
        if let Some(name) = name {
            if !names.iter().any(|seen| seen == name) {
                names.push(name.to_owned());
            }
        }
    };
    push(report["coordinator"]["name"].as_str());
    if let Some(rows) = report["agents"].as_array() {
        for row in rows {
            push(row["name"].as_str());
        }
    }
    if let Some(lanes) = report["refused_lanes"].as_array() {
        for lane in lanes {
            push(lane.as_str());
        }
    }
    names
}

/// Whether a report found at `path` may count for `registry`
/// (#2218), in one fixed order: a recorded identity decides first,
/// wherever the file stands; an identity-less report inside the
/// registry counts; anything else must prove itself by names.
///
/// Identity first is what stops a report stamped for another team
/// counting just because somebody left it in this registry's
/// current, older or explicit-inside directory (#3437 review).
/// Inside second is what the documentation always promised, and
/// the old `report_dir.is_none()` condition didn't deliver it: an
/// explicit directory under the registry is still the registry's
/// own, so a pre-identity partial there — no rows yet, so no names
/// to prove anything by — still counts. The shared state directory
/// and an explicit directory outside the registry prove nothing by
/// location either way, since registries can name the same one and
/// the boot-keyed file then belongs to whichever team wrote last.
/// The explicit case used to count outright here while the
/// display-custody reader demanded the proof, so the strict rows —
/// the ones that resume lanes and mint consumable sidecars — were
/// exactly the rows a shared explicit directory could lend another
/// team.
///
/// The residual is bounded and deliberate. Reports gained
/// `registry_id` on 2026-11-24, so a same-boot upgrade from a build
/// before that date can lose an explicit-outside report that also
/// can't prove itself by names: a partial with no rows, or one
/// naming a coordinator the configuration no longer knows. The
/// restore reruns rather than replaying a report nobody can
/// attribute, which costs a second pass instead of lending one
/// team another's outcome. Inside pre-identity reports keep the
/// terms they always had.
///
/// The name proof outside stays a subset test, and it has to: a
/// registry's own report often names only part of its lanes, so
/// demanding equality would refuse the genuine article. A smaller
/// team whose lanes happen to form a subset of a larger one's can
/// therefore still lend that team a replay from a shared
/// directory. What it can't lend is custody. Custody fields arrived
/// long after `registry_id`, so an identity-less report carrying
/// any of them isn't a pre-identity report at all — it's a newer document
/// with its identity stripped or hand-edited away — and outside the
/// registry it counts for nobody, however well its names fit. The
/// guard lives here rather than in a reader because every disk
/// reader of boot reports already shares this filter.
pub(crate) fn report_counts_for_registry(
    registry: &Path,
    config: &RestoreConfig,
    path: &Path,
    report: &Value,
) -> bool {
    if let Some(recorded) = recorded_report_identity(registry, report) {
        return recorded;
    }
    // Canonical where both sides resolve, so a symlinked spelling
    // of the registry still reads as inside and a symlink inside
    // the registry pointing at a shared directory doesn't. The
    // lexical answer only covers a path that won't resolve, which
    // a report somebody just read ordinarily isn't.
    let inside = match (fs::canonicalize(registry), fs::canonicalize(path)) {
        (Ok(registry), Ok(path)) => path.starts_with(registry),
        _ => path.starts_with(registry),
    };
    inside
        || (!report_carries_custody(report)
            && shared_report_belongs_to_registry(registry, config, report))
}

/// Whether `report` carries custody anywhere in it (#3437 review):
/// an `orphan_custody_*` key in any row, or one of the two custody
/// collections beside the rows. The walk doesn't stop at the shapes
/// today's writer emits, since the point is recognising a document
/// no pre-identity build could have written, and a hand-edited one
/// can put the field where it likes. Keys decide rather than values,
/// so an empty consumable subset counts exactly as a full one does.
fn report_carries_custody(report: &Value) -> bool {
    match report {
        Value::Object(object) => object.iter().any(|(key, value)| {
            key.starts_with("orphan_custody_")
                || matches!(
                    key.as_str(),
                    "removed_lane_custody" | "unjudged_lane_custody" | "retired_switch_journals"
                )
                || report_carries_custody(value)
        }),
        Value::Array(rows) => rows.iter().any(report_carries_custody),
        _ => false,
    }
}

/// What a report's own recorded identity says about `registry`, or
/// `None` where it records none (#2218). `registry_id` answers
/// before `registry_path`, as it always has: the id is the stable
/// per-team key, while the path is its plain spelling for a reader.
/// A path alone compares canonically where it resolves, so a report
/// naming this registry through a symlink still counts, and one
/// naming a directory that's gone compares as written rather than
/// borrowing whatever stands there now.
fn recorded_report_identity(registry: &Path, report: &Value) -> Option<bool> {
    if let Some(recorded) = report["registry_id"].as_str() {
        return Some(recorded == team_key(registry));
    }
    let recorded = report["registry_path"].as_str()?;
    let recorded_path = Path::new(recorded);
    let recorded_canonical =
        fs::canonicalize(recorded_path).unwrap_or_else(|_| recorded_path.to_path_buf());
    let own_canonical = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    Some(recorded_canonical == own_canonical)
}

/// Whether `report` names `boot_id` itself, wherever the file stands.
/// Every real report names its boot, in the partial and final
/// documents alike, and a recorded epoch that names one has to agree
/// with it; a report naming no boot, or another one, counts for
/// nobody (#3437 review). The strict readers take the same terms as
/// the display one, so a misfiled report can't resume a lane the
/// display reader wouldn't even name.
pub(crate) fn report_names_boot(report: &Value, boot_id: &str) -> bool {
    report["boot_id"].as_str() == Some(boot_id)
        && report["epoch"]["boot_id"]
            .as_str()
            .is_none_or(|boot| boot == boot_id)
}

/// The proof a shared-directory report belongs to `registry` (#2218): a
/// recorded registry identity wins outright; a report from before the
/// identity was recorded proves itself by names — every agent it
/// names exists in this registry's records, and its coordinator is this
/// registry's coordinator (restore.json's, else the designated one).
fn shared_report_belongs_to_registry(
    registry: &Path,
    config: &RestoreConfig,
    report: &Value,
) -> bool {
    if let Some(recorded) = recorded_report_identity(registry, report) {
        return recorded;
    }
    let names = report_agent_names(report);
    if names.is_empty() {
        return false;
    }
    let Ok(registered) = registered_names(registry) else {
        return false;
    };
    if !names
        .iter()
        .all(|name| registered.iter().any(|own| own == name))
    {
        return false;
    }
    let expected = config
        .coordinator
        .clone()
        .or_else(|| crate::subagents::designated_coordinator_name(registry));
    match (report["coordinator"]["name"].as_str(), expected) {
        (Some(recorded), Some(expected)) => recorded == expected,
        _ => false,
    }
}

/// This boot's report in the shared state directory, when one exists and
/// provably belongs to another registry (#2218): `restore --dry-run`
/// names it once as foreign instead of leaving its silence unexplained.
pub fn foreign_shared_report(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
) -> Option<PathBuf> {
    foreign_shared_report_in(registry, config, boot_id, default_report_dir())
}

/// [`foreign_shared_report`] with the shared directory named (tests).
fn foreign_shared_report_in(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
    shared: Option<PathBuf>,
) -> Option<PathBuf> {
    if config.report_dir.is_some() {
        return None;
    }
    let path = shared?.join(format!("{boot_id}.json"));
    let report = read_report(&path)?;
    // The readers' own filter, so this notice can't call a report
    // foreign that one of them counted — a shared directory that
    // happens to stand inside the registry included.
    (report_names_boot(&report, boot_id)
        && !report_counts_for_registry(registry, config, &path, &report))
    .then_some(path)
}

/// This boot's existing report and where it was found: the current location
/// first, then the earlier ones, so a same-boot report from an older build
/// still satisfies the already-restored and watch checks. Every reader
/// of a boot report goes through here (#3437 review) — restore,
/// restore-teams, team verify's probe and the driver's ack deadline —
/// because the copies that didn't were exactly the ones missing half
/// the filter, judging live lanes or naming a notice from a misfiled
/// or foreign report in a shared explicit directory.
pub(crate) fn read_boot_report(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
) -> Option<(PathBuf, Value)> {
    candidate_report_paths(registry, config, boot_id)
        .into_iter()
        .find_map(|path| {
            let report = read_report(&path)?;
            (report_names_boot(&report, boot_id)
                && report_counts_for_registry(registry, config, &path, &report))
            .then_some((path, report))
        })
}

/// Whether two readings hold the same custody set: the same ids
/// and the same retractions, in whatever order either reading
/// happened to write them (#3437 review). Damage doesn't answer
/// here, because a carry that broke between attempts adds a
/// sentence to a set nobody changed — comparing the whole reading
/// made an excluded row that gained damage indistinguishable from
/// a different set, order of the sentences included, and dropped
/// the generation marker the damage was the reason to keep. A set
/// with neither ids nor retractions matches nothing: damage alone
/// doesn't say whose prompts went unnamed, so an earlier clean
/// row's marker mustn't bind it. A replacement, whose ids are
/// `None`, matches nothing either.
fn same_custody_set(one: &ComposedCustody, other: &ComposedCustody) -> bool {
    one.ids
        .as_deref()
        .is_some_and(|ids| !(ids.is_empty() && one.retracted.is_empty()))
        && custody_ids_and_retractions_match(one, other)
}

/// Whether two readings hold the same ids and retractions, empty
/// ones included. The display closure asks this rather than
/// [`same_custody_set`], because narrowing a claim isn't binding
/// one: a damage-only row still has to hear a document that called
/// its damage unbound, bound it elsewhere, or saw no damage at all,
/// while no marker may ride in for it from any of them.
fn custody_ids_and_retractions_match(one: &ComposedCustody, other: &ComposedCustody) -> bool {
    fn sorted(values: &[String]) -> Vec<&str> {
        let mut sorted: Vec<&str> = values.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sorted.dedup();
        sorted
    }
    let (Some(one_ids), Some(other_ids)) = (&one.ids, &other.ids) else {
        return false;
    };
    sorted(one_ids) == sorted(other_ids) && sorted(&one.retracted) == sorted(&other.retracted)
}

/// Every removed-lane entry and display row this boot's reports
/// recorded, from every candidate location that provably belongs
/// to this registry (#3437 review). Seeding keeps its strict
/// filter — only an incomplete report from this exact epoch
/// resumes anything — but custody is display-only here, so
/// neither a second user-manager restart nor a forced run after
/// completion may erase it when the new attempt's first progress
/// write replaces the boot-keyed file. The driver forces every
/// restore it launches, which makes that the ordinary path
/// rather than an operator's corner, and a lane still sitting in
/// a completed row needs the row map as plainly as a lane an
/// earlier attempt already converted to an entry: removed before
/// the forced run it keeps its ids apart, and returning behind a
/// damaged carry its row names them beside the damage. Nothing in
/// the map can spend anything, since a sidecar comes only from
/// the strict revived rows or a revive this run judged.
///
/// The filter is the strict readers' own ([`report_counts_for_registry`]
/// beside [`report_names_boot`]), so the strict report is always one
/// of the documents below and its rows don't join again at the end:
/// joining them was what let an unproved explicit directory lend
/// another team's custody on the real path, after this reader had
/// refused that same report. What differs here is only the epoch and
/// completion, which display custody doesn't care about.
///
/// Locations answer in read order, one lane at a time, and the first
/// document that rows a lane wins for that lane whole (#3437
/// review). Unioning every location let a stale report resurrect a
/// candidate a newer attempt had retracted, and it kept quoting ids
/// a judged row had cleared. Per lane rather than per document is
/// what keeps an incomplete current report from shadowing a lane it
/// never reached: that lane falls through to the earlier location,
/// while a lane the current report did row — clean, retracted or
/// damaged alike — is answered by that row alone. An
/// `unjudged_lane_custody` entry counts as the document's answer
/// where it has no row, since that's the custody a killed or gated
/// attempt seeded for a lane it never decided, already chosen on
/// these terms. Removed entries are a separate channel, because a
/// returning lane's entry stands beside its new row on purpose, but
/// they take the same precedence among themselves.
///
/// A generation marker is the winning document's where it has one
/// and no same-set document contradicts it, and a skip or refusal
/// that held a token stamps its own now. The closure below runs
/// whether or not the winner has a marker (#3437 review): read
/// order isn't recency, since a same-boot downgrade can write a
/// older location after the current report, so a bound winner
/// can't outrank another document holding the same set that called
/// it unbound, bound it to another generation, or doesn't hold
/// exactly the winner's damage — a sentence either side saw alone
/// counts, document by document rather than against their union,
/// since damage dropping out of a newer account says as much as
/// damage arriving in one. Damage-only rows go through the closure
/// too, clean same-set documents included; that only ever narrows
/// what the winner claimed, and no marker rides in for one.
/// Consulting them only ever narrows
/// the claim — a contradicted marker goes, and the flag rides in —
/// and a display row holds no consumable subset, so nothing
/// becomes spendable that wasn't.
/// Where the winner has none — an exclusion, an undecidable record,
/// a row from a build that stamped nothing — one unmarked row no
/// longer drops the marker entirely, but the marker only rides in
/// from an earlier document holding the same custody set
/// ([`same_custody_set`]: ids and retractions, damage apart), and
/// only where every such document agrees on it. Anything looser
/// would bind ids to a generation nothing proved judged them, and
/// the marker is what a later row drops a replacement's inheritance
/// by. A registry with one location has no earlier document to ride
/// in from, so the rows themselves keep the marker where they can:
/// a token in hand stamps one, and a row with no token keeps the
/// prior row's where its set didn't move. What stays unmarked is
/// the row whose set did move with no token in hand, since nobody
/// can say which generation the new prompts belong to. An unbound
/// display rides on the winning document's terms beside the marker,
/// and a marker that rides in from an unbound earlier document
/// brings the flag with it, since the flag is part of what that
/// marker was allowed to claim. The flag doesn't need a marker to
/// ride on (#3437 review): a row that spends nothing deliberately
/// takes no marker when it's unbound, so markerless-and-unbound is
/// the ordinary spelling, a contradicted marker is two generations
/// by the documents' own account, and damage no same-set document
/// agrees on exactly is damage nobody bound.
fn prior_display_custody(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
) -> (Vec<Value>, BTreeMap<String, Value>) {
    prior_display_custody_in(registry, config, boot_id, default_report_dir())
}

/// [`prior_display_custody`] with the shared directory named (tests).
fn prior_display_custody_in(
    registry: &Path,
    config: &RestoreConfig,
    boot_id: &str,
    shared: Option<PathBuf>,
) -> (Vec<Value>, BTreeMap<String, Value>) {
    fn by_lane<'a>(rows: impl Iterator<Item = &'a Value>) -> BTreeMap<String, Vec<&'a Value>> {
        let mut lanes: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for row in rows {
            if let Some(name) = row["name"].as_str() {
                lanes.entry(name.to_owned()).or_default().push(row);
            }
        }
        lanes
    }
    // One document's answer for one lane. A real report rows a lane
    // once, so duplicates are hand-edited; they merge with the
    // retractions winning, as a single row's own retractions do, and
    // a marker survives only where the document doesn't contradict
    // itself about the generation. The union is unbound where any row
    // that contributed said so, and where the document contradicts
    // itself outright, since two markers over one merged set is two
    // generations by the document's own account.
    fn document_custody(rows: &[&Value]) -> (ComposedCustody, Option<String>, bool) {
        let mut custody = ComposedCustody::earlier(&[]);
        let mut ids: Vec<String> = Vec::new();
        let mut markers: Vec<String> = Vec::new();
        let mut unbound = false;
        for row in rows {
            let found = saved_custody_from_row(row);
            unbound |= display_unbound(row) && custody_display_needs_binding(&found);
            for id in found.ids.unwrap_or_default() {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            for sentence in found.damage {
                if !custody.damage.contains(&sentence) {
                    custody.damage.push(sentence);
                }
            }
            for id in found.retracted {
                if !custody.retracted.contains(&id) {
                    custody.retracted.push(id);
                }
            }
            // A real retirement is a mutation record, not a
            // reading a later one supersedes, so it unions here
            // and across documents below. A planned one already
            // went with the saved reading above, because this
            // document can't say whether that plan ever happened.
            merge_real_retired(&mut custody.retired, &found.retired);
            if let Some(marker) = row["orphan_custody_generation"].as_str() {
                if !markers.iter().any(|known| known == marker) {
                    markers.push(marker.to_owned());
                }
            }
        }
        ids.retain(|id| !custody.retracted.contains(id));
        custody.ids = Some(ids);
        let marker = match markers.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        };
        let unbound = custody_display_needs_binding(&custody) && (unbound || markers.len() > 1);
        (custody, marker, unbound)
    }

    let reports: Vec<Value> = candidate_report_paths_in(registry, config, boot_id, shared)
        .into_iter()
        .filter_map(|path| {
            let report = read_report(&path)?;
            (report_names_boot(&report, boot_id)
                && report_counts_for_registry(registry, config, &path, &report))
            .then_some(report)
        })
        .collect();
    // Every document's answer per lane, in read order: the first is
    // the answer, and the rest stay only for the marker rule above.
    let mut candidates: BTreeMap<String, Vec<(ComposedCustody, Option<String>, bool)>> =
        BTreeMap::new();
    let mut removed: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for report in &reports {
        let rows = by_lane(
            std::iter::once(&report["coordinator"])
                .chain(report["agents"].as_array().into_iter().flatten()),
        );
        let unjudged = by_lane(
            report["unjudged_lane_custody"]
                .as_array()
                .into_iter()
                .flatten(),
        );
        for (name, entries) in &rows {
            candidates
                .entry(name.clone())
                .or_default()
                .push(document_custody(entries));
        }
        for (name, entries) in &unjudged {
            if !rows.contains_key(name) {
                candidates
                    .entry(name.clone())
                    .or_default()
                    .push(document_custody(entries));
            }
        }
        for (name, entries) in by_lane(
            report["removed_lane_custody"]
                .as_array()
                .into_iter()
                .flatten(),
        ) {
            // An entry holding nothing that stands doesn't shadow
            // an earlier location's entry for the lane. A hand-edited
            // empty entry and an entry standing only on a dry plan
            // both read that way, while an empty loser a run really
            // retired still answers for the lane.
            if !removed.contains_key(&name)
                && entries
                    .iter()
                    .any(|entry| custody_anything_stands(&saved_custody_from_row(entry)))
            {
                removed.insert(
                    name,
                    entries
                        .into_iter()
                        .map(|entry| {
                            let mut entry = entry.clone();
                            scrub_planned_retirements(&mut entry);
                            entry
                        })
                        .filter(|entry| custody_anything_stands(&saved_custody_from_row(entry)))
                        .collect(),
                );
            } else if let Some(held) = removed.get_mut(&name) {
                // Read order isn't recency, so a later document may
                // hold a real retirement the first one never saw.
                // Only that mutation rides in; the first entry still
                // answers for the ids, and a later plan rides nowhere.
                let mut retired = Vec::new();
                for entry in &entries {
                    merge_real_retired(&mut retired, &saved_custody_from_row(entry).retired);
                }
                if !retired.is_empty() {
                    let mut row = json!({"name": name});
                    name_custody_in_result(
                        &mut row,
                        &ComposedCustody::earlier(&[]).then_retirement(&retired),
                    );
                    held.push(row);
                }
            }
        }
    }
    let rows = candidates
        .into_iter()
        .filter_map(|(name, answers)| {
            let (winner, marker, unbound) = answers.first()?;
            // The first document answers for ids, damage and
            // markers, but real retirements union over every
            // document: a replay that only copied the winner lost
            // a mutation an earlier attempt made and another
            // location recorded. Plans union nowhere, in any
            // digest, so a lane whose only custody was a dry plan
            // has no display row here at all.
            let mut custody_owned = winner.clone();
            for (answer, _, _) in &answers[1..] {
                merge_real_retired(&mut custody_owned.retired, &answer.retired);
            }
            let custody = &custody_owned;
            if !custody_anything_stands(custody) {
                return None;
            }
            let mut unbound = *unbound;
            // The closure runs for a bound winner too (#3437
            // review), with the winner's own marker in the set it
            // judges: an `or_else` here meant a winner with a marker
            // never consulted the same-set documents behind it, and
            // read order isn't recency, so one of those may be the
            // newer account of this set.
            let marker = {
                let mut markers: Vec<(&String, bool)> = Vec::new();
                if let Some(marker) = marker {
                    markers.push((marker, unbound));
                }
                let mut damage_disagrees = false;
                for (earlier, marker, earlier_unbound) in answers[1..]
                    .iter()
                    .filter(|(earlier, _, _)| custody_ids_and_retractions_match(earlier, custody))
                {
                    // Each document answers for its own damage, in
                    // both directions. A union let two documents
                    // cover a winner's sentences between them when
                    // neither held them all, and damage only an
                    // earlier document saw passed entirely, although
                    // that document may be the newer account and the
                    // winner's clean claim is then the stale one.
                    damage_disagrees |= custody
                        .damage
                        .iter()
                        .any(|sentence| !earlier.damage.contains(sentence))
                        || earlier
                            .damage
                            .iter()
                            .any(|sentence| !custody.damage.contains(sentence));
                    // The flag rides whether or not a marker does
                    // (#3437 review): looking only at earlier
                    // documents that carry one missed the ordinary
                    // unbound row, which takes no marker on purpose.
                    unbound |= *earlier_unbound;
                    if let Some(marker) = marker {
                        if !markers.iter().any(|(known, _)| known == &marker) {
                            markers.push((marker, *earlier_unbound));
                        } else if *earlier_unbound {
                            // The same marker, claimed unbound by one
                            // document and bound by another: the
                            // narrower claim is the one that rides.
                            for (known, claimed) in &mut markers {
                                if known == &marker {
                                    *claimed = true;
                                }
                            }
                        }
                    }
                }
                // Damage the documents that held this set don't
                // agree on, and markers that contradict each other,
                // each leave the display unbound (#3437 review):
                // dropping a contradicted marker while keeping the
                // winner's silence let a later single-token row stamp
                // that token over the union. A winner that bound its
                // own damage gets the same treatment, because a
                // same-set document that never saw the sentence may
                // be the newer one.
                unbound |= damage_disagrees;
                match markers.as_slice() {
                    [(only, claimed)] => {
                        unbound |= *claimed;
                        // Narrowing a damage-only row isn't binding
                        // it: where the winner brought no marker of
                        // its own, an earlier document's doesn't ride
                        // in, however exactly the damage agrees.
                        (marker.is_some()
                            || custody.ids.as_deref().is_some_and(|ids| {
                                !(ids.is_empty() && custody.retracted.is_empty())
                            }))
                        .then(|| (*only).clone())
                    }
                    [] => None,
                    _ => {
                        unbound = true;
                        None
                    }
                }
            };
            let mut row = json!({"name": name});
            name_custody_in_result(&mut row, custody);
            if let Some(marker) = marker {
                row["orphan_custody_generation"] = json!(marker);
            }
            // The closure may only narrow a display, and a row
            // holding a retirement alone displays no prompt for
            // it to narrow: contradicted markers or damage only
            // an earlier document saw drop the marker above, but
            // they manufacture no unbound flag here.
            stamp_display_unbound(&mut row, unbound && custody_display_needs_binding(custody));
            Some((name, row))
        })
        .collect();
    (removed.into_values().flatten().collect(), rows)
}

/// The completed report for `epoch`, scanning every candidate location in
/// read order: the first report that is complete and belongs to this epoch
/// wins. Restore's replay and the watch restore check share this pick, so
/// an incomplete or earlier-epoch report at the current location can never
/// shadow a completed one at an earlier location (a partial report from a
/// failed attempt under a new build, the completed one still under
/// `agents/restore-reports/` from the build that actually restored).
pub fn completed_boot_report(
    registry: &Path,
    config: &RestoreConfig,
    epoch: &RestoreEpoch,
    manager_started: Option<f64>,
) -> Option<(PathBuf, Value)> {
    match boot_report_state(registry, config, epoch, manager_started) {
        BootReportState::Completed(found) => Some(found),
        BootReportState::Incomplete(_)
        | BootReportState::PredatesKeying(_)
        | BootReportState::Missing => None,
    }
}

/// What this boot's recorded restore evidence proves, for readers that
/// must tell an unprovable earlier-format report apart from no restore at all
/// (the watch check: the former is reported distinctly, never alarmed).
#[derive(Clone, Debug, PartialEq)]
pub enum BootReportState {
    /// A completed report proven to belong to this epoch, manager-start proof
    /// by manager start included.
    Completed((PathBuf, Value)),
    /// A report for this boot exists but did not complete (#2018): it is
    /// evidence a restore ran, never the same finding as no report at all.
    Incomplete((PathBuf, Value)),
    /// Only a pre-epoch completed report, which nothing can prove.
    PredatesKeying(PathBuf),
    /// No report file for this boot exists at any candidate location.
    Missing,
}

/// Why an incomplete report did not complete, in the report's own terms
/// (#2018): its recorded error, else its coordinator refusal, else its
/// refused lanes, else the bare fact.
fn incomplete_reason(report: &Value) -> String {
    if let Some(error) = report["error"].as_str().filter(|error| !error.is_empty()) {
        return error.to_owned();
    }
    let coordinator = &report["coordinator"];
    if coordinator["action"] == "refused" {
        if let Some(reason) = coordinator["reason"].as_str().filter(|r| !r.is_empty()) {
            return format!("coordinator refused: {reason}");
        }
        return "coordinator refused".to_owned();
    }
    if let Some(lanes) = report["refused_lanes"]
        .as_array()
        .filter(|lanes| !lanes.is_empty())
    {
        let names: Vec<&str> = lanes.iter().filter_map(Value::as_str).collect();
        if !names.is_empty() {
            return format!("refused lanes: {}", names.join(", "));
        }
    }
    "restore did not complete".to_owned()
}

/// [`BootReportState`] for this boot, scanning candidates in read order.
pub fn boot_report_state(
    registry: &Path,
    config: &RestoreConfig,
    epoch: &RestoreEpoch,
    manager_started: Option<f64>,
) -> BootReportState {
    boot_report_state_in(
        registry,
        config,
        epoch,
        manager_started,
        default_report_dir(),
    )
}

/// [`boot_report_state`] with the shared directory named (tests). A
/// shared-directory report that cannot be proved to belong to this
/// registry is skipped entirely (#2218): it is neither this registry's
/// completed restore nor its incomplete one, so the caller falls through
/// to its normal no-report handling.
fn boot_report_state_in(
    registry: &Path,
    config: &RestoreConfig,
    epoch: &RestoreEpoch,
    manager_started: Option<f64>,
    shared: Option<PathBuf>,
) -> BootReportState {
    let mut predating: Option<PathBuf> = None;
    let mut incomplete: Option<(PathBuf, Value)> = None;
    let mut incomplete_predating: Option<(PathBuf, Value)> = None;
    for path in candidate_report_paths_in(registry, config, &epoch.boot_id, shared) {
        let Some(report) = read_report(&path) else {
            continue;
        };
        if !report_names_boot(&report, &epoch.boot_id)
            || !report_counts_for_registry(registry, config, &path, &report)
        {
            continue;
        }
        if report["complete"] != true {
            // #2018: an existing incomplete report is not "no report": keep
            // the first one proven for this epoch, and an unprovable one
            // only when nothing better is found.
            match epoch.legacy_match(&report, manager_started) {
                LegacyMatch::Matches => {
                    incomplete.get_or_insert((path, report));
                }
                LegacyMatch::PredatesKeying => {
                    incomplete_predating.get_or_insert((path, report));
                }
                LegacyMatch::Miss => {}
            };
            continue;
        }
        match epoch.legacy_match(&report, manager_started) {
            LegacyMatch::Matches => return BootReportState::Completed((path, report)),
            LegacyMatch::PredatesKeying => predating.get_or_insert(path),
            LegacyMatch::Miss => continue,
        };
    }
    if let Some(found) = incomplete {
        return BootReportState::Incomplete(found);
    }
    match predating {
        Some(path) => BootReportState::PredatesKeying(path),
        None => match incomplete_predating {
            Some(found) => BootReportState::Incomplete(found),
            None => BootReportState::Missing,
        },
    }
}

/// Move every report at an earlier registry location into the current
/// report directory (#1359): `agentctl restore --migrate-reports`, dry-run
/// by default. A report already at the destination is never overwritten;
/// the old copy is left and named under `kept`. Running it again moves
/// nothing more. The shared XDG directory is never a source: it held
/// every registry's reports, so none of them can be attributed to this
/// registry; it stays a read fallback until the deprecation date.
pub fn migrate_reports(registry: &Path, config: &RestoreConfig, apply: bool) -> Result<Value> {
    let destination = config
        .report_dir
        .clone()
        .unwrap_or_else(|| reports_directory(registry));
    let mut sources = vec![
        registry.join("restore-reports"),
        registry.join("agents").join("restore-reports"),
    ];
    sources.retain(|directory| *directory != destination);
    let (moved_key, mut moved) = (if apply { "moved" } else { "would_move" }, Vec::new());
    let mut kept = Vec::new();
    if apply {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&destination)
            .map_err(|error| fail(format!("cannot create {}: {error}", destination.display())))?;
    }
    for source in &sources {
        let Ok(entries) = fs::read_dir(source) else {
            continue;
        };
        let mut names: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        names.sort();
        for path in names {
            let Some(name) = path.file_name() else {
                continue;
            };
            let target = destination.join(name);
            if target.exists() {
                kept.push(json!({
                    "path": path.display().to_string(),
                    "reason": format!("a report already exists at {}", target.display()),
                }));
                continue;
            }
            if apply {
                match fs::rename(&path, &target) {
                    Ok(()) => moved.push(json!(path.display().to_string())),
                    Err(error) => kept.push(json!({
                        "path": path.display().to_string(),
                        "reason": format!("cannot move it to {}: {error}", target.display()),
                    })),
                }
            } else {
                moved.push(json!(path.display().to_string()));
            }
        }
    }
    let mut report = json!({
        "registry": registry.display().to_string(),
        "apply": apply,
        "destination": destination.display().to_string(),
        "kept": kept,
        "legacy_support_ends": LEGACY_REPORT_SUPPORT_ENDS,
    });
    report[moved_key] = json!(moved);
    Ok(report)
}

/// One configuration file's bytes, or `None` when it is not there,
/// on the config reader's terms (#3437 review): the migration
/// judges both files whole, so a pipe or a dangling link at either
/// one refuses by name instead of hanging or reading as absent.
pub(crate) fn read_config_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    read_regular_file(path)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))
}

/// One configuration file's text and the raw object the migration
/// edits, beside its typed parse: values move as written, so a partial
/// `duties` object stays partial and a key this build does not know,
/// at the top or inside a timer, is kept.
fn config_document(bytes: &[u8], path: &Path) -> Result<(String, serde_json::Map<String, Value>)> {
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    let object = document
        .as_object()
        .cloned()
        .ok_or_else(|| fail(format!("invalid {} (not a JSON object)", path.display())))?;
    Ok((text, object))
}

/// Back the files a watch-settings move judges up under
/// `REGISTRY/backups/watch-settings-<unix seconds>/`, the directory
/// `redact` already keeps its backups in, private and synced before
/// any rewrite. A name already taken takes a suffix, so two moves in
/// one second keep two backups.
fn backup_watch_settings(registry: &Path, restore: &[u8], watch: Option<&[u8]>) -> Result<PathBuf> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| fail(error.to_string()))?
        .as_secs();
    let root = registry.join("backups");
    let root_existed = fs::symlink_metadata(&root).is_ok();
    crate::agent::create_private_directory(&root, "watch-settings backups directory", false, true)?;
    if !root_existed {
        crate::agent::sync_directory(registry)?;
    }
    let mut directory = None;
    for suffix in 0..1000 {
        let name = if suffix == 0 {
            format!("watch-settings-{now}")
        } else {
            format!("watch-settings-{now}-{suffix}")
        };
        let candidate = root.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => {
                fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).map_err(
                    |error| fail(format!("cannot create {}: {error}", candidate.display())),
                )?;
                crate::agent::sync_directory(&root)?;
                directory = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(fail(format!(
                    "cannot create a backup directory in {}: {error}",
                    root.display()
                )))
            }
        }
    }
    let directory = directory.ok_or_else(|| {
        fail(format!(
            "cannot create a backup directory in {}: every name is taken",
            root.display()
        ))
    })?;
    for (name, bytes) in [(CONFIG_FILE, Some(restore)), (WATCH_CONFIG_FILE, watch)] {
        let Some(bytes) = bytes else { continue };
        let path = directory.join(name);
        let write = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            // On the descriptor, so a restrictive umask cannot leave
            // the promised 0600 backup unreadable.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(bytes)?;
            file.sync_all()
        })();
        write.map_err(|error| fail(format!("cannot create backup {}: {error}", path.display())))?;
        crate::agent::sync_directory(&directory)?;
    }
    Ok(directory)
}

/// Refuse when `path` no longer holds the bytes the move was judged
/// from, so a hand edit that landed meanwhile is never overwritten.
fn ensure_config_unchanged(path: &Path, expected: Option<&[u8]>, detail: &str) -> Result<()> {
    if read_config_bytes(path)?.as_deref() == expected {
        Ok(())
    } else {
        Err(fail(format!(
            "{} changed while its watch settings were being moved; {detail}",
            path.display()
        )))
    }
}

/// Move the watch settings still in `restore.json` into `watch.json`
/// (#3071): `agentctl restore --migrate-watch-settings`, previewing
/// unless `apply`, as `--migrate-reports` and `--write-agents` do.
///
/// Both files are judged whole before anything is written, and so is
/// the pair the move would leave, in a preview as on an apply: a
/// corrupt, wrong-schema, unknown-key or unusable file refuses even
/// when nothing would move, and a key set in both files with
/// differing values refuses naming every such key. A key set in both
/// with one value is a copy to drop, which is also the state a crash
/// between the two writes leaves. Other keys keep their values in
/// both files; the rewritten files are pretty JSON, so their
/// formatting and key order are not kept, and the backup holds the
/// originals. An absent `restore.json`, and one holding no watch
/// key, change nothing and back nothing up.
///
/// An apply backs every file that stands up first, writes
/// `watch.json` atomically, then trims `restore.json` atomically, so
/// a crash never leaves a setting in neither file; between the two
/// writes a watch pass can refuse the doubled keys, and its next
/// pass reads the finished pair. Each file is proved unchanged
/// before it is rewritten. Running it again changes nothing.
pub fn migrate_watch_settings(registry: &Path, apply: bool) -> Result<Value> {
    let restore_path = registry.join(CONFIG_FILE);
    let watch_path = registry.join(WATCH_CONFIG_FILE);
    let restore_bytes = read_config_bytes(&restore_path)?;
    let watch_bytes = read_config_bytes(&watch_path)?;
    let restore_doc = match &restore_bytes {
        Some(bytes) => {
            let (text, document) = config_document(bytes, &restore_path)?;
            RestoreConfig::parse(&text, &restore_path, true)?;
            Some(document)
        }
        None => None,
    };
    let watch_doc = match &watch_bytes {
        Some(bytes) => {
            let (text, document) = config_document(bytes, &watch_path)?;
            RestoreConfig::parse_watch(&text, &watch_path)?;
            Some(document)
        }
        None => None,
    };
    let (mut moved, mut duplicates, mut conflicts) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(restore) = &restore_doc {
        for key in WATCH_KEYS {
            let Some(value) = restore.get(key) else {
                continue;
            };
            match watch_doc.as_ref().and_then(|watch| watch.get(key)) {
                None => moved.push(key),
                Some(held) if held == value => duplicates.push(key),
                Some(_) => conflicts.push(key),
            }
        }
    }
    if !conflicts.is_empty() {
        return Err(fail(format!(
            "watch settings ({}) are set in both {} and {} with differing values; \
             nothing was written; keep the value you mean in {} and drop the other, \
             then rerun agentctl restore --migrate-watch-settings",
            conflicts.join(", "),
            watch_path.display(),
            restore_path.display(),
            watch_path.display()
        )));
    }
    let trimmed = restore_doc.clone().map(|mut document| {
        for key in moved.iter().chain(&duplicates) {
            document.remove(*key);
        }
        document
    });
    let candidate = if watch_doc.is_some() || !moved.is_empty() {
        let mut document = watch_doc.clone().unwrap_or_else(|| {
            json!({"schema": WATCH_CONFIG_SCHEMA})
                .as_object()
                .expect("an object")
                .clone()
        });
        if let Some(restore) = &restore_doc {
            for key in &moved {
                document.insert((*key).to_owned(), restore[*key].clone());
            }
        }
        Some(document)
    } else {
        None
    };
    // The pair the move would leave, judged as a load would judge it:
    // a watch value no load can use refuses here, not at the next pass.
    let mut effective = match &trimmed {
        Some(document) => RestoreConfig::parse(
            &Value::Object(document.clone()).to_string(),
            &restore_path,
            false,
        )?,
        None => RestoreConfig::empty(),
    };
    if let Some(document) = &candidate {
        let watch =
            RestoreConfig::parse_watch(&Value::Object(document.clone()).to_string(), &watch_path)?;
        let keys: Vec<&str> = WATCH_KEYS
            .iter()
            .copied()
            .filter(|key| document.contains_key(*key))
            .collect();
        effective.apply_watch(watch, &keys);
        effective.validate(&watch_path)?;
    }
    let report = |backup: Option<&PathBuf>| {
        let mut report = json!({
            "registry": registry.display().to_string(),
            "apply": apply,
            "source": restore_path.display().to_string(),
            "destination": watch_path.display().to_string(),
            "backup": backup.map(|path| path.display().to_string()),
        });
        report[if apply { "moved" } else { "would_move" }] = json!(moved);
        report[if apply {
            "duplicates_removed"
        } else {
            "would_remove_duplicates"
        }] = json!(duplicates);
        report
    };
    if !apply || (moved.is_empty() && duplicates.is_empty()) {
        return Ok(report(None));
    }
    let original = restore_bytes
        .as_deref()
        .expect("a key to move or drop stands in restore.json");
    let backup = backup_watch_settings(registry, original, watch_bytes.as_deref())?;
    let unwritten = format!(
        "nothing was written (the backup is at {}); rerun agentctl restore \
         --migrate-watch-settings",
        backup.display()
    );
    ensure_config_unchanged(&restore_path, Some(original), &unwritten)?;
    ensure_config_unchanged(&watch_path, watch_bytes.as_deref(), &unwritten)?;
    if !moved.is_empty() {
        let document = candidate.expect("a moved key has a watch.json to land in");
        crate::agent::atomic_json(&watch_path, &Value::Object(document)).map_err(|error| {
            fail(format!(
                "{error}; the backup is at {}; rerun agentctl restore \
                 --migrate-watch-settings",
                backup.display()
            ))
        })?;
    }
    ensure_config_unchanged(
        &restore_path,
        Some(original),
        &format!(
            "{} already holds the moved settings and the backup is at {}; rerun \
             agentctl restore --migrate-watch-settings to judge the current file",
            watch_path.display(),
            backup.display()
        ),
    )?;
    let document = trimmed.expect("a key to move or drop stands in restore.json");
    crate::agent::atomic_json(&restore_path, &Value::Object(document)).map_err(|error| {
        fail(format!(
            "{error}; {} already holds the moved settings and the backup is at {}; \
             rerun agentctl restore --migrate-watch-settings",
            watch_path.display(),
            backup.display()
        ))
    })?;
    // The finished pair must load; anything else is reported, with
    // the backup named, rather than claimed as a move.
    RestoreConfig::load_for_watch(registry)
        .map_err(|error| fail(format!("{error}; the backup is at {}", backup.display())))?;
    Ok(report(Some(&backup)))
}

/// Read a previous report for this boot, if one exists and parses.
///
/// Unreadable stays unreadable (#3437 review): boot candidates,
/// the driver alarm, watch and tab health all already treat a
/// damaged report as no usable report, and refusing here would
/// break that fallback. What changes is the wait — a pipe or a
/// dangling link at a report or at `alarm.json` answers at once
/// instead of hanging a waiting `team act` in its kick. The
/// 1 MiB stop is the one this reader always had.
pub fn read_report(path: &Path) -> Option<Value> {
    let bytes = read_regular_file_up_to(path, 1 << 20).ok().flatten()?;
    serde_json::from_slice(&bytes).ok()
}

/// A FIFO at `path`, for a test that proves a reader doesn't wait
/// for a writer that may never come.
#[cfg(test)]
pub(crate) fn pipe_at(path: &Path) {
    use std::os::unix::ffi::OsStrExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
    // creates the node.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
}

/// `work` on a thread, so a pipe regression fails a test instead
/// of hanging the suite in an open (#3437 review).
///
/// Time alone can't judge it, because callers wrap whole fixtures
/// here — a team verify, a waiting team act, a turnover — where
/// the sibling helpers in `build_info` and `landing_queue` wrap one
/// read and can afford their five seconds. A 30-second budget
/// around a fixture turns a hot machine into a red test for the
/// wrong reason, which the owner's test rules refuse outright. So
/// the pipes answer instead, one at a time. After a generous
/// interval with no result, each named FIFO gets a nonblocking
/// writer: that open fails outright where no reader stands, so slow
/// work that hasn't reached its read feels nothing, and where a
/// reader does stand the writer stays open for another generous
/// interval. A plain read released from its open by the writer
/// blocks in the read itself, with no data and no end of file
/// coming, while a checked reader refuses at once and goes.
///
/// The writer has to ask whether its reader is still there, because
/// attaching isn't the verdict (#3437 review). A checked reader
/// opens the FIFO before it judges the metadata, so a probe landing
/// in that window — a preemption makes it wide — attaches to a
/// reader that's about to refuse, and a fixture then running
/// another minute used to fail for hanging on a pipe it had already
/// refused. Polling the write end answers it: a FIFO writer with no
/// readers reads `POLLERR`, so a reader that's gone detaches its
/// writer, the clock for that pipe goes with it, and probing resumes
/// for the read the fixture may not have reached yet. Only a reader
/// still standing at the end of a whole grace interval has provably
/// waited on the pipe.
///
/// A proven hang doesn't stop the probing either. Closing that
/// pipe's writer is the end of file the read was waiting for, and
/// the work then walks on into whatever it was going to hang on
/// next; the earlier version disarmed every probe at the first
/// verdict, so a second pipe spent the whole backstop before the
/// test could fail. Each pipe keeps its own writer and its own
/// clock instead, the verdict stays "hung on a pipe" however many
/// pipes it took, and the failure waits for the thread rather than
/// panicking over a fixture still mutating. A released pipe isn't
/// probed again for a grace interval, since a writer reopening
/// before the reader has taken its end of file can put that reader
/// straight back to sleep; a fixture that reads the same pipe
/// plainly twice still gets released the second time, just a grace
/// interval later.
///
/// The last interval is a backstop, not a budget: work that names
/// no pipes, or hangs somewhere else entirely, gets ten minutes
/// before this helper names it rather than leaving the step's own
/// timeout to guess. Callers should still name every pipe they
/// plant, since an unnamed one can only meet that backstop.
#[cfg(test)]
pub(crate) fn without_hanging<T: Send + 'static>(
    what: &str,
    pipes: &[PathBuf],
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    without_hanging_within(
        what,
        pipes,
        Duration::from_secs(60),
        Duration::from_secs(60),
        Duration::from_secs(600),
        work,
    )
}

/// What the pipe probe has done, for the helper's own test (#3437
/// review). A checked-reader leg can't prove itself with a clock:
/// the reader has to notice a writer and go before the grace runs
/// out, so any grace short enough to keep the test honest is one a
/// hot machine can spend on scheduling alone, and a generous one
/// makes the test wait it out. These events take the clock out of
/// it. The probe pauses after it attaches until the test releases
/// it, the reader drops its end in between, and the work then waits
/// for the detachment itself rather than returning on the drop —
/// returning there would pass even where the helper never asked
/// again, since a finished thread meets no verdict.
#[cfg(test)]
#[derive(Default)]
struct PipeProbeEvents {
    state: std::sync::Mutex<PipeProbeState>,
    changed: std::sync::Condvar,
}

#[cfg(test)]
#[derive(Default)]
struct PipeProbeState {
    attached: usize,
    detached: usize,
    released: bool,
}

#[cfg(test)]
impl PipeProbeEvents {
    fn wait(&self, ready: impl Fn(&PipeProbeState) -> bool) {
        let mut state = self.state.lock().unwrap();
        while !ready(&state) {
            state = self.changed.wait(state).unwrap();
        }
    }

    /// Record a writer standing on a pipe, then hold the probe there
    /// until the test says the reader has gone.
    fn attached(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.attached += 1;
        }
        self.changed.notify_all();
        self.wait(|state| state.released);
    }

    fn detached(&self) {
        self.state.lock().unwrap().detached += 1;
        self.changed.notify_all();
    }

    fn wait_attached(&self) {
        self.wait(|state| state.attached > 0);
    }

    fn release(&self) {
        self.state.lock().unwrap().released = true;
        self.changed.notify_all();
    }

    fn wait_detached(&self) {
        self.wait(|state| state.detached > 0);
    }
}

/// [`without_hanging`] with its intervals named, so its own test
/// doesn't wait the generous ones out. Shortening them there is
/// sound in a way a wall-clock budget isn't: a plain pipe read
/// blocks however long the machine takes to schedule it, and the
/// checked-reader leg synchronises on [`PipeProbeEvents`] instead
/// of asking a grace interval to be long enough.
#[cfg(test)]
fn without_hanging_within<T: Send + 'static>(
    what: &str,
    pipes: &[PathBuf],
    probe_after: Duration,
    pipe_grace: Duration,
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    without_hanging_observed(what, pipes, probe_after, pipe_grace, limit, None, work)
}

/// [`without_hanging_within`], with the probe reporting what it does
/// where a test asks it to.
#[cfg(test)]
fn without_hanging_observed<T: Send + 'static>(
    what: &str,
    pipes: &[PathBuf],
    probe_after: Duration,
    pipe_grace: Duration,
    limit: Duration,
    events: Option<std::sync::Arc<PipeProbeEvents>>,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileTypeExt;

    /// Whether a reader still stands behind `writer`. A FIFO write
    /// end whose readers have all gone polls `POLLERR`; a poll that
    /// won't answer at all — interrupted, say — says nothing, so the
    /// writer stays and the next pass asks again.
    fn reader_stands(writer: &fs::File) -> bool {
        let mut descriptor = libc::pollfd {
            fd: writer.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one initialized pollfd, retained for the call, and
        // the descriptor belongs to `writer` for as long as it lasts.
        let answered = unsafe { libc::poll(&raw mut descriptor, 1, 0) };
        answered <= 0 || descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0
    }

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    let started = Instant::now();
    // One slot per named pipe: the writer standing on it and when
    // that writer attached, beside the earliest the pipe gets probed
    // again. Sharing a clock across pipes is what let one pipe's
    // reader answer for another's.
    let mut writers: Vec<Option<(fs::File, Duration)>> = pipes.iter().map(|_| None).collect();
    let mut probe_from = vec![probe_after; pipes.len()];
    let mut waited_on_a_pipe = false;
    loop {
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(value) => {
                assert!(
                    !waited_on_a_pipe,
                    "{what} must not hang on a pipe: a reader stood on one of its pipes \
                     for a whole grace interval, and the work only ended when the \
                     writers closed"
                );
                return value;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if waited_on_a_pipe {
                    panic!("{what} must not hang on a pipe, and its thread panicked once released");
                }
                panic!("{what} panicked on its thread");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        let elapsed = started.elapsed();
        for (index, writer) in writers.iter_mut().enumerate() {
            let Some((standing, attached)) = writer.as_ref() else {
                continue;
            };
            if !reader_stands(standing) {
                // The reader went, so whatever it was doing it
                // wasn't waiting for data. Detaching here rather
                // than at the verdict is what keeps a replacement
                // reader from inheriting the old one's clock.
                *writer = None;
                if let Some(events) = &events {
                    events.detached();
                }
            } else if elapsed.saturating_sub(*attached) >= pipe_grace {
                // Proven, so let that read end: closing the writer
                // is its end of file, and this pipe rests for a
                // grace interval so the reader can take it.
                waited_on_a_pipe = true;
                *writer = None;
                probe_from[index] = elapsed + pipe_grace;
            }
        }
        for (index, pipe) in pipes.iter().enumerate() {
            if writers[index].is_some() || elapsed < probe_from[index] {
                continue;
            }
            let Some(writer) = OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(pipe)
                .ok()
            else {
                continue;
            };
            // A fixture may have swapped the pipe for a regular
            // file meanwhile, and a writer on that proves nothing
            // about a reader.
            if writer
                .metadata()
                .is_ok_and(|metadata| metadata.file_type().is_fifo())
            {
                writers[index] = Some((writer, elapsed));
                if let Some(events) = &events {
                    events.attached();
                }
            }
        }
        if elapsed >= limit {
            writers.clear();
            if waited_on_a_pipe {
                panic!("{what} must not hang on a pipe, and it didn't end once released either");
            }
            panic!(
                "{what} didn't finish within {limit:?}, and no reader stood on \
                 its named pipes for a whole grace interval, so it hung \
                 somewhere else or named none"
            );
        }
    }
}

/// The directories one report write syncs: the report directory,
/// its parent and grandparent, plus the parent of every deeper
/// level this write created (#3437 review).
///
/// Two ancestors on every write is the chain this program creates
/// for itself in every default layout — `registry/restore/reports`
/// and `state/agentctl/watch` alike, with the tab-hygiene state
/// standing in the registry itself. Syncing them only when this
/// write created them wasn't enough, because a kill after a
/// progress write created the levels but before its syncs left the
/// final write treating them as pre-existing, and nothing later can
/// know who made them. An explicit `report_dir` can stand deeper
/// than that, so the levels this write created add their parents
/// too; the residual is a deeper explicit directory killed between
/// its creation and its syncs, where the next write still covers
/// the last two levels. The root never joins the chain, since a
/// report directory just below it isn't a reason to sync `/`, and
/// a relative directory's empty parent is `.` rather than a sync
/// that can't even open its path.
fn report_directory_chain(directory: &Path, created: &[PathBuf]) -> Vec<PathBuf> {
    let parent = |level: &Path| match level.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Some(PathBuf::from(".")),
        Some(parent) if parent == Path::new("/") => None,
        Some(parent) => Some(parent.to_path_buf()),
        None => None,
    };
    let mut chain = vec![directory.to_path_buf()];
    let mut level = directory.to_path_buf();
    for _ in 0..2 {
        let Some(next) = parent(&level) else { break };
        if chain.contains(&next) {
            break;
        }
        chain.push(next.clone());
        level = next;
    }
    for level in created {
        if let Some(parent) = parent(level) {
            if !chain.contains(&parent) {
                chain.push(parent);
            }
        }
    }
    chain
}

fn write_report(path: &Path, report: &Value) -> Result<()> {
    // A bare filename's directory is the empty path in Rust, which
    // is `.` in every sense that matters here and unopenable as
    // written.
    let directory = match path.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => return Err(fail("report path has no directory")),
    };
    let directory = directory.as_path();
    // Which ancestors this write is about to create (#3437 review),
    // for the deeper levels [`report_directory_chain`] doesn't cover
    // on every write. Syncing the report directory alone doesn't
    // make a directory this write just created durable, because its
    // entry lives in its parent.
    let mut created: Vec<PathBuf> = Vec::new();
    let mut ancestor = Some(directory);
    while let Some(level) = ancestor {
        if fs::symlink_metadata(level).is_ok() {
            break;
        }
        created.push(level.to_path_buf());
        ancestor = level.parent();
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| fail(format!("cannot create {}: {error}", directory.display())))?;
    let temporary = directory.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("report"),
        std::process::id()
    ));
    let mut bytes = serde_json::to_vec_pretty(report).map_err(|error| fail(error.to_string()))?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
    fs::rename(&temporary, path)
        .map_err(|error| fail(format!("cannot publish {}: {error}", path.display())))?;
    // The directory too (#3437 review), as `atomic_json` already
    // does for the driver. Consumption now spends a custody carry
    // on the strength of this write, and carry removal syncs its
    // own directory, so syncing only the temporary file left a
    // power loss able to persist the deletion while losing the
    // rename that justified it. The writer itself stays, since it
    // also creates the report directory and its errors name the
    // report; a sync that won't land is a failed write, which is
    // what keeps the carries standing.
    // The whole chain, on every write and on the same terms: a sync
    // that won't land is a failed write, which is what keeps the
    // carries standing when consumption was waiting on it. The
    // heartbeat pays two extra directory syncs every five seconds
    // for this, which is the cheap side of a report a power loss
    // can't find.
    for level in report_directory_chain(directory, &created) {
        crate::agent::sync_directory(&level).map_err(|error| {
            fail(format!(
                "cannot sync {} after publishing {}: {error}",
                level.display(),
                path.display()
            ))
        })?;
    }
    Ok(())
}

/// Best-effort progress for a restore still running (#1934): the same
/// report shape as the final one, never complete, with the lanes finished
/// so far under `agents`. A unit timeout kills the run, not the evidence:
/// the restarted run resumes from these rows instead of starting over.
fn write_progress_report(path: &Path, report: &Value, at: f64) {
    let mut partial = report.clone();
    partial["complete"] = json!(false);
    partial["in_progress"] = json!(true);
    partial["finished_at"] = json!(at);
    let _ = write_report(path, &partial);
}

/// Best-effort evidence for a restore that failed before its final report
/// (#975: at boot the journal may be unreadable, so this file is the only
/// record of why nothing came back). Never marks the boot complete, so the
/// already-restored check and the unit's bounded retry still apply.
fn write_partial_report(path: &Path, report: &Value, finished_at: f64, error: &str) {
    let mut partial = report.clone();
    partial["complete"] = json!(false);
    partial["error"] = json!(error);
    partial["finished_at"] = json!(finished_at);
    let _ = write_report(path, &partial);
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The slot manager one record settled on (#3328 review), as
/// `slot_manager_for_record` answers it. A registry-wide option
/// couldn't say this: a lane whose record pins the only manager
/// there is got no remount, no reboot hold and no transfer, while
/// a hand-edited pin has to refuse that lane alone rather than
/// fail the restore or fall through to somebody else's manager.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SlotManager {
    Found(PathBuf),
    Missing,
    Refused(String),
}

impl SlotManager {
    fn path(&self) -> Option<&Path> {
        match self {
            SlotManager::Found(path) => Some(path),
            SlotManager::Missing | SlotManager::Refused(_) => None,
        }
    }

    /// What makes two settlements the same manager for grouping: a
    /// found manager by its canonical path, so a pin spelled
    /// through a symlink doesn't remount a project its registry
    /// manager already remounted, while each refused pin stays its
    /// own, since its reason names its lane.
    fn key(&self) -> String {
        match self {
            SlotManager::Found(path) => {
                format!("found:{}", canonical_project(path).display())
            }
            SlotManager::Missing => "missing".to_owned(),
            SlotManager::Refused(reason) => format!("refused:{reason}"),
        }
    }
}

/// One `wrkslots image status` check: the project and manager it
/// ran for, beside the report row it earned. A project can carry
/// several, one per manager its lanes settled on, and a lane's
/// bind evidence is the check its own manager ran.
struct SlotImageCheck {
    project: PathBuf,
    manager: SlotManager,
    row: Value,
}

/// `wrkslots image status`: every wrkslots command remounts unmounted image slots on load.
fn remount_slot_images(host: &dyn Host, manager: &SlotManager, project: &Path) -> Value {
    let wrkslots = match manager {
        SlotManager::Found(wrkslots) => wrkslots,
        SlotManager::Missing => {
            return json!({"action": "skipped", "reason": "no wrkslots configured (PATH is never consulted)", "project": project, "wrkslots": Value::Null});
        }
        SlotManager::Refused(reason) => {
            return json!({"action": "failed", "project": project, "wrkslots": Value::Null, "status": Value::Null, "slots": [], "mounted": [], "warnings": [], "detail": reason});
        }
    };
    let argv = vec![
        wrkslots.display().to_string(),
        "image".to_owned(),
        "status".to_owned(),
    ];
    let outcome = host.run(&argv, Some(project), Duration::from_secs(120));
    let mounted = outcome
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("wrkslots: mounted "))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // A failed mount is only a warning with exit status 0, so read the warning itself.
    // Both wordings count (#1130 D3): a per-slot image and the shared worktrees image.
    let warnings = outcome
        .stderr
        .lines()
        .filter(|line| {
            line.contains("slot image not mounted") || line.contains("worktrees image not mounted")
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let image_backed = if outcome.status == Some(0) {
        image_backed_slots(&outcome.stdout).map_or(Value::Null, |count| json!(count))
    } else {
        Value::Null
    };
    json!({
        "action": if outcome.status == Some(0) && warnings.is_empty() { "ran" } else { "failed" },
        "command": argv,
        "project": project,
        "wrkslots": wrkslots,
        "status": outcome.status,
        "image_backed": image_backed,
        "slots": if outcome.status == Some(0) { image_slot_entries(&outcome.stdout) } else { Vec::new() },
        "mounted": mounted,
        "warnings": warnings,
        "detail": if outcome.status == Some(0) { Value::Null } else { json!(outcome.stderr.trim()) },
    })
}

/// Canonical form of a project path for comparison and ordering; an
/// unresolvable path compares as written.
fn canonical_project(project: &Path) -> PathBuf {
    fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf())
}

/// Every wrkslots project a restore must remount (#2089): the restore
/// project first, then the distinct canonicalised projects recorded by
/// the desired slotted agents (`slot_agents`, self-referential records
/// already healed), sorted for determinism. One project's failure never
/// blocks the others because each gets its own `remount_slot_images` run.
fn slot_image_projects(boxed: &[SlotAgent], restore_project: &Path) -> Vec<PathBuf> {
    let restore_canonical = canonical_project(restore_project);
    let mut rest: Vec<PathBuf> = boxed
        .iter()
        .map(|agent| canonical_project(&agent.project))
        .filter(|project| *project != restore_canonical)
        .collect();
    rest.sort();
    rest.dedup();
    let mut projects = vec![restore_project.to_path_buf()];
    projects.extend(rest);
    projects
}

/// Remount every covered project through every manager its lanes
/// settled on (#2089, #3328 review), in report order: the restore
/// project first, then the other recorded projects sorted. The
/// registry-wide manager leads the restore project when there is
/// one, because that project is remounted whether or not a lane
/// records it, and a lane that settled on that same manager shares
/// its check. A shell-only lane's pin is simply another manager
/// here — the only one, when the registry resolved none — so its
/// project remounts through the pin instead of reading skipped
/// beside a slot nobody mounted. One check's failure never blocks
/// the others.
fn slot_image_checks(
    host: &dyn Host,
    boxed: &[SlotAgent],
    restore_project: &Path,
    registry_manager: Option<&Path>,
) -> Vec<SlotImageCheck> {
    let mut checks = Vec::new();
    for (index, project) in slot_image_projects(boxed, restore_project)
        .into_iter()
        .enumerate()
    {
        let mut managers: Vec<SlotManager> = Vec::new();
        if let Some(manager) = registry_manager.filter(|_| index == 0) {
            managers.push(SlotManager::Found(manager.to_path_buf()));
        }
        for agent in boxed
            .iter()
            .filter(|agent| canonical_project(&agent.project) == canonical_project(&project))
        {
            if !managers
                .iter()
                .any(|manager| manager.key() == agent.manager.key())
            {
                managers.push(agent.manager.clone());
            }
        }
        if managers.is_empty() {
            managers.push(SlotManager::Missing);
        }
        for manager in managers {
            let row = remount_slot_images(host, &manager, &project);
            checks.push(SlotImageCheck {
                project: project.clone(),
                manager,
                row,
            });
        }
    }
    checks
}

/// The image check `agent`'s own manager ran for its project, when
/// one did. Matching the project alone would hand a shell-only lane
/// the registry manager's evidence about a slot registry it may
/// not even keep.
fn agent_image_check<'a>(
    checks: &'a [SlotImageCheck],
    agent: &SlotAgent,
) -> Option<&'a SlotImageCheck> {
    checks.iter().find(|check| {
        canonical_project(&check.project) == canonical_project(&agent.project)
            && check.manager.key() == agent.manager.key()
    })
}

/// Per-slot budget for one `wrkslots eden restart-slot-daemons` run
/// (#2758): the daemon-requiring probe (socket, info, host mount
/// read), the unit-state queries, the manager start, and the
/// re-probe are each capped inside the verb; the verb enforces a
/// 180 s per-slot deadline across a slot's checkouts (every call
/// clipped to the time left), so this 200 s budget leaves margin
/// for startup and output, and a slow slot refuses alone instead
/// of timing out the whole run and losing every slot's row.
const EDEN_PER_SLOT_TIMEOUT_SECONDS: u64 = 200;

/// The slot directory of `slot` as restore can derive it without a
/// wrkslots call (#1977): a recorded slot path named for the slot
/// (#3195), the nearest ancestor of an agent's recorded working
/// directory named for the slot, or an image-status location named
/// for the slot (the same location `verify_slot_bind` checks),
/// provided it canonicalises inside the restore project. Every
/// candidate carries the slot's name, so a stale or wrong recorded
/// path inside the project can't make restore probe another
/// directory's `.eden-state` and skip the daemon restart. An Eden
/// mount outside the project is never mistaken for its slot
/// directory. `None` means restore cannot tell where the slot lives.
fn eden_slot_dir(
    slot: &str,
    agents: &[&SlotAgent],
    images: &Value,
    restore_canonical: &Path,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for agent in agents {
        if let Some(slot_path) = agent
            .slot_path
            .as_deref()
            .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some(slot))
        {
            candidates.push(slot_path.to_path_buf());
        }
        if let Some(cwd) = agent.cwd.as_deref() {
            for ancestor in cwd.ancestors() {
                if ancestor.file_name().and_then(|name| name.to_str()) == Some(slot) {
                    candidates.push(ancestor.to_path_buf());
                    break;
                }
            }
        }
    }
    if let Some(entries) = images["slots"].as_array() {
        for entry in entries {
            if let Some(location) = entry["location"].as_str() {
                let location = Path::new(location);
                if location.file_name().and_then(|name| name.to_str()) == Some(slot) {
                    candidates.push(location.to_path_buf());
                }
            }
        }
    }
    candidates.into_iter().find(|directory| {
        fs::canonicalize(directory).is_ok_and(|canonical| canonical.starts_with(restore_canonical))
    })
}

/// The Eden rows in one verb run's stdout, and whether the whole
/// document parsed (#2758). The verb writes each row as its slot
/// finishes and this run keeps the partial stdout on timeout, so a
/// verb killed mid-run still leaves complete row objects behind:
/// parse the whole document when it is intact, else salvage every
/// complete object in the `eden_daemons` array (stopping at the
/// array's closing bracket or the first truncated object), so
/// finished slots keep their rows instead of all reading refused.
fn parse_eden_rows(stdout: &str) -> (Vec<Value>, bool) {
    if let Some(rows) = serde_json::from_str::<Value>(stdout)
        .ok()
        .and_then(|document| document["eden_daemons"].as_array().cloned())
    {
        return (rows, true);
    }
    let Some(key) = stdout.find("\"eden_daemons\"") else {
        return (Vec::new(), false);
    };
    let Some(open) = stdout[key..].find('[') else {
        return (Vec::new(), false);
    };
    let bytes = stdout.as_bytes();
    let mut rows = Vec::new();
    let mut index = key + open + 1;
    while index < bytes.len() {
        match bytes[index] {
            b' ' | b'\t' | b'\n' | b'\r' | b',' => index += 1,
            b']' => break,
            b'{' => {
                let start = index;
                let mut depth = 0i32;
                let mut in_string = false;
                let mut escaped = false;
                let mut end = None;
                while index < bytes.len() {
                    let byte = bytes[index];
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if byte == b'\\' {
                            escaped = true;
                        } else if byte == b'"' {
                            in_string = false;
                        }
                    } else if byte == b'"' {
                        in_string = true;
                    } else if byte == b'{' || byte == b'[' {
                        depth += 1;
                    } else if byte == b'}' || byte == b']' {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(index + 1);
                            break;
                        }
                        if depth < 0 {
                            break;
                        }
                    }
                    index += 1;
                }
                let Some(end) = end else { break };
                match serde_json::from_str::<Value>(&stdout[start..end]) {
                    Ok(row) if row.is_object() && row["slot"].is_string() => rows.push(row),
                    _ => break,
                }
                index = end;
            }
            _ => break,
        }
    }
    (rows, false)
}

/// Restart the per-slot Eden daemons of this registry's own slotted agents
/// (#1977, #2089): one `wrkslots eden restart-slot-daemons` run per
/// covered project and manager, naming every Eden slot that pair
/// covers at once, with that project as the verb's root and working
/// directory. The covered pairs are the image checks
/// (`slot_images_by_project`: the restore project plus every distinct
/// project recorded by a slotted agent, one check per manager its
/// lanes settled on). A slot is its name, its project and its
/// manager together here, so two projects keeping a slot under one
/// name, or one project whose lanes pinned different managers,
/// never merge into a run only one of them asked for. Launching
/// wrkslots loads every active record, so a
/// run per slot — git slots included — was pure cost before the slot
/// holds on every boot. Slots restore can prove non-Eden itself never
/// reach the verb: when the slot directory is derivable (see
/// `eden_slot_dir`, canonicalised against the slot's own project) and
/// `<slot>/.eden-state` is absent, exactly as the verb classifies it,
/// the slot's `skipped` row is synthesised here, so a git-only project
/// produces no invocation at all. A slot whose directory cannot be
/// derived is passed to the verb, which classifies it. Because this verb
/// starts processes, a slot recorded under no covered project gets a
/// `refused` row without any invocation, and a slot whose own image
/// check did not run (its status call failed) is refused without an
/// invocation for that pair, while the others restart normally.
/// The wrkslots binary is the one each lane settled on, its record's
/// pin included, as the check that covers it already resolved it. The
/// outer timeout scales with the slots in each run (`EDEN_PER_SLOT_TIMEOUT_SECONDS` each; the verb
/// caps every call inside). Every other failure — no binary configured,
/// a failed or unparsable verb run, an Eden slot the verb did not
/// report — degrades to a per-slot `refused` row here and never fails
/// restore. The verb's own rows pass through in full (every checkout's
/// row included) with each slot's agents named; only a slot passed to
/// the verb with no row at all earns a synthesised refusal, so a
/// `skipped` git slot is never counted as an Eden refusal.
fn restart_eden_daemons(
    host: &dyn Host,
    boxed: &[SlotAgent],
    covered: &[SlotImageCheck],
) -> Vec<Value> {
    if boxed.is_empty() {
        return Vec::new();
    }
    // A slot as one manager keeps it in one project. The name alone
    // doesn't identify it once lanes can pin different managers.
    type EdenSlot = (String, PathBuf, String);
    let cover_for = |agent: &SlotAgent| -> Option<usize> {
        covered.iter().position(|check| {
            canonical_project(&check.project) == canonical_project(&agent.project)
                && check.manager.key() == agent.manager.key()
        })
    };
    let mut slot_agents: BTreeMap<EdenSlot, Vec<String>> = BTreeMap::new();
    let mut slot_records: BTreeMap<EdenSlot, Vec<&SlotAgent>> = BTreeMap::new();
    for agent in boxed {
        let slot = (
            agent.slot.clone(),
            canonical_project(&agent.project),
            agent.manager.key(),
        );
        slot_agents
            .entry(slot.clone())
            .or_default()
            .push(agent.name.clone());
        slot_records.entry(slot).or_default().push(agent);
    }
    // The project each slot is settled or invoked under (its covered
    // project's recorded path, or its own recorded project when refused
    // as foreign), for the rows assembled below.
    let mut slot_row_project: BTreeMap<EdenSlot, PathBuf> = BTreeMap::new();
    let mut settled: BTreeMap<EdenSlot, Value> = BTreeMap::new();
    let mut verb_slots: Vec<Vec<EdenSlot>> = covered.iter().map(|_| Vec::new()).collect();
    for (key, agents) in &slot_agents {
        let slot = &key.0;
        let record = slot_records[key][0];
        let recorded_project = &record.project;
        let Some(check) = cover_for(record) else {
            slot_row_project.insert(key.clone(), recorded_project.clone());
            settled.insert(
                key.clone(),
                json!({
                    "slot": slot,
                    "agents": agents,
                    "project": recorded_project,
                    "status": "refused",
                    "reason": format!(
                        "slot project {} is not among the projects this restore covers; the slot was not passed to wrkslots",
                        recorded_project.display()
                    ),
                }),
            );
            continue;
        };
        let row_project = covered[check].project.clone();
        let images = &covered[check].row;
        slot_row_project.insert(key.clone(), row_project.clone());
        let project_canonical = canonical_project(&row_project);
        let has_state = eden_slot_dir(slot, &slot_records[key], images, &project_canonical)
            .map(|directory| directory.join(".eden-state").symlink_metadata().is_ok());
        if has_state == Some(false) {
            settled.insert(
                key.clone(),
                json!({
                    "slot": slot,
                    "checkout": null,
                    "mount": null,
                    "config_dir": null,
                    "agents": agents,
                    "project": row_project,
                    "status": "skipped",
                    "reason": "slot has no Eden checkout; no Eden daemon to restart",
                }),
            );
            continue;
        }
        if record.manager.path().is_none() {
            let reason = match &record.manager {
                SlotManager::Refused(reason) => {
                    format!("{reason}; the slot's Eden daemon was not restarted")
                }
                _ => "no wrkslots configured (PATH is never consulted); the slot's Eden daemon was not restarted".to_owned(),
            };
            settled.insert(
                key.clone(),
                json!({
                    "slot": slot,
                    "agents": agents,
                    "project": row_project,
                    "status": "refused",
                    "reason": reason,
                }),
            );
            continue;
        }
        if images["action"].as_str() != Some("ran") {
            settled.insert(
                key.clone(),
                json!({
                    "slot": slot,
                    "agents": agents,
                    "project": row_project,
                    "status": "refused",
                    "reason": format!(
                        "slot images for project {} did not run successfully (action {}); the slot's Eden daemon was not restarted",
                        row_project.display(),
                        images["action"].as_str().unwrap_or("unknown")
                    ),
                }),
            );
            continue;
        }
        verb_slots[check].push(key.clone());
    }
    let mut verb_rows: BTreeMap<EdenSlot, Vec<Value>> = BTreeMap::new();
    let mut verb_outcomes: BTreeMap<EdenSlot, (Option<i32>, String)> = BTreeMap::new();
    let mut extra_rows: Vec<Value> = Vec::new();
    for (check, slots) in covered.iter().zip(&verb_slots) {
        if slots.is_empty() {
            continue;
        }
        let project = &check.project;
        let wrkslots = check
            .manager
            .path()
            .expect("verb slots imply a wrkslots binary");
        eprintln!(
            "agentctl restore: restarting Eden daemons for slots {}",
            slots
                .iter()
                .map(|slot| slot.0.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut argv = wrkslots_argv(wrkslots, project, &["eden", "restart-slot-daemons"]);
        for slot in slots {
            argv.push("--slot".to_owned());
            argv.push(slot.0.clone());
        }
        argv.push("--format".to_owned());
        argv.push("json".to_owned());
        let outcome = host.run_partial(
            &argv,
            Some(project),
            Duration::from_secs(EDEN_PER_SLOT_TIMEOUT_SECONDS * slots.len() as u64),
        );
        let (mut reported, complete) = parse_eden_rows(&outcome.stdout);
        if !complete {
            // Salvage mode: the verb did not finish its document, so
            // the last reported slot may have checkouts after its
            // last row that were never checked. Refuse them by name
            // instead of reading the slot as fully reported; slots
            // with no row already earn a synthesised refusal below.
            if let Some(last_slot) = reported
                .last()
                .and_then(|row| row["slot"].as_str())
                .map(str::to_owned)
            {
                reported.push(json!({
                    "slot": last_slot,
                    "checkout": null,
                    "mount": null,
                    "config_dir": null,
                    "status": "refused",
                    "reason": "wrkslots eden restart-slot-daemons did not finish; checkouts after the last reported row may not have been checked",
                }));
            }
        }
        for mut row in reported {
            let row_slot = row["slot"].as_str().unwrap_or_default().to_owned();
            row["project"] = json!(project);
            // The verb names slots alone, and this run asked one
            // manager about one project, so the run itself is what
            // says which slot a row belongs to.
            match slots.iter().find(|slot| slot.0 == row_slot) {
                Some(key) => {
                    row["agents"] = json!(slot_agents[key]);
                    verb_rows.entry(key.clone()).or_default().push(row);
                }
                None => extra_rows.push(row),
            }
        }
        for slot in slots {
            verb_outcomes.insert(slot.clone(), (outcome.status, outcome.stderr.clone()));
        }
    }
    let mut rows: Vec<Value> = Vec::new();
    for (key, agents) in &slot_agents {
        let slot = &key.0;
        if let Some(row) = settled.remove(key) {
            rows.push(row);
            continue;
        }
        let row_project = slot_row_project
            .get(key)
            .cloned()
            .unwrap_or_else(|| slot_records[key][0].project.clone());
        match verb_rows.remove(key) {
            Some(mut mine) if !mine.is_empty() => rows.append(&mut mine),
            _ => {
                let detail = match verb_outcomes.get(key) {
                    Some((Some(status), stderr)) => {
                        format!("exit {status}: {}", first_error_lines(stderr))
                    }
                    Some((None, stderr)) => {
                        format!("it did not finish: {}", first_error_lines(stderr))
                    }
                    None => "the verb was not run".to_owned(),
                };
                rows.push(json!({
                    "slot": slot,
                    "agents": agents,
                    "project": row_project,
                    "status": "refused",
                    "reason": format!(
                        "wrkslots eden restart-slot-daemons did not report slot {slot}: {detail}"
                    ),
                }));
            }
        }
    }
    rows.append(&mut extra_rows);
    rows
}

/// Each image-backed slot `wrkslots image status` listed, with its mounted location
/// and phase, for the pre-revive bind check (#1130 D3).
fn image_slot_entries(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| {
            let (slot, rest) = line.split_once(" at ")?;
            if !slot.contains('/') || !line.trim_end().ends_with(')') {
                return None;
            }
            let (location, phase) = rest.rsplit_once(" (")?;
            Some(json!({
                "slot": slot,
                "location": location,
                "phase": phase.trim_end_matches(')'),
            }))
        })
        .collect()
}

/// How many image-backed slots `wrkslots image status` listed, when its output says.
///
/// The human format prints `no image-backed slots`, or one unindented
/// `TYPE/NAME at LOCATION (PHASE)` line per slot with indented detail lines under it.
fn image_backed_slots(stdout: &str) -> Option<usize> {
    if stdout
        .lines()
        .any(|line| line.trim() == "no image-backed slots")
    {
        return Some(0);
    }
    let count = stdout
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter(|line| {
            line.split_once(" at ")
                .is_some_and(|(slot, _)| slot.contains('/'))
                && line.trim_end().ends_with(')')
        })
        .count();
    (count > 0).then_some(count)
}

/// The first two meaningful lines of a command's error output, for a one-line message.
fn first_error_lines(stderr: &str) -> String {
    const WIDTH: usize = 240;
    let lines = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("wrkslots: mounted "))
        .take(2)
        .map(|line| {
            if line.chars().count() > WIDTH {
                format!("{}...", line.chars().take(WIDTH).collect::<String>())
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        "no error output".to_owned()
    } else {
        lines.join(" / ")
    }
}

/// One self-explanatory line about a slot-image check: what ran, what it found, what to do.
fn describe_slot_images(images: &Value) -> String {
    let command = images["command"].as_array().map_or_else(
        || "wrkslots image status".to_owned(),
        |argv| {
            argv.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        },
    );
    let project = images["project"]
        .as_str()
        .unwrap_or("the project directory");
    let mounted = images["mounted"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let warnings = images["warnings"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(|line| {
                    line.split_once("slot image not mounted:")
                        .or_else(|| line.split_once("worktrees image not mounted:"))
                        .map_or(line, |(_, rest)| rest)
                        .trim()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let remounted = if mounted.is_empty() {
        String::new()
    } else {
        format!(
            "; remounted {} first: {}",
            mounted.len(),
            mounted.join(", ")
        )
    };
    match images["action"].as_str() {
        Some("skipped") => format!(
            "slot images not checked: {}",
            images["reason"].as_str().unwrap_or("no reason recorded")
        ),
        // A refused pin ran nothing, so no command stands to blame.
        Some("failed") if images["command"].is_null() => format!(
            "slot images in {project} were not checked or remounted: {}",
            images["detail"].as_str().unwrap_or("no reason recorded")
        ),
        Some("ran") => {
            if !mounted.is_empty() {
                format!(
                    "remounted {} slot image(s): {}",
                    mounted.len(),
                    mounted.join(", ")
                )
            } else {
                match images["image_backed"].as_u64() {
                    Some(0) => "no image-backed slots".to_owned(),
                    Some(count) => {
                        format!("all {count} image-backed slot(s) already mounted")
                    }
                    None => "no slot image needed remounting".to_owned(),
                }
            }
        }
        _ => match images["status"].as_i64() {
            Some(0) => format!(
                "{} slot image warning(s) from `{command}`: {}{remounted}; run `{command}` in {project} for details",
                warnings.len(),
                if warnings.is_empty() {
                    "no warning text".to_owned()
                } else {
                    warnings.join("; ")
                }
            ),
            status => format!(
                "`{command}` {} in {project}: {}{remounted}; slot images were not checked or remounted",
                status.map_or_else(
                    || "did not finish (it could not start or timed out)".to_owned(),
                    |code| format!("exited {code}")
                ),
                first_error_lines(images["detail"].as_str().unwrap_or(""))
            ),
        },
    }
}

fn wait_for_herdr<A: ManagedApi + ?Sized>(client: &A, host: &dyn Host, wait: Duration) -> Value {
    let started = host.now();
    // Wall time, so a backward clock step must neither stretch a zero
    // wait into a sleep and another sample (#2893) nor report a
    // negative wait.
    let waited = || (host.now() - started).max(0.0).round();
    loop {
        match client.panes() {
            Ok(_) => {
                return json!({"ready": true, "waited_seconds": waited()});
            }
            Err(error) => {
                if wait.is_zero() || host.now() - started >= wait.as_secs_f64() {
                    return json!({
                        "ready": false,
                        "waited_seconds": waited(),
                        "detail": error.to_string(),
                    });
                }
                host.sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Wait, bounded, for the configured user certificate to be usable (#1137):
/// at boot it is often renewed moments after the restore unit starts, and
/// launching before it exists burns every lane on a certificate it cannot
/// use. Returns whether agents may start and the report row. Unconfigured
/// means no gate, as before; a dry run samples once and never waits.
fn wait_for_certificate(host: &dyn Host, config: &RestoreConfig, dry_run: bool) -> (bool, Value) {
    let Some(path) = config.certificate_file.as_ref() else {
        return (true, json!({"present": null, "detail": "not configured"}));
    };
    let wait = if dry_run {
        0
    } else {
        config
            .certificate_wait_seconds
            .unwrap_or(config.herdr_wait_seconds)
    };
    let started = host.now();
    // Wall time, as in `wait_for_herdr`: a backward clock step must
    // neither stretch a zero wait into a sleep and another sample
    // (#2893) nor report a negative wait.
    let waited = || (host.now() - started).max(0.0).round();
    loop {
        let now_millis = (host.now() * 1000.0) as i64;
        match crate::credentials::certificate_state(path, now_millis) {
            crate::credentials::CertificateState::Valid => {
                return (
                    true,
                    json!({
                        "present": true,
                        "valid": true,
                        "path": path,
                        "waited_seconds": waited(),
                    }),
                );
            }
            state => {
                if wait == 0 || host.now() - started >= wait as f64 {
                    let (present, detail) = match state {
                        crate::credentials::CertificateState::Missing => (false, "missing"),
                        crate::credentials::CertificateState::Unusable(detail) => (true, detail),
                        crate::credentials::CertificateState::Valid => unreachable!(),
                    };
                    let remedy = config.certificate_fetch.clone().unwrap_or_else(|| {
                        format!("fetch the user certificate to {}", path.display())
                    });
                    eprintln!(
                        "agentctl restore: user certificate unusable at {} ({detail}); run: {remedy}",
                        path.display()
                    );
                    return (
                        false,
                        json!({
                            "present": present,
                            "valid": false,
                            "path": path,
                            "detail": detail,
                            "remedy": remedy,
                            "waited_seconds": waited(),
                        }),
                    );
                }
                host.sleep(Duration::from_secs(2));
            }
        }
    }
}

/// A proven own workspace: its id, every record's status by name,
/// and its scoped pane listing.
type OwnWorkspaceProof = (String, Vec<(String, Value)>, Vec<crate::client::Pane>);

/// The registry's own workspace, proven as the tidy and hygiene
/// prove it (#2807, #2882): the `workspace` policy label resolves to
/// exactly one Herdr workspace, every record reads, the workspace
/// holds a verified claim of this registry, and the designated
/// coordinator's workspace agrees.
fn prove_own_workspace<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    config: &RestoreConfig,
    names: &[String],
) -> std::result::Result<OwnWorkspaceProof, String> {
    let own = resolve_own_label(client, registry)?;
    let records: Vec<(String, Value)> = names
        .iter()
        .map(|name| {
            manager
                .census_record(name)
                .map(|status| (name.clone(), status))
                .map_err(|error| format!("record {name} unreadable: {error}"))
        })
        .collect::<std::result::Result<_, _>>()?;
    let panes = client
        .panes_in_workspace(&own)
        .map_err(|error| format!("workspace pane listing unreadable: {error}"))?;
    if !records.iter().any(|(_, status)| {
        status["workspace_id"].as_str() == Some(own.as_str())
            && status["pane_id"]
                .as_str()
                .is_some_and(|pane| panes.iter().any(|found| found.pane_id == pane))
    }) {
        return Err(format!("workspace {own} holds no verified claim of ours"));
    }
    if config
        .coordinator
        .as_deref()
        .and_then(|name| records.iter().find(|(record, _)| record == name))
        .and_then(|(_, status)| status["workspace_id"].as_str())
        .is_some_and(|workspace| workspace != own)
    {
        return Err("policy label and the coordinator's workspace disagree".to_owned());
    }
    Ok((own, records, panes))
}

/// Whether `facts`' tab is a protected coordinator's (#2733), by
/// every claim [`crate::tabs::protected_tabs`] reads: a protected
/// seat or viewer tab, a listed protected pane, or the tab Herdr
/// places a protected live pane the listing missed in. Any
/// protected coordinator's, not only the restoring agent's: a tab
/// carrying another lane's label can still hold the coordinator.
fn protected_coordinator_tab(
    protected: &std::collections::BTreeSet<String>,
    seats: &[crate::tabs::SeatClaim],
    viewers: &[(String, String)],
    facts: &crate::tabs::DeadNamedTabFacts,
) -> bool {
    seats.iter().any(|seat| {
        protected.contains(&seat.agent)
            && (seat.tab_id.as_deref() == Some(facts.tab_id.as_str())
                || seat.live_tab() == Some(facts.tab_id.as_str())
                || seat
                    .pane_id
                    .as_deref()
                    .is_some_and(|pane| facts.panes.iter().any(|found| found.pane_id == pane)))
    }) || viewers
        .iter()
        .any(|(owner, viewer)| protected.contains(owner) && *viewer == facts.tab_id)
}

/// Whether a fresh registry reload claims `pane`/`tab` against a
/// sweep close (#2882): any other record naming the pane or tab (seat
/// or viewer), the restoring record naming the pane, the restoring
/// record newly naming the tab it did not record at classification
/// time, or any record's live fate placing a different pane in the
/// tab (#2733). The restoring record's own recorded tab, unchanged,
/// does not block closing a replacement pane inside it.
fn sweep_claimed_now<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    restoring: &str,
    planned_recorded_tab: Option<&str>,
    pane: &str,
    tab: &str,
) -> std::result::Result<bool, String> {
    let (seats, viewers) = reload_seats(client, manager, registry, None)?;
    Ok(seats.iter().any(|seat| {
        seat.places_live_pane_in(tab, Some(pane))
            || if seat.agent == restoring {
                seat.pane_id.as_deref() == Some(pane)
                    || (seat.tab_id.as_deref() == Some(tab) && planned_recorded_tab != Some(tab))
            } else {
                seat.pane_id.as_deref() == Some(pane) || seat.tab_id.as_deref() == Some(tab)
            }
    }) || viewers.iter().any(|(_, viewer)| viewer == tab))
}

/// Replace the dead same-named tabs Herdr auto-restored for `name`
/// before revive launches it (#2882): classify every own-workspace
/// tab labelled with the agent's name, leave the chosen reusable
/// shell for revive, close dead panes, dead tabs and non-chosen
/// duplicates with no grace under fresh close-time re-checks, and
/// report every tab. A same-named tab in another workspace is
/// reported only. Returns the report rows and, when classification
/// could not run, the reason closes were skipped.
#[allow(clippy::too_many_arguments)]
fn replace_dead_named_tabs<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    config: &RestoreConfig,
    names: &[String],
    name: &str,
    dry_run: bool,
) -> (Vec<Value>, Option<String>) {
    let (own, records, scoped) = match prove_own_workspace(client, manager, registry, config, names)
    {
        Ok(proven) => proven,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let Some((_, record)) = records.iter().find(|(record, _)| record == name) else {
        return (Vec::new(), Some(format!("record {name} unreadable")));
    };
    let record = record.clone();
    let planned_recorded_tab = record["tab_id"].as_str().map(str::to_owned);
    let labels = match client.tab_labels(&own) {
        Ok(labels) => labels,
        Err(error) => return (Vec::new(), Some(format!("tab listing unreadable: {error}"))),
    };
    let (seats, viewers) = match reload_seats(client, manager, registry, Some(&scoped)) {
        Ok(reloaded) => reloaded,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let viewer_tabs: Vec<String> = viewers.iter().map(|(_, tab)| tab.clone()).collect();
    // Shown order: first appearance in the scoped listing, then the
    // remaining labelled tabs in listing order.
    let mut tab_order: Vec<String> = Vec::new();
    for pane in &scoped {
        if labels.get(&pane.tab_id).map(String::as_str) == Some(name)
            && !tab_order.contains(&pane.tab_id)
        {
            tab_order.push(pane.tab_id.clone());
        }
    }
    for tab in labels.keys() {
        if labels.get(tab).map(String::as_str) == Some(name) && !tab_order.contains(tab) {
            tab_order.push(tab.clone());
        }
    }
    let mut classified: Vec<(crate::tabs::DeadNamedTabFacts, crate::tabs::DeadNamedClass)> =
        Vec::new();
    for tab in &tab_order {
        let occupants: Vec<&crate::client::Pane> =
            scoped.iter().filter(|pane| &pane.tab_id == tab).collect();
        let mut pane_facts = Vec::new();
        for occupant in &occupants {
            let info = client.pane_info(&occupant.pane_id).ok();
            let claimed_by_other = seats.iter().any(|seat| {
                seat.agent != name
                    && (seat.pane_id.as_deref() == Some(occupant.pane_id.as_str())
                        || seat.tab_id.as_deref() == Some(tab.as_str())
                        || seat.live_tab() == Some(tab.as_str()))
            }) || viewers
                .iter()
                .any(|(owner, viewer)| owner != name && viewer == tab);
            let agent_reported = info.as_ref().is_some_and(|info| info.agent.is_some());
            let probe = info.is_some() && !claimed_by_other && !agent_reported;
            let (idle_shell, composer_text, composer_readable) = if probe {
                let idle = client
                    .pane_is_idle_shell(&occupant.pane_id)
                    .map_err(|error| error.to_string());
                let (text, readable) = match client.read_screen_with_runtime(
                    &occupant.pane_id,
                    &crate::agent::SystemRuntime::default(),
                ) {
                    Ok(screen) => (crate::tabs::composer_holds_text(&screen), true),
                    Err(_) => (false, false),
                };
                (idle, text, readable)
            } else {
                (Err("not probed".to_owned()), false, false)
            };
            pane_facts.push(crate::tabs::DeadNamedPaneFacts {
                pane_id: occupant.pane_id.clone(),
                terminal_id: info.as_ref().and_then(|info| info.terminal_id.clone()),
                cwd: info
                    .as_ref()
                    .map(|info| info.cwd.clone())
                    .unwrap_or_default(),
                agent_reported,
                idle_shell,
                process_missing: client
                    .pane_process_missing(&occupant.pane_id)
                    .unwrap_or(false),
                composer_text,
                composer_readable,
            });
        }
        let tab_report = occupants
            .is_empty()
            .then(|| client.tab_info(tab).map_err(|error| error.to_string()));
        let facts = crate::tabs::DeadNamedTabFacts {
            tab_id: tab.clone(),
            panes: pane_facts,
            is_recorded_tab: planned_recorded_tab.as_deref() == Some(tab.as_str()),
            is_viewer_tab: record["viewer_tab_id"].as_str() == Some(tab.as_str()),
            listed: true,
            tab_report,
            seats: seats.clone(),
            viewer_tabs: viewer_tabs.clone(),
            restoring: name.to_owned(),
            record_cwd: record["cwd"].as_str().unwrap_or_default().to_owned(),
        };
        let class = crate::tabs::classify_dead_named_tab(&facts, &own);
        classified.push((facts, class));
    }
    let pairs: Vec<(
        &crate::tabs::DeadNamedTabFacts,
        &crate::tabs::DeadNamedClass,
    )> = classified
        .iter()
        .map(|(facts, class)| (facts, class))
        .collect();
    // The chosen reusable tab is the one revive relaunches into:
    // revive's orphan search runs only when the recorded pane is
    // missing, so a present recorded pane leaves only its own tab
    // reusable and every other reusable duplicate closes.
    let recorded_present = seats.iter().any(|seat| {
        seat.agent == name && matches!(seat.fate, Some(crate::tabs::PaneFate::Live { .. }))
    });
    let chosen = if recorded_present {
        classified
            .iter()
            .find(|(facts, class)| {
                facts.is_recorded_tab && *class == crate::tabs::DeadNamedClass::Reusable
            })
            .map(|(facts, _)| facts.tab_id.clone())
    } else {
        crate::tabs::choose_reusable(&pairs).map(str::to_owned)
    };
    let snapshotting = client.snapshots_reads();
    let protected_names = protected_coordinators(manager, config);
    // Dead-tab closes run recorded-tab first (#2882), then in shown
    // order: the recorded tab is the one revive's reuse prefers, so
    // it is also the first close decided.
    let mut ordered: Vec<&(crate::tabs::DeadNamedTabFacts, crate::tabs::DeadNamedClass)> =
        classified.iter().collect();
    ordered.sort_by_key(|(facts, _)| !facts.is_recorded_tab);
    let mut rows = Vec::new();
    for (facts, class) in ordered {
        let tab = facts.tab_id.clone();
        let pane = facts.panes.first().map(|pane| pane.pane_id.clone());
        let mut row = json!({
            "tab_id": tab,
            "class": class.name(),
            "reason": class.reason(),
        });
        if let Some(pane) = &pane {
            row["pane_id"] = json!(pane);
        }
        let close_kind = match class {
            crate::tabs::DeadNamedClass::Reusable if chosen.as_deref() == Some(tab.as_str()) => {
                row["action"] = json!("reused");
                row["reason"] = json!(format!(
                    "{}; left for revive to relaunch into",
                    class.reason()
                ));
                if dry_run {
                    row["dry_run"] = json!(true);
                }
                rows.push(row);
                continue;
            }
            crate::tabs::DeadNamedClass::Reusable => Some("idle"),
            crate::tabs::DeadNamedClass::DeadPane => Some("dead-pane"),
            crate::tabs::DeadNamedClass::DeadTab => Some("dead-tab"),
            _ => None,
        };
        let Some(kind) = close_kind else {
            row["action"] = json!("kept");
            rows.push(row);
            continue;
        };
        // #2733 carve-out, explicitly: a protected coordinator's
        // recorded tab (seat, viewer, or its pane's tab) closes here
        // only as a proven-dead replacement, re-checked below; live
        // and indeterminate classes never reach a close kind, and a
        // non-chosen idle recorded tab is kept. The chosen reusable
        // shell above is a relaunch, not a close, and a same-named
        // duplicate no record names keeps the ordinary rules.
        let protected_tab = protected_coordinator_tab(&protected_names, &seats, &viewers, facts);
        if let Some(reason) = crate::tabs::protected_restore_close_refusal(protected_tab, class) {
            row["action"] = json!("kept");
            row["reason"] = json!(reason);
            if dry_run {
                row["dry_run"] = json!(true);
            }
            rows.push(row);
            continue;
        }
        // Closes follow the hygiene switches (#2882); reuse above is
        // revive launch mechanics and stays. A dry run applies the
        // same gates: a preview must not promise a close the real
        // run's switches would keep.
        let gated = if !config.duties.tab_hygiene {
            Some("tab_hygiene duty off".to_owned())
        } else if !config.close_bare_shells {
            Some("close_bare_shells is off".to_owned())
        } else if snapshotting {
            Some("the client snapshots reads".to_owned())
        } else {
            None
        };
        if let Some(reason) = gated {
            row["action"] = json!("kept");
            row["reason"] = json!(reason);
            if dry_run {
                row["dry_run"] = json!(true);
            }
            rows.push(row);
            continue;
        }
        if dry_run {
            row["action"] = json!("closed");
            row["dry_run"] = json!(true);
            rows.push(row);
            continue;
        }
        // Re-decide from fresh reads that are not the sweep's
        // listing; a changed target is kept and reported.
        tidy_before_act(pane.as_deref().unwrap_or(&tab));
        let recheck: std::result::Result<(), String> = match kind {
            "idle" => {
                let pane_id = pane.clone().unwrap_or_default();
                let fact = &facts.panes[0];
                let planned = crate::tabs::PaneFacts {
                    pane_id: pane_id.clone(),
                    tab_id: tab.clone(),
                    workspace_id: own.clone(),
                    label: None,
                    idle_shell: Some(true),
                    composer_text: false,
                    foreground: String::new(),
                    cwd: fact.cwd.clone(),
                    terminal_id: fact.terminal_id.clone(),
                };
                let info = client.pane_info(&pane_id);
                // Like a dead-pane close, an idle-duplicate close
                // re-proves from a fresh scoped listing that the
                // pane is still its tab's only pane (#2882).
                let scoped_sole = client
                    .panes_in_workspace(&own)
                    .map(|panes| {
                        let in_tab: Vec<&crate::client::Pane> =
                            panes.iter().filter(|found| found.tab_id == tab).collect();
                        in_tab.len() == 1 && in_tab[0].pane_id == pane_id
                    })
                    .map_err(|error| error.to_string());
                let fresh = crate::tabs::FreshPane {
                    claimed: sweep_claimed_now(
                        client,
                        manager,
                        registry,
                        name,
                        planned_recorded_tab.as_deref(),
                        &pane_id,
                        &tab,
                    ),
                    located: info
                        .as_ref()
                        .map(|info| {
                            (
                                info.workspace_id.clone(),
                                info.tab_id.clone(),
                                info.terminal_id.clone(),
                            )
                        })
                        .map_err(|error| error.to_string()),
                    idle_shell: client
                        .pane_is_idle_shell(&pane_id)
                        .map_err(|error| error.to_string()),
                    composer_text: client
                        .read_screen_with_runtime(&pane_id, &crate::agent::SystemRuntime::default())
                        .map(|screen| crate::tabs::composer_holds_text(&screen))
                        .map_err(|error| error.to_string()),
                };
                crate::tabs::recheck_close_idle_duplicate_pane(&planned, &own, &fresh, &scoped_sole)
                    .map_err(|refusal| refusal.reason)
            }
            "dead-pane" => {
                let pane_id = pane.clone().unwrap_or_default();
                let fact = &facts.panes[0];
                let planned = crate::tabs::PaneFacts {
                    pane_id: pane_id.clone(),
                    tab_id: tab.clone(),
                    workspace_id: own.clone(),
                    label: None,
                    idle_shell: None,
                    composer_text: false,
                    foreground: String::new(),
                    cwd: fact.cwd.clone(),
                    terminal_id: fact.terminal_id.clone(),
                };
                let scoped_sole = client
                    .panes_in_workspace(&own)
                    .map(|panes| {
                        let in_tab: Vec<&crate::client::Pane> =
                            panes.iter().filter(|found| found.tab_id == tab).collect();
                        in_tab.len() == 1 && in_tab[0].pane_id == pane_id
                    })
                    .map_err(|error| error.to_string());
                let (composer_text, composer_readable) = match client
                    .read_screen_with_runtime(&pane_id, &crate::agent::SystemRuntime::default())
                {
                    Ok(screen) => (crate::tabs::composer_holds_text(&screen), true),
                    Err(_) => (false, false),
                };
                let fresh = crate::tabs::FreshDeadPane {
                    claimed: sweep_claimed_now(
                        client,
                        manager,
                        registry,
                        name,
                        planned_recorded_tab.as_deref(),
                        &pane_id,
                        &tab,
                    ),
                    scoped_sole_pane: scoped_sole,
                    located: client
                        .pane_info(&pane_id)
                        .map(|info| {
                            (
                                info.workspace_id.clone(),
                                info.tab_id.clone(),
                                info.terminal_id.clone(),
                                info.agent.is_some(),
                            )
                        })
                        .map_err(|error| error.to_string()),
                    process_missing: client
                        .pane_process_missing(&pane_id)
                        .map_err(|error| error.to_string()),
                    composer_text,
                    composer_readable,
                };
                crate::tabs::recheck_close_dead_pane(&planned, &own, &fresh)
            }
            _ => {
                // The tab report is read last (#2807).
                let scoped_fresh = client.panes_in_workspace(&own);
                let listed = client
                    .tab_labels(&own)
                    .map(|labels| labels.keys().cloned().collect())
                    .map_err(|error| error.to_string());
                let seats_fresh =
                    reload_seats(client, manager, registry, scoped_fresh.as_deref().ok()).map(
                        |(seats, viewers)| {
                            (
                                seats,
                                viewers.into_iter().map(|(_, viewer)| viewer).collect(),
                            )
                        },
                    );
                let report = client.tab_info(&tab).map_err(|error| error.to_string());
                let fresh = crate::tabs::FreshTab {
                    seats: seats_fresh,
                    scoped_panes: scoped_fresh.map_err(|error| error.to_string()),
                    listed,
                    report,
                };
                crate::tabs::recheck_close_dead_named_tab(&tab, &own, name, &fresh)
            }
        };
        match recheck {
            Err(reason) => {
                row["action"] = json!("kept");
                row["reason"] = json!(reason);
            }
            Ok(()) => {
                let closed = if kind == "dead-tab" {
                    client.close_tab(&tab)
                } else {
                    client.close_pane(pane.as_deref().unwrap_or_default())
                };
                match closed {
                    Ok(()) => {
                        row["action"] = json!("closed");
                        if kind == "idle" {
                            row["reason"] = json!(
                                "duplicate idle shell; the chosen reusable tab was left for revive"
                            );
                        }
                    }
                    Err(error) => {
                        row["action"] = json!("kept");
                        row["reason"] = json!(format!("close failed: {error}"));
                    }
                }
            }
        }
        rows.push(row);
    }
    // Foreign same-named tabs: reported only, never probed for
    // closing or touched. The workspace listing names workspaces
    // holding no pane too, so a zero-pane foreign tab is reported;
    // a client that cannot list workspaces falls back to the
    // workspaces its pane listing shows.
    if let Ok(all_panes) = client.panes() {
        let mut workspaces: Vec<String> = client
            .workspace_ids()
            .unwrap_or_default()
            .into_iter()
            .filter(|workspace| workspace != &own)
            .collect();
        workspaces.sort_unstable();
        workspaces.dedup();
        for pane in &all_panes {
            if pane.workspace_id != own && !workspaces.contains(&pane.workspace_id) {
                workspaces.push(pane.workspace_id.clone());
            }
        }
        for workspace in workspaces {
            let Ok(labels) = client.tab_labels(&workspace) else {
                continue;
            };
            for (tab, label) in &labels {
                if label != name {
                    continue;
                }
                let mut row = json!({
                    "tab_id": tab,
                    "workspace_id": workspace,
                    "action": "kept",
                    "class": "foreign",
                    "reason": format!(
                        "foreign duplicate in workspace {workspace}; reported only"
                    ),
                });
                let in_tab: Vec<&crate::client::Pane> = all_panes
                    .iter()
                    .filter(|pane| &pane.tab_id == tab)
                    .collect();
                if let [only] = in_tab.as_slice() {
                    row["pane_id"] = json!(only.pane_id);
                }
                rows.push(row);
            }
        }
    }
    (rows, None)
}

/// Stamp the generation a row's consumable custody belongs to, as
/// the token's SHA-256 marker and never the token (#3437 review).
/// Prior custody used to be keyed by name alone, so a lane an
/// operator recreated between attempts could spend prompts the
/// old generation's revive judged, from a carry that generation
/// never held. The marker is the per-record one printed output
/// already uses — 48 bits distinguish generations of one record,
/// and this comparison is always per lane — and it's minted where
/// a sidecar or a consumable set is stamped: a finished revive's
/// row, a promotion's explicit empty set, and a resumed row. A
/// row stamped with no token in hand drops any marker it carried,
/// since keeping one would assert a binding nobody checked.
fn stamp_custody_generation(row: &mut Value, token: Option<&str>) {
    match token.filter(|token| !token.is_empty()) {
        Some(token) => row["orphan_custody_generation"] = json!(token_marker(token)),
        None => {
            if let Some(object) = row.as_object_mut() {
                object.remove("orphan_custody_generation");
            }
        }
    }
}

/// Whether `row` says its displayed union isn't bound to the
/// generation its marker names (#3437 review). The one-token
/// standing reader deliberately names every copy a pending journal
/// reaches — the journal's two generations, a third-token record's
/// carry, the switch set beside them — while the row could only
/// stamp the one token its plan documented, usually the journal's
/// old one. The marker then claimed more than the row had proved:
/// once the journal went and the winner's carry broke, the next
/// attempt read the marker against the winner's token, dropped the
/// prior row whole, and lost ids an unmarked row would have kept by
/// name. Rows that spend nothing now take no marker in that shape
/// at all, and this additive flag carries the reason forward so a
/// later row doesn't stamp one over the same union again. A revived
/// or resumed row keeps its marker, because the consumable subset
/// needs it, and takes the flag where the display reaches past that
/// subset. Only `true` answers: anything else in a hand-edited
/// report is no statement at all.
fn display_unbound(row: &Value) -> bool {
    row["orphan_custody_display_unbound"] == true
}

/// Put the display binding `unbound` states onto `row`, or take a
/// stale one off. A resumed row clones the killed attempt's row, so
/// leaving the field alone where the new row proved its display
/// would keep a reason that no longer stands.
fn stamp_display_unbound(row: &mut Value, unbound: bool) {
    if unbound {
        row["orphan_custody_display_unbound"] = json!(true);
    } else if let Some(object) = row.as_object_mut() {
        object.remove("orphan_custody_display_unbound");
    }
}

/// Whether `composed` displays anything `consumable` doesn't answer
/// for (#3437 review): an id outside the subset, or damage and
/// retractions, which no subset of ids can bind to a generation.
/// This is the half of the unbound judgement a row can make from its
/// own fields, without knowing which copies its readings reached.
fn display_reaches_past_subset(composed: &ComposedCustody, consumable: &[String]) -> bool {
    composed
        .ids
        .as_deref()
        .is_some_and(|ids| ids.iter().any(|id| !consumable.contains(id)))
        || !composed.damage.is_empty()
        || !composed.retracted.is_empty()
}

/// Whether a reading's own damage says a source's identity couldn't
/// be established at all (#3437 review). The revive journal list is
/// only one of those sentences: a `.restarts` directory that won't
/// list hides the journal a standing marker names, and a record
/// that won't read, won't be inspected or names another lane names
/// no token for its carry, so none of them can be bound to the
/// token in hand either. Damage under a proved token — a torn
/// journal, a malformed switch set — isn't in this list, since the
/// sentence alone can't tell the lane's own file from a former
/// token's; the standing probe at row time is what tells those
/// apart while the file still stands. The sentences are revive's,
/// and restore reads them the way it already reads the alive
/// proof's reason word for word.
fn custody_identity_unknown(composed: &ComposedCustody) -> bool {
    composed.damage.iter().any(|sentence| {
        sentence.contains("revive journal list couldn't be read")
            || (sentence.contains("restart journal directory")
                && sentence.contains("couldn't be listed"))
            || sentence.contains("so its carry couldn't be checked")
    })
}

/// Whether `row`'s custody provably belongs to another generation
/// than `current`: a marker on the row, a token in hand, and the
/// two disagreeing. Anything weaker proves nothing — a marker-less row
/// has no marker, and a caller with no token would only bind the
/// row to whatever record it read first — so display inheritance
/// stays by name there, while spending takes the stricter rule in
/// [`consumable_custody_ids`]. A row whose display is unbound
/// proves nothing either, whatever its marker says: that marker was
/// minted for the consumable subset, and the union beside it may
/// hold the current generation's own prompts, so dropping the row
/// by the marker is exactly the loss the flag exists to stop.
fn custody_generation_differs(row: &Value, current: Option<&str>) -> bool {
    if display_unbound(row) {
        return false;
    }
    match (row["orphan_custody_generation"].as_str(), current) {
        (Some(marker), Some(token)) if !token.is_empty() => marker != token_marker(token),
        _ => false,
    }
}

/// Whether a display holds anything a generation could bind:
/// prompt ids, damage sentences or retractions (#3437 loser
/// retirement). A retirement deliberately isn't in this set,
/// because it's a record that a file moved rather than a prompt
/// some generation owes. Counting one used to leave a
/// replacement holding only its predecessor's retirement
/// unmarked and unbound, and prompts that settled later then
/// inherited that flag through the prior row, so every caller
/// deciding a marker or the unbound flag asks here.
fn custody_display_needs_binding(custody: &ComposedCustody) -> bool {
    custody.ids.as_deref().is_some_and(|ids| !ids.is_empty())
        || !custody.damage.is_empty()
        || !custody.retracted.is_empty()
}

/// Whether a display, unjudged or removed entry has anything to
/// stand for at all, a real retirement included. This is the
/// wider question beside [`custody_display_needs_binding`]: an
/// empty loser a run really retired keeps its entry standing,
/// while a dry-run retirement keeps nothing standing, since a
/// plan says only what its own run would have done.
fn custody_anything_stands(custody: &ComposedCustody) -> bool {
    custody_display_needs_binding(custody) || custody.retired.iter().any(|row| !row.dry_run)
}

/// `custody` with every dry-run retirement gone. A dry row is
/// one plan's judgement at the moment it ran, and nothing may
/// carry it past that plan: a saved report can't know whether
/// the switch rerun later retired the file, custody landed
/// beside it, or another journal took its path under a
/// different digest.
fn without_planned_retirements(mut custody: ComposedCustody) -> ComposedCustody {
    custody.retired.retain(|row| !row.dry_run);
    custody
}

/// The custody a saved row may lend a later run. Ids, damage
/// and retractions stand on the readers' own terms, but only a
/// retirement that really happened joins them, because the
/// internal dry plan of a real restore writes its dry-run rows
/// into the persisted report beside the real outcome.
fn saved_custody_from_row(row: &Value) -> ComposedCustody {
    without_planned_retirements(composed_custody_from_row(row))
}

/// Union the retirements that really happened, and only those.
/// [`merge_retired`] itself knows how a real row replaces a plan
/// for the same bytes, which a live operation needs; the
/// carry-forward readers mustn't ask it to keep a plan at all.
fn merge_real_retired(held: &mut Vec<RetiredJournal>, more: &[RetiredJournal]) {
    merge_retired(
        held,
        &more
            .iter()
            .filter(|row| !row.dry_run)
            .cloned()
            .collect::<Vec<_>>(),
    );
}

/// Take every dry-run retirement out of one saved row, its
/// warnings and its reason's retirement segment included. The
/// field can't simply lose its dry entries, and the composed
/// set can't go through [`name_custody_in_result`] while the
/// field still stands, because that helper merges a document's
/// own retirements back in for an inner route's sake. The row
/// is touched only where a plan stands in it or a flag claims
/// a display that names no prompt, damage or retraction, so an
/// ordinary recorded outcome replays exactly as written.
fn scrub_planned_retirements(row: &mut Value) {
    if !row.is_object() {
        return;
    }
    let raw = composed_custody_from_row(row);
    if raw.retired.iter().any(|retired| retired.dry_run) {
        let custody = without_planned_retirements(raw);
        if let Some(object) = row.as_object_mut() {
            object.remove("retired_switch_journals");
        }
        // Only a reason an error helper built can carry the
        // segment, and only such a reason gets rebuilt, so a
        // blocked plan's bare fence sentence keeps its words.
        if let Some(reason) = row["reason"]
            .as_str()
            .filter(|reason| reason.contains("; [superseded journal retirement "))
            .map(str::to_owned)
        {
            row["reason"] = json!(name_composed_in_error(fail(reason), &custody).to_string());
        }
        name_custody_in_result(row, &custody);
        if !custody_display_needs_binding(&custody) {
            stamp_display_unbound(row, false);
        }
    } else if !custody_display_needs_binding(&raw) {
        // A retirement alone may have earned this flag under the
        // older, wider test. Nothing in the display needs a
        // generation, so the flag goes with the claim it made.
        stamp_display_unbound(row, false);
    }
}

/// One saved report with no dry-run retirement left in it, for
/// the replay that returns the recorded document. Lane rows
/// keep their recorded outcomes, because a refused or skipped
/// lane is still what that attempt decided, while an unjudged
/// or removed entry that stood only on a dry plan drops out
/// whole rather than standing empty.
fn scrub_planned_retirements_in_report(report: &mut Value) {
    if let Some(row) = report.get_mut("coordinator") {
        scrub_planned_retirements(row);
    }
    if let Some(rows) = report.get_mut("agents").and_then(Value::as_array_mut) {
        for row in rows {
            scrub_planned_retirements(row);
        }
    }
    for field in ["removed_lane_custody", "unjudged_lane_custody"] {
        let empty = match report.get_mut(field).and_then(Value::as_array_mut) {
            Some(entries) => {
                for entry in entries.iter_mut() {
                    scrub_planned_retirements(entry);
                }
                entries.retain(|entry| custody_anything_stands(&saved_custody_from_row(entry)));
                entries.is_empty()
            }
            None => false,
        };
        if empty {
            if let Some(object) = report.as_object_mut() {
                object.remove(field);
            }
        }
    }
}

/// Whether a plan's own shape leaves its union unbound (#3437
/// review). Restore can't see which copies a reading reached —
/// revive returns ids and damage, not sources, and it owns the
/// journal list — so this takes the signals the plan does
/// document, and takes them conservatively. A transaction phase
/// means a pending pane journal stood there, whose two generations
/// and any third-token record the readings name together. A plan
/// token that isn't the status token, or no status at all, means
/// the record and the plan aren't talking about one generation. A
/// blocked headless plan may be blocked by that journal, which
/// headless plans don't phase. A prior union that contributed
/// unbound, or under a marker naming another generation, stays
/// unbound; a judged plan superseded the prior whole, so it
/// doesn't. What's left — a plan with no journal, agreeing with
/// the status — keeps its marker, which is the ordinary alive,
/// stopped and blocked-carry shape the marker was added for. The
/// plan's shape isn't the whole answer, though (#3437 review): a
/// journal that arrives after the plan, and a sound switch journal
/// under a former token beside a journal-free plan, both stand in
/// the union a row reads next, so the rows no revive reached also
/// ask the disk what stands past the plan's token at row time. The
/// residual is a source that contributed to an earlier reading and
/// went away before that probe, which only source-aware readings
/// could close. Standing alone, the clauses can be tested one at a
/// time, which an integration row can't do: beside a pending
/// journal several clauses fire at once, and a real revive's error
/// unbinds outright without asking any of them.
#[allow(clippy::too_many_arguments)]
fn plan_shape_unbound(
    plan: &Value,
    status_token: Option<&str>,
    headless: bool,
    judgement: CustodyJudgement,
    prior: &ComposedCustody,
    prior_unbound: bool,
    prior_row: Option<&Value>,
) -> bool {
    plan["transaction_phase"].is_string()
        || status_token.is_none()
        || status_token != plan["token"].as_str()
        || (headless && plan["action"] == "blocked")
        || (judgement == CustodyJudgement::NotJudged
            && custody_display_needs_binding(prior)
            && (prior_unbound
                || prior_row
                    .is_some_and(|row| custody_generation_differs(row, plan["token"].as_str()))))
}

/// Stamp the generation a row no revive judged displays its custody
/// for, where the caller genuinely holds that generation's token
/// (#3437 review). A skip or a refusal used to carry no marker at
/// all, so a registry with one report location had nothing for a
/// later row to drop a replacement's inheritance by, and the
/// ride-in across locations couldn't help it. The token has to be
/// the one the row's readings were bound to — the status at the top
/// of a recovery, or the plan that documented it — and a caller
/// passes `None` where it isn't: no token in hand, or a prior row
/// whose marker provably names another generation still contributing
/// ids. An unmarked prior row stays the display-by-name case it
/// always was, on the terms a resumed and a promoted row already
/// stamp it, since nothing in such a row can be spent.
///
/// Nothing here becomes spendable. The consumable subset stays
/// absent, and [`consumable_custody_ids`] admits only a revived row
/// with a matching marker and a subset a judged revive minted, so
/// this marker only ever decides whose display a later row may
/// inherit. A clean row gets no marker, since it displays nothing
/// to bind, and neither does a row holding a retirement alone,
/// since a moved file isn't a prompt a generation could owe. A
/// replacement gets none either: its retractions
/// have to outlive the generation that made them, and a marker
/// naming the old token would let the next attempt drop them whole.
///
/// `unbound` is the caller saying the union reaches past the token
/// in hand, and then the row takes no marker at all (#3437 review).
/// There's no subset here needing one, so keeping it beside the
/// flag would only leave a claim every display reader has to
/// remember to discount. The flag stays, because the next attempt
/// may meet a plain single-token shape and would otherwise stamp
/// that token over prompts this row already knew weren't its alone.
/// Damage that leaves a source's identity unknown counts the same
/// way, since the journal a list may be hiding could be this
/// lane's and a record nobody could read names no token at all.
fn stamp_display_generation(
    row: &mut Value,
    composed: &ComposedCustody,
    token: Option<&str>,
    unbound: bool,
) {
    if composed.ids.is_some() && custody_display_needs_binding(composed) {
        let unbound = unbound || custody_identity_unknown(composed);
        stamp_custody_generation(row, (!unbound).then_some(token).flatten());
        stamp_display_unbound(row, unbound);
    } else {
        stamp_custody_generation(row, None);
        stamp_display_unbound(row, false);
    }
}

/// Keep `source`'s generation marker on a row nobody holds a token
/// for, where the standing reading didn't move the custody set
/// (#3437 review). This is [`same_custody_set`] applied in memory
/// rather than across report locations, which is the only version
/// a single-location registry can use: an excluded lane whose carry
/// broke between attempts gains a damage sentence and nothing else,
/// so its marker survives the row that replaces the revived one. A
/// settle that added prompts moves the set, and then nobody can say
/// which generation the new ones belong to, so the row stays
/// unmarked and a later replacement may still be shown beside them.
/// It can't spend them either way.
///
/// The unbound flag doesn't take the marker's terms. A set that
/// moved still holds whatever the source couldn't bind, and the
/// reading that moved it answered by name, so nobody can say the
/// new prompts are one generation's either; the flag rides in both
/// shapes, and a slot-bind refusal over a resumed row whose set
/// didn't move keeps marker and flag together. Damage gained past
/// the source counts too (#3437 review), since
/// [`same_custody_set`] ignores damage on purpose: the marker
/// survives for the ids it was minted for, but a name-only reading
/// can't say whose copy broke, and keeping the marker with no flag
/// beside that damage claimed a binding nobody made.
fn keep_custody_marker(
    row: &mut Value,
    source: Option<&Value>,
    already: &ComposedCustody,
    composed: &ComposedCustody,
) {
    if let Some(marker) = source
        .and_then(|source| source["orphan_custody_generation"].as_str())
        .filter(|_| same_custody_set(already, composed))
    {
        row["orphan_custody_generation"] = json!(marker);
    }
    stamp_display_unbound(
        row,
        composed.ids.is_some()
            && custody_display_needs_binding(composed)
            && (custody_identity_unknown(composed)
                || !same_custody_set(already, composed)
                || composed
                    .damage
                    .iter()
                    .any(|sentence| !already.damage.contains(sentence))
                || (custody_display_needs_binding(already) && source.is_some_and(display_unbound))),
    );
}

/// Name a finished revive's composed custody in its restore row,
/// beside the subset a later attempt may spend (#3437 review).
/// The row displays the whole union, because that's what the
/// caller is owed, but only the revive's own sidecar is
/// consumable, so the subset rides in `orphan_custody_consumable`
/// with an explicit empty list when there's no sidecar. Without
/// that field a resumed row couldn't tell the prompts its revive
/// judged from the ones a standing reading unioned in afterwards,
/// and a second interruption turned the union into a sidecar. The
/// sidecar itself is trimmed to the displayed ids first, since a
/// retracted candidate prompt mustn't be spent either. The
/// generation marker goes on beside the subset — the sidecar's
/// published token where there is one, the result's own otherwise —
/// because the subset needs it, and an unjudged success still
/// published a generation. What the marker no longer does is bind
/// the whole display (#3437 review): where the union reaches past
/// the subset, or the caller knows the readings reached more than
/// one generation, the row says its display is unbound and a later
/// attempt inherits it by name. Spending doesn't move, since
/// [`consumable_custody_ids`] never consults the flag. Unrelated
/// result warnings survive; the subset's custody note doesn't.
fn name_revived_custody(
    row: &mut Value,
    result: &Value,
    composed: &ComposedCustody,
    reported: &mut Option<ReportedOrphanCustody>,
    unbound: bool,
) {
    if let Some(warnings) = result.get("warnings") {
        row["warnings"] = warnings.clone();
    }
    name_custody_in_result(row, composed);
    let generation = reported
        .as_ref()
        .map(|sidecar| sidecar.token.clone())
        .or_else(|| result["token"].as_str().map(str::to_owned));
    stamp_custody_generation(row, generation.as_deref());
    *reported = trim_reported_orphan_custody(reported.take(), composed);
    let consumable = reported
        .as_ref()
        .map(|sidecar| sidecar.unrestored.clone())
        .unwrap_or_default();
    stamp_display_unbound(
        row,
        custody_display_needs_binding(composed)
            && (unbound
                || custody_identity_unknown(composed)
                || display_reaches_past_subset(composed, &consumable)),
    );
    row["orphan_custody_consumable"] = json!(consumable);
}

/// Which of a prior row's displayed ids a finished revive actually
/// judged for the generation `current` names, and therefore which
/// ones a resumed attempt may spend (#3437 review). A promotion
/// gets nothing, since no revive published a generation for it.
/// The row's generation marker has to match the alive proof's
/// token exactly: a replacement that took the name between
/// attempts spends nothing of the old generation's, and a proof
/// that documented no token spends nothing either. Marker-less rows
/// carry no marker, so they spend nothing whatever they display —
/// the earlier rule trusted a non-resumed marker-less row's displayed
/// ids, but nothing in such a row says which generation judged
/// them, and a double report beats spending a replacement's
/// prompts. A bound row answers with its subset field intersected
/// with what it displayed, so a hand-edited row can't spend a
/// prompt the report never named, and a missing subset is empty
/// rather than the display. No schema bump is needed, since the
/// document is untyped and both fields are additive.
fn consumable_custody_ids(row: &Value, current: Option<&str>) -> Vec<String> {
    if !matches!(row["action"].as_str(), Some("revived" | "revived-fresh")) {
        return Vec::new();
    }
    let bound = match (row["orphan_custody_generation"].as_str(), current) {
        (Some(marker), Some(token)) if !token.is_empty() => marker == token_marker(token),
        _ => false,
    };
    if !bound {
        return Vec::new();
    }
    // The displayed set through the row's own retractions, so a
    // hand-edited row can't make a retracted prompt consumable by
    // listing it in both fields.
    let displayed = saved_custody_from_row(row).ids.unwrap_or_default();
    match row.get("orphan_custody_consumable") {
        Some(consumable) => unrestored_ids(consumable)
            .into_iter()
            .filter(|id| displayed.contains(id))
            .collect(),
        None => Vec::new(),
    }
}

/// Name `already` — the whole custody an earlier reading held,
/// damage and retractions included — beside whatever stands in
/// `name`'s carry now, in a row no revive judged (#3437 review). A
/// skip plan names nothing however much the carry holds, and a
/// prompt settled after the earlier reading stands in the carry
/// alone, so the row has to read the carry itself; the earlier set
/// goes in first, because a carry damaged since then contributes
/// no ids and shouldn't pass for a clean queue, and a copy deleted
/// since then reads exactly like one that was never damaged, which
/// is why the prior damage sentences ride in structured rather
/// than as a warning this helper might keep or drop. Nothing here
/// is consumable: consumption takes only a finished revive's own
/// sidecar, never a standing union, so every prompt named here
/// stays for whoever finishes the lane. A caller holding the lane's
/// token binds the standing reading to it; one with no token in
/// hand — an exclusion, an undecidable record — would only bind
/// the reading to whatever record it read first, so it says so
/// with `None` instead of pretending to a check it didn't make.
fn name_standing_custody<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    row: &mut Value,
    already: &ComposedCustody,
    expected: Option<&str>,
) -> ComposedCustody {
    let composed = manager.with_standing_custody_bound(name, already, expected);
    name_custody_in_result(row, &composed);
    composed
}

/// The whole custody the killed attempt's row for `name` held, when
/// it left one, whatever class that row was in (#3437 review). A
/// lane this run decides before any revive — an exclusion, an
/// undecidable record, a coordinator nobody registered — replaces
/// that row by name, so its ids, damage and retractions have to
/// ride into the new row or they go with it. Reading only the
/// revived class lost all three on the attempt after a row left
/// that class: a lane revived beside a damaged carry, then excluded
/// while a ghost coordinator kept the report incomplete, showed
/// its prompts once and never again.
///
/// This is the name-only reading, and display inheritance stays
/// that way wherever no current token is already in hand (#3437
/// review): an exclusion or an undecidable record would only bind
/// the row to whatever record it read first. Such a row keeps the
/// prior marker only where its set didn't move
/// ([`keep_custody_marker`]), so a replacement can
/// therefore still be shown beside the old generation's prompts
/// in those shapes. It can't spend them, since only a bound
/// revived row is consumable, and the callers that do hold a token
/// — the alive proof, a recovery's status — drop a row whose
/// marker provably differs.
fn prior_custody(prior: &BTreeMap<String, Value>, name: &str) -> ComposedCustody {
    prior
        .get(name)
        .map(saved_custody_from_row)
        .unwrap_or_else(|| ComposedCustody::earlier(&[]))
}

/// [`name_standing_custody`] for the rows this run decides before
/// any revive, where nobody holds a token (#3437 review): the
/// display row's custody beside whatever stands now, and its
/// generation marker where that reading didn't move the set. The
/// exclusion, the unlisted lane, the undecidable record, the
/// derived lifecycle skip and the unregistered coordinator all ask
/// here, so none of them can quietly drop a marker the others keep.
fn name_prior_and_standing_custody<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    row: &mut Value,
    display: &BTreeMap<String, Value>,
) {
    let already = prior_custody(display, name);
    let composed = name_standing_custody(manager, name, row, &already, None);
    keep_custody_marker(row, display.get(name), &already, &composed);
}

/// The row a refused slot bind leaves, for a lane this run would
/// have revived and for one it had just re-proved alive alike
/// (#3437 review). No revive runs past the refusal and the alive
/// proof publishes nothing, so the row names the custody itself
/// and consumes none of it: the standing reading catches a settle
/// between attempts, while the earlier set keeps a carry damaged
/// since the killed attempt from reading as a clean queue. That
/// set can't come from the resumed row alone, because a lane whose
/// proof failed — dead now, or no longer running — has no resumed
/// row, although the killed attempt left it one. Where there is a
/// resumed row it answers on its own, since it already holds the
/// prior set beside the standing reading, and unioning the raw
/// prior back in would resurrect exactly the custody its alive
/// proof dropped for belonging to another generation. The row carries no
/// `resumed` mark either way, since a lane whose slot isn't
/// mounted isn't back, however plainly its harness answers. No
/// token is in hand here — the bind check runs before any plan —
/// so the standing reading answers by name, and the source row's
/// marker rides only where that reading didn't move the set.
fn slot_bind_refusal<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    reason: &str,
    resumed: Option<&Value>,
    prior: Option<&Value>,
) -> Value {
    let mut row = json!({
        "name": name,
        "action": "refused",
        "reason": reason,
        "slot_bind": {"action": "refused"},
    });
    let source = resumed.or(prior);
    let already = source
        .map(saved_custody_from_row)
        .unwrap_or_else(|| ComposedCustody::earlier(&[]));
    let composed = name_standing_custody(manager, name, &mut row, &already, None);
    keep_custody_marker(&mut row, source, &already, &composed);
    row
}

/// `report` with the killed attempt's rows standing in for
/// every lane this run hasn't decided yet (#3437 review). Progress
/// used to start from an empty report, so the initial write erased
/// the prior rows before the loop rebuilt them, and a second kill
/// during the slot checks destroyed the only resume evidence there
/// was; a partial report on an early error, and an incomplete final
/// report whose certificate or Herdr gate left lanes unrowed, did
/// the same thing more slowly. Seeding the document that goes to
/// disk closes all three without holding progress back, which would
/// have lost the lanes this attempt revives instead.
///
/// Only the written document is seeded. The report in memory stays
/// this run's own, so a lane the loop decides replaces its prior
/// row by name, an unreached lane keeps the row the killed attempt
/// left, and a complete final report's rows are exactly what this
/// run proved. The configured coordinator takes the coordinator row
/// whichever half the prior report kept it in.
///
/// `current` is every registered lane plus the configured
/// coordinator, once the names are known (#3437 review). A pinned
/// lane that lost its record isn't in it, however the configuration
/// still names it. Seeding without
/// it kept a removed lane reappearing in every progress write and
/// incomplete final, and a deconfigured ghost coordinator became
/// an agent row whose re-summary polluted the refusals, the fresh
/// starts and the resumed lanes. An early error before the names
/// are known passes `None` and keeps everything, since nothing yet
/// says which lanes are gone. A removed lane's custody doesn't
/// vanish with its row, though: [`removed_lane_custody`] names it
/// once in the report itself. A seeded row loses any dry-run
/// retirement its internal dry plan wrote into it, though: the
/// row is evidence of what that attempt decided, and a plan is
/// no evidence that a file ever moved.
fn report_with_prior_rows(
    report: &Value,
    prior: &BTreeMap<String, Value>,
    coordinator: Option<&str>,
    current: Option<&[String]>,
) -> Value {
    if prior.is_empty() {
        return report.clone();
    }
    let stands = |name: &str| current.is_none_or(|lanes| lanes.iter().any(|lane| lane == name));
    let mut seeded = report.clone();
    if !seeded["coordinator"].is_object() {
        if let Some(row) = coordinator
            .filter(|name| stands(name))
            .and_then(|name| prior.get(name))
        {
            let mut row = row.clone();
            scrub_planned_retirements(&mut row);
            seeded["coordinator"] = row;
        }
    }
    let mut decided: Vec<String> = seeded["coordinator"]["name"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    let mut agents = seeded["agents"].as_array().cloned().unwrap_or_default();
    decided.extend(
        agents
            .iter()
            .filter_map(|row| row["name"].as_str().map(str::to_owned)),
    );
    for (name, row) in prior {
        if Some(name.as_str()) != coordinator && stands(name) && !decided.contains(name) {
            let mut row = row.clone();
            scrub_planned_retirements(&mut row);
            agents.push(row);
        }
    }
    seeded["agents"] = json!(agents);
    seeded
}

/// [`report_with_prior_rows`], with the display custody of every
/// lane this run hasn't decided yet standing beside the seeded
/// rows (#3437 review). The strict rows alone weren't enough,
/// because they only cover an incomplete report from this exact
/// epoch: a forced run after completion, or a second user-manager
/// epoch, read a live lane's `old-2` into the display map and then
/// overwrote the boot-keyed file without it at the first progress
/// write, so a kill during the slot or certificate waits, a
/// certificate failure or Herdr staying down left nothing behind
/// exactly where the carry had since broken. Removed lanes already
/// survived that write in `removed_lane_custody`; a current lane
/// wasn't removed, so nothing carried it until its own row landed.
///
/// The entries ride in `unjudged_lane_custody` rather than as agent
/// rows, since a synthetic row would feed the summaries and the
/// next attempt's strict resume a lane nobody judged. Each entry
/// is rebuilt from the display row, so no consumable subset rides
/// along and nothing here can spend a carry; the generation marker
/// does ride, because it's what lets the attempt that finally rows
/// the lane tell a replacement's inheritance from its own, and the
/// unbound flag rides with it, since a gated attempt that dropped
/// the flag would hand that lane back a claim its row never made. A lane
/// this run has rowed drops out — its row answers for the custody
/// on the judged terms, retractions included — and a lane outside
/// `current` isn't seeded either, since `removed_lane_custody`
/// already names it. An early error before the names are known
/// passes `None` and keeps every lane, as the row seeding does.
fn report_with_prior_custody(
    report: &Value,
    prior: &BTreeMap<String, Value>,
    display: &BTreeMap<String, Value>,
    coordinator: Option<&str>,
    current: Option<&[String]>,
) -> Value {
    // What this run decided, read before the seeding puts prior
    // rows back: a seeded row is evidence, not a judgement.
    let decided: Vec<String> = std::iter::once(&report["coordinator"])
        .chain(report["agents"].as_array().into_iter().flatten())
        .filter_map(|row| row["name"].as_str().map(str::to_owned))
        .collect();
    let mut seeded = report_with_prior_rows(report, prior, coordinator, current);
    let stands = |name: &str| current.is_none_or(|lanes| lanes.iter().any(|lane| lane == name));
    let unjudged: Vec<Value> = display
        .iter()
        .filter(|(name, row)| {
            stands(name)
                && !decided.contains(name)
                // A display row standing only on a dry plan seeds
                // nothing, however it reached the map.
                && custody_anything_stands(&saved_custody_from_row(row))
        })
        .map(|(name, row)| {
            let mut entry = json!({
                "name": name,
                "detail": "this attempt hasn't rowed the lane yet, so the custody an \
                           earlier report of this boot named stands here until its \
                           row does; nothing spends this entry",
            });
            let custody = saved_custody_from_row(row);
            name_custody_in_result(&mut entry, &custody);
            if let Some(marker) = row["orphan_custody_generation"].as_str() {
                entry["orphan_custody_generation"] = json!(marker);
            }
            stamp_display_unbound(
                &mut entry,
                display_unbound(row) && custody_display_needs_binding(&custody),
            );
            entry
        })
        .collect();
    if unjudged.is_empty() {
        if let Some(object) = seeded.as_object_mut() {
            object.remove("unjudged_lane_custody");
        }
    } else {
        seeded["unjudged_lane_custody"] = json!(unjudged);
    }
    seeded
}

/// The custody of lanes an attempt of this boot found neither
/// registered nor configured as coordinator, one entry per lane for the
/// report's `removed_lane_custody` (#3437 review). The report has
/// no warnings list of its own, so this additive field is where a
/// removed lane — a deconfigured ghost coordinator included —
/// gets named, instead of the first complete report dropping its
/// prompts in silence or an incomplete one keeping it as an
/// agent. Entries an earlier attempt already recorded ride along
/// whether or not the lane is back, because its row isn't there
/// to be read again and a new row can't be trusted to carry the
/// set: a headless wrapper captures no carry, a damaged carry
/// contributes damage without ids, and a replacement holding the
/// name points at its own token's carry. The entry therefore
/// stands beside a returning lane's new row through completion
/// and replay, naming the prompts without spending them, since
/// consumption takes only the in-memory sidecars a judged revive
/// reported. A lane gone again merges its last row into the
/// entry instead of overwriting it, and an empty newer row can't
/// erase it either. Nothing here is consumable: every entry is
/// rebuilt, so the subset and the generation marker don't ride
/// along even from a hand-edited report.
fn removed_lane_custody(
    prior: &BTreeMap<String, Value>,
    carried: &[Value],
    current: &[String],
) -> Vec<Value> {
    fn add(entries: &mut BTreeMap<String, ComposedCustody>, name: &str, custody: ComposedCustody) {
        // A real retirement alone stands; a planned one alone
        // doesn't, and the saved readings already dropped it.
        if !custody_anything_stands(&custody) {
            return;
        }
        let held = entries
            .entry(name.to_owned())
            .or_insert_with(|| ComposedCustody::earlier(&[]));
        let mut ids = held.ids.take().unwrap_or_default();
        for id in custody.ids.unwrap_or_default() {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        for sentence in custody.damage {
            if !held.damage.contains(&sentence) {
                held.damage.push(sentence);
            }
        }
        for id in custody.retracted {
            if !held.retracted.contains(&id) {
                held.retracted.push(id);
            }
        }
        // Displayed historical ids win over a retraction for the
        // same id: one global retraction list can't tell an old
        // prompt from a newer lane's reuse of its id, and the
        // entry exists to name prompts, not to judge them.
        held.retracted.retain(|id| !ids.contains(id));
        held.ids = Some(ids);
        merge_real_retired(&mut held.retired, &custody.retired);
    }

    let mut entries: BTreeMap<String, ComposedCustody> = BTreeMap::new();
    for entry in carried {
        if let Some(name) = entry["name"].as_str() {
            add(&mut entries, name, saved_custody_from_row(entry));
        }
    }
    for (name, row) in prior {
        // A current lane's row stands on its own, so it joins the
        // entry only once the lane is gone again.
        if !current.iter().any(|lane| lane == name) {
            add(&mut entries, name, saved_custody_from_row(row));
        }
    }
    entries
        .into_iter()
        .map(|(name, custody)| {
            let mut entry = json!({
                "name": name,
                "detail": "the lane was neither registered nor the configured coordinator \
                           during an attempt of this boot, so custody no row can be \
                           trusted to carry is named here; nothing spends this entry",
            });
            name_custody_in_result(&mut entry, &custody);
            entry
        })
        .collect()
}

/// The lane summaries one report document carries beside its rows:
/// the refusals, the fresh-start warnings, the replaced dead tabs
/// and the resumed lanes, answered with the refusal count
/// `would_complete` still needs. Restore computes these once over
/// the rows it decided, before the briefs and the notice render
/// them, and again over an incomplete report after
/// [`report_with_prior_rows`] seeds the lanes its gates never
/// reached (#3437 review), so the document that goes to disk and
/// back to the caller never holds rows its own counts don't
/// mention.
fn summarize_lane_rows(report: &mut Value) -> usize {
    // #1130: a refused slot-owner transfer counts as a named
    // refusal too, the coordinator's included, even though the
    // lane itself revived.
    let transfer_refused =
        |row: &Value| row["action"] == "refused" || row["slot_owner"]["action"] == "refused";
    let mut refused_lanes: Vec<Value> = Vec::new();
    if transfer_refused(&report["coordinator"]) && report["coordinator"]["action"] != "refused" {
        if let Some(name) = report["coordinator"]["name"].as_str() {
            refused_lanes.push(json!(name));
        }
    }
    refused_lanes.extend(
        report["agents"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter(|row| transfer_refused(row))
                    .filter_map(|row| row["name"].as_str().map(|name| json!(name)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    let refused = refused_lanes.len();
    report["refused"] = json!(refused);
    // The summary names every refused lane, so a boot log shows at
    // a glance which lanes still need a hand-bound session (#948).
    report["refused_lanes"] = json!(refused_lanes);
    // Loud: every agent that lost its conversation, the
    // coordinator included.
    let fresh_starts: Vec<Value> = std::iter::once(&report["coordinator"])
        .chain(report["agents"].as_array().into_iter().flatten())
        .filter(|row| row["action"] == "revived-fresh")
        .map(|row| row["warning"].clone())
        .collect();
    report["fresh_starts"] = json!(fresh_starts);
    // #2882: the summary counts the dead same-named tabs the sweep
    // replaced (closed before launch or reused for the launch).
    // Dry-run preview rows replaced nothing and never count; a
    // reused row whose launch left its candidate standing was
    // already rewritten to kept in `recover_agent`.
    report["replaced_dead_tabs"] = json!(std::iter::once(&report["coordinator"])
        .chain(report["agents"].as_array().into_iter().flatten())
        .flat_map(|row| row["dead_named_tabs"].as_array().into_iter().flatten())
        .filter(|row| {
            row["dry_run"] != true && matches!(row["action"].as_str(), Some("closed" | "reused"))
        })
        .count());
    // Lanes carried forward from the killed attempt's partial
    // report (#1934), the coordinator included, named so the boot
    // log shows the restart resumed.
    report["resumed_lanes"] = json!(std::iter::once(&report["coordinator"])
        .chain(report["agents"].as_array().into_iter().flatten())
        .filter(|row| row["resumed"] == true)
        .filter_map(|row| row["name"].as_str().map(|name| json!(name)))
        .collect::<Vec<_>>());
    refused
}

/// The row a killed attempt left for `name`, when this run can prove
/// the lane still alive, beside the custody set that row named
/// (#1934, #3437 review). The coordinator and the agents both ask
/// here, and both ask before the slot-bind check: only the agents
/// loop consulted the prior rows before, although they were
/// collected coordinator-first, so a revived coordinator read as a
/// live skip in its plan, skips don't read the carry, and the report the
/// owner reads stayed silent about its set. Proof first isn't an
/// exemption, though: both callers run the bind check right after
/// this returns, and a bind that disappeared between attempts
/// refuses the lane with this row's ids in the refusal, rather
/// than the check going first and refusing a lane nobody had
/// re-proved or going nowhere and completing in silence.
///
/// The dry-run plan is the proof, and only its alive skip proves
/// life: a lifecycle skip proves nothing, so such a lane is
/// recovered normally, never carried forward (#1934 D3). A dry run
/// resumes nobody, since its prior rows are empty.
fn resumed_lane<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    prior_revived: &BTreeMap<String, Value>,
    display_rows: &BTreeMap<String, Value>,
    options: &RestoreOptions,
) -> Option<(Value, Option<ReportedOrphanCustody>)> {
    let prior = prior_revived.get(name)?;
    let proof = manager
        .revive_deferring_custody(name, true, None, options.startup_timeout)
        .result
        .ok()
        .filter(|plan| {
            plan["action"] == "skip" && plan["reason"] == "recorded harness process is alive"
        })?;
    let proof_token = proof["token"].as_str();
    let consumable = consumable_custody_ids(prior, proof_token);
    let mut row = prior.clone();
    // The naming helper below merges a document's own retirements
    // back in, so the clone has to lose its plans before it can
    // carry the real ones the display union adds.
    scrub_planned_retirements(&mut row);
    row["resumed"] = json!(true);
    // The killed attempt revived this lane and died before its
    // report was final, so its carry still stands under the
    // published token and nothing else would ever consume it. The
    // alive proof carries the record's token as it stands now, and
    // the row's consumable subset is the sidecar only where its
    // generation marker matches that token (#3437 review): minting
    // the sidecar under whatever token the proof happened to find
    // let a lane recreated between attempts spend the old
    // generation's prompts, and a legacy row with no marker can't
    // prove whose they were, so it spends nothing and costs a
    // double report at worst. A marker that provably differs drops
    // the displayed inheritance with the subset, since the standing
    // reading below then names what this generation actually
    // holds; no marker, no token in the proof, or a display the
    // prior row already said it couldn't bind leaves the display by
    // name, while the subset above stays bound by the marker alone.
    // A promoted row isn't that sidecar either:
    // no revive published a generation for it, and the set its row
    // names stands for whoever finishes the lane.
    let already = if custody_generation_differs(prior, proof_token) {
        // The ids aren't this generation's, but a real retirement
        // the killed attempt made still happened.
        ComposedCustody::earlier(&[]).then_retirement(&saved_custody_from_row(prior).retired)
    } else {
        saved_custody_from_row(prior)
    };
    // Only the display union's real retirements ride in: another
    // location may record a mutation the strict first report never
    // saw, while its ids and damage aren't this row's.
    let already = match display_rows.get(name) {
        Some(display) => already.then_retirement(&saved_custody_from_row(display).retired),
        None => already,
    };
    let reported = if !consumable.is_empty() {
        proof_token.map(|token| ReportedOrphanCustody {
            name: name.to_owned(),
            token: token.to_owned(),
            unrestored: consumable.clone(),
        })
    } else {
        None
    };
    // The row itself names more than the sidecar spends (#3437
    // review): a prompt settled into this token's carry between
    // attempts stood in nobody's report, and the complete report
    // this row lands in is replayed from then on. The consumable
    // subset stays exactly as the prior row held it while the
    // standing union grows only the displayed field, which is what
    // keeps a second interruption honest — progress, an incomplete
    // final and a replay all clone the row, so a third attempt
    // still can't mint a sidecar from a reading nobody judged, and
    // a clean prior row keeps its explicit empty subset. The prior
    // damage unions with this reading's sentences rather than
    // standing or falling on whether the new reading was clean,
    // and the standing reading is bound to the token the alive
    // proof just documented, so a winner landing after that proof
    // can't lend its carry to this row.
    let composed = name_standing_custody(manager, name, &mut row, &already, proof_token);
    let reported = trim_reported_orphan_custody(reported, &composed);
    let displayed = composed.ids.as_deref().unwrap_or_default();
    // The proof's generation, whatever the prior row claimed, since
    // the subset needs a marker a later proof can match. The display
    // takes the narrower claim beside it (#3437 review): a standing
    // settle, a legacy row's ids, damage, or a prior union already
    // known to reach past one generation all leave the union unbound,
    // so a later replacement is shown the prompts again rather than
    // the report losing them where the carry has since broken. A row
    // whose display is exactly its subset keeps the old terms, and a
    // replacement's standing display beside an empty subset doesn't,
    // which costs a double report and spends nothing.
    stamp_custody_generation(&mut row, proof_token);
    let consumable: Vec<String> = consumable
        .iter()
        .filter(|id| displayed.contains(id))
        .cloned()
        .collect();
    stamp_display_unbound(
        &mut row,
        custody_display_needs_binding(&composed)
            && ((display_unbound(prior) && custody_display_needs_binding(&already))
                || custody_identity_unknown(&composed)
                || display_reaches_past_subset(&composed, &consumable)),
    );
    row["orphan_custody_consumable"] = json!(consumable);
    Some((row, reported))
}

/// Name the custody a revive-debt refusal leaves standing, in the
/// row that refuses the lane. Nothing launched, so this is another
/// row no revive judged for the report (#3437 review): the composed
/// plan set honors whatever judgement the debt plan carried, and
/// the standing union catches a settle that landed while the debt
/// was being amended. A replacement comes back from that reader
/// exactly as it stood, since the winner's carry isn't this row's.
/// Unbound outright, on the plan error's terms: a debt plan
/// documents no token and no shape the row could bind its union to,
/// and the amendment may have rewritten the record since the status
/// at the top, so the flag keeps a later single-token row from
/// stamping its marker over prompts this one couldn't prove.
fn name_revive_debt_refusal<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    mut row: Value,
    composed_plan: &ComposedCustody,
    token: Option<&str>,
) -> Value {
    let composed = manager.with_standing_custody_bound(name, composed_plan, token);
    name_custody_in_result(&mut row, &composed);
    stamp_display_generation(&mut row, &composed, token, true);
    row
}

/// Bring one agent back: revive it when dead, promote it when its failed launch runs.
/// The row travels beside the custody set it named, when it named
/// one consumably, because the report isn't durable until the whole
/// restore writes it (#3437 review) and a row drops the published
/// token a later reader would need. `prior_row` is what the killed
/// attempt left, for the rows no revive judges here: that row
/// doesn't survive this lane's decision, and a carry gone or
/// damaged since can't answer for it. A revive that judged, or
/// cleared its set for a generation that moved, never quotes it.
/// The row itself travels rather than its custody alone, because
/// the status below holds the current token and a marker that
/// provably differs drops the old generation's display here too.
fn recover_agent<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    client: &A,
    config: &RestoreConfig,
    names: &[String],
    name: &str,
    options: &RestoreOptions,
    prior_row: Option<&Value>,
) -> (Value, Option<ReportedOrphanCustody>) {
    let status = manager.status(name).ok();
    let lifecycle = status
        .as_ref()
        .and_then(|value| value["lifecycle"].as_str().map(str::to_owned));
    let status_token = status
        .as_ref()
        .and_then(|value| value["token"].as_str().map(str::to_owned));
    let prior_custody = match prior_row {
        Some(row) if custody_generation_differs(row, status_token.as_deref()) => {
            ComposedCustody::earlier(&[]).then_retirement(&saved_custody_from_row(row).retired)
        }
        Some(row) => saved_custody_from_row(row),
        None => ComposedCustody::earlier(&[]),
    };
    let prior = &prior_custody;
    // The prior union already reached past one generation, and it
    // contributed here: no shape this attempt meets can bind it
    // again, although a judged reading can supersede it whole.
    let prior_unbound =
        prior_row.is_some_and(display_unbound) && custody_display_needs_binding(prior);
    // A headless lane comes back through the same revive plan as every
    // other lane (#3328), and the plan is where the resemblance ends:
    // nothing below that exists for a pane — the promote of a launch
    // Herdr timed out, the dead-tab sweep, a fresh start in place of a
    // conversation — has anything to act on, and two of the three would
    // do real harm guessed at. Its console viewer is the wrapper's own
    // to ensure, and `headless_viewers` proves it later in this run.
    let headless = record_is_headless(manager.registry(), name);
    if headless && lifecycle.as_deref() == Some("launch_failed") {
        // No headless launch writes this lifecycle, and promote proves
        // a harness in a recorded pane. Naming it beats a skipped row
        // nobody would look at twice. The row names the standing set
        // too (#3437 review): a wrapper takes no carry of its own, so
        // only a pane journal beside the record could hold one, and
        // that journal is exactly what the standing reading answers
        // for first.
        let mut row = json!({"name": name, "action": "refused", "headless": true,
            "reason": "the headless record stands launch_failed, which no wrapper launch \
                       writes and no promote can prove without a pane; inspect it with \
                       `agentctl status` and stop or start it by hand"});
        let composed =
            name_standing_custody(manager, name, &mut row, prior, status_token.as_deref());
        // Unbound outright: the comment above is the reason, since a
        // pane journal beside the record is exactly the shape whose
        // union no one token answers for, and nothing here can tell
        // whether one stands.
        stamp_display_generation(&mut row, &composed, status_token.as_deref(), true);
        return (row, None);
    }
    if lifecycle.as_deref() == Some("launch_failed") {
        // This row is judged before the revive plan, which is where
        // every other row meets the journal fence. A real promote
        // refuses a pinned record itself, but a dry run promised
        // the promote anyway, with nothing in the row about the
        // handoff the lane still owed. A pending revive beside a
        // restart journal isn't an exception here or anywhere
        // else: only the operation that owns that restart journal
        // may finish the revive under it, and promote owns
        // nothing. The strict journal set decides whether
        // anything stands, malformed journals included; the
        // switch wording then names the rerun and its inspected
        // escape where an owed switch or replace is what stands.
        // A proved loser takes the journal pin instead, on the
        // real promote's terms: restore mayn't retire a copy it
        // doesn't own, and the pin names the Rust route that does.
        let fence_refusal = match manager.pending_journal_names() {
            Ok(names) if names.contains(name) => Some(
                match manager.switch_journal_refusal_for(name, "promoting it in a restore") {
                    Ok(Some(reason)) => reason,
                    Ok(None) => match manager.journal_write_pin_for(name) {
                        Ok(Some(reason)) => {
                            format!("promote refused: {reason}; nothing was changed")
                        }
                        Ok(None) => format!(
                            "promote refused: {name:?} carries a pending revive, rename, or \
                             restart journal, which pins its exact record bytes; rerun that \
                             operation to finish it first; nothing was changed"
                        ),
                        Err(error) => error.to_string(),
                    },
                    Err(error) => error.to_string(),
                },
            ),
            Ok(_) => None,
            Err(error) => Some(error.to_string()),
        };
        if let Some(reason) = fence_refusal {
            let mut row = json!({"name": name, "action": "refused", "reason": reason});
            // The fence runs no revive either, so this row reads
            // the standing set on the refused promote's terms
            // below (#3437 review). Naming it spends nothing, and
            // the journal that fenced the row may be a switch
            // under a former token whose union no one token
            // answers for, so the row takes no marker.
            let composed =
                name_standing_custody(manager, name, &mut row, prior, status_token.as_deref());
            stamp_display_generation(&mut row, &composed, status_token.as_deref(), true);
            return (row, None);
        }
        // A promote runs no revive, so nothing else in this restore
        // would read the lane's carry (#3437 review). The row names
        // the standing set from the best-effort reading, in a dry
        // run and a refused promote as much as a promotion, and it
        // consumes nothing: no generation was published here, so
        // the carry stands for whoever finishes the lane. The real
        // row reads after the promote rather than before it, since
        // a settle during the promote belongs in the row too.
        if options.dry_run {
            let mut row = json!({"name": name, "action": "promote", "dry_run": true});
            name_standing_custody(manager, name, &mut row, prior, status_token.as_deref());
            return (row, None);
        }
        let mut row = match manager.promote(name, status_token.as_deref()) {
            Ok(result) => {
                json!({"name": name, "action": "promoted", "pane_id": result["pane_id"]})
            }
            Err(error) => {
                json!({"name": name, "action": "refused", "reason": error.to_string()})
            }
        };
        let composed =
            name_standing_custody(manager, name, &mut row, prior, status_token.as_deref());
        if row["action"] == "promoted" {
            // In the revived class, so a later attempt resumes it,
            // but no revive judged anything for it. The marker is
            // the token the promote was bound to, and the empty
            // subset — empty by construction, since no revive
            // judged the lane — isn't evidence the display reaches
            // past that token. A successful promote refused a
            // pending revive under its locks, but it has no plan
            // whose shape could answer for the rest (#3437 review):
            // a sound switch journal under a former token, or a
            // journal that arrived after the promote, stands in the
            // union above all the same, so the row asks the disk
            // what stands past its token now. A prior union already
            // known to reach past one generation, and damage that
            // leaves a source's identity unknown, count beside it.
            stamp_custody_generation(&mut row, status_token.as_deref());
            stamp_display_unbound(
                &mut row,
                custody_display_needs_binding(&composed)
                    && (prior_unbound
                        || custody_identity_unknown(&composed)
                        || status_token.as_deref().is_none_or(|token| {
                            manager.standing_custody_reaches_past(name, token)
                        })),
            );
            row["orphan_custody_consumable"] = json!(Vec::<String>::new());
        } else {
            // A refused promote proved no such shape: the pending
            // journal may be the very reason it refused, and restore
            // can't tell that refusal from a pane that changed. The
            // row takes no marker and says why.
            stamp_display_generation(&mut row, &composed, status_token.as_deref(), true);
        }
        return (row, None);
    }
    // A crash-left revive debt is exactly what a boot restore meets,
    // and it isn't a refusal: the revive already published, so the
    // lane owes its edge and designation amendment and may still need
    // launching afterwards. Restore settles every debt the lane owes
    // and plans again on what stands, rather than falling through a
    // match that didn't know the word and reporting a refused lane
    // with no reason. A dry run reports the debt row itself, untouched.
    // Bounded, because a debt that stays standing — an unreadable
    // record, a journal that appeared — would answer the same way for
    // ever, and that lane is refused with the finding named.
    //
    // Custody composes through the loop in the order the readings
    // happened (#3437 review), prior first, then each plan: a judged
    // plan supersedes what came before it, an unjudged one keeps the
    // earlier set beside its sound subset, and nothing below rebuilds
    // the set from the raw prior ids again. Discarding a debt plan's
    // reading when the settlement replans would lose whatever only
    // that plan saw, and a settlement failure is a row of its own, so
    // every refusal here names the composed set beside the debt.
    // A planned retirement doesn't compose that way, though. It
    // belongs to the plan that judged it, so each new plan
    // replaces the last plan's dry rows whole rather than keeping
    // two plans for one journal under different digests, and a
    // real retirement or revive below drops the plan before it
    // composes what it judged under its own locks.
    let mut settled_debts: Vec<Value> = Vec::new();
    let mut settlements = 0;
    let mut earlier = prior.clone();
    let (plan, plan_judgement, composed_plan) = loop {
        let outcome = manager.revive_deferring_custody(name, true, None, options.startup_timeout);
        let plan_judgement = outcome.judgement;
        let mut composed_plan = without_planned_retirements(earlier.clone())
            .then(
                &outcome.unrestored,
                outcome.judgement,
                &outcome.damage,
                &outcome.retracted,
            )
            .then_retirement(&outcome.retired);
        let plan = match outcome.result {
            Ok(plan) => plan,
            Err(error) => {
                // A plan that failed before its first capture judged
                // nothing, so the row reads the carry itself, and a
                // judged one unions what's standing too (#3437 review):
                // no real revive reached this row, and a settle can land
                // between the strict reading and the check that refused.
                // Only a replacement stops that read. The plan errored
                // before it could document a token, but the status at
                // the top already captured one (#3437 review), so the
                // reading binds to it rather than answering by name and
                // lending a winner's carry to this row.
                let composed = if plan_judgement != CustodyJudgement::Replaced {
                    manager.with_standing_custody_bound(
                        name,
                        &composed_plan,
                        status_token.as_deref(),
                    )
                } else {
                    composed_plan
                };
                let reason = name_composed_in_error(error, &composed);
                let mut row =
                    json!({"name": name, "action": "refused", "reason": reason.to_string()});
                // A replan that fails after a settlement still names
                // what the settlement did, since the debt is gone and
                // this row is the only record that it ever stood.
                if settlements > 0 {
                    row["revive_debts"] = json!(settled_debts);
                }
                name_custody_in_result(&mut row, &composed);
                // No marker, and the flag says why (#3437 review). A plan
                // that errored documented no token and no shape: it may
                // have stopped on the journal list, on a stopped artifact
                // beside a third-token record, or before its first
                // capture, and the standing reading bound to the status
                // token names every copy a journal matching either
                // generation reaches. Reading the record again to prove
                // the status token still answers — what this row used to
                // do — never proved the union was that token's alone.
                stamp_display_generation(&mut row, &composed, status_token.as_deref(), true);
                return (row, None);
            }
        };
        if plan["action"] != "revive-debt" || options.dry_run {
            break (plan, plan_judgement, composed_plan);
        }
        // The debt plan documents no token, so the standing reading
        // a refusal takes binds to the status at the top, exactly as
        // the plan error above does. A token the plan did document
        // would win, since it's the later reading.
        let debt_token = plan["token"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| status_token.clone());
        if settlements >= 3 {
            return (
                name_revive_debt_refusal(
                    manager,
                    name,
                    json!({"name": name, "action": "refused",
                        "reason": "a revive debt kept standing through three settlements, so restore \
                                   launched nothing beside it",
                        "revive_debts": settled_debts}),
                    &composed_plan,
                    debt_token.as_deref(),
                ),
                None,
            );
        }
        settlements += 1;
        // Losers retire before the settlement (#3437 loser
        // retirement), which otherwise answers `journal-standing`
        // on every attempt. The real judgement replaces the plan
        // whole, not just where a real row happens to share the
        // plan's identity: custody landing beside the loser, or a
        // journal recreated under another digest, means the run
        // just proved it mustn't make the retirement the plan
        // promised, and a refusal or settlement behind it can't
        // go on quoting that plan.
        let (retired_result, retired) =
            manager.retire_losers_before_revive_debt(name, debt_token.as_deref());
        composed_plan = without_planned_retirements(composed_plan.then_retirement(&retired));
        if let Err(error) = retired_result {
            return (
                name_revive_debt_refusal(
                    manager,
                    name,
                    json!({"name": name, "action": "refused",
                        "reason": format!("its superseded journals couldn't retire: {error}"),
                        "revive_debts": plan["debts"]}),
                    &composed_plan,
                    debt_token.as_deref(),
                ),
                None,
            );
        }
        let settled = match manager.settle_revive_debts_for(name) {
            Ok(Some(settled)) => settled,
            // The debt went between the plan and the settlement.
            // Restore refuses rather than planning on a lane that
            // moved under it, which is the answer the bounded loop
            // has always given a debt that wouldn't clear.
            Ok(None) => {
                return (
                    name_revive_debt_refusal(
                        manager,
                        name,
                        json!({"name": name, "action": "refused",
                            "reason": "a revive debt kept standing through three settlements, so restore \
                                       launched nothing beside it",
                            "revive_debts": settled_debts}),
                        &composed_plan,
                        debt_token.as_deref(),
                    ),
                    None,
                );
            }
            Err(error) => {
                return (
                    name_revive_debt_refusal(
                        manager,
                        name,
                        json!({"name": name, "action": "refused",
                            "reason": format!("its revive debt couldn't settle: {error}"),
                            "revive_debts": plan["debts"]}),
                        &composed_plan,
                        debt_token.as_deref(),
                    ),
                    None,
                );
            }
        };
        let standing = settled["revive_debt_standing"] == true;
        settled_debts.extend(
            settled["debt_outcomes"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        if standing {
            return (
                name_revive_debt_refusal(
                    manager,
                    name,
                    json!({"name": name, "action": "refused",
                        "reason": "a revive debt still stands, so restore launched nothing beside it",
                        "revive_debts": settled_debts}),
                    &composed_plan,
                    debt_token.as_deref(),
                ),
                None,
            );
        }
        earlier = composed_plan;
    };
    // The token a row no real revive reached may stamp (#3437
    // review): the one the plan documented, since the standing
    // reading below binds to it. A judged plan superseded the prior
    // row whole, and an empty prior contributed nothing, so neither
    // can lend another generation's ids to this marker. An unjudged
    // plan beside a prior row whose marker provably names another
    // generation — the status couldn't filter it, or the lane moved
    // between the status and the plan — stamps nothing, because the
    // display really is two generations' prompts under one name.
    let plan_display_token = plan["token"]
        .as_str()
        .filter(|token| {
            plan_judgement == CustodyJudgement::Judged
                || !custody_display_needs_binding(prior)
                || !prior_row.is_some_and(|row| custody_generation_differs(row, Some(*token)))
        })
        .map(str::to_owned);
    let plan_unbound = plan_shape_unbound(
        &plan,
        status_token.as_deref(),
        headless,
        plan_judgement,
        prior,
        prior_unbound,
        prior_row,
    );
    // A conversation that cannot be resumed never blocks a restore: the agent starts fresh,
    // and the report, the coordinator's notice and the agent's first prompt say so loudly
    // (owner decision, #686 agent-turnover). A pending revive journal finishes as it began.
    // A headless lane is never offered the fresh start (#3328): its
    // wrapper resumes or recovers the recorded session on its own terms,
    // and a fresh session there is a turnover carrying a handoff, not a
    // decision a boot restore makes for it.
    let unresumable = if plan["action"] == "revive" && !headless {
        manager.revive_unresumable_reason(name).ok().flatten()
    } else {
        None
    };
    // #2882: a plan that will launch first replaces the dead
    // same-named tabs Herdr auto-restored, so the launch never opens
    // a second tab beside a dead one. Promote and skip open nothing
    // and run no sweep; a dry run previews the sweep's rows. A headless
    // launch opens no tab either — the same-named tab Herdr restored is
    // its console viewer, which the wrapper ensures and the viewer
    // proof below judges, so sweeping it here would close a view of a
    // lane that's about to run.
    let sweep = if !headless && matches!(plan["action"].as_str(), Some("revive" | "recover")) {
        Some(replace_dead_named_tabs(
            client,
            manager,
            manager.registry(),
            config,
            names,
            name,
            options.dry_run,
        ))
    } else {
        None
    };
    let mut reported = None;
    // Whether the row below already answers for the custody
    // (#3437 review): a real revive met the lane, whatever its
    // judgement says, and `revive_fresh` names its rows itself,
    // the fresh mark's refusal included. Only a row no revive
    // reached — a skip, a blocked plan, a dry run — takes the
    // standing reading further down.
    let mut custody_judged = false;
    let mut row = match plan["action"].as_str().unwrap_or_default() {
        "revive" if options.dry_run && unresumable.is_some() => json!({
            "name": name, "action": "revive-fresh", "dry_run": true, "reason": unresumable,
        }),
        "revive" | "recover" if options.dry_run => {
            // A pending revive beside a restart journal blocks in
            // the plan itself, since only that journal's owner may
            // finish it; whatever notes a plan that does revive
            // carries still belong in the row.
            let mut row = json!({"name": name, "action": "revive", "dry_run": true});
            if let Some(notes) = plan.get("notes") {
                row["notes"] = notes.clone();
            }
            row
        }
        "revive" if unresumable.is_some() => {
            custody_judged = true;
            let reason = unresumable.unwrap_or_default();
            let (row, fresh) = revive_fresh(
                manager,
                name,
                &plan,
                &reason,
                options,
                &composed_plan,
                plan_display_token.as_deref(),
                plan_unbound,
            );
            reported = fresh;
            row
        }
        "revive" | "recover" => {
            custody_judged = true;
            let token = plan["token"].as_str().map(str::to_owned);
            let outcome = manager.revive_deferring_custody(
                name,
                false,
                token.as_deref(),
                options.startup_timeout,
            );
            reported = (outcome.judgement == CustodyJudgement::Judged)
                .then_some(outcome.reported)
                .flatten();
            // The judgement decides, on a success as much as an
            // error (#3437 review). A judged revive stands alone,
            // a replaced one names nothing, and an unjudged one —
            // a relaunched wrapper, a failure before the strict
            // reading — keeps the composed earlier set beside its
            // sound subset and whatever stands now. Copying only
            // the result's own ids used to drop a headless lane's
            // prior prompts from a complete, replayed report. The
            // plan's dry retirements go first, in every judgement:
            // `then` clones retirements through a judged step,
            // because a mutation still happened there, but the
            // real revive has just rejudged the lane under its
            // locks. Custody landing beside a loser between the
            // plan and this revive proves the retirement mustn't
            // happen, and a journal recreated under another
            // digest isn't the file the plan judged either, so
            // only real rows from before and from this outcome
            // can stand in the row.
            let composed = without_planned_retirements(
                without_planned_retirements(composed_plan.clone())
                    .then(
                        &outcome.unrestored,
                        outcome.judgement,
                        &outcome.damage,
                        &outcome.retracted,
                    )
                    .then_retirement(&outcome.retired),
            );
            let composed = if outcome.judgement == CustodyJudgement::NotJudged {
                manager.with_standing_custody_bound(name, &composed, token.as_deref())
            } else {
                composed
            };
            match outcome.result {
                // A debt that appeared between the plan and the launch
                // settles in the revive and launches nothing, so this
                // mustn't count as a lane brought back. It queued no
                // teaching either, since only a fresh launch that
                // actually published does that, inside its journal.
                // The shortcut runs ahead of the expected-token check, which is why
                // the row takes no marker and spends nothing (#3437
                // review): the debt's own revive may be the one that
                // published the generation standing now, and the
                // plan's token would let the next attempt drop prompts
                // nobody here judged for that generation. The composed
                // set rides on the error's terms beside it, standing
                // union included where the outcome judged nothing.
                Ok(result) if result["action"] == "revive-debt" => {
                    reported = None;
                    let mut row = json!({
                        "name": name, "action": "refused",
                        "reason": "a revive debt appeared between the plan and the launch and \
                                   settled instead, so nothing launched; rerun the restore",
                        "revive_debts": result["debt_outcomes"],
                    });
                    name_custody_in_result(&mut row, &composed);
                    stamp_display_unbound(&mut row, custody_display_needs_binding(&composed));
                    row
                }
                Ok(result) => {
                    let mut row = json!({
                        "name": name,
                        "action": "revived",
                        "pane_id": result["pane_id"],
                        "workspace_id": result["workspace_id"],
                        "profile_refresh": result["profile_refresh"],
                        "queued_delivered": result["queued_delivered"].as_array().map_or(0, Vec::len),
                        "queued_archived": result["queued_archived"].as_array().map_or(0, Vec::len),
                        "queued_uncertain": result["queued_uncertain"].as_array().map_or(0, Vec::len),
                        "queued_pending": result["queued_pending"].as_array().map_or(0, Vec::len),
                        // An auto-fresh revive rides this row too, so its
                        // teaching's actual state and any drain error surface
                        // here rather than hiding in queue counts.
                        "orientation": result.get("orientation").cloned().unwrap_or(Value::Null),
                        "orientation_gap": result.get("orientation_gap").cloned().unwrap_or(Value::Null),
                        "queued_drain_error": result.get("queued_drain_error").cloned().unwrap_or(Value::Null),
                        // Whatever notes the revive itself carried,
                        // by name, rather than a clean row over them.
                        "notes": result.get("notes").cloned().unwrap_or_else(|| json!([])),
                    });
                    // A judged revive superseded the earlier set and
                    // moved what it judged, so a journal at the plan
                    // doesn't unbind its row; the subset comparison
                    // inside still can. An unjudged success kept the
                    // composed set beside a standing reading, on the
                    // plan's terms.
                    name_revived_custody(
                        &mut row,
                        &result,
                        &composed,
                        &mut reported,
                        outcome.judgement == CustodyJudgement::NotJudged && plan_unbound,
                    );
                    // Finishing a journal is what amends the debt
                    // beside it, and an amendment that couldn't run
                    // leaves the lane up with its edge unrejudged.
                    // The row names that rather than reading as a
                    // clean revive.
                    if let Some(standing) = result.get("revive_debt_standing") {
                        row["revive_debt_standing"] = standing.clone();
                        row["revive_debts"] = result["revive_debts"].clone();
                    }
                    row
                }
                Err(error) => {
                    reported = None;
                    let reason = name_composed_in_error(error, &composed);
                    let mut row =
                        json!({"name": name, "action": "refused", "reason": reason.to_string()});
                    name_custody_in_result(&mut row, &composed);
                    // Deliberately no marker (#3437 review). A real
                    // revive mints a generation, and an error can
                    // land on either side of the candidate being
                    // published, while the outcome documents no
                    // token for the side it stopped on. The plan's
                    // token would let the next attempt, meeting the
                    // published generation, drop custody the revive
                    // had judged for it; a token read back now could
                    // as easily be a replacement's. The row stays
                    // unmarked and its prompts stay named by name, with
                    // the flag keeping a later single-token row from
                    // stamping that token over them.
                    stamp_display_unbound(&mut row, custody_display_needs_binding(&composed));
                    row
                }
            }
        }
        "skip" => json!({"name": name, "action": "skipped", "reason": plan["reason"]}),
        // Only a dry run reaches here, since a real one settled the
        // debts and planned again above. It takes the standing
        // custody reading below like every other row no revive
        // reached, and no marker, as a dry preview doesn't.
        "revive-debt" => json!({"name": name, "action": "revive-debt", "dry_run": true,
            "debts": plan["debts"], "reason": plan["detail"]}),
        _ => json!({"name": name, "action": "refused",
            "reason": plan["reason"].as_str().unwrap_or("the revive plan refused")}),
    };
    if !settled_debts.is_empty() && row.get("revive_debts").is_none() {
        row["revive_debts"] = json!(settled_debts);
    }
    // A blocked plan's notes name the handoff its journal still
    // owes, and the refused row is what restore's reader sees.
    if row.get("notes").is_none() {
        if let Some(notes) = plan.get("notes") {
            row["notes"] = notes.clone();
        }
    }
    if let Some(carried) = plan.get("carried_edge") {
        row["carried_edge"] = carried.clone();
    }
    // A debt beside an owed journal plans blocked now, and the
    // refused row shouldn't be the place its structured debt
    // disappears: the reason names the journal, while these fields
    // are what say a settlement is still owed behind it.
    if row["action"] == "refused" {
        for field in ["debts", "revive_debt_standing"] {
            if row.get(field).is_none() {
                if let Some(value) = plan.get(field) {
                    row[field] = value.clone();
                }
            }
        }
    }
    // A live slotted lane's plan already read who owns its slot
    // (#1130), and dropping that here left the report saying a lane
    // was skipped with nothing about the slot it stands in — including
    // when the answer was owed, with the rebind remedy in it.
    if row["action"] == "skipped" {
        if let Some(owner) = plan.get("slot_owner") {
            row["slot_owner"] = owner.clone();
        }
    }
    // A row no real revive reached honors the plan's judgement and
    // then reads what's standing (#3437 review). A judged blocked
    // plan therefore drops prior ids another operation consumed,
    // while the standing reading still catches a settle that
    // landed during preflight or the dead-tab sweep; a skip plan
    // names nothing itself, so its row keeps the prior ids beside
    // the carry. Always unioning the raw prior ids back in used to
    // requote a consumed carry in the first case. A replaced plan
    // names nothing and never reads the replacement's carry.
    if !custody_judged {
        // Bound to the token the plan documented, where it
        // documented one, so a replacement during the sweep can't
        // lend the winner's carry to this row. A debt plan and the
        // blocked shape beside it document none, and answering those
        // by name would lend exactly that carry, so they bind to the
        // status at the top on the plan error's terms; an archived
        // plan has no status either, and stays by name.
        let composed = manager.with_standing_custody_bound(
            name,
            &composed_plan,
            plan["token"].as_str().or(status_token.as_deref()),
        );
        name_custody_in_result(&mut row, &composed);
        // Skips and blocked refusals carry the plan's marker where
        // the plan's shape proved one generation, and the unbound
        // flag instead where it didn't, with no consumable subset
        // either way. The standing probe answers beside the shape
        // (#3437 review), since the union above was read after the
        // plan and a former-token switch journal or a journal that
        // arrived since stands in it without the plan saying so. A
        // dry revive preview doesn't: the generation it previews
        // hasn't been minted, and a dry run writes no report for a
        // later row to inherit from anyway.
        if matches!(row["action"].as_str(), Some("skipped" | "refused")) {
            stamp_display_generation(
                &mut row,
                &composed,
                plan_display_token.as_deref(),
                plan_unbound
                    || plan["token"]
                        .as_str()
                        .is_some_and(|token| manager.standing_custody_reaches_past(name, token)),
            );
        }
    }
    if headless {
        row["headless"] = json!(true);
    }
    if let Some((mut rows, reason)) = sweep {
        // A `reused` row counts as replaced only when the launch
        // actually reused the candidate (#2882): the new pane is
        // the candidate (relaunched into), or the candidate pane
        // is gone (revive cleanup closed it). A candidate left
        // standing — its proof fell back at launch, the launch
        // refused, or a gated cleanup left it — reads kept, so
        // the summary cannot count a replacement that did not
        // happen. Dry-run previews keep their preview rows and
        // are excluded from the count by their `dry_run` marker.
        if !options.dry_run {
            let launched = matches!(row["action"].as_str(), Some("revived" | "revived-fresh"));
            let new_pane = row["pane_id"].as_str().map(str::to_owned);
            let standing: Option<std::collections::BTreeSet<String>> = client
                .panes()
                .ok()
                .map(|panes| panes.into_iter().map(|pane| pane.pane_id).collect());
            for dead in rows.iter_mut().filter(|dead| dead["action"] == "reused") {
                let candidate = dead["pane_id"].as_str().map(str::to_owned);
                let applied = launched
                    && match (&candidate, &new_pane, &standing) {
                        (Some(candidate), Some(new), _) if candidate == new => true,
                        (Some(candidate), _, Some(standing)) => !standing.contains(candidate),
                        _ => false,
                    };
                if !applied {
                    dead["action"] = json!("kept");
                    dead["reason"] = json!(
                        "candidate left standing after launch; the launch did not reuse or close it"
                    );
                }
            }
        }
        row["dead_named_tabs"] = json!(rows);
        if let Some(reason) = reason {
            row["dead_named_tabs_reason"] = json!(reason);
        }
    }
    (row, reported)
}

/// Revive `name` on a fresh conversation because `reason` says its own cannot be resumed; warn
/// the agent in its first prompt and record the lineage. The row
/// keeps [`recover_agent`]'s terms, sidecar included. It takes the
/// composed plan set rather than the raw prior ids, so a refusal
/// before the revive honors the plan's judgement beside whatever
/// stands now, and the revive itself composes onto that set. The
/// plan's dry retirements aren't part of it: the fresh mark is a
/// real operation that rejudges losers under its locks before it
/// writes, so its refusal and the revive behind it name only
/// retirements that really happened.
#[allow(clippy::too_many_arguments)]
fn revive_fresh<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    plan: &Value,
    reason: &str,
    options: &RestoreOptions,
    earlier: &ComposedCustody,
    display_token: Option<&str>,
    unbound: bool,
) -> (Value, Option<ReportedOrphanCustody>) {
    let earlier_owned = without_planned_retirements(earlier.clone());
    let earlier = &earlier_owned;
    let old = manager.status(name).ok();
    // The plan's token binds the mark (#3437 review): a lane
    // replaced during the sweep would otherwise take a fresh mark
    // meant for its predecessor, and the revive behind it refusing
    // the generation wouldn't take the mark back off.
    let (marked, retired) =
        manager.mark_fresh_revive_expected_custody(name, reason, plan["token"].as_str());
    let session = match marked {
        Ok(session) => session,
        Err(error) => {
            // The plan predates the sweep's Herdr closes and the
            // mark's wait for the lifecycle lock (#3437 review), so
            // a prompt settled in either window stands in the carry
            // alone. This is another row no real revive reached: the
            // composed plan set honors its judgement, and the
            // standing union catches either window.
            let composed = without_planned_retirements(
                manager
                    .with_standing_custody_bound(name, earlier, plan["token"].as_str())
                    .then_retirement(&retired),
            );
            let error = name_composed_in_error(error, &composed);
            let mut row = json!({"name": name, "action": "refused",
                          "reason": format!("{reason}; a fresh start was refused: {error}")});
            name_custody_in_result(&mut row, &composed);
            // No revive ran, so the plan's shape is still the one
            // this row displays on the caller's terms, unbound
            // included — beside the standing probe (#3437 review),
            // since the sweep and the lock wait this union exists to
            // catch are exactly the windows where a journal can
            // arrive after the plan documented its shape.
            stamp_display_generation(
                &mut row,
                &composed,
                display_token,
                unbound
                    || plan["token"]
                        .as_str()
                        .is_some_and(|token| manager.standing_custody_reaches_past(name, token)),
            );
            return (row, None);
        }
    };
    let token = plan["token"].as_str().map(str::to_owned);
    let outcome =
        manager.revive_deferring_custody(name, false, token.as_deref(), options.startup_timeout);
    let mut reported = (outcome.judgement == CustodyJudgement::Judged)
        .then_some(outcome.reported)
        .flatten();
    let judgement = outcome.judgement;
    let composed = without_planned_retirements(
        earlier
            .then(
                &outcome.unrestored,
                outcome.judgement,
                &outcome.damage,
                &outcome.retracted,
            )
            .then_retirement(&retired)
            .then_retirement(&outcome.retired),
    );
    let result = match outcome.result {
        // The debt shortcut runs ahead of the expected-token check,
        // so a debt that appeared after the fresh mark settles here
        // and launches no fresh session. It mustn't read as one, and
        // the row spends nothing and takes no marker (#3437 review),
        // since the generation standing now may be the one that
        // debt's revive published rather than the one the plan read.
        Ok(result) if result["action"] == "revive-debt" => {
            let composed = if judgement == CustodyJudgement::NotJudged {
                manager.with_standing_custody_bound(name, &composed, token.as_deref())
            } else {
                composed
            };
            let mut row = json!({"name": name, "action": "refused",
                "reason": format!("{reason}; a revive debt appeared and settled instead, \
                                   so no fresh session launched; rerun the restore"),
                "revive_debts": result["debt_outcomes"]});
            name_custody_in_result(&mut row, &composed);
            stamp_display_unbound(&mut row, custody_display_needs_binding(&composed));
            return (row, None);
        }
        Ok(result) => result,
        Err(error) => {
            let composed = if judgement == CustodyJudgement::NotJudged {
                manager.with_standing_custody_bound(name, &composed, token.as_deref())
            } else {
                composed
            };
            let error = name_composed_in_error(error, &composed);
            let mut row = json!({"name": name, "action": "refused",
                          "reason": format!("{reason}; the fresh start failed: {error}")});
            name_custody_in_result(&mut row, &composed);
            // No marker, on the real revive's terms in
            // [`recover_agent`]: the error can stand on either side
            // of a generation being published, so the display is
            // unbound whatever the plan proved.
            stamp_display_unbound(&mut row, custody_display_needs_binding(&composed));
            return (row, None);
        }
    };
    let old_session = old.as_ref().and_then(crate::lineage::session_of);
    let warning = format!(
        "WARNING: {name} was started FRESH, with no memory of its previous conversation{}: {reason}. Give it its task and context again.",
        old_session
            .as_deref()
            .map(|session| format!(" ({session})"))
            .unwrap_or_default()
    );
    let prompt = format!(
        "{}\nWARNING: this is a fresh session. Your previous conversation{} could not be resumed after the host restarted ({reason}), so you remember nothing of it. Before doing anything else, read your working tree, your notes and your handoff files, and tell your coordinator what you can and cannot reconstruct.",
        crate::sender_header::render(
            &crate::sender_header::Sender::Other("agentctl-restore".to_owned()),
            crate::sender_header::ROUTE,
        ),
        old_session
            .as_deref()
            .map(|session| format!(" ({session})"))
            .unwrap_or_default()
    );
    // An ordinary send, deliberately: the teaching's barrier orders
    // this warning after it, but nothing puts the warning ahead of the
    // carried queue, whose items were queued long before it. The same
    // holds for the resume briefs and catch-up prompts below. A paused
    // lane is the one exception, because an ordinary send refuses it
    // outright: its warning queues internally for the resume instead
    // of vanishing, still behind the barrier. Either way
    // it's the fresh lane's brief, so the kind doesn't
    // change with whether the lane happened to be paused.
    let warning_id = format!("restore-fresh-{}", &session[..8.min(session.len())]);
    let paused_warning =
        manager.queue_notice_if_paused(name, &prompt, &warning_id, SendKind::Brief);
    let prompted = match &paused_warning {
        Ok(true) => None,
        _ => Some(manager.send_identified(
            name,
            &prompt,
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                // A fresh lane's prompt is work, beside restore's notices.
                ..DrainOptions::of_kind(SendKind::Brief)
            },
            Some(&warning_id),
            None,
        )),
    };
    if let Ok(status) = manager.status(name) {
        let token = status["token"].as_str().unwrap_or_default().to_owned();
        let mut entry = serde_json::Map::new();
        for (key, value) in [
            ("kind", json!("generation")),
            ("relation", json!("fresh-after-restore")),
            ("reason", json!(reason)),
            ("token", json!(token)),
            ("session", json!(session)),
            ("harness", status["harness"].clone()),
            ("cwd", status["cwd"].clone()),
            (
                "predecessor",
                json!({"token": plan["token"], "session": old_session}),
            ),
        ] {
            if !value.is_null() {
                entry.insert(key.to_owned(), value);
            }
        }
        if let Err(error) = crate::lineage::append(manager.registry(), name, entry) {
            eprintln!("agentctl: lineage of {name} not recorded: {error}");
        }
    }
    // Everything queue-shaped is rejudged after the warning's
    // drain, which may have landed the teaching and the carried
    // work beside it. The revive's counts, its drain error and an
    // orientation's stale reason all described the queue before
    // that drain, so a row could claim a delivered teaching beside
    // pending work and an error nothing still suffered.
    let mut orientation = result.get("orientation").cloned().unwrap_or(Value::Null);
    manager.rejudge_reported_orientation(name, &mut orientation);
    let carried_ids: Vec<String> = result["queued_carried"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let state_of = |id: &str| {
        manager
            .receipt(name, id)
            .ok()
            .and_then(|(receipt, _)| receipt["state"].as_str().map(str::to_owned))
    };
    let queued_delivered = carried_ids
        .iter()
        .filter(|id| state_of(id).as_deref() == Some("delivered"))
        .count();
    let queued_pending = carried_ids
        .iter()
        .filter(|id| {
            matches!(
                state_of(id).as_deref(),
                Some("pending" | "held" | "inflight")
            )
        })
        .count();
    // A warning send that returned made its drain, so the revive's
    // drain error no longer describes anything. A refused send and
    // a paused lane made none, and there the error still stands.
    let queued_drain_error = match &prompted {
        Some(Ok(_)) => Value::Null,
        _ => result
            .get("queued_drain_error")
            .cloned()
            .unwrap_or(Value::Null),
    };
    let mut row = json!({
        "name": name,
        "action": "revived-fresh",
        "pane_id": result["pane_id"],
        "workspace_id": result["workspace_id"],
        "queued_delivered": queued_delivered,
        "queued_archived": result["queued_archived"].as_array().map_or(0, Vec::len),
        "queued_uncertain": result["queued_uncertain"].as_array().map_or(0, Vec::len),
        "queued_pending": queued_pending,
        "session": session,
        "reason": reason,
        "warning": warning,
        "orientation": orientation,
        "queued_drain_error": queued_drain_error,
        "orientation_gap": result.get("orientation_gap").cloned().unwrap_or(Value::Null),
        "first_prompt": match prompted {
            None => match paused_warning {
                Ok(true) => {
                    let state = state_of(&warning_id).unwrap_or_else(|| "pending".to_owned());
                    json!(format!(
                        "queued and {state}: the agent is paused, so the warning drains behind its teaching whenever the lane resumes"
                    ))
                }
                _ => json!("not queued"),
            },
            Some(Ok(queued)) => json!(queued)["outcome"].clone(),
            Some(Err(error)) => {
                // Pending behind the barrier isn't unqueued, and the
                // distinction matters to whoever reads the boot log.
                let state = manager
                    .receipt(name, &warning_id)
                    .ok()
                    .and_then(|(receipt, _)| receipt["state"].as_str().map(str::to_owned));
                json!(match state.as_deref() {
                    Some("pending" | "held" | "inflight") => {
                        format!("queued and {}: {error}", state.unwrap_or_default())
                    }
                    _ => format!("not queued: {error}"),
                })
            }
        },
    });
    // As the plain revived row does: a fresh lane whose debt
    // amendment couldn't run is up with its edge unrejudged, and
    // the row names that rather than reading as a clean revive.
    // The caller only fills `revive_debts` from its own earlier
    // settlement when this row carries none.
    if let Some(standing) = result.get("revive_debt_standing") {
        row["revive_debt_standing"] = standing.clone();
        row["revive_debts"] = result["revive_debts"].clone();
    }
    // Read standing only now, after the first prompt, so an
    // unjudged fresh start catches a settle from that window too.
    let composed = if judgement == CustodyJudgement::NotJudged {
        manager.with_standing_custody_bound(name, &composed, plan["token"].as_str())
    } else {
        composed
    };
    name_revived_custody(
        &mut row,
        &result,
        &composed,
        &mut reported,
        judgement == CustodyJudgement::NotJudged && unbound,
    );
    (row, reported)
}

/// Point another registry's record for the coordinator at the coordinator's live pane.
///
/// The same pane only needs its anchors replaced. A record pinned to a pane the revive left
/// behind is an adopted record whose harness is dead: it is retired (bound to its exact token
/// and bytes) and the live pane adopted under the same name.
fn register_elsewhere<A: ManagedApi + ?Sized>(
    client: &A,
    other: &AlsoRegistered,
    coordinator: &Value,
    dry_run: bool,
) -> Value {
    let pane = coordinator["pane_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let result = (|| -> Result<Value> {
        let manager = ManagedAgents::new(client, &other.registry)?;
        let record_path =
            agent_queue::registry::directory(&other.registry, &other.name)?.join("agent.json");
        let existing = match record_bytes(&record_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(fail(format!(
                    "cannot read {}: {error}",
                    record_path.display()
                )))
            }
        };
        if let Some(bytes) = existing.as_ref() {
            let record: Value = serde_json::from_slice(bytes)
                .map_err(|error| fail(format!("invalid {}: {error}", record_path.display())))?;
            if record["pane_id"] == pane.as_str() {
                if dry_run {
                    return Ok(json!({"action": "anchor", "dry_run": true}));
                }
                manager.anchor(&other.name, true, None)?;
                return Ok(json!({"action": "anchored"}));
            }
            if dry_run {
                return Ok(json!({"action": "re-adopt", "dry_run": true}));
            }
            let token = record["token"].as_str().map(str::to_owned);
            manager.stop_with_options(
                &other.name,
                StopOptions {
                    expected_token: token,
                    retire_dead_adoption: true,
                    expected_record_sha256: Some(format!("{:x}", Sha256::digest(bytes))),
                    ..StopOptions::default()
                },
            )?;
        } else if dry_run {
            return Ok(json!({"action": "adopt", "dry_run": true}));
        }
        let workspace = coordinator["workspace_id"].as_str().unwrap_or_default();
        let label = client.workspace_label(workspace)?;
        manager.adopt(
            &other.name,
            AdoptOptions {
                pane_id: pane.clone(),
                expected_workspace: label,
                cwd: PathBuf::from(coordinator["cwd"].as_str().unwrap_or_default()),
                harness: coordinator["harness"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                session: None,
                // A second registration of the coordinator is no worker of whoever runs restore.
                record_edges: false,
                profile: None,
            },
        )?;
        Ok(json!({"action": "adopted"}))
    })();
    let mut row = match result {
        Ok(value) => value,
        Err(error) => json!({"action": "refused", "reason": error.to_string()}),
    };
    row["registry"] = json!(other.registry);
    row["name"] = json!(other.name);
    row["pane_id"] = json!(pane);
    row
}

/// A running agent boxed to a wrkslots slot: `(agent, slot, project)`.
#[derive(Clone, Debug)]
struct SlotAgent {
    name: String,
    slot: String,
    project: PathBuf,
    /// The recorded working directory, checked against the slot's mounted
    /// location before a revive (#1130 D3), never used to resolve the slot.
    cwd: Option<PathBuf>,
    /// The slot directory (#3195); an Eden cwd is its mount outside it.
    slot_path: Option<PathBuf>,
    /// A running record whose harness may have died; a failed launch is not held.
    running: bool,
    /// Only the harness child sits in the box (#3328): the wrapper can
    /// be asked whether the lane is there before Herdr is up, and a
    /// transfer has to wait for a harness the socket doesn't name yet.
    headless: bool,
    /// The manager this record settled on (#3328 review): a caller
    /// naming one, then the record's own pin, then the registry-wide
    /// fallback. Every slot call for this lane asks it, so a lane
    /// whose pin is the only manager there is still remounts, holds
    /// and transfers.
    manager: SlotManager,
}

/// The hold restore places on a dead agent's slot until the agent is back and owns it again.
fn reboot_hold_reason(name: &str) -> String {
    format!("reboot: agent {name} waits for agentctl restore")
}

/// The desired slotted lanes, each with the manager its own record
/// settles on. `registry_manager` is only the fallback a record
/// reaches when neither the caller nor its pin names one, exactly
/// as a stop resolves it (#3328 review).
fn slot_agents(
    registry: &Path,
    names: &[String],
    config: &RestoreConfig,
    registry_manager: Option<&Path>,
) -> Vec<SlotAgent> {
    names
        .iter()
        .filter(|name| !config.exclude.contains(name))
        // A pinned desired set bounds the slot work too (#3328): a
        // lane this restore won't bring back mustn't be remounted,
        // Eden-restarted or held, since a hold on it has no lane loop
        // left to drop it. The coordinator is always desired.
        .filter(|name| {
            config.coordinator.as_deref() == Some(name.as_str())
                || config
                    .agents
                    .as_ref()
                    .is_none_or(|desired| desired.iter().any(|wanted| wanted == *name))
        })
        .filter_map(|name| {
            let bytes = record_bytes(&record_path(registry, name)?).ok().flatten()?;
            let record: Value = serde_json::from_slice(&bytes).ok()?;
            let lifecycle = record["lifecycle"].as_str()?;
            matches!(lifecycle, "running" | "launch_failed").then_some(())?;
            // Heal a self-referential slot_project for the hold/transfer
            // calls too (#1140): forcing the slot directory as its own
            // project root reads the slot's config copy and double-nests.
            let recorded = PathBuf::from(record["slot_project"].as_str()?);
            let cwd = Path::new(record["cwd"].as_str()?);
            // The slot directory decides, as revive's plan does: an
            // Eden cwd is the mount outside it (#3195).
            let slot_dir = record["slot_path"]
                .as_str()
                .and_then(|path| fs::canonicalize(path).ok())
                .unwrap_or_else(|| cwd.to_path_buf());
            let project = if fs::canonicalize(&recorded).ok().as_ref() == Some(&slot_dir) {
                crate::subagents::discovered_slot_project(&slot_dir).unwrap_or(recorded)
            } else {
                recorded
            };
            let headless = record["adapter"] == crate::headless::ADAPTER;
            // The wrapper spec sits at the record's top level on
            // disk, where the typed record's flattened extra reads
            // it from. A refused pin rides along on the lane instead
            // of dropping it here, so its rows can name the reason.
            let manager = match crate::subagents::slot_manager_for_record(
                name,
                headless,
                record.get("headless"),
                || registry_manager.map(Path::to_path_buf),
            ) {
                Ok(Some(manager)) => SlotManager::Found(manager),
                Ok(None) => SlotManager::Missing,
                Err(error) => SlotManager::Refused(error.to_string()),
            };
            Some(SlotAgent {
                name: name.clone(),
                slot: record["slot"].as_str()?.to_owned(),
                project,
                cwd: record["cwd"].as_str().map(PathBuf::from),
                slot_path: record["slot_path"].as_str().map(PathBuf::from),
                running: lifecycle == "running",
                headless,
                manager,
            })
        })
        .collect()
}

fn wrkslots_argv(wrkslots: &Path, project: &Path, arguments: &[&str]) -> Vec<String> {
    let mut argv = vec![
        wrkslots.display().to_string(),
        "--project-root".to_owned(),
        project.display().to_string(),
    ];
    argv.extend(arguments.iter().map(|argument| (*argument).to_owned()));
    argv
}

/// Delay before bind retry `attempt` (0-based failure index, #1604).
///
/// A busy lock keeps #786's exact 2-second spacing. Any other refusal
/// backs off 2 then 4 seconds: agentctl cannot tell a transient refusal
/// from a permanent one by its message, so every non-zero exit gets the
/// same bounded three attempts and the caller records what still fails.
fn bind_retry_delay(attempt: u32, reason: &str) -> Duration {
    if reason.contains("lock is busy") {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(2 << attempt)
    }
}

/// One slot's active row in `project`, read with `wrkslots status --slot SLOT --format json`.
pub(crate) fn slot_row(
    host: &dyn Host,
    wrkslots: &Path,
    project: &Path,
    slot: &str,
) -> Result<Value> {
    Ok(slot_row_with_document(host, wrkslots, project, slot)?.0)
}

/// One slot's active row beside the whole status document it came
/// from, so a caller judging `interrupted_journals` reads the row and
/// the journals at the same instant rather than in two calls.
pub(crate) fn slot_row_with_document(
    host: &dyn Host,
    wrkslots: &Path,
    project: &Path,
    slot: &str,
) -> Result<(Value, Value)> {
    let document = slot_status_document(host, wrkslots, project, slot)?;
    let row = document["active"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["slot"] == slot))
        .cloned()
        .ok_or_else(|| fail(format!("slot {slot} is not active")))?;
    Ok((row, document))
}

/// The whole `wrkslots status --slot SLOT --format json` document, for
/// callers that also need what stands beside the row, such as the
/// `interrupted_journals` reports. This is the one place that spells
/// the command: `status` takes `--format json`, never `--json`, and
/// `--wait-lock 30` is a global argument before the subcommand.
pub(crate) fn slot_status_document(
    host: &dyn Host,
    wrkslots: &Path,
    project: &Path,
    slot: &str,
) -> Result<Value> {
    // Wait on a busy state lock instead of dropping the bind (#786): `--wait-lock 30`
    // plus two retries cover the separate config lock, which reports the same refusal.
    // A transient non-lock refusal gets the same retries (#1604); a command
    // that never exited (spawn failure, timeout, signal) is not retried, so
    // one 120-second timeout never becomes three.
    let mut last_error = String::new();
    for attempt in 0..3 {
        let outcome = host.run(
            &wrkslots_argv(
                wrkslots,
                project,
                &[
                    "--wait-lock",
                    "30",
                    "status",
                    "--slot",
                    slot,
                    "--format",
                    "json",
                ],
            ),
            Some(project),
            Duration::from_secs(120),
        );
        if outcome.status == Some(0) {
            return slot_status_json(&outcome.stdout);
        }
        last_error = outcome.stderr.trim().to_owned();
        if attempt == 2 || outcome.status.is_none() {
            break;
        }
        host.sleep(bind_retry_delay(attempt, &last_error));
    }
    Err(fail(format!("wrkslots status failed: {last_error}")))
}

/// Whether a fresh status `row` proves process `pid` owns its slot.
///
/// A pid match alone proves nothing after a reboot (#3328 review): the
/// row can still name the previous boot's owner while a new harness
/// happens to hold that pid, and comparing numbers would drop the
/// reboot hold that protects the slot before any bind lands.
/// Wrkslots has already judged the whole recorded generation — boot,
/// start ticks, machine, and a zombie awaiting reaping — to answer
/// `owner_state`, so agentctl asks for that `live` answer beside the
/// pid rather than re-deriving a second, weaker identity check from
/// `/proc`. A row that carries no state proves nothing, which keeps
/// the hold and leaves the bind owed instead of failing open.
pub(crate) fn slot_owned_by(row: &Value, pid: u64) -> bool {
    row["owner_state"] == "live" && row["owner"]["pid"].as_u64() == Some(pid)
}

/// The owner state a status row carries, named for a refusal.
pub(crate) fn slot_owner_state(row: &Value) -> &str {
    row["owner_state"].as_str().unwrap_or("missing")
}

fn slot_status_json(stdout: &str) -> Result<Value> {
    serde_json::from_str(stdout).map_err(|error| {
        // Name the first bytes seen, so a capture or format break is
        // self-explaining instead of a bare position (#1322).
        let preview: String = stdout.chars().take(120).collect();
        fail(format!(
            "wrkslots status printed no JSON: {error}; first bytes: {preview:?}"
        ))
    })
}

/// Make process `pid` the wrkslots owner of `slot` with `wrkslots transfer-owner`.
///
/// wrkslots accepts it only while the recorded owner is unbound or provably dead, and only for
/// a process in this command's ancestry or inside the slot's own box, which is where a slot
/// launch runs its harness. A busy registry lock is waited on for up to 30 seconds. Returns
/// the slot's status row read after the transfer. Each command's non-zero
/// refusal is retried twice with backoff (#1604); what still refuses is
/// returned as an error carrying wrkslots' own last reason, never overridden.
///
/// A transfer that lands also drops restore's own reboot hold for
/// `agent` (#3328), because this is the one bind every route shares.
/// Restore's transfer can time out on a wrapper still starting or a
/// harness in backoff, and its report completes anyway, so the
/// wrapper's later spawn bind is the only thing that ever learns the
/// lane came back; a blocked lane revived by hand, a pane revive, a
/// fresh start and `rebind-slot` all arrive here too. Only the exact
/// reason restore held this lane for goes — a hold somebody else
/// placed stands, since nothing here can judge it — and an unhold
/// that still refuses is an error rather than a quiet success, so the
/// caller records the bind owed instead of nobody looking again. The
/// returned row says the hold went, so no caller unholds twice.
///
/// The hold is judged on a fresh row, never the one read before the
/// transfer (#3328 review). A bind can spend several 120-second
/// transfer attempts, and in that time an operator may have replaced
/// restore's hold with their own, or restore may have placed one that
/// wasn't there at the first read. `unhold` can't name the reason it
/// expects, so re-reading before each attempt narrows that window
/// rather than closing it.
pub(crate) fn bind_slot_owner(
    host: &dyn Host,
    wrkslots: &Path,
    project: &Path,
    slot: &str,
    agent: &str,
    pid: u64,
) -> Result<Value> {
    let row = slot_row(host, wrkslots, project, slot)?;
    // Defence in depth (#3132): a start already refuses a validate
    // slot, but a record written by hand or by an older pairing can
    // still name one, and the status row this bind reads carries
    // the type. No owner moves for such a row, on the start bind,
    // `rebind-slot` or restore's transfer alike.
    if row["slot_type"].as_str() == Some("validate") {
        return Err(fail(crate::subagents::validate_slot_refusal(slot, None)));
    }
    let generation = row["generation"]
        .as_u64()
        .ok_or_else(|| fail("wrkslots status gave no generation"))?
        .to_string();
    // The slot row names the agent wrkslots registered, which may differ from the agentctl
    // name; transfer-owner checks it against the row.
    let slot_agent = row["agent"].as_str().unwrap_or(agent).to_owned();
    let pid_text = pid.to_string();
    // Retry a busy config lock, which `--wait-lock` on the state lock does
    // not cover (#786), and a transient non-lock refusal alike (#1604).
    for attempt in 0..3 {
        let moved = host.run(
            &wrkslots_argv(
                wrkslots,
                project,
                &[
                    "--wait-lock",
                    "30",
                    "transfer-owner",
                    slot,
                    "--agent",
                    &slot_agent,
                    "--owner-pid",
                    &pid_text,
                    "--expected-generation",
                    &generation,
                ],
            ),
            Some(project),
            Duration::from_secs(120),
        );
        if moved.status == Some(0) {
            // The agentctl name decides the hold, not the name wrkslots
            // registered for the slot: restore held it for this lane.
            // Each attempt reads the row again, so a hold that changed
            // hands while the transfer ran stands, and a reboot hold
            // placed in that window still goes.
            let mut last_error = String::new();
            for unhold_attempt in 0..3 {
                let mut fresh = slot_row(host, wrkslots, project, slot).map_err(|error| {
                    fail(format!(
                        "slot {slot} is bound to pid {pid}, but its hold could not be \
                             checked afterwards: {error}"
                    ))
                })?;
                if fresh["hold_reason"] != reboot_hold_reason(agent).as_str() {
                    // Absent, or somebody else's. The fresh row is the
                    // answer either way, and nothing gets unheld.
                    return Ok(fresh);
                }
                let outcome = unhold(host, wrkslots, project, slot);
                if outcome.status == Some(0) {
                    fresh["hold_reason"] = Value::Null;
                    fresh["agentctl_reboot_hold_unheld"] = json!(true);
                    return Ok(fresh);
                }
                last_error = outcome.stderr.trim().to_owned();
                if unhold_attempt == 2 || outcome.status.is_none() {
                    break;
                }
                host.sleep(bind_retry_delay(unhold_attempt, &last_error));
            }
            return Err(fail(format!(
                "slot {slot} is bound to pid {pid}, but restore's reboot hold \
                 could not be dropped: {last_error}"
            )));
        }
        let reason = moved.stderr.trim().to_owned();
        if attempt == 2 || moved.status.is_none() {
            return Err(fail(format!("transfer-owner refused: {reason}")));
        }
        host.sleep(bind_retry_delay(attempt, &reason));
    }
    unreachable!()
}

/// Hold a dead agent's slot so that no cleanup can retire it before the agent is back.
fn hold_slot(host: &dyn Host, wrkslots: &Path, agent: &SlotAgent) -> Value {
    let reason = reboot_hold_reason(&agent.name);
    let outcome = host.run(
        &wrkslots_argv(
            wrkslots,
            &agent.project,
            &["hold", &agent.slot, "--reason", &reason],
        ),
        Some(&agent.project),
        Duration::from_secs(120),
    );
    json!({
        "slot": agent.slot,
        "agent": agent.name,
        "action": if outcome.status == Some(0) { "held" } else { "failed" },
        "detail": if outcome.status == Some(0) { json!(outcome.stdout.trim()) } else { json!(outcome.stderr.trim()) },
    })
}

/// Drop the hold on `slot` in `project`, as one host command.
fn unhold(host: &dyn Host, wrkslots: &Path, project: &Path, slot: &str) -> CommandOutcome {
    host.run(
        &wrkslots_argv(wrkslots, project, &["unhold", slot]),
        Some(project),
        Duration::from_secs(120),
    )
}

/// Drop the hold on `agent`'s slot.
fn unhold_slot(host: &dyn Host, wrkslots: &Path, agent: &SlotAgent) -> CommandOutcome {
    unhold(host, wrkslots, &agent.project, &agent.slot)
}

/// Bind a relaunched wrapper's harness as its slot's owner, waiting
/// bounded for a harness from this boot to exist and to be in the box
/// (#3328). Returns the pid bound and the slot row read after it.
///
/// A wrapper launch returns when the control socket answers, and the
/// socket serves before the first harness spawns, so the record at
/// that instant can still pin the previous boot's harness — a pid a
/// transfer must never be asked for, however plausible it looks. The
/// pinned pid also arrives before the box does: at spawn the child is
/// still `wrkslots run` placing itself in the slot's scope, and entry
/// under load is exactly when it takes longest (#1403), so a refused
/// transfer is asked again inside the same startup budget rather than
/// read as a lane that couldn't be bound. The clock and the sleep are
/// the host's, as every other restore wait's are. What doesn't arrive
/// is a lane still starting, or one whose harness keeps dying into
/// backoff, and the caller records the bind owed rather than
/// transferring a ghost.
fn bind_headless_slot_owner<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    host: &dyn Host,
    wrkslots: &Path,
    agent: &SlotAgent,
    boot_id: &str,
    timeout: Duration,
) -> Result<(u64, Value)> {
    let started = host.now();
    let mut refused = None;
    loop {
        if let Some(pid) = manager.current_boot_harness_pid(&agent.name, boot_id) {
            match bind_slot_owner(
                host,
                wrkslots,
                &agent.project,
                &agent.slot,
                &agent.name,
                pid,
            ) {
                Ok(row) => return Ok((pid, row)),
                Err(error) => refused = Some(error),
            }
        }
        if host.now() - started >= timeout.as_secs_f64() {
            return Err(refused.unwrap_or_else(|| {
                fail(format!(
                    "the relaunched wrapper of {} is still starting: no current-boot harness \
                     pid arrived within {timeout:?}, so the slot owner bind is owed and \
                     restore's reboot hold stands until the wrapper binds a harness it spawns",
                    agent.name
                ))
            }));
        }
        host.sleep(if refused.is_some() {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(250)
        });
    }
}

/// Make the revived harness the slot's owner, then drop restore's own reboot hold.
///
/// For a headless lane the wrapper binds its own spawns on a thread of
/// its own, so this transfer is verification rather than the only bind
/// there is: `transfer-owner` treats the identity that already owns
/// the slot as already owned, and whichever of the two lands second
/// changes nothing. Either one drops the reboot hold, which is what
/// gives a transfer that timed out here an exit later.
fn transfer_slot<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    host: &dyn Host,
    wrkslots: &Path,
    agent: &SlotAgent,
    boot_id: &str,
    startup_timeout: Duration,
) -> Value {
    let mut token = None;
    let result = (|| -> Result<Value> {
        let status = manager.status(&agent.name)?;
        token = status["token"].as_str().map(str::to_owned);
        let (pid, row) = if agent.headless {
            bind_headless_slot_owner(manager, host, wrkslots, agent, boot_id, startup_timeout)?
        } else {
            let pid = ["harness_identity", "custom_process_identity"]
                .iter()
                .find_map(|key| status[*key]["pid"].as_u64())
                .ok_or_else(|| fail("the revived harness has no pinned process"))?;
            let row = bind_slot_owner(
                host,
                wrkslots,
                &agent.project,
                &agent.slot,
                &agent.name,
                pid,
            )?;
            (pid, row)
        };
        // The bind dropped the hold, as every bind now does.
        let unheld = row["agentctl_reboot_hold_unheld"] == true;
        Ok(json!({
            "action": "transferred",
            "slot": agent.slot,
            "owner_pid": pid,
            "unheld": unheld,
        }))
    })();
    match result {
        Ok(value) => {
            // A bind that lands here owes nothing, whatever start left.
            if let Some(token) = token.as_deref() {
                manager.note_slot_owner_bind(&agent.name, Some(token), None);
            }
            value
        }
        // #1130: a refused transfer is named with the exact remedy an
        // operator (or the lane itself) runs to rebind from outside the box,
        // and recorded owed so status and doctor keep naming it (#1604).
        Err(error) => {
            if let Some(token) = token.as_deref() {
                manager.note_slot_owner_bind(&agent.name, Some(token), Some(&error.to_string()));
            }
            json!({
                "action": "refused",
                "slot": agent.slot,
                "reason": error.to_string(),
                "remedy": format!("agentctl rebind-slot {}", agent.name),
            })
        }
    }
}

/// Whether row `action` means the lane's harness came back in this restore.
fn lane_revived(row: &Value) -> bool {
    matches!(
        row["action"].as_str(),
        Some("revived" | "revived-fresh" | "promoted")
    )
}

/// Record the slot-owner outcome on a revived lane's row (#1130):
/// transfer through the manager the lane's own record settled on,
/// and say so when it settled on none instead of staying silent.
fn record_slot_owner<A: ManagedApi + ?Sized>(
    row: &mut Value,
    manager: &ManagedAgents<'_, A>,
    host: &dyn Host,
    boxed: &[SlotAgent],
    boot_id: &str,
    startup_timeout: Duration,
) {
    if !lane_revived(row) {
        return;
    }
    let Some(name) = row["name"].as_str() else {
        return;
    };
    let Some(agent) = boxed.iter().find(|agent| agent.name == name) else {
        return;
    };
    row["slot_owner"] = match &agent.manager {
        SlotManager::Found(wrkslots) => {
            transfer_slot(manager, host, wrkslots, agent, boot_id, startup_timeout)
        }
        SlotManager::Missing => json!({
            "action": "skipped",
            "slot": agent.slot,
            "reason": "no wrkslots configured or pinned on the record; the slot owner was not transferred",
            "remedy": format!("agentctl rebind-slot {}", agent.name),
        }),
        SlotManager::Refused(reason) => json!({
            "action": "refused",
            "slot": agent.slot,
            "reason": format!("{reason}; the slot owner was not transferred"),
            "remedy": format!("agentctl rebind-slot {}", agent.name),
        }),
    };
}

/// Drop restore's reboot hold from a boxed lane this run found alive
/// (#3328).
///
/// The hold exists so no cleanup retires a slot before its agent is
/// back, and until now the transfer was its only exit — which made it
/// a trap for every lane that didn't need a transfer. A headless
/// wrapper its unit restarted before restore reached it, a pane that
/// survived a user-manager restart, and a lane a killed attempt
/// already revived all stand in their slots with a reboot hold nobody
/// would ever drop. Only restore's own reason is released: a hold
/// somebody else placed, for a reason this run can't judge, stands.
///
/// A successful bind drops the hold wherever it happens, but a
/// lane the plan merely skips as alive has no bind coming, a
/// resumed lane's transfer can refuse, and the bind check can
/// refuse either before its row says anything else. Those rows are
/// asked about directly here, so no short-circuit strands the hold
/// a plainer row would have lost.
///
/// Being back means owning the slot, though (#3328 review). Asking
/// only whether something answered let a wrapper in harness backoff
/// lose its hold, and the report then claimed the lane was alive in a
/// slot that might not even be mounted. The live harness and the
/// slot's owner have to be the same process, on a row read here —
/// the same generation, as wrkslots judges it, since a harness can
/// reuse the previous boot's owner pid before its bind lands; a
/// harness that's missing or isn't the owner keeps the hold, because
/// the bind that would make it the owner is also the thing that drops
/// it. A missing bind mount doesn't change that answer either way,
/// since ownership is what cleanup would otherwise retire around.
fn release_reboot_hold<A: ManagedApi + ?Sized>(
    row: &mut Value,
    manager: &ManagedAgents<'_, A>,
    host: &dyn Host,
    boxed: &[SlotAgent],
) {
    let Some(name) = row["name"].as_str() else {
        return;
    };
    // The rows that can be back without a transfer. A refused bind
    // check is a candidate rather than a verdict: the ownership test
    // below decides, so a dead lane reads `kept` instead of being
    // waved through or skipped in silence.
    let candidate = row["resumed"] == true
        || (row["action"] == "skipped"
            && row["reason"].as_str() == Some("recorded harness process is alive"))
        || row["slot_bind"]["action"] == "refused";
    if !candidate {
        return;
    }
    let Some(agent) = boxed.iter().find(|agent| agent.name == name) else {
        return;
    };
    let wrkslots = match &agent.manager {
        SlotManager::Found(wrkslots) => wrkslots,
        SlotManager::Missing => {
            row["slot_hold"] = json!({
                "action": "skipped",
                "slot": agent.slot,
                "reason": "no wrkslots configured or pinned on the record; a reboot hold on the slot was not checked",
            });
            return;
        }
        SlotManager::Refused(reason) => {
            row["slot_hold"] = json!({
                "action": "failed",
                "slot": agent.slot,
                "reason": format!("{reason}; a reboot hold on the slot was not checked"),
            });
            return;
        }
    };
    let harness = manager.live_harness_pid(&agent.name);
    row["slot_hold"] = match slot_row(host, wrkslots, &agent.project, &agent.slot) {
        Ok(slot) if slot["hold_reason"] == reboot_hold_reason(&agent.name).as_str() => {
            let owner = slot["owner"]["pid"].as_u64();
            if !harness.is_some_and(|pid| slot_owned_by(&slot, pid)) {
                let shown = |pid: Option<u64>| {
                    pid.map_or_else(|| "no process".to_owned(), |pid| format!("pid {pid}"))
                };
                // A wrapper naming no child binds the harness it
                // spawns next, and that bind drops this hold. Anything
                // else needs a person to make the live harness the
                // owner, because nothing will respawn it.
                let (reason, remedy) = if harness.is_none() && agent.headless {
                    (
                        format!(
                            "the wrapper names no live harness, so the lane is still \
                             starting or waiting out a restart backoff, and the slot is \
                             owned by {}; the reboot hold stands until the wrapper binds \
                             the harness it spawns next, which drops it",
                            shown(owner)
                        ),
                        Value::Null,
                    )
                } else if harness.is_some() && harness == owner {
                    // The numbers agree and the generation doesn't:
                    // this harness reused a dead owner's pid, or the
                    // row couldn't judge it, and either way no bind
                    // has made the harness standing here the owner.
                    (
                        format!(
                            "the slot still names {}, but wrkslots doesn't judge that \
                             owner generation live (owner_state {}), so the pid match \
                             alone doesn't prove the lane is back in its slot and the \
                             reboot hold stands",
                            shown(owner),
                            slot_owner_state(&slot)
                        ),
                        json!(format!("agentctl rebind-slot {}", agent.name)),
                    )
                } else {
                    (
                        format!(
                            "the live harness is {}, but the slot is owned by {}, so the \
                             lane hasn't proved it's back in its slot and the reboot hold \
                             stands",
                            shown(harness),
                            shown(owner)
                        ),
                        json!(format!("agentctl rebind-slot {}", agent.name)),
                    )
                };
                json!({"action": "kept", "slot": agent.slot, "owner_pid": owner,
                       "harness_pid": harness, "reason": reason, "remedy": remedy})
            } else {
                let outcome = unhold_slot(host, wrkslots, agent);
                if outcome.status == Some(0) {
                    json!({"action": "unheld", "slot": agent.slot, "owner_pid": owner,
                           "harness_pid": harness,
                           "reason": "the live harness already owns its slot, so the reboot hold had nothing left to protect"})
                } else {
                    json!({"action": "failed", "slot": agent.slot, "owner_pid": owner,
                           "harness_pid": harness, "reason": outcome.stderr.trim()})
                }
            }
        }
        Ok(_) => json!({"action": "none", "slot": agent.slot}),
        Err(error) => json!({
            "action": "failed",
            "slot": agent.slot,
            "reason": format!("the slot's hold could not be read: {error}"),
        }),
    };
}

/// The bind check one lane is owed before restore revives it or
/// counts a killed attempt's revive as back, or `None`
/// when none is: a dry run, a lane with no slot, and a lane that
/// settled on no manager at all, which restore has always left to
/// the revive's own judgement. A refused pin isn't that last case,
/// since its failed check refuses the lane by name here rather than
/// waving it into a slot nobody proved.
fn slot_bind_check(
    host: &dyn Host,
    boxed: &[SlotAgent],
    name: &str,
    checks: &[SlotImageCheck],
    dry_run: bool,
) -> Option<std::result::Result<Value, String>> {
    let agent = boxed.iter().find(|agent| agent.name == name)?;
    (!dry_run && agent.manager != SlotManager::Missing).then(|| {
        verify_slot_bind(
            host,
            agent,
            agent_image_check(checks, agent).map(|check| &check.row),
        )
    })
}

/// Verify, before a revive, that an image-backed slot's bind is actually
/// mounted at the location the lane will start in (#1130 D3, #2089).
///
/// The evidence is the `wrkslots image status` run the agent's own
/// manager made for its recorded project, plus one `findmnt` on the
/// mounted location. A missing
/// project row, or a project row whose status call failed, refuses the
/// lane: its bind was never checked, so it must not be waved through. A
/// slot the project's (successful) image status does not list is not
/// image-backed — a plain worktree — so there is no bind to verify. The
/// slot is resolved from its recorded name and project (see
/// `slot_agents`), never from the stored working directory; the recorded
/// slot directory — the working directory itself on an older record,
/// since a new Eden cwd is the mount outside the slot (#3195) — is only
/// checked to be the mounted slot itself, not a bare mount point or a
/// stale original.
fn verify_slot_bind(
    host: &dyn Host,
    agent: &SlotAgent,
    images: Option<&Value>,
) -> std::result::Result<Value, String> {
    let refuse = |detail: String| {
        format!(
            "slot bind not verified for {} (slot {}): {detail}",
            agent.name, agent.slot
        )
    };
    let Some(images) = images else {
        return Err(refuse(format!(
            "no wrkslots image status row for the slot's project {}; the slot bind was not verified",
            agent.project.display()
        )));
    };
    let warnings = images["warnings"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if let Some(line) = warnings
        .iter()
        .find(|line| line.contains("worktrees image not mounted"))
    {
        return Err(refuse(format!(
            "the worktrees image is not mounted, so no slot bind exists: {line}"
        )));
    }
    if let Some(line) = warnings
        .iter()
        .find(|line| line.contains("slot image not mounted") && line.contains(agent.slot.as_str()))
    {
        return Err(refuse(format!("the slot image is not mounted: {line}")));
    }
    if images["action"].as_str() != Some("ran") {
        let detail = images["detail"]
            .as_str()
            .filter(|detail| !detail.is_empty())
            .or_else(|| images["reason"].as_str())
            .unwrap_or("no detail recorded");
        return Err(refuse(format!(
            "wrkslots image status for the slot's project {} did not run successfully (action {}): {detail}",
            agent.project.display(),
            images["action"].as_str().unwrap_or("unknown")
        )));
    }
    let entry = images["slots"].as_array().and_then(|rows| {
        rows.iter().find(|row| {
            let listed = row["slot"].as_str().unwrap_or_default();
            listed == agent.slot
                || listed.rsplit('/').next() == Some(agent.slot.as_str())
                || row["location"]
                    .as_str()
                    .and_then(|location| Path::new(location).file_name())
                    .and_then(|name| name.to_str())
                    == Some(agent.slot.as_str())
        })
    });
    let Some(entry) = entry else {
        return Ok(json!({
            "action": "verified",
            "slot": agent.slot,
            "detail": "the slot is not image-backed in wrkslots image status; no bind to verify",
        }));
    };
    let location = entry["location"].as_str().unwrap_or_default();
    let phase = entry["phase"].as_str().unwrap_or_default();
    // Real `wrkslots image status` reports a mounted, usable image as
    // phase `ready` (provisioning/discarding are not usable); accept it
    // alongside an explicit mounted wording, refuse everything else.
    if phase.contains("not mounted") || !(phase == "ready" || phase.contains("mounted")) {
        return Err(refuse(format!(
            "wrkslots image status reports the slot's bind at {location} as {phase}"
        )));
    }
    let recorded = agent
        .slot_path
        .as_deref()
        .map(|path| ("slot directory", path))
        .or_else(|| agent.cwd.as_deref().map(|path| ("working directory", path)));
    if let Some((what, directory)) = recorded {
        if !directory.starts_with(Path::new(location)) {
            return Err(refuse(format!(
                "the recorded {what} {} is not the mounted slot at {location}",
                directory.display()
            )));
        }
    }
    let outcome = host.run(
        &strings(&["findmnt", "-n", "-o", "TARGET,SOURCE", location]),
        None,
        Duration::from_secs(30),
    );
    let mounted = outcome.status == Some(0)
        && outcome
            .stdout
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().next())
            == Some(location);
    if !mounted {
        return Err(refuse(format!(
            "no bind mount is present at {location} (findmnt: {})",
            match outcome.status {
                Some(status) => format!("exit {status}"),
                None => outcome.stderr.trim().to_owned(),
            }
        )));
    }
    Ok(json!({
        "action": "verified",
        "slot": agent.slot,
        "location": location,
        "phase": phase,
    }))
}

fn systemctl(host: &dyn Host, verb: &str, unit: &str) -> CommandOutcome {
    host.run(
        &strings(&[&systemctl_program(), "--user", verb, unit]),
        None,
        Duration::from_secs(90),
    )
}

/// Reset and start one configured unit list as written (#1975): the
/// early and late lists share these rows exactly. A failed start is a
/// `failed` row with stderr; it changes neither completion nor the
/// exit class, and no turnover pin gates a restore boot start.
fn start_units(host: &dyn Host, units: &[String], dry_run: bool) -> Vec<Value> {
    let mut rows = Vec::new();
    for unit in units {
        if dry_run {
            rows.push(json!({"unit": unit, "action": "start", "dry_run": true}));
            continue;
        }
        let _ = systemctl(host, "reset-failed", unit);
        let started = systemctl(host, "start", unit);
        rows.push(json!({
            "unit": unit,
            "action": if started.status == Some(0) { "started" } else { "failed" },
            "detail": if started.status == Some(0) { Value::Null } else { json!(started.stderr.trim()) },
        }));
    }
    rows
}

/// The registered names, in either registry layout, sorted; restore's own files never look like
/// names.
pub(crate) fn registered_names(registry: &Path) -> Result<Vec<String>> {
    let mut names = agent_queue::registry::names(registry)
        .map_err(|error| fail(format!("cannot list {}: {error}", registry.display())))?;
    names.retain(|name| record_path(registry, name).is_some_and(|path| path.is_file()));
    Ok(names)
}

/// `agent.json` of agent `name`, in whichever layout holds it; `None` for a name in both.
fn record_path(registry: &Path, name: &str) -> Option<PathBuf> {
    agent_queue::registry::directory(registry, name)
        .ok()
        .map(|directory| directory.join("agent.json"))
}

/// One agent record's bytes on the regular-file reader's terms
/// (#3437 review). `registered_names` hides most pipes behind its
/// `is_file` filter, but the configured coordinator reaches these
/// readers without it, and a record swapped for a FIFO after that
/// filter would hang a plain read either way. Absence is `None`
/// alone; each caller keeps what damage already meant there.
fn record_bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    read_regular_file(path)
}

/// Whether the record of `name` names the headless wrapper, read from
/// the record file alone: restore asks it before Herdr is up and for
/// lanes whose status won't read, where the answer still decides
/// whether a pane is owed anything (#3328). An unreadable record isn't
/// headless here, so a down Herdr leaves it exactly as it always has.
fn record_is_headless(registry: &Path, name: &str) -> bool {
    record_path(registry, name)
        .and_then(|path| record_bytes(&path).ok().flatten())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|record| record["adapter"] == crate::headless::ADAPTER)
}

/// Every boot id the registry's anchors were pinned under.
///
/// Only running records count, and only the process each pinned (a native harness, or a custom
/// pane's process), so a stale or stopped record cannot make an ordinary run look like a restart.
fn anchored_boots(registry: &Path, names: &[String]) -> Vec<String> {
    let mut boots = names
        .iter()
        .filter_map(|name| {
            let bytes = record_bytes(&record_path(registry, name)?).ok().flatten()?;
            let record: Value = serde_json::from_slice(&bytes).ok()?;
            (record["lifecycle"] == "running").then_some(())?;
            ["harness_identity", "custom_process_identity"]
                .iter()
                .find_map(|key| record[*key]["boot_id"].as_str().map(str::to_owned))
        })
        .collect::<Vec<_>>();
    boots.sort();
    boots.dedup();
    boots
}

/// The recorded lifecycle of one agent, for registry-derived desired state (#1129).
///
/// An unreadable, unparseable, or lifecycle-less record is undecidable: the caller refuses
/// it with this evidence instead of silently excluding it, because derivation cannot tell
/// whether it was running at shutdown.
pub(crate) fn derived_lifecycle(
    registry: &Path,
    name: &str,
) -> std::result::Result<String, String> {
    let path = record_path(registry, name)
        .ok_or_else(|| format!("{name} has no readable record path in either layout"))?;
    let bytes = record_bytes(&path)
        .and_then(|bytes| {
            bytes.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "no record stands there")
            })
        })
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let record: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
    record["lifecycle"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{} records no lifecycle", path.display()))
}

/// Desired agents not proven live, and launch_failed agents needing
/// promotion (#2070). Stopped records are not desired; undecidable are.
fn desired_missing(
    registry: &Path,
    config: &RestoreConfig,
    alive: &dyn Fn(&str) -> bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut wanted: Vec<String> = config.coordinator.iter().cloned().collect();
    match &config.agents {
        Some(agents) => wanted.extend(agents.iter().cloned()),
        None => wanted.extend(registered_names(registry)?),
    }
    wanted.sort();
    wanted.dedup();
    let mut missing = Vec::new();
    let mut unchecked = Vec::new();
    for name in wanted.into_iter().filter(|n| !config.exclude.contains(n)) {
        match derived_lifecycle(registry, &name).ok().as_deref() {
            Some("launch_failed") => unchecked.push(name),
            Some("running") | None => {
                if !alive(&name) {
                    missing.push(name);
                }
            }
            Some(_) => {}
        }
    }
    Ok((missing, unchecked))
}

fn notice_text(report: &Value, boot_time: Option<u64>, path: &Path) -> String {
    let rows = |key: &str| report[key].as_array().cloned().unwrap_or_default();
    let mut agents = rows("agents");
    if !report["coordinator"].is_null() {
        agents.insert(0, report["coordinator"].clone());
    }
    let list = |action: &str, detail: &dyn Fn(&Value) -> String| {
        let items = agents
            .iter()
            .filter(|row| row["action"] == action)
            .map(|row| {
                let name = row["name"].as_str().unwrap_or("?");
                match detail(row) {
                    text if text.is_empty() => name.to_owned(),
                    text => format!("{name} {text}"),
                }
            })
            .collect::<Vec<_>>();
        if items.is_empty() {
            "none".to_owned()
        } else {
            items.join("; ")
        }
    };
    let pane = |row: &Value| {
        if row["headless"] == true {
            "(headless)".to_owned()
        } else {
            format!("-> {}", row["pane_id"].as_str().unwrap_or("?"))
        }
    };
    let reason = |row: &Value| {
        format!(
            "({})",
            row["reason"].as_str().unwrap_or("no reason recorded")
        )
    };
    let units = rows("early_units")
        .into_iter()
        .chain(rows("units"))
        .map(|row| {
            format!(
                "{} {}",
                row["unit"].as_str().unwrap_or("?"),
                row["action"].as_str().unwrap_or("?")
            )
        })
        .collect::<Vec<_>>();
    let images = &report["slot_images"];
    let registered = rows("also_registered")
        .iter()
        .map(|row| {
            format!(
                "{} in {} {}",
                row["name"].as_str().unwrap_or("?"),
                row["registry"].as_str().unwrap_or("?"),
                row["action"].as_str().unwrap_or("?")
            )
        })
        .collect::<Vec<_>>();
    let restarted = report["restart_detected"] == true;
    let manager_restarted = report["manager_restart_detected"] == true;
    let mut lines = vec![
        if manager_restarted {
            format!(
                "[agentctl restore] The user manager restarted on boot {}; every user unit stopped, so this run restored for real instead of replaying the earlier epoch's report.",
                report["boot_id"].as_str().unwrap_or("?")
            )
        } else if restarted {
            format!(
                "[agentctl restore] The host restarted: boot {}{}.",
                report["boot_id"].as_str().unwrap_or("?"),
                boot_time.map_or_else(String::new, |time| format!(
                    ", kernel boot at Unix time {time}"
                ))
            )
        } else {
            format!(
                "[agentctl restore] Restore on the current boot {}; no restart detected (every running agent was pinned on this boot).",
                report["boot_id"].as_str().unwrap_or("?")
            )
        },
        format!(
            "Desired state: {}.",
            match report["desired_state_source"].as_str() {
                Some("pinned-list") => "pinned-list (restore.json agents, plus the coordinator)",
                _ => "registry-derived (every record running at shutdown; restore.json exclude left alone)",
            }
        ),
        format!("Revived: {}.", list("revived", &pane)),
        format!(
            "Queued prompts after revive: {}.",
            {
                let items = agents
                    .iter()
                    .filter(|row| {
                        row["queued_delivered"].as_u64().unwrap_or(0) > 0
                            || row["queued_archived"].as_u64().unwrap_or(0) > 0
                    })
                    .map(|row| {
                        format!(
                            "{} ({} delivered, {} archived)",
                            row["name"].as_str().unwrap_or("?"),
                            row["queued_delivered"].as_u64().unwrap_or(0),
                            row["queued_archived"].as_u64().unwrap_or(0),
                        )
                    })
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    "none".to_owned()
                } else {
                    items.join("; ")
                }
            }
        ),
        format!(
            "STARTED FRESH, no memory of their previous conversation (give them their task again): {}.",
            list("revived-fresh", &reason)
        ),
        format!("Promoted: {}.", list("promoted", &pane)),
        format!(
            "Died right after launch (this boot stays incomplete; a retry will attempt them again): {}.",
            list("died-after-launch", &reason)
        ),
        format!("Refused: {}.", list("refused", &reason)),
        format!(
            "Revive debts settled before planning (a crash left the revive published but \
             unamended): {}.",
            {
                let items = agents
                    .iter()
                    .filter(|row| {
                        // A lane that's up with its debt still
                        // standing carries `revive_debts` too, and
                        // the next line is where it belongs.
                        row.get("revive_debt_standing").is_none()
                            && (row["revive_debts"].as_array().is_some_and(|d| !d.is_empty())
                                || row["action"] == "revive-debt")
                    })
                    .map(|row| row["name"].as_str().unwrap_or("?").to_owned())
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    "none".to_owned()
                } else {
                    items.join("; ")
                }
            }
        ),
        format!(
            "Revive debt still standing (the lane is up; run its remedy): {}.",
            {
                let items = agents
                    .iter()
                    .filter(|row| row.get("revive_debt_standing").is_some())
                    .map(|row| {
                        format!(
                            "{} ({})",
                            row["name"].as_str().unwrap_or("?"),
                            row["revive_debt_standing"]["remedy"]
                                .as_str()
                                .unwrap_or("rerun its revive to settle it"),
                        )
                    })
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    "none".to_owned()
                } else {
                    items.join("; ")
                }
            }
        ),
        format!(
            "Slot owner transfer refused (the lane is up; run its remedy): {}.",
            {
                let items = agents
                    .iter()
                    .filter(|row| row["slot_owner"]["action"] == "refused")
                    .map(|row| {
                        format!(
                            "{} ({}; {})",
                            row["name"].as_str().unwrap_or("?"),
                            row["slot_owner"]["reason"].as_str().unwrap_or("?"),
                            row["slot_owner"]["remedy"].as_str().unwrap_or("?")
                        )
                    })
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    "none".to_owned()
                } else {
                    items.join("; ")
                }
            }
        ),
        format!(
            "Left as they were: {}.",
            list("skipped", &|_| String::new())
        ),
        format!(
            "Excluded by restore.json: {}.",
            list("excluded", &|_| String::new())
        ),
        format!(
            "Coordinator registered elsewhere: {}.",
            if registered.is_empty() {
                "none".to_owned()
            } else {
                registered.join("; ")
            }
        ),
        format!(
            "Units: {}.",
            if units.is_empty() {
                "none".to_owned()
            } else {
                units.join("; ")
            }
        ),
        format!("Slot images: {}.", describe_slot_images(images)),
    ];
    // #2882: replaced dead tabs are counted, and a kept live
    // same-named pane is named, never silence.
    {
        let dead_named = agents
            .iter()
            .flat_map(|row| {
                row["dead_named_tabs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(move |tab| (row["name"].as_str().unwrap_or("?"), tab))
            })
            .collect::<Vec<_>>();
        let replaced = dead_named
            .iter()
            .filter(|(_, tab)| matches!(tab["action"].as_str(), Some("closed" | "reused")))
            .count();
        if replaced > 0 {
            lines.push(format!(
                "Dead same-named tabs replaced before launch: {replaced}."
            ));
        }
        let kept_live = dead_named
            .iter()
            .filter(|(_, tab)| tab["action"] == "kept" && tab["class"] == "live")
            .map(|(name, tab)| {
                format!(
                    "{name} (tab {}, pane {})",
                    tab["tab_id"].as_str().unwrap_or("?"),
                    tab["pane_id"].as_str().unwrap_or("?")
                )
            })
            .collect::<Vec<_>>();
        if !kept_live.is_empty() {
            lines.push(format!(
                "Kept live same-named panes (never touched): {}.",
                kept_live.join("; ")
            ));
        }
    }
    // #1977: Eden refusals are visible in the notice without ever
    // changing the restore exit class; the lanes still revived.
    let mut eden_refused_slots: Vec<String> = Vec::new();
    for row in rows("eden_daemons")
        .iter()
        .filter(|row| row["status"] == "refused")
        .filter_map(|row| row["slot"].as_str().map(str::to_owned))
    {
        if !eden_refused_slots.contains(&row) {
            eden_refused_slots.push(row);
        }
    }
    if !eden_refused_slots.is_empty() {
        lines.push(format!(
            "Eden daemon restarts refused: {} ({}); the affected lanes were still revived, and the daemons can be restarted with 'wrkslots eden restart-slot-daemons'.",
            eden_refused_slots.len(),
            eden_refused_slots.join(", ")
        ));
    }
    if restarted {
        lines.push(
            "Session crons and background shells did not survive; re-create them from your notes."
                .to_owned(),
        );
    }
    // #1131: the notice and the report agree on who got a resume brief.
    if let Some(briefs) = report["resume_briefs"].as_array() {
        let briefed = briefs
            .iter()
            .filter(|row| matches!(row["action"].as_str(), Some("queued" | "already-queued")))
            .filter_map(|row| row["name"].as_str())
            .collect::<Vec<_>>();
        let coordinator = report["coordinator"]["name"].as_str();
        let unbriefed = agents
            .iter()
            .filter(|row| row["name"].as_str() != coordinator)
            .filter(|row| {
                matches!(
                    row["action"].as_str(),
                    Some("revived" | "revived-fresh" | "promoted")
                )
            })
            .filter_map(|row| row["name"].as_str())
            .filter(|name| !briefed.contains(name))
            .collect::<Vec<_>>();
        let join_or_none = |names: &[&str]| {
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join("; ")
            }
        };
        lines.push(format!(
            "Resume briefs queued: {}. Not briefed: {}.",
            join_or_none(&briefed),
            join_or_none(&unbriefed)
        ));
    }
    lines.push(format!("Report: {}", path.display()));
    lines.join("\n")
}

/// The restore document `--write-agents` edits, re-read after the
/// census so a valid concurrent edit survives (#3437 review). A
/// file this run couldn't judge refuses by name instead of
/// becoming the minimal document: the initial load was strict,
/// so a pipe, a dangling link or invalid JSON here arrived
/// during the census, and overwriting any of them would drop
/// `exclude`, units, timers and keys this build doesn't know.
/// A file that disappeared refuses too, for the same reason. The
/// minimal document is only for a file absent at both readings.
fn restore_document_for_agents(
    path: &Path,
    existed: bool,
    coordinator: Option<&str>,
) -> Result<Value> {
    match read_config_text(path)? {
        Some(text) => {
            RestoreConfig::parse(&text, path, false)?;
            serde_json::from_str(&text)
                .map_err(|error| fail(format!("invalid {}: {error}", path.display())))
        }
        None if existed => Err(fail(format!(
            "{} disappeared while the desired agents were being judged; nothing \
             was written, so rerun restore --write-agents --apply",
            path.display()
        ))),
        None => {
            let mut document = json!({"schema": CONFIG_SCHEMA});
            if let Some(name) = coordinator {
                document["coordinator"] = json!(name);
            }
            Ok(document)
        }
    }
}

/// Run the restore and return its report; the report is also written unless `dry_run`.
/// Refresh the desired-state `agents` list in `<registry>/restore.json` from the live,
/// non-coordinator records (#742 spec slice, #810). Membership follows live state, not
/// the recorded lifecycle alone: a record whose pane exists, whose harness process is
/// alive, or whose harness is in the foreground is never dropped. Preview by default;
/// `apply` refuses while record/live mismatches are unresolved, and otherwise writes
/// atomically, preserving every other key. Creates a minimal file when none exists.
pub fn spec_write_agents<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    apply: bool,
) -> Result<Value> {
    let path = registry.join(CONFIG_FILE);
    let initial = read_config_text(&path)?;
    let config = match &initial {
        Some(text) => RestoreConfig::parse(text, &path, true)?,
        None => RestoreConfig::empty(),
    };
    // The designation follows the agent by token, so resolve it the way the
    // restore itself does rather than reading the file's (possibly old) name.
    // A configured coordinator kept as a rename alias resolves the same way.
    let manager = crate::subagents::ManagedAgents::new(client, registry);
    let coordinator = match config.coordinator.clone() {
        Some(name) => match &manager {
            Ok(manager) => manager.canonical_name(&name).ok().or(Some(name)),
            Err(_) => Some(name),
        },
        None => manager
            .and_then(|manager| manager.designated_coordinator())
            .unwrap_or_default(),
    };
    let live_panes: std::collections::BTreeSet<String> = client
        .panes()
        .map(|panes| panes.into_iter().map(|pane| pane.pane_id).collect())
        .unwrap_or_default();
    let mut desired: Vec<String> = Vec::new();
    let mut mismatches: Vec<Value> = Vec::new();
    for name in registered_names(registry)? {
        if coordinator.as_deref() == Some(name.as_str()) {
            continue;
        }
        let directory = agent_queue::registry::directory(registry, &name)
            .map_err(|error| fail(error.to_string()))?;
        let Some(bytes) = record_bytes(&directory.join("agent.json")).ok().flatten() else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let recorded_running = record["lifecycle"] == "running";
        let pane_alive = record["pane_id"]
            .as_str()
            .is_some_and(|pane| live_panes.contains(pane));
        let foreground = client.agent_pane(&name).is_ok();
        let identity = ["harness_identity", "custom_process_identity"]
            .into_iter()
            .find_map(|key| {
                serde_json::from_value::<crate::client::CustomProcessIdentity>(record[key].clone())
                    .ok()
            });
        let process = identity
            .as_ref()
            .map(|identity| client.process_liveness(identity));
        let process_alive = process == Some(crate::client::ProcessLiveness::Alive);
        let alive = pane_alive || foreground || process_alive;
        if recorded_running != alive
            && (alive || process == Some(crate::client::ProcessLiveness::Dead))
        {
            mismatches.push(json!({
                "name": name,
                "recorded_lifecycle": record["lifecycle"],
                "evidence": {
                    "pane_alive": pane_alive,
                    "foreground": foreground,
                    "process": match process {
                        Some(crate::client::ProcessLiveness::Alive) => "alive",
                        Some(crate::client::ProcessLiveness::Dead) => "dead",
                        _ => "unknown",
                    },
                },
                "resolution": "repair the record (agentctl status/anchor), or edit restore.json agents explicitly to keep or drop it",
            }));
        }
        if recorded_running || alive {
            desired.push(name);
        }
    }
    desired.sort();
    if apply && !mismatches.is_empty() {
        return Err(fail(format!(
            "restore --write-agents --apply refused: {} record/live mismatch(es) unresolved ({}); repair the record or edit restore.json agents explicitly",
            mismatches.len(),
            mismatches
                .iter()
                .filter_map(|row| row["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let before = config.agents.clone().unwrap_or_default();
    let added: Vec<&String> = desired.iter().filter(|n| !before.contains(n)).collect();
    let removed: Vec<&String> = before.iter().filter(|n| !desired.contains(n)).collect();
    if apply {
        let mut document =
            restore_document_for_agents(&path, initial.is_some(), coordinator.as_deref())?;
        document["agents"] = json!(desired);
        crate::agent::atomic_json(&path, &document)?;
    }
    Ok(json!({
        "action": if apply { "written" } else { "preview" },
        "coordinator": coordinator,
        "before": before,
        "after": desired,
        "added": added,
        "removed": removed,
        "mismatches": mismatches,
    }))
}

/// The process exit class for a restore report (#1132): 0 only when the
/// (recorded, for a replay) run completed with no refusal, or for a dry run;
/// 74 when it completed except for refused lanes (named in `refused_lanes`,
/// not a failure a boot unit should retry); 75 otherwise. An
/// `already-restored` replay has no class of its own: it follows the
/// recorded run it replayed.
pub fn restore_exit_code(report: &Value, dry_run: bool) -> i32 {
    if dry_run || (report["complete"] == true && report["refused"] == 0) {
        0
    } else if report["complete"] == true && report["refused"] != 0 {
        74
    } else {
        75
    }
}

/// The refresh command naming how an operator moves a stale wrapper
/// snapshot at a safe point (#2214): the per-registry services refresh.
fn wrapper_refresh_command(registry: &Path) -> String {
    format!(
        "agentctl --registry {} services refresh",
        registry.display()
    )
}

/// The agentctl binary a headless wrapper unit starts, from its
/// `ExecStart` as `systemctl show` prints it (`/path ...` or systemd's
/// `{ path=/path ; argv[]=... }` shape), or `None` when no token names
/// one. The first absolute token naming agentctl wins, so a `sh -c`
/// wrapper around the binary is read through.
fn exec_start_binary(exec_start: &str) -> Option<PathBuf> {
    exec_start
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '=' | '{' | '}'))
        .map(|token| token.trim_matches(['"', '\'']))
        .find(|token| token.starts_with('/') && token.rsplit('/').next() == Some("agentctl"))
        .map(PathBuf::from)
}

/// Whether the binary at `binary` is older than the headless viewer-ensure
/// path (#2214): this build's own binary never does; another binary is
/// stale only when its `capabilities` answer reads cleanly and carries
/// no `headless.viewer_ensure` marker. An unreadable or unparseable
/// answer proves nothing and is never called stale.
fn binary_predates_viewer_ensure(host: &dyn Host, binary: &Path) -> bool {
    if let Ok(current) = std::env::current_exe() {
        if current == binary {
            return false;
        }
    }
    let outcome = host.run(
        &[binary.display().to_string(), "capabilities".to_owned()],
        None,
        Duration::from_secs(15),
    );
    if outcome.status != Some(0) {
        return false;
    }
    let Ok(document) = serde_json::from_str::<Value>(&outcome.stdout) else {
        return false;
    };
    // `capabilities` prints its document; tolerate a document wrapped in
    // an envelope that names it.
    let headless = if document["headless"].is_object() {
        &document["headless"]
    } else if document["capabilities"]["headless"].is_object() {
        &document["capabilities"]["headless"]
    } else {
        return false;
    };
    headless["viewer_ensure"] != true
}

/// The refresh command for `agent_name` when its headless wrapper unit
/// provably runs a snapshot older than the viewer-ensure path (#2214):
/// read the unit's `ExecStart` binary and probe it. `None` when the
/// unit, its binary, or the probe proves nothing — restore only ever
/// names a snapshot stale on proof.
fn stale_wrapper_refresh(host: &dyn Host, registry: &Path, agent_name: &str) -> Option<String> {
    let unit = format!("agentctl-headless-{agent_name}.service");
    let outcome = host.run(
        &[
            "systemctl".to_owned(),
            "--user".to_owned(),
            "show".to_owned(),
            unit,
            "--property=ExecStart".to_owned(),
            "--value".to_owned(),
        ],
        None,
        Duration::from_secs(15),
    );
    if outcome.status != Some(0) {
        return None;
    }
    let binary = exec_start_binary(&outcome.stdout)?;
    binary_predates_viewer_ensure(host, &binary).then(|| wrapper_refresh_command(registry))
}

/// Name a viewer recreation the record-pin guard refused as
/// `pinned`, rather than as a plain failure.
///
/// A journalled or departing lane's record belongs to the route
/// that pinned it. Only a revive journal pins exact bytes by
/// digest, so recording a viewer tab there would make completion
/// refuse bytes it can no longer prove; a rename, restart, switch
/// or replace journal reserves the name and still owes its
/// operation, and a departure marker owns the record. Nothing is
/// wrong with the restore and nothing needs an operator: the viewer
/// heals on a later pass, once the journal finishes or the
/// departure settles, and the row should say that instead of joining
/// the failures somebody has to triage. The row is the only
/// interface here, so the guard's own refusal phrases carry the
/// fact. Keep them in step with `journal_write_pin` and
/// `record_write_pin`: the revive journal's exact-bytes phrase, the
/// rename and restart or mixed reservations, and the departure.
fn name_pinned_viewer(row: &mut Value) {
    let Some(reason) = row["reason"].as_str() else {
        return;
    };
    let pinned = row["state"] == "failed"
        && (reason.contains("which pins its exact record bytes")
            || reason.contains("which reserves both names and still owes its rename")
            || reason.contains("which reserves the name and still owes its operation")
            || reason.contains("so its record is the one a stop route pinned"));
    if pinned {
        let reason = reason.to_owned();
        row["state"] = json!("pinned");
        row["warning"] = json!(format!(
            "{reason}; the viewer heals on a later restore, once the pin settles"
        ));
    }
}

/// One `headless_viewers` row per headless agent whose record names a
/// viewer tab (#2214): proof (and, unless `dry_run`, recreation) through
/// the manager, plus the stale-snapshot note when the agent's wrapper
/// unit provably runs a pre-ensure snapshot. Viewer rows never change
/// the restore's completion or exit class; they are evidence beside it.
/// `unproven_herdr` is a dry run's sampled detail when its readiness
/// gate found Herdr down (#2893): each row is then built from the
/// census alone, `unproven` with that detail, because the proof would
/// query the down Herdr again and the stale-snapshot probe would run
/// `systemctl show`, once per viewer. `None` — a real run, or a dry
/// run whose sample was ready — keeps the proof and the probe.
fn headless_viewer_rows<A: ManagedApi + ?Sized>(
    manager: &crate::subagents::ManagedAgents<'_, A>,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    names: &[String],
    dry_run: bool,
    unproven_herdr: Option<&str>,
) -> Vec<Value> {
    // A replaced viewer tab closes only under the hygiene switches (#2807
    // S17), so turning tab hygiene off covers this close path too.
    let allow_close = config.duties.tab_hygiene && config.close_bare_shells;
    let protected = protected_coordinators(manager, config);
    let mut rows = Vec::new();
    for name in names {
        let Ok(census) = manager.census_record(name) else {
            continue;
        };
        if census["mode"].as_str() != Some("headless") {
            continue;
        }
        let Some(tab) = census["viewer_tab_id"].as_str() else {
            continue;
        };
        if let Some(detail) = unproven_herdr {
            rows.push(json!({
                "name": name, "viewer_tab_id": tab,
                "state": "unproven", "reason": detail,
            }));
            continue;
        }
        let is_protected = protected.contains(name);
        let Some(mut row) = manager.restore_headless_viewer_with_close(
            name,
            dry_run,
            allow_close && !is_protected,
            is_protected,
        ) else {
            continue;
        };
        name_pinned_viewer(&mut row);
        if let Some(refresh) = stale_wrapper_refresh(host, registry, name) {
            row["wrapper_snapshot"] = json!("stale");
            row["refresh_command"] = json!(refresh);
        }
        rows.push(row);
    }
    rows
}

/// Repair whatever differs from the desired state: start the early units,
/// revive the coordinator, then the agents, then start the late units,
/// and write the per-boot report.
pub fn restore<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &RestoreOptions,
) -> Result<Value> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(registry)
        .map_err(|error| fail(format!("cannot create {}: {error}", registry.display())))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(registry.join(".restore.lock"))
        .map_err(|error| fail(format!("cannot open the restore lock: {error}")))?;
    // A second real restore waits for the first, then replays its completed
    // report. A dry run gets none of that benefit and must never park behind
    // a hung holder (#2893): it try-locks, and only contention is a running
    // restore, so a broken lock file keeps today's error. The guard unlocks
    // explicitly on drop, before its file closes, so a child another thread
    // forked meanwhile cannot keep the lock held until it execs and make the
    // next dry run spuriously read busy; unregistered, so contention is
    // exactly a plain file's, never this thread's re-entrant lock.
    if options.dry_run {
        match lock.try_lock_exclusive() {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Err(fail(
                    "restore already running: restore lock is busy; a dry run never waits \
                     for it, retry after the active restore finishes",
                ));
            }
            Err(error) => {
                return Err(fail(format!("cannot take the restore lock: {error}")));
            }
        }
    } else {
        lock.lock_exclusive()
            .map_err(|error| fail(format!("cannot take the restore lock: {error}")))?;
    }
    let lock = agent_queue::fsio::HeldLock::unregistered(lock);
    let boot_id = host.boot_id()?;
    let epoch = RestoreEpoch {
        boot_id: boot_id.clone(),
        user_manager: host.user_manager_id(),
    };
    let path = report_path(registry, config, &boot_id);
    let previous = read_boot_report(registry, config, &boot_id);
    // #1405: a recorded report from an earlier epoch (same boot, restarted
    // user manager) is evidence of the restart, never a replay candidate.
    let previous_epoch = previous
        .as_ref()
        .and_then(|(_, report)| RestoreEpoch::from_report(report));
    let epoch_changed = previous_epoch
        .as_ref()
        .is_some_and(|recorded| *recorded != epoch);
    // Every row a killed attempt left this boot, and the revived
    // class inside it (#1934, #3437 review). Only the revived class
    // resumes — refused, excluded and skipped rows are decided
    // afresh — but custody doesn't follow that line. A row that
    // leaves the revived class still holds the only record of its
    // prompts once the carry is damaged, so the custody map covers
    // all rows and the seeding below does too: an incomplete attempt
    // that never reached a lane would otherwise erase the excluded
    // row its predecessor left, exactly as it used to erase a
    // revived one. A complete final report's rows are still exactly
    // what this run proved, with a gone lane's custody named apart.
    let prior_report = if options.dry_run {
        None
    } else {
        previous.as_ref().map(|(_, prior)| prior).filter(|prior| {
            prior["complete"] != true && RestoreEpoch::from_report(prior).as_ref() == Some(&epoch)
        })
    };
    let prior_rows: std::collections::BTreeMap<String, Value> = prior_report
        .map(|prior| {
            std::iter::once(&prior["coordinator"])
                .chain(prior["agents"].as_array().into_iter().flatten())
                .filter_map(|row| {
                    row["name"].as_str().map(|name| {
                        // The strict rows resume and seed lanes, so
                        // a plan the killed attempt's internal dry
                        // revive wrote into one goes here, before
                        // any clone of the row can carry it onward.
                        let mut row = row.clone();
                        scrub_planned_retirements(&mut row);
                        (name.to_owned(), row)
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // Lanes an earlier attempt of this boot already found gone
    // (#3437 review): their rows aren't in that report any more,
    // so the entries themselves carry their custody onward. The
    // source is wider than `prior_report` on purpose — epoch and
    // completion don't matter for a display-only entry — while a
    // dry run still seeds nothing, since it resumes nobody and
    // writes no report of its own. A complete replay returns the
    // recorded outcomes below, entries included, with planned
    // retirements taken out: a replay judged nothing, so it
    // can't go on promising a file another route may already
    // have retired, or proved it mustn't retire.
    let (prior_removed, display_rows) = if options.dry_run {
        (Vec::new(), BTreeMap::new())
    } else {
        prior_display_custody(registry, config, &boot_id)
    };
    let prior_revived: std::collections::BTreeMap<String, Value> = prior_rows
        .iter()
        .filter(|(_, row)| {
            matches!(
                row["action"].as_str(),
                Some("revived" | "promoted" | "revived-fresh")
            )
        })
        .map(|(name, row)| (name.clone(), row.clone()))
        .collect();
    if !options.force && !options.dry_run {
        // The replay candidate is the shared completed pick, not merely
        // the first readable report: a partial report at the current
        // location must not shadow this epoch's completed legacy one.
        let completed =
            completed_boot_report(registry, config, &epoch, host.user_manager_started());
        if let Some((previous_path, previous)) = &completed {
            {
                let previous_epoch = RestoreEpoch::from_report(previous);
                // #1132: replay the recorded outcomes (rows, refusals and
                // completion fields) labelled as a replay, so a rerun can
                // never read as a fresh success for a boot that refused
                // lanes. The caller maps this to the recorded exit class.
                // Real retirements replay exactly as recorded, while
                // a dry plan doesn't replay as a mutation and an entry
                // standing only on one drops out whole.
                let mut replayed = previous.clone();
                scrub_planned_retirements_in_report(&mut replayed);
                if let Some(object) = replayed.as_object_mut() {
                    object.entry("coordinator").or_insert(Value::Null);
                    object.entry("agents").or_insert_with(|| json!([]));
                    if !object.contains_key("refused") || !object.contains_key("refused_lanes") {
                        let lanes: Vec<Value> = object
                            .get("agents")
                            .and_then(Value::as_array)
                            .map(|rows| {
                                rows.iter()
                                    .filter(|row| row["action"] == "refused")
                                    .filter_map(|row| row["name"].as_str().map(|name| json!(name)))
                                    .collect()
                            })
                            .unwrap_or_default();
                        object
                            .entry("refused")
                            .or_insert_with(|| json!(lanes.len()));
                        object
                            .entry("refused_lanes")
                            .or_insert_with(|| json!(lanes));
                    }
                    if !object.contains_key("would_complete") {
                        let clean = object.get("refused") == Some(&json!(0));
                        object.insert("would_complete".to_owned(), json!(clean));
                    }
                    object
                        .entry("schema")
                        .or_insert_with(|| json!(REPORT_SCHEMA));
                    object.insert("boot_id".to_owned(), json!(boot_id));
                    object.insert("epoch".to_owned(), epoch.as_json());
                    object.insert("action".to_owned(), json!("already-restored"));
                    object.insert("replayed".to_owned(), json!(true));
                    object.insert("report".to_owned(), json!(previous_path));
                    // #1405: a replay names the report and epoch it replayed.
                    object.insert(
                        "replayed_report".to_owned(),
                        json!(previous_path.display().to_string()),
                    );
                    if let Some(recorded) = &previous_epoch {
                        object.insert("replayed_epoch".to_owned(), recorded.as_json());
                    }
                }
                return Ok(replayed);
            }
        }
    }
    // #2218: every report this run writes carries the registry identity,
    // so a reader that finds it outside the registry can prove whose it is.
    let (registry_id, registry_path) = registry_identity(registry);
    let names = match registered_names(registry) {
        Ok(names) => names,
        Err(error) => {
            if !options.dry_run {
                // No names yet, so nothing says which lanes are
                // gone: every prior row stands, and the removed
                // entries an earlier attempt recorded stand beside
                // them rather than going with this partial write.
                let mut partial = json!({
                    "schema": REPORT_SCHEMA,
                    "registry_id": registry_id,
                    "registry_path": registry_path,
                    "boot_id": boot_id,
                    "epoch": epoch.as_json(),
                    "started_at": host.now(),
                    "dry_run": false,
                    "report": path,
                });
                // Rebuilt here too, so a hand-edited consumable
                // subset can't ride an early partial either. Only
                // the entries an earlier attempt recorded, though:
                // nothing yet says a lane is gone, and converting
                // every display row into a removed entry here left
                // that entry standing beside the lane for good. The
                // unjudged seeding below carries those lanes.
                let prior_removed = removed_lane_custody(&BTreeMap::new(), &prior_removed, &[]);
                if !prior_removed.is_empty() {
                    partial["removed_lane_custody"] = json!(prior_removed);
                }
                write_partial_report(
                    &path,
                    &report_with_prior_custody(
                        &partial,
                        &prior_rows,
                        &display_rows,
                        config.coordinator.as_deref(),
                        None,
                    ),
                    host.now(),
                    &error.to_string(),
                );
            }
            return Err(error);
        }
    };
    // Every lane this run can row (#3437 review): the registered
    // names, and the configured
    // coordinator whether or not anyone registered it, since that
    // lane gets a refusal row of its own. Seeding and the removed
    // entries both answer from this set from here on.
    let mut current_lanes = names.clone();
    if let Some(coordinator) = &config.coordinator {
        if !current_lanes.contains(coordinator) {
            current_lanes.push(coordinator.clone());
        }
    }
    let boots = anchored_boots(registry, &names);
    let mut report = json!({
        "schema": REPORT_SCHEMA,
        "registry_id": registry_id,
        "registry_path": registry_path,
        "boot_id": boot_id,
        "epoch": epoch.as_json(),
        // #1405: the recorded report this run supersedes belonged to an
        // earlier epoch of the same boot (a restarted user manager).
        "previous_epoch": if epoch_changed { previous_epoch.as_ref().map(RestoreEpoch::as_json).unwrap_or(Value::Null) } else { Value::Null },
        "manager_restart_detected": epoch_changed,
        "boot_time": host.boot_time(),
        "previous_boots": boots.iter().filter(|boot| **boot != boot_id).collect::<Vec<_>>(),
        "restart_detected": boots.iter().any(|boot| *boot != boot_id) || epoch_changed,
        "started_at": host.now(),
        "dry_run": options.dry_run,
        // #1129: why each lane was in or out of the desired set.
        "desired_state_source": if config.agents.is_some() { "pinned-list" } else { "registry-derived" },
        "report": path,
    });
    // Gone lanes keep their custody in the report itself, progress
    // and complete final alike, so the document a later run replays
    // still names those prompts.
    let removed = removed_lane_custody(&display_rows, &prior_removed, &current_lanes);
    if !removed.is_empty() {
        report["removed_lane_custody"] = json!(removed);
    }
    // Progress is durable from the start (#1934): a killed attempt leaves
    // the lanes it finished in the boot's report, and the restart resumes
    // from them. Best-effort, and never written for a dry run. Every
    // write carries the prior rows for the current lanes this run
    // hasn't decided yet, and their display custody beside them
    // (#3437 review), so no kill in this attempt can erase the
    // evidence it resumed from, a forced or second-epoch run's
    // included.
    let write_progress = |report: &Value| {
        if !options.dry_run {
            write_progress_report(
                &path,
                &report_with_prior_custody(
                    report,
                    &prior_rows,
                    &display_rows,
                    config.coordinator.as_deref(),
                    Some(&current_lanes),
                ),
                host.now(),
            );
        }
    };
    write_progress(&report);
    let project = registry.parent().unwrap_or(registry);
    // Read-only, so it is computed before the remount (#2089): the
    // remount must cover every project a desired slotted agent records,
    // through the manager that agent's own record settled on. The
    // registry-wide option is only the fallback a record reaches
    // when neither the caller nor its pin names one (#3328 review),
    // so restore, restore-teams, the team driver and the watch all
    // reach a shell-only pin the same way a stop does.
    let boxed = slot_agents(registry, &names, config, options.wrkslots.as_deref());
    let projects = slot_image_projects(&boxed, project);
    // `slot_images` keeps its exact single-project shape (the restore
    // project's first check); `slot_images_by_project` is the additive
    // form, one row per project and manager in the same order, each
    // naming its `wrkslots`. One check's failure never blocks the
    // others or restore. A dry run still lists projects alone, since
    // nothing ran for any manager to have earned a row.
    let (slot_images, images_by_project, image_checks): (Value, Vec<Value>, Vec<SlotImageCheck>) =
        if options.dry_run {
            (
            json!({"action": "skipped", "reason": "dry run"}),
            projects
                .iter()
                .map(
                    |project| json!({"action": "skipped", "reason": "dry run", "project": project}),
                )
                .collect(),
            Vec::new(),
        )
        } else {
            let checks = slot_image_checks(host, &boxed, project, options.wrkslots.as_deref());
            let rows: Vec<Value> = checks.iter().map(|check| check.row.clone()).collect();
            (
            rows.first().cloned().unwrap_or_else(
                || json!({"action": "skipped", "reason": "no wrkslots configured (PATH is never consulted)"}),
            ),
            rows,
            checks,
        )
        };
    report["slot_images"] = slot_images;
    report["slot_images_by_project"] = json!(images_by_project);
    // After a restart, a running agent boxed to a slot is usually dead: hold its slot so no
    // cleanup can retire it before the agent is revived and owns it again.
    // #1977, #2089: restart the covered projects' slots' Eden daemons
    // after the image remount and before the holds, one verb run per
    // project and manager. Like the holds below, the step runs only
    // when a restart was detected: on an ordinary same-boot run a stopped daemon was
    // stopped on purpose and must not come back. A refused daemon is a
    // report row (`eden_refused` counts them across projects), never a
    // failed restore.
    let eden_rows = if options.dry_run || report["restart_detected"] != true {
        Vec::new()
    } else {
        restart_eden_daemons(host, &boxed, &image_checks)
    };
    report["eden_refused"] = json!(eden_rows
        .iter()
        .filter(|row| row["status"] == "refused")
        .count());
    report["eden_daemons"] = json!(eden_rows);
    // The manager stands before the holds (#3328), because a lane can
    // be asked whether its harness is there without Herdr, and that
    // answer decides whether its slot needs holding at all.
    let manager = match ManagedAgents::new(client, registry) {
        Ok(manager) => manager,
        Err(error) => {
            if !options.dry_run {
                write_partial_report(
                    &path,
                    &report_with_prior_custody(
                        &report,
                        &prior_rows,
                        &display_rows,
                        config.coordinator.as_deref(),
                        Some(&current_lanes),
                    ),
                    host.now(),
                    &error.to_string(),
                );
            }
            return Err(error);
        }
    };
    // A restart isn't proof every lane died (#3328). A headless unit
    // has no ordering against restore and may have relaunched its
    // wrapper already, and a user-manager restart leaves panes and
    // wrappers alike standing. Holding a lane that's back strands the
    // hold, since the transfer runs only for lanes a revive — this
    // run's or a killed attempt's — brought back, while the release
    // below only drops one it's proved the owner of.
    //
    // Back is a strong claim, so it takes all three halves (#3328
    // review): a live harness, the slot's bind verified where the
    // lane will start, and a fresh status row naming that harness as
    // the live owner generation, not merely repeating its pid. A
    // wrapper in backoff has none of them, and a live
    // harness in a slot that didn't mount is exactly what cleanup
    // must not retire. The harness comes first, since a dead lane
    // shouldn't pay for a bind check the lane loop repeats anyway.
    // Each lane is held through its own manager (#3328 review). The
    // hold exists precisely for the window before the revive, when
    // cleanup can retire a dead lane's slot, so a shell-only pin
    // being the only manager there is can't leave `slot_holds` empty
    // while the revive later proves the slot through that same pin.
    // A lane that settled on nobody says so in its row instead.
    report["slot_holds"] = if report["restart_detected"] == true && !options.dry_run {
        json!(boxed
            .iter()
            .filter(|agent| agent.running)
            .map(|agent| match &agent.manager {
                SlotManager::Found(wrkslots) => {
                    let back = manager.live_harness_pid(&agent.name).filter(|pid| {
                        verify_slot_bind(
                            host,
                            agent,
                            agent_image_check(&image_checks, agent)
                                .map(|check| &check.row),
                        )
                        .is_ok()
                            && slot_row(host, wrkslots, &agent.project, &agent.slot)
                                .is_ok_and(|row| slot_owned_by(&row, *pid))
                    });
                    match back {
                        Some(pid) => json!({
                            "slot": agent.slot,
                            "agent": agent.name,
                            "action": "not-held",
                            "owner_pid": pid,
                            "detail": "the live harness already owns its verified slot, so a \
                                       reboot hold would only strand there",
                        }),
                        None => hold_slot(host, wrkslots, agent),
                    }
                }
                SlotManager::Missing => json!({
                    "slot": agent.slot,
                    "agent": agent.name,
                    "action": "skipped",
                    "detail": "no wrkslots configured or pinned on the record; the slot was not held",
                }),
                SlotManager::Refused(reason) => json!({
                    "slot": agent.slot,
                    "agent": agent.name,
                    "action": "failed",
                    "detail": format!("{reason}; the slot was not held"),
                }),
            })
            .collect::<Vec<_>>())
    } else {
        json!([])
    };
    // The certificate comes first (#742, #1137): without a usable one every
    // harness refuses to start, so wait bounded for it, then name the exact
    // fetch command and revive nothing.
    let (certificate_ok, certificate) = wait_for_certificate(host, config, options.dry_run);
    report["certificate"] = certificate;
    // Version pin (#742): name a Herdr update instead of restoring against it silently.
    if let Some(expected) = config.herdr_version.as_deref() {
        if !options.herdr_bin.as_os_str().is_empty() {
            let argv = vec![
                options.herdr_bin.display().to_string(),
                "--version".to_owned(),
            ];
            let observed = host.run(&argv, None, Duration::from_secs(15));
            let observed_text = observed.stdout.trim().to_owned();
            let ok = observed.status == Some(0) && observed_text.contains(expected);
            report["herdr_version"] = json!({
                "expected": expected,
                "observed": observed_text,
                "ok": ok,
            });
            if !ok {
                eprintln!(
                    "agentctl restore: warning: herdr version mismatch: expected {expected}, observed {observed_text:?}"
                );
            }
        }
    }
    // A dry run's readiness gate samples Herdr once and never waits for
    // the configured interval (#2893), as the certificate gate above
    // does; the one `panes()` call can still take however long the
    // client takes to refuse. Planning against a live Herdr queries it
    // more, but a down sample is not probed again for the viewers below.
    report["herdr"] = wait_for_herdr(
        client,
        host,
        if options.dry_run {
            Duration::ZERO
        } else {
            Duration::from_secs(config.herdr_wait_seconds)
        },
    );
    // Desired state includes Herdr up (#742): start its unit and wait again.
    if report["herdr"]["ready"] != true {
        if let Some(unit) = config.herdr_unit.as_deref() {
            if !options.dry_run {
                let _ = systemctl(host, "start", unit);
                report["herdr"]["started_unit"] = json!(unit);
                report["herdr"] =
                    wait_for_herdr(client, host, Duration::from_secs(config.herdr_wait_seconds));
                report["herdr"]["started_unit"] = json!(unit);
            }
        }
    }
    let herdr_up = report["herdr"]["ready"] == true;
    let herdr_ready = certificate_ok && herdr_up;
    // Early units (#1975), right after the Herdr wait and any
    // `herdr_unit` start and before every revive, so an owner-facing
    // bridge does not wait for each serial lane. Not gated on
    // `herdr_ready`: late units start when Herdr or the certificate
    // failed, and an early unit keeps that attempt. A manager
    // failure earlier still starts nothing here, as does a replay.
    report["early_units"] = json!(start_units(host, &config.early_units, options.dry_run));
    write_progress(&report);
    // The custody sets this report will name, collected as each lane
    // finishes and spent only once a complete final report is on
    // disk (#3437 review).
    // The per-lane progress writes don't count as durable for this,
    // since they discard their errors, and a lane revived early used
    // to lose its whole report to a kill during any later lane.
    let mut reported_custody: Vec<ReportedOrphanCustody> = Vec::new();
    let mut coordinator_ok = config.coordinator.is_none();
    // The certificate gates every lane, since every harness needs it;
    // Herdr gates only the lanes that live in it (#3328). A headless
    // wrapper needs no pane, so a down Herdr brings the headless lanes
    // back and leaves the pane lanes unrowed, exactly as a down Herdr
    // always left every lane. The boot still doesn't complete —
    // `complete` and the notices keep `herdr_ready` — so the bounded
    // retry runs again, carries the headless rows forward as resumed
    // after re-proving them alive, and briefs them then.
    if certificate_ok {
        if let Some(name) = config
            .coordinator
            .as_deref()
            .filter(|name| herdr_up || record_is_headless(registry, name))
        {
            // A coordinator a killed attempt revived gets its row
            // back on the agents' terms (#3437 review), proof first
            // and bind check after. The order matters, but it isn't
            // an exemption: the proof lets a refusal name the row's
            // custody beside the slot, and then the check itself
            // still decides whether the lane counts as back.
            let resumed = names
                .iter()
                .any(|known| known == name)
                .then(|| resumed_lane(&manager, name, &prior_revived, &display_rows, options))
                .flatten();
            // #1130 D3: a slotted coordinator gets the same bind check and
            // slot-owner transfer as every other lane, resumed or not.
            let bind = slot_bind_check(host, &boxed, name, &image_checks, options.dry_run);
            let (mut row, custody) = if !names.iter().any(|known| known == name) {
                // No revive judges this row either (#3437 review), and
                // it replaces any row the killed attempt left, so it
                // names that row's ids beside whatever a journal
                // still holds. A record nothing can load contributes
                // nothing more than that, deliberately.
                let mut row = json!({"name": name, "action": "refused", "reason": "the coordinator is not registered"});
                name_prior_and_standing_custody(&manager, name, &mut row, &display_rows);
                (row, None)
            } else if let Some(Err(reason)) = &bind {
                // The refusal drops the resumed sidecar with the
                // row, so the carry stands for the attempt that can
                // finish the lane (#3437 review).
                (
                    slot_bind_refusal(
                        &manager,
                        name,
                        reason,
                        resumed.as_ref().map(|(row, _)| row),
                        display_rows.get(name),
                    ),
                    None,
                )
            } else if let Some(resumed) = resumed {
                resumed
            } else {
                recover_agent(
                    &manager,
                    client,
                    config,
                    &names,
                    name,
                    options,
                    display_rows.get(name),
                )
            };
            reported_custody.extend(custody);
            if let Some(Ok(verified)) = &bind {
                row["slot_bind"] = verified.clone();
            }
            // Progress before the slow slot work, for a lane that's
            // back (#3437 review): the transfer runs up to three
            // 120-second attempts, and a kill in there used to leave
            // a live lane, a carry under the published token and no
            // row at all, so the retry saw a live skip and the
            // transfer never reran. The decided row on disk is what
            // makes the retry resume the lane and ask again. Only a
            // revived row goes early — publishing a refusal before
            // its hold release would drop the prior row the seeding
            // still holds. Progress stays best-effort, so a write
            // that fails here still leaves a kill in the transfer
            // with a live skip on the retry, custody named but the
            // transfer not reran; refusing the transfer instead
            // would strand every lane whose report directory hiccuped
            // once, and the final write at the same path is what
            // judges a directory that really won't take a report.
            if lane_revived(&row) {
                report["coordinator"] = row.clone();
                write_progress(&report);
            }
            // A resumed lane meets the transfer again too, rather
            // than keeping whatever the killed attempt recorded:
            // `transfer-owner` treats the identity that already
            // owns the slot as already owned, so asking again
            // changes nothing when nothing moved, and it puts the
            // slot right when ownership drifted between attempts.
            record_slot_owner(
                &mut row,
                &manager,
                host,
                &boxed,
                &boot_id,
                options.startup_timeout,
            );
            if !options.dry_run {
                release_reboot_hold(&mut row, &manager, host, &boxed);
            }
            // A resumed coordinator is back however it came back. A
            // fresh start keeps its own attempt incomplete, as it
            // always has, and the retry that re-proves it alive —
            // which used to see a live skip here — has to be able to
            // complete, or the row it just regained would keep every
            // later attempt incomplete too.
            coordinator_ok = row["resumed"] == true
                || matches!(
                    row["action"].as_str(),
                    Some("revived" | "promoted" | "skipped" | "revive" | "promote" | "revive-debt")
                );
            report["coordinator"] = row;
            // On disk with its transfer outcome before the other
            // registries are asked, for the same reason: registering
            // elsewhere can hang or die, and the retry shouldn't
            // have to redo a transfer this run already finished.
            write_progress(&report);
            if coordinator_ok {
                let live = manager.status(name).unwrap_or(Value::Null);
                // Another registry's record points at a live pane, so a
                // headless coordinator has nothing to register
                // elsewhere (#3328): registering its absent pane would
                // retire and re-adopt the other record around nothing.
                if live["pane_id"].is_string() {
                    report["also_registered"] = json!(config
                        .also_registered
                        .iter()
                        .map(|other| register_elsewhere(client, other, &live, options.dry_run))
                        .collect::<Vec<_>>());
                }
            }
            write_progress(&report);
        }
        let mut agents = Vec::new();
        // Managers come back before the agents they manage, at every depth of the control
        // tree, so a lieutenant is live before its workers' notices are routed to it.
        let ordered = match manager.control_view() {
            Ok((nodes, _, tree_registry)) => crate::subagents::tree_order(
                &nodes,
                &tree_registry,
                config.coordinator.as_deref(),
                &names,
            ),
            Err(_) => names.clone(),
        };
        for name in ordered
            .iter()
            .filter(|name| config.coordinator.as_deref() != Some(name.as_str()))
        {
            // A down Herdr leaves its own lanes unrowed, as it always
            // has; only the lanes that don't live in it run (#3328).
            if !herdr_up && !record_is_headless(registry, name) {
                continue;
            }
            // The rows this loop decides before any revive name the
            // lane's custody themselves (#3437 review): a refused or
            // excluded agent doesn't block `complete`, so each of
            // these lands in a complete, replayed report, and the
            // row replaces the killed attempt's by name. The prior
            // ids go in beside the standing reading, which is also
            // all an undecidable record can offer — a pending
            // journal answers for it, and parsing a token out of a
            // record nothing else trusts wouldn't be honest.
            if config.exclude.contains(name) {
                let mut row = json!({"name": name, "action": "excluded", "reason": "listed in restore.json exclude"});
                name_prior_and_standing_custody(&manager, name, &mut row, &display_rows);
                agents.push(row);
                report["agents"] = json!(agents.clone());
                write_progress(&report);
                continue;
            }
            if let Some(desired) = config.agents.as_ref() {
                if !desired.iter().any(|wanted| wanted == name) {
                    let mut row = json!({"name": name, "action": "excluded", "reason": "not listed in restore.json agents (desired state)"});
                    name_prior_and_standing_custody(&manager, name, &mut row, &display_rows);
                    agents.push(row);
                    report["agents"] = json!(agents.clone());
                    write_progress(&report);
                    continue;
                }
            } else {
                // Registry-derived desired state (#1129): only a record that was
                // running at shutdown (or a launch_failed record the promote path
                // can still prove live) is derived. Stopped, archived, and other
                // lifecycles are skipped, never revived; an undecidable record is
                // refused with its evidence, never silently excluded.
                match derived_lifecycle(registry, name) {
                    Err(evidence) => {
                        let mut row = json!({
                            "name": name,
                            "action": "refused",
                            "reason": format!("cannot derive desired state for {name}: {evidence}"),
                        });
                        name_prior_and_standing_custody(&manager, name, &mut row, &display_rows);
                        agents.push(row);
                        report["agents"] = json!(agents.clone());
                        write_progress(&report);
                        continue;
                    }
                    Ok(lifecycle) if lifecycle != "running" && lifecycle != "launch_failed" => {
                        let mut row = json!({
                            "name": name,
                            "action": "skipped",
                            "reason": format!(
                                "lifecycle is {lifecycle}, not running at shutdown; registry-derived restore leaves it down"
                            ),
                        });
                        name_prior_and_standing_custody(&manager, name, &mut row, &display_rows);
                        agents.push(row);
                        report["agents"] = json!(agents.clone());
                        write_progress(&report);
                        continue;
                    }
                    Ok(_) => {}
                }
            }
            // Resume (#1934): a lane the killed attempt already
            // revived this boot, still provably alive, is carried
            // forward, not revived again. The proof runs before the
            // bind check below (#3437 review), as the coordinator's
            // does, so a refusal can name the carried row's custody;
            // it doesn't skip the check, since a bind that
            // disappeared between attempts used to refuse the lane
            // and shouldn't now complete in silence. What the loop
            // decided above this point still wins: an excluded lane,
            // or one no longer running at shutdown, isn't this run's
            // to carry forward.
            let resumed = resumed_lane(&manager, name, &prior_revived, &display_rows, options);
            // #1130 D3: never revive a slot lane into a slot whose bind
            // mount is missing, and never count a resumed one as back
            // in such a slot either; refuse that lane and carry on with
            // the rest. A headless lane keeps the whole order (#3328) —
            // remount, Eden restart, this proof, then the wrapper
            // launch — even though `run-headless` asks the slot manager
            // again itself.
            let bind = slot_bind_check(host, &boxed, name, &image_checks, options.dry_run);
            if let Some(Err(reason)) = &bind {
                // The refusal drops a resumed sidecar with its row,
                // so the carry stands for the attempt that can finish
                // the lane (#3437 review).
                let mut row = slot_bind_refusal(
                    &manager,
                    name,
                    reason,
                    resumed.as_ref().map(|(row, _)| row),
                    display_rows.get(name),
                );
                // A lane that came back on its own has no bind coming,
                // so refusing it here mustn't strand the hold (#3328).
                release_reboot_hold(&mut row, &manager, host, &boxed);
                agents.push(row);
                report["agents"] = json!(agents.clone());
                write_progress(&report);
                continue;
            }
            if let Some((mut row, custody)) = resumed {
                reported_custody.extend(custody);
                if let Some(Ok(verified)) = &bind {
                    row["slot_bind"] = verified.clone();
                }
                // The decided row goes to disk before the transfer,
                // on the coordinator's terms above: a resumed row is
                // back by construction, and it now carries the
                // standing union the killed attempt's row didn't.
                let mut decided = agents.clone();
                decided.push(row.clone());
                report["agents"] = json!(decided);
                write_progress(&report);
                // The transfer runs again, on the coordinator's
                // terms above: already-owned changes nothing, and
                // ownership that drifted between attempts gets put
                // right instead of standing in the killed attempt's
                // row. This run may also have held the slot before it
                // knew the lane was back, and a transfer that refuses
                // still leaves that hold to the release (#3328).
                record_slot_owner(
                    &mut row,
                    &manager,
                    host,
                    &boxed,
                    &boot_id,
                    options.startup_timeout,
                );
                release_reboot_hold(&mut row, &manager, host, &boxed);
                agents.push(row);
                report["agents"] = json!(agents.clone());
                write_progress(&report);
                continue;
            }
            eprintln!("agentctl restore: restoring {name}");
            let (mut row, custody) = recover_agent(
                &manager,
                client,
                config,
                &names,
                name,
                options,
                display_rows.get(name),
            );
            reported_custody.extend(custody);
            if let Some(Ok(verified)) = &bind {
                row["slot_bind"] = verified.clone();
            }
            let launched = matches!(row["action"].as_str(), Some("revived"));
            // As above: a lane that's back is on disk before its
            // slot transfer can hang, so a kill in there resumes it
            // and asks for the transfer again instead of meeting a
            // live skip that transfers nothing.
            if lane_revived(&row) {
                let mut decided = agents.clone();
                decided.push(row.clone());
                report["agents"] = json!(decided);
                write_progress(&report);
            }
            record_slot_owner(
                &mut row,
                &manager,
                host,
                &boxed,
                &boot_id,
                options.startup_timeout,
            );
            if !options.dry_run {
                release_reboot_hold(&mut row, &manager, host, &boxed);
            }
            agents.push(row);
            report["agents"] = json!(agents.clone());
            write_progress(&report);
            if launched && config.startup_delay_seconds > 0 {
                host.sleep(Duration::from_secs(config.startup_delay_seconds));
            }
        }
        report["agents"] = json!(agents);
    }
    // Survival re-check (#1137): a launch is counted started at first
    // detection, but a harness can still die seconds later (an unusable
    // certificate is the boot case). Re-resolve every lane this run
    // launched before the boot is called restored; one whose runtime is
    // already gone is died-after-launch and keeps the boot incomplete, so
    // the bounded unit retry attempts it again instead of a later run
    // reading already-restored.
    let mut launched_survived = true;
    if !options.dry_run && certificate_ok {
        fn launched(row: &Value) -> bool {
            matches!(
                row["action"].as_str(),
                Some("revived" | "promoted" | "revived-fresh")
            )
        }
        let mut recheck = |row: &mut Value| {
            if !launched(row) {
                return;
            }
            let Some(name) = row["name"].as_str().map(str::to_owned) else {
                return;
            };
            // Each lane is asked about the runtime it has (#3328): a
            // headless record has no pane, so `pane_info` failed for
            // every one of them and a wrapper that came back perfectly
            // read as died-after-launch, keeping the boot incomplete
            // for a lane that was running. The wrapper's socket is the
            // proof, backoff included — a harness that died into a
            // restart the wrapper already scheduled hasn't taken the
            // lane with it.
            let gone = match manager.check_headless_wrapper(&name) {
                Some(Ok(_)) => None,
                Some(Err(reason)) => Some(reason),
                None => manager
                    .pane_info(&name)
                    .err()
                    .map(|error| error.to_string()),
            };
            if let Some(error) = gone {
                row["action"] = json!("died-after-launch");
                row["reason"] = json!(format!("launched but its runtime did not survive: {error}"));
                launched_survived = false;
            }
        };
        if report["coordinator"].is_object() {
            recheck(&mut report["coordinator"]);
            if report["coordinator"]["action"] == "died-after-launch" {
                coordinator_ok = false;
            }
        }
        if let Some(rows) = report["agents"].as_array_mut() {
            for row in rows.iter_mut() {
                recheck(row);
            }
        }
    }
    // Per-lane disposition in the owner's words, plus tab hygiene on the
    // Herdr auto-restored shells (item 5 restore-in-place): a lane that came
    // back in its recorded pane is resumed-in-place, one left alone is
    // parked, one that could not come back failed. An orphan bare shell
    // whose tab names a parked lane is labelled "parked: NAME"; one that
    // duplicates a revived lane's tab is closed. Registered panes and
    // running programs are never touched.
    if !options.dry_run {
        // The coordinator's disposition is read beside the lanes'
        // (#2882): its duplicate closes under the same rules.
        let disposition_of_row = |row: &Value| match row["action"].as_str().unwrap_or_default() {
            "revived" | "promoted" => "resumed-in-place",
            "revived-fresh" => "resumed-fresh",
            "excluded" | "skipped" => "parked",
            _ => "failed",
        };
        if report["coordinator"].is_object() {
            let disposition = disposition_of_row(&report["coordinator"]);
            report["coordinator"]["disposition"] = json!(disposition);
        }
        if let Some(rows) = report["agents"].as_array_mut() {
            for row in rows.iter_mut() {
                let disposition = disposition_of_row(row);
                row["disposition"] = json!(disposition);
            }
        }
        let tidy_skip = |reason: &str| json!({"action": "skipped", "reason": reason});
        let mut tidy = Vec::new();
        // The tidy is tab hygiene on the auto-restored shells (#2807 M3): it
        // follows the tab_hygiene duty, acts only in the registry's own
        // workspace, reads every record or nothing, classifies dead
        // panes and dead tabs with the sweep's rules (#2882), and
        // re-checks each close from fresh reads.
        let own = if config.duties.tab_hygiene {
            prove_own_workspace(client, &manager, registry, config, &names)
        } else {
            Err("tab_hygiene duty off".to_owned())
        };
        match own {
            Err(reason) => tidy.push(tidy_skip(&reason)),
            Ok((own, records, panes)) => {
                let protected_names = protected_coordinators(&manager, config);
                let claimed: std::collections::BTreeSet<String> = records
                    .iter()
                    .filter_map(|(_, status)| status["pane_id"].as_str().map(str::to_owned))
                    .collect();
                // A tab a record names as its tab or headless viewer is
                // claimed (#2214, #2807 S18): the tidy never parks or
                // closes in it, so a duplicate sharing a resumed lane's
                // own tab is kept too.
                let mut claimed_tabs: std::collections::BTreeSet<String> = records
                    .iter()
                    .flat_map(|(_, status)| {
                        [status["viewer_tab_id"].as_str(), status["tab_id"].as_str()]
                    })
                    .flatten()
                    .map(str::to_owned)
                    .collect();
                // #2733: and the tab Herdr places a record's live pane
                // in when the listing missed it and its seat tab is
                // stale, so parked labelling never renames that tab.
                for (_, status) in &records {
                    if let Some(pane) = status["pane_id"]
                        .as_str()
                        .filter(|pane| !panes.iter().any(|found| found.pane_id == *pane))
                    {
                        if let crate::tabs::PaneFate::Live { tab_id: Some(tab) } =
                            pane_fate(client, pane)
                        {
                            claimed_tabs.insert(tab);
                        }
                    }
                }
                let cwd_of = |name: &str| {
                    records
                        .iter()
                        .find(|(record, _)| record == name)
                        .and_then(|(_, s)| s["cwd"].as_str().map(str::to_owned))
                };
                let pane_of = |name: &str| {
                    records
                        .iter()
                        .find(|(record, _)| record == name)
                        .and_then(|(_, s)| s["pane_id"].as_str().map(str::to_owned))
                };
                let disposition_of = |name: &str| {
                    std::iter::once(&report["coordinator"])
                        .chain(report["agents"].as_array().into_iter().flatten())
                        .find(|row| row["name"].as_str() == Some(name))
                        .and_then(|row| row["disposition"].as_str().map(str::to_owned))
                };
                // One tidy action: park-label a pane, or close a
                // duplicate idle shell, a dead pane, or a dead tab
                // (#2882), each re-checked from fresh reads below.
                enum TidyAction {
                    Park(crate::client::Pane, String, String),
                    ClosePane {
                        pane: crate::client::Pane,
                        cwd: String,
                        terminal: Option<String>,
                        lane: String,
                        dead: bool,
                    },
                    CloseTab {
                        tab: String,
                        lane: String,
                    },
                }
                let mut actions: Vec<TidyAction> = Vec::new();
                // Parked labelling keeps its existing rule: an idle
                // shell naming a parked lane in its exact directory.
                for pane in &panes {
                    if claimed.contains(&pane.pane_id) || claimed_tabs.contains(&pane.tab_id) {
                        continue;
                    }
                    if !client.pane_is_idle_shell(&pane.pane_id).unwrap_or(false) {
                        continue;
                    }
                    let Ok(info) = client.pane_info(&pane.pane_id) else {
                        continue;
                    };
                    // The label is read from the tab the listing named,
                    // and only when `pane get` agrees (#2807 S2).
                    if info.tab_id.as_deref() != Some(pane.tab_id.as_str()) {
                        continue;
                    }
                    let label = client.tab_label(&pane.tab_id).unwrap_or_default();
                    if label.starts_with("parked:") {
                        continue;
                    }
                    let parked_lane = names.iter().find(|name| {
                        label == **name
                            && cwd_of(name).as_deref() == Some(info.cwd.as_str())
                            && disposition_of(name).as_deref() == Some("parked")
                    });
                    if let Some(name) = parked_lane {
                        actions.push(TidyAction::Park(pane.clone(), info.cwd, name.clone()));
                    }
                }
                // Duplicates, dead panes and dead tabs of resumed
                // lanes (the coordinator included) classify with
                // the sweep's rules (#2882). A listing or reload
                // failure skips the classification with the reason
                // reported, never silently.
                match client.tab_labels(&own) {
                    Err(error) => tidy.push(tidy_skip(&format!("tab listing unreadable: {error}"))),
                    Ok(labels) => match reload_seats(client, &manager, registry, Some(&panes)) {
                        Err(reason) => tidy.push(tidy_skip(&reason)),
                        Ok((seats, viewers)) => {
                            let viewer_tabs: Vec<String> =
                                viewers.iter().map(|(_, tab)| tab.clone()).collect();
                            for name in &names {
                                if !matches!(
                                    disposition_of(name).as_deref(),
                                    Some("resumed-in-place" | "resumed-fresh")
                                ) || !pane_of(name).is_some_and(|pane| claimed.contains(&pane))
                                {
                                    continue;
                                }
                                let Some((_, record)) =
                                    records.iter().find(|(record, _)| record == name)
                                else {
                                    continue;
                                };
                                let mut tab_order: Vec<String> = Vec::new();
                                for pane in &panes {
                                    if labels.get(&pane.tab_id).map(String::as_str)
                                        == Some(name.as_str())
                                        && !tab_order.contains(&pane.tab_id)
                                    {
                                        tab_order.push(pane.tab_id.clone());
                                    }
                                }
                                for tab in labels.keys() {
                                    if labels.get(tab).map(String::as_str) == Some(name.as_str())
                                        && !tab_order.contains(tab)
                                    {
                                        tab_order.push(tab.clone());
                                    }
                                }
                                for tab in tab_order {
                                    if labels
                                        .get(&tab)
                                        .is_some_and(|label| label.starts_with("parked:"))
                                    {
                                        continue;
                                    }
                                    let occupants: Vec<&crate::client::Pane> =
                                        panes.iter().filter(|pane| pane.tab_id == tab).collect();
                                    // A tab holding a claimed seat is
                                    // never closed in.
                                    if occupants.iter().any(|pane| claimed.contains(&pane.pane_id))
                                    {
                                        continue;
                                    }
                                    let mut pane_facts = Vec::new();
                                    for occupant in &occupants {
                                        let info = client.pane_info(&occupant.pane_id).ok();
                                        let claimed_by_other = seats.iter().any(|seat| {
                                            seat.agent != *name
                                                && (seat.pane_id.as_deref()
                                                    == Some(occupant.pane_id.as_str())
                                                    || seat.tab_id.as_deref() == Some(tab.as_str())
                                                    || seat.live_tab() == Some(tab.as_str()))
                                        }) || viewers
                                            .iter()
                                            .any(|(owner, viewer)| owner != name && viewer == &tab);
                                        let agent_reported =
                                            info.as_ref().is_some_and(|info| info.agent.is_some());
                                        let probe =
                                            info.is_some() && !claimed_by_other && !agent_reported;
                                        let (idle_shell, composer_text, composer_readable) =
                                            if probe {
                                                let idle = client
                                                    .pane_is_idle_shell(&occupant.pane_id)
                                                    .map_err(|error| error.to_string());
                                                let (text, readable) = match client
                                                    .read_screen_with_runtime(
                                                        &occupant.pane_id,
                                                        &crate::agent::SystemRuntime::default(),
                                                    ) {
                                                    Ok(screen) => (
                                                        crate::tabs::composer_holds_text(&screen),
                                                        true,
                                                    ),
                                                    Err(_) => (false, false),
                                                };
                                                (idle, text, readable)
                                            } else {
                                                (Err("not probed".to_owned()), false, false)
                                            };
                                        pane_facts.push(crate::tabs::DeadNamedPaneFacts {
                                            pane_id: occupant.pane_id.clone(),
                                            terminal_id: info
                                                .as_ref()
                                                .and_then(|info| info.terminal_id.clone()),
                                            cwd: info
                                                .as_ref()
                                                .map(|info| info.cwd.clone())
                                                .unwrap_or_default(),
                                            agent_reported,
                                            idle_shell,
                                            process_missing: client
                                                .pane_process_missing(&occupant.pane_id)
                                                .unwrap_or(false),
                                            composer_text,
                                            composer_readable,
                                        });
                                    }
                                    let tab_report = occupants.is_empty().then(|| {
                                        client.tab_info(&tab).map_err(|error| error.to_string())
                                    });
                                    let facts = crate::tabs::DeadNamedTabFacts {
                                        tab_id: tab.clone(),
                                        panes: pane_facts,
                                        is_recorded_tab: record["tab_id"].as_str()
                                            == Some(tab.as_str()),
                                        is_viewer_tab: record["viewer_tab_id"].as_str()
                                            == Some(tab.as_str()),
                                        listed: true,
                                        tab_report,
                                        seats: seats.clone(),
                                        viewer_tabs: viewer_tabs.clone(),
                                        restoring: name.clone(),
                                        record_cwd: cwd_of(name).unwrap_or_default(),
                                    };
                                    let class = crate::tabs::classify_dead_named_tab(&facts, &own);
                                    // #2733: same carve-out as the pre-launch
                                    // sweep — a protected coordinator's
                                    // recorded tab closes only proven dead.
                                    let protected_tab = protected_coordinator_tab(
                                        &protected_names,
                                        &seats,
                                        &viewers,
                                        &facts,
                                    );
                                    if let Some(reason) =
                                        crate::tabs::protected_restore_close_refusal(
                                            protected_tab,
                                            &class,
                                        )
                                    {
                                        if matches!(class, crate::tabs::DeadNamedClass::Reusable) {
                                            tidy.push(json!({
                                                "tab_id": tab, "action": "kept",
                                                "reason": reason,
                                            }));
                                        }
                                        continue;
                                    }
                                    match class {
                                        crate::tabs::DeadNamedClass::Reusable
                                        | crate::tabs::DeadNamedClass::DeadPane => {
                                            let fact = &facts.panes[0];
                                            let pane = occupants[0].clone();
                                            actions.push(TidyAction::ClosePane {
                                                pane,
                                                cwd: fact.cwd.clone(),
                                                terminal: fact.terminal_id.clone(),
                                                lane: name.clone(),
                                                dead: class
                                                    == crate::tabs::DeadNamedClass::DeadPane,
                                            });
                                        }
                                        crate::tabs::DeadNamedClass::DeadTab => {
                                            actions.push(TidyAction::CloseTab {
                                                tab,
                                                lane: name.clone(),
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    },
                }
                let snapshotting = client.snapshots_reads();
                for action in actions {
                    let (pane, cwd, terminal, lane, close, dead) = match action {
                        TidyAction::Park(pane, cwd, lane) => (pane, cwd, None, lane, false, false),
                        TidyAction::ClosePane {
                            pane,
                            cwd,
                            terminal,
                            lane,
                            dead,
                        } => (pane, cwd, terminal, lane, true, dead),
                        TidyAction::CloseTab { tab, lane } => {
                            tidy_before_act(&tab);
                            if !config.close_bare_shells || snapshotting {
                                tidy.push(json!({
                                    "tab_id": tab, "action": "kept",
                                    "reason": (if snapshotting {
                                        "the client snapshots reads"
                                    } else {
                                        "close_bare_shells is off"
                                    }),
                                }));
                                continue;
                            }
                            // The tab report is read last (#2807).
                            let scoped_fresh = client.panes_in_workspace(&own);
                            let listed = client
                                .tab_labels(&own)
                                .map(|labels| labels.keys().cloned().collect())
                                .map_err(|error| error.to_string());
                            let seats_fresh = reload_seats(
                                client,
                                &manager,
                                registry,
                                scoped_fresh.as_deref().ok(),
                            )
                            .map(|(seats, viewers)| {
                                (
                                    seats,
                                    viewers.into_iter().map(|(_, viewer)| viewer).collect(),
                                )
                            });
                            let report_read =
                                client.tab_info(&tab).map_err(|error| error.to_string());
                            let fresh = crate::tabs::FreshTab {
                                seats: seats_fresh,
                                scoped_panes: scoped_fresh.map_err(|error| error.to_string()),
                                listed,
                                report: report_read,
                            };
                            match crate::tabs::recheck_close_dead_named_tab(
                                &tab, &own, &lane, &fresh,
                            ) {
                                Err(reason) => tidy.push(json!({
                                    "tab_id": tab, "action": "kept", "reason": reason,
                                })),
                                Ok(()) => match client.close_tab(&tab) {
                                    Ok(()) => tidy.push(json!({
                                        "tab_id": tab,
                                        "action": "closed-duplicate", "lane": lane,
                                        "proof": crate::tabs::DeadNamedClass::DeadTab.reason(),
                                    })),
                                    Err(error) => tidy.push(json!({
                                        "tab_id": tab, "action": "kept",
                                        "reason": format!("close failed: {error}"),
                                    })),
                                },
                            }
                            continue;
                        }
                    };
                    tidy_before_act(&pane.pane_id);
                    let tab = pane.tab_id.clone();
                    // Re-check from fresh reads, the volatile ones last
                    // (#2807 §5.E): records, `pane get`, idle shell, screen.
                    let claimed_now =
                        reload_seats(client, &manager, registry, None).map(|(seats, viewers)| {
                            seats.iter().any(|seat| {
                                seat.pane_id.as_deref() == Some(pane.pane_id.as_str())
                                    || seat.tab_id.as_deref() == Some(tab.as_str())
                                    || seat.places_live_pane_in(&tab, Some(pane.pane_id.as_str()))
                            }) || viewers.iter().any(|(_, viewer)| *viewer == tab)
                        });
                    if !close {
                        let refused = match claimed_now {
                            Ok(false) => None,
                            Ok(true) => Some("a record now names the pane or its tab".to_owned()),
                            Err(error) => Some(format!("registry reload failed: {error}")),
                        };
                        // Re-read the pane's tab just before renaming
                        // (#2807 S2).
                        let refused = refused.or_else(|| {
                            (!client
                                .pane_info(&pane.pane_id)
                                .is_ok_and(|info| info.tab_id.as_deref() == Some(tab.as_str())))
                            .then(|| "the pane left its tab".to_owned())
                        });
                        if let Some(reason) = refused {
                            tidy.push(json!({
                                "pane_id": pane.pane_id, "tab_id": tab,
                                "action": "kept", "reason": reason,
                            }));
                        } else if client.rename_tab(&tab, &format!("parked: {lane}")).is_ok() {
                            tidy.push(json!({
                                "pane_id": pane.pane_id, "tab_id": tab, "cwd": cwd,
                                "action": "labelled-parked", "lane": lane,
                            }));
                        }
                        continue;
                    }
                    if !config.close_bare_shells || snapshotting {
                        tidy.push(json!({
                            "pane_id": pane.pane_id, "tab_id": tab, "action": "kept",
                            "reason": (if snapshotting {
                                "the client snapshots reads"
                            } else {
                                "close_bare_shells is off"
                            }),
                        }));
                        continue;
                    }
                    let planned = crate::tabs::PaneFacts {
                        pane_id: pane.pane_id.clone(),
                        tab_id: tab.clone(),
                        workspace_id: own.clone(),
                        label: None,
                        idle_shell: (!dead).then_some(true),
                        composer_text: false,
                        foreground: String::new(),
                        cwd: cwd.clone(),
                        terminal_id: terminal.clone(),
                    };
                    let recheck = if dead {
                        let scoped_sole = client
                            .panes_in_workspace(&own)
                            .map(|panes| {
                                let in_tab: Vec<&crate::client::Pane> =
                                    panes.iter().filter(|found| found.tab_id == tab).collect();
                                in_tab.len() == 1 && in_tab[0].pane_id == pane.pane_id
                            })
                            .map_err(|error| error.to_string());
                        let (composer_text, composer_readable) = match client
                            .read_screen_with_runtime(
                                &pane.pane_id,
                                &crate::agent::SystemRuntime::default(),
                            ) {
                            Ok(screen) => (crate::tabs::composer_holds_text(&screen), true),
                            Err(_) => (false, false),
                        };
                        let fresh = crate::tabs::FreshDeadPane {
                            claimed: claimed_now,
                            scoped_sole_pane: scoped_sole,
                            located: client
                                .pane_info(&pane.pane_id)
                                .map(|info| {
                                    (
                                        info.workspace_id.clone(),
                                        info.tab_id.clone(),
                                        info.terminal_id.clone(),
                                        info.agent.is_some(),
                                    )
                                })
                                .map_err(|error| error.to_string()),
                            process_missing: client
                                .pane_process_missing(&pane.pane_id)
                                .map_err(|error| error.to_string()),
                            composer_text,
                            composer_readable,
                        };
                        crate::tabs::recheck_close_dead_pane(&planned, &own, &fresh)
                    } else {
                        let info = client.pane_info(&pane.pane_id);
                        let scoped_sole = client
                            .panes_in_workspace(&own)
                            .map(|panes| {
                                let in_tab: Vec<&crate::client::Pane> =
                                    panes.iter().filter(|found| found.tab_id == tab).collect();
                                in_tab.len() == 1 && in_tab[0].pane_id == pane.pane_id
                            })
                            .map_err(|error| error.to_string());
                        let fresh = crate::tabs::FreshPane {
                            claimed: claimed_now,
                            located: info
                                .as_ref()
                                .map(|info| {
                                    (
                                        info.workspace_id.clone(),
                                        info.tab_id.clone(),
                                        info.terminal_id.clone(),
                                    )
                                })
                                .map_err(|error| error.to_string()),
                            idle_shell: client
                                .pane_is_idle_shell(&pane.pane_id)
                                .map_err(|error| error.to_string()),
                            composer_text: client
                                .read_screen_with_runtime(
                                    &pane.pane_id,
                                    &crate::agent::SystemRuntime::default(),
                                )
                                .map(|screen| crate::tabs::composer_holds_text(&screen))
                                .map_err(|error| error.to_string()),
                        };
                        crate::tabs::recheck_close_idle_duplicate_pane(
                            &planned,
                            &own,
                            &fresh,
                            &scoped_sole,
                        )
                        .map_err(|refusal| refusal.reason)
                    };
                    if let Err(reason) = recheck {
                        tidy.push(json!({
                            "pane_id": pane.pane_id, "tab_id": tab,
                            "action": "kept", "reason": reason,
                        }));
                        continue;
                    }
                    match client.close_pane(&pane.pane_id) {
                        Ok(()) => {
                            let mut row = json!({
                                "pane_id": pane.pane_id, "tab_id": tab, "cwd": cwd,
                                "action": "closed-duplicate", "lane": lane,
                            });
                            if dead {
                                row["proof"] =
                                    json!(crate::tabs::DeadNamedClass::DeadPane.reason());
                            }
                            tidy.push(row);
                        }
                        Err(error) => tidy.push(json!({
                            "pane_id": pane.pane_id, "tab_id": tab,
                            "action": "kept",
                            "reason": format!("close failed: {error}"),
                        })),
                    }
                }
            }
        }
        report["tidy"] = json!(tidy);
    }
    report["units"] = json!(start_units(host, &config.units, options.dry_run));
    // One tab-hygiene run at the end of restore (#1971): canonical order
    // and bare-shell cultivation must not wait for a watch daemon that
    // may not be running. It shares the standalone grace clocks with
    // `agentctl tabs --apply`, so this pass starts the clocks a later
    // timer pass continues; a failure is recorded, never a restore
    // failure.
    report["tab_hygiene"] = if options.dry_run {
        json!({"action": "skipped", "reason": "dry run",
               "unprocessed_workspaces": [unprocessed_workspace(None, "tab_hygiene", "dry run")]})
    } else if !config.duties.tab_hygiene {
        json!({"action": "skipped", "reason": "tab_hygiene duty off",
               "unprocessed_workspaces": [unprocessed_workspace(
                   None, "tab_hygiene", "tab_hygiene duty off")]})
    } else {
        // Guarded socket (#1971 nit): only the Herdr serving this
        // restore's binary may have its tabs moved.
        let socket = crate::tab_order::socket_for(&options.herdr_bin);
        match tabs_apply(client, registry, config, host, socket.as_deref()) {
            Ok(applied) => applied,
            Err(error) => json!({"applied": false, "detail": error.to_string(),
                "unprocessed_workspaces": [unprocessed_workspace(
                    None, "tab_hygiene", error.to_string())]}),
        }
    };
    // The summaries of the rows this run decided. The briefs and
    // the notice below render them, and those prompts belong to
    // the lanes this run proved, so an incomplete report seeds its
    // unreached prior rows only after they've gone out and then
    // summarizes the written document again (#3437 review).
    let refused = summarize_lane_rows(&mut report);
    // #2214: prove every headless agent's recorded viewer tab, and
    // recreate a dead one through the #1973 ensure path. Report-only:
    // viewers change neither completion nor the exit class.
    // #2893: a dry run whose readiness sample found Herdr down reports
    // the viewers unproven from the census, never proof or a
    // stale-wrapper probe per viewer against that down Herdr. The
    // sample itself, not `herdr_ready`: a certificate down beside a
    // live Herdr keeps the ordinary proof, as a real run does.
    let unproven_herdr = (options.dry_run && report["herdr"]["ready"] != true).then(|| {
        report["herdr"]["detail"]
            .as_str()
            .unwrap_or("Herdr is not ready")
            .to_owned()
    });
    report["headless_viewers"] = json!(headless_viewer_rows(
        &manager,
        registry,
        host,
        config,
        &names,
        options.dry_run,
        unproven_herdr.as_deref(),
    ));
    report["in_progress"] = json!(false);
    report["complete"] =
        json!(herdr_ready && coordinator_ok && launched_survived && !options.dry_run);
    // A dry run never completes; this follows the certificate and Herdr it
    // sampled, so a Herdr down now reads false even though a real run might
    // start its unit and succeed (#2893).
    report["would_complete"] =
        json!(herdr_ready && coordinator_ok && launched_survived && refused == 0);
    report["notice"] = Value::Null;
    // Stamped before the briefs render it (#1131 gives each brief a finished_at).
    report["finished_at"] = json!(host.now());
    // The standard per-lane resume brief (#1131), queued before the
    // coordinator's notice so the notice can name the unbriefed lanes.
    report["resume_briefs"] = if !options.dry_run && herdr_ready {
        crate::restore_notice::resume_briefs(client, registry, config, &report, &epoch)
    } else {
        Value::Null
    };
    let summary = config
        .coordinator
        .as_deref()
        .map(|_| notice_text(&report, host.boot_time(), &path));
    if !options.dry_run && herdr_ready && coordinator_ok {
        if let (Some(name), Some(text)) = (config.coordinator.as_deref(), summary.clone()) {
            let message_id = epoch.notice_message_id(None);
            let options = DrainOptions {
                ready_timeout: Duration::from_secs(60),
                deliver_while_working: true,
                ..DrainOptions::of_kind(SendKind::Restore)
            };
            report["notice"] = match manager.send_identified(
                name,
                &text,
                options,
                Some(&message_id),
                // #1372/#3039: a later epoch's notice replaces an undelivered earlier one.
                Some("restore-notice"),
            ) {
                Ok(result) => {
                    json!({"message_id": message_id, "outcome": json!(result)["outcome"]})
                }
                Err(error) => {
                    json!({"message_id": message_id, "outcome": "not-queued", "detail": error.to_string()})
                }
            };
        }
    }
    // The "I'm back" summary to every bridge registry and each revived agent's
    // catch-up prompt, queued without blocking (#746 restore-im-back).
    // These are ordinary prompts, as the fresh warning is: a fresh
    // lane's barrier puts them after its teaching, but they may sit
    // behind the queue the revive carried, and no order here claims
    // otherwise.
    report["im_back"] = if !options.dry_run && herdr_ready && coordinator_ok {
        json!(crate::restore_notice::after_restore(
            client,
            registry,
            config,
            &report,
            summary.as_deref(),
            &epoch,
        ))
    } else {
        Value::Null
    };
    // #2218: a dry run names this boot's shared-directory report once when
    // it provably belongs to another registry, so its being ignored for
    // this registry is visible instead of silent. A real restore simply
    // ignores it (see boot_report_state).
    if options.dry_run {
        if let Some(foreign) = foreign_shared_report(registry, config, &boot_id) {
            report["foreign_legacy_report"] = json!(foreign.display().to_string());
        }
    }
    if !options.dry_run {
        // An incomplete report keeps the prior rows for the lanes
        // its gates never reached, and their display custody beside
        // them (#3437 review), as its progress
        // writes did, so the retry still has the evidence it resumes
        // from. A complete one's rows are exactly what this run proved.
        // Seeding comes after the briefs, the notice and the
        // catch-ups on purpose, because a lane this run never
        // reached is owed no prompt, and the summaries then run
        // again over the seeded document: its counts and
        // `fresh_starts` warnings have to mention every row the
        // caller and the disk receive, while `resume_briefs`,
        // `notice` and `im_back` stay this run's own record of what
        // it sent. Neither completion nor the exit class can move
        // here, since an incomplete report already exits 75
        // whatever its refusal count says. Current lanes only: a
        // removed lane's custody already stands in
        // `removed_lane_custody`, and seeding its row as well would
        // put its refusals and fresh starts back in the summaries.
        if report["complete"] != true {
            report = report_with_prior_custody(
                &report,
                &prior_rows,
                &display_rows,
                config.coordinator.as_deref(),
                Some(&current_lanes),
            );
            summarize_lane_rows(&mut report);
        }
        write_report(&path, &report)?;
        // Only now, only on a real run, and only against a complete
        // report (#3437 review). The report is durable, so a kill
        // between the write and the consumption costs a double
        // report at worst; consuming first would have let a failed
        // write lose every set outright. An incomplete report isn't
        // the report its retry leaves behind, though: the retry
        // doesn't resume a `died-after-launch` row, so it revives
        // that lane clean and overwrites the document that named its
        // prompts, and a lane that dies between a clean recheck and
        // the retry has the same shape. Spending the carry here
        // would therefore lose the set to the very retry the
        // incomplete report exists to invite, while a retry that
        // never comes merely leaves it standing. This also settles
        // the batches around restore, since each registry's report
        // is on disk before its carries go. The restore lock still
        // stands, which keeps the order the revives already took
        // their lifecycle locks in.
        if report["complete"] == true {
            manager.consume_orphan_custody_reports(&reported_custody);
        }
    }
    drop(lock);
    Ok(report)
}

/// How `agentctl watch` was asked to run.
#[derive(Clone, Debug)]
pub struct WatchOptions {
    /// Seconds between two passes.
    pub interval: Duration,
    /// Run one pass, print it, and exit.
    pub once: bool,
    /// Report only: start, restart, reset, and remount nothing.
    pub check_only: bool,
    /// The registry-wide slot manager, when the project configures
    /// one. A fallback only, as restore's is: the watch's slot-image
    /// duty reaches each lane's pin first.
    pub wrkslots: Option<PathBuf>,
    /// Where `health.json` is written (default `$XDG_STATE_HOME/agentctl/watch`).
    pub state_dir: Option<PathBuf>,
    /// A queued prompt pending longer than this is a finding, with its age (#804).
    pub queue_stale: Duration,
    /// The agent watcher's state directory, where pacing reminders
    /// go because that watcher owns the digest (#3131); `None` means
    /// its default, so a custom watch-agents `--state-dir` must be
    /// named here too or reminders would strand.
    pub agent_watch_state_dir: Option<PathBuf>,
}

/// Seconds a finding waits before the coordinator is told about it again.
const REALERT_SECONDS: f64 = 3600.0;
/// Seconds after boot before a missing restore report is a finding.
const RESTORE_GRACE_SECONDS: u64 = 900;

/// Pause before the one retry of a `systemctl --user` query that got no usable answer.
///
/// Package updates reload or re-execute the user service manager (on 2026-10-26 Chef did so at
/// 03:02 and 08:48 after updating a package that ships user units), and while it does,
/// `systemctl --user` is refused with "Failed to connect to user scope bus via local transport:
/// Connection refused". The same retry also gives a unit in a transient state time to settle.
const SYSTEMCTL_RETRY_DELAY: Duration = Duration::from_secs(5);

fn finding(
    check: &str,
    subject: &str,
    ok: bool,
    detail: impl Into<String>,
    repair: Value,
) -> Value {
    json!({"check": check, "subject": subject, "ok": ok, "detail": detail.into(), "repair": repair})
}

/// A subject the watch could not check, because systemctl gave no usable answer even after one
/// retry. It is neither healthy nor failing (`ok` is null): it is never repaired, never alerted
/// on, and is reported as a warning about the watch itself.
fn unchecked(check: &str, subject: &str, reason: impl Into<String>, repair: Value) -> Value {
    json!({
        "check": check,
        "subject": subject,
        "ok": Value::Null,
        "warning": "could-not-check",
        "detail": format!("could not check: {}", reason.into()),
        "repair": repair,
    })
}

/// A duty switched off by config/flag (#1145): never healthy, never repaired,
/// never alerted (`ok` null, excluded from the health `ok` roll-up).
fn skipped(duty: &str) -> Value {
    let extra = if duty == "status_requests" {
        "; status_requests is owned by the notifier (watch-agents) in Phase 1 and gates nothing watch itself does yet"
    } else {
        ""
    };
    json!({"check": "duty", "subject": duty, "ok": Value::Null, "skipped": "skipped-by-config",
        "detail": format!("skipped-by-config: duty {duty} is off{extra}"), "repair": Value::Null})
}
fn ensure_skipped(findings: &mut Vec<Value>, duties: &WatchDuties) {
    for duty in DUTY_NAMES {
        if !duties.enabled(duty)
            && !findings
                .iter()
                .any(|r| r["check"] == "duty" && r["subject"] == duty)
        {
            findings.push(skipped(duty));
        }
    }
}

/// A pin as a finding names it (#1422): its path, the unit it pins, and
/// the reason on one line of at most 300 characters, controls shown.
fn pin_words(pin: &Pin, unit: &str) -> String {
    let shown = agent_queue::text::show_controls(&pin.reason);
    let reason: String = shown.text.replace('\n', " ").chars().take(300).collect();
    format!("pin {} for {unit}: {reason}", pin.path.display())
}

fn with_pin(mut row: Value, pin: &Pin) -> Value {
    row["pinned"] = json!(true);
    row["pin_path"] = json!(pin.path.display().to_string());
    row
}

/// Forget one subject's pin notice, unless this pass only checks:
/// check-only mutates no pin state (#1422).
fn forget_pin(
    pin_noted: &mut BTreeMap<String, String>,
    check: &str,
    subject: &str,
    check_only: bool,
) {
    if !check_only {
        pin_noted.remove(&format!("{check}:{subject}"));
    }
}

/// A confirmed problem whose only repair a pin holds (#1422): the facts
/// stay, but the row is `ok`, so neither health nor the coordinator
/// alert treats a deliberate hold as a failure. `pin_notice` marks
/// the first held row of this pin (path plus reason digest, so a
/// shared health file cannot confuse registries and no long reason is
/// stored); later held rows carry the state without the field, and a
/// check-only row records nothing.
fn held_finding(
    check: &str,
    subject: &str,
    detail: &str,
    pinned_unit: &str,
    pin: &Pin,
    pin_noted: &mut BTreeMap<String, String>,
    check_only: bool,
) -> Value {
    let mut row = with_pin(
        finding(
            check,
            subject,
            true,
            format!("{detail}; held by {}", pin_words(pin, pinned_unit)),
            Value::Null,
        ),
        pin,
    );
    if !check_only {
        let key = format!("{check}:{subject}");
        let value = format!(
            "{} sha256:{:x}",
            pin.path.display(),
            Sha256::digest(pin.reason.as_bytes())
        );
        if pin_noted.get(&key) != Some(&value) {
            pin_noted.insert(key, value);
            row["pin_notice"] = json!(true);
        }
    }
    row
}

/// An empty or unreadable pin (#1422): not a pin and not held, but
/// never repair-anyway, as turnover refuses a malformed pin untouched
/// and the team driver refuses an unreadable one. The known fact and
/// the reader error stay in one failing row, and the subject's pin
/// notice is forgotten.
fn invalid_pin_finding(
    check: &str,
    subject: &str,
    detail: String,
    error: &str,
    repair: Value,
    pin_noted: &mut BTreeMap<String, String>,
    check_only: bool,
) -> Value {
    forget_pin(pin_noted, check, subject, check_only);
    finding(check, subject, false, format!("{detail}: {error}"), repair)
}

/// A known fact no repair hangs on, with its pin beside it (#1422): an
/// active unit, or a timer keeping its schedule (whose failed service
/// stays failing). A pin here consumes no notice; seen unpinned or
/// invalid forgets the subject's, and an invalid pin fails even a
/// healthy row, rather than waiting until the unit falls over.
fn pin_fact_finding(
    check: &str,
    subject: &str,
    ok: bool,
    detail: String,
    verdict: std::result::Result<Option<Pin>, String>,
    pin_noted: &mut BTreeMap<String, String>,
    check_only: bool,
) -> Value {
    match verdict {
        Ok(None) => {
            forget_pin(pin_noted, check, subject, check_only);
            finding(check, subject, ok, detail, Value::Null)
        }
        Ok(Some(pin)) => with_pin(
            finding(
                check,
                subject,
                ok,
                format!("{detail}; pinned by {}", pin_words(&pin, subject)),
                Value::Null,
            ),
            &pin,
        ),
        Err(error) => invalid_pin_finding(
            check,
            subject,
            format!("{detail}; invalid pin"),
            &error,
            Value::Null,
            pin_noted,
            check_only,
        ),
    }
}

/// Parse `systemctl show --timestamp=unix` `KEY=VALUE` lines.
fn properties(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// Why a systemctl command gave no usable answer.
fn no_answer(command: &str, outcome: &CommandOutcome) -> String {
    let stderr = outcome.stderr.trim();
    match (outcome.status, stderr.is_empty()) {
        (_, false) => format!("{command}: {stderr}"),
        (Some(status), true) => format!("{command}: exit status {status}"),
        (None, true) => format!("{command}: did not run"),
    }
}

/// `systemctl --user show UNIT -p KEY...`, once.
///
/// `show` exits 0 and prints every requested property, even for a unit that does not exist
/// (`LoadState=not-found`), so a nonzero exit, no exit, or a missing property means systemctl
/// could not reach the service manager or was cut off: the answer says nothing about the unit.
fn show_once(
    host: &dyn Host,
    unit: &str,
    keys: &[&str],
) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut argv = strings(&[
        &systemctl_program(),
        "--user",
        "show",
        unit,
        "--timestamp=unix",
    ]);
    for key in keys {
        argv.push("-p".to_owned());
        argv.push((*key).to_owned());
    }
    let command = format!("systemctl --user show {unit}");
    let outcome = host.run(&argv, None, Duration::from_secs(30));
    if outcome.status != Some(0) {
        return Err(no_answer(&command, &outcome));
    }
    let state = properties(&outcome.stdout);
    match keys.iter().find(|key| !state.contains_key(**key)) {
        Some(missing) => Err(format!("{command}: the answer has no {missing}=")),
        None => Ok(state),
    }
}

/// [`show_once`], retried once after [`SYSTEMCTL_RETRY_DELAY`]; `Err` means "could not check".
fn show(
    host: &dyn Host,
    unit: &str,
    keys: &[&str],
) -> std::result::Result<BTreeMap<String, String>, String> {
    show_once(host, unit, keys).or_else(|_| {
        host.sleep(SYSTEMCTL_RETRY_DELAY);
        show_once(host, unit, keys).map_err(|reason| {
            format!(
                "{reason} (also {}s earlier)",
                SYSTEMCTL_RETRY_DELAY.as_secs()
            )
        })
    })
}

/// A unit's `ActiveState`, or why it could not be checked.
fn active_state(host: &dyn Host, unit: &str) -> std::result::Result<String, String> {
    show(host, unit, &["ActiveState"]).map(|state| state["ActiveState"].clone())
}

/// A check that may not get an answer: `Ok(None)` healthy, `Ok(Some(problem))` a problem the
/// service manager confirmed, `Err(reason)` could not check.
type Check = std::result::Result<Option<String>, String>;

/// Whether a timer problem is its schedule itself or only its freshness clock.
///
/// A broken schedule (not loaded, no next elapse) is repaired by restarting the
/// timer. A merely stale timer is repaired by starting its service once: restarting a timer
/// whose trigger counts from its service's last run resets that trigger, so the timer never
/// elapses on its own and the watch would restart it on every pass (#961). A timer an
/// operator stopped is never repaired at all: it is reported once per stop episode
/// (#1277), unless its entry sets `repair_stopped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerProblemKind {
    ScheduleBroken,
    Stale,
    StoppedByOperator,
}

/// A timer problem the service manager confirmed, with the repair it calls for.
struct TimerProblem {
    detail: String,
    kind: TimerProblemKind,
    /// The one checkable unit a timer triggers (#1422), as
    /// `timer_problem` resolved it for a stale timer or the watch
    /// resolved it for a schedule-broken one, before any pin read:
    /// repair and its pin read use this, never a second `Triggers`
    /// query that can fail or answer differently.
    service: Option<String>,
}

/// A timer check that may not get an answer: `Ok(None)` healthy, `Ok(Some(problem))` a
/// confirmed problem, `Err(reason)` could not check.
type TimerCheck = std::result::Result<Option<TimerProblem>, String>;

/// A `@<unix-seconds>` property from a `--timestamp=unix` answer.
fn unix_timestamp(state: &BTreeMap<String, String>, key: &str) -> Option<f64> {
    state
        .get(key)
        .and_then(|value| value.strip_prefix('@'))
        .and_then(|value| value.parse::<f64>().ok())
}

/// The service a timer triggers, if it has one.
fn triggered_service(
    host: &dyn Host,
    timer: &TimerWatch,
) -> std::result::Result<Option<String>, String> {
    let triggers = show(host, &timer.unit, &["Triggers"])?;
    Ok(triggers
        .get("Triggers")
        .filter(|value| unit_name(value))
        .cloned())
}

/// Why a timer is not keeping its schedule.
///
/// Freshness is the triggered service's last successful run, not `LastTriggerUSec` alone:
/// a monotonic-only timer's trigger never moves when the watch keeps restarting it, but
/// its service's `ExecMainExitTimestamp` with `Result=success` says when the work last
/// actually happened. The service is only consulted when the trigger clock already looks
/// stale, so a healthy timer costs the same queries as before.
fn timer_problem(host: &dyn Host, timer: &TimerWatch) -> TimerCheck {
    let state = show(
        host,
        &timer.unit,
        &[
            "ActiveState",
            "NextElapseUSecRealtime",
            "NextElapseUSecMonotonic",
            "LastTriggerUSec",
        ],
    )?;
    let active = state["ActiveState"].as_str();
    if active != "active" {
        let confirmed = confirm_inactive_timer(host, timer, active)?;
        // An operator's `systemctl stop` leaves a loaded timer inactive, and restarting
        // it would undo that stop on every pass (#1277). Only an entry that opted into
        // repair, a timer in a failed state, or one that is not loaded at all takes the
        // schedule-broken path; a plain stop is reported, never started.
        if confirmed.active == "inactive" && confirmed.loaded && !timer.repair_stopped {
            let unit_file = show(host, &timer.unit, &["UnitFileState"])?["UnitFileState"].clone();
            return Ok(Some(TimerProblem {
                detail: format!(
                    "timer is inactive (UnitFileState={}); stopped by operator, not started",
                    if unit_file.is_empty() {
                        "unknown"
                    } else {
                        unit_file.as_str()
                    }
                ),
                kind: TimerProblemKind::StoppedByOperator,
                service: None,
            }));
        }
        return Ok(Some(TimerProblem {
            detail: confirmed.detail,
            kind: TimerProblemKind::ScheduleBroken,
            service: None,
        }));
    }
    let scheduled = |key: &str| {
        state
            .get(key)
            .is_some_and(|value| !value.is_empty() && value != "infinity" && value != "0")
    };
    // While the service it triggered runs, a timer is in SubState=running and has no next
    // elapse; systemd computes one when the service stops.
    if !scheduled("NextElapseUSecRealtime")
        && !scheduled("NextElapseUSecMonotonic")
        && show(host, &timer.unit, &["SubState"])?["SubState"] != "running"
    {
        return Ok(Some(TimerProblem {
            detail: "timer is active but will never fire again (no next elapse)".to_owned(),
            kind: TimerProblemKind::ScheduleBroken,
            service: None,
        }));
    }
    let now = host.now();
    let max_age = timer.max_age_seconds as f64;
    let last = unix_timestamp(&state, "LastTriggerUSec");
    let trigger_stale = match last {
        Some(last) => now - last > max_age,
        None => host
            .boot_time()
            .is_some_and(|boot| now - boot as f64 > max_age),
    };
    if !trigger_stale {
        return Ok(None);
    }
    let trigger_detail = match last {
        Some(last) => format!(
            "last fired {:.0} seconds ago, more than {}",
            now - last,
            timer.max_age_seconds
        ),
        None => "has not fired since boot".to_owned(),
    };
    let Some(service) = triggered_service(host, timer)? else {
        return Ok(Some(TimerProblem {
            detail: trigger_detail,
            kind: TimerProblemKind::Stale,
            service: None,
        }));
    };
    let service_state = show(
        host,
        &service,
        &["ActiveState", "Result", "ExecMainExitTimestamp"],
    )?;
    // The work is happening now; a second start would claim a repair that is not needed.
    if matches!(
        service_state["ActiveState"].as_str(),
        "active" | "activating"
    ) {
        return Ok(None);
    }
    let result = service_state["Result"].as_str();
    // A failed service is reported by `service_failure`, never repaired and never a
    // freshness witness.
    if !matches!(result, "" | "success") {
        return Ok(None);
    }
    Ok(Some(TimerProblem {
        detail: match unix_timestamp(&service_state, "ExecMainExitTimestamp") {
            Some(exit) if result == "success" && now - exit <= max_age => return Ok(None),
            Some(exit) if result == "success" => format!(
                "{service} last succeeded {:.0} seconds ago, more than {} (timer {trigger_detail})",
                now - exit,
                timer.max_age_seconds
            ),
            _ => format!("{service} has no successful run on record (timer {trigger_detail})"),
        },
        kind: TimerProblemKind::Stale,
        service: Some(service),
    }))
}

/// A confirmed inactive timer: what the service manager said on the second look.
struct ConfirmedInactive {
    detail: String,
    loaded: bool,
    active: String,
}

/// Look again, after a pause, before calling a timer inactive or unknown.
///
/// A reloading service manager can briefly answer for a timer it has not loaded yet, so the state
/// must hold [`SYSTEMCTL_RETRY_DELAY`] later, and a timer the manager calls not loaded must also be
/// missing from `list-timers --all`.
fn confirm_inactive_timer(
    host: &dyn Host,
    timer: &TimerWatch,
    first: &str,
) -> std::result::Result<ConfirmedInactive, String> {
    host.sleep(SYSTEMCTL_RETRY_DELAY);
    let state = show(host, &timer.unit, &["LoadState", "ActiveState"])?;
    let (load, active) = (state["LoadState"].as_str(), state["ActiveState"].as_str());
    if active == "active" {
        return Err(format!(
            "{} was {first}, then active {}s later; checked again next pass",
            timer.unit,
            SYSTEMCTL_RETRY_DELAY.as_secs()
        ));
    }
    if load == "loaded" {
        return Ok(ConfirmedInactive {
            detail: format!("timer is {active}"),
            loaded: true,
            active: active.to_owned(),
        });
    }
    let command = "systemctl --user list-timers --all";
    let listed = host.run(
        &strings(&[
            &systemctl_program(),
            "--user",
            "list-timers",
            "--all",
            "--no-legend",
            "--plain",
            &timer.unit,
        ]),
        None,
        Duration::from_secs(30),
    );
    if listed.status != Some(0) {
        return Err(no_answer(command, &listed));
    }
    if listed
        .stdout
        .split_whitespace()
        .any(|word| word == timer.unit)
    {
        return Err(format!(
            "systemctl --user show {} says LoadState={load}, but {command} lists it",
            timer.unit
        ));
    }
    Ok(ConfirmedInactive {
        detail: format!(
            "timer is not loaded (LoadState={}) and {command} does not list it",
            if load.is_empty() { "unknown" } else { load }
        ),
        loaded: false,
        active: active.to_owned(),
    })
}

/// Why the service a timer triggers failed on its last run.
///
/// A timer can keep a perfect schedule while its service fails on every run. Restarting either
/// cannot repair that, so this is reported, never repaired. `Result=` already honours the
/// service's `SuccessExitStatus=`.
fn service_failure(host: &dyn Host, timer: &TimerWatch) -> Check {
    let Some(service) = triggered_service(host, timer)? else {
        return Ok(None);
    };
    let state = show(host, &service, &["ActiveState", "Result", "ExecMainStatus"])?;
    let result = state["Result"].as_str();
    let active = state["ActiveState"].as_str();
    Ok(
        (active == "failed" || !matches!(result, "" | "success")).then(|| {
            format!(
                "{service} failed on its last run (Result={}, exit status {})",
                if result.is_empty() { "unknown" } else { result },
                if state["ExecMainStatus"].is_empty() {
                    "unknown"
                } else {
                    state["ExecMainStatus"].as_str()
                }
            )
        }),
    )
}

/// The `Result` a permanent configuration failure ended with, when
/// `properties` describe one (#3094 bridge-herdr-path).
///
/// `exit-code` is not the whole class. A unit that has not gained
/// `RestartPreventExitStatus=78` yet reaches its start limit within
/// about a minute of exiting 78, and systemd then reports
/// `Result=start-limit-hit` while keeping the main process's last
/// status — checked against a real user manager, where a transient
/// unit exiting 78 under a start limit reported exactly
/// `Result=start-limit-hit` with `ExecMainStatus=78`. Judging only
/// `exit-code` therefore missed the state hand-made and
/// not-yet-migrated units actually sit in, and the watch cleared that
/// limit with `reset-failed` on every pass. A signal, a timeout or any
/// other result keeps its ordinary repair, whatever its status says.
fn config_failure_result(properties: &BTreeMap<String, String>) -> Option<String> {
    matches!(
        properties["Result"].as_str(),
        "exit-code" | "start-limit-hit"
    )
    .then(|| properties["Result"].clone())
    .filter(|_| properties["ExecMainStatus"] == crate::error::EXIT_CONFIG.to_string())
}

/// Whether a failed configured service ended in a permanent
/// configuration failure, as the `Result` it ended with, or why that
/// could not be checked (#3094 bridge-herdr-path).
///
/// `None` asks nothing: only a failed `.service` carries a
/// main-process status worth judging, so a timer or another kind
/// keeps the current query, and an inactive or activating service
/// keeps its ordinary repair. `RestartPreventExitStatus=78` stops
/// systemd, but it does not stop this watch, whose `reset-failed`
/// clears the start-rate counter on every pass. A query that cannot
/// answer is could-not-check with no repair, as the rest of unit
/// repair already behaves.
fn permanent_config_failure(
    host: &dyn Host,
    unit: &str,
    state: &str,
) -> Option<std::result::Result<Option<String>, String>> {
    if state != "failed" || !unit.ends_with(".service") {
        return None;
    }
    Some(show(host, unit, &["Result", "ExecMainStatus"]).map(|p| config_failure_result(&p)))
}

/// The same judgement for a service whose state nobody has read yet,
/// as the herdr duty and a schedule-broken timer reach it (#3094
/// bridge-herdr-path). One query carries the state beside the result,
/// and a unit that is not a service, or not failed, is no permanent
/// failure and keeps whatever repair it had.
fn service_config_failure(
    host: &dyn Host,
    unit: &str,
) -> std::result::Result<Option<String>, String> {
    if !unit.ends_with(".service") {
        return Ok(None);
    }
    show(host, unit, &["ActiveState", "Result", "ExecMainStatus"]).map(|properties| {
        (properties["ActiveState"] == "failed")
            .then(|| config_failure_result(&properties))
            .flatten()
    })
}

/// What a permanent configuration failure is and how an operator ends
/// it, so every watch row that refuses a repair says the same thing.
fn config_failure_detail(unit: &str, result: &str) -> String {
    format!(
        "permanent configuration failure (Result={result}, exit status 78); fix the cause \
         its log names, then systemctl --user reset-failed {unit} and systemctl --user \
         start {unit}"
    )
}

/// The properties the daily-turnover guard reads (#3072), one list per
/// unit kind: systemd omits a property a kind does not carry, and
/// [`show`] reads an omission as no answer.
const DAILY_TIMER_KEYS: [&str; 6] = [
    "LoadState",
    "ActiveState",
    "SubState",
    "UnitFileState",
    "FragmentPath",
    "NextElapseUSecRealtime",
];
const DAILY_SERVICE_KEYS: [&str; 7] = [
    "LoadState",
    "ActiveState",
    "SubState",
    "UnitFileState",
    "FragmentPath",
    "Result",
    "ExecMainStatus",
];

/// One loaded unit's fragment as text, or why it cannot be read.
fn fragment_text(
    unit: &str,
    state: &BTreeMap<String, String>,
) -> Option<std::result::Result<String, String>> {
    if state.get("LoadState").map(String::as_str) != Some("loaded") {
        return None;
    }
    let path = state.get("FragmentPath").filter(|path| !path.is_empty())?;
    // The config reader's terms (#3437 review): systemd names this
    // path, and a pipe somebody left there hung the watch pass
    // rather than failing its row. Nothing standing there is a
    // fragment that cannot be read, as a plain read had it.
    Some(
        read_config_text(Path::new(path))
            .map_err(|error| format!("{unit} fragment {path} cannot be read: {error}"))
            .and_then(|text| {
                text.ok_or_else(|| format!("{unit} fragment {path} cannot be read: it is gone"))
            }),
    )
}

/// Every confirmed way the daily-turnover pair is not the pair an entry
/// (or, with no entry, this registry's own loaded service) calls for
/// (#3072). A second value names what could not be judged at all, which
/// only speaks when nothing confirmed did.
fn daily_turnover_problems(
    entry: Option<&ScheduledUnit>,
    hostname: Option<&str>,
    timer: &BTreeMap<String, String>,
    service: &BTreeMap<String, String>,
) -> (Vec<String>, Option<String>) {
    use crate::units::{DAILY_TURNOVER_SERVICE, DAILY_TURNOVER_TIMER};
    let mut problems = Vec::new();
    let mut unjudged = None;
    let mut contents: Vec<Option<String>> = Vec::new();
    for (unit, state) in [
        (DAILY_TURNOVER_SERVICE, service),
        (DAILY_TURNOVER_TIMER, timer),
    ] {
        let load = state.get("LoadState").map_or("", String::as_str);
        if load != "loaded" {
            problems.push(format!(
                "{unit} is not loaded (LoadState={})",
                if load.is_empty() { "unknown" } else { load }
            ));
            contents.push(None);
            continue;
        }
        let text = match fragment_text(unit, state) {
            Some(Ok(text)) => Some(text),
            Some(Err(problem)) => {
                problems.push(problem);
                None
            }
            None => {
                problems.push(format!("{unit} is loaded and names no fragment file"));
                None
            }
        };
        // The fragment, by name: a copied pair bound to the old host is
        // the incident. `ConditionResult` is not read, because it is
        // the last start attempt's answer and `no` for a oneshot this
        // manager has not run yet, conditions met or not.
        let bound: Vec<&str> = text
            .as_deref()
            .map(|text| {
                text.lines()
                    .filter_map(|line| line.trim().strip_prefix("ConditionHost="))
                    .filter(|value| !value.starts_with(['!', '|']))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(hostname) = hostname {
            if bound.iter().any(|value| *value != hostname) {
                problems.push(format!(
                    "{unit} has ConditionHost={} and this host is {hostname}, so it is inert here",
                    bound.join(", ")
                ));
            }
        }
        contents.push(text);
    }
    if timer.get("LoadState").map(String::as_str) == Some("loaded") {
        let unit_file = timer.get("UnitFileState").map_or("", String::as_str);
        if unit_file != "enabled" {
            problems.push(format!(
                "{DAILY_TURNOVER_TIMER} is not enabled (UnitFileState={})",
                if unit_file.is_empty() {
                    "unknown"
                } else {
                    unit_file
                }
            ));
        }
        let active = timer.get("ActiveState").map_or("", String::as_str);
        if active != "active" {
            problems.push(format!("{DAILY_TURNOVER_TIMER} is {active}"));
        } else if timer.get("SubState").map(String::as_str) != Some("running")
            && timer
                .get("NextElapseUSecRealtime")
                .is_none_or(|next| next.is_empty() || next == "0" || next == "infinity")
        {
            problems.push(format!(
                "{DAILY_TURNOVER_TIMER} is active but will never fire again (no next elapse)"
            ));
        }
    }
    if service.get("LoadState").map(String::as_str) == Some("loaded") {
        let result = service.get("Result").map_or("", String::as_str);
        if service.get("ActiveState").map(String::as_str) == Some("failed")
            || !matches!(result, "" | "success")
        {
            problems.push(format!(
                "{DAILY_TURNOVER_SERVICE} failed on its last run (Result={}, exit status {})",
                if result.is_empty() { "unknown" } else { result },
                service
                    .get("ExecMainStatus")
                    .filter(|status| !status.is_empty())
                    .map_or("unknown", String::as_str)
            ));
        }
    }
    // Drift is the pair on disk against the entry rendered for this
    // host, so a hand edit, an old template, and an entry changed
    // without a reinstall all speak. What the source holds is a
    // separate row, and only under a bound the operator named
    // ([`daily_turnover_source_finding`], #3083): a feed that froze
    // leaves a timer that runs and a candidate that does not move,
    // which no default can tell from a quiet repository.
    if let Some(entry) = entry {
        match hostname {
            None => unjudged = Some("this host's name cannot be determined".to_owned()),
            Some(hostname) => match crate::units::rendered_scheduled(entry, hostname) {
                Err(error) => problems.push(format!(
                    "the scheduled turnover entry cannot be rendered: {error}"
                )),
                Ok(files) => {
                    for ((name, rendered), held) in files.iter().zip(&contents) {
                        if held.as_deref().is_some_and(|held| held != rendered) {
                            problems.push(format!(
                                "{} on disk differs from the scheduled turnover entry rendered for this host",
                                name.display()
                            ));
                        }
                    }
                }
            },
        }
    }
    (problems, unjudged)
}

/// The source and revision a scheduled turnover entry names (#3083):
/// one `services turnover` in its command, at most one `--from` and
/// one `--revision` after it (either spelling), and no other reading
/// guessed. That is the shape `install-units --daily-turnover`
/// writes, whose `--notify` value is one argument, so a command
/// inside it names no second source. A wrapper, a turnover left to
/// its default checkout, and a unit ordering its services options
/// before the subcommand name no candidate here; a relative source
/// names none either, because systemd and the watch need not share a
/// working directory. No `--revision` is turnover's own `HEAD`,
/// never an assumed `main`: the installed entry names `main` itself.
fn daily_turnover_candidate(command: &[String]) -> std::result::Result<(String, String), String> {
    let starts: Vec<usize> = command
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] == "services" && pair[1] == "turnover")
        .map(|(index, _)| index)
        .collect();
    let [start] = starts.as_slice() else {
        return Err(
            "the scheduled turnover entry does not name one `services turnover` command".to_owned(),
        );
    };
    let args = &command[*start + 2..];
    let (mut source, mut revision) = (None, None);
    let mut index = 0;
    while index < args.len() {
        let (name, value, consumed) = if matches!(args[index].as_str(), "--from" | "--revision") {
            let Some(value) = args.get(index + 1) else {
                return Err(format!(
                    "the scheduled turnover entry's {} names no value",
                    args[index]
                ));
            };
            (args[index].as_str(), value.clone(), 2)
        } else if let Some(value) = args[index].strip_prefix("--from=") {
            ("--from", value.to_owned(), 1)
        } else if let Some(value) = args[index].strip_prefix("--revision=") {
            ("--revision", value.to_owned(), 1)
        } else {
            index += 1;
            continue;
        };
        let slot = if name == "--from" {
            &mut source
        } else {
            &mut revision
        };
        if slot.is_some() {
            return Err(format!("the scheduled turnover entry names {name} twice"));
        }
        *slot = Some(value);
        index += consumed;
    }
    let Some(source) = source else {
        return Err(
            "the scheduled turnover entry names no --from, so the checkout turnover \
             would default to cannot be proved from the watch"
                .to_owned(),
        );
    };
    if !Path::new(&source).is_absolute() {
        return Err(format!(
            "the scheduled turnover entry's --from {source:?} is not an absolute path"
        ));
    }
    let revision = revision.unwrap_or_else(|| "HEAD".to_owned());
    if revision.is_empty() || revision.starts_with('-') {
        return Err(format!(
            "the scheduled turnover entry's --revision {revision:?} names no revision"
        ));
    }
    Ok((source, revision))
}

/// The daily turnover's source age, report-only (#3083
/// turnover-source-staleness, the residual #3072 named). A mirror
/// feed that froze leaves a healthy timer firing on a candidate that
/// does not move, and a stale candidate refuses only to refresh a
/// unit backwards, so nothing said so. Only a bound the operator
/// named judges it ([`RestoreConfig::daily_turnover_source_max_age_seconds`]),
/// because a quiet repository has the same committer time: absent,
/// this is never called and no Git probe runs.
///
/// One read-only `git log` in the source the fresh entry names, at
/// its revision: nothing is fetched, pulled, started or repaired,
/// and a turnover pin holds no reported fact. The time is the
/// committer time (`%ct`, the snapshot's own `committed_at`), so a
/// rebased old change counts from when it landed on the candidate.
/// Older is strictly over the bound, as a timer's `max_age_seconds`
/// is; a future committer time has a negative age and passes, since
/// no clock-skew bound is invented here. A command naming no
/// candidate, and a Git probe that cannot answer, are
/// could-not-check: the age was not judged, and a source turnover
/// itself cannot read still fails its own run that night.
fn daily_turnover_source_finding(
    host: &dyn Host,
    entry: &ScheduledUnit,
    max_age_seconds: u64,
) -> Value {
    use crate::units::DAILY_TURNOVER_TIMER;
    let unjudged = |reason: String| {
        unchecked(
            "daily-turnover-source",
            DAILY_TURNOVER_TIMER,
            reason,
            Value::Null,
        )
    };
    let (source, revision) = match daily_turnover_candidate(&entry.command) {
        Ok(candidate) => candidate,
        Err(reason) => return unjudged(reason),
    };
    let argv = vec![
        "git".to_owned(),
        "-C".to_owned(),
        source.clone(),
        "log".to_owned(),
        "-1".to_owned(),
        "--no-show-signature".to_owned(),
        "--format=%H %ct".to_owned(),
        format!("{revision}^{{commit}}"),
    ];
    let outcome = host.run(&argv, None, Duration::from_secs(30));
    if outcome.status != Some(0) {
        return unjudged(no_answer(
            &format!("git -C {source} log -1 {revision}"),
            &outcome,
        ));
    }
    let malformed = || {
        unjudged(format!(
            "git -C {source} log -1 {revision} named no one commit and committer time"
        ))
    };
    let words: Vec<&str> = outcome.stdout.split_whitespace().collect();
    let [commit, committed_at] = words.as_slice() else {
        return malformed();
    };
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return malformed();
    }
    let Ok(committed_at) = committed_at.parse::<i64>() else {
        return malformed();
    };
    let age = host.now() - committed_at as f64;
    let facts = format!(
        "{source} at {revision} is {commit} (committer time {committed_at}, \
         age {age:.0} seconds, max {max_age_seconds} seconds)"
    );
    if age > max_age_seconds as f64 {
        finding(
            "daily-turnover-source",
            DAILY_TURNOVER_TIMER,
            false,
            format!(
                "{facts}; remedy: check the host feed or pull that keeps {source} \
                 current; a quiet repository looks the same, so raise or remove \
                 daily_turnover_source_max_age_seconds in {WATCH_CONFIG_FILE} and \
                 restart the watch if that cadence is expected"
            ),
            Value::Null,
        )
    } else {
        finding(
            "daily-turnover-source",
            DAILY_TURNOVER_TIMER,
            true,
            facts,
            Value::Null,
        )
    }
}

/// The daily turnover, guarded report-only (#3072
/// daily-turnover-enablement). Turnover is host-wide and one registry
/// schedules it, so silence is the answer for a registry with no entry
/// and no pair of its own: every other team on the host would otherwise
/// alert for a timer it never owned. An entry is guarded whole
/// ([`daily_turnover_problems`]), and so is a loaded service whose one
/// direct `ExecStart` names this registry with no entry behind it, which
/// is the successor host's copied pair. A pair naming another registry,
/// or proving none, is that registry's to guard.
///
/// Nothing is repaired: enabling a timer needs a source only the
/// operator can name, and starting one from a watch pass would refresh
/// bridges at whatever hour the pass ran. A turnover pin therefore
/// holds nothing here either, as it holds no other reported fact. With
/// no entry the probes are unretried: no answer proves no pair,
/// and a host without systemd pays no retry sleep a pass for a job it
/// never scheduled.
///
/// The entry is read fresh from `restore.json` on every pass, never
/// taken from the configuration the watch loaded at startup: an
/// `install-units --daily-turnover --force` while the watch runs
/// rewrites the entry and the pair together, and the startup snapshot
/// then called the correct new pair drift in both files, where a
/// fresh `install-units --scheduled --dry-run` called both unchanged
/// (the same render, host name and exact comparison; only the entry's
/// age differed). `scheduled` lives in `restore.json` alone, so the
/// plain quiet load answers: no `watch.json` key can move it, and no
/// unknown-key warning repeats a pass. A `restore.json` that cannot
/// be read is could-not-check, never the stale entry and never
/// silence. A pass landing inside the install itself, between the
/// entry and the pair, can still name that drift once; the next pass
/// clears it. Everything else the watch does still follows its
/// startup configuration, the source-age bound included: with one
/// named, an entry also gets a `daily-turnover-source` row beside
/// the pair's ([`daily_turnover_source_finding`], #3083), judged
/// from that same fresh entry whatever systemd answered, so a
/// drifted pair or a manager that cannot answer masks no frozen
/// feed and each row names its own remedy. No entry gets no source
/// row, bound or not: this registry schedules no candidate.
fn daily_turnover_findings(
    host: &dyn Host,
    registry: &Path,
    hostname: Option<&str>,
    source_max_age_seconds: Option<u64>,
) -> Vec<Value> {
    use crate::units::{DAILY_TURNOVER_NAME, DAILY_TURNOVER_SERVICE, DAILY_TURNOVER_TIMER};
    let config = match RestoreConfig::load_quiet(registry) {
        Ok(config) => config,
        Err(error) => {
            return vec![unchecked(
                "daily-turnover",
                DAILY_TURNOVER_TIMER,
                format!("the scheduled turnover entry cannot be read: {error}"),
                Value::Null,
            )]
        }
    };
    let entry = config
        .scheduled
        .iter()
        .find(|held| held.name == DAILY_TURNOVER_NAME);
    let Some(entry) = entry else {
        let Ok(service) = show_once(host, DAILY_TURNOVER_SERVICE, &DAILY_SERVICE_KEYS) else {
            return Vec::new();
        };
        let text = match fragment_text(DAILY_TURNOVER_SERVICE, &service) {
            Some(Ok(text)) => text,
            _ => return Vec::new(),
        };
        let Some(named) = crate::units::direct_registry(&text) else {
            return Vec::new();
        };
        if crate::services::discover::registry_identity(&named)
            != crate::services::discover::registry_identity(registry)
        {
            return Vec::new();
        }
        let mut problems = vec![format!(
            "{DAILY_TURNOVER_SERVICE} names this registry and {CONFIG_FILE} names no \
             scheduled {DAILY_TURNOVER_NAME:?} entry"
        )];
        match show_once(host, DAILY_TURNOVER_TIMER, &DAILY_TIMER_KEYS) {
            Ok(timer) => {
                problems.extend(daily_turnover_problems(None, hostname, &timer, &service).0)
            }
            Err(reason) => problems.push(format!(
                "{DAILY_TURNOVER_TIMER} could not be checked: {reason}"
            )),
        }
        return vec![finding(
            "daily-turnover",
            DAILY_TURNOVER_TIMER,
            false,
            format!(
                "{}; remedy: agentctl --registry {} install-units --dest \
                 ~/.config/systemd/user --daily-turnover --from A-CHECKOUT-OR-MIRROR-KEPT-CURRENT \
                 --force, then systemctl --user daemon-reload and systemctl --user \
                 enable --now {DAILY_TURNOVER_TIMER}",
                problems.join("; "),
                registry.display()
            ),
            Value::Null,
        )];
    };
    let pair = match (
        show(host, DAILY_TURNOVER_TIMER, &DAILY_TIMER_KEYS),
        show(host, DAILY_TURNOVER_SERVICE, &DAILY_SERVICE_KEYS),
    ) {
        (Err(reason), _) | (_, Err(reason)) => {
            unchecked("daily-turnover", DAILY_TURNOVER_TIMER, reason, Value::Null)
        }
        (Ok(timer), Ok(service)) => {
            let (problems, unjudged) =
                daily_turnover_problems(Some(entry), hostname, &timer, &service);
            if !problems.is_empty() {
                finding(
                    "daily-turnover",
                    DAILY_TURNOVER_TIMER,
                    false,
                    format!(
                        "{}; remedy: agentctl --registry {} install-units --dest \
                         ~/.config/systemd/user --scheduled --force, then systemctl --user \
                         daemon-reload and systemctl --user enable --now {DAILY_TURNOVER_TIMER}",
                        problems.join("; "),
                        registry.display()
                    ),
                    Value::Null,
                )
            } else if let Some(reason) = unjudged {
                unchecked("daily-turnover", DAILY_TURNOVER_TIMER, reason, Value::Null)
            } else {
                finding(
                    "daily-turnover",
                    DAILY_TURNOVER_TIMER,
                    true,
                    format!(
                        "enabled and active, on {} (next elapse {})",
                        entry.on_calendar,
                        timer
                            .get("NextElapseUSecRealtime")
                            .filter(|next| !next.is_empty())
                            .map_or("while its service runs", String::as_str)
                    ),
                    Value::Null,
                )
            }
        }
    };
    let mut rows = vec![pair];
    if let Some(max_age_seconds) = source_max_age_seconds {
        rows.push(daily_turnover_source_finding(host, entry, max_age_seconds));
    }
    rows
}

/// One pass of checks, repairs, and findings.
///
/// Only a problem the service manager confirmed is repaired. A unit or timer that systemctl could
/// not check, even after one retry, gets an [`unchecked`] finding and is left alone.
///
/// Unit repair honours turnover pins (#1422 watch-unit-repair-honours-pins):
/// a fresh pin read per subject at its turn, after probing and with no
/// sleep or systemctl query between it and the first mutation it gates,
/// so a pin written during a confirmation sleep is caught. A pin after
/// the read is the same lock-free race turnover has. Only this duty is
/// gated: the herdr duty's start and restore's boot unit starts are not.
///
/// A failed service that exited 78 gets a failing finding and no
/// repair (#3094 bridge-herdr-path): that status is a permanent
/// configuration failure, and clearing its start limit every pass is
/// what turned one into hundreds of restarts. Every start this pass
/// can make honours it — a configured unit, a schedule-broken timer's
/// service, and the herdr duty's own unit, which no pin gates. Its
/// properties are read before any pin, since the query can sleep,
/// while the pin still decides first. A stale timer needs no such
/// query, because `timer_problem` already reports a failed service
/// instead of calling it stale.
#[allow(clippy::too_many_arguments)]
pub fn watch_once<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &WatchOptions,
    timer_repaired_at: &mut BTreeMap<String, f64>,
    timer_stopped_noted: &mut std::collections::BTreeSet<String>,
    pin_noted: &mut BTreeMap<String, String>,
) -> Vec<Value> {
    watch_pass(
        client,
        registry,
        host,
        config,
        options,
        true,
        timer_repaired_at,
        timer_stopped_noted,
        pin_noted,
    )
}

/// One watch pass, with the slot-image duty's cadence said outright.
/// The loop used to clear `options.wrkslots` on the passes between,
/// which made "not this pass" and "the registry resolved no manager"
/// the same `None` — and a lane's pin can be the only manager there
/// is (#3328 review), so that spelling hid exactly the lanes the
/// duty exists to remount.
#[allow(clippy::too_many_arguments)]
fn watch_pass<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &WatchOptions,
    check_slot_images: bool,
    timer_repaired_at: &mut BTreeMap<String, f64>,
    timer_stopped_noted: &mut std::collections::BTreeSet<String>,
    pin_noted: &mut BTreeMap<String, String>,
) -> Vec<Value> {
    let mut findings = Vec::new();
    let duties = &config.duties;
    // `herdr_up` is still probed when the herdr duty is off: queue_drain and
    // the coordinator check need to know, but nothing is started or reported.
    let herdr_up = client.panes().is_ok();
    if !duties.herdr {
        findings.push(skipped("herdr"));
    } else if herdr_up {
        findings.push(finding("herdr", "server", true, "answers", Value::Null));
    } else {
        // The herdr duty makes a start of its own, so it honours exit
        // 78 too (#3094 bridge-herdr-path): starting that unit on every
        // pass is the same loop at watch interval, even with no
        // `reset-failed` beside it. A query that cannot answer starts
        // nothing either, while the row stays failing, because the
        // server itself is confirmed down.
        let mut refusal = None;
        let repair = match config.herdr_unit.as_deref() {
            None => None,
            Some(unit) => match service_config_failure(host, unit) {
                Ok(Some(result)) => {
                    refusal = Some(format!(
                        "the watch does not start {unit}: {}",
                        config_failure_detail(unit, &result)
                    ));
                    None
                }
                Err(reason) => {
                    refusal = Some(format!(
                        "{unit} could not be checked ({reason}), so the watch does not \
                         start it"
                    ));
                    None
                }
                Ok(None) if options.check_only => None,
                Ok(None) => {
                    let outcome = systemctl(host, "start", unit);
                    Some(
                        json!({"action": format!("systemctl --user start {unit}"), "status": outcome.status}),
                    )
                }
            },
        };
        let recovered = repair.is_some() && client.panes().is_ok();
        findings.push(finding(
            "herdr",
            "server",
            recovered,
            if recovered {
                "was down; started".to_owned()
            } else if let Some(refusal) = refusal {
                format!("does not answer; {refusal}")
            } else {
                "does not answer".to_owned()
            },
            repair.unwrap_or(Value::Null),
        ));
    }
    if !duties.unit_repair {
        findings.push(skipped("unit_repair"));
    } else {
        for unit in &config.configured_units() {
            let state = match active_state(host, unit) {
                Err(reason) => {
                    findings.push(unchecked("unit", unit, reason, Value::Null));
                    continue;
                }
                Ok(state) if state == "active" => {
                    findings.push(pin_fact_finding(
                        "unit",
                        unit,
                        true,
                        "active".to_owned(),
                        pin_for(registry, unit),
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Ok(state) => state,
            };
            // A unit that is activating or reloading, or a manager mid-reload, settles in seconds.
            host.sleep(SYSTEMCTL_RETRY_DELAY);
            let state = match active_state(host, unit) {
                Err(reason) => {
                    findings.push(unchecked(
                        "unit",
                        unit,
                        format!("{unit} was {state}, then {reason}"),
                        Value::Null,
                    ));
                    continue;
                }
                Ok(now) if now == "active" => {
                    findings.push(pin_fact_finding(
                        "unit",
                        unit,
                        true,
                        format!(
                            "active ({state} {}s earlier)",
                            SYSTEMCTL_RETRY_DELAY.as_secs()
                        ),
                        pin_for(registry, unit),
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Ok(now) => now,
            };
            // A failed service's exit status, read before the pin
            // (#3094 bridge-herdr-path): `show` retries after a sleep,
            // and #1422 leaves no sleep or systemctl query between a
            // pin read and the first mutation it gates. The pin below
            // still decides first, held or invalid, whatever this
            // query answered.
            let config_failure = permanent_config_failure(host, unit, &state);
            // The pin, fresh after the confirmation sleep and before
            // check-only or reset-failed (#1422).
            match pin_for(registry, unit) {
                Ok(Some(pin)) => {
                    findings.push(held_finding(
                        "unit",
                        unit,
                        &format!("not active ({state})"),
                        unit,
                        &pin,
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Err(error) => {
                    findings.push(invalid_pin_finding(
                        "unit",
                        unit,
                        format!("not active ({state}); nothing repaired, invalid pin"),
                        &error,
                        Value::Null,
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Ok(None) => forget_pin(pin_noted, "unit", unit, options.check_only),
            }
            // Exit 78 is reported and never repaired (#3094
            // bridge-herdr-path), on a check-only pass too, and a
            // properties query that could not answer repairs nothing.
            // Boot restore still tries each configured unit once,
            // because a reboot is when a mount, a binary or a record
            // may have returned.
            match config_failure {
                Some(Err(reason)) => {
                    findings.push(unchecked("unit", unit, reason, Value::Null));
                    continue;
                }
                Some(Ok(Some(result))) => {
                    findings.push(finding(
                        "unit",
                        unit,
                        false,
                        format!(
                            "not active ({state}): the watch does not reset or start it: {}",
                            config_failure_detail(unit, &result)
                        ),
                        Value::Null,
                    ));
                    continue;
                }
                Some(Ok(None)) | None => {}
            }
            if options.check_only {
                findings.push(finding(
                    "unit",
                    unit,
                    false,
                    format!("not active ({state})"),
                    Value::Null,
                ));
                continue;
            }
            let _ = systemctl(host, "reset-failed", unit);
            let started = systemctl(host, "start", unit);
            let repair = json!({"action": format!("systemctl --user reset-failed {unit} && systemctl --user start {unit}"), "status": started.status});
            findings.push(match active_state(host, unit) {
                Ok(now) if now == "active" => {
                    finding("unit", unit, true, format!("was {state}; started"), repair)
                }
                Ok(now) => finding(
                    "unit",
                    unit,
                    false,
                    format!("not active ({now}): {}", started.stderr.trim()),
                    repair,
                ),
                Err(reason) => unchecked(
                    "unit",
                    unit,
                    format!("{unit} was {state} and was started, then {reason}"),
                    repair,
                ),
            });
        }
        for timer in &config.timers {
            let mut problem = match timer_problem(host, timer) {
                Err(reason) => {
                    findings.push(unchecked("timer", &timer.unit, reason, Value::Null));
                    continue;
                }
                Ok(None) => {
                    // Seen keeping its schedule: any stop episode for it has ended.
                    timer_stopped_noted.remove(&timer.unit);
                    findings.push(match service_failure(host, timer) {
                        Err(reason) => unchecked("timer", &timer.unit, reason, Value::Null),
                        // The service-failure fact stays failing, with
                        // the timer's pin beside it (#1422).
                        Ok(failure) => {
                            let (ok, detail) = match failure {
                                Some(failure) => (false, failure),
                                None => (true, "keeps its schedule".to_owned()),
                            };
                            pin_fact_finding(
                                "timer",
                                &timer.unit,
                                ok,
                                detail,
                                pin_for(registry, &timer.unit),
                                pin_noted,
                                options.check_only,
                            )
                        }
                    });
                    continue;
                }
                Ok(Some(problem)) => problem,
            };
            // A timer restart is itself a start of its service
            // (#1422): systemd.timer(5) has a Persistent=true calendar
            // timer trigger a missed service immediately on
            // activation. So a schedule-broken timer's Triggers is
            // resolved here, before any pin read, as timer_problem
            // already resolved a stale timer's; an operator-stopped
            // timer is never repaired and needs none.
            let mut triggers_error = None;
            if problem.kind == TimerProblemKind::ScheduleBroken {
                match triggered_service(host, timer) {
                    Ok(service) => problem.service = service,
                    Err(reason) => triggers_error = Some(reason),
                }
            }
            // That service's exit status, read before the pin for the
            // same reason Triggers is (#3094 bridge-herdr-path, #1422).
            // Both repairs below can start it — the timer restart
            // through a Persistent catch-up, and the direct start when
            // the schedule stays broken — so neither may run while it
            // sits at 78. Only a schedule-broken timer asks, because
            // `timer_problem` already reports a failed service rather
            // than calling its timer stale, and an operator-stopped
            // timer repairs nothing.
            let config_failure = if problem.kind == TimerProblemKind::ScheduleBroken {
                problem
                    .service
                    .as_deref()
                    .map(|service| service_config_failure(host, service))
            } else {
                None
            };
            // Pins before check-only, operator-stopped noting and the
            // cooldown (#1422): a pinned stopped timer does not consume
            // its #1277 report, and no held pin spends timer_repaired_at.
            // The timer's own pin first, so it holds even when Triggers
            // could not be read, then the resolved service's, held
            // under the timer subject and never restarted around.
            let gate = match pin_for(registry, &timer.unit) {
                Ok(Some(pin)) => Ok(Some((timer.unit.clone(), pin))),
                Ok(None) if triggers_error.is_some() => Ok(None),
                Ok(None) => match &problem.service {
                    Some(service) => {
                        pin_for(registry, service).map(|pin| pin.map(|pin| (service.clone(), pin)))
                    }
                    None => Ok(None),
                },
                Err(error) => Err(error),
            };
            match gate {
                Ok(Some((pinned_unit, pin))) => {
                    findings.push(held_finding(
                        "timer",
                        &timer.unit,
                        &problem.detail,
                        &pinned_unit,
                        &pin,
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Err(error) => {
                    findings.push(invalid_pin_finding(
                        "timer",
                        &timer.unit,
                        format!("{}; nothing repaired, invalid pin", problem.detail),
                        &error,
                        Value::Null,
                        pin_noted,
                        options.check_only,
                    ));
                    continue;
                }
                Ok(None) => {}
            }
            // No restart on the assumption there is no service
            // (#1422). Triggers giving no usable answer is
            // could-not-check, pin state kept. An answer naming no
            // one checkable unit -- empty, as real systemd answers a
            // not-found timer, or several or malformed units, which
            // triggered_service filters out -- proves no pin can be
            // checked, so the confirmed problem stays failing and
            // alerting, unrepaired and with no cooldown spent. A
            // stale timer with no resolved service is the same case,
            // not a timer restart.
            if let Some(reason) = triggers_error {
                findings.push(unchecked(
                    "timer",
                    &timer.unit,
                    format!("{}; not restarted: {reason}", problem.detail),
                    Value::Null,
                ));
                continue;
            }
            forget_pin(pin_noted, "timer", &timer.unit, options.check_only);
            if problem.kind != TimerProblemKind::StoppedByOperator && problem.service.is_none() {
                findings.push(finding(
                    "timer",
                    &timer.unit,
                    false,
                    format!(
                        "{}; not restarted, Triggers names no checkable unit",
                        problem.detail
                    ),
                    Value::Null,
                ));
                continue;
            }
            // Exit 78 holds the whole timer repair, on a check-only
            // pass too, and spends no cooldown (#3094
            // bridge-herdr-path): once an operator fixes the service
            // and starts it, the next pass can repair the timer at once
            // instead of waiting out a window nothing used. A pin above
            // still decided first, held or invalid.
            match config_failure {
                Some(Err(reason)) => {
                    findings.push(unchecked(
                        "timer",
                        &timer.unit,
                        format!("{}; not restarted: {reason}", problem.detail),
                        Value::Null,
                    ));
                    continue;
                }
                Some(Ok(Some(result))) => {
                    let service = problem
                        .service
                        .as_deref()
                        .expect("a judged service was resolved");
                    findings.push(finding(
                        "timer",
                        &timer.unit,
                        false,
                        format!(
                            "{}; the watch does not restart the timer or start {service}: {}",
                            problem.detail,
                            config_failure_detail(service, &result)
                        ),
                        Value::Null,
                    ));
                    continue;
                }
                Some(Ok(None)) | None => {}
            }
            if options.check_only {
                findings.push(finding(
                    "timer",
                    &timer.unit,
                    false,
                    problem.detail.clone(),
                    Value::Null,
                ));
                continue;
            }
            // A timer an operator stopped is never started (#1277): report it once per
            // stop episode, then carry the cooldown suppression until it is seen active
            // again, so neither stderr nor the coordinator alert repeats.
            if problem.kind == TimerProblemKind::StoppedByOperator {
                let mut row = finding(
                    "timer",
                    &timer.unit,
                    false,
                    problem.detail.clone(),
                    Value::Null,
                );
                row["operator_stopped"] = json!(true);
                if !timer_stopped_noted.insert(timer.unit.clone()) {
                    row["cooldown"] = json!(true);
                }
                findings.push(row);
                continue;
            }
            timer_stopped_noted.remove(&timer.unit);
            // One repair per timer per max_age window (#961): after a start, the service's
            // success timestamp has a full window to move before the timer is kicked again, and
            // a timer that has never run gets exactly one start, not one per pass.
            if let Some(last_repair) = timer_repaired_at
                .get(&timer.unit)
                .filter(|last| host.now() - *last < timer.max_age_seconds as f64)
            {
                let mut row = finding(
                "timer",
                &timer.unit,
                false,
                format!(
                    "{}; repair on cooldown (last repaired {:.0} seconds ago, one repair per {} second window)",
                    problem.detail,
                    host.now() - last_repair,
                    timer.max_age_seconds
                ),
                Value::Null,
            );
                row["cooldown"] = json!(true);
                findings.push(row);
                continue;
            }
            timer_repaired_at.insert(timer.unit.clone(), host.now());
            let mut repair: Vec<String> = Vec::new();
            match problem.kind {
                TimerProblemKind::ScheduleBroken => {
                    let _ = systemctl(host, "restart", &timer.unit);
                    repair.push(format!("systemctl --user restart {}", timer.unit));
                }
                // The service timer_problem resolved; no resolved
                // service was refused above, never a restart (#1422).
                TimerProblemKind::Stale => {
                    if let Some(service) = &problem.service {
                        let _ = systemctl(host, "start", service);
                        repair.push(format!("systemctl --user start {service}"));
                    }
                }
                // Handled above: a stopped timer is reported, never started (#1277).
                TimerProblemKind::StoppedByOperator => {}
            }
            let mut remaining = timer_problem(host, timer);
            if problem.kind == TimerProblemKind::ScheduleBroken && matches!(remaining, Ok(Some(_)))
            {
                // A timer whose only trigger counts from its service's last run has no base until
                // that service runs once in this service manager. The
                // service the pin gate already resolved and cleared
                // (#1422), never a second Triggers query.
                if let Some(service) = &problem.service {
                    let _ = systemctl(host, "start", service);
                    repair.push(format!("systemctl --user start {service}"));
                    remaining = timer_problem(host, timer);
                }
            }
            let remaining = match remaining {
                Ok(None) => service_failure(host, timer).map(|failure| {
                    failure.map(|detail| TimerProblem {
                        detail,
                        kind: TimerProblemKind::Stale,
                        service: None,
                    })
                }),
                other => other,
            };
            findings.push(match remaining {
                Ok(None) => finding(
                    "timer",
                    &timer.unit,
                    true,
                    format!("{}; repaired", problem.detail),
                    json!({"actions": repair}),
                ),
                Ok(Some(still)) => finding(
                    "timer",
                    &timer.unit,
                    false,
                    still.detail,
                    json!({"actions": repair}),
                ),
                Err(reason) => unchecked(
                    "timer",
                    &timer.unit,
                    format!(
                        "{}; repaired with {}, then {reason}",
                        problem.detail,
                        repair.join(" && ")
                    ),
                    json!({"actions": repair}),
                ),
            });
        }
        // Report-only (#3072, #3083): see `daily_turnover_findings`.
        // The entry is fresh; the source-age bound is this watch's
        // startup configuration, as every other watch setting is.
        findings.extend(daily_turnover_findings(
            host,
            registry,
            crate::subagents::local_hostname().as_deref(),
            config.daily_turnover_source_max_age_seconds,
        ));
    }
    let project = registry.parent().unwrap_or(registry);
    // Any wrkslots command remounts, so a check-only pass leaves slot images alone.
    if !duties.slot_images {
        findings.push(skipped("slot_images"));
    } else if check_slot_images && !options.check_only {
        // The same checks restore runs (#3328 review): the restore
        // project, plus every project a desired lane records, each
        // through the manager that lane settled on. A shell-only
        // pin is reachable here even when the registry resolved no
        // manager at all, which is when an unmounted slot would
        // otherwise wait for the next restore. A check nobody could
        // run for want of any manager stays silent, as a registry
        // with no manager always has; a refused pin is a finding,
        // because a lane stands behind it.
        let boxed = slot_agents(
            registry,
            &registered_names(registry).unwrap_or_default(),
            config,
            options.wrkslots.as_deref(),
        );
        let checks: Vec<SlotImageCheck> =
            slot_image_checks(host, &boxed, project, options.wrkslots.as_deref())
                .into_iter()
                .filter(|check| check.manager != SlotManager::Missing)
                .collect();
        let alone = checks.len() == 1;
        for check in checks {
            // One check keeps the subject alerts have always keyed
            // on; several name their own, or one project's failure
            // would silence another's for the hour.
            let subject = if alone {
                "wrkslots".to_owned()
            } else {
                match &check.manager {
                    SlotManager::Found(manager) => {
                        format!("{} in {}", manager.display(), check.project.display())
                    }
                    SlotManager::Refused(reason) => {
                        format!("refused pin in {}: {reason}", check.project.display())
                    }
                    SlotManager::Missing => unreachable!("missing checks were filtered out"),
                }
            };
            let ok = check.row["action"] == "ran";
            findings.push(finding(
                "slot-images",
                &subject,
                ok,
                describe_slot_images(&check.row),
                check.row,
            ));
        }
    }
    if !duties.restore_check {
        findings.push(skipped("restore_check"));
    } else if let Ok(boot_id) = host.boot_id() {
        // #1405: a completed report from an earlier epoch of this boot
        // (before a user-manager restart) does not count as restored.
        let epoch = RestoreEpoch {
            boot_id: boot_id.clone(),
            user_manager: host.user_manager_id(),
        };
        let report_state = boot_report_state(registry, config, &epoch, host.user_manager_started());
        let early = host
            .boot_time()
            .is_some_and(|boot| host.now() - (boot as f64) < RESTORE_GRACE_SECONDS as f64);
        if config.coordinator.is_some() {
            // An unprovable pre-epoch report is said distinctly and never
            // alarmed: alarming every pass until someone forces a restore
            // (and its notices) helps nobody (#1426).
            let (ok, detail, missing): (bool, String, bool) = match &report_state {
                BootReportState::Completed(_) => {
                    (true, "this boot's restore completed".to_owned(), false)
                }
                BootReportState::Incomplete((path, report)) => (
                    false,
                    format!(
                        "restore report for this boot is incomplete ({}): {}",
                        path.display(),
                        incomplete_reason(report)
                    ),
                    false,
                ),
                BootReportState::PredatesKeying(path) => (
                    true,
                    format!(
                        "report predates epoch keying ({}); cannot prove it for this epoch",
                        path.display()
                    ),
                    false,
                ),
                BootReportState::Missing if early => (
                    true,
                    "boot is recent; restore may still run".to_owned(),
                    false,
                ),
                BootReportState::Missing if !herdr_up => (
                    false,
                    "unchecked: no restore report for this boot; Herdr is down".to_owned(),
                    false,
                ),
                BootReportState::Missing => {
                    let manager = ManagedAgents::new(client, registry);
                    let absent = manager.as_ref().map_err(|e| e.to_string()).and_then(|m| {
                        desired_missing(registry, config, &|name| {
                            m.revive(name, true, None, Duration::from_secs(30))
                                .is_ok_and(|plan| {
                                    plan["action"] == "skip"
                                        && plan["reason"].as_str()
                                            == Some("recorded harness process is alive")
                                })
                        })
                        .map_err(|e| e.to_string())
                    });
                    match absent {
                        Ok((absent, promotion)) if absent.is_empty() && promotion.is_empty() => (
                            true,
                            "no restore report for this boot, but every desired agent is live"
                                .to_owned(),
                            false,
                        ),
                        Ok((absent, promotion)) if absent.is_empty() => (
                            false,
                            format!(
                                "unchecked: no restore report; launch_failed needs promotion: {}",
                                promotion.join(", ")
                            ),
                            false,
                        ),
                        Ok((absent, _)) => (
                            false,
                            format!(
                                "no completed restore report for this boot; missing: {}",
                                absent.join(", ")
                            ),
                            true,
                        ),
                        Err(error) => (
                            false,
                            format!("unchecked: no restore report for this boot: {error}"),
                            false,
                        ),
                    }
                }
            };
            let mut row = if detail.starts_with("unchecked:") {
                unchecked("restore", &boot_id, detail.clone(), Value::Null)
            } else {
                finding("restore", &boot_id, ok, &detail, Value::Null)
            };
            if missing {
                row["missing_restore_report"] = json!(true);
            }
            findings.push(row);
        }
    }
    // Queued prompts must not sit parked (#804 agentctl-queue-only-drain): a
    // queue-only prompt is typed by this pass — at once for an idle agent, at the
    // next tool boundary for a working Muse or Claude Code agent — and one
    // still pending past the stale threshold is a finding naming its age, as
    // is a claim past the inflight bound or one the pass couldn't judge
    // (#1434).
    // The re-pin inside is record maintenance, not a duty; only typing/stale
    // reporting (the drain loop) is gated by queue_drain.
    if !duties.queue_drain {
        findings.push(skipped("queue_drain"));
    }
    if herdr_up {
        if let Ok(manager) = ManagedAgents::new(client, registry) {
            // R1b on the watch pass too: a harness hand-restarted in its
            // recorded pane with its recorded session is re-pinned here,
            // not only when someone sends to it.
            if !options.check_only {
                for name in crate::subagents::restore_agent_names(registry) {
                    if manager.auto_repin_resumed(&name) {
                        findings.push(finding(
                            "repin",
                            &name,
                            true,
                            "re-pinned a hand-restarted harness in its recorded pane",
                            Value::Null,
                        ));
                    }
                }
            }
            let now_millis = (host.now() * 1000.0) as u64;
            for row in if duties.queue_drain {
                manager.drain_pending(
                    options.queue_stale,
                    options.check_only,
                    now_millis,
                    crate::agent_watch::watch_agents_state_dir(&options.agent_watch_state_dir)
                        .map(std::sync::Arc::from),
                )
            } else {
                Vec::new()
            } {
                findings.push(queue_finding(row, options.check_only));
            }
        }
    }

    // A headless coordinator answers for itself (#3328), so a down
    // Herdr doesn't silence the one finding that says whether the team
    // still has a coordinator.
    if let Some(name) = config
        .coordinator
        .as_deref()
        .filter(|name| herdr_up || record_is_headless(registry, name))
    {
        if let Ok(manager) = ManagedAgents::new(client, registry) {
            let plan = manager.revive(name, true, None, Duration::from_secs(30));
            let alive = plan.as_ref().is_ok_and(|plan| {
                plan["action"] == "skip"
                    && plan["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("alive"))
            });
            findings.push(finding(
                "coordinator",
                name,
                alive,
                match &plan {
                    Ok(plan) if alive => "harness alive".to_owned(),
                    Ok(plan) => format!(
                        "{}: {}",
                        plan["action"].as_str().unwrap_or("?"),
                        plan["reason"].as_str().unwrap_or("dead")
                    ),
                    Err(error) => error.to_string(),
                },
                Value::Null,
            ));
        }
    }
    // Muse's plugin-hooks trust dialog (#1932): a managed Muse lane of
    // this registry parked at the exact dialog is answered per the
    // registry's policy; the manager re-reads the pane and re-verifies
    // the dialog before any keypress, and other registries' and
    // unmanaged panes are never touched.
    if herdr_up {
        if let Ok(manager) = ManagedAgents::new(client, registry) {
            for name in agent_queue::registry::names(registry).unwrap_or_default() {
                if options.check_only {
                    continue;
                }
                match manager.answer_hooks_trust_if_dialog(&name) {
                    Ok(Some(detail)) => {
                        eprintln!("agentctl watch: hooks trust: {detail}");
                        findings.push(finding("hooks_trust", &name, true, detail, Value::Null));
                    }
                    Ok(None) => {}
                    Err(error) => findings.push(finding(
                        "hooks_trust",
                        &name,
                        false,
                        error.to_string(),
                        Value::Null,
                    )),
                }
            }
        }
    }
    // Half-duty detection (#1145, config-level only in Phase 1: unit presence
    // is not probed beyond what the blocks above already query).
    if !(duties.unit_repair && duties.notify) {
        let missing: Vec<&str> = ["unit_repair", "notify"]
            .into_iter()
            .filter(|d| !duties.enabled(d))
            .collect();
        findings.push(json!({"check": "duties", "subject": "repair-notify-pair", "ok": Value::Null,
            "warning": "half-duty",
            "detail": format!("repair-notify pair incomplete: missing {} (config-level check; unit presence not probed); remedy: set the missing duty true under duties in {WATCH_CONFIG_FILE} or pass --duty NAME=on", missing.join(", ")),
            "repair": Value::Null}));
    }
    findings
}

fn health_path(options: &WatchOptions) -> Option<PathBuf> {
    options
        .state_dir
        .clone()
        .or_else(default_watch_state_dir)
        .map(|dir| dir.join("health.json"))
}

/// The watch state directory a watch with no `--state-dir` writes
/// (#2878: runner detection reads the same default the keeper unit
/// runs with).
pub fn default_watch_state_dir() -> Option<PathBuf> {
    default_report_dir().and_then(|dir| dir.parent().map(|parent| parent.join("watch")))
}

/// The default watch health file (#2878).
pub fn default_watch_health_path() -> Option<PathBuf> {
    default_watch_state_dir().map(|dir| dir.join("health.json"))
}

/// Report a missing restore report once per boot in this watch process
/// (#2018): the first failing row for a boot stays failing, later rows for
/// the same boot become a suppressed non-alerting row. In memory only, so
/// a watch restart may report it once more.
fn apply_restore_missing_once(
    findings: &mut [Value],
    noted: &mut std::collections::BTreeSet<String>,
) {
    for row in findings.iter_mut() {
        if row["check"] != "restore" || row["missing_restore_report"] != true {
            continue;
        }
        let boot = row["subject"].as_str().unwrap_or("").to_owned();
        if noted.insert(boot) {
            continue;
        }
        row["ok"] = Value::Null;
        row["detail"] =
            json!("no completed restore report for this boot (already reported for this boot)");
        row["suppressed"] = json!("reported-once-this-boot");
        row["skipped"] = json!("already-reported-this-boot");
    }
}

/// The `alerted` key prefix of a duplicate notice (#2807); the key goes on
/// with the workspace, tab, pane and agent, space-separated.
const DUPLICATE_NOTICE: &str = "duplicate-notice:";

/// One notice to the coordinator the first time each duplicate of one of
/// our agents is seen outside the registry's workspace (#2807), gated
/// like [`alert`] by the caller. The dedupe lives in `alerted` under
/// [`DUPLICATE_NOTICE`] keys: a key is recorded only after a send that did
/// not fail, so a failed send or a coordinator that cannot hear retries
/// next pass; it stays while the duplicate persists, so nothing repeats,
/// across a watch restart too; and it is removed only when a successful
/// global pane listing no longer shows its pane. Each notice carries its
/// own message id. Returns how many notices were delivered.
fn notify_new_duplicates<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    findings: &[Value],
    alerted: &mut BTreeMap<String, f64>,
) -> usize {
    let now = host.now();
    if let Ok(panes) = client.panes() {
        prune_duplicate_notices(alerted, &panes);
    }
    let coordinator_alive = findings
        .iter()
        .any(|row| row["check"] == "coordinator" && row["ok"] == true);
    let Some(name) = config.coordinator.as_deref().filter(|_| coordinator_alive) else {
        return 0;
    };
    let mut delivered = 0;
    for (index, (key, text)) in duplicate_notices(findings, alerted).into_iter().enumerate() {
        let message_id = format!("watch-duplicate-{}-{index}", (now * 1000.0) as u64);
        let sent = ManagedAgents::new(client, registry).and_then(|manager| {
            manager.send_identified(
                name,
                &text,
                DrainOptions {
                    ready_timeout: Duration::from_secs(30),
                    deliver_while_working: true,
                    ..DrainOptions::of_kind(SendKind::WatcherNotice)
                },
                Some(&message_id),
                None,
            )
        });
        if sent.is_ok() {
            alerted.insert(key, now);
            delivered += 1;
        }
    }
    delivered
}

/// The `(dedupe key, notice text)` of every duplicate row in `findings`
/// that `alerted` does not already hold (#2807).
fn duplicate_notices(findings: &[Value], alerted: &BTreeMap<String, f64>) -> Vec<(String, String)> {
    findings
        .iter()
        .filter_map(|row| row.get("duplicate"))
        .map(|duplicate| {
            let field = |key: &str| duplicate[key].as_str().unwrap_or_default().to_owned();
            (
                format!(
                    "{DUPLICATE_NOTICE} {} {} {} {}",
                    field("workspace_id"),
                    field("tab_id"),
                    field("pane_id"),
                    field("agent")
                ),
                format!(
                    "[agentctl watch] duplicate of {} outside the registry's workspace: \
                     {} {} {} (reported, not acted on)",
                    field("agent"),
                    field("workspace_id"),
                    field("tab_id"),
                    field("pane_id")
                ),
            )
        })
        .filter(|(key, _)| !alerted.contains_key(key))
        .collect()
}

/// Forget every duplicate-notice key whose pane a successful global pane
/// listing `panes` no longer shows (#2807); other keys are untouched.
fn prune_duplicate_notices(alerted: &mut BTreeMap<String, f64>, panes: &[crate::client::Pane]) {
    alerted.retain(|key, _| {
        let mut words = key.split(' ');
        if words.next() != Some(DUPLICATE_NOTICE) {
            return true;
        }
        let pane = words.nth(2).unwrap_or_default();
        panes.iter().any(|candidate| candidate.pane_id == pane)
    });
}

/// Tell the coordinator about failing findings, each at most once an hour, when it can hear.
fn alert<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    findings: &[Value],
    alerted: &mut BTreeMap<String, f64>,
) -> Value {
    let now = host.now();
    let due = findings
        .iter()
        .filter(|row| row["ok"] == false)
        // A stopped timer's later passes in the same episode are not new reports
        // (#1277): only its first, un-cooldowned row may alert.
        .filter(|row| row["operator_stopped"] != true || row["cooldown"] != true)
        .filter(|row| {
            let key = format!(
                "{}:{}",
                row["check"].as_str().unwrap_or(""),
                row["subject"].as_str().unwrap_or("")
            );
            alerted
                .get(&key)
                .is_none_or(|last| now - last >= REALERT_SECONDS)
        })
        .collect::<Vec<_>>();
    if due.is_empty() {
        return json!({"sent": false, "reason": "nothing new to report"});
    }
    let coordinator_alive = findings
        .iter()
        .any(|row| row["check"] == "coordinator" && row["ok"] == true);
    let Some(name) = config.coordinator.as_deref().filter(|_| coordinator_alive) else {
        return json!({"sent": false, "reason": "the coordinator cannot hear: Herdr is down, it is dead, or none is configured"});
    };
    let lines = due
        .iter()
        .map(|row| {
            format!(
                "- {} {}: {}",
                row["check"].as_str().unwrap_or("?"),
                row["subject"].as_str().unwrap_or("?"),
                row["detail"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>();
    let text = format!(
        "[agentctl watch] {} problem(s) it could not repair:\n{}",
        due.len(),
        lines.join("\n")
    );
    let message_id = format!("watch-{}", now as u64);
    let result = ManagedAgents::new(client, registry).and_then(|manager| {
        manager.send_identified(
            name,
            &text,
            DrainOptions {
                ready_timeout: Duration::from_secs(30),
                deliver_while_working: true,
                ..DrainOptions::of_kind(SendKind::WatcherNotice)
            },
            Some(&message_id),
            None,
        )
    });
    for row in &due {
        let key = format!(
            "{}:{}",
            row["check"].as_str().unwrap_or(""),
            row["subject"].as_str().unwrap_or("")
        );
        alerted.insert(key, now);
    }
    match result {
        Ok(result) => {
            json!({"sent": true, "message_id": message_id, "outcome": json!(result)["outcome"]})
        }
        Err(error) => json!({"sent": false, "message_id": message_id, "reason": error.to_string()}),
    }
}

/// Run the watch: one pass with `once`, otherwise one pass per interval until termination is
/// requested (`Host::terminated`), when it answers the last pass's health. A pass in progress
/// finishes, its waits cut short; no other starts (#909 watch-sigterm-stop).
/// One claimed pane in a hygiene pass: agent name and its tab.
type ClaimedTab = (String, Option<String>);

/// One viewer tab claimed in a hygiene pass (#1225 workspace-goal-reconciler,
/// Phase 1): the agent it views. A headless agent has no pane, so its
/// `tail --follow` or console tab is claimed by tab alone and ranked with
/// the agent it views.
type ViewerTab = String;

/// Whether a record's viewer claim on `viewer` counts for ordering
/// in workspace `own`, by the bring-forward verified-claim rule: the
/// record's workspace is `own`, or it records no workspace and the
/// viewer tab names `own`. A stale record naming another workspace's
/// tab as its viewer ranks nothing.
fn viewer_claim_counts(status: &Value, viewer: &str, own: Option<&str>) -> bool {
    let Some(own) = own else {
        return false;
    };
    match status["workspace_id"].as_str() {
        Some(workspace) => workspace == own,
        None => viewer.split(':').next() == Some(own),
    }
}

/// `name`'s ordering key, or the worker key a name the key map does
/// not hold ranks by (as [`ranked_entries`] ranks it): a missing key
/// must never sort as the strongest claim.
fn order_key_of(
    keys: &BTreeMap<String, crate::tab_order::OrderKey>,
    name: &str,
) -> crate::tab_order::OrderKey {
    keys.get(name)
        .cloned()
        .unwrap_or_else(|| crate::tab_order::OrderKey {
            class: crate::tab_order::CLASS_WORKER,
            transitive: 0,
            seat: 0,
            name: name.to_owned(),
        })
}

/// Record `name`'s verified viewer claim on `viewer`, keeping the
/// strongest key among verified claims of that kind (as bring-forward
/// keeps it), so a later weaker claimant cannot replace an earlier
/// stronger one and downgrade the tab.
fn keep_strongest_viewer(
    viewer_tabs: &mut BTreeMap<String, ViewerTab>,
    keys: &BTreeMap<String, crate::tab_order::OrderKey>,
    viewer: &str,
    name: &str,
) {
    match viewer_tabs.get(viewer) {
        Some(held) if order_key_of(keys, held) <= order_key_of(keys, name) => {}
        _ => {
            viewer_tabs.insert(viewer.to_owned(), name.to_owned());
        }
    }
}

/// Record `name`'s verified seat claim on `pane` (its tab `tab`),
/// keeping the strongest key among the pane's verified claimants —
/// the seat-claim mirror of [`keep_strongest_viewer`], so a stale
/// claimant naming the pane later cannot overwrite the coordinator
/// that holds it and downgrade its tab.
fn keep_strongest_claim(
    claimed: &mut BTreeMap<String, ClaimedTab>,
    keys: &BTreeMap<String, crate::tab_order::OrderKey>,
    pane: &str,
    name: &str,
    tab: Option<String>,
) {
    match claimed.get(pane) {
        Some((held, _)) if order_key_of(keys, held) <= order_key_of(keys, name) => {}
        _ => {
            claimed.insert(pane.to_owned(), (name.to_owned(), tab));
        }
    }
}

/// The ranked tab entries of one workspace for [`hygiene_pass`]: each tab
/// in `order` with the ordering key it sorts by (#2950
/// agentctl-tab-ordering-policy, `keys` by agent name). A tab claimed by
/// an agent's pane ranks as that agent; a viewer tab with no pane claim
/// ranks as the agent it views (so a designated coordinator's console
/// tab ranks as the coordinator); anything else is unmanaged and sorts
/// last by label.
fn ranked_entries(
    order: &[String],
    claimed: &BTreeMap<String, ClaimedTab>,
    viewer_tabs: &BTreeMap<String, ViewerTab>,
    labels: &BTreeMap<String, String>,
    keys: &BTreeMap<String, crate::tab_order::OrderKey>,
) -> Vec<(String, crate::tab_order::OrderKey)> {
    let key_of = |name: &str| order_key_of(keys, name);
    order
        .iter()
        .map(|tab| {
            let lane = claimed
                .values()
                .find(|(_, lane_tab)| lane_tab.as_deref() == Some(tab.as_str()));
            match lane {
                Some((name, _)) => (tab.clone(), key_of(name)),
                None => match viewer_tabs.get(tab) {
                    Some(name) => (tab.clone(), key_of(name)),
                    None => (
                        tab.clone(),
                        crate::tab_order::unmanaged_key(labels.get(tab).map_or("", String::as_str)),
                    ),
                },
            }
        })
        .collect()
}

/// The #2950 ordering keys of one census's records, derived exactly
/// as [`hygiene_pass`] derives them: `ordering_facts_with_designated`
/// with this config's coordinator, keyed by every census record name.
/// The hygiene pass and the read-only tabs check share this
/// derivation (through [`census_ranked_entries`]), so the two rank
/// tabs alike.
fn census_order_keys<A: ManagedApi + ?Sized>(
    census: &Census,
    manager: &ManagedAgents<'_, A>,
    config: &RestoreConfig,
) -> BTreeMap<String, crate::tab_order::OrderKey> {
    manager
        .ordering_facts_with_designated(config.coordinator.as_deref())
        .key_map(&census.statuses.keys().cloned().collect::<Vec<String>>())
}

/// The verified pane claims and viewer tabs of one census (#2878: the
/// one derivation the hygiene pass's ordering and the read-only tabs
/// check share, so the two rank tabs alike), under the #2950 ordering
/// keys in `keys`. Seat claims are read off the pane facts, not the
/// statuses: a pane's verified claimants are the records
/// `claim_verified` accepts for that pane, and among them the
/// strongest ordering key holds the seat, on the tab the pane
/// actually sits in, so a stale record naming the same pane later in
/// name order cannot overwrite the coordinator that holds it. Only a
/// verified viewer claim counts (see [`viewer_claim_counts`]), and
/// among verified claims on one tab the strongest key counts (the
/// bring-forward rule), so a stale claimant cannot downgrade the tab
/// by naming it later. Ordering claims count only verified claims
/// (#1971 cold review): a stale record naming another team's pane
/// must not rename or reorder that team's tabs.
fn claimed_and_viewer_tabs(
    census: &Census,
    keys: &BTreeMap<String, crate::tab_order::OrderKey>,
    own: Option<&str>,
) -> (BTreeMap<String, ClaimedTab>, BTreeMap<String, ViewerTab>) {
    let mut claimed: BTreeMap<String, ClaimedTab> = BTreeMap::new();
    let mut viewer_tabs: BTreeMap<String, ViewerTab> = BTreeMap::new();
    for fact in &census.pane_facts {
        for agent in census
            .agents
            .iter()
            .filter(|agent| crate::tabs::claim_verified(fact, agent))
        {
            keep_strongest_claim(
                &mut claimed,
                keys,
                &fact.pane_id,
                &agent.name,
                Some(fact.tab_id.clone()),
            );
        }
    }
    for (name, status) in &census.statuses {
        // A headless record may name a viewer tab (#1225 Phase 1): that
        // tab ranks with the agent, and no pane id is claimed or changed.
        if let Some(viewer) = status["viewer_tab_id"].as_str() {
            if viewer_claim_counts(status, viewer, own) {
                keep_strongest_viewer(&mut viewer_tabs, keys, viewer, name);
            }
        }
    }
    (claimed, viewer_tabs)
}

/// The ranked tab entries of one census's own workspace in `order`
/// (#2878): [`ranked_entries`] fed with the census's verified claims
/// and labels and the #2950 ordering keys from [`census_order_keys`],
/// the same derivation the hygiene pass ranks by.
fn census_ranked_entries<A: ManagedApi + ?Sized>(
    census: &Census,
    manager: &ManagedAgents<'_, A>,
    config: &RestoreConfig,
    order: &[String],
) -> Vec<(String, crate::tab_order::OrderKey)> {
    let keys = census_order_keys(census, manager, config);
    let (claimed, viewer_tabs) =
        claimed_and_viewer_tabs(census, &keys, census.evidence.own_workspace.as_deref());
    ranked_entries(order, &claimed, &viewer_tabs, &census.labels_by_tab, &keys)
}

/// Soft budget for the expensive part of one pane census (#1971
/// agentctl-tabs-scheduled-hygiene): the idle-shell proof and screen read
/// of unclaimed panes. Each Herdr call is already bounded on its own
/// (30 s control timeout, 5 s tab-socket timeout), but a census multiplies
/// those bounds by the pane count — the 77-record `tabs --dry-run` that
/// appeared to hang for over a minute was spending seconds per pane on
/// stable-identity observation inside the idle-shell proof, for claimed
/// panes whose verdict never uses it. Claimed panes therefore skip the
/// proof and the screen read, one `pane get` serves both cwd and
/// foreground, and panes past the budget are reported unprobed —
/// `idle_shell: None`, composer holding text — so they are kept, never
/// closed on missing evidence. The one claimed class whose verdict does
/// use the proof is a running headless agent's viewer (#2791): its
/// panes are probed last, inside the same budget and with no screen
/// read, so they can never truncate the closes census, and a viewer
/// the budget never reaches stays unproven.
const CENSUS_BUDGET: Duration = Duration::from_secs(60);

/// How far one census's expensive probes may go: the production wall-clock
/// budget, or a fixed number of probes, which makes a truncated census
/// deterministic in tests (#2807).
#[derive(Clone, Copy, Debug)]
pub(crate) enum CensusLimit {
    /// Stop probing once this much time has passed.
    Budget(Duration),
    /// Stop after this many probes.
    Probes(usize),
}

/// The hook production passes as [`HygieneSeams::before_act`]: nothing.
fn no_hook(_action: &crate::tabs::TabAction) {}

/// A test-only hook run just before restore's tidy acts on a pane.
#[cfg(test)]
pub(crate) type TidyHook = Option<Box<dyn Fn(&str)>>;

#[cfg(test)]
thread_local! {
    /// Test-only hook run just before restore's tidy acts on a pane (#2807).
    pub(crate) static TIDY_BEFORE_ACT: std::cell::RefCell<TidyHook> =
        std::cell::RefCell::new(None);
}

/// Run the test-only tidy hook for `pane`, when a test set one; nothing in
/// production.
fn tidy_before_act(_pane: &str) {
    #[cfg(test)]
    TIDY_BEFORE_ACT.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook(_pane);
        }
    });
}

/// Seams for one hygiene pass or listing (#2807): the census limit, the
/// probe-rotation seed, and a hook run just before each action, so tests
/// change the world between plan and act without sleeping. Production
/// uses [`HygieneSeams::production`].
pub(crate) struct HygieneSeams<'a> {
    /// How far the census's probes may go.
    pub(crate) limit: CensusLimit,
    /// The probe-rotation seed; `None` seeds from the clock.
    pub(crate) seed: Option<u64>,
    /// Runs just before each action of a pass.
    pub(crate) before_act: &'a dyn Fn(&crate::tabs::TabAction),
}

impl HygieneSeams<'static> {
    /// The production seams: the wall-clock budget, a clock seed, no hook.
    pub(crate) fn production() -> Self {
        Self {
            limit: CensusLimit::Budget(CENSUS_BUDGET),
            seed: None,
            before_act: &no_hook,
        }
    }
}

/// The probe budget one census spends (#2807): every expensive read
/// (an idle-shell proof with its screen read, a record pane's `pane get`,
/// a tab report, a running headless viewer's idle-shell proof) spends
/// one unit of [`CensusLimit`].
struct CensusBudget {
    started: Instant,
    limit: CensusLimit,
    used: usize,
}

impl CensusBudget {
    fn new(limit: CensusLimit) -> Self {
        Self {
            started: Instant::now(),
            limit,
            used: 0,
        }
    }

    /// Spend one unit; `false` once the budget is exhausted.
    fn spend(&mut self) -> bool {
        let exhausted = match self.limit {
            CensusLimit::Budget(budget) => self.started.elapsed() > budget,
            CensusLimit::Probes(most) => self.used >= most,
        };
        if !exhausted {
            self.used += 1;
        }
        !exhausted
    }
}

/// Whether `fact` sits in a running headless agent's recorded viewer
/// tab (#2791), verified claim or not: a headless record usually names
/// no workspace, so its viewer claim rarely verifies, and the tab a
/// record names is still the viewer path's to judge.
fn running_headless_viewer_pane(
    fact: &crate::tabs::PaneFacts,
    agents: &[crate::tabs::AgentFacts],
) -> bool {
    agents.iter().any(|agent| {
        agent.headless
            && agent.lifecycle == "running"
            && agent.viewer_tab_id.as_deref() == Some(fact.tab_id.as_str())
    })
}

/// Whether any record names `fact`'s tab as its viewer (#2791): such a
/// pane is never closed, so it never pays an unclaimed probe; only a
/// running headless viewer's panes are probed, and then as viewers.
fn recorded_viewer_pane(fact: &crate::tabs::PaneFacts, agents: &[crate::tabs::AgentFacts]) -> bool {
    agents
        .iter()
        .any(|agent| agent.viewer_tab_id.as_deref() == Some(fact.tab_id.as_str()))
}

/// Build the pane facts of one census. Only panes in `probe_workspace`
/// pay for the idle-shell proof and the screen read, and only unclaimed
/// ones in no recorded viewer tab; every other pane is kept
/// (`idle_shell: None`, composer holding text), the viewers to be
/// probed last by [`gather_census`]. Returns the facts, whether the
/// budget cut the probes short, and every pane whose `pane get` failed,
/// with its reason (#2807). A pane counts as claimed only on a verified
/// claim ([`crate::tabs::claim_verified`], workspace or terminal) or a
/// verified viewer claim.
fn census_pane_facts<A: ManagedApi + ?Sized>(
    client: &A,
    panes: &[crate::client::Pane],
    labels_by_tab: &BTreeMap<String, String>,
    agents: &[crate::tabs::AgentFacts],
    budget: &mut CensusBudget,
    seed: u64,
    probe_workspace: Option<&str>,
) -> (Vec<crate::tabs::PaneFacts>, bool, Vec<(String, String)>) {
    let mut facts: Vec<crate::tabs::PaneFacts> = Vec::with_capacity(panes.len());
    let mut probe_order: Vec<usize> = Vec::new();
    let mut unreadable: Vec<(String, String)> = Vec::new();
    for pane in panes {
        let probed_here = probe_workspace == Some(pane.workspace_id.as_str());
        let info = match client.pane_info(&pane.pane_id) {
            Ok(info) => Some(info),
            Err(error) => {
                unreadable.push((
                    pane.pane_id.clone(),
                    format!("pane {} unreadable: {error}", pane.pane_id),
                ));
                None
            }
        };
        let mut fact = crate::tabs::PaneFacts {
            cwd: info
                .as_ref()
                .map(|info| info.cwd.clone())
                .unwrap_or_default(),
            pane_id: pane.pane_id.clone(),
            tab_id: pane.tab_id.clone(),
            workspace_id: pane.workspace_id.clone(),
            label: labels_by_tab.get(&pane.tab_id).cloned(),
            idle_shell: None,
            // An unreadable or unprobed screen counts as holding text
            // (fail-closed); a claimed pane's composer is never read.
            composer_text: true,
            foreground: info
                .as_ref()
                .map(|info| info.agent.clone().unwrap_or_else(|| info.status.clone()))
                .unwrap_or_else(|| "unknown".to_owned()),
            terminal_id: info.and_then(|info| info.terminal_id),
        };
        let claimed = agents.iter().any(|agent| {
            crate::tabs::claim_verified(&fact, agent)
                || crate::tabs::viewer_claim_verified(&fact, agent)
        });
        if claimed {
            fact.composer_text = false;
        } else if probed_here && !recorded_viewer_pane(&fact, agents) {
            probe_order.push(facts.len());
        }
        facts.push(fact);
    }
    let truncated = probe_unclaimed(client, &mut facts, probe_order, budget, seed);
    (facts, truncated, unreadable)
}

/// The idle-shell proof and screen read of the facts at `probe_order`,
/// within `budget`, from a seed-rotated start; true when the budget cut
/// them short.
fn probe_unclaimed<A: ManagedApi + ?Sized>(
    client: &A,
    facts: &mut [crate::tabs::PaneFacts],
    mut probe_order: Vec<usize>,
    budget: &mut CensusBudget,
    seed: u64,
) -> bool {
    // Rotate the probe start (#1971 nit): when the budget cuts a census
    // short, the unprobed tail is a different tail each pass instead of
    // the same panes starving forever.
    if !probe_order.is_empty() {
        let rotation = (seed as usize) % probe_order.len();
        probe_order.rotate_left(rotation);
    }
    for index in probe_order {
        if !budget.spend() {
            return true;
        }
        let pane_id = facts[index].pane_id.clone();
        // A failed proof is unprobed, never proven non-idle (#2791).
        facts[index].idle_shell = client.pane_is_idle_shell(&pane_id).ok();
        facts[index].composer_text = match client
            .read_screen_with_runtime(&pane_id, &crate::agent::SystemRuntime::default())
        {
            Ok(screen) => crate::tabs::composer_holds_text(&screen),
            Err(_) => true,
        };
    }
    false
}

/// The facts a census probes as viewers (#2791): running headless
/// agents' viewer panes in the own workspace, and no others.
fn viewer_probe_order(
    facts: &[crate::tabs::PaneFacts],
    agents: &[crate::tabs::AgentFacts],
    own: &str,
) -> Vec<usize> {
    facts
        .iter()
        .enumerate()
        .filter(|(_, fact)| fact.workspace_id == own && running_headless_viewer_pane(fact, agents))
        .map(|(index, _)| index)
        .collect()
}

/// The idle-shell proof, and no screen read, of the running headless
/// viewer facts at `probe_order` (#2791), within `budget`, from a
/// seed-rotated start. A pane the budget never reaches, or whose proof
/// fails, stays `None`: its viewer is unproven, never typed into and
/// never called dead. This never makes the census incomplete; the
/// closes census was already decided before these probes run.
fn probe_viewers<A: ManagedApi + ?Sized>(
    client: &A,
    facts: &mut [crate::tabs::PaneFacts],
    mut probe_order: Vec<usize>,
    budget: &mut CensusBudget,
    seed: u64,
) {
    if !probe_order.is_empty() {
        let rotation = (seed as usize) % probe_order.len();
        probe_order.rotate_left(rotation);
    }
    for index in probe_order {
        if !budget.spend() {
            return;
        }
        let pane_id = facts[index].pane_id.clone();
        facts[index].idle_shell = client.pane_is_idle_shell(&pane_id).ok();
    }
}

/// The registry's own workspace from its `workspace` policy label
/// (#2807), resolved to exactly one Herdr workspace; the error says why
/// there is none.
fn resolve_own_label<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
) -> std::result::Result<String, String> {
    let label = match crate::profiles::workspace_for_registry(registry) {
        Ok(Some(label)) => label,
        Ok(None) => return Err(NO_WORKSPACE_POLICY.to_owned()),
        Err(error) => return Err(format!("workspace policy unreadable: {error}")),
    };
    match client.workspace_id_for_label(&label) {
        Ok(Some(id)) => Ok(id),
        Ok(None) => Err(format!(
            "workspace label {label:?} matches no Herdr workspace"
        )),
        Err(error) => Err(format!("workspace label {label:?}: {error}")),
    }
}

/// Why a registry with no workspace policy only lists (#2807).
const NO_WORKSPACE_POLICY: &str = "no workspace policy in profiles.json: listing only";

/// What Herdr answers for a record's pane that no listing holds (#2807):
/// live in a tab, positively gone, or unknown.
fn pane_fate<A: ManagedApi + ?Sized>(client: &A, pane: &str) -> crate::tabs::PaneFate {
    match client.pane_info(pane) {
        Ok(info) => crate::tabs::PaneFate::Live {
            tab_id: info.tab_id,
        },
        Err(_) if client.pane_process_missing(pane).unwrap_or(false) => crate::tabs::PaneFate::Gone,
        Err(_) => crate::tabs::PaneFate::Unknown,
    }
}

/// The tab-facing fields of one record, read for a census.
fn agent_facts_of(name: &str, status: &Value) -> crate::tabs::AgentFacts {
    crate::tabs::AgentFacts {
        cwd: status["cwd"].as_str().unwrap_or_default().to_owned(),
        name: name.to_owned(),
        adapter: status["adapter"].as_str().unwrap_or_default().to_owned(),
        backend: status["backend"].as_str().unwrap_or_default().to_owned(),
        pane_id: status["pane_id"].as_str().map(str::to_owned),
        viewer_tab_id: status["viewer_tab_id"].as_str().map(str::to_owned),
        lifecycle: status["lifecycle"].as_str().unwrap_or_default().to_owned(),
        headless: status["mode"].as_str() == Some("headless"),
        viewer_is_tail: status["viewer_kind"].as_str() == Some("tail"),
        viewer_created_at: status["viewer_created_at"].as_f64(),
        harness_anchor: status["harness_anchor"].as_bool().unwrap_or(false),
        live_proven: false,
        workspace_id: status["workspace_id"].as_str().map(str::to_owned),
        terminal_id: status["terminal_id"].as_str().map(str::to_owned),
    }
}

/// Every record's seat, and each (record name, viewer tab), from one reload.
type SeatReload = (Vec<crate::tabs::SeatClaim>, Vec<(String, String)>);

/// Every record's seat and (name, viewer tab), read fresh (#2807): a failed read
/// of the names or of any record fails the whole reload. A pane in
/// `listed` takes its tab from there; any other pane gets a fresh
/// [`pane_fate`], `listed` or not (#2733: a close-time claim check
/// with no listing to hand must still see a live pane every listing
/// missed, or it re-proves nothing about that pane's tab).
fn reload_seats<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    listed: Option<&[crate::client::Pane]>,
) -> std::result::Result<SeatReload, String> {
    let names = registered_names(registry).map_err(|error| error.to_string())?;
    let mut seats = Vec::new();
    let mut viewers = Vec::new();
    for name in &names {
        let status = manager
            .census_record(name)
            .map_err(|error| format!("record {name}: {error}"))?;
        if let Some(viewer) = status["viewer_tab_id"].as_str() {
            viewers.push((name.clone(), viewer.to_owned()));
        }
        let pane_id = status["pane_id"].as_str().map(str::to_owned);
        let fate = pane_id.as_deref().map(|pane| {
            match listed
                .and_then(|listed| listed.iter().find(|candidate| candidate.pane_id == pane))
            {
                Some(found) => crate::tabs::PaneFate::Live {
                    tab_id: Some(found.tab_id.clone()),
                },
                None => pane_fate(client, pane),
            }
        });
        seats.push(crate::tabs::SeatClaim {
            agent: name.clone(),
            tab_id: status["tab_id"].as_str().map(str::to_owned),
            pane_id,
            fate,
        });
    }
    Ok((seats, viewers))
}

/// One census for a hygiene pass or the listing (#2807).
struct Census {
    /// Every readable record's status, by name.
    statuses: BTreeMap<String, Value>,
    /// The tab-facing facts of every readable record.
    agents: Vec<crate::tabs::AgentFacts>,
    /// The global pane listing.
    panes: Vec<crate::client::Pane>,
    /// One fact per pane of the global listing.
    pane_facts: Vec<crate::tabs::PaneFacts>,
    /// The own workspace's tabs in shown order, read before the probes.
    order_tabs: Vec<(String, String)>,
    /// `order_tabs` came from the Herdr socket's shown order, not the
    /// sorted fallback the census uses when no socket answered (#2878:
    /// only a socket order proves what the workspace shows).
    order_from_socket: bool,
    /// Every tab label the census read, by tab id.
    labels_by_tab: BTreeMap<String, String>,
    /// Panes whose `pane get` failed, by pane id (#2878: a viewer pane
    /// among them is unprobed, never proven dead or alive).
    unreadable_panes: Vec<String>,
    /// The workspace the policy label resolved to, even when the
    /// verified-claim proof then failed (#2912: an unprocessed
    /// workspace is named by id, not only in prose).
    candidate_workspace: Option<String>,
    /// Everything else the planner needs.
    evidence: crate::tabs::Evidence,
    /// The budget cut the probes short.
    truncated: bool,
}

/// Take one census (#2807): the records, the global pane listing, the own
/// workspace (its policy label, a verified claim of ours in it, and no
/// disagreement with the designated coordinator), its tab listing and
/// order (read before any probe, #1918), its scoped pane listing (which
/// must agree with the global one), the probes of its unclaimed panes,
/// the fate of every record pane no listing holds, Herdr's report on
/// each orphan candidate, and last the idle-shell probes of its running
/// headless viewers (#2791). Every read that fails or disagrees becomes
/// an incompleteness reason, which closes nothing; a viewer probe the
/// budget never reaches is unproven instead, never incomplete.
fn gather_census<A: ManagedApi + ?Sized>(
    client: &A,
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    config: &RestoreConfig,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<Census> {
    let mut incomplete: Vec<String> = Vec::new();
    let names = registered_names(registry).unwrap_or_else(|error| {
        incomplete.push(format!("registered names unreadable: {error}"));
        Vec::new()
    });
    let mut statuses = BTreeMap::new();
    let mut agents = Vec::new();
    let mut seats = Vec::new();
    for name in &names {
        match manager.census_record(name) {
            Ok(status) => {
                agents.push(agent_facts_of(name, &status));
                seats.push(crate::tabs::SeatClaim {
                    agent: name.clone(),
                    tab_id: status["tab_id"].as_str().map(str::to_owned),
                    pane_id: status["pane_id"].as_str().map(str::to_owned),
                    fate: None,
                });
                statuses.insert(name.clone(), status);
            }
            Err(error) => incomplete.push(format!("record {name} unreadable: {error}")),
        }
    }
    let panes = client.panes().map_err(|error| fail(error.to_string()))?;
    let mut own = resolve_own_label(client, registry);
    let candidate_workspace = own.clone().ok();
    let mut workspaces: Vec<&str> = panes.iter().map(|p| p.workspace_id.as_str()).collect();
    workspaces.sort_unstable();
    workspaces.dedup();
    let mut labels_by_tab: BTreeMap<String, String> = BTreeMap::new();
    for workspace in &workspaces {
        if own.as_deref().ok() == Some(*workspace) {
            continue;
        }
        if let Ok(found) = client.tab_labels(workspace) {
            labels_by_tab.extend(found);
        }
    }
    // The own workspace's listings, before any probe (#1918 (a)): a tab
    // created during the census is not in them and cannot be an orphan.
    let mut listed_tabs = std::collections::BTreeSet::new();
    let mut order_tabs = Vec::new();
    let mut order_from_socket = false;
    if let Ok(own_id) = &own {
        match client.tab_labels(own_id) {
            Ok(found) => {
                listed_tabs = found.keys().cloned().collect();
                labels_by_tab.extend(found);
            }
            Err(error) => incomplete.push(format!("tab listing unreadable: {error}")),
        }
        match socket.map(|socket| crate::tab_order::list_tabs(socket, own_id)) {
            Some(Ok(order)) => {
                let socket_set: std::collections::BTreeSet<String> =
                    order.iter().cloned().collect();
                if socket_set != listed_tabs {
                    incomplete.push("the socket and CLI tab listings disagree".to_owned());
                }
                order_from_socket = true;
                order_tabs = order.into_iter().map(|tab| (own_id.clone(), tab)).collect();
            }
            _ => {
                order_tabs = listed_tabs
                    .iter()
                    .map(|tab| (own_id.clone(), tab.clone()))
                    .collect();
            }
        }
        match client.panes_in_workspace(own_id) {
            Ok(scoped) => {
                let scoped: std::collections::BTreeSet<String> =
                    scoped.into_iter().map(|pane| pane.pane_id).collect();
                let global: std::collections::BTreeSet<String> = panes
                    .iter()
                    .filter(|pane| &pane.workspace_id == own_id)
                    .map(|pane| pane.pane_id.clone())
                    .collect();
                if scoped != global {
                    incomplete.push("the workspace and global pane listings disagree".to_owned());
                }
            }
            Err(error) => {
                incomplete.push(format!("workspace pane listing unreadable: {error}"));
            }
        }
    }
    let mut budget = CensusBudget::new(seams.limit);
    // Facts first, with no probe at all: the label's workspace is probed
    // only once a verified claim of ours proves it is our own (#2807).
    // Its `pane get` failures are counted here.
    let (mut pane_facts, _, unreadable) = census_pane_facts(
        client,
        &panes,
        &labels_by_tab,
        &agents,
        &mut CensusBudget::new(CensusLimit::Probes(0)),
        0,
        None,
    );
    let unreadable_in = |workspace: &str| {
        unreadable
            .iter()
            .filter(|(pane, _)| {
                panes
                    .iter()
                    .any(|found| &found.pane_id == pane && found.workspace_id == workspace)
            })
            .map(|(_, line)| line.clone())
            .collect::<Vec<_>>()
    };
    // The label alone is no proof (#2807 S1): the own workspace must hold
    // a verified claim of ours, and must not disagree with the designated
    // coordinator's verified workspace.
    if let Ok(own_id) = own.clone() {
        let verified = |fact: &crate::tabs::PaneFacts, agent: &crate::tabs::AgentFacts| {
            crate::tabs::claim_verified(fact, agent)
                || crate::tabs::viewer_claim_verified(fact, agent)
        };
        let ours = pane_facts.iter().any(|fact| {
            fact.workspace_id == own_id && agents.iter().any(|agent| verified(fact, agent))
        });
        let coordinator_elsewhere = config
            .coordinator
            .as_deref()
            .and_then(|name| agents.iter().find(|agent| agent.name == name))
            .and_then(|coordinator| {
                pane_facts
                    .iter()
                    .find(|fact| crate::tabs::claim_verified(fact, coordinator))
            })
            .map(|fact| fact.workspace_id.clone())
            .filter(|workspace| *workspace != own_id);
        own = if let Some(workspace) = coordinator_elsewhere {
            Err(format!(
                "policy label and the coordinator's workspace disagree ({own_id} vs {workspace})"
            ))
        } else if !ours {
            Err(format!(
                "workspace {own_id} holds no verified claim of ours"
            ))
        } else {
            Ok(own_id)
        };
    }
    let mut truncated = false;
    if let Ok(own_id) = &own {
        incomplete.extend(unreadable_in(own_id));
        let probe_order: Vec<usize> = pane_facts
            .iter()
            .enumerate()
            .filter(|(_, fact)| {
                &fact.workspace_id == own_id
                    && !recorded_viewer_pane(fact, &agents)
                    && !agents.iter().any(|agent| {
                        crate::tabs::claim_verified(fact, agent)
                            || crate::tabs::viewer_claim_verified(fact, agent)
                    })
            })
            .map(|(index, _)| index)
            .collect();
        truncated = probe_unclaimed(
            client,
            &mut pane_facts,
            probe_order,
            &mut budget,
            seams.seed.unwrap_or_else(|| unix_now() as u64),
        );
    }
    if truncated {
        incomplete.push("pane census budget reached".to_owned());
    }
    // Every record pane no listing holds (#2807 M2): whatever the
    // record's workspace or tab fields say, Herdr is asked; any answer
    // but live-in-a-tab or positively gone makes the census incomplete.
    for seat in &mut seats {
        let Some(pane) = seat.pane_id.clone() else {
            continue;
        };
        if let Some(listed) = panes.iter().find(|candidate| candidate.pane_id == pane) {
            // #2733: a listed pane's tab too, so a stale seat tab
            // never leaves the tab it actually sits in unclaimed.
            seat.fate = Some(crate::tabs::PaneFate::Live {
                tab_id: Some(listed.tab_id.clone()),
            });
            continue;
        }
        let fate = if budget.spend() {
            pane_fate(client, &pane)
        } else {
            crate::tabs::PaneFate::Unknown
        };
        match &fate {
            crate::tabs::PaneFate::Unknown | crate::tabs::PaneFate::Live { tab_id: None } => {
                incomplete.push(format!(
                    "record {}'s pane {pane}: no definite answer",
                    seat.agent
                ));
            }
            _ => {}
        }
        seat.fate = Some(fate);
    }
    let live_tabs: std::collections::BTreeSet<&str> =
        panes.iter().map(|pane| pane.tab_id.as_str()).collect();
    let mut tab_reports = BTreeMap::new();
    for (_, tab) in order_tabs
        .iter()
        .filter(|(_, tab)| !live_tabs.contains(tab.as_str()))
    {
        let report = if budget.spend() {
            client.tab_info(tab).map_err(|error| error.to_string())
        } else {
            Err("pane census budget reached".to_owned())
        };
        tab_reports.insert(tab.clone(), report);
    }
    // Running headless viewers last (#2791), inside the same budget:
    // they can never truncate the closes census above, and a viewer the
    // budget never reaches stays unproven rather than incomplete.
    if let Ok(own_id) = &own {
        let probe_order = viewer_probe_order(&pane_facts, &agents, own_id);
        probe_viewers(
            client,
            &mut pane_facts,
            probe_order,
            &mut budget,
            seams.seed.unwrap_or_else(|| unix_now() as u64),
        );
    }
    let (own_workspace, own_reason) = match own {
        Ok(id) => (Some(id), None),
        Err(reason) => (None, Some(reason)),
    };
    if own_workspace.is_none() {
        order_tabs.clear();
    }
    Ok(Census {
        statuses,
        agents,
        panes,
        pane_facts,
        order_tabs,
        order_from_socket,
        labels_by_tab,
        unreadable_panes: unreadable.into_iter().map(|(pane, _)| pane).collect(),
        candidate_workspace,
        evidence: crate::tabs::Evidence {
            own_workspace,
            own_reason,
            incomplete,
            seats,
            listed_tabs,
            tab_reports,
            // #2733: gathered once here, so list, apply, check, enable
            // and the watch all plan by the same protected set.
            protected_coordinators: protected_coordinators(manager, config),
        },
        truncated,
    })
}

/// When a recorded state's grace clocks were last actually observed
/// (#2912): `hygiene_clocks_checked_at`, stamped only by a pass that
/// gathered the census. A file predating the field falls back to its
/// `checked_at`; a present-but-null field means no observing pass has
/// run since the clocks were dropped, so there is no stamp. The
/// file's own `checked_at` advances on passes that observe nothing
/// (a pin, a duty off, check only, a failed census), so it must never
/// vouch for the clocks.
pub(crate) fn hygiene_clocks_checked_at(state: &Value) -> Option<f64> {
    match state.get("hygiene_clocks_checked_at") {
        Some(stamp) => stamp.as_f64(),
        None => state["checked_at"].as_f64(),
    }
}

/// Whether grace clocks observed at `stamp` may still be trusted at
/// `now` (#2912): observed within [`TAB_HYGIENE_CLOCK_MAX_AGE`], never
/// in the future, and never without a stamp.
pub(crate) fn hygiene_clocks_fresh(stamp: Option<f64>, now: f64) -> bool {
    stamp.is_some_and(|at| now - at <= TAB_HYGIENE_CLOCK_MAX_AGE && at <= now)
}

/// Drop grace clocks whose last observation is no longer fresh, and
/// their stamp with them (#2912). Run before an observing pass, so a
/// clock carried in memory through a long pin or duty-off stretch —
/// not only one reloaded from disk — restarts its grace instead of
/// closing on the first pass back.
fn drop_stale_hygiene_clocks(
    bare_since: &mut BTreeMap<String, f64>,
    tab_since: &mut BTreeMap<String, f64>,
    stamp: &mut Option<f64>,
    now: f64,
) {
    if !hygiene_clocks_fresh(*stamp, now) {
        bare_since.clear();
        tab_since.clear();
        *stamp = None;
    }
}

/// Whether a recorded hygiene state may be trusted (#2741): it
/// belongs to a named boot, that boot is this one, and its clocks were
/// observed within [`TAB_HYGIENE_CLOCK_MAX_AGE`]. An unnamed boot on
/// either side proves nothing (#2912): two unknowns are not the same
/// boot. The one freshness rule, shared by the listing
/// ([`recorded_grace_clocks`]), apply ([`tabs_apply`]) and the watch
/// so they cannot drift.
fn hygiene_state_fresh(state: &Value, boot_id: Option<&str>, now: f64) -> bool {
    matches!((state["boot_id"].as_str(), boot_id), (Some(recorded), Some(boot)) if recorded == boot)
        && hygiene_clocks_fresh(hygiene_clocks_checked_at(state), now)
}

/// The recorded standalone grace clocks a listing may trust (#2741):
/// the same freshness rule `tabs_apply` applies — the state belongs to
/// this boot and was checked within [`TAB_HYGIENE_CLOCK_MAX_AGE`].
/// Anything else (another or an unnamed boot, stale, unreadable)
/// proves nothing, so both clocks read as unknown.
pub(crate) fn recorded_grace_clocks(
    registry: &Path,
    host: &dyn Host,
) -> (BTreeMap<String, f64>, BTreeMap<String, f64>) {
    let now = host.now();
    let boot_id = host.boot_id().ok();
    read_report(&registry.join(TAB_HYGIENE_STATE_FILE))
        .filter(|state| hygiene_state_fresh(state, boot_id.as_deref(), now))
        .map(|state| {
            (
                serde_json::from_value(state["bare_shell_since"].clone()).unwrap_or_default(),
                serde_json::from_value(state["orphan_tab_since"].clone()).unwrap_or_default(),
            )
        })
        .unwrap_or_default()
}

/// Drop orphan candidates whose tab gained a pane after the census
/// (#2741 review): `fresh_live` is the re-read's live tab set, or
/// `None` when the re-read failed, which drops every orphan candidate
/// (fail-closed, mirroring apply's close-time re-check). Tabs the
/// census already saw live are never dropped.
fn drop_gained_orphans(
    order_tabs: Vec<(String, String)>,
    census_live: &std::collections::BTreeSet<String>,
    fresh_live: Option<&std::collections::BTreeSet<String>>,
) -> Vec<(String, String)> {
    order_tabs
        .into_iter()
        .filter(|(_, tab)| {
            census_live.contains(tab) || fresh_live.is_some_and(|live| !live.contains(tab))
        })
        .collect()
}

/// Present `tabs` listing rows in canonical order within each workspace
/// (#2950 agentctl-tab-ordering-policy): workspaces keep the census's
/// first-seen order, and inside a workspace each row ranks by its
/// owner's ordering key (a viewer row as the agent it views), with
/// unowned rows last by label. The sort is stable, so rows of one tab
/// keep their census order.
fn sort_listing_rows(rows: &mut [crate::tabs::PreviewRow], facts: &crate::tab_order::OrderFacts) {
    let counts = facts.counts();
    let mut workspace_rank: BTreeMap<String, usize> = BTreeMap::new();
    for preview_row in rows.iter() {
        let next = workspace_rank.len();
        workspace_rank
            .entry(preview_row.row.workspace_id.clone())
            .or_insert(next);
    }
    rows.sort_by(|left, right| {
        let key = |row: &crate::tabs::PreviewRow| {
            (
                workspace_rank[&row.row.workspace_id],
                match &row.row.owner {
                    Some(owner) => facts.key_for(owner, &counts),
                    None => crate::tab_order::unmanaged_key(&row.row.label),
                },
            )
        };
        key(left).cmp(&key(right))
    });
}

/// The `agentctl tabs` listing (#1793): every tab of every managed
/// workspace with its owner record, foreground process, idle time, and
/// verdict. Read-only. The listing keeps no idle clock of its own, so it
/// plans with every grace assumed elapsed and then shapes those closes
/// into previews (#2741, [`crate::tabs::shape_preview`]); the recorded
/// standalone clocks, when this boot's and fresh, say how much grace is
/// really left. The config follows the registry designation first
/// (#2733, reporting `designation_problem` when it cannot), and
/// pane-missing records ride along under `pane_missing` with placeholders
/// in place of any token or digest; they are rows only and plan no action.
pub fn tabs_listing<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
) -> Result<Value> {
    tabs_listing_with(
        client,
        registry,
        config,
        host,
        socket,
        &HygieneSeams::production(),
    )
}

/// [`tabs_listing`] with explicit [`HygieneSeams`].
pub(crate) fn tabs_listing_with<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<Value> {
    Ok(tabs_dry_run_with(client, registry, config, host, socket, seams)?.listing)
}

/// The moves a pass takes to reach `desired`, in the order it takes
/// them. The pass reconciles order before the planner runs, so a dry
/// run that names only planner actions hides every move.
pub(crate) fn order_moves(shown: &[String], desired: &[String]) -> Vec<String> {
    let mut current = shown.to_vec();
    let mut moves = Vec::new();
    for (index, tab) in desired.iter().enumerate() {
        if current.get(index) == Some(tab) {
            continue;
        }
        if let Some(from) = current.iter().position(|candidate| candidate == tab) {
            moves.push(format!(
                "MoveTab {{ tab_id: {tab:?}, from: {from}, to: {index} }}"
            ));
            current.remove(from);
            current.insert(index.min(current.len()), tab.clone());
        }
    }
    moves
}

/// Plan order moves from fresh reads, or name why they're unproven.
pub(crate) fn planned_order_moves(
    order: std::result::Result<Vec<String>, String>,
    labels: impl FnOnce() -> std::result::Result<BTreeMap<String, String>, String>,
    rank: impl FnOnce(&[String], &BTreeMap<String, String>) -> Vec<(String, crate::tab_order::OrderKey)>,
) -> (Vec<String>, Option<String>) {
    let fresh = match order {
        Ok(fresh) => fresh,
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("shown tab order unreadable: {error}")),
            )
        }
    };
    match labels() {
        Err(error) => (Vec::new(), Some(format!("tab listing unreadable: {error}"))),
        Ok(labels) => {
            let entries = rank(&fresh, &labels);
            (
                order_moves(&fresh, &crate::tab_order::canonical_tabs(&entries)),
                None,
            )
        }
    }
}

/// One listing dry run's facts (#2878): the printed listing plus the
/// census facts behind it, so `tabs enable` can gate on the proposed
/// closes and `tabs check` can judge the same facts the listing showed.
/// Read-only: gathering it writes nothing and calls no Herdr write.
pub(crate) struct DryRunFacts {
    /// The `agentctl tabs` listing document.
    pub listing: Value,
    /// The resolved own workspace, when one resolved.
    pub own_workspace: Option<String>,
    /// Why no own workspace resolved, when none did.
    pub own_reason: Option<String>,
    /// Why the census is incomplete; empty means complete.
    pub incomplete: Vec<String>,
    /// Every proposed action: the apply verdicts and the after-grace
    /// previews together.
    pub proposed: Vec<crate::tabs::TabAction>,
    /// One fact per pane of the global listing.
    pub pane_facts: Vec<crate::tabs::PaneFacts>,
    /// The tab-facing facts of every readable record.
    pub agents: Vec<crate::tabs::AgentFacts>,
    /// The planner evidence of the census.
    pub evidence: crate::tabs::Evidence,
    /// The global pane listing.
    pub panes: Vec<crate::client::Pane>,
    /// The own workspace's tabs in census order, orphan re-read applied.
    pub order_tabs: Vec<(String, String)>,
    /// `order_tabs` is the socket's shown order (see [`Census`]).
    pub order_from_socket: bool,
    /// The ranked entries of `order_tabs` for the canonical order.
    pub ranked: Vec<(String, crate::tab_order::OrderKey)>,
    /// Panes whose `pane get` failed during the census.
    pub unreadable_panes: Vec<String>,
}

/// The listing dry run with its facts (#2878); [`tabs_listing`] prints
/// only the listing half.
pub(crate) fn tabs_dry_run<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
) -> Result<DryRunFacts> {
    tabs_dry_run_with(
        client,
        registry,
        config,
        host,
        socket,
        &HygieneSeams::production(),
    )
}

/// [`tabs_dry_run`] with explicit [`HygieneSeams`].
pub(crate) fn tabs_dry_run_with<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<DryRunFacts> {
    // #2733: listing, check, and enable all take the coordinator from
    // the registry designation when restore.json names none, exactly as
    // restore and watch do; a problem is reported, never dropped.
    // Callers that already resolved (check, enable) resolve the same
    // way again, so the listing and their own report cannot disagree.
    let mut resolved = config.clone();
    let designation = designation_problem(client, registry, &mut resolved);
    let config = &resolved;
    let manager = crate::subagents::ManagedAgents::new(client, registry)
        .map_err(|error| fail(error.to_string()))?;
    let census = gather_census(client, &manager, registry, config, socket, seams)?;
    let mut order_tabs = census.order_tabs.clone();
    // The census can take a minute or more, so a seat launched
    // mid-listing is in no census pane yet would read as an orphan
    // (#2741 review): re-read the panes and drop orphan candidates whose
    // tab gained a pane. A failed re-read drops every orphan candidate
    // (fail-closed).
    {
        let census_live: std::collections::BTreeSet<String> = census
            .pane_facts
            .iter()
            .map(|fact| fact.tab_id.clone())
            .collect();
        let fresh_live = client.panes().ok().map(|panes_now| {
            panes_now
                .iter()
                .map(|pane| pane.tab_id.clone())
                .collect::<std::collections::BTreeSet<String>>()
        });
        order_tabs = drop_gained_orphans(order_tabs, &census_live, fresh_live.as_ref());
    }
    // Plan as though every close grace had elapsed, so the planner
    // names the closes a pass takes once each idle shell or orphan has
    // stayed past `bare_shell_grace_seconds`; shaping below turns
    // exactly those closes into previews. The clock itself is real
    // (#2791): a just-created viewer keeps its own grace in a dry run.
    let grace = config.bare_shell_grace_seconds as f64;
    let now = host.now();
    let assumed_since: BTreeMap<String, f64> = census
        .pane_facts
        .iter()
        .filter(|pane| {
            pane.idle_shell == Some(true) && crate::tabs::claim_of(pane, &census.agents).is_none()
        })
        .map(|pane| (pane.pane_id.clone(), now - grace))
        .collect();
    // Same assumption for orphan tabs (#1918): previewed as long-seen.
    let live_tabs: std::collections::BTreeSet<&str> = census
        .pane_facts
        .iter()
        .map(|pane| pane.tab_id.as_str())
        .collect();
    let assumed_tab_since: BTreeMap<String, f64> = order_tabs
        .iter()
        .map(|(_, tab)| tab.as_str())
        .filter(|tab| !live_tabs.contains(tab))
        .map(|tab| (tab.to_owned(), now - grace))
        .collect();
    let (rows, actions) = crate::tabs::plan(
        &census.pane_facts,
        &order_tabs,
        &census.agents,
        &assumed_since,
        &assumed_tab_since,
        now,
        grace,
        &census.evidence,
    );
    // #2741: the closes above rest on the assumed grace, so they are
    // previews, never apply verdicts.
    let (known_bare, known_tabs) = recorded_grace_clocks(registry, host);
    let (mut rows, would_do, preview) = crate::tabs::shape_preview(
        rows,
        actions,
        &census.agents,
        grace,
        &known_bare,
        &known_tabs,
        host.now(),
    );
    sort_listing_rows(
        &mut rows,
        &manager.ordering_facts_with_designated(config.coordinator.as_deref()),
    );
    let outside = crate::tabs::outside_duplicates(
        &census.pane_facts,
        &census.agents,
        census.evidence.own_workspace.as_deref(),
    );
    let shown: Vec<String> = order_tabs.iter().map(|(_, tab)| tab.clone()).collect();
    let ranked = census_ranked_entries(&census, &manager, config, &shown);
    // The pass re-reads the socket order and labels after its census,
    // so the dry run does the same. Census inputs would rank tabs on
    // labels nobody read and miss anything that drifted meanwhile.
    let (order_moves, order_unproven) = match (census.evidence.own_workspace.as_deref(), socket) {
        (Some(own), Some(socket)) => planned_order_moves(
            crate::tab_order::list_tabs(socket, own),
            || client.tab_labels(own).map_err(|e| e.to_string()),
            |fresh, labels| {
                let keys = census_order_keys(&census, &manager, config);
                let (claimed, viewer_tabs) = claimed_and_viewer_tabs(&census, &keys, Some(own));
                ranked_entries(fresh, &claimed, &viewer_tabs, labels, &keys)
            },
        ),
        (Some(_), None) => (
            Vec::new(),
            Some("no guarded Herdr socket for this Herdr binary".to_owned()),
        ),
        _ => (Vec::new(), None),
    };
    let mut proposed = would_do.clone();
    proposed.extend(preview.iter().cloned());
    // #2733: pane-missing rows only on Herdr's own proof the pane is
    // gone: the seat's fate is `PaneFate::Gone`, which the census sets
    // only when Herdr positively answers the pane does not exist. A
    // pane that answers again, or whose lookup fails any other way
    // (a code-less transient error included), is not proven missing.
    // Deliberately narrower than stop's missing-pane proof, which also
    // accepts a workspace- or tab-missing answer. The census reads
    // records before the pane listing, so a lane started mid-listing is
    // absent, never listed while live. No action above is planned from
    // these rows.
    let candidates = protected_coordinators(&manager, config);
    let pane_missing: Vec<crate::tabs::PaneMissingRow> =
        crate::tabs::pane_missing_rows(&census.agents, &census.pane_facts, &candidates)
            .into_iter()
            .filter(|row| {
                census
                    .evidence
                    .seats
                    .iter()
                    .find(|seat| seat.agent == row.name)
                    .is_some_and(|seat| seat.fate == Some(crate::tabs::PaneFate::Gone))
            })
            .collect();
    let mut listing = json!({
        "grace_assumed_elapsed": true,
        "census_truncated": census.truncated,
        "own_workspace": census.evidence.own_workspace,
        "own_workspace_reason": census.evidence.own_reason,
        "census_complete": census.evidence.incomplete.is_empty(),
        "census_incomplete": census.evidence.incomplete,
        "bare_shell_grace_seconds": config.bare_shell_grace_seconds,
        "tabs": rows.iter().map(|preview_row| json!({
            "workspace_id": preview_row.row.workspace_id, "tab_id": preview_row.row.tab_id,
            "pane_id": preview_row.row.pane_id,
            "label": preview_row.row.label, "owner": preview_row.row.owner,
            "foreground": preview_row.row.foreground, "idle_seconds": preview_row.row.idle_seconds,
            "verdict": preview_row.row.verdict,
            "grace_assumed": preview_row.grace_assumed,
            "grace_remaining_seconds": preview_row.grace_remaining_seconds,
        })).collect::<Vec<_>>(),
        "pane_missing": pane_missing.iter().map(|row| json!({
            "name": row.name, "pane_id": row.pane_id,
            "lifecycle": row.lifecycle, "finding": "pane-missing",
            "retire_command": row.retire_command,
            "designated_coordinator": row.designated_coordinator,
            "note": if row.designated_coordinator { json!("revive with restore") } else { Value::Null },
        })).collect::<Vec<_>>(),
        "would_do": order_moves.iter().cloned().chain(would_do.iter().map(|action| format!("{action:?}"))).collect::<Vec<_>>(),
        "preview_after_grace": preview.iter().map(|action| format!("{action:?}")).collect::<Vec<_>>(),
        "tab_order_unproven": order_unproven,
        "outside_findings": outside.iter().map(|duplicate| json!({
            "workspace_id": duplicate.workspace_id, "tab_id": duplicate.tab_id,
            "pane_id": duplicate.pane_id, "duplicate_of": duplicate.agent,
            "detail": "reported, not acted on",
        })).collect::<Vec<_>>(),
    });
    if let Some(problem) = designation {
        listing["designation_problem"] = json!(problem);
    }
    Ok(DryRunFacts {
        listing,
        own_workspace: census.evidence.own_workspace.clone(),
        own_reason: census.evidence.own_reason.clone(),
        incomplete: census.evidence.incomplete.clone(),
        proposed,
        pane_facts: census.pane_facts,
        agents: census.agents,
        evidence: census.evidence,
        panes: census.panes,
        order_tabs,
        order_from_socket: census.order_from_socket,
        ranked,
        unreadable_panes: census.unreadable_panes,
    })
}

/// The standalone hygiene state (#1971): the grace clocks a one-shot
/// `agentctl tabs --apply` (or the hygiene run at the end of `restore`)
/// keeps between invocations, in one fixed registry file — schema
/// `agentctl-tab-hygiene/v1`, `{bare_shell_since, orphan_tab_since,
/// closed_bare_shells}`. It holds no agent records and no record fields;
/// a watch daemon keeps the same clocks in its own health file and the
/// two never read each other's. An unreadable state reads as empty,
/// which only restarts the grace clocks: the fail-safe direction.
pub const TAB_HYGIENE_STATE_FILE: &str = "tab-hygiene.json";

/// Load the standalone hygiene state's grace clocks and closure log.
fn load_tab_hygiene_state(
    registry: &Path,
) -> (BTreeMap<String, f64>, BTreeMap<String, f64>, Vec<Value>) {
    let Some(state) = read_report(&registry.join(TAB_HYGIENE_STATE_FILE)) else {
        return (BTreeMap::new(), BTreeMap::new(), Vec::new());
    };
    (
        serde_json::from_value(state["bare_shell_since"].clone()).unwrap_or_default(),
        serde_json::from_value(state["orphan_tab_since"].clone()).unwrap_or_default(),
        state["closed_bare_shells"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    )
}

/// Longest a standalone grace clock may age before it is dropped
/// (#1971 cold review): about two timer passes. Herdr restores tabs
/// after a reboot as plain shells under the same pane ids, so a clock
/// from before the boot — or simply long stale — must never make the
/// first pass after it close those shells at once.
const TAB_HYGIENE_CLOCK_MAX_AGE: f64 = 600.0;

/// Take the tab-hygiene pass lock (`.tab-hygiene.lock`) without waiting: `None` when another
/// pass holds it. The guard unlocks explicitly when dropped, before its file closes (#2594): a
/// flock belongs to the open file description, so a lock released by close alone stays held
/// until any child that another thread forked meanwhile execs, and the next pass, which never
/// waits, would be skipped as if another pass held it.
fn take_tab_hygiene_lock(registry: &Path) -> Result<Option<agent_queue::fsio::HeldLock>> {
    let lock_path = registry.join(".tab-hygiene.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|error| fail(format!("cannot open the tab-hygiene lock: {error}")))?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(None);
    }
    Ok(Some(agent_queue::fsio::HeldLock::unregistered(lock)))
}

/// One workspace part a hygiene pass could not process (#2912
/// tab-hygiene-after-refused-restore): `part` is `tab_hygiene` (the
/// whole pass), `tab_order`, `closes`, `label_sync`, `viewers` or
/// `promotion`, and
/// `workspace_id` is null only when no workspace could be named at
/// all (no policy, a pin, a duty off). A registry has one own
/// workspace; other registries' workspaces are never this pass's
/// to process.
pub(crate) fn unprocessed_workspace(
    workspace_id: Option<&str>,
    part: &str,
    reason: impl Into<String>,
) -> Value {
    json!({"workspace_id": workspace_id, "part": part, "reason": reason.into()})
}

/// What one hygiene pass found and what it left unprocessed (#2912).
struct HygieneOutcome {
    findings: Vec<Value>,
    unprocessed_workspaces: Vec<Value>,
    /// The pass gathered the census through live reads, so its grace
    /// clocks were actually observed (#2912). A pin, an unreadable
    /// registry, a failed census or a snapshotting client observes
    /// nothing current and must not refresh their stamp.
    observed: bool,
}

/// Record one close-time re-check refusal (#2912): positively changed
/// evidence is a healthy skip, while evidence that could not be read
/// is unchecked (never `ok`) and named in `unprocessed_workspaces`.
fn push_recheck_refusal(
    findings: &mut Vec<Value>,
    unprocessed: &mut Vec<Value>,
    own: &str,
    part: &str,
    subject: &str,
    refusal: crate::tabs::RecheckRefusal,
) {
    if refusal.unverifiable {
        findings.push(unchecked(
            "hygiene",
            subject,
            refusal.reason.clone(),
            Value::Null,
        ));
        unprocessed.push(unprocessed_workspace(
            Some(own),
            part,
            format!("{subject}: {}", refusal.reason),
        ));
    } else {
        findings.push(finding(
            "hygiene",
            subject,
            true,
            format!("skipped, evidence changed ({})", refusal.reason),
            Value::Null,
        ));
    }
}

/// Run one hygiene pass with the standalone persisted grace clocks and
/// save them back (#1971): what `agentctl tabs --apply` and the run at
/// the end of `restore` both do, so a scheduled timer pass and a boot
/// restore share one grace history instead of each restarting it. The
/// whole pass runs under a registry flock
/// (`.tab-hygiene.lock`), so a restore-end pass, a timer pass and any
/// other standalone pass cannot interleave and overwrite each other's
/// state; a pass that cannot take the lock is skipped, never queued.
/// Grace clocks recorded under another boot id, or older than
/// [`TAB_HYGIENE_CLOCK_MAX_AGE`], are dropped before the pass. Viewer
/// healing is watch-only (#2791), so it is suppressed in these
/// standalone passes: a timer pass leaves a dead viewer unhealed for
/// `repair`, `restore`, the wrapper or a watch pass. Ordering and
/// closes are unaffected.
///
/// # Errors
///
/// The lock or the updated state cannot be written.
pub fn tabs_apply<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
) -> Result<Value> {
    tabs_apply_with(
        client,
        registry,
        config,
        host,
        socket,
        &HygieneSeams::production(),
    )
}

/// [`tabs_apply`] with explicit [`HygieneSeams`]. The config follows
/// the registry designation first (#2733), and every outcome — a pass, a
/// pin, or a held lock — reports `designation_problem` when it cannot.
pub(crate) fn tabs_apply_with<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<Value> {
    let mut resolved = config.clone();
    let designation = designation_problem(client, registry, &mut resolved);
    let mut applied = tabs_apply_resolved(client, registry, &resolved, host, socket, seams)?;
    if let Some(problem) = designation {
        applied["designation_problem"] = json!(problem);
    }
    Ok(applied)
}

fn tabs_apply_resolved<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<Value> {
    // A pinned-off registry's passes are report-only (#2878): no lock,
    // no state write, no Herdr action — the pin is the recorded opt-out
    // and every standalone pass honours it.
    if let Some(reason) = crate::tab_gardening::pin_reason(registry) {
        return Ok(json!({
            "applied": false,
            "skipped": format!("pinned off: {reason}"),
            "unprocessed_workspaces": [unprocessed_workspace(
                None, "tab_hygiene", format!("pinned off: {reason}"))],
            "state": registry.join(TAB_HYGIENE_STATE_FILE),
        }));
    }
    let Some(_lock) = take_tab_hygiene_lock(registry)? else {
        return Ok(json!({
            "applied": false,
            "skipped": "another tab-hygiene pass holds the lock",
            "unprocessed_workspaces": [unprocessed_workspace(
                None, "tab_hygiene", "another tab-hygiene pass holds the lock")],
            "state": registry.join(TAB_HYGIENE_STATE_FILE),
        }));
    };
    let (mut bare_since, mut tab_since, mut closed) = load_tab_hygiene_state(registry);
    // Drop stale clocks (#1971 cold review): another boot, or a
    // checked_at more than about two passes ago.
    let previous = read_report(&registry.join(TAB_HYGIENE_STATE_FILE));
    let boot_id = host.boot_id().ok();
    let clocks_fresh = previous
        .as_ref()
        .is_some_and(|state| hygiene_state_fresh(state, boot_id.as_deref(), host.now()));
    let clocks_reset = !clocks_fresh && (!bare_since.is_empty() || !tab_since.is_empty());
    // The stamp only an observing pass may advance (#2912): a failed
    // census below rewrites this state, and its `checked_at` must not
    // launder clocks nobody observed.
    let mut clocks_stamp = previous
        .as_ref()
        .filter(|_| clocks_fresh)
        .and_then(hygiene_clocks_checked_at);
    if !clocks_fresh {
        bare_since.clear();
        tab_since.clear();
    }
    let outcome = hygiene_pass(
        client,
        registry,
        config,
        host,
        &mut bare_since,
        &mut tab_since,
        &mut closed,
        socket,
        true,
        seams,
    );
    if outcome.observed {
        clocks_stamp = Some(host.now());
    }
    let state = json!({
        "schema": "agentctl-tab-hygiene/v1",
        "checked_at": host.now(),
        "hygiene_clocks_checked_at": clocks_stamp,
        "boot_id": boot_id,
        "bare_shell_since": bare_since,
        "orphan_tab_since": tab_since,
        "closed_bare_shells": closed,
    });
    write_report(&registry.join(TAB_HYGIENE_STATE_FILE), &state)?;
    Ok(json!({
        "applied": true,
        "clocks_reset": clocks_reset,
        "findings": outcome.findings,
        "unprocessed_workspaces": outcome.unprocessed_workspaces,
        "closed_bare_shells": state["closed_bare_shells"],
        "state": registry.join(TAB_HYGIENE_STATE_FILE),
    }))
}

/// One `headless_viewer` finding carrying its per-agent viewer row
/// (#2791): `recreated` and `stale-tail-protected` (#2733: reported,
/// never alerted or healed automatically) are healthy, `dead` and
/// `failed` fail (so the
/// coordinator alert names them, at most hourly per agent, and a
/// `--once` pass fails on them), and `unproven` is could-not-check —
/// `ok` null, never a failing finding and never alerted, although a
/// `--once` pass still exits 1 because not every check passed.
fn headless_viewer_finding(mut row: Value) -> Value {
    let name = row["name"].as_str().unwrap_or_default().to_owned();
    let state = row["state"].as_str().unwrap_or_default().to_owned();
    let reason = row["reason"].as_str().unwrap_or_default().to_owned();
    let mut found = if state == "unproven" {
        unchecked("headless_viewer", &name, reason, Value::Null)
    } else {
        finding(
            "headless_viewer",
            &name,
            matches!(state.as_str(), "recreated" | "stale-tail-protected"),
            format!("{state}: {reason}"),
            Value::Null,
        )
    };
    found["viewer"] = row.take();
    found
}

/// The viewer row of one affected agent (#2791).
fn headless_viewer_row(name: &str, tab: Option<&str>, state: &str, reason: String) -> Value {
    json!({"name": name, "state": state, "viewer_tab_id": tab, "reason": reason})
}

/// Prove (and, when `heal`, recreate) every running headless agent's
/// recorded viewer from one census (#2791). Only a complete census of
/// the own workspace reaches the proof, and only an agent whose viewer
/// panes the census probed, or whose tab is missing: the proof's fresh
/// Herdr reads never bypass the census budget. A live viewer emits
/// nothing; an unproven one is could-not-check and untouched; a dead
/// one is recreated in the census's own workspace, or reported dead on
/// a report-only pass. No harness process is started or restarted.
fn census_viewer_findings<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    census: &Census,
    heal: bool,
    allow_close: bool,
    unprocessed: &mut Vec<Value>,
) -> Vec<Value> {
    let own = census.evidence.own_workspace.as_deref();
    let mut findings = Vec::new();
    for agent in census
        .agents
        .iter()
        .filter(|agent| agent.headless && agent.lifecycle == "running")
    {
        let Some(tab) = agent.viewer_tab_id.as_deref() else {
            continue;
        };
        let unproven = |reason: String| {
            headless_viewer_finding(headless_viewer_row(
                &agent.name,
                Some(tab),
                "unproven",
                reason,
            ))
        };
        // No own workspace is a viewer row too (#2791), report-only
        // passes included: could-not-check, never silence and never
        // a failing finding.
        let Some(own) = own else {
            findings.push(unproven(format!(
                "no own workspace resolved ({})",
                census
                    .evidence
                    .own_reason
                    .as_deref()
                    .unwrap_or("no reason recorded")
            )));
            continue;
        };
        if !census.evidence.incomplete.is_empty() {
            findings.push(unproven(format!(
                "census incomplete ({})",
                census.evidence.incomplete.join("; ")
            )));
            continue;
        }
        let panes: Vec<&crate::tabs::PaneFacts> = census
            .pane_facts
            .iter()
            .filter(|fact| fact.tab_id == tab)
            .collect();
        if panes.iter().any(|fact| fact.workspace_id != own) {
            findings.push(unproven(format!(
                "viewer tab {tab} is outside the own workspace"
            )));
            continue;
        }
        if let Some(fact) = panes.iter().find(|fact| fact.idle_shell.is_none()) {
            findings.push(unproven(format!(
                "viewer pane {} was not probed inside the census budget",
                fact.pane_id
            )));
            continue;
        }
        let proof = match manager.headless_viewer_proof_with_protection(
            &agent.name,
            census.evidence.protected_coordinators.contains(&agent.name),
        ) {
            Ok((_, proof)) => proof,
            Err(error) => {
                findings.push(unproven(error.to_string()));
                continue;
            }
        };
        match proof {
            crate::subagents::HeadlessViewerProof::Live
            | crate::subagents::HeadlessViewerProof::NoViewer => {}
            crate::subagents::HeadlessViewerProof::Unproven(reason) => {
                findings.push(unproven(reason));
            }
            crate::subagents::HeadlessViewerProof::StaleTail(reason)
                if census.evidence.protected_coordinators.contains(&agent.name) =>
            {
                findings.push(headless_viewer_finding(headless_viewer_row(
                    &agent.name,
                    Some(tab),
                    "stale-tail-protected",
                    format!(
                        "{reason}; protected coordinator, replaced only by a \
                         deliberate turnover (agentctl repair {})",
                        agent.name
                    ),
                )));
            }
            crate::subagents::HeadlessViewerProof::Dead(reason)
            | crate::subagents::HeadlessViewerProof::StaleTail(reason)
                if !heal =>
            {
                findings.push(headless_viewer_finding(headless_viewer_row(
                    &agent.name,
                    Some(tab),
                    "dead",
                    reason,
                )));
            }
            crate::subagents::HeadlessViewerProof::Dead(reason)
            | crate::subagents::HeadlessViewerProof::StaleTail(reason) => {
                let recreated = manager.recreate_headless_viewer_in_workspace(
                    &agent.name,
                    // #2733: a protected coordinator's dead viewer
                    // heals in place or afresh, never by closing its tab.
                    allow_close && !census.evidence.protected_coordinators.contains(&agent.name),
                    census.evidence.protected_coordinators.contains(&agent.name),
                    Some(own),
                );
                match recreated {
                    Ok((_, crate::subagents::ViewerRecreation::AlreadyLive)) => {}
                    // A proof under the viewer lock that could not
                    // prove the state (#2791): could-not-check, never
                    // failed and never alerted.
                    Ok((now, crate::subagents::ViewerRecreation::Unproven(reason))) => {
                        findings.push(headless_viewer_finding(headless_viewer_row(
                            &agent.name,
                            now.as_deref().or(Some(tab)),
                            "unproven",
                            reason,
                        )));
                    }
                    // The locked proof found the stale tail this
                    // census missed (#2733): kept and reported
                    // exactly as the census proof's own finding.
                    Ok((now, crate::subagents::ViewerRecreation::StaleTailProtected(reason))) => {
                        findings.push(headless_viewer_finding(headless_viewer_row(
                            &agent.name,
                            now.as_deref().or(Some(tab)),
                            "stale-tail-protected",
                            format!(
                                "{reason}; protected coordinator, replaced only by a \
                                 deliberate turnover (agentctl repair {})",
                                agent.name
                            ),
                        )));
                    }
                    Ok((now, crate::subagents::ViewerRecreation::StillDead(still))) => {
                        let failed = format!("viewer for {} failed: {still}", agent.name);
                        unprocessed.push(unprocessed_workspace(Some(own), "viewers", failed));
                        let mut row = headless_viewer_row(
                            &agent.name,
                            now.as_deref().or(Some(tab)),
                            "failed",
                            still,
                        );
                        row["dead_reason"] = json!(reason);
                        findings.push(headless_viewer_finding(row));
                    }
                    Ok((now, _)) => {
                        findings.push(headless_viewer_finding(headless_viewer_row(
                            &agent.name,
                            now.as_deref().or(Some(tab)),
                            "recreated",
                            reason,
                        )));
                    }
                    Err(error) => {
                        let failed = format!("viewer for {} failed: {error}", agent.name);
                        unprocessed.push(unprocessed_workspace(Some(own), "viewers", failed));
                        let mut row = headless_viewer_row(
                            &agent.name,
                            Some(tab),
                            "failed",
                            error.to_string(),
                        );
                        row["dead_reason"] = json!(reason);
                        findings.push(headless_viewer_finding(row));
                    }
                }
            }
        }
    }
    findings
}

/// A viewer-only report for a watch pass that may repair nothing
/// (#2791): `--check-only`, the tab-hygiene duty off, or a pin. It
/// gathers the ordinary complete census and reports dead and unproven viewers
/// report-only; it orders, renames, closes and types nothing, and
/// vouches for no grace clock. A duty-off or pinned dead viewer alerts
/// through the ordinary hourly dedupe; check-only never alerts.
fn viewer_report<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Vec<Value> {
    let manager = match ManagedAgents::new(client, registry) {
        Ok(manager) => manager,
        Err(error) => {
            return vec![unchecked(
                "hygiene",
                "registry",
                error.to_string(),
                Value::Null,
            )];
        }
    };
    match gather_census(client, &manager, registry, config, socket, seams) {
        Ok(census) => census_viewer_findings(&manager, &census, false, false, &mut Vec::new()),
        Err(error) => vec![unchecked(
            "hygiene",
            "census",
            error.to_string(),
            Value::Null,
        )],
    }
}

/// One hygiene pass, inside the registry's own workspace only (#2807):
/// canonical tab order, label sync, closing unclaimed bare shells idle
/// past the grace period, closing proven orphan tabs, and healing
/// headless viewers. It owes nothing to restore completion (#2912
/// tab-hygiene-after-refused-restore): the watch runs it every pass
/// whether this boot's restore completed, refused every lane, or
/// never ran, and every part it cannot process is named in
/// `unprocessed_workspaces` with its reason instead of skipped
/// silently. Returns findings; every close is logged with pane,
/// tab, cwd, and why. Nothing closes while the census is incomplete or
/// through a client that snapshots reads, and every action is re-checked
/// from fresh reads right before it runs. Duplicates of our agents in
/// other workspaces are reported as findings, never acted on.
///
/// Canonical order (#2950 agentctl-tab-ordering-policy, see
/// [`crate::tab_order::OrderKey`]): the lead (the designated coordinator
/// and liaison seats), then coordinators by transitive report count,
/// then thread-pinned workers, then other workers, then unmanaged tabs.
/// Bridge targets and thread bindings come from the bridges serving
/// this registry ([`crate::chat_lookup::candidates_for_registry`]),
/// the same facts `list` orders by, with this config's coordinator as
/// the lead.
#[allow(clippy::too_many_arguments)]
fn hygiene_pass<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    bare_since: &mut BTreeMap<String, f64>,
    tab_since: &mut BTreeMap<String, f64>,
    closed: &mut Vec<Value>,
    socket: Option<&Path>,
    suppress_viewers: bool,
    seams: &HygieneSeams<'_>,
) -> HygieneOutcome {
    // Pinned off (#2878): the keeper keeps its other duties and this
    // pass only reports. Read per pass, so a pin written while the
    // watch runs takes effect on the next pass without a restart.
    if let Some(reason) = crate::tab_gardening::pin_reason(registry) {
        // A pin stops the keeper, not the facts (#2791): a dead viewer
        // is reported, never healed, on a watch pass.
        let mut findings = vec![finding(
            "hygiene",
            "tab-hygiene.pin",
            true,
            format!("pinned off ({reason}); hygiene pass is report-only"),
            Value::Null,
        )];
        if !suppress_viewers {
            findings.extend(viewer_report(client, registry, config, socket, seams));
        }
        return HygieneOutcome {
            findings,
            unprocessed_workspaces: vec![unprocessed_workspace(
                None,
                "tab_hygiene",
                format!("pinned off: {reason}"),
            )],
            observed: false,
        };
    }
    let mut findings = Vec::new();
    let mut unprocessed: Vec<Value> = Vec::new();
    let manager = match crate::subagents::ManagedAgents::new(client, registry) {
        Ok(manager) => manager,
        Err(error) => {
            return HygieneOutcome {
                findings: vec![finding(
                    "hygiene",
                    "registry",
                    false,
                    error.to_string(),
                    Value::Null,
                )],
                unprocessed_workspaces: vec![unprocessed_workspace(
                    None,
                    "tab_hygiene",
                    format!("registry unreadable: {error}"),
                )],
                observed: false,
            };
        }
    };
    let census = match gather_census(client, &manager, registry, config, socket, seams) {
        Ok(census) => census,
        Err(error) => {
            return HygieneOutcome {
                findings: vec![unchecked(
                    "hygiene",
                    "census",
                    error.to_string(),
                    Value::Null,
                )],
                unprocessed_workspaces: vec![unprocessed_workspace(
                    None,
                    "tab_hygiene",
                    format!("census failed: {error}"),
                )],
                observed: false,
            };
        }
    };
    let own = census.evidence.own_workspace.clone();
    if let Some(reason) = &census.evidence.own_reason {
        findings.push(finding(
            "hygiene",
            "workspace",
            reason == NO_WORKSPACE_POLICY,
            format!("{reason}; no hygiene actions"),
            Value::Null,
        ));
        unprocessed.push(unprocessed_workspace(
            census.candidate_workspace.as_deref(),
            "tab_hygiene",
            reason.clone(),
        ));
    }
    if !census.evidence.incomplete.is_empty() {
        findings.push(finding(
            "hygiene",
            "census",
            false,
            format!(
                "census incomplete ({}); no closes this pass",
                census.evidence.incomplete.join("; ")
            ),
            Value::Null,
        ));
        if let Some(own) = own.as_deref() {
            // The planner withholds viewer healing on an incomplete
            // census too (#2807 S3), so both parts are named (#2912),
            // not closes alone.
            for part in ["closes", "viewers"] {
                unprocessed.push(unprocessed_workspace(
                    Some(own),
                    part,
                    format!(
                        "census incomplete ({})",
                        census.evidence.incomplete.join("; ")
                    ),
                ));
            }
        }
    }
    let snapshotting = client.snapshots_reads();
    if snapshotting {
        findings.push(finding(
            "hygiene",
            "client",
            false,
            "refusing closes through a client that snapshots reads",
            Value::Null,
        ));
        if let Some(own) = own.as_deref() {
            unprocessed.push(unprocessed_workspace(
                Some(own),
                "closes",
                "refusing closes through a client that snapshots reads",
            ));
        }
    }
    let closes_allowed = config.close_bare_shells && !snapshotting;
    let order_keys = census_order_keys(&census, &manager, config);
    let (claimed, viewer_tabs) = claimed_and_viewer_tabs(&census, &order_keys, own.as_deref());
    // Canonical tab order, in the own workspace only, through the guarded
    // Herdr socket when the caller's Herdr binary is the one serving it.
    // Every way it cannot run is reported (#2912): no socket, an
    // unreadable order or tab listing, or a refused move never reads
    // as a reconciled workspace.
    if let Some(own) = own.as_deref() {
        let mut order_unprocessed = |reason: String, failed: bool| {
            findings.push(if failed {
                finding("hygiene", "tab-order", false, reason.clone(), Value::Null)
            } else {
                unchecked("hygiene", "tab-order", reason.clone(), Value::Null)
            });
            unprocessed.push(unprocessed_workspace(Some(own), "tab_order", reason));
        };
        match socket {
            None => order_unprocessed(
                "no guarded Herdr socket for this Herdr binary; tab order not reconciled"
                    .to_owned(),
                false,
            ),
            Some(socket) => match crate::tab_order::list_tabs(socket, own) {
                Err(error) => {
                    order_unprocessed(format!("shown tab order unreadable: {error}"), false)
                }
                Ok(order) => match client.tab_labels(own) {
                    Err(error) => {
                        order_unprocessed(format!("tab listing unreadable: {error}"), false)
                    }
                    Ok(labels) => {
                        let entries =
                            ranked_entries(&order, &claimed, &viewer_tabs, &labels, &order_keys);
                        let desired = crate::tab_order::canonical_tabs(&entries);
                        let mut current = order;
                        let mut refused: Vec<String> = Vec::new();
                        for (index, tab) in desired.iter().enumerate() {
                            if current.get(index) == Some(tab) {
                                continue;
                            }
                            match crate::tab_order::move_tab(socket, tab, index) {
                                Ok(()) => {
                                    current.remove(
                                        current
                                            .iter()
                                            .position(|candidate| candidate == tab)
                                            .unwrap(),
                                    );
                                    current.insert(index, tab.clone());
                                }
                                Err(error) => {
                                    refused.push(format!("move {tab} to {index}: {error}"));
                                }
                            }
                        }
                        if !refused.is_empty() {
                            order_unprocessed(
                                format!("tab moves refused ({})", refused.join("; ")),
                                true,
                            );
                        }
                    }
                },
            },
        }
    }
    let now = host.now();
    let mut seen: std::collections::BTreeSet<String> = Default::default();
    for fact in &census.pane_facts {
        // No bare-shell clock for a tab a record names (#2791): its
        // viewer or seat path owns it, and a clock kept from while it
        // was named must not close it at once if the name goes away.
        let tab_named = census
            .agents
            .iter()
            .any(|agent| agent.viewer_tab_id.as_deref() == Some(fact.tab_id.as_str()))
            || census.evidence.seats.iter().any(|seat| {
                seat.tab_id.as_deref() == Some(fact.tab_id.as_str())
                    || seat.live_tab() == Some(fact.tab_id.as_str())
            });
        if fact.idle_shell == Some(true)
            && own.as_deref() == Some(fact.workspace_id.as_str())
            && !claimed.contains_key(&fact.pane_id)
            && !tab_named
        {
            seen.insert(fact.pane_id.clone());
            bare_since.entry(fact.pane_id.clone()).or_insert(now);
        }
    }
    bare_since.retain(|pane, _| seen.contains(pane));
    // Promotion proof (#1793 check (2)): the recorded pane is live, its
    // foreground is not a bare shell, Herdr recognises an agent in it,
    // and the recorded process identity is alive in the kernel (pid +
    // start time + executable). A label never promotes. Only a
    // `launch_failed` record can be promoted, so the proof (an idle-shell
    // probe per pane, #1971) is paid only for those.
    let agent_facts: Vec<crate::tabs::AgentFacts> = census
        .agents
        .iter()
        .map(|facts| {
            let mut facts = facts.clone();
            let Some(status) = census.statuses.get(&facts.name) else {
                return facts;
            };
            let identity = ["harness_identity", "custom_process_identity"]
                .iter()
                .find_map(|key| {
                    serde_json::from_value::<crate::client::CustomProcessIdentity>(
                        status[*key].clone(),
                    )
                    .ok()
                });
            facts.live_proven = status["lifecycle"].as_str() == Some("launch_failed")
                && status["pane_id"].as_str().is_some_and(|pane| {
                    census
                        .panes
                        .iter()
                        .any(|candidate| candidate.pane_id == pane)
                        && !client.pane_is_idle_shell(pane).unwrap_or(true)
                        && client
                            .pane_info(pane)
                            .is_ok_and(|info| info.agent.is_some())
                })
                && identity.as_ref().is_some_and(|identity| {
                    client.process_liveness(identity) == crate::client::ProcessLiveness::Alive
                });
            facts
        })
        .collect();
    // #1918 (b): stamp first-seen for each current orphan of the own
    // workspace; forget tabs that gained a pane or left the order.
    {
        let live: std::collections::BTreeSet<&str> = census
            .pane_facts
            .iter()
            .map(|fact| fact.tab_id.as_str())
            .collect();
        let orphans: std::collections::BTreeSet<String> = census
            .order_tabs
            .iter()
            .map(|(_, tab)| tab.as_str())
            .filter(|tab| !live.contains(tab))
            .map(str::to_owned)
            .collect();
        for tab in &orphans {
            tab_since.entry(tab.clone()).or_insert(now);
        }
        tab_since.retain(|tab, _| orphans.contains(tab));
    }
    for duplicate in
        crate::tabs::outside_duplicates(&census.pane_facts, &agent_facts, own.as_deref())
    {
        let mut row = finding(
            "hygiene",
            &format!("duplicate {}", duplicate.agent),
            true,
            format!(
                "{} {} {}: outside the registry's workspace; reported, not acted on",
                duplicate.workspace_id, duplicate.tab_id, duplicate.pane_id
            ),
            Value::Null,
        );
        row["duplicate"] = json!({
            "agent": duplicate.agent, "workspace_id": duplicate.workspace_id,
            "tab_id": duplicate.tab_id, "pane_id": duplicate.pane_id,
        });
        findings.push(row);
    }
    let (_, actions) = crate::tabs::plan(
        &census.pane_facts,
        &census.order_tabs,
        &agent_facts,
        bare_since,
        tab_since,
        now,
        config.bare_shell_grace_seconds as f64,
        &census.evidence,
    );
    // A configured-off close switch is a choice, not a failure, but a
    // planned close it holds is still unprocessed (#2912).
    if !config.close_bare_shells
        && actions.iter().any(|action| {
            matches!(
                action,
                crate::tabs::TabAction::ClosePane { .. } | crate::tabs::TabAction::CloseTab { .. }
            )
        })
    {
        if let Some(own) = own.as_deref() {
            unprocessed.push(unprocessed_workspace(
                Some(own),
                "closes",
                "close_bare_shells off",
            ));
        }
    }
    for action in actions {
        (seams.before_act)(&action);
        // A promotion is a record write with no Herdr action: it needs no
        // own workspace (as before #2807). Every Herdr action does.
        if let crate::tabs::TabAction::Promote { agent } = &action {
            if let Err(error) = manager.promote_launch_failed(agent) {
                let reason = format!("promote {agent} failed: {error}");
                findings.push(finding(
                    "hygiene",
                    agent,
                    false,
                    reason.clone(),
                    Value::Null,
                ));
                unprocessed.push(unprocessed_workspace(own.as_deref(), "promotion", reason));
            }
            continue;
        }
        let Some(own) = own.as_deref() else {
            continue;
        };
        match action {
            crate::tabs::TabAction::ClosePane {
                pane_id,
                tab_id,
                why,
            } => {
                if !closes_allowed {
                    continue;
                }
                let Some(planned) = census.pane_facts.iter().find(|f| f.pane_id == pane_id) else {
                    continue;
                };
                // Stable reads first, the volatile ones last (#2807 S6).
                // A record naming the pane, or its tab as a seat or viewer
                // tab, blocks the close (#2807 S1).
                let claimed_now =
                    reload_seats(client, &manager, registry, None).map(|(seats, viewers)| {
                        seats.iter().any(|seat| {
                            seat.pane_id.as_deref() == Some(pane_id.as_str())
                                || seat.tab_id.as_deref() == Some(tab_id.as_str())
                                || seat.places_live_pane_in(&tab_id, Some(pane_id.as_str()))
                        }) || viewers.iter().any(|(_, viewer)| *viewer == tab_id)
                    });
                let info = client.pane_info(&pane_id);
                let fresh = crate::tabs::FreshPane {
                    claimed: claimed_now,
                    located: info
                        .as_ref()
                        .map(|info| {
                            (
                                info.workspace_id.clone(),
                                info.tab_id.clone(),
                                info.terminal_id.clone(),
                            )
                        })
                        .map_err(|error| error.to_string()),
                    idle_shell: client
                        .pane_is_idle_shell(&pane_id)
                        .map_err(|error| error.to_string()),
                    composer_text: client
                        .read_screen_with_runtime(&pane_id, &crate::agent::SystemRuntime::default())
                        .map(|screen| crate::tabs::composer_holds_text(&screen))
                        .map_err(|error| error.to_string()),
                };
                if let Err(refusal) = crate::tabs::recheck_close_pane(planned, own, &fresh) {
                    push_recheck_refusal(
                        &mut findings,
                        &mut unprocessed,
                        own,
                        "closes",
                        &pane_id,
                        refusal,
                    );
                    continue;
                }
                match client.close_pane(&pane_id) {
                    Ok(()) => {
                        closed.push(json!({
                            "pane_id": pane_id, "tab_id": tab_id,
                            "cwd": info.as_ref().ok().map(|info| info.cwd.clone()),
                            "why": why, "closed_at": now,
                        }));
                        bare_since.remove(&pane_id);
                    }
                    Err(error) => {
                        let reason = format!("close pane {pane_id} failed: {error}");
                        findings.push(finding(
                            "hygiene",
                            &pane_id,
                            false,
                            reason.clone(),
                            Value::Null,
                        ));
                        unprocessed.push(unprocessed_workspace(Some(own), "closes", reason));
                    }
                }
            }
            crate::tabs::TabAction::CloseTab { tab_id, why } => {
                if !closes_allowed || why != crate::tabs::ORPHAN_TAB_WHY {
                    continue;
                }
                let scoped = client
                    .panes_in_workspace(own)
                    .map_err(|error| error.to_string());
                let fresh = crate::tabs::FreshTab {
                    seats: reload_seats(client, &manager, registry, scoped.as_deref().ok()).map(
                        |(seats, viewers)| {
                            (seats, viewers.into_iter().map(|(_, tab)| tab).collect())
                        },
                    ),
                    listed: client
                        .tab_labels(own)
                        .map(|labels| labels.into_keys().collect())
                        .map_err(|error| error.to_string()),
                    scoped_panes: scoped,
                    report: client.tab_info(&tab_id).map_err(|error| error.to_string()),
                };
                if let Err(refusal) = crate::tabs::recheck_close_tab(&tab_id, own, &fresh) {
                    push_recheck_refusal(
                        &mut findings,
                        &mut unprocessed,
                        own,
                        "closes",
                        &tab_id,
                        refusal,
                    );
                    continue;
                }
                match client.close_tab(&tab_id) {
                    Ok(()) => {
                        closed.push(json!({"tab_id": tab_id, "why": why, "closed_at": now}));
                        tab_since.remove(&tab_id);
                    }
                    Err(error) => {
                        let reason = format!("close tab {tab_id} failed: {error}");
                        findings.push(finding(
                            "hygiene",
                            &tab_id,
                            false,
                            reason.clone(),
                            Value::Null,
                        ));
                        unprocessed.push(unprocessed_workspace(Some(own), "closes", reason));
                    }
                }
            }
            crate::tabs::TabAction::RenameTab { tab_id, to } => {
                // No other record may name the tab or a pane in it (#2807 S8).
                let tab_panes: Vec<&str> = census
                    .pane_facts
                    .iter()
                    .filter(|fact| fact.tab_id == tab_id)
                    .map(|fact| fact.pane_id.as_str())
                    .collect();
                let refused = match reload_seats(client, &manager, registry, None) {
                    Err(error) => Some(crate::tabs::RecheckRefusal::unverifiable(format!(
                        "registry reload failed: {error}"
                    ))),
                    Ok((seats, viewers)) => seats
                        .iter()
                        .filter(|seat| seat.agent != to)
                        .find(|seat| {
                            seat.tab_id.as_deref() == Some(tab_id.as_str())
                                || seat.live_tab() == Some(tab_id.as_str())
                                || seat
                                    .pane_id
                                    .as_deref()
                                    .is_some_and(|pane| tab_panes.contains(&pane))
                        })
                        .map(|seat| {
                            crate::tabs::RecheckRefusal::changed(format!(
                                "record {} names the tab",
                                seat.agent
                            ))
                        })
                        .or_else(|| {
                            viewers
                                .iter()
                                .find(|(name, tab)| *name != to && *tab == tab_id)
                                .map(|(name, _)| {
                                    crate::tabs::RecheckRefusal::changed(format!(
                                        "record {name} names the tab as its viewer"
                                    ))
                                })
                        }),
                };
                if let Some(refusal) = refused {
                    push_recheck_refusal(
                        &mut findings,
                        &mut unprocessed,
                        own,
                        "label_sync",
                        &tab_id,
                        refusal,
                    );
                    continue;
                }
                if let Err(error) = client.rename_tab(&tab_id, &to) {
                    let reason = format!("rename tab {tab_id} to {to} failed: {error}");
                    findings.push(finding(
                        "hygiene",
                        &tab_id,
                        false,
                        reason.clone(),
                        Value::Null,
                    ));
                    unprocessed.push(unprocessed_workspace(Some(own), "label_sync", reason));
                }
            }
            crate::tabs::TabAction::Promote { .. } => {}
            crate::tabs::TabAction::CreateViewer {
                agent,
                workspace_id,
            } => {
                // Viewer healing is watch-only (#2791): a standalone
                // timer pass gains no new duty, and restore heals viewers
                // itself after its hygiene pass, so neither acts here.
                // The viewer path proves and closes a stale viewer itself
                // (#2807): it may close only inside the own workspace,
                // never through a snapshotting client.
                if suppress_viewers {
                    unprocessed.push(unprocessed_workspace(
                        Some(own),
                        "viewers",
                        format!(
                            "viewer for {agent} suppressed in a standalone pass (the watch heals it)"
                        ),
                    ));
                    continue;
                }
                // Never heal one agent twice in a pass (#2791): the proof
                // path below owns a running headless agent that names a
                // viewer tab, so the planner's action keeps the ensure
                // path only for an agent that names none (and a
                // live-proven record the proof does not judge).
                if agent_facts.iter().any(|facts| {
                    facts.name == agent
                        && facts.headless
                        && facts.lifecycle == "running"
                        && facts.viewer_tab_id.is_some()
                }) {
                    continue;
                }
                let recorded_inside = agent_facts
                    .iter()
                    .find(|facts| facts.name == agent)
                    .and_then(|facts| facts.viewer_tab_id.as_deref())
                    .is_some_and(|tab| {
                        client
                            .tab_info(tab)
                            .is_ok_and(|info| info.workspace_id.as_deref() == Some(own))
                    });
                // An unreadable pre-action inspection proves nothing
                // (#2791): could-not-check, never a failing finding.
                // A close, create, typing, or save error still fails.
                match manager.ensure_headless_viewer_typed(
                    &agent,
                    &workspace_id,
                    closes_allowed
                        && recorded_inside
                        && !census.evidence.protected_coordinators.contains(&agent),
                    census.evidence.protected_coordinators.contains(&agent),
                ) {
                    Ok(_) => {}
                    Err(crate::subagents::ViewerEnsureError::InspectionUnproven(error)) => {
                        let reason = format!("viewer for {agent}: {error}");
                        findings.push(unchecked("hygiene", &agent, reason.clone(), Value::Null));
                        unprocessed.push(unprocessed_workspace(Some(own), "viewers", reason));
                    }
                    Err(error) => {
                        let reason = format!("viewer for {agent} failed: {}", error.error());
                        findings.push(finding(
                            "hygiene",
                            &agent,
                            false,
                            reason.clone(),
                            Value::Null,
                        ));
                        unprocessed.push(unprocessed_workspace(Some(own), "viewers", reason));
                    }
                }
            }
        }
    }
    // The named-viewer proof path (#2791), watch-only: a standalone
    // pass suppressed the planner's viewers above and proves none.
    if !suppress_viewers {
        findings.extend(census_viewer_findings(
            &manager,
            &census,
            true,
            closes_allowed,
            &mut unprocessed,
        ));
    }
    HygieneOutcome {
        findings,
        unprocessed_workspaces: unprocessed,
        observed: !snapshotting,
    }
}

/// Watch the team's boot health until terminated, writing `health.json`.
pub fn watch<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &WatchOptions,
    socket: Option<&Path>,
) -> Result<Value> {
    watch_with(
        client,
        registry,
        host,
        config,
        options,
        socket,
        &HygieneSeams::production(),
    )
}

/// [`watch`] with explicit [`HygieneSeams`] (#2791: a test can spend
/// the census budget before a viewer probe, which production timing
/// never makes deterministic).
#[allow(clippy::too_many_arguments)]
pub(crate) fn watch_with<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    config: &RestoreConfig,
    options: &WatchOptions,
    socket: Option<&Path>,
    seams: &HygieneSeams<'_>,
) -> Result<Value> {
    // Heartbeat from daemon start (#1914), before any state is read, so a block
    // in startup or in the first pass still shows an advancing heartbeat.
    let progress = PassProgress::new(watch_progress_path(&options.state_dir));
    let path = health_path(options);
    let mut alerted: BTreeMap<String, f64> = path
        .as_deref()
        .and_then(read_report)
        .and_then(|previous| serde_json::from_value(previous["alerted"].clone()).ok())
        .unwrap_or_default();
    // Grace clocks obey the standalone pass's freshness rule (#2912):
    // Herdr recreates shells under the same pane ids after a restart,
    // so another boot's (or a long-stale) clock must never close a
    // recreated shell on the first pass. The clocks carry their own
    // observation stamp: health's `checked_at` and `boot_id` refresh
    // on every pass, including a pin, a duty off, check only and a
    // failed census, and none of those may launder a clock nobody
    // observed.
    let fresh_clocks = path.as_deref().and_then(read_report).filter(|previous| {
        hygiene_state_fresh(previous, host.boot_id().ok().as_deref(), host.now())
    });
    let mut bare_since: BTreeMap<String, f64> = fresh_clocks
        .as_ref()
        .and_then(|previous| serde_json::from_value(previous["bare_shell_since"].clone()).ok())
        .unwrap_or_default();
    // #1918: orphan-tab first-seen clock, persisted like bare_shell_since
    // so the grace survives a watch restart. Absent in older health files.
    let mut tab_since: BTreeMap<String, f64> = fresh_clocks
        .as_ref()
        .and_then(|previous| serde_json::from_value(previous["orphan_tab_since"].clone()).ok())
        .unwrap_or_default();
    let mut clocks_stamp = fresh_clocks.as_ref().and_then(hygiene_clocks_checked_at);
    let mut timer_repaired_at: BTreeMap<String, f64> = path
        .as_deref()
        .and_then(read_report)
        .and_then(|previous| serde_json::from_value(previous["timer_repaired_at"].clone()).ok())
        .unwrap_or_default();
    // Timers already reported as stopped by the operator in this stop episode
    // (#1277): persisted so a watch restart does not report the same stop again.
    let mut timer_stopped_noted: std::collections::BTreeSet<String> = path
        .as_deref()
        .and_then(read_report)
        .and_then(|previous| serde_json::from_value(previous["timer_stopped_noted"].clone()).ok())
        .unwrap_or_default();
    // Pins already noticed for a held subject (#1422), persisted so a
    // watch restart does not notice the same pin again. Absent in
    // older health files means empty.
    let mut pin_noted: BTreeMap<String, String> = path
        .as_deref()
        .and_then(read_report)
        .and_then(|previous| serde_json::from_value(previous["pin_noted"].clone()).ok())
        .unwrap_or_default();
    // Units whose cooldown finding has already gone to stderr this episode (#961): a
    // cooldown is logged once when it starts, not on every pass it spans.
    let mut cooldown_noted: std::collections::BTreeSet<String> = Default::default();
    // #2018: boots whose missing restore report this process already
    // reported; in memory only, never persisted to health.json.
    let mut restore_missing_noted: std::collections::BTreeSet<String> = Default::default();
    let mut closed_bare_shells: Vec<Value> = Vec::new();
    let mut pass: u64 = 0;
    loop {
        progress.begin(host.now());
        // Every wrkslots command loads the whole slot registry, so slot images are checked on
        // the first pass and then every tenth. The cadence travels as
        // itself rather than as a cleared manager, since a lane's pin
        // may be the only manager there is.
        let check_slot_images = pass % 10 == 0;
        pass += 1;
        let mut findings = watch_pass(
            client,
            registry,
            host,
            config,
            options,
            check_slot_images,
            &mut timer_repaired_at,
            &mut timer_stopped_noted,
            &mut pin_noted,
        );
        apply_restore_missing_once(&mut findings, &mut restore_missing_noted);
        // Workspace hygiene and canonical tab order:
        // close unclaimed bare shells idle past the grace period, and keep
        // managed workspaces' tabs in canonical order. Best-effort; a
        // failure is a finding, never a watch failure. It runs whatever
        // the restore check above found (#2912): a refused or missing
        // restore is reported beside it, never a reason to leave the
        // recreated layout unreconciled, and anything it cannot
        // process is named in the health file.
        let unprocessed_workspaces = if options.check_only {
            // The viewer report runs even when no repair may happen
            // (#2791); check-only itself never alerts, below.
            findings.extend(viewer_report(client, registry, config, socket, seams));
            vec![unprocessed_workspace(None, "tab_hygiene", "check only")]
        } else if !config.duties.tab_hygiene {
            findings.extend(viewer_report(client, registry, config, socket, seams));
            vec![unprocessed_workspace(
                None,
                "tab_hygiene",
                "tab_hygiene duty off",
            )]
        } else {
            // In memory too (#2912): clocks last observed before a long
            // pin stretch restart here, however often health refreshed.
            drop_stale_hygiene_clocks(
                &mut bare_since,
                &mut tab_since,
                &mut clocks_stamp,
                host.now(),
            );
            let outcome = hygiene_pass(
                client,
                registry,
                config,
                host,
                &mut bare_since,
                &mut tab_since,
                &mut closed_bare_shells,
                socket,
                false,
                seams,
            );
            if outcome.observed {
                clocks_stamp = Some(host.now());
            }
            findings.extend(outcome.findings);
            outcome.unprocessed_workspaces
        };
        ensure_skipped(&mut findings, &config.duties);
        if config.duties.notify && !options.check_only {
            notify_new_duplicates(client, registry, config, host, &findings, &mut alerted);
        }
        let notice = if !config.duties.notify {
            json!({"sent": false, "reason": "notify duty off (skipped-by-config)"})
        } else if options.check_only {
            json!({"sent": false, "reason": "check only"})
        } else {
            alert(client, registry, config, host, &findings, &mut alerted)
        };
        let line = |row: &Value| {
            format!(
                "{} {}: {}",
                row["check"].as_str().unwrap_or("?"),
                row["subject"].as_str().unwrap_or("?"),
                row["detail"].as_str().unwrap_or("")
            )
        };
        for row in findings
            .iter()
            .filter(|row| row["check"] == "timer" && row["cooldown"] != true)
        {
            cooldown_noted.remove(row["subject"].as_str().unwrap_or(""));
        }
        for row in findings.iter().filter(|row| row["ok"] == false) {
            if row["cooldown"] == true
                && !cooldown_noted.insert(row["subject"].as_str().unwrap_or("").to_owned())
            {
                continue;
            }
            // The first stopped-by-operator row is the episode's one report (#1277);
            // noting it here keeps its later cooldown rows off stderr too.
            if row["operator_stopped"] == true {
                cooldown_noted.insert(row["subject"].as_str().unwrap_or("").to_owned());
            }
            eprintln!("agentctl watch: {}", line(row));
        }
        // A held pin is noticed once per pin (#1422); its state stays
        // in health.json every pass, without repeating on stderr.
        for row in findings.iter().filter(|row| row["pin_notice"] == true) {
            eprintln!("agentctl watch: {}", line(row));
        }
        // What the watch itself could not check: its own health, not the subject's.
        let warnings = findings
            .iter()
            .filter(|row| row["warning"].is_string())
            .map(line)
            .collect::<Vec<_>>();
        for warning in &warnings {
            eprintln!("agentctl watch: warning: {warning}");
        }
        let health = json!({
            "schema": "agentctl-watch-health/v1",
            "checked_at": host.now(),
            "hygiene_clocks_checked_at": clocks_stamp,
            "boot_id": host.boot_id().ok(),
            "duties": config.duties.as_json(),
            "ok": findings.iter().filter(|row| row.get("skipped").is_none()).all(|row| row["ok"] == true),
            "warnings": warnings,
            "findings": findings,
            "notice": notice,
            "alerted": alerted,
            "timer_repaired_at": timer_repaired_at,
            "timer_stopped_noted": timer_stopped_noted,
            "pin_noted": pin_noted,
            "bare_shell_since": bare_since,
            "orphan_tab_since": tab_since,
            "closed_bare_shells": closed_bare_shells,
            "unprocessed_workspaces": unprocessed_workspaces,
        });
        if let Some(path) = path.as_deref() {
            if let Err(error) = write_report(path, &health) {
                eprintln!("agentctl watch: {error}");
            }
        }
        if options.once {
            return Ok(health);
        }
        // A long-running watch gardening this registry records itself
        // as its foreground runner (#3208), so a host without systemd
        // can prove gardening; the keeper's own watch records nothing.
        if !options.check_only && config.duties.tab_hygiene {
            if let Err(error) =
                crate::tab_gardening::write_foreground_record(registry, host, options.interval)
            {
                eprintln!("agentctl watch: {error}");
            }
        }
        if !host.terminated() {
            host.sleep(options.interval);
        }
        if host.terminated() {
            eprintln!("agentctl watch: stopping: termination requested");
            return Ok(health);
        }
    }
}

/// One `queue_drains` row as a watch finding (#804, #1434). A queue with
/// nothing pending can still hold claimed work, so the detail names what the
/// pass found in flight, what its drains quarantined and reclassified, and
/// what stayed in flight with each claim's age, instead of reporting a silent
/// zero. Each list stands on its own: work can be in flight after the pass
/// that wasn't there when the pass selected its queues. A young claim keeps
/// the finding ok, because that's ordinary concurrent delivery; one past the
/// inflight bound, or one the pass couldn't judge, doesn't
/// ([`queue_drain_row_ok`]), and the detail says which.
fn queue_finding(row: Value, check_only: bool) -> Value {
    let name = row["name"].as_str().unwrap_or("?").to_owned();
    let age = row["oldest_seconds"]
        .as_u64()
        .map(|seconds| format!("; oldest {seconds}s"))
        .unwrap_or_default();
    let remaining = row["remaining"].as_u64().unwrap_or(0);
    let stale = row["stale"] == true;
    let held_by = held_by_words(&row, remaining);
    let mut recovered = String::new();
    let ids = |key: &str| -> Vec<&str> {
        row[key]
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    for (key, words) in [
        ("inflight", "in flight"),
        ("quarantined", "quarantined"),
        ("reclassified", "reclassified as delivered"),
    ] {
        let named = ids(key);
        if !named.is_empty() {
            recovered.push_str(&format!("; {} {words} ({})", named.len(), named.join(", ")));
        }
    }
    let left = ids("inflight_remaining");
    if !left.is_empty() {
        let aged: Vec<String> = left
            .iter()
            .map(|id| match row["inflight_ages"][id].as_u64() {
                Some(age) => format!("{id} {age}s"),
                None => format!("{id} age unknown"),
            })
            .collect();
        recovered.push_str(&format!(
            "; {} still in flight ({})",
            left.len(),
            aged.join(", ")
        ));
        let bound = row["inflight_bound_seconds"]
            .as_u64()
            .unwrap_or(INFLIGHT_BOUND_SECONDS);
        let past = left.iter().any(|id| {
            row["inflight_ages"][id]
                .as_u64()
                .is_some_and(|age| age > bound)
        });
        if row["inflight_reason"].as_str() == Some("unjudged") {
            recovered.push_str("; the pass couldn't judge it");
            if let Some(error) = row["drain_error"].as_str() {
                let shown = agent_queue::text::show_controls(error);
                let line: String = shown.text.replace('\n', " ").chars().take(300).collect();
                recovered.push_str(&format!(": {line}"));
            }
        } else if past {
            recovered.push_str(&format!("; past the {bound}s inflight bound"));
        }
    }
    finding(
        "queue",
        &name,
        queue_drain_row_ok(&row),
        if check_only {
            format!("{} prompt(s) queued{age}{recovered}", row["queued"])
        } else {
            format!(
                "{} prompt(s) queued{age}; typed {} this pass, {remaining} still pending{}{held_by}{recovered}",
                row["queued"],
                row["typed"],
                if stale {
                    " (past the stale threshold)"
                } else {
                    ""
                }
            )
        },
        row,
    )
}

/// The words a queue finding adds about the prompt its drain stopped at (#2804): `; held by ID
/// (queued Ns ago): REASON`, the reason shown under the queue's text rule and cut to one line of
/// at most 300 characters; empty when nothing is pending or the drain named no prompt.
fn held_by_words(row: &Value, remaining: u64) -> String {
    let Some(id) = row["blocked_id"].as_str().filter(|_| remaining > 0) else {
        return String::new();
    };
    let age = row["blocked_age_seconds"]
        .as_u64()
        .map(|seconds| format!(" (queued {seconds}s ago)"))
        .unwrap_or_default();
    let reason = row["blocked"]
        .as_str()
        .map(|reason| {
            let shown = agent_queue::text::show_controls(reason);
            let line: String = shown.text.replace('\n', " ").chars().take(300).collect();
            format!(": {line}")
        })
        .unwrap_or_default();
    format!("; held by {id}{age}{reason}")
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_queue_finding_names_the_prompt_its_drain_stops_at() {
        let row = json!({
            "blocked_id": "01796433820053674137-1972834",
            "blocked_age_seconds": 2160,
            "blocked": "pane w1:p2 is blocked; a menu is open; nothing was typed\nsecond line \u{1b}",
        });
        let words = held_by_words(&row, 42);
        assert_eq!(
            words,
            format!(
                "; held by 01796433820053674137-1972834 (queued 2160s ago): pane w1:p2 is blocked; \
                 a menu is open; nothing was typed second line {}",
                r"\u{1b}"
            )
        );
        assert_eq!(held_by_words(&row, 0), "");
        assert_eq!(held_by_words(&json!({}), 3), "");
    }

    #[test]
    fn a_queue_still_holding_inflight_work_is_not_a_clean_finding() {
        // #1434: a young live claim is ordinary concurrent delivery, so the
        // finding stays ok and no coordinator alarm follows. Nothing
        // pending and nothing stale stops being healthy once the claim is
        // past the bound, or when the pass couldn't judge it at all. The
        // finding names the age and the reason either way, and it names work
        // that only came to be in flight during the pass.
        let live = |age: u64, reason: &str| {
            json!({
                "name": "lane", "queued": 0, "typed": 0, "remaining": 0,
                "oldest_seconds": null, "stale": false, "drain_error": null,
                "blocked": null, "inflight": ["live-claim"],
                "inflight_remaining": ["live-claim"], "quarantined": [],
                "reclassified": [], "inflight_ages": {"live-claim": age},
                "inflight_bound_seconds": 600, "inflight_reason": reason,
            })
        };
        let found = queue_finding(live(4, "drained"), false);
        assert_eq!(found["ok"], true, "{found}");
        assert!(
            found["detail"]
                .as_str()
                .unwrap()
                .contains("1 still in flight (live-claim 4s)"),
            "{found}"
        );
        assert_eq!(queue_finding(live(600, "check-only"), true)["ok"], true);
        let found = queue_finding(live(601, "check-only"), true);
        assert_eq!(found["ok"], false, "{found}");
        assert!(
            found["detail"]
                .as_str()
                .unwrap()
                .contains("past the 600s inflight bound"),
            "{found}"
        );
        let found = queue_finding(live(4, "unjudged"), false);
        assert_eq!(found["ok"], false, "{found}");
        assert!(
            found["detail"]
                .as_str()
                .unwrap()
                .contains("the pass couldn't judge it"),
            "{found}"
        );

        let claimed_midway = json!({
            "name": "lane", "queued": 1, "typed": 1, "remaining": 0,
            "oldest_seconds": 3, "stale": false, "drain_error": null,
            "blocked": null, "inflight": [],
            "inflight_remaining": ["new-claim"], "quarantined": [],
            "reclassified": [], "inflight_ages": {"new-claim": 2},
            "inflight_bound_seconds": 600, "inflight_reason": "drained",
        });
        let found = queue_finding(claimed_midway, false);
        assert_eq!(found["ok"], true, "{found}");
        assert!(
            found["detail"]
                .as_str()
                .unwrap()
                .contains("1 still in flight (new-claim 2s)"),
            "{found}"
        );

        let settled = json!({
            "name": "lane", "queued": 0, "typed": 0, "remaining": 0,
            "oldest_seconds": null, "stale": false, "drain_error": null,
            "blocked": null, "inflight": ["dead-claim"],
            "inflight_remaining": [], "quarantined": [],
            "reclassified": ["dead-claim"],
        });
        let found = queue_finding(settled, false);
        assert_eq!(found["ok"], true, "{found}");
        assert!(
            found["detail"]
                .as_str()
                .unwrap()
                .contains("1 reclassified as delivered (dead-claim)"),
            "{found}"
        );
    }
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_a_bound_judged_subset_is_consumable_from_a_prior_row() {
        // The subset rules in one pure test (#3437 review), since
        // the restore tests can only plant so many prior shapes.
        // The generation marker decides first: prior custody was
        // keyed by name alone, so a lane recreated between attempts
        // could spend prompts its predecessor's revive judged.
        let marker = token_marker("published-token");
        assert!(marker.starts_with("sha256:"), "{marker}");
        assert!(!marker.contains("published-token"), "{marker}");
        let row = |value: Value| consumable_custody_ids(&value, Some("published-token"));
        assert_eq!(
            row(json!({"action": "revived", "resumed": true,
                       "orphan_custody_generation": marker,
                       "orphan_custody_unrestored": ["old-1", "old-9"],
                       "orphan_custody_consumable": ["old-1"]})),
            ["old-1"]
        );
        assert!(row(json!({"action": "revived", "resumed": true,
                            "orphan_custody_generation": marker,
                            "orphan_custody_unrestored": ["old-9"],
                            "orphan_custody_consumable": []}))
        .is_empty());
        // A hand-edited subset can't spend what the row never named,
        // and a bound row with no subset spends nothing either.
        assert_eq!(
            row(json!({"action": "revived-fresh",
                       "orphan_custody_generation": marker,
                       "orphan_custody_unrestored": ["old-1"],
                       "orphan_custody_consumable": ["old-1", "old-9"]})),
            ["old-1"]
        );
        assert!(row(json!({"action": "revived",
                            "orphan_custody_generation": marker,
                            "orphan_custody_unrestored": ["old-1"]}))
        .is_empty());

        // Another generation, no token in the proof, and every
        // legacy shape spend nothing. A non-resumed legacy row used
        // to be trusted for its displayed ids, but nothing in it
        // says whose they were, and a double report beats spending
        // a replacement's prompts. A promotion gets nothing
        // whatever it displays, marker included.
        let bound = json!({"action": "revived",
                           "orphan_custody_generation": marker,
                           "orphan_custody_unrestored": ["old-1"],
                           "orphan_custody_consumable": ["old-1"]});
        assert!(consumable_custody_ids(&bound, Some("replacement-token")).is_empty());
        assert!(consumable_custody_ids(&bound, None).is_empty());
        assert!(custody_generation_differs(
            &bound,
            Some("replacement-token")
        ));
        assert!(!custody_generation_differs(&bound, Some("published-token")));
        assert!(!custody_generation_differs(&bound, None));
        for legacy in [
            json!({"action": "revived", "orphan_custody_unrestored": ["old-1"]}),
            json!({"action": "revived", "resumed": true,
                   "orphan_custody_unrestored": ["old-1", "old-9"]}),
            json!({"action": "revived",
                   "orphan_custody_unrestored": ["old-1"],
                   "orphan_custody_consumable": ["old-1"]}),
        ] {
            assert!(row(legacy.clone()).is_empty(), "{legacy}");
            // No marker proves nothing, so the display stays by name.
            assert!(!custody_generation_differs(
                &legacy,
                Some("published-token")
            ));
        }
        assert!(row(json!({"action": "promoted",
                            "orphan_custody_generation": marker,
                            "orphan_custody_unrestored": ["old-1"],
                            "orphan_custody_consumable": ["old-1"]}))
        .is_empty());

        // Stamping mints the marker and never the token, and a row
        // stamped with no token drops a marker nobody checked.
        let mut stamped = json!({"name": "lane"});
        stamp_custody_generation(&mut stamped, Some("published-token"));
        assert_eq!(stamped["orphan_custody_generation"], json!(marker));
        assert!(
            !stamped.to_string().contains("published-token"),
            "{stamped}"
        );
        stamp_custody_generation(&mut stamped, None);
        assert!(stamped.get("orphan_custody_generation").is_none());
    }

    #[test]
    fn a_display_marker_binds_nothing_spendable() {
        // #3437 review: a skip or a refusal now carries the marker
        // of the generation it displays, so a later row can drop a
        // replacement's inheritance even where the registry has one
        // report location. The marker mustn't make anything
        // spendable on the way, and the shapes nobody can bind —
        // clean, replaced, no token, a set that moved — stay
        // unmarked.
        let ids = |values: &[&str]| values.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let custody = |unrestored: &[&str], damage: &[&str], retracted: &[&str]| {
            ComposedCustody::prior(&ids(unrestored), &ids(damage), &ids(retracted))
        };
        let mut row = json!({"name": "lane", "action": "skipped",
                             "orphan_custody_unrestored": ["old-1"]});
        stamp_display_generation(
            &mut row,
            &custody(&["old-1"], &[], &[]),
            Some("lane-token"),
            false,
        );
        assert_eq!(
            row["orphan_custody_generation"],
            json!(token_marker("lane-token"))
        );
        assert!(
            row.get("orphan_custody_consumable").is_none(),
            "an unjudged row gained a subset: {row}"
        );
        assert!(consumable_custody_ids(&row, Some("lane-token")).is_empty());
        // Even a hand-edited subset spends nothing outside the
        // revived class, whatever marker the row carries.
        row["orphan_custody_consumable"] = json!(["old-1"]);
        assert!(consumable_custody_ids(&row, Some("lane-token")).is_empty());
        row["action"] = json!("refused");
        assert!(consumable_custody_ids(&row, Some("lane-token")).is_empty());

        // Damage alone still belongs to the generation whose carry
        // wouldn't read, where a token is genuinely in hand.
        let mut row = json!({"name": "lane", "action": "refused"});
        stamp_display_generation(
            &mut row,
            &custody(&[], &["the carry isn't JSON"], &[]),
            Some("lane-token"),
            false,
        );
        assert_eq!(
            row["orphan_custody_generation"],
            json!(token_marker("lane-token"))
        );
        for (composed, token) in [
            (custody(&[], &[], &[]), Some("lane-token")),
            (custody(&["old-1"], &[], &[]), None),
            // A replacement's retractions have to outlive the
            // generation that made them, so no marker may name it.
            (
                ComposedCustody {
                    ids: None,
                    damage: Vec::new(),
                    retracted: ids(&["old-9"]),
                    retired: Vec::new(),
                },
                Some("lane-token"),
            ),
        ] {
            let mut row = json!({"name": "lane", "action": "refused"});
            stamp_display_generation(&mut row, &composed, token, false);
            assert!(
                row.get("orphan_custody_generation").is_none(),
                "{composed:?} gained a marker: {row}"
            );
        }

        // With no token in hand the prior marker survives only
        // where the set didn't move: damage gained and order
        // changed keep it, prompts added or retractions changed
        // don't, and damage alone matches nothing.
        let source = json!({"name": "lane", "action": "revived",
                            "orphan_custody_generation": token_marker("lane-token")});
        let already = custody(&["old-1", "old-2"], &[], &["old-9"]);
        for (composed, kept) in [
            (
                custody(&["old-2", "old-1"], &["the carry isn't JSON"], &["old-9"]),
                true,
            ),
            (
                custody(&["old-1", "old-2", "new-3"], &[], &["old-9"]),
                false,
            ),
            (custody(&["old-1", "old-2"], &[], &[]), false),
            (custody(&[], &["the carry isn't JSON"], &[]), false),
        ] {
            let mut row = json!({"name": "lane", "action": "excluded"});
            keep_custody_marker(&mut row, Some(&source), &already, &composed);
            assert_eq!(
                row.get("orphan_custody_generation").is_some(),
                kept,
                "{composed:?}: {row}"
            );
            assert!(row.get("orphan_custody_consumable").is_none(), "{row}");
        }
        // Damage gained past the source keeps the marker and gains
        // the flag (#3437 review): the set didn't move, but a
        // name-only reading can't say whose copy broke. Damage the
        // source already carried changes neither half.
        let mut row = json!({"name": "lane", "action": "excluded"});
        keep_custody_marker(
            &mut row,
            Some(&source),
            &already,
            &custody(&["old-1", "old-2"], &["the carry isn't JSON"], &["old-9"]),
        );
        assert_eq!(
            row["orphan_custody_generation"],
            json!(token_marker("lane-token")),
            "{row}"
        );
        assert_eq!(
            row["orphan_custody_display_unbound"], true,
            "new damage rode beside a bound marker: {row}"
        );
        assert!(!custody_generation_differs(&row, Some("winner-token")));
        let damaged_source = custody(&["old-1"], &["the carry isn't JSON"], &[]);
        let mut row = json!({"name": "lane", "action": "excluded"});
        keep_custody_marker(&mut row, Some(&source), &damaged_source, &damaged_source);
        assert!(
            row.get("orphan_custody_display_unbound").is_none(),
            "damage the source already carried unbound the row: {row}"
        );
        // A union that reaches past the token in hand takes no
        // marker at all, and the flag is what stops the next
        // attempt stamping a plain token over it. Damage that
        // leaves a source's identity unknown says the same thing
        // in its sentence, in every spelling revive produces, not
        // only the revive journal list (#3437 review).
        for composed in [
            custody(&["old-1", "winner-1"], &[], &[]),
            custody(
                &["old-1"],
                &[
                    "the revive journal list couldn't be read (stray), so a pending \
                   journal's copies couldn't be checked",
                ],
                &[],
            ),
            custody(
                &["old-1"],
                &[
                    "the restart journal directory /r/.restarts couldn't be listed \
                   (Permission denied), so a switch journal only the standing \
                   marker names couldn't be checked",
                ],
                &[],
            ),
            custody(
                &["old-1"],
                &["the record for \"lane\" stands there and couldn't be read \
                   (bad), so its carry couldn't be checked"],
                &[],
            ),
            custody(
                &["old-1"],
                &[
                    "the record for \"lane\" couldn't be inspected (bad), so its \
                   carry couldn't be checked",
                ],
                &[],
            ),
            custody(
                &["old-1"],
                &[
                    "the record under \"lane\" names another lane, so its carry \
                   couldn't be checked",
                ],
                &[],
            ),
        ] {
            let mut row = json!({"name": "lane", "action": "refused",
                                 "orphan_custody_generation": token_marker("stale")});
            let known = composed.damage.is_empty();
            stamp_display_generation(&mut row, &composed, Some("lane-token"), known);
            assert!(
                row.get("orphan_custody_generation").is_none()
                    && row["orphan_custody_display_unbound"] == true
                    && row.get("orphan_custody_consumable").is_none(),
                "an unbound union kept a claim: {composed:?} {row}"
            );
            assert!(!custody_generation_differs(&row, Some("winner-token")));
        }
        // Damage under a proved token isn't identity damage: the
        // sentence can't tell the lane's own journal from a former
        // token's, which is the standing probe's question, so a
        // caller that proved one generation keeps its marker.
        let mut row = json!({"name": "lane", "action": "refused"});
        stamp_display_generation(
            &mut row,
            &custody(
                &["old-1"],
                &["the journal /r/.restarts/sha256:abc.json stands there and \
                   couldn't be read, so any prompts only it holds couldn't be checked"],
                &[],
            ),
            Some("lane-token"),
            false,
        );
        assert_eq!(
            row["orphan_custody_generation"],
            json!(token_marker("lane-token")),
            "{row}"
        );
        assert!(row.get("orphan_custody_display_unbound").is_none(), "{row}");
        // Only `true` is a statement, and a clean row carries none.
        assert!(!display_unbound(
            &json!({"orphan_custody_display_unbound": "yes"})
        ));
        let mut row = json!({"name": "lane", "action": "skipped",
                             "orphan_custody_display_unbound": true});
        stamp_display_generation(&mut row, &custody(&[], &[], &[]), Some("lane-token"), true);
        assert!(row.get("orphan_custody_display_unbound").is_none(), "{row}");

        // A revived row keeps the marker its subset needs, whatever
        // the display does. Exactly the subset stays bound; an id
        // past it, damage, retractions, or a caller that knows the
        // readings reached two generations each unbind the display.
        // Spending never consults the flag, in either direction.
        let revived = |composed: &ComposedCustody, subset: &[&str], unbound: bool| {
            let mut row = json!({"name": "lane", "action": "revived"});
            let mut reported = (!subset.is_empty()).then(|| ReportedOrphanCustody {
                name: "lane".to_owned(),
                token: "published-token".to_owned(),
                unrestored: ids(subset),
            });
            name_revived_custody(
                &mut row,
                &json!({"token": "published-token"}),
                composed,
                &mut reported,
                unbound,
            );
            row
        };
        let exact = revived(&custody(&["old-1"], &[], &[]), &["old-1"], false);
        assert_eq!(
            exact["orphan_custody_generation"],
            json!(token_marker("published-token"))
        );
        assert!(
            exact.get("orphan_custody_display_unbound").is_none(),
            "{exact}"
        );
        assert!(custody_generation_differs(&exact, Some("winner-token")));
        for row in [
            revived(
                &custody(&["old-1", "winner-1"], &[], &[]),
                &["old-1"],
                false,
            ),
            revived(
                &custody(&["old-1"], &["a copy isn't JSON"], &[]),
                &["old-1"],
                false,
            ),
            revived(&custody(&["old-1"], &[], &["old-9"]), &["old-1"], false),
            revived(&custody(&["old-1"], &[], &[]), &["old-1"], true),
            revived(&custody(&["old-1"], &[], &[]), &[], false),
        ] {
            assert_eq!(
                row["orphan_custody_generation"],
                json!(token_marker("published-token")),
                "the subset lost its marker: {row}"
            );
            assert_eq!(row["orphan_custody_display_unbound"], true, "{row}");
            // The display inherits by name, and the subset doesn't.
            assert!(
                !custody_generation_differs(&row, Some("winner-token")),
                "{row}"
            );
            assert!(
                consumable_custody_ids(&row, Some("winner-token")).is_empty(),
                "the flag lent a subset to another generation: {row}"
            );
        }
        let wider = revived(
            &custody(&["old-1", "winner-1"], &[], &[]),
            &["old-1"],
            false,
        );
        assert_eq!(
            consumable_custody_ids(&wider, Some("published-token")),
            ["old-1"],
            "the flag took a judged subset away: {wider}"
        );
        let clean = revived(&custody(&[], &[], &[]), &[], true);
        assert!(
            clean.get("orphan_custody_display_unbound").is_none(),
            "{clean}"
        );

        // The flag doesn't take the marker's terms where nobody
        // holds a token: a set that didn't move keeps both, a set a
        // name-only reading moved keeps the flag alone, and a moved
        // set with no flag behind it gains one.
        let unbound_source = json!({"name": "lane", "action": "revived",
                                    "orphan_custody_generation": token_marker("lane-token"),
                                    "orphan_custody_display_unbound": true});
        for (source, composed, marker) in [
            (
                &unbound_source,
                custody(&["old-1", "old-2"], &[], &["old-9"]),
                true,
            ),
            (
                &unbound_source,
                custody(&["old-1", "old-2", "new-3"], &[], &["old-9"]),
                false,
            ),
            (
                &source,
                custody(&["old-1", "old-2", "new-3"], &[], &["old-9"]),
                false,
            ),
        ] {
            let mut row = json!({"name": "lane", "action": "excluded"});
            keep_custody_marker(&mut row, Some(source), &already, &composed);
            assert_eq!(
                row.get("orphan_custody_generation").is_some(),
                marker,
                "{row}"
            );
            assert_eq!(row["orphan_custody_display_unbound"], true, "{row}");
        }
        assert!(!same_custody_set(
            &custody(&[], &["damage"], &[]),
            &custody(&[], &[], &[])
        ));
        assert!(same_custody_set(
            &custody(&[], &["damage"], &["old-9"]),
            &custody(&[], &[], &["old-9"])
        ));
    }

    #[test]
    fn a_plans_shape_unbinds_its_union_clause_by_clause() {
        // #3437 review: the one integration row meant to exercise
        // this inference came from a real revive error, which
        // unbinds outright without asking it. Beside a pending
        // journal several clauses fire at once anyway — the status
        // can't load, so its token is missing as well as the phase
        // standing — so each clause answers alone here, with every
        // other signal held at the bound shape.
        let ids = |values: &[&str]| values.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let prior = ComposedCustody::prior(&ids(&["old-1"]), &[], &[]);
        let empty = ComposedCustody::prior(&[], &[], &[]);
        let bound = json!({"action": "blocked", "token": "lane-token"});
        let shape = |plan: &Value,
                     status: Option<&str>,
                     headless: bool,
                     judgement: CustodyJudgement,
                     prior: &ComposedCustody,
                     prior_unbound: bool,
                     row: Option<&Value>| {
            plan_shape_unbound(plan, status, headless, judgement, prior, prior_unbound, row)
        };
        // The ordinary blocked-carry shape the marker was added for.
        assert!(!shape(
            &bound,
            Some("lane-token"),
            false,
            CustodyJudgement::Judged,
            &empty,
            false,
            None
        ));
        // A transaction phase alone: the status agrees, the lane is
        // a pane lane, and nothing prior contributed.
        let phased = json!({"action": "blocked", "token": "lane-token",
                            "transaction_phase": "ready"});
        assert!(shape(
            &phased,
            Some("lane-token"),
            false,
            CustodyJudgement::Judged,
            &empty,
            false,
            None
        ));
        // No status, and a status naming another generation.
        assert!(shape(
            &bound,
            None,
            false,
            CustodyJudgement::Judged,
            &empty,
            false,
            None
        ));
        assert!(shape(
            &bound,
            Some("winner-token"),
            false,
            CustodyJudgement::Judged,
            &empty,
            false,
            None
        ));
        // A blocked headless plan, which headless plans don't phase;
        // a headless skip in the same shape stays bound.
        assert!(shape(
            &bound,
            Some("lane-token"),
            true,
            CustodyJudgement::Judged,
            &empty,
            false,
            None
        ));
        assert!(!shape(
            &json!({"action": "skip", "token": "lane-token"}),
            Some("lane-token"),
            true,
            CustodyJudgement::NotJudged,
            &empty,
            false,
            None
        ));
        // A prior union that contributed unbound, or under another
        // generation's marker, beside an unjudged plan. A judged
        // plan superseded the prior whole, and an empty prior
        // contributed nothing, so neither unbinds.
        let foreign = json!({"name": "lane", "action": "revived",
                             "orphan_custody_generation": token_marker("winner-token")});
        assert!(shape(
            &bound,
            Some("lane-token"),
            false,
            CustodyJudgement::NotJudged,
            &prior,
            true,
            None
        ));
        assert!(shape(
            &bound,
            Some("lane-token"),
            false,
            CustodyJudgement::NotJudged,
            &prior,
            false,
            Some(&foreign)
        ));
        assert!(!shape(
            &bound,
            Some("lane-token"),
            false,
            CustodyJudgement::Judged,
            &prior,
            true,
            Some(&foreign)
        ));
        assert!(!shape(
            &bound,
            Some("lane-token"),
            false,
            CustodyJudgement::NotJudged,
            &empty,
            true,
            Some(&foreign)
        ));
    }

    #[test]
    fn prior_rows_stand_in_only_for_the_lanes_a_run_hasnt_decided() {
        // #3437 review: progress, a partial report and an
        // incomplete final report all seed through here, so the
        // shapes that could drop or duplicate a row belong in one
        // pure test. A decided lane keeps this run's row, an
        // unreached one keeps the killed attempt's, and the
        // configured coordinator takes the coordinator row whichever
        // half the prior report kept it in.
        let prior: BTreeMap<String, Value> = [
            (
                "lead".to_owned(),
                json!({"name": "lead", "action": "revived"}),
            ),
            (
                "lane-b".to_owned(),
                json!({"name": "lane-b", "action": "revived"}),
            ),
            (
                "lane-c".to_owned(),
                json!({"name": "lane-c", "action": "promoted"}),
            ),
        ]
        .into_iter()
        .collect();
        let current = vec!["lead".to_owned(), "lane-b".to_owned(), "lane-c".to_owned()];
        let seeded = report_with_prior_rows(
            &json!({"agents": [{"name": "lane-b", "action": "refused"}]}),
            &prior,
            Some("lead"),
            Some(&current),
        );
        assert_eq!(seeded["coordinator"]["name"], "lead", "{seeded}");
        assert_eq!(
            seeded["agents"],
            json!([
                {"name": "lane-b", "action": "refused"},
                {"name": "lane-c", "action": "promoted"},
            ]),
            "{seeded}"
        );
        // A coordinator this run already decided isn't replaced, and
        // its prior row doesn't reappear among the agents either.
        let seeded = report_with_prior_rows(
            &json!({"coordinator": {"name": "lead", "action": "skipped"}, "agents": []}),
            &prior,
            Some("lead"),
            Some(&current),
        );
        assert_eq!(seeded["coordinator"]["action"], "skipped", "{seeded}");
        assert_eq!(
            seeded["agents"].as_array().map(Vec::len),
            Some(2),
            "{seeded}"
        );
        // The configuration moved on: lane-c coordinates now, so its
        // prior agent row becomes the coordinator row and the old
        // coordinator, still registered, stands among the agents.
        let seeded = report_with_prior_rows(&json!({}), &prior, Some("lane-c"), Some(&current));
        assert_eq!(seeded["coordinator"]["name"], "lane-c", "{seeded}");
        assert_eq!(
            seeded["agents"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|row| row["name"].as_str())
                .collect::<Vec<_>>(),
            vec!["lane-b", "lead"],
            "{seeded}"
        );
        // Nothing prior, nothing seeded — a dry run's shape included.
        let report = json!({"agents": []});
        assert_eq!(
            report_with_prior_rows(&report, &BTreeMap::new(), Some("lead"), Some(&current)),
            report
        );

        // Lanes nothing names now don't seed at all (#3437 review):
        // a removed lane kept reappearing in every incomplete
        // final, and a deconfigured ghost coordinator became an
        // agent row whose re-summary polluted the counts. Their
        // custody is named once apart instead, and an early error
        // before the names are known keeps everything.
        let gone: BTreeMap<String, Value> = [
            (
                "ghost-lead".to_owned(),
                json!({"name": "ghost-lead", "action": "revived-fresh",
                       "warning": "ghost-lead was started FRESH",
                       "orphan_custody_unrestored": ["old-6"],
                       "orphan_custody_consumable": ["old-6"],
                       "orphan_custody_generation": token_marker("ghost-token")}),
            ),
            (
                "removed-lane".to_owned(),
                json!({"name": "removed-lane", "action": "refused",
                       "orphan_custody_unrestored": ["old-2"],
                       "orphan_custody_damage": ["a copy couldn't be read"],
                       "orphan_custody_retracted": ["old-9"]}),
            ),
            (
                "quiet-lane".to_owned(),
                json!({"name": "quiet-lane", "action": "revived"}),
            ),
            (
                "lane-b".to_owned(),
                json!({"name": "lane-b", "action": "revived"}),
            ),
        ]
        .into_iter()
        .collect();
        let current = vec!["lane-b".to_owned()];
        let seeded = report_with_prior_rows(&json!({}), &gone, None, Some(&current));
        assert!(seeded["coordinator"].is_null(), "{seeded}");
        assert_eq!(
            seeded["agents"],
            json!([{"name": "lane-b", "action": "revived"}]),
            "a gone lane seeded as an agent: {seeded}"
        );
        let early = report_with_prior_rows(&json!({}), &gone, None, None);
        assert_eq!(
            early["agents"].as_array().map(Vec::len),
            Some(4),
            "an early error dropped rows before the names were known: {early}"
        );

        let removed = removed_lane_custody(&gone, &[], &current);
        assert_eq!(
            removed
                .iter()
                .filter_map(|entry| entry["name"].as_str())
                .collect::<Vec<_>>(),
            vec!["ghost-lead", "removed-lane"],
            "{removed:?}"
        );
        assert_eq!(removed[0]["orphan_custody_unrestored"], json!(["old-6"]));
        assert!(
            removed[0].get("orphan_custody_consumable").is_none()
                && removed[0].get("orphan_custody_generation").is_none(),
            "a removed entry looked spendable: {removed:?}"
        );
        assert_eq!(removed[1]["orphan_custody_unrestored"], json!(["old-2"]));
        assert_eq!(
            removed[1]["orphan_custody_damage"],
            json!(["a copy couldn't be read"])
        );
        assert_eq!(removed[1]["orphan_custody_retracted"], json!(["old-9"]));
        assert!(
            removed[1]["warnings"].to_string().contains("except old-2"),
            "{removed:?}"
        );
        // The next attempt has no rows for these lanes, so the
        // entries themselves carry the custody — a lane that's
        // back included, since nothing rowed it in between.
        assert_eq!(
            removed_lane_custody(&BTreeMap::new(), &removed, &current),
            removed
        );
        let back = vec!["lane-b".to_owned(), "removed-lane".to_owned()];
        assert_eq!(
            removed_lane_custody(&BTreeMap::new(), &removed, &back),
            removed,
            "a returning lane dropped the only record of its prompts"
        );
    }

    #[test]
    fn removed_custody_survives_a_return_and_a_second_removal() {
        // #3437 review: an entry outlives every later shape of its
        // lane. While the lane stands, its row stays separate;
        // gone again, an empty row can't erase the entry and a
        // row with other custody merges into it instead of
        // overwriting it. Duplicate and hand-edited carried
        // entries rebuild into one unspendable entry, and a
        // displayed id wins over a retraction of the same id.
        let carried = vec![
            json!({"name": "lane", "orphan_custody_unrestored": ["old-2"],
                   "orphan_custody_damage": ["a copy couldn't be read"],
                   "orphan_custody_retracted": ["old-9"],
                   "orphan_custody_consumable": ["old-2"],
                   "orphan_custody_generation": token_marker("old-token")}),
            json!({"name": "lane", "orphan_custody_unrestored": ["old-3"]}),
            json!({"name": "quiet"}),
        ];
        let current = vec!["lane".to_owned()];
        let row = |value: Value| BTreeMap::from([("lane".to_owned(), value)]);
        let ids = |entries: &[Value]| {
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert_eq!(entries[0]["name"], "lane");
            assert!(
                entries[0].get("orphan_custody_consumable").is_none()
                    && entries[0].get("orphan_custody_generation").is_none(),
                "a removed entry looked spendable: {entries:?}"
            );
            entries[0]["orphan_custody_unrestored"].clone()
        };
        // Back, with a row naming other prompts: the row stands
        // on its own and the entry keeps only its own set.
        let standing = row(json!({"name": "lane", "action": "revived",
                                  "orphan_custody_unrestored": ["new-1"]}));
        assert_eq!(
            ids(&removed_lane_custody(&standing, &carried, &current)),
            json!(["old-2", "old-3"])
        );
        // Gone again behind an empty row — a headless revive's
        // shape — and behind no row at all.
        let empty = row(json!({"name": "lane", "action": "revived"}));
        assert_eq!(
            ids(&removed_lane_custody(&empty, &carried, &[])),
            json!(["old-2", "old-3"])
        );
        assert_eq!(
            ids(&removed_lane_custody(&BTreeMap::new(), &carried, &[])),
            json!(["old-2", "old-3"])
        );
        // Gone again with other custody, damage, a reused id and
        // a retraction of a displayed one: the union stands, and
        // only the retraction naming nothing displayed survives.
        let newer = row(json!({"name": "lane", "action": "refused",
                               "orphan_custody_unrestored": ["new-1", "old-9"],
                               "orphan_custody_damage": ["another copy couldn't be read"],
                               "orphan_custody_retracted": ["old-2", "old-7"]}));
        let merged = removed_lane_custody(&newer, &carried, &[]);
        assert_eq!(ids(&merged), json!(["old-2", "old-3", "new-1", "old-9"]));
        assert_eq!(
            merged[0]["orphan_custody_damage"],
            json!(["a copy couldn't be read", "another copy couldn't be read"])
        );
        assert_eq!(merged[0]["orphan_custody_retracted"], json!(["old-7"]));
        // The merged entry is what the next attempt carries, so
        // carrying it again changes nothing.
        assert_eq!(removed_lane_custody(&BTreeMap::new(), &merged, &[]), merged);
        assert_eq!(
            removed_lane_custody(&BTreeMap::new(), &merged, &current),
            merged
        );
    }

    #[test]
    fn a_pipe_where_a_report_belongs_is_unreadable_without_hanging() {
        // #3437 review: reports and the driver alarm keep their
        // unreadable-means-no-report fallback, cap included; only
        // the wait goes.
        let base = std::env::temp_dir().join(format!(
            "agentctl-report-pipe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let pipe = base.join("boot.json");
        pipe_at(&pipe);
        let link = base.join("link.json");
        std::os::unix::fs::symlink(&pipe, &link).unwrap();
        let dangling = base.join("dangling.json");
        std::os::unix::fs::symlink(base.join("gone"), &dangling).unwrap();
        let directory = base.join("directory.json");
        fs::create_dir_all(&directory).unwrap();
        let regular = base.join("regular.json");
        fs::write(&regular, "{\"complete\": true}").unwrap();
        let regular_link = base.join("regular-link.json");
        std::os::unix::fs::symlink(&regular, &regular_link).unwrap();
        // The cap is a stop, not a rejection: a document cut in
        // the middle doesn't parse, while one whole inside the
        // first mebibyte still does.
        let cut = base.join("cut.json");
        fs::write(&cut, format!("{{\"x\": \"{}\"}}", "y".repeat(1 << 20))).unwrap();
        let padded = base.join("padded.json");
        fs::write(
            &padded,
            format!("{{\"complete\": true}}{}", " ".repeat(1 << 20)),
        )
        .unwrap();
        let paths = [
            pipe.clone(),
            link,
            dangling,
            directory,
            regular_link,
            cut,
            padded,
            base.join("absent.json"),
        ];
        let read = without_hanging("read_report", std::slice::from_ref(&pipe), move || {
            paths
                .iter()
                .map(|path| read_report(path))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            read,
            vec![
                None,
                None,
                None,
                None,
                Some(json!({"complete": true})),
                None,
                Some(json!({"complete": true})),
                None,
            ]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_agents_refuses_a_restore_config_that_became_a_pipe() {
        // #3437 review, the document leg: every shape the initial
        // strict load couldn't have left behind refuses by name,
        // a valid concurrent edit survives whole, and only a file
        // absent at both readings becomes the minimal document.
        let base = std::env::temp_dir().join(format!(
            "agentctl-write-agents-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let path = base.join(CONFIG_FILE);
        pipe_at(&path);
        let piped = path.clone();
        let error = without_hanging(
            "restore_document_for_agents",
            std::slice::from_ref(&path),
            move || {
                restore_document_for_agents(&piped, true, Some("lead"))
                    .unwrap_err()
                    .to_string()
            },
        );
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(base.join("gone"), &path).unwrap();
        assert!(restore_document_for_agents(&path, true, Some("lead")).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "{ not json").unwrap();
        assert!(restore_document_for_agents(&path, true, Some("lead")).is_err());
        fs::write(&path, "[1, 2]").unwrap();
        assert!(restore_document_for_agents(&path, true, Some("lead")).is_err());
        fs::remove_file(&path).unwrap();
        let error = restore_document_for_agents(&path, true, Some("lead"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("disappeared"), "{error}");
        assert_eq!(
            restore_document_for_agents(&path, false, Some("lead")).unwrap(),
            json!({"schema": CONFIG_SCHEMA, "coordinator": "lead"})
        );
        let edited = json!({"schema": CONFIG_SCHEMA, "coordinator": "lead",
                            "exclude": ["held"], "units": ["bridge.service"],
                            "future_key": {"kept": true}});
        fs::write(&path, edited.to_string()).unwrap();
        assert_eq!(
            restore_document_for_agents(&path, true, Some("lead")).unwrap(),
            edited
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn removed_custody_seeds_only_from_this_boots_reports() {
        // #3437 review: the wider source stops at the boot and at
        // the registry. A report naming another boot, or none at
        // all, counts for nobody whatever file it stands in — every
        // real report names its boot — and an explicit report
        // directory two registries share can't lend one team's
        // entries or rows to the other. A hand-edited entry still
        // rebuilds unspendable, and a completed row's custody
        // stands in the display map beside it.
        let base = std::env::temp_dir().join(format!(
            "agentctl-removed-boot-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        let other = base.join("other");
        let reports = base.join("reports");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&reports).unwrap();
        let config = RestoreConfig {
            report_dir: Some(reports.clone()),
            ..RestoreConfig::empty()
        };
        let entry = |name: &str, id: &str| {
            json!({"name": name, "orphan_custody_unrestored": [id],
                   "orphan_custody_consumable": [id],
                   "orphan_custody_generation": token_marker("hand-edited")})
        };
        let seeded = |registry: &Path| prior_display_custody(registry, &config, "boot-a");
        fs::write(
            reports.join("boot-b.json"),
            json!({"boot_id": "boot-b", "complete": true,
                   "registry_id": team_key(&registry),
                   "removed_lane_custody": [entry("other-boot", "old-9")]})
            .to_string(),
        )
        .unwrap();
        for document in [
            // This boot's file, naming another boot inside it.
            json!({"boot_id": "boot-b", "complete": true,
                   "epoch": {"boot_id": "boot-b"},
                   "registry_id": team_key(&registry),
                   "removed_lane_custody": [entry("misfiled", "old-8")]}),
            // No boot at all, which no real report writes.
            json!({"complete": true, "registry_id": team_key(&registry),
                   "removed_lane_custody": [entry("bootless", "old-7")]}),
            // The other registry's report, in the shared directory.
            json!({"boot_id": "boot-a", "complete": true,
                   "registry_id": team_key(&other),
                   "agents": [{"name": "theirs", "action": "revived",
                               "orphan_custody_unrestored": ["old-6"]}],
                   "removed_lane_custody": [entry("theirs", "old-6")]}),
            // No identity at all, so nothing can prove whose it is.
            json!({"boot_id": "boot-a", "complete": true,
                   "removed_lane_custody": [entry("anonymous", "old-5")]}),
        ] {
            fs::write(reports.join("boot-a.json"), document.to_string()).unwrap();
            let (entries, rows) = seeded(&registry);
            assert!(
                entries.is_empty() && rows.is_empty(),
                "an unproved report seeded custody: {entries:?} {rows:?}"
            );
        }
        fs::write(
            reports.join("boot-a.json"),
            json!({"boot_id": "boot-a", "complete": true,
                   "epoch": {"boot_id": "boot-a", "user_manager": "invocation:m1"},
                   "registry_id": team_key(&registry),
                   "agents": [{"name": "rowed", "action": "revived",
                               "orphan_custody_unrestored": ["old-3"],
                               "orphan_custody_consumable": ["old-3"],
                               "orphan_custody_generation": token_marker("token-a")}],
                   "removed_lane_custody": [entry("lane", "old-2")]})
            .to_string(),
        )
        .unwrap();
        let (entries, rows) = seeded(&registry);
        assert_eq!(rows["rowed"]["orphan_custody_unrestored"], json!(["old-3"]));
        assert!(
            rows["rowed"].get("orphan_custody_consumable").is_none(),
            "a display row looked spendable: {rows:?}"
        );
        assert_eq!(
            rows["rowed"]["orphan_custody_generation"],
            json!(token_marker("token-a"))
        );
        let rebuilt = removed_lane_custody(&BTreeMap::new(), &entries, &[]);
        assert_eq!(rebuilt.len(), 1, "{rebuilt:?}");
        assert_eq!(rebuilt[0]["orphan_custody_unrestored"], json!(["old-2"]));
        assert!(
            rebuilt[0].get("orphan_custody_consumable").is_none()
                && rebuilt[0].get("orphan_custody_generation").is_none(),
            "a hand-edited entry looked spendable: {rebuilt:?}"
        );
        // The other registry, reading the same directory, gets
        // nothing from this registry's report either.
        let (entries, rows) = seeded(&other);
        assert!(
            entries.is_empty() && rows.is_empty(),
            "{entries:?} {rows:?}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_current_location_answers_each_lane_whole() {
        // #3437 review: unioning every report location let a stale
        // report resurrect a candidate a newer attempt had
        // retracted, kept quoting ids a judged row had cleared, and
        // dropped a generation marker entirely wherever one row
        // carried none. Locations answer in read order now, one
        // lane at a time, so an incomplete current report still
        // doesn't shadow a lane it never reached.
        let base = std::env::temp_dir().join(format!(
            "agentctl-report-precedence-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        let shared = base.join("shared");
        for directory in [
            reports_directory(&registry),
            registry.join("restore-reports"),
            registry.join("agents/restore-reports"),
            shared.clone(),
        ] {
            fs::create_dir_all(&directory).unwrap();
        }
        let config = RestoreConfig::empty();
        let own = team_key(&registry);
        let write = |directory: &Path, document: Value| {
            let mut document = document;
            document["boot_id"] = json!("boot-a");
            document["registry_id"] = json!(own);
            fs::write(directory.join("boot-a.json"), document.to_string()).unwrap();
        };
        write(
            &reports_directory(&registry),
            json!({"complete": false, "agents": [
                {"name": "retracted-lane", "action": "refused",
                 "orphan_custody_unrestored": ["new-1"],
                 "orphan_custody_retracted": ["old-2"]},
                {"name": "clean-lane", "action": "revived",
                 "orphan_custody_consumable": [],
                 "orphan_custody_generation": token_marker("clean-token")},
                {"name": "unmarked-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-3", "winner-3"]},
                {"name": "changed-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-4", "new-4"]},
                {"name": "conflict-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-5"]},
                // The same set the legacy report holds, written in
                // another order beside a carry that has since
                // broken, and a lane with damage where its set was.
                {"name": "damaged-lane", "action": "excluded",
                 "orphan_custody_unrestored": ["old-11", "old-10"],
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_retracted": ["old-13", "old-12"]},
                {"name": "unnamed-lane", "action": "excluded",
                 "orphan_custody_damage": ["the carry isn't JSON"]},
                {"name": "unbound-lane", "action": "refused",
                 "orphan_custody_unrestored": ["old-14", "winner-14"],
                 "orphan_custody_display_unbound": true},
                // Markerless winners whose only same-set earlier
                // documents spell the flag without a marker, or
                // beside somebody else's marker (#3437 review).
                {"name": "flag-only-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-15", "winner-15"]},
                {"name": "flag-and-marker-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-16", "winner-16"]},
                // Bound winners (#3437 review): the closure used to
                // run only where the winner had no marker, so these
                // never consulted the same-set documents below.
                {"name": "bound-flag-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-17", "winner-17"],
                 "orphan_custody_generation": token_marker("bound-flag-token")},
                {"name": "bound-conflict-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-18"],
                 "orphan_custody_generation": token_marker("bound-conflict-a")},
                {"name": "bound-damage-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-19"],
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("bound-damage-token")},
                {"name": "bound-agreeing-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-20"],
                 "orphan_custody_damage": ["a shared sentence"],
                 "orphan_custody_generation": token_marker("bound-agreeing-token")},
                // Damage in the other direction, damage two
                // documents cover only between them, and rows with
                // no set behind their damage at all.
                {"name": "reverse-damage-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-21"],
                 "orphan_custody_generation": token_marker("reverse-damage-token")},
                {"name": "split-damage-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["old-22"],
                 "orphan_custody_damage": ["one sentence", "another sentence"],
                 "orphan_custody_generation": token_marker("split-damage-token")},
                {"name": "damage-conflict-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-conflict-a")},
                {"name": "damage-flag-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-flag-token")},
                {"name": "damage-agreeing-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-agreeing-token")},
                {"name": "damage-unmarked-lane", "action": "excluded",
                 "orphan_custody_damage": ["the carry isn't JSON"]},
            ],
            "unjudged_lane_custody": [
                {"name": "gated-lane", "orphan_custody_unrestored": ["old-7"],
                 "orphan_custody_consumable": ["old-7"],
                 "orphan_custody_generation": token_marker("gated-token")},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["new-gone"]},
            ]}),
        );
        write(
            &registry.join("restore-reports"),
            json!({"complete": true, "agents": [
                {"name": "retracted-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-2"]},
                {"name": "clean-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-9"]},
                {"name": "unmarked-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-3", "winner-3"],
                 "orphan_custody_consumable": ["old-3"],
                 "orphan_custody_display_unbound": true,
                 "orphan_custody_generation": token_marker("unmarked-token")},
                {"name": "changed-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-4"],
                 "orphan_custody_generation": token_marker("changed-token")},
                {"name": "conflict-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-5"],
                 "orphan_custody_generation": token_marker("conflict-a")},
                {"name": "gated-lane", "action": "revived",
                 "orphan_custody_unrestored": ["stale-gated"]},
                {"name": "fallback-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-8"],
                 "orphan_custody_generation": token_marker("fallback-token")},
                {"name": "damaged-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-10", "old-11"],
                 "orphan_custody_damage": ["an older sentence"],
                 "orphan_custody_retracted": ["old-12", "old-13"],
                 "orphan_custody_generation": token_marker("damaged-token")},
                {"name": "unnamed-lane", "action": "revived",
                 "orphan_custody_consumable": [],
                 "orphan_custody_generation": token_marker("unnamed-token")},
                {"name": "flag-only-lane", "action": "refused",
                 "orphan_custody_unrestored": ["old-15", "winner-15"],
                 "orphan_custody_display_unbound": true},
                {"name": "flag-and-marker-lane", "action": "refused",
                 "orphan_custody_unrestored": ["old-16", "winner-16"],
                 "orphan_custody_display_unbound": true},
                {"name": "bound-flag-lane", "action": "refused",
                 "orphan_custody_unrestored": ["old-17", "winner-17"],
                 "orphan_custody_display_unbound": true},
                {"name": "bound-conflict-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-18"],
                 "orphan_custody_consumable": ["old-18"],
                 "orphan_custody_generation": token_marker("bound-conflict-b")},
                {"name": "bound-damage-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-19"],
                 "orphan_custody_generation": token_marker("bound-damage-token")},
                {"name": "bound-agreeing-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-20"],
                 "orphan_custody_damage": ["a shared sentence"],
                 "orphan_custody_generation": token_marker("bound-agreeing-token")},
                {"name": "reverse-damage-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-21"],
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("reverse-damage-token")},
                {"name": "split-damage-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-22"],
                 "orphan_custody_damage": ["one sentence"],
                 "orphan_custody_generation": token_marker("split-damage-token")},
                {"name": "damage-conflict-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-conflict-b")},
                {"name": "damage-flag-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_display_unbound": true},
                {"name": "damage-agreeing-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-agreeing-token")},
                {"name": "damage-unmarked-lane", "action": "refused",
                 "orphan_custody_damage": ["the carry isn't JSON"],
                 "orphan_custody_generation": token_marker("damage-unmarked-token")},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["old-gone"]},
                {"name": "legacy-gone", "orphan_custody_unrestored": ["old-6"]},
            ]}),
        );
        write(
            &registry.join("agents/restore-reports"),
            json!({"complete": true, "agents": [
                {"name": "conflict-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-5"],
                 "orphan_custody_generation": token_marker("conflict-b")},
                {"name": "fallback-lane", "action": "revived",
                 "orphan_custody_unrestored": ["stale-fallback"]},
                {"name": "flag-and-marker-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-16", "winner-16"],
                 "orphan_custody_generation": token_marker("flagged-token")},
                {"name": "split-damage-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-22"],
                 "orphan_custody_damage": ["another sentence"],
                 "orphan_custody_generation": token_marker("split-damage-token")},
            ]}),
        );
        write(
            &shared,
            json!({"complete": true, "agents": [
                {"name": "shared-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-1"]},
                {"name": "fallback-lane", "action": "revived",
                 "orphan_custody_unrestored": ["stale-shared"]},
            ]}),
        );
        let (entries, rows) = prior_display_custody_in(&registry, &config, "boot-a", Some(shared));
        // A retraction in the newer report isn't undone by the
        // older one, and a clean judged row clears its lane.
        assert_eq!(
            rows["retracted-lane"]["orphan_custody_unrestored"],
            json!(["new-1"]),
            "{rows:?}"
        );
        assert_eq!(
            rows["retracted-lane"]["orphan_custody_retracted"],
            json!(["old-2"])
        );
        assert!(
            !rows.contains_key("clean-lane"),
            "a clean row didn't clear the stale ids: {rows:?}"
        );
        // The marker rides in only where an earlier document holds
        // the same custody set and every such document agrees:
        // a changed set and a contradicted one bind nothing, while
        // damage gained since — sentences and their order apart —
        // doesn't make the set a different one. Damage with no set
        // behind it binds nothing either.
        assert_eq!(
            rows["unmarked-lane"]["orphan_custody_generation"],
            json!(token_marker("unmarked-token")),
            "an unmarked row dropped the marker: {rows:?}"
        );
        // The flag is part of what a marker was allowed to claim,
        // so it rides in with one; the winning document's own
        // unbound row keeps its flag and gains no marker, and a
        // bound lane gains no flag.
        assert_eq!(
            rows["unmarked-lane"]["orphan_custody_display_unbound"], true,
            "a marker rode in without its limit: {rows:?}"
        );
        assert_eq!(rows["unbound-lane"]["orphan_custody_display_unbound"], true);
        assert!(
            rows["unbound-lane"]
                .get("orphan_custody_generation")
                .is_none(),
            "{rows:?}"
        );
        assert!(
            rows["fallback-lane"]
                .get("orphan_custody_display_unbound")
                .is_none(),
            "{rows:?}"
        );
        assert_eq!(
            rows["damaged-lane"]["orphan_custody_generation"],
            json!(token_marker("damaged-token")),
            "damage gained between attempts dropped the marker: {rows:?}"
        );
        assert_eq!(
            rows["damaged-lane"]["orphan_custody_damage"],
            json!(["the carry isn't JSON"]),
            "the winning row's damage didn't stand: {rows:?}"
        );
        // A contradicted marker, a markerless unbound earlier
        // document, and damage gained past the same-set documents
        // each leave the display unbound (#3437 review), while a
        // marker beside a markerless flag keeps both halves.
        assert_eq!(
            rows["conflict-lane"]["orphan_custody_display_unbound"], true,
            "a contradicted marker left the winner's silence: {rows:?}"
        );
        assert_eq!(
            rows["flag-only-lane"]["orphan_custody_display_unbound"], true,
            "the ordinary markerless flag didn't ride: {rows:?}"
        );
        assert!(
            rows["flag-only-lane"]
                .get("orphan_custody_generation")
                .is_none(),
            "{rows:?}"
        );
        assert_eq!(
            rows["flag-and-marker-lane"]["orphan_custody_generation"],
            json!(token_marker("flagged-token")),
            "{rows:?}"
        );
        assert_eq!(
            rows["flag-and-marker-lane"]["orphan_custody_display_unbound"], true,
            "{rows:?}"
        );
        assert_eq!(
            rows["damaged-lane"]["orphan_custody_display_unbound"], true,
            "damage nobody bound rode beside a bound marker: {rows:?}"
        );
        // A bound winner consults the same-set documents behind
        // it (#3437 review): read order isn't recency, so their
        // flag and their contradiction narrow its claim, and
        // damage none of them saw leaves the display unbound.
        // Agreement leaves a bound winner exactly as bound.
        assert_eq!(
            rows["bound-flag-lane"]["orphan_custody_generation"],
            json!(token_marker("bound-flag-token")),
            "{rows:?}"
        );
        assert_eq!(
            rows["bound-flag-lane"]["orphan_custody_display_unbound"], true,
            "a bound winner outranked a same-set flag: {rows:?}"
        );
        assert!(
            rows["bound-conflict-lane"]
                .get("orphan_custody_generation")
                .is_none(),
            "a contradicted winner kept its marker: {rows:?}"
        );
        assert_eq!(
            rows["bound-conflict-lane"]["orphan_custody_display_unbound"], true,
            "{rows:?}"
        );
        assert_eq!(
            rows["bound-damage-lane"]["orphan_custody_generation"],
            json!(token_marker("bound-damage-token")),
            "{rows:?}"
        );
        assert_eq!(
            rows["bound-damage-lane"]["orphan_custody_display_unbound"], true,
            "damage no same-set document saw stayed bound: {rows:?}"
        );
        assert_eq!(
            rows["bound-agreeing-lane"]["orphan_custody_generation"],
            json!(token_marker("bound-agreeing-token")),
            "{rows:?}"
        );
        assert!(
            rows["bound-agreeing-lane"]
                .get("orphan_custody_display_unbound")
                .is_none(),
            "agreeing documents unbound the winner: {rows:?}"
        );
        // Each same-set document answers for its own damage, in
        // both directions: damage only an earlier document saw
        // unbinds a clean winner, and two documents holding one
        // sentence each don't cover a winner that holds both.
        for lane in ["reverse-damage-lane", "split-damage-lane"] {
            assert_eq!(
                rows[lane]["orphan_custody_display_unbound"], true,
                "{lane} stayed bound past damage nobody agreed on: {rows:?}"
            );
            assert!(
                rows[lane].get("orphan_custody_generation").is_some(),
                "{lane} lost the marker its ids were bound by: {rows:?}"
            );
        }
        // A damage-only row goes through the closure as well,
        // although no marker may ride in for it. A contradiction
        // drops the winner's own marker, a flag and a clean
        // same-set document each unbind it, and exact agreement
        // leaves a marked winner bound while binding no unmarked
        // one.
        assert!(
            rows["damage-conflict-lane"]
                .get("orphan_custody_generation")
                .is_none(),
            "a contradicted damage-only winner kept its marker: {rows:?}"
        );
        for lane in ["damage-conflict-lane", "damage-flag-lane", "unnamed-lane"] {
            assert_eq!(
                rows[lane]["orphan_custody_display_unbound"], true,
                "{lane} wasn't narrowed by the documents behind it: {rows:?}"
            );
        }
        assert_eq!(
            rows["damage-agreeing-lane"]["orphan_custody_generation"],
            json!(token_marker("damage-agreeing-token")),
            "{rows:?}"
        );
        assert!(
            rows["damage-agreeing-lane"]
                .get("orphan_custody_display_unbound")
                .is_none(),
            "agreeing damage-only documents unbound the winner: {rows:?}"
        );
        assert!(
            rows["damage-unmarked-lane"]
                .get("orphan_custody_generation")
                .is_none(),
            "a marker rode in for damage with no set behind it: {rows:?}"
        );
        for lane in ["changed-lane", "conflict-lane", "unnamed-lane"] {
            assert!(
                rows[lane].get("orphan_custody_generation").is_none(),
                "{lane} bound ids to an unproved generation: {rows:?}"
            );
        }
        assert_eq!(
            rows["changed-lane"]["orphan_custody_unrestored"],
            json!(["old-4", "new-4"])
        );
        // A seeded entry is the current document's answer where it
        // has no row, a lane it never reached falls through one
        // location at a time, and nothing here is spendable.
        assert_eq!(
            rows["gated-lane"]["orphan_custody_unrestored"],
            json!(["old-7"])
        );
        assert_eq!(
            rows["gated-lane"]["orphan_custody_generation"],
            json!(token_marker("gated-token"))
        );
        assert_eq!(
            rows["fallback-lane"]["orphan_custody_unrestored"],
            json!(["old-8"])
        );
        assert_eq!(
            rows["shared-lane"]["orphan_custody_unrestored"],
            json!(["old-1"])
        );
        assert!(
            rows.values()
                .all(|row| row.get("orphan_custody_consumable").is_none()),
            "a display row looked spendable: {rows:?}"
        );
        // Removed entries take the same precedence among themselves.
        let gone: BTreeMap<&str, &Value> = entries
            .iter()
            .filter_map(|entry| Some((entry["name"].as_str()?, entry)))
            .collect();
        assert_eq!(
            gone["gone-lane"]["orphan_custody_unrestored"],
            json!(["new-gone"]),
            "{entries:?}"
        );
        assert_eq!(
            gone["legacy-gone"]["orphan_custody_unrestored"],
            json!(["old-6"])
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn retirements_union_across_report_locations_and_stand_without_ids() {
        // #3437 loser retirement, review blocker 5. The first
        // document still answers for a lane's ids, damage and
        // marker, since a stale report mustn't resurrect what a
        // newer attempt retracted. A real retirement isn't a
        // reading another one supersedes, though: it's a mutation
        // an attempt made, so every location's real retirements union by
        // journal and digest, an exact duplicate stands once, and
        // a lane or removed entry holding nothing else still
        // stands.
        let base = std::env::temp_dir().join(format!(
            "agentctl-report-retirements-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        let shared = base.join("shared");
        for directory in [
            reports_directory(&registry),
            registry.join("restore-reports"),
            registry.join("agents/restore-reports"),
            shared.clone(),
        ] {
            fs::create_dir_all(&directory).unwrap();
        }
        let config = RestoreConfig::empty();
        let own = team_key(&registry);
        let write = |directory: &Path, document: Value| {
            let mut document = document;
            document["boot_id"] = json!("boot-a");
            document["registry_id"] = json!(own);
            fs::write(directory.join("boot-a.json"), document.to_string()).unwrap();
        };
        let retired = |journal: &str, digest: char, ids: &[&str]| {
            json!({
                "journal": format!("/registry/.restarts/sha256:{journal}.json"),
                "journal_sha256": digest.to_string().repeat(64),
                "quarantine": format!(
                    "/registry/.restarts/custody/retired/sha256:{}.json",
                    digest.to_string().repeat(12)
                ),
                "operation": "interrupted harness switch",
                "phase": "exited",
                "unrestored": ids,
                "dry_run": false,
            })
        };
        // The winner's journal was recreated and retired again
        // under another digest, so a journal-only key would hide
        // the second mutation.
        let first = retired("111111111111", 'a', &["journal-1"]);
        let recreated = retired("111111111111", 'b', &["journal-2"]);
        let third = retired("333333333333", 'c', &[]);
        let shared_only = retired("444444444444", '9', &["journal-4"]);
        let clean = retired("555555555555", 'd', &[]);
        let only = retired("666666666666", 'e', &[]);
        let gated = retired("777777777777", 'f', &[]);
        let duplicate_one = retired("888888888888", '1', &["dup-journal"]);
        let duplicate_two = retired("999999999999", '2', &[]);
        let gone_one = retired("aaaaaaaaaaaa", '3', &["gone-journal"]);
        let gone_two = retired("bbbbbbbbbbbb", '4', &[]);
        let gone_three = retired("cccccccccccc", '5', &[]);
        let retired_gone_one = retired("dddddddddddd", '6', &[]);
        let retired_gone_two = retired("eeeeeeeeeeee", '7', &[]);
        let legacy_gone = retired("ffffffffffff", '8', &[]);
        write(
            &reports_directory(&registry),
            json!({"complete": false, "agents": [
                {"name": "winner-lane", "action": "refused",
                 "orphan_custody_unrestored": ["new-1"],
                 "orphan_custody_retracted": ["old-2"],
                 "retired_switch_journals": [first.clone()]},
                {"name": "clean-lane", "action": "revived",
                 "orphan_custody_consumable": [],
                 "orphan_custody_generation": token_marker("clean-token")},
            ],
            "unjudged_lane_custody": [
                {"name": "gated-lane", "orphan_custody_consumable": ["hand-edited"],
                 "retired_switch_journals": [gated.clone()]},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["new-gone"],
                 "retired_switch_journals": [gone_one.clone()]},
                {"name": "retired-gone",
                 "retired_switch_journals": [retired_gone_one.clone()]},
            ]}),
        );
        write(
            &registry.join("restore-reports"),
            json!({"complete": false, "agents": [
                {"name": "winner-lane", "action": "revived",
                 "orphan_custody_unrestored": ["old-2", "stale-1"],
                 "retired_switch_journals": [first.clone(), recreated.clone()]},
                {"name": "clean-lane", "action": "revived",
                 "orphan_custody_unrestored": ["stale-clean"],
                 "retired_switch_journals": [clean.clone()]},
                {"name": "only-lane", "action": "revived",
                 "retired_switch_journals": [only.clone()]},
                // Duplicate rows are hand-edited, and the document
                // still answers for both mutations.
                {"name": "duplicate-lane", "action": "refused",
                 "orphan_custody_unrestored": ["dup-1"],
                 "retired_switch_journals": [duplicate_one.clone()]},
                {"name": "duplicate-lane", "action": "refused",
                 "retired_switch_journals": [duplicate_two.clone()]},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["old-gone"],
                 "retired_switch_journals": [gone_one.clone(), gone_two.clone()]},
                {"name": "retired-gone", "orphan_custody_unrestored": ["stale-gone"],
                 "retired_switch_journals": [retired_gone_two.clone()]},
                {"name": "legacy-retired-gone",
                 "retired_switch_journals": [legacy_gone.clone()]},
            ]}),
        );
        write(
            &registry.join("agents/restore-reports"),
            json!({"complete": false, "agents": [
                {"name": "winner-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["staler-1"],
                 "retired_switch_journals": [third.clone()]},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["staler-gone"],
                 "retired_switch_journals": [gone_three.clone()]},
            ]}),
        );
        write(
            &shared,
            json!({"complete": false, "agents": [
                {"name": "winner-lane", "action": "skipped",
                 "orphan_custody_unrestored": ["shared-stale"],
                 "retired_switch_journals": [third.clone(), shared_only.clone()]},
            ]}),
        );
        let (entries, rows) = prior_display_custody_in(&registry, &config, "boot-a", Some(shared));

        // The winner's ids and retraction stand exactly, while
        // all four locations answer for the mutations between
        // them. The duplicates of the first and third stand once.
        assert_eq!(
            rows["winner-lane"]["orphan_custody_unrestored"],
            json!(["new-1"]),
            "a stale location resurrected ids: {rows:?}"
        );
        assert_eq!(
            rows["winner-lane"]["orphan_custody_retracted"],
            json!(["old-2"]),
            "{rows:?}"
        );
        assert_eq!(
            rows["winner-lane"]["retired_switch_journals"],
            json!([first, recreated, third, shared_only]),
            "the winner lost a retirement another location recorded: {rows:?}"
        );
        // A clean winner doesn't clear a retirement behind it,
        // and neither does a row or a seeded entry whose only
        // custody is the empty loser it retired.
        for (lane, mutation) in [
            ("clean-lane", &clean),
            ("only-lane", &only),
            ("gated-lane", &gated),
        ] {
            assert_eq!(
                rows[lane]["retired_switch_journals"],
                json!([mutation]),
                "{lane} read as though it held nothing: {rows:?}"
            );
            assert!(
                rows[lane].get("orphan_custody_unrestored").is_none(),
                "{lane} gained stale ids beside its retirement: {rows:?}"
            );
        }
        assert_eq!(
            rows["clean-lane"]["orphan_custody_generation"],
            json!(token_marker("clean-token")),
            "{rows:?}"
        );
        assert_eq!(
            rows["duplicate-lane"]["orphan_custody_unrestored"],
            json!(["dup-1"]),
            "{rows:?}"
        );
        assert_eq!(
            rows["duplicate-lane"]["retired_switch_journals"],
            json!([duplicate_one, duplicate_two]),
            "one document's duplicate rows dropped a mutation: {rows:?}"
        );
        assert!(
            rows.values()
                .all(|row| row.get("orphan_custody_consumable").is_none()),
            "a display row looked spendable: {rows:?}"
        );

        // Progress seeding is where a gated attempt would erase
        // these lanes, so the unjudged entries carry the exact
        // mutations and nothing spendable.
        let current = vec![
            "winner-lane".to_owned(),
            "clean-lane".to_owned(),
            "only-lane".to_owned(),
            "gated-lane".to_owned(),
            "duplicate-lane".to_owned(),
        ];
        let seeded = report_with_prior_custody(
            &json!({"agents": []}),
            &BTreeMap::new(),
            &rows,
            None,
            Some(&current),
        );
        let unjudged: BTreeMap<&str, &Value> = seeded["unjudged_lane_custody"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| Some((entry["name"].as_str()?, entry)))
            .collect();
        assert_eq!(
            unjudged.keys().copied().collect::<Vec<_>>(),
            vec![
                "clean-lane",
                "duplicate-lane",
                "gated-lane",
                "only-lane",
                "winner-lane"
            ],
            "{seeded}"
        );
        for lane in current.iter().map(String::as_str) {
            assert_eq!(
                unjudged[lane]["retired_switch_journals"], rows[lane]["retired_switch_journals"],
                "seeding dropped {lane}'s retirement: {seeded}"
            );
            assert!(
                unjudged[lane].get("orphan_custody_consumable").is_none(),
                "{seeded}"
            );
        }
        // Removed entries take the first location's ids and
        // every location's mutations. The retirement-only lane
        // joins them once it's gone, a retirement-only entry in
        // the current report isn't shadowed by stale ids behind
        // it, and one only a legacy report recorded stands too.
        let still_current: Vec<String> = current
            .iter()
            .filter(|name| name.as_str() != "only-lane")
            .cloned()
            .collect();
        let removed = removed_lane_custody(&rows, &entries, &still_current);
        let gone: BTreeMap<&str, &Value> = removed
            .iter()
            .filter_map(|entry| Some((entry["name"].as_str()?, entry)))
            .collect();
        assert_eq!(
            gone.keys().copied().collect::<Vec<_>>(),
            vec![
                "gone-lane",
                "legacy-retired-gone",
                "only-lane",
                "retired-gone"
            ],
            "{removed:?}"
        );
        assert_eq!(
            gone["gone-lane"]["orphan_custody_unrestored"],
            json!(["new-gone"]),
            "a stale removed entry resurrected ids: {removed:?}"
        );
        assert_eq!(
            gone["gone-lane"]["retired_switch_journals"],
            json!([gone_one, gone_two.clone(), gone_three.clone()]),
            "the removed entry lost a retirement: {removed:?}"
        );
        for (lane, mutations) in [
            ("legacy-retired-gone", json!([legacy_gone])),
            ("only-lane", json!([only])),
            ("retired-gone", json!([retired_gone_one, retired_gone_two])),
        ] {
            assert_eq!(
                gone[lane]["retired_switch_journals"], mutations,
                "{lane} didn't stand on its retirement alone: {removed:?}"
            );
            assert!(
                gone[lane].get("orphan_custody_unrestored").is_none(),
                "{lane} gained stale ids: {removed:?}"
            );
        }
        assert!(
            removed.iter().all(|entry| {
                entry.get("orphan_custody_consumable").is_none()
                    && entry.get("orphan_custody_generation").is_none()
            }),
            "a removed entry looked spendable: {removed:?}"
        );
        // The entries themselves are what the next attempt reads,
        // whether the lanes are still gone or back beside new
        // rows, so carrying them again changes nothing at all.
        assert_eq!(
            removed_lane_custody(&BTreeMap::new(), &removed, &[]),
            removed
        );
        let back: Vec<String> = gone.keys().map(|name| (*name).to_owned()).collect();
        assert_eq!(
            removed_lane_custody(&BTreeMap::new(), &removed, &back),
            removed,
            "a returning lane dropped its retirement"
        );
        // Gone again behind a later row, the entry merges that
        // row's new mutation in and keeps the duplicate once.
        let later = retired("121212121212", '0', &[]);
        let newer = BTreeMap::from([(
            "gone-lane".to_owned(),
            json!({"name": "gone-lane", "action": "refused",
                   "orphan_custody_unrestored": ["later-1"],
                   "retired_switch_journals": [gone_two, later.clone()]}),
        )]);
        let merged = removed_lane_custody(&newer, &removed, &[]);
        let merged_gone = merged
            .iter()
            .find(|entry| entry["name"] == "gone-lane")
            .unwrap();
        assert_eq!(
            merged_gone["orphan_custody_unrestored"],
            json!(["new-gone", "later-1"]),
            "{merged:?}"
        );
        assert_eq!(
            merged_gone["retired_switch_journals"],
            json!([
                retired("aaaaaaaaaaaa", '3', &["gone-journal"]),
                retired("bbbbbbbbbbbb", '4', &[]),
                gone_three,
                later
            ]),
            "a second removal overwrote the entry's mutations: {merged:?}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn planned_retirements_keep_nothing_standing_across_locations() {
        // #3437 loser retirement, second review blocker 4. A real
        // restore's internal dry revive writes planned rows into
        // the persisted report, and every saved retirement in the
        // test above was real, so nothing there could tell a plan
        // from a mutation. Here plans stand in every place a later
        // run reads — a row beside a real retirement, an empty-id
        // row and unjudged entry standing on a plan alone, removed
        // entries, and a second plan for one journal under another
        // digest in a legacy location — and none of them may ride
        // into a display, an unjudged seeding, a removed entry or
        // a replay.
        let base = std::env::temp_dir().join(format!(
            "agentctl-report-planned-retirements-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        for directory in [
            reports_directory(&registry),
            registry.join("restore-reports"),
        ] {
            fs::create_dir_all(&directory).unwrap();
        }
        let config = RestoreConfig::empty();
        let own = team_key(&registry);
        let write = |directory: &Path, document: Value| {
            let mut document = document;
            document["boot_id"] = json!("boot-a");
            document["registry_id"] = json!(own);
            fs::write(directory.join("boot-a.json"), document.to_string()).unwrap();
        };
        let retired = |journal: &str, digest: char, ids: &[&str], dry_run: bool| {
            json!({
                "journal": format!("/registry/.restarts/sha256:{journal}.json"),
                "journal_sha256": digest.to_string().repeat(64),
                "quarantine": format!(
                    "/registry/.restarts/custody/retired/sha256:{}.json",
                    digest.to_string().repeat(12)
                ),
                "operation": "interrupted harness switch",
                "phase": "exited",
                "unrestored": ids,
                "dry_run": dry_run,
            })
        };
        let real = retired("111111111111", 'a', &["journal-1"], false);
        let plan_one = retired("222222222222", 'b', &["planned-1"], true);
        let plan_two = retired("222222222222", 'c', &["planned-2"], true);
        let conflict = retired("333333333333", 'd', &[], false);
        let gone_real = retired("555555555555", 'f', &[], false);
        let shadow_real = retired("999999999999", '3', &[], false);
        write(
            &reports_directory(&registry),
            json!({"complete": false, "agents": [
                {"name": "planned-lane", "action": "refused",
                 "orphan_custody_unrestored": ["new-1"],
                 "retired_switch_journals": [real.clone(), plan_one.clone()]},
                {"name": "empty-planned", "action": "refused",
                 "orphan_custody_display_unbound": true,
                 "retired_switch_journals": [retired("444444444444", 'e', &[], true)]},
                {"name": "conflict-lane", "action": "skipped",
                 "orphan_custody_generation": token_marker("conflict-a"),
                 "retired_switch_journals": [conflict.clone()]},
            ],
            "unjudged_lane_custody": [
                {"name": "gated-planned",
                 "retired_switch_journals": [retired("666666666666", '0', &[], true)]},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane", "orphan_custody_unrestored": ["new-gone"],
                 "retired_switch_journals": [gone_real.clone(),
                     retired("777777777777", '1', &[], true)]},
                {"name": "dry-gone",
                 "retired_switch_journals": [retired("888888888888", '2', &[], true)]},
                {"name": "shadow-gone",
                 "retired_switch_journals": [retired("aaaaaaaaaaaa", '4', &[], true)]},
            ]}),
        );
        write(
            &registry.join("restore-reports"),
            json!({"complete": false, "agents": [
                {"name": "planned-lane", "action": "refused",
                 "orphan_custody_unrestored": ["stale-1"],
                 "retired_switch_journals": [plan_two]},
                // The same empty set under another marker, with
                // damage only this document saw. The closure drops
                // the marker, but a retirement alone earns no flag.
                {"name": "conflict-lane", "action": "skipped",
                 "orphan_custody_generation": token_marker("conflict-b"),
                 "orphan_custody_damage": ["a copy isn't JSON"],
                 "retired_switch_journals": [conflict.clone()]},
            ],
            "removed_lane_custody": [
                {"name": "gone-lane",
                 "retired_switch_journals": [retired("bbbbbbbbbbbb", '5', &[], true)]},
                {"name": "shadow-gone", "retired_switch_journals": [shadow_real.clone()]},
            ]}),
        );
        let (entries, rows) = prior_display_custody_in(&registry, &config, "boot-a", None);
        assert_eq!(
            rows.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["conflict-lane", "planned-lane"],
            "a plan alone kept a display standing: {rows:?}"
        );
        assert_eq!(
            rows["planned-lane"]["retired_switch_journals"],
            json!([real])
        );
        assert_eq!(
            rows["planned-lane"]["orphan_custody_unrestored"],
            json!(["new-1"]),
            "the winner's ids went with its plans: {rows:?}"
        );
        assert_eq!(
            rows["conflict-lane"]["retired_switch_journals"],
            json!([conflict])
        );
        assert!(
            rows["conflict-lane"]
                .get("orphan_custody_generation")
                .is_none()
                && rows["conflict-lane"]
                    .get("orphan_custody_display_unbound")
                    .is_none(),
            "contradicted markers manufactured a flag over no prompt: {rows:?}"
        );
        // Seeding and the removed entries take the same answer.
        // The dry removed entry didn't shadow the legacy real one,
        // and a display map handed a plan directly seeds nothing
        // for it either, so the guarantee doesn't rest on which
        // reader built the map.
        let current = vec![
            "planned-lane".to_owned(),
            "empty-planned".to_owned(),
            "gated-planned".to_owned(),
            "conflict-lane".to_owned(),
        ];
        let seeded = report_with_prior_custody(
            &json!({"agents": []}),
            &BTreeMap::new(),
            &rows,
            None,
            Some(&current),
        );
        assert_eq!(
            seeded["unjudged_lane_custody"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|entry| entry["name"].as_str())
                .collect::<Vec<_>>(),
            vec!["conflict-lane", "planned-lane"],
            "{seeded}"
        );
        assert!(!seeded.to_string().contains("\"dry_run\":true"), "{seeded}");
        let dry_display = BTreeMap::from([(
            "empty-planned".to_owned(),
            json!({"name": "empty-planned",
                   "retired_switch_journals": [retired("444444444444", 'e', &[], true)]}),
        )]);
        assert!(
            report_with_prior_custody(
                &json!({"agents": []}),
                &BTreeMap::new(),
                &dry_display,
                None,
                Some(&current),
            )
            .get("unjudged_lane_custody")
            .is_none(),
            "a dry display seeded an unjudged entry"
        );
        let removed = removed_lane_custody(&rows, &entries, &current);
        let gone: BTreeMap<&str, &Value> = removed
            .iter()
            .filter_map(|entry| Some((entry["name"].as_str()?, entry)))
            .collect();
        assert_eq!(
            gone.keys().copied().collect::<Vec<_>>(),
            vec!["gone-lane", "shadow-gone"],
            "{removed:?}"
        );
        assert_eq!(
            gone["gone-lane"]["retired_switch_journals"],
            json!([gone_real])
        );
        assert_eq!(
            gone["shadow-gone"]["retired_switch_journals"],
            json!([shadow_real]),
            "the dry entry shadowed the real one: {removed:?}"
        );

        // A replay keeps recorded outcomes and real mutations,
        // warnings included, while entries standing only on a
        // plan drop out whole.
        let mut replayed = json!({
            "coordinator": {"name": "lead", "action": "refused",
                "orphan_custody_unrestored": ["new-1"],
                "retired_switch_journals": [real.clone(), plan_one],
                "warnings": ["an unrelated warning",
                    "superseded switch journal retirement: a real run would retire a copy"]},
            "agents": [{"name": "empty-planned", "action": "refused",
                "orphan_custody_display_unbound": true,
                "retired_switch_journals": [retired("444444444444", 'e', &[], true)]}],
            "removed_lane_custody": [
                {"name": "dry-gone",
                 "retired_switch_journals": [retired("888888888888", '2', &[], true)]},
                {"name": "gone-lane", "retired_switch_journals": [gone_real]}],
            "unjudged_lane_custody": [
                {"name": "gated-planned",
                 "retired_switch_journals": [retired("666666666666", '0', &[], true)]}],
        });
        scrub_planned_retirements_in_report(&mut replayed);
        assert_eq!(
            replayed["coordinator"]["retired_switch_journals"],
            json!([real])
        );
        assert!(
            replayed["coordinator"]["warnings"]
                .to_string()
                .contains("an unrelated warning")
                && !replayed.to_string().contains("would retire"),
            "{replayed}"
        );
        assert!(
            replayed["agents"][0]
                .get("retired_switch_journals")
                .is_none()
                && replayed["agents"][0]
                    .get("orphan_custody_display_unbound")
                    .is_none()
                && replayed["agents"][0]["action"] == "refused",
            "{replayed}"
        );
        assert_eq!(
            replayed["removed_lane_custody"].as_array().unwrap().len(),
            1,
            "{replayed}"
        );
        assert!(
            replayed.get("unjudged_lane_custody").is_none(),
            "{replayed}"
        );

        // The binding split itself: a retirement alone takes no
        // marker and no flag however unbound its caller calls the
        // union, a name-only reading over it manufactures neither,
        // and a plan beside it stays bound even where the prior
        // row claimed another generation.
        let only = saved_custody_from_row(&json!({"retired_switch_journals": [conflict]}));
        assert!(!custody_display_needs_binding(&only) && custody_anything_stands(&only));
        let mut row = json!({"name": "lane", "action": "skipped",
                             "orphan_custody_generation": token_marker("stale"),
                             "orphan_custody_display_unbound": true});
        stamp_display_generation(&mut row, &only, Some("lane-token"), true);
        assert!(
            row.get("orphan_custody_generation").is_none()
                && row.get("orphan_custody_display_unbound").is_none(),
            "{row}"
        );
        let source = json!({"name": "lane",
                            "orphan_custody_generation": token_marker("stale"),
                            "orphan_custody_display_unbound": true});
        let mut row = json!({"name": "lane", "action": "excluded"});
        keep_custody_marker(&mut row, Some(&source), &only, &only);
        assert!(
            row.get("orphan_custody_generation").is_none()
                && row.get("orphan_custody_display_unbound").is_none(),
            "{row}"
        );
        assert!(!plan_shape_unbound(
            &json!({"action": "skip", "token": "lane-token"}),
            Some("lane-token"),
            false,
            CustodyJudgement::NotJudged,
            &only,
            true,
            Some(&source),
        ));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unjudged_custody_stands_until_the_lane_is_rowed() {
        // #3437 review, the pure shapes: a current lane nobody has
        // rowed keeps its display custody beside whatever strict
        // row stands, a rowed lane answers for itself, a gone lane
        // stays with the removed entries, and an early error before
        // the names are known keeps everyone.
        let display: BTreeMap<String, Value> = [
            (
                "lane-b".to_owned(),
                json!({"name": "lane-b", "orphan_custody_unrestored": ["old-2"],
                       "orphan_custody_consumable": ["old-2"],
                       "orphan_custody_display_unbound": true,
                       "orphan_custody_generation": token_marker("lane-token")}),
            ),
            (
                "lead".to_owned(),
                json!({"name": "lead", "orphan_custody_unrestored": ["old-1"]}),
            ),
            (
                "gone".to_owned(),
                json!({"name": "gone", "orphan_custody_unrestored": ["old-9"]}),
            ),
        ]
        .into_iter()
        .collect();
        let current = vec!["lead".to_owned(), "lane-b".to_owned()];
        let names = |document: &Value| {
            document["unjudged_lane_custody"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        // No strict rows at all — the forced and second-epoch shape.
        let seeded = report_with_prior_custody(
            &json!({"agents": []}),
            &BTreeMap::new(),
            &display,
            Some("lead"),
            Some(&current),
        );
        assert_eq!(names(&seeded), vec!["lane-b", "lead"], "{seeded}");
        let entry = &seeded["unjudged_lane_custody"][0];
        assert_eq!(entry["orphan_custody_unrestored"], json!(["old-2"]));
        assert_eq!(
            entry["orphan_custody_generation"],
            json!(token_marker("lane-token")),
            "the marker didn't ride: {seeded}"
        );
        assert_eq!(
            entry["orphan_custody_display_unbound"], true,
            "a gated attempt handed the lane back a claim its row never made: {seeded}"
        );
        assert!(
            entry.get("orphan_custody_consumable").is_none() && entry.get("action").is_none(),
            "a seeded entry looked judged or spendable: {seeded}"
        );
        assert_eq!(
            seeded["agents"],
            json!([]),
            "a synthetic row fed the summaries: {seeded}"
        );
        // A strict row is evidence rather than a judgement, so the
        // entry stands beside it; this run's own row replaces both.
        let prior: BTreeMap<String, Value> = [(
            "lane-b".to_owned(),
            json!({"name": "lane-b", "action": "revived",
                   "orphan_custody_unrestored": ["old-2"]}),
        )]
        .into_iter()
        .collect();
        let seeded = report_with_prior_custody(
            &json!({"agents": []}),
            &prior,
            &display,
            Some("lead"),
            Some(&current),
        );
        assert_eq!(names(&seeded), vec!["lane-b", "lead"], "{seeded}");
        assert_eq!(seeded["agents"][0]["action"], "revived", "{seeded}");
        let seeded = report_with_prior_custody(
            &json!({"coordinator": {"name": "lead", "action": "skipped"},
                    "agents": [{"name": "lane-b", "action": "refused",
                                "orphan_custody_retracted": ["old-2"]}]}),
            &prior,
            &display,
            Some("lead"),
            Some(&current),
        );
        assert!(
            seeded.get("unjudged_lane_custody").is_none(),
            "a rowed lane kept its seeded entry: {seeded}"
        );
        let early =
            report_with_prior_custody(&json!({}), &BTreeMap::new(), &display, Some("lead"), None);
        assert_eq!(names(&early), vec!["gone", "lane-b", "lead"], "{early}");
    }

    #[test]
    fn a_shared_explicit_directory_lends_no_strict_report() {
        // #3437 review: the strict readers counted an explicit
        // report_dir outright while the display reader demanded the
        // proof, so a directory two registries share could resume
        // one team's lanes from the other's rows. Foreign,
        // anonymous and misfiled reports are all missing here, and
        // the registry's own report in that same directory reads.
        let base = std::env::temp_dir().join(format!(
            "agentctl-explicit-foreign-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        let other = base.join("other");
        let reports = base.join("reports");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&reports).unwrap();
        let config = RestoreConfig {
            report_dir: Some(reports.clone()),
            ..RestoreConfig::empty()
        };
        let epoch = RestoreEpoch {
            boot_id: "boot-a".to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let document = |extra: Value| {
            let mut document = json!({
                "boot_id": "boot-a", "epoch": epoch.as_json(), "complete": false,
                "agents": [{"name": "lane", "action": "revived",
                            "orphan_custody_unrestored": ["old-6"],
                            "orphan_custody_consumable": ["old-6"]}],
            });
            document
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            document
        };
        for planted in [
            document(json!({"registry_id": team_key(&other)})),
            document(json!({})),
            // This boot's file and epoch, naming another boot itself.
            document(json!({"registry_id": team_key(&registry), "boot_id": "boot-b"})),
        ] {
            fs::write(reports.join("boot-a.json"), planted.to_string()).unwrap();
            assert!(
                read_boot_report(&registry, &config, "boot-a").is_none(),
                "an unproved report resumed lanes: {planted}"
            );
            assert_eq!(
                boot_report_state_in(&registry, &config, &epoch, None, None),
                BootReportState::Missing,
                "{planted}"
            );
            let (entries, rows) = prior_display_custody_in(&registry, &config, "boot-a", None);
            assert!(entries.is_empty() && rows.is_empty(), "{planted}");
        }
        fs::write(
            reports.join("boot-a.json"),
            document(json!({"registry_id": team_key(&registry)})).to_string(),
        )
        .unwrap();
        let (_, report) = read_boot_report(&registry, &config, "boot-a").unwrap();
        assert_eq!(report["agents"][0]["name"], "lane");
        assert!(matches!(
            boot_report_state_in(&registry, &config, &epoch, None, None),
            BootReportState::Incomplete(_)
        ));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_recorded_identity_decides_before_the_location() {
        // #3437 review: the filter required `report_dir.is_none()`
        // before a report inside the registry could count, so an
        // explicit directory under the registry never got the terms
        // the documentation promises, while a report stamped for
        // another team counted from a legacy location just for
        // standing there. Identity decides first now, inside
        // second, and names only after that — the shared name proof
        // itself stays with its own tests below.
        let base = std::env::temp_dir().join(format!(
            "agentctl-identity-location-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = base.join("registry");
        let other = base.join("other");
        let inside = registry.join("explicit-reports");
        let outside = base.join("reports");
        let legacy = registry.join("restore-reports");
        for directory in [&registry, &other, &inside, &outside, &legacy] {
            fs::create_dir_all(directory).unwrap();
        }
        // A boot nobody else's shared directory can hold, since
        // `read_boot_report` reads the host's real one.
        let boot = format!("boot-{}", std::process::id());
        let file = format!("{boot}.json");
        let epoch = RestoreEpoch {
            boot_id: boot.clone(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        // A pre-identity partial with no rows yet: nothing names a
        // lane, so no name proof could ever attribute it.
        let partial = json!({
            "boot_id": boot, "epoch": epoch.as_json(), "complete": false,
            "in_progress": true, "agents": [],
        });
        let rowed = |extra: Value| {
            let mut document = json!({
                "boot_id": boot, "epoch": epoch.as_json(), "complete": false,
                "agents": [{"name": "lane", "action": "revived",
                            "orphan_custody_unrestored": ["old-6"],
                            "orphan_custody_consumable": ["old-6"]}],
            });
            document
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            document
        };
        let explicit = |directory: &Path| RestoreConfig {
            report_dir: Some(directory.to_path_buf()),
            ..RestoreConfig::empty()
        };
        let missing = |config: &RestoreConfig, what: &str| {
            assert!(
                read_boot_report(&registry, config, &boot).is_none(),
                "{what} resumed lanes"
            );
            assert_eq!(
                boot_report_state_in(&registry, config, &epoch, None, None),
                BootReportState::Missing,
                "{what}"
            );
            let (entries, rows) = prior_display_custody_in(&registry, config, &boot, None);
            assert!(entries.is_empty() && rows.is_empty(), "{what}: {rows:?}");
        };

        // Explicit and inside, the partial counts on every reader.
        fs::write(inside.join(&file), partial.to_string()).unwrap();
        let config = explicit(&inside);
        let (path, _) = read_boot_report(&registry, &config, &boot)
            .expect("an explicit directory inside the registry isn't its own");
        assert_eq!(path, inside.join(&file));
        assert!(matches!(
            boot_report_state_in(&registry, &config, &epoch, None, None),
            BootReportState::Incomplete(_)
        ));
        // The same partial outside still counts for nobody, and a
        // symlink inside the registry doesn't make it inside.
        fs::write(outside.join(&file), partial.to_string()).unwrap();
        missing(&explicit(&outside), "an unproved explicit-outside partial");
        let linked = registry.join("linked-reports");
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        missing(&explicit(&linked), "a shared directory behind a symlink");

        // A recorded identity outranks every location, by id and by
        // path alike: another team's report doesn't count from the
        // explicit-inside directory or from a legacy one.
        for planted in [
            rowed(json!({"registry_id": team_key(&other)})),
            rowed(json!({"registry_path": other.display().to_string()})),
            // The id answers before the path, as it always has.
            rowed(json!({"registry_id": team_key(&other),
                         "registry_path": registry.display().to_string()})),
        ] {
            fs::write(inside.join(&file), planted.to_string()).unwrap();
            missing(&config, "a foreign report in an explicit-inside directory");
            fs::write(legacy.join(&file), planted.to_string()).unwrap();
            missing(
                &RestoreConfig::empty(),
                "a foreign report in a legacy location",
            );
            fs::remove_file(legacy.join(&file)).unwrap();
        }
        // And this registry's own path alone proves a report
        // outside it, rows and display custody included.
        fs::write(
            outside.join(&file),
            rowed(json!({"registry_path": registry.display().to_string()})).to_string(),
        )
        .unwrap();
        let config = explicit(&outside);
        let (_, report) = read_boot_report(&registry, &config, &boot).unwrap();
        assert_eq!(report["agents"][0]["name"], "lane");
        let (_, rows) = prior_display_custody_in(&registry, &config, &boot, None);
        assert_eq!(rows["lane"]["orphan_custody_unrestored"], json!(["old-6"]));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn without_hanging_judges_the_pipe_rather_than_the_clock() {
        // #3437 review: a wall-clock budget around a whole fixture
        // reds a hot machine for the wrong reason, so the helper
        // probes its pipes instead. Slow work that reaches a checked
        // read late answers normally, however long it took to get
        // there; a plain read of the same pipe is the regression,
        // and it fails by name once closing the writers lets its
        // thread end.
        let base = std::env::temp_dir().join(format!(
            "agentctl-without-hanging-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let pipe = base.join("config.json");
        pipe_at(&pipe);
        let checked = pipe.clone();
        let error = without_hanging_within(
            "a slow checked read",
            std::slice::from_ref(&pipe),
            Duration::from_millis(20),
            Duration::from_secs(30),
            Duration::from_secs(120),
            move || {
                std::thread::sleep(Duration::from_millis(300));
                read_config_text(&checked).unwrap_err().to_string()
            },
        );
        assert!(error.contains("not a regular file"), "{error}");
        // Work that names no pipes still gets its generous backstop
        // rather than a budget, and a unit fragment on a pipe
        // refuses through the same checked reader.
        assert_eq!(
            without_hanging_within(
                "slow work with no pipes",
                &[],
                Duration::from_millis(20),
                Duration::from_secs(30),
                Duration::from_secs(120),
                || {
                    std::thread::sleep(Duration::from_millis(300));
                    7
                },
            ),
            7
        );
        let state: BTreeMap<String, String> = [
            ("LoadState".to_owned(), "loaded".to_owned()),
            ("FragmentPath".to_owned(), pipe.display().to_string()),
        ]
        .into_iter()
        .collect();
        let fragment = without_hanging(
            "a piped unit fragment",
            std::slice::from_ref(&pipe),
            move || {
                fragment_text("turnover.service", &state)
                    .unwrap()
                    .unwrap_err()
            },
        );
        assert!(fragment.contains("not a regular file"), "{fragment}");
        let plain = pipe.clone();
        let verdict = std::panic::catch_unwind(move || {
            without_hanging_within(
                "a plain pipe read",
                std::slice::from_ref(&plain),
                Duration::from_millis(20),
                Duration::from_millis(300),
                Duration::from_secs(120),
                {
                    let plain = plain.clone();
                    move || fs::read(&plain).map(|bytes| bytes.len())
                },
            )
        });
        let verdict = verdict.expect_err("a plain pipe read passed as slow work");
        let message = verdict
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| verdict.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_default();
        assert!(
            message.contains("a plain pipe read must not hang on a pipe"),
            "{message}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn without_hanging_asks_whether_the_reader_still_stands() {
        // #3437 review: attaching a writer used to be the verdict,
        // because nothing asked again. A checked reader opens the
        // FIFO before it judges the metadata, so a probe landing in
        // that window attached to a reader about to refuse, and a
        // fixture then running another minute failed for hanging.
        // The first verdict also disarmed every probe, so work that
        // walked on into a second pipe spent the whole backstop.
        let base = std::env::temp_dir().join(format!(
            "agentctl-hanging-reader-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let first = base.join("first.json");
        let second = base.join("second.json");
        pipe_at(&first);
        pipe_at(&second);

        // The checked reader's window, with the probe provably in
        // it and no clock deciding anything (#3437 review). This
        // leg used to poll its own FIFO for a writer and then sleep
        // past a two-second grace, which still gave the reader
        // thread two seconds to notice the writer: a hot machine
        // could spend that on scheduling and read a reader about to
        // refuse as a hang. The probe's events replace both halves.
        // It pauses once a writer stands, the reader drops its end
        // and releases it, and the work waits for the detachment
        // before it returns — returning on the drop would pass even
        // where the helper never asked again, since a finished
        // thread meets no verdict. The grace is a millisecond, which
        // is the point: the helper asks whether the reader stands
        // before it asks how long it has stood, so no interval is
        // short enough to convict a reader that's already gone.
        // Production keeps its minute.
        let checked = first.clone();
        let events = std::sync::Arc::new(PipeProbeEvents::default());
        let probe = std::sync::Arc::clone(&events);
        let answer = without_hanging_observed(
            "slow work after a checked refusal",
            std::slice::from_ref(&first),
            Duration::from_millis(20),
            Duration::from_millis(1),
            Duration::from_secs(120),
            Some(events),
            move || {
                let reader = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&checked)
                    .unwrap();
                probe.wait_attached();
                drop(reader);
                probe.release();
                probe.wait_detached();
                7
            },
        );
        assert_eq!(answer, 7, "a refused pipe failed the slow fixture");

        // Two plain reads in a row, and the same pipe read plainly
        // twice. Each hang gets its own writer and its own clock, so
        // the thread ends on the releases and the verdict is the
        // pipe one — meeting the backstop instead would say the work
        // didn't end once released.
        let verdict = |what: &'static str, pipes: Vec<PathBuf>, reads: Vec<PathBuf>| {
            let outcome = std::panic::catch_unwind(move || {
                without_hanging_within(
                    what,
                    &pipes,
                    Duration::from_millis(20),
                    Duration::from_millis(300),
                    Duration::from_secs(60),
                    move || {
                        reads
                            .iter()
                            .map(|pipe| fs::read(pipe).map(|bytes| bytes.len()))
                            .collect::<Vec<_>>()
                    },
                )
            });
            let outcome = outcome.expect_err("plain pipe reads passed as slow work");
            outcome
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| outcome.downcast_ref::<&str>().map(|text| text.to_string()))
                .unwrap_or_default()
        };
        for (what, pipes, reads) in [
            (
                "two plain pipes in a row",
                vec![first.clone(), second.clone()],
                vec![first.clone(), second.clone()],
            ),
            (
                "the same plain pipe twice",
                vec![first.clone()],
                vec![first.clone(), first.clone()],
            ),
        ] {
            let message = verdict(what, pipes, reads);
            assert!(
                message.contains("must not hang on a pipe")
                    && message.contains("the work only ended when the writers closed"),
                "{what} didn't end on the releases: {message}"
            );
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_piped_coordinator_record_doesnt_hang_the_record_readers() {
        // #3437 review: `registered_names` hides most pipes behind
        // its file filter, but the configured coordinator reaches
        // `record_is_headless` without it, so a piped record hung
        // a restore with Herdr down. Damage keeps each caller's
        // terms — the headless question answers no, the lifecycle
        // stays undecidable — and neither waits.
        let base = std::env::temp_dir().join(format!(
            "agentctl-record-pipe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let directory = base.join("agents/lead");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("agent.json");
        pipe_at(&path);
        let registry = base.clone();
        let (headless, lifecycle) = without_hanging(
            "coordinator record reads",
            std::slice::from_ref(&path),
            move || {
                (
                    record_is_headless(&registry, "lead"),
                    derived_lifecycle(&registry, "lead").unwrap_err(),
                )
            },
        );
        assert!(!headless);
        assert!(lifecycle.contains("not a regular file"), "{lifecycle}");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(directory.join("gone"), &path).unwrap();
        assert!(!record_is_headless(&base, "lead"));
        assert!(derived_lifecycle(&base, "lead").is_err());
        fs::remove_file(&path).unwrap();
        fs::write(
            &path,
            json!({"adapter": crate::headless::ADAPTER, "lifecycle": "running"}).to_string(),
        )
        .unwrap();
        assert!(record_is_headless(&base, "lead"));
        assert_eq!(derived_lifecycle(&base, "lead").unwrap(), "running");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_report_syncs_the_parent_of_every_directory_it_created() {
        // #3437 review: syncing the report directory doesn't make a
        // directory the write just created durable, because its
        // entry lives in its parent — and the default path stands
        // two new levels below the registry on a first restore.
        // Consumption spends a carry on the strength of this write,
        // so a parent sync that won't land has to fail it. Created
        // levels alone weren't the bound either: a kill after a
        // progress write created the levels but before its syncs
        // left the final write treating them as pre-existing, so the
        // second write below is the leg that matters most.
        let base = std::env::temp_dir().join(format!(
            "agentctl-report-parents-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let synced = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&synced);
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |path| {
                recorded.lock().unwrap().push(path.to_path_buf());
                Ok(())
            }));
        });
        let path = base.join("restore/reports/boot.json");
        let levels = [
            base.join("restore/reports"),
            base.join("restore"),
            base.clone(),
        ];
        // The creating write, then a write that creates nothing at
        // all: the chain has to be the same, because nothing about
        // the second write can tell who made the levels or whether
        // their syncs ever landed.
        for attempt in ["creating", "pre-existing"] {
            synced.lock().unwrap().clear();
            write_report(&path, &json!({"complete": true})).unwrap();
            let seen = synced.lock().unwrap().clone();
            for level in &levels {
                assert!(
                    seen.contains(level),
                    "the {attempt} write didn't sync {}: {seen:?}",
                    level.display()
                );
            }
        }
        assert_eq!(read_report(&path).unwrap()["complete"], true);

        // An explicit directory deeper than any default layout adds
        // the parents of the levels this write created, past the two
        // ancestors every write covers.
        synced.lock().unwrap().clear();
        write_report(
            &base.join("a/b/c/reports/boot.json"),
            &json!({"complete": true}),
        )
        .unwrap();
        let seen = synced.lock().unwrap().clone();
        for level in [
            base.join("a/b/c/reports"),
            base.join("a/b/c"),
            base.join("a/b"),
            base.join("a"),
            base.clone(),
        ] {
            assert!(
                seen.contains(&level),
                "a deeper explicit directory didn't sync {}: {seen:?}",
                level.display()
            );
        }
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| *hook.borrow_mut() = None);

        // The chain itself, for the paths a test can't write without
        // moving the whole process: a relative directory's empty
        // parent is `.`, a bare `.` stands alone rather than
        // repeating, and the root never joins.
        assert_eq!(
            report_directory_chain(Path::new("reports"), &[]),
            vec![PathBuf::from("reports"), PathBuf::from(".")]
        );
        assert_eq!(
            report_directory_chain(
                Path::new("a/b"),
                &[PathBuf::from("a/b"), PathBuf::from("a")]
            ),
            vec![PathBuf::from("a/b"), PathBuf::from("a"), PathBuf::from(".")]
        );
        assert_eq!(
            report_directory_chain(Path::new("."), &[]),
            vec![PathBuf::from(".")]
        );
        assert_eq!(
            report_directory_chain(Path::new("/reports"), &[PathBuf::from("/reports")]),
            vec![PathBuf::from("/reports")]
        );
        assert_eq!(
            report_directory_chain(Path::new("/a/b/c/d"), &[]),
            vec![
                PathBuf::from("/a/b/c/d"),
                PathBuf::from("/a/b/c"),
                PathBuf::from("/a/b")
            ]
        );

        // The pre-existing ancestor itself refuses: the write fails
        // rather than letting consumption trust a report whose
        // directory a power loss could still lose.
        let refused = base.clone();
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |path| {
                if path == refused {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected parent sync failure",
                    ))
                } else {
                    Ok(())
                }
            }));
        });
        let outcome = write_report(
            &base.join("fresh/reports/boot.json"),
            &json!({"complete": true}),
        );
        crate::agent::DIRECTORY_SYNC_HOOK.with(|hook| *hook.borrow_mut() = None);
        let error = outcome.unwrap_err().to_string();
        assert!(
            error.contains("cannot sync") && error.contains("injected parent sync failure"),
            "{error}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn eden_rows_salvage_complete_objects_from_truncated_output() {
        // #2758: the verb writes each row as its slot finishes; a
        // verb killed mid-run leaves a truncated document whose
        // complete rows must still be recovered.
        let truncated = "{\n  \"dry_run\": false,\n  \"eden_daemons\": [\n\
            {\"slot\": \"a\", \"status\": \"restarted\"},\n\
            {\"slot\": \"b\", \"status\": \"refused\", \"reason\": \"x } y\"},\n\
            {\"slot\": \"c\", \"status\": \"restar";
        let (rows, complete) = parse_eden_rows(truncated);
        assert!(!complete);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0]["slot"], "a");
        assert_eq!(rows[1]["reason"], "x } y");

        let intact =
            "{\"eden_daemons\": [{\"slot\": \"a\", \"status\": \"restarted\"}], \"refused\": 0}";
        let (rows, complete) = parse_eden_rows(intact);
        assert!(complete);
        assert_eq!(rows.len(), 1);
        assert!(parse_eden_rows("no rows here").0.is_empty());

        // Salvage stops at the array's closing bracket: the
        // complete slot-shaped object after it is not a row, so
        // scanning past the bracket would report two rows here.
        let after_close = "{\n  \"eden_daemons\": [\n\
            {\"slot\": \"a\", \"status\": \"restarted\"}\n\
            ], \"x\": {\"slot\": \"z\", \"status\": \"restarted\"}, \"y\": {\"slot\": \"w\", \"status\": \"restar";
        let (rows, complete) = parse_eden_rows(after_close);
        assert!(!complete);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["slot"], "a");
    }

    #[test]
    fn timeout_outcome_keeps_partial_stdout_only_when_asked() {
        // #2758: the keep/drop decision is pure — no process, no
        // wall clock — so it cannot lose a scheduling race.
        let drained = Some((b"partial-row".to_vec(), false));
        let kept = timeout_outcome("prog", Duration::from_secs(5), drained.clone(), true);
        assert_eq!(kept.status, None);
        assert_eq!(kept.stdout, "partial-row");
        assert!(kept.stderr.contains("did not finish"), "{kept:?}");

        let dropped = timeout_outcome("prog", Duration::from_secs(5), drained, false);
        assert_eq!(dropped.status, None);
        assert!(dropped.stdout.is_empty(), "{dropped:?}");

        let none = timeout_outcome("prog", Duration::from_secs(5), None, true);
        assert!(none.stdout.is_empty(), "{none:?}");
    }

    #[test]
    fn run_captured_timeout_keeps_partial_stdout_end_to_end() {
        // One end-to-end case (#2758), driven through SystemHost so
        // swapped keep/drop flags in run vs run_partial go red: a
        // generous timeout and `exec sleep`, so the kill hits the
        // process holding the pipe and printf wins no sub-second race.
        let argv: Vec<String> = ["sh", "-c", "printf 'partial-row'; exec sleep 600"]
            .iter()
            .map(|part| part.to_string())
            .collect();
        let host = SystemHost;
        let kept = host.run_partial(&argv, None, Duration::from_secs(5));
        assert_eq!(kept.status, None);
        assert_eq!(kept.stdout, "partial-row");

        let dropped = host.run(&argv, None, Duration::from_secs(5));
        assert_eq!(dropped.status, None);
        assert!(dropped.stdout.is_empty(), "{dropped:?}");
    }

    #[test]
    fn pass_progress_heartbeats_from_daemon_start_before_the_first_pass() {
        // #1914: the file exists in `starting` phase from daemon start, and its
        // heartbeat advances while startup or a lock wait blocks the first pass.
        let directory = std::env::temp_dir().join(format!(
            "agentctl-pass-progress-start-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join(PASS_PROGRESS_FILE);
        let progress = PassProgress::new(Some(path.clone()));
        let read = || -> Value { serde_json::from_slice(&fs::read(&path).unwrap()).unwrap() };
        let first = read();
        assert_eq!(first["schema"], PASS_PROGRESS_SCHEMA);
        assert_eq!(first["phase"], "starting");
        assert!(first["daemon_started_at"].as_f64().unwrap_or(0.0) > 0.0);
        assert_eq!(first["pass_started_at"], first["daemon_started_at"]);
        assert_eq!(first["heartbeat_at"], first["daemon_started_at"]);
        let began_at = first["heartbeat_at"].as_f64().unwrap();
        // Condition-based wait: the heartbeat thread must advance the stamp
        // before any pass begins.
        let mut advanced = false;
        for _ in 0..40 {
            if read()["heartbeat_at"].as_f64().unwrap_or(0.0) > began_at {
                advanced = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(advanced, "heartbeat_at never advanced: {}", read());
        assert_eq!(read()["phase"], "starting");
        let pass_at = unix_now();
        progress.begin(pass_at);
        let in_pass = read();
        assert_eq!(in_pass["phase"], "pass");
        assert_eq!(in_pass["pass_started_at"], pass_at);
        assert_eq!(in_pass["daemon_started_at"], first["daemon_started_at"]);
        drop(progress);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn duplicate_notices_are_deduped_across_passes_and_pruned() {
        // #2807: one notice per duplicate the first
        // time it is seen; none while it persists, a watch restart
        // included (the map is the persisted `alerted`); the key goes only
        // when a successful global pane listing no longer shows its pane.
        let row = |pane: &str| {
            json!({"check": "hygiene", "subject": "duplicate lane", "ok": true,
                   "duplicate": {"agent": "lane", "workspace_id": "w2",
                                 "tab_id": "w2:t9", "pane_id": pane}})
        };
        let pane = |id: &str| crate::client::Pane {
            pane_id: id.to_owned(),
            tab_id: "w2:t9".to_owned(),
            workspace_id: "w2".to_owned(),
        };
        let mut alerted: BTreeMap<String, f64> =
            BTreeMap::from([("hygiene:census".to_owned(), 1.0)]);
        let first = duplicate_notices(&[row("w2:p9")], &alerted);
        assert_eq!(first.len(), 1);
        assert!(first[0].1.contains("duplicate of lane"), "{first:?}");
        // A failed send records nothing, so the next pass offers it again.
        assert_eq!(duplicate_notices(&[row("w2:p9")], &alerted).len(), 1);
        alerted.insert(first[0].0.clone(), 2.0);
        // Persisting: later passes, and a restart that reloads the map.
        let reloaded: BTreeMap<String, f64> =
            serde_json::from_value(serde_json::to_value(&alerted).unwrap()).unwrap();
        assert!(duplicate_notices(&[row("w2:p9")], &alerted).is_empty());
        assert!(duplicate_notices(&[row("w2:p9")], &reloaded).is_empty());
        // Still listed: kept. Gone from a successful listing: pruned, and
        // only duplicate keys are ever touched.
        prune_duplicate_notices(&mut alerted, &[pane("w2:p9")]);
        assert!(alerted.contains_key(&first[0].0));
        prune_duplicate_notices(&mut alerted, &[]);
        assert!(!alerted.contains_key(&first[0].0));
        assert!(alerted.contains_key("hygiene:census"));
        // A new duplicate (a new pane id) is noticed again.
        assert_eq!(duplicate_notices(&[row("w2:p10")], &alerted).len(), 1);
    }

    #[test]
    fn zero_waits_return_after_the_first_sample_despite_a_backward_clock() {
        // #2893: both readiness gates read wall time, so a backward
        // step during the one sample used to read as time still to wait
        // and sleep and sample again — here, for the whole stepped
        // hundred seconds. A zero wait returns on the first sample
        // instead, and never reports a negative wait.
        struct BackwardHost {
            now: std::cell::Cell<f64>,
            stepped: std::cell::Cell<bool>,
            sleeps: std::cell::Cell<usize>,
        }
        impl Host for BackwardHost {
            fn boot_id(&self) -> Result<String> {
                Ok("boot".to_owned())
            }
            fn boot_time(&self) -> Option<u64> {
                Some(0)
            }
            fn now(&self) -> f64 {
                let now = self.now.get();
                if !self.stepped.replace(true) {
                    self.now.set(900.0);
                }
                now
            }
            fn sleep(&self, duration: Duration) {
                self.sleeps.set(self.sleeps.get() + 1);
                self.now.set(self.now.get() + duration.as_secs_f64());
            }
            fn run(&self, _argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
                CommandOutcome::default()
            }
        }
        let fixture = crate::subagents::tests::Fixture::new();
        fixture
            .client
            .fail_panes
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let panes_before = fixture
            .client
            .panes_calls
            .load(std::sync::atomic::Ordering::Relaxed);
        let backward = || BackwardHost {
            now: std::cell::Cell::new(1000.0),
            stepped: std::cell::Cell::new(false),
            sleeps: std::cell::Cell::new(0),
        };
        let host = backward();
        let row = wait_for_herdr(&fixture.client, &host, Duration::ZERO);
        assert_eq!(row["ready"], false, "{row}");
        assert_eq!(row["waited_seconds"], 0.0, "{row}");
        assert_eq!(host.sleeps.get(), 0, "a zero wait never sleeps");
        assert_eq!(
            fixture
                .client
                .panes_calls
                .load(std::sync::atomic::Ordering::Relaxed)
                - panes_before,
            1,
            "a zero wait samples once"
        );
        // The certificate gate a dry run zeroes, missing and unusable
        // alike, despite a configured wait it must not spend.
        let mut config = RestoreConfig::empty();
        config.certificate_wait_seconds = Some(300);
        let unusable = fixture.root.join("unusable.pem");
        fs::write(&unusable, "no certificate here").unwrap();
        for (path, present) in [(fixture.root.join("missing.pem"), false), (unusable, true)] {
            config.certificate_file = Some(path);
            let host = backward();
            let (ok, row) = wait_for_certificate(&host, &config, true);
            assert!(!ok, "{row}");
            assert_eq!(row["present"], present, "{row}");
            assert_eq!(row["valid"], false, "{row}");
            assert_eq!(row["waited_seconds"], 0.0, "{row}");
            assert_eq!(host.sleeps.get(), 0, "a dry run never sleeps: {row}");
        }
        // And its valid row clamps the same backward step to zero.
        let valid = fixture.root.join("valid.pem");
        fs::write(
            &valid,
            crate::credentials::fixtures::GENERALIZED_TIME_CERTIFICATE,
        )
        .unwrap();
        config.certificate_file = Some(valid);
        let host = backward();
        let (ok, row) = wait_for_certificate(&host, &config, true);
        assert!(ok, "{row}");
        assert_eq!(row["waited_seconds"], 0.0, "{row}");
        assert_eq!(host.sleeps.get(), 0);
    }

    /// Counting fake for the census tests (#1971): every Herdr-shaped
    /// call the census makes is recorded, so a test can prove which
    /// panes paid for the expensive idle-shell proof and screen read.
    struct CensusFake {
        panes: Vec<crate::client::Pane>,
        pane_info_calls: std::sync::Mutex<Vec<String>>,
        idle_calls: std::sync::Mutex<Vec<String>>,
        read_calls: std::sync::Mutex<Vec<String>>,
    }

    impl CensusFake {
        fn new(panes: Vec<crate::client::Pane>) -> Self {
            Self {
                panes,
                pane_info_calls: std::sync::Mutex::new(Vec::new()),
                idle_calls: std::sync::Mutex::new(Vec::new()),
                read_calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::agent::AgentApi for CensusFake {
        fn panes(&self) -> crate::error::Result<Vec<crate::client::Pane>> {
            Ok(self.panes.clone())
        }
        fn pane_info(&self, pane_id: &str) -> crate::error::Result<crate::client::AgentPaneInfo> {
            self.pane_info_calls
                .lock()
                .unwrap()
                .push(pane_id.to_owned());
            let pane = self
                .panes
                .iter()
                .find(|pane| pane.pane_id == pane_id)
                .unwrap();
            Ok(crate::client::AgentPaneInfo {
                pane_id: pane_id.to_owned(),
                workspace_id: pane.workspace_id.clone(),
                cwd: "/work/slot".to_owned(),
                agent: Some("muse".to_owned()),
                status: "idle".to_owned(),
                session_agent: None,
                session_value: None,
                scroll: None,
                terminal_id: None,
                tab_id: Some(pane.tab_id.clone()),
                reported_status: None,
            })
        }
        fn workspace_label(&self, _workspace: &str) -> crate::error::Result<String> {
            Ok("w".to_owned())
        }
        fn run(&self, _pane: &str, _text: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn wait_agent_status(
            &self,
            _pane: &str,
            _status: &str,
            _timeout_ms: u64,
        ) -> crate::error::Result<()> {
            Ok(())
        }
        fn read(
            &self,
            pane_id: &str,
            _source: &str,
            _lines: Option<usize>,
        ) -> crate::error::Result<String> {
            self.read_calls.lock().unwrap().push(pane_id.to_owned());
            Ok("$ ".to_owned())
        }
    }

    impl crate::subagents::ManagedApi for CensusFake {
        fn workspace_id_for_label(&self, _label: &str) -> crate::error::Result<Option<String>> {
            Ok(None)
        }
        fn create_workspace(
            &self,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<(String, String, String)> {
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn create_tab(
            &self,
            _workspace: &str,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<String> {
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn create_tab_with_pane(
            &self,
            _workspace: &str,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<(String, String)> {
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn close_pane(&self, _pane: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn rename_tab(&self, _tab: &str, _label: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn start_agent(
            &self,
            _name: &str,
            _harness: &str,
            _pane: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> crate::error::Result<()> {
            Ok(())
        }
        fn agent_pane(&self, _name: &str) -> crate::error::Result<String> {
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn report_agent_session(
            &self,
            _name: &str,
            _pane: &str,
            _kind: &str,
            _session: &str,
        ) -> crate::error::Result<()> {
            Ok(())
        }
        fn send_keys(&self, _pane: &str, _key: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn close_tab(&self, _tab: &str) -> crate::error::Result<()> {
            Ok(())
        }
        fn pane_is_idle_shell(&self, pane: &str) -> crate::error::Result<bool> {
            self.idle_calls.lock().unwrap().push(pane.to_owned());
            Ok(true)
        }
    }

    #[test]
    fn census_probes_only_unclaimed_panes_and_gets_each_pane_once() {
        // #1971: a claimed pane's verdict never uses the idle-shell
        // proof or its screen, so the census must not pay the
        // stable-identity observation (seconds on a dead or exec-ing
        // shell) for it; one `pane get` serves cwd and foreground.
        let pane = |id: &str, tab: &str| crate::client::Pane {
            pane_id: id.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: "w1".to_owned(),
        };
        let fake = CensusFake::new(vec![
            pane("w1:p1", "w1:t1"), // claimed by a record's pane
            pane("w1:p2", "w1:t2"), // in a record's viewer tab
            pane("w1:p3", "w1:t3"), // unclaimed: probed
            pane("w1:p4", "w1:t4"), // a running headless viewer
            pane("w1:p5", "w1:t5"), // a stopped headless viewer
        ]);
        let mut agents = vec![crate::tabs::AgentFacts {
            name: "agent-a".to_owned(),
            adapter: "herdr".to_owned(),
            backend: "herdr".to_owned(),
            pane_id: Some("w1:p1".to_owned()),
            viewer_tab_id: Some("w1:t2".to_owned()),
            lifecycle: "running".to_owned(),
            headless: false,
            viewer_is_tail: false,
            viewer_created_at: None,
            harness_anchor: false,
            cwd: "/work/slot".to_owned(),
            live_proven: false,
            workspace_id: Some("w1".to_owned()),
            terminal_id: None,
        }];
        for (name, tab, lifecycle) in [("head", "w1:t4", "running"), ("gone", "w1:t5", "stopped")] {
            let mut headless = agents[0].clone();
            headless.name = name.to_owned();
            headless.pane_id = None;
            headless.viewer_tab_id = Some(tab.to_owned());
            headless.lifecycle = lifecycle.to_owned();
            headless.headless = true;
            headless.workspace_id = None;
            agents.push(headless);
        }
        let (mut facts, truncated, unreadable) = census_pane_facts(
            &fake,
            &fake.panes.clone(),
            &BTreeMap::new(),
            &agents,
            &mut CensusBudget::new(CensusLimit::Budget(CENSUS_BUDGET)),
            0,
            Some("w1"),
        );
        assert!(!truncated);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(
            fake.pane_info_calls.lock().unwrap().len(),
            5,
            "one pane get per pane"
        );
        assert_eq!(
            *fake.idle_calls.lock().unwrap(),
            vec!["w1:p3".to_owned()],
            "idle proof only for the unclaimed pane"
        );
        assert_eq!(
            *fake.read_calls.lock().unwrap(),
            vec!["w1:p3".to_owned()],
            "screen read only for the unclaimed pane"
        );
        let unclaimed = facts.iter().find(|fact| fact.pane_id == "w1:p3").unwrap();
        assert!(unclaimed.idle_shell == Some(true) && !unclaimed.composer_text);
        for fact in facts.iter().filter(|fact| fact.pane_id != "w1:p3") {
            assert_eq!(fact.idle_shell, None, "unprobed, never closable here");
            assert_eq!(fact.foreground, "muse");
            assert_eq!(fact.cwd, "/work/slot");
        }
        // Viewers last (#2791): only the running headless viewer is
        // probed, and it pays no screen read.
        let order = viewer_probe_order(&facts, &agents, "w1");
        probe_viewers(
            &fake,
            &mut facts,
            order,
            &mut CensusBudget::new(CensusLimit::Budget(CENSUS_BUDGET)),
            0,
        );
        assert_eq!(
            *fake.idle_calls.lock().unwrap(),
            vec!["w1:p3".to_owned(), "w1:p4".to_owned()],
            "the stopped viewer and claimed panes are never probed"
        );
        assert_eq!(
            *fake.read_calls.lock().unwrap(),
            vec!["w1:p3".to_owned()],
            "a viewer probe reads no screen"
        );
        assert_eq!(
            facts
                .iter()
                .find(|fact| fact.pane_id == "w1:p4")
                .unwrap()
                .idle_shell,
            Some(true)
        );
    }

    /// Lets a child parked between fork and exec go on to exec (and exit) when dropped, so a
    /// failing assertion never leaves it holding a copy of the lock's description. It owns the
    /// write end of the child's go pipe.
    struct ReleaseParkedChild(std::os::fd::OwnedFd);

    impl Drop for ReleaseParkedChild {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd as _;
            // SAFETY: a plain write of one byte to a pipe this guard owns.
            unsafe {
                libc::write(self.0.as_raw_fd(), [1_u8].as_ptr().cast(), 1);
            }
        }
    }

    /// The pipe ends the spawning thread hands to the parked child, closed in this process once
    /// the spawn returns, however it returns, so a failed spawn ends the parent's read at once.
    struct ParkedChildEnds([libc::c_int; 2]);

    impl Drop for ParkedChildEnds {
        fn drop(&mut self) {
            // SAFETY: closing descriptors only this guard closes.
            unsafe {
                for descriptor in self.0 {
                    libc::close(descriptor);
                }
            }
        }
    }

    #[test]
    fn a_released_tab_hygiene_lock_is_free_at_once_while_a_forked_child_has_not_execd() {
        // #2594 tab-hygiene-clocks-reset-flake: tabs_apply never waits for its lock, and a
        // second pass right after the first found it busy while another thread's child sat
        // between fork and exec holding a copy of the first pass's lock description. The child
        // here parks in pre_exec on a pipe, so the window stays open with no clock.
        use std::os::unix::process::CommandExt as _;
        let directory = std::env::temp_dir().join(format!(
            "agentctl-tab-hygiene-fork-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = directory.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let held = take_tab_hygiene_lock(&registry)
            .unwrap()
            .expect("nothing else holds the tab-hygiene lock");
        let mut ready = [0 as libc::c_int; 2];
        let mut go = [0 as libc::c_int; 2];
        // SAFETY: pipe(2) fills two descriptors this test owns.
        unsafe {
            assert_eq!(libc::pipe(ready.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(go.as_mut_ptr()), 0);
        }
        let (ready_read, ready_write, go_read, go_write) = (ready[0], ready[1], go[0], go[1]);
        // SAFETY: each descriptor was just made by pipe(2) and is owned here alone.
        let (ready_read, release) = unsafe {
            use std::os::fd::FromRawFd as _;
            (
                std::os::fd::OwnedFd::from_raw_fd(ready_read),
                ReleaseParkedChild(std::os::fd::OwnedFd::from_raw_fd(go_write)),
            )
        };
        let spawner = std::thread::spawn(move || {
            let _child_ends = ParkedChildEnds([ready_write, go_read]);
            let mut command = Command::new("true");
            // SAFETY: the closure makes only async-signal-safe calls (write and read on pipes)
            // and allocates nothing.
            unsafe {
                command.pre_exec(move || {
                    libc::write(ready_write, [1_u8].as_ptr().cast(), 1);
                    let mut byte = [0_u8; 1];
                    libc::read(go_read, byte.as_mut_ptr().cast(), 1);
                    Ok(())
                });
            }
            command.status()
        });
        let mut byte = [0_u8; 1];
        // SAFETY: a plain read of one byte from a pipe this test owns; a failed spawn closes
        // the write end, so this returns 0 instead of blocking.
        let readied = unsafe {
            use std::os::fd::AsRawFd as _;
            libc::read(ready_read.as_raw_fd(), byte.as_mut_ptr().cast(), 1)
        };
        assert_eq!(readied, 1, "the child reached pre_exec");
        // The child now holds copies of every descriptor, the tab-hygiene lock's included.
        drop(held);
        let retaken = take_tab_hygiene_lock(&registry).unwrap();
        let freed = retaken.is_some();
        drop(retaken);
        drop(release);
        let status = spawner.join().unwrap().unwrap();
        assert!(status.success(), "{status}");
        fs::remove_dir_all(&directory).unwrap();
        assert!(
            freed,
            "the released tab-hygiene lock stayed held by a child between fork and exec"
        );
    }

    #[test]
    fn tabs_apply_persists_and_reloads_its_grace_state() {
        // #1971: a one-shot pass writes tab-hygiene.json and the next
        // pass reads the same clocks back, so a timer-driven pass
        // continues a grace a restore pass started.
        let directory = std::env::temp_dir().join(format!(
            "agentctl-tab-hygiene-state-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = directory.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let fake = CensusFake::new(Vec::new());
        let config = RestoreConfig::load(&registry).unwrap();
        let applied = tabs_apply(&fake, &registry, &config, &SystemHost, None).unwrap();
        assert_eq!(applied["applied"], true);
        let state = read_report(&registry.join(TAB_HYGIENE_STATE_FILE)).unwrap();
        assert_eq!(state["schema"], "agentctl-tab-hygiene/v1");
        // A clock stamped by hand survives a reload round-trip.
        let mut state = state;
        state["bare_shell_since"] = json!({"w1:p9": 42.0});
        write_report(&registry.join(TAB_HYGIENE_STATE_FILE), &state).unwrap();
        let (bare, _tabs, _closed) = load_tab_hygiene_state(&registry);
        assert_eq!(bare.get("w1:p9"), Some(&42.0));
        // A clock from another boot is dropped before the next pass
        // (#1971 cold review): Herdr restores the same pane ids after a
        // reboot, so a pre-boot clock must not close them at once.
        state["boot_id"] = json!("some-earlier-boot");
        write_report(&registry.join(TAB_HYGIENE_STATE_FILE), &state).unwrap();
        let applied = tabs_apply(&fake, &registry, &config, &SystemHost, None).unwrap();
        assert_eq!(applied["clocks_reset"], true);
        let state = read_report(&registry.join(TAB_HYGIENE_STATE_FILE)).unwrap();
        assert_eq!(state["bare_shell_since"], json!({}));
        assert!(state["boot_id"].is_string());
        // A pass that cannot take the flock is skipped, never queued.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(registry.join(".tab-hygiene.lock"))
            .unwrap();
        lock.lock_exclusive().unwrap();
        let applied = tabs_apply(&fake, &registry, &config, &SystemHost, None).unwrap();
        assert_eq!(applied["applied"], false);
        drop(lock);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn grace_clocks_need_a_named_boot_and_a_recent_observation() {
        // #2912: two unnamed boots are not the same boot, a refreshed
        // `checked_at` never vouches for clocks stamped long before it,
        // and in-memory clocks drop with their stamp once it ages out.
        let now = 2_000_000_000.0;
        let state = json!({"boot_id": "boot-a", "checked_at": now,
                           "hygiene_clocks_checked_at": now - 10.0});
        assert!(hygiene_state_fresh(&state, Some("boot-a"), now));
        assert!(!hygiene_state_fresh(&state, Some("boot-b"), now));
        assert!(!hygiene_state_fresh(&state, None, now));
        let unnamed = json!({"boot_id": Value::Null, "checked_at": now,
                             "hygiene_clocks_checked_at": now - 10.0});
        assert!(!hygiene_state_fresh(&unnamed, None, now));
        assert!(!hygiene_state_fresh(&unnamed, Some("boot-a"), now));
        // Health refreshed just now, clocks last observed past the cap.
        let laundered = json!({"boot_id": "boot-a", "checked_at": now,
                               "hygiene_clocks_checked_at": now - TAB_HYGIENE_CLOCK_MAX_AGE - 1.0});
        assert!(!hygiene_state_fresh(&laundered, Some("boot-a"), now));
        // A file predating the stamp falls back to `checked_at`; a null
        // stamp is no observation at all.
        assert!(hygiene_state_fresh(
            &json!({"boot_id": "boot-a", "checked_at": now - 10.0}),
            Some("boot-a"),
            now
        ));
        assert!(!hygiene_state_fresh(
            &json!({"boot_id": "boot-a", "checked_at": now,
                    "hygiene_clocks_checked_at": Value::Null}),
            Some("boot-a"),
            now
        ));
        let mut bare = BTreeMap::from([("p".to_owned(), now - 1000.0)]);
        let mut tabs = BTreeMap::from([("t".to_owned(), now - 1000.0)]);
        let mut stamp = Some(now - 10.0);
        drop_stale_hygiene_clocks(&mut bare, &mut tabs, &mut stamp, now);
        assert_eq!(bare.len(), 1, "a recent observation keeps its clocks");
        drop_stale_hygiene_clocks(
            &mut bare,
            &mut tabs,
            &mut stamp,
            now + TAB_HYGIENE_CLOCK_MAX_AGE,
        );
        assert!(bare.is_empty() && tabs.is_empty() && stamp.is_none());
    }

    struct ListingHost {
        now: f64,
        boot: String,
    }
    impl Host for ListingHost {
        fn boot_id(&self) -> Result<String> {
            Ok(self.boot.clone())
        }
        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }
        fn now(&self) -> f64 {
            self.now
        }
        fn sleep(&self, _duration: Duration) {}
        fn run(&self, _argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
            CommandOutcome {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    #[test]
    fn the_duplicate_notifier_waits_for_a_hearing_coordinator_and_ids_each_notice() {
        // #2807 S-B(2): no notice and no recorded key while the coordinator
        // cannot hear (a later pass retries); then one notice per duplicate,
        // each under its own message id (a reused id would be refused), and
        // none again while the duplicates persist.
        let fixture = crate::subagents::tests::Fixture::new();
        fixture
            .manager()
            .start(
                "coord",
                &fixture.root,
                crate::subagents::StartOptions {
                    harness: "codex".to_owned(),
                    harness_args: vec!["--yolo".to_owned()],
                    ..crate::subagents::StartOptions::default()
                },
            )
            .unwrap();
        let registry = fixture.root.join("registry");
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coord".to_owned());
        let host = ListingHost {
            now: 2_000_000_000.0,
            boot: "boot-a".to_owned(),
        };
        let duplicate = |pane: &str| {
            json!({"check": "hygiene", "subject": "duplicate coord", "ok": true,
                   "duplicate": {"agent": "coord", "workspace_id": "w2",
                                 "tab_id": format!("{pane}-tab"), "pane_id": pane}})
        };
        for pane in ["w2-a", "w2-b"] {
            fixture
                .client
                .panes
                .lock()
                .unwrap()
                .push(crate::client::Pane {
                    pane_id: pane.to_owned(),
                    tab_id: format!("{pane}-tab"),
                    workspace_id: "w2".to_owned(),
                });
        }
        let runs_before = fixture.client.runs.lock().unwrap().len();
        let mut alerted = BTreeMap::new();
        let deaf = [duplicate("w2-a"), duplicate("w2-b")];
        assert_eq!(
            notify_new_duplicates(
                &fixture.client,
                &registry,
                &config,
                &host,
                &deaf,
                &mut alerted
            ),
            0
        );
        assert!(alerted.is_empty(), "{alerted:?}");
        let hearing = [
            json!({"check": "coordinator", "subject": "coord", "ok": true}),
            duplicate("w2-a"),
            duplicate("w2-b"),
        ];
        assert_eq!(
            notify_new_duplicates(
                &fixture.client,
                &registry,
                &config,
                &host,
                &hearing,
                &mut alerted
            ),
            2
        );
        assert_eq!(alerted.len(), 2, "{alerted:?}");
        let runs = fixture.client.runs.lock().unwrap()[runs_before..].to_vec();
        assert_eq!(
            runs.iter()
                .filter(|text| text.contains("duplicate of coord"))
                .count(),
            2,
            "{runs:?}"
        );
        assert_eq!(
            notify_new_duplicates(
                &fixture.client,
                &registry,
                &config,
                &host,
                &hearing,
                &mut alerted
            ),
            0
        );
    }

    #[test]
    fn a_listing_trusts_only_this_boots_fresh_recorded_clocks() {
        // #2741: the preview's grace remaining comes from the recorded
        // standalone clocks only when they are this boot's and fresh —
        // the same rule apply uses. Another boot's clocks (Herdr
        // restores the same pane ids after a reboot) or a stale check
        // prove nothing, so the remaining grace reads as unknown.
        let directory = std::env::temp_dir().join(format!(
            "agentctl-listing-clocks-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = directory.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let host = ListingHost {
            now: 10_000.0,
            boot: "boot-a".to_owned(),
        };
        let write_state = |boot: &str, checked_at: f64| {
            write_report(
                &registry.join(TAB_HYGIENE_STATE_FILE),
                &json!({
                    "schema": "agentctl-tab-hygiene/v1",
                    "checked_at": checked_at,
                    "boot_id": boot,
                    "bare_shell_since": {"w1:p9": 9_990.0},
                    "orphan_tab_since": {"w1:t9": 9_900.0},
                    "closed_bare_shells": [],
                }),
            )
            .unwrap();
        };
        write_state("boot-a", 9_990.0);
        let (bare, tabs) = recorded_grace_clocks(&registry, &host);
        assert_eq!(bare.get("w1:p9"), Some(&9_990.0));
        assert_eq!(tabs.get("w1:t9"), Some(&9_900.0));
        write_state("some-earlier-boot", 9_990.0);
        let (bare, tabs) = recorded_grace_clocks(&registry, &host);
        assert!(bare.is_empty() && tabs.is_empty(), "{bare:?} {tabs:?}");
        write_state("boot-a", 0.0);
        let (bare, tabs) = recorded_grace_clocks(&registry, &host);
        assert!(bare.is_empty() && tabs.is_empty(), "{bare:?} {tabs:?}");
        // The listing itself carries the preview keys, empty without panes.
        let fake = CensusFake::new(Vec::new());
        let config = RestoreConfig::load(&registry).unwrap();
        let listing = tabs_listing(&fake, &registry, &config, &host, None).unwrap();
        assert_eq!(listing["grace_assumed_elapsed"], true);
        assert_eq!(listing["tabs"], json!([]));
        assert_eq!(listing["would_do"], json!([]));
        assert_eq!(listing["preview_after_grace"], json!([]));
        // A recorded clock flows into a row's idle time (#2741 review):
        // this boot's fresh state names w1:p9 first seen 10 s ago, so
        // the row reports 10 idle seconds, not the assumed grace.
        write_state("boot-a", 9_990.0);
        let fake = CensusFake::new(vec![crate::client::Pane {
            pane_id: "w1:p9".to_owned(),
            tab_id: "w1:t1".to_owned(),
            workspace_id: "w1".to_owned(),
        }]);
        let listing = tabs_listing(&fake, &registry, &config, &host, None).unwrap();
        let row = &listing["tabs"][0];
        assert_eq!(row["pane_id"], "w1:p9");
        assert_eq!(row["idle_seconds"], 10.0);
        assert_eq!(row["grace_assumed"], false);
        assert_eq!(row["grace_remaining_seconds"], Value::Null);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_dry_run_names_the_order_moves_a_pass_takes() {
        let shown: Vec<String> = ["w1:t3", "w1:t1", "w1:t2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let desired: Vec<String> = ["w1:t1", "w1:t2", "w1:t3"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let moves = order_moves(&shown, &desired);
        assert_eq!(
            moves,
            vec![
                "MoveTab { tab_id: \"w1:t1\", from: 1, to: 0 }".to_owned(),
                "MoveTab { tab_id: \"w1:t2\", from: 2, to: 1 }".to_owned(),
            ]
        );
        assert!(order_moves(&desired, &desired).is_empty());
    }

    #[test]
    fn unreadable_labels_prove_no_moves() {
        let (moves, why) = planned_order_moves(
            Ok(vec!["w1:t2".into(), "w1:t1".into()]),
            || Err("gone".into()),
            |_, _| panic!("labels weren't read, so nothing may rank"),
        );
        assert!(moves.is_empty());
        assert!(why.unwrap().contains("tab listing unreadable"));
        let (moves, why) = planned_order_moves(
            Err("gone".into()),
            || panic!("order wasn't read"),
            |_, _| panic!(),
        );
        assert!(moves.is_empty() && why.is_some());
    }

    #[test]
    fn a_listing_reread_drops_only_orphans_that_gained_a_pane() {
        // #2741 review SHOULD: the listing's pane re-read, three cases.
        let order = vec![
            ("w1".to_owned(), "w1:t1".to_owned()),
            ("w1".to_owned(), "w1:t8".to_owned()),
            ("w1".to_owned(), "w1:t9".to_owned()),
        ];
        let census_live: std::collections::BTreeSet<String> =
            ["w1:t1".to_owned()].into_iter().collect();
        // t9 gained a pane since the census: dropped. t8 still empty: kept.
        let fresh: std::collections::BTreeSet<String> = ["w1:t1".to_owned(), "w1:t9".to_owned()]
            .into_iter()
            .collect();
        let kept = drop_gained_orphans(order.clone(), &census_live, Some(&fresh));
        assert_eq!(
            kept,
            vec![
                ("w1".to_owned(), "w1:t1".to_owned()),
                ("w1".to_owned(), "w1:t8".to_owned()),
            ]
        );
        // The re-read failed: no orphan rows at all (fail-closed).
        let kept = drop_gained_orphans(order, &census_live, None);
        assert_eq!(kept, vec![("w1".to_owned(), "w1:t1".to_owned())]);
    }

    #[test]
    fn pass_progress_records_a_pass_start_and_keeps_its_heartbeat_advancing() {
        // #1900: the file services health reads while a long first pass runs.
        let directory = std::env::temp_dir().join(format!(
            "agentctl-pass-progress-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join(PASS_PROGRESS_FILE);
        let progress = PassProgress::new(Some(path.clone()));
        let began = unix_now();
        progress.begin(began);
        let read = || -> Value { serde_json::from_slice(&fs::read(&path).unwrap()).unwrap() };
        let first = read();
        assert_eq!(first["schema"], PASS_PROGRESS_SCHEMA);
        assert_eq!(first["pass_started_at"], began);
        assert_eq!(first["heartbeat_at"], began);
        // Condition-based wait: the heartbeat thread must advance the stamp.
        let mut advanced = false;
        for _ in 0..40 {
            if read()["heartbeat_at"].as_f64().unwrap_or(0.0) > began {
                advanced = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(advanced, "heartbeat_at never advanced: {}", read());
        drop(progress);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn initial_pid_namespace_reads_nspid_levels() {
        assert!(initial_pid_namespace_status("Pid:\t42\nNSpid:\t42\n"));
        assert!(!initial_pid_namespace_status("Pid:\t7\nNSpid:\t4242\t7\n"));
        assert!(!initial_pid_namespace_status("Pid:\t7\n"));
    }

    #[test]
    fn epoch_matching_requires_the_same_boot_and_manager() {
        // #1405: replay is per epoch, not per boot.
        let epoch = RestoreEpoch {
            boot_id: "boot-a".to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let recorded = json!({"boot_id": "boot-a", "epoch": epoch.as_json(), "complete": true});
        assert!(epoch.matches_report(&recorded));
        let restarted = RestoreEpoch {
            user_manager: Some("invocation:m2".to_owned()),
            ..epoch.clone()
        };
        assert!(!restarted.matches_report(&recorded));
        let rebooted = RestoreEpoch {
            boot_id: "boot-b".to_owned(),
            ..epoch.clone()
        };
        assert!(!rebooted.matches_report(&recorded));
        // A pre-epoch report matches only an epoch whose manager is also
        // unknown; a manager-less epoch still matches its own reports.
        let legacy = json!({"boot_id": "boot-a", "complete": true});
        assert!(!epoch.matches_report(&legacy));
        let managerless = RestoreEpoch {
            boot_id: "boot-a".to_owned(),
            user_manager: None,
        };
        assert!(managerless.matches_report(&legacy));
        assert!(managerless.matches_report(&json!({
            "boot_id": "boot-a", "epoch": managerless.as_json(), "complete": true
        })));
    }

    #[test]
    fn epoch_message_ids_separate_managers_and_keep_the_legacy_key() {
        // #3039 restore-epoch-message-ids, with the hash computed
        // independently of this code.
        let epoch = RestoreEpoch {
            boot_id: "11111111-2222-3333-4444-555555555555".to_owned(),
            user_manager: Some("invocation:manager-a".to_owned()),
        };
        assert_eq!(epoch.message_key(), "11111111-fbf4ca933315");
        assert_eq!(
            epoch.notice_message_id(None),
            "restore-11111111-fbf4ca933315"
        );
        let restarted = RestoreEpoch {
            user_manager: Some("invocation:manager-b".to_owned()),
            ..epoch.clone()
        };
        assert_eq!(restarted.message_key(), "11111111-a1b7e5850f72");
        // A boot sharing only the first eight characters is its own
        // epoch when the manager is known; an unknown manager keeps
        // the legacy boot-only identity exactly, short boots included.
        let sharing = RestoreEpoch {
            boot_id: "11111111-9999-3333-4444-555555555555".to_owned(),
            ..epoch.clone()
        };
        assert_eq!(sharing.message_key(), "11111111-c028c8948f55");
        let managerless = RestoreEpoch {
            user_manager: None,
            ..epoch.clone()
        };
        assert_eq!(managerless.message_key(), "11111111");
        assert_eq!(managerless.notice_message_id(None), "restore-11111111");
        assert_eq!(
            RestoreEpoch {
                boot_id: "boot-a".to_owned(),
                user_manager: None,
            }
            .message_key(),
            "boot-a"
        );
        // A report of this epoch recording a pre-upgrade boot-only ID
        // keeps that ID; another epoch's report, a pre-epoch report
        // under a known manager, and an unusable ID all fall
        // back to this epoch's own.
        let recorded = |epoch: &RestoreEpoch, id: Value| {
            json!({"boot_id": epoch.boot_id.clone(), "epoch": epoch.as_json(),
                   "notice": {"message_id": id, "outcome": "delivered"}})
        };
        assert_eq!(
            epoch.notice_message_id(Some(&recorded(&epoch, json!("restore-11111111")))),
            "restore-11111111"
        );
        assert_eq!(
            restarted.notice_message_id(Some(&recorded(&epoch, json!("restore-11111111")))),
            "restore-11111111-a1b7e5850f72"
        );
        assert_eq!(
            epoch.notice_message_id(Some(
                &json!({"boot_id": epoch.boot_id.clone(), "notice": {"message_id": "restore-11111111"}})
            )),
            "restore-11111111-fbf4ca933315"
        );
        for id in [json!(""), json!(null), json!(7), json!("../outside")] {
            assert_eq!(
                epoch.notice_message_id(Some(&recorded(&epoch, id))),
                "restore-11111111-fbf4ca933315"
            );
        }
        assert_eq!(
            epoch.notice_message_id(Some(&json!({"epoch": epoch.as_json()}))),
            "restore-11111111-fbf4ca933315"
        );
    }

    #[test]
    fn boot_report_read_prefers_the_current_location_and_falls_back_to_legacy() {
        // #975/#1359: a same-boot report written by an older build at a
        // legacy location still counts, but the current location wins.
        let directory =
            std::env::temp_dir().join(format!("restore-reports-{}", std::process::id()));
        let registry = directory.join("registry");
        fs::create_dir_all(registry.join("restore-reports")).unwrap();
        let config = RestoreConfig::load(&registry).unwrap();
        let boot = "11111111-2222-3333-4444-555555555555";
        assert!(read_boot_report(&registry, &config, boot).is_none());
        let legacy = registry
            .join("restore-reports")
            .join(format!("{boot}.json"));
        fs::write(
            &legacy,
            format!("{{\"boot_id\": \"{boot}\", \"complete\": true, \"where\": \"legacy\"}}"),
        )
        .unwrap();
        let (path, report) = read_boot_report(&registry, &config, boot).unwrap();
        assert_eq!(path, legacy);
        assert_eq!(report["where"], "legacy");
        let current = reports_directory(&registry);
        fs::create_dir_all(&current).unwrap();
        let primary = current.join(format!("{boot}.json"));
        fs::write(
            &primary,
            format!("{{\"boot_id\": \"{boot}\", \"complete\": false, \"where\": \"primary\"}}"),
        )
        .unwrap();
        let (path, report) = read_boot_report(&registry, &config, boot).unwrap();
        assert_eq!(path, primary);
        assert_eq!(report["where"], "primary");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn completed_boot_report_finds_legacy_only_and_is_never_shadowed() {
        // The watch restore check and restore's replay share this pick: a
        // completed report left at either legacy location counts, and an
        // incomplete or earlier-epoch report at the current location
        // never shadows it.
        let directory =
            std::env::temp_dir().join(format!("restore-completed-{}", std::process::id()));
        let registry = directory.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let config = RestoreConfig::load(&registry).unwrap();
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let complete = format!(
            "{{\"boot_id\": \"{boot}\", \"epoch\": {}, \"complete\": true}}",
            epoch.as_json()
        );
        let file = format!("{boot}.json");
        // Only under agents/restore-reports/: found.
        let agents = registry.join("agents/restore-reports");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join(&file), &complete).unwrap();
        let (path, _) = completed_boot_report(&registry, &config, &epoch, None).unwrap();
        assert_eq!(path, agents.join(&file));
        // A partial report at the current location does not shadow it.
        let primary = reports_directory(&registry);
        fs::create_dir_all(&primary).unwrap();
        fs::write(
            primary.join(&file),
            format!(
                "{{\"boot_id\": \"{boot}\", \"epoch\": {}, \"complete\": false}}",
                epoch.as_json()
            ),
        )
        .unwrap();
        let (path, _) = completed_boot_report(&registry, &config, &epoch, None).unwrap();
        assert_eq!(path, agents.join(&file));
        // Nor does a completed report from an earlier manager epoch: the
        // current epoch's report under restore-reports/ is the pick.
        let earlier = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m0".to_owned()),
        };
        fs::write(
            primary.join(&file),
            format!(
                "{{\"boot_id\": \"{boot}\", \"epoch\": {}, \"complete\": true}}",
                earlier.as_json()
            ),
        )
        .unwrap();
        fs::remove_file(agents.join(&file)).unwrap();
        let middle = registry.join("restore-reports");
        fs::create_dir_all(&middle).unwrap();
        fs::write(middle.join(&file), &complete).unwrap();
        let (path, _) = completed_boot_report(&registry, &config, &epoch, None).unwrap();
        assert_eq!(path, middle.join(&file));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn an_incomplete_report_is_not_missing_in_either_layout() {
        // #2018: a report that exists but did not complete (the drill's
        // coordinator-refused boot) must not collapse into Missing.
        let directory =
            std::env::temp_dir().join(format!("restore-incomplete-{}", std::process::id()));
        let registry = directory.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let mut config = RestoreConfig::load(&registry).unwrap();
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        // The registry identity every real report carries, which
        // the explicit-directory leg below has to prove itself by.
        let incomplete = format!(
            "{{\"boot_id\": \"{boot}\", \"registry_id\": \"{}\", \"epoch\": {}, \
             \"complete\": false, \
             \"coordinator\": {{\"action\": \"refused\", \"reason\": \"no pane\"}}}}",
            team_key(&registry),
            epoch.as_json()
        );
        let file = format!("{boot}.json");
        assert_eq!(
            boot_report_state(&registry, &config, &epoch, None),
            BootReportState::Missing
        );
        // At the current location.
        let primary = reports_directory(&registry);
        fs::create_dir_all(&primary).unwrap();
        fs::write(primary.join(&file), &incomplete).unwrap();
        match boot_report_state(&registry, &config, &epoch, None) {
            BootReportState::Incomplete((path, report)) => {
                assert_eq!(path, primary.join(&file));
                assert_eq!(incomplete_reason(&report), "coordinator refused: no pane");
            }
            other => panic!("expected Incomplete, got {other:?}"),
        }
        assert!(completed_boot_report(&registry, &config, &epoch, None).is_none());
        // Only at the legacy agents/ location: still Incomplete, same path.
        fs::remove_file(primary.join(&file)).unwrap();
        let agents = registry.join("agents/restore-reports");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join(&file), &incomplete).unwrap();
        match boot_report_state(&registry, &config, &epoch, None) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, agents.join(&file)),
            other => panic!("expected Incomplete, got {other:?}"),
        }
        // An explicit report_dir is the one location: no fallback reads.
        let explicit = directory.join("explicit");
        fs::create_dir_all(&explicit).unwrap();
        config.report_dir = Some(explicit.clone());
        assert_eq!(
            boot_report_state(&registry, &config, &epoch, None),
            BootReportState::Missing
        );
        fs::write(explicit.join(&file), &incomplete).unwrap();
        match boot_report_state(&registry, &config, &epoch, None) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, explicit.join(&file)),
            other => panic!("expected Incomplete, got {other:?}"),
        }
        fs::remove_dir_all(&directory).unwrap();
    }

    /// A registry holding agent records for `names`, in a fresh temp tree
    /// (#2218 fixtures): (tree root, registry path).
    fn registry_with_agents(tag: &str, names: &[&str]) -> (PathBuf, PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "restore-registry-scope-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = directory.join("registry");
        for name in names {
            let agent_dir = registry.join("agents").join(name);
            fs::create_dir_all(&agent_dir).unwrap();
            fs::write(agent_dir.join("agent.json"), "{}").unwrap();
        }
        (directory, registry)
    }

    #[test]
    fn a_foreign_shared_report_counts_for_no_registry() {
        // #2218: registry A has no report of its own for this boot; the
        // shared directory holds an incomplete report naming only agents
        // unknown to A. A's watch restore check must fall through to its
        // normal no-report handling: not incomplete, not completed.
        let (directory, registry) = registry_with_agents("foreign", &["coord-a", "worker-a"]);
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coord-a".to_owned());
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let shared = directory.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let file = format!("{boot}.json");
        let foreign = json!({
            "boot_id": boot, "epoch": epoch.as_json(), "complete": false,
            "coordinator": {"name": "coord-b", "action": "refused",
                            "reason": "record has no native conversation ID"},
            "agents": [{"name": "worker-b", "action": "refused"}],
            "refused_lanes": ["worker-b"],
        });
        fs::write(shared.join(&file), foreign.to_string()).unwrap();
        assert_eq!(
            boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())),
            BootReportState::Missing
        );
        assert_eq!(
            foreign_shared_report_in(&registry, &config, boot, Some(shared.clone())),
            Some(shared.join(&file))
        );
        // The registry's OWN legacy locations keep their current meaning:
        // the same report under restore-reports/ counts as A's own.
        let own_legacy = registry.join("restore-reports");
        fs::create_dir_all(&own_legacy).unwrap();
        fs::write(own_legacy.join(&file), foreign.to_string()).unwrap();
        match boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, own_legacy.join(&file)),
            other => panic!("expected Incomplete from own legacy location, got {other:?}"),
        }
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_shared_report_matching_this_registry_still_counts() {
        // #2218: legacy behaviour for single-registry hosts is kept: a
        // shared-directory report whose agents and coordinator all match
        // registry A counts for A. The coordinator may come from
        // restore.json or from the registry's designation file.
        let (directory, registry) = registry_with_agents("matching", &["coord-a", "worker-a"]);
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let shared = directory.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let file = format!("{boot}.json");
        let matching = json!({
            "boot_id": boot, "epoch": epoch.as_json(), "complete": false,
            "coordinator": {"name": "coord-a", "action": "refused", "reason": "no pane"},
            "agents": [{"name": "worker-a", "action": "refused"}],
            "refused_lanes": ["worker-a"],
        });
        fs::write(shared.join(&file), matching.to_string()).unwrap();
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coord-a".to_owned());
        match boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, shared.join(&file)),
            other => panic!("expected Incomplete from shared match, got {other:?}"),
        }
        assert_eq!(
            foreign_shared_report_in(&registry, &config, boot, Some(shared.clone())),
            None
        );
        // With no restore.json coordinator, the designation file proves it.
        let mut designated = RestoreConfig::load(&registry).unwrap();
        designated.coordinator = None;
        let designation_path = registry.join("coordinator.json");
        fs::write(
            &designation_path,
            json!({"schema": "agentctl-coordinator/v1", "name": "coord-a",
                   "token": "12345678-1234-1234-1234-123456789abc", "set_at": 0})
            .to_string(),
        )
        .unwrap();
        // The designation is a private file; its reader refuses a
        // world-readable one, so the fixture matches a real registry.
        fs::set_permissions(
            &designation_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        match boot_report_state_in(&registry, &designated, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, shared.join(&file)),
            other => panic!("expected Incomplete via designation, got {other:?}"),
        }
        // A coordinator that is not this registry's proves nothing.
        let mut other = RestoreConfig::load(&registry).unwrap();
        other.coordinator = Some("coord-b".to_owned());
        assert_eq!(
            boot_report_state_in(&registry, &other, &epoch, None, Some(shared.clone())),
            BootReportState::Missing
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_subset_legacy_report_replays_but_custody_counts_for_nobody() {
        // #3437 review, the residual in the name proof. The proof is
        // a subset test because a registry's own report often names
        // only part of its lanes, so a smaller team sharing a
        // directory — the usual `coordinator` included — can still
        // lend the larger one a replay, and this test says so rather
        // than leaving the message to claim otherwise. Custody is
        // where it stops: those fields arrived long after
        // `registry_id`, so the same report carrying any of them
        // isn't legacy at all, and outside the registry it counts
        // for nobody. Every reader shares the one filter, so the
        // strict state, the display custody and the foreign notice
        // all answer together here.
        let (directory, registry) =
            registry_with_agents("subset", &["coordinator", "worker-a", "worker-b"]);
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coordinator".to_owned());
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let shared = directory.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let file = shared.join(format!("{boot}.json"));
        let subset = json!({
            "boot_id": boot, "epoch": epoch.as_json(), "complete": false,
            "coordinator": {"name": "coordinator", "action": "refused",
                            "reason": "no pane"},
            "agents": [{"name": "worker-a", "action": "refused"}],
            "refused_lanes": ["worker-a"],
        });
        fs::write(&file, subset.to_string()).unwrap();
        match boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, file),
            other => panic!("a subset legacy report stopped counting: {other:?}"),
        }

        // The same names, once for every place custody can stand,
        // an empty subset and a hand-edited nesting included: keys
        // decide, since no pre-identity build wrote any of them.
        let custody_shapes = [
            ("orphan_custody_unrestored", json!(["old-1"])),
            ("orphan_custody_consumable", json!([])),
            (
                "orphan_custody_generation",
                json!(token_marker("lane-token")),
            ),
            ("orphan_custody_display_unbound", json!(true)),
            ("orphan_custody_damage", json!(["a copy isn't JSON"])),
            ("orphan_custody_retracted", json!(["old-9"])),
        ];
        let mut documents: Vec<Value> = custody_shapes
            .into_iter()
            .map(|(key, value)| {
                let mut document = subset.clone();
                document["agents"][0][key] = value;
                document
            })
            .collect();
        for key in ["removed_lane_custody", "unjudged_lane_custody"] {
            let mut document = subset.clone();
            document[key] = json!([{"name": "worker-a",
                                    "orphan_custody_unrestored": ["old-1"]}]);
            documents.push(document);
        }
        let mut nested = subset.clone();
        nested["coordinator"]["slot_bind"] = json!({"orphan_custody_unrestored": ["old-1"]});
        documents.push(nested);
        for document in documents {
            fs::write(&file, document.to_string()).unwrap();
            assert_eq!(
                boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())),
                BootReportState::Missing,
                "custody outside the registry counted: {document}"
            );
            let (entries, rows) =
                prior_display_custody_in(&registry, &config, boot, Some(shared.clone()));
            assert!(
                entries.is_empty() && rows.is_empty(),
                "the display reader took what the strict one refused: {document}"
            );
            assert_eq!(
                foreign_shared_report_in(&registry, &config, boot, Some(shared.clone())),
                Some(file.clone()),
                "{document}"
            );
        }

        // Inside keeps its terms, and a stamped report outside keeps
        // its identity's: the guard answers only for a document
        // claiming to predate the identity.
        fs::remove_file(&file).unwrap();
        let mut carrying = subset.clone();
        carrying["agents"][0]["orphan_custody_unrestored"] = json!(["old-1"]);
        let own = registry.join("restore-reports");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join(format!("{boot}.json")), carrying.to_string()).unwrap();
        match boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => {
                assert_eq!(path, own.join(format!("{boot}.json")))
            }
            other => panic!("an inside report lost its terms: {other:?}"),
        }
        fs::remove_dir_all(&own).unwrap();
        carrying["registry_id"] = json!(team_key(&registry));
        fs::write(&file, carrying.to_string()).unwrap();
        match boot_report_state_in(&registry, &config, &epoch, None, Some(shared.clone())) {
            BootReportState::Incomplete((path, _)) => assert_eq!(path, file),
            other => panic!("a stamped report met the legacy guard: {other:?}"),
        }
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_recorded_registry_identity_decides_shared_attribution() {
        // #2218: new reports carry the registry identity; a second
        // registry ignores the report even when every name in it matches,
        // because the recorded identity is another registry's.
        let (directory, registry_a) = registry_with_agents("identity-a", &["coord-a"]);
        let (directory_b, registry_b) = registry_with_agents("identity-b", &["coord-a"]);
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let (registry_id, registry_path) = registry_identity(&registry_a);
        let shared = directory.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let file = format!("{boot}.json");
        let stamped = json!({
            "schema": REPORT_SCHEMA, "registry_id": registry_id,
            "registry_path": registry_path,
            "boot_id": boot, "epoch": epoch.as_json(), "complete": true,
            "coordinator": {"name": "coord-a", "action": "revived"},
            "agents": [], "refused_lanes": [],
        });
        fs::write(shared.join(&file), stamped.to_string()).unwrap();
        // For A the identity alone proves it: no coordinator configured.
        let config_a = RestoreConfig::load(&registry_a).unwrap();
        match boot_report_state_in(&registry_a, &config_a, &epoch, None, Some(shared.clone())) {
            BootReportState::Completed((path, report)) => {
                assert_eq!(path, shared.join(&file));
                assert_eq!(report["registry_id"], json!(team_key(&registry_a)));
            }
            other => panic!("expected Completed for the owning registry, got {other:?}"),
        }
        // For B every name matches and its coordinator agrees, yet the
        // recorded identity is A's: B ignores the report entirely.
        let mut config_b = RestoreConfig::load(&registry_b).unwrap();
        config_b.coordinator = Some("coord-a".to_owned());
        assert_eq!(
            boot_report_state_in(&registry_b, &config_b, &epoch, None, Some(shared.clone())),
            BootReportState::Missing
        );
        assert_eq!(
            foreign_shared_report_in(&registry_b, &config_b, boot, Some(shared.clone())),
            Some(shared.join(&file))
        );
        fs::remove_dir_all(&directory).unwrap();
        fs::remove_dir_all(&directory_b).unwrap();
    }

    #[test]
    fn desired_missing_names_only_agents_not_proven_live() {
        let (directory, registry) = registry_with_agents("desired", &["coord", "lane"]);
        for (name, pane) in [("coord", "w1:p1"), ("lane", "w1:p2")] {
            fs::write(
                registry.join("agents").join(name).join("agent.json"),
                json!({"lifecycle": "running", "pane_id": pane}).to_string(),
            )
            .unwrap();
        }
        fs::create_dir_all(registry.join("agents").join("not-an-agent")).unwrap();
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coord".to_owned());
        assert!(desired_missing(&registry, &config, &|_| true)
            .unwrap()
            .0
            .is_empty());
        // Recreated shells: panes exist, revive proof does not.
        assert_eq!(
            desired_missing(&registry, &config, &|name| name == "coord")
                .unwrap()
                .0,
            vec!["lane"]
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn watch_missing_report_uses_revive_proof_not_pane_existence() {
        let fixture = crate::subagents::tests::Fixture::new();
        fixture.use_pane("coord-pane");
        fixture
            .manager()
            .start(
                "coord",
                &fixture.root,
                crate::subagents::StartOptions {
                    harness: "codex".to_owned(),
                    harness_args: vec!["--yolo".to_owned()],
                    ..crate::subagents::StartOptions::default()
                },
            )
            .unwrap();
        let registry = fixture.root.join("registry");
        let mut config = RestoreConfig::load(&registry).unwrap();
        config.coordinator = Some("coord".to_owned());
        config.duties = WatchDuties {
            restore_check: true,
            herdr: true,
            notify: false,
            status_requests: false,
            tab_hygiene: false,
            unit_repair: false,
            slot_images: false,
            queue_drain: false,
        };
        let host = ListingHost {
            now: 2_000_000_000.0,
            boot: "boot-a".to_owned(),
        };
        let options = WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: true,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(60),
        };
        let row = |fixture: &crate::subagents::tests::Fixture| {
            watch_once(
                &fixture.client,
                &registry,
                &host,
                &config,
                &options,
                &mut BTreeMap::new(),
                &mut Default::default(),
                &mut Default::default(),
            )
            .into_iter()
            .find(|r| r["check"] == "restore")
            .unwrap()
        };
        assert_eq!(row(&fixture)["ok"], true);
        fs::create_dir_all(registry.join("agents/failed")).unwrap();
        fs::write(
            registry.join("agents/failed/agent.json"),
            json!({"lifecycle": "launch_failed"}).to_string(),
        )
        .unwrap();
        let promotion = row(&fixture);
        assert_eq!(promotion["ok"], Value::Null, "{promotion}");
        assert!(promotion["detail"].as_str().unwrap().contains("promotion"));
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert("coord-pane".to_owned());
        let missing = row(&fixture);
        assert_eq!(missing["ok"], false, "{missing}");
        assert_eq!(missing["missing_restore_report"], true, "{missing}");
        assert!(missing["detail"].as_str().unwrap().contains("coord"));
    }

    #[test]
    fn a_missing_restore_report_is_reported_once_per_boot() {
        // #2018: first pass for a boot stays failing; later passes in the
        // same watch process are suppressed and never alert.
        let row = || {
            json!({"check": "restore", "subject": "boot-a", "ok": false,
                   "detail": "no completed restore report for this boot",
                   "missing_restore_report": true, "repair": Value::Null})
        };
        let mut noted = std::collections::BTreeSet::new();
        let mut first = vec![row()];
        apply_restore_missing_once(&mut first, &mut noted);
        assert_eq!(first[0]["ok"], json!(false));
        let mut second = vec![row()];
        apply_restore_missing_once(&mut second, &mut noted);
        assert_eq!(second[0]["ok"], Value::Null);
        assert_eq!(second[0]["suppressed"], "reported-once-this-boot");
        // A different boot reports again.
        let mut other = vec![json!({"check": "restore", "subject": "boot-b", "ok": false,
                   "detail": "no completed restore report for this boot",
                   "missing_restore_report": true, "repair": Value::Null})];
        apply_restore_missing_once(&mut other, &mut noted);
        assert_eq!(other[0]["ok"], json!(false));
        // Incomplete rows are never suppressed by this rule.
        let mut incomplete = vec![json!({"check": "restore", "subject": "boot-a", "ok": false,
                   "detail": "restore report for this boot is incomplete", "repair": Value::Null})];
        apply_restore_missing_once(&mut incomplete, &mut noted);
        assert_eq!(incomplete[0]["ok"], json!(false));
    }

    #[test]
    fn completed_boot_report_proves_legacy_report_by_manager_start() {
        // A pre-epoch report (no manager identity) finished after the
        // current manager started was written under this manager: it
        // counts. Finished before it started, a restart has happened
        // since: it does not. With no start to compare, watch can say
        // predates-keying distinctly instead of alarming.
        let directory =
            std::env::temp_dir().join(format!("restore-legacy-epoch-{}", std::process::id()));
        let registry = directory.join("registry");
        let primary = reports_directory(&registry);
        fs::create_dir_all(&primary).unwrap();
        let config = RestoreConfig::load(&registry).unwrap();
        let boot = "11111111-2222-3333-4444-555555555555";
        let epoch = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m1".to_owned()),
        };
        let file = primary.join(format!("{boot}.json"));
        fs::write(
            &file,
            format!("{{\"boot_id\": \"{boot}\", \"complete\": true, \"finished_at\": 2000.0}}"),
        )
        .unwrap();
        assert!(matches!(
            boot_report_state(&registry, &config, &epoch, Some(1000.0)),
            BootReportState::Completed(_)
        ));
        assert_eq!(
            boot_report_state(&registry, &config, &epoch, Some(3000.0)),
            BootReportState::Missing
        );
        assert!(matches!(
            boot_report_state(&registry, &config, &epoch, None),
            BootReportState::PredatesKeying(_)
        ));
        // A report carrying its own manager identity is judged strictly,
        // however its finish time compares.
        let other = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: Some("invocation:m0".to_owned()),
        };
        fs::write(
            &file,
            format!(
                "{{\"boot_id\": \"{boot}\", \"epoch\": {}, \"complete\": true, \"finished_at\": 2000.0}}",
                other.as_json()
            ),
        )
        .unwrap();
        assert_eq!(
            boot_report_state(&registry, &config, &epoch, Some(1000.0)),
            BootReportState::Missing
        );
        // Exact managerless equality is still a match without any manager
        // start proof, in both recorded forms: a current report carrying
        // `"user_manager": null`, and a report with no epoch object at all.
        // Restore replay depends on this when manager identity is unknown
        // on both sides.
        let managerless = RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: None,
        };
        fs::write(
            &file,
            format!(
                "{{\"boot_id\": \"{boot}\", \"epoch\": {}, \"complete\": true, \"finished_at\": 2000.0}}",
                managerless.as_json()
            ),
        )
        .unwrap();
        let report = read_report(&file).unwrap();
        assert_eq!(
            managerless.legacy_match(&report, None),
            LegacyMatch::Matches
        );
        assert!(matches!(
            boot_report_state(&registry, &config, &managerless, None),
            BootReportState::Completed(_)
        ));
        fs::write(
            &file,
            format!("{{\"boot_id\": \"{boot}\", \"complete\": true, \"finished_at\": 2000.0}}"),
        )
        .unwrap();
        let report = read_report(&file).unwrap();
        assert_eq!(
            managerless.legacy_match(&report, None),
            LegacyMatch::Matches
        );
        assert!(matches!(
            boot_report_state(&registry, &config, &managerless, None),
            BootReportState::Completed(_)
        ));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn the_layout_sentinel_is_never_an_agent() {
        // #1793: agents/agent.json is the layout-2 sentinel, not an agent;
        // registered_names must list only real agents/<name>/agent.json.
        let directory =
            std::env::temp_dir().join(format!("restore-sentinel-{}", std::process::id()));
        let registry = directory.join("registry");
        let agents = registry.join("agents");
        fs::create_dir_all(agents.join("real-one")).unwrap();
        fs::write(agents.join("agent.json"), "\"sentinel\"").unwrap();
        fs::write(agents.join("real-one/agent.json"), "{}").unwrap();
        assert_eq!(
            registered_names(&registry).unwrap(),
            vec!["real-one".to_owned()]
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn liaison_first_then_the_coordinators_viewer_then_subcoords_pinned_and_lanes() {
        // #1793 owner ruling kept inside the lead class (#2950): liaison
        // first, the designated coordinator's viewer second; then the
        // subcoord by transitive count, the thread-pinned lane, the
        // other lanes by name, unmanaged last.
        let order = vec![
            "w1:lane".to_owned(),
            "w1:coord-view".to_owned(),
            "w1:liaison".to_owned(),
            "w1:sub".to_owned(),
            "w1:pinned".to_owned(),
            "w1:other".to_owned(),
        ];
        let mut claimed: BTreeMap<String, ClaimedTab> = BTreeMap::new();
        claimed.insert(
            "w1:p1".to_owned(),
            ("lane-a".to_owned(), Some("w1:lane".to_owned())),
        );
        claimed.insert(
            "w1:p2".to_owned(),
            ("liaison".to_owned(), Some("w1:liaison".to_owned())),
        );
        claimed.insert(
            "w1:p3".to_owned(),
            ("sub".to_owned(), Some("w1:sub".to_owned())),
        );
        claimed.insert(
            "w1:p4".to_owned(),
            ("pinned-one".to_owned(), Some("w1:pinned".to_owned())),
        );
        let mut viewer_tabs: BTreeMap<String, ViewerTab> = BTreeMap::new();
        viewer_tabs.insert("w1:coord-view".to_owned(), "coord".to_owned());
        let labels: BTreeMap<String, String> = BTreeMap::new();
        let facts = crate::tab_order::OrderFacts {
            designated: Some("coord".to_owned()),
            bridge_targets: std::collections::BTreeSet::from(["liaison".to_owned()]),
            liaison_marked: Default::default(),
            parents: BTreeMap::from([("lane-a".to_owned(), "sub".to_owned())]),
            thread_pinned: std::collections::BTreeSet::from(["pinned-one".to_owned()]),
            unchecked_bridges: Vec::new(),
        };
        let keys = facts.key_map(&[
            "lane-a".to_owned(),
            "liaison".to_owned(),
            "sub".to_owned(),
            "pinned-one".to_owned(),
            "coord".to_owned(),
        ]);
        let entries = ranked_entries(&order, &claimed, &viewer_tabs, &labels, &keys);
        assert_eq!(
            crate::tab_order::canonical_tabs(&entries),
            vec![
                "w1:liaison".to_owned(),
                "w1:coord-view".to_owned(),
                "w1:sub".to_owned(),
                "w1:pinned".to_owned(),
                "w1:lane".to_owned(),
                "w1:other".to_owned()
            ]
        );
        // List order on the same fixture matches tab order.
        assert_eq!(
            facts.sort_names(&[
                "lane-a".to_owned(),
                "liaison".to_owned(),
                "sub".to_owned(),
                "pinned-one".to_owned(),
                "coord".to_owned(),
            ]),
            vec![
                "liaison".to_owned(),
                "coord".to_owned(),
                "sub".to_owned(),
                "pinned-one".to_owned(),
                "lane-a".to_owned(),
            ]
        );
    }

    #[test]
    fn a_headless_coordinators_viewer_tab_stays_first_through_hygiene_ranking() {
        // #1225 Phase 1: a headless designated coordinator has no pane, so
        // hygiene claims its tail tab only as a viewer. It must rank first,
        // a headless lane's viewer must rank as that lane, an unnamed tab
        // last, and ranking must be idempotent with no pane ids involved.
        let order = vec![
            "w1:t4".to_owned(),
            "w1:t3".to_owned(),
            "w1:t2".to_owned(),
            "w1:t1".to_owned(),
        ];
        let mut claimed: BTreeMap<String, ClaimedTab> = BTreeMap::new();
        claimed.insert(
            "w1:p9".to_owned(),
            ("lane-b".to_owned(), Some("w1:t3".to_owned())),
        );
        let mut viewer_tabs: BTreeMap<String, ViewerTab> = BTreeMap::new();
        viewer_tabs.insert("w1:t1".to_owned(), "coord".to_owned());
        viewer_tabs.insert("w1:t2".to_owned(), "lane-a".to_owned());
        let labels: BTreeMap<String, String> = BTreeMap::new();
        let facts = crate::tab_order::OrderFacts {
            designated: Some("coord".to_owned()),
            ..Default::default()
        };
        let keys = facts.key_map(&["coord".to_owned(), "lane-a".to_owned(), "lane-b".to_owned()]);
        let entries = ranked_entries(&order, &claimed, &viewer_tabs, &labels, &keys);
        let desired = crate::tab_order::canonical_tabs(&entries);
        assert_eq!(desired, vec!["w1:t1", "w1:t2", "w1:t3", "w1:t4"]);
        // A second pass over the desired order changes nothing, and the
        // viewer claim never invents a pane for the headless agents.
        let reordered_entries = ranked_entries(&desired, &claimed, &viewer_tabs, &labels, &keys);
        assert_eq!(
            crate::tab_order::canonical_tabs(&reordered_entries),
            desired
        );
        assert_eq!(claimed.len(), 1, "no pane ids were added or changed");
        assert!(claimed.contains_key("w1:p9"));
        // Without a named viewer tab the same tabs rank unmanaged and last.
        let unnamed = ranked_entries(&order, &claimed, &BTreeMap::new(), &labels, &keys);
        assert_eq!(
            crate::tab_order::canonical_tabs(&unnamed),
            vec!["w1:t3", "w1:t4", "w1:t2", "w1:t1"]
        );
    }

    #[test]
    fn hygiene_viewer_claims_keep_the_strongest_verified_key() {
        // #2950: hygiene counts viewer claims as bring-forward does —
        // verified only (the record's workspace is the own workspace,
        // or unrecorded with the tab naming it), and among verified
        // claims on one tab the strongest key wins in either arrival
        // order, so a later weaker claimant cannot replace the lead's
        // viewer claim and downgrade its tab.
        let facts = crate::tab_order::OrderFacts {
            designated: Some("coord".to_owned()),
            ..Default::default()
        };
        let keys = facts.key_map(&["coord".to_owned(), "worker".to_owned()]);
        let status = |workspace: Option<&str>| match workspace {
            Some(workspace) => json!({"workspace_id": workspace}),
            None => json!({"workspace_id": null}),
        };
        assert!(viewer_claim_counts(
            &status(Some("w1")),
            "w1:t1",
            Some("w1")
        ));
        assert!(!viewer_claim_counts(
            &status(Some("w2")),
            "w1:t1",
            Some("w1")
        ));
        assert!(viewer_claim_counts(&status(None), "w1:t1", Some("w1")));
        assert!(!viewer_claim_counts(&status(None), "w2:t1", Some("w1")));
        assert!(!viewer_claim_counts(&status(Some("w1")), "w1:t1", None));

        for claimants in [["coord", "worker"], ["worker", "coord"]] {
            let mut viewer_tabs: BTreeMap<String, ViewerTab> = BTreeMap::new();
            for name in claimants {
                keep_strongest_viewer(&mut viewer_tabs, &keys, "w1:t1", name);
            }
            assert_eq!(viewer_tabs["w1:t1"], "coord", "{claimants:?}");
            let entries = ranked_entries(
                &["w1:t2".to_owned(), "w1:t1".to_owned()],
                &BTreeMap::new(),
                &viewer_tabs,
                &BTreeMap::new(),
                &keys,
            );
            assert_eq!(
                crate::tab_order::canonical_tabs(&entries),
                vec!["w1:t1", "w1:t2"],
                "the lead's viewer tab stays first: {claimants:?}"
            );
        }

        // A claimant the key map does not hold ranks as a worker by
        // name, never as the strongest claim: it neither keeps the
        // tab against the lead nor takes it from the lead.
        for claimants in [["coord", "zz-missing"], ["zz-missing", "coord"]] {
            let mut viewer_tabs: BTreeMap<String, ViewerTab> = BTreeMap::new();
            for name in claimants {
                keep_strongest_viewer(&mut viewer_tabs, &keys, "w1:t1", name);
            }
            assert_eq!(viewer_tabs["w1:t1"], "coord", "{claimants:?}");
        }
    }

    #[test]
    fn hygiene_seat_claims_keep_the_strongest_verified_key() {
        // #2950 round 3: two verified records claiming one pane rank
        // it as the strongest claimant — `aa-coord`, the designated
        // coordinator, holds the pane against `zz-stale` in either
        // arrival order, so the shared tab ranks as the coordinator
        // in hygiene exactly as a bring-forward ranks it, instead of
        // the later name overwriting the seat.
        let facts = crate::tab_order::OrderFacts {
            designated: Some("aa-coord".to_owned()),
            ..Default::default()
        };
        let keys = facts.key_map(&[
            "aa-coord".to_owned(),
            "mm-worker".to_owned(),
            "zz-stale".to_owned(),
        ]);
        for claimants in [
            &["aa-coord", "zz-stale"][..],
            &["zz-stale", "aa-coord"][..],
            &["zz-stale", "mm-worker", "aa-coord"][..],
        ] {
            let mut claimed: BTreeMap<String, ClaimedTab> = BTreeMap::new();
            for name in claimants {
                keep_strongest_claim(
                    &mut claimed,
                    &keys,
                    "w1:p1",
                    name,
                    Some("w1:t-shared".to_owned()),
                );
            }
            assert_eq!(
                claimed["w1:p1"],
                ("aa-coord".to_owned(), Some("w1:t-shared".to_owned())),
                "{claimants:?}"
            );
            claimed.insert(
                "w1:p2".to_owned(),
                ("mm-worker".to_owned(), Some("w1:t-worker".to_owned())),
            );
            let entries = ranked_entries(
                &["w1:t-worker".to_owned(), "w1:t-shared".to_owned()],
                &claimed,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &keys,
            );
            assert_eq!(
                crate::tab_order::canonical_tabs(&entries),
                vec!["w1:t-shared", "w1:t-worker"],
                "the shared pane's tab ranks as aa-coord: {claimants:?}"
            );
        }
    }

    #[test]
    fn listing_rows_present_in_canonical_order_within_each_workspace() {
        // #2950: the tabs listing presents rows by the owner ordering
        // inside each workspace; workspaces keep first-seen order and
        // unowned rows sort last by label.
        let row = |workspace: &str, tab: &str, owner: Option<&str>, label: &str| {
            crate::tabs::PreviewRow {
                row: crate::tabs::TabRow {
                    workspace_id: workspace.to_owned(),
                    tab_id: tab.to_owned(),
                    pane_id: Some(format!("{tab}:p")),
                    label: label.to_owned(),
                    owner: owner.map(str::to_owned),
                    foreground: "muse".to_owned(),
                    idle_seconds: None,
                    verdict: "keep".to_owned(),
                },
                grace_assumed: false,
                grace_remaining_seconds: None,
            }
        };
        let facts = crate::tab_order::OrderFacts {
            designated: Some("lead".to_owned()),
            parents: BTreeMap::from([("leaf".to_owned(), "sub".to_owned())]),
            thread_pinned: std::collections::BTreeSet::from(["pinned-one".to_owned()]),
            ..Default::default()
        };
        let mut rows = vec![
            row("w1", "w1:leaf", Some("leaf"), "leaf"),
            row("w2", "w2:zz", Some("zz-worker"), "zz-worker"),
            row("w1", "w1:pinned", Some("pinned-one"), "pinned-one"),
            row("w1", "w1:shell", None, "shell"),
            row("w2", "w2:sub", Some("sub"), "sub"),
            row("w1", "w1:sub", Some("sub"), "sub"),
            row("w1", "w1:lead", Some("lead"), "lead"),
        ];
        sort_listing_rows(&mut rows, &facts);
        let order: Vec<&str> = rows.iter().map(|row| row.row.tab_id.as_str()).collect();
        assert_eq!(
            order,
            [
                "w1:lead",
                "w1:sub",
                "w1:pinned",
                "w1:leaf",
                "w1:shell",
                "w2:sub",
                "w2:zz"
            ]
        );
    }

    #[test]
    fn profile_roles_reads_each_profiles_role_and_tolerates_absence() {
        let directory = std::env::temp_dir().join(format!("restore-roles-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        assert!(crate::tab_order::profile_roles(&directory).is_empty());
        fs::write(
            directory.join("profiles.json"),
            r#"{"schema": "agentctl-profiles/v1", "profiles": {"coordinator": {"harness": "claude", "mode": "interactive", "role": "liaison"}, "worker": {"harness": "claude", "mode": "interactive"}}}"#,
        )
        .unwrap();
        let roles = crate::tab_order::profile_roles(&directory);
        assert_eq!(
            roles.get("coordinator").map(String::as_str),
            Some("liaison")
        );
        assert!(!roles.contains_key("worker"));
        fs::remove_dir_all(&directory).unwrap();
    }

    struct BusyOnceHost {
        status_calls: RefCell<u32>,
    }
    impl Host for BusyOnceHost {
        fn boot_id(&self) -> Result<String> {
            Ok("boot".to_owned())
        }
        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }
        fn now(&self) -> f64 {
            0.0
        }
        fn sleep(&self, _duration: Duration) {}
        fn run(&self, argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
            let joined = argv.join(" ");
            if joined.contains(" status ") {
                let mut calls = self.status_calls.borrow_mut();
                *calls += 1;
                if *calls == 1 {
                    return CommandOutcome {
                        status: Some(3),
                        stdout: String::new(),
                        stderr: "REFUSED: state lock is busy".to_owned(),
                    };
                }
                return CommandOutcome {
                    status: Some(0),
                    stdout:
                        "{\"active\":[{\"slot\":\"s1\",\"generation\":3,\"agent\":\"slot-agent\"}]}"
                            .to_owned(),
                    stderr: String::new(),
                };
            }
            CommandOutcome {
                status: Some(0),
                stdout: "transferred".to_owned(),
                stderr: String::new(),
            }
        }
    }

    #[test]
    fn verify_slot_bind_refuses_a_lane_with_no_project_row() {
        // #2089: a lane recorded under a project with no image row is
        // held, never waved through as not image-backed; a failed row
        // for an image-backed project holds it too, while a successful
        // row listing no slot (a plain worktree) still verifies.
        let host = BusyOnceHost {
            status_calls: RefCell::new(0),
        };
        let agent = SlotAgent {
            name: "beta".to_owned(),
            slot: "slot-b".to_owned(),
            project: PathBuf::from("/projects/b"),
            cwd: None,
            slot_path: None,
            running: true,
            headless: false,
            manager: SlotManager::Found(PathBuf::from("/opt/wrkslots")),
        };
        let missing = verify_slot_bind(&host, &agent, None).unwrap_err();
        assert!(
            missing.contains("no wrkslots image status row"),
            "{missing}"
        );
        let failed =
            json!({"action": "failed", "status": 3, "detail": "boom", "warnings": [], "slots": []});
        let refused = verify_slot_bind(&host, &agent, Some(&failed)).unwrap_err();
        assert!(refused.contains("did not run successfully"), "{refused}");
        let plain = json!({"action": "ran", "status": 0, "warnings": [], "slots": []});
        let verified = verify_slot_bind(&host, &agent, Some(&plain)).unwrap();
        assert_eq!(verified["action"], "verified");
        assert!(
            verified["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("not image-backed"),
            "{verified}"
        );
    }

    #[test]
    fn restore_derives_an_eden_slot_from_its_recorded_slot_path() {
        // #3195: the cwd is the mount outside the project, so the
        // recorded slot path is the only thing naming the slot
        // directory — and only while it carries the slot's name. A
        // stale path inside the project must not make restore probe
        // another directory's `.eden-state` and skip the daemon
        // restart, and a self-referential project heals from the
        // slot directory rather than the mount.
        let root =
            std::env::temp_dir().join(format!("restore-eden-slot-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("project");
        let slot = project.join("worktrees/slots/s1");
        let other = project.join("worktrees/slots/other");
        let mount = root.join("eden-mounts/agent/s1");
        for directory in [&slot, &other, &mount] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(project.join(".wrkslots.yml"), "project\n").unwrap();
        fs::create_dir_all(slot.join(".eden-state")).unwrap();
        let canonical = |path: &Path| fs::canonicalize(path).unwrap();
        let (project, slot, other, mount) = (
            canonical(&project),
            canonical(&slot),
            canonical(&other),
            canonical(&mount),
        );
        let registry = root.join("registry");
        let record_dir = registry.join("agents/worker");
        fs::create_dir_all(&record_dir).unwrap();
        fs::write(
            record_dir.join("agent.json"),
            json!({
                "lifecycle": "running", "slot": "s1",
                "slot_project": slot, "slot_path": slot, "cwd": mount,
            })
            .to_string(),
        )
        .unwrap();
        let config = RestoreConfig::load(&registry).unwrap();
        let agents = slot_agents(
            &registry,
            &["worker".to_owned()],
            &config,
            Some(Path::new("/opt/wrkslots")),
        );
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].project, project, "the heal found the root");
        assert_eq!(agents[0].slot_path.as_deref(), Some(slot.as_path()));
        assert_eq!(agents[0].cwd.as_deref(), Some(mount.as_path()));

        let images = json!({"action": "ran", "status": 0, "warnings": [], "slots": []});
        assert_eq!(
            eden_slot_dir("s1", &[&agents[0]], &images, &project),
            Some(slot.clone())
        );
        let mut stale = agents[0].clone();
        stale.slot_path = Some(other);
        assert_eq!(
            eden_slot_dir("s1", &[&stale], &images, &project),
            None,
            "a path named for another slot names nothing here"
        );
        // With no directory it can derive, restore passes the slot
        // to the verb instead of synthesising a skipped row from the
        // wrong directory's missing `.eden-state`.
        let host = BusyOnceHost {
            status_calls: RefCell::new(0),
        };
        let covered = vec![SlotImageCheck {
            project: project.clone(),
            manager: SlotManager::Found(PathBuf::from("/opt/wrkslots")),
            row: json!({"action": "ran", "project": project, "slots": [], "warnings": []}),
        }];
        let rows = restart_eden_daemons(&host, std::slice::from_ref(&stale), &covered);
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0]["status"], "skipped", "{rows:?}");

        // The bind check names the slot directory it checked, never
        // the mount the lane works in.
        let listed = json!({
            "action": "ran", "status": 0, "warnings": [],
            "slots": [{"slot": "s1", "location": project.join("elsewhere"), "phase": "ready"}],
        });
        let refused = verify_slot_bind(&host, &agents[0], Some(&listed)).unwrap_err();
        assert!(
            refused.contains(&format!("the recorded slot directory {}", slot.display())),
            "{refused}"
        );
        assert!(!refused.contains("working directory"), "{refused}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn eden_refuses_a_slot_recorded_under_no_covered_project() {
        // #2089: a slot whose project has no covered image row is
        // refused and never passed to the verb, which starts processes.
        let host = BusyOnceHost {
            status_calls: RefCell::new(0),
        };
        let agent = SlotAgent {
            name: "beta".to_owned(),
            slot: "slot-b".to_owned(),
            project: PathBuf::from("/projects/b"),
            cwd: None,
            slot_path: None,
            running: true,
            headless: false,
            manager: SlotManager::Found(PathBuf::from("/opt/wrkslots")),
        };
        let covered = vec![SlotImageCheck {
            project: PathBuf::from("/projects/a"),
            manager: SlotManager::Found(PathBuf::from("/opt/wrkslots")),
            row: json!({"action": "ran", "project": "/projects/a", "slots": [], "warnings": []}),
        }];
        let rows = restart_eden_daemons(&host, &[agent], &covered);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "refused");
        assert!(
            rows[0]["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("not among the projects"),
            "{rows:?}"
        );
        assert_eq!(*host.status_calls.borrow(), 0, "the verb was not run");
    }

    #[test]
    fn bind_retries_a_busy_status_lock() {
        let host = BusyOnceHost {
            status_calls: RefCell::new(0),
        };
        let row = bind_slot_owner(
            &host,
            Path::new("/wrkslots"),
            Path::new("/project"),
            "s1",
            "worker",
            4242,
        )
        .unwrap();
        assert_eq!(row["generation"], 3);
        assert_eq!(
            *host.status_calls.borrow(),
            3,
            "busy, the row, and the fresh hold read"
        );
    }

    /// A fake slot manager refusing each command as scripted, then
    /// succeeding; records call counts and the sleeps between attempts.
    struct BindHost {
        status_failures: RefCell<Vec<(Option<i32>, String)>>,
        transfer_failures: RefCell<Vec<(Option<i32>, String)>>,
        calls: RefCell<(u32, u32)>,
        sleeps: RefCell<Vec<Duration>>,
        slot_type: &'static str,
        hold_reason: Option<String>,
        /// The hold each successful status answers, in order, when a
        /// test wants it to move under the bind; the last one repeats.
        status_holds: RefCell<Vec<Option<String>>>,
        /// Refuse every status from this call on, so a read after the
        /// transfer can fail while the one before it stood.
        status_fails_from: Option<u32>,
        unhold_failure: Option<String>,
        commands: RefCell<Vec<String>>,
    }
    impl BindHost {
        fn new(status: &[(Option<i32>, &str)], transfer: &[(Option<i32>, &str)]) -> Self {
            let owned = |rows: &[(Option<i32>, &str)]| {
                rows.iter()
                    .map(|(status, reason)| (*status, (*reason).to_owned()))
                    .collect()
            };
            Self {
                status_failures: RefCell::new(owned(status)),
                transfer_failures: RefCell::new(owned(transfer)),
                calls: RefCell::new((0, 0)),
                sleeps: RefCell::new(Vec::new()),
                slot_type: "agent",
                hold_reason: None,
                status_holds: RefCell::new(Vec::new()),
                status_fails_from: None,
                unhold_failure: None,
                commands: RefCell::new(Vec::new()),
            }
        }
        fn held(mut self, reason: &str) -> Self {
            self.hold_reason = Some(reason.to_owned());
            self
        }
        fn holds(mut self, holds: &[Option<&str>]) -> Self {
            self.status_holds =
                RefCell::new(holds.iter().map(|hold| hold.map(str::to_owned)).collect());
            self
        }
        fn unhold_refuses(mut self, reason: &str) -> Self {
            self.unhold_failure = Some(reason.to_owned());
            self
        }
        fn bind(&self) -> Result<Value> {
            bind_slot_owner(
                self,
                Path::new("/wrkslots"),
                Path::new("/project"),
                "s1",
                "worker",
                4242,
            )
        }
    }
    impl Host for BindHost {
        fn boot_id(&self) -> Result<String> {
            Ok("boot".to_owned())
        }
        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }
        fn now(&self) -> f64 {
            0.0
        }
        fn sleep(&self, duration: Duration) {
            self.sleeps.borrow_mut().push(duration);
        }
        fn run(&self, argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
            let joined = argv.join(" ");
            self.commands.borrow_mut().push(joined.clone());
            if joined.contains(" unhold ") {
                return match &self.unhold_failure {
                    Some(reason) => CommandOutcome {
                        status: Some(3),
                        stdout: String::new(),
                        stderr: reason.clone(),
                    },
                    None => CommandOutcome {
                        status: Some(0),
                        stdout: "unheld".to_owned(),
                        stderr: String::new(),
                    },
                };
            }
            let status = joined.contains(" status ");
            let failures = if status {
                self.calls.borrow_mut().0 += 1;
                &self.status_failures
            } else {
                self.calls.borrow_mut().1 += 1;
                &self.transfer_failures
            };
            if status
                && self
                    .status_fails_from
                    .is_some_and(|from| self.calls.borrow().0 >= from)
            {
                return CommandOutcome {
                    status: Some(3),
                    stdout: String::new(),
                    stderr: "REFUSED: registry is being rebuilt".to_owned(),
                };
            }
            if !failures.borrow().is_empty() {
                let (code, stderr) = failures.borrow_mut().remove(0);
                return CommandOutcome {
                    status: code,
                    stdout: String::new(),
                    stderr,
                };
            }
            CommandOutcome {
                status: Some(0),
                stdout: if status {
                    let mut holds = self.status_holds.borrow_mut();
                    let hold = if holds.len() > 1 {
                        holds.remove(0)
                    } else if let Some(hold) = holds.first() {
                        hold.clone()
                    } else {
                        self.hold_reason.clone()
                    };
                    json!({"active": [{"slot": "s1", "generation": 3, "agent": "slot-agent",
                                       "slot_type": self.slot_type,
                                       "hold_reason": hold}]})
                    .to_string()
                } else {
                    "transferred".to_owned()
                },
                stderr: String::new(),
            }
        }
    }

    #[test]
    fn bind_retries_transient_non_lock_refusals_and_bounds_permanent_ones() {
        // #1604: each loop refusing once transiently still ends bound.
        let host = BindHost::new(
            &[(Some(3), "REFUSED: registry is being rebuilt")],
            &[(Some(3), "REFUSED: owner generation not yet visible")],
        );
        assert_eq!(host.bind().unwrap()["generation"], 3);
        assert_eq!(
            *host.calls.borrow(),
            (3, 2),
            "the fresh hold read is a status too"
        );
        assert_eq!(
            *host.sleeps.borrow(),
            [Duration::from_secs(2), Duration::from_secs(2)]
        );
        // A permanent refusal stops at three attempts, backing off, and
        // carries the last reason for the caller to record owed.
        let host = BindHost::new(
            &[],
            &[
                (Some(3), "REFUSED: slot s1 owner is live"),
                (Some(3), "REFUSED: slot s1 owner is live"),
                (Some(3), "REFUSED: slot s1 owner is live"),
            ],
        );
        let error = host.bind().unwrap_err().to_string();
        assert!(error.contains("slot s1 owner is live"), "{error}");
        assert_eq!(*host.calls.borrow(), (1, 3));
        assert_eq!(
            *host.sleeps.borrow(),
            [Duration::from_secs(2), Duration::from_secs(4)]
        );
        // A busy lock behaves as #786 left it: three attempts, 2 seconds
        // apart, in either loop.
        for host in [
            BindHost::new(&[(Some(3), "REFUSED: state lock is busy"); 3], &[]),
            BindHost::new(&[], &[(Some(3), "REFUSED: config lock is busy"); 3]),
        ] {
            assert!(host.bind().is_err());
            assert_eq!(
                *host.sleeps.borrow(),
                [Duration::from_secs(2), Duration::from_secs(2)]
            );
        }
        // A command that never exited (timeout) is not retried.
        let host = BindHost::new(&[(None, "timed out")], &[]);
        assert!(host.bind().is_err());
        assert_eq!(*host.calls.borrow(), (1, 0));
        assert!(host.sleeps.borrow().is_empty());
    }

    #[test]
    fn bind_moves_nothing_for_a_validate_status_row() {
        // #3132 slot-type-launch, defence in depth: a start already
        // refuses a validate slot, but a record written by hand or by
        // an older pairing can still name one, and this bind is what
        // the start bind, `rebind-slot` and restore all share.
        let mut host = BindHost::new(&[], &[]);
        host.slot_type = "validate";
        let error = host.bind().unwrap_err().to_string();
        assert!(
            error.contains("is a validate slot, and agentctl binds lanes to agent slots only")
                && error.contains("wrkslots run s1 --slot-type validate -- COMMAND"),
            "{error}"
        );
        assert_eq!(*host.calls.borrow(), (1, 0), "no transfer was attempted");
    }

    #[test]
    fn a_successful_bind_drops_restores_reboot_hold_and_no_one_elses() {
        // #3328: this is the one bind every route shares — a wrapper
        // binding a harness it spawned after restore's transfer timed
        // out, `rebind-slot` after a blocked lane is revived by hand, a
        // pane revive's rebind, a fresh start, and restore's own
        // transfer. The slot row names slot-agent, so this also proves
        // the hold is judged by the agentctl name restore held it for.
        let verbs = |host: &BindHost| {
            host.commands
                .borrow()
                .iter()
                .map(|command| {
                    ["status", "transfer-owner", "unhold"]
                        .into_iter()
                        .find(|verb| command.contains(&format!(" {verb} ")))
                        .unwrap_or("?")
                })
                .collect::<Vec<_>>()
        };
        let host = BindHost::new(&[], &[]).held(&reboot_hold_reason("worker"));
        let row = host.bind().unwrap();
        assert_eq!(
            verbs(&host),
            ["status", "transfer-owner", "status", "unhold"]
        );
        assert_eq!(row["agentctl_reboot_hold_unheld"], true, "{row}");
        assert!(
            row["hold_reason"].is_null(),
            "the returned row doesn't invite a second unhold: {row}"
        );

        // A hold somebody else placed, and restore's hold for another
        // lane, aren't this bind's to drop.
        for reason in [
            "operator: keep this slot for the investigation".to_owned(),
            reboot_hold_reason("someone-else"),
        ] {
            let host = BindHost::new(&[], &[]).held(&reason);
            assert_eq!(host.bind().unwrap()["hold_reason"], reason);
            assert_eq!(
                verbs(&host),
                ["status", "transfer-owner", "status"],
                "{reason}"
            );
        }

        // A transfer that refused drops nothing: the lane isn't back.
        let host = BindHost::new(&[], &[(Some(3), "REFUSED: owner is live"); 3])
            .held(&reboot_hold_reason("worker"));
        assert!(host.bind().is_err());
        assert!(!verbs(&host).contains(&"unhold"), "{:?}", host.commands);

        // An unhold that refused is a bind owed rather than a success
        // nobody looks at again, because the callers record an error
        // owed on the record and a success nowhere.
        let host = BindHost::new(&[], &[])
            .held(&reboot_hold_reason("worker"))
            .unhold_refuses("REFUSED: state lock is busy");
        let error = host.bind().unwrap_err().to_string();
        assert!(
            error.contains("reboot hold") && error.contains("state lock is busy"),
            "{error}"
        );
        // Every attempt read the row again first, so a hold that
        // changed hands between attempts would have stood.
        assert_eq!(
            verbs(&host),
            [
                "status",
                "transfer-owner",
                "status",
                "unhold",
                "status",
                "unhold",
                "status",
                "unhold"
            ]
        );

        // The hold moves under the transfer (#3328 review). A bind can
        // spend several 120-second attempts, so the row read before it
        // can't decide what the unhold drops: an operator's hold that
        // replaced restore's stands, a hold somebody already dropped
        // needs nothing, and a reboot hold restore placed in that
        // window still goes.
        let reboot = reboot_hold_reason("worker");
        let operator = "operator: keep this slot for the investigation";
        let host = BindHost::new(&[], &[]).holds(&[Some(&reboot), Some(operator)]);
        assert_eq!(host.bind().unwrap()["hold_reason"], operator);
        assert_eq!(verbs(&host), ["status", "transfer-owner", "status"]);
        let host = BindHost::new(&[], &[]).holds(&[Some(&reboot), None]);
        let row = host.bind().unwrap();
        assert!(row["hold_reason"].is_null(), "{row}");
        assert!(row.get("agentctl_reboot_hold_unheld").is_none(), "{row}");
        assert_eq!(verbs(&host), ["status", "transfer-owner", "status"]);
        let host = BindHost::new(&[], &[]).holds(&[None, Some(&reboot)]);
        assert_eq!(host.bind().unwrap()["agentctl_reboot_hold_unheld"], true);
        assert_eq!(
            verbs(&host),
            ["status", "transfer-owner", "status", "unhold"]
        );

        // A fresh read that won't answer owes the bind, exactly as a
        // refused unhold does: the slot is bound, and nobody would
        // look at its hold again.
        let mut host = BindHost::new(&[], &[]).held(&reboot);
        host.status_fails_from = Some(2);
        let error = host.bind().unwrap_err().to_string();
        assert!(
            error.contains("bound to pid 4242") && error.contains("its hold could not be checked"),
            "{error}"
        );
        assert!(!verbs(&host).contains(&"unhold"), "{:?}", host.commands);
    }

    #[cfg(unix)]
    #[test]
    fn bind_reads_a_large_status_document_with_stderr_noise() {
        use std::os::unix::fs::PermissionsExt;
        // #1322 slot-bind-status-parse: a status document past the old
        // 16 KiB capture tail (and past the 64 KiB pipe buffer) must still
        // bind, with the soak banners on stderr kept out of the parse.
        for target in [20_000usize, 200_000] {
            let directory = std::env::temp_dir().join(format!(
                "restore-big-status-{}-{target}",
                std::process::id()
            ));
            fs::create_dir_all(&directory).unwrap();
            let mut rows = vec![json!({
                "slot": "edone",
                "generation": 7,
                "agent": "mu-edone",
                "owner": {"pid": 4242, "kind": "process"},
            })];
            let mut document = json!({
                "machine": "test",
                "active": rows.clone(),
                "archive": [],
                "holds": [],
            });
            while serde_json::to_string_pretty(&document).unwrap().len() < target {
                rows.push(json!({
                    "slot": format!("filler-{}", rows.len()),
                    "generation": 1,
                    "agent": "filler",
                    "note": "x".repeat(512),
                }));
                document["active"] = json!(rows);
            }
            let payload = serde_json::to_string_pretty(&document).unwrap();
            assert!(
                payload.len() >= target,
                "payload is {} bytes",
                payload.len()
            );
            fs::write(directory.join("status.json"), &payload).unwrap();
            let script = directory.join("wrkslots");
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho '[wrkslots] status: rust (soak)' >&2\necho '[wrkslotsd] rust cache=verified source=test binary=test' >&2\ncase \" $* \" in *\" transfer-owner \"*) echo transferred; exit 0;; esac\ncat \"{}\"\n",
                    directory.join("status.json").display()
                ),
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            let row = bind_slot_owner(&SystemHost, &script, &directory, "edone", "mu-edone", 4242)
                .unwrap();
            assert_eq!(row["generation"], 7);
            assert_eq!(row["agent"], "mu-edone");
            fs::remove_dir_all(&directory).unwrap();
        }
    }

    #[test]
    fn unknown_keys_are_ignored_at_every_level_but_duplicates_are_refused() {
        let directory =
            std::env::temp_dir().join(format!("restore-unknown-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(CONFIG_FILE);
        let load = |text: &str| {
            fs::write(&path, text).unwrap();
            RestoreConfig::load(&directory)
        };
        let config = load(
            r#"{"schema": "agentctl-restore/v1", "units": ["bridge.service"], "zz_future": 1, "a_future": {}}"#,
        )
        .unwrap();
        assert_eq!(config.units, ["bridge.service"]);
        assert_eq!(config.unknown_paths(), ["a_future", "zz_future"]);
        // A key a newer agentctl added inside a timer is read around too (#809
        // chat-bridge-json-forward-compat), and named by its path.
        let config = load(
            r#"{"schema": "agentctl-restore/v1", "timers": [{"unit": "t.timer", "max_age_seconds": 60, "surprise": 1}], "z": 1}"#,
        )
        .unwrap();
        assert_eq!(config.unknown_paths(), ["timers[0].surprise", "z"]);
        for refused in [
            r#"{"schema": "agentctl-restore/v1", "units": ["a.service"], "units": ["b.service"]}"#,
            r#"{"schema": "agentctl-restore/v1", "also_registered": [{"registry": "/r", "name": "a", "name": "b"}]}"#,
            r#"{"schema": "agentctl-restore/v1", "x": 1, "x": 2}"#,
        ] {
            assert!(load(refused).is_err(), "{refused}");
        }
        let error = load(
            "{\"schema\": \"agentctl-restore/v1\",\n \"timers\": [{\"unit\": \"t.timer\", \"max_age_seconds\": \"sixty\"}]}",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("line 2"), "{error}");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn early_units_load_validate_and_join_the_configured_set_once() {
        // #1975 restore-boot-recovery.
        let directory =
            std::env::temp_dir().join(format!("restore-early-units-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(CONFIG_FILE);
        let load = |text: &str| {
            fs::write(&path, text).unwrap();
            RestoreConfig::load(&directory)
        };
        let config = load(
            r#"{"schema": "agentctl-restore/v1", "early_units": ["bridge.service", "watch.service"], "units": ["bridge.service", "late.service"]}"#,
        )
        .unwrap();
        assert_eq!(config.early_units, ["bridge.service", "watch.service"]);
        assert_eq!(
            config.configured_units(),
            ["bridge.service", "watch.service", "late.service"]
        );
        assert!(config.unknown_paths().is_empty());
        for refused in [
            r#"{"schema": "agentctl-restore/v1", "early_units": ["--now"]}"#,
            r#"{"schema": "agentctl-restore/v1", "early_units": "bridge.service"}"#,
            r#"{"schema": "agentctl-restore/v1", "early_units": ["a.service"], "early_units": ["b.service"]}"#,
        ] {
            assert!(load(refused).is_err(), "{refused}");
        }
        let notice = notice_text(
            &json!({
                "boot_id": "boot-a",
                "early_units": [{"unit": "bridge.service", "action": "started"}],
                "units": [{"unit": "late.service", "action": "failed"}],
            }),
            None,
            Path::new("/reports/boot-a.json"),
        );
        assert!(
            notice.contains("Units: bridge.service started; late.service failed."),
            "{notice}"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn scheduled_entries_load_and_are_validated() {
        let directory =
            std::env::temp_dir().join(format!("restore-scheduled-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(CONFIG_FILE);
        let load = |text: &str| {
            fs::write(&path, text).unwrap();
            RestoreConfig::load(&directory)
        };
        let config = load(
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "nightly-backup", "on_calendar": "Mon 06:00", "command": ["/home/me/bin/backup", "--quiet"]}]}"##,
        )
        .unwrap();
        assert_eq!(config.scheduled.len(), 1);
        assert_eq!(config.scheduled[0].name, "nightly-backup");
        assert_eq!(config.scheduled[0].command.len(), 2);
        // #1220: a daily 05:30 in a named timezone, with the turnover
        // entry's timeout, environment, ordering and success codes.
        let config = load(
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "turnover", "on_calendar": "*-*-* 05:30:00 America/New_York", "command": ["/home/me/bin/agentctl", "services", "turnover"], "timeout_start_seconds": 7200, "environment": {"PATH": "/home/me/bin:/usr/bin:/bin", "HOME": "/home/me", "AGENTCTL_AGENT": "turnover-timer"}, "after": ["au-mirror-sync.service"], "success_exit_status": [0, 74]}]}"##,
        )
        .unwrap();
        assert_eq!(
            config.scheduled[0].on_calendar,
            "*-*-* 05:30:00 America/New_York"
        );
        assert_eq!(config.scheduled[0].timeout_start_seconds, Some(7200));
        assert_eq!(config.scheduled[0].after, ["au-mirror-sync.service"]);
        assert!(load(
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily", "command": ["/bin/true"], "timeout_start_seconds": 0}]}"##,
        )
        .is_err());
        for refused in [
            // A duplicate name would render one pair over another.
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily", "command": ["/bin/true"]}, {"name": "a", "on_calendar": "hourly", "command": ["/bin/true"]}]}"##,
            // A schedule is one literal calendar line, never a command separator.
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily; rm -rf /", "command": ["/bin/true"]}]}"##,
            // The program must be absolute so the unit does not depend on PATH.
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily", "command": ["true"]}]}"##,
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily", "command": []}]}"##,
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "Bad Name", "on_calendar": "daily", "command": ["/bin/true"]}]}"##,
        ] {
            assert!(load(refused).is_err(), "{refused}");
        }
        // A key a newer agentctl added inside an entry is read around and named, as in the rest
        // of the file (#809 chat-bridge-json-forward-compat).
        let config = load(
            r##"{"schema": "agentctl-restore/v1", "scheduled": [{"name": "a", "on_calendar": "daily", "command": ["/bin/true"], "surprise": 1}]}"##,
        )
        .unwrap();
        assert_eq!(config.unknown_paths(), ["scheduled[0].surprise"]);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn daily_turnover_guard_names_every_way_the_pair_is_not_running() {
        // #3072: entry and pair judged together, the inert copied pair
        // included, and silence for a registry that owns neither.
        use crate::units::{DAILY_TURNOVER_SERVICE, DAILY_TURNOVER_TIMER};
        struct DailyHost {
            states: RefCell<BTreeMap<String, Option<BTreeMap<String, String>>>>,
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl Host for DailyHost {
            fn boot_id(&self) -> Result<String> {
                Ok("boot".to_owned())
            }
            fn boot_time(&self) -> Option<u64> {
                Some(0)
            }
            fn now(&self) -> f64 {
                2_000_000_000.0
            }
            fn sleep(&self, _duration: Duration) {}
            fn run(&self, argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
                self.calls.borrow_mut().push(argv.to_vec());
                match self.states.borrow().get(&argv[3]) {
                    Some(Some(state)) => CommandOutcome {
                        status: Some(0),
                        stdout: state
                            .iter()
                            .map(|(key, value)| format!("{key}={value}\n"))
                            .collect(),
                        stderr: String::new(),
                    },
                    _ => CommandOutcome {
                        status: Some(1),
                        stdout: String::new(),
                        stderr: "no user manager".to_owned(),
                    },
                }
            }
        }
        let directory = std::env::temp_dir().join(format!(
            "restore-daily-turnover-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = directory.join("registry");
        let units = directory.join("units");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(&units).unwrap();
        let entry = |named: &Path| ScheduledUnit {
            name: "turnover".to_owned(),
            on_calendar: "*-*-* 05:30:00 America/New_York".to_owned(),
            command: [
                "/home/me/.local/bin/agentctl",
                "--registry",
                &named.display().to_string(),
                "services",
                "turnover",
                "--notify",
                "/home/me/.local/bin/agentctl services turnover-notify",
            ]
            .iter()
            .map(|word| word.to_string())
            .collect(),
            timeout_start_seconds: Some(7200),
            environment: BTreeMap::new(),
            after: Vec::new(),
            success_exit_status: vec![0, 74],
            unknown: Default::default(),
        };
        // The entry on disk, as a pass now reads it: `Some` writes
        // `restore.json` whole, `None` removes it.
        let write_config = |held: Option<&ScheduledUnit>| match held {
            Some(entry) => fs::write(
                registry.join(CONFIG_FILE),
                json!({
                    "schema": CONFIG_SCHEMA,
                    "scheduled": [{
                        "name": entry.name,
                        "on_calendar": entry.on_calendar,
                        "command": entry.command,
                        "timeout_start_seconds": entry.timeout_start_seconds,
                        "environment": entry.environment,
                        "after": entry.after,
                        "success_exit_status": entry.success_exit_status,
                    }],
                })
                .to_string(),
            )
            .unwrap(),
            None => {
                let _ = fs::remove_file(registry.join(CONFIG_FILE));
            }
        };
        write_config(Some(&entry(&registry)));
        let install = |named: &Path, host: &str| {
            for (name, contents) in crate::units::rendered_scheduled(&entry(named), host).unwrap() {
                fs::write(units.join(name), contents).unwrap();
            }
        };
        let state = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let healthy_timer = |unit_file: &str, active: &str, next: &str| {
            state(&[
                ("LoadState", "loaded"),
                ("ActiveState", active),
                ("SubState", "waiting"),
                ("UnitFileState", unit_file),
                (
                    "FragmentPath",
                    &units.join(DAILY_TURNOVER_TIMER).display().to_string(),
                ),
                ("NextElapseUSecRealtime", next),
                ("LastTriggerUSec", "@1999990000"),
            ])
        };
        let healthy_service = |result: &str, status: &str| {
            state(&[
                ("LoadState", "loaded"),
                ("ActiveState", "inactive"),
                ("SubState", "dead"),
                ("UnitFileState", "static"),
                (
                    "FragmentPath",
                    &units.join(DAILY_TURNOVER_SERVICE).display().to_string(),
                ),
                ("Result", result),
                ("ExecMainStatus", status),
            ])
        };
        let host = DailyHost {
            states: RefCell::new(BTreeMap::new()),
            calls: RefCell::new(Vec::new()),
        };
        let set = |timer: Option<BTreeMap<String, String>>,
                   service: Option<BTreeMap<String, String>>| {
            *host.states.borrow_mut() = BTreeMap::from([
                (DAILY_TURNOVER_TIMER.to_owned(), timer),
                (DAILY_TURNOVER_SERVICE.to_owned(), service),
            ]);
        };
        // No source-age bound (#3083): the pair's row alone, and the
        // show-only assertion below proves no Git probe ran for it.
        let row = || {
            daily_turnover_findings(&host, &registry, Some("host-one.example"), None)
                .into_iter()
                .next()
        };
        let detail = |row: &Value| row["detail"].as_str().unwrap().to_owned();

        install(&registry, "host-one.example");
        set(
            Some(healthy_timer("enabled", "active", "@2000003600")),
            Some(healthy_service("success", "0")),
        );
        let healthy = row().unwrap();
        assert_eq!(healthy["ok"], true, "{healthy}");
        assert!(
            detail(&healthy).contains("05:30:00 America/New_York"),
            "{healthy}"
        );

        // A reinstall while the watch runs (#3072 follow-up): the entry
        // and both files move together -- a new hour in the timer, an
        // exclusion window in the service command -- and the next pass
        // of the same watch judges the entry as written. The startup
        // snapshot called this correct pair drift in both files, which
        // the byte comparison here proves it would: neither file still
        // equals the old entry's render.
        let mut moved = entry(&registry);
        moved.on_calendar = "*-*-* 03:30:00 America/New_York".to_owned();
        moved.command.insert(5, "--exclude-window".to_owned());
        moved
            .command
            .insert(6, "07:00-09:00 America/New_York".to_owned());
        let before =
            crate::units::rendered_scheduled(&entry(&registry), "host-one.example").unwrap();
        let after = crate::units::rendered_scheduled(&moved, "host-one.example").unwrap();
        assert!(
            before
                .iter()
                .zip(&after)
                .all(|((_, old), (_, new))| old != new),
            "both files must differ, or the case proves nothing"
        );
        write_config(Some(&moved));
        for (name, contents) in &after {
            fs::write(units.join(name), contents).unwrap();
        }
        let reinstalled = row().unwrap();
        assert_eq!(reinstalled["ok"], true, "{reinstalled}");
        assert!(
            detail(&reinstalled).contains("03:30:00 America/New_York"),
            "{reinstalled}"
        );

        // Absent, disabled and inactive, no next elapse, a failed last
        // run, and drift on disk each fail by name.
        let absent = |keys: &[&str]| {
            state(
                &keys
                    .iter()
                    .map(|key| {
                        (
                            *key,
                            match *key {
                                "LoadState" => "not-found",
                                "ActiveState" => "inactive",
                                "SubState" => "dead",
                                "Result" => "success",
                                _ => "",
                            },
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        set(
            Some(absent(&DAILY_TIMER_KEYS)),
            Some(absent(&DAILY_SERVICE_KEYS)),
        );
        let missing = row().unwrap();
        assert_eq!(missing["ok"], false, "{missing}");
        assert!(
            detail(&missing).contains("service is not loaded"),
            "{missing}"
        );
        assert!(
            detail(&missing).contains("timer is not loaded"),
            "{missing}"
        );
        assert!(
            detail(&missing).contains("--scheduled --force"),
            "{missing}"
        );
        for (timer, service, needle) in [
            (
                healthy_timer("disabled", "inactive", ""),
                healthy_service("success", "0"),
                "not enabled (UnitFileState=disabled)",
            ),
            (
                healthy_timer("enabled", "active", ""),
                healthy_service("success", "0"),
                "never fire again",
            ),
            (
                healthy_timer("enabled", "active", "@2000003600"),
                healthy_service("exit-code", "75"),
                "failed on its last run (Result=exit-code, exit status 75)",
            ),
        ] {
            set(Some(timer), Some(service));
            let failing = row().unwrap();
            assert_eq!(failing["ok"], false, "{failing}");
            assert!(detail(&failing).contains(needle), "{failing}");
        }
        set(
            Some(healthy_timer("enabled", "active", "@2000003600")),
            Some(healthy_service("success", "0")),
        );
        let timer_path = units.join(DAILY_TURNOVER_TIMER);
        fs::write(
            &timer_path,
            format!(
                "{}# a hand edit\n",
                fs::read_to_string(&timer_path).unwrap()
            ),
        )
        .unwrap();
        let drifted = row().unwrap();
        assert_eq!(drifted["ok"], false, "{drifted}");
        assert!(
            detail(&drifted).contains("differs from the scheduled"),
            "{drifted}"
        );
        // No answer is could-not-check, never a failure or a repair.
        set(None, None);
        let unchecked = row().unwrap();
        assert_eq!(unchecked["ok"], Value::Null, "{unchecked}");
        assert_eq!(unchecked["warning"], "could-not-check", "{unchecked}");
        // A `restore.json` broken after startup is could-not-check by
        // name, never the entry it held before and never silence.
        fs::write(registry.join(CONFIG_FILE), "{").unwrap();
        let broken = row().unwrap();
        assert_eq!(broken["ok"], Value::Null, "{broken}");
        assert_eq!(broken["warning"], "could-not-check", "{broken}");
        assert!(
            detail(&broken).contains("scheduled turnover entry cannot be read")
                && detail(&broken).contains(CONFIG_FILE),
            "{broken}"
        );

        // The incident: no entry, and this registry's pair bound to the
        // old host, disabled and inactive. Removing the entry is read
        // fresh too, as the reinstall above was.
        write_config(None);
        install(&registry, "host-old.example");
        set(
            Some(healthy_timer("disabled", "inactive", "")),
            Some(healthy_service("success", "0")),
        );
        let inert = row().unwrap();
        assert_eq!(inert["ok"], false, "{inert}");
        for needle in [
            "names no scheduled \"turnover\" entry",
            "ConditionHost=host-old.example and this host is host-one.example",
            "inert here",
            "not enabled",
            "--daily-turnover --from A-CHECKOUT-OR-MIRROR-KEPT-CURRENT",
            "enable --now agentctl-scheduled-turnover.timer",
        ] {
            assert!(detail(&inert).contains(needle), "{needle}: {inert}");
        }
        // Another registry's pair, no pair, and no user manager are
        // all silence for a registry that scheduled nothing.
        install(&directory.join("other"), "host-old.example");
        assert_eq!(row(), None);
        set(
            Some(absent(&DAILY_TIMER_KEYS)),
            Some(absent(&DAILY_SERVICE_KEYS)),
        );
        assert_eq!(row(), None);
        set(None, None);
        assert_eq!(row(), None);
        // Report-only: every command any case above ran was a show.
        assert!(
            host.calls
                .borrow()
                .iter()
                .all(|argv| argv.get(2).map(String::as_str) == Some("show")),
            "{:?}",
            host.calls.borrow()
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn daily_turnover_source_age_judges_only_the_candidate_the_entry_names() {
        // #3083: a scripted clock and one scripted Git answer, so the
        // boundary is exact and no repository, feed or unit is touched.
        struct SourceHost {
            outcome: RefCell<CommandOutcome>,
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl Host for SourceHost {
            fn boot_id(&self) -> Result<String> {
                Ok("boot".to_owned())
            }
            fn boot_time(&self) -> Option<u64> {
                Some(0)
            }
            fn now(&self) -> f64 {
                2_000_000_000.0
            }
            fn sleep(&self, _duration: Duration) {}
            fn run(&self, argv: &[String], _cwd: Option<&Path>, _t: Duration) -> CommandOutcome {
                self.calls.borrow_mut().push(argv.to_vec());
                self.outcome.borrow().clone()
            }
        }
        let host = SourceHost {
            outcome: RefCell::new(CommandOutcome::default()),
            calls: RefCell::new(Vec::new()),
        };
        let entry = |command: &[&str]| ScheduledUnit {
            name: "turnover".to_owned(),
            on_calendar: "daily".to_owned(),
            command: command.iter().map(|word| word.to_string()).collect(),
            timeout_start_seconds: None,
            environment: BTreeMap::new(),
            after: Vec::new(),
            success_exit_status: Vec::new(),
            unknown: Default::default(),
        };
        let answer = |status: Option<i32>, stdout: &str, stderr: &str| {
            *host.outcome.borrow_mut() = CommandOutcome {
                status,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            };
        };
        let row = |command: &[&str]| daily_turnover_source_finding(&host, &entry(command), 86_400);
        let detail = |row: &Value| row["detail"].as_str().unwrap().to_owned();
        let commit = "0123456789abcdef0123456789abcdef01234567";
        // The installed shape, exclusion window and all: the notify
        // value is one argument, so the --from inside it is no source.
        let installed = [
            "/home/me/.local/bin/agentctl",
            "--registry",
            "/home/me/.agentctl",
            "services",
            "turnover",
            "--from",
            "/home/me/mirror.git",
            "--revision",
            "main",
            "--exclude-window",
            "07:00-09:00 America/New_York",
            "--notify",
            "/home/me/.local/bin/agentctl services turnover-notify --from /wrong",
        ];
        // Exactly at the bound passes, as a timer's max_age does.
        answer(Some(0), &format!("{commit} 1999913600\n"), "");
        let boundary = row(&installed);
        assert_eq!(boundary["check"], "daily-turnover-source", "{boundary}");
        assert_eq!(
            boundary["subject"], "agentctl-scheduled-turnover.timer",
            "{boundary}"
        );
        assert_eq!(boundary["ok"], true, "{boundary}");
        assert_eq!(boundary["repair"], Value::Null, "{boundary}");
        assert_eq!(
            detail(&boundary),
            format!(
                "/home/me/mirror.git at main is {commit} (committer time 1999913600, \
                 age 86400 seconds, max 86400 seconds)"
            )
        );
        assert_eq!(
            *host.calls.borrow(),
            vec![strings(&[
                "git",
                "-C",
                "/home/me/mirror.git",
                "log",
                "-1",
                "--no-show-signature",
                "--format=%H %ct",
                "main^{commit}",
            ])],
            "one read-only probe, never a fetch or a pull"
        );
        // One second older is the frozen feed: failing, naming both
        // remedies, because the watch cannot tell a quiet repository.
        answer(Some(0), &format!("{commit} 1999913599\n"), "");
        let stale = row(&installed);
        assert_eq!(stale["ok"], false, "{stale}");
        assert_eq!(stale["repair"], Value::Null, "{stale}");
        for needle in [
            "age 86401 seconds, max 86400 seconds",
            "check the host feed or pull that keeps /home/me/mirror.git current",
            "a quiet repository looks the same",
            "daily_turnover_source_max_age_seconds",
        ] {
            assert!(detail(&stale).contains(needle), "{needle}: {stale}");
        }
        // A future committer time passes: no skew bound is invented.
        answer(Some(0), &format!("{commit} 2000003600\n"), "");
        let future = row(&installed);
        assert_eq!(future["ok"], true, "{future}");
        assert!(detail(&future).contains("age -3600 seconds"), "{future}");

        // Either spelling, and turnover's own HEAD where no revision
        // is named, never an assumed main.
        for (command, revision) in [
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from=/home/me/mirror.git",
                ][..],
                "HEAD^{commit}",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from=/home/me/mirror.git",
                    "--revision=release",
                ][..],
                "release^{commit}",
            ),
        ] {
            host.calls.borrow_mut().clear();
            assert_eq!(row(command)["ok"], true);
            assert_eq!(
                host.calls.borrow()[0].last().map(String::as_str),
                Some(revision)
            );
        }
        // A source Git cannot answer for is could-not-check, whatever
        // the failure: no age was judged, and nothing is repaired.
        for (status, stdout, stderr, needle) in [
            (
                Some(128),
                String::new(),
                "fatal: cannot change to '/home/me/mirror.git'",
                "fatal: cannot change to",
            ),
            (
                None,
                String::new(),
                "git did not finish within 30s",
                "did not finish",
            ),
            (
                Some(0),
                "main 1999913600\n".to_owned(),
                "",
                "named no one commit",
            ),
            (
                Some(0),
                format!("{commit} not-a-time\n"),
                "",
                "named no one commit",
            ),
            (
                Some(0),
                format!("{commit} 1999913600 extra\n"),
                "",
                "named no one commit",
            ),
        ] {
            answer(status, &stdout, stderr);
            let unjudged = row(&installed);
            assert_eq!(unjudged["ok"], Value::Null, "{unjudged}");
            assert_eq!(unjudged["warning"], "could-not-check", "{unjudged}");
            assert!(detail(&unjudged).contains(needle), "{needle}: {unjudged}");
        }
        // A command naming no one candidate runs no Git at all.
        for (command, needle) in [
            (
                &["/home/me/bin/turnover", "--from", "/home/me/mirror.git"][..],
                "does not name one `services turnover`",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "--root",
                    "/home/me/root",
                    "turnover",
                    "--from",
                    "/home/me/mirror.git",
                ][..],
                "does not name one `services turnover`",
            ),
            (
                &["/bin/agentctl", "services", "turnover"][..],
                "names no --from",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from",
                    "mirror.git",
                ][..],
                "is not an absolute path",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from",
                    "/home/me/mirror.git",
                    "--from=/home/me/other.git",
                ][..],
                "names --from twice",
            ),
            (
                &["/bin/agentctl", "services", "turnover", "--from"][..],
                "--from names no value",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from",
                    "/home/me/mirror.git",
                    "--revision",
                    "--help",
                ][..],
                "names no revision",
            ),
            (
                &[
                    "/bin/agentctl",
                    "services",
                    "turnover",
                    "--from",
                    "/home/me/mirror.git",
                    "--revision=",
                ][..],
                "names no revision",
            ),
        ] {
            host.calls.borrow_mut().clear();
            let unjudged = row(command);
            assert_eq!(unjudged["ok"], Value::Null, "{command:?}: {unjudged}");
            assert_eq!(unjudged["warning"], "could-not-check", "{unjudged}");
            assert!(detail(&unjudged).contains(needle), "{needle}: {unjudged}");
            assert!(host.calls.borrow().is_empty(), "{command:?}");
        }
    }

    #[test]
    fn daily_turnover_source_max_age_is_an_opt_in_watch_setting() {
        // #3083: absent judges nothing, because no default tells a
        // frozen feed from a quiet repository. Named, it is a watch
        // setting like the others: watch.json is its home, restore.json
        // still works, both files refuse, and the migration moves it.
        let dir = std::env::temp_dir().join(format!(
            "turnover-source-age-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            RestoreConfig::load_for_watch(&dir)
                .unwrap()
                .daily_turnover_source_max_age_seconds,
            None
        );
        let key = "daily_turnover_source_max_age_seconds";
        fs::write(
            dir.join(WATCH_CONFIG_FILE),
            format!(r#"{{"schema":"agentctl-watch/v1","{key}":86400}}"#),
        )
        .unwrap();
        assert_eq!(
            RestoreConfig::load_for_watch(&dir)
                .unwrap()
                .daily_turnover_source_max_age_seconds,
            Some(86_400)
        );
        for (file, document) in [
            (
                WATCH_CONFIG_FILE,
                format!(r#"{{"schema":"agentctl-watch/v1","{key}":0}}"#),
            ),
            (
                CONFIG_FILE,
                format!(r#"{{"schema":"agentctl-restore/v1","{key}":0}}"#),
            ),
        ] {
            let _ = fs::remove_file(dir.join(WATCH_CONFIG_FILE));
            let _ = fs::remove_file(dir.join(CONFIG_FILE));
            fs::write(dir.join(file), document).unwrap();
            let error = RestoreConfig::load_for_watch(&dir).unwrap_err().to_string();
            assert!(
                error.contains(key) && error.contains("positive"),
                "{file}: {error}"
            );
        }
        let _ = fs::remove_file(dir.join(WATCH_CONFIG_FILE));
        fs::write(
            dir.join(CONFIG_FILE),
            format!(r#"{{"schema":"agentctl-restore/v1","{key}":172800}}"#),
        )
        .unwrap();
        assert_eq!(
            RestoreConfig::load_for_watch(&dir)
                .unwrap()
                .daily_turnover_source_max_age_seconds,
            Some(172_800)
        );
        fs::write(
            dir.join(WATCH_CONFIG_FILE),
            format!(r#"{{"schema":"agentctl-watch/v1","{key}":172800}}"#),
        )
        .unwrap();
        let error = RestoreConfig::load_for_watch(&dir).unwrap_err().to_string();
        assert!(error.contains("set in both"), "{error}");
        fs::remove_file(dir.join(WATCH_CONFIG_FILE)).unwrap();
        let moved = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(moved["moved"], json!([key]), "{moved}");
        assert!(fs::read_to_string(dir.join(WATCH_CONFIG_FILE))
            .unwrap()
            .contains(key));
        assert!(!fs::read_to_string(dir.join(CONFIG_FILE))
            .unwrap()
            .contains(key));
        assert_eq!(
            RestoreConfig::load_for_watch(&dir)
                .unwrap()
                .daily_turnover_source_max_age_seconds,
            Some(172_800)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_json_loads_precedence_conflict_and_fallback() {
        let dir = std::env::temp_dir().join(format!("watch-json-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Fallback: settings only in restore.json.
        fs::write(dir.join("restore.json"), r#"{"schema":"agentctl-restore/v1","coordinator":"coordinator","herdr_unit":"a.service","timers":[{"unit":"t.timer","max_age_seconds":60}],"duties":{"notify":false}}"#).unwrap();
        let cfg = RestoreConfig::load_for_watch(&dir).unwrap();
        assert_eq!(cfg.herdr_unit.as_deref(), Some("a.service"));
        assert!(!cfg.duties.notify && cfg.duties.unit_repair);
        assert_eq!(
            RestoreConfig::load(&dir).unwrap().herdr_unit.as_deref(),
            Some("a.service")
        );
        // Precedence: watch.json disjoint keys win; restore keys stay.
        fs::write(dir.join("watch.json"), r#"{"schema":"agentctl-watch/v1","bare_shell_grace_seconds":7,"close_bare_shells":false}"#).unwrap();
        let cfg = RestoreConfig::load_for_watch(&dir).unwrap();
        assert_eq!(cfg.bare_shell_grace_seconds, 7);
        assert!(!cfg.close_bare_shells);
        assert_eq!(
            cfg.herdr_unit.as_deref(),
            Some("a.service"),
            "restore fallback per key"
        );
        // The plain load is restore.json alone; the commands above
        // take the effective one.
        assert_eq!(
            RestoreConfig::load(&dir).unwrap().bare_shell_grace_seconds,
            600
        );
        // Both-files refusal naming both paths.
        fs::write(
            dir.join("watch.json"),
            r#"{"schema":"agentctl-watch/v1","herdr_unit":"b.service"}"#,
        )
        .unwrap();
        let err = RestoreConfig::load_for_watch(&dir).unwrap_err().to_string();
        assert!(
            err.contains("watch.json")
                && err.contains("restore.json")
                && err.contains("herdr_unit"),
            "{err}"
        );
        // Unknown duty refused in either file; unknown flag refused.
        fs::remove_file(dir.join("watch.json")).unwrap();
        fs::write(
            dir.join("restore.json"),
            r#"{"schema":"agentctl-restore/v1","duties":{"bogus":true}}"#,
        )
        .unwrap();
        assert!(RestoreConfig::load(&dir)
            .unwrap_err()
            .to_string()
            .contains("bogus"));
        fs::write(
            dir.join("restore.json"),
            r#"{"schema":"agentctl-restore/v1"}"#,
        )
        .unwrap();
        fs::write(
            dir.join("watch.json"),
            r#"{"schema":"agentctl-watch/v1","duties":{"nope":false}}"#,
        )
        .unwrap();
        assert!(RestoreConfig::load_for_watch(&dir)
            .unwrap_err()
            .to_string()
            .contains("nope"));
        assert!(parse_duty_override("bogus=off").is_err());
        assert!(parse_duty_override("unit_repair=maybe").is_err());
        assert_eq!(
            parse_duty_override("unit_repair=off").unwrap(),
            ("unit_repair".to_owned(), false)
        );
        let mut duties = WatchDuties::default();
        duties.apply_override("unit_repair=off").unwrap();
        assert!(!duties.unit_repair && duties.notify);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pipe_or_a_dangling_link_at_a_config_file_refuses_instead_of_hanging() {
        // The driver's preparation loads these files before `team
        // act` reads its ledger, and only the error is held back
        // (#3437 review), so a plain read of a pipe at restore.json
        // blocked an enqueue, a terminal replay and even the
        // invalid-id refusal. Asking which watch keys a file held
        // was a second plain read of both, which is why the loader
        // reads each file once now. Absence alone stays empty, and
        // a link to a regular file still works, as it always has.
        let dir = std::env::temp_dir().join(format!(
            "config-pipe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        assert!(RestoreConfig::load(&dir).unwrap().coordinator.is_none());
        let pipe = |path: &Path| {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: the name is a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        };
        for file in [CONFIG_FILE, WATCH_CONFIG_FILE] {
            let path = dir.join(file);
            pipe(&path);
            let error = RestoreConfig::load_for_watch(&dir)
                .err()
                .unwrap_or_else(|| panic!("a pipe at {file} loaded"))
                .to_string();
            assert!(
                error.contains(file) && error.contains("not a regular file"),
                "{file}: {error}"
            );
            assert!(
                migrate_watch_settings(&dir, false).is_err(),
                "the migration hung or guessed past a pipe at {file}"
            );
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(dir.join("gone"), &path).unwrap();
            assert!(
                RestoreConfig::load_for_watch(&dir).is_err(),
                "a dangling link at {file} read as absent"
            );
            fs::remove_file(&path).unwrap();
        }
        // The plain load answers on the same terms, and a regular
        // file behind a link is still a configuration.
        let path = dir.join(CONFIG_FILE);
        pipe(&path);
        assert!(RestoreConfig::load(&dir).is_err());
        fs::remove_file(&path).unwrap();
        let aside = dir.join("restore-aside.json");
        fs::write(
            &aside,
            r#"{"schema":"agentctl-restore/v1","coordinator":"lead"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&aside, &path).unwrap();
        assert_eq!(
            RestoreConfig::load(&dir).unwrap().coordinator.as_deref(),
            Some("lead")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn watch_migration_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "watch-settings-migration-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn watch_settings_migration_previews_moves_backs_up_and_reruns() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = watch_migration_dir("move");
        let restore = r#"{"schema":"agentctl-restore/v1","coordinator":"coordinator","early_units":["early.service"],"units":["late.service"],"startup_delay_seconds":3,"future_restore":{"keep":[1,2]},"duties":{"tab_hygiene":false,"notify":false},"herdr_unit":"herdr-server.service","timers":[{"unit":"health.timer","max_age_seconds":60,"repair_stopped":true,"future":{"keep":1}}],"bare_shell_grace_seconds":7,"close_bare_shells":false,"daily_turnover_source_max_age_seconds":86400}"#;
        fs::write(dir.join("restore.json"), restore).unwrap();

        let preview = migrate_watch_settings(&dir, false).unwrap();
        assert_eq!(preview["apply"], false);
        assert_eq!(preview["would_move"], json!(WATCH_KEYS));
        assert_eq!(preview["would_remove_duplicates"], json!([]));
        assert_eq!(preview["backup"], Value::Null);
        assert_eq!(
            preview["source"],
            dir.join("restore.json").display().to_string()
        );
        assert_eq!(
            preview["destination"],
            dir.join("watch.json").display().to_string()
        );
        assert_eq!(
            fs::read_to_string(dir.join("restore.json")).unwrap(),
            restore
        );
        assert!(!dir.join("watch.json").exists());
        assert!(!dir.join("backups").exists());

        let applied = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(applied["apply"], true);
        assert_eq!(applied["moved"], json!(WATCH_KEYS));
        assert_eq!(applied["duplicates_removed"], json!([]));
        let backup = PathBuf::from(applied["backup"].as_str().unwrap());
        assert_eq!(backup.parent().unwrap(), dir.join("backups"));
        assert_eq!(
            fs::read_to_string(backup.join("restore.json")).unwrap(),
            restore,
            "the backup holds the original bytes"
        );
        assert!(!backup.join("watch.json").exists());
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(backup.join("restore.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // Raw values move: a partial duties object is not expanded to
        // defaults and a timer key this build does not know is kept.
        let watch: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("watch.json")).unwrap()).unwrap();
        assert_eq!(
            watch,
            json!({
                "schema": "agentctl-watch/v1",
                "duties": {"tab_hygiene": false, "notify": false},
                "herdr_unit": "herdr-server.service",
                "timers": [{"unit": "health.timer", "max_age_seconds": 60,
                            "repair_stopped": true, "future": {"keep": 1}}],
                "bare_shell_grace_seconds": 7,
                "close_bare_shells": false,
                "daily_turnover_source_max_age_seconds": 86400,
            })
        );
        let trimmed: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("restore.json")).unwrap()).unwrap();
        assert_eq!(
            trimmed,
            json!({
                "schema": "agentctl-restore/v1",
                "coordinator": "coordinator",
                "early_units": ["early.service"],
                "units": ["late.service"],
                "startup_delay_seconds": 3,
                "future_restore": {"keep": [1, 2]},
            }),
            "every other restore key, known or not, stays"
        );
        let effective = RestoreConfig::load_for_watch(&dir).unwrap();
        assert!(!effective.duties.tab_hygiene && !effective.duties.notify);
        assert_eq!(
            effective.herdr_unit.as_deref(),
            Some("herdr-server.service")
        );
        assert_eq!(effective.timers.len(), 1);
        assert_eq!(effective.bare_shell_grace_seconds, 7);
        assert!(!effective.close_bare_shells);
        assert_eq!(
            effective.daily_turnover_source_max_age_seconds,
            Some(86_400)
        );

        let restore_bytes = fs::read(dir.join("restore.json")).unwrap();
        let watch_bytes = fs::read(dir.join("watch.json")).unwrap();
        let again = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(again["moved"], json!([]));
        assert_eq!(again["duplicates_removed"], json!([]));
        assert_eq!(again["backup"], Value::Null);
        assert_eq!(fs::read(dir.join("restore.json")).unwrap(), restore_bytes);
        assert_eq!(fs::read(dir.join("watch.json")).unwrap(), watch_bytes);
        assert_eq!(fs::read_dir(dir.join("backups")).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watch_settings_migration_keeps_disjoint_and_drops_identical_copies() {
        let dir = watch_migration_dir("disjoint");
        let restore = r#"{"schema":"agentctl-restore/v1","units":["late.service"],"herdr_unit":"a.service","bare_shell_grace_seconds":9}"#;
        let watch =
            r#"{"schema":"agentctl-watch/v1","herdr_unit":"a.service","close_bare_shells":false}"#;
        fs::write(dir.join("restore.json"), restore).unwrap();
        fs::write(dir.join("watch.json"), watch).unwrap();
        let preview = migrate_watch_settings(&dir, false).unwrap();
        assert_eq!(preview["would_move"], json!(["bare_shell_grace_seconds"]));
        assert_eq!(preview["would_remove_duplicates"], json!(["herdr_unit"]));
        let applied = migrate_watch_settings(&dir, true).unwrap();
        let backup = PathBuf::from(applied["backup"].as_str().unwrap());
        assert_eq!(
            fs::read_to_string(backup.join("restore.json")).unwrap(),
            restore
        );
        assert_eq!(
            fs::read_to_string(backup.join("watch.json")).unwrap(),
            watch
        );
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(dir.join("watch.json")).unwrap())
                .unwrap(),
            json!({"schema": "agentctl-watch/v1", "herdr_unit": "a.service",
                   "close_bare_shells": false, "bare_shell_grace_seconds": 9})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(dir.join("restore.json")).unwrap())
                .unwrap(),
            json!({"schema": "agentctl-restore/v1", "units": ["late.service"]})
        );
        fs::remove_dir_all(&dir).unwrap();

        // The crash window: watch.json was written and restore.json was
        // not yet trimmed, so every key stands in both files with one
        // value. A rerun finishes it without rewriting watch.json.
        let dir = watch_migration_dir("crash");
        fs::write(
            dir.join("restore.json"),
            r#"{"schema":"agentctl-restore/v1","herdr_unit":"a.service"}"#,
        )
        .unwrap();
        let watch = "{ \"schema\": \"agentctl-watch/v1\", \"herdr_unit\": \"a.service\" }\n";
        fs::write(dir.join("watch.json"), watch).unwrap();
        let applied = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(applied["moved"], json!([]));
        assert_eq!(applied["duplicates_removed"], json!(["herdr_unit"]));
        assert_eq!(fs::read_to_string(dir.join("watch.json")).unwrap(), watch);
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(dir.join("restore.json")).unwrap())
                .unwrap(),
            json!({"schema": "agentctl-restore/v1"})
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watch_settings_migration_refusals_change_nothing() {
        let herdr = r#"{"schema":"agentctl-restore/v1","herdr_unit":"a.service"}"#;
        // (label, restore.json, watch.json, a word the refusal names)
        let cases: &[(&str, &str, Option<&str>, &str)] = &[
            (
                "differing",
                herdr,
                Some(r#"{"schema":"agentctl-watch/v1","herdr_unit":"b.service"}"#),
                "herdr_unit",
            ),
            ("corrupt-watch", herdr, Some("{not json"), "watch.json"),
            (
                "watch-schema",
                herdr,
                Some(r#"{"schema":"nope/v9"}"#),
                "agentctl-watch/v1",
            ),
            (
                "watch-unknown",
                herdr,
                Some(r#"{"schema":"agentctl-watch/v1","surprise":1}"#),
                "surprise",
            ),
            (
                "watch-duty",
                herdr,
                Some(r#"{"schema":"agentctl-watch/v1","duties":{"nope":false}}"#),
                "nope",
            ),
            (
                "watch-unit",
                r#"{"schema":"agentctl-restore/v1","duties":{"notify":false}}"#,
                Some(r#"{"schema":"agentctl-watch/v1","herdr_unit":"--now"}"#),
                "watch.json",
            ),
            ("corrupt-restore", "{not json", None, "restore.json"),
            (
                "restore-timer",
                r#"{"schema":"agentctl-restore/v1","timers":[{"unit":"x.service","max_age_seconds":60}]}"#,
                None,
                "timers",
            ),
            (
                "duplicate-key",
                r#"{"schema":"agentctl-restore/v1","herdr_unit":"a.service","herdr_unit":"a.service"}"#,
                None,
                "herdr_unit",
            ),
        ];
        for (label, restore, watch, needle) in cases {
            let dir = watch_migration_dir(label);
            fs::write(dir.join("restore.json"), restore).unwrap();
            if let Some(watch) = watch {
                fs::write(dir.join("watch.json"), watch).unwrap();
            }
            for apply in [false, true] {
                let error = migrate_watch_settings(&dir, apply).unwrap_err().to_string();
                assert!(error.contains(needle), "{label} apply={apply}: {error}");
                assert_eq!(
                    fs::read_to_string(dir.join("restore.json")).unwrap(),
                    *restore
                );
                match watch {
                    Some(watch) => {
                        assert_eq!(fs::read_to_string(dir.join("watch.json")).unwrap(), *watch)
                    }
                    None => assert!(!dir.join("watch.json").exists(), "{label}"),
                }
                assert!(!dir.join("backups").exists(), "{label} apply={apply}");
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn watch_settings_migration_absent_and_already_home() {
        let dir = watch_migration_dir("absent");
        let applied = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(applied["moved"], json!([]));
        assert_eq!(applied["backup"], Value::Null);
        assert!(!dir.join("restore.json").exists());
        assert!(!dir.join("watch.json").exists());
        assert!(!dir.join("backups").exists());

        // A corrupt watch.json refuses even when nothing would move.
        fs::write(
            dir.join("restore.json"),
            r#"{"schema":"agentctl-restore/v1"}"#,
        )
        .unwrap();
        fs::write(dir.join("watch.json"), "{not json").unwrap();
        assert!(migrate_watch_settings(&dir, true)
            .unwrap_err()
            .to_string()
            .contains("watch.json"));

        // An explicit null is a setting, and it moves as one.
        fs::remove_file(dir.join("watch.json")).unwrap();
        fs::write(
            dir.join("restore.json"),
            r#"{"schema":"agentctl-restore/v1","herdr_unit":null}"#,
        )
        .unwrap();
        let applied = migrate_watch_settings(&dir, true).unwrap();
        assert_eq!(applied["moved"], json!(["herdr_unit"]));
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(dir.join("watch.json")).unwrap())
                .unwrap(),
            json!({"schema": "agentctl-watch/v1", "herdr_unit": null})
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod seam_tests {
    use super::resolve_program;

    #[test]
    fn resolve_program_refuses_under_a_test_harness() {
        assert_eq!(
            resolve_program(None, true, "systemctl"),
            "/nonexistent/agentctl-test-harness-refusal"
        );
        assert_eq!(
            resolve_program(Some("/fake/systemctl"), true, "systemctl"),
            "/fake/systemctl"
        );
        assert_eq!(resolve_program(None, false, "systemctl"), "systemctl");
        assert_eq!(
            resolve_program(Some(""), true, "systemd-run"),
            "/nonexistent/agentctl-test-harness-refusal"
        );
    }
}

/// A crash-left revive debt, through `recover_agent` itself against a
/// real registry: the debt is a file, the lane is a started record, and
/// restore has to settle the one before it can plan the other.
#[cfg(test)]
mod revive_debt_tests {
    use super::*;
    use crate::subagents::tests::Fixture;
    fn options(dry_run: bool) -> RestoreOptions {
        RestoreOptions {
            force: false,
            dry_run,
            startup_timeout: Duration::from_secs(30),
            wrkslots: None,
            herdr_bin: PathBuf::from("/bin/true"),
        }
    }

    #[test]
    fn restore_settles_a_revive_debt_and_plans_again() {
        let fixture = Fixture::new();
        let started = fixture.start(None);
        let token = started["token"].as_str().unwrap().to_owned();
        let registry = fixture.root.join("registry");
        let debts = registry.join(".revive-debts");
        fs::create_dir_all(&debts).unwrap();
        fs::set_permissions(&debts, fs::Permissions::from_mode(0o700)).unwrap();
        let debt = debts.join(format!("{token}.json"));
        crate::agent::atomic_json(
            &debt,
            &json!({
                "schema": "agentctl-revive-debt/v1",
                "name": "worker",
                "journal": "old-generation.json",
                "published_token": token,
                "archive_identity": "old-generation",
                "old_tokens": ["old-generation"],
                "owed_at": 100.0,
            }),
        )
        .unwrap();
        let config = RestoreConfig::load(&registry).unwrap();
        let names = vec!["worker".to_owned()];

        // A dry run reports the debt row itself and touches nothing,
        // rather than a refused lane with a null reason.
        let (row, _) = recover_agent(
            &fixture.manager(),
            &fixture.client,
            &config,
            &names,
            "worker",
            &options(true),
            None,
        );
        assert_eq!(row["action"], "revive-debt", "{row}");
        assert_eq!(row["debts"].as_array().unwrap().len(), 1, "{row}");
        assert!(debt.exists());

        // The real run settles it and plans again on what stands. This
        // lane's harness is alive, so the honest answer after the
        // settlement is a skip that names the debt it settled — never
        // a revived lane nothing launched, and never a refusal.
        let (row, _) = recover_agent(
            &fixture.manager(),
            &fixture.client,
            &config,
            &names,
            "worker",
            &options(false),
            None,
        );
        assert_eq!(row["action"], "skipped", "{row}");
        assert_eq!(row["revive_debts"][0]["outcome"], "amended", "{row}");
        assert!(!debt.exists(), "the debt settled");

        // A debt that can't settle refuses by name instead of
        // launching beside it.
        crate::agent::atomic_json(
            &debt,
            &json!({
                "schema": "agentctl-revive-debt/v1",
                "name": "worker",
                "journal": "old-generation.json",
                "published_token": token,
                "archive_identity": "old-generation",
                "old_tokens": ["old-generation"],
                "owed_at": 100.0,
            }),
        )
        .unwrap();
        let record = registry.join("agents/worker/agent.json");
        fs::write(&record, "{not json").unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
        let (row, _) = recover_agent(
            &fixture.manager(),
            &fixture.client,
            &config,
            &names,
            "worker",
            &options(false),
            None,
        );
        assert_eq!(row["action"], "refused", "{row}");
        assert!(
            row["reason"].as_str().is_some_and(|r| !r.is_empty()),
            "{row}"
        );
        assert!(debt.exists(), "an unreadable record keeps its debt");
    }

    #[test]
    fn a_pinned_viewer_is_named_rather_than_failed() {
        // The record-pin guard's refusals, verbatim in shape. Only
        // the revive journal pins exact bytes; a rename reserves
        // both names, a restart or mixed journal reserves the name
        // for the operation it owes, and a stop route owns a
        // departing record. None is a restore failure, and the
        // viewer heals once the pin settles.
        for reason in [
            "viewer recreation refused: \"worker\" carries a pending revive journal, \
             which pins its exact record bytes; rerun `agentctl revive worker` to \
             finish it first, because rewriting the record would make completion \
             refuse bytes it can no longer prove; nothing was changed",
            "viewer recreation refused: \"worker\" carries a pending rename journal \
             ('worker' to 'reviewer'), which reserves both names and still owes its \
             rename; rerun `agentctl rename worker reviewer` to finish it first; \
             nothing was changed",
            "viewer recreation refused: \"worker\" carries a pending restart journal \
             (an interrupted restart, harness switch, or replace), which reserves \
             the name and still owes its operation (its target, queue policy, slot \
             plan, departure and tail); rerun that restart, switch, or replace with \
             the same flags to finish it first; if it's a superseded switch or \
             replace copy no operation can finish, a Rust revive, restart, or \
             switch rerun retires it into `.restarts/custody/retired/` and reports \
             it; nothing was changed",
            "viewer recreation refused: \"worker\" carries a pending revive, rename, or \
             restart journal, which reserves the name and still owes its operation; \
             finish that journal first; nothing was changed",
            "viewer recreation refused: \"worker\" is departing, so its record is the one \
             a stop route pinned; let the departure settle first; nothing was changed",
        ] {
            let mut row = json!({"name": "worker", "state": "failed", "reason": reason});
            name_pinned_viewer(&mut row);
            assert_eq!(row["state"], "pinned", "{row}");
            assert!(
                row["warning"].to_string().contains("later restore"),
                "{row}"
            );
            assert_eq!(row["reason"], reason, "the guard's own words stand");
        }
        // A real failure keeps its state, and so does every other row.
        let mut row = json!({"name": "worker", "state": "failed",
            "reason": "the viewer tab couldn't be created"});
        name_pinned_viewer(&mut row);
        assert_eq!(row["state"], "failed", "{row}");
        assert!(row.get("warning").is_none(), "{row}");
    }
}
