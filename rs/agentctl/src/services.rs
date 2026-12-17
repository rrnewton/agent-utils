//! `agentctl services`: build compiled snapshots and move a team's long-running agentctl
//! services onto them.
//!
//! Short commands can run from a source checkout through any launcher, but a chat bridge
//! (`chat run`), the agent watcher (`watch-agents`), and a headless agent's wrapper
//! (`run-headless`) load their binary once, restart on a crash, and start helpers (the Slack
//! plugin, the outbound helper) that must match it. They must run a fixed, compiled binary.
//! `services build` makes one from a clean `git archive` of a commit, `services list` shows which
//! binary each service runs, and `services refresh` moves them, one at a time, with a backup,
//! written rollback commands, a health check, and an automatic rollback.
//!
//! The root directory holds two collections, each in its own subdirectory:
//!
//! ```text
//! ROOT/snapshots/COMMIT12/          one compiled snapshot per commit (see `snapshot`)
//! ROOT/refreshes/STAMP-COMMIT12/    one directory per refresh run: UNIT.before, ROLLBACK.sh,
//!                                   report.json
//! ROOT/teams/KEY/                   one team's current and previous links and deploy
//!                                   records (#3109; see `pinned`)
//! ROOT/refresh.lock                 held while a refresh runs
//! ```

pub mod discover;
pub mod host;
pub mod pinned;
pub mod prune;
pub mod refresh;
pub mod snapshot;
pub mod transients;
pub mod turnover;
pub mod unit;

#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde_json::{json, Value};

use discover::{Kind, OptionTables, Service};
use host::Host;
use snapshot::Snapshot;

/// One services error in its two audiences (#3010). The local text is
/// the full diagnostic for the report on this host. The notify text is
/// what a turnover may send to a coordinator agent, so a producer
/// whose local text carries raw unit values, a `sh -c` script, or
/// command output that may echo them gives the notify text only the
/// safe summary, such as the differing keys. Converting a plain
/// string uses it for both, so that is only for errors known to carry
/// no unit values, such as a path, a commit, or a unit name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedError {
    local: String,
    notify: String,
}

impl ReportedError {
    /// An error whose local and notify texts differ.
    #[must_use]
    pub fn new(local: String, notify: String) -> Self {
        Self { local, notify }
    }

    /// The full diagnostic, for reports on this host.
    #[must_use]
    pub fn local(&self) -> &str {
        &self.local
    }

    /// The summary a turnover notify may carry.
    #[must_use]
    pub fn notify(&self) -> &str {
        &self.notify
    }

    /// Wrap both texts the same way, such as adding what failed next.
    #[must_use]
    pub(crate) fn map_both(self, wrap: impl Fn(String) -> String) -> Self {
        Self {
            local: wrap(self.local),
            notify: wrap(self.notify),
        }
    }
}

impl std::fmt::Display for ReportedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.local)
    }
}

impl From<String> for ReportedError {
    fn from(text: String) -> Self {
        Self {
            notify: text.clone(),
            local: text,
        }
    }
}

impl From<&str> for ReportedError {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

/// The default root: `$XDG_STATE_HOME/agentctl/services`, else `~/.local/state/agentctl/services`.
#[must_use]
pub fn default_root() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })
        .map(|state| state.join("agentctl/services"))
}

/// The default drop-in directory: `$XDG_CONFIG_HOME/systemd/user`, else
/// `~/.config/systemd/user`.
#[must_use]
pub fn default_drop_in_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .map(|config| config.join("systemd/user"))
}

/// `YYYY-MM-DDTHH:MM:SSZ` for Unix seconds.
#[must_use]
pub fn utc(seconds: u64) -> String {
    crate::chat_runtime::utc_timestamp(seconds.saturating_mul(1000))
}

fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

/// What a bridge's `bridge.json` says about its outbound helper.
/// A file that is there but cannot be read as that configuration
/// is drift a deploy must name (#3109), never the same answer as
/// a bridge with no outbound helper.
pub(crate) enum Outbound {
    /// No `bridge.json`, or one that configures no outbound command.
    Absent,
    /// `config.outbound_command`, as written.
    Helper(OutboundCommand),
    /// The file is there and cannot be proved.
    Unreadable(String),
}

/// One configured outbound command. The arguments stay here and out
/// of every report, because a Slack helper's arguments name its
/// app and channels; a census may name only the warm socket it
/// finds in them.
pub(crate) struct OutboundCommand {
    /// `config.outbound_command.executable`, exactly as written.
    pub executable: PathBuf,
    /// `config.outbound_command.arguments`, empty when absent.
    pub arguments: Vec<String>,
}

impl OutboundCommand {
    /// The warm worker's socket, when the arguments name one. The
    /// helper takes `--name=value` arguments only, so that is the
    /// one spelling to find.
    pub(crate) fn warm_socket(&self) -> Option<&str> {
        self.arguments
            .iter()
            .find_map(|argument| argument.strip_prefix("--warm-socket="))
            .filter(|socket| !socket.is_empty())
    }
}

/// The canonical spelling of a helper the bridge runtime would
/// accept, or why it would not (#3109).
///
/// `chat run` seals its helper at startup and refuses any path
/// that is not absolute and canonical as written, a symlink among
/// its directories included, which is why a team's `current` link
/// can never stand in `bridge.json` however converged a census
/// calls it. It also wants a regular file this user owns,
/// single-linked, owner-executable, not group or world writable,
/// and nonempty within its size bound. A deploy that writes a
/// helper path owes the same proof, on the canonical spelling it
/// returns, before a bridge is restarted onto it.
pub(crate) fn canonical_outbound_helper(path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(path).map_err(|error| {
        format!(
            "the outbound helper {} cannot be resolved: {error}",
            path.display()
        )
    })?;
    let metadata = fs::symlink_metadata(&canonical).map_err(|error| {
        format!(
            "the outbound helper {} cannot be read: {error}",
            canonical.display()
        )
    })?;
    let mode = metadata.permissions().mode();
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || mode & 0o100 == 0
        || mode & 0o022 != 0
        || metadata.len() == 0
        || metadata.len() > 64 * 1_024 * 1_024
    {
        return Err(format!(
            "the outbound helper {} is not a nonempty, single-linked, owner-executable regular file of at most 64 MiB owned by this user and not group or world writable, so the bridge would refuse it at startup",
            canonical.display()
        ));
    }
    Ok(canonical)
}

pub(crate) fn outbound_state(host: &dyn Host, service: &Service) -> Outbound {
    let Some(state) = &service.bridge_state else {
        return Outbound::Absent;
    };
    let path = state.join("bridge.json");
    // The state directory may stand behind the bridge's own link
    // (#3158), but `bridge.json` itself may not be one: the runtime
    // opens it without following links, and a deploy that read
    // through a linked leaf would judge, back up, and finally
    // replace a document outside the state it proved.
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return Outbound::Unreadable(format!("{} is not a regular file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Outbound::Absent,
        Err(error) => {
            return Outbound::Unreadable(format!("{} cannot be read: {error}", path.display()))
        }
    }
    let Some(bytes) = host.read_file(&path) else {
        return Outbound::Unreadable(format!("{} cannot be read", path.display()));
    };
    let document: Value = match serde_json::from_slice(&bytes) {
        Ok(document) => document,
        Err(error) => {
            return Outbound::Unreadable(format!("{} is not JSON: {error}", path.display()))
        }
    };
    let Some(config) = document.get("config") else {
        return Outbound::Absent;
    };
    if !config.is_object() {
        return Outbound::Unreadable(format!("{} config is not an object", path.display()));
    }
    match config.get("outbound_command") {
        None | Some(Value::Null) => Outbound::Absent,
        Some(command) => {
            let Some(executable) = command
                .get("executable")
                .and_then(Value::as_str)
                .filter(|executable| !executable.is_empty())
            else {
                return Outbound::Unreadable(format!(
                    "{} configures an outbound command with no executable",
                    path.display()
                ));
            };
            let arguments = match command.get("arguments") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(values)) => {
                    let mut arguments = Vec::new();
                    for value in values {
                        let Some(value) = value.as_str() else {
                            return Outbound::Unreadable(format!(
                                "{} configures outbound arguments that are not strings",
                                path.display()
                            ));
                        };
                        arguments.push(value.to_owned());
                    }
                    arguments
                }
                Some(_) => {
                    return Outbound::Unreadable(format!(
                        "{} configures outbound arguments that are not a list",
                        path.display()
                    ));
                }
            };
            Outbound::Helper(OutboundCommand {
                executable: PathBuf::from(executable),
                arguments,
            })
        }
    }
}

/// The outbound helper a bridge's state configures (`config.outbound_command.executable` in
/// `bridge.json`).
pub(crate) fn outbound_helper(host: &dyn Host, service: &Service) -> Option<PathBuf> {
    match outbound_state(host, service) {
        Outbound::Helper(command) => Some(command.executable),
        Outbound::Absent | Outbound::Unreadable(_) => None,
    }
}

/// The executable a service's process runs now, as the kernel
/// names it, or `None` when the unit has no main process. A script
/// without `exec` keeps the shell as the main process, with
/// agentctl its child. This is the proof a unit definition cannot
/// give (#3109): refresh swaps a link-form unit's link before it
/// restarts the unit, so after a crash in that gap the definition
/// names the new snapshot while the daemon still runs the old one.
/// A ` (deleted)` suffix stays on the path, because that process
/// runs a deleted inode even when the path names a sound binary
/// again. An unreadable executable or an undeterminable child set
/// is an error, never an empty answer a caller could call current.
pub(crate) fn running_binary(
    host: &dyn Host,
    service: &Service,
) -> Result<Option<PathBuf>, String> {
    Ok(running_process(host, service)?.map(|(_, exe)| exe))
}

/// [`running_binary`] with the process that runs it.
pub(crate) fn running_process(
    host: &dyn Host,
    service: &Service,
) -> Result<Option<(u32, PathBuf)>, String> {
    let Some(pid) = service.state.main_pid else {
        return Ok(None);
    };
    let exe = host
        .process_exe(pid)
        .ok_or_else(|| format!("the executable of main process {pid} cannot be read"))?;
    if discover::is_agentctl_name(exe.to_string_lossy().trim_end_matches(" (deleted)")) {
        return Ok(Some((pid, exe)));
    }
    let children = host.process_children(pid).ok_or_else(|| {
        format!(
            "the children of main process {pid} could not be determined, so what it runs is unknowable"
        )
    })?;
    let mut unreadable = false;
    for child in children {
        match host.process_exe(child) {
            Some(child_exe)
                if discover::is_agentctl_name(
                    child_exe.to_string_lossy().trim_end_matches(" (deleted)"),
                ) =>
            {
                return Ok(Some((child, child_exe)))
            }
            Some(_) => {}
            None => unreadable = true,
        }
    }
    if unreadable {
        return Err(format!(
            "a child of main process {pid} has an unreadable executable, so what it runs is unknowable"
        ));
    }
    Ok(Some((pid, exe)))
}

/// The plugin home a bridge process started with, or `None` for a
/// service kind that loads no plugin. The executable alone can't
/// prove this (#3109): a drop-in edit plus a daemon-reload without
/// a restart leaves the definition and the executable naming the
/// new snapshot while the process still carries the old
/// `AGENTCTL_HOME`, so the bridge still starts the old Slack
/// plugin. The process environment resolves as plugin discovery
/// resolves it — `AGENTCTL_HOME`, else `$HOME/.agentctl` — and an
/// unreadable environment, or one naming neither, is an error a
/// caller must surface rather than read as current. `pid` is the
/// agentctl process [`running_process`] found, so a shell without
/// `exec` is judged by its child, not by the shell.
pub(crate) fn running_plugin_home(
    host: &dyn Host,
    service: &Service,
    pid: u32,
) -> Option<Result<PathBuf, String>> {
    if service.kind != Kind::Bridge {
        return None;
    }
    Some(
        host.process_environ(pid)
            .ok_or_else(|| {
                format!(
                    "the environment of process {pid} cannot be read, so the plugin home it runs is unproved"
                )
            })
            .and_then(|variables| {
                let get = |name: &str| {
                    variables
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.clone())
                };
                if let Some(home) = get(crate::plugins::AGENTCTL_HOME_ENV) {
                    Ok(PathBuf::from(home))
                } else if let Some(home) = get("HOME") {
                    Ok(PathBuf::from(home).join(".agentctl"))
                } else {
                    Err(format!(
                        "process {pid} sets neither AGENTCTL_HOME nor HOME, so the plugin home it runs is unproved"
                    ))
                }
            }),
    )
}

/// What `services list` reports about one service.
fn describe(host: &dyn Host, service: &Service, newest: Option<&Snapshot>) -> Value {
    let commit = host.binary_commit(&service.binary);
    let running = running_binary(host, service).ok().flatten();
    let running_text = running
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    // The kernel marks an executable replaced on disk since the process started.
    // A link-form unit (#2441) runs the snapshot its services link points at.
    let linked = service.link_root().is_some();
    let run_binary = service.run_binary();
    let running_matches = running_text.as_deref().map(|text| {
        let exe = discover::normalize(Path::new(text));
        exe == discover::normalize(&service.binary)
            || (linked && exe == discover::normalize(&run_binary))
    });
    let plugin_home = service.plugin_home();
    let plugin = plugin_home
        .as_ref()
        .map(|home| home.join("plugins/slack/agentctl-slack-plugin"));
    let plugin_sha = plugin.as_ref().and_then(|path| host.file_sha256(path));
    let outbound = (service.kind == Kind::Bridge)
        .then(|| outbound_helper(host, service))
        .flatten();
    let outbound_sha = outbound.as_ref().and_then(|path| host.file_sha256(path));
    let newest_view = newest.map(|snapshot| {
        let on_snapshot = if linked {
            refresh::same_file(&run_binary, &snapshot.agentctl())
                && (service.kind != Kind::Bridge
                    || service
                        .run_plugin_home()
                        .is_some_and(|home| refresh::same_file(&home, &snapshot.home())))
        } else {
            discover::normalize(&service.binary) == discover::normalize(&snapshot.agentctl())
                && (service.kind != Kind::Bridge
                    || plugin_home.as_deref().map(discover::normalize)
                        == Some(discover::normalize(&snapshot.home())))
        };
        json!({
            "commit": snapshot.commit,
            "path": snapshot.path,
            "on_snapshot": on_snapshot,
            "same_commit": commit.as_deref() == Some(snapshot.commit.as_str()),
            "plugin_matches": (service.kind == Kind::Bridge)
                .then(|| plugin_sha.is_some() && plugin_sha.as_deref() == snapshot.sha256(snapshot::PLUGIN)),
            "outbound_matches": (service.kind == Kind::Bridge)
                .then(|| outbound_sha.is_some() && outbound_sha.as_deref() == snapshot.sha256(snapshot::OUTBOUND)),
        })
    });
    json!({
        "unit": service.unit,
        "kind": service.kind.label(),
        "active_state": service.state.active_state,
        "main_pid": service.state.main_pid,
        "transient": service.state.transient,
        "fragment_path": service.state.fragment_path,
        "drop_in_paths": service.state.drop_in_paths,
        "binary": service.binary,
        "commit": commit,
        "running_binary": running_text,
        "running_binary_matches": running_matches,
        "registry": service.registry,
        "working_directory": service.working_directory,
        "agent": service.agent,
        "plugin_home": plugin_home,
        "plugin_sha256": plugin_sha,
        "outbound_helper": outbound,
        "outbound_sha256": outbound_sha,
        "state_dirs": service.state_dirs(),
        "log": service.log,
        "exec_start": service.exec.argv,
        "newest_snapshot": newest_view,
    })
}

/// The `services list` report: (JSON document, text).
pub fn list(
    host: &dyn Host,
    tables: &dyn OptionTables,
    registry: &Path,
    root: &Path,
) -> Result<(Value, String), String> {
    let (services, unreadable) = discover::discover(host, tables, registry)?;
    let snapshots = snapshot::list(root);
    let newest = snapshots.last();
    let rows: Vec<Value> = services
        .iter()
        .map(|service| describe(host, service, newest))
        .collect();
    let mut text = String::new();
    match newest {
        Some(snapshot) => {
            let _ = writeln!(
                text,
                "newest snapshot: {} built {} at {} ({} snapshot{} under {})",
                short(&snapshot.commit),
                utc(snapshot.built_at),
                snapshot.path.display(),
                snapshots.len(),
                if snapshots.len() == 1 { "" } else { "s" },
                snapshot::snapshots_dir(root).display()
            );
        }
        None => {
            let _ = writeln!(
                text,
                "no snapshot under {}; `agentctl services build` makes one",
                snapshot::snapshots_dir(root).display()
            );
        }
    }
    if rows.is_empty() {
        let _ = writeln!(
            text,
            "no systemd user unit runs agentctl chat run, watch-agents, or run-headless with registry {}",
            registry.display()
        );
    }
    for row in &rows {
        let _ = writeln!(
            text,
            "\n{}  {}  {}{}{}",
            row["unit"].as_str().unwrap_or("?"),
            row["kind"].as_str().unwrap_or("?"),
            row["active_state"].as_str().unwrap_or("?"),
            row["main_pid"]
                .as_u64()
                .map(|pid| format!(" pid {pid}"))
                .unwrap_or_default(),
            if row["transient"] == true {
                "  transient"
            } else {
                "  unit file"
            }
        );
        let commit = row["commit"].as_str().map_or("(reports no commit)", short);
        let _ = writeln!(
            text,
            "  binary    {}  commit {commit}",
            row["binary"].as_str().unwrap_or("?")
        );
        if row["running_binary_matches"] == false {
            let _ = writeln!(
                text,
                "  running   {} (not the unit's binary: restarted since, or replaced on disk)",
                row["running_binary"].as_str().unwrap_or("?")
            );
        }
        if let Some(agent) = row["agent"].as_str() {
            let _ = writeln!(text, "  agent     {agent}");
        }
        if let Some(home) = row["plugin_home"].as_str() {
            let _ = writeln!(text, "  plugins   {home}");
        }
        if let Some(helper) = row["outbound_helper"].as_str() {
            let _ = writeln!(text, "  outbound  {helper} (set in bridge.json)");
        }
        for directory in row["state_dirs"].as_array().into_iter().flatten() {
            let _ = writeln!(text, "  state     {}", directory.as_str().unwrap_or("?"));
        }
        if let Some(log) = row["log"].as_str() {
            let _ = writeln!(text, "  log       {log}");
        }
        let newest_view = &row["newest_snapshot"];
        if newest_view.is_object() {
            let verdict = if newest_view["on_snapshot"] == true {
                "on the newest snapshot".to_owned()
            } else if newest_view["same_commit"] == true {
                format!(
                    "same commit as the newest snapshot, but not run from it; refresh would move it to {}",
                    newest_view["path"].as_str().unwrap_or("?")
                )
            } else {
                format!(
                    "NOT on the newest snapshot ({}); refresh would move it",
                    newest_view["commit"].as_str().map_or("?", short)
                )
            };
            let _ = writeln!(text, "  snapshot  {verdict}");
            if newest_view["plugin_matches"] == false {
                let _ = writeln!(
                    text,
                    "            its Slack plugin differs from the snapshot's"
                );
            }
            if newest_view["outbound_matches"] == false {
                let _ = writeln!(
                    text,
                    "            its outbound helper differs from the snapshot's; refresh leaves it (it is part of the bridge's configuration)"
                );
            }
        }
    }
    for (unit, error) in &unreadable {
        let _ = writeln!(text, "\n{unit}: runs agentctl but cannot be read: {error}");
    }
    let document = json!({
        "schema": "agentctl-services-list/v1",
        "registry": registry,
        "root": root,
        "newest_snapshot": newest.map(|snapshot| json!({
            "commit": snapshot.commit,
            "path": snapshot.path,
            "built_at_utc": utc(snapshot.built_at),
        })),
        "snapshots": snapshots.len(),
        "services": rows,
        "unreadable": unreadable
            .iter()
            .map(|(unit, error)| json!({"unit": unit, "error": error.local()}))
            .collect::<Vec<_>>(),
    });
    Ok((document, text))
}

/// Run `services build` and describe the snapshot as JSON.
pub fn build(host: &dyn Host, options: &snapshot::BuildOptions) -> Result<Value, String> {
    let (snapshot, built) = snapshot::build(host, options)?;
    Ok(json!({
        "schema": "agentctl-services-build/v1",
        "built": built,
        "commit": snapshot.commit,
        "path": snapshot.path,
        "agentctl": snapshot.agentctl(),
        "plugin_home": snapshot.home(),
        "built_at_utc": utc(snapshot.built_at),
        "files": snapshot.document["files"],
    }))
}

/// Hold `ROOT/refresh.lock` for one applying services run.
pub(crate) fn refresh_lock(root: &Path) -> Result<agent_queue::fsio::HeldLock, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|error| format!("{}: {error}", root.display()))?;
    let lock_path = root.join("refresh.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|error| format!("{}: {error}", lock_path.display()))?;
    lock.try_lock_exclusive().map_err(|_| {
        format!(
            "another services refresh holds {}; wait for it to finish",
            lock_path.display()
        )
    })?;
    Ok(agent_queue::fsio::HeldLock::new(lock))
}

/// Run `services refresh` while holding `ROOT/refresh.lock`.
pub fn refresh(
    host: &dyn Host,
    tables: &dyn OptionTables,
    registry: &Path,
    root: &Path,
    options: &refresh::RefreshOptions,
) -> Result<refresh::RefreshReport, String> {
    let _lock = if options.dry_run {
        None
    } else {
        let lock = refresh_lock(root)?;
        refresh::reap_check_units(host);
        Some(lock)
    };
    // #3109: a direct refresh is not a way around a team pin.
    // Turnover passes its fresh pin check and judges the marker
    // per unit, and team-pin calls the refresh itself with its own
    // proved scope; a caller with neither gets a refusal naming
    // the deployer, read under the lock an apply holds so a marker
    // cannot land between the check and the first unit.
    if options.pin_check.is_none() && pinned::read_marker(registry)?.is_some() {
        return Err(format!(
            "registry {} deploys from its committed submodule pin ({}), so services refresh will not move it; run services team-pin --apply, or remove the marker by hand only when the team really leaves pinning",
            registry.display(),
            pinned::marker_path(registry).display()
        ));
    }
    // #3109: the snapshot a caller selected is proved here too,
    // under the lock, so no refresh path deploys a lone manifest
    // or a truncated binary.
    snapshot::prove(host, &options.snapshot)?;
    let (services, unreadable) = discover::discover(host, tables, registry)?;
    let mut report = refresh::refresh(host, &services, options)?;
    for (unit, error) in &unreadable {
        let _ = writeln!(
            report.text,
            "{unit}: runs agentctl but cannot be read, so it was left alone: {error}"
        );
    }
    report.document["unreadable"] = json!(unreadable
        .iter()
        .map(|(unit, error)| json!({"unit": unit, "error": error.local()}))
        .collect::<Vec<_>>());
    Ok(report)
}
