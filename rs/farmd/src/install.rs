//! The typed installer backend a GUI calls (#3105, owner 321): one
//! request describes where farmd goes and which farm the tray reads,
//! and plan, apply, and status answer in JSON. No toolkit lives
//! here, and headless modes never load one; the tray adapter is a
//! separate slice over these verbs.
//!
//! Apply is transactional over the files it owns. It stages every
//! new file beside its destination, moves what stands aside, and
//! only then renames anything into place, so a failure partway
//! restores the exact previous set rather than leaving half an
//! install behind. Running it again with the same request changes
//! nothing and says so.
//!
//! Credentials stay out. The request names a token file the operator
//! already has; this code never mints, reads, or copies one.

use crate::*;
use std::os::unix::fs::PermissionsExt;

/// Which farm the tray and dashboard read. The token is a path, and
/// the file at that path is the operator's.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Client {
    /// Reference server, or null beside a backend config.
    pub(crate) server: Option<String>,
    /// Pinned server key, 64 lowercase hex.
    pub(crate) server_key: Option<String>,
    /// Token file the operator already holds.
    pub(crate) token_file: Option<PathBuf>,
    /// HTCondor backend config, instead of the three fields above.
    pub(crate) backend_config: Option<PathBuf>,
    /// This machine's worker config, where it has one.
    pub(crate) worker_config: Option<PathBuf>,
}

/// The client config the installer writes and the tray reads.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientConfig {
    pub(crate) schema: String,
    pub(crate) client: Client,
}

pub(crate) const CLIENT_SCHEMA: &str = "farmd/client/v1";
pub(crate) const REQUEST_SCHEMA: &str = "farmd/install-request/v1";
pub(crate) const REPORT_SCHEMA: &str = "farmd/install/v1";

/// One install request. Paths are absolute, because a GUI shouldn't
/// inherit a working directory's opinion about where home is.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) schema: String,
    /// Install prefix; the binary lands in `bin/` under it.
    pub(crate) prefix: PathBuf,
    /// Where `client.json` goes.
    pub(crate) config_dir: PathBuf,
    /// systemd user units directory.
    pub(crate) units_dir: PathBuf,
    /// Write and enable the tray unit, or remove the managed one.
    pub(crate) tray_autostart: bool,
    pub(crate) client: Client,
}

#[derive(Clone, Serialize)]
pub(crate) struct Action {
    pub(crate) kind: String,
    pub(crate) path: String,
    /// `create|replace|remove|unchanged`.
    pub(crate) action: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct Report {
    pub(crate) schema: String,
    pub(crate) mode: String,
    pub(crate) actions: Vec<Action>,
    pub(crate) changed: bool,
    pub(crate) status: Status,
}

/// What stands on disk, read-only and bounded. Status executes
/// nothing and asks systemd nothing: the enabled link is the fact,
/// and a service manager that isn't running can't hang a tray poll.
#[derive(Clone, Serialize)]
pub(crate) struct Status {
    pub(crate) binary: String,
    /// `absent|present|symlink|other`.
    pub(crate) binary_state: String,
    pub(crate) binary_sha256: Option<String>,
    pub(crate) binary_matches_self: bool,
    pub(crate) client_config: String,
    /// `absent|valid|invalid`.
    pub(crate) client_state: String,
    pub(crate) token_file_present: Option<bool>,
    pub(crate) token_file_mode: Option<String>,
    pub(crate) tray_autostart: TrayAutostart,
    pub(crate) problems: Vec<String>,
}

#[derive(Clone, Serialize)]
pub(crate) struct TrayAutostart {
    pub(crate) unit: String,
    pub(crate) unit_present: bool,
    pub(crate) enabled: bool,
    /// `disabled|enabled|unit-only|link-only`.
    pub(crate) state: String,
}

struct Artifact {
    kind: &'static str,
    path: PathBuf,
    /// None removes the managed file.
    bytes: Option<Vec<u8>>,
    mode: u32,
    /// A symlink target instead of bytes.
    link: Option<PathBuf>,
}

fn absolute(path: &Path, what: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("bad-install-request: {what} must be absolute"));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("bad-install-request: {what} may not carry .."));
    }
    Ok(())
}

pub(crate) fn validate_client(client: &Client) -> Result<(), String> {
    match (
        &client.server,
        &client.server_key,
        &client.token_file,
        &client.backend_config,
    ) {
        (Some(server), Some(key), Some(token), None) => {
            if server.is_empty() || server.len() > 512 || server.chars().any(char::is_control) {
                return Err("bad-install-request: server".into());
            }
            if !sha256_id(key) {
                return Err("bad-install-request: server_key must be 64 lowercase hex".into());
            }
            absolute(token, "token_file")?;
        }
        (None, None, None, Some(backend)) => absolute(backend, "backend_config")?,
        _ => {
            return Err(
                "bad-install-request: a client names server, server_key, and token_file, \
                 or a backend_config, never a mixture"
                    .into(),
            )
        }
    }
    if let Some(w) = &client.worker_config {
        absolute(w, "worker_config")?;
    }
    Ok(())
}

fn validate(request: &Request) -> Result<(), String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(
            "install-root: farmd installs for one user; run it as that user, not root".into(),
        );
    }
    if request.schema != REQUEST_SCHEMA {
        return Err(format!(
            "bad-install-request: schema must be {REQUEST_SCHEMA}"
        ));
    }
    absolute(&request.prefix, "prefix")?;
    absolute(&request.config_dir, "config_dir")?;
    absolute(&request.units_dir, "units_dir")?;
    for (path, what) in [
        (&request.prefix, "prefix"),
        (&request.config_dir, "config_dir"),
        (&request.units_dir, "units_dir"),
    ] {
        let mut at = PathBuf::new();
        for part in path.components() {
            at.push(part);
            if at
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(format!(
                    "bad-install-request: {what} crosses a symlink at {}",
                    at.display()
                ));
            }
        }
    }
    validate_client(&request.client)
}

pub(crate) fn load_client(path: &Path) -> Result<ClientConfig, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("client-config {}: {e}", path.display()))?;
    if bytes.len() > 65536 {
        return Err("client-config: past 64 KiB, which no client config is".into());
    }
    let cfg: ClientConfig =
        serde_json::from_slice(&bytes).map_err(|e| format!("client-config: {e}"))?;
    if cfg.schema != CLIENT_SCHEMA {
        return Err(format!("client-config: schema must be {CLIENT_SCHEMA}"));
    }
    validate_client(&cfg.client)?;
    Ok(cfg)
}

fn systemd_word(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "$$")
            .replace('%', "%%")
            .replace('\n', "\\n")
    )
}

fn tray_unit(binary: &Path, client: &Path) -> Vec<u8> {
    format!(
        "[Unit]\nDescription=farmd tray\nStartLimitIntervalSec=300\nStartLimitBurst=3\nAfter=graphical-session.target\nPartOf=graphical-session.target\n\n[Service]\nExecStart={} tray --client-config {}\nRestart=on-failure\nRestartSec=30\n\n[Install]\nWantedBy=graphical-session.target\n",
        systemd_word(&binary.to_string_lossy()),
        systemd_word(&client.to_string_lossy())
    )
    .into_bytes()
}

/// One in-flight install, written before anything moves. A crash
/// between the backups and the last rename would otherwise leave a
/// mixture nobody could name; the next apply reads this first and
/// restores the previous set before it plans its own.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    entries: Vec<JournalEntry>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalEntry {
    path: PathBuf,
    backup: PathBuf,
    had_existing: bool,
    staged: Option<PathBuf>,
}

fn install_lock(config_dir: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::io::AsRawFd;
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("install mkdir {}: {e}", config_dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(config_dir.join(".install.lock"))
        .map_err(|e| format!("install lock: {e}"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("install-busy: another install holds the lock; wait for it rather than interleaving two transactions".into());
    }
    Ok(file)
}

/// Restore a crashed install, checked: the journal may name only
/// this request's artifacts and backups beside them, so a planted
/// journal can't turn recovery into a delete.
fn recover(request: &Request, items: &[Artifact]) -> Result<(), String> {
    let path = request.config_dir.join("install-journal.json");
    let bytes = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("install-journal: {e}")),
        Ok(bytes) => bytes,
    };
    if bytes.len() > 65536 {
        return Err("install-journal: past 64 KiB".into());
    }
    let journal: Journal = serde_json::from_slice(&bytes)
        .map_err(|e| format!("install-journal: {e}; nothing was touched"))?;
    if journal.schema != "farmd/install-journal/v1" || journal.entries.len() > items.len() {
        return Err("install-journal: shape this build didn't write; nothing was touched".into());
    }
    for entry in &journal.entries {
        let Some(item) = items.iter().find(|a| a.path == entry.path) else {
            return Err(format!(
                "install-journal: {} isn't an artifact of this request",
                entry.path.display()
            ));
        };
        if entry.backup.parent() != item.path.parent()
            || !entry
                .backup
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".farmd-backup-"))
        {
            return Err("install-journal: a backup doesn't sit beside its artifact".into());
        }
    }
    // Duplicates would let one entry restore what another removed.
    let mut seen = std::collections::BTreeSet::new();
    if journal.entries.iter().any(|e| !seen.insert(&e.path)) {
        return Err("install-journal: duplicate artifacts; nothing was touched".into());
    }
    for entry in &journal.entries {
        if let Some(staged) = &entry.staged {
            if staged.parent() != entry.path.parent()
                || !staged
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".farmd-install-"))
            {
                return Err(
                    "install-journal: a staged file doesn't sit beside its artifact".into(),
                );
            }
        }
    }
    for entry in &journal.entries {
        if let Some(staged) = &entry.staged {
            if staged.parent() != entry.path.parent()
                || !staged
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".farmd-install-"))
            {
                return Err(
                    "install-journal: a staged file doesn't sit beside its artifact".into(),
                );
            }
            if staged.symlink_metadata().is_ok() {
                std::fs::remove_file(staged)
                    .map_err(|e| format!("install recovery {}: {e}", staged.display()))?;
            }
        }
        if entry.backup.symlink_metadata().is_ok() {
            if entry.path.symlink_metadata().is_ok() {
                std::fs::remove_file(&entry.path)
                    .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
            }
            std::fs::rename(&entry.backup, &entry.path)
                .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
        } else if !entry.had_existing && entry.path.symlink_metadata().is_ok() {
            std::fs::remove_file(&entry.path)
                .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
        }
    }
    std::fs::remove_file(&path).map_err(|e| format!("install journal: {e}"))?;
    Ok(())
}

fn artifacts(request: &Request, self_bytes: &[u8]) -> Result<Vec<Artifact>, String> {
    let binary = request.prefix.join("bin/farmd");
    let client_path = request.config_dir.join("client.json");
    let unit = request.units_dir.join("farmd-tray.service");
    let link = request
        .units_dir
        .join("graphical-session.target.wants/farmd-tray.service");
    let cfg = ClientConfig {
        schema: CLIENT_SCHEMA.into(),
        client: request.client.clone(),
    };
    let mut client_bytes = serde_json::to_vec_pretty(&cfg).unwrap();
    client_bytes.push(b'\n');
    Ok(vec![
        Artifact {
            kind: "binary",
            path: binary.clone(),
            bytes: Some(self_bytes.to_vec()),
            mode: 0o755,
            link: None,
        },
        Artifact {
            kind: "client-config",
            path: client_path.clone(),
            bytes: Some(client_bytes),
            mode: 0o600,
            link: None,
        },
        Artifact {
            kind: "tray-unit",
            path: unit.clone(),
            bytes: request
                .tray_autostart
                .then(|| tray_unit(&binary, &client_path)),
            mode: 0o644,
            link: None,
        },
        Artifact {
            kind: "tray-enabled-link",
            path: link,
            bytes: None,
            mode: 0o777,
            link: request.tray_autostart.then_some(unit),
        },
    ])
}

fn same(artifact: &Artifact) -> bool {
    let meta = std::fs::symlink_metadata(&artifact.path);
    match (&artifact.bytes, &artifact.link) {
        (None, None) => meta.is_err(),
        (None, Some(target)) => std::fs::read_link(&artifact.path).is_ok_and(|t| &t == target),
        (Some(bytes), None) => meta.is_ok_and(|m| {
            m.is_file()
                && !m.file_type().is_symlink()
                && m.permissions().mode() & 0o777 == artifact.mode
                && std::fs::read(&artifact.path).is_ok_and(|b| &b == bytes)
        }),
        _ => false,
    }
}

fn actions(items: &[Artifact]) -> Vec<Action> {
    items
        .iter()
        .map(|a| Action {
            kind: a.kind.into(),
            path: a.path.to_string_lossy().into_owned(),
            action: if same(a) {
                "unchanged"
            } else if a.bytes.is_none() && a.link.is_none() {
                "remove"
            } else if a.path.symlink_metadata().is_ok() {
                "replace"
            } else {
                "create"
            }
            .into(),
        })
        .collect()
}

/// Commit every changed artifact, or restore every one. Staging
/// happens beside each destination first, so the commit itself is
/// renames on one filesystem; backups keep the previous set until
/// the last rename lands. `fail_at` is the test seam that proves a
/// failure in the middle leaves no partial install.
fn commit(
    request: &Request,
    items: &[Artifact],
    fail_at: Option<usize>,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    let changed: Vec<&Artifact> = items.iter().filter(|a| !same(a)).collect();
    let stamp = format!("{}-{}", std::process::id(), now_ms());
    let mut staged: Vec<Option<PathBuf>> = Vec::new();
    let cleanup = |staged: &[Option<PathBuf>]| {
        for p in staged.iter().flatten() {
            let _ = std::fs::remove_file(p);
        }
    };
    for (i, a) in changed.iter().enumerate() {
        let dir = a
            .path
            .parent()
            .ok_or("install: destination has no parent")?;
        if let Err(e) = std::fs::create_dir_all(dir) {
            cleanup(&staged);
            return Err(format!("install mkdir {}: {e}", dir.display()));
        }
        if a.bytes.is_none() && a.link.is_none() {
            staged.push(None);
            continue;
        }
        let tmp = dir.join(format!(".farmd-install-{stamp}-{i}"));
        let made = (|| -> Result<(), String> {
            if let Some(bytes) = &a.bytes {
                use std::os::unix::fs::OpenOptionsExt;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(a.mode)
                    .open(&tmp)
                    .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
                f.write_all(bytes)
                    .and_then(|()| f.sync_all())
                    .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
                // The umask doesn't get a vote on the final mode.
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(a.mode))
                    .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
            } else if let Some(target) = &a.link {
                std::os::unix::fs::symlink(target, &tmp)
                    .map_err(|e| format!("install stage link {}: {e}", tmp.display()))?;
            }
            Ok(())
        })();
        if let Err(e) = made {
            let _ = std::fs::remove_file(&tmp);
            cleanup(&staged);
            return Err(e);
        }
        staged.push(Some(tmp));
    }
    // Move what stands aside, then rename the staged set in. Any
    // failure restores backups and removes what landed.
    let journal_path = request.config_dir.join("install-journal.json");
    if !changed.is_empty() {
        let journal = Journal {
            schema: "farmd/install-journal/v1".into(),
            entries: changed
                .iter()
                .enumerate()
                .map(|(i, a)| JournalEntry {
                    path: a.path.clone(),
                    backup: a
                        .path
                        .parent()
                        .unwrap()
                        .join(format!(".farmd-backup-{stamp}-{i}")),
                    had_existing: a.path.symlink_metadata().is_ok(),
                    staged: staged[i].clone(),
                })
                .collect(),
        };
        atomic_write(&journal_path, &serde_json::to_vec(&journal).unwrap())?;
    }
    let mut backups: Vec<Option<PathBuf>> = vec![None; changed.len()];
    let mut landed = 0usize;
    let result = (|| -> Result<(), String> {
        for (i, a) in changed.iter().enumerate() {
            if a.path.symlink_metadata().is_ok() {
                if a.path.is_dir() && !a.path.is_symlink() {
                    return Err(format!(
                        "install: {} is a directory, and the installer won't move it",
                        a.path.display()
                    ));
                }
                let backup = a
                    .path
                    .parent()
                    .unwrap()
                    .join(format!(".farmd-backup-{stamp}-{i}"));
                std::fs::rename(&a.path, &backup)
                    .map_err(|e| format!("install backup {}: {e}", a.path.display()))?;
                backups[i] = Some(backup);
            }
        }
        for (i, a) in changed.iter().enumerate() {
            if fail_at == Some(i) {
                return Err("install: injected failure".into());
            }
            if let Some(tmp) = &staged[i] {
                std::fs::rename(tmp, &a.path)
                    .map_err(|e| format!("install commit {}: {e}", a.path.display()))?;
            }
            landed = i + 1;
            progress(a.kind);
        }
        Ok(())
    })();
    if let Err(e) = result {
        let mut rollback = Vec::new();
        for (i, a) in changed.iter().enumerate() {
            if (i < landed || backups[i].is_some()) && a.path.symlink_metadata().is_ok() {
                if let Err(x) = std::fs::remove_file(&a.path) {
                    rollback.push(format!("{}: {x}", a.path.display()));
                }
            }
            if let Some(backup) = &backups[i] {
                if let Err(x) = std::fs::rename(backup, &a.path) {
                    rollback.push(format!("{}: {x}", a.path.display()));
                }
            }
        }
        cleanup(&staged);
        if !rollback.is_empty() {
            // The journal stays exactly where the next apply will
            // look for it, since this rollback didn't finish.
            return Err(format!(
                "{e}; rollback didn't finish ({}), and the journal stands for recovery",
                rollback.join(", ")
            ));
        }
        std::fs::remove_file(&journal_path)
            .map_err(|x| format!("{e}; rolled back, but the journal wouldn't clear: {x}"))?;
        return Err(format!("{e}; the previous install stands unchanged"));
    }
    // The previous binary keeps the name install.sh taught people.
    for (i, a) in changed.iter().enumerate() {
        if let Some(backup) = &backups[i] {
            let done = if a.kind == "binary" {
                std::fs::rename(backup, a.path.with_extension("prev"))
            } else {
                std::fs::remove_file(backup)
            };
            done.map_err(|e| {
                format!(
                    "install cleanup {}: {e}; the journal stands",
                    backup.display()
                )
            })?;
        }
        if let Ok(dir) = std::fs::File::open(a.path.parent().unwrap()) {
            let _ = dir.sync_all();
        }
    }
    if journal_path.exists() {
        std::fs::remove_file(&journal_path).map_err(|e| format!("install journal: {e}"))?;
    }
    Ok(())
}

pub(crate) fn status(request: &Request, self_bytes: &[u8]) -> Status {
    let binary = request.prefix.join("bin/farmd");
    let mut problems = Vec::new();
    let (state, hash) = match std::fs::symlink_metadata(&binary) {
        Err(_) => ("absent", None),
        Ok(m) if m.file_type().is_symlink() => ("symlink", None),
        Ok(m) if m.is_file() && m.len() <= 268_435_456 => (
            "present",
            std::fs::read(&binary).ok().map(|b| sha256_hex(&b)),
        ),
        Ok(_) => ("other", None),
    };
    if state == "absent" {
        problems.push("binary-absent".into());
    }
    let client_path = request.config_dir.join("client.json");
    let (client_state, token_present, token_mode) = if !client_path.exists() {
        problems.push("client-config-absent".into());
        ("absent", None, None)
    } else {
        match load_client(&client_path) {
            Err(_) => {
                problems.push("client-config-invalid".into());
                ("invalid", None, None)
            }
            Ok(cfg) => {
                let token = cfg.client.token_file.as_ref().map(|p| {
                    let m = std::fs::metadata(p).ok();
                    (
                        m.is_some(),
                        m.map(|m| format!("{:03o}", m.permissions().mode() & 0o777)),
                    )
                });
                if token.as_ref().is_some_and(|(present, _)| !present) {
                    problems.push("token-file-absent".into());
                }
                if token
                    .as_ref()
                    .and_then(|(_, m)| m.as_deref())
                    .is_some_and(|m| m != "600")
                {
                    problems.push("token-file-mode".into());
                }
                (
                    "valid",
                    token.as_ref().map(|t| t.0),
                    token.and_then(|t| t.1),
                )
            }
        }
    };
    let unit = request.units_dir.join("farmd-tray.service");
    let link = request
        .units_dir
        .join("graphical-session.target.wants/farmd-tray.service");
    let unit_present = unit.is_file();
    let enabled = std::fs::read_link(&link).is_ok_and(|t| t == unit);
    Status {
        binary: binary.to_string_lossy().into_owned(),
        binary_state: state.into(),
        binary_matches_self: hash.as_deref() == Some(&sha256_hex(self_bytes)),
        binary_sha256: hash,
        client_config: client_path.to_string_lossy().into_owned(),
        client_state: client_state.into(),
        token_file_present: token_present,
        token_file_mode: token_mode,
        tray_autostart: TrayAutostart {
            unit: unit.to_string_lossy().into_owned(),
            unit_present,
            enabled,
            state: match (unit_present, enabled) {
                (true, true) => "enabled",
                (true, false) => "unit-only",
                (false, true) => "link-only",
                (false, false) => "disabled",
            }
            .into(),
        },
        problems,
    }
}

/// What an apply failure means, typed so the page can't misread it.
pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) recovery_owed: bool,
}
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            recovery_owed: false,
        }
    }
}

pub(crate) fn run(mode: &str, request: &Request, self_bytes: &[u8]) -> Result<Report, String> {
    run_progress(mode, request, self_bytes, &|_| {}).map_err(|e| e.message)
}

/// Apply with a word per landed artifact, which is what the
/// walkthrough page draws live. The CLI passes a silent callback,
/// since its report already carries the whole story.
pub(crate) fn run_progress(
    mode: &str,
    request: &Request,
    self_bytes: &[u8],
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Report, Failure> {
    validate(request)?;
    let _locks;
    let items = artifacts(request, self_bytes)?;
    if mode == "apply" {
        _locks = (
            install_lock(&request.config_dir)?,
            install_lock(&request.prefix)?,
        );
        recover(request, &items).map_err(|message| Failure {
            recovery_owed: request.config_dir.join("install-journal.json").exists(),
            message,
        })?;
    }
    let planned = actions(&items);
    let changed = planned.iter().any(|a| a.action != "unchanged");
    if mode == "apply" {
        commit(request, &items, None, progress).map_err(|message| Failure {
            recovery_owed: request.config_dir.join("install-journal.json").exists(),
            message,
        })?;
    } else if mode != "plan" && mode != "status" {
        return Err("usage: farmd install plan|apply|status --request FILE|-"
            .to_string()
            .into());
    }
    Ok(Report {
        schema: REPORT_SCHEMA.into(),
        mode: mode.into(),
        actions: if mode == "status" {
            Vec::new()
        } else {
            planned
        },
        changed: mode == "apply" && changed,
        status: status(request, self_bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("farmd-install-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn request(d: &Path, autostart: bool) -> Request {
        std::fs::create_dir_all(d.join("cred")).unwrap();
        let token = d.join("cred/worker.token");
        if !token.exists() {
            std::fs::write(&token, "canary-token\n").unwrap();
            std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        Request {
            schema: REQUEST_SCHEMA.into(),
            prefix: d.join("prefix"),
            config_dir: d.join("config"),
            units_dir: d.join("units"),
            tray_autostart: autostart,
            client: Client {
                server: Some("unix:/run/farmd.sock".into()),
                server_key: Some("a".repeat(64)),
                token_file: Some(token),
                backend_config: None,
                worker_config: None,
            },
        }
    }

    #[test]
    fn apply_is_idempotent_and_status_names_autostart() {
        let d = scratch("idem");
        let r = request(&d, true);
        let plan = run("plan", &r, b"binary-v1").unwrap();
        assert!(!plan.changed && plan.actions.iter().all(|a| a.action == "create"));
        assert!(!r.prefix.exists(), "a plan wrote something");
        let first = run("apply", &r, b"binary-v1").unwrap();
        assert!(first.changed && first.status.binary_matches_self);
        assert_eq!(first.status.tray_autostart.state, "enabled");
        assert_eq!(first.status.client_state, "valid");
        assert!(
            first.status.problems.is_empty(),
            "{:?}",
            first.status.problems
        );
        let again = run("apply", &r, b"binary-v1").unwrap();
        assert!(!again.changed);
        assert!(again.actions.iter().all(|a| a.action == "unchanged"));
        // The token itself never crosses the report.
        assert!(!serde_json::to_string(&again)
            .unwrap()
            .contains("canary-token"));
        // Turning autostart off removes only the managed pair.
        let off = run("apply", &request(&d, false), b"binary-v1").unwrap();
        assert_eq!(off.status.tray_autostart.state, "disabled");
        assert!(off.status.binary_matches_self);
        // An upgrade keeps the previous binary where install.sh does.
        run("apply", &request(&d, false), b"binary-v2").unwrap();
        assert_eq!(
            std::fs::read(r.prefix.join("bin/farmd.prev")).unwrap(),
            b"binary-v1"
        );
    }

    #[test]
    fn a_failure_in_the_middle_leaves_no_partial_install() {
        let d = scratch("rollback");
        let r = request(&d, true);
        run("apply", &r, b"old-binary").unwrap();
        let mut changed = request(&d, false);
        changed.client.server = Some("127.0.0.1:9999".into());
        let items = artifacts(&changed, b"new-binary").unwrap();
        // Fail at every commit position; the old set must stand whole.
        for at in 0..4 {
            assert!(
                commit(&changed, &items, Some(at), &|_| {}).is_err(),
                "position {at}"
            );
            assert_eq!(
                std::fs::read(r.prefix.join("bin/farmd")).unwrap(),
                b"old-binary",
                "{at}"
            );
            let cfg = load_client(&r.config_dir.join("client.json")).unwrap();
            assert_eq!(
                cfg.client.server.as_deref(),
                Some("unix:/run/farmd.sock"),
                "{at}"
            );
            assert_eq!(
                status(&r, b"old-binary").tray_autostart.state,
                "enabled",
                "{at}"
            );
        }
    }

    #[test]
    fn a_crashed_install_recovers_before_the_next_one() {
        let d = scratch("journal");
        let r = request(&d, true);
        run("apply", &r, b"old-binary").unwrap();
        // A crash after the binary landed and before the rest: the
        // journal and the backup stand, the new binary is in place.
        let binary = r.prefix.join("bin/farmd");
        let backup = r.prefix.join("bin/.farmd-backup-crash-0");
        std::fs::rename(&binary, &backup).unwrap();
        std::fs::write(&binary, b"half-new").unwrap();
        let journal = Journal {
            schema: "farmd/install-journal/v1".into(),
            entries: vec![JournalEntry {
                path: binary.clone(),
                backup,
                had_existing: true,
                staged: None,
            }],
        };
        atomic_write(
            &r.config_dir.join("install-journal.json"),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        let report = run("apply", &r, b"old-binary").unwrap();
        assert!(
            !report.changed,
            "recovery plus the same request changes nothing"
        );
        assert_eq!(std::fs::read(&binary).unwrap(), b"old-binary");
        assert!(!r.config_dir.join("install-journal.json").exists());
        // A planted journal naming anything else touches nothing.
        let journal = Journal {
            schema: "farmd/install-journal/v1".into(),
            entries: vec![JournalEntry {
                path: d.join("elsewhere"),
                backup: d.join(".farmd-backup-x-0"),
                had_existing: false,
                staged: None,
            }],
        };
        atomic_write(
            &r.config_dir.join("install-journal.json"),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        assert!(run("apply", &r, b"old-binary").is_err());
    }

    #[test]
    fn corrupt_or_unreadable_journal_owes_recovery() {
        let d = scratch("corrupt");
        let r = request(&d, true);
        run("apply", &r, b"old").unwrap();
        let j = r.config_dir.join("install-journal.json");
        std::fs::write(&j, b"{not json").unwrap();
        let e = run_progress("apply", &r, b"new", &|_| {}).err().unwrap();
        assert!(e.recovery_owed, "{}", e.message);
        assert_eq!(std::fs::read(&j).unwrap(), b"{not json");
        std::fs::set_permissions(&j, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&j).is_err() {
            let e = run_progress("apply", &r, b"new", &|_| {}).err().unwrap();
            assert!(e.recovery_owed && e.message.contains("install-journal"));
        }
    }

    #[test]
    fn requests_cannot_mix_backends_or_wander() {
        let d = scratch("bad");
        let mut r = request(&d, true);
        r.client.backend_config = Some(d.join("backend.json"));
        assert!(run("plan", &r, b"x")
            .err()
            .unwrap()
            .contains("never a mixture"));
        let mut r = request(&d, true);
        r.prefix = PathBuf::from("relative");
        assert!(run("plan", &r, b"x").is_err());
        let mut r = request(&d, true);
        r.client.server_key = Some("XYZ".into());
        assert!(run("plan", &r, b"x").is_err());
    }
}
