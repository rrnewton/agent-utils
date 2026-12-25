//! `services prune`: delete snapshots nothing needs any more (#1917).
//!
//! A snapshot is kept when a live unit runs it, when a rollback record
//! under `ROOT/refreshes/` names it (the run directory's name, its
//! `report.json`, a `UNIT.before`, or `ROLLBACK.sh`: rolling back must
//! find the old binary still there), when a turnover pin protects the
//! unit that runs it (turnover will never move that unit, so its build
//! stays), when a services link under `ROOT/links/` points at it, when
//! a bridge's `bridge.json` names its outbound helper (#3109: the
//! helper is a real snapshot path now, never a link that follows a
//! flip, so deleting its snapshot would leave a bridge that cannot
//! restart), or when it is among the newest `--keep` snapshots.
//! Everything else is
//! deleted. The default is a dry run that names each deletion and the
//! reason each kept snapshot is kept; `--apply` deletes.
//!
//! An applying run holds the services refresh lock for the whole run
//! (#3022), so it never deletes on evidence a refresh is moving under
//! it, and it deletes only when every keep source it reads was read
//! completely: a unit, rollback record, services link, or pin that
//! cannot be read, and a global pin whose binary reports no commit,
//! block the run with nothing deleted. A dry run takes no lock, as a
//! dry-run refresh does not, so its plan may be stale by the time it
//! prints.
//!
//! Prune is its own subcommand rather than a step at the end of build
//! or refresh: it can be audited and run in an emergency without
//! building anything or restarting a service, and a build never
//! surprises its caller by deleting the snapshot a unit still runs.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::discover::{self, Kind, OptionTables, Service};
use super::host::Host;
use super::snapshot::{self, Snapshot};

/// What `services prune` was asked to do.
#[derive(Clone, Debug)]
pub struct PruneOptions {
    /// Where snapshots and refresh records live.
    pub root: PathBuf,
    /// How many of the newest otherwise-unreferenced snapshots to keep.
    pub keep_newest: usize,
    /// Delete; without this the run only reports.
    pub apply: bool,
    /// The global agentctl binary a `ROOT/global.pin` can protect.
    pub global_binary: Option<PathBuf>,
}

/// Outcome of a whole prune.
pub struct PruneReport {
    /// The JSON report (schema `agentctl-services-prune/v1`).
    pub document: Value,
    /// The text report.
    pub text: String,
    /// 0: the plan is safe (and, with `--apply`, was carried out);
    /// 1: something could not be read, so nothing was deleted, or a
    /// deletion failed.
    pub exit_code: i32,
}

fn is_live(service: &Service) -> bool {
    matches!(service.state.active_state.as_str(), "active" | "reloading")
}

/// Every snapshot a binary or a plugin home names. A bridge whose
/// binary and plugin home sit in two snapshots runs both, so neither
/// list order nor a first match may choose between them (#3022).
fn snapshot_indices_for(binary: &Path, home: Option<&Path>, snapshots: &[Snapshot]) -> Vec<usize> {
    let binary = discover::normalize(binary);
    let home = home.map(discover::normalize);
    snapshots
        .iter()
        .enumerate()
        .filter(|(_, snapshot)| {
            discover::normalize(&snapshot.agentctl()) == binary
                || home.as_deref() == Some(discover::normalize(&snapshot.home()).as_path())
        })
        .map(|(index, _)| index)
        .collect()
}

/// The snapshots a service runs, by its binary or its plugin home, through its services link
/// for a link-form unit (#2441).
fn snapshot_indices(service: &Service, snapshots: &[Snapshot]) -> Vec<usize> {
    let binary = service.run_binary();
    let home = service.run_plugin_home();
    snapshot_indices_for(&binary, home.as_deref(), snapshots)
}

/// Whether a pin whose leaf answered not found is genuinely absent.
/// Prune, turnover and verify share this walk (#3437 review), so
/// the three can't disagree about a dangling collection.
/// `lstat` answers that for a dangling symlink above the leaf too, so
/// a `turnover-pins/` linked at a moved or deleted directory would
/// otherwise read as no pin (#3022): walk to the first ancestor that
/// is there, and only a directory proves the pin absent. A missing
/// collection under a real registry is still no pin, as is a missing
/// leaf in a real or symlinked directory.
pub(crate) fn absent_pin(path: &Path) -> Result<Option<String>, String> {
    for ancestor in path.ancestors().skip(1) {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                return match fs::metadata(ancestor) {
                    Ok(metadata) if metadata.is_dir() => Ok(None),
                    Ok(_) => Err(format!(
                        "pin {} cannot be read: {} is not a directory",
                        path.display(),
                        ancestor.display()
                    )),
                    Err(error) => Err(format!(
                        "pin {} cannot be read: {} does not resolve to a \
                         directory: {error}",
                        path.display(),
                        ancestor.display()
                    )),
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "pin {} cannot be read: {}: {error}",
                    path.display(),
                    ancestor.display()
                ))
            }
        }
    }
    Ok(None)
}

/// The reason a pin file names; `None` only when no pin is there. An
/// empty pin is an error, as in turnover: it names no reason. A pin
/// that is there but cannot be read is an error too (#3022), never an
/// absent pin. The host's checked reader judges the file it opened
/// (#3437 review), following a symlink as the read always did, so a
/// pin swapped for a pipe after a stat can't hang prune behind the
/// check that meant to stop it. A dangling collection above the leaf
/// is an error too, by [`absent_pin`], since its leaf answers absent.
fn pin_reason(host: &dyn Host, path: &Path) -> Result<Option<String>, String> {
    let Some(bytes) = host.read_file_checked(path)? else {
        return absent_pin(path);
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

/// The entries of a directory a keep source lives in, in name order.
/// `None` when it is not there and `missing_is_empty`, or when it
/// cannot be listed, which is a problem naming it (#3022): presence
/// is by `symlink_metadata`, so a dangling link, a regular file, or
/// an unreadable directory where the collection belongs blocks the
/// run instead of reading as an empty one. An entry that errors is a
/// problem too, and the entries that do read are still returned.
fn directory_entries(
    directory: &Path,
    what: &str,
    missing_is_empty: bool,
    problems: &mut Vec<String>,
) -> Option<Vec<PathBuf>> {
    match fs::symlink_metadata(directory) {
        Ok(_) => {}
        Err(error) if missing_is_empty && error.kind() == ErrorKind::NotFound => return None,
        Err(error) => {
            problems.push(format!(
                "{what} {} cannot be read: {error}",
                directory.display()
            ));
            return None;
        }
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            problems.push(format!(
                "{what} {} cannot be listed: {error}",
                directory.display()
            ));
            return None;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(error) => problems.push(format!(
                "{what} {} cannot be listed in full: {error}",
                directory.display()
            )),
        }
    }
    paths.sort();
    Some(paths)
}

/// Every snapshot a refresh record names, with the record's directory
/// name as the reason. A record that cannot be read completely is a
/// problem (#3022): the run directory's name carries only the short
/// commit, so the protection lives in its files, and one unreadable
/// `ROLLBACK.sh` must not delete the snapshot it was the only
/// evidence for. The shared checked reader judges the file it
/// opened (#3437 review), following symlinks as the reads always
/// did, so a symlinked record still reads, a dangling one is a
/// problem, and a record swapped for a pipe after the listing is
/// named instead of hanging prune. Records are read whole, never
/// through `Host::read_file`, whose silent cap could lose the commit
/// at the end of a `report.json`.
fn rollback_references(
    root: &Path,
    snapshots: &[Snapshot],
    problems: &mut Vec<String>,
) -> BTreeMap<usize, Vec<String>> {
    let mut referenced: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let Some(run_dirs) =
        directory_entries(&root.join("refreshes"), "rollback records", true, problems)
    else {
        return referenced;
    };
    for run_dir in run_dirs {
        match fs::metadata(&run_dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                problems.push(format!(
                    "rollback record {} is not a directory",
                    run_dir.display()
                ));
                continue;
            }
            Err(error) => {
                problems.push(format!(
                    "rollback record {} cannot be read: {error}",
                    run_dir.display()
                ));
                continue;
            }
        }
        let mut text = run_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(entries) = directory_entries(&run_dir, "rollback record", false, problems) {
            for path in entries {
                match crate::subagents::read_regular_file(&path) {
                    Ok(Some(bytes)) => {
                        text.push('\n');
                        text.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    // The listing named it, so absence here means it
                    // went between the listing and the open. That's a
                    // record prune didn't read in full, not an empty
                    // one it may delete under.
                    Ok(None) => problems.push(format!(
                        "rollback record file {} cannot be read: it vanished after the listing",
                        path.display()
                    )),
                    Err(error) if error.kind() == ErrorKind::InvalidData => problems.push(format!(
                        "rollback record file {} is not a regular file",
                        path.display()
                    )),
                    Err(error) => problems.push(format!(
                        "rollback record file {} cannot be read: {error}",
                        path.display()
                    )),
                }
            }
        }
        let record = run_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for (index, snapshot) in snapshots.iter().enumerate() {
            // A helper move records canonical paths (#3109), which a
            // root reached through a symlink spells differently.
            let canonical =
                fs::canonicalize(&snapshot.path).map(|path| path.to_string_lossy().into_owned());
            if text.contains(&snapshot.commit)
                || text.contains(&snapshot.path.to_string_lossy().into_owned())
                || canonical.is_ok_and(|path| text.contains(&path))
            {
                referenced
                    .entry(index)
                    .or_default()
                    .push(format!("rollback record {record}"));
            }
        }
    }
    referenced
}

/// Every snapshot a services link points at (#2441), live unit or not:
/// an inactive restore oneshot runs through its link at the next boot.
/// A link that cannot be resolved is a problem (#3022), as is a listed
/// snapshot no link could be matched against. A dangling or vanished
/// link protects nothing and stays ignored, because blocking on a
/// stale one would make prune unusable until it is removed by hand; a
/// non-matching entry is ignored too, and the `.UNIT.new.PID` crash
/// residue a link swap can leave still protects its snapshot. A
/// team's `current` and `previous` links are stricter (#3109):
/// each one that stands there must prove as a link to a healthy
/// snapshot of this root, and a dangling, replaced, or
/// non-snapshot team link blocks the run, because the snapshots
/// are shared by commit and one team's prune must never delete
/// another team's CLI or its rollback on state it cannot read.
fn link_references(
    host: &dyn Host,
    root: &Path,
    snapshots: &[Snapshot],
    problems: &mut Vec<String>,
) -> BTreeMap<usize, Vec<String>> {
    let mut referenced: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let links: Vec<(PathBuf, &'static str)> =
        directory_entries(&snapshot::links_dir(root), "services links", true, problems)
            .unwrap_or_default()
            .into_iter()
            .map(|link| (link, "services link"))
            .collect();
    for team in
        directory_entries(&root.join("teams"), "team pins", true, problems).unwrap_or_default()
    {
        match fs::metadata(&team) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                problems.push(format!("team pin {} is not a directory", team.display()));
                continue;
            }
            Err(error) => {
                problems.push(format!(
                    "team pin {} cannot be read: {error}",
                    team.display()
                ));
                continue;
            }
        }
        for name in ["current", "previous"] {
            let link = team.join(name);
            match super::pinned::team_link(host, root, &link, name) {
                Ok(Some(commit)) => {
                    match snapshots
                        .iter()
                        .position(|snapshot| snapshot.commit == commit)
                    {
                        Some(index) => referenced
                            .entry(index)
                            .or_default()
                            .push(format!("team link {}", link.display())),
                        None => problems.push(format!(
                            "team link {} points at {commit}, which this run did not list",
                            link.display()
                        )),
                    }
                }
                Ok(None) => {}
                Err(error) => problems.push(error),
            }
        }
    }
    let mut canonical: Vec<Option<PathBuf>> = Vec::new();
    for snapshot in snapshots {
        match fs::canonicalize(&snapshot.path) {
            Ok(path) => canonical.push(Some(path)),
            Err(error) => {
                problems.push(format!(
                    "snapshot {} cannot be resolved, so no services link can be \
                     matched against it: {error}",
                    snapshot.path.display()
                ));
                canonical.push(None);
            }
        }
    }
    for (link, what) in links {
        let target = match fs::canonicalize(&link) {
            Ok(target) => target,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                problems.push(format!(
                    "{what} {} cannot be resolved: {error}",
                    link.display()
                ));
                continue;
            }
        };
        for (index, path) in canonical.iter().enumerate() {
            if path.as_deref() == Some(target.as_path()) {
                referenced
                    .entry(index)
                    .or_default()
                    .push(format!("{what} {}", link.display()));
            }
        }
    }
    referenced
}

/// Remove one snapshot tree; snapshot files are read-only, so make its
/// directories writable first (unlinking needs a writable directory,
/// never a writable file).
fn remove_snapshot(path: &Path) -> Result<(), String> {
    fn unlock(directory: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("{}: {error}", directory.display()))?;
        for entry in fs::read_dir(directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?
            .flatten()
        {
            let child = entry.path();
            if child.is_dir() && !child.is_symlink() {
                unlock(&child)?;
            }
        }
        Ok(())
    }
    unlock(path)?;
    fs::remove_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Run `services prune`.
pub fn prune(
    host: &dyn Host,
    tables: &dyn OptionTables,
    options: &PruneOptions,
) -> Result<PruneReport, String> {
    let root = &options.root;
    // #3022: an applying run holds the refresh lock from before it
    // lists or discovers anything until the last deletion, so a
    // refresh cannot create a record, swap a link, or restart a unit
    // onto a snapshot this run read as unreferenced. The lock is
    // try-locked, so either run refuses by name at once instead of
    // parking; it also creates the root and the lock file, as an
    // applying refresh would.
    let _lock = options
        .apply
        .then(|| super::refresh_lock(root))
        .transpose()?;
    let snapshots = snapshot::list(root);
    let (services, unreadable) = discover::discover_all(host, tables)?;
    let mut reasons: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut problems: Vec<String> = unreadable
        .iter()
        .map(|(unit, error)| format!("{unit}: runs agentctl but cannot be read: {error}"))
        .collect();
    let mut keep = |index: usize, reason: String| {
        let entry = reasons.entry(index).or_default();
        if !entry.contains(&reason) {
            entry.push(reason);
        }
    };
    // Team markers first, for every registry in play and every
    // team a cross-team restore lists, whether or not a unit maps
    // to a snapshot (#3109): a malformed marker blocks the run
    // instead of hiding behind a unit prune had nothing to keep
    // for, and a restore unit whose teams cannot be proved blocks
    // it too.
    let mut markers: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    let mut service_registries: Vec<Vec<PathBuf>> = Vec::new();
    for service in &services {
        let mut registries = vec![discover::registry_identity(&service.registry)];
        if let Some(unit) = &service.restore_teams {
            match unit.registries(host) {
                Ok(listed) => registries.extend(
                    listed.iter().map(|registry| discover::registry_identity(registry)),
                ),
                Err(error) => problems.push(format!(
                    "{}: it restores every team its command names, but those teams cannot be proved: {error}",
                    service.unit
                )),
            }
        }
        registries.sort();
        registries.dedup();
        for registry in &registries {
            if !markers.contains_key(registry) {
                let reason = match super::pinned::marker_reason(registry) {
                    Ok(reason) => reason,
                    Err(error) => {
                        problems.push(error);
                        None
                    }
                };
                markers.insert(registry.clone(), reason);
            }
        }
        service_registries.push(registries);
    }
    // Live units, and the snapshots turnover pins protect.
    for (service, registries) in services.iter().zip(&service_registries) {
        let mut indices = snapshot_indices(service, &snapshots);
        // A live process may still run the snapshot its definition
        // left behind in a crash gap; that snapshot is live too.
        if is_live(service) || service.state.main_pid.is_some() {
            match super::running_binary(host, service) {
                Ok(Some(exe)) if !exe.to_string_lossy().ends_with(" (deleted)") => {
                    for index in snapshot_indices_for(&exe, None, &snapshots) {
                        if !indices.contains(&index) {
                            indices.push(index);
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => problems.push(format!("{}: {error}", service.unit)),
            }
        }
        // #3109: a bridge's helper keeps its snapshot whatever the
        // bridge's binary runs and whether the bridge is up, because
        // its next start seals that file. An unreadable bridge.json
        // blocks the run, as every other keep source does: prune
        // cannot tell which snapshot it protects.
        if service.kind == Kind::Bridge {
            match super::outbound_state(host, service) {
                super::Outbound::Helper(command) => {
                    for (index, snapshot) in snapshots.iter().enumerate() {
                        if super::refresh::same_file(
                            &command.executable,
                            &snapshot.path.join(snapshot::OUTBOUND),
                        ) {
                            keep(index, format!("outbound helper of {}", service.unit));
                        }
                    }
                }
                super::Outbound::Absent => {}
                super::Outbound::Unreadable(error) => {
                    problems.push(format!("{}: {error}", service.unit));
                }
            }
        }
        if indices.is_empty() {
            continue;
        }
        if is_live(service) {
            for index in &indices {
                keep(*index, format!("live unit {}", service.unit));
            }
        }
        let registry = discover::registry_identity(&service.registry);
        for pin_path in [
            registry
                .join("turnover-pins")
                .join(format!("{}.pin", service.unit)),
            registry.join("turnover.pin"),
        ] {
            match pin_reason(host, &pin_path) {
                Ok(Some(reason)) => {
                    let reason = format!(
                        "turnover pin {} pins {} ({reason})",
                        pin_path.display(),
                        service.unit
                    );
                    for index in &indices {
                        keep(*index, reason.clone());
                    }
                }
                Ok(None) => {}
                Err(error) => problems.push(error),
            }
        }
        for registry in registries {
            if let Some(Some(reason)) = markers.get(registry) {
                let reason = format!(
                    "team pin {} pins {} ({reason})",
                    super::pinned::marker_path(registry).display(),
                    service.unit
                );
                for index in &indices {
                    keep(*index, reason.clone());
                }
            }
        }
    }
    // #2441 and #3109: every services link and team link protects
    // the snapshot it points at.
    for (index, mut link_reasons) in link_references(host, root, &snapshots, &mut problems) {
        for reason in link_reasons.drain(..) {
            keep(index, reason);
        }
    }
    // The global binary's pin protects the snapshot it was built from.
    // A pin beside a binary that reports no commit blocks the run
    // (#3022), because prune cannot tell which snapshot it protects;
    // a commit no listed snapshot has is no problem.
    if let Some(global) = &options.global_binary {
        let pin_path = root.join("global.pin");
        match pin_reason(host, &pin_path) {
            Ok(Some(reason)) => match host.binary_commit(global) {
                Some(commit) => {
                    let reason = format!(
                        "turnover pin {} pins the global binary ({reason})",
                        pin_path.display()
                    );
                    for (index, _) in snapshots
                        .iter()
                        .enumerate()
                        .filter(|(_, snapshot)| snapshot.commit == commit)
                    {
                        keep(index, reason.clone());
                    }
                }
                None => problems.push(format!(
                    "turnover pin {} pins the global binary {} ({reason}), but that \
                     binary reports no commit, so prune cannot tell which snapshot \
                     it protects; fix the binary or remove the pin",
                    pin_path.display(),
                    global.display()
                )),
            },
            Ok(None) => {}
            Err(error) => problems.push(error),
        }
    }
    // Rollback records: rolling back must find the old binary still there.
    for (index, mut record_reasons) in rollback_references(root, &snapshots, &mut problems) {
        for reason in record_reasons.drain(..) {
            keep(index, reason);
        }
    }
    // The newest few survive for a quick step back.
    let first_newest = snapshots.len().saturating_sub(options.keep_newest);
    for index in first_newest..snapshots.len() {
        keep(
            index,
            format!("among the newest {} kept", options.keep_newest),
        );
    }
    let blocked = !problems.is_empty();
    let mut rows: Vec<Value> = Vec::new();
    let mut text = String::new();
    let _ = writeln!(
        text,
        "services prune: {} snapshot(s) under {}{}",
        snapshots.len(),
        snapshot::snapshots_dir(root).display(),
        if options.apply { "" } else { " (dry run)" }
    );
    let mut deleted: Vec<String> = Vec::new();
    let mut delete_failed = false;
    for (index, snapshot) in snapshots.iter().enumerate() {
        let kept_reasons = reasons.get(&index);
        if let Some(kept_reasons) = kept_reasons {
            let _ = writeln!(
                text,
                "KEEP {} {}: {}",
                snapshot.short(),
                snapshot.path.display(),
                kept_reasons.join("; ")
            );
            rows.push(json!({
                "commit": snapshot.commit,
                "path": snapshot.path,
                "kept": true,
                "reasons": kept_reasons,
                "deleted": false,
            }));
        } else if blocked {
            let _ = writeln!(
                text,
                "KEEP {} {}: not deleted: the run is blocked (see below)",
                snapshot.short(),
                snapshot.path.display()
            );
            rows.push(json!({
                "commit": snapshot.commit,
                "path": snapshot.path,
                "kept": true,
                "reasons": ["not deleted: the run is blocked"],
                "deleted": false,
            }));
        } else if options.apply {
            match remove_snapshot(&snapshot.path) {
                Ok(()) => {
                    deleted.push(snapshot.commit.clone());
                    let _ = writeln!(
                        text,
                        "DELETE {} {}: deleted",
                        snapshot.short(),
                        snapshot.path.display()
                    );
                    rows.push(json!({
                        "commit": snapshot.commit,
                        "path": snapshot.path,
                        "kept": false,
                        "reasons": [],
                        "deleted": true,
                    }));
                }
                Err(error) => {
                    delete_failed = true;
                    problems.push(format!(
                        "could not delete {}: {error}",
                        snapshot.path.display()
                    ));
                    let _ = writeln!(
                        text,
                        "DELETE {} {}: FAILED: {error}",
                        snapshot.short(),
                        snapshot.path.display()
                    );
                    rows.push(json!({
                        "commit": snapshot.commit,
                        "path": snapshot.path,
                        "kept": false,
                        "reasons": [],
                        "deleted": false,
                    }));
                }
            }
        } else {
            let _ = writeln!(
                text,
                "DELETE {} {}: would delete",
                snapshot.short(),
                snapshot.path.display()
            );
            rows.push(json!({
                "commit": snapshot.commit,
                "path": snapshot.path,
                "kept": false,
                "reasons": [],
                "deleted": false,
            }));
        }
    }
    if snapshots.is_empty() {
        let _ = writeln!(text, "no snapshots to prune");
    }
    for problem in &problems {
        let _ = writeln!(text, "problem: {problem}");
    }
    let kept_rows = rows.iter().filter(|row| row["kept"] == true).count();
    let would_delete = rows.iter().filter(|row| row["kept"] == false).count();
    let _ = writeln!(
        text,
        "{} kept, {} {}{}",
        kept_rows,
        if options.apply {
            deleted.len()
        } else {
            would_delete
        },
        if options.apply {
            "deleted"
        } else {
            "would be deleted"
        },
        if blocked {
            "; nothing was deleted: fix the problem(s) above first"
        } else if !options.apply {
            "; nothing changed (dry run; --apply deletes)"
        } else {
            ""
        }
    );
    let exit_code = i32::from(blocked || delete_failed);
    let document = json!({
        "schema": "agentctl-services-prune/v1",
        "root": root,
        "keep_newest": options.keep_newest,
        "dry_run": !options.apply,
        "blocked": blocked,
        "snapshots": rows,
        "problems": problems,
        "exit_code": exit_code,
    });
    Ok(PruneReport {
        document,
        text,
        exit_code,
    })
}

#[cfg(test)]
mod tests {
    use super::super::host::UnitState;
    use super::*;
    use std::collections::HashSet;
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const STALE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// A host with no units, a configurable binary commit, and real
    /// file reads unless `refuse_reads` makes every read fail the way
    /// an unreadable file does in production, checked reads included.
    #[derive(Default)]
    struct EmptyHost {
        commit: Option<String>,
        refuse_reads: bool,
    }

    impl Host for EmptyHost {
        fn service_units(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn show(&self, _units: &[String]) -> Result<Vec<UnitState>, String> {
            Ok(Vec::new())
        }
        fn cat(&self, unit: &str) -> Result<String, String> {
            Err(format!("no unit {unit}"))
        }
        fn stop(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn reset_failed(&self, _unit: &str) {}
        fn restart(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn start(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn daemon_reload(&self) -> Result<(), String> {
            Ok(())
        }
        fn systemd_run(&self, _args: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn binary_commit(&self, _binary: &Path) -> Option<String> {
            self.commit.clone()
        }
        fn file_sha256(&self, _path: &Path) -> Option<String> {
            None
        }
        fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
            self.read_file_checked(path).ok().flatten()
        }
        fn read_file_checked(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
            if self.refuse_reads {
                Err(format!("cannot read {}: permission denied", path.display()))
            } else {
                crate::subagents::read_regular_file_up_to(path, 4 << 20)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))
            }
        }
        fn process_exe(&self, _pid: u32) -> Option<PathBuf> {
            None
        }
        fn process_children(&self, _pid: u32) -> Option<Vec<u32>> {
            Some(Vec::new())
        }
        fn process_environ(&self, _pid: u32) -> Option<Vec<(String, String)>> {
            None
        }
        fn run(
            &self,
            _program: &Path,
            _args: &[String],
            _environment: &[(String, String)],
        ) -> Result<(i32, String), String> {
            Err("this host runs nothing".to_owned())
        }
        fn headless_status(&self, _socket: &Path) -> Result<Value, String> {
            Err("no headless wrapper".to_owned())
        }
        fn now(&self) -> SystemTime {
            SystemTime::now()
        }
        fn sleep(&self, _duration: Duration) {}
    }

    struct NoTables;

    impl OptionTables for NoTables {
        fn value_options(&self, _path: &[&str]) -> HashSet<String> {
            HashSet::new()
        }
    }

    /// A scratch directory removed when dropped, permissions first.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            fn unlock(path: &Path) {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                if let Ok(entries) = fs::read_dir(path) {
                    for entry in entries.flatten() {
                        let child = entry.path();
                        if child.is_dir() && !child.is_symlink() {
                            unlock(&child);
                        }
                    }
                }
            }
            unlock(&self.0);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch_dir(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "agentctl-prune-{label}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn write_snapshot(root: &Path, commit: &str) -> PathBuf {
        let directory = root.join("snapshots").join(&commit[..12]);
        fs::create_dir_all(directory.join("bin")).unwrap();
        fs::write(directory.join("bin/agentctl"), "#!/bin/sh\n").unwrap();
        let document = json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": commit,
            "built_at": 1010,
            "source": {"committed_at": 10},
            "files": {},
        });
        fs::write(
            directory.join("snapshot.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        directory
    }

    fn options(root: &Path, apply: bool) -> PruneOptions {
        PruneOptions {
            root: root.to_path_buf(),
            keep_newest: 0,
            apply,
            global_binary: None,
        }
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// One stale snapshot and evidence `setup` plants: a dry run and
    /// an applying run must both block by the planted path, and the
    /// applying run must delete nothing.
    fn assert_blocked(label: &str, setup: impl FnOnce(&Path, &Path) -> PathBuf) {
        let scratch = scratch_dir(label);
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        let named = setup(&root, &stale);
        for apply in [false, true] {
            let report = prune(&EmptyHost::default(), &NoTables, &options(&root, apply)).unwrap();
            assert_eq!(
                report.exit_code, 1,
                "{label} apply={apply}: {}",
                report.text
            );
            assert_eq!(report.document["blocked"], true, "{label}");
            assert!(stale.exists(), "{label}: stale deleted: {}", report.text);
            assert!(
                report.text.contains(&named.display().to_string()),
                "{label}: {} not named: {}",
                named.display(),
                report.text
            );
        }
    }

    #[test]
    fn an_applying_prune_holds_the_refresh_lock_and_a_dry_run_does_not() {
        let scratch = scratch_dir("lock");
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        // Flock is per open file description, so this process contends
        // with itself exactly as a refresh in another process would.
        let lock = super::super::refresh_lock(&root).unwrap();
        let error = prune(&EmptyHost::default(), &NoTables, &options(&root, true))
            .err()
            .expect("apply under the refresh lock");
        assert!(error.contains("refresh.lock"), "{error}");
        assert!(stale.exists(), "a refused prune deleted the snapshot");
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, false)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(report.text.contains("would delete"), "{}", report.text);
        assert!(stale.exists());
        drop(lock);
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(!stale.exists(), "{}", report.text);
    }

    #[test]
    fn a_rollback_record_that_cannot_be_read_blocks_the_run() {
        assert_blocked("record-fifo", |root, _| {
            let record = root.join("refreshes/20260101T000000Z-aaaaaaaaaaaa");
            fs::create_dir_all(&record).unwrap();
            let fifo = record.join("ROLLBACK.sh");
            make_fifo(&fifo);
            fifo
        });
        assert_blocked("refreshes-file", |root, _| {
            let refreshes = root.join("refreshes");
            fs::write(&refreshes, "not a directory\n").unwrap();
            refreshes
        });
        assert_blocked("refreshes-dangling", |root, _| {
            let refreshes = root.join("refreshes");
            symlink(root.join("gone"), &refreshes).unwrap();
            refreshes
        });
        assert_blocked("record-stray-file", |root, _| {
            fs::create_dir_all(root.join("refreshes")).unwrap();
            let stray = root.join("refreshes/notes");
            fs::write(&stray, "not a run\n").unwrap();
            stray
        });
        assert_blocked("record-dangling", |root, _| {
            let record = root.join("refreshes/20260101T000000Z-aaaaaaaaaaaa");
            fs::create_dir_all(&record).unwrap();
            let dangling = record.join("report.json");
            symlink(root.join("gone"), &dangling).unwrap();
            dangling
        });
        assert_blocked("record-directory", |root, _| {
            let nested = root.join("refreshes/20260101T000000Z-aaaaaaaaaaaa/nested");
            fs::create_dir_all(&nested).unwrap();
            nested
        });
        // A record file with no read permission, where that refuses
        // this account: a root test run still reads it, so it is
        // skipped there rather than failed.
        let scratch = scratch_dir("record-unreadable");
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        let record = root.join("refreshes/20260101T000000Z-aaaaaaaaaaaa");
        fs::create_dir_all(&record).unwrap();
        let report_file = record.join("report.json");
        fs::write(&report_file, STALE).unwrap();
        fs::set_permissions(&report_file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&report_file).is_err() {
            let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
            assert_eq!(report.exit_code, 1, "{}", report.text);
            assert!(stale.exists(), "{}", report.text);
            assert!(
                report.text.contains(&report_file.display().to_string()),
                "{}",
                report.text
            );
        }
        fs::set_permissions(&report_file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn missing_records_prune_and_a_readable_record_still_keeps() {
        let scratch = scratch_dir("record-keep");
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        // A record naming the full commit keeps it, a symlinked file
        // included: the type check follows the link the read follows.
        let record = root.join("refreshes/20260101T000000Z-bbbbbbbbbbbb");
        fs::create_dir_all(&record).unwrap();
        let elsewhere = scratch.0.join("report.json");
        fs::write(&elsewhere, format!("{{\"commit\": \"{STALE}\"}}\n")).unwrap();
        symlink(&elsewhere, record.join("report.json")).unwrap();
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(stale.exists(), "{}", report.text);
        assert!(report.text.contains("rollback record"), "{}", report.text);
        // No records at all is no evidence, not a problem.
        fs::remove_dir_all(root.join("refreshes")).unwrap();
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(!stale.exists(), "{}", report.text);
    }

    #[test]
    fn a_services_link_that_cannot_be_resolved_blocks_the_run() {
        assert_blocked("link-loop", |root, _| {
            fs::create_dir_all(root.join("links")).unwrap();
            let link = root.join("links/idle.service");
            symlink(&link, &link).unwrap();
            link
        });
        assert_blocked("links-file", |root, _| {
            let links = root.join("links");
            fs::write(&links, "not a directory\n").unwrap();
            links
        });
        assert_blocked("links-dangling", |root, _| {
            let links = root.join("links");
            symlink(root.join("gone"), &links).unwrap();
            links
        });
        // A listed snapshot that cannot be resolved is a problem, not
        // a snapshot no link can match. Driven at the helper, because
        // listing a snapshot has just read it.
        let scratch = scratch_dir("link-unresolved");
        let root = scratch.0.join("root");
        fs::create_dir_all(root.join("links")).unwrap();
        let gone = Snapshot {
            path: root.join("snapshots/aaaaaaaaaaaa"),
            commit: STALE.to_owned(),
            built_at: 0,
            document: Value::Null,
        };
        let mut problems = Vec::new();
        let referenced = link_references(&EmptyHost::default(), &root, &[gone], &mut problems);
        assert!(referenced.is_empty(), "{referenced:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("aaaaaaaaaaaa"), "{problems:?}");
    }

    #[test]
    fn a_dangling_link_is_ignored_and_a_link_to_a_snapshot_keeps_it() {
        let scratch = scratch_dir("link-keep");
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        fs::create_dir_all(root.join("links")).unwrap();
        symlink(&stale, root.join("links/idle.service")).unwrap();
        // Swap crash residue and a non-matching entry ride along.
        symlink(&stale, root.join("links/.idle.service.new.4242")).unwrap();
        fs::write(root.join("links/notes"), "not a link\n").unwrap();
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(stale.exists(), "{}", report.text);
        assert!(report.text.contains("services link"), "{}", report.text);
        // Only a dangling link left: it protects nothing.
        fs::remove_dir_all(root.join("links")).unwrap();
        fs::create_dir_all(root.join("links")).unwrap();
        symlink(root.join("snapshots/gone"), root.join("links/idle.service")).unwrap();
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(!stale.exists(), "{}", report.text);
    }

    #[test]
    fn a_pin_that_is_there_must_read() {
        let scratch = scratch_dir("pins");
        let host = EmptyHost::default();
        assert_eq!(pin_reason(&host, &scratch.0.join("absent.pin")), Ok(None));
        // A missing collection is no pin, the common case, and so is
        // a missing leaf in a directory a symlink names.
        assert_eq!(
            pin_reason(&host, &scratch.0.join("turnover-pins/unit.pin")),
            Ok(None)
        );
        fs::create_dir(scratch.0.join("pins-elsewhere")).unwrap();
        symlink(
            scratch.0.join("pins-elsewhere"),
            scratch.0.join("linked-pins"),
        )
        .unwrap();
        assert_eq!(
            pin_reason(&host, &scratch.0.join("linked-pins/unit.pin")),
            Ok(None)
        );
        // A dangling collection is not: its leaf answers not found
        // exactly as a missing pin does, so the ancestor must say so,
        // however much missing path sits under it.
        symlink(scratch.0.join("moved"), scratch.0.join("turnover-pins")).unwrap();
        for path in [
            scratch.0.join("turnover-pins/unit.pin"),
            scratch.0.join("turnover-pins/nested/unit.pin"),
        ] {
            let error = pin_reason(&host, &path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains("does not resolve to a directory"), "{error}");
        }
        let dangling = scratch.0.join("dangling.pin");
        symlink(scratch.0.join("gone"), &dangling).unwrap();
        let fifo = scratch.0.join("fifo.pin");
        make_fifo(&fifo);
        let directory = scratch.0.join("directory.pin");
        fs::create_dir(&directory).unwrap();
        let looping = scratch.0.join("looping.pin");
        symlink(&looping, &looping).unwrap();
        for path in [&dangling, &fifo, &directory, &looping] {
            let error = pin_reason(&host, path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
        // A regular pin the host cannot read is unreadable, not absent.
        let pinned = scratch.0.join("unit.pin");
        fs::write(&pinned, "do not move it\n").unwrap();
        let refusing = EmptyHost {
            refuse_reads: true,
            ..EmptyHost::default()
        };
        let error = pin_reason(&refusing, &pinned).unwrap_err();
        assert!(
            error.contains(&format!("cannot read {}", pinned.display())),
            "{error}"
        );
        assert_eq!(
            pin_reason(&host, &pinned),
            Ok(Some("do not move it".to_owned()))
        );
        // A symlinked regular pin still reads, as it did.
        let linked = scratch.0.join("linked.pin");
        symlink(&pinned, &linked).unwrap();
        assert_eq!(
            pin_reason(&host, &linked),
            Ok(Some("do not move it".to_owned()))
        );
        let empty = scratch.0.join("empty.pin");
        fs::write(&empty, "  \n").unwrap();
        let error = pin_reason(&host, &empty).unwrap_err();
        assert!(error.contains("names no reason"), "{error}");
    }

    #[test]
    fn a_global_pin_needs_a_commit() {
        // No commit: blocked, the pin and the binary named.
        let scratch = scratch_dir("global-no-commit");
        let root = scratch.0.join("root");
        let stale = write_snapshot(&root, STALE);
        fs::write(root.join("global.pin"), "keep the global binary\n").unwrap();
        let mut asked = options(&root, true);
        asked.global_binary = Some(root.join("global-agentctl"));
        let report = prune(&EmptyHost::default(), &NoTables, &asked).unwrap();
        assert_eq!(report.exit_code, 1, "{}", report.text);
        assert!(stale.exists(), "{}", report.text);
        assert!(report.text.contains("global.pin"), "{}", report.text);
        assert!(report.text.contains("no commit"), "{}", report.text);
        // No global binary asked for: the pin is not read at all.
        let report = prune(&EmptyHost::default(), &NoTables, &options(&root, true)).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert!(!stale.exists(), "{}", report.text);

        // A commit no listed snapshot has prunes; the stale one keeps.
        for (label, commit, kept) in [
            ("global-unlisted", OTHER, false),
            ("global-stale", STALE, true),
        ] {
            let scratch = scratch_dir(label);
            let root = scratch.0.join("root");
            let stale = write_snapshot(&root, STALE);
            fs::write(root.join("global.pin"), "keep the global binary\n").unwrap();
            let mut asked = options(&root, true);
            asked.global_binary = Some(root.join("global-agentctl"));
            let host = EmptyHost {
                commit: Some(commit.to_owned()),
                ..EmptyHost::default()
            };
            let report = prune(&host, &NoTables, &asked).unwrap();
            assert_eq!(report.exit_code, 0, "{label}: {}", report.text);
            assert_eq!(stale.exists(), kept, "{label}: {}", report.text);
            if kept {
                assert!(
                    report.text.contains("pins the global binary"),
                    "{}",
                    report.text
                );
            }
        }
    }

    #[test]
    fn a_service_in_two_snapshots_names_both() {
        let listed = |name: &str, commit: &str| Snapshot {
            path: PathBuf::from(format!("/root/snapshots/{name}")),
            commit: commit.to_owned(),
            built_at: 0,
            document: Value::Null,
        };
        let first = listed("aaaaaaaaaaaa", STALE);
        let second = listed("bbbbbbbbbbbb", OTHER);
        let binary = first.agentctl();
        let home = second.home();
        // Binary in one, plugin home in the other: both, either order.
        assert_eq!(
            snapshot_indices_for(&binary, Some(&home), &[first.clone(), second.clone()]),
            vec![0, 1]
        );
        assert_eq!(
            snapshot_indices_for(&binary, Some(&home), &[second.clone(), first.clone()]),
            vec![0, 1]
        );
        // Both in one snapshot names it once.
        assert_eq!(
            snapshot_indices_for(
                &binary,
                Some(&first.home()),
                &[first.clone(), second.clone()]
            ),
            vec![0]
        );
        // Home only, and neither.
        assert_eq!(
            snapshot_indices_for(
                Path::new("/state/bin/agentctl"),
                Some(&home),
                &[first.clone(), second.clone()]
            ),
            vec![1]
        );
        assert!(snapshot_indices_for(
            Path::new("/state/bin/agentctl"),
            Some(Path::new("/state/home")),
            &[first.clone(), second]
        )
        .is_empty());
        assert!(snapshot_indices_for(Path::new("/state/bin/agentctl"), None, &[first]).is_empty());
    }
}
