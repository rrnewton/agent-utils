//! Tab gardening on by default (#2878 agentctl-tab-gardening-default-on).
//!
//! Tab hygiene itself lives in [`crate::tabs`] and
//! `restore::hygiene_pass`; this module is the enablement surface around
//! it: the one `agentctl tabs enable` command, the recorded opt-out pin
//! (`tabs disable`), the read-only violation check (`tabs check`), and
//! the runner detection the status, team-verify, and turnover surfaces
//! share. Exactly one runner gardens a registry: the `agentctl watch`
//! keeper (`agent-watch.service`, its `tab_hygiene` duty on by default)
//! or the per-registry tab-hygiene timer pair as fallback. On a host
//! without systemd, a long-running `agentctl watch` under any
//! supervisor is the third runner, `foreground` (#3208), proven by the
//! record it writes after each pass. Detection reads only those exact
//! unit names, the watch health file and that record; it never lists
//! other units.
//!
//! Exit-code precedence for `tabs check`: 0 when no violation and no
//! unproven row exists, 1 when at least one violation is proven (a
//! proven violation wins over unproven rows), and 2 when nothing is
//! proven broken but the check cannot prove the workspace clean.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use serde_json::{json, Value};

use crate::agent::AgentError;
use crate::restore::{CommandOutcome, DryRunFacts, Host, RestoreConfig};
use crate::subagents::ManagedApi;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// The opt-out pin file in the registry (#2878): its trimmed contents
/// are the recorded reason, as with turnover pins.
pub const PIN_FILE: &str = "tab-hygiene.pin";
/// The keeper unit `install-units` writes for the watch daemon.
pub const KEEPER_UNIT: &str = "agent-watch.service";
/// Schema of `agentctl tabs check --json`.
pub const CHECK_SCHEMA: &str = "agentctl-tabs-check/v1";
/// Schema of the `agentctl tabs enable` report.
pub const ENABLE_SCHEMA: &str = "agentctl-tabs-enable/v1";
/// Schema of the `agentctl tabs disable` report.
pub const DISABLE_SCHEMA: &str = "agentctl-tabs-disable/v1";
/// The one stderr line `status` and `list` print when gardening is off.
/// Path-free on purpose: both editions print it byte-identically.
pub const OFF_WARNING: &str =
    "agentctl: warning: tab hygiene is off; run `agentctl tabs enable` to turn it on";
/// Watch health older than this proves no recent pass (the same bound
/// `team verify` uses for its watcher row).
const HEALTH_FRESH_SECONDS: f64 = 900.0;

/// The per-registry tab-hygiene timer unit for `registry`.
#[must_use]
pub fn timer_unit(registry: &Path) -> String {
    format!("{}.timer", crate::units::tab_hygiene_unit_base(registry))
}

/// The per-registry tab-hygiene service unit for `registry`.
#[must_use]
pub fn timer_service_unit(registry: &Path) -> String {
    format!("{}.service", crate::units::tab_hygiene_unit_base(registry))
}

/// What the pin file says.
#[derive(Clone, Debug, PartialEq)]
pub enum PinState {
    /// No pin file: gardening may run.
    Absent,
    /// A pin file exists; its trimmed contents (possibly empty).
    Present(String),
    /// A pin file exists but cannot be read; still an opt-out.
    Unreadable(String),
}

impl PinState {
    /// The reason to name for this pin, when one is pinned.
    #[must_use]
    pub fn display_reason(&self) -> Option<String> {
        match self {
            Self::Absent => None,
            Self::Present(reason) if reason.is_empty() => Some("pin names no reason".to_owned()),
            Self::Present(reason) => Some(reason.clone()),
            Self::Unreadable(detail) => Some(format!("pin unreadable: {detail}")),
        }
    }
}

/// Read `REGISTRY/tab-hygiene.pin`.
#[must_use]
pub fn read_pin(registry: &Path) -> PinState {
    // Unreadable is still an opt-out (#3437 review), so a pipe or
    // a dangling link lands there instead of hanging a pass or
    // reading as the absence that lets gardening run. Only true
    // absence is `Absent`.
    match crate::subagents::read_regular_file(&registry.join(PIN_FILE)) {
        Ok(Some(bytes)) => PinState::Present(String::from_utf8_lossy(&bytes).trim().to_owned()),
        Ok(None) => PinState::Absent,
        Err(error) => PinState::Unreadable(error.to_string()),
    }
}

/// The pin reason when the registry is pinned off, for pass gating.
#[must_use]
pub fn pin_reason(registry: &Path) -> Option<String> {
    read_pin(registry).display_reason()
}

/// Write the pin file with `reason` (already judged non-empty).
///
/// # Errors
///
/// The pin file cannot be written.
pub fn write_pin(registry: &Path, reason: &str) -> Result<()> {
    write_text_atomic(&registry.join(PIN_FILE), &format!("{reason}\n"))
}

/// Write `text` to `path` atomically (a same-directory temporary, then
/// rename), mode 0600: registry files are private.
fn write_text_atomic(path: &Path, text: &str) -> Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let temporary = directory.join(format!(
        ".{}.agentctl-tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file"),
        std::process::id()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| fail(format!("cannot write {}: {error}", path.display())))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| fail(format!("cannot write {}: {error}", path.display())))?;
    drop(file);
    fs::rename(&temporary, path)
        .map_err(|error| fail(format!("cannot write {}: {error}", path.display())))
}

fn write_json_atomic(path: &Path, document: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(document)
        .map_err(|error| fail(format!("cannot encode {}: {error}", path.display())))?;
    text.push('\n');
    write_text_atomic(path, &text)
}

/// One configuration document, or `None` when nothing stands
/// there. The config reader's terms (#3437 review): the duty and
/// unit writers refuse a pipe or a dangling link by name instead
/// of hanging or replacing it with a fresh document, while
/// runner detection's own `.ok().flatten()` still degrades to no
/// recorded units.
fn read_json_opt(path: &Path) -> Result<Option<Value>> {
    match crate::restore::read_config_text(path)? {
        Some(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| fail(format!("invalid {}: {error}", path.display()))),
        None => Ok(None),
    }
}

/// Set the `tab_hygiene` duty in the file that already holds the watch
/// duties (`watch.json` first, else `restore.json`'s fallback), or in a
/// fresh `watch.json` when neither does — never in both, which
/// `load_for_watch` refuses. Returns whether anything was written; an
/// already-effective value writes nothing, so re-running `tabs enable`
/// on an enabled registry changes nothing.
///
/// # Errors
///
/// A config file cannot be read, written, or reloaded after the write.
pub fn set_tab_hygiene_duty(registry: &Path, on: bool) -> Result<bool> {
    if RestoreConfig::load_for_watch_quiet(registry)?
        .duties
        .tab_hygiene
        == on
    {
        return Ok(false);
    }
    let watch_path = registry.join(crate::restore::WATCH_CONFIG_FILE);
    let restore_path = registry.join(crate::restore::CONFIG_FILE);
    let watch_doc = read_json_opt(&watch_path)?;
    let restore_doc = read_json_opt(&restore_path)?;
    let has_duties = |doc: &Option<Value>| {
        doc.as_ref()
            .is_some_and(|doc| doc.get("duties").is_some_and(Value::is_object))
    };
    let (path, mut doc) = if has_duties(&watch_doc) {
        (watch_path, watch_doc.expect("duties present"))
    } else if has_duties(&restore_doc) {
        (restore_path, restore_doc.expect("duties present"))
    } else if let Some(doc) = watch_doc {
        (watch_path, doc)
    } else {
        (
            watch_path,
            json!({"schema": crate::restore::WATCH_CONFIG_SCHEMA}),
        )
    };
    let object = doc
        .as_object_mut()
        .ok_or_else(|| fail(format!("{} is not a JSON object", path.display())))?;
    let duties = object
        .entry("duties".to_owned())
        .or_insert_with(|| crate::restore::WatchDuties::default().as_json());
    let duties = duties
        .as_object_mut()
        .ok_or_else(|| fail(format!("{} duties is not an object", path.display())))?;
    duties.insert("tab_hygiene".to_owned(), json!(on));
    write_json_atomic(&path, &doc)?;
    // The write must reload to the value just set; anything else is a
    // failed write, reported rather than claimed.
    if RestoreConfig::load_for_watch_quiet(registry)?
        .duties
        .tab_hygiene
        != on
    {
        return Err(fail(format!(
            "{} did not reload with tab_hygiene {on}",
            path.display()
        )));
    }
    Ok(true)
}

/// Record `unit` in `restore.json` units so the next boot restore
/// starts the runner, unless either unit list already names it
/// (#1975). Returns whether anything was written.
///
/// # Errors
///
/// `restore.json` cannot be read, written, or reloaded after the write.
pub fn record_restore_unit(registry: &Path, unit: &str) -> Result<bool> {
    let path = registry.join(crate::restore::CONFIG_FILE);
    let mut doc =
        read_json_opt(&path)?.unwrap_or_else(|| json!({"schema": crate::restore::CONFIG_SCHEMA}));
    let object = doc
        .as_object_mut()
        .ok_or_else(|| fail(format!("{} is not a JSON object", path.display())))?;
    if let Some(early) = object.get("early_units") {
        let early = early
            .as_array()
            .ok_or_else(|| fail(format!("{} early_units is not an array", path.display())))?;
        if early.iter().any(|entry| entry.as_str() == Some(unit)) {
            return Ok(false);
        }
    }
    let units = object
        .entry("units".to_owned())
        .or_insert_with(|| json!([]));
    let units = units
        .as_array_mut()
        .ok_or_else(|| fail(format!("{} units is not an array", path.display())))?;
    if units.iter().any(|entry| entry.as_str() == Some(unit)) {
        return Ok(false);
    }
    units.push(json!(unit));
    write_json_atomic(&path, &doc)?;
    if !RestoreConfig::load_quiet(registry)?
        .units
        .iter()
        .any(|entry| entry == unit)
    {
        return Err(fail(format!(
            "{} did not reload with unit {unit}",
            path.display()
        )));
    }
    Ok(true)
}

/// Remove `units` from both `restore.json` unit lists so the next
/// boot restore no longer starts them (#2878 M3, #1975). Returns
/// whether anything was written.
///
/// # Errors
///
/// `restore.json` cannot be read, written, or reloaded after the write.
pub fn remove_restore_units(registry: &Path, units: &[&str]) -> Result<bool> {
    let path = registry.join(crate::restore::CONFIG_FILE);
    let Some(mut doc) = read_json_opt(&path)? else {
        return Ok(false);
    };
    let object = doc
        .as_object_mut()
        .ok_or_else(|| fail(format!("{} is not a JSON object", path.display())))?;
    let mut changed = false;
    for key in ["early_units", "units"] {
        let Some(entries) = object.get_mut(key) else {
            continue;
        };
        let entries = entries
            .as_array_mut()
            .ok_or_else(|| fail(format!("{} {key} is not an array", path.display())))?;
        let before = entries.len();
        entries.retain(|entry| !units.iter().any(|unit| entry.as_str() == Some(unit)));
        changed |= entries.len() != before;
    }
    if !changed {
        return Ok(false);
    }
    write_json_atomic(&path, &doc)?;
    let loaded = RestoreConfig::load_quiet(registry)?;
    if units.iter().any(|unit| {
        loaded
            .early_units
            .iter()
            .chain(&loaded.units)
            .any(|entry| entry == unit)
    }) {
        return Err(fail(format!(
            "{} did not reload without units {}",
            path.display(),
            units.join(", ")
        )));
    }
    Ok(true)
}

/// What `systemctl is-active` proved about one exact unit.
#[derive(Clone, Debug, PartialEq)]
pub enum UnitProbe {
    /// The unit is active.
    Active,
    /// The unit answered and is not active.
    Inactive,
    /// The probe could not run or could not be read.
    Unknown(String),
    /// `systemctl` isn't installed (#3402). Distinct from a probe
    /// that ran and failed, because an ordinary command owes an
    /// absent tool no line while a failing one may need a person.
    ToolMissing,
}

/// The watch health facts runner detection reads.
#[derive(Clone, Debug, Default)]
pub struct HealthFacts {
    /// When the last pass finished (Unix seconds).
    pub checked_at: Option<f64>,
    /// When the health clocks were last actually observed (#2912);
    /// `checked_at` alone never vouches for them.
    pub clocks_checked_at: Option<f64>,
    /// The boot the health file belongs to.
    pub boot_id: Option<String>,
    /// The `tab_hygiene` duty the running keeper loaded.
    pub duty_tab_hygiene: Option<bool>,
    /// Whether the last pass was ok overall.
    pub ok: Option<bool>,
    /// How many closed bare shells the health file names.
    pub closed_bare_shells: Option<usize>,
    /// The keeper's bare-shell grace clocks.
    pub bare_since: BTreeMap<String, f64>,
    /// The keeper's orphan-tab grace clocks.
    pub tab_since: BTreeMap<String, f64>,
}

/// The foreground-runner record a long-running `agentctl watch`
/// writes in the registry after each pass with the `tab_hygiene` duty
/// on (#3208 tab-gardening-foreground-runner): the proof a watch run
/// under any supervisor, on a host without systemd, is gardening.
pub const FOREGROUND_FILE: &str = "tab-hygiene-foreground.json";
/// Schema of [`FOREGROUND_FILE`].
pub const FOREGROUND_SCHEMA: &str = "agentctl-tab-hygiene-foreground/v1";
/// The fix for a foreground runner that stopped or went stale.
const FOREGROUND_FIX: &str = "restart the supervised agentctl --registry REGISTRY watch \
     (agentctl userguide: Hosts without systemd), or run agentctl tabs enable where systemd runs";

/// What the foreground-runner record says, plus the recorded pid's
/// liveness now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForegroundFacts {
    /// The watch process id.
    pub pid: Option<u64>,
    /// The watch process's `/proc` start ticks when it wrote the record.
    pub pid_start: Option<String>,
    /// The boot the record was written in.
    pub boot_id: Option<String>,
    /// When the watch's last pass finished (Unix seconds).
    pub checked_at: Option<f64>,
    /// The watch's pass interval in seconds.
    pub interval_seconds: Option<f64>,
    /// The recorded pid's start ticks now; `None` when no live
    /// (non-zombie) process has that pid.
    pub live_start: Option<String>,
}

impl ForegroundFacts {
    /// Whether the recorded process is still the one running: pid
    /// alive with the recorded start ticks, in this boot.
    fn live(&self, boot_id: Option<&str>) -> bool {
        self.liveness_problem(boot_id).is_none()
    }

    /// Why the recorded process is not provably the one running.
    fn liveness_problem(&self, boot_id: Option<&str>) -> Option<String> {
        let (Some(pid), Some(start)) = (self.pid, self.pid_start.as_deref()) else {
            return Some("the foreground watch record names no pid and start time".to_owned());
        };
        match (boot_id, self.boot_id.as_deref()) {
            (Some(boot), Some(recorded)) if boot != recorded => {
                return Some("the foreground watch record belongs to another boot".to_owned());
            }
            (_, None) => {
                return Some("the foreground watch record names no boot".to_owned());
            }
            _ => {}
        }
        match self.live_start.as_deref() {
            None => Some(format!(
                "the foreground watch (pid {pid}) is no longer running"
            )),
            Some(now) if now != start => Some(format!(
                "the foreground watch's pid {pid} now belongs to another process"
            )),
            Some(_) => None,
        }
    }

    /// How old a last pass may be and still read fresh: the health
    /// bound, or three intervals for a slower watch.
    fn fresh_bound(&self) -> f64 {
        HEALTH_FRESH_SECONDS.max(3.0 * self.interval_seconds.unwrap_or(0.0))
    }
}

/// The `/proc` start ticks (field 22) of a live, non-zombie pid.
fn live_start_ticks(pid: u64) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18).map(str::to_owned)
}

/// Whether this process runs inside the keeper unit's cgroup: the
/// keeper's own watch is the systemd runner, never a foreground one.
fn in_keeper_cgroup() -> bool {
    fs::read_to_string("/proc/self/cgroup").is_ok_and(|text| {
        text.lines()
            .any(|line| line.ends_with(&format!("/{KEEPER_UNIT}")))
    })
}

/// Record this watch process as the registry's foreground runner
/// after a pass (#3208). A watch inside the keeper unit records
/// nothing: it is the systemd runner.
///
/// # Errors
///
/// The record cannot be written.
pub fn write_foreground_record(registry: &Path, host: &dyn Host, interval: Duration) -> Result<()> {
    if in_keeper_cgroup() {
        return Ok(());
    }
    let pid = u64::from(std::process::id());
    write_json_atomic(
        &registry.join(FOREGROUND_FILE),
        &json!({
            "schema": FOREGROUND_SCHEMA,
            "pid": pid,
            "pid_start": live_start_ticks(pid),
            "boot_id": host.boot_id().ok(),
            "checked_at": host.now(),
            "interval_seconds": interval.as_secs_f64(),
        }),
    )
}

/// Read the foreground-runner record and probe its pid, read-only.
fn foreground_facts(registry: &Path) -> Option<ForegroundFacts> {
    let record = crate::restore::read_report(&registry.join(FOREGROUND_FILE))?;
    if record["schema"] != FOREGROUND_SCHEMA {
        return None;
    }
    let pid = record["pid"].as_u64();
    Some(ForegroundFacts {
        pid,
        pid_start: record["pid_start"].as_str().map(str::to_owned),
        boot_id: record["boot_id"].as_str().map(str::to_owned),
        checked_at: record["checked_at"].as_f64(),
        interval_seconds: record["interval_seconds"].as_f64(),
        live_start: pid.and_then(live_start_ticks),
    })
}

/// Everything runner detection knows about one registry, read-only.
#[derive(Clone, Debug)]
pub struct RunnerFacts {
    /// The keeper unit probe.
    pub keeper: UnitProbe,
    /// The timer unit probe.
    pub timer: UnitProbe,
    /// Whether the active keeper serves this registry (`--registry` in
    /// its `ExecStart`); `None` when that cannot be proven.
    pub keeper_serves: Option<bool>,
    /// Whether the keeper unit is systemd-enabled for boot; `None`
    /// when the probe cannot run.
    pub keeper_enabled: Option<bool>,
    /// Whether the timer unit is systemd-enabled for boot; `None`
    /// when the probe cannot run.
    pub timer_enabled: Option<bool>,
    /// Unit names `restore.json` lists for boot restore.
    pub restore_units: Vec<String>,
    /// The watch health facts, when a health file was readable.
    pub health: Option<HealthFacts>,
    /// The effective `tab_hygiene` duty (config), when readable.
    pub duty_on: bool,
    /// Whether the duty could be read at all.
    pub duty_known: bool,
    /// The opt-out pin state.
    pub pin: PinState,
    /// Whether the timer service's last run failed (`Result` other
    /// than success); `None` when it never ran or cannot be read.
    pub timer_service_failed: Option<bool>,
    /// Whether the timer service has never run.
    pub timer_never_ran: bool,
    /// When the timer's last pass completed (`tab-hygiene.json`).
    pub timer_last_pass: Option<f64>,
    /// The boot the timer's last pass ran in.
    pub timer_pass_boot: Option<String>,
    /// How many closed bare shells the timer state names.
    pub timer_closed: Option<usize>,
    /// The foreground-runner record, when one is readable (#3208).
    pub foreground: Option<ForegroundFacts>,
    /// This boot's id, when readable.
    pub boot_id: Option<String>,
    /// Detection time (Unix seconds).
    pub now: f64,
}

fn systemctl(host: &dyn Host, args: &[&str]) -> CommandOutcome {
    systemctl_timed(host, args, Duration::from_secs(30))
}

fn systemctl_timed(host: &dyn Host, args: &[&str], timeout: Duration) -> CommandOutcome {
    let mut argv = vec![crate::restore::systemctl_program(), "--user".to_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    host.run(&argv, None, timeout)
}

/// Judge an `is-active` answer by its token. A binary that exists
/// while no user manager answers exits nonzero with nothing on
/// stdout, and status could afford to call that inactive; an
/// automatic install can't, because it would write units on every
/// start and fail at daemon-reload each time. Unrecognised or
/// empty output is therefore unproven, never a clean no-runner.
fn classify_active(outcome: &CommandOutcome) -> UnitProbe {
    match (outcome.status, outcome.stdout.trim()) {
        (Some(_), "active" | "activating" | "reloading") => UnitProbe::Active,
        (Some(_), "inactive" | "failed") => UnitProbe::Inactive,
        _ => UnitProbe::Unknown(if !outcome.stderr.trim().is_empty() {
            outcome.stderr.trim().to_owned()
        } else if !outcome.stdout.trim().is_empty() {
            format!("the unit is {}", outcome.stdout.trim())
        } else {
            "systemctl could not run".to_owned()
        }),
    }
}

fn is_active(host: &dyn Host, unit: &str, timeout: Duration) -> UnitProbe {
    classify_active(&systemctl_timed(host, &["is-active", unit], timeout))
}

/// Judge an `is-enabled` answer by its token, for the same reason
/// as [`classify_active`]. A unit with no file answers `not-found`
/// on newer systemd and names the missing file on stderr on older
/// ones; either way it can't start at boot, while a missing user
/// manager proves nothing.
fn classify_enabled(outcome: &CommandOutcome) -> Option<bool> {
    outcome.status?;
    match outcome.stdout.trim() {
        "enabled" | "enabled-runtime" | "linked" | "linked-runtime" | "alias" => Some(true),
        "disabled" | "masked" | "masked-runtime" | "static" | "indirect" | "generated"
        | "transient" | "bad" | "not-found" => Some(false),
        "" if outcome.stderr.contains("unit file state")
            && (outcome.stderr.contains("No such file")
                || outcome.stderr.contains("does not exist")) =>
        {
            Some(false)
        }
        _ => None,
    }
}

/// Whether one exact unit is systemd-enabled for boot; `None` when
/// the probe cannot prove it either way.
fn is_enabled(host: &dyn Host, unit: &str, timeout: Duration) -> Option<bool> {
    classify_enabled(&systemctl_timed(host, &["is-enabled", unit], timeout))
}

/// `systemctl show` properties of one exact unit; `None` when the
/// command could not run at all.
fn show_properties(
    host: &dyn Host,
    unit: &str,
    properties: &[&str],
    timeout: Duration,
) -> Option<BTreeMap<String, String>> {
    let joined = properties.join(",");
    let outcome = systemctl_timed(host, &["show", unit, "-p", &joined], timeout);
    outcome.status?;
    let mut found = BTreeMap::new();
    for line in outcome.stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            found.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    Some(found)
}

/// The `--registry` value in an `ExecStart` rendering (either the
/// `systemctl show` brace form or a plain command line).
pub(crate) fn exec_registry(exec_start: &str) -> Option<PathBuf> {
    exec_flag_value(exec_start, "--registry")
}

/// The value of one `--flag` in an `ExecStart` rendering.
fn exec_flag_value(exec_start: &str, flag: &str) -> Option<PathBuf> {
    let mut words = exec_start.split_whitespace();
    while let Some(word) = words.next() {
        if word == flag {
            return words.next().map(PathBuf::from);
        }
        if let Some(value) = word
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
        {
            return Some(PathBuf::from(value));
        }
    }
    None
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    let canon = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon(left) == canon(right)
}

fn health_facts(path: Option<&Path>) -> Option<HealthFacts> {
    let health = crate::restore::read_report(path?)?;
    let clocks = |key: &str| serde_json::from_value(health[key].clone()).unwrap_or_default();
    Some(HealthFacts {
        checked_at: health["checked_at"].as_f64(),
        clocks_checked_at: crate::restore::hygiene_clocks_checked_at(&health),
        boot_id: health["boot_id"].as_str().map(str::to_owned),
        duty_tab_hygiene: health["duties"]["tab_hygiene"].as_bool(),
        ok: health["ok"].as_bool(),
        closed_bare_shells: health["closed_bare_shells"].as_array().map(Vec::len),
        bare_since: clocks("bare_shell_since"),
        tab_since: clocks("orphan_tab_since"),
    })
}

/// Detect the registry's gardening runner, read-only: `is-active` and
/// `show` on the exact keeper and timer unit names, the health file,
/// the duty config, and the pin. No other unit is listed or read.
#[must_use]
pub fn detect_runner(registry: &Path, host: &dyn Host, health_path: Option<&Path>) -> RunnerFacts {
    detect_runner_inner(registry, host, health_path, Duration::from_secs(30), true)
}

/// [`detect_runner`] with a bound on each probe: the automatic hook
/// sits on a start, so a hung user manager may delay it by seconds
/// rather than by the full probe budget several times over.
#[must_use]
pub fn detect_runner_timed(
    registry: &Path,
    host: &dyn Host,
    health_path: Option<&Path>,
    timeout: Duration,
) -> RunnerFacts {
    detect_runner_inner(registry, host, health_path, timeout, false)
}

fn detect_runner_inner(
    registry: &Path,
    host: &dyn Host,
    health_path: Option<&Path>,
    timeout: Duration,
    warn: bool,
) -> RunnerFacts {
    let timer_name = timer_unit(registry);
    // No systemctl means no unit probe can run, so none is attempted:
    // four spawns that can only fail would tax every list and status
    // on a host that never had systemd (#3402).
    let (keeper, timer, keeper_enabled, timer_enabled) =
        if host.program_missing(&crate::restore::systemctl_program()) {
            (UnitProbe::ToolMissing, UnitProbe::ToolMissing, None, None)
        } else {
            (
                is_active(host, KEEPER_UNIT, timeout),
                is_active(host, &timer_name, timeout),
                is_enabled(host, KEEPER_UNIT, timeout),
                is_enabled(host, &timer_name, timeout),
            )
        };
    // The keeper's ExecStart is read while it runs and while it is
    // enabled for boot: which registry it serves (and the state
    // directory its health lands in) decides boot presence too.
    let (keeper_serves, keeper_state_dir) =
        if keeper == UnitProbe::Active || keeper_enabled == Some(true) {
            let exec = show_properties(host, KEEPER_UNIT, &["ExecStart"], timeout)
                .and_then(|props| props.get("ExecStart").cloned());
            (
                exec.as_deref()
                    .and_then(exec_registry)
                    .map(|served| same_path(&served, registry)),
                exec.as_deref()
                    .and_then(|exec| exec_flag_value(exec, "--state-dir")),
            )
        } else {
            (None, None)
        };
    // The timer service's last result is judged only while its timer
    // runs; probing it otherwise would tax every status call.
    let (timer_service_failed, timer_never_ran) = if timer != UnitProbe::Active {
        (None, false)
    } else {
        match show_properties(
            host,
            &timer_service_unit(registry),
            &["Result", "ExecMainStatus", "ExecMainStartTimestamp"],
            timeout,
        ) {
            Some(props) => {
                let started = props
                    .get("ExecMainStartTimestamp")
                    .is_some_and(|value| !value.is_empty());
                let failed = started.then(|| {
                    props
                        .get("Result")
                        .is_some_and(|result| result != "success")
                        || props
                            .get("ExecMainStatus")
                            .is_some_and(|status| status != "0")
                });
                (failed, !started)
            }
            None => (None, false),
        }
    };
    let timer_state =
        crate::restore::read_report(&registry.join(crate::restore::TAB_HYGIENE_STATE_FILE));
    let loaded = if warn {
        RestoreConfig::load_for_watch(registry)
    } else {
        RestoreConfig::load_for_watch_quiet(registry)
    };
    let (duty_on, duty_known) = match loaded {
        Ok(config) => (config.duties.tab_hygiene, true),
        Err(_) => (false, false),
    };
    // A keeper running with a custom watch state directory writes
    // its health there, not at the default path: fall back to the
    // directory its unit names (#2878 status state-dir nit).
    let health = health_facts(health_path).or_else(|| {
        keeper_state_dir
            .as_deref()
            .and_then(|dir| health_facts(Some(&dir.join("health.json"))))
    });
    let restore_units = read_json_opt(&registry.join(crate::restore::CONFIG_FILE))
        .ok()
        .flatten()
        .map(|doc| {
            ["early_units", "units"]
                .into_iter()
                .flat_map(|key| {
                    doc.get(key)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .filter_map(|unit| unit.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    RunnerFacts {
        keeper,
        timer,
        keeper_serves,
        keeper_enabled,
        timer_enabled,
        restore_units,
        health,
        duty_on,
        duty_known,
        pin: read_pin(registry),
        timer_service_failed,
        timer_never_ran,
        timer_last_pass: timer_state
            .as_ref()
            .and_then(|state| state["checked_at"].as_f64()),
        timer_pass_boot: timer_state
            .as_ref()
            .and_then(|state| state["boot_id"].as_str().map(str::to_owned)),
        timer_closed: timer_state
            .as_ref()
            .and_then(|state| state["closed_bare_shells"].as_array().map(Vec::len)),
        foreground: foreground_facts(registry),
        boot_id: host.boot_id().ok(),
        now: host.now(),
    }
}

/// The judged gardening state of one registry.
#[derive(Clone, Debug)]
pub struct RunnerVerdict {
    /// `on`, `off`, `pinned-off`, or `unknown`.
    pub state: &'static str,
    /// `watch`, `timer`, `foreground` (#3208), or `none`.
    pub via: &'static str,
    /// The runner unit, when one is named.
    pub unit: Option<String>,
    /// One-line evidence for the state.
    pub detail: String,
    /// The proven daemon problem, when gardening is broken (the
    /// `hygiene-daemon-dead` evidence); a both-runners conflict is a
    /// problem even though the state is `on`.
    pub problem: Option<String>,
    /// Why the state cannot be proven, when it is `unknown`.
    pub unknown_reason: Option<String>,
    /// The last completed pass, when a health or state file names one.
    pub last_pass: Option<Value>,
}

fn health_problem(facts: &RunnerFacts) -> Option<String> {
    let Some(health) = &facts.health else {
        return Some("the keeper is active but no watch health file is readable".to_owned());
    };
    if let (Some(boot), Some(health_boot)) = (&facts.boot_id, &health.boot_id) {
        if boot != health_boot {
            return Some("the watch health file belongs to another boot".to_owned());
        }
    }
    match health.checked_at {
        None => Some("the watch health file names no pass time".to_owned()),
        Some(checked) if facts.now - checked > HEALTH_FRESH_SECONDS => Some(format!(
            "the watch health file is stale (last pass {:.0}s ago)",
            facts.now - checked
        )),
        Some(_) => match health.duty_tab_hygiene {
            Some(true) => None,
            Some(false) => Some("the running keeper loaded the tab_hygiene duty off".to_owned()),
            None => Some("the watch health file names no tab_hygiene duty".to_owned()),
        },
    }
}

/// Whether the keeper will start at boot for this registry: systemd-
/// enabled with an `ExecStart` serving it, or listed in this
/// registry's `restore.json` unit lists without serving another registry.
fn keeper_boot_present(facts: &RunnerFacts) -> bool {
    (facts.keeper_enabled == Some(true) && facts.keeper_serves == Some(true))
        || (facts.restore_units.iter().any(|unit| unit == KEEPER_UNIT)
            && facts.keeper_serves != Some(false))
}

/// Whether the timer will start at boot: systemd-enabled, or listed
/// in a `restore.json` unit list. The timer unit name is per-registry, so
/// either presence is this registry's.
fn timer_boot_present(facts: &RunnerFacts, registry: &Path) -> bool {
    facts.timer_enabled == Some(true)
        || facts
            .restore_units
            .iter()
            .any(|unit| unit == &timer_unit(registry) || unit == &timer_service_unit(registry))
}

/// Judge runner facts into a state. Pure, so every surface (status,
/// check, team verify, turnover) judges the same facts alike.
#[must_use]
pub fn runner_verdict(facts: &RunnerFacts, registry: &Path) -> RunnerVerdict {
    let timer_name = timer_unit(registry);
    let keeper_active = facts.keeper == UnitProbe::Active;
    let timer_active = facts.timer == UnitProbe::Active;
    let keeper_ours = keeper_active && facts.keeper_serves == Some(true);
    let foreground_live = facts
        .foreground
        .as_ref()
        .is_some_and(|foreground| foreground.live(facts.boot_id.as_deref()));
    let foreground_pass = || {
        facts
            .foreground
            .as_ref()
            .and_then(|foreground| foreground.checked_at)
            .map(|checked| json!({"checked_at": checked}))
    };
    let last_pass = if keeper_ours {
        facts.health.as_ref().and_then(|health| {
            health.checked_at.map(|checked| {
                let mut pass = json!({"checked_at": checked});
                if let Some(closed) = health.closed_bare_shells {
                    pass["closed_bare_shells"] = json!(closed);
                }
                pass
            })
        })
    } else if timer_active {
        facts.timer_last_pass.map(|checked| {
            let mut pass = json!({"checked_at": checked});
            if let Some(closed) = facts.timer_closed {
                pass["closed_bare_shells"] = json!(closed);
            }
            pass
        })
    } else {
        foreground_pass()
    };
    if let Some(reason) = facts.pin.display_reason() {
        let (via, unit) = if keeper_ours {
            ("watch", Some(KEEPER_UNIT.to_owned()))
        } else if timer_active {
            ("timer", Some(timer_name.clone()))
        } else if foreground_live {
            ("foreground", None)
        } else {
            ("none", None)
        };
        return RunnerVerdict {
            state: "pinned-off",
            via,
            unit,
            detail: format!("pinned off: {reason}"),
            problem: None,
            unknown_reason: None,
            last_pass,
        };
    }
    if keeper_ours && timer_active {
        return RunnerVerdict {
            state: "on",
            via: "watch",
            unit: Some(KEEPER_UNIT.to_owned()),
            detail: "both the keeper and the timer are active".to_owned(),
            problem: Some(format!(
                "both {KEEPER_UNIT} and {timer_name} are active; exactly one runner may garden a registry"
            )),
            unknown_reason: None,
            last_pass,
        };
    }
    // Exactly one runner (#3208): a live foreground watch beside an
    // active systemd runner is a proven conflict.
    if foreground_live && (keeper_ours || timer_active) {
        let (via, unit) = if keeper_ours {
            ("watch", KEEPER_UNIT.to_owned())
        } else {
            ("timer", timer_name.clone())
        };
        let pid = facts
            .foreground
            .as_ref()
            .and_then(|foreground| foreground.pid)
            .unwrap_or_default();
        return RunnerVerdict {
            state: "on",
            via,
            unit: Some(unit.clone()),
            detail: format!("both {unit} and a foreground agentctl watch (pid {pid}) are active"),
            problem: Some(format!(
                "a foreground agentctl watch (pid {pid}) gardens while {unit} is active; exactly one runner may garden a registry"
            )),
            unknown_reason: None,
            last_pass,
        };
    }
    if keeper_ours {
        if !facts.duty_known {
            return RunnerVerdict {
                state: "unknown",
                via: "watch",
                unit: Some(KEEPER_UNIT.to_owned()),
                detail: "the tab_hygiene duty cannot be read".to_owned(),
                problem: None,
                unknown_reason: Some(
                    "the tab_hygiene duty cannot be read from the watch configuration".to_owned(),
                ),
                last_pass,
            };
        }
        if !facts.duty_on {
            return RunnerVerdict {
                state: "off",
                via: "watch",
                unit: Some(KEEPER_UNIT.to_owned()),
                detail: "the tab_hygiene duty is off".to_owned(),
                problem: Some(format!(
                    "{KEEPER_UNIT} is active with the tab_hygiene duty off"
                )),
                unknown_reason: None,
                last_pass,
            };
        }
        return match health_problem(facts) {
            Some(problem) => RunnerVerdict {
                state: "off",
                via: "watch",
                unit: Some(KEEPER_UNIT.to_owned()),
                detail: problem.clone(),
                problem: Some(problem),
                unknown_reason: None,
                last_pass,
            },
            // On, but the timer also starts at boot (#2878 M3): the
            // next boot would run both runners. `tabs enable`
            // clears the timer's boot presence.
            None if timer_boot_present(facts, registry) => RunnerVerdict {
                state: "on",
                via: "watch",
                unit: Some(KEEPER_UNIT.to_owned()),
                detail: "the keeper is active and its health is fresh with tab_hygiene on"
                    .to_owned(),
                problem: Some(format!(
                    "{timer_name} is enabled for boot while {KEEPER_UNIT} gardens; exactly one runner may garden a registry"
                )),
                unknown_reason: None,
                last_pass,
            },
            None => RunnerVerdict {
                state: "on",
                via: "watch",
                unit: Some(KEEPER_UNIT.to_owned()),
                detail: "the keeper is active and its health is fresh with tab_hygiene on"
                    .to_owned(),
                problem: None,
                unknown_reason: None,
                last_pass,
            },
        };
    }
    if keeper_active && facts.keeper_serves.is_none() && !timer_active {
        return RunnerVerdict {
            state: "unknown",
            via: "watch",
            unit: Some(KEEPER_UNIT.to_owned()),
            detail: "the keeper unit is active but cannot be proven to serve this registry"
                .to_owned(),
            problem: None,
            unknown_reason: Some(format!(
                "{KEEPER_UNIT} is active but its ExecStart registry cannot be read"
            )),
            last_pass,
        };
    }
    if timer_active {
        // Mirror the keeper rule (#2878 S4): an unreadable duty is
        // unknown, never on.
        if !facts.duty_known {
            return RunnerVerdict {
                state: "unknown",
                via: "timer",
                unit: Some(timer_name.clone()),
                detail: "the tab_hygiene duty cannot be read".to_owned(),
                problem: None,
                unknown_reason: Some(
                    "the tab_hygiene duty cannot be read from the watch configuration".to_owned(),
                ),
                last_pass,
            };
        }
        if !facts.duty_on {
            return RunnerVerdict {
                state: "off",
                via: "timer",
                unit: Some(timer_name.clone()),
                detail: "the tab_hygiene duty is off".to_owned(),
                problem: Some(format!(
                    "{timer_name} is active with the tab_hygiene duty off"
                )),
                unknown_reason: None,
                last_pass,
            };
        }
        if facts.timer_service_failed == Some(true) {
            return RunnerVerdict {
                state: "off",
                via: "timer",
                unit: Some(timer_name.clone()),
                detail: "the timer's last pass failed".to_owned(),
                problem: Some(format!(
                    "the last pass of {} failed",
                    timer_service_unit(registry)
                )),
                unknown_reason: None,
                last_pass,
            };
        }
        // A pass from another boot never ran this boot (#2878 M2):
        // only a same-boot pass counts, the way the keeper's health
        // boot check judges. A pass naming no boot counts when fresh,
        // as health does.
        let other_boot = matches!(
            (&facts.boot_id, &facts.timer_pass_boot),
            (Some(boot), Some(pass_boot)) if boot != pass_boot
        );
        let same_boot_pass = facts.timer_last_pass.filter(|_| !other_boot);
        let Some(passed_at) = same_boot_pass else {
            let detail = if other_boot {
                "the timer's last pass belongs to another boot; it has not run this boot".to_owned()
            } else if facts.timer_never_ran {
                "the timer's pass has never run".to_owned()
            } else {
                "the timer has not completed a pass this boot".to_owned()
            };
            return RunnerVerdict {
                state: "off",
                via: "timer",
                unit: Some(timer_name.clone()),
                detail,
                problem: Some(format!(
                    "{} has not completed a pass this boot",
                    timer_service_unit(registry)
                )),
                unknown_reason: None,
                last_pass,
            };
        };
        // Bound timer pass staleness like keeper health (#2878 S4):
        // the timer fires every five minutes, so the keeper's bound
        // allows two missed firings before the pass reads stale.
        if facts.now - passed_at > HEALTH_FRESH_SECONDS {
            let detail = format!(
                "the timer's last pass is stale (last pass {:.0}s ago)",
                facts.now - passed_at
            );
            return RunnerVerdict {
                state: "off",
                via: "timer",
                unit: Some(timer_name.clone()),
                detail: detail.clone(),
                problem: Some(detail),
                unknown_reason: None,
                last_pass,
            };
        }
        // On, but the keeper also starts at boot (#2878 M3):
        // `tabs enable --timer` clears its boot presence.
        let problem = keeper_boot_present(facts).then(|| {
            format!(
                "{KEEPER_UNIT} is enabled for boot while {timer_name} gardens; exactly one runner may garden a registry"
            )
        });
        return RunnerVerdict {
            state: "on",
            via: "timer",
            unit: Some(timer_name),
            detail: "the tab-hygiene timer is active and its last pass completed".to_owned(),
            problem,
            unknown_reason: None,
            last_pass,
        };
    }
    // No systemd runner gardens: a foreground watch's record decides
    // (#3208), even where systemctl cannot run at all.
    if let Some(foreground) = &facts.foreground {
        return foreground_verdict(facts, foreground, last_pass);
    }
    if matches!(facts.keeper, UnitProbe::Unknown(_) | UnitProbe::ToolMissing)
        || matches!(facts.timer, UnitProbe::Unknown(_) | UnitProbe::ToolMissing)
    {
        let reason = match (&facts.keeper, &facts.timer) {
            (UnitProbe::Unknown(detail), _) => {
                format!("the keeper unit cannot be probed: {detail}")
            }
            (_, UnitProbe::Unknown(detail)) => {
                format!("the timer unit cannot be probed: {detail}")
            }
            _ => "systemctl is not installed, so no systemd runner can be probed".to_owned(),
        };
        return RunnerVerdict {
            state: "unknown",
            via: "none",
            unit: None,
            detail: reason.clone(),
            problem: None,
            unknown_reason: Some(reason),
            last_pass,
        };
    }
    let detail = if keeper_active && facts.keeper_serves == Some(false) {
        format!("{KEEPER_UNIT} serves another registry and no timer is active")
    } else {
        "no keeper or timer is active".to_owned()
    };
    RunnerVerdict {
        state: "off",
        via: "none",
        unit: None,
        detail: detail.clone(),
        problem: Some(detail),
        unknown_reason: None,
        last_pass,
    }
}

/// Judge a foreground-runner record when no systemd runner gardens
/// (#3208): on while its process is the one that wrote it, in this
/// boot, with a fresh pass and the duty on; off otherwise.
fn foreground_verdict(
    facts: &RunnerFacts,
    foreground: &ForegroundFacts,
    last_pass: Option<Value>,
) -> RunnerVerdict {
    let verdict = |state, detail: String, problem: Option<String>, unknown_reason| RunnerVerdict {
        state,
        via: "foreground",
        unit: None,
        detail,
        problem,
        unknown_reason,
        last_pass: last_pass.clone(),
    };
    if !facts.duty_known {
        return verdict(
            "unknown",
            "the tab_hygiene duty cannot be read".to_owned(),
            None,
            Some("the tab_hygiene duty cannot be read from the watch configuration".to_owned()),
        );
    }
    if !facts.duty_on {
        let detail = "the tab_hygiene duty is off".to_owned();
        return verdict(
            "off",
            detail,
            Some("the foreground watch record stands with the tab_hygiene duty off".to_owned()),
            None,
        );
    }
    let problem = foreground
        .liveness_problem(facts.boot_id.as_deref())
        .or_else(|| match foreground.checked_at {
            None => Some("the foreground watch record names no pass time".to_owned()),
            Some(checked) if facts.now - checked > foreground.fresh_bound() => Some(format!(
                "the foreground watch's last pass is stale (last pass {:.0}s ago)",
                facts.now - checked
            )),
            Some(_) => None,
        });
    match problem {
        Some(problem) => verdict("off", problem.clone(), Some(problem), None),
        None => verdict(
            "on",
            format!(
                "a foreground agentctl watch (pid {}) is running and its last pass is fresh with tab_hygiene on",
                foreground.pid.unwrap_or_default()
            ),
            None,
            None,
        ),
    }
}

/// The remedy for a foreground watch beside an active systemd runner.
fn foreground_both_fix(unit: &str) -> String {
    format!(
        "stop one runner: stop the supervised foreground agentctl watch to keep {unit}, \
         or systemctl --user disable --now {unit} to keep the foreground watch, \
         then rerun agentctl tabs check"
    )
}

/// The both-runners-active remedy (#2878 S7): `tabs enable`
/// refuses while both runners run, so the fix disables one runner
/// first, then runs the kept runner's enable to clear the other
/// runner's boot listing (`disable --now` drops systemd enablement
/// but leaves a `restore.json` listing that would resurrect it).
fn both_active_fix(timer_name: &str) -> String {
    format!(
        "disable one runner: systemctl --user disable --now {timer_name} to keep the keeper \
         (then run agentctl tabs enable to clear the timer's boot listing), \
         or systemctl --user disable --now {KEEPER_UNIT} to keep the timer \
         (then run agentctl tabs enable --timer to clear the keeper's boot listing), \
         then rerun agentctl tabs check"
    )
}

/// The `tab_hygiene` object `status` and `list` carry per registry.
/// An `on` verdict carrying a proven problem (the other runner
/// boot-present, or both runners active) surfaces that problem in
/// `detail` and names its remedy in `fix` (#2878 M3): boot-both
/// must never read identical to clean while `tabs check` exits 1.
#[must_use]
pub fn status_object(registry: &Path, facts: &RunnerFacts, verdict: &RunnerVerdict) -> Value {
    let (detail, fix) = match (&verdict.problem, verdict.state) {
        (Some(problem), "on") => {
            let foreground_conflict = verdict.via != "foreground"
                && facts
                    .foreground
                    .as_ref()
                    .is_some_and(|foreground| foreground.live(facts.boot_id.as_deref()));
            let fix = if verdict.via == "watch" && facts.timer == UnitProbe::Active {
                both_active_fix(&timer_unit(registry))
            } else if foreground_conflict {
                foreground_both_fix(verdict.unit.as_deref().unwrap_or(KEEPER_UNIT))
            } else if verdict.via == "timer" {
                "agentctl tabs enable --timer".to_owned()
            } else {
                "agentctl tabs enable".to_owned()
            };
            (format!("{}; {problem}", verdict.detail), json!(fix))
        }
        _ => (
            verdict.detail.clone(),
            if verdict.state == "off" && verdict.via == "foreground" {
                json!(FOREGROUND_FIX)
            } else if verdict.state == "off" {
                json!("agentctl tabs enable")
            } else {
                Value::Null
            },
        ),
    };
    json!({
        "state": verdict.state,
        "via": verdict.via,
        "unit": verdict.unit,
        "duty_tab_hygiene": if facts.duty_known { json!(facts.duty_on) } else { Value::Null },
        "pin_reason": facts.pin.display_reason(),
        "last_pass": verdict.last_pass,
        "fix": fix,
        "detail": detail,
    })
}

/// The stderr warning for a verdict: exactly when the state is
/// `off` (never for `pinned-off`, a deliberate opt-out, or `unknown`).
#[must_use]
pub fn off_warning(verdict: &RunnerVerdict) -> Option<&'static str> {
    (verdict.state == "off").then_some(OFF_WARNING)
}

/// The `tab_hygiene` object an ordinary command carries, when it
/// carries one (#3402).
///
/// `list` and `status` say nothing about gardening on a host with no
/// `systemctl`, no foreground watch and no pin: there is no runner
/// anybody configured, only a tool that isn't there, and section 8.3
/// doesn't give machine-readable output a pass on that. Asking by
/// name still gets the whole answer, since `tabs check` judges these
/// same facts and names the missing tool as its unproven reason. A
/// pin, a foreground watch, or a probe that ran and failed all keep
/// their object, because each of those is a fact about this registry.
#[must_use]
pub fn ordinary_status_object(
    registry: &Path,
    facts: &RunnerFacts,
    verdict: &RunnerVerdict,
) -> Option<Value> {
    let absent_tool_only = facts.keeper == UnitProbe::ToolMissing
        && facts.timer == UnitProbe::ToolMissing
        && facts.foreground.is_none()
        && verdict.state == "unknown";
    (!absent_tool_only).then(|| status_object(registry, facts, verdict))
}

/// Detect and judge one registry's gardening state in one call.
#[must_use]
pub fn status_for(
    registry: &Path,
    host: &dyn Host,
    health_path: Option<&Path>,
) -> (RunnerFacts, RunnerVerdict, Value) {
    let facts = detect_runner(registry, host, health_path);
    let verdict = runner_verdict(&facts, registry);
    let object = status_object(registry, &facts, &verdict);
    (facts, verdict, object)
}

/// One `tabs check` row: a violation, a held row, or an unproven row.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckRow {
    /// The invariant or unproven reason name.
    pub name: String,
    /// The evidence, one line.
    pub evidence: String,
    /// The fix, when one is known.
    pub fix: Option<String>,
}

impl CheckRow {
    fn new(name: &str, evidence: impl Into<String>, fix: Option<String>) -> Self {
        Self {
            name: name.to_owned(),
            evidence: evidence.into(),
            fix,
        }
    }

    fn as_json(&self) -> Value {
        json!({"name": self.name, "evidence": self.evidence, "fix": self.fix})
    }

    fn text(&self, kind: &str) -> String {
        match &self.fix {
            Some(fix) => format!("{kind} {}: {} (fix: {fix})", self.name, self.evidence),
            None => format!("{kind} {}: {}", self.name, self.evidence),
        }
    }
}

/// The `tabs check` verdict: document, text rows, and exit code.
#[derive(Clone, Debug)]
pub struct CheckReport {
    /// Schema `agentctl-tabs-check/v1`.
    pub document: Value,
    /// One row per violation, held, and unproven entry, then a summary.
    pub text: String,
    /// 0 clean, 1 violations, 2 cannot prove clean.
    pub exit_code: i32,
}

struct StrayFact {
    pane_id: String,
    tab_id: String,
    why: String,
    /// Total idle time (now minus first seen), not time past grace.
    idle_seconds: f64,
    grace_seconds: f64,
}

struct OrphanFact {
    tab_id: String,
    grace_remaining_seconds: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
enum ViewerState {
    Alive,
    Dead(String),
    /// A protected coordinator's live stale tail (#2733): reported as
    /// held, never a violation automation could act on.
    StaleTailProtected(String),
    Unprobed(String),
}

struct ViewerFact {
    agent: String,
    tab: Option<String>,
    state: ViewerState,
}

struct CoordinatorFact {
    name: String,
    tab: Option<String>,
    actual: Option<usize>,
    expected: Option<usize>,
    front: Vec<String>,
    problem: Option<String>,
}

struct CheckFacts {
    own_workspace: Option<String>,
    own_reason: Option<String>,
    incomplete: Vec<String>,
    herdr_error: Option<String>,
    config_error: Option<String>,
    shown: Vec<String>,
    ranked: Vec<(String, crate::tab_order::OrderKey)>,
    order_proven: bool,
    coordinator: Option<CoordinatorFact>,
    strays: Vec<StrayFact>,
    orphans: Vec<OrphanFact>,
    viewers: Vec<ViewerFact>,
    verdict: RunnerVerdict,
    pin: PinState,
    /// The effective `tab_hygiene` duty, when readable (#2791).
    duty_on: Option<bool>,
    runner: Value,
    checked_at: f64,
    /// Why the config could not follow the registry designation
    /// (#2733). Reported only: it is no violation or unproven row, so
    /// the exit code still rests on the drift the rows prove.
    designation_problem: Option<String>,
}

const APPLY_FIX: &str = "let the keeper garden it, or run one pass now: agentctl tabs --apply";
const ENABLE_FIX: &str = "run agentctl tabs enable";
const ENABLE_TIMER_FIX: &str = "run agentctl tabs enable --timer";

// The openings and fixes of the `tab-hygiene` failures
// `verify_row` can produce, shared with the manifest's closed
// projection (#3437 review). The projection classifies on these
// rather than trusting a failing row's text, so the producer and
// the classifier name the same strings.
pub(crate) const CONFIG_UNREADABLE_EVIDENCE: &str = "the watch configuration cannot be read";
pub(crate) const TAB_INVARIANTS_BROKEN_EVIDENCE: &str = "tab invariants broken: ";
pub(crate) const TAB_INVARIANTS_UNPROVEN_EVIDENCE: &str = "tab invariants cannot be proven: ";
pub(crate) const CONFIG_UNREADABLE_FIX: &str =
    "fix watch.json or restore.json in the registry, then rerun agentctl tabs check";
pub(crate) const TAB_INVARIANTS_FIX: &str = "run agentctl tabs check and fix what it names";

/// The fix for one dead viewer (#2791). A keeper pass heals only
/// when nothing makes it report-only, so a pin or a duty that is off
/// is named first; repair recreates a named viewer despite either,
/// and refuses an unnamed one.
fn dead_viewer_fix(facts: &CheckFacts, viewer: &ViewerFact) -> String {
    let mut blockers = Vec::new();
    if facts.pin.display_reason().is_some() {
        blockers.push(format!("delete REGISTRY/{PIN_FILE} deliberately"));
    }
    if facts.duty_on == Some(false) {
        blockers.push("enable the tab_hygiene duty".to_owned());
    }
    let keeper = if blockers.is_empty() {
        "recreate the viewer with one keeper pass: agentctl watch --once".to_owned()
    } else {
        format!(
            "{}, then recreate the viewer with one keeper pass: agentctl watch --once",
            blockers.join(" and ")
        )
    };
    if viewer.tab.is_some() {
        format!("{keeper}, or at once with agentctl repair {}", viewer.agent)
    } else {
        keeper
    }
}

/// Judge check facts into rows and an exit code. Pure: the same facts
/// always judge alike, which is what lets `team verify` delegate here
/// and never disagree with `tabs check`.
fn evaluate_check(facts: &CheckFacts) -> (Vec<CheckRow>, Vec<CheckRow>, Vec<CheckRow>, i32) {
    let mut violations = Vec::new();
    let mut held = Vec::new();
    let mut unproven = Vec::new();
    // Runner and duty rows: a pin holds them; a proven problem is the
    // hygiene-daemon-dead violation; an unprovable runner is unproven.
    if let Some(reason) = facts.pin.display_reason() {
        held.push(CheckRow::new(
            "hygiene-daemon-dead",
            format!("pinned off: {reason}; runner and duty state held"),
            None,
        ));
    } else if let Some(problem) = &facts.verdict.problem {
        // Both runners active (#2878 S7): `tabs enable` refuses in
        // that state, so the fix names disabling one runner first.
        // Boot-both on the timer side (#2878 M3): plain
        // `tabs enable` refuses while the timer runs and steers to
        // a runner switch, while `tabs enable --timer` clears the
        // keeper's boot presence directly, so name that.
        let both_active =
            facts.runner["keeper"]["active"] == true && facts.runner["timer"]["active"] == true;
        let foreground_conflict =
            facts.runner["foreground"]["live"] == true && facts.verdict.via != "foreground";
        let fix = if both_active {
            both_active_fix(
                facts.runner["timer"]["unit"]
                    .as_str()
                    .unwrap_or("the tab-hygiene timer"),
            )
        } else if foreground_conflict {
            foreground_both_fix(facts.verdict.unit.as_deref().unwrap_or(KEEPER_UNIT))
        } else if facts.verdict.via == "foreground" {
            FOREGROUND_FIX.to_owned()
        } else if facts.verdict.state == "on" && facts.verdict.via == "timer" {
            ENABLE_TIMER_FIX.to_owned()
        } else {
            ENABLE_FIX.to_owned()
        };
        violations.push(CheckRow::new(
            "hygiene-daemon-dead",
            format!("{problem}; {}", facts.verdict.detail),
            Some(fix),
        ));
    } else if let Some(reason) = &facts.verdict.unknown_reason {
        // A probe that cannot run at all (no systemd) names the
        // foreground runner as the way to prove gardening (#3208).
        let fix = if facts.verdict.via == "none" {
            "read the runner units with systemctl --user show; on a host without systemd, \
             run agentctl --registry REGISTRY watch under a supervisor \
             (agentctl userguide: Hosts without systemd)"
        } else {
            "read the runner units with systemctl --user show"
        };
        unproven.push(CheckRow::new(
            "runner-unproven",
            reason.clone(),
            Some(fix.to_owned()),
        ));
    }
    if let Some(error) = &facts.config_error {
        // The census and planner need the watch configuration, so
        // live-tab rows cannot be judged; the runner rows above
        // still stand (#2878 S3).
        unproven.push(CheckRow::new(
            "config-unreadable",
            format!("{CONFIG_UNREADABLE_EVIDENCE}: {error}"),
            Some(CONFIG_UNREADABLE_FIX.to_owned()),
        ));
        return finish(violations, held, unproven);
    }
    if let Some(error) = &facts.herdr_error {
        unproven.push(CheckRow::new(
            "herdr-unreachable",
            format!("Herdr cannot be read: {error}"),
            Some("start Herdr, then rerun agentctl tabs check".to_owned()),
        ));
        return finish(violations, held, unproven);
    }
    if facts.own_workspace.is_none() {
        unproven.push(CheckRow::new(
            "own-workspace-unresolved",
            facts
                .own_reason
                .clone()
                .unwrap_or_else(|| "no own workspace resolved".to_owned()),
            Some(
                "set the workspace label in profiles.json and keep a verified agent in it"
                    .to_owned(),
            ),
        ));
        return finish(violations, held, unproven);
    }
    let complete = facts.incomplete.is_empty();
    if !complete {
        unproven.push(CheckRow::new(
            "records-incomplete",
            format!("census incomplete: {}", facts.incomplete.join("; ")),
            Some("fix the census evidence named here, then rerun agentctl tabs check".to_owned()),
        ));
    }
    // Coordinator-first and order drift rest on the shown order and the
    // ranked records: both need a proven socket order and a complete
    // census, or the row would judge a guess.
    if !facts.order_proven {
        unproven.push(CheckRow::new(
            "tab-order-unproven",
            "the shown tab order cannot be proven (no Herdr socket order)",
            Some("run against the Herdr serving the registry".to_owned()),
        ));
    } else if complete {
        match &facts.coordinator {
            None => unproven.push(CheckRow::new(
                "coordinator-unproven",
                "no designated coordinator is recorded",
                Some("designate one: agentctl coordinator set NAME".to_owned()),
            )),
            Some(coordinator) => match (
                &coordinator.problem,
                coordinator.actual,
                coordinator.expected,
            ) {
                (Some(problem), _, _) => unproven.push(CheckRow::new(
                    "coordinator-unproven",
                    problem.clone(),
                    Some("bring the coordinator's tab into the own workspace".to_owned()),
                )),
                (None, Some(actual), Some(expected)) if actual > expected => {
                    violations.push(CheckRow::new(
                        "coordinator-tab-not-first",
                        format!(
                            "coordinator {} tab {} is managed tab index {actual}, expected index {expected}; front managed tabs: {}",
                            coordinator.name,
                            coordinator.tab.as_deref().unwrap_or("?"),
                            coordinator.front.join(", ")
                        ),
                        Some(APPLY_FIX.to_owned()),
                    ));
                }
                _ => {}
            },
        }
        let canonical = crate::tab_order::canonical_tabs(&facts.ranked);
        let names: BTreeMap<&str, &str> = facts
            .ranked
            .iter()
            .map(|(tab, key)| (tab.as_str(), key.name.as_str()))
            .collect();
        for (index, tab) in facts.shown.iter().enumerate() {
            let canonical_index = canonical.iter().position(|candidate| candidate == tab);
            if canonical_index != Some(index) {
                violations.push(CheckRow::new(
                    "tab-order-drift",
                    format!(
                        "tab {tab} ({}) is at index {index}, canonical index {}",
                        names.get(tab.as_str()).copied().unwrap_or("unmanaged"),
                        canonical_index
                            .map(|found| found.to_string())
                            .unwrap_or_else(|| "none".to_owned())
                    ),
                    Some(APPLY_FIX.to_owned()),
                ));
            }
        }
    }
    for stray in &facts.strays {
        violations.push(CheckRow::new(
            "stray-bare-shells",
            format!(
                "pane {} in tab {}: {}; idle {:.0}s, past the {:.0}s grace",
                stray.pane_id, stray.tab_id, stray.why, stray.idle_seconds, stray.grace_seconds
            ),
            Some(APPLY_FIX.to_owned()),
        ));
    }
    for orphan in &facts.orphans {
        let grace = match orphan.grace_remaining_seconds {
            Some(remaining) if remaining > 0.0 => {
                format!("; {remaining:.0}s of close grace remain")
            }
            Some(_) => "; past close grace".to_owned(),
            None => "; close grace unknown".to_owned(),
        };
        violations.push(CheckRow::new(
            "orphan-tabs",
            format!(
                "tab {}: orphan proof holds (listed, seat record gone, no pane, Herdr reports zero panes){grace}",
                orphan.tab_id
            ),
            Some(APPLY_FIX.to_owned()),
        ));
    }
    for viewer in &facts.viewers {
        match &viewer.state {
            ViewerState::Alive => {}
            ViewerState::Dead(reason) => violations.push(CheckRow::new(
                "dead-viewer",
                format!(
                    "agent {} viewer tab {}: {reason}",
                    viewer.agent,
                    viewer.tab.as_deref().unwrap_or("none")
                ),
                Some(dead_viewer_fix(facts, viewer)),
            )),
            ViewerState::StaleTailProtected(reason) => held.push(CheckRow::new(
                "stale-tail-protected",
                format!(
                    "agent {} viewer tab {}: {reason}; protected coordinator",
                    viewer.agent,
                    viewer.tab.as_deref().unwrap_or("none")
                ),
                Some(format!(
                    "replaced only by a deliberate turnover: agentctl repair {}",
                    viewer.agent
                )),
            )),
            ViewerState::Unprobed(reason) => unproven.push(CheckRow::new(
                "viewer-unprobed",
                format!("agent {} viewer: {reason}", viewer.agent),
                Some("rerun agentctl tabs check when Herdr answers".to_owned()),
            )),
        }
    }
    finish(violations, held, unproven)
}

fn finish(
    violations: Vec<CheckRow>,
    held: Vec<CheckRow>,
    unproven: Vec<CheckRow>,
) -> (Vec<CheckRow>, Vec<CheckRow>, Vec<CheckRow>, i32) {
    // Precedence (#2878): a proven violation wins over unproven rows
    // (exit 1); unproven alone is 2; neither is 0. Held rows alone
    // are clean: a pin stops the keeper, not the facts.
    let exit_code = if !violations.is_empty() {
        1
    } else if !unproven.is_empty() {
        2
    } else {
        0
    };
    (violations, held, unproven, exit_code)
}

fn runner_json(facts: &RunnerFacts, verdict: &RunnerVerdict, registry: &Path) -> Value {
    let active = |probe: &UnitProbe| match probe {
        UnitProbe::Active => json!(true),
        UnitProbe::Inactive => json!(false),
        UnitProbe::Unknown(_) | UnitProbe::ToolMissing => Value::Null,
    };
    json!({
        "state": verdict.state,
        "via": verdict.via,
        "unit": verdict.unit,
        "keeper": {"unit": KEEPER_UNIT, "active": active(&facts.keeper)},
        "timer": {"unit": timer_unit(registry), "active": active(&facts.timer)},
        "foreground": facts.foreground.as_ref().map(|foreground| json!({
            "pid": foreground.pid,
            "live": foreground.live(facts.boot_id.as_deref()),
            "checked_at": foreground.checked_at,
        })),
        "duty_tab_hygiene": if facts.duty_known { json!(facts.duty_on) } else { Value::Null },
    })
}

fn check_report(facts: &CheckFacts) -> CheckReport {
    let (violations, held, unproven, exit_code) = evaluate_check(facts);
    let mut document = json!({
        "schema": CHECK_SCHEMA,
        "ok": exit_code == 0,
        "violations": violations.iter().map(CheckRow::as_json).collect::<Vec<_>>(),
        "held": held.iter().map(CheckRow::as_json).collect::<Vec<_>>(),
        "unproven": unproven.iter().map(CheckRow::as_json).collect::<Vec<_>>(),
        "own_workspace": facts.own_workspace,
        "runner": facts.runner,
        "checked_at": facts.checked_at,
        "version": env!("CARGO_PKG_VERSION"),
    });
    if let Some(problem) = &facts.designation_problem {
        document["designation_problem"] = json!(problem);
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(problem) = &facts.designation_problem {
        lines.push(format!("designation_problem: {problem}"));
    }
    lines.extend(violations.iter().map(|row| row.text("violation")));
    lines.extend(held.iter().map(|row| row.text("held")));
    lines.extend(unproven.iter().map(|row| row.text("unproven")));
    let verdict_word = match exit_code {
        0 => "ok: all tab invariants hold",
        1 => "violations found",
        _ => "cannot prove the workspace clean",
    };
    lines.push(format!(
        "agentctl tabs check: {verdict_word} (own workspace {}, runner {})",
        facts.own_workspace.as_deref().unwrap_or("unresolved"),
        facts.runner["via"].as_str().unwrap_or("none")
    ));
    CheckReport {
        document,
        text: lines.join("\n"),
        exit_code,
    }
}

/// The `team verify` `tab-hygiene` row for one check report: pass only
/// when the check is clean, held when a pin holds the runner rows and
/// the live tabs prove clean, fail otherwise — the same evaluator, so
/// the two verdicts cannot disagree.
#[must_use]
pub fn verify_row(report: &CheckReport) -> Value {
    let document = &report.document;
    let names = |key: &str| -> Vec<String> {
        document[key]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    // A watch configuration that wouldn't load names its file here,
    // ahead of the row names (#3437 review). The names alone said
    // only `config-unreadable`, while the file and the reason are
    // what an operator has to act on; a runner violation beside it
    // mustn't be the reason that name goes missing either, since no
    // live tab was judged at all. That loader text can quote the
    // file itself, so it belongs to this standalone row only: the
    // manifest's closed projection replaces the whole line with a
    // class.
    let config_error = document["unproven"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "config-unreadable"));
    // Held only when nothing is broken and nothing is unproven: a pin
    // holds the runner rows, never the live-tab facts, so a pinned
    // registry with a broken or unprovable tab still fails here exactly
    // as `tabs check` exits nonzero for it.
    let (status, evidence, fix) = if let Some(row) = config_error {
        // The other names ride behind the file, since a dead runner
        // or an unchecked journal beside it is still a failure the
        // standalone check names.
        let mut others = names("violations");
        others.extend(
            names("unproven")
                .into_iter()
                .filter(|name| name != "config-unreadable"),
        );
        let mut evidence = row["evidence"]
            .as_str()
            .unwrap_or(CONFIG_UNREADABLE_EVIDENCE)
            .to_owned();
        if !others.is_empty() {
            evidence.push_str(&format!("; also {}", others.join(", ")));
        }
        ("fail", evidence, row["fix"].as_str().map(str::to_owned))
    } else if !names("violations").is_empty() {
        (
            "fail",
            format!(
                "{TAB_INVARIANTS_BROKEN_EVIDENCE}{}",
                names("violations").join(", ")
            ),
            Some(TAB_INVARIANTS_FIX.to_owned()),
        )
    } else if !names("unproven").is_empty() {
        (
            "fail",
            format!(
                "{TAB_INVARIANTS_UNPROVEN_EVIDENCE}{}",
                names("unproven").join(", ")
            ),
            Some(TAB_INVARIANTS_FIX.to_owned()),
        )
    } else if !names("held").is_empty() {
        (
            "held",
            document["held"][0]["evidence"]
                .as_str()
                .unwrap_or("pinned off")
                .to_owned(),
            None,
        )
    } else {
        (
            "pass",
            format!(
                "tab gardening on via {}; all tab invariants hold",
                document["runner"]["via"].as_str().unwrap_or("none")
            ),
            None,
        )
    };
    json!({
        "name": "tab-hygiene",
        "status": status,
        "subject": Value::Null,
        "evidence": evidence,
        "fix": fix,
    })
}

/// The close-time re-check rules applied to a dry run's proposed
/// closes against the dry-run facts (#2878): the enable gate. Every
/// proposed pane close must pass [`crate::tabs::recheck_close_pane`]
/// and every proposed orphan close [`crate::tabs::recheck_close_tab`]
/// with the census facts as the fresh reads — a planner proposal its
/// own re-checks would refuse never enables.
///
/// # Errors
///
/// The first proposed close that fails, naming its target and reason.
pub(crate) fn recheck_proposed_closes(dry: &DryRunFacts) -> std::result::Result<(), String> {
    let own = dry
        .own_workspace
        .as_deref()
        .ok_or_else(|| "no own workspace".to_owned())?;
    let protected = crate::tabs::protected_tabs(&dry.pane_facts, &dry.agents, &dry.evidence);
    for action in &dry.proposed {
        // #2733: the planner never proposes one, and the enable gate
        // refuses a protected close however it was proposed.
        let close_tab = match action {
            crate::tabs::TabAction::ClosePane { tab_id, .. }
            | crate::tabs::TabAction::CloseTab { tab_id, .. } => Some(tab_id),
            _ => None,
        };
        if let Some(tab) = close_tab.filter(|tab| protected.contains(*tab)) {
            return Err(format!("tab {tab}: protected coordinator tab"));
        }
        match action {
            crate::tabs::TabAction::ClosePane { pane_id, .. } => {
                let pane = dry
                    .pane_facts
                    .iter()
                    .find(|fact| &fact.pane_id == pane_id)
                    .ok_or_else(|| {
                        format!("pane {pane_id}: proposed close names no census pane")
                    })?;
                let tab_named = dry.evidence.seats.iter().any(|seat| {
                    seat.tab_id.as_deref() == Some(pane.tab_id.as_str())
                        || seat.live_tab() == Some(pane.tab_id.as_str())
                }) || dry
                    .agents
                    .iter()
                    .any(|agent| agent.viewer_tab_id.as_deref() == Some(pane.tab_id.as_str()));
                let fresh = crate::tabs::FreshPane {
                    claimed: Ok(crate::tabs::claimed_by_id(pane, &dry.agents) || tab_named),
                    located: Ok((
                        pane.workspace_id.clone(),
                        Some(pane.tab_id.clone()),
                        pane.terminal_id.clone(),
                    )),
                    idle_shell: pane
                        .idle_shell
                        .ok_or_else(|| "pane was not probed".to_owned()),
                    composer_text: Ok(pane.composer_text),
                };
                crate::tabs::recheck_close_pane(pane, own, &fresh)
                    .map_err(|refusal| format!("pane {pane_id}: {}", refusal.reason))?;
            }
            crate::tabs::TabAction::CloseTab { tab_id, why }
                if why == crate::tabs::ORPHAN_TAB_WHY =>
            {
                let scoped: Vec<crate::client::Pane> = dry
                    .panes
                    .iter()
                    .filter(|pane| pane.workspace_id == own)
                    .cloned()
                    .collect();
                let viewer_tabs: Vec<String> = dry
                    .agents
                    .iter()
                    .filter_map(|agent| agent.viewer_tab_id.clone())
                    .collect();
                let fresh = crate::tabs::FreshTab {
                    seats: Ok((dry.evidence.seats.clone(), viewer_tabs)),
                    scoped_panes: Ok(scoped),
                    listed: Ok(dry.evidence.listed_tabs.clone()),
                    report: dry
                        .evidence
                        .tab_reports
                        .get(tab_id)
                        .cloned()
                        .unwrap_or_else(|| Err("no tab report".to_owned())),
                };
                crate::tabs::recheck_close_tab(tab_id, own, &fresh)
                    .map_err(|refusal| format!("tab {tab_id}: {}", refusal.reason))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The grace clocks a check judges with: the standalone recorded
/// clocks the listing trusts, merged with the keeper's health clocks
/// when the health belongs to this boot and an observing pass stamped
/// them recently (#2912: a pin or duty-off stretch refreshes health
/// without observing a clock). A clock from either runner proves the
/// idle time; the earlier first-seen wins.
fn merged_clocks(
    registry: &Path,
    host: &dyn Host,
    facts: &RunnerFacts,
) -> (BTreeMap<String, f64>, BTreeMap<String, f64>) {
    let (mut bare, mut tabs) = crate::restore::recorded_grace_clocks(registry, host);
    if let Some(health) = &facts.health {
        let same_boot = match (&facts.boot_id, &health.boot_id) {
            (Some(boot), Some(health_boot)) => boot == health_boot,
            _ => false,
        };
        if same_boot && crate::restore::hygiene_clocks_fresh(health.clocks_checked_at, host.now()) {
            for (pane, since) in &health.bare_since {
                bare.entry(pane.clone())
                    .and_modify(|known| *known = known.min(*since))
                    .or_insert(*since);
            }
            for (tab, since) in &health.tab_since {
                tabs.entry(tab.clone())
                    .and_modify(|known| *known = known.min(*since))
                    .or_insert(*since);
            }
        }
    }
    (bare, tabs)
}

/// Prove each running headless agent's recorded viewer, read-only:
/// a viewer is dead when its tab is gone, holds no pane, holds only a
/// proven idle shell, or is a stale tail viewer; a pane that cannot
/// be probed is unprobed, never typed into and never called dead.
fn viewer_facts(dry: &DryRunFacts, own: &str, complete: bool, now: f64) -> Vec<ViewerFact> {
    let mut viewers = Vec::new();
    for agent in dry
        .agents
        .iter()
        .filter(|agent| agent.headless && agent.lifecycle == "running")
    {
        let Some(tab) = agent.viewer_tab_id.clone() else {
            viewers.push(ViewerFact {
                agent: agent.name.clone(),
                tab: None,
                state: ViewerState::Dead("no recorded viewer tab".to_owned()),
            });
            continue;
        };
        let panes: Vec<&crate::tabs::PaneFacts> = dry
            .pane_facts
            .iter()
            .filter(|fact| fact.tab_id == tab)
            .collect();
        if panes.is_empty() {
            let reason = if dry.evidence.listed_tabs.contains(&tab) {
                "viewer tab holds no live pane"
            } else {
                "viewer tab no longer exists"
            };
            viewers.push(ViewerFact {
                agent: agent.name.clone(),
                tab: Some(tab),
                state: if complete {
                    ViewerState::Dead(reason.to_owned())
                } else {
                    ViewerState::Unprobed(format!("{reason} (census incomplete)"))
                },
            });
            continue;
        }
        if panes.iter().any(|fact| fact.workspace_id != own) {
            viewers.push(ViewerFact {
                agent: agent.name.clone(),
                tab: Some(tab),
                state: ViewerState::Unprobed("viewer tab is outside the own workspace".to_owned()),
            });
            continue;
        }
        // The census facts alone (#2791): no fresh probe here may
        // bypass the census budget that left a viewer unprobed.
        let alive = panes.iter().any(|fact| fact.idle_shell == Some(false));
        let unprobed = panes.iter().find_map(|fact| {
            if dry.unreadable_panes.contains(&fact.pane_id) {
                Some(format!("viewer pane {} could not be read", fact.pane_id))
            } else if fact.idle_shell.is_none() {
                Some(format!(
                    "viewer pane {} was not probed inside the census budget",
                    fact.pane_id
                ))
            } else {
                None
            }
        });
        let state = if alive && agent.viewer_is_tail {
            if dry.evidence.protected_coordinators.contains(&agent.name) {
                ViewerState::StaleTailProtected("viewer is a stale tail viewer".to_owned())
            } else {
                ViewerState::Dead("viewer is a stale tail viewer".to_owned())
            }
        } else if alive {
            ViewerState::Alive
        } else if let Some(reason) = unprobed {
            ViewerState::Unprobed(reason)
        } else if crate::tabs::viewer_is_young(agent.viewer_created_at, now) {
            ViewerState::Unprobed("viewer was just created and is still starting".to_owned())
        } else {
            ViewerState::Dead("viewer pane is a proven idle shell".to_owned())
        };
        viewers.push(ViewerFact {
            agent: agent.name.clone(),
            tab: Some(tab),
            state,
        });
    }
    viewers
}

fn coordinator_fact(dry: &DryRunFacts, config: &RestoreConfig) -> Option<CoordinatorFact> {
    let name = config.coordinator.clone()?;
    let managed: Vec<&str> = dry
        .ranked
        .iter()
        .filter(|(_, key)| key.class != crate::tab_order::CLASS_UNMANAGED)
        .map(|(tab, _)| tab.as_str())
        .collect();
    let canonical = crate::tab_order::canonical_tabs(&dry.ranked);
    let class_of: BTreeMap<&str, u8> = dry
        .ranked
        .iter()
        .map(|(tab, key)| (tab.as_str(), key.class))
        .collect();
    let canonical_managed: Vec<&str> = canonical
        .iter()
        .map(String::as_str)
        .filter(|tab| {
            class_of
                .get(tab)
                .is_some_and(|class| *class != crate::tab_order::CLASS_UNMANAGED)
        })
        .collect();
    let Some(agent) = dry.agents.iter().find(|agent| agent.name == name) else {
        return Some(CoordinatorFact {
            name: name.clone(),
            tab: None,
            actual: None,
            expected: None,
            front: Vec::new(),
            problem: Some(format!(
                "designated coordinator {name} has no readable record"
            )),
        });
    };
    let seat_tab = agent
        .pane_id
        .as_deref()
        .and_then(|pane| {
            dry.pane_facts
                .iter()
                .find(|fact| fact.pane_id == pane)
                .map(|fact| fact.tab_id.clone())
        })
        .or_else(|| agent.viewer_tab_id.clone());
    let Some(tab) = seat_tab
        .clone()
        .filter(|tab| managed.contains(&tab.as_str()))
    else {
        return Some(CoordinatorFact {
            name: name.clone(),
            tab: seat_tab,
            actual: None,
            expected: None,
            front: Vec::new(),
            problem: Some(format!(
                "coordinator {name} has no seat or viewer tab among the own workspace's managed tabs"
            )),
        });
    };
    let actual = managed.iter().position(|candidate| *candidate == tab);
    let expected = canonical_managed
        .iter()
        .position(|candidate| *candidate == tab);
    let front = actual
        .map(|index| {
            managed[..=index]
                .iter()
                .map(|tab| {
                    let owner = dry
                        .ranked
                        .iter()
                        .find(|(ranked_tab, _)| ranked_tab == tab)
                        .map(|(_, key)| key.name.as_str())
                        .unwrap_or("unmanaged");
                    format!("{tab} ({owner})")
                })
                .collect()
        })
        .unwrap_or_default();
    Some(CoordinatorFact {
        name,
        tab: Some(tab),
        actual,
        expected,
        front,
        problem: None,
    })
}

/// Run the read-only violation check (#2878): the census and planner
/// dry-run facts, the canonical order, the viewer proof, and runner
/// detection, judged by [`evaluate_check`]. Writes nothing: no Herdr
/// move, close, rename, or typing; no registry, health, or grace
/// write; no send; no unit change.
#[must_use]
pub fn tabs_check<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    health_path: Option<&Path>,
) -> CheckReport {
    // #2733: check follows the registry designation like listing and
    // apply, and reports a problem without letting it move the exit.
    let mut resolved = config.clone();
    let designation = crate::restore::designation_problem(client, registry, &mut resolved);
    let config = &resolved;
    let facts = detect_runner_timed(registry, host, health_path, Duration::from_secs(30));
    let verdict = runner_verdict(&facts, registry);
    let runner = runner_json(&facts, &verdict, registry);
    let base = |herdr_error: Option<String>| CheckFacts {
        own_workspace: None,
        own_reason: None,
        incomplete: Vec::new(),
        herdr_error,
        config_error: None,
        shown: Vec::new(),
        ranked: Vec::new(),
        order_proven: false,
        coordinator: None,
        strays: Vec::new(),
        orphans: Vec::new(),
        viewers: Vec::new(),
        verdict: verdict.clone(),
        pin: facts.pin.clone(),
        duty_on: facts.duty_known.then_some(facts.duty_on),
        runner: runner.clone(),
        checked_at: facts.now,
        designation_problem: designation.clone(),
    };
    let dry = match crate::restore::tabs_dry_run(client, registry, config, host, socket) {
        Ok(dry) => dry,
        Err(error) => return check_report(&base(Some(error.to_string()))),
    };
    let complete = dry.incomplete.is_empty();
    let grace = config.bare_shell_grace_seconds as f64;
    let (bare_since, tab_since) = merged_clocks(registry, host, &facts);
    let mut strays = Vec::new();
    let mut orphans = Vec::new();
    if complete && dry.own_workspace.is_some() {
        {
            let (_, actions) = crate::tabs::plan(
                &dry.pane_facts,
                &dry.order_tabs,
                &dry.agents,
                &bare_since,
                &tab_since,
                facts.now,
                grace,
                &dry.evidence,
            );
            for action in actions {
                if let crate::tabs::TabAction::ClosePane {
                    pane_id,
                    tab_id,
                    why,
                } = action
                {
                    strays.push(StrayFact {
                        idle_seconds: bare_since
                            .get(&pane_id)
                            .map(|since| facts.now - since)
                            .unwrap_or(grace),
                        grace_seconds: grace,
                        pane_id,
                        tab_id,
                        why,
                    });
                }
            }
            let live_tabs: std::collections::BTreeSet<&str> = dry
                .pane_facts
                .iter()
                .map(|fact| fact.tab_id.as_str())
                .collect();
            for (_, tab) in dry
                .order_tabs
                .iter()
                .filter(|(_, tab)| !live_tabs.contains(tab.as_str()))
            {
                if crate::tabs::orphan_proof(tab, &dry.pane_facts, &dry.agents, &dry.evidence)
                    .is_ok()
                {
                    orphans.push(OrphanFact {
                        tab_id: tab.clone(),
                        grace_remaining_seconds: tab_since
                            .get(tab)
                            .map(|since| (grace - (facts.now - since)).max(0.0)),
                    });
                }
            }
        }
    }
    let viewers = match dry.own_workspace.as_deref() {
        Some(own) => viewer_facts(&dry, own, complete, facts.now),
        None => Vec::new(),
    };
    check_report(&CheckFacts {
        own_workspace: dry.own_workspace.clone(),
        own_reason: dry.own_reason.clone(),
        incomplete: dry.incomplete.clone(),
        herdr_error: None,
        config_error: None,
        shown: dry.order_tabs.iter().map(|(_, tab)| tab.clone()).collect(),
        ranked: dry.ranked.clone(),
        order_proven: dry.order_from_socket,
        coordinator: coordinator_fact(&dry, config),
        strays,
        orphans,
        viewers,
        verdict,
        pin: facts.pin.clone(),
        duty_on: facts.duty_known.then_some(facts.duty_on),
        runner,
        checked_at: facts.now,
        designation_problem: designation,
    })
}

/// The `tabs check` report when the watch configuration cannot be
/// loaded (#2878 S3): runner detection still judges what it can,
/// the config failure is an unproven row, and the report keeps the
/// JSON shape and exit-code precedence instead of a bare load error.
#[must_use]
pub fn tabs_check_config_error(
    registry: &Path,
    host: &dyn Host,
    health_path: Option<&Path>,
    error: String,
) -> CheckReport {
    let facts = detect_runner_timed(registry, host, health_path, Duration::from_secs(30));
    let verdict = runner_verdict(&facts, registry);
    check_report(&CheckFacts {
        own_workspace: None,
        own_reason: None,
        incomplete: Vec::new(),
        herdr_error: None,
        config_error: Some(error),
        shown: Vec::new(),
        ranked: Vec::new(),
        order_proven: false,
        coordinator: None,
        strays: Vec::new(),
        orphans: Vec::new(),
        viewers: Vec::new(),
        verdict: verdict.clone(),
        pin: facts.pin.clone(),
        duty_on: facts.duty_known.then_some(facts.duty_on),
        runner: runner_json(&facts, &verdict, registry),
        checked_at: facts.now,
        designation_problem: None,
    })
}

/// One `tabs enable` or `tabs disable` report.
#[derive(Clone, Debug)]
pub struct CommandReport {
    /// The JSON document to print.
    pub document: Value,
    /// The process exit code.
    pub exit_code: i32,
}

/// How `tabs enable` installs and verifies.
#[derive(Clone, Debug)]
pub struct EnableOptions {
    /// Install the timer pair instead of the keeper.
    pub timer: bool,
    /// Directory the units are written into.
    pub dest: PathBuf,
    /// The agentctl executable the units run.
    pub agentctl: PathBuf,
    /// The Herdr executable the units run.
    pub herdr: PathBuf,
    /// Replace unit files whose contents differ.
    pub force: bool,
    /// Bounded wait for verification evidence.
    pub verify_timeout: Duration,
    /// The watch health file to verify against.
    pub health_path: Option<PathBuf>,
    /// The automatic hook rather than an operator's command: the
    /// strict no-runner guards are rechecked on the fresh facts
    /// taken after the census, so a runner that appears during it
    /// keeps its state and gets no timer beside it.
    pub automatic: bool,
    /// Why the unit paths couldn't be resolved, when they couldn't:
    /// only a clean no-runner state surfaces it, so a healthy
    /// registry never warns about a shell without Herdr.
    pub path_error: Option<String>,
}

fn state_command(registry: &Path) -> String {
    format!("agentctl --registry {} tabs check", registry.display())
}

/// Clear the other runner's boot presence (#2878 M3): systemd-disable
/// it and remove it from both `restore.json` unit lists, so enabling one runner
/// never leaves both to start at boot. The active-other case refuses
/// earlier; a keeper serving another registry is never disabled
/// (only this registry's restore listing is dropped). An unprovable
/// boot presence refuses before anything is written, so that refusal
/// changes nothing. Every failure returns the refusal pair (reason,
/// next command) so the caller reports the same `refused` +
/// `next_command` shape as every other enable refusal (#2878 S2): a
/// disable or restore-removal failure names its next step too, and
/// rerunning the enable converges (the clear is idempotent).
fn clear_other_runner(
    registry: &Path,
    host: &dyn Host,
    facts: &RunnerFacts,
    want_timer: bool,
) -> std::result::Result<(), (String, String)> {
    if want_timer {
        match (facts.keeper_enabled, facts.keeper_serves) {
            (Some(true), None) => {
                return Err((
                    format!(
                        "{KEEPER_UNIT} is enabled for boot but cannot be proven to serve this registry"
                    ),
                    format!(
                        "inspect it with systemctl --user show {KEEPER_UNIT} -p ExecStart, \
                         disable it if it serves this registry, then rerun agentctl tabs enable --timer"
                    ),
                ));
            }
            (None, _) => {
                return Err((
                    format!("cannot prove whether {KEEPER_UNIT} is enabled for boot"),
                    format!(
                        "run systemctl --user is-enabled {KEEPER_UNIT}, \
                         disable it if it serves this registry, then rerun agentctl tabs enable --timer"
                    ),
                ));
            }
            (Some(true), Some(true)) => systemctl_ok(
                &systemctl(host, &["disable", KEEPER_UNIT]),
                "disabling the keeper for boot",
            )
            .map_err(|error| {
                (
                    error,
                    format!(
                        "disable it manually (systemctl --user disable {KEEPER_UNIT}), \
                         then rerun agentctl tabs enable --timer"
                    ),
                )
            })?,
            _ => {}
        }
        remove_restore_units(registry, &[KEEPER_UNIT])
            .map(|_| ())
            .map_err(|error| {
                (
                    format!("removing {KEEPER_UNIT} from restore.json units failed: {error}"),
                    format!(
                        "remove {KEEPER_UNIT} from restore.json units and early_units in the registry, \
                         fixing restore.json if it cannot be read or written, \
                         then rerun agentctl tabs enable --timer"
                    ),
                )
            })
    } else {
        let timer = timer_unit(registry);
        let service = timer_service_unit(registry);
        match facts.timer_enabled {
            None => {
                return Err((
                    format!("cannot prove whether {timer} is enabled for boot"),
                    format!(
                        "run systemctl --user is-enabled {timer}, \
                         disable it if it is enabled, then rerun agentctl tabs enable"
                    ),
                ));
            }
            Some(true) => systemctl_ok(
                &systemctl(host, &["disable", &timer]),
                "disabling the timer for boot",
            )
            .map_err(|error| {
                (
                    error,
                    format!(
                        "disable it manually (systemctl --user disable {timer}), \
                         then rerun agentctl tabs enable"
                    ),
                )
            })?,
            Some(false) => {}
        }
        remove_restore_units(registry, &[&timer, &service])
            .map(|_| ())
            .map_err(|error| {
                (
                    format!("removing {timer} from restore.json units failed: {error}"),
                    format!(
                        "remove {timer} and {service} from restore.json units and early_units in the registry, \
                         fixing restore.json if it cannot be read or written, \
                         then rerun agentctl tabs enable"
                    ),
                )
            })
    }
}

fn systemctl_ok(outcome: &CommandOutcome, what: &str) -> std::result::Result<(), String> {
    if outcome.status == Some(0) {
        return Ok(());
    }
    let detail = if !outcome.stderr.trim().is_empty() {
        outcome.stderr.trim().to_owned()
    } else if !outcome.stdout.trim().is_empty() {
        outcome.stdout.trim().to_owned()
    } else {
        format!("exited {:?}", outcome.status)
    };
    Err(format!("{what} failed: {detail}"))
}

fn keeper_verified(facts: &RunnerFacts, started_at: f64) -> std::result::Result<(), String> {
    if facts.keeper != UnitProbe::Active {
        return Err(format!("{KEEPER_UNIT} is not active"));
    }
    if facts.keeper_serves != Some(true) {
        return Err(format!(
            "{KEEPER_UNIT} cannot be proven to serve this registry"
        ));
    }
    let health = facts
        .health
        .as_ref()
        .ok_or_else(|| "no watch health file yet".to_owned())?;
    if let (Some(boot), Some(health_boot)) = (&facts.boot_id, &health.boot_id) {
        if boot != health_boot {
            return Err("the watch health file belongs to another boot".to_owned());
        }
    }
    match health.checked_at {
        Some(checked) if checked >= started_at => {}
        Some(_) => return Err("the watch health file predates this enable".to_owned()),
        None => return Err("the watch health file names no pass time".to_owned()),
    }
    if health.duty_tab_hygiene != Some(true) {
        return Err("the fresh watch health does not name tab_hygiene true".to_owned());
    }
    Ok(())
}

fn timer_verified(facts: &RunnerFacts, started_at: f64) -> std::result::Result<(), String> {
    if facts.timer != UnitProbe::Active {
        return Err("the tab-hygiene timer is not active".to_owned());
    }
    if let (Some(boot), Some(pass_boot)) = (&facts.boot_id, &facts.timer_pass_boot) {
        if boot != pass_boot {
            return Err("the timer's last pass belongs to another boot".to_owned());
        }
    }
    match facts.timer_last_pass {
        Some(checked) if checked >= started_at => Ok(()),
        Some(_) => Err("the timer's last pass predates this enable".to_owned()),
        None => Err("the timer has not completed a first pass yet".to_owned()),
    }
}

/// Turn tab gardening on for one registry (#2878): print the listing
/// dry run first (inside the report), refuse changing nothing when
/// the dry run is not safe to act on, otherwise install and start the
/// runner, record it for boot restore, and verify bounded-wait for
/// fresh evidence. A verification failure leaves the units installed,
/// reports the failure, and exits nonzero.
#[must_use]
pub fn tabs_enable<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    options: &EnableOptions,
) -> CommandReport {
    // #2733: enable follows the registry designation like listing,
    // apply, and check; a problem is reported on every outcome and
    // refuses nothing by itself (the dry-run safety gate still judges).
    let mut resolved = config.clone();
    let designation = crate::restore::designation_problem(client, registry, &mut resolved);
    let mut report = tabs_enable_resolved(client, registry, &resolved, host, socket, options);
    if let Some(problem) = designation {
        report.document["designation_problem"] = json!(problem);
    }
    report
}

fn tabs_enable_resolved<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    options: &EnableOptions,
) -> CommandReport {
    let desired_unit = if options.timer {
        timer_unit(registry)
    } else {
        KEEPER_UNIT.to_owned()
    };
    let runner_name = if options.timer { "timer" } else { "watch" };
    let dry = match crate::restore::tabs_dry_run(client, registry, config, host, socket) {
        Ok(dry) => dry,
        Err(error) => {
            let next = "run agentctl tabs check; rerun agentctl tabs enable when Herdr answers";
            return CommandReport {
                document: json!({
                    "schema": ENABLE_SCHEMA,
                    "enabled": false,
                    "refused": format!("the dry run cannot be taken: {error}; next: {next}"),
                    "next_command": next,
                    "dry_run": Value::Null,
                    "unit": desired_unit,
                    "runner": runner_name,
                }),
                exit_code: 1,
            };
        }
    };
    let facts = detect_runner_timed(
        registry,
        host,
        options.health_path.as_deref(),
        Duration::from_secs(30),
    );
    let verdict = runner_verdict(&facts, registry);
    // Every refusal names its next command (#2878 S2), as the help
    // promises: in the refused text and as its own field.
    let refused = |reason: String, next: String| CommandReport {
        document: json!({
            "schema": ENABLE_SCHEMA,
            "enabled": false,
            "refused": format!("{reason}; next: {next}"),
            "next_command": next,
            "dry_run": dry.listing,
            "unit": desired_unit,
            "runner": runner_name,
            "tab_hygiene": status_object(registry, &facts, &verdict),
        }),
        exit_code: 1,
    };
    if let Some(reason) = facts.pin.display_reason() {
        return refused(
            format!(
                "tab hygiene is pinned off by {} ({reason})",
                registry.join(PIN_FILE).display()
            ),
            format!(
                "delete {} deliberately, then rerun agentctl tabs enable",
                registry.join(PIN_FILE).display()
            ),
        );
    }
    finish_enable(registry, host, options, dry, facts, verdict)
}

fn install_error(timer: bool, error: &str) -> String {
    if timer || !error.contains("different contents") {
        format!("installing the units failed: {error}")
    } else {
        format!("installing the units failed: {error}. --force would replace every differing unit and drop hand-added lines such as a host pin; agentctl tabs enable --timer installs only the hygiene timer pair and switches the runner")
    }
}

fn finish_enable(
    registry: &Path,
    host: &dyn Host,
    options: &EnableOptions,
    dry: DryRunFacts,
    facts: RunnerFacts,
    verdict: RunnerVerdict,
) -> CommandReport {
    let desired_unit = if options.timer {
        timer_unit(registry)
    } else {
        KEEPER_UNIT.to_owned()
    };
    let runner_name = if options.timer { "timer" } else { "watch" };
    let refused = |reason: String, next: String| CommandReport {
        document: json!({
            "schema": ENABLE_SCHEMA,
            "enabled": false,
            "refused": format!("{reason}; next: {next}"),
            "next_command": next,
            "dry_run": dry.listing,
            "unit": desired_unit,
            "runner": runner_name,
            "tab_hygiene": status_object(registry, &facts, &verdict),
        }),
        exit_code: 1,
    };
    // Exactly one runner: the other runner active refuses.
    if options.timer && facts.keeper == UnitProbe::Active && facts.keeper_serves != Some(false) {
        return refused(
            format!(
                "{KEEPER_UNIT} is already active for this registry; exactly one runner may garden it"
            ),
            format!(
                "stop the keeper (systemctl --user stop {KEEPER_UNIT}), then rerun agentctl tabs enable --timer; or keep the keeper and run agentctl tabs enable"
            ),
        );
    }
    if !options.timer && facts.timer == UnitProbe::Active {
        return refused(
            format!(
                "{} is already active; exactly one runner may garden a registry",
                timer_unit(registry)
            ),
            format!(
                "disable the timer (systemctl --user disable --now {}), then rerun agentctl tabs enable",
                timer_unit(registry)
            ),
        );
    }
    if !options.timer && facts.keeper == UnitProbe::Active && facts.keeper_serves == Some(false) {
        return refused(
            format!("{KEEPER_UNIT} serves another registry; refusing to take its unit over"),
            format!(
                "stop that keeper first (systemctl --user stop {KEEPER_UNIT}), or enable the timer instead: agentctl tabs enable --timer"
            ),
        );
    }
    // Idempotent rerun: the desired runner already gardens healthily.
    let already = verdict.state == "on" && verdict.problem.is_none() && verdict.via == runner_name;
    if already {
        let _ = fs::remove_file(registry.join(DEFAULT_STATE_FILE));
        return CommandReport {
            document: json!({
                "schema": ENABLE_SCHEMA,
                "enabled": true,
                "already_enabled": true,
                "dry_run": dry.listing,
                "unit": desired_unit,
                "runner": runner_name,
                "state_command": state_command(registry),
                "tab_hygiene": status_object(registry, &facts, &verdict),
            }),
            exit_code: 0,
        };
    }
    if options.automatic && default_blocked(&facts) {
        return refused(
            "a runner state the automatic timer must leave alone appeared during the census"
                .to_owned(),
            "run agentctl tabs check, then agentctl tabs enable --timer when the dry run is safe"
                .to_owned(),
        );
    }
    // The dry-run safety gate: own workspace resolved, census
    // complete, and every proposed close passing the close-time
    // re-check rules against the dry-run facts.
    if dry.own_workspace.is_none() {
        return refused(
            format!(
                "the own workspace does not resolve: {}",
                dry.own_reason
                    .clone()
                    .unwrap_or_else(|| "no reason recorded".to_owned())
            ),
            "run agentctl profiles to check the workspace label, register an agent in that workspace (agentctl start NAME), then rerun agentctl tabs enable"
                .to_owned(),
        );
    }
    if !dry.incomplete.is_empty() {
        return refused(
            format!(
                "the records census is incomplete: {}",
                dry.incomplete.join("; ")
            ),
            "run agentctl tabs check, fix the census evidence it names, then rerun agentctl tabs enable"
                .to_owned(),
        );
    }
    if let Err(reason) = recheck_proposed_closes(&dry) {
        return refused(
            format!("a proposed close fails the close-time re-check rules: {reason}"),
            "run agentctl tabs --dry-run to inspect the proposed closes, resolve the named target, then rerun agentctl tabs enable"
                .to_owned(),
        );
    }
    // Exactly one runner at boot too (#2878 M3): a stopped other
    // runner that is systemd-enabled or restore-listed would
    // resurrect beside the new one, so clear its boot presence
    // before installing. A failure here refuses in the same shape
    // as every other refusal (#2878 S2) and starts nothing.
    if let Err((reason, next)) = clear_other_runner(registry, host, &facts, options.timer) {
        return refused(reason, next);
    }
    let install_options = crate::units::InstallOptions {
        dest: options.dest.clone(),
        agentctl: options.agentctl.clone(),
        herdr: options.herdr.clone(),
        registry: std::path::absolute(registry).unwrap_or_else(|_| registry.to_path_buf()),
        bridge_unit: None,
        dry_run: false,
        force: options.force,
    };
    let install = if options.timer {
        crate::units::install_tab_hygiene(&install_options)
    } else {
        crate::units::install(&install_options)
    };
    let install = match install {
        Ok(install) => install,
        Err(error) => {
            return CommandReport {
                document: json!({
                    "schema": ENABLE_SCHEMA,
                    "enabled": false,
                    "error": install_error(options.timer, &error.to_string()),
                    "dry_run": dry.listing,
                    "unit": desired_unit,
                    "runner": runner_name,
                    "tab_hygiene": status_object(registry, &facts, &verdict),
                }),
                exit_code: 1,
            };
        }
    };
    let failed = |error: String| CommandReport {
        document: json!({
            "schema": ENABLE_SCHEMA,
            "enabled": false,
            "error": error,
            "dry_run": dry.listing,
            "unit": desired_unit,
            "runner": runner_name,
            "install": install,
            "tab_hygiene": status_object(registry, &facts, &verdict),
        }),
        exit_code: 1,
    };
    if !options.automatic {
        if let Err(error) = set_tab_hygiene_duty(registry, true) {
            return failed(format!("setting the tab_hygiene duty on failed: {error}"));
        }
    }
    // Re-check the pin immediately before starting: an opt-out
    // recorded while the units were installing wins over this run.
    if let Some(reason) = read_pin(registry).display_reason() {
        return failed(format!(
            "tab hygiene was pinned off during enable ({reason}); the units are installed but the runner was not started; next: delete {} deliberately, then rerun agentctl tabs enable",
            registry.join(PIN_FILE).display()
        ));
    }
    if options.automatic {
        match RestoreConfig::load_for_watch_quiet(registry) {
            Ok(current) if current.duties.tab_hygiene => {}
            Ok(_) => {
                return failed(
                    "the tab_hygiene duty was turned off during enable; the units are installed but the runner was not started".to_owned(),
                );
            }
            Err(error) => {
                return failed(format!(
                    "the watch configuration cannot be read during enable: {error}"
                ));
            }
        }
    }
    if let Err(error) = record_restore_unit(registry, &desired_unit) {
        return failed(format!(
            "recording {desired_unit} in restore.json units failed: {error}"
        ));
    }
    let started_at = host.now();
    if let Err(error) = systemctl_ok(&systemctl(host, &["daemon-reload"]), "daemon-reload") {
        return failed(error);
    }
    let start_result = if options.timer {
        systemctl_ok(
            &systemctl(host, &["enable", &timer_unit(registry)]),
            "enabling the timer",
        )
        .and_then(|()| {
            systemctl_ok(
                &systemctl(host, &["start", &timer_unit(registry)]),
                "starting the timer",
            )
        })
        .and_then(|()| {
            systemctl_ok(
                &systemctl(
                    host,
                    &["start", "--no-block", &timer_service_unit(registry)],
                ),
                "running the first timer pass",
            )
        })
    } else {
        let verb = if facts.keeper == UnitProbe::Active {
            "restart"
        } else {
            "start"
        };
        systemctl_ok(
            &systemctl(host, &["enable", KEEPER_UNIT]),
            "enabling the keeper",
        )
        .and_then(|()| {
            systemctl_ok(
                &systemctl(host, &[verb, KEEPER_UNIT]),
                "starting the keeper",
            )
        })
    };
    if let Err(error) = start_result {
        return failed(error);
    }
    // Bounded verification: fresh evidence, never a claim on faith.
    let deadline = started_at + options.verify_timeout.as_secs_f64();
    let mut last_error: String;
    loop {
        let current = detect_runner_timed(
            registry,
            host,
            options.health_path.as_deref(),
            Duration::from_secs(30),
        );
        let verified = if options.timer {
            timer_verified(&current, started_at)
        } else {
            keeper_verified(&current, started_at)
        };
        match verified {
            Ok(()) => {
                let _ = fs::remove_file(registry.join(DEFAULT_STATE_FILE));
                let current_verdict = runner_verdict(&current, registry);
                return CommandReport {
                    document: json!({
                        "schema": ENABLE_SCHEMA,
                        "enabled": true,
                        "already_enabled": false,
                        "dry_run": dry.listing,
                        "unit": desired_unit,
                        "runner": runner_name,
                        "state_command": state_command(registry),
                        "install": install,
                        "tab_hygiene": status_object(registry, &current, &current_verdict),
                    }),
                    exit_code: 0,
                };
            }
            Err(error) => last_error = error,
        }
        if host.now() >= deadline {
            break;
        }
        host.sleep(Duration::from_secs(1));
    }
    let current = detect_runner_timed(
        registry,
        host,
        options.health_path.as_deref(),
        Duration::from_secs(30),
    );
    let current_verdict = runner_verdict(&current, registry);
    CommandReport {
        document: json!({
            "schema": ENABLE_SCHEMA,
            "enabled": false,
            "verification_failed": format!(
                "{last_error}; the units stay installed — inspect {desired_unit}, then run {}",
                state_command(registry)
            ),
            "dry_run": dry.listing,
            "unit": desired_unit,
            "runner": runner_name,
            "install": install,
            "tab_hygiene": status_object(registry, &current, &current_verdict),
        }),
        exit_code: 1,
    }
}

/// Record the opt-out (#2878): write the pin with its reason, set the
/// `tab_hygiene` duty off, and disable the timer when it is the
/// runner. The keeper keeps its other duties and honours the pin.
#[must_use]
pub fn tabs_disable(
    registry: &Path,
    host: &dyn Host,
    reason: &str,
    health_path: Option<&Path>,
) -> CommandReport {
    let reason = reason.trim();
    if reason.is_empty() {
        let next = "rerun agentctl tabs disable --reason '<why tab gardening is off>'";
        return CommandReport {
            document: json!({
                "schema": DISABLE_SCHEMA,
                "disabled": false,
                "refused": format!("--reason must name why tab gardening is off (an empty reason is refused); next: {next}"),
                "next_command": next,
            }),
            exit_code: 1,
        };
    }
    let before = detect_runner(registry, host, health_path);
    let mut errors: Vec<String> = Vec::new();
    // A failed step names its next command too (#2878 S2), in the
    // same field the enable refusals carry.
    let mut next_command: Option<String> = None;
    if let Err(error) = write_pin(registry, reason) {
        errors.push(format!("writing the pin failed: {error}"));
        next_command = Some(format!(
            "make {} writable so the pin can be written, then rerun agentctl tabs disable with the same --reason",
            registry.display()
        ));
    }
    if errors.is_empty() {
        if let Err(error) = set_tab_hygiene_duty(registry, false) {
            errors.push(format!("setting the tab_hygiene duty off failed: {error}"));
            next_command = Some(
                "fix watch.json or restore.json in the registry so the tab_hygiene duty can be set off, then rerun agentctl tabs disable with the same --reason"
                    .to_owned(),
            );
        }
    }
    let mut timer_disabled = false;
    if errors.is_empty() && before.timer == UnitProbe::Active {
        match systemctl_ok(
            &systemctl(host, &["disable", "--now", &timer_unit(registry)]),
            "disabling the timer",
        ) {
            Ok(()) => timer_disabled = true,
            Err(error) => {
                errors.push(error);
                next_command = Some(format!(
                    "disable the timer manually (systemctl --user disable --now {}), then rerun agentctl tabs disable with the same --reason",
                    timer_unit(registry)
                ));
            }
        }
    }
    let after = detect_runner_timed(registry, host, health_path, Duration::from_secs(30));
    let after_verdict = runner_verdict(&after, registry);
    CommandReport {
        document: json!({
            "schema": DISABLE_SCHEMA,
            "disabled": errors.is_empty(),
            "pin": registry.join(PIN_FILE),
            "reason": reason,
            // The read-back duty (#2878 S1): a failed duty write
            // reports the duty as it stands, never a hardcoded off.
            "duty_tab_hygiene": if after.duty_known { json!(after.duty_on) } else { Value::Null },
            "timer_disabled": timer_disabled,
            "errors": errors,
            "next_command": next_command,
            "tab_hygiene": status_object(registry, &after, &after_verdict),
        }),
        exit_code: if errors.is_empty() { 0 } else { 1 },
    }
}

/// What runner detection proved for the watcher's escalation.
#[derive(Clone, Debug, PartialEq)]
pub enum HygieneDead {
    /// The violation `tabs check` would emit, as evidence and fix.
    Problem(Value),
    /// Healthy, pinned, or the duty off: nothing to tell, and a
    /// remembered problem may be forgotten.
    Healthy,
    /// The runner can't be proven either way. A remembered problem
    /// stands, because a flapping probe must not re-send it.
    Unknown,
}

/// The `hygiene-daemon-dead` violation `tabs check` would emit for
/// this registry, judged from runner detection alone: the watcher
/// escalates it each pass without paying for a full census, and the
/// both read the same verdict, with the duty and pin held out here.
/// A pin holds the row, an off duty is an explicit act the watcher
/// shouldn't argue with, and an unprovable runner stays unproven.
#[must_use]
pub fn hygiene_daemon_dead(
    registry: &Path,
    host: &dyn Host,
    health_path: Option<&Path>,
) -> HygieneDead {
    let facts = detect_runner_timed(registry, host, health_path, Duration::from_secs(30));
    if facts.pin.display_reason().is_some() || (facts.duty_known && !facts.duty_on) {
        return HygieneDead::Healthy;
    }
    if !facts.duty_known {
        return HygieneDead::Unknown;
    }
    let verdict = runner_verdict(&facts, registry);
    let Some(problem) = verdict.problem.as_ref() else {
        return if verdict.unknown_reason.is_some() || !facts.duty_known {
            HygieneDead::Unknown
        } else {
            HygieneDead::Healthy
        };
    };
    let runner = runner_json(&facts, &verdict, registry);
    let both_active = runner["keeper"]["active"] == true && runner["timer"]["active"] == true;
    let foreground_conflict = runner["foreground"]["live"] == true && verdict.via != "foreground";
    let fix = if both_active {
        both_active_fix(
            runner["timer"]["unit"]
                .as_str()
                .unwrap_or("the tab-hygiene timer"),
        )
    } else if foreground_conflict {
        foreground_both_fix(verdict.unit.as_deref().unwrap_or(KEEPER_UNIT))
    } else if verdict.via == "foreground" {
        FOREGROUND_FIX.to_owned()
    } else if verdict.state == "on" && verdict.via == "timer" {
        ENABLE_TIMER_FIX.to_owned()
    } else {
        ENABLE_FIX.to_owned()
    };
    HygieneDead::Problem(json!({
        "evidence": format!("{problem}; {}", verdict.detail),
        "fix": fix,
    }))
}

fn default_degraded(detail: String) -> Value {
    json!({
        "state": "degraded",
        "detail": detail,
        "fix": "run agentctl tabs check, then agentctl tabs enable --timer when the dry run is safe",
    })
}

/// Whether the automatic timer must leave this runner state alone:
/// any keeper or foreground presence, an active timer, a boot
/// listing it would have to rewrite, or a probe that proved
/// nothing. Judged before the census and again on the fresh facts
/// after it, since a census can run long enough for a runner to
/// appear meanwhile.
fn default_blocked(facts: &RunnerFacts) -> bool {
    let foreground_live = facts
        .foreground
        .as_ref()
        .is_some_and(|foreground| foreground.live(facts.boot_id.as_deref()));
    !facts.duty_known
        || !facts.duty_on
        || facts.timer == UnitProbe::Active
        || (facts.keeper == UnitProbe::Active && facts.keeper_serves != Some(false))
        || foreground_live
        || (facts.keeper_enabled == Some(true) && facts.keeper_serves != Some(false))
        || facts.keeper_enabled.is_none()
        || facts.timer_enabled.is_none()
        || matches!(facts.keeper, UnitProbe::Unknown(_) | UnitProbe::ToolMissing)
        || matches!(facts.timer, UnitProbe::Unknown(_) | UnitProbe::ToolMissing)
        || facts.restore_units.iter().any(|unit| unit == KEEPER_UNIT)
}

/// How long a failed automatic enable stands before a start pays
/// for another census. The warning still prints from the cache, so
/// a degraded registry never reads as silent, but a fleet spawning
/// all day doesn't census on every start either.
const DEFAULT_RETRY_SECONDS: f64 = 3600.0;
const DEFAULT_STATE_FILE: &str = "tab-hygiene-default.json";

/// Turn the tab-only timer on when nobody gardens this registry and
/// nobody opted out, for the CLI hook after a start, an adopt, or a
/// coordinator designation. Gardening used to wait for an operator
/// to run `tabs enable`, so a registry with the duty on, no pin and
/// no runner simply drifted; ensuring on each of those commands
/// covers a fresh registry at its first agent and an existing one
/// at its next start, which is the migration.
///
/// The guards come first and they're deliberately strict. A pin or
/// an off duty is an explicit act and stays respected, a healthy
/// runner needs nothing, and anything [`default_blocked`] names
/// degrades visibly instead of letting an automatic path disable a
/// keeper or rewrite restore listings. Only a clean no-runner
/// state reaches [`tabs_enable`] with the timer, under a
/// nonblocking registry claim so parallel starts don't herd through
/// simultaneous censuses, and the dry-run safety gate that guards
/// proposed closes still stands. A failed attempt is remembered
/// for an hour. `None` means there's nothing to say; a returned
/// object names either the timer this call enabled or why
/// gardening is still off, and the caller never fails its own
/// command on it.
#[must_use]
pub fn ensure_default_timer<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    host: &dyn Host,
    socket: Option<&Path>,
    options: &EnableOptions,
) -> Option<Value> {
    if read_pin(registry).display_reason().is_some() {
        return None;
    }
    // One ensure at a time per registry, without waiting: another
    // start already holds the claim and will report its own outcome.
    let lock_path = registry.join(".tab-hygiene-default.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    if lock.try_lock_exclusive().is_err() {
        return None;
    }
    let _claim = agent_queue::fsio::HeldLock::unregistered(lock);
    if !config.duties.tab_hygiene {
        return None;
    }
    if let Some(cached) = crate::restore::read_report(&registry.join(DEFAULT_STATE_FILE)) {
        let now = host.now();
        let fresh = cached["checked_at"]
            .as_f64()
            .is_some_and(|at| now - at < DEFAULT_RETRY_SECONDS && now >= at);
        if fresh {
            if let Some(detail) = cached["detail"].as_str() {
                return Some(default_degraded(detail.to_owned()));
            }
        }
    }
    let facts = detect_runner_timed(
        registry,
        host,
        options.health_path.as_deref(),
        Duration::from_secs(5),
    );
    if facts.pin.display_reason().is_some() {
        return None;
    }
    if !facts.duty_known {
        return Some(default_degraded(
            "tab gardening stays off because the tab_hygiene duty cannot be read from the watch configuration".to_owned(),
        ));
    }
    if !facts.duty_on {
        return None;
    }
    let verdict = runner_verdict(&facts, registry);
    if verdict.state == "on" && verdict.problem.is_none() {
        let _ = fs::remove_file(registry.join(DEFAULT_STATE_FILE));
        return None;
    }
    if default_blocked(&facts) {
        let reason = verdict
            .problem
            .clone()
            .or_else(|| verdict.unknown_reason.clone())
            .unwrap_or_else(|| verdict.detail.clone());
        let detail = format!(
            "tab gardening isn't running cleanly ({reason}), and the automatic timer left the existing runner state alone"
        );
        let _ = write_json_atomic(
            &registry.join(DEFAULT_STATE_FILE),
            &json!({"checked_at": host.now(), "detail": detail}),
        );
        return Some(default_degraded(detail));
    }
    let state_path = registry.join(DEFAULT_STATE_FILE);
    if let Some(error) = &options.path_error {
        let detail = format!(
            "tab gardening stays off because the automatic timer couldn't be prepared: {error}"
        );
        let _ = write_json_atomic(
            &state_path,
            &json!({"checked_at": host.now(), "detail": detail}),
        );
        return Some(default_degraded(detail));
    }
    let mut options = options.clone();
    options.timer = true;
    options.force = false;
    options.automatic = true;
    let report = tabs_enable(client, registry, config, host, socket, &options);
    if report.exit_code == 0 && report.document["enabled"] == true {
        let _ = fs::remove_file(&state_path);
        return Some(json!({
            "state": "enabled",
            "unit": report.document["unit"],
            "detail": "the tab-only hygiene timer now gardens this registry; agentctl tabs disable --reason records an opt-out",
        }));
    }
    let reason = ["refused", "error", "verification_failed"]
        .into_iter()
        .find_map(|key| report.document[key].as_str().map(str::to_owned))
        .unwrap_or_else(|| "the timer enable didn't verify".to_owned());
    let detail =
        format!("tab gardening stays off because the automatic timer couldn't start: {reason}");
    let _ = write_json_atomic(
        &state_path,
        &json!({"checked_at": host.now(), "detail": detail}),
    );
    Some(default_degraded(detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    const BOOT: &str = "boot-a";
    const NOW: f64 = 100_000.0;

    /// A write-recording fake Herdr: every write verb lands in
    /// `writes`, so a read-only command proves it wrote nothing.
    struct FakeClient {
        panes: Vec<crate::client::Pane>,
        labels: BTreeMap<String, String>,
        idle: BTreeMap<String, bool>,
        idle_err: BTreeSet<String>,
        screens: BTreeMap<String, String>,
        tab_infos: BTreeMap<String, crate::client::TabInfo>,
        missing_panes: BTreeSet<String>,
        panes_error: bool,
        labels_error: bool,
        writes: Mutex<Vec<String>>,
    }

    impl FakeClient {
        fn new(panes: Vec<crate::client::Pane>) -> Self {
            Self {
                panes,
                labels: BTreeMap::new(),
                idle: BTreeMap::new(),
                idle_err: BTreeSet::new(),
                screens: BTreeMap::new(),
                tab_infos: BTreeMap::new(),
                missing_panes: BTreeSet::new(),
                panes_error: false,
                labels_error: false,
                writes: Mutex::new(Vec::new()),
            }
        }

        fn write(&self, what: &str) {
            self.writes.lock().unwrap().push(what.to_owned());
        }
    }

    fn pane(id: &str, tab: &str) -> crate::client::Pane {
        crate::client::Pane {
            pane_id: id.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: "w1".to_owned(),
        }
    }

    impl crate::agent::AgentApi for FakeClient {
        fn panes(&self) -> crate::error::Result<Vec<crate::client::Pane>> {
            if self.panes_error {
                return Err(crate::error::AdapterError::unavailable("herdr is down"));
            }
            Ok(self.panes.clone())
        }
        fn pane_info(&self, pane_id: &str) -> crate::error::Result<crate::client::AgentPaneInfo> {
            if self.missing_panes.contains(pane_id) {
                return Err(crate::error::AdapterError::unavailable("pane_not_found"));
            }
            let pane = self
                .panes
                .iter()
                .find(|pane| pane.pane_id == pane_id)
                .ok_or_else(|| crate::error::AdapterError::unavailable("no such pane"))?;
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
            Ok("team".to_owned())
        }
        fn run(&self, pane_id: &str, _text: &str) -> crate::error::Result<()> {
            self.write(&format!("run {pane_id}"));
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
            Ok(self
                .screens
                .get(pane_id)
                .cloned()
                .unwrap_or_else(|| "$ ".to_owned()))
        }
    }

    impl ManagedApi for FakeClient {
        fn workspace_id_for_label(&self, label: &str) -> crate::error::Result<Option<String>> {
            Ok((label == "team").then(|| "w1".to_owned()))
        }
        fn create_workspace(
            &self,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<(String, String, String)> {
            self.write("create_workspace");
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn create_tab(
            &self,
            _workspace: &str,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<String> {
            self.write("create_tab");
            Err(crate::error::AdapterError::unavailable("fake"))
        }
        fn create_tab_with_pane(
            &self,
            _workspace: &str,
            _label: &str,
            _cwd: &str,
            _environment: &[String],
        ) -> crate::error::Result<(String, String)> {
            self.write("create_tab_with_pane");
            Ok(("w1:tnew".to_owned(), "w1:pnew".to_owned()))
        }
        fn send_text(&self, pane_id: &str, _text: &str) -> crate::error::Result<()> {
            self.write(&format!("send_text {pane_id}"));
            Ok(())
        }
        fn close_pane(&self, pane: &str) -> crate::error::Result<()> {
            self.write(&format!("close_pane {pane}"));
            Ok(())
        }
        fn focus_pane(&self, pane: &str) -> crate::error::Result<()> {
            self.write(&format!("focus_pane {pane}"));
            Ok(())
        }
        fn rename_tab(&self, tab: &str, label: &str) -> crate::error::Result<()> {
            self.write(&format!("rename_tab {tab} {label}"));
            Ok(())
        }
        fn start_agent(
            &self,
            name: &str,
            _harness: &str,
            _pane: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> crate::error::Result<()> {
            self.write(&format!("start_agent {name}"));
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
            self.write("report_agent_session");
            Ok(())
        }
        fn send_keys(&self, pane: &str, _key: &str) -> crate::error::Result<()> {
            self.write(&format!("send_keys {pane}"));
            Ok(())
        }
        fn close_tab(&self, tab: &str) -> crate::error::Result<()> {
            self.write(&format!("close_tab {tab}"));
            Ok(())
        }
        fn pane_is_idle_shell(&self, pane: &str) -> crate::error::Result<bool> {
            if self.idle_err.contains(pane) {
                return Err(crate::error::AdapterError::unavailable("proof failed"));
            }
            Ok(self.idle.get(pane).copied().unwrap_or(false))
        }
        fn pane_process_missing(&self, pane: &str) -> crate::error::Result<bool> {
            Ok(self.missing_panes.contains(pane))
        }
        fn tab_labels(&self, workspace: &str) -> crate::error::Result<BTreeMap<String, String>> {
            if self.labels_error {
                return Err(crate::error::AdapterError::unavailable("listing gone"));
            }
            Ok(if workspace == "w1" {
                self.labels.clone()
            } else {
                BTreeMap::new()
            })
        }
        fn tab_info(&self, tab: &str) -> crate::error::Result<crate::client::TabInfo> {
            Ok(self.tab_infos.get(tab).cloned().unwrap_or_else(|| {
                let count = self.panes.iter().filter(|pane| pane.tab_id == tab).count();
                crate::client::TabInfo {
                    workspace_id: Some("w1".to_owned()),
                    pane_count: Some(count as u64),
                    agent_status: (count > 0).then(|| "idle".to_owned()),
                }
            }))
        }
        fn panes_in_workspace(
            &self,
            workspace: &str,
        ) -> crate::error::Result<Vec<crate::client::Pane>> {
            Ok(self
                .panes
                .iter()
                .filter(|pane| pane.workspace_id == workspace)
                .cloned()
                .collect())
        }
    }

    /// A fake host whose systemctl answers from flags and whose unit
    /// starts write the health or timer state a real runner writes.
    struct FakeHost {
        now: std::cell::Cell<f64>,
        registry: PathBuf,
        health_path: PathBuf,
        keeper_active: std::cell::Cell<bool>,
        timer_active: std::cell::Cell<bool>,
        keeper_enabled: std::cell::Cell<bool>,
        timer_enabled: std::cell::Cell<bool>,
        keeper_state_dir: std::cell::RefCell<Option<PathBuf>>,
        keeper_show_fails: std::cell::Cell<bool>,
        timer_pass_done: std::cell::Cell<bool>,
        write_health_on_start: std::cell::Cell<bool>,
        fail_systemctl: std::cell::Cell<bool>,
        no_manager: std::cell::Cell<bool>,
        fail_disable: std::cell::Cell<bool>,
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl FakeHost {
        fn new(registry: &Path, health_path: &Path) -> Self {
            Self {
                now: std::cell::Cell::new(NOW),
                registry: registry.to_path_buf(),
                health_path: health_path.to_path_buf(),
                keeper_active: std::cell::Cell::new(false),
                timer_active: std::cell::Cell::new(false),
                keeper_enabled: std::cell::Cell::new(false),
                timer_enabled: std::cell::Cell::new(false),
                keeper_state_dir: std::cell::RefCell::new(None),
                keeper_show_fails: std::cell::Cell::new(false),
                timer_pass_done: std::cell::Cell::new(false),
                write_health_on_start: std::cell::Cell::new(true),
                fail_systemctl: std::cell::Cell::new(false),
                no_manager: std::cell::Cell::new(false),
                fail_disable: std::cell::Cell::new(false),
                calls: std::cell::RefCell::new(Vec::new()),
            }
        }

        fn mutating_calls(&self) -> Vec<Vec<String>> {
            self.calls
                .borrow()
                .iter()
                .filter(|argv| {
                    argv.iter().any(|arg| {
                        matches!(
                            arg.as_str(),
                            "enable" | "start" | "restart" | "disable" | "daemon-reload" | "stop"
                        )
                    })
                })
                .cloned()
                .collect()
        }

        fn write_health(&self, checked_at: f64) {
            if let Some(parent) = self.health_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(
                &self.health_path,
                json!({
                    "schema": "agentctl-watch-health/v1",
                    "checked_at": checked_at,
                    "boot_id": BOOT,
                    "duties": {"tab_hygiene": true},
                    "ok": true,
                    "closed_bare_shells": [],
                    "bare_shell_since": {},
                    "orphan_tab_since": {},
                })
                .to_string(),
            )
            .unwrap();
        }

        fn keeper_healthy(&self) {
            self.keeper_active.set(true);
            self.keeper_enabled.set(true);
            self.write_health(NOW);
        }
    }

    impl Host for FakeHost {
        fn boot_id(&self) -> Result<String> {
            Ok(BOOT.to_owned())
        }
        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }
        fn now(&self) -> f64 {
            self.now.get()
        }
        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration.as_secs_f64());
        }
        fn run(&self, argv: &[String], _cwd: Option<&Path>, _timeout: Duration) -> CommandOutcome {
            self.calls.borrow_mut().push(argv.to_vec());
            if self.no_manager.get() {
                return CommandOutcome {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "Failed to connect to bus: No such file or directory".to_owned(),
                };
            }
            if self.fail_systemctl.get() {
                return CommandOutcome {
                    status: None,
                    stdout: String::new(),
                    stderr: "cannot run systemctl".to_owned(),
                };
            }
            let ok = |stdout: &str| CommandOutcome {
                status: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            };
            let verb = argv.get(2).map(String::as_str).unwrap_or_default();
            let unit = argv
                .iter()
                .skip(3)
                .find(|arg| !arg.starts_with("--"))
                .map(String::as_str)
                .unwrap_or_default();
            match verb {
                "is-active" => {
                    let active = (unit == KEEPER_UNIT && self.keeper_active.get())
                        || (unit == timer_unit(&self.registry) && self.timer_active.get());
                    if active {
                        ok("active\n")
                    } else {
                        CommandOutcome {
                            status: Some(3),
                            stdout: "inactive\n".to_owned(),
                            stderr: String::new(),
                        }
                    }
                }
                "is-enabled" => {
                    let enabled = (unit == KEEPER_UNIT && self.keeper_enabled.get())
                        || (unit == timer_unit(&self.registry) && self.timer_enabled.get());
                    if enabled {
                        ok("enabled\n")
                    } else {
                        CommandOutcome {
                            status: Some(1),
                            stdout: "disabled\n".to_owned(),
                            stderr: String::new(),
                        }
                    }
                }
                "show" if unit == KEEPER_UNIT && self.keeper_show_fails.get() => CommandOutcome {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "show failed".to_owned(),
                },
                "show" if unit == KEEPER_UNIT => ok(&format!(
                    "ExecStart={{ path=/bin/agentctl ; argv[]=/bin/agentctl --registry {} watch{} ; }}\n",
                    self.registry.display(),
                    self.keeper_state_dir
                        .borrow()
                        .as_ref()
                        .map(|dir| format!(" --state-dir {}", dir.display()))
                        .unwrap_or_default()
                )),
                "show" => ok(if self.timer_pass_done.get() {
                    "Result=success\nExecMainStatus=0\nExecMainStartTimestamp=2026-12-08 00:00:00 UTC\n"
                } else {
                    "Result=success\nExecMainStatus=0\nExecMainStartTimestamp=\n"
                }),
                "daemon-reload" => ok(""),
                "enable" => {
                    if unit == KEEPER_UNIT {
                        self.keeper_enabled.set(true);
                    }
                    if unit == timer_unit(&self.registry) {
                        self.timer_enabled.set(true);
                    }
                    ok("")
                }
                "start" | "restart" if unit == KEEPER_UNIT => {
                    self.keeper_active.set(true);
                    if self.write_health_on_start.get() {
                        self.write_health(self.now.get());
                    }
                    ok("")
                }
                "start" if unit == timer_unit(&self.registry) => {
                    self.timer_active.set(true);
                    ok("")
                }
                "start" if unit == timer_service_unit(&self.registry) => {
                    self.timer_pass_done.set(true);
                    fs::write(
                        self.registry.join(crate::restore::TAB_HYGIENE_STATE_FILE),
                        json!({
                            "schema": "agentctl-tab-hygiene/v1",
                            "checked_at": self.now.get(),
                            "boot_id": BOOT,
                            "bare_shell_since": {},
                            "orphan_tab_since": {},
                            "closed_bare_shells": [],
                        })
                        .to_string(),
                    )
                    .unwrap();
                    ok("")
                }
                "disable" if self.fail_disable.get() => CommandOutcome {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "disable refused by the manager".to_owned(),
                },
                "disable" => {
                    // The unit is the last word: `disable --now UNIT`
                    // and `disable UNIT` both land here.
                    let disabled = argv.last().map(String::as_str).unwrap_or_default();
                    if disabled == KEEPER_UNIT {
                        self.keeper_active.set(false);
                        self.keeper_enabled.set(false);
                    }
                    if disabled == timer_unit(&self.registry) {
                        self.timer_active.set(false);
                        self.timer_enabled.set(false);
                    }
                    ok("")
                }
                _ => ok(""),
            }
        }
    }

    fn scratch(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "agentctl-gardening-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // The workspace policy reads only a registry named
        // `.agentctl` in a git project that ignores it, with a private
        // profiles.json inside it.
        fs::create_dir_all(&root).unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let registry = root.join(".agentctl");
        fs::create_dir_all(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        write_private(
            &registry.join("profiles.json"),
            &json!({
                "schema": "agentctl-profiles/v1",
                "workspace": "team",
                "profiles": {
                    "coordinator": {"harness": "muse", "mode": "interactive"},
                    "worker": {"harness": "muse", "mode": "interactive"},
                },
            })
            .to_string(),
        );
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "coordinator": "coord"}).to_string(),
        )
        .unwrap();
        (root, registry)
    }

    fn write_private(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn write_agent(registry: &Path, name: &str, extra: Value) {
        let dir = registry.join("agents").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let mut record = json!({
            "name": name,
            "token": "synthetic-fixture",
            "harness": "muse",
            "cwd": "/work/slot",
            "created_at": 1.0,
            "schema": 1,
            "lifecycle": "running",
            "workspace_id": "w1",
            "arguments": [],
            "profile": "worker",
            "mode": "interactive",
            "adapter": "herdr",
            "backend": "herdr",
        });
        for (key, value) in extra.as_object().unwrap() {
            record[key] = value.clone();
        }
        let path = dir.join("agent.json");
        fs::write(&path, record.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn clean_fixture(tag: &str) -> (PathBuf, PathBuf, FakeClient) {
        let (root, registry) = scratch(tag);
        write_agent(
            &registry,
            "coord",
            json!({"pane_id": "w1:p1", "tab_id": "w1:t1", "profile": "coordinator"}),
        );
        write_agent(
            &registry,
            "lane-a",
            json!({"pane_id": "w1:p2", "tab_id": "w1:t2"}),
        );
        let mut client = FakeClient::new(vec![pane("w1:p1", "w1:t1"), pane("w1:p2", "w1:t2")]);
        client.labels = BTreeMap::from([
            ("w1:t1".to_owned(), "coord".to_owned()),
            ("w1:t2".to_owned(), "lane-a".to_owned()),
        ]);
        (root, registry, client)
    }

    /// A fake Herdr socket answering `tab.list` with `order`.
    fn fake_socket(root: &Path, order: Vec<String>) -> PathBuf {
        fake_socket_orders(root, vec![order])
    }

    fn fake_socket_orders(root: &Path, orders: Vec<Vec<String>>) -> PathBuf {
        use std::io::{BufRead, BufReader, Write as _};
        let path = root.join("herdr.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for (served, stream) in listener.incoming().enumerate() {
                let order = orders[served.min(orders.len() - 1)].clone();
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let reply = json!({
                    "id": request["id"],
                    "result": {"tabs": order.iter().map(|tab| json!({"tab_id": tab, "workspace_id": "w1"})).collect::<Vec<_>>()},
                });
                let _ = stream.write_all(format!("{reply}\n").as_bytes());
            }
        });
        path
    }

    fn config(registry: &Path) -> RestoreConfig {
        RestoreConfig::load_for_watch(registry).unwrap()
    }

    fn dir_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, base: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, base, found);
                } else {
                    found.insert(
                        path.strip_prefix(base).unwrap().display().to_string(),
                        fs::read(&path).unwrap_or_default(),
                    );
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(root, root, &mut found);
        found
    }

    fn facts() -> RunnerFacts {
        RunnerFacts {
            keeper: UnitProbe::Inactive,
            timer: UnitProbe::Inactive,
            keeper_serves: None,
            keeper_enabled: None,
            timer_enabled: None,
            restore_units: Vec::new(),
            health: None,
            duty_on: true,
            duty_known: true,
            pin: PinState::Absent,
            timer_service_failed: None,
            timer_never_ran: false,
            timer_last_pass: None,
            timer_pass_boot: None,
            timer_closed: None,
            foreground: None,
            boot_id: Some(BOOT.to_owned()),
            now: NOW,
        }
    }

    fn fresh_health() -> HealthFacts {
        HealthFacts {
            checked_at: Some(NOW - 10.0),
            boot_id: Some(BOOT.to_owned()),
            duty_tab_hygiene: Some(true),
            ok: Some(true),
            closed_bare_shells: Some(2),
            ..HealthFacts::default()
        }
    }

    #[test]
    fn verdict_names_on_off_pinned_and_unknown_states() {
        let registry = Path::new("/reg");
        // No runner: off, with the enable fix and a warning.
        let verdict = runner_verdict(&facts(), registry);
        assert_eq!(verdict.state, "off");
        assert_eq!(verdict.via, "none");
        assert!(verdict.problem.is_some());
        assert_eq!(off_warning(&verdict), Some(OFF_WARNING));
        let object = status_object(registry, &facts(), &verdict);
        assert_eq!(object["fix"], "agentctl tabs enable");
        // Healthy keeper: on via watch, last pass from health.
        let mut on = facts();
        on.keeper = UnitProbe::Active;
        on.keeper_serves = Some(true);
        on.health = Some(fresh_health());
        let verdict = runner_verdict(&on, registry);
        assert_eq!((verdict.state, verdict.via), ("on", "watch"));
        assert_eq!(verdict.unit.as_deref(), Some(KEEPER_UNIT));
        assert_eq!(verdict.last_pass.as_ref().unwrap()["closed_bare_shells"], 2);
        assert_eq!(off_warning(&verdict), None);
        // Each keeper defect is off with its own problem.
        for mutate in [
            (|f: &mut RunnerFacts| f.duty_on = false) as fn(&mut RunnerFacts),
            |f: &mut RunnerFacts| f.health = None,
            |f: &mut RunnerFacts| f.health.as_mut().unwrap().checked_at = Some(NOW - 10_000.0),
            |f: &mut RunnerFacts| f.health.as_mut().unwrap().boot_id = Some("other".to_owned()),
            |f: &mut RunnerFacts| f.health.as_mut().unwrap().duty_tab_hygiene = Some(false),
        ] {
            let mut broken = on.clone();
            mutate(&mut broken);
            let verdict = runner_verdict(&broken, registry);
            assert_eq!(verdict.state, "off", "{verdict:?}");
            assert!(verdict.problem.is_some());
        }
        // Timer: on when its pass completed, off when it failed or
        // never ran.
        let mut timer = facts();
        timer.timer = UnitProbe::Active;
        timer.timer_last_pass = Some(NOW - 60.0);
        timer.timer_service_failed = Some(false);
        assert_eq!(runner_verdict(&timer, registry).state, "on");
        timer.timer_service_failed = Some(true);
        assert_eq!(runner_verdict(&timer, registry).state, "off");
        timer.timer_service_failed = None;
        timer.timer_never_ran = true;
        timer.timer_last_pass = None;
        assert_eq!(runner_verdict(&timer, registry).state, "off");
        // A pass from another boot counts as never ran this boot
        // (#2878 M2), even with a state file present and the service
        // answering; a same-boot pass counts.
        timer.timer_never_ran = true;
        timer.timer_last_pass = Some(NOW - 60.0);
        timer.timer_pass_boot = Some("other-boot".to_owned());
        let verdict = runner_verdict(&timer, registry);
        assert_eq!(verdict.state, "off", "{verdict:?}");
        assert!(verdict.problem.as_deref().unwrap().contains("this boot"));
        assert!(
            verdict.detail.contains("another boot"),
            "{}",
            verdict.detail
        );
        timer.timer_never_ran = false;
        timer.timer_pass_boot = Some(BOOT.to_owned());
        assert_eq!(runner_verdict(&timer, registry).state, "on");
        // A stale same-boot pass is off, bounded like keeper health.
        timer.timer_last_pass = Some(NOW - HEALTH_FRESH_SECONDS - 1.0);
        let verdict = runner_verdict(&timer, registry);
        assert_eq!(verdict.state, "off", "{verdict:?}");
        assert!(verdict.detail.contains("stale"), "{}", verdict.detail);
        // An unreadable duty is unknown for the timer too, never on.
        timer.timer_last_pass = Some(NOW - 60.0);
        timer.duty_known = false;
        let verdict = runner_verdict(&timer, registry);
        assert_eq!(verdict.state, "unknown", "{verdict:?}");
        assert!(verdict.unknown_reason.is_some());
        // Both runners: on, but a proven conflict problem.
        let mut both = on.clone();
        both.timer = UnitProbe::Active;
        let verdict = runner_verdict(&both, registry);
        assert_eq!(verdict.state, "on");
        assert!(verdict
            .problem
            .clone()
            .unwrap()
            .contains("exactly one runner"));
        // Status surfaces the problem and its remedy (#2878 M3).
        let object = status_object(registry, &both, &verdict);
        assert!(
            object["detail"]
                .as_str()
                .unwrap()
                .contains("exactly one runner"),
            "{object}"
        );
        assert!(
            object["fix"]
                .as_str()
                .unwrap()
                .contains("disable one runner"),
            "{object}"
        );
        // Boot presence alone is the same conflict (#2878 M3): a
        // healthy keeper beside a boot-enabled timer reads on with
        // the boot problem, and a timer pass beside a restore-listed
        // keeper does too.
        let mut boot_both = on.clone();
        boot_both.timer_enabled = Some(true);
        let verdict = runner_verdict(&boot_both, registry);
        assert_eq!(verdict.state, "on", "{verdict:?}");
        assert!(
            verdict
                .problem
                .as_deref()
                .unwrap()
                .contains("enabled for boot"),
            "{verdict:?}"
        );
        // Boot-both must not read identical to clean in status
        // (#2878 M3): the detail carries the boot problem and the
        // fix names the enable that clears the timer's boot
        // presence, where clean reads fix null.
        let clean = status_object(registry, &on, &runner_verdict(&on, registry));
        let object = status_object(registry, &boot_both, &verdict);
        assert_ne!(object["detail"], clean["detail"], "{object}");
        assert!(
            object["detail"]
                .as_str()
                .unwrap()
                .contains("enabled for boot"),
            "{object}"
        );
        assert_eq!(object["fix"], "agentctl tabs enable", "{object}");
        assert_eq!(clean["fix"], Value::Null, "{clean}");
        let mut timer_boot_both = facts();
        timer_boot_both.timer = UnitProbe::Active;
        timer_boot_both.timer_last_pass = Some(NOW - 60.0);
        timer_boot_both.timer_pass_boot = Some(BOOT.to_owned());
        timer_boot_both.restore_units = vec![KEEPER_UNIT.to_owned()];
        let verdict = runner_verdict(&timer_boot_both, registry);
        assert_eq!(verdict.state, "on", "{verdict:?}");
        assert!(
            verdict
                .problem
                .as_deref()
                .unwrap()
                .contains("enabled for boot"),
            "{verdict:?}"
        );
        // Timer-side boot-both names `tabs enable --timer`, which
        // clears the keeper's boot presence directly (#2878 M3).
        let object = status_object(registry, &timer_boot_both, &verdict);
        assert!(
            object["detail"]
                .as_str()
                .unwrap()
                .contains("enabled for boot"),
            "{object}"
        );
        assert_eq!(object["fix"], "agentctl tabs enable --timer", "{object}");
        // A keeper enabled for another registry is no boot conflict.
        timer_boot_both.keeper_serves = Some(false);
        timer_boot_both.keeper_enabled = Some(true);
        assert_eq!(runner_verdict(&timer_boot_both, registry).problem, None);
        // Pin: pinned-off, no problem, no warning.
        let mut pinned = facts();
        pinned.pin = PinState::Present("manual layout".to_owned());
        let verdict = runner_verdict(&pinned, registry);
        assert_eq!(verdict.state, "pinned-off");
        assert_eq!(verdict.problem, None);
        assert_eq!(off_warning(&verdict), None);
        assert_eq!(
            status_object(registry, &pinned, &verdict)["pin_reason"],
            "manual layout"
        );
        // systemctl cannot run: unknown, never off.
        let mut unknown = facts();
        unknown.keeper = UnitProbe::Unknown("no manager".to_owned());
        let verdict = runner_verdict(&unknown, registry);
        assert_eq!(verdict.state, "unknown");
        assert!(verdict.unknown_reason.is_some());
        assert_eq!(off_warning(&verdict), None);
        // A probe that ran and failed keeps its ordinary object.
        assert!(ordinary_status_object(registry, &unknown, &verdict).is_some());
    }

    /// #3402: no systemctl is silence for list and status, and a named
    /// unproven reason for whoever asks about gardening itself.
    #[test]
    fn an_absent_systemctl_is_silent_until_somebody_asks() {
        let registry = Path::new("/reg");
        let mut absent = facts();
        absent.keeper = UnitProbe::ToolMissing;
        absent.timer = UnitProbe::ToolMissing;
        let verdict = runner_verdict(&absent, registry);
        assert_eq!(verdict.state, "unknown", "{verdict:?}");
        assert_eq!(ordinary_status_object(registry, &absent, &verdict), None);
        assert_eq!(off_warning(&verdict), None);
        assert!(
            verdict
                .unknown_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("systemctl is not installed")),
            "{verdict:?}"
        );
        // A pin and a foreground watch are facts about this registry,
        // so both still speak on the same host.
        let mut pinned = absent.clone();
        pinned.pin = PinState::Present("manual layout".to_owned());
        let verdict = runner_verdict(&pinned, registry);
        assert!(ordinary_status_object(registry, &pinned, &verdict).is_some());
        absent.foreground = Some(live_foreground());
        let verdict = runner_verdict(&absent, registry);
        assert_eq!(verdict.state, "on", "{verdict:?}");
        assert!(ordinary_status_object(registry, &absent, &verdict).is_some());
    }

    fn live_foreground() -> ForegroundFacts {
        ForegroundFacts {
            pid: Some(4242),
            pid_start: Some("777".to_owned()),
            boot_id: Some(BOOT.to_owned()),
            checked_at: Some(NOW - 30.0),
            interval_seconds: Some(60.0),
            live_start: Some("777".to_owned()),
        }
    }

    #[test]
    fn foreground_runner_verdicts() {
        // #3208 tab-gardening-foreground-runner.
        let registry = Path::new("/reg");
        let unprobeable = |f: &mut RunnerFacts| {
            f.keeper = UnitProbe::Unknown("cannot run systemctl".to_owned());
            f.timer = UnitProbe::Unknown("cannot run systemctl".to_owned());
        };
        // Fresh and live with no systemctl at all: on via foreground.
        let mut on = facts();
        unprobeable(&mut on);
        on.foreground = Some(live_foreground());
        let verdict = runner_verdict(&on, registry);
        assert_eq!(
            (verdict.state, verdict.via),
            ("on", "foreground"),
            "{verdict:?}"
        );
        assert!(verdict.problem.is_none() && verdict.unknown_reason.is_none());
        assert_eq!(
            verdict.last_pass.as_ref().unwrap()["checked_at"],
            NOW - 30.0
        );
        assert_eq!(off_warning(&verdict), None);
        // The same with systemd present and both units inactive.
        let mut inactive = on.clone();
        inactive.keeper = UnitProbe::Inactive;
        inactive.timer = UnitProbe::Inactive;
        assert_eq!(runner_verdict(&inactive, registry).state, "on");
        // Each broken record is off via foreground, with its reason
        // and the foreground fix.
        for (mutate, expect) in [
            (
                (|f: &mut ForegroundFacts| f.checked_at = Some(NOW - 1_000.0))
                    as fn(&mut ForegroundFacts),
                "stale",
            ),
            (
                |f: &mut ForegroundFacts| f.live_start = None,
                "no longer running",
            ),
            (
                |f: &mut ForegroundFacts| f.live_start = Some("778".to_owned()),
                "another process",
            ),
            (
                |f: &mut ForegroundFacts| f.boot_id = Some("boot-b".to_owned()),
                "another boot",
            ),
            (|f: &mut ForegroundFacts| f.pid_start = None, "no pid"),
        ] {
            let mut broken = on.clone();
            mutate(broken.foreground.as_mut().unwrap());
            let verdict = runner_verdict(&broken, registry);
            assert_eq!(
                (verdict.state, verdict.via),
                ("off", "foreground"),
                "{verdict:?}"
            );
            assert!(verdict.detail.contains(expect), "{}", verdict.detail);
            assert!(verdict.problem.is_some());
            let object = status_object(registry, &broken, &verdict);
            assert_eq!(object["fix"], FOREGROUND_FIX);
        }
        // A slower watch's interval widens the freshness bound.
        let mut slow = on.clone();
        let foreground = slow.foreground.as_mut().unwrap();
        foreground.interval_seconds = Some(3_600.0);
        foreground.checked_at = Some(NOW - 3_000.0);
        assert_eq!(runner_verdict(&slow, registry).state, "on");
        // Duty off or unreadable is never on.
        let mut duty_off = on.clone();
        duty_off.duty_on = false;
        assert_eq!(runner_verdict(&duty_off, registry).state, "off");
        let mut duty_unknown = on.clone();
        duty_unknown.duty_known = false;
        assert_eq!(runner_verdict(&duty_unknown, registry).state, "unknown");
        // A pin holds it, naming the runner.
        let mut pinned = on.clone();
        pinned.pin = PinState::Present("demo".to_owned());
        let verdict = runner_verdict(&pinned, registry);
        assert_eq!((verdict.state, verdict.via), ("pinned-off", "foreground"));
        // Both runners: a live foreground watch beside the keeper or
        // the timer is on with a proven conflict and the stop-one fix.
        let mut keeper = facts();
        keeper.keeper = UnitProbe::Active;
        keeper.keeper_serves = Some(true);
        keeper.health = Some(fresh_health());
        keeper.foreground = Some(live_foreground());
        let verdict = runner_verdict(&keeper, registry);
        assert_eq!((verdict.state, verdict.via), ("on", "watch"));
        assert!(verdict
            .problem
            .as_deref()
            .unwrap()
            .contains("exactly one runner"));
        let object = status_object(registry, &keeper, &verdict);
        assert!(
            object["fix"].as_str().unwrap().contains("stop one runner"),
            "{object}"
        );
        let mut timer = facts();
        timer.timer = UnitProbe::Active;
        timer.timer_last_pass = Some(NOW - 60.0);
        timer.foreground = Some(live_foreground());
        let verdict = runner_verdict(&timer, registry);
        assert_eq!((verdict.state, verdict.via), ("on", "timer"));
        assert!(verdict.problem.as_deref().unwrap().contains("foreground"));
        // A dead foreground record beside the keeper is no conflict:
        // the keeper's own verdict stands.
        keeper.foreground.as_mut().unwrap().live_start = None;
        let verdict = runner_verdict(&keeper, registry);
        assert_eq!((verdict.state, verdict.via), ("on", "watch"));
        assert!(verdict.problem.is_none(), "{verdict:?}");
        // No record and no systemctl: unknown, as before.
        let mut bare = facts();
        unprobeable(&mut bare);
        assert_eq!(runner_verdict(&bare, registry).state, "unknown");
    }

    #[test]
    fn foreground_runner_check_rows() {
        let registry = Path::new("/reg");
        let judged = |runner_facts: &RunnerFacts| {
            let verdict = runner_verdict(runner_facts, registry);
            let mut check = check_facts();
            check.runner = runner_json(runner_facts, &verdict, registry);
            check.verdict = verdict;
            check
        };
        let mut on = facts();
        on.keeper = UnitProbe::Unknown("cannot run systemctl".to_owned());
        on.timer = UnitProbe::Unknown("cannot run systemctl".to_owned());
        let mut bare = on.clone();
        on.foreground = Some(live_foreground());
        // A live foreground runner proves the runner row clean.
        let check = judged(&on);
        let (violations, _, unproven, exit) = evaluate_check(&check);
        assert_eq!(exit, 0, "{:?} {:?}", violations, unproven);
        assert_eq!(check.runner["via"], "foreground");
        assert_eq!(check.runner["foreground"]["live"], true);
        assert!(check_report(&check)
            .text
            .ends_with("agentctl tabs check: ok: all tab invariants hold (own workspace w1, runner foreground)"));
        // A dead one is the hygiene-daemon-dead violation with the
        // foreground fix.
        on.foreground.as_mut().unwrap().live_start = None;
        let (violations, _, _, exit) = evaluate_check(&judged(&on));
        assert_eq!(exit, 1);
        assert_eq!(names(&violations), ["hygiene-daemon-dead"]);
        assert_eq!(violations[0].fix.as_deref(), Some(FOREGROUND_FIX));
        // No record and no systemctl: unproven, the fix naming the
        // foreground option.
        bare.foreground = None;
        let (_, _, unproven, exit) = evaluate_check(&judged(&bare));
        assert_eq!(exit, 2);
        assert_eq!(names(&unproven), ["runner-unproven"]);
        assert!(unproven[0]
            .fix
            .as_deref()
            .unwrap()
            .contains("Hosts without systemd"));
        // Both runners: violation naming stop-one.
        let mut both = facts();
        both.keeper = UnitProbe::Active;
        both.keeper_serves = Some(true);
        both.health = Some(fresh_health());
        both.foreground = Some(live_foreground());
        let (violations, _, _, exit) = evaluate_check(&judged(&both));
        assert_eq!(exit, 1);
        assert!(violations[0]
            .fix
            .as_deref()
            .unwrap()
            .contains("stop one runner"));
    }

    fn check_facts() -> CheckFacts {
        let runner_facts = {
            let mut on = facts();
            on.keeper = UnitProbe::Active;
            on.keeper_serves = Some(true);
            on.health = Some(fresh_health());
            on
        };
        let verdict = runner_verdict(&runner_facts, Path::new("/reg"));
        CheckFacts {
            own_workspace: Some("w1".to_owned()),
            own_reason: None,
            incomplete: Vec::new(),
            herdr_error: None,
            config_error: None,
            shown: vec!["w1:t1".to_owned(), "w1:t2".to_owned()],
            ranked: vec![
                (
                    "w1:t1".to_owned(),
                    crate::tab_order::OrderKey {
                        class: crate::tab_order::CLASS_LEAD,
                        transitive: 0,
                        seat: crate::tab_order::SEAT_DESIGNATED,
                        name: "coord".to_owned(),
                    },
                ),
                (
                    "w1:t2".to_owned(),
                    crate::tab_order::OrderKey {
                        class: crate::tab_order::CLASS_WORKER,
                        transitive: 0,
                        seat: 0,
                        name: "lane-a".to_owned(),
                    },
                ),
            ],
            order_proven: true,
            coordinator: Some(CoordinatorFact {
                name: "coord".to_owned(),
                tab: Some("w1:t1".to_owned()),
                actual: Some(0),
                expected: Some(0),
                front: vec!["w1:t1 (coord)".to_owned()],
                problem: None,
            }),
            strays: Vec::new(),
            orphans: Vec::new(),
            viewers: Vec::new(),
            verdict,
            pin: PinState::Absent,
            duty_on: Some(true),
            runner: json!({"via": "watch"}),
            checked_at: NOW,
            designation_problem: None,
        }
    }

    fn names(rows: &[CheckRow]) -> Vec<&str> {
        rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn check_exit_codes_clean_violations_unproven() {
        let (violations, held, unproven, exit) = evaluate_check(&check_facts());
        assert_eq!(exit, 0);
        assert!(violations.is_empty() && held.is_empty() && unproven.is_empty());
        // Each violation kind exits 1 with its row.
        let mut displaced = check_facts();
        displaced.coordinator.as_mut().unwrap().actual = Some(1);
        let (violations, _, _, exit) = evaluate_check(&displaced);
        assert_eq!(exit, 1);
        assert_eq!(names(&violations), ["coordinator-tab-not-first"]);
        let mut drift = check_facts();
        drift.shown = vec!["w1:t2".to_owned(), "w1:t1".to_owned()];
        drift.coordinator.as_mut().unwrap().actual = Some(0);
        let (violations, _, _, exit) = evaluate_check(&drift);
        assert_eq!(exit, 1);
        assert!(names(&violations).contains(&"tab-order-drift"));
        let mut stray = check_facts();
        stray.strays.push(StrayFact {
            pane_id: "w1:p9".to_owned(),
            tab_id: "w1:t9".to_owned(),
            why: "close (bare idle shell)".to_owned(),
            idle_seconds: 900.0,
            grace_seconds: 600.0,
        });
        stray.orphans.push(OrphanFact {
            tab_id: "w1:t8".to_owned(),
            grace_remaining_seconds: Some(0.0),
        });
        stray.viewers.push(ViewerFact {
            agent: "head".to_owned(),
            tab: Some("w1:t5".to_owned()),
            state: ViewerState::Dead("viewer pane is a proven idle shell".to_owned()),
        });
        let (violations, _, _, exit) = evaluate_check(&stray);
        assert_eq!(exit, 1);
        assert_eq!(
            names(&violations),
            ["stray-bare-shells", "orphan-tabs", "dead-viewer"]
        );
        // Evidence names total idle time and the grace it passed.
        assert!(
            violations[0]
                .evidence
                .contains("idle 900s, past the 600s grace"),
            "{}",
            violations[0].evidence
        );
        // A named dead viewer's fix names one keeper pass and the
        // per-agent repair (#2791).
        let viewer_fix = violations[2].fix.as_deref().unwrap();
        assert!(viewer_fix.contains("agentctl watch --once"), "{viewer_fix}");
        assert!(viewer_fix.contains("agentctl repair head"), "{viewer_fix}");
        // No recorded viewer: only a keeper pass creates one, because
        // repair refuses a record naming no viewer.
        stray.viewers[0].tab = None;
        stray.viewers[0].state = ViewerState::Dead("no recorded viewer tab".to_owned());
        let (violations, _, _, _) = evaluate_check(&stray);
        let viewer_fix = violations[2].fix.as_deref().unwrap();
        assert!(viewer_fix.contains("agentctl watch --once"), "{viewer_fix}");
        assert!(!viewer_fix.contains("repair"), "{viewer_fix}");
        // Dead daemon.
        let mut dead = check_facts();
        dead.verdict = runner_verdict(&facts(), Path::new("/reg"));
        let (violations, _, _, exit) = evaluate_check(&dead);
        assert_eq!(exit, 1);
        assert_eq!(names(&violations), ["hygiene-daemon-dead"]);
        assert_eq!(violations[0].fix.as_deref(), Some(ENABLE_FIX));
        // Both runners active: the fix disables one runner, because
        // `tabs enable` refuses in that state (#2878 S7).
        let mut both_active = check_facts();
        let mut both_facts = facts();
        both_facts.keeper = UnitProbe::Active;
        both_facts.keeper_serves = Some(true);
        both_facts.timer = UnitProbe::Active;
        both_active.verdict = runner_verdict(&both_facts, Path::new("/reg"));
        both_active.runner = json!({
            "via": "watch",
            "keeper": {"unit": KEEPER_UNIT, "active": true},
            "timer": {"unit": "agentctl-tab-hygiene-x.timer", "active": true},
        });
        let (violations, _, _, exit) = evaluate_check(&both_active);
        assert_eq!(exit, 1);
        let fix = violations[0].fix.as_deref().unwrap();
        assert!(fix.contains("disable one runner"), "{fix}");
        assert!(fix.contains("agentctl-tab-hygiene-x.timer"), "{fix}");
        assert!(fix.contains(KEEPER_UNIT), "{fix}");
        // Keeping one runner converges (#2878 M3): the fix then
        // runs the kept runner's enable, which clears the other
        // runner's restore listing that `disable --now` leaves.
        assert!(fix.contains("agentctl tabs enable --timer"), "{fix}");
        assert!(fix.contains("boot listing"), "{fix}");
        // Boot-both fixes name the enable that clears the other
        // runner's boot presence (#2878 M3): the timer side names
        // `tabs enable --timer`, never plain `tabs enable`, which
        // refuses while the timer runs.
        let mut timer_boot = check_facts();
        let mut timer_boot_facts = facts();
        timer_boot_facts.timer = UnitProbe::Active;
        timer_boot_facts.timer_last_pass = Some(NOW - 60.0);
        timer_boot_facts.timer_pass_boot = Some(BOOT.to_owned());
        timer_boot_facts.restore_units = vec![KEEPER_UNIT.to_owned()];
        timer_boot.verdict = runner_verdict(&timer_boot_facts, Path::new("/reg"));
        timer_boot.runner = json!({
            "via": "timer",
            "keeper": {"unit": KEEPER_UNIT, "active": false},
            "timer": {"unit": "agentctl-tab-hygiene-x.timer", "active": true},
        });
        let (violations, _, _, exit) = evaluate_check(&timer_boot);
        assert_eq!(exit, 1);
        assert_eq!(violations[0].fix.as_deref(), Some(ENABLE_TIMER_FIX));
        let mut watch_boot = check_facts();
        let mut watch_boot_facts = facts();
        watch_boot_facts.keeper = UnitProbe::Active;
        watch_boot_facts.keeper_serves = Some(true);
        watch_boot_facts.health = Some(fresh_health());
        watch_boot_facts.timer_enabled = Some(true);
        watch_boot.verdict = runner_verdict(&watch_boot_facts, Path::new("/reg"));
        watch_boot.runner = json!({
            "via": "watch",
            "keeper": {"unit": KEEPER_UNIT, "active": true},
            "timer": {"unit": "agentctl-tab-hygiene-x.timer", "active": false},
        });
        let (violations, _, _, exit) = evaluate_check(&watch_boot);
        assert_eq!(exit, 1);
        assert_eq!(violations[0].fix.as_deref(), Some(ENABLE_FIX));
        // Unproven alone exits 2; a proven violation wins over it.
        let mut unproven_only = check_facts();
        unproven_only.incomplete = vec!["record lane-a unreadable".to_owned()];
        let (_, _, unproven, exit) = evaluate_check(&unproven_only);
        assert_eq!(exit, 2);
        assert_eq!(names(&unproven), ["records-incomplete"]);
        let mut both = unproven_only;
        both.verdict = runner_verdict(&facts(), Path::new("/reg"));
        let (violations, _, unproven, exit) = evaluate_check(&both);
        assert_eq!(exit, 1, "violations {violations:?} unproven {unproven:?}");
        // Pin: runner rows held, live rows still evaluate.
        let mut pinned = stray;
        pinned.pin = PinState::Present("manual layout".to_owned());
        pinned.verdict = runner_verdict(
            &{
                let mut f = facts();
                f.pin = PinState::Present("manual layout".to_owned());
                f
            },
            Path::new("/reg"),
        );
        let (violations, held, _, exit) = evaluate_check(&pinned);
        assert_eq!(exit, 1);
        assert_eq!(names(&held), ["hygiene-daemon-dead"]);
        assert!(names(&violations).contains(&"stray-bare-shells"));
        let mut pinned_clean = check_facts();
        pinned_clean.pin = PinState::Present("manual layout".to_owned());
        pinned_clean.verdict = pinned.verdict.clone();
        let (violations, held, unproven, exit) = evaluate_check(&pinned_clean);
        assert_eq!(exit, 0);
        assert!(violations.is_empty() && unproven.is_empty());
        assert_eq!(names(&held), ["hygiene-daemon-dead"]);
        // Herdr unreachable and unprobed viewer are unproven.
        let mut down = check_facts();
        down.herdr_error = Some("connection refused".to_owned());
        let (_, _, unproven, exit) = evaluate_check(&down);
        assert_eq!(exit, 2);
        assert_eq!(names(&unproven), ["herdr-unreachable"]);
        let mut unprobed = check_facts();
        unprobed.viewers.push(ViewerFact {
            agent: "head".to_owned(),
            tab: Some("w1:t5".to_owned()),
            state: ViewerState::Unprobed("proof failed".to_owned()),
        });
        let (_, _, unproven, exit) = evaluate_check(&unprobed);
        assert_eq!(exit, 2);
        assert_eq!(names(&unproven), ["viewer-unprobed"]);
    }

    #[test]
    fn a_pinned_or_duty_off_unnamed_viewer_names_the_blocker_first() {
        // #2791: a keeper pass under a pin or with the duty off is
        // report-only, and repair refuses an unnamed viewer, so the
        // fix names unpinning or enabling the duty before the pass.
        for (pinned, duty_on, tab, needles) in [
            (
                true,
                Some(true),
                None,
                vec!["tab-hygiene.pin", "watch --once"],
            ),
            (
                false,
                Some(false),
                None,
                vec!["enable the tab_hygiene duty", "watch --once"],
            ),
            (
                true,
                Some(false),
                None,
                vec!["tab-hygiene.pin", "enable the tab_hygiene duty"],
            ),
            (
                true,
                Some(false),
                Some("w1:t5"),
                vec!["tab-hygiene.pin", "agentctl repair head"],
            ),
        ] {
            let mut facts = check_facts();
            if pinned {
                facts.pin = PinState::Present("manual".to_owned());
            }
            facts.duty_on = duty_on;
            facts.viewers.push(ViewerFact {
                agent: "head".to_owned(),
                tab: tab.map(str::to_owned),
                state: ViewerState::Dead("no recorded viewer tab".to_owned()),
            });
            let (violations, _, _, _) = evaluate_check(&facts);
            let fix = violations
                .iter()
                .find(|row| row.name == "dead-viewer")
                .unwrap()
                .fix
                .as_deref()
                .unwrap();
            for needle in needles {
                assert!(fix.contains(needle), "{fix}");
            }
            if tab.is_none() {
                assert!(!fix.contains("repair"), "{fix}");
            }
        }
    }

    #[test]
    fn recheck_gate_refuses_closes_the_pass_would_refuse() {
        let pane_fact = |id: &str, tab: &str, idle: bool| crate::tabs::PaneFacts {
            pane_id: id.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: "w1".to_owned(),
            label: Some("shell".to_owned()),
            idle_shell: Some(idle),
            composer_text: false,
            foreground: "bash".to_owned(),
            cwd: "/work/slot".to_owned(),
            terminal_id: None,
        };
        let dry = |proposed: Vec<crate::tabs::TabAction>,
                   agents: Vec<crate::tabs::AgentFacts>,
                   evidence: crate::tabs::Evidence| DryRunFacts {
            listing: Value::Null,
            own_workspace: Some("w1".to_owned()),
            own_reason: None,
            incomplete: Vec::new(),
            proposed,
            pane_facts: vec![pane_fact("w1:p9", "w1:t9", true)],
            agents,
            evidence,
            panes: vec![pane("w1:p9", "w1:t9")],
            order_tabs: vec![("w1".to_owned(), "w1:t9".to_owned())],
            order_from_socket: true,
            ranked: Vec::new(),
            unreadable_panes: Vec::new(),
        };
        let close_pane = crate::tabs::TabAction::ClosePane {
            pane_id: "w1:p9".to_owned(),
            tab_id: "w1:t9".to_owned(),
            why: "close (bare idle shell)".to_owned(),
        };
        // A clean unclaimed idle shell passes the gate.
        assert!(recheck_proposed_closes(&dry(
            vec![close_pane.clone()],
            Vec::new(),
            crate::tabs::Evidence::complete("w1"),
        ))
        .is_ok());
        // A record claiming the pane refuses, however the planner
        // proposed it: the gate is the load-bearing guard.
        let claimed = crate::tabs::AgentFacts {
            name: "lane-a".to_owned(),
            adapter: "herdr".to_owned(),
            backend: "herdr".to_owned(),
            pane_id: Some("w1:p9".to_owned()),
            viewer_tab_id: None,
            lifecycle: "running".to_owned(),
            headless: false,
            viewer_is_tail: false,
            viewer_created_at: None,
            harness_anchor: false,
            cwd: "/work/slot".to_owned(),
            live_proven: true,
            workspace_id: Some("w1".to_owned()),
            terminal_id: None,
        };
        let refused = recheck_proposed_closes(&dry(
            vec![close_pane.clone()],
            vec![claimed.clone()],
            crate::tabs::Evidence::complete("w1"),
        ))
        .unwrap_err();
        assert!(refused.contains("w1:p9"), "{refused}");
        // #2733: a proposed close in a protected coordinator's seat
        // tab refuses at the gate by that name.
        let mut coord = claimed;
        coord.name = "coord".to_owned();
        coord.pane_id = None;
        let mut evidence = crate::tabs::Evidence::complete("w1");
        evidence.protected_coordinators.insert("coord".to_owned());
        evidence.seats.push(crate::tabs::SeatClaim {
            agent: "coord".to_owned(),
            tab_id: Some("w1:t9".to_owned()),
            pane_id: None,
            fate: None,
        });
        let refused =
            recheck_proposed_closes(&dry(vec![close_pane], vec![coord], evidence)).unwrap_err();
        assert!(refused.contains("protected coordinator tab"), "{refused}");
        // An orphan close whose tab report shows a pane refuses.
        let mut evidence = crate::tabs::Evidence::complete("w1");
        evidence.listed_tabs.insert("w1:t8".to_owned());
        evidence.seats.push(crate::tabs::SeatClaim {
            agent: "dead".to_owned(),
            tab_id: Some("w1:t8".to_owned()),
            pane_id: Some("w1:p99".to_owned()),
            fate: Some(crate::tabs::PaneFate::Gone),
        });
        evidence.tab_reports.insert(
            "w1:t8".to_owned(),
            Ok(crate::client::TabInfo {
                workspace_id: Some("w1".to_owned()),
                pane_count: Some(1),
                agent_status: None,
            }),
        );
        let refused = recheck_proposed_closes(&dry(
            vec![crate::tabs::TabAction::CloseTab {
                tab_id: "w1:t8".to_owned(),
                why: crate::tabs::ORPHAN_TAB_WHY.to_owned(),
            }],
            Vec::new(),
            evidence,
        ))
        .unwrap_err();
        assert!(refused.contains("w1:t8"), "{refused}");
    }

    #[test]
    fn duty_and_restore_unit_writes_are_idempotent_and_single_home() {
        let (root, registry) = scratch("duty");
        assert!(set_tab_hygiene_duty(&registry, false).unwrap());
        assert!(
            !RestoreConfig::load_for_watch(&registry)
                .unwrap()
                .duties
                .tab_hygiene
        );
        assert!(registry.join("watch.json").exists());
        assert!(!set_tab_hygiene_duty(&registry, false).unwrap());
        assert!(set_tab_hygiene_duty(&registry, true).unwrap());
        assert!(record_restore_unit(&registry, KEEPER_UNIT).unwrap());
        assert!(!record_restore_unit(&registry, KEEPER_UNIT).unwrap());
        let loaded = RestoreConfig::load(&registry).unwrap();
        assert_eq!(loaded.units, [KEEPER_UNIT]);
        // Duties living in restore.json stay there: no watch.json
        // duties key appears beside them (the both-files refusal).
        let (root2, registry2) = scratch("duty-restore");
        fs::write(
            registry2.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "coordinator": "coord", "duties": {"tab_hygiene": true}})
                .to_string(),
        )
        .unwrap();
        assert!(set_tab_hygiene_duty(&registry2, false).unwrap());
        assert!(!registry2.join("watch.json").exists());
        assert!(
            !RestoreConfig::load_for_watch(&registry2)
                .unwrap()
                .duties
                .tab_hygiene
        );
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(root2);
    }

    #[test]
    fn early_runner_is_boot_present_recorded_once_and_removed_from_both_lists() {
        // #1975: a hand-edited early keeper must not vanish from
        // detection or resurrect after a runner switch.
        let (root, registry) = scratch("early-runner");
        fs::write(
            registry.join("restore.json"),
            json!({
                "schema": "agentctl-restore/v1",
                "early_units": [KEEPER_UNIT],
                "units": [KEEPER_UNIT, "late.service"],
            })
            .to_string(),
        )
        .unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let facts = detect_runner(&registry, &host, Some(&host.health_path));
        assert!(keeper_boot_present(&facts), "{facts:?}");
        assert!(!record_restore_unit(&registry, KEEPER_UNIT).unwrap());
        assert!(remove_restore_units(&registry, &[KEEPER_UNIT]).unwrap());
        let loaded = RestoreConfig::load(&registry).unwrap();
        assert!(loaded.early_units.is_empty(), "{loaded:?}");
        assert_eq!(loaded.units, ["late.service"]);
        assert!(!remove_restore_units(&registry, &[KEEPER_UNIT]).unwrap());
        // An early-only listing is still boot presence, and recording
        // it writes nothing late.
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "early_units": [KEEPER_UNIT]}).to_string(),
        )
        .unwrap();
        let facts = detect_runner(&registry, &host, Some(&host.health_path));
        assert!(keeper_boot_present(&facts), "{facts:?}");
        assert!(!record_restore_unit(&registry, KEEPER_UNIT).unwrap());
        assert!(RestoreConfig::load(&registry).unwrap().units.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    fn enable_options(root: &Path, timer: bool) -> EnableOptions {
        EnableOptions {
            timer,
            dest: root.join("units"),
            agentctl: PathBuf::from("/bin/agentctl"),
            herdr: PathBuf::from("/bin/herdr"),
            force: false,
            verify_timeout: Duration::from_secs(5),
            health_path: Some(root.join("watch/health.json")),
            automatic: false,
            path_error: None,
        }
    }

    #[test]
    fn fresh_registry_enable_waits_for_the_first_registered_agent() {
        // The setup skill's ordering (#2878 M1): a fresh registry
        // has profiles and a workspace label but no agent record, so
        // the own workspace cannot resolve and enable refuses
        // changing nothing; once the coordinator registers (phase
        // 7), the same enable reaches gardening on.
        let (root, registry) = scratch("fresh-setup");
        let mut client = FakeClient::new(Vec::new());
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            Some(&host.health_path),
        );
        assert_ne!(check.exit_code, 0, "{}", check.document);
        assert!(
            check.document["unproven"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "own-workspace-unresolved"),
            "{}",
            check.document
        );
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("own workspace"),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        // The coordinator registers: its verified claim resolves
        // the own workspace and enable now succeeds.
        write_agent(
            &registry,
            "coord",
            json!({"pane_id": "w1:p1", "tab_id": "w1:t1", "profile": "coordinator"}),
        );
        client.panes.push(pane("w1:p1", "w1:t1"));
        client.labels.insert("w1:t1".to_owned(), "coord".to_owned());
        let socket = fake_socket(&root, vec!["w1:t1".to_owned()]);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["enabled"], true);
        assert_eq!(report.document["tab_hygiene"]["state"], "on");
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(check.exit_code, 0, "{}", check.document);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_installs_verifies_and_reruns_without_changes() {
        let (root, registry, client) = clean_fixture("enable");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let options = enable_options(&root, false);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &options,
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["enabled"], true);
        assert_eq!(report.document["unit"], KEEPER_UNIT);
        assert_eq!(
            report.document["state_command"],
            format!("agentctl --registry {} tabs check", registry.display())
        );
        assert_eq!(report.document["dry_run"]["own_workspace"], "w1");
        assert!(root.join("units/agent-watch.service").exists());
        assert!(RestoreConfig::load(&registry)
            .unwrap()
            .units
            .contains(&KEEPER_UNIT.to_owned()));
        let mutating = host.mutating_calls();
        let verbs: Vec<&str> = mutating
            .iter()
            .filter_map(|argv| argv.get(2).map(String::as_str))
            .collect();
        assert_eq!(verbs, ["daemon-reload", "enable", "start"], "{verbs:?}");
        assert!(client.writes.lock().unwrap().is_empty());
        // Rerun: dry run and current state, no mutating call, no file
        // change anywhere under the scratch root.
        host.calls.borrow_mut().clear();
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &options,
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["already_enabled"], true);
        assert!(
            host.mutating_calls().is_empty(),
            "{:?}",
            host.calls.borrow()
        );
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_refusals_change_nothing() {
        // Pin exists.
        let (root, registry, client) = clean_fixture("refuse-pin");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        write_pin(&registry, "manual layout").unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("tab-hygiene.pin"),
            "{}",
            report.document
        );
        // Every refusal names its next command (#2878 S2).
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("rerun agentctl tabs enable"),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("; next: "),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
        // Own workspace does not resolve (label matches nothing).
        let (root, registry, client) = clean_fixture("refuse-own");
        write_private(
            &registry.join("profiles.json"),
            &json!({"schema": "agentctl-profiles/v1", "workspace": "elsewhere", "profiles": {}})
                .to_string(),
        );
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("own workspace"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("agentctl profiles"),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
        // Census incomplete: an unreadable record.
        let (root, registry, client) = clean_fixture("refuse-census");
        let broken = registry.join("agents/broken");
        fs::create_dir_all(&broken).unwrap();
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(broken.join("agent.json"), "{not json").unwrap();
        fs::set_permissions(broken.join("agent.json"), fs::Permissions::from_mode(0o600)).unwrap();
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("census is incomplete"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("agentctl tabs check"),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
        // The other runner is active.
        let (root, registry, client) = clean_fixture("refuse-runner");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.timer_active.set(true);
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("exactly one runner"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("disable --now"),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_keeper_refusal_names_the_timer_route() {
        let keeper = install_error(false, "these files exist with different contents");
        assert!(keeper.contains("--timer"), "{keeper}");
        assert!(keeper.contains("host pin"), "{keeper}");
        assert!(!install_error(true, "x").contains("--timer installs"));
        assert!(!install_error(false, "permission denied").contains("--timer"));
    }

    #[test]
    fn enable_recheck_refusal_through_finish_enable_changes_nothing() {
        // The re-check gate driven through enable's finishing path
        // (#2878 S5): a planner proposal its own re-checks refuse
        // never installs, starts, or writes.
        let (root, registry, _client) = clean_fixture("refuse-recheck");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let pane_fact = crate::tabs::PaneFacts {
            pane_id: "w1:p9".to_owned(),
            tab_id: "w1:t9".to_owned(),
            workspace_id: "w1".to_owned(),
            label: Some("shell".to_owned()),
            idle_shell: Some(true),
            composer_text: false,
            foreground: "bash".to_owned(),
            cwd: "/work/slot".to_owned(),
            terminal_id: None,
        };
        let claimed = crate::tabs::AgentFacts {
            name: "lane-a".to_owned(),
            adapter: "herdr".to_owned(),
            backend: "herdr".to_owned(),
            pane_id: Some("w1:p9".to_owned()),
            viewer_tab_id: None,
            lifecycle: "running".to_owned(),
            headless: false,
            viewer_is_tail: false,
            viewer_created_at: None,
            harness_anchor: false,
            cwd: "/work/slot".to_owned(),
            live_proven: true,
            workspace_id: Some("w1".to_owned()),
            terminal_id: None,
        };
        let dry = DryRunFacts {
            listing: json!({"own_workspace": "w1"}),
            own_workspace: Some("w1".to_owned()),
            own_reason: None,
            incomplete: Vec::new(),
            proposed: vec![crate::tabs::TabAction::ClosePane {
                pane_id: "w1:p9".to_owned(),
                tab_id: "w1:t9".to_owned(),
                why: "close (bare idle shell)".to_owned(),
            }],
            pane_facts: vec![pane_fact],
            agents: vec![claimed],
            evidence: crate::tabs::Evidence::complete("w1"),
            panes: vec![pane("w1:p9", "w1:t9")],
            order_tabs: vec![("w1".to_owned(), "w1:t9".to_owned())],
            order_from_socket: true,
            ranked: Vec::new(),
            unreadable_panes: Vec::new(),
        };
        let runner_facts = facts();
        let verdict = runner_verdict(&runner_facts, &registry);
        let before = dir_snapshot(&root);
        let report = finish_enable(
            &registry,
            &host,
            &enable_options(&root, false),
            dry,
            runner_facts,
            verdict,
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("re-check"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("tabs --dry-run"),
            "{}",
            report.document
        );
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_timer_then_keeper_is_refused() {
        let (root, registry, client) = clean_fixture("timer");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["unit"], timer_unit(&registry));
        assert!(root.join("units").join(timer_unit(&registry)).exists());
        assert!(RestoreConfig::load(&registry)
            .unwrap()
            .units
            .contains(&timer_unit(&registry)));
        host.calls.borrow_mut().clear();
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1);
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_switch_clears_the_other_runners_boot_presence() {
        // Keeper stopped but boot-present; enable --timer clears it.
        let (root, registry, client) = clean_fixture("switch-timer");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, KEEPER_UNIT).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_enabled.set(true);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        let units = RestoreConfig::load(&registry).unwrap().units;
        assert!(!units.contains(&KEEPER_UNIT.to_owned()), "{units:?}");
        assert!(units.contains(&timer_unit(&registry)), "{units:?}");
        assert!(!host.keeper_enabled.get(), "keeper still boot-enabled");
        assert!(
            host.mutating_calls().iter().any(|argv| {
                argv.iter().any(|arg| arg == "disable")
                    && argv.last().map(String::as_str) == Some(KEEPER_UNIT)
            }),
            "{:?}",
            host.calls.borrow()
        );
        let _ = fs::remove_dir_all(root);
        // Timer stopped but boot-present; enable (keeper) clears it.
        let (root, registry, client) = clean_fixture("switch-keeper");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, &timer_unit(&registry)).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.timer_enabled.set(true);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        let units = RestoreConfig::load(&registry).unwrap().units;
        assert!(!units.contains(&timer_unit(&registry)), "{units:?}");
        assert!(units.contains(&KEEPER_UNIT.to_owned()), "{units:?}");
        assert!(!host.timer_enabled.get(), "timer still boot-enabled");
        assert!(
            host.mutating_calls().iter().any(|argv| {
                argv.iter().any(|arg| arg == "disable")
                    && argv.last().map(String::as_str) == Some(timer_unit(&registry).as_str())
            }),
            "{:?}",
            host.calls.borrow()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_switch_refuses_before_writing_when_boot_presence_is_unprovable() {
        // Keeper enabled for boot but its ExecStart cannot be read:
        // enable --timer changes nothing, restore listing included.
        let (root, registry, client) = clean_fixture("switch-unprovable-keeper");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, KEEPER_UNIT).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_enabled.set(true);
        host.keeper_show_fails.set(true);
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        // The refusal shape (#2878 S2): `refused` + `next_command`,
        // never a bare `error` a machine consumer keying on the
        // refusal fields would miss.
        assert!(
            report.document.get("error").is_none(),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("cannot be proven to serve this registry"),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("; next: "),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("systemctl --user show"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("rerun agentctl tabs enable --timer"),
            "{}",
            report.document
        );
        assert_eq!(dir_snapshot(&root), before, "refusal wrote a file");
        assert!(
            host.mutating_calls().is_empty(),
            "{:?}",
            host.calls.borrow()
        );
        let _ = fs::remove_dir_all(root);
        // systemctl cannot run at all: enable (keeper) cannot prove
        // the timer's boot presence and changes nothing either.
        let (root, registry, client) = clean_fixture("switch-unprovable-timer");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, &timer_unit(&registry)).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.fail_systemctl.set(true);
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert!(
            report.document.get("error").is_none(),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("cannot prove whether"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("systemctl --user is-enabled"),
            "{}",
            report.document
        );
        assert_eq!(dir_snapshot(&root), before, "refusal wrote a file");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_switch_clear_failures_refuse_with_next_commands() {
        // The systemd disable itself fails (#2878 S2): the refusal
        // names the manual disable and the rerun, installs nothing.
        let (root, registry, client) = clean_fixture("switch-disable-fail");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, KEEPER_UNIT).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_enabled.set(true);
        host.fail_disable.set(true);
        let before = dir_snapshot(&root);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert!(
            report.document.get("error").is_none(),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("disabling the keeper for boot failed"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("systemctl --user disable agent-watch.service"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("rerun agentctl tabs enable --timer"),
            "{}",
            report.document
        );
        assert_eq!(dir_snapshot(&root), before, "refusal wrote a file");
        assert!(!root.join("units").exists(), "refusal installed units");
        let _ = fs::remove_dir_all(root);
        // The restore-listing removal fails: restore.json cannot be
        // read as a file, so clearing the timer's listing refuses
        // with the restore.json next step, through finish_enable.
        let (root, registry, _client) = clean_fixture("switch-restore-fail");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        fs::remove_file(registry.join("restore.json")).unwrap();
        fs::create_dir(registry.join("restore.json")).unwrap();
        let dry = DryRunFacts {
            listing: json!({"own_workspace": "w1"}),
            own_workspace: Some("w1".to_owned()),
            own_reason: None,
            incomplete: Vec::new(),
            proposed: Vec::new(),
            pane_facts: Vec::new(),
            agents: Vec::new(),
            evidence: crate::tabs::Evidence::complete("w1"),
            panes: Vec::new(),
            order_tabs: Vec::new(),
            order_from_socket: true,
            ranked: Vec::new(),
            unreadable_panes: Vec::new(),
        };
        let mut runner_facts = facts();
        runner_facts.timer_enabled = Some(false);
        let verdict = runner_verdict(&runner_facts, &registry);
        let report = finish_enable(
            &registry,
            &host,
            &enable_options(&root, false),
            dry,
            runner_facts,
            verdict,
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert!(
            report.document.get("error").is_none(),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("from restore.json units failed"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("restore.json units"),
            "{}",
            report.document
        );
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("rerun agentctl tabs enable"),
            "{}",
            report.document
        );
        assert!(!root.join("units").exists(), "refusal installed units");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_timer_converges_the_keep_timer_restore_listing() {
        // The S7 keep-timer path (#2878 M3): the timer gardens and
        // the keeper is only restore-listed (its systemd enablement
        // already dropped by `disable --now`). Boot-both reads on
        // with the problem, and `tabs enable --timer` clears the
        // listing so the next boot starts one runner.
        let (root, registry, client) = clean_fixture("keep-timer-converge");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        record_restore_unit(&registry, KEEPER_UNIT).unwrap();
        record_restore_unit(&registry, &timer_unit(&registry)).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.timer_active.set(true);
        host.timer_enabled.set(true);
        host.timer_pass_done.set(true);
        fs::write(
            registry.join(crate::restore::TAB_HYGIENE_STATE_FILE),
            json!({
                "schema": "agentctl-tab-hygiene/v1",
                "checked_at": NOW,
                "boot_id": BOOT,
                "bare_shell_since": {},
                "orphan_tab_since": {},
                "closed_bare_shells": [],
            })
            .to_string(),
        )
        .unwrap();
        let (_facts, verdict, object) =
            status_for(&registry, &host, Some(&root.join("watch/health.json")));
        assert_eq!(verdict.state, "on", "{verdict:?}");
        assert_eq!(object["fix"], "agentctl tabs enable --timer", "{object}");
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        let units = RestoreConfig::load(&registry).unwrap().units;
        assert!(!units.contains(&KEEPER_UNIT.to_owned()), "{units:?}");
        assert!(units.contains(&timer_unit(&registry)), "{units:?}");
        let (_facts, verdict, object) =
            status_for(&registry, &host, Some(&root.join("watch/health.json")));
        assert_eq!(verdict.problem, None, "{verdict:?}");
        assert_eq!(object["fix"], Value::Null, "{object}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn status_reads_health_from_the_keepers_state_dir() {
        // The default health path holds nothing; the keeper unit
        // names a custom state directory holding fresh health.
        let (root, registry, _client) = clean_fixture("state-dir");
        let custom = root.join("custom-watch");
        fs::create_dir_all(&custom).unwrap();
        fs::write(
            custom.join("health.json"),
            json!({
                "schema": "agentctl-watch-health/v1",
                "checked_at": NOW,
                "boot_id": BOOT,
                "duties": {"tab_hygiene": true},
                "ok": true,
                "closed_bare_shells": [],
            })
            .to_string(),
        )
        .unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_active.set(true);
        host.keeper_enabled.set(true);
        *host.keeper_state_dir.borrow_mut() = Some(custom);
        let (_facts, verdict, object) =
            status_for(&registry, &host, Some(&root.join("watch/health.json")));
        assert_eq!(verdict.state, "on", "{verdict:?}");
        assert_eq!(object["via"], "watch");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enable_verification_failure_leaves_units_and_exits_nonzero() {
        let (root, registry, client) = clean_fixture("verify-fail");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.write_health_on_start.set(false);
        let mut options = enable_options(&root, false);
        options.verify_timeout = Duration::from_secs(2);
        let report = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &options,
        );
        assert_eq!(report.exit_code, 1);
        assert_eq!(report.document["enabled"], false);
        assert!(report.document["verification_failed"].is_string());
        assert!(root.join("units/agent-watch.service").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn disable_pins_and_status_reports_pinned_off() {
        let (root, registry, _client) = clean_fixture("disable");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        // Empty reason refused, nothing written, next named.
        let report = tabs_disable(&registry, &host, "  ", Some(&host.health_path));
        assert_eq!(report.exit_code, 1);
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("--reason"),
            "{}",
            report.document
        );
        assert!(
            report.document["refused"]
                .as_str()
                .unwrap()
                .contains("; next: "),
            "{}",
            report.document
        );
        assert!(!registry.join(PIN_FILE).exists());
        let report = tabs_disable(&registry, &host, "manual layout", Some(&host.health_path));
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(
            fs::read_to_string(registry.join(PIN_FILE)).unwrap(),
            "manual layout\n"
        );
        assert!(
            !RestoreConfig::load_for_watch(&registry)
                .unwrap()
                .duties
                .tab_hygiene
        );
        assert_eq!(report.document["tab_hygiene"]["state"], "pinned-off");
        assert_eq!(
            report.document["tab_hygiene"]["pin_reason"],
            "manual layout"
        );
        assert_eq!(report.document["duty_tab_hygiene"], false);
        // The keeper keeps running (other duties); a standalone pass
        // is report-only and writes no state.
        assert!(host.keeper_active.get());
        let client = FakeClient::new(vec![pane("w1:p1", "w1:t1")]);
        let applied =
            crate::restore::tabs_apply(&client, &registry, &config(&registry), &host, None)
                .unwrap();
        assert_eq!(applied["applied"], false);
        assert!(applied["skipped"].as_str().unwrap().contains("pinned"));
        assert!(!registry
            .join(crate::restore::TAB_HYGIENE_STATE_FILE)
            .exists());
        assert!(client.writes.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
        // Timer runner: disable stops the timer too.
        let (root, registry, _client) = clean_fixture("disable-timer");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.timer_active.set(true);
        let report = tabs_disable(&registry, &host, "off for now", Some(&host.health_path));
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["timer_disabled"], true);
        assert!(!host.timer_active.get());
        let _ = fs::remove_dir_all(root);
        // A failed duty write reports the read-back duty (#2878 S1):
        // the pin lands, the broken watch config keeps the duty
        // unreadable, and the report says null, never a hardcoded
        // false.
        let (root, registry, _client) = clean_fixture("disable-duty-fail");
        fs::write(registry.join("watch.json"), "{not json").unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let report = tabs_disable(&registry, &host, "off for now", Some(&host.health_path));
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert_eq!(report.document["disabled"], false);
        assert!(registry.join(PIN_FILE).exists(), "pin must still land");
        assert_eq!(report.document["duty_tab_hygiene"], Value::Null);
        // The failed step names its next command (#2878 S2).
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("tabs disable"),
            "{}",
            report.document
        );
        let _ = fs::remove_dir_all(root);
        // A failed timer disable names the manual disable.
        let (root, registry, _client) = clean_fixture("disable-timer-fail");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.timer_active.set(true);
        host.fail_disable.set(true);
        let report = tabs_disable(&registry, &host, "off for now", Some(&host.health_path));
        assert_eq!(report.exit_code, 1, "{}", report.document);
        assert_eq!(report.document["disabled"], false);
        assert_eq!(report.document["timer_disabled"], false);
        assert!(
            report.document["next_command"]
                .as_str()
                .unwrap()
                .contains("disable --now"),
            "{}",
            report.document
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dead_viewer_remedies_recreate_the_fixture_record_class() {
        // The dead-viewer row judges harness-wrapper headless
        // records (#2878 M4, #2791). The remedies the row names must
        // accept that class: `agentctl repair` recreates an
        // idle-shell viewer, and one keeper pass creates a missing
        // one.
        let (root, registry, mut client) = clean_fixture("viewer-heal");
        write_agent(
            &registry,
            "head",
            json!({
                "mode": "headless",
                "adapter": "harness-wrapper",
                "pane_id": null,
                "tab_id": null,
                "viewer_tab_id": "w1:t5",
            }),
        );
        client.panes.push(pane("w1:p5", "w1:t5"));
        client.idle.insert("w1:p5".to_owned(), true);
        client.labels.insert("w1:t5".to_owned(), "head".to_owned());
        client.tab_infos.insert(
            "w1:t5".to_owned(),
            crate::client::TabInfo {
                workspace_id: Some("w1".to_owned()),
                pane_count: Some(1),
                agent_status: None,
            },
        );
        let socket = fake_socket(
            &root,
            vec!["w1:t1".to_owned(), "w1:t5".to_owned(), "w1:t2".to_owned()],
        );
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        let viewer = report.document["violations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "dead-viewer")
            .expect("dead-viewer row");
        let fix = viewer["fix"].as_str().unwrap();
        assert!(fix.contains("agentctl watch --once"), "{fix}");
        assert!(fix.contains("agentctl repair head"), "{fix}");
        // The named remedy accepts the fixture: repair recreates
        // the idle-shell viewer in place.
        let manager = crate::subagents::ManagedAgents::new(&client, &registry).unwrap();
        let row = manager.repair("head").expect("viewer row");
        assert_eq!(row["state"], "recreated", "{row}");
        // Recreation types the console into the idle pane in place,
        // or replaces the tab through the ensure path; either is the
        // named remedy recreating the viewer.
        assert!(
            client
                .writes
                .lock()
                .unwrap()
                .iter()
                .any(|write| { write.contains("w1:p5") || write == "create_tab_with_pane" }),
            "{:?}",
            client.writes.lock().unwrap()
        );
        let _ = fs::remove_dir_all(root);
        // A missing viewer: one keeper pass creates it.
        let (root, registry, client) = clean_fixture("viewer-pass");
        write_agent(
            &registry,
            "head",
            json!({
                "mode": "headless",
                "adapter": "harness-wrapper",
                "pane_id": null,
                "tab_id": null,
                "viewer_tab_id": "w1:t5",
            }),
        );
        // No t5 label: the viewer tab is gone, and a label naming
        // it would make the CLI and socket listings disagree.
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let state_dir = root.join("watch");
        fs::create_dir_all(&state_dir).unwrap();
        crate::restore::watch(
            &client,
            &registry,
            &host,
            &config(&registry),
            &crate::restore::WatchOptions {
                agent_watch_state_dir: None,
                interval: Duration::from_secs(60),
                once: true,
                check_only: false,
                wrkslots: None,
                state_dir: Some(state_dir),
                queue_stale: Duration::from_secs(3600),
            },
            Some(&socket),
        )
        .unwrap();
        assert!(
            client
                .writes
                .lock()
                .unwrap()
                .iter()
                .any(|write| write == "create_tab_with_pane"),
            "{:?}",
            client.writes.lock().unwrap()
        );
        let record: Value = serde_json::from_str(
            &fs::read_to_string(registry.join("agents/head/agent.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["viewer_tab_id"], "w1:tnew", "{record}");
        let _ = fs::remove_dir_all(root);
    }

    fn violation_names(report: &CheckReport) -> Vec<String> {
        report.document["violations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn write_designation(registry: &Path, name: &str) {
        write_private(
            &registry.join("coordinator.json"),
            &json!({"schema": "agentctl-coordinator/v1", "name": name,
                    "token": "synthetic-fixture", "set_at": 0})
            .to_string(),
        );
    }

    #[test]
    fn tabs_listing_reports_only_proven_pane_missing_records() {
        // #2733 end to end: the designated coordinator (restore.json
        // names none) is marked with no command; a current-rule adopted
        // anchor gets its shape and an earlier-rule identity none; a
        // transient lookup and another backend are not rows; no token
        // value appears and the rows plan no action.
        let (root, registry, mut client) = clean_fixture("pane-missing");
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1"}).to_string(),
        )
        .unwrap();
        write_designation(&registry, "coord");
        client.panes.retain(|pane| pane.pane_id == "w1:p2");
        client.labels.remove("w1:t1");
        let identity = json!({
            "version": 1, "boot_id": "11111111-2222-3333-4444-555555555555",
            "pid": 4242, "starttime_ticks": 12345,
            "executable_device": 34, "executable_inode": 999,
        });
        for (name, extra) in [
            (
                "gone-native",
                json!({"pane_id": "w1:p-gone", "token": "tok-gone-native"}),
            ),
            (
                "gone-adopted",
                json!({"pane_id": "w1:p-adopted", "token": "tok-gone-adopted",
                       "adapter": "herdr-foreign", "anchor_rule": 2,
                       "harness_identity": identity}),
            ),
            (
                "old-anchor",
                json!({"pane_id": "w1:p-old", "token": "tok-old-anchor",
                       "adapter": "herdr-foreign", "anchor_rule": 1,
                       "harness_identity": identity}),
            ),
            (
                "flaky",
                json!({"pane_id": "w1:p-flaky", "token": "tok-flaky"}),
            ),
            (
                "tmux-lane",
                json!({"pane_id": "w1:p-tmux", "token": "tok-tmux",
                       "adapter": "tmux", "backend": "tmux"}),
            ),
        ] {
            write_agent(&registry, name, extra);
        }
        for pane in [
            "w1:p1",
            "w1:p-gone",
            "w1:p-adopted",
            "w1:p-old",
            "w1:p-tmux",
        ] {
            client.missing_panes.insert(pane.to_owned());
        }
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let listing =
            crate::restore::tabs_listing(&client, &registry, &config(&registry), &host, None)
                .unwrap();
        assert_eq!(listing["own_workspace"], "w1", "{listing}");
        assert!(listing.get("designation_problem").is_none(), "{listing}");
        let rows = listing["pane_missing"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["coord", "gone-adopted", "gone-native", "old-anchor"]
        );
        let by_name = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
        assert_eq!(by_name("coord")["designated_coordinator"], true);
        assert_eq!(by_name("coord")["retire_command"], Value::Null);
        assert_eq!(by_name("coord")["note"], "revive with restore");
        assert!(by_name("gone-adopted")["retire_command"]
            .as_str()
            .unwrap()
            .contains("--retire-dead-adoption --expected-token <token>"));
        assert!(by_name("gone-native")["retire_command"]
            .as_str()
            .unwrap()
            .contains("--retire-dead-native --expected-token <token>"));
        assert_eq!(by_name("old-anchor")["retire_command"], Value::Null);
        let printed = listing.to_string();
        for token in [
            "tok-gone-native",
            "tok-gone-adopted",
            "tok-old-anchor",
            "tok-flaky",
            "tok-tmux",
        ] {
            assert!(!printed.contains(token), "listing leaks {token}");
        }
        for key in ["would_do", "preview_after_grace"] {
            assert!(
                !listing[key].to_string().contains("p-gone")
                    && !listing[key].to_string().contains("p-adopted")
                    && !listing[key].to_string().contains("p-old"),
                "pane-missing rows plan no action in {key}: {}",
                listing[key]
            );
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_listing_moves_from_fresh_inputs_and_names_unproven_order() {
        let (root, registry, client) = clean_fixture("fresh-order");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        // Census sees canonical order; the fresh read is reversed, so
        // only fresh inputs can produce this move.
        let socket = fake_socket_orders(
            &root,
            vec![
                vec!["w1:t1".into(), "w1:t2".into()],
                vec!["w1:t2".into(), "w1:t1".into()],
            ],
        );
        let listing = crate::restore::tabs_listing(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
        )
        .unwrap();
        assert!(
            listing["would_do"].to_string().contains("MoveTab"),
            "{listing}"
        );
        assert_eq!(listing["tab_order_unproven"], Value::Null);
        // One unreadable record doesn't suppress the moves a pass
        // would still take.
        let broken = registry.join("agents/broken");
        fs::create_dir_all(&broken).unwrap();
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(broken.join("agent.json"), "{not json").unwrap();
        fs::set_permissions(broken.join("agent.json"), fs::Permissions::from_mode(0o600)).unwrap();
        let listing = crate::restore::tabs_listing(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
        )
        .unwrap();
        assert_eq!(listing["census_complete"], false, "{listing}");
        assert!(
            listing["would_do"].to_string().contains("MoveTab"),
            "{listing}"
        );
        let listing =
            crate::restore::tabs_listing(&client, &registry, &config(&registry), &host, None)
                .unwrap();
        assert!(listing["tab_order_unproven"]
            .as_str()
            .unwrap()
            .contains("no guarded"));
        let mut broken = client;
        broken.labels_error = true;
        std::fs::create_dir_all(root.join("second")).unwrap();
        let socket = fake_socket(&root.join("second"), vec!["w1:t2".into(), "w1:t1".into()]);
        let listing = crate::restore::tabs_listing(
            &broken,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
        )
        .unwrap();
        assert!(
            !listing["would_do"].to_string().contains("MoveTab"),
            "{listing}"
        );
        assert!(listing["tab_order_unproven"]
            .as_str()
            .unwrap()
            .contains("tab listing unreadable"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn designation_problem_is_uniform_and_never_moves_the_check_exit() {
        // #2733: list, check, enable, and apply all follow the registry
        // designation and report a disagreement. A problem alone is no
        // violation: a clean workspace checks clean with one reported.
        let (root, registry, client) = clean_fixture("designation");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        // Designation alone names the coordinator: without following
        // it the check could not prove a coordinator at all.
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1"}).to_string(),
        )
        .unwrap();
        write_designation(&registry, "coord");
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(check.exit_code, 0, "{}", check.document);
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "coordinator": "coord"}).to_string(),
        )
        .unwrap();
        write_private(&registry.join("coordinator.json"), "not json");
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(check.exit_code, 0, "{}", check.document);
        assert!(check.document["designation_problem"]
            .as_str()
            .unwrap()
            .contains("unreadable"));
        assert!(check.text.contains("designation_problem:"));
        // restore.json names coord; the registry designates lane-a.
        write_designation(&registry, "lane-a");
        let listing = crate::restore::tabs_listing(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
        )
        .unwrap();
        assert!(
            listing["designation_problem"]
                .as_str()
                .unwrap()
                .contains("lane-a"),
            "{listing}"
        );
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert!(check.document["designation_problem"]
            .as_str()
            .unwrap()
            .contains("lane-a"));
        let enable = tabs_enable(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, false),
        );
        assert!(
            enable.document["designation_problem"]
                .as_str()
                .unwrap()
                .contains("lane-a"),
            "{}",
            enable.document
        );
        assert!(
            enable.document["dry_run"]["pane_missing"].is_array(),
            "{}",
            enable.document
        );
        let applied = crate::restore::tabs_apply(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
        )
        .unwrap();
        assert!(
            applied["designation_problem"]
                .as_str()
                .unwrap()
                .contains("lane-a"),
            "{applied}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tabs_check_clean_workspace_exits_zero_and_writes_nothing() {
        let (root, registry, client) = clean_fixture("check-clean");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let before = dir_snapshot(&root);
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 0, "{}", report.document);
        assert_eq!(report.document["ok"], true);
        assert_eq!(report.document["schema"], CHECK_SCHEMA);
        assert_eq!(report.document["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(report.document["runner"]["via"], "watch");
        assert!(client.writes.lock().unwrap().is_empty());
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        let _ = fs::remove_dir_all(root);
    }

    fn broken_fixture(tag: &str) -> (PathBuf, PathBuf, FakeClient, PathBuf) {
        let (root, registry, mut client) = clean_fixture(tag);
        // A stray bare shell past grace, a dead headless viewer, and
        // a proven orphan tab, with the coordinator displaced.
        write_agent(
            &registry,
            "head",
            json!({"mode": "headless", "pane_id": null, "tab_id": null, "viewer_tab_id": "w1:t5"}),
        );
        write_agent(
            &registry,
            "dead",
            json!({"pane_id": "w1:p99", "tab_id": "w1:t9", "lifecycle": "stopped"}),
        );
        client.panes.push(pane("w1:p9", "w1:t3"));
        client.panes.push(pane("w1:p5", "w1:t5"));
        client.idle.insert("w1:p9".to_owned(), true);
        client.idle.insert("w1:p5".to_owned(), true);
        client.missing_panes.insert("w1:p99".to_owned());
        client.labels.insert("w1:t3".to_owned(), "shell".to_owned());
        client.labels.insert("w1:t5".to_owned(), "head".to_owned());
        client.labels.insert("w1:t9".to_owned(), "dead".to_owned());
        client.tab_infos.insert(
            "w1:t9".to_owned(),
            crate::client::TabInfo {
                workspace_id: Some("w1".to_owned()),
                pane_count: Some(0),
                agent_status: None,
            },
        );
        fs::write(
            registry.join(crate::restore::TAB_HYGIENE_STATE_FILE),
            json!({
                "schema": "agentctl-tab-hygiene/v1",
                "checked_at": NOW,
                "boot_id": BOOT,
                "bare_shell_since": {"w1:p9": NOW - 10_000.0},
                "orphan_tab_since": {"w1:t9": NOW - 10_000.0},
                "closed_bare_shells": [],
            })
            .to_string(),
        )
        .unwrap();
        let socket = fake_socket(
            &root,
            vec![
                "w1:t2".to_owned(),
                "w1:t1".to_owned(),
                "w1:t5".to_owned(),
                "w1:t3".to_owned(),
                "w1:t9".to_owned(),
            ],
        );
        (root, registry, client, socket)
    }

    #[test]
    fn tabs_check_names_each_violation_and_exits_one() {
        let (root, registry, client, socket) = broken_fixture("check-broken");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        // No runner: the daemon row fires with the live-tab rows.
        let before = dir_snapshot(&root);
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        let found = violation_names(&report);
        for wanted in [
            "hygiene-daemon-dead",
            "coordinator-tab-not-first",
            "tab-order-drift",
            "stray-bare-shells",
            "orphan-tabs",
            "dead-viewer",
        ] {
            assert!(found.contains(&wanted.to_owned()), "{wanted} in {found:?}");
        }
        for row in report.document["violations"].as_array().unwrap() {
            assert!(!row["evidence"].as_str().unwrap().is_empty());
            assert!(row["fix"].is_string(), "{row}");
        }
        assert!(client.writes.lock().unwrap().is_empty());
        assert!(host.mutating_calls().is_empty());
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        // JSON rows match the text rows.
        let text_names: Vec<String> = report
            .text
            .lines()
            .filter_map(|line| line.strip_prefix("violation "))
            .map(|rest| rest.split(':').next().unwrap().to_owned())
            .collect();
        assert_eq!(text_names, found);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tabs_check_pin_holds_runner_rows_and_still_reads_tabs() {
        let (root, registry, client, socket) = broken_fixture("check-pin");
        write_pin(&registry, "manual layout").unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 1, "{}", report.document);
        let held = report.document["held"].as_array().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0]["name"], "hygiene-daemon-dead");
        assert!(held[0]["evidence"]
            .as_str()
            .unwrap()
            .contains("manual layout"));
        let found = violation_names(&report);
        assert!(!found.contains(&"hygiene-daemon-dead".to_owned()));
        assert!(found.contains(&"stray-bare-shells".to_owned()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tabs_check_unproven_exits_two() {
        // Herdr unreachable.
        let (root, registry, mut client) = clean_fixture("check-down");
        client.panes_error = true;
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let before = dir_snapshot(&root);
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 2, "{}", report.document);
        assert_eq!(report.document["unproven"][0]["name"], "herdr-unreachable");
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        assert!(client.writes.lock().unwrap().is_empty());
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
        // Own workspace unresolved.
        let (root, registry, client) = clean_fixture("check-own");
        write_private(
            &registry.join("profiles.json"),
            &json!({"schema": "agentctl-profiles/v1", "workspace": "elsewhere", "profiles": {}})
                .to_string(),
        );
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let before = dir_snapshot(&root);
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 2, "{}", report.document);
        assert_eq!(
            report.document["unproven"][0]["name"],
            "own-workspace-unresolved"
        );
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        assert!(client.writes.lock().unwrap().is_empty());
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
        // Viewer pane unprobed.
        let (root, registry, mut client) = clean_fixture("check-viewer");
        write_agent(
            &registry,
            "head",
            json!({"mode": "headless", "pane_id": null, "tab_id": null, "viewer_tab_id": "w1:t5"}),
        );
        client.panes.push(pane("w1:p5", "w1:t5"));
        client.labels.insert("w1:t5".to_owned(), "head".to_owned());
        client.idle_err.insert("w1:p5".to_owned());
        let socket = fake_socket(
            &root,
            vec!["w1:t1".to_owned(), "w1:t5".to_owned(), "w1:t2".to_owned()],
        );
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let before = dir_snapshot(&root);
        let report = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(report.exit_code, 2, "{}", report.document);
        assert!(
            report.document["unproven"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "viewer-unprobed"),
            "{}",
            report.document
        );
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        assert!(client.writes.lock().unwrap().is_empty());
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
        // Watch config unreadable (#2878 S3): the check still
        // reports JSON with a config-unreadable unproven row and
        // exit 2, writing nothing.
        let (root, registry, _client) = clean_fixture("check-config");
        fs::write(registry.join("watch.json"), "{not json").unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        let error = RestoreConfig::load_for_watch(&registry)
            .unwrap_err()
            .to_string();
        let before = dir_snapshot(&root);
        let report = tabs_check_config_error(&registry, &host, Some(&host.health_path), error);
        assert_eq!(report.exit_code, 2, "{}", report.document);
        assert_eq!(report.document["schema"], CHECK_SCHEMA);
        assert!(
            report.document["unproven"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "config-unreadable"),
            "{}",
            report.document
        );
        assert_eq!(dir_snapshot(&root), before, "check wrote a file");
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn team_verify_agrees_with_tabs_check() {
        for (tag, pin, want) in [("agree-clean", false, "pass"), ("agree-pin", true, "held")] {
            let (root, registry, client) = clean_fixture(tag);
            if pin {
                write_pin(&registry, "manual layout").unwrap();
            }
            let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
            let host = FakeHost::new(&registry, &root.join("watch/health.json"));
            host.keeper_healthy();
            let check = tabs_check(
                &client,
                &registry,
                &config(&registry),
                &host,
                Some(&socket),
                Some(&host.health_path),
            );
            let report = crate::team_verify::verify_team(
                &client,
                &registry,
                &host,
                &config(&registry),
                &crate::team_verify::VerifyOptions {
                    state_dir: Some(root.clone()),
                    ack_timeout_seconds: 1800,
                    dismiss_allowlisted: false,
                    tab_socket: Some(socket.clone()),
                },
            )
            .unwrap();
            let row = report["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "tab-hygiene")
                .expect("tab-hygiene row");
            assert_eq!(
                row["status"], want,
                "check exit {}: {report}",
                check.exit_code
            );
            assert_eq!(verify_row(&check)["status"], want);
            let _ = fs::remove_dir_all(root);
        }
        // Broken tabs fail in both.
        let (root, registry, client, socket) = broken_fixture("agree-broken");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let check = tabs_check(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            Some(&host.health_path),
        );
        assert_eq!(check.exit_code, 1);
        let report = crate::team_verify::verify_team(
            &client,
            &registry,
            &host,
            &config(&registry),
            &crate::team_verify::VerifyOptions {
                state_dir: Some(root.clone()),
                ack_timeout_seconds: 1800,
                dismiss_allowlisted: false,
                tab_socket: Some(socket),
            },
        )
        .unwrap();
        let row = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "tab-hygiene")
            .unwrap();
        assert_eq!(row["status"], "fail", "{report}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_protected_stale_tail_is_held_and_never_moves_the_check_exit() {
        // #2733: check exits nonzero only for drift automation may
        // act on. A protected stale tail is a held row naming the
        // deliberate turnover; an unprotected dead viewer beside it
        // still violates, and a designation problem moves nothing.
        let mut facts = check_facts();
        facts.designation_problem = Some("restore.json and the registry disagree".into());
        facts.viewers.push(ViewerFact {
            agent: "coord".to_owned(),
            tab: Some("w1:t1".to_owned()),
            state: ViewerState::StaleTailProtected("viewer is a stale tail viewer".to_owned()),
        });
        let (violations, held, unproven, exit) = evaluate_check(&facts);
        assert_eq!(exit, 0, "{violations:?} {unproven:?}");
        assert_eq!(names(&held), ["stale-tail-protected"]);
        assert!(held[0]
            .fix
            .as_deref()
            .unwrap()
            .contains("agentctl repair coord"));
        let report = check_report(&facts);
        assert_eq!(report.exit_code, 0);
        assert!(report.document.get("designation_problem").is_some());
        facts.viewers.push(ViewerFact {
            agent: "lane".to_owned(),
            tab: Some("w1:t5".to_owned()),
            state: ViewerState::Dead("viewer is a stale tail viewer".to_owned()),
        });
        let (violations, held, _, exit) = evaluate_check(&facts);
        assert_eq!(exit, 1);
        assert_eq!(names(&violations), ["dead-viewer"]);
        assert_eq!(names(&held), ["stale-tail-protected"]);
    }
    #[test]
    fn the_default_timer_gardens_a_fresh_registry_and_respects_every_opt_out() {
        // Fresh, and equally an existing registry whose gardening
        // never started: the timer pair alone, never the keeper or
        // restore units, and a second ensure says nothing.
        let (root, registry, client) = clean_fixture("default-timer");
        let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            Some(&socket),
            &enable_options(&root, true),
        )
        .expect("the timer should start");
        assert_eq!(outcome["state"], "enabled", "{outcome}");
        assert_eq!(outcome["unit"], timer_unit(&registry));
        assert!(root.join("units").join(timer_unit(&registry)).exists());
        assert!(!root.join("units/agent-watch.service").exists());
        assert!(!root.join("units/agent-restore.service").exists());
        assert!(
            host.mutating_calls()
                .iter()
                .all(|argv| !argv.iter().any(|arg| arg == KEEPER_UNIT)),
            "{:?}",
            host.mutating_calls()
        );
        assert_eq!(
            ensure_default_timer(
                &client,
                &registry,
                &config(&registry),
                &host,
                Some(&socket),
                &enable_options(&root, true)
            ),
            None
        );
        let _ = fs::remove_dir_all(root);

        // A pin and an off duty are explicit acts: silence, and no
        // mutating call at all.
        for (tag, pin) in [("default-pin", true), ("default-duty-off", false)] {
            let (root, registry, client) = clean_fixture(tag);
            let socket = fake_socket(&root, vec!["w1:t1".to_owned(), "w1:t2".to_owned()]);
            if pin {
                write_pin(&registry, "manual layout").unwrap();
            } else {
                set_tab_hygiene_duty(&registry, false).unwrap();
            }
            let host = FakeHost::new(&registry, &root.join("watch/health.json"));
            assert_eq!(
                ensure_default_timer(
                    &client,
                    &registry,
                    &config(&registry),
                    &host,
                    Some(&socket),
                    &enable_options(&root, true)
                ),
                None,
                "{tag}"
            );
            assert!(host.mutating_calls().is_empty(), "{tag}");
            let _ = fs::remove_dir_all(root);
        }

        // No systemd degrades visibly and starts nothing, and a
        // keeper enabled for boot isn't disabled behind anyone's
        // back.
        let (root, registry, client) = clean_fixture("default-no-systemd");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.fail_systemctl.set(true);
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, true),
        )
        .expect("degradation should be visible");
        assert_eq!(outcome["state"], "degraded", "{outcome}");
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);
        let (root, registry, client) = clean_fixture("default-keeper-boot");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_enabled.set(true);
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, true),
        )
        .expect("degradation should be visible");
        assert_eq!(outcome["state"], "degraded", "{outcome}");
        assert!(
            host.mutating_calls().is_empty(),
            "{:?}",
            host.calls.borrow()
        );
        let _ = fs::remove_dir_all(root);

        // A binary without a user manager isn't a clean no-runner.
        let (root, registry, client) = clean_fixture("default-no-manager");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.no_manager.set(true);
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, true),
        )
        .expect("degradation should be visible");
        assert_eq!(outcome["state"], "degraded", "{outcome}");
        assert!(host.mutating_calls().is_empty());
        assert!(!root.join("units").exists());
        let _ = fs::remove_dir_all(root);
        assert!(matches!(
            classify_active(&CommandOutcome {
                status: Some(3),
                stdout: "inactive\n".to_owned(),
                stderr: String::new()
            }),
            UnitProbe::Inactive
        ));
        assert_eq!(
            classify_enabled(&CommandOutcome {
                status: Some(1),
                stdout: String::new(),
                stderr: "Failed to get unit file state: No such file or directory".to_owned()
            }),
            Some(false)
        );
        assert_eq!(
            classify_enabled(&CommandOutcome {
                status: Some(1),
                stdout: String::new(),
                stderr: "Failed to connect to bus: No such file or directory".to_owned()
            }),
            None
        );

        // A remembered failure warns without another census.
        let (root, registry, client) = clean_fixture("default-cached");
        fs::write(
            registry.join(DEFAULT_STATE_FILE),
            json!({"checked_at": NOW - 10.0, "detail": "tab gardening stays off: cached"})
                .to_string(),
        )
        .unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &enable_options(&root, true),
        )
        .expect("the cached warning should stand");
        assert!(outcome["detail"].as_str().unwrap().contains("cached"));
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);

        // An off duty outranks a fresh cached warning, with no probes.
        let (root, registry, client) = clean_fixture("default-cached-duty-off");
        fs::write(
            registry.join(DEFAULT_STATE_FILE),
            json!({"checked_at": NOW - 10.0, "detail": "cached"}).to_string(),
        )
        .unwrap();
        set_tab_hygiene_duty(&registry, false).unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        assert_eq!(
            ensure_default_timer(
                &client,
                &registry,
                &config(&registry),
                &host,
                None,
                &enable_options(&root, true)
            ),
            None
        );
        assert!(host.calls.borrow().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_path_error_only_surfaces_for_a_clean_no_runner_registry() {
        // The hook carries a unit-path failure into the ensure
        // instead of returning it, so the pin, duty, cache and
        // detection all judge first. Only a clean no-runner state
        // may name the path; a healthy or blocked registry in a
        // shell without Herdr says nothing about that shell.
        const PATH_ERROR: &str = "sentinel-path-error: herdr is not on PATH";
        let options = |root: &Path| {
            let mut options = enable_options(root, true);
            options.path_error = Some(PATH_ERROR.to_owned());
            options
        };

        // Healthy: silence, the stale cache cleared, nothing started.
        let (root, registry, client) = clean_fixture("default-path-healthy");
        fs::write(
            registry.join(DEFAULT_STATE_FILE),
            json!({"checked_at": NOW - 7200.0, "detail": "stale"}).to_string(),
        )
        .unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_healthy();
        assert_eq!(
            ensure_default_timer(
                &client,
                &registry,
                &config(&registry),
                &host,
                None,
                &options(&root)
            ),
            None
        );
        assert!(!registry.join(DEFAULT_STATE_FILE).exists());
        assert!(host.mutating_calls().is_empty());
        let _ = fs::remove_dir_all(root);

        // Blocked (a keeper enabled for boot, which the automatic
        // timer must leave alone): the blocked reason, never the path.
        let (root, registry, client) = clean_fixture("default-path-blocked");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        host.keeper_enabled.set(true);
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &options(&root),
        )
        .expect("degradation should be visible");
        let detail = outcome["detail"].as_str().unwrap();
        assert!(
            detail.contains("no keeper or timer is active")
                && detail.contains("left the existing runner state alone"),
            "{outcome}"
        );
        assert!(!detail.contains("sentinel-path-error"), "{outcome}");
        assert!(host.mutating_calls().is_empty());
        assert!(!root.join("units").exists());
        let _ = fs::remove_dir_all(root);

        // A fresh cache wins outright: its detail, and no probes.
        let (root, registry, client) = clean_fixture("default-path-cached");
        fs::write(
            registry.join(DEFAULT_STATE_FILE),
            json!({"checked_at": NOW - 10.0, "detail": "tab gardening stays off: sentinel-cached"})
                .to_string(),
        )
        .unwrap();
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &options(&root),
        )
        .expect("the cached warning should stand");
        assert_eq!(
            outcome["detail"], "tab gardening stays off: sentinel-cached",
            "{outcome}"
        );
        assert!(host.calls.borrow().is_empty(), "{:?}", host.calls.borrow());
        let _ = fs::remove_dir_all(root);

        // Clean: the path failure surfaces, installs nothing, and
        // lands in the same cache, so a second ensure repeats it
        // without another probe.
        let (root, registry, client) = clean_fixture("default-path-clean");
        let host = FakeHost::new(&registry, &root.join("watch/health.json"));
        let outcome = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &options(&root),
        )
        .expect("degradation should be visible");
        assert_eq!(outcome["state"], "degraded", "{outcome}");
        let detail = outcome["detail"].as_str().unwrap().to_owned();
        assert!(
            detail.contains("couldn't be prepared") && detail.contains(PATH_ERROR),
            "{outcome}"
        );
        assert!(host.mutating_calls().is_empty());
        assert!(!root.join("units").exists());
        let probes = host.calls.borrow().clone();
        assert!(!probes.is_empty(), "the clean state was never detected");
        let again = ensure_default_timer(
            &client,
            &registry,
            &config(&registry),
            &host,
            None,
            &options(&root),
        )
        .expect("the cached warning should stand");
        assert_eq!(again["detail"], detail.as_str(), "{again}");
        assert_eq!(
            *host.calls.borrow(),
            probes,
            "the cached path failure was probed again"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_duty_turned_off_during_the_census_stops_the_boot_listing_too() {
        // The census facts say the duty is on; the file the install
        // finishes beside says off (or can't be read at all). The
        // automatic recheck sits after the install and before
        // `record_restore_unit`, so the opt-out prevents the boot
        // listing as well as the start: boot restore starts every
        // listed unit without gating it on this duty.
        for (tag, unreadable, needle) in [
            (
                "default-duty-flip",
                false,
                "the tab_hygiene duty was turned off during enable",
            ),
            (
                "default-duty-unreadable",
                true,
                "the watch configuration cannot be read during enable",
            ),
        ] {
            let (root, registry, _client) = clean_fixture(tag);
            let watch = registry.join("watch.json");
            if unreadable {
                fs::write(&watch, "{not json").unwrap();
            } else {
                set_tab_hygiene_duty(&registry, false).unwrap();
            }
            let duty_file = fs::read(&watch).unwrap();
            let host = FakeHost::new(&registry, &root.join("watch/health.json"));
            let dry = DryRunFacts {
                listing: json!({"own_workspace": "w1"}),
                own_workspace: Some("w1".to_owned()),
                own_reason: None,
                incomplete: Vec::new(),
                proposed: Vec::new(),
                pane_facts: Vec::new(),
                agents: Vec::new(),
                evidence: crate::tabs::Evidence::complete("w1"),
                panes: Vec::new(),
                order_tabs: Vec::new(),
                order_from_socket: true,
                ranked: Vec::new(),
                unreadable_panes: Vec::new(),
            };
            // Clean census facts with the duty on: nothing blocked,
            // so the install really runs and only the recheck can
            // stop what follows it.
            let mut runner_facts = facts();
            runner_facts.keeper_enabled = Some(false);
            runner_facts.timer_enabled = Some(false);
            assert!(runner_facts.duty_on && runner_facts.duty_known);
            assert!(!default_blocked(&runner_facts));
            let verdict = runner_verdict(&runner_facts, &registry);
            let mut options = enable_options(&root, true);
            options.automatic = true;
            let report = finish_enable(&registry, &host, &options, dry, runner_facts, verdict);
            assert_eq!(report.exit_code, 1, "{tag}: {}", report.document);
            assert_eq!(report.document["enabled"], false, "{tag}");
            assert!(
                report.document["error"].as_str().unwrap().contains(needle),
                "{tag}: {}",
                report.document
            );
            // The install happened, which is what makes this a
            // recheck test rather than an early refusal.
            assert!(
                root.join("units").join(timer_unit(&registry)).exists(),
                "{tag}: {}",
                report.document
            );
            assert!(
                host.mutating_calls().is_empty(),
                "{tag}: {:?}",
                host.calls.borrow()
            );
            assert_eq!(fs::read(&watch).unwrap(), duty_file, "{tag}: duty moved");
            if !unreadable {
                assert!(
                    !RestoreConfig::load_for_watch_quiet(&registry)
                        .unwrap()
                        .duties
                        .tab_hygiene,
                    "{tag}"
                );
            }
            let restore = RestoreConfig::load_quiet(&registry).unwrap();
            assert!(
                !restore
                    .early_units
                    .iter()
                    .chain(&restore.units)
                    .any(|unit| unit == &timer_unit(&registry)),
                "{tag}: restore.json lists the timer: {restore:?}"
            );
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_deactivating_unit_names_itself() {
        // `deactivating` is unrecognised, so it stays unknown and no
        // automatic timer installs beside a keeper that's shutting
        // down; the evidence names the token instead of claiming
        // systemctl couldn't run. Stderr still wins when it explains
        // the failure, and silence keeps the plain fallback.
        let probe = classify_active(&CommandOutcome {
            status: Some(3),
            stdout: "deactivating\n".to_owned(),
            stderr: String::new(),
        });
        assert_eq!(
            probe,
            UnitProbe::Unknown("the unit is deactivating".to_owned())
        );
        let mut runner_facts = facts();
        runner_facts.keeper = probe;
        let verdict = runner_verdict(&runner_facts, Path::new("/registry/.agentctl"));
        assert_eq!(verdict.state, "unknown");
        assert!(
            verdict
                .unknown_reason
                .as_deref()
                .unwrap()
                .contains("the keeper unit cannot be probed: the unit is deactivating"),
            "{verdict:?}"
        );
        assert_eq!(
            classify_active(&CommandOutcome {
                status: Some(1),
                stdout: "deactivating\n".to_owned(),
                stderr: "Failed to connect to bus\n".to_owned(),
            }),
            UnitProbe::Unknown("Failed to connect to bus".to_owned())
        );
        assert_eq!(
            classify_active(&CommandOutcome {
                status: None,
                stdout: String::new(),
                stderr: String::new(),
            }),
            UnitProbe::Unknown("systemctl could not run".to_owned())
        );
    }

    #[test]
    fn a_piped_restore_config_refuses_tab_unit_writes() {
        // #3437 review: the unit writers read the configuration
        // on the loader's terms, so a pipe or a dangling link
        // refuses instead of hanging or becoming a fresh document
        // that drops the rest of the configuration. Runner
        // detection keeps its own degradation: no recorded units.
        use std::os::unix::fs::FileTypeExt;

        let (root, registry) = scratch("piped-config");
        let path = registry.join("restore.json");
        fs::remove_file(&path).unwrap();
        crate::restore::pipe_at(&path);
        // One budget per operation that meets the pipe (#3437
        // review), with the fixture and the fake built outside all
        // three, so a hot machine can't spend one operation's
        // budget on another's setup.
        let health = root.join("watch/health.json");
        let host = FakeHost::new(&registry, &health);
        let recorded_registry = registry.clone();
        let recorded = crate::restore::without_hanging(
            "record tab unit",
            std::slice::from_ref(&path),
            move || {
                record_restore_unit(&recorded_registry, KEEPER_UNIT)
                    .unwrap_err()
                    .to_string()
            },
        );
        let removed_registry = registry.clone();
        let removed = crate::restore::without_hanging(
            "remove tab unit",
            std::slice::from_ref(&path),
            move || {
                remove_restore_units(&removed_registry, &[KEEPER_UNIT])
                    .unwrap_err()
                    .to_string()
            },
        );
        let detect_registry = registry.clone();
        let facts = crate::restore::without_hanging(
            "detect tab runner",
            std::slice::from_ref(&path),
            move || detect_runner(&detect_registry, &host, Some(&health)).restore_units,
        );
        assert!(recorded.contains("not a regular file"), "{recorded}");
        assert!(removed.contains("not a regular file"), "{removed}");
        assert!(
            facts.is_empty(),
            "runner detection invented units: {facts:?}"
        );
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(registry.join("gone"), &path).unwrap();
        assert!(record_restore_unit(&registry, KEEPER_UNIT).is_err());
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_piped_or_dangling_tab_pin_is_still_an_opt_out() {
        // #3437 review: unreadable was always an opt-out; what
        // changed is that a pipe reaches it instead of hanging a
        // pass, and a dangling link stops reading as the absence
        // that lets gardening run.
        let (root, registry) = scratch("piped-pin");
        let path = registry.join(PIN_FILE);
        crate::restore::pipe_at(&path);
        let read_registry = registry.clone();
        let state = crate::restore::without_hanging(
            "tab pin read",
            std::slice::from_ref(&path),
            move || read_pin(&read_registry),
        );
        assert!(matches!(state, PinState::Unreadable(_)), "{state:?}");
        assert!(state.display_reason().is_some());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(registry.join("gone"), &path).unwrap();
        let state = read_pin(&registry);
        assert!(matches!(state, PinState::Unreadable(_)), "{state:?}");
        fs::remove_file(&path).unwrap();
        assert_eq!(read_pin(&registry), PinState::Absent);
        fs::write(&path, "  owner said no\n").unwrap();
        assert_eq!(
            read_pin(&registry),
            PinState::Present("owner said no".to_owned())
        );
        let _ = fs::remove_dir_all(root);
    }
}
