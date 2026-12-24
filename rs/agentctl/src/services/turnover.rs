//! `agentctl services turnover`: turn every daemon on the host
//! over to main, only where the code it runs from changed (#1179).
//!
//! Discovery is host-wide: every user unit running an agentctl binary,
//! whatever registry it names, plus other daemons of this codebase found by
//! their binary (reported; the snapshot carries no binary for them).
//! Scope is opt-out: only a documented pin skips a unit or a registry
//! (`REGISTRY/turnover.pin`, `REGISTRY/turnover-pins/<unit>.pin`, reason =
//! file contents), and a registry carrying `REGISTRY/team-pin.json`
//! deploys from its own committed submodule pin instead (#3109), so
//! turnover leaves it alone in every mode. Pins are re-read immediately before any action on a
//! unit (#2120), so a pin written after planning still skips it.
//! Refresh of agentctl units reuses `services refresh`
//! per registry, bridges last within a registry, and the global agentctl
//! binary moves last of all under the same changed-paths test.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::discover::{self, Kind, OptionTables, Service};
use super::host::Host;
use super::refresh::RefreshOptions;
use super::snapshot::{self, BuildOptions, Snapshot};

/// Binaries that mark a unit as a daemon of this codebase the snapshot cannot
/// move (it carries only agentctl and its Slack plugin): discovered and
/// reported, never refreshed by turnover.
const OTHER_BINARIES: [&str; 6] = [
    "tick-hub",
    "wrkslots",
    "wrkslotsd",
    "dagrun",
    "agent-teams",
    "wrkviz",
];

/// A local wall-clock window no turnover may start in (#3075
/// turnover-exclusion-window), such as `07:00-09:00 America/New_York`:
/// the start minute is inside, the end minute is outside, and a window
/// whose end is not after its start runs through midnight. The zone is
/// an IANA name, judged in that zone's wall time year-round, so a
/// `Persistent=true` timer catching a missed run up at boot inside the
/// window is deferred exactly as a run the timer fires on time would be.
#[derive(Clone, Debug)]
pub struct ExclusionWindow {
    start_minute: u32,
    end_minute: u32,
    timezone: String,
    zone: chrono_tz::Tz,
}

/// One reading of an [`ExclusionWindow`] against a clock: when it was
/// read, in the window's zone, and why the run is deferred when it is.
#[derive(Clone, Debug)]
pub(crate) struct ExclusionCheck {
    pub(crate) observed_at: String,
    pub(crate) detail: Option<String>,
}

impl ExclusionWindow {
    /// Read `HH:MM-HH:MM TIMEZONE`, refusing anything else by name: a
    /// time that is not a wall minute, an empty window (its end its
    /// start, which says neither nothing nor the whole day), and a
    /// timezone that is not an IANA name.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let refused = || {
            format!(
                "--exclude-window must be 'HH:MM-HH:MM TIMEZONE' with wall \
                 minutes and an IANA timezone, such as '07:00-09:00 \
                 America/New_York', not {raw:?}"
            )
        };
        let mut parts = raw.split_whitespace();
        let (Some(span), Some(timezone), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(refused());
        };
        let (start, end) = span.split_once('-').ok_or_else(refused)?;
        let minute = |text: &str| -> Result<u32, String> {
            let (hour, minute) = text.split_once(':').ok_or_else(refused)?;
            if hour.len() != 2
                || minute.len() != 2
                || !hour
                    .bytes()
                    .chain(minute.bytes())
                    .all(|b| b.is_ascii_digit())
            {
                return Err(refused());
            }
            let hour: u32 = hour.parse().map_err(|_| refused())?;
            let minute: u32 = minute.parse().map_err(|_| refused())?;
            if hour > 23 || minute > 59 {
                return Err(refused());
            }
            Ok(hour * 60 + minute)
        };
        let start_minute = minute(start)?;
        let end_minute = minute(end)?;
        if start_minute == end_minute {
            return Err(format!(
                "--exclude-window {raw:?} is empty: its end is its start, \
                 which names neither no window nor the whole day; omit it \
                 for no window"
            ));
        }
        let zone = timezone.parse::<chrono_tz::Tz>().map_err(|_| {
            format!(
                "--exclude-window timezone {timezone:?} is not an IANA \
                 timezone name such as America/New_York"
            )
        })?;
        Ok(Self {
            start_minute,
            end_minute,
            timezone: timezone.to_owned(),
            zone,
        })
    }

    fn label(minute: u32) -> String {
        format!("{:02}:{:02}", minute / 60, minute % 60)
    }

    /// The window as one argument, with single spaces however it was
    /// spelled, so an installed entry reruns identical.
    #[must_use]
    pub fn canonical(&self) -> String {
        format!(
            "{}-{} {}",
            Self::label(self.start_minute),
            Self::label(self.end_minute),
            self.timezone
        )
    }

    /// Judge `now` in the window's zone. A clock this cannot read
    /// refuses rather than letting a run through unjudged. Wall time
    /// decides, so a repeated fall-back hour is inside at both of its
    /// readings and a spring-forward gap holds no reading at all.
    pub(crate) fn check(&self, now: SystemTime) -> Result<ExclusionCheck, String> {
        use chrono::Timelike as _;
        let unreadable = || {
            format!(
                "the clock cannot be read against --exclude-window {:?}; \
                 refusing to turn over unjudged",
                self.canonical()
            )
        };
        let since = now.duration_since(UNIX_EPOCH).map_err(|_| unreadable())?;
        let unix = i64::try_from(since.as_secs()).map_err(|_| unreadable())?;
        let moment = chrono::DateTime::from_timestamp(unix, since.subsec_nanos())
            .ok_or_else(unreadable)?
            .with_timezone(&self.zone);
        let second = moment.hour() * 3600 + moment.minute() * 60 + moment.second();
        let (start, end) = (self.start_minute * 60, self.end_minute * 60);
        let inside = if start < end {
            (start..end).contains(&second)
        } else {
            second >= start || second < end
        };
        let observed_at = moment.format("%Y-%m-%dT%H:%M:%S%:z").to_string();
        let detail = inside.then(|| {
            format!(
                "exclusion-window: {observed_at} ({}) is inside {}; \
                 turnover is deferred, no new snapshot build or unit \
                 refresh starts inside the window, and the next scheduled \
                 run or a run after the window retries",
                self.timezone,
                self.canonical()
            )
        });
        Ok(ExclusionCheck {
            observed_at,
            detail,
        })
    }

    fn json(&self, check: &ExclusionCheck) -> Value {
        json!({
            "window": self.canonical(),
            "start": Self::label(self.start_minute),
            "end": Self::label(self.end_minute),
            "timezone": self.timezone,
            "observed_at": check.observed_at,
            "deferred": check.detail.is_some(),
            "detail": check.detail,
        })
    }
}

/// The configured window read against the host's clock now, when one is
/// configured. The host is the clock injection: the real one is the
/// system time, a fake one is deterministic.
fn exclusion_check(
    host: &dyn Host,
    options: &TurnoverOptions,
) -> Result<Option<ExclusionCheck>, String> {
    options
        .exclude_window
        .as_ref()
        .map(|window| window.check(host.now()))
        .transpose()
}

fn is_deferred(check: &Option<ExclusionCheck>) -> bool {
    check.as_ref().is_some_and(|check| check.detail.is_some())
}

/// What a turnover run was asked to do.
pub struct TurnoverOptions {
    /// Where snapshots and refresh records live.
    pub root: PathBuf,
    /// Where drop-ins for unit-file services go.
    pub drop_in_dir: PathBuf,
    /// The Git checkout main is resolved and built from.
    pub checkout: PathBuf,
    /// The revision to turn over to (default HEAD in the CLI).
    pub revision: String,
    /// The cargo executable for the snapshot build.
    pub cargo: PathBuf,
    /// Parent of the snapshot build's temporary directories.
    pub work_dir: PathBuf,
    /// Keep the build's temporary directory.
    pub keep_work: bool,
    /// Read-only: print decisions, build and move nothing.
    pub report_only: bool,
    /// Print the actions in order; change nothing.
    pub dry_run: bool,
    /// Also print the JSON document fields the text report carries.
    pub health_timeout: Duration,
    /// Explicit per-unit health timeouts; see `RefreshOptions`.
    pub health_timeouts: std::collections::BTreeMap<String, Duration>,
    /// Headless turn wait, as in refresh.
    pub headless_wait: Duration,
    /// Notify command (flag form; a registry's own setting wins per registry).
    pub notify: Option<Vec<String>>,
    /// The global agentctl binary to move last; `None` skips it.
    pub global_binary: Option<PathBuf>,
    /// Signal flag passed through to each refresh.
    pub interrupted: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Run a daemon-reload where a unit-file move needs one (#2441). Off by default: an
    /// unattended host-wide turnover skips such a unit by name (fail closed) and moves the
    /// rest; an operator turns it on for a migration window.
    pub allow_reload: bool,
    /// Move only the global binary; discover no units (#2997).
    pub global_only: bool,
    /// Explicit consent to adopt a global binary reporting no commit.
    pub adopt_unknown_global: bool,
    /// A wall-clock window no run may start in, and no new build or
    /// refresh may start in either (#3075); `None` is every run before
    /// it, unchanged.
    pub exclude_window: Option<ExclusionWindow>,
}

/// The designed notify identity for timer-driven turnover runs (#1220):
/// a valid agent name the sender header can name and be answered by, set
/// as `AGENTCTL_AGENT` by the scheduled entry and by the notify wrapper.
pub const TIMER_NOTIFY_AGENT: &str = "turnover-timer";

/// How a scheduled (timer) service treats a turnover exit code (#1220).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduledOutcome {
    /// The run completed: 0 (all current or refreshed) or 74 (report:
    /// some behind or report-only, nothing failed; or a configured
    /// exclusion window deferred it, #3075, which is work left for the
    /// next run rather than a failure a watch should alert on).
    Success,
    /// The run failed and the coordinator is alerted: 1 (a refresh failed
    /// and rolled back), 4 (a rollback failed), 75 (nothing could move,
    /// or a report had errors or unknowns that fail it), and any other
    /// code. An inactive unknown long-running unit is not one (#3074).
    Failure,
}

/// Map every turnover exit code to its scheduled-service outcome.
#[must_use]
pub fn scheduled_outcome(exit_code: i32) -> ScheduledOutcome {
    match exit_code {
        0 | 74 => ScheduledOutcome::Success,
        _ => ScheduledOutcome::Failure,
    }
}

/// One registry's tab-gardening row in a turnover report (#2878):
/// turnover refreshes a running keeper as today and never installs
/// one silently, so a registry with no runner reports `behind` with
/// the enable fix, and a pinned registry reports `held`.
struct GardeningRow {
    registry: PathBuf,
    state: &'static str,
    via: &'static str,
    unit: Option<String>,
    detail: String,
    /// What a notify may carry (#3010): an unknown row's config or
    /// command error stays in the local report.
    notify_detail: String,
    fix: Option<&'static str>,
}

/// Judge each discovered registry's gardening runner by its exact
/// unit names (the keeper and the per-registry timer), the duty
/// config, and the opt-out pin. Runner activity is the turnover
/// question; health freshness is `tabs check`'s.
fn gardening_rows(host: &dyn Host, registries: &[PathBuf]) -> Vec<GardeningRow> {
    registries
        .iter()
        .map(|registry| {
            let row = |state, via, unit, detail: String, fix| GardeningRow {
                registry: registry.clone(),
                state,
                via,
                unit,
                notify_detail: detail.clone(),
                detail,
                fix,
            };
            if let Some(reason) = crate::tab_gardening::pin_reason(registry) {
                return row("held", "none", None, format!("pinned off: {reason}"), None);
            }
            let duty_on = match crate::restore::RestoreConfig::load_for_watch(registry) {
                Ok(config) => config.duties.tab_hygiene,
                Err(error) => {
                    let mut row = row(
                        "unknown",
                        "none",
                        None,
                        format!("the tab_hygiene duty cannot be read: {error}"),
                        None,
                    );
                    row.notify_detail =
                        "the tab_hygiene duty cannot be read (details in the local report)"
                            .to_owned();
                    return row;
                }
            };
            let timer_name = crate::tab_gardening::timer_unit(registry);
            let states = match host.show(&[
                crate::tab_gardening::KEEPER_UNIT.to_owned(),
                timer_name.clone(),
            ]) {
                Ok(states) => states,
                Err(error) => {
                    let mut row = row(
                        "unknown",
                        "none",
                        None,
                        format!("the runner units cannot be read: {error}"),
                        None,
                    );
                    row.notify_detail =
                        "the runner units cannot be read (details in the local report)".to_owned();
                    return row;
                }
            };
            let keeper = states
                .iter()
                .find(|state| state.id == crate::tab_gardening::KEEPER_UNIT);
            let timer = states.iter().find(|state| state.id == timer_name);
            let keeper_ours = keeper.is_some_and(|state| {
                state.active_state == "active"
                    && crate::tab_gardening::exec_registry(&state.exec_start)
                        .is_some_and(|served| crate::tab_gardening::same_path(&served, registry))
            });
            let timer_active = timer.is_some_and(|state| state.active_state == "active");
            if keeper_ours && duty_on {
                row(
                    "current",
                    "watch",
                    Some(crate::tab_gardening::KEEPER_UNIT.to_owned()),
                    "the keeper gardens this registry".to_owned(),
                    None,
                )
            } else if timer_active && duty_on {
                row(
                    "current",
                    "timer",
                    Some(timer_name),
                    "the tab-hygiene timer gardens this registry".to_owned(),
                    None,
                )
            } else if !duty_on {
                row(
                    "behind",
                    "none",
                    None,
                    "the tab_hygiene duty is off".to_owned(),
                    Some("agentctl tabs enable"),
                )
            } else if keeper.is_some_and(|state| state.active_state == "active") {
                row(
                    "behind",
                    "none",
                    None,
                    format!(
                        "{} serves another registry and no timer is active",
                        crate::tab_gardening::KEEPER_UNIT
                    ),
                    Some("agentctl tabs enable"),
                )
            } else {
                row(
                    "behind",
                    "none",
                    None,
                    "no keeper or timer is active".to_owned(),
                    Some("agentctl tabs enable"),
                )
            }
        })
        .collect()
}

/// The file-based notify message for one TURNOVER_* environment (#1220):
/// phase, registry, unit, both commits and the verdict, one per line.
#[must_use]
pub fn notify_message(get: impl Fn(&str) -> Option<String>) -> String {
    let value = |name: &str| get(name).unwrap_or_default();
    format!(
        "turnover {phase}: registry {registry}, unit {unit}, {old} -> {new}, verdict {verdict}\n",
        phase = value("TURNOVER_PHASE"),
        registry = value("TURNOVER_REGISTRY"),
        unit = value("TURNOVER_UNIT"),
        old = value("TURNOVER_OLD_SHA"),
        new = value("TURNOVER_NEW_SHA"),
        verdict = value("TURNOVER_VERDICT"),
    )
}

/// One coordinator name from one registry file, or `None` when
/// the file or the key isn't there. Damage refuses by name
/// (#3437 review): a pipe or invalid JSON at `restore.json`
/// mustn't hang the notify, and it mustn't quietly fall through
/// to another recipient either.
fn coordinator_name(path: &Path, key: &str) -> Result<Option<String>, String> {
    let Some(text) = crate::restore::read_config_text(path).map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| format!("invalid {}: {error}", path.display()))?;
    Ok(document[key].as_str().map(str::to_owned))
}

/// Who a registry's turnover reports go to (#1220): an explicit recipient
/// wins without reading anything, else that registry's designated
/// coordinator — its restore.json `coordinator`, else the name in its
/// coordinator.json — else `coordinator`. Each registry's phases route
/// to its own coordinator, so no team needs a file written into its
/// registry. A registry file this run couldn't judge refuses by name
/// rather than routing the report somewhere else (#3437 review).
pub fn notify_recipient(registry: Option<&Path>, explicit: Option<&str>) -> Result<String, String> {
    if let Some(to) = explicit.filter(|to| !to.is_empty()) {
        return Ok(to.to_owned());
    }
    let Some(registry) = registry else {
        return Ok("coordinator".to_owned());
    };
    if let Some(name) = coordinator_name(&registry.join("restore.json"), "coordinator")? {
        return Ok(name);
    }
    Ok(
        coordinator_name(&registry.join("coordinator.json"), "name")?
            .unwrap_or_else(|| "coordinator".to_owned()),
    )
}

/// Why a notify environment must not be sent (#1292): a wrapper run
/// outside turnover (a hand invocation, a bare shell) has no phase or
/// no registry, and sending it would deliver a blank report to a
/// coordinator. `None` when the environment is a real turnover phase.
#[must_use]
pub fn notify_env_problem(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    for name in ["TURNOVER_PHASE", "TURNOVER_REGISTRY"] {
        if get(name).is_none_or(|value| value.trim().is_empty()) {
            return Some(format!(
                "{name} is empty or unset; turnover-notify only sends a real turnover phase and refuses to send a blank report"
            ));
        }
    }
    None
}

/// Run as the timer's `--notify` command (`services turnover-notify`):
/// format the TURNOVER_* environment into a file and send it under the
/// timer notify identity to the coordinator of the registry
/// TURNOVER_REGISTRY names (see [`notify_recipient`]), resolved in that
/// registry. Returns the send's exit code.
pub fn run_turnover_notify(to: Option<&str>, agent: &str) -> Result<i32, String> {
    if let Some(problem) = notify_env_problem(|name| std::env::var(name).ok()) {
        return Err(problem);
    }
    let message = notify_message(|name| std::env::var(name).ok());
    let registry = std::env::var("TURNOVER_REGISTRY")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let recipient = notify_recipient(registry.as_deref(), to)?;
    let file = std::env::temp_dir().join(format!(
        "agentctl-turnover-notify-{}.txt",
        std::process::id()
    ));
    write_private(&file, message.as_bytes(), 0o600)?;
    let agentctl = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = std::process::Command::new(&agentctl);
    command.env("AGENTCTL_AGENT", agent);
    if let Some(registry) = &registry {
        command.arg("--registry").arg(registry);
    }
    let status = command
        .arg("send")
        .arg(&recipient)
        .arg("--file")
        .arg(&file)
        .status()
        .map_err(|error| format!("cannot run {} send: {error}", agentctl.display()));
    let _ = fs::remove_file(&file);
    match status {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(error) => Err(error),
    }
}

/// One unit's turnover decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decision {
    Refresh,
    Unchanged,
    Pinned,
    Ahead,
    Unknown,
    ReportOnly,
}

impl Decision {
    fn label(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::Unchanged => "unchanged",
            Self::Pinned => "pinned",
            Self::Ahead => "ahead",
            Self::Unknown => "unknown",
            Self::ReportOnly => "report-only",
        }
    }
}

/// One report row, agentctl service or other daemon.
struct Row {
    kind_label: String,
    registry: Option<PathBuf>,
    unit: String,
    binary: PathBuf,
    running: Option<String>,
    changed_paths: Vec<String>,
    decision: Decision,
    detail: String,
    /// Pin files looked for this row, in lookup order (#1493).
    pin_checked: Vec<PathBuf>,
    /// The pin file found, when one was.
    pin_path: Option<PathBuf>,
    /// systemd's `ActiveState` at discovery (#3074); `None` for the
    /// global binary, which is not a unit.
    active_state: Option<String>,
    service: Option<Service>,
}

/// #3074: an unknown long-running unit systemd calls `inactive` is
/// skipped and named without failing the run. Nothing running depends
/// on it, and a known one in that state already skips without failing,
/// so unknown units left on a host must not make every daily turnover
/// exit 75 and alert. Only that proved state is quiet: active,
/// reloading, activating, deactivating, failed and an unread state all
/// still fail, as does a restore oneshot, which is inactive between
/// boots and would have been updated for the next one had its binary
/// been known. An unreadable unit is not a row at all -- its kind is
/// unproved -- and the global binary has no unit state, so both still
/// fail where they are judged.
fn quiet_inactive_unknown(row: &Row) -> bool {
    row.decision == Decision::Unknown
        && row.active_state.as_deref() == Some("inactive")
        && row
            .service
            .as_ref()
            .is_some_and(|service| service.kind != Kind::Restore)
}

fn sha8(commit: Option<&str>) -> String {
    commit
        .map(|commit| commit.get(..8).unwrap_or(commit).to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Paths whose change can change what a service runs, per kind.
fn affecting_paths(kind: Kind) -> Vec<&'static str> {
    let mut paths = vec![
        "rs/agentctl",
        "rs/agent-queue",
        "rs/agent-harness",
        "rs/term-backend",
        "rs/Cargo.toml",
        "rs/Cargo.lock",
    ];
    if kind == Kind::Bridge {
        paths.extend([
            "rs/chat-subscription",
            "rs/chat-subscription-plugin",
            "rs/chat-subscription-slack",
        ]);
    }
    paths
}

/// Paths affecting a non-agentctl binary of this codebase, by name.
fn other_affecting_paths(binary: &str) -> Vec<String> {
    vec![
        format!("rs/{binary}"),
        "rs/Cargo.toml".to_owned(),
        "rs/Cargo.lock".to_owned(),
    ]
}

fn git(checkout: &Path, args: &[String]) -> Result<(i32, String), String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match snapshot::git_in(checkout, &refs) {
        Ok(output) => Ok((0, output)),
        Err(_) => Ok((1, String::new())),
    }
}

/// The changed paths in `paths` between two commits, and whether the
/// running commit is ahead of the candidate. `None` when either commit
/// cannot be compared in this checkout.
fn change_test(
    checkout: &Path,
    running: &str,
    candidate: &str,
    paths: &[String],
) -> Option<(Vec<String>, bool)> {
    if running == candidate {
        return Some((Vec::new(), false));
    }
    let mut args = vec![
        "diff".to_owned(),
        "--name-only".to_owned(),
        format!("{running}..{candidate}"),
        "--".to_owned(),
    ];
    args.extend(paths.iter().cloned());
    let (code, output) = git(checkout, &args).ok()?;
    if code != 0 {
        return None;
    }
    let changed: Vec<String> = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let ahead = git(
        checkout,
        &[
            "merge-base".to_owned(),
            "--is-ancestor".to_owned(),
            candidate.to_owned(),
            running.to_owned(),
        ],
    )
    .is_ok_and(|(code, _)| code == 0);
    Some((changed, ahead))
}

/// A registry's pins: whole-registry reason, and per-unit reasons by unit name.
struct Pins {
    registry: Option<String>,
    units: BTreeMap<String, String>,
    /// The whole-registry pin file looked for (#1493).
    registry_path: PathBuf,
    /// The per-unit pin file looked for, by unit name.
    unit_paths: BTreeMap<String, PathBuf>,
    /// The team-pin marker's reason (#3109), when this registry
    /// deploys from its committed submodule pin. It is a turnover
    /// boundary only: unlike `turnover.pin` it holds no watch repair.
    team: Option<String>,
    /// The marker looked for.
    team_path: PathBuf,
}

fn pin_reason(host: &dyn Host, path: &Path) -> Result<Option<String>, String> {
    // Refuse, as verify does and as an empty pin always did here
    // (#3437 review): a pipe can't hang turnover, and a dangling
    // link isn't an absent pin, since calling it absent would
    // restart a unit somebody pinned.
    let Some(bytes) = host.read_file_checked(path)? else {
        // A dangling `turnover-pins/` collection answers not
        // found at the leaf too, so absence takes prune's walk.
        return super::prune::absent_pin(path);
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

/// #2120: the pin reason for one unit, read fresh at call time rather
/// than from the planning snapshot.
fn fresh_pin_reason(
    host: &dyn Host,
    registry: &Path,
    unit: &str,
) -> Result<Option<String>, String> {
    let pins = read_pins(host, registry, &[unit])?;
    Ok(pins.reason_for(unit).map(str::to_owned))
}

/// What the teams a cross-team restore unit restores say about
/// moving it (#3109). The standard unit names no registry, so the
/// registry discovery groups it under is only a default; a marker
/// or pin in any listed registry holds the unit, and a teams file
/// that cannot be proved leaves it unknown rather than movable.
struct CrossTeam {
    checked: Vec<PathBuf>,
    found: Option<PathBuf>,
    reason: Option<String>,
    unproved: Option<String>,
}

fn cross_team(host: &dyn Host, service: &Service) -> Result<Option<CrossTeam>, String> {
    let Some(unit) = &service.restore_teams else {
        return Ok(None);
    };
    let registries = match unit.registries(host) {
        Ok(registries) => registries,
        Err(error) => {
            return Ok(Some(CrossTeam {
                checked: Vec::new(),
                found: None,
                reason: None,
                unproved: Some(format!(
                    "it restores every team its command names, but those teams cannot be proved: {error}"
                )),
            }))
        }
    };
    let mut checked = Vec::new();
    for registry in &registries {
        let registry = discover::registry_identity(registry);
        let pins = read_pins(host, &registry, &[&service.unit])?;
        let (paths, found) = pins.lookup(&service.unit);
        checked.extend(paths);
        if let Some(reason) = pins.reason_for(&service.unit) {
            return Ok(Some(CrossTeam {
                checked,
                found,
                reason: Some(format!(
                    "{reason} ({} restores {}, so turnover leaves the boot unit alone too)",
                    service.unit,
                    registry.display()
                )),
                unproved: None,
            }));
        }
    }
    Ok(Some(CrossTeam {
        checked,
        found: None,
        reason: None,
        unproved: None,
    }))
}

/// The fresh pin reason for one service: its own registry first,
/// then every team a cross-team restore lists, read now.
fn fresh_service_pin_reason(
    host: &dyn Host,
    registry: &Path,
    service: &Service,
) -> Result<Option<String>, String> {
    if let Some(reason) = fresh_pin_reason(host, registry, &service.unit)? {
        return Ok(Some(reason));
    }
    Ok(cross_team(host, service)?.and_then(|cross| cross.reason))
}

fn read_pins(host: &dyn Host, registry: &Path, units: &[&str]) -> Result<Pins, String> {
    let mut pins = Pins {
        registry: pin_reason(host, &registry.join("turnover.pin"))?,
        units: BTreeMap::new(),
        registry_path: registry.join("turnover.pin"),
        unit_paths: BTreeMap::new(),
        team: super::pinned::marker_reason(registry)?,
        team_path: super::pinned::marker_path(registry),
    };
    for unit in units {
        let path = registry.join("turnover-pins").join(format!("{unit}.pin"));
        pins.unit_paths.insert((*unit).to_owned(), path.clone());
        if let Some(reason) = pin_reason(host, &path)? {
            pins.units.insert((*unit).to_owned(), reason);
        }
    }
    Ok(pins)
}

/// #1220: a pin directory that stays in the registry is private, and one
/// whose last pin file was removed is removed, so a staged run leaves no
/// empty pin directory behind for the agent scan to misread.
fn tidy_pin_dir(registry: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = registry.join("turnover-pins");
    let empty = fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty {
        let _ = fs::remove_dir(&dir);
    } else if dir.is_dir() {
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
}

impl Pins {
    fn reason_for(&self, unit: &str) -> Option<&str> {
        self.units
            .get(unit)
            .map(String::as_str)
            .or(self.registry.as_deref())
            .or(self.team.as_deref())
    }

    /// The files looked for `unit`, and the one found, if any (#1493).
    fn lookup(&self, unit: &str) -> (Vec<PathBuf>, Option<PathBuf>) {
        let unit_path = self.unit_paths.get(unit).cloned();
        let checked: Vec<PathBuf> = unit_path
            .iter()
            .cloned()
            .chain([self.registry_path.clone(), self.team_path.clone()])
            .collect();
        let found = if self.units.contains_key(unit) {
            unit_path
        } else if self.registry.is_some() {
            Some(self.registry_path.clone())
        } else if self.team.is_some() {
            Some(self.team_path.clone())
        } else {
            None
        };
        (checked, found)
    }
}

/// Units running other binaries of this codebase: discovered from their
/// `ExecStart=` first word, reported with a remedy, never refreshed (the
/// snapshot carries no binary for them).
fn other_units(host: &dyn Host) -> Vec<(String, PathBuf, String)> {
    let Ok(units) = host.service_units() else {
        return Vec::new();
    };
    let Ok(states) = host.show(&units) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for state in states {
        // The ExecStart property names the program after `path=`.
        let Some(program) = state
            .exec_start
            .split_whitespace()
            .find_map(|word| word.strip_prefix("path="))
        else {
            continue;
        };
        let name = program.rsplit('/').next().unwrap_or(program);
        if OTHER_BINARIES.contains(&name) {
            found.push((state.id, PathBuf::from(program), state.active_state));
        }
    }
    found
}

/// The notify command for one registry: its own `turnover-notify` file
/// (first non-empty, non-comment line) wins over the run's `--notify`.
fn notify_command(
    host: &dyn Host,
    registry: &Path,
    flag: Option<&[String]>,
) -> Option<Vec<String>> {
    if let Some(bytes) = host.read_file(&registry.join("turnover-notify")) {
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Ok(words) = super::unit::shell_words(line) {
                let argv: Vec<String> = words
                    .into_iter()
                    .take_while(|word| !word.operator)
                    .map(|word| word.text)
                    .collect();
                if !argv.is_empty() {
                    return Some(argv);
                }
            }
            return None;
        }
        return None;
    }
    flag.map(<[String]>::to_vec)
}

/// One named cause of a failing turnover (#3010). A cause with no
/// registry of its own, such as the global binary, is reported to each
/// discovered registry.
struct RunFailure {
    registry: Option<PathBuf>,
    unit: String,
    running: Option<String>,
    detail: String,
}

/// A reason on one line, for a notify environment.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The most bytes a notify verdict may carry (#3010). A large pin or
/// many causes must not make the notify command fail with `E2BIG`,
/// and the local report keeps the whole text.
pub(crate) const NOTIFY_VERDICT_MAX_BYTES: usize = 8192;
/// The most bytes a notify unit field may carry (#3010), for the same
/// reason: many causes name many units.
pub(crate) const NOTIFY_UNIT_MAX_BYTES: usize = 2048;
const NOTIFY_TRUNCATED: &str = " ... [truncated; see the local report]";

/// `text` in at most `max` bytes, with a truncation marker when it
/// did not fit. The cut is on a character boundary.
fn bounded_notify(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max - NOTIFY_TRUNCATED.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{NOTIFY_TRUNCATED}", text[..end].trim_end())
}

/// One refresh entry's verdict with its reason or error (#3010), so a
/// notify reader sees why a unit was skipped or failed, not only that
/// it was. A notify summary wins over the entry's local text, which
/// may carry raw unit values.
fn refresh_entry_verdict(entry: &Value, notify: Option<&super::refresh::NotifyDetails>) -> String {
    let action = entry["action"].as_str().unwrap_or("?");
    let detail = notify
        .and_then(|notify| notify.detail.as_deref())
        .or_else(|| entry["error"].as_str())
        .or_else(|| entry["reason"].as_str())
        .map(one_line)
        .filter(|detail| !detail.is_empty());
    let rollback = notify
        .and_then(|notify| notify.rollback.as_deref())
        .or_else(|| entry["rollback_error"].as_str())
        .map(one_line)
        .filter(|detail| !detail.is_empty());
    match (detail, rollback) {
        (Some(detail), Some(rollback)) => {
            format!("{action}: {detail}; rollback failed: {rollback}")
        }
        (Some(detail), None) => format!("{action}: {detail}"),
        (None, Some(rollback)) => format!("{action}: rollback failed: {rollback}"),
        (None, None) => action.to_owned(),
    }
}

/// The named cause in one refresh entry, when it is one (#3010). Skips
/// never are: a needs-daemon-reload or inactive unit does not change
/// the exit status. A unit left after another failure is not a cause
/// either; the interrupted unit is.
fn refresh_failure(
    registry: &Path,
    entry: &Value,
    notify: Option<&super::refresh::NotifyDetails>,
) -> Option<RunFailure> {
    let cause = match entry["action"].as_str() {
        Some("refused" | "failed-unchanged" | "rolled-back" | "rollback-failed") => true,
        Some("not-attempted") => entry["reason"].as_str() == Some(super::refresh::INTERRUPTED),
        _ => false,
    };
    cause.then(|| RunFailure {
        registry: Some(registry.to_path_buf()),
        unit: entry["unit"]
            .as_str()
            .filter(|unit| !unit.is_empty())
            .unwrap_or("(unnamed refresh unit)")
            .to_owned(),
        running: entry["old"]["commit"].as_str().map(str::to_owned),
        detail: refresh_entry_verdict(entry, notify),
    })
}

#[allow(clippy::too_many_arguments)]
fn notify(
    host: &dyn Host,
    command: Option<&[String]>,
    phase: &str,
    registry: &Path,
    unit: &str,
    old_sha: Option<&str>,
    new_sha: &str,
    verdict: &str,
    notes: &mut Vec<String>,
) {
    let Some(command) = command.filter(|command| !command.is_empty()) else {
        return;
    };
    let environment = vec![
        ("TURNOVER_PHASE".to_owned(), phase.to_owned()),
        (
            "TURNOVER_REGISTRY".to_owned(),
            registry.display().to_string(),
        ),
        (
            "TURNOVER_UNIT".to_owned(),
            bounded_notify(unit, NOTIFY_UNIT_MAX_BYTES),
        ),
        (
            "TURNOVER_OLD_SHA".to_owned(),
            old_sha.unwrap_or("").to_owned(),
        ),
        ("TURNOVER_NEW_SHA".to_owned(), new_sha.to_owned()),
        (
            "TURNOVER_VERDICT".to_owned(),
            bounded_notify(verdict, NOTIFY_VERDICT_MAX_BYTES),
        ),
    ];
    match host.run(Path::new(&command[0]), &command[1..], &environment) {
        Ok((0, _)) => {}
        Ok((code, _)) => notes.push(format!(
            "notify for {} unit {unit} exited {code}",
            registry.display()
        )),
        Err(error) => notes.push(format!(
            "notify for {} unit {unit} could not run: {error}",
            registry.display()
        )),
    }
}

/// #1220 interim for inline replies across a bridge restart: before a
/// bridge is restarted, warn the agent behind it to use file-based
/// replies (`agentctl chat reply --file`) during the window, since an
/// inline reply marker emitted while the bridge is down may not be
/// captured. The new bridge's startup recovery still captures any marker
/// left in its target's output or transcript. A warning that cannot be
/// sent is named in the report, never dropped silently.
pub(crate) fn warn_agent_behind_bridge(
    host: &dyn Host,
    service: &Service,
    candidate: &str,
    notes: &mut Vec<String>,
) {
    let Some(state) = service.bridge_state.as_deref() else {
        notes.push(format!(
            "bridge {}: no bridge state; could not warn its agent to use file-based replies during the restart",
            service.unit
        ));
        return;
    };
    let agent = host
        .read_file(&state.join("bridge.json"))
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|document| {
            document["config"]["agent_name"]
                .as_str()
                .or_else(|| document["agent_name"].as_str())
                .map(str::to_owned)
        });
    let Some(agent) = agent else {
        notes.push(format!(
            "bridge {}: {} names no agent; could not warn it to use file-based replies during the restart",
            service.unit,
            state.join("bridge.json").display()
        ));
        return;
    };
    let text = format!(
        "turnover: your chat bridge {} is about to restart for a services turnover. Until it is back, send replies with `agentctl chat reply --file FILE`, not as inline reply markers: a marker emitted while the bridge is down may not be captured.",
        service.unit
    );
    let args = vec![
        "--registry".to_owned(),
        service.registry.display().to_string(),
        "send".to_owned(),
        agent.clone(),
        text,
    ];
    let environment = vec![
        ("AGENTCTL_AGENT".to_owned(), TIMER_NOTIFY_AGENT.to_owned()),
        (
            "TURNOVER_PHASE".to_owned(),
            "bridge-restart-warning".to_owned(),
        ),
        ("TURNOVER_UNIT".to_owned(), service.unit.clone()),
        ("TURNOVER_NEW_SHA".to_owned(), candidate.to_owned()),
    ];
    match host.run(&service.binary, &args, &environment) {
        Ok((0, _)) => notes.push(format!(
            "bridge {}: warned {agent} to use file-based replies during the restart",
            service.unit
        )),
        Ok((code, _)) => notes.push(format!(
            "bridge {}: warning {agent} to use file-based replies during the restart exited {code}; inline replies in the window may not be captured",
            service.unit
        )),
        Err(error) => notes.push(format!(
            "bridge {}: could not warn {agent} to use file-based replies during the restart: {error}; inline replies in the window may not be captured",
            service.unit
        )),
    }
}

/// Move the global binary onto the snapshot, keeping a backup the rollback
/// restores when the new binary does not report the candidate commit.
pub(crate) fn move_global_binary(
    host: &dyn Host,
    options: &TurnoverOptions,
    snapshot: &Snapshot,
    candidate: &str,
) -> Result<String, String> {
    let Some(global) = options.global_binary.as_deref() else {
        return Ok("skipped (no global binary configured)".to_owned());
    };
    let source = snapshot.agentctl();
    if super::refresh::same_file(global, &source) {
        return Ok("already the snapshot binary".to_owned());
    }
    let backups = options.root.join("global-backups");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&backups)
        .map_err(|error| format!("{}: {error}", backups.display()))?;
    let old_commit = host.binary_commit(global);
    let backup = backups.join(format!(
        "agentctl-{}",
        old_commit
            .as_deref()
            .map_or("unknown", |commit| &commit[..8])
    ));
    let link_target = fs::read_link(global).ok();
    if link_target.is_none() {
        let bytes = snapshot::read_required(global)?;
        write_private(&backup, &bytes, 0o755)?;
    }
    let moved = (|| -> Result<(), String> {
        if link_target.is_some() {
            let temporary = global.with_extension(format!("turnover.{}.tmp", std::process::id()));
            let _ = fs::remove_file(&temporary);
            std::os::unix::fs::symlink(&source, &temporary)
                .map_err(|error| format!("{}: {error}", temporary.display()))?;
            fs::rename(&temporary, global)
                .map_err(|error| format!("{}: {error}", global.display()))?;
        } else {
            let bytes = snapshot::read_required(&source)?;
            write_private(global, &bytes, 0o755)?;
        }
        match host.binary_commit(global).as_deref() {
            Some(commit) if commit == candidate => Ok(()),
            other => Err(format!(
                "the moved global binary reports {} instead of {candidate}",
                other.unwrap_or("no commit")
            )),
        }
    })();
    if let Err(error) = moved {
        let restored = match &link_target {
            Some(target) => {
                let temporary =
                    global.with_extension(format!("turnover.{}.tmp", std::process::id()));
                let _ = fs::remove_file(&temporary);
                std::os::unix::fs::symlink(target, &temporary)
                    .and_then(|()| fs::rename(&temporary, global))
                    .map_err(|restore| format!("{}: {restore}", global.display()))
            }
            None => snapshot::read_required(&backup)
                .and_then(|bytes| write_private(global, &bytes, 0o755)),
        };
        return Err(match restored {
            Ok(()) => format!("global binary move failed and was rolled back: {error}"),
            Err(restore) => {
                format!("global binary move failed ({error}) and its rollback failed: {restore}")
            }
        });
    }
    // #1220: name a rollback that exists — the backup file when one was
    // written, the previous symlink target when the binary is a symlink.
    Ok(match &link_target {
        Some(target) => format!(
            "moved {} -> {} (rollback: repoint the symlink to {})",
            sha8(old_commit.as_deref()),
            sha8(Some(candidate)),
            target.display()
        ),
        None => format!(
            "moved {} -> {} (backup {})",
            sha8(old_commit.as_deref()),
            sha8(Some(candidate)),
            backup.display()
        ),
    })
}

fn write_private(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("{}: {error}", path.display())
    })
}

/// The turnover report: (JSON document, text, exit code). Exit codes:
/// report mode 0 all current, 74 some behind, 75 errors or unknowns
/// that fail it; turnover 0 done, 1 a refresh failed and rolled back,
/// 4 a rollback failed (the refresh codes), 75 when nothing could move
/// (build or pin or discovery failure) or when such an unknown unit was
/// skipped (#1493: skipped and named, never touched, while the rest
/// refresh as usual). An unknown long-running unit systemd calls
/// inactive is skipped and named in every mode without changing the
/// exit code or joining an alert (#3074, see
/// [`quiet_inactive_unknown`]). A configured exclusion window
/// (#3075) defers a run that starts inside it before any discovery,
/// in every mode, and defers the rest of an applying run when it opens
/// mid-run; that is 74, a scheduled success, unless a harder failure
/// above already decided the code.
#[derive(Debug)]
pub struct TurnoverReport {
    /// The JSON report (schema agentctl-services-turnover/v1).
    pub document: Value,
    /// One line per unit, then the summary.
    pub text: String,
    /// Process exit code, as documented above.
    pub exit_code: i32,
}

fn decide(
    options: &TurnoverOptions,
    candidate: &str,
    kind_paths: &[String],
    running: Option<&str>,
) -> (Decision, Vec<String>, String) {
    let Some(running) = running else {
        return (
            Decision::Unknown,
            Vec::new(),
            "the binary reports no commit; move it under services with a snapshot build and refresh".to_owned(),
        );
    };
    if running == candidate {
        return (Decision::Unchanged, Vec::new(), String::new());
    }
    match change_test(&options.checkout, running, candidate, kind_paths) {
        Some((_, true)) => (
            Decision::Ahead,
            Vec::new(),
            "the running commit is ahead of the candidate".to_owned(),
        ),
        Some((changed, _)) if changed.is_empty() => (Decision::Unchanged, changed, String::new()),
        Some((changed, _)) => (Decision::Refresh, changed, String::new()),
        None => (
            Decision::Unknown,
            Vec::new(),
            format!(
                "commits {running} and {candidate} cannot be compared in {}",
                options.checkout.display()
            ),
        ),
    }
}

/// Global-only turnover (#2997): no discovery, units, notify, or gardening.
fn global_only_turnover(
    host: &dyn Host,
    options: &TurnoverOptions,
    candidate: String,
    mut exclusion: Option<ExclusionCheck>,
) -> Result<TurnoverReport, String> {
    let global = options.global_binary.as_deref().ok_or_else(|| {
        "--global-only needs a global binary; do not pass an empty --global-binary".to_owned()
    })?;
    let applying = !options.report_only && !options.dry_run;
    let _lock = applying
        .then(|| super::refresh_lock(&options.root))
        .transpose()?;
    let pin_path = options.root.join("global.pin");
    let pin = pin_reason(host, &pin_path)?;
    let running = host.binary_commit(global);
    let paths: Vec<String> = affecting_paths(Kind::Bridge)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut changed = Vec::new();
    let (mut decision, mut detail) = if let Some(reason) = &pin {
        (Decision::Pinned, format!("pinned: {reason}"))
    } else if let Some(running) = running.as_deref() {
        if running == candidate {
            (Decision::Unchanged, "current; no-op".to_owned())
        } else {
            match change_test(&options.checkout, running, &candidate, &paths) {
                Some((paths, true)) => {
                    changed = paths;
                    (
                        Decision::Ahead,
                        "the running commit is ahead of the candidate; refusing a downgrade"
                            .to_owned(),
                    )
                }
                Some((paths, false)) => {
                    changed = paths;
                    let descends = git(
                        &options.checkout,
                        &[
                            "merge-base".to_owned(),
                            "--is-ancestor".to_owned(),
                            running.to_owned(),
                            candidate.clone(),
                        ],
                    )
                    .is_ok_and(|(code, _)| code == 0);
                    if descends {
                        (Decision::Refresh, String::new())
                    } else {
                        (
                            Decision::Unknown,
                            "the running and candidate commits have diverged; refusing".to_owned(),
                        )
                    }
                }
                None => (
                    Decision::Unknown,
                    format!(
                        "commits {running} and {candidate} cannot be compared in {}",
                        options.checkout.display()
                    ),
                ),
            }
        }
    } else if !options.adopt_unknown_global {
        (
            Decision::Unknown,
            "the binary reports no commit; pass --adopt-unknown-global to adopt it explicitly"
                .to_owned(),
        )
    } else {
        let first = host
            .binary_version(global)
            .and_then(|version| version.lines().next().map(str::to_owned))
            .unwrap_or_default();
        if first.split_whitespace().next() == Some("agentctl") {
            (
                Decision::Refresh,
                "adopting an unknown agentctl binary by explicit consent".to_owned(),
            )
        } else {
            (
                Decision::Unknown,
                format!("the first --version line does not name agentctl: {first:?}"),
            )
        }
    };
    let mut notes = vec!["global-only: no units were discovered".to_owned()];
    let mut exit_code = match decision {
        Decision::Refresh if options.report_only => 74,
        Decision::Ahead | Decision::Unknown => 75,
        _ => 0,
    };
    // #3075: judged again before the build and again before the move,
    // so a window that opens while the binary is decided or the
    // snapshot builds starts neither.
    if applying && decision == Decision::Refresh {
        exclusion = exclusion_check(host, options)?;
        if is_deferred(&exclusion) {
            exit_code = 74;
            notes.push("global binary not moved: the exclusion window deferred it".to_owned());
        }
    }
    if applying && decision == Decision::Refresh && !is_deferred(&exclusion) {
        let (snapshot, _built) = snapshot::build(
            host,
            &BuildOptions {
                root: options.root.clone(),
                checkout: options.checkout.clone(),
                revision: options.revision.clone(),
                cargo: options.cargo.clone(),
                work_dir: options.work_dir.clone(),
                keep_work: options.keep_work,
            },
        )?;
        if snapshot.commit != candidate {
            return Err(format!(
                "the built snapshot is {} but turnover decided against {candidate}",
                snapshot.commit
            ));
        }
        exclusion = exclusion_check(host, options)?;
        if is_deferred(&exclusion) {
            exit_code = 74;
            notes.push("global binary not moved: the exclusion window deferred it".to_owned());
        } else if let Some(reason) = pin_reason(host, &pin_path)? {
            decision = Decision::Pinned;
            detail = format!("pinned: {reason}");
            notes.push("global binary pinned at its turn; skipped untouched".to_owned());
        } else {
            let sha256 = host
                .file_sha256(global)
                .ok_or_else(|| format!("global binary {} cannot be hashed", global.display()))?;
            let backups = options.root.join("global-backups");
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&backups)
                .map_err(|error| format!("{}: {error}", backups.display()))?;
            let identity = backups.join(format!(
                "identity-{}-{}.json",
                &candidate[..12],
                &sha256[..sha256.len().min(12)]
            ));
            let document = json!({
                "global": global,
                "symlink_target": fs::read_link(global).ok(),
                "sha256": sha256,
                "version": host.binary_version(global),
                "running_commit": running,
                "candidate_commit": candidate,
            });
            write_private(&identity, format!("{document}\n").as_bytes(), 0o600)?;
            notes.push(format!("global identity backup: {}", identity.display()));
            match move_global_binary(host, options, &snapshot, &candidate) {
                Ok(moved) => notes.push(format!("global binary: {moved}")),
                Err(error) => {
                    notes.push(format!("global binary: {error}"));
                    exit_code = 1;
                }
            }
        }
    }
    let row = Row {
        kind_label: "global".to_owned(),
        registry: None,
        unit: global.display().to_string(),
        binary: global.to_path_buf(),
        running,
        changed_paths: changed,
        decision,
        detail,
        pin_checked: vec![pin_path.clone()],
        pin_path: pin.map(|_| pin_path),
        active_state: None,
        service: None,
    };
    Ok(render(
        candidate,
        &[],
        Some(&row),
        &[],
        &[],
        &notes,
        &[],
        "",
        &[],
        options,
        exclusion.as_ref(),
        exit_code,
    ))
}

/// Run `services turnover` (or its report / dry run).
pub fn turnover(
    host: &dyn Host,
    tables: &dyn OptionTables,
    options: &TurnoverOptions,
) -> Result<TurnoverReport, String> {
    let candidate = snapshot::resolve_commit(&options.checkout, &options.revision)?;
    // #3075: the window is judged before any discovery, in every
    // mode, so a Persistent timer catching a missed run up at boot
    // inside it discovers, builds, notifies and moves nothing, and a
    // report or dry run carrying the same configured window says the
    // same rather than a plan the timer would never run. A manual
    // read-only run that wants the units anyway omits the flag. The
    // candidate is resolved first, so the named report says what was
    // deferred and a source that names no commit still fails by name.
    let mut exclusion = exclusion_check(host, options)?;
    if is_deferred(&exclusion) {
        return Ok(render(
            candidate,
            &[],
            None,
            &[],
            &[],
            &["turnover deferred: nothing was discovered, built, notified, or moved".to_owned()],
            &[],
            "",
            &[],
            options,
            exclusion.as_ref(),
            74,
        ));
    }
    if options.global_only {
        return global_only_turnover(host, options, candidate, exclusion);
    }
    if options.adopt_unknown_global {
        return Err("--adopt-unknown-global needs --global-only".to_owned());
    }
    let (services, unreadable) = discover::discover_all(host, tables)?;
    // Pins are read for every registry in play before anything is decided,
    // so a malformed pin refuses the whole run untouched.
    let mut registries: Vec<PathBuf> = services
        .iter()
        .map(|service| discover::registry_identity(&service.registry))
        .collect();
    registries.sort();
    registries.dedup();
    let mut pins: BTreeMap<PathBuf, Pins> = BTreeMap::new();
    for registry in &registries {
        let units: Vec<&str> = services
            .iter()
            .filter(|service| discover::registry_identity(&service.registry) == *registry)
            .map(|service| service.unit.as_str())
            .collect();
        pins.insert(registry.clone(), read_pins(host, registry, &units)?);
    }
    let global_pin = pin_reason(host, &options.root.join("global.pin"))?;
    // Per-registry tab gardening (#2878): reported beside the unit
    // decisions in every mode; only the report exit counts it, and a
    // turnover run never installs a keeper to clear it.
    let gardening = gardening_rows(host, &registries);
    if !options.report_only && !options.dry_run {
        for registry in &registries {
            tidy_pin_dir(registry);
        }
    }

    let mut rows: Vec<Row> = Vec::new();
    for service in &services {
        let registry = discover::registry_identity(&service.registry);
        // #3109: an active daemon is judged by the process it runs,
        // not its definition. A crash between a link swap and its
        // restart leaves the definition on the candidate while the
        // daemon still runs old code, and unchanged would be a
        // false claim. A bridge's plugin home counts too, because
        // a drop-in edit plus a reload can drift it behind an
        // unchanged executable, which would otherwise never reach
        // refresh. An inactive oneshot has no process, so its
        // definition decides its next boot.
        let (running, process_error, plugin) =
            if matches!(service.state.active_state.as_str(), "active" | "reloading")
                || service.state.main_pid.is_some()
            {
                match super::running_process(host, service) {
                    Ok(Some((_, exe))) if exe.to_string_lossy().ends_with(" (deleted)") => (
                        None,
                        Some(format!(
                            "its process runs a deleted executable {}",
                            exe.display()
                        )),
                        None,
                    ),
                    Ok(Some((pid, exe))) => (
                        host.binary_commit(&exe),
                        None,
                        super::running_plugin_home(host, service, pid),
                    ),
                    Ok(None) => (None, Some("the unit has no main process".to_owned()), None),
                    Err(error) => (None, Some(error), None),
                }
            } else {
                (host.binary_commit(&service.binary), None, None)
            };
        let (plugin_drift, plugin_error) = match plugin {
            Some(Ok(home))
                if !service
                    .run_plugin_home()
                    .is_some_and(|definition| super::refresh::same_file(&home, &definition)) =>
            {
                (
                    Some(format!(
                        "its process runs the plugin home {} instead of {}, so it needs a restart even though its executable is unchanged",
                        home.display(),
                        service.run_plugin_home().map_or_else(
                            || "the one its definition should name".to_owned(),
                            |definition| definition.display().to_string()
                        )
                    )),
                    None,
                )
            }
            Some(Err(error)) => (None, Some(error)),
            _ => (None, None),
        };
        let paths: Vec<String> = affecting_paths(service.kind)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (mut decision, changed, mut detail) =
            decide(options, &candidate, &paths, running.as_deref());
        let (mut pin_checked, mut pin_path) = pins
            .get(&registry)
            .map_or((Vec::new(), None), |pins| pins.lookup(&service.unit));
        let own_reason = pins
            .get(&registry)
            .and_then(|pins| pins.reason_for(&service.unit))
            .map(str::to_owned);
        let cross = cross_team(host, service)?;
        if let Some(cross) = &cross {
            pin_checked.extend(cross.checked.iter().cloned());
        }
        if let Some(reason) = own_reason {
            decision = Decision::Pinned;
            detail = format!("pinned: {reason}");
        } else if let Some(reason) = cross.as_ref().and_then(|cross| cross.reason.clone()) {
            decision = Decision::Pinned;
            detail = format!("pinned: {reason}");
            pin_path = cross.as_ref().and_then(|cross| cross.found.clone());
        } else if let Some(unproved) = cross.as_ref().and_then(|cross| cross.unproved.clone()) {
            decision = Decision::Unknown;
            detail = unproved;
        } else if let Some(error) = &process_error {
            detail = error.clone();
        } else if let Some(error) = &plugin_error {
            // An unproved home blocks only an unchanged or ahead
            // claim (#3109). A move that's already due sets
            // `AGENTCTL_HOME` itself, so it reaches refresh's
            // gates, which health-check a scrubbed bridge as
            // itself and still fail an unreadable environment
            // behind a definition that names a home.
            if decision == Decision::Refresh {
                detail = format!("{error}; the move already due will judge it in refresh");
            } else {
                decision = Decision::Unknown;
                detail = error.clone();
            }
        } else if decision == Decision::Unchanged {
            if let Some(drift) = plugin_drift {
                // Only unchanged turns into a refresh: a daemon ahead
                // of the candidate must not be downgraded for a drifted
                // plugin home, and one already refreshing will restart
                // through refresh's stale-process gates.
                decision = Decision::Refresh;
                detail = drift;
            } else if running.as_deref() != Some(candidate.as_str()) {
                detail = format!("unchanged since {}", sha8(running.as_deref()));
            }
        }
        rows.push(Row {
            kind_label: service.kind.label().to_owned(),
            registry: Some(registry),
            unit: service.unit.clone(),
            binary: service.binary.clone(),
            running,
            changed_paths: changed,
            decision,
            detail,
            pin_checked,
            pin_path,
            active_state: Some(service.state.active_state.clone()),
            service: Some(service.clone()),
        });
    }
    let agentctl_units: Vec<&str> = services
        .iter()
        .map(|service| service.unit.as_str())
        .collect();
    for (unit, binary, active_state) in other_units(host) {
        if agentctl_units.contains(&unit.as_str()) {
            continue;
        }
        let name = binary
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let running = host.binary_commit(&binary);
        let paths = other_affecting_paths(&name);
        let (decision, changed, mut detail) =
            decide(options, &candidate, &paths, running.as_deref());
        // #1220: no snapshot can carry this binary, so it is report-only
        // whatever its binary reports — including no commit at all, which
        // must not force every report to exit 75.
        let decision = {
            if decision == Decision::Refresh || decision == Decision::Unknown {
                detail = "no snapshot carries this binary; rebuild it from the checkout".to_owned();
            }
            Decision::ReportOnly
        };
        rows.push(Row {
            kind_label: name,
            registry: None,
            unit,
            binary,
            running,
            changed_paths: changed,
            decision,
            detail,
            pin_checked: Vec::new(),
            pin_path: None,
            active_state: Some(active_state),
            service: None,
        });
    }
    // The global binary rides along as a pseudo-unit, decided like the rest.
    let mut global_row: Option<Row> = None;
    if let Some(global) = options.global_binary.as_deref() {
        let running = host.binary_commit(global);
        let paths: Vec<String> = affecting_paths(Kind::Bridge)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (mut decision, changed, mut detail) =
            decide(options, &candidate, &paths, running.as_deref());
        if let Some(reason) = &global_pin {
            decision = Decision::Pinned;
            detail = format!("pinned: {reason}");
        } else if decision == Decision::Unchanged && running.as_deref() != Some(candidate.as_str())
        {
            detail = format!("unchanged since {}", sha8(running.as_deref()));
        }
        global_row = Some(Row {
            kind_label: "global".to_owned(),
            registry: None,
            unit: global.display().to_string(),
            binary: global.to_path_buf(),
            running,
            changed_paths: changed,
            decision,
            detail,
            pin_checked: vec![options.root.join("global.pin")],
            pin_path: global_pin.as_ref().map(|_| options.root.join("global.pin")),
            active_state: None,
            service: None,
        });
    }

    let mut notes: Vec<String> = unreadable
        .iter()
        .map(|(unit, error)| format!("{unit}: runs agentctl but cannot be read: {error}"))
        .collect();
    // #1493 (coordinator-amended): an unknown unit is skipped, never touched,
    // and named with its remedy; every other unit proceeds as usual.
    // #3074: an inactive long-running one is named in the report alone
    // (see quiet_inactive_unknown). Owned, not row references: rows stay
    // mutable so a pin found at a unit's turn can update its row (#2120).
    // The state is discovery's, as every decision here is: a unit that
    // starts after it is judged by the next run.
    struct SkippedUnknown {
        unit: String,
        detail: String,
        pin_checked: Vec<PathBuf>,
        registry: Option<PathBuf>,
        running: Option<String>,
        quiet: bool,
        inactive_restore: bool,
    }
    let skipped_unknown: Vec<SkippedUnknown> = rows
        .iter()
        .chain(global_row.iter())
        .filter(|row| row.decision == Decision::Unknown)
        .map(|row| SkippedUnknown {
            unit: row.unit.clone(),
            detail: row.detail.clone(),
            pin_checked: row.pin_checked.clone(),
            registry: row.registry.clone(),
            running: row.running.clone(),
            quiet: quiet_inactive_unknown(row),
            inactive_restore: row.active_state.as_deref() == Some("inactive")
                && row
                    .service
                    .as_ref()
                    .is_some_and(|service| service.kind == Kind::Restore),
        })
        .collect();
    for row in &skipped_unknown {
        let why = if row.detail.is_empty() {
            "the binary reports no commit".to_owned()
        } else {
            row.detail.clone()
        };
        let pin_hint = row
            .pin_checked
            .first()
            .map(|path| format!(" at {}", path.display()))
            .unwrap_or_default();
        notes.push(if row.quiet {
            format!(
                "skipped inactive unknown unit {}: {why}; it was not touched and does not fail the run; remedy: remove it, pin it{pin_hint}, or move it under services with a snapshot build and refresh",
                row.unit
            )
        } else if row.inactive_restore {
            format!(
                "skipped unknown unit {}: {why}; it was not touched; a restore oneshot is inactive between boots, so this still fails the run; remedy: pin it{pin_hint} or move it under services with a snapshot build and refresh",
                row.unit
            )
        } else {
            format!(
                "skipped unknown unit {}: {why}; it was not touched; remedy: pin it{pin_hint} or move it under services with a snapshot build and refresh",
                row.unit
            )
        });
    }
    for (unit, error) in &unreadable {
        notes.push(format!(
            "skipped unknown unit {unit}: unreadable unit: {error}; it was not touched; remedy: pin it or move it under services with a snapshot build and refresh"
        ));
    }
    // #3074: a quiet inactive unknown changes no exit code; an
    // unreadable unit's kind is unproved, so it still does.
    let any_skipped = skipped_unknown.iter().any(|row| !row.quiet) || !unreadable.is_empty();
    // #1289 turnover-downgrade-guard: a candidate that does not descend
    // from a running commit would move that unit backwards. Pinned rows
    // already had their decision replaced, so they are exempt.
    let ahead: Vec<String> = rows
        .iter()
        .chain(global_row.iter())
        .filter(|row| row.decision == Decision::Ahead)
        .map(|row| format!("{} running {}", row.unit, sha8(row.running.as_deref())))
        .collect();
    let downgrade_refused = !ahead.is_empty();
    if downgrade_refused {
        notes.push(format!(
            "refusing a downgrade: candidate {} does not descend from {}; point --from/--revision at current main (for example the local mirror) and rerun",
            sha8(Some(&candidate)),
            ahead.join(", ")
        ));
    }
    let mut refresh_documents: Vec<Value> = Vec::new();
    let mut refresh_text = String::new();
    let mut exit_code = 0_i32;
    let any_refresh = !downgrade_refused
        && (rows.iter().any(|row| row.decision == Decision::Refresh)
            || global_row
                .as_ref()
                .is_some_and(|row| row.decision == Decision::Refresh));

    if options.dry_run && !options.report_only {
        // The ordered plan: bridges last per registry, global last of all.
        let mut plan_lines = Vec::new();
        for registry in &registries {
            let command = notify_command(host, registry, options.notify.as_deref());
            let mine: Vec<&Row> = rows
                .iter()
                .filter(|row| row.registry.as_deref() == Some(registry.as_path()))
                .collect();
            if mine.iter().any(|row| row.decision == Decision::Refresh) {
                if let Some(command) = &command {
                    plan_lines.push(format!("notify {} (registry start)", command.join(" ")));
                }
            }
            for row in ordered(&mine) {
                plan_lines.push(format!(
                    "{} {} {} -> {} {}",
                    row.decision.label(),
                    row.unit,
                    sha8(row.running.as_deref()),
                    sha8(Some(&candidate)),
                    row.detail
                ));
            }
        }
        for row in rows.iter().filter(|row| row.registry.is_none()) {
            plan_lines.push(format!("report-only {} ({})", row.unit, row.detail));
        }
        if let Some(row) = &global_row {
            plan_lines.push(format!(
                "{} global {} {} -> {}",
                row.decision.label(),
                row.unit,
                sha8(row.running.as_deref()),
                sha8(Some(&candidate))
            ));
        }
        notes.extend(plan_lines.into_iter().map(|line| format!("plan: {line}")));
    }

    let mut rolled_back: Vec<String> = Vec::new();
    // #3010: the named causes of a failure, collected as they happen so
    // the alert below never has to send a blank unit.
    let mut failures: Vec<RunFailure> = Vec::new();
    // #3075: discovery and deciding took time too, so an applying run
    // is judged again before its build, after it, before each registry
    // and group, per service in refresh, and before the global move.
    // A build or a service already in hand finishes; nothing new starts
    // inside the window, and the rows it had already decided stay in
    // the report beside the deferral.
    if !options.report_only && !options.dry_run && any_refresh {
        exclusion = exclusion_check(host, options)?;
    }
    if !options.report_only && !options.dry_run && any_refresh && !is_deferred(&exclusion) {
        let (snapshot, _built) = snapshot::build(
            host,
            &BuildOptions {
                root: options.root.clone(),
                checkout: options.checkout.clone(),
                revision: options.revision.clone(),
                cargo: options.cargo.clone(),
                work_dir: options.work_dir.clone(),
                keep_work: options.keep_work,
            },
        )?;
        if snapshot.commit != candidate {
            return Err(format!(
                "the built snapshot is {} but turnover decided against {candidate}",
                snapshot.commit
            ));
        }
        exclusion = exclusion_check(host, options)?;
        let mut stopped = is_deferred(&exclusion);
        for registry in &registries {
            if stopped {
                break;
            }
            let mine: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    row.registry.as_deref() == Some(registry.as_path())
                        && row.decision == Decision::Refresh
                })
                .map(|(index, _)| index)
                .collect();
            if mine.is_empty() {
                continue;
            }
            exclusion = exclusion_check(host, options)?;
            if is_deferred(&exclusion) {
                stopped = true;
                break;
            }
            let command = notify_command(host, registry, options.notify.as_deref());
            let first = &rows[mine[0]];
            notify(
                host,
                command.as_deref(),
                "registry-start",
                registry,
                &first.unit,
                first.running.as_deref(),
                &candidate,
                "starting",
                &mut notes,
            );
            // Bridges last within the registry: two refresh calls.
            let (bridges, rest): (Vec<usize>, Vec<usize>) =
                mine.clone().into_iter().partition(|index| {
                    rows[*index].service.as_ref().map(|s| s.kind) == Some(Kind::Bridge)
                });
            let mut verdicts: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
            for group in [&rest, &bridges] {
                if group.is_empty() || stopped {
                    continue;
                }
                // #3075: before this group's pins, bridge warnings and
                // refresh discovery, so a deferred bridge is never
                // warned about a restart that will not happen.
                exclusion = exclusion_check(host, options)?;
                if is_deferred(&exclusion) {
                    stopped = true;
                    continue;
                }
                // #2120: re-read this group's pins immediately before
                // its turn. A pin written after planning (while the
                // turnover waited on another unit) skips its unit
                // untouched; refresh re-checks again per service right
                // before acting, for pins landing inside the group.
                let group_units: Vec<&str> = group
                    .iter()
                    .map(|index| rows[*index].unit.as_str())
                    .collect();
                let fresh = read_pins(host, registry, &group_units)?;
                let mut live: Vec<usize> = Vec::new();
                for index in group.iter() {
                    let index = *index;
                    let fresh_reason = match fresh.reason_for(&rows[index].unit) {
                        Some(reason) => Some(reason.to_owned()),
                        None => match &rows[index].service {
                            Some(service) => {
                                cross_team(host, service)?.and_then(|cross| cross.reason)
                            }
                            None => None,
                        },
                    };
                    if let Some(reason) = fresh_reason {
                        let (mut checked, mut found) = fresh.lookup(&rows[index].unit);
                        if found.is_none() {
                            if let Some(cross) = rows[index]
                                .service
                                .as_ref()
                                .map(|service| cross_team(host, service))
                                .transpose()?
                                .flatten()
                            {
                                checked.extend(cross.checked);
                                found = cross.found;
                            }
                        }
                        rows[index].decision = Decision::Pinned;
                        rows[index].detail = format!("pinned: {reason}");
                        rows[index].pin_checked = checked;
                        rows[index].pin_path = found;
                        notes.push(format!(
                            "{} pinned at its turn (pinned: {reason}); skipped untouched",
                            rows[index].unit
                        ));
                        verdicts.insert(
                            rows[index].unit.clone(),
                            (one_line(&rows[index].detail), rows[index].running.clone()),
                        );
                    } else {
                        live.push(index);
                    }
                }
                if live.is_empty() {
                    continue;
                }
                // Warn agents behind bridges before their bridge goes
                // down (#1220, see warn_agent_behind_bridge).
                for index in live.iter() {
                    let row = &rows[*index];
                    if row.service.as_ref().map(|s| s.kind) == Some(Kind::Bridge) {
                        if let Some(service) = &row.service {
                            warn_agent_behind_bridge(host, service, &candidate, &mut notes);
                        }
                    }
                }
                let only: Vec<String> =
                    live.iter().map(|index| rows[*index].unit.clone()).collect();
                let checked_registry = registry.clone();
                let pin_check: super::refresh::PinCheck =
                    std::sync::Arc::new(move |host, service| {
                        fresh_service_pin_reason(host, &checked_registry, service)
                    });
                // #3075: refresh judges the window per service and
                // hands the deferral that stopped it back, observed at
                // the reading that decided it.
                let deferred_in_refresh: std::sync::Arc<std::sync::Mutex<Option<ExclusionCheck>>> =
                    std::sync::Arc::new(std::sync::Mutex::new(None));
                let defer_check: Option<super::refresh::DeferCheck> =
                    options.exclude_window.clone().map(|window| {
                        let held = std::sync::Arc::clone(&deferred_in_refresh);
                        let check: super::refresh::DeferCheck =
                            std::sync::Arc::new(move |host: &dyn Host, _service: &Service| {
                                let checked = window.check(host.now())?;
                                if checked.detail.is_some() {
                                    if let Ok(mut held) = held.lock() {
                                        if held.is_none() {
                                            *held = Some(checked.clone());
                                        }
                                    }
                                }
                                Ok(checked.detail)
                            });
                        check
                    });
                let refresh_options = RefreshOptions {
                    snapshot: snapshot.clone(),
                    only,
                    dry_run: false,
                    force: false,
                    health_timeout: options.health_timeout,
                    health_timeouts: options.health_timeouts.clone(),
                    continue_after_rollback: true,
                    headless_wait: options.headless_wait,
                    refreshes_dir: options.root.join("refreshes"),
                    links_dir: super::snapshot::links_dir(&options.root),
                    drop_in_dir: options.drop_in_dir.clone(),
                    interrupted: options.interrupted.clone(),
                    pin_check: Some(pin_check),
                    defer_check,
                    allow_reload: options.allow_reload,
                    // Turnover leaves bridge.json alone; only a team
                    // pin moves a helper it owns (#3109).
                    outbound_moves: std::collections::BTreeMap::new(),
                };
                let report =
                    super::refresh(host, tables, registry, &options.root, &refresh_options)?;
                refresh_text.push_str(&report.text);
                exit_code = exit_code.max(report.exit_code);
                if let Ok(mut held) = deferred_in_refresh.lock() {
                    if let Some(checked) = held.take() {
                        exclusion = Some(checked);
                        stopped = true;
                    }
                }
                // A unit whose rollback completed stays on its old binary
                // and is reported at the end; the remaining units still
                // move (#1890). Anything harder stops the run.
                for entry in report.document["services"].as_array().into_iter().flatten() {
                    if entry["action"] == "rolled-back" {
                        if let Some(unit) = entry["unit"].as_str() {
                            rolled_back.push(unit.to_owned());
                        }
                    }
                }
                // #2441: without --allow-reload a unit whose move needs a daemon-reload is
                // skipped unchanged; each one is named, and the remaining units still move.
                let entries: Vec<&Value> = report.document["services"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .collect();
                failures.extend(entries.iter().filter_map(|entry| {
                    refresh_failure(
                        registry,
                        entry,
                        report
                            .notify_details
                            .get(entry["unit"].as_str().unwrap_or("")),
                    )
                }));
                for entry in &entries {
                    let reason = entry["reason"].as_str().unwrap_or("");
                    if entry["action"] == "skipped"
                        && reason.starts_with(super::refresh::NEEDS_RELOAD)
                    {
                        notes.push(format!(
                            "{} not moved (no reload without --allow-reload): {reason}",
                            entry["unit"].as_str().unwrap_or("?")
                        ));
                    }
                }
                let only_rollbacks = entries.iter().any(|entry| entry["action"] == "rolled-back")
                    && entries.iter().all(|entry| {
                        entry["action"].as_str().is_some_and(|action| {
                            matches!(
                                action,
                                "rolled-back"
                                    | "refreshed"
                                    | "current"
                                    | "skipped"
                                    | "updated-inactive"
                                    | "would-refresh"
                            )
                        })
                    });
                let hard_failure = report.exit_code != 0 && !only_rollbacks;
                if hard_failure {
                    stopped = true;
                }
                // #2120: a pin refresh found right before a unit inside
                // this group (after the group re-check above) is
                // reflected in the turnover row and the run's notices.
                for entry in report.document["services"].as_array().into_iter().flatten() {
                    let pinned = entry["action"] == "skipped"
                        && entry["reason"]
                            .as_str()
                            .is_some_and(|reason| reason.starts_with("pinned"));
                    if !pinned {
                        continue;
                    }
                    let Some(unit) = entry["unit"].as_str() else {
                        continue;
                    };
                    let Some(index) = live.iter().find(|index| rows[**index].unit == unit) else {
                        continue;
                    };
                    let index = *index;
                    let detail = entry["reason"].as_str().unwrap_or("pinned").to_owned();
                    rows[index].decision = Decision::Pinned;
                    rows[index].detail = detail.clone();
                    if let Ok(fresh) = read_pins(host, registry, &[unit]) {
                        let (mut checked, mut found) = fresh.lookup(unit);
                        if found.is_none() {
                            if let Some(cross) = rows[index]
                                .service
                                .as_ref()
                                .and_then(|service| cross_team(host, service).ok().flatten())
                            {
                                checked.extend(cross.checked);
                                found = cross.found;
                            }
                        }
                        rows[index].pin_checked = checked;
                        rows[index].pin_path = found;
                    }
                    notes.push(format!(
                        "{unit} pinned at its turn ({detail}); skipped untouched"
                    ));
                }
                for entry in report.document["services"].as_array().into_iter().flatten() {
                    if let Some(unit) = entry["unit"].as_str() {
                        verdicts.insert(
                            unit.to_owned(),
                            (
                                refresh_entry_verdict(entry, report.notify_details.get(unit)),
                                entry["old"]["commit"].as_str().map(str::to_owned),
                            ),
                        );
                    }
                }
                refresh_documents.push(report.document);
            }
            for index in ordered_indices(&mine, &rows) {
                let row = &rows[index];
                let (verdict, old) = verdicts.get(&row.unit).cloned().unwrap_or_else(|| {
                    (
                        exclusion
                            .as_ref()
                            .and_then(|check| check.detail.as_ref())
                            .map(|detail| format!("deferred: {detail}"))
                            .unwrap_or_else(|| {
                                "not-attempted: the run stopped before its group".to_owned()
                            }),
                        row.running.clone(),
                    )
                });
                notify(
                    host,
                    command.as_deref(),
                    "unit-done",
                    registry,
                    &row.unit,
                    old.as_deref(),
                    &candidate,
                    &verdict,
                    &mut notes,
                );
            }
        }
        // The global binary moves last of all, and only if nothing failed.
        if !stopped && exit_code == 0 {
            if let Some(row) = &mut global_row {
                if row.decision == Decision::Refresh {
                    exclusion = exclusion_check(host, options)?;
                    if is_deferred(&exclusion) {
                        notes.push(
                            "global binary not moved: the exclusion window deferred it".to_owned(),
                        );
                    } else if let Some(reason) =
                        // #2120: re-read the global pin right before moving it.
                        pin_reason(host, &options.root.join("global.pin"))?
                    {
                        row.decision = Decision::Pinned;
                        row.detail = format!("pinned: {reason}");
                        row.pin_path = Some(options.root.join("global.pin"));
                        notes.push(format!(
                            "global binary pinned at its turn (pinned: {reason}); skipped untouched"
                        ));
                    } else {
                        match move_global_binary(host, options, &snapshot, &candidate) {
                            Ok(detail) => notes.push(format!("global binary: {detail}")),
                            Err(error) => {
                                notes.push(format!("global binary: {error}"));
                                failures.push(RunFailure {
                                    registry: None,
                                    unit: row.unit.clone(),
                                    running: row.running.clone(),
                                    detail: one_line(&error),
                                });
                                exit_code = exit_code.max(1);
                            }
                        }
                    }
                }
            }
        }
    }

    if !options.report_only && !options.dry_run && downgrade_refused {
        exit_code = 75;
    }

    // #1493: a skipped unknown unit that fails the run does not stop
    // the rest, but the run still exits 75 so the alert stays visible
    // (a rollback failure, 4, is more urgent and keeps its code).
    // #3074: an inactive long-running one is in neither set.
    if !options.report_only && !options.dry_run && any_skipped && exit_code != 4 {
        exit_code = 75;
    }

    // #3075: a deferral is 74, which a scheduled service already
    // counts success, so the watch does not alert hourly on a run
    // that did what it was configured to do. A failure that already
    // happened keeps its code and its alert: 1, 4 and 75 all win.
    if !options.report_only && !options.dry_run && is_deferred(&exclusion) && exit_code == 0 {
        exit_code = 74;
    }

    if options.report_only {
        let errors = !unreadable.is_empty()
            || downgrade_refused
            || rows
                .iter()
                .any(|row| row.decision == Decision::Unknown && !quiet_inactive_unknown(row))
            || global_row
                .as_ref()
                .is_some_and(|row| row.decision == Decision::Unknown)
            || gardening.iter().any(|row| row.state == "unknown");
        let behind = rows.iter().any(|row| {
            matches!(row.decision, Decision::Refresh | Decision::ReportOnly)
                && !row.changed_paths.is_empty()
        }) || global_row
            .as_ref()
            .is_some_and(|row| row.decision == Decision::Refresh)
            || gardening.iter().any(|row| row.state == "behind");
        exit_code = if errors {
            75
        } else if behind {
            74
        } else {
            0
        };
    }

    // #1220: a failing scheduled outcome alerts the coordinator through
    // the same notify mechanism, once per affected registry. #3010: the
    // alert names each failing unit and why, never a blank unit. The
    // causes collected above are the refresh and global failures; the
    // rest are the decisions that fail a run without touching a unit.
    if !options.dry_run && scheduled_outcome(exit_code) == ScheduledOutcome::Failure {
        // #1493: each skipped unknown unit that fails the run and why.
        // #3074: a quiet inactive one is not a cause, even beside a
        // failure of another kind, so it joins no alert.
        for row in skipped_unknown.iter().filter(|row| !row.quiet) {
            let why = if row.detail.is_empty() {
                "the binary reports no commit"
            } else {
                &row.detail
            };
            failures.push(RunFailure {
                registry: row.registry.clone(),
                unit: row.unit.clone(),
                running: row.running.clone(),
                detail: format!("skipped-unknown: {}", one_line(why)),
            });
        }
        for (unit, error) in &unreadable {
            failures.push(RunFailure {
                registry: None,
                unit: unit.clone(),
                running: None,
                detail: format!("unreadable: {}", one_line(error.notify())),
            });
        }
        for row in rows
            .iter()
            .chain(global_row.iter())
            .filter(|row| row.decision == Decision::Ahead)
        {
            failures.push(RunFailure {
                registry: row.registry.clone(),
                unit: row.unit.clone(),
                running: row.running.clone(),
                detail: format!("ahead: {}", one_line(&row.detail)),
            });
        }
        if options.report_only {
            for row in gardening.iter().filter(|row| row.state == "unknown") {
                failures.push(RunFailure {
                    registry: Some(row.registry.clone()),
                    unit: row
                        .unit
                        .clone()
                        .unwrap_or_else(|| "tab-gardening".to_owned()),
                    running: None,
                    detail: format!("tab-gardening unknown: {}", one_line(&row.notify_detail)),
                });
            }
        }
        if failures.is_empty() {
            failures.push(RunFailure {
                registry: None,
                unit: "turnover".to_owned(),
                running: None,
                detail: "the run failed with no named unit cause in its report".to_owned(),
            });
        }
        for registry in &registries {
            let mine: Vec<&RunFailure> = failures
                .iter()
                .filter(|failure| {
                    failure.registry.is_none()
                        || failure.registry.as_deref() == Some(registry.as_path())
                })
                .collect();
            if mine.is_empty() {
                continue;
            }
            let units = mine
                .iter()
                .map(|failure| failure.unit.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let verdict = format!(
                "exit-{exit_code}: {}",
                mine.iter()
                    .map(|failure| format!("{}: {}", failure.unit, failure.detail))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
            let running = (mine.len() == 1)
                .then(|| mine[0].running.as_deref())
                .flatten();
            let command = notify_command(host, registry, options.notify.as_deref());
            notify(
                host,
                command.as_deref(),
                "run-failed",
                registry,
                &units,
                running,
                &candidate,
                &verdict,
                &mut notes,
            );
        }
    }

    Ok(render(
        candidate,
        &rows,
        global_row.as_ref(),
        &gardening,
        &unreadable,
        &notes,
        &refresh_documents,
        &refresh_text,
        &rolled_back,
        options,
        exclusion.as_ref(),
        exit_code,
    ))
}

/// [`ordered`] over row indices (#2120: rows must stay mutable so a
/// pin found at a unit's turn can update its row).
fn ordered_indices(indices: &[usize], rows: &[Row]) -> Vec<usize> {
    let mut ordered: Vec<usize> = indices.to_vec();
    ordered.sort_by_key(
        |index| match rows[*index].service.as_ref().map(|service| service.kind) {
            Some(Kind::Bridge) => 1,
            _ => 0,
        },
    );
    ordered
}

/// Refresh order inside one registry: restore, watchers and headless
/// first, bridges last (the owner's channel stays up longest).
fn ordered<'a>(rows: &[&'a Row]) -> Vec<&'a Row> {
    let mut ordered: Vec<&Row> = rows.to_vec();
    ordered.sort_by_key(
        |row| match row.service.as_ref().map(|service| service.kind) {
            Some(Kind::Bridge) => 1,
            _ => 0,
        },
    );
    ordered
}

#[allow(clippy::too_many_arguments)]
fn render(
    candidate: String,
    rows: &[Row],
    global_row: Option<&Row>,
    gardening: &[GardeningRow],
    unreadable: &[(String, super::ReportedError)],
    notes: &[String],
    refresh_documents: &[Value],
    refresh_text: &str,
    rolled_back: &[String],
    options: &TurnoverOptions,
    exclusion: Option<&ExclusionCheck>,
    exit_code: i32,
) -> TurnoverReport {
    let row_json = |row: &Row| {
        json!({
            "kind": row.kind_label,
            "registry": row.registry,
            "unit": row.unit,
            "binary": row.binary,
            "running_commit": row.running,
            "candidate_commit": candidate,
            "changed_paths": row.changed_paths,
            "changed_paths_count": row.changed_paths.len(),
            "decision": row.decision.label(),
            "detail": row.detail,
            "pin_checked": row.pin_checked,
            "pin_path": row.pin_path,
            "active_state": row.active_state,
        })
    };
    let mut services: Vec<Value> = rows.iter().map(row_json).collect();
    if let Some(row) = global_row {
        services.push(row_json(row));
    }
    let behind = services
        .iter()
        .filter(|row| row["decision"] == "refresh")
        .count();
    let mut document = json!({
        "schema": "agentctl-services-turnover/v1",
        "candidate_commit": candidate,
        "report_only": options.report_only,
        "dry_run": options.dry_run,
        "services": services,
        "gardening": gardening.iter().map(|row| json!({
            "registry": row.registry,
            "state": row.state,
            "via": row.via,
            "unit": row.unit,
            "detail": row.detail,
            "fix": row.fix,
        })).collect::<Vec<_>>(),
        "unreadable": unreadable.iter().map(|(unit, error)| json!({"unit": unit, "error": error.local()})).collect::<Vec<_>>(),
        "notes": notes,
        "refreshes": refresh_documents,
        "rolled_back": rolled_back,
        "behind": behind,
        "exit_code": exit_code,
    });
    // #3075: only a configured window is named, so a run without one
    // reports exactly what it reported before.
    if let (Some(window), Some(check)) = (&options.exclude_window, exclusion) {
        document["exclusion_window"] = window.json(check);
    }
    let mut text = String::new();
    if let (Some(window), Some(check)) = (&options.exclude_window, exclusion) {
        let _ = writeln!(
            text,
            "{}",
            check.detail.clone().unwrap_or_else(|| format!(
                "exclusion-window: {} ({}) is outside {}",
                check.observed_at,
                window.timezone,
                window.canonical()
            ))
        );
    }
    for row in rows.iter().chain(global_row) {
        let _ = writeln!(
            text,
            "{} {} {} {}..{} {} changed {}",
            row.kind_label,
            row.registry
                .as_ref()
                .map_or_else(|| "-".to_owned(), |path| path.display().to_string()),
            row.unit,
            sha8(row.running.as_deref()),
            sha8(Some(&candidate)),
            row.changed_paths.len(),
            row.decision.label()
        );
        if !row.detail.is_empty() {
            let _ = writeln!(text, "  {}", row.detail);
        }
        if !row.pin_checked.is_empty() {
            let checked: Vec<String> = row
                .pin_checked
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            match &row.pin_path {
                Some(found) => {
                    let _ = writeln!(
                        text,
                        "  pin: found {} (looked for {})",
                        found.display(),
                        checked.join(", ")
                    );
                }
                None => {
                    let _ = writeln!(
                        text,
                        "  pin: none found (looked for {})",
                        checked.join(", ")
                    );
                }
            }
        }
    }
    for row in gardening {
        let _ = writeln!(
            text,
            "gardening {} {}: {}",
            row.registry.display(),
            row.state,
            row.detail
        );
        if let Some(fix) = row.fix {
            let _ = writeln!(text, "  fix: {fix}");
        }
    }
    for (unit, error) in unreadable {
        let _ = writeln!(text, "{unit}: runs agentctl but cannot be read: {error}");
    }
    for note in notes {
        let _ = writeln!(text, "{note}");
    }
    text.push_str(refresh_text);
    if !rolled_back.is_empty() {
        let _ = writeln!(
            text,
            "turnover: rolled back and left on the old binary: {}",
            rolled_back.join(", ")
        );
    }
    let _ = writeln!(
        text,
        "turnover: {} service(s), {} to refresh, candidate {}",
        services.len(),
        behind,
        sha8(Some(&candidate))
    );
    TurnoverReport {
        document,
        text,
        exit_code,
    }
}
