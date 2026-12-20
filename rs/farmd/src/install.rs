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
//! install behind. Dropping the journal is the commit point, and
//! cleaning the backups up comes after it on a best-effort basis,
//! because a cleanup failure the journal outlived would leave
//! recovery holding some backups and not others. Running it again
//! with the same request changes nothing and says so.
//!
//! Credentials stay out. The request names a token file the operator
//! already has; this code never mints, reads, or copies one.
//!
//! Windows runs this same transaction over the same four artifacts,
//! with two batch files standing where Linux has a unit and its
//! enabled link. The differences stay in small helpers for paths,
//! contents, the lock, and what a mode means, because a second
//! rollback and recovery implementation would only drift.

use crate::*;
#[cfg(not(windows))]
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

/// How the walkthrough names the tray step. The step id stays
/// `tray-unit` on both platforms, since ids are the schema and this
/// is only the wording a person reads.
pub(crate) const TRAY_STEP_LABEL: &str = if cfg!(windows) {
    "Write the tray launcher"
} else {
    "Write the tray unit"
};

const BINARY_NAME: &str = if cfg!(windows) { "farmd.exe" } else { "farmd" };
/// The previous binary's whole name, spelled out because
/// `with_extension("prev")` would turn `farmd.exe` into `farmd.prev`
/// and lose what the file is.
const PREVIOUS_BINARY_NAME: &str = if cfg!(windows) {
    "farmd.exe.prev"
} else {
    "farmd.prev"
};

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
    /// systemd user units directory, or the per-user Startup folder
    /// on Windows. The caller supplies it either way.
    pub(crate) units_dir: PathBuf,
    /// Write and enable the tray, or remove the managed pair.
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
/// nothing and asks the service manager nothing: the enabled link,
/// or the Startup stub's exact bytes on Windows, is the fact, and a
/// service manager that isn't running can't hang a tray poll.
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
    /// Unix mode, set exactly and compared exactly. Windows has no
    /// mode to manage, so the field doesn't exist there rather than
    /// sitting unused.
    #[cfg(not(windows))]
    mode: u32,
    /// A symlink target instead of bytes. The Windows stub is bytes,
    /// so this is always None there.
    link: Option<PathBuf>,
}

fn absolute(path: &Path, what: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("bad-install-request: {what} must be absolute"));
    }
    // std calls a root-relative Windows path absolute, but which
    // drive it means depends on the process that happens to read it,
    // so it names no directory a transaction could lock or compare.
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    ) {
        return Err(format!(
            "bad-install-request: {what} must name a drive or a share, \
             not only a root"
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("bad-install-request: {what} may not carry .."));
    }
    Ok(())
}

/// A path split into the components this filesystem compares. The
/// request arrives as JSON, so every path is Unicode before it gets
/// here. Windows folds case and strips a trailing dot or space from
/// each name, which is why `Config.` and `config` are one directory
/// there; Linux compares the names as written, and the same code
/// serves both because the collision it guards against is the same
/// shape on either, only easier to reach where case doesn't count.
/// A short (8.3) name for a directory that doesn't exist yet can't
/// be resolved without the filesystem's help, so that spelling of
/// an overlap isn't caught here.
fn compared_components(path: &Path, fold: bool) -> Vec<String> {
    use std::path::Component;
    path.components()
        .filter_map(|c| match c {
            Component::RootDir => Some("/".to_string()),
            Component::CurDir => None,
            Component::ParentDir => Some("..".to_string()),
            Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy().into_owned();
                Some(if fold {
                    // A verbatim spelling and the ordinary one name
                    // the same drive or share.
                    let text = windows_case_key(&text);
                    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                        format!(r"\\{rest}")
                    } else {
                        text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
                    }
                } else {
                    text
                })
            }
            Component::Normal(name) => {
                let text = name.to_string_lossy().into_owned();
                Some(if fold {
                    windows_case_key(text.trim_end_matches(['.', ' ']))
                } else {
                    text
                })
            }
        })
        .collect()
}

/// Refuse a request whose directories overlap in a way the
/// transaction can't honour, before anything is planned or touched.
///
/// On Windows the tray pair is what made this dangerous: the launcher
/// is `config_dir\farmd-tray.cmd` and the Startup stub is
/// `units_dir\farmd-tray.cmd`, so a request naming one directory for
/// both puts two artifacts with different bytes on one path. The
/// commit renamed both in, the stub won, and what stood was a batch
/// file whose whole body calls itself, while status reported autostart
/// enabled because the stub's bytes did match; a crash in the middle
/// was worse, since the journal then held duplicate paths and recovery
/// refuses those forever. Any two artifacts the filesystem treats as
/// one path refuse here instead, an artifact that needs another to be
/// a directory included, and case differences don't save a request
/// where the filesystem folds them.
///
/// `prefix` naming the config directory deserves its own refusal for
/// a plainer reason. The two locks are then the same `.install.lock`,
/// so an apply used to report `install-busy` against itself — through
/// `share_mode(0)` on Windows and `flock` on Linux — which sends a
/// person looking for another install that doesn't exist. The Windows
/// examples put prefix and config next to each other under
/// `%LOCALAPPDATA%\farmd`, so people would have met it there first.
fn install_path_refusal(
    request: &Request,
    items: &[(&str, PathBuf)],
    fold: bool,
) -> Result<(), String> {
    if compared_components(&request.prefix, fold) == compared_components(&request.config_dir, fold)
    {
        return Err(format!(
            "install-path-collision: prefix and config_dir are the same \
             directory ({}), and the installer locks each of them, so it \
             would only be locking itself out; give the config a directory \
             of its own, under the prefix if you like",
            request.config_dir.display()
        ));
    }
    let keys: Vec<Vec<String>> = items
        .iter()
        .map(|(_, path)| compared_components(path, fold))
        .collect();
    for (i, a) in keys.iter().enumerate() {
        for (j, b) in keys.iter().enumerate().skip(i + 1) {
            if path_keys_collide(a, b) {
                return Err(format!(
                    "install-path-collision: {} at {} and {} at {} are one \
                     path on this filesystem{}, so one transaction can't \
                     write both; point prefix, config_dir, and units_dir at \
                     directories that don't overlap like that",
                    items[i].0,
                    items[i].1.display(),
                    items[j].0,
                    items[j].1.display(),
                    if fold { ", which folds case" } else { "" }
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_client(client: &Client) -> Result<(), String> {
    // A Windows client speaks only to a reference server over
    // numeric loopback TCP. Refusing the rest here, by the same
    // names the commands use, means the installer can't write a
    // config the tray couldn't use, and a planted client.json reads
    // back as the same refusal. The checks come first so a backend
    // config is named as what it is, not as a mixture.
    #[cfg(windows)]
    {
        if client.backend_config.is_some() {
            return Err("windows-client-only: backend_config names the HTCondor backend, and there's no Windows backend; name a reference server over loopback TCP instead".into());
        }
        if client.worker_config.is_some() {
            return Err("windows-client-only: worker_config names this machine's worker, and there's no Windows worker".into());
        }
        if client
            .server
            .as_deref()
            .is_some_and(|s| s.starts_with("unix:"))
        {
            return Err("unix-socket-unsupported: a unix: server doesn't exist on Windows; forward the farm over numeric loopback TCP instead".into());
        }
    }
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
    // Windows has no root refusal and asks for no elevation, since
    // every path the caller supplies belongs to the one user.
    #[cfg(not(windows))]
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
    // Overlapping directories refuse at validation time too, so a
    // plan says so instead of promising an apply that would write
    // two artifacts onto one path or lock itself out.
    let (tray, enables) = tray_paths(request);
    install_path_refusal(
        request,
        &[
            ("binary", binary_path(request)),
            ("client-config", request.config_dir.join("client.json")),
            ("tray-unit", tray),
            ("tray-enabled-link", enables),
        ],
        cfg!(windows),
    )?;
    // std reports a Windows reparse point as a symlink, so this
    // refuses a junction or a directory symlink on that platform
    // too. A junction would otherwise let the transaction land
    // somewhere the request never named, exactly as a symlink would.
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
    // Batch paths are refused at validation time, so a plan refuses
    // them too rather than promising an apply that can't happen.
    // All three directories count while autostart is on: the
    // launcher names the first two, and cmd parses the Startup
    // stub's own path when the shell runs it. With autostart off no
    // batch file is written, so a plainer tray path isn't a reason
    // to refuse the client itself.
    #[cfg(windows)]
    if request.tray_autostart {
        batch_path(&request.prefix, "prefix")?;
        batch_path(&request.config_dir, "config_dir")?;
        batch_path(&request.units_dir, "units_dir")?;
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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
fn tray_unit(binary: &Path, client: &Path) -> Vec<u8> {
    format!(
        "[Unit]\nDescription=farmd tray\nStartLimitIntervalSec=300\nStartLimitBurst=3\nAfter=graphical-session.target\nPartOf=graphical-session.target\n\n[Service]\nExecStart={} tray --client-config {}\nRestart=on-failure\nRestartSec=30\n\n[Install]\nWantedBy=graphical-session.target\n",
        systemd_word(&binary.to_string_lossy()),
        systemd_word(&client.to_string_lossy())
    )
    .into_bytes()
}

/// Whether a path can ride a batch file at all. Quoting isn't
/// enough, because cmd expands `%NAME%` even inside quotes and
/// expands `!NAME!` the same way wherever delayed expansion is on,
/// while a quote ends the quoting and a control character can end
/// the line. There's no escape that covers all of those, so the
/// path refuses by name instead. A path that isn't Unicode refuses
/// for the plainer reason that UTF-8 bytes can't name it faithfully.
#[cfg(any(windows, test))]
fn batch_path(path: &Path, what: &str) -> Result<(), String> {
    let Some(text) = path.to_str() else {
        return Err(format!(
            "install-batch-path: {what} isn't valid Unicode, and a batch file can't name it faithfully; install the tray under a plainer path, or turn tray autostart off"
        ));
    };
    let bad = text.chars().find_map(|c| match c {
        '%' => Some("%"),
        '!' => Some("!"),
        '"' => Some("a quote"),
        c if c.is_control() => Some("a control character"),
        _ => None,
    });
    match bad {
        Some(bad) => Err(format!(
            "install-batch-path: {what} carries {bad}, which a batch file can't carry safely because cmd expands % and ! even inside quotes; install the tray under a plainer path, or turn tray autostart off"
        )),
        None => Ok(()),
    }
}

/// The managed launcher beside client.json, as pure bytes so the
/// Linux suite can pin them. The file is UTF-8 without a byte-order
/// mark, which cmd wouldn't strip from the first line, and
/// `chcp 65001` is what makes cmd read the paths that follow as
/// UTF-8. `start /b` matters as much as `--detach-console`: run
/// directly, cmd would wait for the tray and its console window
/// would live as long as the tray does, whatever the tray detached
/// itself from. Output goes to nul because a detached tray has no
/// console worth printing to, and the handles stay valid.
#[cfg(any(windows, test))]
fn tray_launcher(binary: &Path, client: &Path) -> Vec<u8> {
    format!(
        "@echo off\r\nchcp 65001 >nul\r\nstart \"\" /b \"{}\" tray --client-config \"{}\" --detach-console >nul 2>&1\r\n",
        binary.display(),
        client.display()
    )
    .into_bytes()
}

/// The Startup stub, which does nothing but call the launcher.
/// Keeping the real command in the config directory means the stub's
/// bytes are a complete test of whether autostart is enabled, and
/// an edit to the stub reads as not enabled rather than as close enough.
#[cfg(any(windows, test))]
fn tray_stub(launcher: &Path) -> Vec<u8> {
    format!(
        "@echo off\r\nchcp 65001 >nul\r\ncall \"{}\"\r\n",
        launcher.display()
    )
    .into_bytes()
}

// More of the platform seam: where files go, what counts as the
// same file, and how a rename or a removal behaves. The lock, the
// tray pair, and staging sit beside their callers below, and the
// journal, rollback, and recovery stay shared.

fn binary_path(request: &Request) -> PathBuf {
    request.prefix.join("bin").join(BINARY_NAME)
}

/// The managed tray file and the file that enables it.
#[cfg(not(windows))]
fn tray_paths(request: &Request) -> (PathBuf, PathBuf) {
    (
        request.units_dir.join("farmd-tray.service"),
        request
            .units_dir
            .join("graphical-session.target.wants")
            .join("farmd-tray.service"),
    )
}
/// The launcher in the config directory and the stub in the Startup
/// folder the caller supplied as `units_dir`.
#[cfg(windows)]
fn tray_paths(request: &Request) -> (PathBuf, PathBuf) {
    (
        request.config_dir.join("farmd-tray.cmd"),
        request.units_dir.join("farmd-tray.cmd"),
    )
}

#[cfg(not(windows))]
fn tray_enabled(tray: &Path, enables: &Path) -> bool {
    std::fs::read_link(enables).is_ok_and(|t| t.as_path() == tray)
}
/// Enabled means the stub is an ordinary file holding exactly the
/// bytes we'd write. Status proves the managed files and nothing
/// more, so Task Manager's own StartupApproved switch isn't in
/// this answer; the docs say that plainly.
#[cfg(windows)]
fn tray_enabled(launcher: &Path, stub: &Path) -> bool {
    std::fs::symlink_metadata(stub).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        && std::fs::read(stub).is_ok_and(|b| b == tray_stub(launcher))
}

#[cfg(not(windows))]
fn mode_matches(artifact: &Artifact, meta: &std::fs::Metadata) -> bool {
    meta.permissions().mode() & 0o777 == artifact.mode
}
/// Windows compares bytes alone. Attributes and ACLs aren't part of
/// the managed set, so a read-only file with the right bytes is
/// unchanged rather than a reason to rewrite it.
#[cfg(windows)]
fn mode_matches(_artifact: &Artifact, _meta: &std::fs::Metadata) -> bool {
    true
}

#[cfg(not(windows))]
fn token_file_mode(meta: &std::fs::Metadata) -> Option<String> {
    Some(format!("{:03o}", meta.permissions().mode() & 0o777))
}
/// Null, which is the one status combination Linux never produces:
/// `token_file_mode` is null and the `token-file-mode` problem
/// doesn't fire, because that problem is keyed on a mode being
/// there at all. Whether an ACL keeps the token private is a
/// question for the code that reads it, and the installer never
/// reads it.
#[cfg(windows)]
fn token_file_mode(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

#[cfg(not(windows))]
fn rename_managed(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}
#[cfg(not(windows))]
fn remove_managed(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path)
}

/// Antivirus and search indexing hold a fresh executable open for a
/// moment, and Windows answers a rename or a removal in that window
/// with a sharing violation or access denied rather than letting it
/// through. The bound is twenty attempts a tenth of a second apart,
/// about two seconds: long enough for a scan to let go, and short
/// enough that a real refusal still reports promptly. Only those
/// two errors retry, so a missing file or a full disk fails at once.
#[cfg(windows)]
fn retry_managed(mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    for attempt in 0..20 {
        match op() {
            Err(e)
                if attempt + 1 < 20
                    && matches!(
                        e.raw_os_error(),
                        Some(ACCESS_DENIED) | Some(SHARING_VIOLATION)
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
    unreachable!("the last attempt returns whatever it got")
}

/// Clear a read-only bit the transaction is about to move or remove
/// past. A reparse point is left alone, since following one would
/// change attributes on a file the request never named.
// The lint guards Unix, where clearing read-only through std makes
// a file world-writable. This function only exists on Windows, and
// there the call clears the one attribute and touches no ACL.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_symlink() && meta.permissions().readonly() {
        let mut permissions = meta.permissions();
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}
#[cfg(windows)]
fn rename_managed(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_managed(|| {
        // Read-only can deny the rename from either end. The
        // destination matters for farmd.exe.prev, which is the one
        // rename here that replaces a file already standing; std
        // replaces an ordinary destination on Windows, as it does
        // on Linux.
        clear_readonly(from);
        clear_readonly(to);
        std::fs::rename(from, to)
    })
}
#[cfg(windows)]
fn remove_managed(path: &Path) -> std::io::Result<()> {
    retry_managed(|| {
        clear_readonly(path);
        std::fs::remove_file(path)
    })
}

/// Move a managed file aside and then try to remove it, rather than
/// removing it where it stands. Windows won't delete a running
/// image, but it will rename one, and that's the whole wedge this
/// avoids: recovery used to delete the standing binary before
/// restoring its backup, so a tray somebody started from the new
/// `farmd.exe` after a crash made every later apply fail the same
/// way, without the error saying that quitting the tray was the way
/// out. Renaming aside works whether the file is running or not,
/// which is what the rest of the sequence already relies on. The
/// removal afterwards is best effort, since a running image can't be
/// deleted under its new name either; what matters is that the
/// managed name is free, and a leftover `.farmd-discarded-*` beside
/// it is untidy rather than wrong. A directory is left standing and
/// named, because the installer never wrote one there.
fn discard_managed(path: &Path) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static DISCARDS: AtomicU64 = AtomicU64::new(0);
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        return Err(std::io::Error::other(
            "is a directory, and the installer won't move it",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("a managed file has no parent directory"))?;
    let aside = parent.join(format!(
        ".farmd-discarded-{}-{}-{}",
        std::process::id(),
        now_ms(),
        DISCARDS.fetch_add(1, Ordering::Relaxed)
    ));
    rename_managed(path, &aside)?;
    let _ = remove_managed(&aside);
    Ok(())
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

const INSTALL_BUSY: &str = "install-busy: another install holds the lock; wait for it rather than interleaving two transactions";

#[cfg(not(windows))]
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
        return Err(INSTALL_BUSY.into());
    }
    Ok(file)
}

/// The open handle is the lock here. `share_mode(0)` asks Windows
/// for the file alone, so a second install gets a sharing violation
/// (32) rather than a handle, and a crash releases it because the
/// handle closes with the process. The lock file itself stays,
/// exactly as it does on Linux.
#[cfg(windows)]
fn install_lock(config_dir: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("install mkdir {}: {e}", config_dir.display()))?;
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .share_mode(0)
        .open(config_dir.join(".install.lock"))
        .map_err(|e| {
            if e.raw_os_error() == Some(32) {
                INSTALL_BUSY.into()
            } else {
                format!("install lock: {e}")
            }
        })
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
        // Everything standing in the way moves aside rather than
        // being deleted, because the standing binary may well be
        // the tray somebody started after the crash. If a backup
        // then won't rename in, the journal and the backup both
        // stand, so the next apply tries the same recovery again
        // instead of meeting a set that's half restored.
        if let Some(staged) = &entry.staged {
            if staged.symlink_metadata().is_ok() {
                discard_managed(staged)
                    .map_err(|e| format!("install recovery {}: {e}", staged.display()))?;
            }
        }
        if entry.backup.symlink_metadata().is_ok() {
            if entry.path.symlink_metadata().is_ok() {
                discard_managed(&entry.path)
                    .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
            }
            rename_managed(&entry.backup, &entry.path)
                .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
        } else if !entry.had_existing && entry.path.symlink_metadata().is_ok() {
            discard_managed(&entry.path)
                .map_err(|e| format!("install recovery {}: {e}", entry.path.display()))?;
        }
    }
    remove_managed(&path).map_err(|e| format!("install journal: {e}"))?;
    Ok(())
}

/// The tray pair, in the last two artifact slots. Both platforms
/// keep the v1 kinds and the order, because the walkthrough and any
/// script reading the report shouldn't need to know which platform
/// wrote it; only the paths and the contents differ.
#[cfg(not(windows))]
fn tray_artifacts(request: &Request, binary: &Path, client: &Path) -> [Artifact; 2] {
    let (unit, link) = tray_paths(request);
    [
        Artifact {
            kind: "tray-unit",
            path: unit.clone(),
            bytes: request.tray_autostart.then(|| tray_unit(binary, client)),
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
    ]
}
/// Two ordinary files on Windows, so the journal, the rollback, and
/// all four autostart states stay true. A Run key wouldn't be part
/// of the transaction at all, and a lone shortcut would make one of
/// the walkthrough steps lie.
#[cfg(windows)]
fn tray_artifacts(request: &Request, binary: &Path, client: &Path) -> [Artifact; 2] {
    let (launcher, stub) = tray_paths(request);
    [
        Artifact {
            kind: "tray-unit",
            path: launcher.clone(),
            bytes: request
                .tray_autostart
                .then(|| tray_launcher(binary, client)),
            link: None,
        },
        Artifact {
            kind: "tray-enabled-link",
            path: stub,
            bytes: request.tray_autostart.then(|| tray_stub(&launcher)),
            link: None,
        },
    ]
}

fn artifacts(request: &Request, self_bytes: &[u8]) -> Result<Vec<Artifact>, String> {
    let binary = binary_path(request);
    let client_path = request.config_dir.join("client.json");
    let cfg = ClientConfig {
        schema: CLIENT_SCHEMA.into(),
        client: request.client.clone(),
    };
    let mut client_bytes = serde_json::to_vec_pretty(&cfg).unwrap();
    client_bytes.push(b'\n');
    let mut items = vec![
        Artifact {
            kind: "binary",
            path: binary.clone(),
            bytes: Some(self_bytes.to_vec()),
            #[cfg(not(windows))]
            mode: 0o755,
            link: None,
        },
        Artifact {
            kind: "client-config",
            path: client_path.clone(),
            bytes: Some(client_bytes),
            #[cfg(not(windows))]
            mode: 0o600,
            link: None,
        },
    ];
    items.extend(tray_artifacts(request, &binary, &client_path));
    Ok(items)
}

fn same(artifact: &Artifact) -> bool {
    let meta = std::fs::symlink_metadata(&artifact.path);
    match (&artifact.bytes, &artifact.link) {
        (None, None) => meta.is_err(),
        (None, Some(target)) => std::fs::read_link(&artifact.path).is_ok_and(|t| &t == target),
        (Some(bytes), None) => meta.is_ok_and(|m| {
            m.is_file()
                && !m.file_type().is_symlink()
                && mode_matches(artifact, &m)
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

/// Write one staged artifact beside its destination, synced before
/// any rename can put it in place.
#[cfg(not(windows))]
fn stage_artifact(artifact: &Artifact, tmp: &Path) -> Result<(), String> {
    if let Some(bytes) = &artifact.bytes {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(artifact.mode)
            .open(tmp)
            .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
        // The umask doesn't get a vote on the final mode.
        std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(artifact.mode))
            .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
    } else if let Some(target) = &artifact.link {
        std::os::unix::fs::symlink(target, tmp)
            .map_err(|e| format!("install stage link {}: {e}", tmp.display()))?;
    }
    Ok(())
}
/// Bytes only, since Windows has neither a mode to set nor a link to
/// make: the stub is a file like the rest. The new file takes the
/// destination directory's ACL, which is the per-user directory the
/// caller chose.
#[cfg(windows)]
fn stage_artifact(artifact: &Artifact, tmp: &Path) -> Result<(), String> {
    let bytes = artifact
        .bytes
        .as_ref()
        .ok_or("install: a Windows artifact carries bytes or removes a file, never a link")?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .map_err(|e| format!("install stage {}: {e}", tmp.display()))?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("install stage {}: {e}", tmp.display()))
}

/// Commit every changed artifact, or restore every one. Staging
/// happens beside each destination first, so the commit itself is
/// renames on one filesystem; backups keep the previous set until
/// the last rename lands. `fail_at` is the test seam that proves a
/// failure in the middle leaves no partial install. Self-copy rides
/// the same sequence on Windows, and that's the point: Windows
/// won't write over or delete a running image, but it will rename
/// one, so the running farmd.exe moves aside and the staged one
/// takes its name.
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
            let _ = remove_managed(p);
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
        let made = stage_artifact(a, &tmp);
        if let Err(e) = made {
            let _ = remove_managed(&tmp);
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
                rename_managed(&a.path, &backup)
                    .map_err(|e| format!("install backup {}: {e}", a.path.display()))?;
                backups[i] = Some(backup);
            }
        }
        for (i, a) in changed.iter().enumerate() {
            if fail_at == Some(i) {
                return Err("install: injected failure".into());
            }
            if let Some(tmp) = &staged[i] {
                rename_managed(tmp, &a.path)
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
                // Aside, not deleted, for recovery's reason: a file
                // that landed a moment ago may already be running.
                if let Err(x) = discard_managed(&a.path) {
                    rollback.push(format!("{}: {x}", a.path.display()));
                }
            }
            if let Some(backup) = &backups[i] {
                if let Err(x) = rename_managed(backup, &a.path) {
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
        remove_managed(&journal_path)
            .map_err(|x| format!("{e}; rolled back, but the journal wouldn't clear: {x}"))?;
        return Err(format!("{e}; the previous install stands unchanged"));
    }
    // Every rename landed, so sync the directories before the
    // journal goes. Best effort, and on Windows it simply doesn't
    // happen: std won't open a directory this way. Each staged file
    // was synced before its rename, which is the part that matters.
    for a in &changed {
        if let Ok(dir) = std::fs::File::open(a.path.parent().unwrap()) {
            let _ = dir.sync_all();
        }
    }
    // Dropping the journal is the commit point, and it comes before
    // any backup is touched. The journal used to go last, after the
    // binary backup had already become farmd.exe.prev and the other
    // backups were gone, so a cleanup failure in between — antivirus
    // holding a fresh tree past the two-second retry is the ordinary
    // way on Windows — left recovery keeping the new binary, whose
    // backup no longer existed, and restoring the old config and
    // launcher beside it. That's exactly the half-install this
    // transaction promises not to leave. Now either the journal
    // stands with every backup still beside its artifact, and the
    // next apply restores the previous set whole, or the journal is
    // gone and the new set is the install.
    if !changed.is_empty() {
        remove_managed(&journal_path).map_err(|e| {
            format!(
                "install journal: {e}; the new set landed, but the journal \
                 stands with its backups, so the next apply restores the \
                 previous set before it applies its own"
            )
        })?;
    }
    // Cleanup is best effort, because nothing here can un-land the
    // install and failing the apply over a leftover would say the
    // opposite of what happened. The previous binary keeps the name
    // install.sh taught people, spelled farmd.exe.prev on Windows,
    // where the rename can happen; a backup that won't move or won't
    // delete stays as a `.farmd-backup-*` file beside its artifact,
    // which a person may delete and a later apply ignores.
    for (i, a) in changed.iter().enumerate() {
        if let Some(backup) = &backups[i] {
            let _ = if a.kind == "binary" {
                rename_managed(backup, &a.path.with_file_name(PREVIOUS_BINARY_NAME))
            } else {
                remove_managed(backup)
            };
        }
    }
    Ok(())
}

pub(crate) fn status(request: &Request, self_bytes: &[u8]) -> Status {
    let binary = binary_path(request);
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
                    (m.is_some(), m.as_ref().and_then(token_file_mode))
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
    // `unit` names the launcher on Windows. The field keeps its v1
    // name for the same reason the artifact kinds do.
    let (unit, enables) = tray_paths(request);
    let unit_present = unit.is_file();
    let enabled = tray_enabled(&unit, &enables);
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

    // The original five tests stay Linux tests, because their
    // fixture names a unix: server and they assert modes. Windows
    // mirrors the ones that carry weight further down, and the batch
    // rendering runs everywhere.
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("farmd-install-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    #[cfg(not(windows))]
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

    #[cfg(not(windows))]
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

    #[cfg(not(windows))]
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

    #[cfg(not(windows))]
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

    #[cfg(not(windows))]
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

    #[cfg(not(windows))]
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

    /// Paths with spaces, an ampersand, and non-ASCII ride inside
    /// quotes unchanged, and the line endings are cmd's.
    #[test]
    fn tray_batch_files_are_exact_bytes() {
        let binary = Path::new(r"C:\Users\a b & café\farmd\bin\farmd.exe");
        let client = Path::new(r"C:\Users\a b & café\config\client.json");
        assert_eq!(
            tray_launcher(binary, client),
            "@echo off\r\nchcp 65001 >nul\r\nstart \"\" /b \"C:\\Users\\a b & café\\farmd\\bin\\farmd.exe\" tray --client-config \"C:\\Users\\a b & café\\config\\client.json\" --detach-console >nul 2>&1\r\n"
                .as_bytes()
        );
        assert_eq!(
            tray_stub(Path::new(r"C:\Users\a b & café\config\farmd-tray.cmd")),
            "@echo off\r\nchcp 65001 >nul\r\ncall \"C:\\Users\\a b & café\\config\\farmd-tray.cmd\"\r\n"
                .as_bytes()
        );
        // The wording the walkthrough reads, pinned on both targets.
        #[cfg(windows)]
        assert_eq!(TRAY_STEP_LABEL, "Write the tray launcher");
        #[cfg(not(windows))]
        assert_eq!(TRAY_STEP_LABEL, "Write the tray unit");
    }

    #[test]
    fn batch_paths_refuse_what_quoting_cant_hold() {
        for (path, said) in [
            (PathBuf::from(r"C:\pre%PATH%fix"), "%"),
            (PathBuf::from(r"C:\con!fig"), "!"),
            (PathBuf::from("C:\\a\"b"), "a quote"),
            (PathBuf::from("C:\\a\nb"), "a control character"),
            (PathBuf::from("C:\\a\rb"), "a control character"),
            (PathBuf::from("C:\\a\tb"), "a control character"),
            (PathBuf::from("C:\\a\u{7f}b"), "a control character"),
        ] {
            let e = batch_path(&path, "prefix").err().unwrap();
            assert!(e.starts_with("install-batch-path: prefix"), "{e}");
            assert!(e.contains(said), "{e}");
        }
        // Ordinary Windows awkwardness passes, because quotes do
        // hold all of this.
        for plain in [
            r"C:\Program Files (x86)\a b & sons",
            r"C:\Users\café\farmd",
            r"D:\a^ b;c,d=e",
        ] {
            assert!(batch_path(Path::new(plain), "prefix").is_ok(), "{plain}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = PathBuf::from(std::ffi::OsString::from_vec(b"C:\\bad-\xff".to_vec()));
            assert!(batch_path(&bad, "config_dir")
                .err()
                .unwrap()
                .starts_with("install-batch-path: config_dir"));
        }
    }

    /// A Windows request under the temp directory, wherever that is.
    /// The token file stands there and the installer never reads it.
    #[cfg(windows)]
    fn windows_request(d: &Path, autostart: bool) -> Request {
        std::fs::create_dir_all(d.join("cred")).unwrap();
        let token = d.join("cred").join("worker.token");
        if !token.exists() {
            std::fs::write(&token, "canary-token\n").unwrap();
        }
        Request {
            schema: REQUEST_SCHEMA.into(),
            prefix: d.join("prefix"),
            config_dir: d.join("config"),
            units_dir: d.join("Startup"),
            tray_autostart: autostart,
            client: Client {
                server: Some("127.0.0.1:7411".into()),
                server_key: Some("a".repeat(64)),
                token_file: Some(token),
                backend_config: None,
                worker_config: None,
            },
        }
    }
    #[cfg(windows)]
    fn set_readonly(path: &Path, readonly: bool) {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(readonly);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_apply_is_idempotent_and_status_names_every_autostart_state() {
        let d = scratch("win-idem");
        let r = windows_request(&d, true);
        let binary = r.prefix.join("bin").join("farmd.exe");
        let launcher = r.config_dir.join("farmd-tray.cmd");
        let stub = r.units_dir.join("farmd-tray.cmd");
        let plan = run("plan", &r, b"binary-v1").unwrap();
        assert!(!plan.changed && plan.actions.iter().all(|a| a.action == "create"));
        assert_eq!(
            plan.actions
                .iter()
                .map(|a| a.kind.as_str())
                .collect::<Vec<_>>(),
            ["binary", "client-config", "tray-unit", "tray-enabled-link"]
        );
        assert_eq!(
            plan.actions
                .iter()
                .map(|a| PathBuf::from(&a.path))
                .collect::<Vec<_>>(),
            [
                binary.clone(),
                r.config_dir.join("client.json"),
                launcher.clone(),
                stub.clone()
            ]
        );
        assert!(!r.prefix.exists(), "a plan wrote something");
        let first = run("apply", &r, b"binary-v1").unwrap();
        assert!(first.changed && first.status.binary_matches_self);
        assert_eq!(first.status.tray_autostart.state, "enabled");
        assert_eq!(
            first.status.tray_autostart.unit,
            launcher.to_string_lossy().into_owned()
        );
        assert_eq!(first.status.client_state, "valid");
        // The Windows-only combination: no mode, and no problem.
        assert_eq!(first.status.token_file_present, Some(true));
        assert_eq!(first.status.token_file_mode, None);
        assert!(
            first.status.problems.is_empty(),
            "{:?}",
            first.status.problems
        );
        assert_eq!(
            std::fs::read(&launcher).unwrap(),
            tray_launcher(&binary, &r.config_dir.join("client.json"))
        );
        assert_eq!(std::fs::read(&stub).unwrap(), tray_stub(&launcher));
        let again = run("apply", &r, b"binary-v1").unwrap();
        assert!(!again.changed);
        assert!(again.actions.iter().all(|a| a.action == "unchanged"));
        assert!(!serde_json::to_string(&again)
            .unwrap()
            .contains("canary-token"));
        // An edited stub isn't enabled, however close it looks.
        std::fs::write(&stub, b"@echo off\r\n").unwrap();
        assert_eq!(status(&r, b"binary-v1").tray_autostart.state, "unit-only");
        run("apply", &r, b"binary-v1").unwrap();
        assert_eq!(status(&r, b"binary-v1").tray_autostart.state, "enabled");
        // The stub alone, pointing at a launcher that went away.
        std::fs::remove_file(&launcher).unwrap();
        assert_eq!(status(&r, b"binary-v1").tray_autostart.state, "link-only");
        run("apply", &r, b"binary-v1").unwrap();
        // Turning autostart off removes only the managed pair.
        let off = run("apply", &windows_request(&d, false), b"binary-v1").unwrap();
        assert_eq!(off.status.tray_autostart.state, "disabled");
        assert!(off.status.binary_matches_self);
        assert!(!launcher.exists() && !stub.exists());
        // An upgrade keeps the previous binary under its whole name.
        run("apply", &windows_request(&d, false), b"binary-v2").unwrap();
        assert_eq!(
            std::fs::read(r.prefix.join("bin").join("farmd.exe.prev")).unwrap(),
            b"binary-v1"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_failure_in_the_middle_leaves_no_partial_install() {
        let d = scratch("win-rollback");
        let r = windows_request(&d, true);
        run("apply", &r, b"old-binary").unwrap();
        let launcher = r.config_dir.join("farmd-tray.cmd");
        let stub = r.units_dir.join("farmd-tray.cmd");
        let (launcher_bytes, stub_bytes) = (
            std::fs::read(&launcher).unwrap(),
            std::fs::read(&stub).unwrap(),
        );
        let mut changed = windows_request(&d, false);
        changed.client.server = Some("127.0.0.1:9999".into());
        let items = artifacts(&changed, b"new-binary").unwrap();
        // Fail at every commit position; the old set must stand whole.
        for at in 0..4 {
            assert!(
                commit(&changed, &items, Some(at), &|_| {}).is_err(),
                "position {at}"
            );
            assert_eq!(
                std::fs::read(r.prefix.join("bin").join("farmd.exe")).unwrap(),
                b"old-binary",
                "{at}"
            );
            let cfg = load_client(&r.config_dir.join("client.json")).unwrap();
            assert_eq!(cfg.client.server.as_deref(), Some("127.0.0.1:7411"), "{at}");
            assert_eq!(std::fs::read(&launcher).unwrap(), launcher_bytes, "{at}");
            assert_eq!(std::fs::read(&stub).unwrap(), stub_bytes, "{at}");
            assert_eq!(
                status(&r, b"old-binary").tray_autostart.state,
                "enabled",
                "{at}"
            );
            assert!(!r.config_dir.join("install-journal.json").exists(), "{at}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_crashed_install_recovers_before_the_next_one() {
        let d = scratch("win-journal");
        let r = windows_request(&d, true);
        run("apply", &r, b"old-binary").unwrap();
        // A crash after the binary landed and before the rest: the
        // journal and the backup stand, the new binary is in place.
        let binary = r.prefix.join("bin").join("farmd.exe");
        let backup = r.prefix.join("bin").join(".farmd-backup-crash-0");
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
        assert_eq!(std::fs::read(&binary).unwrap(), b"old-binary");
        // A journal that isn't one owes recovery, and it stands.
        let j = r.config_dir.join("install-journal.json");
        std::fs::write(&j, b"{not json").unwrap();
        let e = run_progress("apply", &r, b"new", &|_| {}).err().unwrap();
        assert!(e.recovery_owed, "{}", e.message);
        assert_eq!(std::fs::read(&j).unwrap(), b"{not json");
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_only_files_dont_wedge_an_upgrade() {
        let d = scratch("win-readonly");
        let r = windows_request(&d, true);
        run("apply", &r, b"binary-v1").unwrap();
        let binary = r.prefix.join("bin").join("farmd.exe");
        let previous = r.prefix.join("bin").join("farmd.exe.prev");
        let launcher = r.config_dir.join("farmd-tray.cmd");
        // The binary, the config, and the launcher all read-only,
        // then everything changes at once: backups have to move
        // aside and the managed ones have to be removable after.
        set_readonly(&binary, true);
        set_readonly(&r.config_dir.join("client.json"), true);
        set_readonly(&launcher, true);
        let mut changed = windows_request(&d, false);
        changed.client.server = Some("127.0.0.1:9999".into());
        run("apply", &changed, b"binary-v2").unwrap();
        assert_eq!(std::fs::read(&binary).unwrap(), b"binary-v2");
        assert_eq!(std::fs::read(&previous).unwrap(), b"binary-v1");
        assert!(!launcher.exists());
        assert_eq!(
            load_client(&r.config_dir.join("client.json"))
                .unwrap()
                .client
                .server
                .as_deref(),
            Some("127.0.0.1:9999")
        );
        // A read-only farmd.exe.prev already standing is replaced by
        // the next upgrade, which is the one rename that lands on a
        // file that's already there.
        set_readonly(&previous, true);
        run("apply", &changed, b"binary-v3").unwrap();
        assert_eq!(std::fs::read(&binary).unwrap(), b"binary-v3");
        assert_eq!(std::fs::read(&previous).unwrap(), b"binary-v2");
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_held_lock_refuses_a_second_install() {
        let d = scratch("win-lock");
        let r = windows_request(&d, true);
        let held = install_lock(&r.config_dir).unwrap();
        let e = run("apply", &r, b"x").err().unwrap();
        assert!(e.starts_with("install-busy:"), "{e}");
        drop(held);
        run("apply", &r, b"x").unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_requests_refuse_what_the_client_cant_use() {
        let d = scratch("win-bad");
        let mut r = windows_request(&d, true);
        r.client.backend_config = Some(d.join("backend.json"));
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(
            e.starts_with("windows-client-only:") && e.contains("backend_config"),
            "{e}"
        );
        let mut r = windows_request(&d, true);
        r.client.worker_config = Some(d.join("worker.json"));
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(
            e.starts_with("windows-client-only:") && e.contains("worker_config"),
            "{e}"
        );
        let mut r = windows_request(&d, true);
        r.client.server = Some("unix:/run/farmd.sock".into());
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(e.starts_with("unix-socket-unsupported:"), "{e}");
        // The same refusal reads a planted config back, which is what
        // keeps the tray from being handed one it can't use.
        std::fs::create_dir_all(&r.config_dir).unwrap();
        let planted = ClientConfig {
            schema: CLIENT_SCHEMA.into(),
            client: r.client.clone(),
        };
        std::fs::write(
            r.config_dir.join("client.json"),
            serde_json::to_vec(&planted).unwrap(),
        )
        .unwrap();
        assert!(load_client(&r.config_dir.join("client.json"))
            .err()
            .unwrap()
            .starts_with("unix-socket-unsupported:"));
        // Every directory the batch files touch, refused on a plan.
        let mut r = windows_request(&d, true);
        r.prefix = d.join("pre%fix");
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(e.starts_with("install-batch-path: prefix"), "{e}");
        let mut r = windows_request(&d, true);
        r.config_dir = d.join("con!fig");
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(e.starts_with("install-batch-path: config_dir"), "{e}");
        let mut r = windows_request(&d, true);
        r.units_dir = d.join("Start\"up");
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(e.starts_with("install-batch-path: units_dir"), "{e}");
        // With no tray there's no batch file, so the client installs.
        let mut r = windows_request(&d, false);
        r.prefix = d.join("pre%fix");
        run("plan", &r, b"x").unwrap();
        let mut r = windows_request(&d, true);
        r.prefix = PathBuf::from("relative");
        assert!(run("plan", &r, b"x").is_err());
    }
    /// The pure half of the overlap refusal, judged both ways on any
    /// platform: Windows folds case and strips a trailing dot, and
    /// Linux doesn't, so the same request can be one path there and
    /// two here.
    #[test]
    fn overlapping_directories_refuse_the_way_the_filesystem_compares_them() {
        let request = |prefix: &str, config: &str| Request {
            schema: REQUEST_SCHEMA.into(),
            prefix: PathBuf::from(prefix),
            config_dir: PathBuf::from(config),
            units_dir: PathBuf::from("/farmd/Startup"),
            tray_autostart: true,
            client: Client {
                server: Some("127.0.0.1:7411".into()),
                server_key: Some("a".repeat(64)),
                token_file: Some(PathBuf::from("/farmd/token")),
                backend_config: None,
                worker_config: None,
            },
        };
        let r = request("/farmd/prefix", "/farmd/config");
        let pair = |a: &str, b: &str| {
            [
                ("tray-unit", PathBuf::from(a)),
                ("tray-enabled-link", PathBuf::from(b)),
            ]
        };
        // The launcher and the stub on one path, which is the request
        // that used to leave a batch file calling itself. Case and a
        // trailing dot don't separate them on Windows.
        for (a, b) in [
            (
                "/farmd/config/farmd-tray.cmd",
                "/farmd/config/farmd-tray.cmd",
            ),
            (
                "/farmd/Config/farmd-tray.cmd",
                "/farmd/config/FARMD-TRAY.CMD",
            ),
            (
                "/farmd/config./farmd-tray.cmd",
                "/farmd/config /farmd-tray.cmd",
            ),
            (
                "/farmd/prefix/bin/farmd.exe",
                "/farmd/Prefix/BIN/farmd.exe/client.json",
            ),
            ("/farmd/ä/farmd-tray.cmd", "/farmd/Ä/farmd-tray.cmd"),
        ] {
            let e = install_path_refusal(&r, &pair(a, b), true).err().unwrap();
            assert!(e.starts_with("install-path-collision:"), "{a} {b}: {e}");
            assert!(
                e.contains("tray-unit") && e.contains("tray-enabled-link"),
                "{e}"
            );
        }
        // Linux compares names as written, so case alone isn't an
        // overlap there, while the same path and an ancestor are.
        assert!(install_path_refusal(
            &r,
            &pair("/farmd/Config/x.service", "/farmd/config/x.service"),
            false
        )
        .is_ok());
        for (a, b) in [
            ("/farmd/config/x", "/farmd/config/x"),
            (
                "/farmd/prefix/bin/farmd",
                "/farmd/prefix/bin/farmd/client.json",
            ),
        ] {
            assert!(install_path_refusal(&r, &pair(a, b), false)
                .err()
                .unwrap()
                .starts_with("install-path-collision:"));
        }
        // Directories that merely nest are ordinary, and so is a
        // config under the prefix: only the artifacts and the two
        // locks have to stay apart.
        assert!(install_path_refusal(
            &request("/farmd", "/farmd/config"),
            &[
                ("binary", PathBuf::from("/farmd/bin/farmd.exe")),
                ("client-config", PathBuf::from("/farmd/config/client.json")),
                ("tray-unit", PathBuf::from("/farmd/config/farmd-tray.cmd")),
                (
                    "tray-enabled-link",
                    PathBuf::from("/farmd/Startup/farmd-tray.cmd")
                ),
            ],
            true
        )
        .is_ok());
        // Prefix and config in one directory, named as what it is
        // rather than as another install holding the lock.
        for (prefix, config, fold) in [
            ("/farmd", "/farmd", false),
            ("/farmd", "/FARMD", true),
            ("/farmd/.", "/farmd", false),
        ] {
            let e = install_path_refusal(&request(prefix, config), &[], fold)
                .err()
                .unwrap();
            assert!(
                e.starts_with("install-path-collision: prefix and config_dir"),
                "{e}"
            );
            assert!(!e.contains("install-busy"), "{e}");
        }
        assert!(install_path_refusal(&request("/farmd", "/FARMD"), &[], false).is_ok());
    }

    #[cfg(not(windows))]
    #[test]
    fn a_request_that_overlaps_itself_refuses_on_a_plan() {
        let d = scratch("overlap");
        let mut r = request(&d, true);
        r.config_dir = r.prefix.clone();
        for mode in ["plan", "apply", "status"] {
            let e = run(mode, &r, b"x").err().unwrap();
            assert!(e.starts_with("install-path-collision:"), "{mode}: {e}");
        }
        assert!(!r.prefix.join("bin").exists(), "a refused request wrote");
        // A config directory that needs the binary to be a directory.
        let mut r = request(&d, true);
        r.config_dir = r.prefix.join("bin/farmd");
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(
            e.starts_with("install-path-collision:") && e.contains("client-config"),
            "{e}"
        );
    }

    /// A backup cleanup that can't happen doesn't un-land the
    /// install, and it doesn't leave a journal recovery would half
    /// honour. The units directory goes read-only after the last
    /// rename lands, which is the shape of antivirus holding a fresh
    /// tree on Windows, where this failure actually happens.
    #[cfg(not(windows))]
    #[test]
    fn a_failed_backup_cleanup_leaves_the_new_set_standing_whole() {
        let d = scratch("cleanup");
        let r = request(&d, true);
        run("apply", &r, b"old-binary").unwrap();
        let mut changed = request(&d, false);
        changed.client.server = Some("127.0.0.1:9999".into());
        let items = artifacts(&changed, b"new-binary").unwrap();
        let units = r.units_dir.clone();
        commit(&changed, &items, None, &|kind| {
            if kind == "tray-enabled-link" {
                std::fs::set_permissions(&units, std::fs::Permissions::from_mode(0o500)).unwrap();
            }
        })
        .unwrap();
        let leftover: Vec<_> = std::fs::read_dir(&r.units_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".farmd-backup-"))
            .collect();
        std::fs::set_permissions(&r.units_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            leftover.len(),
            1,
            "the cleanup this test blocks: {leftover:?}"
        );
        assert!(
            !r.config_dir.join("install-journal.json").exists(),
            "the journal went before the cleanup, so nothing is owed"
        );
        // The whole new set, not the new binary beside the old config.
        assert_eq!(
            std::fs::read(r.prefix.join("bin/farmd")).unwrap(),
            b"new-binary"
        );
        assert_eq!(
            std::fs::read(r.prefix.join("bin/farmd.prev")).unwrap(),
            b"old-binary"
        );
        assert_eq!(
            load_client(&r.config_dir.join("client.json"))
                .unwrap()
                .client
                .server
                .as_deref(),
            Some("127.0.0.1:9999")
        );
        assert_eq!(
            status(&changed, b"new-binary").tray_autostart.state,
            "disabled"
        );
        // And the next apply agrees, rather than restoring half of
        // the previous set from the backups that happen to remain.
        let again = run("apply", &changed, b"new-binary").unwrap();
        assert!(
            !again.changed,
            "{:?}",
            again.actions.iter().map(|a| &a.action).collect::<Vec<_>>()
        );
        assert_eq!(
            std::fs::read(r.prefix.join("bin/farmd")).unwrap(),
            b"new-binary"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_overlapping_directories_refuse_before_the_stub_can_call_itself() {
        let d = scratch("win-overlap");
        // One directory for the config and the Startup folder: the
        // launcher and the stub would be one path with two contents.
        let mut r = windows_request(&d, true);
        r.units_dir = r.config_dir.clone();
        for mode in ["plan", "apply", "status"] {
            let e = run(mode, &r, b"x").err().unwrap();
            assert!(e.starts_with("install-path-collision:"), "{mode}: {e}");
            assert!(e.contains("farmd-tray.cmd"), "{e}");
        }
        assert!(!r.config_dir.join("farmd-tray.cmd").exists());
        // Case doesn't separate them, and it doesn't separate the
        // prefix from the config either.
        let mut r = windows_request(&d, true);
        r.units_dir = d.join("CONFIG");
        assert!(run("plan", &r, b"x")
            .err()
            .unwrap()
            .starts_with("install-path-collision:"));
        let mut r = windows_request(&d, true);
        r.config_dir = d.join("PREFIX");
        let e = run("apply", &r, b"x").err().unwrap();
        assert!(
            e.starts_with("install-path-collision: prefix and config_dir"),
            "{e}"
        );
        // With autostart off the pair is still two managed paths, so
        // the refusal doesn't depend on the tray being wanted: a
        // later request turning it on would meet the same overlap.
        let mut r = windows_request(&d, false);
        r.units_dir = r.config_dir.clone();
        assert!(run("plan", &r, b"x").is_err());
        // Spellings only this platform's path parser knows.
        assert_eq!(
            compared_components(Path::new(r"\\?\C:\Farmd\Config"), true),
            compared_components(Path::new(r"c:\farmd\config"), true)
        );
        assert_eq!(
            compared_components(Path::new(r"\\?\UNC\Server\Share\farmd"), true),
            compared_components(Path::new(r"\\server\share\FARMD"), true)
        );
        let mut r = windows_request(&d, true);
        r.prefix = PathBuf::from(r"\farmd");
        let e = run("plan", &r, b"x").err().unwrap();
        assert!(e.contains("must name a drive or a share"), "{e}");
    }

    /// Recovery while the standing binary is running, which is the
    /// case Windows refuses to delete. A copied `ping.exe` stands in
    /// for the tray somebody started after the crash, since the
    /// property under test belongs to a running image rather than to
    /// farmd, and no shell has to exist for it.
    #[cfg(windows)]
    #[test]
    fn windows_recovery_moves_a_running_binary_aside_instead_of_wedging() {
        let d = scratch("win-running");
        let r = windows_request(&d, true);
        let binary = r.prefix.join("bin").join("farmd.exe");
        // Both journal shapes: a backup to restore over the running
        // image, and a fresh install's running image with nothing
        // behind it.
        for (had_existing, label) in [(true, "restore"), (false, "fresh")] {
            run("apply", &r, b"old-binary").unwrap();
            let backup = r
                .prefix
                .join("bin")
                .join(format!(".farmd-backup-{label}-0"));
            if had_existing {
                std::fs::rename(&binary, &backup).unwrap();
            } else {
                std::fs::remove_file(&binary).unwrap();
            }
            let ping = PathBuf::from(std::env::var("SystemRoot").unwrap())
                .join("System32")
                .join("ping.exe");
            std::fs::copy(&ping, &binary).unwrap();
            let mut child = std::process::Command::new(&binary)
                .args(["-n", "30", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            assert!(
                child.try_wait().unwrap().is_none(),
                "{label}: the image is running"
            );
            let journal = Journal {
                schema: "farmd/install-journal/v1".into(),
                entries: vec![JournalEntry {
                    path: binary.clone(),
                    backup: backup.clone(),
                    had_existing,
                    staged: None,
                }],
            };
            atomic_write(
                &r.config_dir.join("install-journal.json"),
                &serde_json::to_vec(&journal).unwrap(),
            )
            .unwrap();
            let report = run("apply", &r, b"old-binary");
            // The tray that was running keeps running under its new
            // name until somebody quits it; this test is that person.
            let still_running = child.try_wait().unwrap().is_none();
            let _ = child.kill();
            let _ = child.wait();
            let report = report.unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(still_running, "{label}");
            assert!(
                !r.config_dir.join("install-journal.json").exists(),
                "{label}"
            );
            assert_eq!(std::fs::read(&binary).unwrap(), b"old-binary", "{label}");
            assert_eq!(report.status.tray_autostart.state, "enabled", "{label}");
            assert!(!backup.exists(), "{label}");
        }
    }
}
