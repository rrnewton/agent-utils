//! What a worker tells the farm about its own readiness, and nothing more.
//!
//! The farm once had a volunteer's computer that ran no jobs for days, and
//! nobody could see whether it was out of date, unable to update, or missing
//! Podman. This report answers exactly those questions. It names no user,
//! path, address, hardware, or installed program besides Podman, and
//! `farmd worker --config FILE --show-report` prints it to the owner.

use serde::{Deserialize, Serialize};
#[cfg(not(windows))]
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Results an update check can report.
const UPDATE_OUTCOMES: [&str; 6] = [
    "not-checked",
    "current",
    "updated",
    "waiting-for-job",
    "failed",
    "off",
];

/// The most recent update check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheck {
    /// One of `not-checked | current | updated | waiting-for-job | failed | off`.
    pub outcome: String,
    /// When it was made; absent before the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_ms: Option<u64>,
}

#[cfg(not(windows))]
impl UpdateCheck {
    pub(crate) fn now(outcome: &str) -> Self {
        UpdateCheck {
            outcome: outcome.into(),
            checked_ms: Some(crate::now_ms()),
        }
    }
}

impl Default for UpdateCheck {
    fn default() -> Self {
        UpdateCheck {
            outcome: "not-checked".into(),
            checked_ms: None,
        }
    }
}

/// A worker's report about itself. A later version may add fields, and an
/// older server then ignores them instead of refusing the worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfReport {
    /// The farmd version that is running.
    pub version: String,
    /// The last update check and its result.
    pub update: UpdateCheck,
    /// Whether the farm's release key is present, without which no update is accepted.
    pub release_key: bool,
    /// Whether Podman answers.
    pub podman: bool,
    /// Whether this Linux runs inside Windows.
    pub wsl: bool,
}

impl SelfReport {
    // Save exactly the limited report attached to a claim. A separate
    // --show-report process has no access to the running worker's cache.
    #[cfg(not(windows))]
    pub(crate) fn save(&self, state: &Path) -> Result<(), String> {
        crate::atomic_write(
            &state.join("worker-report.json"),
            &serde_json::to_vec(self).map_err(|e| e.to_string())?,
        )
    }

    #[cfg(not(windows))]
    pub(crate) fn last(state: &Path) -> Result<Option<Self>, String> {
        let bytes = match std::fs::read(state.join("worker-report.json")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Cannot read the worker report: {e}")),
        };
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(Self::valid)
            .map(Some)
            .ok_or_else(|| "The saved worker report is invalid.".into())
    }

    /// Look at this machine now.
    #[cfg(not(windows))]
    pub(crate) fn observe(cfg: &crate::shared::WorkerConfig, update: UpdateCheck) -> Self {
        let podman = cfg
            .oci_runner
            .as_ref()
            .and_then(|o| o.binary.as_deref())
            .unwrap_or("podman");
        SelfReport {
            version: env!("CARGO_PKG_VERSION").into(),
            update: if cfg.auto_update {
                update
            } else {
                UpdateCheck {
                    outcome: "off".into(),
                    checked_ms: None,
                }
            },
            release_key: !cfg.release_keys.is_empty(),
            podman: answers(podman, Duration::from_secs(10)),
            wsl: is_wsl(Path::new("/proc/sys/kernel/osrelease")),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !self.version.is_empty()
            && self.version.len() <= 32
            && self
                .version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
            && UPDATE_OUTCOMES.contains(&self.update.outcome.as_str())
    }

    /// The step without which this machine runs no container job.
    #[cfg(not(windows))]
    pub(crate) fn blocks_jobs(&self) -> Option<&'static str> {
        (!self.podman).then_some("This computer can't run farm jobs yet, because Podman is missing. Install it with: sudo apt install podman")
    }

    /// What is missing, each with the one step that fixes it.
    #[cfg(not(windows))]
    pub(crate) fn next_steps(&self) -> Vec<&'static str> {
        let mut steps: Vec<_> = self.blocks_jobs().into_iter().collect();
        if !self.release_key {
            steps.push("This computer doesn't update itself, because the farm's release key is missing. Open the farm page, get a new connection code and run its setup command again.");
        }
        steps
    }
}

/// Whether `PROGRAM --version` succeeds within `bound`.
#[cfg(not(windows))]
fn answers(program: &str, bound: Duration) -> bool {
    let Ok(mut child) = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + bound;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(not(windows))]
fn is_wsl(osrelease: &Path) -> bool {
    std::fs::read_to_string(osrelease).is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    fn report(podman: bool, release_key: bool) -> SelfReport {
        SelfReport {
            version: "0.66.0".into(),
            update: UpdateCheck::default(),
            release_key,
            podman,
            wsl: false,
        }
    }

    #[test]
    fn the_report_has_exactly_the_agreed_fields() {
        let v = serde_json::to_value(report(true, true)).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["podman", "release_key", "update", "version", "wsl"]);
        assert_eq!(v["update"], serde_json::json!({"outcome": "not-checked"}));
    }

    #[test]
    fn owner_sees_the_last_update_result_and_time() {
        let dir = crate::image_store::tests::scratch("owner-report");
        assert_eq!(SelfReport::last(&dir).unwrap(), None);
        let mut sent = report(true, true);
        sent.update = UpdateCheck {
            outcome: "failed".into(),
            checked_ms: Some(123),
        };
        sent.save(&dir).unwrap();
        assert_eq!(SelfReport::last(&dir).unwrap(), Some(sent.clone()));
        sent.update.outcome = "private error text".into();
        sent.save(&dir).unwrap();
        assert!(SelfReport::last(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_missing_piece_names_one_step() {
        assert!(report(true, true).next_steps().is_empty());
        let podman = report(false, true).next_steps();
        assert!(podman.len() == 1 && podman[0].contains("sudo apt install podman"));
        let key = report(true, false).next_steps();
        assert!(key.len() == 1 && key[0].contains("new connection code"));
        assert_eq!(report(false, false).next_steps().len(), 2);
    }

    #[test]
    fn a_report_with_free_text_is_refused_and_a_later_field_is_not() {
        assert!(report(true, true).valid());
        let mut r = report(true, true);
        r.update.outcome = "failed: /home/someone/secret".into();
        assert!(!r.valid());
        r = report(true, true);
        r.version = "0.66.0 on someone's PC".into();
        assert!(!r.valid());
        let later = r#"{"version":"0.70.0","update":{"outcome":"current","checked_ms":5,"x":1},"release_key":true,"podman":true,"wsl":true,"added_later":1}"#;
        assert!(serde_json::from_str::<SelfReport>(later).unwrap().valid());
    }

    #[test]
    fn a_program_that_is_absent_fails_or_hangs_does_not_answer() {
        assert!(answers("true", Duration::from_secs(10)));
        assert!(!answers("false", Duration::from_secs(10)));
        assert!(!answers("/nonexistent/podman", Duration::from_secs(10)));
        let dir = std::env::temp_dir().join(format!("farmd-answers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let slow = dir.join("slow");
        std::fs::write(&slow, "#!/bin/sh\nexec sleep 30\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let began = Instant::now();
        assert!(!answers(slow.to_str().unwrap(), Duration::from_millis(200)));
        assert!(began.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wsl_is_read_from_the_kernel_name() {
        let f = std::env::temp_dir().join(format!("farmd-osrelease-{}", std::process::id()));
        std::fs::write(&f, "6.18.26.1-microsoft-standard-WSL2\n").unwrap();
        assert!(is_wsl(&f));
        std::fs::write(&f, "6.8.0-90-generic\n").unwrap();
        assert!(!is_wsl(&f));
        let _ = std::fs::remove_file(&f);
        assert!(!is_wsl(&f));
    }
}
