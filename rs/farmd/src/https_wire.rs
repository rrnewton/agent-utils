//! Direct HTTPS/HTTP-loopback transport for `farmd` (#3105 farmd-tray-dashboard).
//!
//! Lets Windows and remote clients talk directly to a farm behind TLS
//! (e.g. `https://farm.example.com/farm-api/v1`) without a manual SSH
//! tunnel while preserving `farmd/wire/v4`'s pinned Ed25519 server-key
//! proof: every call verifies a fresh signed challenge against the
//! pinned `server_key` before sending any token.
//!
//! Plaintext `http://` is restricted strictly to numeric loopback
//! (`127.0.0.1` / `[::1]`) for local tests; any remote host requires
//! `https://` verified with `rustls` + `webpki-roots`.

use crate::*;
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const CONNECTION_CODE_PREFIX: &str = "farmd1_";

/// One-time connection code produced by the portal and pasted into the
/// installer wizard.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ConnectionCode {
    pub(crate) v: u32,
    pub(crate) server: String,
    pub(crate) server_key: String,
    pub(crate) pairing_token: String,
    pub(crate) expires_ms: u64,
    /// Optional offline Ed25519 release-signing public keys (64 lowercase hex)
    /// pinned by clients/workers for self-update verification (HIGH-2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) release_keys: Vec<String>,
}

/// Whether `addr` is an HTTP(S) farm endpoint rather than a raw TCP/Unix
/// wire address. Plaintext `http://` is permitted ONLY on numeric loopback.
pub(crate) fn is_http_server(addr: &str) -> bool {
    if addr.starts_with("https://") {
        return true;
    }
    if let Some(rest) = addr.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        return authority.starts_with("127.0.0.1:")
            || authority == "127.0.0.1"
            || authority.starts_with("[::1]:")
            || authority == "[::1]";
    }
    false
}

#[derive(Clone, Debug)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    base_path: String,
    host_header: String,
}

fn parse_url(raw: &str) -> Result<ParsedUrl, String> {
    if raw.bytes().any(|b| b <= 0x20 || b == 0x7f) || raw.contains('?') || raw.contains('#') {
        return Err(format!("bad-server-url: invalid characters in {raw:?}"));
    }
    let (https, rest) = if let Some(r) = raw.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        if !is_http_server(raw) {
            return Err(format!(
                "insecure-server-url: {raw} must use https:// (plaintext http:// is allowed on numeric loopback only)"
            ));
        }
        (false, r)
    } else {
        return Err(format!(
            "bad-server-url: expected https:// URL, got {raw:?}"
        ));
    };
    if rest.contains('@') {
        return Err("bad-server-url: userinfo not allowed in server URL".into());
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("bad-server-url: missing host".into());
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port, host_header) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err("bad-server-url: unterminated IPv6 host".into());
        };
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("bad-server-url: bad port in {authority}"))?
        } else if tail.is_empty() {
            default_port
        } else {
            return Err(format!("bad-server-url: bad authority {authority}"));
        };
        let hh = if port == default_port {
            format!("[{ipv6}]")
        } else {
            format!("[{ipv6}]:{port}")
        };
        (ipv6.to_string(), port, hh)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("bad-server-url: bad port in {authority}"))?;
        let hh = if port == default_port {
            h.to_string()
        } else {
            format!("{h}:{port}")
        };
        (h.to_string(), port, hh)
    } else {
        (authority.to_string(), default_port, authority.to_string())
    };
    if host.is_empty() {
        return Err("bad-server-url: empty host".into());
    }
    let base_path = path.trim_end_matches('/').to_string();
    Ok(ParsedUrl {
        https,
        host,
        port,
        base_path,
        host_header,
    })
}

pub(crate) fn validate_http_server(raw: &str) -> Result<(), String> {
    parse_url(raw).map(|_| ())
}

pub(crate) fn parse_connection_code(raw: &str) -> Result<ConnectionCode, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("bad-connection-code: connection code is empty".into());
    }
    let json_bytes = if let Some(b64) = trimmed.strip_prefix(CONNECTION_CODE_PREFIX) {
        let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&compact)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(&compact))
            .map_err(|e| format!("bad-connection-code: invalid base64 ({e})"))?
    } else if trimmed.starts_with('{') {
        trimmed.as_bytes().to_vec()
    } else {
        return Err(format!(
            "bad-connection-code: expected a code starting with {CONNECTION_CODE_PREFIX}"
        ));
    };
    let code: ConnectionCode = serde_json::from_slice(&json_bytes)
        .map_err(|e| format!("bad-connection-code: invalid JSON payload ({e})"))?;
    if code.v != 1 {
        return Err(format!(
            "bad-connection-code: unsupported version {}",
            code.v
        ));
    }
    validate_http_server(&code.server)?;
    if !sha256_id(&code.server_key) {
        return Err("bad-connection-code: server_key must be 64 lowercase hex characters".into());
    }
    if code.release_keys.len() > 16 || code.release_keys.iter().any(|k| !sha256_id(k)) {
        return Err(
            "bad-connection-code: release_keys entries must be 64 lowercase hex characters".into(),
        );
    }
    if code.pairing_token.trim().is_empty() {
        return Err("bad-connection-code: missing pairing_token".into());
    }
    if code.expires_ms > 0 && now_ms() >= code.expires_ms {
        return Err(
            "connection-code-expired: this connection code has expired; generate a fresh one on your farm portal"
                .into(),
        );
    }
    Ok(code)
}

fn tls_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(cfg)
    })
    .clone()
}

fn decode_chunked(mut input: &[u8], cap: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err("https-protocol: truncated chunked body".into());
        };
        let size_line = std::str::from_utf8(&input[..pos])
            .map_err(|_| "https-protocol: non-utf8 chunk size")?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(hex, 16)
            .map_err(|_| format!("https-protocol: invalid chunk size {hex:?}"))?;
        input = &input[pos + 2..];
        if len == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(len) > cap {
            return Err("https-protocol: response body past cap".into());
        }
        if input.len() < len + 2 {
            return Err("https-protocol: truncated chunk payload".into());
        }
        out.extend_from_slice(&input[..len]);
        input = &input[len + 2..];
    }
}

fn post_json(
    base_url: &str,
    endpoint: &str,
    payload: &Value,
    deadline: Duration,
    max_response: usize,
) -> Result<(u16, Vec<u8>), String> {
    post_json_auth(
        base_url,
        endpoint,
        None,
        None,
        payload,
        deadline,
        max_response,
    )
}

struct DeadlineTcp {
    inner: TcpStream,
    end: Instant,
}

impl DeadlineTcp {
    fn remaining(&self) -> std::io::Result<Duration> {
        self.end
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "HTTPS deadline expired")
            })
    }
}

impl Read for DeadlineTcp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.set_read_timeout(Some(self.remaining()?))?;
        self.inner.read(buf)
    }
}

impl Write for DeadlineTcp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.set_write_timeout(Some(self.remaining()?))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.remaining()?;
        self.inner.flush()
    }
}

fn post_json_auth(
    base_url: &str,
    endpoint: &str,
    authorization: Option<(&str, &str)>,
    worker_proof: Option<&str>,
    payload: &Value,
    deadline: Duration,
    max_response: usize,
) -> Result<(u16, Vec<u8>), String> {
    if let Some((tok, _)) = authorization {
        if tok.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("bad-token: bearer token contains whitespace or control characters".into());
        }
    }
    let u = parse_url(base_url)?;
    let end = Instant::now() + deadline;
    let remaining = || -> Result<Duration, String> {
        end.checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| format!("overall deadline ({} ms) exceeded", deadline.as_millis()))
    };
    let addrs: Vec<SocketAddr> = (u.host.as_str(), u.port)
        .to_socket_addrs()
        .map_err(|e| format!("connect {}:{} failed: {e}", u.host, u.port))?
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "connect {}:{}: no addresses resolved",
            u.host, u.port
        ));
    }
    let mut last_err = String::new();
    let mut tcp = None;
    for addr in addrs {
        let step = remaining()?.min(Duration::from_secs(10));
        match TcpStream::connect_timeout(&addr, step) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let tcp = tcp.ok_or_else(|| format!("connect {}:{}: {last_err}", u.host, u.port))?;
    let tcp = DeadlineTcp { inner: tcp, end };

    let body = serde_json::to_vec(payload).unwrap();
    let full_path = format!("{}{}", u.base_path, endpoint);
    let auth_header = match authorization {
        Some((t, nonce)) if !t.is_empty() => {
            let trimmed = t.trim();
            if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(
                    "bad-token-value: bearer token must not contain control characters or whitespace"
                        .into(),
                );
            }
            format!("Authorization: Bearer {trimmed}\r\nX-Farm-Challenge: {nonce}\r\n")
        }
        _ => String::new(),
    };
    let proof_header = worker_proof
        .map(|proof| format!("X-Farm-Worker-Challenge: {proof}\r\n"))
        .unwrap_or_default();
    let req_bytes = format!(
        "POST {full_path} HTTP/1.1\r\n\
         Host: {}\r\n\
         User-Agent: farmd/{}\r\n\
         {auth_header}{proof_header}\
         Content-Type: application/json\r\n\
         Accept: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        u.host_header,
        env!("CARGO_PKG_VERSION"),
        body.len()
    );

    let mut raw = Vec::new();
    let cap = max_response.saturating_add(32 * 1024);
    let mut read_all = |stream: &mut dyn Read| -> Result<(), String> {
        let mut buf = [0u8; 8192];
        loop {
            let n = stream.read(&mut buf).map_err(|e| {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) {
                    "timed out reading HTTPS response".to_string()
                } else {
                    format!("connect {}:{} read: {e}", u.host, u.port)
                }
            })?;
            if n == 0 {
                break;
            }
            if raw.len() + n > cap {
                return Err("https-protocol: response exceeded cap".into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        Ok(())
    };

    if u.https {
        let server_name = ServerName::try_from(u.host.clone())
            .map_err(|_| format!("bad-server-url: invalid TLS server name {}", u.host))?;
        let conn = ClientConnection::new(tls_config(), server_name)
            .map_err(|e| format!("tls-init: {e}"))?;
        let mut tls = StreamOwned::new(conn, tcp);
        tls.write_all(req_bytes.as_bytes())
            .and_then(|()| tls.write_all(&body))
            .and_then(|()| tls.flush())
            .map_err(|e| format!("connect {}:{} tls write: {e}", u.host, u.port))?;
        read_all(&mut tls)?;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req_bytes.as_bytes())
            .and_then(|()| tcp.write_all(&body))
            .and_then(|()| tcp.flush())
            .map_err(|e| format!("connect {}:{} write: {e}", u.host, u.port))?;
        read_all(&mut tcp)?;
    }

    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("empty connection: no HTTP response header".into());
    };
    let head =
        std::str::from_utf8(&raw[..split]).map_err(|_| "https-protocol: non-utf8 HTTP headers")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("https-protocol: bad status line {status_line:?}"))?;
    let mut chunked = false;
    let mut location = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if kl == "location" {
                location = val.to_string();
            }
        }
    }
    if (status == 302 || status == 303 || status == 403)
        && (location.contains("cloudflareaccess")
            || head.to_ascii_lowercase().contains("cloudflare-access"))
    {
        return Err(format!(
            "https-access-blocked: {base_url} redirected to Cloudflare Access login; add an Access bypass policy for {}/farm-api/*",
            u.host_header
        ));
    }
    let body_slice = &raw[split + 4..];
    let decoded = if chunked {
        decode_chunked(body_slice, max_response)?
    } else {
        body_slice.to_vec()
    };
    Ok((status, decoded))
}

fn get_bearer(
    nonce: &str,
    base_url: &str,
    endpoint: &str,
    token: &str,
    deadline: Duration,
    max_response: usize,
) -> Result<(u16, Vec<u8>), String> {
    let tok = token.trim();
    if tok.is_empty() || tok.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            "bad-token-value: bearer token must not contain control characters or whitespace"
                .into(),
        );
    }
    if endpoint
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("bad-http-endpoint: endpoint contains control characters or whitespace".into());
    }
    let u = parse_url(base_url)?;
    let end = Instant::now() + deadline;
    let remaining = || -> Result<Duration, String> {
        end.checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| format!("overall deadline ({} ms) exceeded", deadline.as_millis()))
    };
    let addrs: Vec<SocketAddr> = (u.host.as_str(), u.port)
        .to_socket_addrs()
        .map_err(|e| format!("connect {}:{} failed: {e}", u.host, u.port))?
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "connect {}:{}: no addresses resolved",
            u.host, u.port
        ));
    }
    let mut last_err = String::new();
    let mut tcp = None;
    for addr in addrs {
        let step = remaining()?.min(Duration::from_secs(10));
        match TcpStream::connect_timeout(&addr, step) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let tcp = tcp.ok_or_else(|| format!("connect {}:{}: {last_err}", u.host, u.port))?;
    let rem = remaining()?;
    let _ = tcp.set_read_timeout(Some(rem));
    let _ = tcp.set_write_timeout(Some(rem));

    let full_path = format!("{}{}", u.base_path, endpoint);
    let req_bytes = format!(
        "GET {full_path} HTTP/1.1\r\n\
         Host: {}\r\n\
         User-Agent: farmd/{}\r\n\
         X-Farm-Challenge: {nonce}\r\n\
         Authorization: Bearer {}\r\n\
         Connection: close\r\n\r\n",
        u.host_header,
        env!("CARGO_PKG_VERSION"),
        token.trim(),
    );

    let mut raw = Vec::new();
    let cap = max_response.saturating_add(32 * 1024);
    let mut read_all = |stream: &mut dyn Read| -> Result<(), String> {
        let mut buf = [0u8; 16384];
        loop {
            let n = stream.read(&mut buf).map_err(|e| {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) {
                    "timed out reading HTTPS response".to_string()
                } else {
                    format!("connect {}:{} read: {e}", u.host, u.port)
                }
            })?;
            if n == 0 {
                break;
            }
            if raw.len() + n > cap {
                return Err("https-protocol: response exceeded cap".into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        Ok(())
    };

    if u.https {
        let server_name = ServerName::try_from(u.host.clone())
            .map_err(|_| format!("bad-server-url: invalid TLS server name {}", u.host))?;
        let conn = ClientConnection::new(tls_config(), server_name)
            .map_err(|e| format!("tls-init: {e}"))?;
        let mut tls = StreamOwned::new(conn, tcp);
        tls.write_all(req_bytes.as_bytes())
            .and_then(|()| tls.flush())
            .map_err(|e| format!("connect {}:{} tls write: {e}", u.host, u.port))?;
        read_all(&mut tls)?;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req_bytes.as_bytes())
            .and_then(|()| tcp.flush())
            .map_err(|e| format!("connect {}:{} write: {e}", u.host, u.port))?;
        read_all(&mut tcp)?;
    }

    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("empty connection: no HTTP response header".into());
    };
    let head =
        std::str::from_utf8(&raw[..split]).map_err(|_| "https-protocol: non-utf8 HTTP headers")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("https-protocol: bad status line {status_line:?}"))?;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.trim().to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    let body_slice = &raw[split + 4..];
    let decoded = if chunked {
        decode_chunked(body_slice, max_response)?
    } else {
        body_slice.to_vec()
    };
    Ok((status, decoded))
}

/// Verify the server's pinned Ed25519 identity via `/challenge`, then perform
/// a Bearer-authenticated `GET` against `endpoint` (e.g. `/releases`).
pub(crate) fn get_authenticated(
    base_url: &str,
    server_key: &str,
    token: &str,
    endpoint: &str,
    deadline: Duration,
    max_response: usize,
) -> Result<Vec<u8>, String> {
    let start = Instant::now();
    let worker_token = endpoint.starts_with("/images/").then_some(token);
    let nonce = verify_server_challenge_for_worker(base_url, server_key, deadline, worker_token)?;
    let rem = deadline
        .checked_sub(start.elapsed())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| format!("overall deadline ({} ms) exceeded", deadline.as_millis()))?;
    let (status, body) = get_bearer(&nonce, base_url, endpoint, token, rem, max_response)?;
    if status == 401 || status == 403 {
        return Err(format!("unauthorized: {endpoint} answered HTTP {status}"));
    }
    if status != 200 {
        return Err(format!("https-error: {endpoint} answered HTTP {status}"));
    }
    Ok(body)
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 {
        return Err("bad-hex: odd length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "bad-hex".into()))
        .collect()
}

/// The web server in front of the farm answers in its place while the farm
/// server restarts. That is no answer from the farm, and it is worth asking again.
fn answered_by_farm(status: u16, endpoint: &str) -> Result<(), String> {
    if matches!(status, 502..=504) {
        return Err(format!(
            "https-unavailable: {endpoint} answered HTTP {status}, the farm server is away"
        ));
    }
    Ok(())
}

/// An authenticated request for the worker's existing challenge budget.
/// The proof cannot authenticate a wire request. The client sends its bearer
/// credential only after checking the pinned server signature.
pub(crate) struct WorkerChallengeProof {
    #[cfg(any(not(windows), test))]
    pub(crate) credential_id: String,
    #[cfg(any(not(windows), test))]
    pub(crate) nonce: [u8; 32],
    #[cfg(any(not(windows), test))]
    issued_ms: u64,
    #[cfg(any(not(windows), test))]
    signature: [u8; 32],
}

impl WorkerChallengeProof {
    pub(crate) fn credential_id(token_hash: &str) -> String {
        sha256_hex(format!("farmd/worker-challenge-id/v1\n{token_hash}").as_bytes())
    }

    #[cfg(any(not(windows), test))]
    pub(crate) fn parse(value: &str, now: u64) -> Option<Self> {
        let [credential_id, issued, nonce, signature] =
            value.split('.').collect::<Vec<_>>().try_into().ok()?;
        let issued_ms = issued.parse::<u64>().ok()?;
        if !sha256_id(credential_id) || now.abs_diff(issued_ms) > 30_000 {
            return None;
        }
        Some(Self {
            credential_id: credential_id.to_owned(),
            nonce: unhex(nonce)?,
            issued_ms,
            signature: unhex(signature)?,
        })
    }

    fn message(server_key: &str, issued_ms: u64, nonce: &[u8; 32]) -> String {
        format!(
            "farmd/worker-challenge/v1\n{server_key}\n{issued_ms}\n{}",
            hex_lower(nonce)
        )
    }

    fn key(token_hash: &str) -> ring::hmac::Key {
        ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token_hash.as_bytes())
    }

    fn sign(token: &str, server_key: &str, issued_ms: u64, nonce: &[u8; 32]) -> String {
        let token_hash = sha256_hex(token.trim().as_bytes());
        let credential_id = Self::credential_id(&token_hash);
        let message = Self::message(server_key, issued_ms, nonce);
        let signature = ring::hmac::sign(&Self::key(&token_hash), message.as_bytes());
        format!(
            "{credential_id}.{issued_ms}.{}.{}",
            hex_lower(nonce),
            hex_lower(signature.as_ref())
        )
    }

    #[cfg(any(not(windows), test))]
    pub(crate) fn verifies(&self, token_hash: &str, server_key: &str) -> bool {
        let message = Self::message(server_key, self.issued_ms, &self.nonce);
        ring::hmac::verify(&Self::key(token_hash), message.as_bytes(), &self.signature).is_ok()
    }
}

pub(crate) fn verify_server_challenge(
    base_url: &str,
    server_key: &str,
    deadline: Duration,
) -> Result<String, String> {
    verify_server_challenge_for_worker(base_url, server_key, deadline, None)
}

fn verify_server_challenge_for_worker(
    base_url: &str,
    server_key: &str,
    deadline: Duration,
    worker_token: Option<&str>,
) -> Result<String, String> {
    let end = Instant::now() + deadline;
    let mut backoff = Duration::from_secs(1);
    loop {
        let left = end
            .checked_duration_since(Instant::now())
            .ok_or("overall deadline before HTTPS challenge")?;
        let reply = request_server_challenge(base_url, server_key, left, worker_token);
        if worker_token.is_none()
            || reply
                .as_ref()
                .err()
                .is_none_or(|e| e != "server-auth: /challenge answered HTTP 429")
        {
            return reply;
        }
        let wait = worker_retry_delay(backoff);
        if Instant::now() + wait >= end {
            return reply;
        }
        std::thread::sleep(wait);
        backoff = (backoff * 2).min(Duration::from_secs(8));
    }
}

pub(crate) fn worker_retry_delay(backoff: Duration) -> Duration {
    let mut random = [0; 2];
    let _ = random_fill(&mut random);
    backoff + Duration::from_millis(u64::from(u16::from_le_bytes(random)) % 1000)
}

fn request_server_challenge(
    base_url: &str,
    server_key: &str,
    deadline: Duration,
    worker_token: Option<&str>,
) -> Result<String, String> {
    if !sha256_id(server_key) {
        return Err("bad-server-key: want 64 lowercase hex characters".into());
    }
    let mut nonce = [0u8; 32];
    random_fill(&mut nonce)?;
    let challenge = hex_lower(&nonce);
    let proof =
        worker_token.map(|token| WorkerChallengeProof::sign(token, server_key, now_ms(), &nonce));
    let (status, body) = post_json_auth(
        base_url,
        "/challenge",
        None,
        proof.as_deref(),
        &json!({"schema": WIRE, "challenge": challenge}),
        deadline,
        16 * 1024,
    )?;
    answered_by_farm(status, "/challenge")?;
    if status != 200 {
        return Err(format!("server-auth: /challenge answered HTTP {status}"));
    }
    let v: Value = serde_json::from_slice(&body)
        .map_err(|e| format!("server-auth: invalid /challenge JSON: {e}"))?;
    let got_key = v["server_key"]
        .as_str()
        .ok_or("server-auth: missing server_key")?;
    if got_key != server_key {
        return Err(format!(
            "server-auth: pinned server_key mismatch (expected {}, got {got_key})",
            &server_key[..12]
        ));
    }
    let pk_bytes: [u8; 32] = hex_decode(server_key)?
        .try_into()
        .map_err(|_| "server-auth: bad key length")?;
    let vk = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| format!("server-auth: bad verifying key: {e}"))?;
    // Prefer domain-separated challenge signature verified strictly (MED-1);
    // fall back to strict-verified legacy signature only when talking to an
    // older server that does not yet emit domain_signature.
    if let Some(domain_sig_hex) = v["domain_signature"].as_str() {
        let sig_bytes: [u8; 64] = hex_decode(domain_sig_hex)?
            .try_into()
            .map_err(|_| "server-auth: bad domain_signature length")?;
        let sig = Signature::from_bytes(&sig_bytes);
        let msg = format!("farmd/https-challenge/v1\n{challenge}");
        vk.verify_strict(msg.as_bytes(), &sig)
            .map_err(|_| "server-auth: invalid domain-separated server signature".to_string())
    } else {
        let sig_hex = v["signature"]
            .as_str()
            .ok_or("server-auth: missing signature")?;
        let sig_bytes: [u8; 64] = hex_decode(sig_hex)?
            .try_into()
            .map_err(|_| "server-auth: bad signature length")?;
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify_strict(challenge.as_bytes(), &sig)
            .map_err(|_| "server-auth: invalid server signature".to_string())
    }?;
    Ok(challenge)
}

pub(crate) fn https_request(
    base_url: &str,
    server_key: &str,
    token: Option<&str>,
    verb: &str,
    body: Value,
    blob: &[u8],
    deadline: Duration,
) -> Result<(Value, Vec<u8>), String> {
    let start = Instant::now();
    let worker_token = match verb {
        "claim" | "renew" | "append-log" | "upload" | "report" | "report-usage" => token,
        _ => None,
    };
    let nonce = verify_server_challenge_for_worker(base_url, server_key, deadline, worker_token)?;
    let mut payload = json!({
        "schema": WIRE,
        "verb": verb,
        "token": token.unwrap_or(""),
        "body": body,
    });
    if !blob.is_empty() {
        payload["blob_b64"] = Value::String(base64::engine::general_purpose::STANDARD.encode(blob));
    }
    let left = deadline
        .checked_sub(start.elapsed())
        .filter(|left| !left.is_zero())
        .ok_or("overall deadline before HTTPS wire request")?;
    let (status, resp_bytes) = post_json_auth(
        base_url,
        "/wire",
        token.filter(|t| !t.is_empty()).map(|t| (t, nonce.as_str())),
        None,
        &payload,
        left,
        8 * 1024 * 1024,
    )?;
    let v: Value = serde_json::from_slice(&resp_bytes).map_err(|e| {
        // The farm's own 503 is JSON and says why.
        answered_by_farm(status, "/wire").err().unwrap_or_else(|| {
            format!("https-protocol: HTTP {status} invalid JSON from /wire: {e}")
        })
    })?;
    if v["ok"].as_bool() != Some(true) {
        let err = v["error"]
            .as_str()
            .unwrap_or("backend-error: wire request failed");
        return Err(err.to_string());
    }
    let out_blob = match v.get("blob_b64").and_then(|b| b.as_str()) {
        Some(s) if !s.is_empty() => base64::engine::general_purpose::STANDARD
            .decode(s)
            .map_err(|e| format!("https-protocol: bad blob_b64: {e}"))?,
        _ => Vec::new(),
    };
    Ok((v["body"].clone(), out_blob))
}

pub(crate) fn redeem_pairing_code(
    code: &ConnectionCode,
    deadline: Duration,
) -> Result<(String, String, String), String> {
    let start = Instant::now();
    verify_server_challenge(&code.server, &code.server_key, deadline)?;
    let left = deadline
        .saturating_sub(start.elapsed())
        .max(Duration::from_secs(1));
    let (status, resp_bytes) = post_json(
        &code.server,
        "/redeem",
        &json!({"schema": WIRE, "pairing_token": code.pairing_token}),
        left,
        64 * 1024,
    )?;
    let v: Value = serde_json::from_slice(&resp_bytes)
        .map_err(|e| format!("https-protocol: HTTP {status} invalid JSON from /redeem: {e}"))?;
    if v["ok"].as_bool() != Some(true) {
        let err = v["error"]
            .as_str()
            .unwrap_or("pairing-failed: could not redeem connection code");
        return Err(err.to_string());
    }
    let tok = v["token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("pairing-failed: server returned no token")?
        .to_string();
    let id = v["id"].as_str().unwrap_or("").to_string();
    let role = v["role"].as_str().unwrap_or("worker").to_string();
    Ok((tok, id, role))
}

fn random_fill(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::win32::random_bytes(buf)
    }
    #[cfg(not(windows))]
    {
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("random-unavailable: /dev/urandom: {e}"))?;
        f.read_exact(buf)
            .map_err(|e| format!("random-unavailable: {e}"))
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_code_round_trips_and_rejects_expired_or_insecure() {
        let payload = json!({
            "v": 1,
            "server": "https://farm.example.com/farm-api/v1",
            "server_key": "a".repeat(64),
            "pairing_token": "farmd_pair_test123",
            "expires_ms": now_ms() + 600_000,
        });
        let encoded = format!(
            "{CONNECTION_CODE_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
        );
        let parsed = parse_connection_code(&encoded).unwrap();
        assert_eq!(parsed.server, "https://farm.example.com/farm-api/v1");
        assert_eq!(parsed.pairing_token, "farmd_pair_test123");

        let expired = json!({
            "v": 1,
            "server": "https://farm.example.com/farm-api/v1",
            "server_key": "a".repeat(64),
            "pairing_token": "farmd_pair_old",
            "expires_ms": 1,
        });
        let exp_code = format!(
            "{CONNECTION_CODE_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(expired.to_string().as_bytes())
        );
        assert!(
            parse_connection_code(&exp_code)
                .unwrap_err()
                .starts_with("connection-code-expired:")
        );

        assert!(is_http_server("https://farm.example.com/farm-api/v1"));
        assert!(is_http_server("http://127.0.0.1:7412/farm-api/v1"));
        assert!(!is_http_server("http://farm.example.com/farm-api/v1"));
        assert!(!is_http_server("192.0.2.1:7411"));
    }
}

#[cfg(test)]
mod worker_challenge_tests {
    use super::WorkerChallengeProof;

    #[test]
    fn a_worker_challenge_proof_binds_the_recipient_nonce_and_clock() {
        let token = "synthetic worker token for a test";
        let hash = crate::sha256_hex(token.as_bytes());
        let server_key = "a".repeat(64);
        let value = WorkerChallengeProof::sign(token, &server_key, 1_000_000, &[1; 32]);
        let proof = WorkerChallengeProof::parse(&value, 1_000_001).unwrap();
        assert_eq!(
            proof.credential_id,
            WorkerChallengeProof::credential_id(&hash)
        );
        assert!(proof.verifies(&hash, &server_key));
        assert!(!proof.verifies(&hash, &"b".repeat(64)));
        assert!(!proof.verifies(&"f".repeat(64), &server_key));
        assert!(WorkerChallengeProof::parse(&value, 1_030_001).is_none());
        let mut altered = proof;
        altered.nonce = [2; 32];
        assert!(!altered.verifies(&hash, &server_key));
    }
}
