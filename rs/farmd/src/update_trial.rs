//! Trial period for a self-update that a service supervisor restarts into.
//!
//! The staged binary passes `--version` and `ping` before the swap, but only a
//! real service start proves that it can host the machine bridge. The updater
//! therefore leaves the old binary at `.prev` and writes a pending marker
//! beside the executable. Each service start counts against that marker. The
//! service confirms the update once its bridge answers; after
//! [`MAX_TRIAL_STARTS`] unconfirmed starts the next start restores `.prev` and
//! records the version as refused, so the same release isn't tried again.
//!
//! The markers live in the executable's own directory because only an
//! administrator may write there on a machine install. A marker in a
//! user-writable folder would let any user force a rollback.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const PENDING_SCHEMA: &str = "farmd/update-pending/v1";
const REFUSED_SCHEMA: &str = "farmd/update-refused/v1";
/// Unconfirmed service starts a new binary gets before it is rolled back.
pub const MAX_TRIAL_STARTS: u32 = 3;

/// An installed update whose service start isn't proven yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    schema: String,
    from_version: String,
    to_version: String,
    sha256: String,
    starts: u32,
    /// Process of the last counted start. A program that replaces itself
    /// while it starts keeps its number and counts once.
    #[serde(default)]
    last_pid: Option<u32>,
}

/// A release that was installed, failed its trial, and was rolled back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Refused {
    schema: String,
    version: String,
    sha256: String,
}

/// What a supervised process learned about its own binary at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrialStart {
    /// No update is waiting for proof.
    Settled,
    /// This binary is on trial: confirm it once the service works.
    Trial {
        /// Which start of the trial this is, from 1.
        start: u32,
    },
    /// The trial failed and the previous binary is back in place. The caller
    /// must exit so that the supervisor starts the restored binary.
    RolledBack {
        /// Version put back.
        restored: String,
        /// Version that failed its trial.
        refused: String,
    },
}

fn pending_path(exe: &Path) -> PathBuf {
    exe.with_file_name(".farmd-update-pending.json")
}

fn refused_path(exe: &Path) -> PathBuf {
    exe.with_file_name(".farmd-update-refused.json")
}

/// Marker files an uninstall has to remove with the executable.
pub fn marker_paths(exe: &Path) -> [PathBuf; 2] {
    [pending_path(exe), refused_path(exe)]
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    crate::atomic_write(path, &body).map_err(|e| format!("update-marker {}: {e}", path.display()))
}

/// Whether an update still waits for its service to prove it.
pub fn is_pending(exe: &Path) -> bool {
    pending_path(exe).is_file()
}

/// Open a trial. Called before the swap: a crash between the two leaves a
/// marker naming a version that isn't running, which the next start discards.
pub(crate) fn open(exe: &Path, from: &str, to: &str, sha256: &str) -> Result<(), String> {
    write(
        &pending_path(exe),
        &Pending {
            schema: PENDING_SCHEMA.into(),
            from_version: from.into(),
            to_version: to.into(),
            sha256: sha256.into(),
            starts: 0,
            last_pid: None,
        },
    )
}

/// Drop the trial after a failed swap, leaving the old binary as it was.
pub(crate) fn abandon(exe: &Path) {
    let _ = std::fs::remove_file(pending_path(exe));
}

/// Whether this exact release already failed its trial on this machine. A
/// rebuilt binary under the same version has another hash and may be tried.
pub(crate) fn is_refused(exe: &Path, version: &str, sha256: &str) -> bool {
    read::<Refused>(&refused_path(exe))
        .is_some_and(|r| r.version == version && r.sha256.eq_ignore_ascii_case(sha256))
}

/// Count this service start against a pending update, rolling back when the
/// trial is used up.
pub fn start(exe: &Path, current_version: &str) -> Result<TrialStart, String> {
    start_as(exe, current_version, None)
}

/// [`start`] for a program that may replace itself while it starts: a second
/// call from process `pid` belongs to the same start.
pub(crate) fn start_as(
    exe: &Path,
    current_version: &str,
    pid: Option<u32>,
) -> Result<TrialStart, String> {
    let marker = pending_path(exe);
    if !marker.is_file() {
        return Ok(TrialStart::Settled);
    }
    let Some(mut pending) = read::<Pending>(&marker).filter(|p| p.to_version == current_version)
    else {
        // Another version runs than the one on trial: an interrupted swap, or
        // an install by hand. Neither is this trial's business.
        abandon(exe);
        return Ok(TrialStart::Settled);
    };
    if pid.is_some() && pending.last_pid == pid {
        return Ok(TrialStart::Trial {
            start: pending.starts,
        });
    }
    if pending.starts >= MAX_TRIAL_STARTS {
        roll_back(exe, &pending)?;
        return Ok(TrialStart::RolledBack {
            restored: pending.from_version,
            refused: pending.to_version,
        });
    }
    pending.starts += 1;
    pending.last_pid = pid;
    write(&marker, &pending)?;
    Ok(TrialStart::Trial {
        start: pending.starts,
    })
}

fn roll_back(exe: &Path, pending: &Pending) -> Result<(), String> {
    let prev = crate::self_update::prev_binary_path(exe);
    if !prev.is_file() {
        abandon(exe);
        return Err(format!(
            "update-rollback: {} is missing, so farmd {} stays installed",
            prev.display(),
            pending.to_version
        ));
    }
    // Refuse first: a rollback that forgot why would be updated straight back.
    write(
        &refused_path(exe),
        &Refused {
            schema: REFUSED_SCHEMA.into(),
            version: pending.to_version.clone(),
            sha256: pending.sha256.clone(),
        },
    )?;
    // Windows won't replace a running executable but does let it be renamed.
    let failed = crate::self_update::retired_binary_path(exe);
    std::fs::rename(exe, &failed)
        .map_err(|e| format!("update-rollback {}: {e}", failed.display()))?;
    if let Err(e) = std::fs::rename(&prev, exe) {
        let _ = std::fs::rename(&failed, exe);
        return Err(format!("update-rollback {}: {e}", exe.display()));
    }
    let _ = std::fs::remove_file(&failed);
    abandon(exe);
    Ok(())
}

/// The service works on the new binary: end the trial and drop the backup.
pub fn confirm(exe: &Path) {
    let _ = std::fs::remove_file(pending_path(exe));
    let _ = std::fs::remove_file(refused_path(exe));
    crate::self_update::cleanup_prev_binary(exe);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::self_update::{apply_verified_binary, prev_binary_path, SwapMode};

    struct Install(PathBuf);
    impl Install {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("farmd-trial-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("farmd"), b"old").unwrap();
            Self(dir)
        }
        fn exe(&self) -> PathBuf {
            self.0.join("farmd")
        }
        fn update(&self) {
            apply_verified_binary(
                &self.exe(),
                b"new",
                "0.64.1",
                "0.65.0",
                SwapMode::Trial,
                |_| Ok(()),
            )
            .unwrap();
        }
    }
    impl Drop for Install {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_confirmed_update_drops_the_backup_and_the_marker() {
        let i = Install::new("confirm");
        i.update();
        assert_eq!(std::fs::read(i.exe()).unwrap(), b"new");
        assert_eq!(std::fs::read(prev_binary_path(&i.exe())).unwrap(), b"old");
        // A tray starting meanwhile must not delete the rollback binary.
        crate::self_update::cleanup_prev_binary(&i.exe());
        assert!(prev_binary_path(&i.exe()).is_file());

        assert_eq!(
            start(&i.exe(), "0.65.0").unwrap(),
            TrialStart::Trial { start: 1 }
        );
        confirm(&i.exe());
        assert!(!is_pending(&i.exe()));
        assert!(!prev_binary_path(&i.exe()).exists());
        assert_eq!(start(&i.exe(), "0.65.0").unwrap(), TrialStart::Settled);
    }

    #[test]
    fn repeated_failed_starts_restore_the_old_binary_and_refuse_the_release() {
        let i = Install::new("rollback");
        i.update();
        for n in 1..=MAX_TRIAL_STARTS {
            assert_eq!(
                start(&i.exe(), "0.65.0").unwrap(),
                TrialStart::Trial { start: n }
            );
        }
        assert_eq!(
            start(&i.exe(), "0.65.0").unwrap(),
            TrialStart::RolledBack {
                restored: "0.64.1".into(),
                refused: "0.65.0".into()
            }
        );
        assert_eq!(std::fs::read(i.exe()).unwrap(), b"old");
        assert!(!is_pending(&i.exe()));
        let sha = crate::sha256_hex(b"new");
        assert!(is_refused(&i.exe(), "0.65.0", &sha));
        assert!(!is_refused(&i.exe(), "0.65.1", &sha));
        assert!(!is_refused(
            &i.exe(),
            "0.65.0",
            &crate::sha256_hex(b"rebuilt")
        ));
        // The restored binary starts normally.
        assert_eq!(start(&i.exe(), "0.64.1").unwrap(), TrialStart::Settled);
    }

    #[test]
    fn a_program_that_replaces_itself_while_starting_counts_once() {
        let i = Install::new("scope");
        i.update();
        for (pid, n) in [(7, 1), (7, 1), (8, 2), (8, 2), (9, 3)] {
            assert_eq!(
                start_as(&i.exe(), "0.65.0", Some(pid)).unwrap(),
                TrialStart::Trial { start: n }
            );
        }
        assert!(matches!(
            start_as(&i.exe(), "0.65.0", Some(10)).unwrap(),
            TrialStart::RolledBack { .. }
        ));
    }

    #[test]
    fn a_marker_for_another_version_never_rolls_back() {
        let i = Install::new("stale");
        i.update();
        assert_eq!(start(&i.exe(), "0.66.0").unwrap(), TrialStart::Settled);
        assert!(!is_pending(&i.exe()));
        assert_eq!(std::fs::read(i.exe()).unwrap(), b"new");
    }

    #[test]
    fn a_missing_backup_keeps_the_new_binary_and_says_so() {
        let i = Install::new("no-prev");
        i.update();
        std::fs::remove_file(prev_binary_path(&i.exe())).unwrap();
        for _ in 0..MAX_TRIAL_STARTS {
            start(&i.exe(), "0.65.0").unwrap();
        }
        let err = start(&i.exe(), "0.65.0").unwrap_err();
        assert!(err.contains("stays installed"), "{err}");
        assert_eq!(std::fs::read(i.exe()).unwrap(), b"new");
    }
}
