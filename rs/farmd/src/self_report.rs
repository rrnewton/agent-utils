//! What a worker tells the farm about its own readiness, and hardware inventory.
//!
//! The farm once had a volunteer's computer that ran no jobs for days, and
//! nobody could see whether it was out of date, unable to update, or missing
//! Podman. This report answers exactly those questions. It names no user,
//! path, address, or installed program besides Podman, and
//! `farmd worker --config FILE --show-report` prints it to the owner.

#[cfg(not(windows))]
mod hardware;

use crate::shared::Hardware;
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

/// What [`SelfReport::disk_encrypted`] can say.
const ENCRYPTED: [&str; 3] = ["yes", "no", "unknown"];

fn unknown() -> String {
    "unknown".into()
}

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
    /// Whether the drive with the farm's data is encrypted, so that a thief
    /// cannot read it: `yes | no | unknown`. Older workers don't say.
    #[serde(default = "unknown")]
    pub disk_encrypted: String,
    /// Whether it has a battery, so that it is easily carried away.
    #[serde(default)]
    pub laptop: bool,
    /// Best-effort physical hardware inventory, absent on older reports.
    #[serde(flatten)]
    pub hardware: Hardware,
    /// Effective desktop policy at the time of the advertisement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mode: Option<String>,
    /// Desktop presence independently of the resulting worker mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_state: Option<String>,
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
        let drive = last_seen_drive(&cfg.state_dir);
        let wsl = is_wsl(Path::new("/proc/sys/kernel/osrelease"));
        static HARDWARE: std::sync::OnceLock<Hardware> = std::sync::OnceLock::new();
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
            wsl,
            disk_encrypted: drive.0.into(),
            laptop: drive.1.unwrap_or(false),
            hardware: HARDWARE.get_or_init(|| Hardware::observe(wsl)).clone(),
            effective_mode: None,
            presence_state: None,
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
            && ENCRYPTED.contains(&self.disk_encrypted.as_str())
    }

    /// The step without which this machine runs no container job.
    #[cfg(not(windows))]
    pub(crate) fn blocks_jobs(&self) -> Option<&'static str> {
        (!self.podman).then_some("This computer can't run farm jobs yet, because Podman is missing. Install it with: sudo apt install podman")
    }

    /// Why this machine takes no job, although it could: a laptop that is
    /// stolen gives away everything on a drive that is not encrypted.
    #[cfg(not(windows))]
    pub(crate) fn at_risk(&self) -> Option<&'static str> {
        (self.laptop && self.disk_encrypted == "no")
            .then_some("laptop without drive encryption, so it gets no jobs")
    }

    /// What is missing, each with the one step that fixes it.
    #[cfg(not(windows))]
    pub(crate) fn next_steps(&self) -> Vec<&'static str> {
        let mut steps: Vec<_> = self.blocks_jobs().into_iter().collect();
        if !self.release_key {
            steps.push("This computer doesn't update itself, because the farm's release key is missing. Open the farm page, get a new connection code and run its setup command again.");
        }
        if self.wsl && self.disk_encrypted == "no" {
            steps.push(TURN_ON_ENCRYPTION);
        } else if self.at_risk().is_some() {
            steps.push("This laptop gets no farm jobs, because its drive is not encrypted. Linux encrypts a drive when it is set up new (LUKS).");
        } else if self.laptop && self.disk_encrypted == "unknown" {
            steps.push("This laptop could not find out whether its drive is encrypted. Please look: in Windows under Settings, Privacy & security, Device encryption; in Linux with lsblk, which then shows a line of type crypt. Without encryption a thief could read everything on it.");
        }
        steps
    }
}

#[cfg(not(windows))]
const TURN_ON_ENCRYPTION: &str = "The Windows drive with the farm's data is not encrypted, so a thief could read everything on it. In Windows, open Settings, Privacy & security, Device encryption, and turn it on (Windows Pro: search for Manage BitLocker). First save the recovery key outside this computer, for example in your Microsoft account or on paper: without it you could lose your files.";

/// The last look at the drive. The first answer comes from the last run's
/// report, or from a look that the caller waits for, so that a laptop with an
/// open drive gets no job after a start. Later looks run beside the caller,
/// because Windows can take seconds to answer.
#[cfg(not(windows))]
fn last_seen_drive(state: &Path) -> Drive {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(Instant, Drive)>> = Mutex::new(None);
    const FRESH: Duration = Duration::from_secs(3600);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let last = match *seen {
        Some((at, drive)) if at.elapsed() < FRESH => return drive,
        Some((_, drive)) => drive,
        None => match saved_drive(state) {
            Some(drive) => drive,
            None => {
                let drive = look_at_drive(state);
                *seen = Some((Instant::now(), drive));
                return drive;
            }
        },
    };
    *seen = Some((Instant::now(), last));
    let state = state.to_path_buf();
    std::thread::spawn(move || {
        let now = still_known(last, look_at_drive(&state));
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), now));
    });
    last
}

/// Whether the drive is encrypted, and whether the computer has a battery
/// (`None`: no answer).
#[cfg(not(windows))]
type Drive = (&'static str, Option<bool>);

/// What the last run reported, if that was a clear answer.
#[cfg(not(windows))]
fn saved_drive(state: &Path) -> Option<Drive> {
    let report = SelfReport::last(state).ok().flatten()?;
    let encrypted = ENCRYPTED.iter().find(|e| **e == report.disk_encrypted)?;
    (*encrypted != "unknown").then_some((*encrypted, Some(report.laptop)))
}

/// A look that failed doesn't undo an earlier clear answer.
#[cfg(not(windows))]
fn still_known(last: Drive, now: Drive) -> Drive {
    let encrypted = if now.0 == "unknown" { last.0 } else { now.0 };
    (encrypted, now.1.or(last.1))
}

/// Whether the drive under `state` is encrypted. Anything unclear is `unknown`,
/// never `yes`. Changes nothing.
#[cfg(not(windows))]
pub(crate) fn look_at_drive(state: &Path) -> Drive {
    if !is_wsl(Path::new("/proc/sys/kernel/osrelease")) {
        let state = state.to_string_lossy();
        let encrypted = said("findmnt", &["-nvo", "SOURCE", "--target", &state], "/")
            .and_then(|dev| said("lsblk", &["-snro", "TYPE", dev.trim()], "/"))
            .map_or("unknown", |types| linux_answer(&types));
        return (
            encrypted,
            Some(has_battery(Path::new("/sys/class/power_supply"))),
        );
    }
    // `\\wsl.localhost\NAME\`: a service has no other way to learn the name.
    let Some(name) = said("wslpath", &["-w", "/"], "/")
        .and_then(|p| p.trim().split('\\').nth(3).map(str::to_string))
        .filter(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
        })
    else {
        return ("unknown", None);
    };
    let ask = WINDOWS_ASK.replace("NAME", &name);
    let utf16: Vec<u8> = ask.encode_utf16().flat_map(u16::to_le_bytes).collect();
    use base64::Engine;
    said(
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-OutputFormat",
            "Text",
            "-EncodedCommand",
            &base64::engine::general_purpose::STANDARD.encode(utf16),
        ],
        "/mnt/c/Windows",
    )
    .map_or(("unknown", None), |s| windows_answer(&s))
}

/// A battery of the computer itself, not of a mouse or a headset.
#[cfg(not(windows))]
fn has_battery(supplies: &Path) -> bool {
    let read = |p: &Path, name: &str| std::fs::read_to_string(p.join(name)).unwrap_or_default();
    std::fs::read_dir(supplies).is_ok_and(|all| {
        all.flatten().any(|e| {
            read(&e.path(), "type").trim() == "Battery"
                && read(&e.path(), "scope").trim() != "Device"
        })
    })
}

/// Asks Explorer about the drive that holds this distribution's disk file.
/// `Get-BitLockerVolume`, the documented way, needs an administrator.
#[cfg(not(windows))]
const WINDOWS_ASK: &str = r#"$ProgressPreference='SilentlyContinue'
$k = Get-ChildItem HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss | Where-Object { $_.GetValue('DistributionName') -eq 'NAME' }
$d = $k.GetValue('BasePath') -replace '^\\\\\?\\',''
$v = (New-Object -ComObject Shell.Application).NameSpace($d.Substring(0,2) + '\').Self.ExtendedProperty('System.Volume.BitLockerProtection')
"farm-drive=$v"
$b = try { @(Get-CimInstance Win32_Battery -ErrorAction Stop).Count } catch { "" }
"farm-batteries=$b""#;

/// 1 is on. 2 is off, 3 and 4 are on the way, and 5 is suspended: the key
/// then lies readable on the drive. No answer and any other number say nothing.
#[cfg(not(windows))]
fn windows_answer(text: &str) -> Drive {
    let of = |name| text.lines().find_map(|l| l.trim().strip_prefix(name));
    let encrypted = match of("farm-drive=") {
        Some("1") => "yes",
        Some("2" | "3" | "4" | "5") => "no",
        _ => "unknown",
    };
    let batteries = of("farm-batteries=").and_then(|n| n.parse::<u32>().ok());
    (encrypted, batteries.map(|n| n > 0))
}

/// `lsblk` names every layer below a file system, down to each disk in turn.
/// `yes` needs a `crypt` on the way to every disk: a volume can span several.
#[cfg(not(windows))]
fn linux_answer(types: &str) -> &'static str {
    let (mut crypt, mut closed, mut open) = (false, 0, 0);
    for layer in types.lines().map(str::trim) {
        match layer {
            "crypt" => crypt = true,
            "disk" => {
                *(if crypt { &mut closed } else { &mut open }) += 1;
                crypt = false;
            }
            _ => {}
        }
    }
    match (closed, open) {
        (1.., 0) => "yes",
        (0, 1..) => "no",
        _ => "unknown",
    }
}

/// What a program prints when it succeeds within 30 seconds.
#[cfg(not(windows))]
fn said(program: &str, args: &[&str], dir: &str) -> Option<String> {
    said_bounded(program, args, dir, Duration::from_secs(30))
}

#[cfg(not(windows))]
fn said_bounded(program: &str, args: &[&str], dir: &str, bound: Duration) -> Option<String> {
    use std::io::Read;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if !succeeds(&mut child, bound) {
        return None;
    }
    let mut text = String::new();
    // Far below a pipe's size, so nothing waits for this read.
    child
        .stdout
        .take()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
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
    succeeds(&mut child, bound)
}

/// Whether the program ends well within `bound`; it is stopped if not.
#[cfg(not(windows))]
fn succeeds(child: &mut std::process::Child, bound: Duration) -> bool {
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
            disk_encrypted: "yes".into(),
            laptop: false,
            hardware: Hardware::default(),
            effective_mode: None,
            presence_state: None,
        }
    }

    #[test]
    fn the_report_has_exactly_the_agreed_fields() {
        let v = serde_json::to_value(report(true, true)).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "disk_encrypted",
                "laptop",
                "podman",
                "release_key",
                "update",
                "version",
                "wsl"
            ]
        );
        assert_eq!(v["update"], serde_json::json!({"outcome": "not-checked"}));
        let old: SelfReport = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(old.hardware, Hardware::default());

        let mut new = v;
        new["cpu_model"] = serde_json::json!("Sample CPU");
        new["logical_threads"] = serde_json::json!(8);
        new["effective_mode"] = serde_json::json!("light");
        let report: SelfReport = serde_json::from_value(new.clone()).unwrap();
        assert_eq!(report.hardware.cpu_model.as_deref(), Some("Sample CPU"));
        assert_eq!(report.hardware.logical_threads, Some(8));
        assert_eq!(serde_json::to_value(report).unwrap(), new);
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
        let mut open = report(true, true);
        open.disk_encrypted = "no".into();
        assert!(open.next_steps().is_empty(), "a server in a data centre");
        open.wsl = true;
        assert!(open.next_steps()[0].contains("recovery key"));
        assert_eq!(open.at_risk(), None, "a desktop computer is only warned");
        open.laptop = true;
        assert!(open.at_risk().is_some() && open.next_steps().len() == 1);
        open.wsl = false;
        assert!(open.next_steps()[0].contains("LUKS"));
        open.disk_encrypted = "unknown".into();
        assert!(open.at_risk().is_none() && open.next_steps()[0].contains("Please look"));
        open.laptop = false;
        assert!(open.next_steps().is_empty());
    }

    #[test]
    fn a_laptop_with_an_open_drive_stays_one_after_a_start_or_a_failed_look() {
        let dir = crate::image_store::tests::scratch("saved-drive");
        assert_eq!(saved_drive(&dir), None);
        let mut r = report(true, true);
        r.disk_encrypted = "unknown".into();
        r.save(&dir).unwrap();
        assert_eq!(saved_drive(&dir), None, "then the caller waits for a look");
        r.disk_encrypted = "no".into();
        r.laptop = true;
        r.save(&dir).unwrap();
        assert_eq!(saved_drive(&dir), Some(("no", Some(true))));
        std::fs::remove_dir_all(dir).unwrap();

        let open = ("no", Some(true));
        assert_eq!(still_known(open, ("unknown", None)), open);
        assert_eq!(still_known(open, ("yes", None)), ("yes", Some(true)));
        assert_eq!(still_known(open, ("no", Some(false))), ("no", Some(false)));
    }

    #[test]
    fn only_a_clear_answer_counts_as_encrypted() {
        for (text, want) in [
            ("farm-drive=1\r\n", "yes"),
            ("noise\r\nfarm-drive=2\r\n", "no"),
            ("farm-drive=5\r\n", "no"),
            ("farm-drive=0\r\n", "unknown"),
            ("farm-drive=\r\n", "unknown"),
            ("farm-drive=11\r\n", "unknown"),
            ("", "unknown"),
        ] {
            assert_eq!(windows_answer(text), (want, None), "{text:?}");
        }
        assert_eq!(
            windows_answer("farm-drive=2\r\nfarm-batteries=1\r\n"),
            ("no", Some(true))
        );
        assert_eq!(
            windows_answer("farm-drive=2\r\nfarm-batteries=0\r\n").1,
            Some(false)
        );
        assert_eq!(
            windows_answer("farm-drive=2\r\nfarm-batteries=\r\n").1,
            None
        );
        let dir = crate::image_store::tests::scratch("power-supply");
        assert!(!has_battery(&dir));
        std::fs::create_dir_all(dir.join("mouse")).unwrap();
        std::fs::write(dir.join("mouse/type"), "Battery\n").unwrap();
        std::fs::write(dir.join("mouse/scope"), "Device\n").unwrap();
        assert!(!has_battery(&dir));
        std::fs::create_dir_all(dir.join("BAT0")).unwrap();
        std::fs::write(dir.join("BAT0/type"), "Battery\n").unwrap();
        assert!(has_battery(&dir));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(linux_answer("crypt\npart\ndisk\n"), "yes");
        assert_eq!(linux_answer("part\ndisk\n"), "no");
        assert_eq!(linux_answer("loop\n"), "unknown");
        let two = "lvm\ncrypt\npart\ndisk\ncrypt\npart\ndisk\n";
        assert_eq!(linux_answer(two), "yes");
        let one_open = "lvm\ncrypt\npart\ndisk\npart\ndisk\n";
        assert_eq!(linux_answer(one_open), "unknown");
        assert_eq!(said("sh", &["-c", "echo a; exit 1"], "/"), None);
        assert_eq!(said("sh", &["-c", "echo a"], "/").as_deref(), Some("a\n"));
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
        r = report(true, true);
        r.disk_encrypted = "yes, on C:".into();
        assert!(!r.valid());
        let later = r#"{"version":"0.70.0","update":{"outcome":"current","checked_ms":5,"x":1},"release_key":true,"podman":true,"wsl":true,"added_later":1}"#;
        let later = serde_json::from_str::<SelfReport>(later).unwrap();
        assert!(later.valid() && later.disk_encrypted == "unknown");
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
