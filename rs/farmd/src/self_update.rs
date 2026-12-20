//! Authenticated, signature-verified automatic self-upgrade for `farmd`
//! workers (Linux) and clients/tray (Windows) (#3105 farmd-tray-dashboard).
//!
//! Every release binary is signed by the farm server's pinned Ed25519
//! `server_key` over `farmd/release/v1\n<platform>\n<version>\n<sha256>\n<size>`.
//! Clients verify both SHA-256 and Ed25519 signature against the pinned key
//! before touching disk, swap atomically while keeping `.prev`, probe the
//! new binary's health against the farm, and roll back to `.prev` if the
//! probe fails. Workers never interrupt a running job: updates defer until
//! every slot is idle.

use crate::*;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Schema identifier for the signed release manifest.
pub const RELEASE_SCHEMA: &str = "farmd/releases/v1";
/// Domain prefix signed by the server's Ed25519 identity key for each release.
pub const RELEASE_SIGNING_DOMAIN: &str = "farmd/release/v1";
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
    /// Hex-encoded 64-byte Ed25519 signature by the farm server's pinned key.
    pub signature: String,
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

/// Canonical byte string signed by the server's Ed25519 key for a release.
pub fn signing_message(platform: &str, version: &str, sha256: &str, size: u64) -> Vec<u8> {
    format!("{RELEASE_SIGNING_DOMAIN}\n{platform}\n{version}\n{sha256}\n{size}").into_bytes()
}

/// Parse a dotted `major.minor.patch` semver triple (ignoring any `-pre`/`+build`).
pub fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().strip_prefix('v').unwrap_or(v.trim());
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next()?.parse::<u64>().ok()?;
    let pat = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((maj, min, pat))
}

/// True iff `candidate` is strictly newer than `current`. Never downgrades.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// Verify release size, SHA-256 hash, and Ed25519 signature against the
/// client's pinned `server_key_hex`.
pub fn verify_release(
    entry: &ReleaseEntry,
    bytes: &[u8],
    server_key_hex: &str,
) -> Result<(), String> {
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
    let key_bytes: [u8; 32] = unhex::<32>(server_key_hex.trim())
        .ok_or_else(|| "bad-release-signature: invalid pinned server key".to_string())?;
    let vk = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| "bad-release-signature: pinned server key is not a valid Ed25519 key")?;
    let sig_bytes: [u8; 64] = unhex::<64>(entry.signature.trim())
        .ok_or_else(|| "bad-release-signature: manifest signature is malformed".to_string())?;
    let sig = Signature::from_bytes(&sig_bytes);
    let msg = signing_message(&entry.platform, &entry.version, &expected_hash, entry.size);
    vk.verify(&msg, &sig).map_err(|_| {
        "bad-release-signature: Ed25519 verification failed against pinned server key".into()
    })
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

/// Remove a leftover `.prev` binary after a prior self-update completed.
pub fn cleanup_prev_binary(exe: &Path) {
    let _ = std::fs::remove_file(prev_binary_path(exe));
}

/// Write, atomically swap, health-check, and clean up (or roll back) a
/// verified release binary.
pub fn apply_verified_binary<F>(
    target_exe: &Path,
    new_bytes: &[u8],
    from_version: &str,
    to_version: &str,
    health_probe: F,
) -> Result<UpdateRecord, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let parent = target_exe.parent().ok_or_else(|| {
        format!(
            "update-path: {} has no parent directory",
            target_exe.display()
        )
    })?;
    let tmp = parent.join(format!(".farmd-update-{}.tmp", std::process::id()));
    let prev = prev_binary_path(target_exe);
    let write_res = (|| -> Result<(), String> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("update-stage {}: {e}", tmp.display()))?;
        std::io::Write::write_all(&mut f, new_bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("update-write {}: {e}", tmp.display()))?;
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("update-chmod {}: {e}", tmp.display()))?;
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    // Move existing binary to `.prev` (allowed even while running on both Linux & Windows).
    let _ = std::fs::remove_file(&prev);
    let had_prev = target_exe.exists();
    if had_prev {
        if let Err(e) = std::fs::rename(target_exe, &prev) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("update-backup {}: {e}", prev.display()));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, target_exe) {
        let _ = std::fs::remove_file(&tmp);
        if had_prev {
            let _ = std::fs::rename(&prev, target_exe);
        }
        return Err(format!("update-swap {}: {e}", target_exe.display()));
    }

    // Verify the new binary passes the health check before committing.
    if let Err(probe_err) = health_probe(target_exe) {
        let failed = parent.join(format!(".farmd-failed-{}.tmp", std::process::id()));
        let _ = std::fs::rename(target_exe, &failed);
        if had_prev {
            let _ = std::fs::rename(&prev, target_exe);
        }
        let _ = std::fs::remove_file(&failed);
        return Err(format!("update-rollback: {probe_err}"));
    }

    // Best-effort cleanup of `.prev` (on Windows the currently executing image
    // may remain locked until this process exits; the new process cleans it up).
    let _ = std::fs::remove_file(&prev);
    Ok(UpdateRecord {
        schema: UPDATE_RECORD_SCHEMA.into(),
        from_version: from_version.into(),
        to_version: to_version.into(),
        updated_ms: now_ms(),
    })
}

/// Default health probe: verify `--version` prints `farmd <expected>` and
/// `ping` succeeds against the configured farm server.
pub fn default_health_probe(
    new_exe: &Path,
    expected_version: &str,
    addr: &str,
    server_key: &str,
    token_file: &Path,
) -> Result<(), String> {
    let mut ver_cmd = std::process::Command::new(new_exe);
    ver_cmd
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        ver_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ver_out = ver_cmd
        .output()
        .map_err(|e| format!("probe --version spawn: {e}"))?;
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
        .arg(token_file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        ping_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ping_out = ping_cmd
        .output()
        .map_err(|e| format!("probe ping spawn: {e}"))?;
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
/// or the reference wire (`releases`).
pub fn fetch_manifest(
    addr: &str,
    server_key: &str,
    token: &str,
    timeout: Duration,
) -> Result<ReleaseManifest, String> {
    if https_wire::is_http_server(addr) {
        let raw = https_wire::get_authenticated(
            addr,
            server_key,
            token,
            "/releases",
            timeout,
            256 * 1024,
        )?;
        serde_json::from_slice(&raw).map_err(|e| format!("bad-release-manifest: {e}"))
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
        serde_json::from_value(val).map_err(|e| format!("bad-release-manifest: {e}"))
    }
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
/// download and verify it against the pinned `server_key`, swap atomically,
/// probe health, and save the update record. Returns `Ok(None)` when already
/// current (or no release is published for this platform).
#[allow(clippy::too_many_arguments)]
pub fn check_and_apply(
    addr: &str,
    server_key: &str,
    token: &str,
    token_file: &Path,
    target_exe: &Path,
    record_dir: &Path,
    current_version: &str,
    timeout: Duration,
) -> Result<Option<UpdateRecord>, String> {
    let manifest = fetch_manifest(addr, server_key, token, timeout)?;
    let platform = current_platform();
    let Some(entry) = manifest.releases.iter().find(|r| r.platform == platform) else {
        return Ok(None);
    };
    if !is_newer(&entry.version, current_version) {
        return Ok(None);
    }
    let dl_timeout = timeout.max(Duration::from_secs(60));
    let bytes = fetch_release_binary(addr, server_key, token, entry, dl_timeout)?;
    verify_release(entry, &bytes, server_key)?;
    let rec = apply_verified_binary(
        target_exe,
        &bytes,
        current_version,
        &entry.version,
        |new_exe| default_health_probe(new_exe, &entry.version, addr, server_key, token_file),
    )?;
    save_update_record(record_dir, &rec);
    Ok(Some(rec))
}

/// Replace the running Unix process image with the newly swapped binary using
/// the exact same CLI arguments (`execv`). Only returns on error.
#[cfg(not(windows))]
pub fn reexec_self(exe: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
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
        assert!(!is_newer("0.44.6", "0.44.6"));
        assert!(!is_newer("0.44.5", "0.44.6"));
        assert!(!is_newer("not-a-version", "0.44.6"));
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
            sha256: hash,
            size,
            signature: hex(&sig.to_bytes()),
        };
        verify_release(&entry, body, &pk_hex).unwrap();

        // Tampered binary bytes -> bad-release-hash
        let mut tampered = body.to_vec();
        tampered[0] ^= 0xff;
        let err = verify_release(&entry, &tampered, &pk_hex).unwrap_err();
        assert!(err.starts_with("bad-release-hash:"), "{err}");

        // Wrong server key -> bad-release-signature
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let other_hex = hex(other.verifying_key().as_bytes());
        let err2 = verify_release(&entry, body, &other_hex).unwrap_err();
        assert!(err2.starts_with("bad-release-signature:"), "{err2}");

        // Tampered version in manifest (valid hash, mismatched signature)
        let mut bad_ver = entry.clone();
        bad_ver.version = "9.9.9".into();
        let err3 = verify_release(&bad_ver, body, &pk_hex).unwrap_err();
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
        let err = apply_verified_binary(&exe, b"bad-new-binary", "0.44.6", "0.45.0", |_| {
            Err("probe failed".into())
        })
        .unwrap_err();
        assert!(err.contains("update-rollback:"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary");
        assert!(!prev_binary_path(&exe).exists());

        // Passing probe -> swaps cleanly and removes .prev
        let rec = apply_verified_binary(&exe, b"good-new-binary", "0.44.6", "0.45.0", |_| Ok(()))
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
}
