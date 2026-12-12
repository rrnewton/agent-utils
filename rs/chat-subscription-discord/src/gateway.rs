//! The Discord Gateway **doorbell**: a WebSocket connection that only says "a channel or
//! native thread you subscribe to has a new post", so the REST poll runs at once instead of
//! at its next interval.
//!
//! A thread is its own channel, and a message payload names no parent. The plugin therefore
//! shares the thread ids its REST listing found ([`KnownThreads`]), and this connection adds
//! threads named by `GUILD_CREATE`, `THREAD_CREATE`, `THREAD_UPDATE` and `THREAD_LIST_SYNC`
//! when their parent is subscribed. That covers a thread that existed before a resumed
//! restart (REST seeding) and one created while connected (the thread event).
//!
//! The gateway never carries a message into the bridge. Every post still comes from the REST
//! listing after the committed cursor ([`crate::plugin`]), so exactness, ordering, the cursor and
//! the dedupe rules are the REST path's, unchanged. A dropped or missed gateway event usually
//! costs only latency: while the gateway is connected the plugin still sweeps every channel over
//! REST every `sweep_seconds`, and while it is not connected it polls every `poll_seconds`.
//! The exceptions are REST's own: a thread archived before the next listing can lose an unseen
//! post (only active threads are listed), and one 100-message page per poll may not cover a
//! larger gap. The endpoint is the configured URL; `GET /gateway/bot`, its session-start limit
//! and shards are not read.
//!
//! Guards, each tested in `tests/gateway.rs`:
//!
//! * **One connection per bot on this host.** Starting takes an exclusive `flock` on
//!   `<state_dir>/gateway-<bot>.lock` and keeps it for the connection's life. A second start for
//!   the same bot refuses instead of opening a second connection.
//! * **Restarts RESUME, not re-IDENTIFY.** The session id, resume URL and last sequence number
//!   are kept in `<state_dir>/gateway-<bot>.json` and used on the next start. Discord allows
//!   1,000 IDENTIFYs a day per token and resets the token of a bot that exceeds it.
//! * **An IDENTIFY budget.** Each IDENTIFY's time is recorded in the same file; when
//!   `identify_budget` of them fall in the last 24 hours the gateway stops for good (the REST
//!   poll carries on), so a crash loop cannot burn the daily allowance.
//! * **No privileged intent, no gateway.** Close code 4014 (disallowed intent: the bot lacks the
//!   Message Content intent), 4004 (authentication failed) and the other configuration close
//!   codes stop the gateway with [`FatalKind::Configuration`]; the plugin then fails the
//!   subscription rather than run on a misconfigured bot.
//! * **Zombie connections.** A heartbeat that was not acknowledged before the next one is due
//!   ends the connection, which then resumes.
//! * **Paced reconnects.** One delay covers every way a connection can end short of stopping:
//!   a refused session, a reconnect asked for before HELLO, a rate-limit close and a network
//!   failure all wait it out, and it doubles each time a connection ends without READY or
//!   RESUMED. Only a session that actually connected starts it over, so a server that keeps
//!   refusing is met ever more slowly instead of twice a second.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::{Message, WebSocket};

use crate::ids::Snowflake;
use crate::transport::Token;

/// The Gateway endpoint (API v10, JSON, no compression).
pub const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
/// `GUILDS` intent.
pub const INTENT_GUILDS: u64 = 1;
/// `GUILD_MESSAGES` intent: message create/update events in guild channels.
pub const INTENT_GUILD_MESSAGES: u64 = 1 << 9;
/// `MESSAGE_CONTENT` privileged intent. The doorbell does not read content, but the bridge does
/// (over REST), so the gateway asks for it and refuses to run when Discord disallows it.
pub const INTENT_MESSAGE_CONTENT: u64 = 1 << 15;
/// The intents the doorbell identifies with.
pub const INTENTS: u64 = INTENT_GUILDS | INTENT_GUILD_MESSAGES | INTENT_MESSAGE_CONTENT;
/// Socket read timeout: how often the loop wakes to heartbeat and to notice a stop.
const READ_TICK: Duration = Duration::from_millis(250);
/// Longest wait for HELLO after connecting.
const HELLO_DEADLINE: Duration = Duration::from_secs(30);
/// How often the sequence number is written back while connected.
const PERSIST_EVERY: Duration = Duration::from_secs(30);
const DAY: u64 = 24 * 60 * 60;
/// First wait before reconnecting: short, so the reconnect Discord asks a healthy session
/// for (op 7) resumes promptly.
const RECONNECT_MIN: Duration = Duration::from_millis(500);
/// Longest wait before reconnecting. The REST poll carries the bridge meanwhile.
const RECONNECT_MAX: Duration = Duration::from_secs(60);

/// Native thread ids whose parent is a subscribed channel, shared between the plugin's
/// REST listing and the gateway thread. Thread delete and archive events remove ids
/// here, and a complete REST listing removes ids known before it that are no longer
/// active (keeping any the gateway learned during it), so the set stays bounded by
/// the active threads plus at most one listing's concurrent arrivals. A stale id
/// meanwhile costs at most one extra REST poll.
pub type KnownThreads = Arc<Mutex<HashSet<Snowflake>>>;

/// A new empty [`KnownThreads`] set.
#[must_use]
pub fn known_threads() -> KnownThreads {
    Arc::new(Mutex::new(HashSet::new()))
}

fn lock_threads(threads: &KnownThreads) -> std::sync::MutexGuard<'_, HashSet<Snowflake>> {
    threads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the doorbell needs.
#[derive(Clone)]
pub struct GatewaySettings {
    /// `wss://` URL (a `ws://` URL is accepted only for a loopback host, for tests).
    pub url: String,
    /// The bot token.
    pub token: Token,
    /// This bot's user id (names the lock and state files).
    pub bot: Snowflake,
    /// Channels whose posts ring the doorbell.
    pub channels: HashSet<Snowflake>,
    /// Native threads of those channels, shared with the plugin (see [`KnownThreads`]).
    pub threads: KnownThreads,
    /// Directory for the lock and session files (created 0700 if missing).
    pub state_dir: PathBuf,
    /// Most IDENTIFYs allowed in any 24 hours before the gateway stops for good.
    pub identify_budget: u32,
}

/// Why the gateway stopped for good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FatalKind {
    /// The bot or its configuration is wrong (bad token, disallowed intent, ...): the
    /// subscription must not run.
    Configuration,
    /// The IDENTIFY budget is spent: the REST poll carries on without the doorbell.
    Budget,
}

/// Live status shared with the plugin.
#[derive(Debug, Default)]
pub struct GatewayStatus {
    connected: AtomicBool,
    fatal: Mutex<Option<(FatalKind, String)>>,
    identifies: Mutex<u32>,
    resumes: Mutex<u32>,
}

impl GatewayStatus {
    /// Whether a session is live (READY or RESUMED seen, connection not yet lost).
    #[must_use]
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Why the gateway stopped for good, if it did.
    #[must_use]
    pub fn fatal(&self) -> Option<(FatalKind, String)> {
        self.fatal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// IDENTIFYs sent by this handle.
    #[must_use]
    pub fn identifies(&self) -> u32 {
        *self
            .identifies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// RESUMEs sent by this handle.
    #[must_use]
    pub fn resumes(&self) -> u32 {
        *self
            .resumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_fatal(&self, kind: FatalKind, why: String) {
        eprintln!("agentctl-discord-plugin: gateway stopped ({kind:?}): {why}");
        *self
            .fatal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((kind, why));
    }

    fn bump(counter: &Mutex<u32>) {
        *counter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
    }
}

/// A running doorbell. Dropping it closes the connection (resumably) and releases the lock.
pub struct GatewayHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    status: Arc<GatewayStatus>,
}

impl GatewayHandle {
    /// The shared status.
    #[must_use]
    pub fn status(&self) -> &Arc<GatewayStatus> {
        &self.status
    }
}

impl Drop for GatewayHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The doorbell's callback, run (from the gateway thread) when a subscribed channel has news.
pub type Ring = Arc<dyn Fn() + Send + Sync>;

/// Take the host lock and start the doorbell thread.
///
/// # Errors
///
/// An invalid URL, an unusable state directory, or the lock already held (another process or
/// subscription on this host has a gateway connection for this bot).
pub fn start(settings: GatewaySettings, ring: Ring) -> Result<GatewayHandle, String> {
    check_url(&settings.url)?;
    fs::create_dir_all(&settings.state_dir).map_err(|error| {
        format!(
            "gateway state directory {} cannot be created: {error}",
            settings.state_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&settings.state_dir, fs::Permissions::from_mode(0o700));
    }
    let lock = lock_path(&settings.state_dir, settings.bot);
    let lock_file = take_lock(&lock)?;
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(GatewayStatus::default());
    let thread = {
        let stop = Arc::clone(&stop);
        let status = Arc::clone(&status);
        std::thread::Builder::new()
            .name("discord-gateway".to_owned())
            .spawn(move || {
                let _lock = lock_file;
                run(&settings, &ring, &stop, &status);
                status.connected.store(false, Ordering::SeqCst);
            })
            .map_err(|error| format!("gateway thread cannot start: {error}"))?
    };
    Ok(GatewayHandle {
        stop,
        thread: Some(thread),
        status,
    })
}

/// `<state_dir>/gateway-<bot>.lock`.
#[must_use]
pub fn lock_path(state_dir: &Path, bot: Snowflake) -> PathBuf {
    state_dir.join(format!("gateway-{bot}.lock"))
}

/// `<state_dir>/gateway-<bot>.json`.
#[must_use]
pub fn session_path(state_dir: &Path, bot: Snowflake) -> PathBuf {
    state_dir.join(format!("gateway-{bot}.json"))
}

fn check_url(url: &str) -> Result<(), String> {
    if url.starts_with("wss://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("ws://") {
        let host = rest.split(['/', '?']).next().unwrap_or("");
        let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
        if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
            return Ok(());
        }
    }
    Err("gateway_url must be wss:// (ws:// only for a loopback test server)".to_owned())
}

#[allow(unsafe_code)]
fn take_lock(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("gateway lock {} cannot be opened: {error}", path.display()))?;
    // SAFETY: flock on a file descriptor this function owns; no memory is shared.
    let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if held != 0 {
        return Err(format!(
            "another gateway connection for this bot is running on this host (lock {} is held); \
             exactly one gateway connection per bot token is allowed",
            path.display()
        ));
    }
    Ok(file)
}

/// The persisted session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Session {
    id: Option<String>,
    resume_url: Option<String>,
    seq: Option<u64>,
    identifies: Vec<u64>,
}

impl Session {
    fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            eprintln!(
                "agentctl-discord-plugin: gateway session file {} is unreadable; starting fresh",
                path.display()
            );
            return Self::default();
        };
        Self {
            id: value
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            resume_url: value
                .get("resume_gateway_url")
                .and_then(Value::as_str)
                .map(str::to_owned),
            seq: value.get("seq").and_then(Value::as_u64),
            identifies: value
                .get("identifies")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default(),
        }
    }

    fn save(&self, path: &Path) {
        let value = json!({
            "session_id": self.id,
            "resume_gateway_url": self.resume_url,
            "seq": self.seq,
            "identifies": self.identifies,
        });
        let temporary = path.with_extension("json.tmp");
        let written = (|| -> io::Result<()> {
            let mut file = File::create(&temporary)?;
            file.write_all(value.to_string().as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, path)
        })();
        if let Err(error) = written {
            eprintln!(
                "agentctl-discord-plugin: gateway session file {} not saved: {error}",
                path.display()
            );
        }
    }

    fn forget(&mut self) {
        self.id = None;
        self.resume_url = None;
        self.seq = None;
    }

    fn resumable(&self) -> bool {
        self.id.is_some() && self.seq.is_some()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// How one connection ended.
enum Ended {
    /// Reconnect; resume when the session is still valid.
    Reconnect { resume: bool },
    /// Stop for good.
    Fatal(FatalKind, String),
    /// The handle was dropped.
    Stopped,
    /// A network or protocol failure; reconnect (resuming) after the same backoff.
    Transient(String),
}

/// The wait before each reconnect, whichever way the connection ended.
///
/// One delay for both endings, because they can alternate: a refused session, then a refused
/// socket, then a refused session again would keep two separate delays short for ever. It
/// doubles after each connection that never connected and starts over only after one that
/// saw READY or RESUMED, so the first reconnect of a healthy session stays prompt while a
/// run of op 9 refusals, pre-HELLO op 7s or rate-limit closes (4008) before READY
/// is paced ever more slowly, up to [`RECONNECT_MAX`]. A session that connected and is then
/// refused at once therefore also starts over; the IDENTIFY budget is the bound on that.
struct ReconnectBackoff {
    next: Duration,
}

impl ReconnectBackoff {
    fn new() -> Self {
        Self {
            next: RECONNECT_MIN,
        }
    }

    /// The wait before reconnecting after a connection that did or did not connect.
    fn wait_after(&mut self, connected: bool) -> Duration {
        if connected {
            self.next = RECONNECT_MIN;
        }
        let wait = self.next;
        self.next = (self.next * 2).min(RECONNECT_MAX);
        wait
    }
}

fn run(settings: &GatewaySettings, ring: &Ring, stop: &AtomicBool, status: &GatewayStatus) {
    let path = session_path(&settings.state_dir, settings.bot);
    let mut session = Session::load(&path);
    let mut backoff = ReconnectBackoff::new();
    while !stop.load(Ordering::SeqCst) {
        if !session.resumable() {
            let now = unix_now();
            session
                .identifies
                .retain(|at| now.saturating_sub(*at) < DAY);
            if session.identifies.len() >= settings.identify_budget as usize {
                status.set_fatal(
                    FatalKind::Budget,
                    format!(
                        "{} IDENTIFYs in the last 24 hours reached identify_budget {}; the REST \
                         poll continues without the gateway",
                        session.identifies.len(),
                        settings.identify_budget
                    ),
                );
                session.save(&path);
                return;
            }
        }
        let ended = connection(settings, ring, stop, status, &mut session, &path);
        // Read before it is cleared: this thread alone sets it, at READY or RESUMED, so it
        // says exactly whether the connection that just ended ever connected.
        let connected = status.connected();
        status.connected.store(false, Ordering::SeqCst);
        match ended {
            Ended::Stopped => {
                session.save(&path);
                return;
            }
            Ended::Fatal(kind, why) => {
                session.forget();
                session.save(&path);
                status.set_fatal(kind, why);
                return;
            }
            Ended::Reconnect { resume } => {
                if !resume {
                    session.forget();
                }
                session.save(&path);
                let delay = backoff.wait_after(connected);
                eprintln!(
                    "agentctl-discord-plugin: gateway reconnecting in {delay:?} \
                     ({})",
                    if connected {
                        "the session had connected"
                    } else {
                        "the session never connected"
                    }
                );
                pause(stop, delay);
            }
            Ended::Transient(why) => {
                session.save(&path);
                let delay = backoff.wait_after(connected);
                eprintln!(
                    "agentctl-discord-plugin: gateway connection lost ({why}); reconnecting in {delay:?}"
                );
                pause(stop, delay);
            }
        }
    }
    session.save(&path);
}

fn pause(stop: &AtomicBool, total: Duration) {
    let until = Instant::now() + total;
    while !stop.load(Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(READ_TICK.min(until.saturating_duration_since(Instant::now())));
    }
}

/// A plain or TLS byte stream under the WebSocket.
enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            Self::Tls(stream) => stream.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    // ring, deliberately: rustls 0.23.48 deprecates it for lacking post-quantum key exchange,
    // but its replacement (aws-lc-rs) needs cmake and a large C build on every host and CI
    // image. Discord's gateway negotiates classical TLS 1.3 with it.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn connect(url: &str) -> Result<WebSocket<Stream>, String> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("wss://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("ws://") {
        (false, rest)
    } else {
        return Err("gateway URL must be ws:// or wss://".to_owned());
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(']') || authority.starts_with('[') => (
            host.trim_start_matches('[').trim_end_matches(']'),
            port.parse::<u16>()
                .map_err(|_| "gateway URL has an invalid port".to_owned())?,
        ),
        _ => (authority, if tls { 443 } else { 80 }),
    };
    let address = (host, port)
        .to_socket_addrs()
        .map_err(|error| format!("gateway host {host} cannot be resolved: {error}"))?
        .next()
        .ok_or_else(|| format!("gateway host {host} has no address"))?;
    let tcp = TcpStream::connect_timeout(&address, Duration::from_secs(15))
        .map_err(|error| format!("gateway connect failed: {error}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(15)))
        .and_then(|()| tcp.set_write_timeout(Some(Duration::from_secs(15))))
        .map_err(|error| format!("gateway socket setup failed: {error}"))?;
    let stream = if tls {
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| format!("gateway host {host} is not a valid TLS name"))?;
        let connection = rustls::ClientConnection::new(tls_config(), name)
            .map_err(|error| format!("gateway TLS setup failed: {error}"))?;
        Stream::Tls(Box::new(rustls::StreamOwned::new(connection, tcp)))
    } else {
        Stream::Plain(tcp)
    };
    let (socket, _response) = tungstenite::client(url, stream)
        .map_err(|error| format!("gateway WebSocket handshake failed: {error}"))?;
    // From here the loop reads in short ticks so it can heartbeat and notice a stop.
    let tcp = match socket.get_ref() {
        Stream::Plain(tcp) => tcp,
        Stream::Tls(stream) => stream.get_ref(),
    };
    tcp.set_read_timeout(Some(READ_TICK))
        .map_err(|error| format!("gateway socket setup failed: {error}"))?;
    Ok(socket)
}

fn with_query(url: &str) -> String {
    if url.contains('?') {
        url.to_owned()
    } else {
        format!("{}/?v=10&encoding=json", url.trim_end_matches('/'))
    }
}

fn send(socket: &mut WebSocket<Stream>, payload: &Value) -> Result<(), String> {
    socket
        .send(Message::text(payload.to_string()))
        .map_err(|error| format!("gateway send failed: {error}"))
}

fn timed_out(error: &tungstenite::Error) -> bool {
    matches!(error, tungstenite::Error::Io(io) if matches!(io.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
}

/// The close codes after which the bot must not reconnect.
fn close_verdict(code: u16, reason: &str) -> Ended {
    let configuration = |what: &str| {
        Ended::Fatal(
            FatalKind::Configuration,
            format!("Discord closed the gateway with {code} ({what}): {reason}"),
        )
    };
    match code {
        4004 => configuration("authentication failed: the token is wrong or was reset"),
        4010 | 4011 => configuration("sharding is required or the shard is invalid"),
        4012 => configuration("invalid API version"),
        4013 => configuration("invalid intents"),
        4014 => configuration(
            "disallowed intents: enable the Message Content privileged intent for this bot in \
             the Discord Developer Portal",
        ),
        // The session is gone: identify again.
        1000 | 1001 | 4007 | 4009 => Ended::Reconnect { resume: false },
        _ => Ended::Reconnect { resume: true },
    }
}

fn snowflake_at(value: &Value, pointer: &str) -> Option<Snowflake> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(Snowflake::parse)
}

/// Learn one thread channel object. Returns true when it is a live thread of a
/// subscribed parent. An archived thread is removed and returns false.
fn learn_thread(settings: &GatewaySettings, thread: &Value) -> bool {
    let Some(id) = snowflake_at(thread, "/id") else {
        return false;
    };
    let archived = thread
        .pointer("/thread_metadata/archived")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if archived {
        lock_threads(&settings.threads).remove(&id);
        return false;
    }
    if snowflake_at(thread, "/parent_id").is_some_and(|parent| settings.channels.contains(&parent))
    {
        lock_threads(&settings.threads).insert(id);
        return true;
    }
    false
}

#[allow(clippy::too_many_lines)]
fn connection(
    settings: &GatewaySettings,
    ring: &Ring,
    stop: &AtomicBool,
    status: &GatewayStatus,
    session: &mut Session,
    path: &Path,
) -> Ended {
    let resuming = session.resumable();
    let url = match (&session.resume_url, resuming) {
        // The persisted resume URL gets the same scheme guard as the configured one.
        (Some(resume), true) if check_url(resume).is_ok() => with_query(resume),
        _ => settings.url.clone(),
    };
    let mut socket = match connect(&url) {
        Ok(socket) => socket,
        Err(why) => return Ended::Transient(why),
    };
    // HELLO.
    let hello_by = Instant::now() + HELLO_DEADLINE;
    let interval = loop {
        if stop.load(Ordering::SeqCst) {
            return Ended::Stopped;
        }
        if Instant::now() >= hello_by {
            return Ended::Transient("no HELLO within 30 s".to_owned());
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                // Op 7 may arrive before or instead of HELLO (official Gateway docs);
                // op 9 names whether the session may be resumed.
                match frame.get("op").and_then(Value::as_u64) {
                    Some(7) => return Ended::Reconnect { resume: resuming },
                    Some(9) => {
                        let resumable = frame.get("d").and_then(Value::as_bool).unwrap_or(false);
                        return Ended::Reconnect { resume: resumable };
                    }
                    _ => {}
                }
                if frame.get("op").and_then(Value::as_u64) == Some(10) {
                    let millis = frame
                        .pointer("/d/heartbeat_interval")
                        .and_then(Value::as_u64)
                        .unwrap_or(41_250)
                        .max(100);
                    break Duration::from_millis(millis);
                }
            }
            Ok(Message::Close(frame)) => {
                let (code, reason) = frame.map_or((1005, String::new()), |f| {
                    (u16::from(f.code), f.reason.to_string())
                });
                return close_verdict(code, &reason);
            }
            Ok(_) => {}
            Err(error) if timed_out(&error) => {}
            Err(error) => return Ended::Transient(format!("before HELLO: {error}")),
        }
    };
    let opening = if resuming {
        GatewayStatus::bump(&status.resumes);
        json!({"op": 6, "d": {
            "token": settings.token.secret(),
            "session_id": session.id,
            "seq": session.seq,
        }})
    } else {
        GatewayStatus::bump(&status.identifies);
        session.identifies.push(unix_now());
        // Recorded before it is sent: a crash right after still counts against the budget.
        session.save(path);
        json!({"op": 2, "d": {
            "token": settings.token.secret(),
            "intents": INTENTS,
            "properties": {"os": "linux", "browser": "agent-utils", "device": "agent-utils"},
        }})
    };
    if let Err(why) = send(&mut socket, &opening) {
        return Ended::Transient(why);
    }
    // The first heartbeat goes out after half an interval (Discord asks for a random fraction;
    // a fixed half needs no random source and is within the rule).
    let mut next_heartbeat = Instant::now() + interval / 2;
    let mut acknowledged = true;
    let mut last_persist = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            // A close code other than 1000/1001 keeps the session resumable for the next start.
            let _ = socket.close(Some(CloseFrame {
                code: CloseCode::Library(4000),
                reason: "agentctl-discord-plugin stopping; will resume".into(),
            }));
            let _ = socket.flush();
            return Ended::Stopped;
        }
        let now = Instant::now();
        if now >= next_heartbeat {
            if !acknowledged {
                return Ended::Reconnect { resume: true };
            }
            if let Err(why) = send(&mut socket, &json!({"op": 1, "d": session.seq})) {
                return Ended::Transient(why);
            }
            acknowledged = false;
            next_heartbeat = now + interval;
        }
        if now.duration_since(last_persist) >= PERSIST_EVERY {
            session.save(path);
            last_persist = now;
        }
        let frame = match socket.read() {
            Ok(Message::Text(text)) => {
                serde_json::from_str::<Value>(text.as_str()).unwrap_or(Value::Null)
            }
            Ok(Message::Close(frame)) => {
                let (code, reason) = frame.map_or((1005, String::new()), |f| {
                    (u16::from(f.code), f.reason.to_string())
                });
                return close_verdict(code, &reason);
            }
            Ok(_) => continue,
            Err(error) if timed_out(&error) => continue,
            Err(error) => return Ended::Transient(error.to_string()),
        };
        if let Some(seq) = frame.get("s").and_then(Value::as_u64) {
            session.seq = Some(seq);
        }
        match frame.get("op").and_then(Value::as_u64) {
            Some(0) => {
                let kind = frame.get("t").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "READY" => {
                        session.id = frame
                            .pointer("/d/session_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        session.resume_url = frame
                            .pointer("/d/resume_gateway_url")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        session.save(path);
                        status.connected.store(true, Ordering::SeqCst);
                        // Catch up on anything posted while disconnected.
                        ring();
                    }
                    "RESUMED" => {
                        status.connected.store(true, Ordering::SeqCst);
                        ring();
                    }
                    "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                        // An edit rings too, but REST after the cursor cannot return an
                        // already-cursored edit: the bridge has no edit event, so this
                        // only catches a post first seen in its edited form.
                        let channel = snowflake_at(&frame, "/d/channel_id");
                        if channel.is_some_and(|channel| {
                            settings.channels.contains(&channel)
                                || lock_threads(&settings.threads).contains(&channel)
                        }) {
                            ring();
                        }
                    }
                    "THREAD_CREATE" | "THREAD_UPDATE" => {
                        // Ring as well as learn: the opening post may already be in
                        // REST, and an unarchived thread may hold unseen posts.
                        if frame.get("d").is_some_and(|d| learn_thread(settings, d)) {
                            ring();
                        }
                    }
                    "THREAD_DELETE" => {
                        if let Some(id) = snowflake_at(&frame, "/d/id") {
                            lock_threads(&settings.threads).remove(&id);
                        }
                    }
                    "GUILD_CREATE" | "THREAD_LIST_SYNC" => {
                        if let Some(threads) = frame.pointer("/d/threads").and_then(Value::as_array)
                        {
                            for thread in threads {
                                learn_thread(settings, thread);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(1) => {
                if let Err(why) = send(&mut socket, &json!({"op": 1, "d": session.seq})) {
                    return Ended::Transient(why);
                }
            }
            Some(7) => return Ended::Reconnect { resume: true },
            Some(9) => {
                let resumable = frame.get("d").and_then(Value::as_bool).unwrap_or(false);
                return Ended::Reconnect { resume: resumable };
            }
            Some(11) => acknowledged = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reconnect_delay_grows_until_a_session_connects() {
        let mut backoff = ReconnectBackoff::new();
        // However each connection ended, one that never connected doubles the next wait.
        let waits: Vec<Duration> = (0..9).map(|_| backoff.wait_after(false)).collect();
        assert_eq!(
            waits,
            [
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(16),
                Duration::from_secs(32),
                Duration::from_secs(60),
                Duration::from_secs(60),
            ],
            "the wait grows to its bound and stays there"
        );
        // READY or RESUMED is the only thing that starts it over, so that session's own
        // reconnect is prompt again, and a refusal after it grows from there.
        assert_eq!(backoff.wait_after(true), Duration::from_millis(500));
        assert_eq!(backoff.wait_after(false), Duration::from_secs(1));
        assert_eq!(backoff.wait_after(true), Duration::from_millis(500));
    }
}
