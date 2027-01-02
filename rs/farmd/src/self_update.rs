//! Authenticated, signature-verified automatic self-upgrade for `farmd`
//! workers (Linux) and clients/tray (Windows) (#3105 farmd-tray-dashboard).
//!
//! Every release binary is signed OFFLINE by a dedicated Ed25519 release-signing
//! keypair (separate from the live server's transport `identity.key`) over
//! `farmd/release/v1\n<platform>\n<version>\n<sha256>\n<size>`.
//! The live farm server never holds the release-signing private key and never
//! signs binaries on the fly; it only serves pre-signed entries from
//! `releases.json`. Clients pin one or more offline release public keys in
//! `release_keys` (fail-closed: auto-update refuses if none are pinned), verify
//! both SHA-256 and strict Ed25519 signature before touching disk, swap
//! atomically while keeping `.prev`, probe the new binary's health against the
//! farm, and roll back to `.prev` if the probe fails. Workers never interrupt a
//! running job: updates defer until every slot is idle.

use crate::*;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Schema identifier for the signed release manifest.
pub const RELEASE_SCHEMA: &str = "farmd/releases/v1";
/// Domain prefix signed by the offline Ed25519 release key for v1 releases.
pub const RELEASE_SIGNING_DOMAIN: &str = "farmd/release/v1";
/// Domain prefix signed when a release carries a signed `expires_ms` timestamp (MED-2).
pub const RELEASE_SIGNING_DOMAIN_V2: &str = "farmd/release/v2";
/// Schema identifier for the persisted update record (`update-record.json`).
pub const UPDATE_RECORD_SCHEMA: &str = "farmd/update-record/v1";
/// Maximum accepted release binary size (64 MiB).
pub const RELEASE_MAX_BYTES: u64 = 64 << 20;
/// Default interval between automatic update checks (3 hours).
pub const UPDATE_CHECK_INTERVAL_SECS: u64 = 3 * 3600;
/// How long an update notice stays visible in the dashboard (7 days).
const UPDATE_NOTICE_TTL_MS: u64 = 7 * 24 * 3600 * 1000;

/// Platform identifier for release selection.
pub fn current_platform() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

/// One signed release artifact published by the farm server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseEntry {
    /// Target platform key (e.g. `linux-x86_64`, `windows-x86_64`).
    pub platform: String,
    /// Semantic version of the release binary.
    pub version: String,
    /// Lowercase hex SHA-256 of the binary bytes.
    pub sha256: String,
    /// Exact binary byte length.
    pub size: u64,
    /// Hex-encoded 64-byte Ed25519 signature by the offline release-signing key.
    pub signature: String,
    /// Optional signed expiry timestamp (epoch ms) preventing freeze attacks (MED-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

/// Signed release index returned by `/farm-api/v1/releases` and wire verb `releases`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    /// Schema name (`farmd/releases/v1`).
    pub schema: String,
    /// Running farm server version.
    pub server_version: String,
    /// Signed platform release entries.
    pub releases: Vec<ReleaseEntry>,
}

/// Persisted record of the most recent successful self-update, displayed on
/// the dashboard (`Updated 0.44.6 → 0.45.0 at 4:12 PM`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRecord {
    /// Schema name (`farmd/update-record/v1`).
    pub schema: String,
    /// Version replaced by the update.
    pub from_version: String,
    /// Version installed by the update.
    pub to_version: String,
    /// Epoch millisecond timestamp when the update completed.
    pub updated_ms: u64,
}

/// Canonical byte string signed by the offline Ed25519 key for a v1 release.
pub fn signing_message(platform: &str, version: &str, sha256: &str, size: u64) -> Vec<u8> {
    format!("{RELEASE_SIGNING_DOMAIN}\n{platform}\n{version}\n{sha256}\n{size}").into_bytes()
}

/// Canonical byte string signed when `expires_ms` is present (`farmd/release/v2`).
pub fn signing_message_for_entry(
    platform: &str,
    version: &str,
    sha256: &str,
    size: u64,
    expires_ms: Option<u64>,
) -> Vec<u8> {
    match expires_ms {
        Some(ts) => {
            format!("{RELEASE_SIGNING_DOMAIN_V2}\n{platform}\n{version}\n{sha256}\n{size}\n{ts}")
                .into_bytes()
        }
        None => signing_message(platform, version, sha256, size),
    }
}

/// Parse a dotted `major.minor.patch` semver triple plus optional pre-release tag
/// (`None` = stable release, which ranks higher than `Some(pre)` per SemVer 2.0).
pub fn parse_semver(v: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = v.trim();
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let without_build = without_v.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next()?.parse::<u64>().ok()?;
    let pat = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((maj, min, pat, pre))
}

fn cmp_prerelease(a: &Option<String>, b: &Option<String>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => {
            for (ia, ib) in pa.split('.').zip(pb.split('.')) {
                let ord = match (ia.parse::<u64>(), ib.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => ia.cmp(ib),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            pa.split('.').count().cmp(&pb.split('.').count())
        }
    }
}

/// True iff `candidate` is strictly newer than `current` (including pre-release
/// ordering per SemVer 2.0). Never downgrades.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some((cmaj, cmin, cpat, cpre)), Some((maj, min, pat, pre))) => {
            let core_ord = (cmaj, cmin, cpat).cmp(&(maj, min, pat));
            if core_ord != std::cmp::Ordering::Equal {
                core_ord == std::cmp::Ordering::Greater
            } else {
                cmp_prerelease(&cpre, &pre) == std::cmp::Ordering::Greater
            }
        }
        _ => false,
    }
}

/// Verify release size, SHA-256 hash, signed field hygiene, optional expiry,
/// and strict Ed25519 signature against the client's pinned offline
/// `release_keys` (never the server transport key).
pub fn verify_release(
    entry: &ReleaseEntry,
    bytes: &[u8],
    release_keys: &[String],
) -> Result<(), String> {
    if release_keys.is_empty() {
        return Err(
            "no-release-key: auto-update refused because no offline release-signing key is pinned"
                .into(),
        );
    }
    if !safe_id(&entry.platform) {
        return Err(format!("bad-release-platform: {:?}", entry.platform));
    }
    if parse_semver(&entry.version).is_none()
        || entry
            .version
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("bad-release-version: {:?}", entry.version));
    }
    if let Some(exp) = entry.expires_ms {
        if now_ms() >= exp {
            return Err(format!("expired-release: manifest expired at {exp}"));
        }
    }
    if entry.size == 0 || entry.size > RELEASE_MAX_BYTES {
        return Err(format!(
            "bad-release-size: {} bytes (limit {} bytes)",
            entry.size, RELEASE_MAX_BYTES
        ));
    }
    if bytes.len() as u64 != entry.size {
        return Err(format!(
            "bad-release-size: downloaded {} bytes, manifest declared {}",
            bytes.len(),
            entry.size
        ));
    }
    let expected_hash = entry.sha256.trim().to_ascii_lowercase();
    if !sha256_id(&expected_hash) {
        return Err("bad-release-hash: manifest sha256 is malformed".into());
    }
    let actual_hash = sha256_hex(bytes);
    if actual_hash != expected_hash {
        return Err(format!(
            "bad-release-hash: expected {expected_hash}, got {actual_hash}"
        ));
    }
    let sig_bytes: [u8; 64] = unhex::<64>(entry.signature.trim())
        .ok_or_else(|| "bad-release-signature: manifest signature is malformed".to_string())?;
    let sig = Signature::from_bytes(&sig_bytes);
    let msg = signing_message_for_entry(
        &entry.platform,
        &entry.version,
        &expected_hash,
        entry.size,
        entry.expires_ms,
    );
    let mut any_valid_key = false;
    for key_hex in release_keys {
        let Some(key_bytes) = unhex::<32>(key_hex.trim()) else {
            continue;
        };
        let Ok(vk) = VerifyingKey::from_bytes(&key_bytes) else {
            continue;
        };
        any_valid_key = true;
        if vk.verify_strict(&msg, &sig).is_ok() {
            return Ok(());
        }
    }
    if !any_valid_key {
        return Err("bad-release-signature: no valid Ed25519 key in release_keys".into());
    }
    Err(
        "bad-release-signature: Ed25519 verification failed against pinned release-signing key(s)"
            .into(),
    )
}

/// Generate a new offline Ed25519 release-signing keypair on disk (mode 0600,
/// never overwriting an existing key) and return its 64-hex public key.
#[cfg(not(windows))]
pub fn generate_release_key(out_path: &Path) -> Result<String, String> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("release-key dir {}: {e}", parent.display()))?;
        }
    }
    let mut seed = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut seed))
        .map_err(|e| format!("urandom: {e}"))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out_path)
        .map_err(|e| format!("release-key create {}: {e}", out_path.display()))?;
    f.write_all(format!("{}\n", hex(&seed)).as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("release-key write {}: {e}", out_path.display()))?;
    let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
    Ok(hex(sk.verifying_key().as_bytes()))
}

/// Load an offline Ed25519 release-signing key from `key_path`, refusing
/// group/other-readable files on Unix.
#[cfg(not(windows))]
pub fn load_release_signing_key(key_path: &Path) -> Result<ed25519_dalek::SigningKey, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(key_path)
        .map_err(|e| format!("release-key {}: {e}", key_path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "release-key-permissions: {} is {mode:03o}, must be 600",
            key_path.display()
        ));
    }
    let text = std::fs::read_to_string(key_path)
        .map_err(|e| format!("release-key {}: {e}", key_path.display()))?;
    let seed = unhex::<32>(text.trim()).ok_or_else(|| {
        format!(
            "bad-release-key: {} is not 64 hex chars",
            key_path.display()
        )
    })?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
}

/// Existing `releases.json` entries, so that signing one platform leaves the
/// others at their own version. An unreadable manifest is an error: writing a
/// fresh one over it would silently withdraw every other platform.
#[cfg(not(windows))]
fn existing_release_entries(
    dir: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let path = dir.join("releases.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("bad-release-manifest {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(e) => Err(format!("bad-release-manifest {}: {e}", path.display())),
    }
}

/// Whether `entry` already carries this key's signature for exactly this
/// binary, whatever version it was signed as.
#[cfg(not(windows))]
fn entry_signed_for(
    entry: &serde_json::Value,
    platform: &str,
    file: &str,
    sha256: &str,
    size: u64,
    key: &VerifyingKey,
) -> bool {
    let text = |k: &str| entry[k].as_str().unwrap_or_default();
    let Some(sig) = unhex::<64>(text("signature").trim()) else {
        return false;
    };
    let message = signing_message_for_entry(
        platform,
        text("version"),
        sha256,
        size,
        entry["expires_ms"].as_u64(),
    );
    text("file") == file
        && text("sha256") == sha256
        && key
            .verify_strict(&message, &Signature::from_bytes(&sig))
            .is_ok()
}

/// Sign release binaries in `dir` offline using `key_path` and atomically write
/// `dir/releases.json` with `file`, `version`, `sha256`, and `signature`.
///
/// Platforms release on their own cadence. Entries this call doesn't sign stay
/// as they are, and without `platform_files` a binary that already carries a
/// valid signature keeps its signed version instead of taking `version`.
#[cfg(not(windows))]
pub fn sign_releases_dir(
    key_path: &Path,
    dir: &Path,
    version: &str,
    platform_files: &[(String, String)],
) -> Result<serde_json::Value, String> {
    use ed25519_dalek::Signer as _;
    use sha2::Digest as _;
    use std::io::{Read as _, Write as _};
    if parse_semver(version).is_none() {
        return Err(format!("bad-version: {version:?} must be semver (x.y.z)"));
    }
    let sk = load_release_signing_key(key_path)?;
    let pub_hex = hex(sk.verifying_key().as_bytes());
    let scanned = platform_files.is_empty();
    let targets: Vec<(String, String)> = if scanned {
        [("linux-x86_64", "farmd"), ("windows-x86_64", "farmd.exe")]
            .into_iter()
            .filter(|(_, f)| dir.join(f).is_file())
            .map(|(p, f)| (p.to_string(), f.to_string()))
            .collect()
    } else {
        platform_files.to_vec()
    };
    if targets.is_empty() {
        return Err(format!(
            "no-release-files: no release binaries found in {}",
            dir.display()
        ));
    }
    let mut manifest_map = existing_release_entries(dir)?;
    let mut signed: Vec<String> = Vec::new();
    for (platform, file_name) in targets {
        if platform.is_empty() || platform.len() > 64 || platform.contains('/') {
            return Err(format!("bad-platform: {platform:?}"));
        }
        let base = Path::new(&file_name)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| *s == file_name && !s.is_empty())
            .ok_or_else(|| format!("bad-release-file: {file_name:?} must be a bare filename"))?;
        let full = dir.join(base);
        let mut f = std::fs::File::open(&full)
            .map_err(|e| format!("release-file {}: {e}", full.display()))?;
        let mut h = sha2::Sha256::new();
        let mut buf = [0u8; 65536];
        let mut size = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("release-file {}: {e}", full.display()))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            size = size.saturating_add(n as u64);
        }
        if size == 0 || size > RELEASE_MAX_BYTES {
            return Err(format!(
                "bad-release-size: {} is {size} bytes (limit {RELEASE_MAX_BYTES})",
                full.display()
            ));
        }
        let sha256 = hex(&h.finalize());
        if scanned
            && manifest_map.get(&platform).is_some_and(|entry| {
                entry_signed_for(entry, &platform, base, &sha256, size, &sk.verifying_key())
            })
        {
            continue;
        }
        signed.push(platform.clone());
        let msg = signing_message(&platform, version, &sha256, size);
        let sig = hex(&sk.sign(&msg).to_bytes());
        manifest_map.insert(
            platform,
            json!({
                "file": base,
                "version": version,
                "sha256": sha256,
                "signature": sig,
            }),
        );
    }
    if signed.is_empty() {
        return Err(format!(
            "nothing-to-sign: every release binary in {} is unchanged and already signed; \
             name one with --platform-file to sign it again",
            dir.display()
        ));
    }
    let out_path = dir.join("releases.json");
    let tmp_path = dir.join(format!(".releases.json.tmp.{}", std::process::id()));
    let body = serde_json::to_vec_pretty(&serde_json::Value::Object(manifest_map.clone())).unwrap();
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    out.write_all(&body)
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.sync_all())
        .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, &out_path)
        .map_err(|e| format!("rename {}: {e}", out_path.display()))?;
    Ok(json!({
        "manifest": out_path.display().to_string(),
        "public_key": pub_hex,
        "version": version,
        "signed": signed,
        "releases": manifest_map,
    }))
}

/// Companion `.prev` path beside an executable (`farmd.exe.prev` on Windows,
/// `farmd.prev` on Unix).
pub fn prev_binary_path(exe: &Path) -> PathBuf {
    let mut name = exe
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "farmd".into());
    name.push(".prev");
    exe.with_file_name(name)
}

/// Unused name for a replaced binary that may still be running. Windows
/// refuses to delete one, and allows it to be renamed.
pub(crate) fn retired_binary_path(exe: &Path) -> PathBuf {
    let mut name = retired_prefix(exe);
    name.push_str(&format!("{}-{}", now_ms(), std::process::id()));
    exe.with_file_name(name)
}

fn retired_prefix(exe: &Path) -> String {
    let name = exe
        .file_name()
        .map_or_else(|| "farmd".into(), |n| n.to_string_lossy().into_owned());
    format!(".{name}.retired-")
}

/// Binaries that a tray in another session was still running when they were
/// replaced.
pub(crate) fn retired_binaries(exe: &Path) -> Vec<PathBuf> {
    let prefix = retired_prefix(exe);
    let Some(Ok(entries)) = exe.parent().map(std::fs::read_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect()
}

/// Remove leftover `.prev` and retired binaries after a prior self-update
/// completed. A pending trial keeps them, because its rollback needs `.prev`.
pub fn cleanup_prev_binary(exe: &Path) {
    if crate::update_trial::is_pending(exe) {
        return;
    }
    let _ = std::fs::remove_file(prev_binary_path(exe));
    for old in retired_binaries(exe) {
        let _ = std::fs::remove_file(old);
    }
}

/// What happens to the replaced binary after a successful swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapMode {
    /// The pre-swap probe is the whole proof, so `.prev` goes at once.
    Immediate,
    /// Keep `.prev` and open a trial that the restarted service must confirm
    /// (see [`crate::update_trial`]).
    Trial,
}

struct UpdateLock {
    _file: std::fs::File,
    path: PathBuf,
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn acquire_update_lock(parent: &Path) -> Result<UpdateLock, String> {
    let path = parent.join(".farmd-update.lock");
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("update-lock {}: {e}", path.display()))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("update-busy: another farmd update is in progress".into());
        }
        Ok(UpdateLock { _file: f, path })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(&path)
            .map_err(|e| {
                if e.raw_os_error() == Some(32) {
                    "update-busy: another farmd update is in progress".into()
                } else {
                    format!("update-lock {}: {e}", path.display())
                }
            })?;
        Ok(UpdateLock { _file: f, path })
    }
}

/// Write, health-check BEFORE replacing `target_exe`, and atomically swap a
/// verified release binary (serialized by `.farmd-update.lock` — MED-2).
pub fn apply_verified_binary<F>(
    target_exe: &Path,
    new_bytes: &[u8],
    from_version: &str,
    to_version: &str,
    mode: SwapMode,
    health_probe: F,
) -> Result<UpdateRecord, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    use std::sync::atomic::{AtomicU64, Ordering};
    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = target_exe.parent().ok_or_else(|| {
        format!(
            "update-path: {} has no parent directory",
            target_exe.display()
        )
    })?;
    let _lock = acquire_update_lock(parent)?;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".farmd-update-{}-{}-{seq}.tmp",
        std::process::id(),
        now_ms()
    ));
    let write_res = (|| -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o755);
        }
        let mut f = opts
            .open(&tmp)
            .map_err(|e| format!("update-stage {}: {e}", tmp.display()))?;
        std::io::Write::write_all(&mut f, new_bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("update-write {}: {e}", tmp.display()))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    // Probe the staged binary BEFORE replacing target_exe so a failing binary
    // never touches the live executable (MED-2).
    if let Err(probe_err) = health_probe(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("update-rollback: {probe_err}"));
    }

    // A stale backup may still be running in another session, which Windows
    // refuses to delete. Moving it aside keeps the backup name free.
    let prev = prev_binary_path(target_exe);
    if std::fs::remove_file(&prev).is_err() && prev.exists() {
        if let Err(e) = std::fs::rename(&prev, retired_binary_path(target_exe)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("update-backup {}: {e}", prev.display()));
        }
    }
    if mode == SwapMode::Trial {
        let opened =
            crate::update_trial::open(target_exe, from_version, to_version, &sha256_hex(new_bytes));
        if let Err(e) = opened {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    let undo_trial = || {
        if mode == SwapMode::Trial {
            crate::update_trial::abandon(target_exe);
        }
    };

    #[cfg(not(windows))]
    {
        // A trial needs the old binary afterwards, so link it before the
        // rename drops the last name for that inode.
        if mode == SwapMode::Trial {
            if let Err(e) = std::fs::hard_link(target_exe, &prev) {
                let _ = std::fs::remove_file(&tmp);
                undo_trial();
                return Err(format!("update-backup {}: {e}", prev.display()));
            }
        }
        // Single atomic rename on Unix replaces the running inode cleanly with
        // zero window where target_exe is absent.
        if let Err(e) = std::fs::rename(&tmp, target_exe) {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(&prev);
            undo_trial();
            return Err(format!("update-swap {}: {e}", target_exe.display()));
        }
    }
    #[cfg(windows)]
    {
        // On Windows a running .exe cannot be overwritten directly, so move
        // target_exe -> .prev and then rename the already-probed tmp -> target_exe.
        let had_prev = target_exe.exists();
        if had_prev {
            if let Err(e) = std::fs::rename(target_exe, &prev) {
                let _ = std::fs::remove_file(&tmp);
                undo_trial();
                return Err(format!("update-backup {}: {e}", prev.display()));
            }
        }
        if let Err(e) = std::fs::rename(&tmp, target_exe) {
            let _ = std::fs::remove_file(&tmp);
            if had_prev {
                let _ = std::fs::rename(&prev, target_exe);
            }
            undo_trial();
            return Err(format!("update-swap {}: {e}", target_exe.display()));
        }
    }
    if mode == SwapMode::Immediate {
        let _ = std::fs::remove_file(&prev);
    }

    Ok(UpdateRecord {
        schema: UPDATE_RECORD_SCHEMA.into(),
        from_version: from_version.into(),
        to_version: to_version.into(),
        updated_ms: now_ms(),
    })
}

fn run_probe_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
    label: &str,
) -> Result<std::process::Output, String> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("probe {label} spawn: {e}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|e| format!("probe {label} output: {e}"));
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "probe {label} timed out after {} s",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("probe {label} wait: {e}"));
            }
        }
    }
}

/// Default health probe: verify `--version` prints `farmd <expected>` and
/// `ping` succeeds against the configured farm server, each bounded to 15 s.
pub fn default_health_probe(
    new_exe: &Path,
    expected_version: &str,
    addr: &str,
    server_key: &str,
    token_file: &Path,
) -> Result<(), String> {
    let mut ver_cmd = std::process::Command::new(new_exe);
    ver_cmd.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        ver_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ver_out = run_probe_with_timeout(ver_cmd, Duration::from_secs(15), "--version")?;
    if !ver_out.status.success() {
        return Err(format!("probe --version exited {}", ver_out.status));
    }
    let ver_text = String::from_utf8_lossy(&ver_out.stdout);
    let want_prefix = format!("farmd {expected_version}");
    if !ver_text.trim().starts_with(&want_prefix) {
        return Err(format!(
            "probe --version mismatch: expected {want_prefix:?}, got {:?}",
            ver_text.trim()
        ));
    }

    let mut ping_cmd = std::process::Command::new(new_exe);
    ping_cmd
        .args([
            "ping",
            "--server",
            addr,
            "--server-key",
            server_key,
            "--token-file",
        ])
        .arg(token_file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        ping_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ping_out = run_probe_with_timeout(ping_cmd, Duration::from_secs(15), "ping")?;
    if !ping_out.status.success() {
        let err = String::from_utf8_lossy(&ping_out.stderr);
        return Err(format!(
            "probe ping failed ({}): {}",
            ping_out.status,
            err.trim()
        ));
    }
    Ok(())
}

/// Fetch the signed release manifest over either HTTPS (`/farm-api/v1/releases`)
/// or the reference wire (`releases`), validating `manifest.schema`.
pub fn fetch_manifest(
    addr: &str,
    server_key: &str,
    token: &str,
    timeout: Duration,
) -> Result<ReleaseManifest, String> {
    let manifest: ReleaseManifest = if https_wire::is_http_server(addr) {
        let raw = https_wire::get_authenticated(
            addr,
            server_key,
            token,
            "/releases",
            timeout,
            256 * 1024,
        )?;
        serde_json::from_slice(&raw).map_err(|e| format!("bad-release-manifest: {e}"))?
    } else {
        let (val, _) = request_with_deadline(
            addr,
            server_key,
            Some(token),
            "releases",
            json!({}),
            &[],
            timeout,
        )?;
        serde_json::from_value(val).map_err(|e| format!("bad-release-manifest: {e}"))?
    };
    if manifest.schema != RELEASE_SCHEMA {
        return Err(format!(
            "bad-release-manifest: unexpected schema {:?}",
            manifest.schema
        ));
    }
    Ok(manifest)
}

/// Download a release binary over either HTTPS (`/farm-api/v1/releases/<platform>`)
/// or the reference wire (`get-release`).
pub fn fetch_release_binary(
    addr: &str,
    server_key: &str,
    token: &str,
    entry: &ReleaseEntry,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    if !safe_id(&entry.platform) {
        return Err(format!("bad-release-platform: {:?}", entry.platform));
    }
    if https_wire::is_http_server(addr) {
        let endpoint = format!("/releases/{}", entry.platform);
        https_wire::get_authenticated(
            addr,
            server_key,
            token,
            &endpoint,
            timeout,
            RELEASE_MAX_BYTES as usize,
        )
    } else {
        let (_, blob) = request_with_deadline(
            addr,
            server_key,
            Some(token),
            "get-release",
            json!({"platform": entry.platform}),
            &[],
            timeout,
        )?;
        Ok(blob)
    }
}

/// Persist the last update record next to config/state so the dashboard can
/// display `"Updated X → Y at 4:12 PM"`.
pub fn save_update_record(dir: &Path, rec: &UpdateRecord) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("update-record.json");
    let tmp = dir.join(".update-record.json.tmp");
    if let Ok(text) = serde_json::to_string_pretty(rec) {
        if std::fs::write(&tmp, format!("{text}\n")).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Load the most recent update record if it occurred within the last 7 days.
pub fn load_recent_update_record(dir: &Path, now: u64) -> Option<UpdateRecord> {
    let path = dir.join("update-record.json");
    let text = std::fs::read_to_string(&path).ok()?;
    let rec: UpdateRecord = serde_json::from_str(&text).ok()?;
    if rec.schema != UPDATE_RECORD_SCHEMA {
        return None;
    }
    if now.saturating_sub(rec.updated_ms) > UPDATE_NOTICE_TTL_MS {
        return None;
    }
    Some(rec)
}

/// Check the farm server for a newer release for the current platform,
/// download and verify it against the pinned offline `release_keys` (never the
/// transport `server_key`), swap atomically, probe health, and save the update
/// record. Returns `Ok(None)` when already current (or no release is published
/// for this platform). Refuses fail-closed if `release_keys` is empty.
#[allow(clippy::too_many_arguments)]
pub fn check_and_apply(
    addr: &str,
    server_key: &str,
    release_keys: &[String],
    token: &str,
    token_file: &Path,
    target_exe: &Path,
    record_dir: &Path,
    current_version: &str,
    timeout: Duration,
) -> Result<Option<UpdateRecord>, String> {
    check_and_apply_with(
        addr,
        server_key,
        release_keys,
        token,
        token_file,
        target_exe,
        record_dir,
        current_version,
        timeout,
        SwapMode::Immediate,
    )
}

/// The release the server offers this program, if it is newer and was not
/// refused here before. Only its announcement: nothing is verified or changed.
pub fn newer_release(
    addr: &str,
    server_key: &str,
    token: &str,
    target_exe: &Path,
    current_version: &str,
    timeout: Duration,
) -> Result<Option<ReleaseEntry>, String> {
    let platform = current_platform();
    Ok(fetch_manifest(addr, server_key, token, timeout)?
        .releases
        .into_iter()
        .find(|r| r.platform == platform)
        .filter(|r| {
            is_newer(&r.version, current_version)
                && !crate::update_trial::is_refused(target_exe, &r.version, r.sha256.trim())
        }))
}

/// [`check_and_apply`] with a choice of what happens to the old binary. A
/// caller that passes [`SwapMode::Trial`] must run [`crate::update_trial`]'s
/// startup check in the process its supervisor restarts.
#[allow(clippy::too_many_arguments)]
pub fn check_and_apply_with(
    addr: &str,
    server_key: &str,
    release_keys: &[String],
    token: &str,
    token_file: &Path,
    target_exe: &Path,
    record_dir: &Path,
    current_version: &str,
    timeout: Duration,
    mode: SwapMode,
) -> Result<Option<UpdateRecord>, String> {
    if release_keys.is_empty() {
        return Err(
            "no-release-key: auto-update refused because no offline release-signing key is pinned"
                .into(),
        );
    }
    let Some(entry) = newer_release(
        addr,
        server_key,
        token,
        target_exe,
        current_version,
        timeout,
    )?
    else {
        return Ok(None);
    };
    let entry = &entry;
    let dl_timeout = timeout.max(Duration::from_secs(60));
    let bytes = fetch_release_binary(addr, server_key, token, entry, dl_timeout)?;
    verify_release(entry, &bytes, release_keys)?;
    let rec = apply_verified_binary(
        target_exe,
        &bytes,
        current_version,
        &entry.version,
        mode,
        |new_exe| default_health_probe(new_exe, &entry.version, addr, server_key, token_file),
    )?;
    save_update_record(record_dir, &rec);
    Ok(Some(rec))
}

/// Replace the running Unix process image with the newly swapped binary
/// (`execv`), carrying the CLI's resolved replay form rather than what
/// was typed: a prefix may not be unique in the newer binary, and an old
/// alias may have retired there. Only returns on error.
#[cfg(not(windows))]
pub fn reexec_self(exe: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = match crate::cli::replay_args() {
        Some(args) => args.into_iter().map(Into::into).collect(),
        None => std::env::args_os().skip(1).collect(),
    };
    let err = std::process::Command::new(exe).args(&args).exec();
    Err(format!("reexec {}: {err}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn semver_comparison_only_accepts_strictly_newer() {
        assert!(is_newer("0.45.0", "0.44.6"));
        assert!(is_newer("0.44.7", "0.44.6"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.52.0", "0.52.0-rc1"));
        assert!(is_newer("0.52.0-rc2", "0.52.0-rc1"));
        assert!(!is_newer("0.52.0-rc1", "0.52.0"));
        assert!(!is_newer("0.44.6", "0.44.6"));
        assert!(!is_newer("0.44.5", "0.44.6"));
        assert!(!is_newer("not-a-version", "0.44.6"));
        assert!(!is_newer("0.52.0\n0.53.0", "0.44.6"));
    }

    #[test]
    fn verify_release_accepts_valid_and_refuses_tampered_hash_or_sig() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk_hex = hex(sk.verifying_key().as_bytes());
        let body = b"fake-binary-bytes-v0.45.0";
        let hash = sha256_hex(body);
        let size = body.len() as u64;
        let sig = sk.sign(&signing_message("linux-x86_64", "0.45.0", &hash, size));
        let entry = ReleaseEntry {
            platform: "linux-x86_64".into(),
            version: "0.45.0".into(),
            sha256: hash.clone(),
            size,
            signature: hex(&sig.to_bytes()),
            expires_ms: None,
        };
        let keys = vec![pk_hex.clone()];
        verify_release(&entry, body, &keys).unwrap();

        // Signed v2 manifest with future expiry verifies; expired refuses (MED-2).
        let future_exp = now_ms() + 3_600_000;
        let sig_v2 = sk.sign(&signing_message_for_entry(
            "linux-x86_64",
            "0.45.0",
            &hash,
            size,
            Some(future_exp),
        ));
        let entry_v2 = ReleaseEntry {
            platform: "linux-x86_64".into(),
            version: "0.45.0".into(),
            sha256: hash.clone(),
            size,
            signature: hex(&sig_v2.to_bytes()),
            expires_ms: Some(future_exp),
        };
        verify_release(&entry_v2, body, &keys).unwrap();

        let mut expired = entry_v2;
        expired.expires_ms = Some(1);
        let err_exp = verify_release(&expired, body, &keys).unwrap_err();
        assert!(err_exp.starts_with("expired-release:"), "{err_exp}");

        // Control char in version or bad platform refused before signature check.
        let mut bad_plat = entry.clone();
        bad_plat.platform = "../evil".into();
        assert!(verify_release(&bad_plat, body, &keys)
            .unwrap_err()
            .starts_with("bad-release-platform:"));

        // Empty release_keys -> fail-closed no-release-key
        let err_empty = verify_release(&entry, body, &[]).unwrap_err();
        assert!(err_empty.starts_with("no-release-key:"), "{err_empty}");

        // Rotation: second key in list also verifies
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let other_hex = hex(other.verifying_key().as_bytes());
        verify_release(&entry, body, &[other_hex.clone(), pk_hex.clone()]).unwrap();

        // Tampered binary bytes -> bad-release-hash
        let mut tampered = body.to_vec();
        tampered[0] ^= 0xff;
        let err = verify_release(&entry, &tampered, &keys).unwrap_err();
        assert!(err.starts_with("bad-release-hash:"), "{err}");

        // Wrong release key -> bad-release-signature
        let err2 = verify_release(&entry, body, &[other_hex]).unwrap_err();
        assert!(err2.starts_with("bad-release-signature:"), "{err2}");

        // Tampered version in manifest (valid hash, mismatched signature)
        let mut bad_ver = entry.clone();
        bad_ver.version = "9.9.9".into();
        let err3 = verify_release(&bad_ver, body, &keys).unwrap_err();
        assert!(err3.starts_with("bad-release-signature:"), "{err3}");
    }

    #[test]
    fn atomic_swap_commits_on_ok_and_rolls_back_on_failed_probe() {
        let dir = std::env::temp_dir().join(format!("farmd-selfupdate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("farmd");
        std::fs::write(&exe, b"old-binary").unwrap();

        // Failed probe -> rolls back cleanly to old-binary
        let err = apply_verified_binary(
            &exe,
            b"bad-new-binary",
            "0.44.6",
            "0.45.0",
            SwapMode::Trial,
            |_| Err("probe failed".into()),
        )
        .unwrap_err();
        assert!(err.contains("update-rollback:"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary");
        assert!(!prev_binary_path(&exe).exists());
        assert!(!crate::update_trial::is_pending(&exe));

        // Passing probe -> swaps cleanly and removes .prev
        let rec = apply_verified_binary(
            &exe,
            b"good-new-binary",
            "0.44.6",
            "0.45.0",
            SwapMode::Immediate,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(rec.from_version, "0.44.6");
        assert_eq!(rec.to_version, "0.45.0");
        assert_eq!(std::fs::read(&exe).unwrap(), b"good-new-binary");
        assert!(!prev_binary_path(&exe).exists());

        save_update_record(&dir, &rec);
        let loaded = load_recent_update_record(&dir, rec.updated_ms + 1000).unwrap();
        assert_eq!(loaded.to_version, "0.45.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn platforms_keep_their_own_versions_across_signings() {
        let dir = std::env::temp_dir().join(format!("farmd-cadence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("release.key");
        let public = generate_release_key(&key).unwrap();
        let releases = dir.join("releases");
        std::fs::create_dir_all(&releases).unwrap();
        let versions = |report: &serde_json::Value| {
            let of = |p: &str| {
                report["releases"][p]["version"]
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            (of("linux-x86_64"), of("windows-x86_64"))
        };

        std::fs::write(releases.join("farmd"), b"linux one").unwrap();
        std::fs::write(releases.join("farmd.exe"), b"windows one").unwrap();
        let first = sign_releases_dir(&key, &releases, "0.65.0", &[]).unwrap();
        assert_eq!(versions(&first), ("0.65.0".into(), "0.65.0".into()));

        // Only the Windows client changes, so only it moves.
        std::fs::write(releases.join("farmd.exe"), b"windows two").unwrap();
        let second = sign_releases_dir(&key, &releases, "0.65.1", &[]).unwrap();
        assert_eq!(versions(&second), ("0.65.0".into(), "0.65.1".into()));
        assert_eq!(second["signed"], serde_json::json!(["windows-x86_64"]));
        for (platform, body) in [
            ("linux-x86_64", &b"linux one"[..]),
            ("windows-x86_64", &b"windows two"[..]),
        ] {
            let raw = &second["releases"][platform];
            let entry = ReleaseEntry {
                platform: platform.into(),
                version: raw["version"].as_str().unwrap().into(),
                sha256: raw["sha256"].as_str().unwrap().into(),
                size: body.len() as u64,
                signature: raw["signature"].as_str().unwrap().into(),
                expires_ms: None,
            };
            verify_release(&entry, body, std::slice::from_ref(&public)).unwrap();
        }
        // Each side compares with its own entry: a Linux box on 0.65.0
        // has nothing to do, and neither side ever goes back.
        assert!(!is_newer("0.65.0", "0.65.0"));
        assert!(is_newer("0.65.1", "0.65.0"));
        assert!(!is_newer("0.65.0", "0.65.1"));

        assert!(sign_releases_dir(&key, &releases, "0.66.0", &[])
            .unwrap_err()
            .starts_with("nothing-to-sign"));
        // A damaged manifest is an error, not a fresh start that would
        // withdraw the other platform.
        std::fs::write(releases.join("releases.json"), b"{").unwrap();
        std::fs::write(releases.join("farmd"), b"linux two").unwrap();
        assert!(sign_releases_dir(&key, &releases, "0.66.0", &[])
            .unwrap_err()
            .starts_with("bad-release-manifest"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
