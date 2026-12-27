//! Three-tier locality-aware content-addressed artifact resolver for `farmd`
//! (`FARMD_DAG_ARTIFACT_ROUTING_SPEC_20261226.md`, PR 2).
//!
//! Resolves content-addressed DAG artifacts strictly by SHA-256 digest using
//! zero-leak opaque CAS keys (`blobs/sha256/<first2>/<64hex>`) across three tiers:
//!
//! - **Tier 0 (`LocalCas`):** worker-local content-addressed store (`0.0s`, zero network).
//! - **Tier 1 (`SameZonePeer`):** same-LAN / same-DC direct HTTP peer fetch
//!   authenticated by a short-lived, single-digest HMAC-SHA256 bearer token.
//! - **Tier 2 (`PresignedRemote`):** optional presigned HTTPS/R2 fallback (zero egress,
//!   24h TTL) used only when no same-zone peer holds the digest.
//!
//! Every fetched blob is verified against its expected 64-lowercase-hex SHA-256
//! digest BEFORE being atomically committed to local CAS; corrupt or tampered
//! responses are refused and never written to the store.

use crate::dag::{opaque_blob_key, ArtifactBlobHandle, ArtifactInput, ArtifactOutput};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum HTTP response header size accepted by the resolver (16 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
/// Default socket connect/read timeout for peer and presigned transfers.
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Which tier satisfied a content-addressed artifact resolution request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionTier {
    /// Satisfied directly from worker-local CAS (zero network).
    LocalCas,
    /// Fetched from an authenticated peer in the same `net_zone` (same LAN or DC).
    SameZonePeer,
    /// Fetched from an optional presigned HTTPS/R2 fallback URL.
    PresignedRemote,
}

/// Live same-zone peer lease advertising a content-addressed digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerLease {
    /// Opaque worker identifier holding the blob.
    pub worker_id: String,
    /// Locality zone (`eu-hel1`, `home-lan-<hash8>`, `us-ash`, etc.).
    pub net_zone: String,
    /// Base HTTP peer endpoint (e.g. `http://10.0.0.5:18998`).
    pub peer_base_url: String,
    /// Single-digest scoped HMAC bearer token minted by the coordinator.
    pub bearer_token: String,
    /// Unix timestamp (seconds) after which this peer lease is expired.
    pub expires_unix_secs: u64,
}

/// Optional Tier 2 presigned HTTPS/R2 fallback URL for cross-zone transfers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresignedFallback {
    /// Presigned single-object GET URL (must be `https://`, or numeric loopback
    /// `http://127.0.0.1` / `http://[::1]` in offline tests).
    pub url: String,
    /// Unix timestamp (seconds) after which this presigned URL is expired.
    pub expires_unix_secs: u64,
}

/// Ranked candidate source in a 3-tier resolution plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionCandidate {
    /// Tier 0: worker-local CAS path.
    LocalCas,
    /// Tier 1: authenticated peer in the same `net_zone`.
    SameZonePeer {
        /// Worker ID of the peer.
        worker_id: String,
        /// Full blob URL (`<peer_base_url>/blobs/sha256/<ab>/<64hex>`).
        url: String,
        /// Single-digest HMAC bearer token.
        bearer_token: String,
    },
    /// Tier 2: presigned HTTPS/R2 fallback URL.
    PresignedRemote {
        /// Full presigned URL.
        url: String,
    },
}

/// Outcome of resolving a content-addressed artifact into local CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedArtifact {
    /// Verified local CAS path (`<root>/blobs/sha256/<ab>/<64hex>`).
    pub path: PathBuf,
    /// Verified 64-lowercase-hex SHA-256 digest.
    pub sha256: String,
    /// Opaque zero-leak CAS key (`blobs/sha256/<ab>/<64hex>`).
    pub blob_key: String,
    /// Exact byte size of the verified blob.
    pub bytes: u64,
    /// Tier that satisfied the request.
    pub tier: ResolutionTier,
    /// Optional peer worker ID when satisfied by [`ResolutionTier::SameZonePeer`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_worker_id: Option<String>,
}

/// Scheduler locality weight estimate for fetching `bytes` from `tier`.
///
/// Matches `FARMD_DAG_ARTIFACT_ROUTING_SPEC_20261226.md` §4:
/// - `LocalCas`: `0`
/// - `SameZonePeer`: `bytes / 20` (5% effective weight — ~150–900 MiB/s)
/// - `PresignedRemote`: `bytes` (100% weight — cross-zone WAN/Comcast)
pub fn estimate_transfer_weight(bytes: u64, tier: ResolutionTier) -> u64 {
    match tier {
        ResolutionTier::LocalCas => 0,
        ResolutionTier::SameZonePeer => bytes / 20,
        ResolutionTier::PresignedRemote => bytes,
    }
}

/// Compute lowercase hex SHA-256 of an in-memory byte slice.
pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex_encode(&digest)
}

/// Compute lowercase hex SHA-256 of a file by streaming in 64 KiB chunks.
pub fn sha256_hex_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_encode(&hasher.finalize()), total))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Pure RFC 2104 HMAC-SHA256 using `sha2::Sha256` (zero extra dependencies).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut o_key_pad = [0x5cu8; BLOCK_SIZE];
    let mut i_key_pad = [0x36u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        o_key_pad[i] ^= k_block[i];
        i_key_pad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_digest);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Derive the domain-separated Tier 1 peer CAS HMAC secret from a worker's
/// stored token SHA-256 hash (`TokenRecord.sha256` on the server, or
/// `sha256_hex(token.as_bytes())` on the worker).
pub fn derive_peer_hmac_secret(token_sha256: &str) -> Vec<u8> {
    let msg = format!("farmd/cas-peer-hmac/v1:{token_sha256}");
    sha256_hex_bytes(msg.as_bytes()).into_bytes()
}

/// Validate a Tier 1 same-zone peer CAS HTTP base URL (`http://host:port` or `https://host:port`).
pub fn validate_peer_base_url(url: &str) -> Result<(), String> {
    if url.is_empty()
        || url.len() > 256
        || url.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || url.contains('?')
        || url.contains('#')
    {
        return Err(format!("bad-peer-url: invalid peer CAS base URL {url:?}"));
    }
    let parsed = parse_simple_url(url)?;
    if parsed.path_and_query != "/" {
        return Err(format!(
            "bad-peer-url: peer CAS base URL must not carry a path: {url:?}"
        ));
    }
    Ok(())
}

/// Mint a single-digest, time-bounded HMAC-SHA256 bearer token for Tier 1 peer fetch.
///
/// The token binds strictly to `blobs/sha256/<ab>/<64hex>` and `expires_unix_secs`,
/// so a token issued for one artifact cannot fetch any other blob from the peer.
pub fn mint_peer_token(
    secret: &[u8],
    sha256: &str,
    expires_unix_secs: u64,
) -> Result<String, String> {
    if secret.is_empty() {
        return Err("bad-hmac-secret: peer HMAC secret must be non-empty".into());
    }
    let blob_key = opaque_blob_key(sha256)?;
    let msg = format!("farmd/cas-peer/v1\nGET\n/{blob_key}\n{expires_unix_secs}");
    let mac = hmac_sha256(secret, msg.as_bytes());
    Ok(format!("{expires_unix_secs}.{}", hex_encode(&mac)))
}

/// Verify a single-digest HMAC-SHA256 bearer token against `sha256` and `now_unix_secs`.
pub fn verify_peer_token(
    secret: &[u8],
    sha256: &str,
    token: &str,
    now_unix_secs: u64,
) -> Result<(), String> {
    if secret.is_empty() {
        return Err("bad-hmac-secret: empty secret".into());
    }
    let (exp_str, mac_hex) = token
        .split_once('.')
        .ok_or_else(|| "bad-peer-token: expected <expires>.<hmac>".to_string())?;
    let exp: u64 = exp_str
        .parse()
        .map_err(|_| "bad-peer-token: non-numeric expiry".to_string())?;
    if now_unix_secs > exp {
        return Err("expired-peer-token: token has expired".into());
    }
    if mac_hex.len() != 64 {
        return Err("bad-peer-token: malformed MAC length".into());
    }
    let expected = mint_peer_token(secret, sha256, exp)?;
    if !ct_eq(token.as_bytes(), expected.as_bytes()) {
        return Err("invalid-peer-token: MAC mismatch".into());
    }
    Ok(())
}

/// Worker-local content-addressed blob store (`<root>/blobs/sha256/<ab>/<64hex>`).
#[derive(Debug, Clone)]
pub struct LocalCasStore {
    root: PathBuf,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

impl LocalCasStore {
    /// Open or create a local CAS rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, String> {
        let root = root.into();
        fs::create_dir_all(root.join("tmp"))
            .map_err(|e| format!("create cas tmp dir {}: {e}", root.display()))?;
        Ok(Self { root })
    }

    /// Return the root directory of this store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Compute the canonical opaque on-disk path for `sha256`.
    pub fn blob_path(&self, sha256: &str) -> Result<PathBuf, String> {
        let key = opaque_blob_key(sha256)?;
        Ok(self.root.join(key))
    }

    /// Store `data` by its SHA-256 digest atomically and return its [`ArtifactBlobHandle`].
    pub fn put_bytes(&self, data: &[u8]) -> Result<ArtifactBlobHandle, String> {
        let sha256 = sha256_hex_bytes(data);
        self.put_verified_bytes(&sha256, data)?;
        ArtifactBlobHandle::new(sha256, data.len() as u64)
    }

    /// Stream-hash a local file in 64 KiB chunks into a temp file and atomically
    /// commit it under `blobs/sha256/<ab>/<64hex>` without buffering large blobs in RAM.
    pub fn put_file(&self, src: &Path) -> Result<ArtifactBlobHandle, String> {
        let meta = fs::symlink_metadata(src).map_err(|e| format!("stat {}: {e}", src.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!(
                "cas-not-regular-file: {} must be a regular file",
                src.display()
            ));
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .root
            .join("tmp")
            .join(format!("stream-{}-{seq}.tmp", std::process::id()));
        let mut reader = fs::File::open(src).map_err(|e| format!("open {}: {e}", src.display()))?;
        let mut writer =
            fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        let copy_res = (|| -> Result<(), String> {
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| format!("read {}: {e}", src.display()))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                writer
                    .write_all(&buf[..n])
                    .map_err(|e| format!("write {}: {e}", tmp.display()))?;
                total += n as u64;
            }
            writer
                .sync_all()
                .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
            Ok(())
        })();
        drop(writer);
        if let Err(e) = copy_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }

        let sha256 = hex_encode(&hasher.finalize());
        let dest = self.blob_path(&sha256)?;
        if dest.is_file() {
            let _ = fs::remove_file(&tmp);
            return ArtifactBlobHandle::new(sha256, total);
        }
        if let Some(parent) = dest.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("create cas parent {}: {e}", parent.display()));
            }
        }
        if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            if dest.is_file() {
                return ArtifactBlobHandle::new(sha256, total);
            }
            return Err(format!(
                "rename {} -> {}: {e}",
                tmp.display(),
                dest.display()
            ));
        }
        ArtifactBlobHandle::new(sha256, total)
    }

    /// Verify `sha256(data) == expected_sha256` and atomically commit `data` to local CAS.
    ///
    /// Fails closed on any digest mismatch without writing to the canonical path.
    pub fn put_verified_bytes(
        &self,
        expected_sha256: &str,
        data: &[u8],
    ) -> Result<PathBuf, String> {
        let dest = self.blob_path(expected_sha256)?;
        let actual = sha256_hex_bytes(data);
        if actual != expected_sha256 {
            return Err(format!(
                "cas-sha256-mismatch: expected {expected_sha256}, got {actual}"
            ));
        }
        if dest.is_file() {
            return Ok(dest);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create cas parent {}: {e}", parent.display()))?;
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .root
            .join("tmp")
            .join(format!("blob-{}-{seq}.tmp", std::process::id()));
        {
            let mut f =
                fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
            f.write_all(data)
                .map_err(|e| format!("write {}: {e}", tmp.display()))?;
            f.sync_all()
                .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
        }
        if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            if dest.is_file() {
                return Ok(dest);
            }
            return Err(format!(
                "rename {} -> {}: {e}",
                tmp.display(),
                dest.display()
            ));
        }
        Ok(dest)
    }

    /// Look up `sha256` in local CAS and verify its bytes match `sha256`.
    ///
    /// If a corrupt file is detected on disk, it is removed and `Ok(None)` is
    /// returned so the caller safely re-fetches from Tier 1 or Tier 2.
    pub fn get_verified(&self, sha256: &str) -> Result<Option<(PathBuf, u64)>, String> {
        let dest = self.blob_path(sha256)?;
        if !dest.is_file() {
            return Ok(None);
        }
        let (actual, bytes) = sha256_hex_file(&dest)?;
        if actual != sha256 {
            let _ = fs::remove_file(&dest);
            return Ok(None);
        }
        Ok(Some((dest, bytes)))
    }
}

fn is_loopback_http_url(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        return authority.starts_with("127.0.0.1:")
            || authority == "127.0.0.1"
            || authority.starts_with("[::1]:")
            || authority == "[::1]";
    }
    false
}

/// Validate that a Tier 2 presigned fallback URL uses `https://` (or numeric loopback
/// `http://127.0.0.1` / `http://[::1]` for offline tests).
pub fn validate_presigned_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") || is_loopback_http_url(url) {
        return Ok(());
    }
    Err(format!(
        "unsafe-presigned-url: Tier 2 presigned URL must use https:// (got {url:?})"
    ))
}

/// Build an ordered 3-tier resolution plan for `sha256`:
/// 1. Tier 0 (`LocalCas`)
/// 2. Tier 1 (`SameZonePeer`): unexpired peers matching `consumer_zone`, sorted by `worker_id`
/// 3. Tier 2 (`PresignedRemote`): unexpired presigned HTTPS/R2 URL (if provided)
pub fn rank_candidates(
    sha256: &str,
    consumer_zone: &str,
    peers: &[PeerLease],
    presigned_fallback: Option<&PresignedFallback>,
    now_unix_secs: u64,
) -> Result<Vec<ResolutionCandidate>, String> {
    let blob_key = opaque_blob_key(sha256)?;
    let mut out = vec![ResolutionCandidate::LocalCas];

    let mut matching_peers: Vec<&PeerLease> = peers
        .iter()
        .filter(|p| {
            !consumer_zone.is_empty()
                && p.net_zone == consumer_zone
                && p.expires_unix_secs >= now_unix_secs
                && !p.peer_base_url.is_empty()
                && !p.bearer_token.is_empty()
        })
        .collect();
    matching_peers.sort_by(|a, b| a.worker_id.cmp(&b.worker_id));
    for p in matching_peers {
        let base = p.peer_base_url.trim_end_matches('/');
        out.push(ResolutionCandidate::SameZonePeer {
            worker_id: p.worker_id.clone(),
            url: format!("{base}/{blob_key}"),
            bearer_token: p.bearer_token.clone(),
        });
    }

    if let Some(fb) = presigned_fallback {
        if fb.expires_unix_secs >= now_unix_secs {
            validate_presigned_url(&fb.url)?;
            out.push(ResolutionCandidate::PresignedRemote {
                url: fb.url.clone(),
            });
        }
    }

    Ok(out)
}

#[derive(Debug, Clone)]
struct SimpleUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_simple_url(url: &str) -> Result<SimpleUrl, String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!(
            "bad-url: expected http:// or https://, got {url:?}"
        ));
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(format!("bad-url: empty authority in {url:?}"));
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port) = if let Some(bracket_end) = authority.find(']') {
        if !authority.starts_with('[') {
            return Err(format!("bad-url: invalid IPv6 authority {authority:?}"));
        }
        let h = authority[1..bracket_end].to_string();
        let after = &authority[bracket_end + 1..];
        let p = if let Some(ps) = after.strip_prefix(':') {
            ps.parse::<u16>()
                .map_err(|_| format!("bad-url: invalid port {ps:?}"))?
        } else if after.is_empty() {
            default_port
        } else {
            return Err(format!("bad-url: trailing authority bytes {after:?}"));
        };
        (h, p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps
            .parse::<u16>()
            .map_err(|_| format!("bad-url: invalid port {ps:?}"))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), default_port)
    };
    Ok(SimpleUrl {
        https,
        host,
        port,
        path_and_query,
    })
}

fn tls_client_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    })
    .clone()
}

fn http_get_bytes(url: &str, bearer_token: Option<&str>) -> Result<Vec<u8>, String> {
    let parsed = parse_simple_url(url)?;
    let addrs: Vec<_> = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {}:{}: {e}", parsed.host, parsed.port))?
        .collect();
    let addr = *addrs
        .first()
        .ok_or_else(|| format!("resolve {}:{}: no addresses", parsed.host, parsed.port))?;
    let tcp = TcpStream::connect_timeout(&addr, DEFAULT_IO_TIMEOUT)
        .map_err(|e| format!("connect {addr}: {e}"))?;
    let _ = tcp.set_read_timeout(Some(DEFAULT_IO_TIMEOUT));
    let _ = tcp.set_write_timeout(Some(DEFAULT_IO_TIMEOUT));

    let host_header =
        if (parsed.https && parsed.port == 443) || (!parsed.https && parsed.port == 80) {
            parsed.host.clone()
        } else if parsed.host.contains(':') {
            format!("[{}]:{}", parsed.host, parsed.port)
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };
    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        parsed.path_and_query, host_header
    );
    if let Some(tok) = bearer_token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");

    let mut raw = Vec::new();
    if parsed.https {
        let server_name = ServerName::try_from(parsed.host.clone())
            .map_err(|_| format!("invalid TLS server name {:?}", parsed.host))?;
        let conn = ClientConnection::new(tls_client_config(), server_name)
            .map_err(|e| format!("tls init: {e}"))?;
        let mut tls = StreamOwned::new(conn, tcp);
        tls.write_all(req.as_bytes())
            .map_err(|e| format!("tls write: {e}"))?;
        tls.flush().map_err(|e| format!("tls flush: {e}"))?;
        tls.read_to_end(&mut raw)
            .map_err(|e| format!("tls read: {e}"))?;
    } else {
        let mut stream = tcp;
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("http write: {e}"))?;
        stream.flush().map_err(|e| format!("http flush: {e}"))?;
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("http read: {e}"))?;
    }

    let hdr_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "http-parse: missing header terminator".to_string())?;
    if hdr_end > MAX_HTTP_HEADER_BYTES {
        return Err("http-parse: response headers too large".into());
    }
    let header_str = std::str::from_utf8(&raw[..hdr_end])
        .map_err(|_| "http-parse: non-UTF8 response headers".to_string())?;
    let status_line = header_str.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("http-parse: bad status line {status_line:?}"))?;
    if status_code != 200 {
        return Err(format!("http-status-{status_code}: GET {url} failed"));
    }
    Ok(raw[hdr_end + 4..].to_vec())
}

/// Resolve `expected_sha256` across the 3 locality tiers (Local CAS -> Same-Zone Peer -> Presigned Fallback).
///
/// Verifies SHA-256 on every candidate; corrupt peer payloads are rejected and the
/// resolver automatically falls through to the next candidate tier.
pub fn resolve_artifact(
    store: &LocalCasStore,
    expected_sha256: &str,
    consumer_zone: &str,
    peers: &[PeerLease],
    presigned_fallback: Option<&PresignedFallback>,
    now_unix_secs: u64,
) -> Result<ResolvedArtifact, String> {
    let blob_key = opaque_blob_key(expected_sha256)?;
    let candidates = rank_candidates(
        expected_sha256,
        consumer_zone,
        peers,
        presigned_fallback,
        now_unix_secs,
    )?;

    let mut errors: Vec<String> = Vec::new();
    for cand in candidates {
        match cand {
            ResolutionCandidate::LocalCas => {
                if let Some((path, bytes)) = store.get_verified(expected_sha256)? {
                    return Ok(ResolvedArtifact {
                        path,
                        sha256: expected_sha256.to_string(),
                        blob_key,
                        bytes,
                        tier: ResolutionTier::LocalCas,
                        peer_worker_id: None,
                    });
                }
            }
            ResolutionCandidate::SameZonePeer {
                worker_id,
                url,
                bearer_token,
            } => match http_get_bytes(&url, Some(&bearer_token)) {
                Ok(data) => match store.put_verified_bytes(expected_sha256, &data) {
                    Ok(path) => {
                        return Ok(ResolvedArtifact {
                            path,
                            sha256: expected_sha256.to_string(),
                            blob_key,
                            bytes: data.len() as u64,
                            tier: ResolutionTier::SameZonePeer,
                            peer_worker_id: Some(worker_id),
                        });
                    }
                    Err(e) => errors.push(format!("peer {worker_id}: {e}")),
                },
                Err(e) => errors.push(format!("peer {worker_id}: {e}")),
            },
            ResolutionCandidate::PresignedRemote { url } => match http_get_bytes(&url, None) {
                Ok(data) => match store.put_verified_bytes(expected_sha256, &data) {
                    Ok(path) => {
                        return Ok(ResolvedArtifact {
                            path,
                            sha256: expected_sha256.to_string(),
                            blob_key,
                            bytes: data.len() as u64,
                            tier: ResolutionTier::PresignedRemote,
                            peer_worker_id: None,
                        });
                    }
                    Err(e) => errors.push(format!("presigned: {e}")),
                },
                Err(e) => errors.push(format!("presigned: {e}")),
            },
        }
    }

    Err(format!(
        "artifact-unresolvable ({blob_key}): {}",
        if errors.is_empty() {
            "not in local CAS and no eligible peers or presigned fallback".to_string()
        } else {
            errors.join("; ")
        }
    ))
}

/// Record of a producer node output published into worker-local CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedArtifact {
    /// Declared relative output name on the producer node.
    pub output_name: String,
    /// Verified content-addressed handle (`sha256` + exact byte length).
    pub handle: ArtifactBlobHandle,
    /// Zero-leak opaque CAS blob key (`blobs/sha256/<ab>/<64hex>`).
    pub blob_key: String,
    /// Local CAS file path (`<cas_root>/blobs/sha256/<ab>/<64hex>`).
    pub cas_path: PathBuf,
    /// Retention TTL in seconds declared by the producer node.
    pub ttl_secs: u64,
}

/// Verified read-only CAS mount staged on a consumer worker prior to execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedArtifactMount {
    /// Verified host CAS file path (`<cas_root>/blobs/sha256/<ab>/<64hex>`).
    pub cas_path: PathBuf,
    /// Destination path inside the consumer job/container (e.g. `/inputs/bins-web.tar.zst`).
    pub mount_as: String,
    /// Always `true`: DAG CAS artifacts are bind-mounted strictly read-only.
    pub read_only: bool,
    /// Verified 64-lowercase-hex SHA-256 digest.
    pub sha256: String,
    /// Zero-leak opaque CAS blob key (`blobs/sha256/<ab>/<64hex>`).
    pub blob_key: String,
    /// Exact verified byte size.
    pub bytes: u64,
    /// Locality tier that satisfied this input.
    pub tier: ResolutionTier,
    /// Peer worker ID when fetched from Tier 1 (`SameZonePeer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_worker_id: Option<String>,
}

impl StagedArtifactMount {
    /// Format as a read-only Podman bind-mount specification (`<host>:<dest>:ro`).
    pub fn podman_volume_arg(&self) -> String {
        format!("{}:{}:ro", self.cas_path.display(), self.mount_as)
    }
}

fn safe_relative_output_path(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 256
        || name.starts_with('/')
        || name.contains('\\')
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(format!(
            "bad-artifact-output-path: {name:?} must be a clean relative path"
        ));
    }
    for seg in name.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "bad-artifact-output-path: {name:?} contains invalid segment {seg:?}"
            ));
        }
    }
    Ok(())
}

/// Post-exec lifecycle hook: stream-hash and publish every declared
/// [`ArtifactOutput`] with `cas_publish == true` from `work_dir` into `store`.
///
/// Refuses missing outputs, path traversal, or non-regular files (including
/// symlinks) so a job cannot exfiltrate host files into the CAS.
pub fn publish_node_artifacts(
    work_dir: &Path,
    outputs: &[ArtifactOutput],
    store: &LocalCasStore,
) -> Result<Vec<PublishedArtifact>, String> {
    let mut published = Vec::new();
    for out in outputs {
        if !out.cas_publish {
            continue;
        }
        safe_relative_output_path(&out.name)?;
        let src = work_dir.join(&out.name);
        let handle = store
            .put_file(&src)
            .map_err(|e| format!("publish-artifact {:?}: {e}", out.name))?;
        let blob_key = handle.blob_key()?;
        let cas_path = store.blob_path(&handle.sha256)?;
        published.push(PublishedArtifact {
            output_name: out.name.clone(),
            handle,
            blob_key,
            cas_path,
            ttl_secs: out.ttl_secs,
        });
    }
    Ok(published)
}

/// Pre-exec lifecycle hook: resolve and SHA-256-verify every [`ArtifactInput`]
/// across Tier 0 (`LocalCas`) -> Tier 1 (`SameZonePeer`) -> Tier 2 (`PresignedRemote`)
/// and return read-only [`StagedArtifactMount`] bindings ready for container execution.
///
/// Fails closed if any `required` input cannot be resolved, if an upstream digest
/// disagrees with a pre-pinned `sha256`, or if fetched bytes fail SHA-256 verification.
pub fn stage_node_artifacts(
    inputs: &[ArtifactInput],
    resolved_handles: &BTreeMap<(String, String), ArtifactBlobHandle>,
    store: &LocalCasStore,
    consumer_zone: &str,
    peers_by_digest: &BTreeMap<String, Vec<PeerLease>>,
    presigned_by_digest: &BTreeMap<String, PresignedFallback>,
    now_unix_secs: u64,
) -> Result<Vec<StagedArtifactMount>, String> {
    let mut staged = Vec::new();
    for inp in inputs {
        let upstream = match (&inp.from_node, &inp.output) {
            (Some(node), Some(out)) => resolved_handles.get(&(node.clone(), out.clone())),
            _ => None,
        };
        let expected_sha256 = match (upstream, &inp.sha256) {
            (Some(u), Some(pinned)) => {
                if u.sha256 != *pinned {
                    return Err(format!(
                        "artifact-digest-mismatch: mount {:?} pinned {pinned} != upstream {}",
                        inp.mount_as, u.sha256
                    ));
                }
                u.sha256.clone()
            }
            (Some(u), None) => u.sha256.clone(),
            (None, Some(pinned)) => pinned.clone(),
            (None, None) => {
                if inp.required {
                    return Err(format!(
                        "missing-artifact-digest: required input {:?} has no resolved upstream handle or pinned sha256",
                        inp.mount_as
                    ));
                }
                continue;
            }
        };

        let peers = peers_by_digest
            .get(&expected_sha256)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let presigned = presigned_by_digest.get(&expected_sha256);

        match resolve_artifact(
            store,
            &expected_sha256,
            consumer_zone,
            peers,
            presigned,
            now_unix_secs,
        ) {
            Ok(res) => {
                if let Some(u) = upstream {
                    if res.bytes != u.bytes {
                        return Err(format!(
                            "artifact-size-mismatch: mount {:?} expected {} bytes, got {}",
                            inp.mount_as, u.bytes, res.bytes
                        ));
                    }
                }
                staged.push(StagedArtifactMount {
                    cas_path: res.path,
                    mount_as: inp.mount_as.clone(),
                    read_only: true,
                    sha256: res.sha256,
                    blob_key: res.blob_key,
                    bytes: res.bytes,
                    tier: res.tier,
                    peer_worker_id: res.peer_worker_id,
                });
            }
            Err(e) => {
                if inp.required {
                    return Err(format!("stage-artifact {:?}: {e}", inp.mount_as));
                }
            }
        }
    }
    Ok(staged)
}

/// Lightweight Tier 1 same-LAN / same-DC HMAC-authenticated CAS peer HTTP server.
///
/// Serves ONLY `GET /blobs/sha256/<ab>/<64hex>` after verifying the single-digest
/// HMAC-SHA256 `Authorization: Bearer <expires>.<mac>` token.
pub struct PeerCasServer {
    addr: String,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<()>>,
}

impl PeerCasServer {
    /// Bind and spawn a peer CAS HTTP server on `bind_addr` (e.g. `127.0.0.1:0`).
    pub fn bind(
        bind_addr: &str,
        store: LocalCasStore,
        hmac_secret: Vec<u8>,
    ) -> Result<Self, String> {
        let listener =
            TcpListener::bind(bind_addr).map_err(|e| format!("bind {bind_addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_bg = hits.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                        handle_peer_connection(&mut stream, &store, &hmac_secret, &hits_bg);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr: format!("http://{local_addr}"),
            stop,
            hits,
            handle: Some(handle),
        })
    }

    /// Return the base URL of this bound peer server (e.g. `http://127.0.0.1:41234`).
    pub fn base_url(&self) -> &str {
        &self.addr
    }

    /// Return the total number of authenticated `200 OK` CAS blobs served by this peer.
    pub fn served_hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
}

impl Drop for PeerCasServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn write_http_response(stream: &mut TcpStream, status: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_peer_connection(
    stream: &mut TcpStream,
    store: &LocalCasStore,
    hmac_secret: &[u8],
    hits: &AtomicU64,
) {
    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = match std::str::from_utf8(&buf[..n]) {
        Ok(s) => s,
        Err(_) => {
            write_http_response(stream, "400 Bad Request", b"bad-utf8");
            return;
        }
    };
    let mut lines = req.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method != "GET" {
        write_http_response(stream, "405 Method Not Allowed", b"get-only");
        return;
    }

    // Strict zero-leak opaque path validation: ONLY `/blobs/sha256/<ab>/<64hex>`.
    let Some(rest) = path.strip_prefix("/blobs/sha256/") else {
        write_http_response(stream, "400 Bad Request", b"bad-blob-path");
        return;
    };
    let Some((prefix, sha256)) = rest.split_once('/') else {
        write_http_response(stream, "400 Bad Request", b"bad-blob-path");
        return;
    };
    if opaque_blob_key(sha256).is_err() || prefix != &sha256[..2] {
        write_http_response(stream, "400 Bad Request", b"bad-blob-digest");
        return;
    }

    let mut bearer: Option<&str> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("authorization") {
                if let Some(tok) = v.trim().strip_prefix("Bearer ") {
                    bearer = Some(tok.trim());
                }
            }
        }
    }
    let Some(token) = bearer else {
        write_http_response(stream, "401 Unauthorized", b"missing-bearer");
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if verify_peer_token(hmac_secret, sha256, token, now).is_err() {
        write_http_response(stream, "401 Unauthorized", b"invalid-or-expired-token");
        return;
    }

    match store.get_verified(sha256) {
        Ok(Some((blob_path, _))) => match fs::read(&blob_path) {
            Ok(bytes) => {
                hits.fetch_add(1, Ordering::Relaxed);
                write_http_response(stream, "200 OK", &bytes);
            }
            Err(_) => write_http_response(stream, "500 Internal Server Error", b"read-failed"),
        },
        Ok(None) => write_http_response(stream, "404 Not Found", b"blob-not-found"),
        Err(_) => write_http_response(stream, "500 Internal Server Error", b"store-error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cas_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("farmd-cas-test-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn local_cas_hit_skips_network_and_uses_zero_leak_path() {
        let root = temp_cas_dir("local-hit");
        let store = LocalCasStore::new(&root).unwrap();
        let payload = b"bins-web-zstd-payload-bytes";
        let handle = store.put_bytes(payload).unwrap();

        let resolved = resolve_artifact(
            &store,
            &handle.sha256,
            "eu-hel1",
            &[PeerLease {
                worker_id: "unreachable-peer".into(),
                net_zone: "eu-hel1".into(),
                peer_base_url: "http://127.0.0.1:1".into(),
                bearer_token: "unused".into(),
                expires_unix_secs: now_secs() + 600,
            }],
            None,
            now_secs(),
        )
        .unwrap();

        assert_eq!(resolved.tier, ResolutionTier::LocalCas);
        assert_eq!(resolved.bytes, payload.len() as u64);
        // The path holds the content digest and nothing about the job.
        assert_eq!(resolved.blob_key, opaque_blob_key(&handle.sha256).unwrap());
        assert_eq!(resolved.path, root.join(&resolved.blob_key));
        assert_eq!(fs::read(&resolved.path).unwrap(), payload);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn same_zone_peer_fetch_succeeds_with_scoped_hmac_and_skips_cross_zone() {
        let peer_root = temp_cas_dir("peer-src");
        let consumer_root = temp_cas_dir("peer-dst");
        let peer_store = LocalCasStore::new(&peer_root).unwrap();
        let consumer_store = LocalCasStore::new(&consumer_root).unwrap();
        let payload = b"compact-bins-web-artifact-260mb-representative";
        let handle = peer_store.put_bytes(payload).unwrap();

        let secret = b"test-peer-hmac-secret-key-32bytes".to_vec();
        let server = PeerCasServer::bind("127.0.0.1:0", peer_store, secret.clone()).unwrap();
        let now = now_secs();
        let exp = now + 300;
        let tok = mint_peer_token(&secret, &handle.sha256, exp).unwrap();

        let peers = vec![
            PeerLease {
                worker_id: "cross-zone-peer".into(),
                net_zone: "us-ash".into(),
                peer_base_url: "http://127.0.0.1:1".into(),
                bearer_token: tok.clone(),
                expires_unix_secs: exp,
            },
            PeerLease {
                worker_id: "hel1-peer-01".into(),
                net_zone: "eu-hel1".into(),
                peer_base_url: server.base_url().to_string(),
                bearer_token: tok,
                expires_unix_secs: exp,
            },
        ];

        // Ranking must exclude the cross-zone peer completely.
        let plan = rank_candidates(&handle.sha256, "eu-hel1", &peers, None, now).unwrap();
        assert_eq!(plan.len(), 2);
        assert!(matches!(
            &plan[1],
            ResolutionCandidate::SameZonePeer { worker_id, .. } if worker_id == "hel1-peer-01"
        ));

        let resolved = resolve_artifact(
            &consumer_store,
            &handle.sha256,
            "eu-hel1",
            &peers,
            None,
            now,
        )
        .unwrap();
        assert_eq!(resolved.tier, ResolutionTier::SameZonePeer);
        assert_eq!(resolved.peer_worker_id.as_deref(), Some("hel1-peer-01"));
        assert_eq!(fs::read(&resolved.path).unwrap(), payload);

        // Subsequent resolution hits Tier 0 LocalCas with zero network calls.
        let second =
            resolve_artifact(&consumer_store, &handle.sha256, "eu-hel1", &[], None, now).unwrap();
        assert_eq!(second.tier, ResolutionTier::LocalCas);

        drop(server);
        let _ = fs::remove_dir_all(&peer_root);
        let _ = fs::remove_dir_all(&consumer_root);
    }

    #[test]
    fn peer_rejects_expired_wrong_digest_and_missing_tokens() {
        let peer_root = temp_cas_dir("peer-auth");
        let consumer_root = temp_cas_dir("consumer-auth");
        let peer_store = LocalCasStore::new(&peer_root).unwrap();
        let consumer_store = LocalCasStore::new(&consumer_root).unwrap();
        let handle = peer_store.put_bytes(b"secret-blob-content").unwrap();
        let other_sha = sha256_hex_bytes(b"different-blob");

        let secret = b"auth-secret-key".to_vec();
        let server = PeerCasServer::bind("127.0.0.1:0", peer_store, secret.clone()).unwrap();
        let now = now_secs();

        // Token minted for a DIFFERENT digest must be rejected by the peer (401).
        let wrong_digest_tok = mint_peer_token(&secret, &other_sha, now + 300).unwrap();
        let bad_peer = vec![PeerLease {
            worker_id: "hel1-peer".into(),
            net_zone: "eu-hel1".into(),
            peer_base_url: server.base_url().to_string(),
            bearer_token: wrong_digest_tok,
            expires_unix_secs: now + 300,
        }];
        let err = resolve_artifact(
            &consumer_store,
            &handle.sha256,
            "eu-hel1",
            &bad_peer,
            None,
            now,
        )
        .unwrap_err();
        assert!(err.contains("http-status-401"), "{err}");

        // Expired token must fail verify_peer_token.
        let expired_tok = mint_peer_token(&secret, &handle.sha256, now - 10).unwrap();
        let exp_err = verify_peer_token(&secret, &handle.sha256, &expired_tok, now).unwrap_err();
        assert!(exp_err.starts_with("expired-peer-token:"), "{exp_err}");

        drop(server);
        let _ = fs::remove_dir_all(&peer_root);
        let _ = fs::remove_dir_all(&consumer_root);
    }

    #[test]
    fn tampered_peer_fails_sha256_and_falls_back_to_tier2_presigned_url() {
        let consumer_root = temp_cas_dir("fallback-dst");
        let consumer_store = LocalCasStore::new(&consumer_root).unwrap();
        let good_payload = b"authentic-r2-fallback-blob";
        let expected_sha = sha256_hex_bytes(good_payload);

        // Start a rogue Tier 1 server that serves tampered bytes (wrong SHA-256).
        let rogue_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rogue_addr = rogue_listener.local_addr().unwrap();
        let rogue_thread = thread::spawn(move || {
            if let Ok((mut s, _)) = rogue_listener.accept() {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b);
                write_http_response(&mut s, "200 OK", b"TAMPERED-BYTES");
            }
        });

        // Start a loopback Tier 2 presigned-URL stub that serves the authentic payload.
        let r2_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let r2_addr = r2_listener.local_addr().unwrap();
        let r2_bytes = good_payload.to_vec();
        let r2_thread = thread::spawn(move || {
            if let Ok((mut s, _)) = r2_listener.accept() {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b);
                write_http_response(&mut s, "200 OK", &r2_bytes);
            }
        });

        let now = now_secs();
        let peers = vec![PeerLease {
            worker_id: "rogue-peer".into(),
            net_zone: "eu-hel1".into(),
            peer_base_url: format!("http://{rogue_addr}"),
            bearer_token: "123.abc".into(),
            expires_unix_secs: now + 300,
        }];
        let fallback = PresignedFallback {
            url: format!(
                "http://{r2_addr}/blobs/sha256/{}/{}",
                &expected_sha[..2],
                expected_sha
            ),
            expires_unix_secs: now + 300,
        };

        let resolved = resolve_artifact(
            &consumer_store,
            &expected_sha,
            "eu-hel1",
            &peers,
            Some(&fallback),
            now,
        )
        .unwrap();
        assert_eq!(resolved.tier, ResolutionTier::PresignedRemote);
        assert_eq!(fs::read(&resolved.path).unwrap(), good_payload);

        let _ = rogue_thread.join();
        let _ = r2_thread.join();
        let _ = fs::remove_dir_all(&consumer_root);
    }

    #[test]
    fn presigned_fallback_rejects_non_loopback_plaintext_http_and_weights_prefer_locality() {
        let err = validate_presigned_url("http://r2.example.com/blobs/sha256/aa/bb").unwrap_err();
        assert!(err.starts_with("unsafe-presigned-url:"), "{err}");
        validate_presigned_url("https://r2.example.com/blobs/sha256/aa/bb?X-Amz-Signature=1")
            .unwrap();

        let sz = 1_540_000_000u64;
        assert_eq!(estimate_transfer_weight(sz, ResolutionTier::LocalCas), 0);
        assert!(
            estimate_transfer_weight(sz, ResolutionTier::SameZonePeer)
                < estimate_transfer_weight(sz, ResolutionTier::PresignedRemote)
        );
    }
}
