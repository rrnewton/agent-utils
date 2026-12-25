//! Self-update of the all-users install, run by its `farmd-client` service.
//!
//! The service upgrades the shared executable in place, so the install scope,
//! the service definition, and every configuration file stay as they are. It
//! then exits, its supervisor starts the new binary, and that process has to
//! prove itself (see [`crate::update_trial`]). Each user's tray only watches
//! the executable and relaunches once the service has confirmed an update: a
//! tray has no credential and may not write to the install folder.

use crate::self_update::{self, SwapMode};
use crate::update_trial::{self, TrialStart};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STATUS_SCHEMA: &str = "farmd/update-status/v1";
const STATUS_FILE: &str = "update-status.json";
/// How long the bridge has to answer before a trial start counts as failed.
const CONFIRM_WITHIN: Duration = Duration::from_secs(120);
/// How long the bridge has to keep answering before the trial ends.
const CONFIRM_HOLD: Duration = Duration::from_secs(10);
/// How often a tray looks for a replaced executable.
const WATCH_EVERY: Duration = Duration::from_secs(30);

/// Result of the most recent update check, readable by every user, since a
/// Windows service has no console on which to report a failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UpdateStatus {
    pub(crate) schema: String,
    /// `current | updated | off | failed | rolled-back`.
    pub(crate) outcome: String,
    pub(crate) detail: String,
    pub(crate) checked_ms: u64,
}

impl UpdateStatus {
    /// Whether somebody has to act before updates work again.
    pub(crate) fn needs_attention(&self) -> bool {
        matches!(self.outcome.as_str(), "off" | "failed" | "rolled-back")
    }
}

fn report(config_dir: &Path, outcome: &str, detail: String) {
    eprintln!("farmd machine-service: update {outcome}: {detail}");
    let status = UpdateStatus {
        schema: STATUS_SCHEMA.into(),
        outcome: outcome.into(),
        detail: crate::truncate_str(&crate::clean_text(&detail), 500),
        checked_ms: crate::now_ms(),
    };
    let path = config_dir.join(STATUS_FILE);
    let body = serde_json::to_vec_pretty(&status).unwrap_or_default();
    #[cfg(windows)]
    if crate::win32::is_process_elevated() {
        if let Err(e) = crate::win32::write_interactive_read_file(&path, &body) {
            eprintln!("farmd machine-service: {}: {e}", path.display());
        }
        return;
    }
    // Not `atomic_write`: that makes an owner-only file, and trays read this.
    let tmp = config_dir.join(".update-status.json.tmp");
    let written = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        eprintln!("farmd machine-service: {}: {e}", path.display());
    }
}

pub(crate) fn load_status(config_dir: &Path) -> Option<UpdateStatus> {
    let bytes = std::fs::read(config_dir.join(STATUS_FILE)).ok()?;
    serde_json::from_slice::<UpdateStatus>(&bytes)
        .ok()
        .filter(|s| s.schema == STATUS_SCHEMA)
}

/// Record the version Windows shows under Installed apps, keeping the
/// all-users registration.
fn register_version(exe: &Path, version: &str) {
    #[cfg(windows)]
    if let Some(prefix) = exe.parent().and_then(Path::parent) {
        crate::win32::register_windows_uninstall_scope(prefix, version, true);
    }
    #[cfg(not(windows))]
    let _ = (exe, version);
}

/// Hand over to the binary now at `exe`. On Windows a nonzero exit makes the
/// Service Control Manager run its restart action.
pub(crate) fn restart_service(exe: &Path) -> ! {
    #[cfg(not(windows))]
    if let Err(e) = self_update::reexec_self(exe) {
        eprintln!("farmd machine-service: {e}; exiting for a supervisor restart");
    }
    #[cfg(windows)]
    let _ = exe;
    std::process::exit(1);
}

/// Judge this start against a pending update. `true` means that the previous
/// binary was just restored and this process must hand over to it.
pub(crate) fn begin(exe: &Path, config_dir: &Path) -> bool {
    match update_trial::start(exe, env!("CARGO_PKG_VERSION")) {
        Ok(TrialStart::Settled) => {
            self_update::cleanup_prev_binary(exe);
            false
        }
        Ok(TrialStart::Trial { start }) => {
            eprintln!(
                "farmd machine-service: trial start {start} of {} after an update",
                update_trial::MAX_TRIAL_STARTS
            );
            false
        }
        Ok(TrialStart::RolledBack { restored, refused }) => {
            register_version(exe, &restored);
            let _ = std::fs::remove_file(config_dir.join("update-record.json"));
            report(
                config_dir,
                "rolled-back",
                format!("farmd {refused} did not start as a service, so {restored} was restored"),
            );
            true
        }
        Err(e) => {
            report(config_dir, "failed", e);
            false
        }
    }
}

/// End the trial once the bridge has answered steadily, or exit so that this
/// start counts as failed.
pub(crate) fn spawn_confirmation(exe: PathBuf, endpoint: PathBuf) {
    if !update_trial::is_pending(&exe) {
        return;
    }
    std::thread::spawn(move || {
        let answers = || crate::machine_service::client_fetch_state(&endpoint).is_ok();
        let deadline = Instant::now() + CONFIRM_WITHIN;
        while Instant::now() < deadline {
            if answers() {
                std::thread::sleep(CONFIRM_HOLD);
                if answers() {
                    update_trial::confirm(&exe);
                    eprintln!("farmd machine-service: update confirmed");
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        eprintln!("farmd machine-service: the updated service never answered; restarting");
        std::process::exit(1);
    });
}

/// What the service needs to look for, verify, and install a release.
pub(crate) struct MachineUpdater {
    pub(crate) exe: PathBuf,
    pub(crate) config_dir: PathBuf,
    pub(crate) server: String,
    pub(crate) server_key: String,
    pub(crate) token_file: PathBuf,
    pub(crate) release_keys: Vec<String>,
    pub(crate) auto_update: bool,
}

impl MachineUpdater {
    /// Check now and then every `every`, for the life of the service.
    pub(crate) fn spawn(self, every: Duration) {
        if !self.auto_update {
            report(
                &self.config_dir,
                "off",
                "auto_update is false in service.json".into(),
            );
            return;
        }
        if self.release_keys.is_empty() {
            report(
                &self.config_dir,
                "off",
                "no release key is pinned in service.json; pair again with a fresh \
                 connection code from the farm portal"
                    .into(),
            );
            return;
        }
        std::thread::spawn(move || {
            std::thread::sleep(every.min(Duration::from_secs(20)));
            loop {
                // A binary still on trial mustn't replace its own backup.
                if !update_trial::is_pending(&self.exe) {
                    self.check();
                }
                std::thread::sleep(every);
            }
        });
    }

    fn check(&self) {
        let updated = crate::read_token_file(&self.token_file).and_then(|token| {
            self_update::check_and_apply_with(
                &self.server,
                &self.server_key,
                &self.release_keys,
                &token,
                &self.token_file,
                &self.exe,
                &self.config_dir,
                env!("CARGO_PKG_VERSION"),
                Duration::from_secs(15),
                SwapMode::Trial,
            )
        });
        match updated {
            // A refused release stays reported until something changes.
            Ok(None)
                if load_status(&self.config_dir).is_some_and(|s| s.outcome == "rolled-back") => {}
            Ok(None) => report(
                &self.config_dir,
                "current",
                concat!(
                    "farmd ",
                    env!("CARGO_PKG_VERSION"),
                    " is the newest release"
                )
                .into(),
            ),
            Ok(Some(rec)) => {
                register_version(&self.exe, &rec.to_version);
                report(
                    &self.config_dir,
                    "updated",
                    format!("{} -> {}", rec.from_version, rec.to_version),
                );
                restart_service(&self.exe);
            }
            Err(e) => report(&self.config_dir, "failed", e),
        }
    }
}

type Stamp = (u64, Option<std::time::SystemTime>);

fn stamp(exe: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(exe).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// Whether the executable this process started from was replaced for good.
fn replaced(exe: &Path, started_from: &Option<Stamp>) -> bool {
    let now = stamp(exe);
    now.is_some() && now != *started_from && !update_trial::is_pending(exe)
}

/// Call `relaunch` once the service has installed and confirmed another
/// binary. Without this a tray would run the old version until sign-out and
/// keep the replaced file locked.
pub(crate) fn watch_binary(exe: PathBuf, relaunch: impl FnOnce(&Path) + Send + 'static) {
    let started_from = stamp(&exe);
    std::thread::spawn(move || loop {
        std::thread::sleep(WATCH_EVERY);
        if replaced(&exe, &started_from) {
            relaunch(&exe);
            return;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tray_relaunches_only_for_a_confirmed_replacement() {
        let dir = std::env::temp_dir().join(format!("farmd-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("farmd");
        std::fs::write(&exe, b"old").unwrap();
        let started_from = stamp(&exe);
        assert!(!replaced(&exe, &started_from));

        self_update::apply_verified_binary(
            &exe,
            b"new-binary",
            "0.64.1",
            "0.65.0",
            SwapMode::Trial,
            |_| Ok(()),
        )
        .unwrap();
        assert!(!replaced(&exe, &started_from), "still on trial");
        update_trial::confirm(&exe);
        assert!(replaced(&exe, &started_from));

        std::fs::remove_file(&exe).unwrap();
        assert!(!replaced(&exe, &started_from), "nothing to relaunch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_machine_install_without_a_release_key_reports_that_updates_are_off() {
        let dir = std::env::temp_dir().join(format!("farmd-updoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        MachineUpdater {
            exe: dir.join("farmd"),
            config_dir: dir.clone(),
            server: "127.0.0.1:1".into(),
            server_key: "0".repeat(64),
            token_file: dir.join("token"),
            release_keys: Vec::new(),
            auto_update: true,
        }
        .spawn(Duration::from_secs(3600));
        let status = load_status(&dir).unwrap();
        assert_eq!(status.outcome, "off");
        assert!(status.needs_attention());
        assert!(status.detail.contains("release key"), "{}", status.detail);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
