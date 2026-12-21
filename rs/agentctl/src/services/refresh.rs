//! `services refresh`: move each service onto a snapshot, one at a time, with a backup, written
//! rollback commands, a health check, and an automatic rollback when the check fails.
//!
//! A transient unit (made with `systemd-run`) is replayed: every line of its definition becomes a
//! `systemd-run` property again, with only the agentctl binary (and, for a bridge, the
//! `AGENTCTL_HOME` plugin home) changed. Before the real unit is touched, the same properties
//! start a short-lived check unit that runs `sleep`, and its definition must read back as the
//! original's, so neither the change nor its rollback can fail on a property systemd-run cannot
//! express. A unit file gets a drop-in that replaces `ExecStart=` (and sets `AGENTCTL_HOME`),
//! followed by a daemon reload and a restart.
//!
//! A bridge's outbound helper stays in its own `bridge.json`, and only a caller that plans an
//! [`OutboundMove`] — a team pin, for a helper the snapshots own — changes it (#3109). That write
//! rides the unit's own transaction: backed up before the unit changes, made after a transient
//! bridge stops or just before a unit-file bridge restarts, proved by the new bridge starting, and
//! put back before the old unit starts again when anything fails.
//!
//! Unless `allow_reload` (#2441) nothing runs a user-manager daemon-reload. systemd applies a changed
//! drop-in to a loaded unit only after a reload (systemd.unit(5)), and an active service is
//! always loaded, so a unit-file service whose drop-in must change, or for which systemd already
//! reports `NeedDaemonReload=yes`, is skipped (named, reason `needs-daemon-reload: ...`) before
//! anything is written: fail closed, never a drop-in systemd has not loaded. Transient units are
//! replayed as always: that path never reloads.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::discover::{normalize, resolve_against, BinarySite, Kind, Service};
use super::host::Host;
use super::snapshot::Snapshot;
use super::unit::{quote_word, shell_line, shell_quote, split_words, ExecCommand, UnitText};
use super::ReportedError;

/// File name of the drop-in written for a unit-file service.
pub const DROP_IN: &str = "zz-agentctl-services.conf";

/// `[Unit]` keys that name other units: a check unit leaves them out, so starting it never
/// starts, stops, or orders another unit.
const DEPENDENCY_KEYS: [&str; 15] = [
    "Wants",
    "Requires",
    "Requisite",
    "BindsTo",
    "PartOf",
    "Upholds",
    "Conflicts",
    "OnFailure",
    "OnSuccess",
    "After",
    "Before",
    "PropagatesReloadTo",
    "ReloadPropagatedFrom",
    "JoinsNamespaceOf",
    "PropagatesStopTo",
];

/// A fresh pin check for one service (#2120): `Ok(Some(reason))` when a
/// pin written since planning now covers the service, `Ok(None)` when it
/// may still be touched. Called immediately before any action on the
/// service, so a pin that lands while earlier services are being
/// refreshed still skips this one untouched.
pub type PinCheck =
    std::sync::Arc<dyn Fn(&dyn Host, &Service) -> Result<Option<String>, String> + Send + Sync>;

/// A fresh deferral check for one service (#3075
/// turnover-exclusion-window): `Ok(Some(reason))` when no new refresh
/// may start now, `Ok(None)` when this one may. Called before planning
/// a service and again immediately before applying it, so a window
/// that opens while an earlier service, a headless wait or a preflight
/// is in hand still starts nothing new; the service in hand finishes
/// or rolls back, as it does for an interrupt.
pub type DeferCheck =
    std::sync::Arc<dyn Fn(&dyn Host, &Service) -> Result<Option<String>, String> + Send + Sync>;

/// One bridge's outbound helper, moved with its unit (#3109).
///
/// Only `services team-pin` plans these, and only for a helper the
/// services snapshots own. A plain refresh and a turnover leave
/// `bridge.json` alone, as they always have. The bridge runtime
/// seals its helper at startup and refuses a path that is not
/// canonical as written, so `new` and `rollback` are canonical
/// real snapshot files, never a team's `current` link; `old` is
/// the spelling `bridge.json` held at the census, which may itself
/// be that link, and the rollback therefore names the real file
/// the old spelling resolved to rather than restoring a path the
/// old bridge could not start from.
#[derive(Clone, Debug)]
pub struct OutboundMove {
    /// The bridge's state directory, holding `bridge.json`.
    pub bridge_state: PathBuf,
    /// The executable `bridge.json` named at the census.
    pub old: PathBuf,
    /// The pinned snapshot's helper, canonical and proved.
    pub new: PathBuf,
    /// What a rollback names: the old helper's canonical real file
    /// when it still proves, else `new`, because an old bridge on a
    /// newer helper beats a bridge that cannot start.
    pub rollback: PathBuf,
}

/// What `services refresh` was asked to do.
#[derive(Clone)]
pub struct RefreshOptions {
    /// The snapshot to move onto.
    pub snapshot: Snapshot,
    /// Only these units (empty: every service).
    pub only: Vec<String>,
    /// Report the plan without changing anything.
    pub dry_run: bool,
    /// Refresh a service that already runs this snapshot.
    pub force: bool,
    /// How long a restarted service has to pass its health check.
    pub health_timeout: Duration,
    /// Explicit per-unit health timeouts (unit name, with or without
    /// `.service`): these win exactly over the scaled window (#1890).
    pub health_timeouts: std::collections::BTreeMap<String, Duration>,
    /// Keep refreshing the remaining units after one unit's rollback
    /// completes (turnover); a failed rollback still stops the run.
    pub continue_after_rollback: bool,
    /// How long to wait for a busy headless agent to finish its turn before skipping it.
    pub headless_wait: Duration,
    /// Where rollback material goes: one directory per run under it.
    pub refreshes_dir: PathBuf,
    /// Where drop-ins for unit-file services are written: `DIR/UNIT.d/zz-agentctl-services.conf`.
    pub drop_in_dir: PathBuf,
    /// Where unit-file services' links go (#2441): `DIR/UNIT` points at the snapshot.
    pub links_dir: PathBuf,
    /// Set by a signal handler: finish the service in hand, then stop.
    pub interrupted: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Fresh pin check run immediately before any action on each service
    /// (#2120); `None` for a plain `services refresh`, which has no pins.
    pub pin_check: Option<PinCheck>,
    /// Fresh deferral check run before each service and again before
    /// it is applied (#3075); `None` for a plain `services refresh` and
    /// for a turnover with no exclusion window.
    pub defer_check: Option<DeferCheck>,
    /// Run `systemctl --user daemon-reload` where a unit-file move needs one (#2441). Off by
    /// default: no path reloads, not even a rollback, and such a unit is skipped unchanged and
    /// named (fail closed).
    pub allow_reload: bool,
    /// Bridge outbound helpers to move with their units, by unit
    /// name (#3109). Empty for a plain refresh and a turnover. A
    /// bridge named here restarts even when its binary and plugin
    /// home already run the snapshot, because the running bridge
    /// sealed the old helper and only a restart loads the new one.
    pub outbound_moves: BTreeMap<String, OutboundMove>,
}

/// How long a restarted service must stay up and healthy before it counts as refreshed.
pub const SOAK: Duration = Duration::from_secs(30);

/// How long systemd gets to unload a stopped transient unit before it is made again.
const UNLOAD_WAIT: Duration = Duration::from_secs(10);

/// How a service is moved.
#[derive(Clone, Debug)]
enum Method {
    /// Replay through `systemd-run`.
    Transient {
        forward: Vec<String>,
        rollback: Vec<String>,
        check: Vec<String>,
        expected: Definition,
        original: Definition,
    },
    /// Point the unit's services link at the snapshot and restart; write the link-form
    /// drop-in and reload first only when the drop-in must change or systemd reports
    /// `NeedDaemonReload=yes` (#2441).
    DropIn {
        path: PathBuf,
        content: String,
        previous: Option<Vec<u8>>,
        expected_exec: Vec<String>,
        link: LinkSwap,
        /// The unit already runs through its link (link form).
        linked: bool,
    },
}

/// The services link a unit-file service runs through (#2441): `ROOT/links/UNIT`.
#[derive(Clone, Debug)]
struct LinkSwap {
    path: PathBuf,
    /// The snapshot directory it points at after the move.
    target: PathBuf,
    /// What it pointed at before; `None` when there was no link.
    previous: Option<PathBuf>,
}

/// The intended change for one service.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The service as discovered.
    pub service: Service,
    /// The command it runs after the change.
    pub new_exec: ExecCommand,
    /// Environment changes: (name, old value, new value).
    pub environment: Vec<(String, Option<String>, String)>,
    method: Method,
}

/// The parts of a definition that must survive a replay, with resets applied.
pub type Definition = BTreeMap<(String, String), Vec<String>>;

/// The effective definition of parsed unit text: every key's values after resets, with
/// `Description` reduced to its last value and the generated header comments ignored.
pub fn definition(parsed: &UnitText, transient: bool) -> Result<Definition, ReportedError> {
    let mut keys: Vec<(String, String)> = Vec::new();
    for assignment in &parsed.assignments {
        let key = (assignment.section.clone(), assignment.key.clone());
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut map = Definition::new();
    for (section, key) in keys {
        let mut values: Vec<String> = Vec::new();
        for value in parsed.effective(&section, &key) {
            let value = if transient {
                super::unit::unescape_transient(value)?
            } else {
                value.to_owned()
            };
            match key.as_str() {
                // Compare words, so equivalent quoting is equal.
                "ExecStart" => values.push(ExecCommand::parse(&value)?.render()),
                "Environment" => values.extend(split_words(&value)?),
                _ => values.push(value),
            }
        }
        if key == "Description" {
            values = values.into_iter().last().into_iter().collect();
        }
        if key == "Environment" {
            // A later assignment of a name replaces an earlier one.
            let mut seen: Vec<String> = Vec::new();
            let mut kept = Vec::new();
            for word in values.into_iter().rev() {
                let name = word.split_once('=').map_or(word.as_str(), |(name, _)| name);
                if !seen.iter().any(|existing| existing == name) {
                    seen.push(name.to_owned());
                    kept.push(word);
                }
            }
            kept.reverse();
            values = kept;
        }
        if !values.is_empty() {
            map.insert((section, key), values);
        }
    }
    Ok(map)
}

fn rewrite_exec(service: &Service, new_binary: &str) -> Result<ExecCommand, String> {
    let mut exec = service.exec.clone();
    match &service.site {
        BinarySite::Program => exec.argv[0] = new_binary.to_owned(),
        BinarySite::Script { script, start, end } => {
            let text = &mut exec.argv[*script];
            text.replace_range(*start..*end, &shell_quote(new_binary));
        }
    }
    Ok(exec)
}

/// Rewrite every `Environment=` line so `changes` take effect, appending a line for a name no
/// line sets. Returns (assignment index, new value) pairs in unit-file form; `usize::MAX` marks
/// an appended line.
fn rewrite_environment(
    parsed: &UnitText,
    changes: &[(String, Option<String>, String)],
) -> Result<Vec<(usize, String)>, ReportedError> {
    let mut rewritten = Vec::new();
    let mut set: Vec<String> = Vec::new();
    for (index, assignment) in parsed.assignments.iter().enumerate() {
        if assignment.section != "Service" || assignment.key != "Environment" {
            continue;
        }
        let mut words = split_words(&assignment.value)?;
        let mut changed = false;
        for word in &mut words {
            let Some(name) = word.split_once('=').map(|(name, _)| name.to_owned()) else {
                continue;
            };
            if let Some((_, _, new)) = changes.iter().find(|(change, _, _)| *change == name) {
                *word = format!("{name}={}", new.replace('%', "%%"));
                set.push(name);
                changed = true;
            }
        }
        if changed {
            let value = words
                .iter()
                .map(|word| quote_word(word))
                .collect::<Vec<_>>()
                .join(" ");
            rewritten.push((index, value));
        }
    }
    for (name, _, new) in changes {
        if !set.contains(name) {
            rewritten.push((
                usize::MAX,
                quote_word(&format!("{name}={}", new.replace('%', "%%"))),
            ));
        }
    }
    Ok(rewritten)
}

/// The `systemd-run` arguments that recreate `parsed` as transient unit `unit`, with `exec` as
/// its command and the given `Environment=` rewrites. `check` leaves out dependency keys.
fn systemd_run_args(
    unit: &str,
    parsed: &UnitText,
    exec: &[String],
    environment: &[(usize, String)],
    check: bool,
) -> Result<Vec<String>, ReportedError> {
    let mut args = vec![format!("--unit={unit}")];
    if let Some(description) = parsed.last("Unit", "Description") {
        args.push(format!(
            "--description={}",
            super::unit::unescape_transient(description)?
        ));
    }
    for (index, assignment) in parsed.assignments.iter().enumerate() {
        let key = assignment.key.as_str();
        match assignment.section.as_str() {
            "Unit" if key == "Description" => continue,
            "Unit" if check && DEPENDENCY_KEYS.contains(&key) => continue,
            "Unit" => {}
            "Service" if key == "ExecStart" => continue,
            "Service" if key.starts_with("Exec") => {
                return Err(format!(
                    "{key}= runs another command around the service; refresh it by hand"
                )
                .into())
            }
            "Service" => {}
            other => return Err(format!("unexpected [{other}] section in a transient unit").into()),
        }
        let value = match environment.iter().find(|(line, _)| *line == index) {
            Some((_, value)) => value.clone(),
            None => assignment.value.clone(),
        };
        args.push("-p".to_owned());
        args.push(format!(
            "{key}={}",
            super::unit::unescape_transient(&value)?
        ));
    }
    for (line, value) in environment {
        if *line == usize::MAX {
            args.push("-p".to_owned());
            args.push(format!(
                "Environment={}",
                super::unit::unescape_transient(value)?
            ));
        }
    }
    args.push("--".to_owned());
    args.extend(exec.iter().cloned());
    Ok(args)
}

/// Apply the intended edits to parsed text, for the definition the new unit must read back as.
fn edited(
    parsed: &UnitText,
    exec: &ExecCommand,
    environment: &[(usize, String)],
    transient: bool,
) -> UnitText {
    let mut text = parsed.clone();
    for (line, value) in environment {
        if *line == usize::MAX {
            text.assignments.push(super::unit::Assignment {
                section: "Service".into(),
                key: "Environment".into(),
                value: value.clone(),
            });
        } else {
            text.assignments[*line].value = value.clone();
        }
    }
    let mut rendered = exec.clone();
    if transient {
        for word in &mut rendered.argv {
            *word = word.replace('%', "%%");
        }
    }
    text.assignments.push(super::unit::Assignment {
        section: "Service".into(),
        key: "ExecStart".into(),
        value: String::new(),
    });
    text.assignments.push(super::unit::Assignment {
        section: "Service".into(),
        key: "ExecStart".into(),
        value: rendered.render(),
    });
    text
}

/// Plan moving `service` onto `snapshot`; `Ok(None)` when it already runs it.
pub fn plan(
    service: &Service,
    snapshot: &Snapshot,
    drop_in_dir: &Path,
    links_dir: &Path,
    force: bool,
) -> Result<Option<Plan>, ReportedError> {
    let new_binary = snapshot.agentctl();
    let transient = service.state.transient;
    // A unit file runs the snapshot through its services link (#2441); a transient unit names
    // the snapshot directly.
    let link_path = links_dir.join(&service.unit);
    let run_binary = if transient {
        new_binary.clone()
    } else {
        link_path.join(super::snapshot::AGENTCTL)
    };
    let new_binary_text = run_binary
        .to_str()
        .ok_or("the snapshot path is not UTF-8")?
        .to_owned();
    let mut environment = Vec::new();
    let mut home_current = true;
    if service.kind == Kind::Bridge {
        let home_path = if transient {
            snapshot.home()
        } else {
            link_path.join(super::snapshot::HOME)
        };
        let home = home_path.to_string_lossy().into_owned();
        let old = service
            .env(crate::plugins::AGENTCTL_HOME_ENV)
            .map(str::to_owned);
        if old.as_deref() != Some(home.as_str()) {
            environment.push((
                crate::plugins::AGENTCTL_HOME_ENV.to_owned(),
                old.clone(),
                home,
            ));
        }
        // Current means it runs the snapshot's home, as written or through its link.
        home_current = if transient {
            environment.is_empty()
        } else {
            old.is_some_and(|old| same_file(Path::new(&old), &snapshot.home()))
        };
    }
    let current = same_file(&service.binary, &new_binary) && home_current;
    if current && !force {
        return Ok(None);
    }
    if !service.binary_word.contains('/') {
        return Err(format!(
            "the unit names {} without a path, so the binary it runs cannot be checked",
            service.binary_word
        )
        .into());
    }
    if service.kind == Kind::Bridge {
        for key in ["EnvironmentFile", "UnsetEnvironment", "PassEnvironment"] {
            if !service.parsed.effective("Service", key).is_empty() {
                return Err(format!(
                    "{key}= may set or clear AGENTCTL_HOME behind Environment=; refresh it by hand"
                )
                .into());
            }
        }
        if let BinarySite::Script { script, start, .. } = &service.site {
            if service.exec.argv[*script][..*start].contains("AGENTCTL_HOME=") {
                return Err("its script sets AGENTCTL_HOME itself; refresh it by hand".into());
            }
        }
    }
    let unit_binary = if transient {
        new_binary_text.clone()
    } else {
        new_binary_text.replace('%', "%%")
    };
    let new_exec = rewrite_exec(service, &unit_binary)?;
    let method = if transient {
        if service.parsed.files.len() > 1 {
            return Err(format!(
                "the transient unit has drop-ins ({}), which a replay would apply twice; refresh it by hand",
                service.parsed.files[1..].join(", ")
            )
            .into());
        }
        if !service.exec.prefix.is_empty() {
            return Err(format!(
                "ExecStart= prefix {:?} cannot be replayed with systemd-run",
                service.exec.prefix
            )
            .into());
        }
        let rewrites = rewrite_environment(&service.parsed, &environment)?;
        let forward = systemd_run_args(
            &service.unit,
            &service.parsed,
            &new_exec.argv,
            &rewrites,
            false,
        )?;
        let rollback = systemd_run_args(
            &service.unit,
            &service.parsed,
            &service.exec.argv,
            &[],
            false,
        )?;
        let check_unit = check_unit_name(&service.unit);
        let mut check = systemd_run_args(&check_unit, &service.parsed, &[], &rewrites, true)?;
        check.pop(); // the "--" with no command after it
        if !matches!(
            service.parsed.last("Service", "Type"),
            None | Some("simple" | "exec")
        ) {
            check.push("-p".to_owned());
            check.push("Type=exec".to_owned());
        }
        // The check runs the planned command line as the arguments of a shell that only sleeps,
        // so systemd's quoting of every word is checked too, and nothing of the service starts.
        check.push("--".to_owned());
        check.extend(check_argv(&new_exec.argv));
        let expected = definition(&edited(&service.parsed, &new_exec, &rewrites, true), true)?;
        let original = definition(&service.parsed, true)?;
        Method::Transient {
            forward,
            rollback,
            check,
            expected,
            original,
        }
    } else {
        let path = drop_in_dir
            .join(format!("{}.d", service.unit))
            .join(DROP_IN);
        let previous = fs::read(&path).ok();
        // Link form (#2441): the text names the link, never a commit, so it is the same for
        // every snapshot and a later move needs no daemon-reload.
        let mut content = format!(
            "# Written by `agentctl services refresh` in link form: the command runs the\n\
             # snapshot that {} points at. A refresh repoints that link and\n\
             # restarts the unit, with no daemon-reload. Remove this file, then run\n\
             # `systemctl --user daemon-reload` and `systemctl --user restart {}`,\n\
             # to run the unit's own command again.\n\
             [Service]\nExecStart=\nExecStart={}\n",
            link_path.display(),
            service.unit,
            new_exec.render()
        );
        if service.kind == Kind::Bridge {
            let home = link_path.join(super::snapshot::HOME);
            content.push_str(&format!(
                "Environment={}\n",
                quote_word(&format!(
                    "{}={}",
                    crate::plugins::AGENTCTL_HOME_ENV,
                    home.to_string_lossy().replace('%', "%%")
                ))
            ));
        }
        let linked = normalize(&service.binary) == normalize(&run_binary);
        Method::DropIn {
            path,
            content,
            previous,
            expected_exec: new_exec.argv.clone(),
            link: LinkSwap {
                previous: fs::read_link(&link_path).ok(),
                path: link_path,
                target: snapshot.path.clone(),
            },
            linked,
        }
    };
    Ok(Some(Plan {
        service: service.clone(),
        new_exec,
        environment,
        method,
    }))
}

/// The command a check unit runs: a shell that sleeps, given the intended command as arguments.
fn check_argv(argv: &[String]) -> Vec<String> {
    let mut words = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        "exec /bin/sleep 300".to_owned(),
        "agentctl-services-check".to_owned(),
    ];
    words.extend(argv.iter().map(|word| word.replace("%%", "%")));
    words
}

/// The prefix every check unit's name starts with.
pub const CHECK_PREFIX: &str = "agentctl-services-check-";

fn check_unit_name(unit: &str) -> String {
    let stem = unit.strip_suffix(".service").unwrap_or(unit);
    format!("{CHECK_PREFIX}{}-{stem}.service", std::process::id())
}

/// The prefix of every refusal reason for a move that needs a daemon-reload (#2441).
pub const NEEDS_RELOAD: &str = "needs-daemon-reload";

/// Why the first unit after an interrupt was not attempted (#3010): the
/// one not-attempted entry that is itself a cause of the run's failure.
pub const INTERRUPTED: &str = "the refresh was interrupted";

/// The form the service is in before its move, for the report (#2441): `transient`, `link`
/// (a unit file that runs through its services link), or `drop-in` (any other unit file; its
/// move writes the link-form drop-in, which takes one daemon-reload).
fn form(plan: &Plan) -> &'static str {
    match plan.method {
        Method::Transient { .. } => "transient",
        Method::DropIn { linked: true, .. } => "link",
        Method::DropIn { .. } => "drop-in",
    }
}

/// Whether a unit-file move writes its drop-in: only when it reloads and the bytes differ.
fn writes_drop_in(plan: &Plan, reload: bool) -> bool {
    match &plan.method {
        Method::DropIn {
            content, previous, ..
        } => reload && previous.as_deref() != Some(content.as_bytes()),
        Method::Transient { .. } => false,
    }
}

/// Why moving the service of `plan` needs a daemon-reload, or `None` when it can move without
/// one (#2441). A transient replay never needs one. A drop-in move needs one when the drop-in
/// it would write differs from the file on disk (writing it sets `NeedDaemonReload=yes`, and a
/// restart before a reload runs the old command), or when systemd already reports
/// `NeedDaemonReload=yes` (what is on disk is not what is loaded).
fn reload_needed(plan: &Plan, need_daemon_reload: bool) -> Option<String> {
    let Method::DropIn {
        path,
        content,
        previous,
        ..
    } = &plan.method
    else {
        return None;
    };
    if previous.as_deref() != Some(content.as_bytes()) {
        return Some(format!(
            "{NEEDS_RELOAD}: its drop-in {} must {} (the move to link form, or a changed \
             command), and systemd applies a changed drop-in to a loaded unit only after a \
             daemon-reload; nothing was written (refresh it once without --no-reload when a \
             reload is safe; later moves need none)",
            path.display(),
            if previous.is_some() {
                "change"
            } else {
                "be written"
            }
        ));
    }
    if need_daemon_reload {
        return Some(format!(
            "{NEEDS_RELOAD}: systemd reports NeedDaemonReload=yes for it, so its files on disk \
             are not what systemd loaded and a restart would not run them; nothing was changed"
        ));
    }
    None
}

/// `NeedDaemonReload` for one unit, read now (#2441).
fn need_daemon_reload(host: &dyn Host, unit: &str) -> Result<bool, String> {
    let states = host.show(&[unit.to_owned()])?;
    states
        .iter()
        .find(|state| state.id == unit)
        .map(|state| state.need_daemon_reload)
        .ok_or_else(|| format!("systemctl show did not report {unit}"))
}

fn unix_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// Whether two paths name the same file: canonically when both exist, else lexically.
pub fn same_file(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => normalize(left) == normalize(right),
    }
}

fn strip_deleted(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(stripped) => PathBuf::from(stripped),
        None => path,
    }
}

/// The health timeout for a service: an explicit per-unit timeout wins
/// exactly (#1890); a watcher or watch daemon otherwise gets at least its
/// pass budget (or, for `watch`, its interval), a soak and a margin, since
/// its first pass may take that long (#1900).
fn health_timeout(service: &Service, options: &RefreshOptions) -> Duration {
    for name in [
        service.unit.as_str(),
        service.unit.trim_end_matches(".service"),
    ] {
        if let Some(timeout) = options.health_timeouts.get(name) {
            return *timeout;
        }
    }
    let budget = match service.kind {
        Kind::Watcher => option_value(&service.args, "pass-budget-seconds")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(120),
        Kind::Watch => ["pass-budget-seconds", "interval"]
            .iter()
            .filter_map(|name| option_value(&service.args, name))
            .filter_map(|value| value.parse::<u64>().ok())
            .max()
            .unwrap_or(120),
        _ => return options.health_timeout,
    };
    options
        .health_timeout
        .max(Duration::from_secs(budget + 60) + SOAK)
}

/// Check once that a running service is healthy before anything changes: a refresh must not be
/// blamed for, or rolled back over, a problem the service already had. The
/// snapshot runs `chat health` (#766): the old binary may not support it, while
/// the process must still be the old binary.
fn preflight(
    host: &dyn Host,
    service: &Service,
    running: &Path,
    environment: &[(String, String)],
    health_binary: &Path,
) -> Result<String, String> {
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            host.sleep(Duration::from_secs(2));
        }
        let mut first_pid = None;
        let mut progress = ProgressSeen::default();
        match probe(
            host,
            service,
            running,
            health_binary,
            environment,
            UNIX_EPOCH,
            &mut first_pid,
            &mut progress,
        ) {
            Ok(detail) => return Ok(detail),
            Err(Fatal(detail) | Pending(detail)) => last = detail,
        }
    }
    Err(last)
}

/// Wait for `service` to run `binary` and pass the check for its kind. The
/// freshness probes ("since the restart") measure from `started`, taken before
/// the old process was stopped; the stay-up soak and the timeout measure from
/// `process_started`, when the new process exists — the stop in between is not
/// stay-up time (#795).
#[allow(clippy::too_many_arguments)]
pub fn health(
    host: &dyn Host,
    service: &Service,
    binary: &Path,
    health_binary: &Path,
    environment: &[(String, String)],
    started: SystemTime,
    process_started: SystemTime,
    timeout: Duration,
) -> Result<String, String> {
    let deadline = process_started + timeout;
    let mut last;
    let mut first_pid: Option<u32> = None;
    let mut progress = ProgressSeen::default();
    loop {
        let outcome = probe(
            host,
            service,
            binary,
            health_binary,
            environment,
            started,
            &mut first_pid,
            &mut progress,
        );
        let now = host.now();
        match outcome {
            Ok(detail) if now.duration_since(process_started).unwrap_or_default() >= SOAK => {
                return Ok(detail)
            }
            Ok(detail) => last = format!("passing, waiting to see it stay up: {detail}"),
            Err(Fatal(detail)) => return Err(detail),
            Err(Pending(detail)) => last = detail,
        }
        if now >= deadline {
            return Err(format!(
                "no healthy state within {} s of the new process start: {last}",
                timeout.as_secs()
            ));
        }
        host.sleep(Duration::from_secs(2));
    }
}

enum ProbeFailure {
    /// The service may still come up.
    Pending(String),
    /// The service will not come up as checked.
    Fatal(String),
}
use ProbeFailure::{Fatal, Pending};

/// Heartbeats seen from one process's `pass-progress.json`, across probes (#1900, #1914).
#[derive(Default)]
struct ProgressSeen {
    heartbeat: Option<f64>,
    advances: u32,
}

/// How old a progress heartbeat may be and still count as advancing (the daemon
/// heartbeats every few seconds).
const PROGRESS_FRESH: f64 = 60.0;
/// Heartbeat advances a pass in progress must show before it proves health.
const PROGRESS_ADVANCES: u32 = 2;

/// Progress proof for a watch daemon (#1900, #1914): a daemon that started after
/// `started`, whose heartbeat is fresh and has advanced at least twice across
/// probes. The daemon may still be in its `starting` phase (startup, a lock wait
/// or setup before its first pass) or in a `pass`; either proves liveness, so a
/// block before the first pass no longer fails a healthy daemon. `Ok` is the
/// health detail; `Err` is why it does not prove health yet. A frozen heartbeat
/// never proves health, so a stuck daemon still fails. Files written before
/// #1914 have no `daemon_started_at` or `phase`: their pass start is the begin.
fn progress_proof(
    host: &dyn Host,
    directory: &Path,
    started: SystemTime,
    seen: &mut ProgressSeen,
) -> Result<String, String> {
    let path = directory.join(crate::restore::PASS_PROGRESS_FILE);
    let report: Value = host
        .read_file(&path)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| {
            format!(
                "no watch daemon has started since the restart ({} unreadable)",
                path.display()
            )
        })?;
    let pass_started = report["pass_started_at"].as_f64().unwrap_or(0.0);
    let daemon_started = report["daemon_started_at"]
        .as_f64()
        .filter(|at| *at > 0.0)
        .unwrap_or(pass_started);
    let starting = report["phase"].as_str() == Some("starting");
    let heartbeat = report["heartbeat_at"].as_f64().unwrap_or(0.0);
    if daemon_started < unix_seconds(started) {
        return Err("the watch daemon in progress began before the restart".to_owned());
    }
    if heartbeat < daemon_started {
        return Err("the watch progress heartbeat predates its daemon start".to_owned());
    }
    if !starting && heartbeat < pass_started {
        return Err("the watch progress heartbeat predates its pass start".to_owned());
    }
    let now = unix_seconds(host.now());
    if heartbeat > now + 5.0 {
        return Err("the watch progress heartbeat is in the future".to_owned());
    }
    if now - heartbeat > PROGRESS_FRESH {
        return Err(format!(
            "the watch heartbeat is {:.0} s old (stuck daemon?)",
            now - heartbeat
        ));
    }
    match seen.heartbeat {
        Some(last) if heartbeat > last => seen.advances = seen.advances.saturating_add(1),
        Some(last) if heartbeat < last => seen.advances = 0,
        _ => {}
    }
    seen.heartbeat = Some(heartbeat);
    if seen.advances >= PROGRESS_ADVANCES {
        if starting {
            Ok(format!(
                "health proof daemon-start-progress: watch daemon starting (began {:.0} s ago, heartbeat advancing)",
                (now - daemon_started).max(0.0)
            ))
        } else {
            Ok(format!(
                "health proof pass-progress: watch pass in progress (began {:.0} s ago, heartbeat advancing)",
                (now - pass_started).max(0.0)
            ))
        }
    } else if starting {
        Err(format!(
            "watch daemon starting; heartbeat has advanced {} of {PROGRESS_ADVANCES} times",
            seen.advances
        ))
    } else {
        Err(format!(
            "watch pass in progress; heartbeat has advanced {} of {PROGRESS_ADVANCES} times",
            seen.advances
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn probe(
    host: &dyn Host,
    service: &Service,
    binary: &Path,
    health_binary: &Path,
    environment: &[(String, String)],
    started: SystemTime,
    first_pid: &mut Option<u32>,
    progress: &mut ProgressSeen,
) -> Result<String, ProbeFailure> {
    let state = host
        .show(std::slice::from_ref(&service.unit))
        .map_err(Pending)?
        .pop()
        .ok_or_else(|| Pending("systemctl show printed nothing".to_owned()))?;
    if state.active_state == "failed" {
        return Err(Fatal(format!("{} failed", service.unit)));
    }
    let Some(pid) = state.main_pid.filter(|_| state.active_state == "active") else {
        return Err(Pending(format!(
            "{} is {}",
            service.unit, state.active_state
        )));
    };
    match first_pid {
        None => *first_pid = Some(pid),
        Some(first) if *first != pid => {
            return Err(Fatal(format!(
                "its main process changed from {first} to {pid}: the service restarted"
            )))
        }
        Some(_) => {}
    }
    // A script without `exec` keeps the shell as the main process, with agentctl its child.
    let runs = |candidate: u32| {
        host.process_exe(candidate)
            .map(strip_deleted)
            .is_some_and(|exe| same_file(&exe, binary))
    };
    let pid = if runs(pid) {
        pid
    } else {
        // Children that could not be determined at all (an unreadable
        // /proc) are reported at once as unknowable, not waited out as
        // if the process simply had no agentctl child.
        let Some(children) = host.process_children(pid) else {
            return Err(Fatal(format!(
                "the children of main process {pid} could not be determined, so whether it runs {} is unknowable",
                binary.display()
            )));
        };
        children
            .into_iter()
            .find(|child| runs(*child))
            .ok_or_else(|| {
                Pending(format!(
                    "main process {pid} runs {} instead of {}",
                    host.process_exe(pid).map_or_else(
                        || "an unreadable executable".to_owned(),
                        |exe| exe.display().to_string()
                    ),
                    binary.display()
                ))
            })?
    };
    let since = host
        .now()
        .duration_since(started)
        .unwrap_or_default()
        .as_secs();
    match service.kind {
        Kind::Bridge => {
            let state_dir = service
                .bridge_state
                .as_ref()
                .ok_or_else(|| Fatal("no --bridge-state".into()))?;
            let mut args = vec![
                "--registry".to_owned(),
                service.registry.to_string_lossy().into_owned(),
            ];
            if let Some(herdr) = option_value(&service.args, "herdr-bin") {
                // This check runs from discovery's own directory, not
                // the unit's, so a Herdr path with a directory in it
                // names the one the bridge probed through. A bare name
                // stays a PATH lookup.
                let herdr = if herdr.contains('/') {
                    resolve_against(&service.directory, &herdr)
                        .to_string_lossy()
                        .into_owned()
                } else {
                    herdr
                };
                args.extend(["--herdr-bin".to_owned(), herdr]);
            }
            args.extend([
                "chat".to_owned(),
                "health".to_owned(),
                "--bridge-state".to_owned(),
                state_dir.to_string_lossy().into_owned(),
                "--json".to_owned(),
            ]);
            let (code, output) = host
                .run(health_binary, &args, environment)
                .map_err(Pending)?;
            let report: Value = serde_json::from_str(&output)
                .map_err(|_| Pending(format!("chat health exited {code} without a JSON report")))?;
            let verdict = report["verdict"]
                .as_str()
                .unwrap_or("?")
                .to_ascii_uppercase();
            if code == 1 || verdict == "DOWN" || verdict == "STALLED" {
                return Err(Pending(format!(
                    "chat health says {verdict}: {}",
                    if verdict == "STALLED" {
                        &report["problems"]["stalled"]
                    } else {
                        &report["problems"]["down"]
                    }
                )));
            }
            if report["service"]["pid"].as_u64() != Some(u64::from(pid)) {
                return Err(Pending(format!(
                    "chat health sees service {} instead of process {pid}",
                    report["service"]["pid"]
                )));
            }
            // The bridge must have started the plugin home it was given.
            if let Some((_, home)) = environment
                .iter()
                .find(|(name, _)| name == crate::plugins::AGENTCTL_HOME_ENV)
            {
                let seen = host.process_environ(pid).and_then(|variables| {
                    variables
                        .into_iter()
                        .find(|(name, _)| name == crate::plugins::AGENTCTL_HOME_ENV)
                        .map(|(_, value)| value)
                });
                if seen.as_deref() != Some(home.as_str()) {
                    return Err(Fatal(format!(
                        "process {pid} runs with AGENTCTL_HOME {} instead of {home}",
                        seen.as_deref().unwrap_or("(unset or unreadable)")
                    )));
                }
            }
            // Both ages are whole seconds rounded down, so `<` proves the item came after the
            // restart, where `<=` would accept one from the second before it.
            match report["event_stream"]["last_item_age_seconds"].as_u64() {
                Some(age) if age < since => Ok(format!(
                    "chat health {verdict}, event stream {age} s old"
                )),
                Some(age) => Err(Pending(format!(
                    "chat health {verdict}, but the event stream's last item is {age} s old, from before the restart {since} s ago"
                ))),
                None => Err(Pending(format!("chat health {verdict}, event stream has delivered nothing yet"))),
            }
        }
        Kind::Watcher => {
            let directory = service
                .state_dir
                .as_ref()
                .ok_or_else(|| Fatal("no state directory".into()))?;
            let path = directory.join("agent-watch.json");
            let completed = host
                .read_file(&path)
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|report| {
                    report["checked_at"].as_f64().unwrap_or(0.0) >= unix_seconds(started)
                })
                .map(|report| {
                    format!(
                        "health proof completed-pass: watch pass completed ({} agents)",
                        report["agents"]
                    )
                });
            if let Some(detail) = completed {
                Ok(detail)
            } else {
                match progress_proof(host, directory, started, progress) {
                    Ok(detail) => Ok(detail),
                    Err(why) => Err(Pending(format!(
                        "no watch pass has completed since the restart; {why}"
                    ))),
                }
            }
        }
        Kind::Watch => {
            let directory = service
                .state_dir
                .as_ref()
                .ok_or_else(|| Fatal("no state directory".into()))?;
            let path = directory.join("health.json");
            let completed = host
                .read_file(&path)
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|report| {
                    report["checked_at"].as_f64().unwrap_or(0.0) >= unix_seconds(started)
                });
            if completed.is_some() {
                Ok("health proof completed-pass: watch health pass completed".to_owned())
            } else {
                match progress_proof(host, directory, started, progress) {
                    Ok(detail) => Ok(detail),
                    Err(why) => Err(Pending(format!(
                        "no watch health pass has completed since the restart; {why}"
                    ))),
                }
            }
        }
        Kind::Restore => Ok("active on the new binary".to_owned()),
        Kind::Headless => {
            let directory = service
                .agent_directory()
                .ok_or_else(|| Fatal("no agent name".into()))?;
            let socket = crate::headless::control::socket_path(&directory);
            let status = host.headless_status(&socket).map_err(Pending)?;
            if status["ok"] != true {
                return Err(Pending(format!(
                    "the wrapper refused status: {}",
                    status["error"]
                )));
            }
            if status["wrapper_pid"].as_u64() != Some(u64::from(pid)) {
                return Err(Pending(format!(
                    "the control socket answers from process {} instead of {pid}",
                    status["wrapper_pid"]
                )));
            }
            Ok(format!(
                "wrapper answers ({})",
                status["status"].as_str().unwrap_or("?")
            ))
        }
    }
}

/// The value of a long option in agentctl arguments.
fn option_value(args: &[String], name: &str) -> Option<String> {
    let flag = format!("--{name}");
    let prefix = format!("--{name}=");
    let mut iter = args.iter();
    while let Some(word) = iter.next() {
        if *word == flag {
            return iter.next().cloned();
        }
        if let Some(value) = word.strip_prefix(&prefix) {
            return Some(value.to_owned());
        }
    }
    None
}

/// The environment a health check runs with: the unit's, with the intended changes.
fn check_environment(
    service: &Service,
    changes: &[(String, Option<String>, String)],
) -> Vec<(String, String)> {
    let mut environment = service.environment.clone();
    for (name, _, value) in changes {
        environment.retain(|(existing, _)| existing != name);
        environment.push((name.clone(), value.clone()));
    }
    environment
}

/// One service's line in the report.
fn row(plan_or_service: &Service, snapshot: &Snapshot, host: &dyn Host) -> Value {
    json!({
        "unit": plan_or_service.unit,
        "kind": plan_or_service.kind.label(),
        "old": {
            "binary": plan_or_service.binary,
            "commit": host.binary_commit(&plan_or_service.binary),
            "plugin_home": plan_or_service.plugin_home(),
        },
        "new": {
            "binary": snapshot.agentctl(),
            "commit": snapshot.commit,
            "plugin_home": (plan_or_service.kind == Kind::Bridge).then(|| snapshot.home()),
        },
    })
}

/// Where this run's rollback material goes.
pub struct RunDirectory {
    path: PathBuf,
}

impl RunDirectory {
    fn create(parent: &Path, snapshot: &Snapshot, now: SystemTime) -> Result<Self, String> {
        let seconds = now
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let stamp = crate::chat_runtime::utc_timestamp(seconds * 1000).replace([':', '-'], "");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
        let path = parent.join(format!("{stamp}-{}", &snapshot.commit[..12]));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let directory = Self { path };
        directory.append(
            "ROLLBACK.sh",
            &format!(
                "#!/bin/sh\n# Rollback commands written by `agentctl services refresh` onto snapshot {}.\n\
                 # Each unit's commands were written before that unit was changed; run the blocks for\n\
                 # the units you want back, newest last. Each unit's definition before the change is\n\
                 # beside this file as UNIT.before.\n",
                snapshot.commit
            ),
        )?;
        let _ = fs::set_permissions(
            directory.path.join("ROLLBACK.sh"),
            fs::Permissions::from_mode(0o700),
        );
        Ok(directory)
    }

    fn append(&self, name: &str, text: &str) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let path = self.path.join(name);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.path.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The notify summaries for one refresh entry (#3010), kept beside
/// the local report rather than in it. A missing summary means the
/// entry's own reason or error carries no unit values.
#[derive(Default)]
pub(crate) struct NotifyDetails {
    pub(crate) detail: Option<String>,
    pub(crate) rollback: Option<String>,
}

/// Outcome of a whole refresh.
pub struct RefreshReport {
    /// The JSON report.
    pub document: Value,
    /// The text report.
    pub text: String,
    /// 0: every selected service runs the snapshot and is healthy (or was already current);
    /// 1: a service failed its change or check and was rolled back, and the rest were left
    /// alone; 4: a rollback failed too, so a service may be down.
    pub exit_code: i32,
    /// Notify summaries by unit (#3010). The document and the
    /// `report.json` on disk keep the full local detail.
    pub(crate) notify_details: BTreeMap<String, NotifyDetails>,
}

/// Why no new refresh of `service` may start now (#3075), when a
/// deferral check is configured and says so.
fn deferral(
    options: &RefreshOptions,
    host: &dyn Host,
    service: &Service,
) -> Result<Option<String>, String> {
    match &options.defer_check {
        Some(check) => check(host, service),
        None => Ok(None),
    }
}

/// Why refresh will not move a cross-team restore unit (#3109):
/// it restores a team that deploys from its own pin, or the teams
/// it restores cannot be proved from its teams file now. Turnover's
/// fresh pin check normally pins the first case by name before this
/// runs; this is the backstop for a direct refresh and for a marker
/// or teams-file edit landing inside a group.
fn cross_team_refusal(host: &dyn Host, service: &Service) -> Option<String> {
    let unit = service.restore_teams.as_ref()?;
    let registries = match unit.registries(host) {
        Ok(registries) => registries,
        Err(error) => {
            return Some(format!(
                "it restores every team its command names, but those teams cannot be proved: {error}; refresh will not choose the binary that restores them"
            ))
        }
    };
    for registry in &registries {
        let registry = super::discover::registry_identity(registry);
        match super::pinned::marker_reason(&registry) {
            Ok(Some(_)) => {
                return Some(format!(
                    "it restores {}, which deploys from its committed submodule pin ({}); one refresh will not choose the binary that restores a pinned team at boot",
                    registry.display(),
                    super::pinned::marker_path(&registry).display()
                ))
            }
            Ok(None) => {}
            Err(error) => return Some(error),
        }
    }
    None
}

/// Run `services refresh`.
pub fn refresh(
    host: &dyn Host,
    services: &[Service],
    options: &RefreshOptions,
) -> Result<RefreshReport, String> {
    let snapshot = &options.snapshot;
    let selected: Vec<&Service> = services
        .iter()
        .filter(|service| {
            options.only.is_empty()
                || options
                    .only
                    .iter()
                    .any(|only| service.unit == *only || service.unit == format!("{only}.service"))
        })
        .collect();
    for only in &options.only {
        if !selected
            .iter()
            .any(|service| service.unit == *only || service.unit == format!("{only}.service"))
        {
            return Err(format!(
                "--only {only}: no service of this registry has that unit name"
            ));
        }
    }
    // Watchers first and headless wrappers last: a failure stops the run before the services
    // whose restart costs most.
    let mut ordered = selected;
    ordered.sort_by_key(|service| match service.kind {
        Kind::Watcher | Kind::Watch => 0,
        Kind::Restore => 1,
        Kind::Bridge => 2,
        Kind::Headless => 3,
    });
    let mut rows = Vec::new();
    let mut text = String::new();
    let mut exit_code = 0;
    let mut run: Option<RunDirectory> = None;
    let mut stopped = false;
    let mut notify_details: BTreeMap<String, NotifyDetails> = BTreeMap::new();
    for service in ordered {
        let mut entry = row(service, snapshot, host);
        if let Some(outbound) = options.outbound_moves.get(&service.unit) {
            entry["outbound_helper"] = json!({
                "bridge_state": outbound.bridge_state,
                "old": outbound.old,
                "new": outbound.new,
                "rollback": outbound.rollback,
            });
        }
        let label = format!("{} ({})", service.unit, service.kind.label());
        let old = format!(
            "{} {}",
            entry["old"]["commit"]
                .as_str()
                .map_or("unknown", |commit| &commit[..8]),
            service.binary.display()
        );
        let new = format!("{} {}", snapshot.short(), snapshot.agentctl().display());
        let interrupted = options
            .interrupted
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst));
        if stopped || interrupted {
            entry["action"] = json!("not-attempted");
            if interrupted && !stopped {
                exit_code = exit_code.max(1);
                entry["reason"] = json!(INTERRUPTED);
                text.push_str(&format!("{label}: not attempted: {INTERRUPTED}\n"));
            } else {
                entry["reason"] = json!("not attempted after the failure above");
                text.push_str(&format!("{label}: not attempted after the failure above\n"));
            }
            stopped = true;
            rows.push(entry);
            continue;
        }
        // #3075: a window that opened while an earlier service was in
        // hand starts nothing new, this service's planning included.
        // Skipped, not failed: turnover names the deferral and leaves
        // the work for its next run.
        if let Some(reason) = deferral(options, host, service)? {
            entry["action"] = json!("skipped");
            entry["reason"] = json!(reason);
            text.push_str(&format!("{label}: skipped: {reason}\n"));
            rows.push(entry);
            continue;
        }
        // #2120: re-read the pin files immediately before any action on
        // this service (drop-in rewrite, start, restart). A pin written
        // after planning — while an earlier service was refreshing —
        // skips this service untouched.
        if let Some(pin_check) = &options.pin_check {
            if let Some(reason) = pin_check(host, service)? {
                entry["action"] = json!("skipped");
                entry["reason"] = json!(format!("pinned: {reason}"));
                text.push_str(&format!("{label}: skipped, pinned: {reason}\n"));
                rows.push(entry);
                continue;
            }
        }
        // An inactive restore oneshot is still moved: its binary is updated
        // for the next boot without starting it (#1179 turnover).
        let inactive_oneshot = service.kind == Kind::Restore
            && !matches!(service.state.active_state.as_str(), "active" | "reloading");
        if !matches!(service.state.active_state.as_str(), "active" | "reloading")
            && !inactive_oneshot
        {
            entry["action"] = json!("skipped");
            entry["reason"] = json!(format!(
                "the unit is {}, not active",
                service.state.active_state
            ));
            text.push_str(&format!(
                "{label}: skipped, the unit is {}\n",
                service.state.active_state
            ));
            rows.push(entry);
            continue;
        }
        if let Some(reason) = cross_team_refusal(host, service) {
            entry["action"] = json!("refused");
            entry["reason"] = json!(reason);
            text.push_str(&format!("{label}: refused: {reason}\n"));
            exit_code = exit_code.max(1);
            rows.push(entry);
            continue;
        }
        let mut planned = plan(
            service,
            snapshot,
            &options.drop_in_dir,
            &options.links_dir,
            false,
        );
        // #3109: a current definition is not a current daemon. A
        // crash between a link swap and its restart leaves the unit
        // naming this snapshot while the process still runs the old
        // one, and every rerun used to call that current without a
        // restart or a health check. The process decides: a stale
        // or deleted executable plans the restart through the
        // normal gates below, and a process that cannot be proved
        // refuses by name. A bridge's plugin home is process state
        // on the same terms, since a drop-in edit plus a reload can
        // leave the executable current while the process still
        // starts the old plugin. That drift also marks the process
        // stale when a move was already planned, so the health
        // check below judges the old bridge as itself instead of
        // refusing the restart that fixes it. An unproved home —
        // an unreadable environment, or one naming neither
        // `AGENTCTL_HOME` nor `HOME` — blocks only the current
        // claim, never a move that's already due: a scrubbed
        // bridge is health-checked as itself and the move sets
        // `AGENTCTL_HOME` for the new process to prove, while an
        // unreadable environment behind a definition that names
        // a home still fails that preflight. An inactive restore
        // oneshot has no process, so its definition is still the
        // whole proof.
        let mut stale_process: Option<(u32, PathBuf)> = None;
        if planned.is_ok() && !inactive_oneshot {
            let current = matches!(planned, Ok(None));
            match super::running_process(host, service) {
                Ok(Some((pid, exe))) => {
                    let plugin = super::running_plugin_home(host, service, pid);
                    let executable_current = !exe.to_string_lossy().ends_with(" (deleted)")
                        && same_file(&exe, &snapshot.agentctl());
                    let plugin_error = match &plugin {
                        Some(Err(error)) => Some(error.clone()),
                        _ => None,
                    };
                    if current
                        && executable_current
                        && plugin_error.is_some()
                        && !options.outbound_moves.contains_key(&service.unit)
                    {
                        let error = plugin_error.as_deref().expect("checked above");
                        planned = Err(format!("{error}, so it cannot count as current").into());
                    } else {
                        let running_home = match plugin {
                            Some(Ok(home)) => Some(home),
                            _ => None,
                        };
                        let plugin_drift = running_home.as_ref().is_some_and(|home| {
                            !service
                                .run_plugin_home()
                                .is_some_and(|definition| same_file(home, &definition))
                        });
                        if current && executable_current && !plugin_drift && plugin_error.is_none()
                        {
                            // A helper move restarts a current bridge
                            // too (#3109): the running process sealed
                            // the old helper, so rewriting bridge.json
                            // without a restart would claim a helper
                            // nothing loads.
                            if options.force || options.outbound_moves.contains_key(&service.unit) {
                                planned = plan(
                                    service,
                                    snapshot,
                                    &options.drop_in_dir,
                                    &options.links_dir,
                                    true,
                                );
                            }
                        } else if current || plugin_drift || plugin_error.is_some() {
                            entry["stale_process"] = json!({
                                "pid": pid,
                                "binary": exe,
                                "plugin_home": running_home,
                                "plugin_home_error": plugin_error,
                            });
                            stale_process = Some((pid, strip_deleted(exe)));
                            if current {
                                planned = plan(
                                    service,
                                    snapshot,
                                    &options.drop_in_dir,
                                    &options.links_dir,
                                    true,
                                );
                            }
                        }
                    }
                }
                Ok(None) if current => {
                    planned = Err(format!(
                        "its definition names this snapshot, but the unit is {} with no main process, so nothing proves a daemon runs it",
                        service.state.active_state
                    )
                    .into());
                }
                Err(error) if current => {
                    planned = Err(format!(
                        "its definition names this snapshot, but {error}, so it cannot count as current"
                    )
                    .into());
                }
                Ok(None) | Err(_) => {}
            }
        }
        if matches!(planned, Ok(None)) && inactive_oneshot && options.force {
            planned = plan(
                service,
                snapshot,
                &options.drop_in_dir,
                &options.links_dir,
                true,
            );
        }
        let plan = match planned {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                entry["action"] = json!("current");
                text.push_str(&format!("{label}: already on {new}\n"));
                rows.push(entry);
                continue;
            }
            Err(reason) => {
                entry["action"] = json!("refused");
                entry["reason"] = json!(reason.local());
                text.push_str(&format!("{label}: refused: {reason}\n"));
                notify_details.insert(
                    service.unit.clone(),
                    NotifyDetails {
                        detail: Some(reason.notify().to_owned()),
                        rollback: None,
                    },
                );
                exit_code = exit_code.max(1);
                rows.push(entry);
                continue;
            }
        };
        entry["environment"] = json!(plan
            .environment
            .iter()
            .map(|(name, old, new)| json!({"name": name, "old": old, "new": new}))
            .collect::<Vec<_>>());
        entry["new_exec_start"] = json!(plan.new_exec.argv);
        entry["form"] = json!(form(&plan));
        if let Method::DropIn { link, .. } = &plan.method {
            entry["link"] = json!({
                "path": link.path,
                "old_target": link.previous,
                "new_target": link.target,
            });
        }
        // #2441: a unit-file move reloads only when its drop-in must change or systemd already
        // reports NeedDaemonReload=yes, read now. Without allow_reload such a move is skipped before
        // anything is written (fail closed): no drop-in systemd has not loaded is ever left
        // for the next unrelated reload to apply.
        let needs_reload = match &plan.method {
            Method::Transient { .. } => None,
            Method::DropIn { .. } => match need_daemon_reload(host, &service.unit) {
                Ok(need) => reload_needed(&plan, need),
                Err(error) => Some(format!(
                    "{NEEDS_RELOAD} unknown: cannot read NeedDaemonReload: {error}"
                )),
            },
        };
        if !options.allow_reload {
            if let Some(reason) = needs_reload {
                entry["action"] = json!("skipped");
                entry["reason"] = json!(reason);
                let dry = if options.dry_run { " (dry run)" } else { "" };
                text.push_str(&format!("{label}: skipped{dry}: {reason}\n"));
                rows.push(entry);
                continue;
            }
        }
        let reload = needs_reload.is_some();
        entry["reload"] = json!(if reload { "daemon-reload" } else { "none" });
        if options.dry_run {
            entry["action"] = json!("would-refresh");
            let commands = plan_commands(&plan, reload, options.outbound_moves.get(&service.unit));
            entry["commands"] = json!(commands);
            text.push_str(&format!("{label}: {old} -> {new} (dry run)\n"));
            for command in commands {
                text.push_str(&format!("    {command}\n"));
            }
            rows.push(entry);
            continue;
        }
        // #3075: planning took time too; judge the window again before
        // anything is applied, an inactive oneshot's update included.
        if let Some(reason) = deferral(options, host, service)? {
            entry["action"] = json!("skipped");
            entry["reason"] = json!(reason);
            text.push_str(&format!("{label}: skipped: {reason}\n"));
            rows.push(entry);
            continue;
        }
        if inactive_oneshot {
            if run.is_none() {
                run = Some(RunDirectory::create(
                    &options.refreshes_dir,
                    snapshot,
                    host.now(),
                )?);
            }
            let directory = run.as_ref().expect("created above");
            entry["rollback"] = json!(directory.path().join("ROLLBACK.sh"));
            match apply_inactive(host, &plan, directory, reload) {
                Ok(detail) => {
                    entry["action"] = json!("updated-inactive");
                    entry["health"] = json!(detail);
                    text.push_str(&format!("{label}: {old} -> {new}: {detail}\n"));
                }
                Err(error) => {
                    exit_code = exit_code.max(1);
                    stopped = true;
                    entry["action"] = json!("failed-unchanged");
                    entry["error"] = json!(error.local());
                    text.push_str(&format!("{label}: {old} -> {new} FAILED: {error}\n"));
                    notify_details.insert(
                        service.unit.clone(),
                        NotifyDetails {
                            detail: Some(error.notify().to_owned()),
                            rollback: None,
                        },
                    );
                }
            }
            rows.push(entry);
            continue;
        }
        if service.kind == Kind::Headless {
            if let Some(reason) = wait_for_idle_headless(host, service, options.headless_wait) {
                entry["action"] = json!("skipped");
                entry["reason"] = json!(reason);
                text.push_str(&format!("{label}: skipped: {reason}\n"));
                rows.push(entry);
                continue;
            }
        }
        // A stale process is health-checked as itself, executable
        // and environment alike: the definition already names the
        // new snapshot, so judging the old daemon against it would
        // refuse the restart that fixes it.
        let (running, environment) = match &stale_process {
            Some((pid, exe)) => (
                exe.clone(),
                host.process_environ(*pid)
                    .unwrap_or_else(|| service.environment.clone()),
            ),
            None => (service.binary.clone(), service.environment.clone()),
        };
        if let Err(reason) = preflight(host, service, &running, &environment, &snapshot.agentctl())
        {
            exit_code = exit_code.max(1);
            stopped = true;
            entry["action"] = json!("failed-unchanged");
            entry["error"] = json!(format!("not healthy before the refresh: {reason}"));
            text.push_str(&format!(
                "{label}: not healthy before the refresh, so it was left alone: {reason}\n"
            ));
            rows.push(entry);
            continue;
        }
        // #3075: a headless wait and a preflight can each carry a run
        // into the window, so the last word before the apply is the
        // window's.
        if let Some(reason) = deferral(options, host, service)? {
            entry["action"] = json!("skipped");
            entry["reason"] = json!(reason);
            text.push_str(&format!("{label}: skipped: {reason}\n"));
            rows.push(entry);
            continue;
        }
        if run.is_none() {
            run = Some(RunDirectory::create(
                &options.refreshes_dir,
                snapshot,
                host.now(),
            )?);
        }
        let directory = run.as_ref().expect("created above");
        entry["rollback"] = json!(directory.path().join("ROLLBACK.sh"));
        match apply(host, &plan, options, directory, reload) {
            Ok(detail) => {
                entry["action"] = json!("refreshed");
                entry["health"] = json!(detail);
                text.push_str(&format!("{label}: {old} -> {new}: healthy: {detail}\n"));
            }
            Err(Failure {
                error,
                rollback,
                changed,
            }) => {
                entry["error"] = json!(error.local());
                notify_details.insert(
                    service.unit.clone(),
                    NotifyDetails {
                        detail: Some(error.notify().to_owned()),
                        rollback: rollback
                            .as_ref()
                            .err()
                            .map(|error| error.notify().to_owned()),
                    },
                );
                if !changed {
                    stopped = true;
                    exit_code = exit_code.max(1);
                    entry["action"] = json!("failed-unchanged");
                    text.push_str(&format!(
                        "{label}: {old} -> {new} FAILED before any change: {error}\n"
                    ));
                    rows.push(entry);
                    continue;
                }
                match rollback {
                    Ok(detail) => {
                        // A completed rollback leaves the unit as it was:
                        // turnover continues with the remaining units
                        // (#1890); other callers keep stop-on-failure.
                        stopped = !options.continue_after_rollback;
                        exit_code = exit_code.max(1);
                        entry["action"] = json!("rolled-back");
                        entry["rollback_health"] = json!(detail);
                        text.push_str(&format!(
                            "{label}: {old} -> {new} FAILED: {error}\n    rolled back to {old}: {detail}\n"
                        ));
                    }
                    Err(rollback_error) => {
                        stopped = true;
                        exit_code = 4;
                        entry["action"] = json!("rollback-failed");
                        entry["rollback_error"] = json!(rollback_error.local());
                        text.push_str(&format!(
                            "{label}: {old} -> {new} FAILED: {error}\n    ROLLBACK FAILED: {rollback_error}\n    run the commands in {} by hand\n",
                            directory.path().join("ROLLBACK.sh").display()
                        ));
                    }
                }
            }
        }
        rows.push(entry);
    }
    if rows.is_empty() {
        text.push_str("no services of this registry to refresh\n");
    }
    let document = json!({
        "schema": "agentctl-services-refresh/v1",
        "snapshot": {"commit": snapshot.commit, "path": snapshot.path},
        "dry_run": options.dry_run,
        "run_directory": run.as_ref().map(RunDirectory::path),
        "services": rows,
        "exit_code": exit_code,
    });
    if let Some(directory) = &run {
        // Services may have changed already: a report that cannot be saved is a warning, never a
        // reason to lose the outcome.
        let saved = serde_json::to_vec_pretty(&document)
            .map_err(|error| error.to_string())
            .and_then(|mut bytes| {
                bytes.push(b'\n');
                directory.write("report.json", &bytes)
            });
        if let Err(error) = saved {
            text.push_str(&format!("warning: report.json was not written: {error}\n"));
        }
        text.push_str(&format!(
            "rollback material: {}\n",
            directory.path().display()
        ));
    }
    Ok(RefreshReport {
        document,
        text,
        exit_code,
        notify_details,
    })
}

/// `None` once the headless agent is idle, else why it is skipped.
fn wait_for_idle_headless(host: &dyn Host, service: &Service, wait: Duration) -> Option<String> {
    let socket = crate::headless::control::socket_path(&service.agent_directory()?);
    let deadline = host.now() + wait;
    loop {
        match host.headless_status(&socket) {
            Ok(status) if status["busy"] != true => return None,
            Ok(_) if host.now() >= deadline => {
                return Some(format!(
                    "the agent is still in a turn after {} s; run refresh again when it is idle",
                    wait.as_secs()
                ))
            }
            Ok(_) => host.sleep(Duration::from_secs(5)),
            // A wrapper that does not answer has no turn to lose; the health check judges it.
            Err(_) => return None,
        }
    }
}

/// The shell commands a plan runs, for a dry run. A helper move
/// shows where it really lands (#3109): after a transient bridge
/// stops, and just before a unit-file bridge restarts.
fn plan_commands(plan: &Plan, reload: bool, outbound: Option<&OutboundMove>) -> Vec<String> {
    let unit = &plan.service.unit;
    let helper = outbound.map(|outbound| {
        format!(
            "point {} outbound helper at {}",
            outbound.bridge_state.join("bridge.json").display(),
            outbound.new.display()
        )
    });
    match &plan.method {
        Method::Transient { forward, check, .. } => {
            let mut commands = vec![
                format!("systemd-run --user {}", shell_line(check)),
                format!(
                    "systemctl --user stop {}",
                    shell_quote(&check_unit_name(unit))
                ),
                format!("systemctl --user stop {}", shell_quote(unit)),
                format!("systemctl --user reset-failed {}", shell_quote(unit)),
            ];
            commands.extend(helper);
            commands.push(format!("systemd-run --user {}", shell_line(forward)));
            commands
        }
        Method::DropIn {
            path,
            content,
            link,
            ..
        } => {
            let mut commands = Vec::new();
            if writes_drop_in(plan, reload) {
                commands.push(format!(
                    "write {} with ExecStart={}",
                    path.display(),
                    content
                        .lines()
                        .filter_map(|line| line.strip_prefix("ExecStart="))
                        .find(|value| !value.is_empty())
                        .unwrap_or("")
                ));
            } else {
                commands.push(format!(
                    "keep {} (already the link-form drop-in{})",
                    path.display(),
                    if reload {
                        ""
                    } else {
                        " and loaded: no write, no reload"
                    }
                ));
            }
            commands.push(link_command(&link.path, Some(&link.target)));
            if reload {
                commands.push("systemctl --user daemon-reload".to_owned());
            }
            commands.extend(helper);
            commands.push(format!("systemctl --user restart {}", shell_quote(unit)));
            commands
        }
    }
}

/// The shell command that points `link` at `target` atomically (a new link renamed over the
/// old one), or removes it when `target` is `None`.
fn link_command(link: &Path, target: Option<&Path>) -> String {
    let link_text = link.to_string_lossy();
    match target {
        Some(target) => {
            let temporary = format!("{link_text}.rollback-new");
            format!(
                "ln -sfn {} {temporary} && mv -Tf {temporary} {}",
                shell_quote(&target.to_string_lossy()),
                shell_quote(&link_text),
                temporary = shell_quote(&temporary)
            )
        }
        None => format!("rm -f {}", shell_quote(&link_text)),
    }
}

struct Failure {
    error: ReportedError,
    /// `Ok` with how the old service checks after the rollback; `Err` when the rollback failed.
    rollback: Result<String, ReportedError>,
    /// Whether the unit was touched before the failure.
    changed: bool,
}

/// The bridge's own state lock, held only while `bridge.json` is
/// read and rewritten (#3109). The running bridge and the chat
/// commands that amend its configuration take the same lock for
/// the same instant, so a grant landing during a deploy either
/// lands before the read and survives whole, or after the write.
/// Holding it across the restart would block the bridge that has
/// to prove itself, so nothing here does.
fn bridge_state_lock(outbound: &OutboundMove) -> Result<agent_queue::fsio::HeldLock, String> {
    let lock = crate::agent::open_private_lock(
        &outbound.bridge_state.join(".state.lock"),
        "chat state lock",
    )
    .map_err(|error| error.to_string())?;
    fs2::FileExt::lock_exclusive(&lock)
        .map_err(|error| format!("{}: {error}", outbound.bridge_state.display()))?;
    Ok(agent_queue::fsio::HeldLock::new(lock))
}

fn read_bridge_json(outbound: &OutboundMove) -> Result<(Vec<u8>, Value), String> {
    let path = outbound.bridge_state.join("bridge.json");
    // Without following links, and from the opened file (#3158):
    // a leaf swapped for a link since the census refuses here,
    // under the state lock, instead of letting the backup or the
    // write reach a document outside the proved state. The
    // atomic write renames over the name itself, so it cannot
    // follow a link planted after this read either.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?
        .file_type()
        .is_file()
    {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not JSON: {error}", path.display()))?;
    Ok((bytes, document))
}

fn bridge_helper(document: &Value) -> Option<&str> {
    document["config"]["outbound_command"]["executable"].as_str()
}

fn set_bridge_helper(
    document: &mut Value,
    outbound: &OutboundMove,
    helper: &Path,
) -> Result<(), String> {
    let path = outbound.bridge_state.join("bridge.json");
    if bridge_helper(document).is_none() {
        return Err(format!(
            "{} no longer configures an outbound helper; nothing was rewritten",
            path.display()
        ));
    }
    // One string changes. The arguments, the environment names,
    // the deadlines, and every key a newer build added stay as the
    // document held them, because this deploy owns the helper's
    // commit and nothing else about the bridge.
    document["config"]["outbound_command"]["executable"] = json!(helper);
    crate::agent::atomic_json(&path, document).map_err(|error| error.to_string())
}

/// Prove the helper about to be written still is the canonical
/// real file the census proved, read now: a snapshot pruned or replaced during
/// an earlier unit's refresh must not be written into a bridge.
fn reprove_helper(helper: &Path) -> Result<(), String> {
    let canonical = super::canonical_outbound_helper(helper)?;
    if canonical != helper {
        return Err(format!(
            "the outbound helper {} now resolves to {}, so it is no longer the canonical file the census proved",
            helper.display(),
            canonical.display()
        ));
    }
    Ok(())
}

/// Back `bridge.json` up before its unit changes (#3109): the exact
/// bytes as `UNIT.bridge.json.before`, and the same document
/// naming the rollback helper as `UNIT.bridge.json.rollback`,
/// which is what `ROLLBACK.sh` copies back. The two differ exactly
/// when the old spelling could not start a bridge, a team's
/// `current` link above all. A helper that changed since the
/// census refuses here, before the unit is touched, because the
/// census is the only proof of what this deploy owns.
fn record_outbound(
    outbound: &OutboundMove,
    unit: &str,
    directory: &RunDirectory,
) -> Result<(), String> {
    reprove_helper(&outbound.new)?;
    // Authority can be approved while earlier units move, so the
    // census's answer is checked again before the first write.
    match crate::chat_runtime::BridgeState::configuration_authority(&outbound.bridge_state) {
        Ok(None) => {}
        Ok(Some(authority)) => {
            return Err(format!(
                "{authority} pins bridge.json by digest, so its outbound helper was not moved; resolve it, then run the deploy again"
            ));
        }
        Err(error) => {
            return Err(format!(
                "whether bridge.json is pinned by digest cannot be proved: {error}; the helper was not moved"
            ));
        }
    }
    let _lock = bridge_state_lock(outbound)?;
    let (bytes, mut document) = read_bridge_json(outbound)?;
    if bridge_helper(&document) != outbound.old.to_str() {
        return Err(format!(
            "{} names outbound helper {} now, not the {} the census proved; the bridge was left alone, so run the deploy again",
            outbound.bridge_state.join("bridge.json").display(),
            bridge_helper(&document).unwrap_or("(none)"),
            outbound.old.display()
        ));
    }
    directory.write(&format!("{unit}.bridge.json.before"), &bytes)?;
    document["config"]["outbound_command"]["executable"] = json!(outbound.rollback);
    let mut rollback = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
    rollback.push(b'\n');
    directory.write(&format!("{unit}.bridge.json.rollback"), &rollback)
}

/// Point `bridge.json` at the pinned helper. The helper is checked
/// again under the state lock, so an edit since the backup stops
/// the move instead of being overwritten.
fn move_outbound(outbound: &OutboundMove) -> Result<(), String> {
    reprove_helper(&outbound.new)?;
    let _lock = bridge_state_lock(outbound)?;
    let (_, mut document) = read_bridge_json(outbound)?;
    match bridge_helper(&document) {
        Some(helper) if Some(helper) == outbound.new.to_str() => Ok(()),
        Some(helper) if Some(helper) == outbound.old.to_str() => {
            set_bridge_helper(&mut document, outbound, &outbound.new)
        }
        other => Err(format!(
            "{} names outbound helper {} now, not the {} the census proved",
            outbound.bridge_state.join("bridge.json").display(),
            other.unwrap_or("(none)"),
            outbound.old.display()
        )),
    }
}

/// Put the rollback helper back before the old unit starts again.
/// Only the spellings this deploy knows — the census's, the pin's,
/// and the rollback's own — may be replaced; a third one is
/// somebody else's edit during the refresh, and clobbering it to
/// complete a rollback would lose it silently, so the rollback
/// fails by name and `ROLLBACK.sh` stays the operator's path. The
/// rest of the document is read fresh, so an edit that landed
/// during a long health check survives the rollback.
fn restore_outbound(outbound: &OutboundMove) -> Result<(), String> {
    reprove_helper(&outbound.rollback)?;
    let _lock = bridge_state_lock(outbound)?;
    let (_, mut document) = read_bridge_json(outbound)?;
    let known = [
        outbound.old.to_str(),
        outbound.new.to_str(),
        outbound.rollback.to_str(),
    ];
    if !known.contains(&bridge_helper(&document)) {
        return Err(format!(
            "{} names outbound helper {} now, which this deploy never wrote; it was left as it stands",
            outbound.bridge_state.join("bridge.json").display(),
            bridge_helper(&document).unwrap_or("(none)")
        ));
    }
    if bridge_helper(&document) == outbound.rollback.to_str() {
        return Ok(());
    }
    set_bridge_helper(&mut document, outbound, &outbound.rollback)
}

/// The rollback commands for one service. `restart` is false for an inactive oneshot.
/// A helper move's prepared `bridge.json` goes back before the old
/// unit starts or restarts (#3109), so the emergency path never
/// starts a bridge on a helper spelling its runtime refuses.
fn rollback_block(
    plan: &Plan,
    directory: &RunDirectory,
    reload: bool,
    restart: bool,
    outbound: Option<&OutboundMove>,
) -> Result<String, String> {
    let unit = &plan.service.unit;
    let mut block = format!("\n# {unit}: back to {}\n", plan.service.binary.display());
    let helper = outbound.map(|outbound| {
        format!(
            // --remove-destination: a linked leaf planted since
            // the run is replaced, never written through (#3158).
            "cp --remove-destination {} {}\n",
            shell_quote(
                &directory
                    .path()
                    .join(format!("{unit}.bridge.json.rollback"))
                    .to_string_lossy()
            ),
            shell_quote(&outbound.bridge_state.join("bridge.json").to_string_lossy())
        )
    });
    match &plan.method {
        Method::Transient { rollback, .. } => {
            block.push_str(&format!(
                "systemctl --user stop {unit}\nsystemctl --user reset-failed {unit} || true\n",
                unit = shell_quote(unit)
            ));
            block.push_str(helper.as_deref().unwrap_or(""));
            block.push_str(&format!("systemd-run --user {}\n", shell_line(rollback)));
        }
        Method::DropIn {
            path,
            previous,
            link,
            ..
        } => {
            if writes_drop_in(plan, reload) {
                match previous {
                    Some(bytes) => {
                        let saved = format!("{unit}.previous-drop-in.conf");
                        directory.write(&saved, bytes)?;
                        block.push_str(&format!(
                            "cp {} {}\n",
                            shell_quote(&directory.path().join(saved).to_string_lossy()),
                            shell_quote(&path.to_string_lossy())
                        ));
                    }
                    None => {
                        block.push_str(&format!("rm -f {}\n", shell_quote(&path.to_string_lossy())))
                    }
                }
            }
            // #2441: the link goes back to what it pointed at (saved beside UNIT.before).
            let previous_link = link.previous.as_ref().map_or_else(
                || "none".to_owned(),
                |target| target.to_string_lossy().into_owned(),
            );
            directory.write(
                &format!("{unit}.previous-link"),
                format!("{previous_link}\n").as_bytes(),
            )?;
            block.push_str(&link_command(&link.path, link.previous.as_deref()));
            block.push('\n');
            if reload {
                block.push_str("systemctl --user daemon-reload\n");
            } else {
                block.push_str("# no daemon-reload: the drop-in was not changed\n");
            }
            block.push_str(helper.as_deref().unwrap_or(""));
            if restart {
                block.push_str(&format!("systemctl --user restart {}\n", shell_quote(unit)));
            }
        }
    }
    Ok(block)
}

/// Move an inactive restore oneshot onto the snapshot without starting
/// it: back up, point its services link at the snapshot (writing the
/// link-form drop-in and reloading first only when `reload`), and read
/// the definition back. A transient oneshot has no definition to update
/// while stopped, so it is refused unchanged.
fn apply_inactive(
    host: &dyn Host,
    plan: &Plan,
    directory: &RunDirectory,
    reload: bool,
) -> Result<String, ReportedError> {
    let service = &plan.service;
    match host.cat(&service.unit) {
        Ok(text) if text == service.text => {}
        Ok(_) => {
            return Err("the unit's definition changed since it was read; run refresh again".into())
        }
        Err(error) => return Err(error.into()),
    }
    let Method::DropIn {
        path,
        content,
        previous,
        expected_exec,
        link,
        ..
    } = &plan.method
    else {
        return Err(
            "a transient restore unit cannot be updated while inactive; refresh it by hand".into(),
        );
    };
    let write = writes_drop_in(plan, reload);
    if !reload {
        recheck_reload_free(host, &service.unit, path, content)?;
    }
    directory.write(&format!("{}.before", service.unit), service.text.as_bytes())?;
    directory.append(
        "ROLLBACK.sh",
        &rollback_block(plan, directory, reload, false, None)?,
    )?;
    let changed = (|| -> Result<(), ReportedError> {
        if write {
            write_drop_in(path, content)?;
        }
        swap_link(&link.path, Some(&link.target))?;
        if reload {
            host.daemon_reload()?;
        }
        let what = if reload {
            "after the reload the"
        } else {
            "the loaded"
        };
        loaded_exec_is(host, &service.unit, expected_exec, what)
    })();
    if let Err(error) = changed {
        let restored = restore_files(path, previous.as_deref(), link, write).and_then(|()| {
            if reload {
                host.daemon_reload()
            } else {
                Ok(())
            }
        });
        return Err(match restored {
            Ok(()) => error,
            Err(restore_error) => error.map_both(|error| {
                format!("{error}; restoring the old drop-in and link failed: {restore_error}")
            }),
        });
    }
    Ok(if reload {
        "binary updated for its next run; the unit was not started".to_owned()
    } else {
        "binary updated for its next run by repointing its link, no daemon-reload; the unit was not started".to_owned()
    })
}

/// Before a reload-free move changes anything (#2441): the drop-in the plan names must still be on
/// disk and systemd must still report `NeedDaemonReload=no`, read now.
fn recheck_reload_free(
    host: &dyn Host,
    unit: &str,
    path: &Path,
    content: &str,
) -> Result<(), String> {
    if fs::read(path).ok().as_deref() != Some(content.as_bytes()) {
        return Err(format!(
            "{NEEDS_RELOAD}: its drop-in {} changed since planning; nothing was changed",
            path.display()
        ));
    }
    if need_daemon_reload(host, unit)? {
        return Err(format!(
            "{NEEDS_RELOAD}: systemd reports NeedDaemonReload=yes for it since planning; \
             nothing was changed"
        ));
    }
    Ok(())
}

fn write_drop_in(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().ok_or("drop-in path has no directory")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(parent)
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    write_atomically(path, content.as_bytes())
}

/// Fsync a path's parent directory, so a rename or removal in it
/// survives the power loss the atomic rename alone does not (#3109).
pub(crate) fn sync_parent(path: &Path) -> Result<(), String> {
    let parent = path.parent().ok_or("the path has no directory")?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("{}: {error}", parent.display()))
}

/// Point the services link `link` at `target` atomically: a new link renamed over the old one
/// (#2441), with the parent directory fsynced. `None` removes the link.
pub(crate) fn swap_link(link: &Path, target: Option<&Path>) -> Result<(), String> {
    let Some(target) = target else {
        return match fs::remove_file(link) {
            Ok(()) => sync_parent(link),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("{}: {error}", link.display())),
        };
    };
    let parent = link.parent().ok_or("services link path has no directory")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|error| format!("{}: {error}", parent.display()))?;
    let name = link
        .file_name()
        .ok_or("services link path has no name")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.new.{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    std::os::unix::fs::symlink(target, &temporary)
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    fs::rename(&temporary, link).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("{}: {error}", link.display())
    })?;
    sync_parent(link)
}

/// Put back the drop-in (only when `wrote`) and the services link as they were.
fn restore_files(
    path: &Path,
    previous: Option<&[u8]>,
    link: &LinkSwap,
    wrote: bool,
) -> Result<(), String> {
    if wrote {
        match previous {
            Some(bytes) => write_atomically(path, bytes)?,
            None => match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            },
        }
    }
    swap_link(&link.path, link.previous.as_deref())
}

/// Check that the unit's `ExecStart` as `systemctl cat` shows it is exactly `expected`; `what`
/// starts the error ("after the reload the", "the loaded").
fn loaded_exec_is(
    host: &dyn Host,
    unit: &str,
    expected: &[String],
    what: &str,
) -> Result<(), ReportedError> {
    let text = host.cat(unit)?;
    let parsed = UnitText::parse(&text);
    let commands = parsed.effective("Service", "ExecStart");
    let exec = commands
        .last()
        .map(|value| ExecCommand::parse(value))
        .transpose()?;
    if commands.len() == 1 && exec.as_ref().map(|exec| exec.argv.as_slice()) == Some(expected) {
        Ok(())
    } else {
        Err(format!(
            "{what} unit's ExecStart is not the planned one (is another drop-in sorted after {DROP_IN}?)"
        )
        .into())
    }
}

/// A `systemd-run` failure (#3010). Its arguments carry the whole
/// unit definition and its output may echo a property, so the output
/// stays in the local report and notify gets only what failed.
fn systemd_run_failed(local: String, notify: &str) -> ReportedError {
    ReportedError::new(
        local,
        format!("{notify} (command output in the local report)"),
    )
}

/// Change one service, check it, and roll it back on failure.
fn apply(
    host: &dyn Host,
    plan: &Plan,
    options: &RefreshOptions,
    directory: &RunDirectory,
    reload: bool,
) -> Result<String, Failure> {
    let early = |error: ReportedError| Failure {
        error,
        rollback: Ok("nothing was changed".to_owned()),
        changed: false,
    };
    let service = &plan.service;
    // The plan was made from the definition read at discovery; a unit changed since is refused.
    match host.cat(&service.unit) {
        Ok(text) if text == service.text => {}
        Ok(_) => {
            return Err(early(
                "the unit's definition changed since it was read; run refresh again".into(),
            ))
        }
        Err(error) => return Err(early(error.into())),
    }
    let outbound = options.outbound_moves.get(&service.unit);
    // Back up and write the rollback commands just before the first change.
    // A helper that changed since the census refuses in the backup,
    // before the unit is touched (#3109).
    let record = || -> Result<(), String> {
        if let Some(outbound) = outbound {
            record_outbound(outbound, &service.unit, directory)?;
        }
        directory.write(&format!("{}.before", service.unit), service.text.as_bytes())?;
        directory.append(
            "ROLLBACK.sh",
            &rollback_block(plan, directory, reload, true, outbound)?,
        )
    };
    // One rollback for the unit and its helper: the helper goes back
    // first, so the old bridge never starts on a spelling its
    // runtime refuses, and the unit is still restored when the
    // helper cannot be, with both outcomes named.
    let rollback_with_helper =
        |restore_unit: &dyn Fn() -> Result<String, ReportedError>| -> Result<String, ReportedError> {
            let helper = outbound.map(restore_outbound).transpose();
            let unit = restore_unit();
            match (helper, unit) {
                (Ok(_), unit) => unit,
                (Err(helper), Ok(detail)) => Err(format!(
                    "the unit was restored ({detail}), but its outbound helper was not: {helper}"
                )
                .into()),
                (Err(helper), Err(unit)) => Err(unit.map_both(|unit| {
                    format!("{unit}; its outbound helper was not restored either: {helper}")
                })),
            }
        };
    let timeout = health_timeout(service, options);
    let new_environment = check_environment(service, &plan.environment);
    let old_environment = service.environment.clone();
    let outcome = match &plan.method {
        Method::Transient {
            forward,
            rollback,
            check,
            expected,
            original,
        } => {
            check_replay(host, &service.unit, check, expected, &new_exec_argv(plan))
                .map_err(early)?;
            record().map_err(|error| early(error.into()))?;
            let restore = || {
                rollback_with_helper(&|| {
                    restore_transient(
                        host,
                        service,
                        rollback,
                        original,
                        &options.snapshot.agentctl(),
                        &old_environment,
                        timeout,
                    )
                })
            };
            let began = host.now();
            host.stop(&service.unit).map_err(|error| Failure {
                rollback: restore(),
                error: format!("stopping the old unit failed: {error}").into(),
                changed: true,
            })?;
            host.reset_failed(&service.unit);
            // The bridge is stopped, so its helper moves now and the
            // new process seals the pinned file at startup (#3109).
            let outcome = wait_unloaded(host, &service.unit)
                .map_err(ReportedError::from)
                .and_then(|()| {
                    outbound
                        .map(move_outbound)
                        .transpose()
                        .map(|_| ())
                        .map_err(ReportedError::from)
                })
                .and_then(|()| {
                    host.systemd_run(forward).map_err(|error| {
                        systemd_run_failed(error, "systemd-run failed to start the refreshed unit")
                    })
                })
                .and_then(|()| {
                    let text = host.cat(&service.unit)?;
                    let actual = definition(&UnitText::parse(&text), true)?;
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(difference_error(
                            "the new unit's definition differs from the planned one",
                            expected,
                            &actual,
                        ))
                    }
                })
                .and_then(|()| {
                    health_after_stop(
                        host,
                        service,
                        &options.snapshot.agentctl(),
                        &options.snapshot.agentctl(),
                        &new_environment,
                        began,
                        timeout,
                    )
                    .map_err(ReportedError::from)
                });
            outcome.map_err(|error| Failure {
                rollback: restore(),
                error,
                changed: true,
            })
        }
        Method::DropIn {
            path,
            content,
            previous,
            expected_exec,
            link,
            ..
        } => {
            let write = writes_drop_in(plan, reload);
            let restore = || {
                rollback_with_helper(&|| {
                    restore_drop_in(
                        host,
                        service,
                        path,
                        previous.as_deref(),
                        link,
                        write,
                        reload,
                        &options.snapshot.agentctl(),
                        &old_environment,
                        timeout,
                    )
                })
            };
            if !reload {
                // #2441: checked at planning; checked again now, before the first change.
                recheck_reload_free(host, &service.unit, path, content)
                    .map_err(|error| early(error.into()))?;
            }
            record().map_err(|error| early(error.into()))?;
            let change = || -> Result<(), String> {
                if write {
                    write_drop_in(path, content)?;
                }
                swap_link(&link.path, Some(&link.target))
            };
            change().map_err(|error| Failure {
                rollback: restore(),
                error: error.into(),
                changed: true,
            })?;
            let began = host.now();
            let configured = if reload {
                host.daemon_reload()
                    .map_err(ReportedError::from)
                    .and_then(|()| {
                        loaded_exec_is(host, &service.unit, expected_exec, "after the reload the")
                    })
            } else {
                loaded_exec_is(host, &service.unit, expected_exec, "the loaded")
            };
            // The helper moves last, just before the restart (#3109):
            // a failed drop-in, link swap, reload, or loaded check
            // leaves bridge.json exactly as it stood, and the running
            // bridge sealed its old helper, so the instant between
            // this write and the restart is the whole exposure. The
            // new process then seals the pinned file, which is what
            // the health check below proves by the bridge starting.
            let outcome = configured
                .and_then(|()| {
                    outbound
                        .map(move_outbound)
                        .transpose()
                        .map(|_| ())
                        .map_err(ReportedError::from)
                })
                .and_then(|()| host.restart(&service.unit).map_err(ReportedError::from))
                .and_then(|()| {
                    health_after_stop(
                        host,
                        service,
                        &options.snapshot.agentctl(),
                        &options.snapshot.agentctl(),
                        &new_environment,
                        began,
                        timeout,
                    )
                    .map_err(ReportedError::from)
                })
                .and_then(|detail| {
                    // #2441: a reload-free move must leave nothing pending for the next reload.
                    if !reload && need_daemon_reload(host, &service.unit)? {
                        return Err(
                            "systemd reports NeedDaemonReload=yes after the restart: its files \
                             changed on disk during the refresh"
                                .into(),
                        );
                    }
                    Ok(detail)
                });
            outcome.map_err(|error| Failure {
                rollback: restore(),
                error,
                changed: true,
            })
        }
    };
    outcome.map(|detail| match outbound {
        Some(outbound) => format!("{detail}; outbound helper {}", outbound.new.display()),
        None => detail,
    })
}

/// The intended command of a plan, as the words a manager runs.
fn new_exec_argv(plan: &Plan) -> Vec<String> {
    plan.new_exec.argv.clone()
}

/// Prove that `check` (the intended properties, with the intended command handed to a shell that
/// only sleeps) is accepted and reads back as `expected` apart from dependency keys, then remove
/// the check unit.
fn check_replay(
    host: &dyn Host,
    unit: &str,
    check: &[String],
    expected: &Definition,
    argv: &[String],
) -> Result<(), ReportedError> {
    let check_unit = check_unit_name(unit);
    host.systemd_run(check).map_err(|error| {
        systemd_run_failed(
            format!("systemd-run refused the unit's properties: {error}"),
            "systemd-run refused the unit's properties",
        )
    })?;
    let read = host.cat(&check_unit);
    let stopped = host.stop(&check_unit);
    host.reset_failed(&check_unit);
    stopped.map_err(|error| {
        ReportedError::from(format!("the check unit {check_unit} did not stop: {error}"))
    })?;
    let actual = definition(&UnitText::parse(&read?), true)?;
    let type_overridden = check.iter().any(|word| word == "Type=exec");
    let comparable = |definition: &Definition| -> Definition {
        definition
            .iter()
            .filter(|((section, key), _)| {
                !(section == "Unit" && DEPENDENCY_KEYS.contains(&key.as_str()))
                    && !(type_overridden && key == "Type")
            })
            .map(|(key, values)| (key.clone(), values.clone()))
            .collect()
    };
    let mut want = comparable(expected);
    want.insert(
        ("Service".to_owned(), "ExecStart".to_owned()),
        vec![ExecCommand {
            prefix: String::new(),
            argv: check_argv(argv),
        }
        .render()],
    );
    let got = comparable(&actual);
    if want == got {
        Ok(())
    } else {
        Err(difference_error(
            "systemd-run does not reproduce the unit's definition",
            &want,
            &got,
        ))
    }
}

/// Wait for systemd to unload a stopped transient unit, so its name is free for the new one.
fn wait_unloaded(host: &dyn Host, unit: &str) -> Result<(), String> {
    let deadline = host.now() + UNLOAD_WAIT;
    loop {
        let state = host.show(&[unit.to_owned()])?.pop();
        if state.is_none_or(|state| state.load_state == "not-found") {
            return Ok(());
        }
        if host.now() >= deadline {
            return Err(format!(
                "{unit} stays loaded after it stopped (another unit or a client still refers to it)"
            ));
        }
        host.sleep(Duration::from_millis(500));
    }
}

/// Health-check after a stop-and-start, with the soak and the window
/// counted from the new process start: `began` was taken before the old
/// process was stopped, and the new process exists now — stopping an
/// old bridge can spend the unit's whole TimeoutStopSec, and that time
/// is not the new process's to prove itself in (#795). The report
/// detail says how long the new process took to start after the stop
/// began.
fn health_after_stop(
    host: &dyn Host,
    service: &Service,
    binary: &Path,
    health_binary: &Path,
    environment: &[(String, String)],
    began: SystemTime,
    timeout: Duration,
) -> Result<String, String> {
    let process_started = host.now();
    let stop_took = process_started.duration_since(began).unwrap_or_default();
    health(
        host,
        service,
        binary,
        health_binary,
        environment,
        began,
        process_started,
        timeout,
    )
    .map(|detail| {
        format!(
            "{detail}; the new process started {} s after the stop began",
            stop_took.as_secs()
        )
    })
    .map_err(|error| {
        format!(
            "{error} (stopping the old process took {} s)",
            stop_took.as_secs()
        )
    })
}

/// Stale check units: ones whose refresh process is gone.
pub fn reap_check_units(host: &dyn Host) {
    let Ok(units) = host.service_units() else {
        return;
    };
    for unit in units {
        let Some(rest) = unit.strip_prefix(CHECK_PREFIX) else {
            continue;
        };
        let pid = rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse::<u32>().ok());
        if pid.is_some_and(|pid| pid != std::process::id() && host.process_exe(pid).is_none()) {
            let _ = host.stop(&unit);
            host.reset_failed(&unit);
        }
    }
}

fn difference(want: &Definition, got: &Definition) -> String {
    let mut parts = Vec::new();
    for (key, values) in want {
        if got.get(key) != Some(values) {
            parts.push(format!(
                "{}.{}: want {:?}, got {:?}",
                key.0,
                key.1,
                values,
                got.get(key)
            ));
        }
    }
    for (key, values) in got {
        if !want.contains_key(key) {
            parts.push(format!("{}.{}: unexpected {:?}", key.0, key.1, values));
        }
    }
    parts.join("; ")
}

/// A definition difference (#3010): the local report keeps the want
/// and got values, and notify gets the differing keys only, so an
/// inline `Environment` or `ExecStart` value never reaches an agent.
fn difference_error(what: &str, want: &Definition, got: &Definition) -> ReportedError {
    let mut keys: Vec<String> = want
        .iter()
        .filter(|(key, values)| got.get(*key) != Some(values))
        .map(|(key, _)| format!("{}.{}", key.0, key.1))
        .collect();
    keys.extend(
        got.keys()
            .filter(|key| !want.contains_key(*key))
            .map(|key| format!("{}.{}", key.0, key.1)),
    );
    ReportedError::new(
        format!("{what}: {}", difference(want, got)),
        format!(
            "{what}: differing keys {} (values in the local report)",
            keys.join(", ")
        ),
    )
}

fn restore_transient(
    host: &dyn Host,
    service: &Service,
    rollback: &[String],
    original: &Definition,
    health_binary: &Path,
    environment: &[(String, String)],
    timeout: Duration,
) -> Result<String, ReportedError> {
    let began = host.now();
    let _ = host.stop(&service.unit);
    host.reset_failed(&service.unit);
    if wait_unloaded(host, &service.unit).is_ok() {
        host.systemd_run(rollback).map_err(|error| {
            systemd_run_failed(error, "systemd-run failed to restore the old unit")
        })?;
    } else {
        // The unit could not be unloaded (or never stopped): when it still holds the original
        // definition, starting it again is the rollback.
        let loaded = definition(&UnitText::parse(&host.cat(&service.unit)?), true)?;
        if loaded != *original {
            return Err(difference_error(
                &format!(
                    "{} stays loaded with a definition that is not the backup",
                    service.unit
                ),
                original,
                &loaded,
            ));
        }
        host.start(&service.unit)?;
    }
    let actual = definition(&UnitText::parse(&host.cat(&service.unit)?), true)?;
    if actual != *original {
        return Err(difference_error(
            "the restored unit's definition differs from the backup",
            original,
            &actual,
        ));
    }
    health_after_stop(
        host,
        service,
        &service.binary,
        health_binary,
        environment,
        began,
        timeout,
    )
    .map_err(|error| {
        ReportedError::from(format!(
            "restored to the old definition and binary, but {error}"
        ))
    })
}

/// Put the old drop-in (only when one was written) and the services link back, reload only
/// when the move reloaded, restart, and check the old service (#2441).
#[allow(clippy::too_many_arguments)]
fn restore_drop_in(
    host: &dyn Host,
    service: &Service,
    path: &Path,
    previous: Option<&[u8]>,
    link: &LinkSwap,
    wrote: bool,
    reload: bool,
    health_binary: &Path,
    environment: &[(String, String)],
    timeout: Duration,
) -> Result<String, ReportedError> {
    restore_files(path, previous, link, wrote)?;
    let began = host.now();
    if reload {
        host.daemon_reload()?;
    }
    host.restart(&service.unit)?;
    health_after_stop(
        host,
        service,
        &service.binary,
        health_binary,
        environment,
        began,
        timeout,
    )
    .map_err(|error| {
        ReportedError::from(format!(
            "restored to the old definition and binary, but {error}"
        ))
    })
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&temporary)
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("{}: {error}", path.display())
    })?;
    sync_parent(path)
}
