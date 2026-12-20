//! The headless wrapper's control socket, `<registry>/<agent>/control.sock`.
//!
//! A Unix stream socket, mode 0600 in the owner-only agent directory, with no network listener.
//! Each connection carries one JSON request line and gets one JSON response line. Requests:
//! `{"op": "wake"}` (look at the queue now), `{"op": "status"}`, `{"op": "interrupt"}` (stop the
//! running turn), `{"op": "stop"}` (finish cleanly and exit), `{"op": "approvals"}` (the pending
//! permission prompts) and `{"op": "approval", ...}` (answer one: see [`super::approval`]). Every
//! response has `ok`; a refused request has `ok: false` and `error`. Each request carries the
//! peer's proved process generation (`SO_PEERCRED` and its start ticks), which the wrapper
//! proves again before it accepts an answer or console input.
//!
//! A timeout is a verdict, never a stale request (#3045
//! headless-control-stale-requests). A request the run loop has not taken up when its wait
//! ends is cancelled and answered `class: "not_run"`, `retryable: true`; the loop claims a
//! request at entry ([`Request::claim`]) or drops it unrun. A claimed request that does not
//! answer in time — an interrupt waiting on a silent harness is the standing case — is
//! `class: "outcome_unknown"`, `retryable: false`, because it may have applied. The frame
//! carries the caller's wait (`wait_ms`, additive: an older wrapper ignores it), so the
//! server's wait ends inside a short caller's instead of outliving it; a `stop` still bypasses
//! the loop and the queued-request cap alike. One deadline reader serves both ends: a complete
//! line within its cap, with too-large, non-UTF-8, duplicate-key and trailing bytes refused
//! by name, never truncated into a different request or answer.
//!
//! A `stop` is also recorded as `stop-requested.json` in the agent directory (#2695), so a
//! stop accepted now, or attempted while no wrapper listens between generations, is honored
//! by the next wrapper start instead of being lost; an explicit start clears the marker.
//! The marker's state is proved: only absence reads absent, damage errors by name, and a
//! clear that did not clear is an error its caller propagates.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// File name of the socket inside the agent directory.
pub const SOCKET: &str = "control.sock";
/// Longest request line accepted, without its newline. The worst legal
/// relaunch is a launch spec's 256 KiB of arguments, six bytes each on the
/// wire where a control character escapes to `\u00XX`, plus ordinary
/// renderer additions beside it; the worst legal console line is 48 KiB of such
/// text. Two mebibytes hold both with room, and the client refuses a larger
/// request before it connects, so a vector past every writer's bound is a
/// named refusal rather than a truncated frame.
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
/// Longest response line sent or accepted, without its newline. Approval
/// rows are bounded field by field and the wrapper lists only the rows that
/// fit, naming the rest omitted; any other answer past this — a harness's
/// raw interrupt response is the unbounded one — becomes a definite
/// `response_too_large`, never a truncatable answer.
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Non-stop requests waiting for, or inside, the run loop at once. A further
/// one is refused `busy` unrun; a stoppable `stop` is answered by its
/// connection thread and never stands behind this cap.
const MAX_QUEUED_REQUESTS: usize = 32;
/// How long the server waits for the wrapper's answer at most, inside the
/// caller's own wait when the frame names a shorter one.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
/// The slice of a caller's wait left for the answer to travel back.
const ANSWER_MARGIN: Duration = Duration::from_millis(250);
/// One deadline for a request line to arrive, and for an answer to leave:
/// a trickle of bytes extends neither.
const IO_WAIT: Duration = Duration::from_secs(5);

const PENDING: u8 = 0;
const CLAIMED: u8 = 1;
const CANCELLED: u8 = 2;

/// One queued request's place under [`MAX_QUEUED_REQUESTS`], given back
/// when the request drops, run, cancelled or refused alike.
#[derive(Debug)]
struct QueuedGuard(Arc<AtomicUsize>);

impl QueuedGuard {
    fn take(queued: &Arc<AtomicUsize>) -> Option<Self> {
        // A compare-exchange loop rather than `try_update`, which
        // arrived in Rust 1.95 and would break the declared 1.85
        // floor; `fetch_update` is deprecated since 1.99.
        let mut count = queued.load(Ordering::SeqCst);
        loop {
            if count >= MAX_QUEUED_REQUESTS {
                return None;
            }
            match queued.compare_exchange_weak(count, count + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(Self(Arc::clone(queued))),
                Err(actual) => count = actual,
            }
        }
    }
}

impl Drop for QueuedGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One request handed to the wrapper's main loop, with the channel for its answer.
#[derive(Debug)]
pub struct Request {
    /// The parsed request object, its transport `wait_ms` already removed.
    pub body: Value,
    /// Where the main loop sends the response.
    pub reply: SyncSender<Value>,
    /// The proved generation of the connecting peer, when the kernel named
    /// one and it was still that live process at connect.
    pub peer: Option<super::approval::Peer>,
    /// When this server stops waiting for the loop's answer and tells
    /// a claimed request's caller the outcome is unknown (#3045). The
    /// loop needs it for a request it handed to the harness: past
    /// this instant nobody will hear the harness's answer either.
    pub answer_deadline: Instant,
    state: Arc<AtomicU8>,
    _queued: QueuedGuard,
}

impl Request {
    /// Take this request up: `true` once, at the run loop's entry. `false`
    /// when its wait already ended and its caller was told it was not run,
    /// so the loop drops it without an effect or an answer (#3045).
    pub fn claim(&self) -> bool {
        self.state
            .compare_exchange(PENDING, CLAIMED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// Whether an `ok: false` answer may still have applied: the wrapper took
/// the request up and did not answer, or answered past the response cap.
/// A caller must not word either as a refusal or retry it blindly.
#[must_use]
pub fn may_have_applied(answer: &Value) -> bool {
    matches!(
        answer["class"].as_str(),
        Some("outcome_unknown" | "response_too_large")
    )
}

/// The socket path of the agent whose directory is `agent_directory`.
#[must_use]
pub fn socket_path(agent_directory: &Path) -> PathBuf {
    agent_directory.join(SOCKET)
}

/// File name of the recorded-stop marker inside the agent directory (#2695).
pub const STOP_MARKER: &str = "stop-requested.json";

/// The recorded-stop marker path of the agent whose directory is `agent_directory`.
#[must_use]
pub fn stop_marker_path(agent_directory: &Path) -> PathBuf {
    agent_directory.join(STOP_MARKER)
}

/// Whether a recorded stop for the agent is in effect. Only absence reads
/// absent: a sealed directory errors instead of reading no stop, and a
/// directory, a link or a pipe standing at the marker's path is damage
/// named as such, never a stop a clear could silently fail to consume.
/// A regular file is the stop whatever its bytes say, so a torn record
/// still fails closed for a launch.
///
/// # Errors
/// When the marker cannot be inspected, or is not a regular file.
pub fn stop_marker_present(agent_directory: &Path) -> io::Result<bool> {
    let path = stop_marker_path(agent_directory);
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the recorded stop {} is not a regular file; remove it by hand if no stop is wanted",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("inspect the recorded stop {}: {error}", path.display()),
        )),
    }
}

fn sync_directory(directory: &Path) -> io::Result<()> {
    std::fs::File::open(directory)?.sync_all()
}

/// Per-process-unique stop-marker temp names: connection threads and the
/// run loop can record a stop concurrently, and a shared temp makes the
/// second rename lose with ENOENT.
static MARKER_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Record a stop for the agent: the next wrapper start honors it (and consumes it)
/// instead of launching the harness, and an explicit start clears it without the extra
/// exit. Written when a wrapper accepts a stop and by a stop client that found no
/// wrapper listening (between generations); a wrapper that completes the stop clears
/// it again, so it outlives only a stop no wrapper carried out. The write is a
/// private temp file made exclusively — a name planted beforehand, a hard
/// link to another file included, is stepped over, never truncated or
/// inherited — renamed into place, mode 0600, file and directory synced.
///
/// # Errors
/// When no private temp can be made, or the write, rename or sync fails.
pub fn write_stop_marker(agent_directory: &Path, cause: &str) -> io::Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let document = json!({"cause": cause, "at": at, "pid": std::process::id()});
    let mut bytes = serde_json::to_vec(&document)?;
    bytes.push(b'\n');
    for _ in 0..128 {
        let temp = agent_directory.join(format!(
            ".{STOP_MARKER}.tmp-{}-{}",
            std::process::id(),
            MARKER_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        std::fs::rename(&temp, stop_marker_path(agent_directory)).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })?;
        return sync_directory(agent_directory);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "every private temp name for the recorded stop in {} was already taken",
            agent_directory.display()
        ),
    ))
}

/// Clear a recorded stop (an explicit start supersedes it, a wrapper that
/// honored or completed it consumes it). Absence, and a marker another
/// clear took first, are cleared; damage and a removal that did not happen
/// error, so no caller says a stop was consumed or superseded while it
/// stands. The directory is synced after a removal.
///
/// # Errors
/// When the marker is damaged or cannot be inspected, removed or synced.
pub fn clear_stop_marker(agent_directory: &Path) -> io::Result<()> {
    if !stop_marker_present(agent_directory)? {
        return Ok(());
    }
    match std::fs::remove_file(stop_marker_path(agent_directory)) {
        Ok(()) => sync_directory(agent_directory),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!(
                "clear the recorded stop {}: {error}",
                stop_marker_path(agent_directory).display()
            ),
        )),
    }
}

/// Why one control line is not a frame.
#[derive(Debug)]
enum FrameError {
    TooLarge,
    Trailing,
    Incomplete,
    Deadline,
    Io(io::Error),
}

impl FrameError {
    fn describe(&self, what: &str, cap: usize) -> String {
        match self {
            Self::TooLarge => format!("the {what} was larger than {cap} bytes"),
            Self::Trailing => format!("bytes followed the {what} line"),
            Self::Incomplete => format!("the {what} ended before a complete line"),
            Self::Deadline => format!("the {what} did not arrive before the deadline"),
            Self::Io(error) => error.to_string(),
        }
    }
}

/// One complete line from `stream`, without its newline, by `deadline`:
/// the socket timeout is the time left at every read, so a trickle extends
/// nothing, and a byte past `cap` or past the newline in hand is refused
/// rather than truncated away. Bytes a peer sends only after the line was
/// read whole are not seen; the connection carries one request and closes
/// with its answer either way.
fn read_frame(stream: &UnixStream, cap: usize, deadline: Instant) -> Result<Vec<u8>, FrameError> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            if end > cap {
                return Err(FrameError::TooLarge);
            }
            if bytes.len() > end + 1 {
                return Err(FrameError::Trailing);
            }
            bytes.truncate(end);
            return Ok(bytes);
        }
        if bytes.len() > cap {
            return Err(FrameError::TooLarge);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(FrameError::Deadline);
        }
        stream
            .set_read_timeout(Some(left))
            .map_err(FrameError::Io)?;
        let mut reader = stream;
        match reader.read(&mut chunk) {
            Ok(0) => return Err(FrameError::Incomplete),
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(FrameError::Deadline);
            }
            Err(error) => return Err(FrameError::Io(error)),
        }
    }
}

/// Every byte of `bytes` to `stream` by `deadline`, the socket timeout the
/// time left at every write, as [`read_frame`] reads.
fn write_by(stream: &UnixStream, bytes: &[u8], deadline: Instant) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the line did not leave before the deadline",
            ));
        }
        stream.set_write_timeout(Some(left))?;
        let mut writer = stream;
        match writer.write(&bytes[written..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the line did not leave before the deadline",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// One frame's JSON, strictly: UTF-8, no duplicate key at any depth — a
/// second `op` is damage, not last-wins — and nothing after the document
/// inside the line.
fn decode_frame(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_owned())?;
    chat_subscription_plugin::decode_strict_json(text.as_bytes())
        .map_err(|error| error.detail().to_owned())
}

/// How long the server waits for an answer whose caller waits `caller` in
/// all: [`ANSWER_WAIT`] at most, and inside the caller's wait by
/// [`ANSWER_MARGIN`], half of it where the margin would leave less, so a
/// short status or wake probe is answered its verdict instead of timing
/// out with a request still queued behind it. No named wait — an older
/// client — keeps the standing fifteen seconds.
fn answer_wait(caller: Option<Duration>) -> Duration {
    caller.map_or(ANSWER_WAIT, |caller| {
        ANSWER_WAIT.min(caller.saturating_sub(ANSWER_MARGIN).max(caller / 2))
    })
}

/// The loop's answer, or the verdict its absence proves: a request still
/// pending when the wait ends, or when the loop stops holding it, is
/// cancelled unrun and retryable; a claimed one may have applied and is
/// never worded retryable. An answer that landed as the wait ended wins.
fn wait_for_answer(answer: &Receiver<Value>, state: &AtomicU8, wait: Duration) -> Value {
    let ended = match answer.recv_timeout(wait) {
        Ok(answer) => return answer,
        Err(RecvTimeoutError::Timeout) => true,
        Err(RecvTimeoutError::Disconnected) => false,
    };
    if state
        .compare_exchange(PENDING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        return json!({"ok": false, "class": "not_run", "retryable": true, "error": if ended {
            "the wrapper did not take up the request in time; it was not run"
        } else {
            "the wrapper stopped before taking up the request; it was not run"
        }});
    }
    if let Ok(answer) = answer.try_recv() {
        return answer;
    }
    json!({"ok": false, "class": "outcome_unknown", "retryable": false, "error": if ended {
        "the wrapper took up the request but did not answer in time; it may have applied — check status before retrying"
    } else {
        "the wrapper took up the request but stopped before answering; it may have applied — check status before retrying"
    }})
}

/// Bind the socket (replacing a stale one; the caller holds the headless lock) and serve it on a
/// background thread, handing each request to `sink`. Returns the bound path.
///
/// # Errors
/// When the path is too long for a Unix socket, or the bind, its mode or the
/// serving thread fails.
pub fn serve<T: Send + 'static>(
    path: &Path,
    sink: Sender<T>,
    wrap: fn(Request) -> T,
) -> io::Result<PathBuf> {
    serve_inner(path, sink, wrap, None)
}

/// Like [`serve`], but a `stop` request is answered by the connection thread itself:
/// it records the stop marker, sets `stop_requested` for the run loop to observe, and
/// answers at once. Exit handling can keep the run loop busy past [`ANSWER_WAIT`]
/// (#2695), so a stop must never wait in its channel or behind its cap.
///
/// # Errors
/// As [`serve`].
pub fn serve_stoppable<T: Send + 'static>(
    path: &Path,
    sink: Sender<T>,
    wrap: fn(Request) -> T,
    stop_requested: Arc<AtomicBool>,
) -> io::Result<PathBuf> {
    serve_inner(path, sink, wrap, Some(stop_requested))
}

fn serve_inner<T: Send + 'static>(
    path: &Path,
    sink: Sender<T>,
    wrap: fn(Request) -> T,
    stop_requested: Option<Arc<AtomicBool>>,
) -> io::Result<PathBuf> {
    if path.as_os_str().len() >= 108 {
        return Err(io::Error::other(format!(
            "control socket path is too long for a Unix socket ({} bytes): {}",
            path.as_os_str().len(),
            path.display()
        )));
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let marker_directory = path.parent().map(Path::to_path_buf);
    let queued = Arc::new(AtomicUsize::new(0));
    thread::Builder::new()
        .name("headless-control".to_owned())
        .spawn(move || loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(_) => {
                    // A standing refusal (no descriptors left) must not
                    // spin this thread against the loop it serves.
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            let sink = sink.clone();
            let stop_requested = stop_requested.clone();
            let marker_directory = marker_directory.clone();
            let queued = Arc::clone(&queued);
            let _ = thread::Builder::new()
                .name("headless-control-conn".to_owned())
                .spawn(move || {
                    let _ = handle(
                        &stream,
                        &sink,
                        wrap,
                        stop_requested.as_ref(),
                        marker_directory.as_deref(),
                        &queued,
                    );
                });
        })?;
    Ok(path.to_path_buf())
}

fn invalid(error: String) -> Value {
    json!({"ok": false, "class": "invalid", "retryable": false, "error": error})
}

/// The definite answer to a request that never became a frame. Nothing ran
/// in any of these; only a line that did not arrive in time is retryable.
fn frame_refusal(error: &FrameError) -> Value {
    let detail = error.describe("request", MAX_REQUEST_BYTES);
    match error {
        FrameError::TooLarge => json!({"ok": false, "class": "too_large", "retryable": false,
            "error": format!("{detail}; it was not run")}),
        FrameError::Deadline => json!({"ok": false, "class": "not_run", "retryable": true,
            "error": format!("{detail}; it was not run")}),
        _ => invalid(format!("{detail}; it was not run")),
    }
}

fn handle<T>(
    stream: &UnixStream,
    sink: &Sender<T>,
    wrap: fn(Request) -> T,
    stop_requested: Option<&Arc<AtomicBool>>,
    marker_directory: Option<&Path>,
    queued: &Arc<AtomicUsize>,
) -> io::Result<()> {
    // Proved at connect, while the kernel's peer is this connection's own:
    // a process that exits before the loop drains must not pass the
    // approval or console proof by having no ancestry left to judge.
    let peer = super::approval::peer_of(stream);
    let response = match read_frame(stream, MAX_REQUEST_BYTES, Instant::now() + IO_WAIT) {
        Err(error) => frame_refusal(&error),
        Ok(bytes) => match decode_frame(&bytes) {
            Err(detail) => invalid(format!(
                "a request is one JSON object with an \"op\" string ({detail})"
            )),
            Ok(mut body) => {
                let caller = match body.as_object_mut() {
                    Some(object) => match object.remove("wait_ms") {
                        None => Some(None),
                        Some(wait) => wait
                            .as_u64()
                            .filter(|millis| *millis > 0)
                            .map(|millis| Some(Duration::from_millis(millis))),
                    },
                    None => Some(None),
                };
                match (body.get("op").and_then(Value::as_str), caller) {
                    (_, None) => invalid(
                        "wait_ms is the caller's wait in whole milliseconds, at least 1".to_owned(),
                    ),
                    (Some("stop"), Some(_)) if stop_requested.is_some() => {
                        // Answered here, never queued behind the run loop (#2695): record the
                        // stop durably first (the loop records it again when it observes the
                        // flag), then flag it. `recorded` tells the caller whether the durable
                        // record landed; the flag alone still stops this wrapper.
                        let recorded = marker_directory.is_some_and(|directory| {
                            write_stop_marker(directory, "stop-request").is_ok()
                        });
                        if let Some(flag) = stop_requested {
                            flag.store(true, Ordering::SeqCst);
                        }
                        json!({"ok": true, "stopping": true, "recorded": recorded})
                    }
                    (Some(_), Some(caller)) => match QueuedGuard::take(queued) {
                        None => json!({"ok": false, "class": "busy", "retryable": true,
                            "error": format!("{MAX_QUEUED_REQUESTS} control requests are already waiting for the wrapper; this one was not run")}),
                        Some(guard) => {
                            let (reply, answer) = mpsc::sync_channel(1);
                            let state = Arc::new(AtomicU8::new(PENDING));
                            let wait = answer_wait(caller);
                            let request = Request {
                                body,
                                reply,
                                peer,
                                answer_deadline: Instant::now() + wait,
                                state: Arc::clone(&state),
                                _queued: guard,
                            };
                            if sink.send(wrap(request)).is_err() {
                                json!({"ok": false, "class": "not_run", "retryable": true,
                                    "error": "the wrapper is shutting down; the request was not run"})
                            } else {
                                wait_for_answer(&answer, &state, wait)
                            }
                        }
                    },
                    _ => invalid("a request is one JSON object with an \"op\" string".to_owned()),
                }
            }
        },
    };
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bytes = serde_json::to_vec(&json!({"ok": false, "class": "response_too_large",
            "retryable": false,
            "error": format!("the wrapper answered, but its answer was {} bytes, over the {MAX_RESPONSE_BYTES} byte control limit; the request may have applied — check status before retrying", bytes.len())}))?;
    }
    bytes.push(b'\n');
    write_by(stream, &bytes, Instant::now() + IO_WAIT)
}

/// Why a control request got no answer.
#[derive(Debug)]
pub enum ClientError {
    /// No wrapper listens: the socket is absent or refuses connections.
    NotRunning(String),
    /// The request never reached a wrapper as a complete line — too large
    /// at preflight, a refused connection of another kind, or a write that
    /// did not finish — so it was certainly not run.
    NotSent(String),
    /// A complete request was sent and no proper answer came by the
    /// deadline, so it may have applied.
    Unreachable(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning(detail) => {
                write!(formatter, "the headless wrapper is not running ({detail})")
            }
            Self::NotSent(detail) => {
                write!(formatter, "the control request was not sent ({detail})")
            }
            Self::Unreachable(detail) => write!(
                formatter,
                "the headless wrapper did not answer properly after the request was sent ({detail}); it may have applied"
            ),
        }
    }
}

/// Send one request to the wrapper at `path` and return its response.
/// `timeout` is one deadline for the write and the answer together, named
/// in the frame so the server's own wait ends inside it; a request past
/// [`MAX_REQUEST_BYTES`] is refused before connecting, and an answer is
/// one complete line within [`MAX_RESPONSE_BYTES`] or an error by name.
///
/// # Errors
/// [`ClientError::NotRunning`] when nothing listens,
/// [`ClientError::NotSent`] when no complete line reached a wrapper, and
/// [`ClientError::Unreachable`] when one did and no proper answer came.
pub fn request(path: &Path, body: &Value, timeout: Duration) -> Result<Value, ClientError> {
    if timeout.is_zero() {
        return Err(ClientError::NotSent("the wait is zero".to_owned()));
    }
    let deadline = Instant::now() + timeout;
    let mut frame = body.clone();
    if let Some(object) = frame.as_object_mut() {
        object.insert(
            "wait_ms".to_owned(),
            json!(u64::try_from(timeout.as_millis())
                .unwrap_or(u64::MAX)
                .max(1)),
        );
    }
    let mut bytes =
        serde_json::to_vec(&frame).map_err(|error| ClientError::NotSent(error.to_string()))?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ClientError::NotSent(format!(
            "the request is {} bytes, over the {MAX_REQUEST_BYTES} byte control limit",
            bytes.len()
        )));
    }
    bytes.push(b'\n');
    let stream = UnixStream::connect(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            ClientError::NotRunning(error.to_string())
        }
        _ => ClientError::NotSent(error.to_string()),
    })?;
    // The newline is the last byte, so a write that did not finish sent no
    // complete line and nothing can have run.
    write_by(&stream, &bytes, deadline).map_err(|error| ClientError::NotSent(error.to_string()))?;
    let answer = read_frame(&stream, MAX_RESPONSE_BYTES, deadline)
        .map_err(|error| ClientError::Unreachable(error.describe("answer", MAX_RESPONSE_BYTES)))?;
    decode_frame(&answer)
        .map_err(|detail| ClientError::Unreachable(format!("unreadable answer: {detail}")))
}

/// A receiver of requests for tests and simple callers.
pub fn channel() -> (Sender<Request>, Receiver<Request>) {
    mpsc::channel()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    fn scratch(label: &str) -> PathBuf {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "agentctl-control-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One raw connection: `bytes` as written, and the answer line.
    fn raw(path: &Path, bytes: &[u8]) -> Value {
        let stream = UnixStream::connect(path).unwrap();
        let _ = (&stream).write_all(bytes);
        let answer = read_frame(
            &stream,
            MAX_RESPONSE_BYTES,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("a definite answer");
        decode_frame(&answer).unwrap()
    }

    #[test]
    fn requests_round_trip_and_absent_socket_is_not_running() {
        let dir = scratch("round-trip");
        let path = socket_path(&dir);
        assert!(matches!(
            request(&path, &json!({"op": "status"}), Duration::from_secs(1)),
            Err(ClientError::NotRunning(_))
        ));
        let (sender, receiver) = channel();
        serve(&path, sender, |request| request).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let server = thread::spawn(move || {
            let request = receiver.recv().unwrap();
            assert!(request.claim());
            assert_eq!(request.body, json!({"op": "status"}), "wait_ms removed");
            let peer = request.peer.expect("the proved peer");
            assert_eq!(peer.pid, std::process::id());
            assert!(peer.starttime_ticks > 0);
            // SAFETY: getuid cannot fail.
            assert_eq!(peer.uid, unsafe { libc::getuid() });
            request
                .reply
                .send(json!({"ok": true, "status": "idle"}))
                .unwrap();
        });
        let answer = request(&path, &json!({"op": "status"}), Duration::from_secs(5)).unwrap();
        assert_eq!(answer, json!({"ok": true, "status": "idle"}));
        server.join().unwrap();
        let answer = {
            let mut stream = UnixStream::connect(&path).unwrap();
            stream.write_all(b"not json\n").unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        assert_eq!(answer["ok"], false);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stop_is_answered_without_the_run_loop_and_records_a_marker() {
        // #2695: exit handling can keep the run loop busy past the answer wait, so a stop
        // must not wait for it. Nothing here ever drains the request channel.
        let dir = scratch("stop");
        let path = socket_path(&dir);
        let (sender, receiver) = channel();
        let stop_requested = Arc::new(AtomicBool::new(false));
        serve_stoppable(
            &path,
            sender,
            |request| request,
            Arc::clone(&stop_requested),
        )
        .unwrap();
        let answer = request(&path, &json!({"op": "stop"}), Duration::from_secs(5)).unwrap();
        assert_eq!(
            answer,
            json!({"ok": true, "stopping": true, "recorded": true})
        );
        assert!(stop_requested.load(Ordering::SeqCst), "the loop sees it");
        assert!(receiver.try_recv().is_err(), "never in the channel");
        assert!(stop_marker_present(&dir).unwrap(), "a durable stop");
        let server = thread::spawn(move || {
            let request = receiver.recv().unwrap();
            assert_eq!(request.body["op"], "status");
            request.reply.send(json!({"ok": true})).unwrap();
        });
        let answer = request(&path, &json!({"op": "status"}), Duration::from_secs(5)).unwrap();
        assert_eq!(answer["ok"], true);
        server.join().unwrap();
        clear_stop_marker(&dir).unwrap();
        assert!(!stop_marker_present(&dir).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stop_whose_marker_cannot_be_written_says_so() {
        // The flag still stops this wrapper, but the caller must not be told the stop
        // is durable when the record did not land (#2695).
        let dir = scratch("stop-ro");
        let path = socket_path(&dir);
        let (sender, _receiver) = channel();
        let stop_requested = Arc::new(AtomicBool::new(false));
        serve_stoppable(
            &path,
            sender,
            |request| request,
            Arc::clone(&stop_requested),
        )
        .unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let answer = request(&path, &json!({"op": "stop"}), Duration::from_secs(5)).unwrap();
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["recorded"], false, "{answer}");
        assert!(stop_requested.load(Ordering::SeqCst));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_starved_request_is_cancelled_and_a_claimed_one_is_unknown() {
        // #3045: the caller wait names the server's, so no test sleeps the
        // standing fifteen seconds and a short probe still gets a verdict.
        assert_eq!(answer_wait(None), Duration::from_secs(15));
        assert_eq!(
            answer_wait(Some(Duration::from_secs(20))),
            Duration::from_secs(15)
        );
        assert_eq!(
            answer_wait(Some(Duration::from_secs(2))),
            Duration::from_millis(1750)
        );
        assert_eq!(
            answer_wait(Some(Duration::from_millis(400))),
            Duration::from_millis(200)
        );
        let dir = scratch("starved");
        let path = socket_path(&dir);
        let (sender, receiver) = channel();
        serve(&path, sender, |request| request).unwrap();
        // Nothing drains the loop: a hold and a console line are answered
        // not run, and the loop reaching them later claims neither.
        for body in [
            json!({"op": "hold"}),
            json!({"op": "console.input", "text": "hello", "user": "o", "tty": "/dev/pts/1"}),
        ] {
            let answer = request(&path, &body, Duration::from_secs(1)).unwrap();
            assert_eq!(answer["class"], "not_run", "{answer}");
            assert_eq!(answer["retryable"], true, "{answer}");
            assert!(!may_have_applied(&answer));
            let queued = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(queued.body["op"], body["op"]);
            assert!(!queued.claim(), "a cancelled request never executes");
        }
        // Claimed and deferred, as an interrupt on a silent harness is:
        // unknown, never retryable, and the late reply harms nobody.
        let client = {
            let path = path.clone();
            thread::spawn(move || {
                request(
                    &path,
                    &json!({"op": "interrupt", "text": "next"}),
                    Duration::from_secs(1),
                )
                .unwrap()
            })
        };
        let claimed = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(claimed.claim());
        let answer = client.join().unwrap();
        assert_eq!(answer["class"], "outcome_unknown", "{answer}");
        assert_eq!(answer["retryable"], false, "{answer}");
        assert!(may_have_applied(&answer));
        let _ = claimed.reply.try_send(json!({"ok": true}));
        drop(claimed);
        // A loop that stops holding a request: pending is not run, claimed
        // is unknown, however the channel ended.
        for claim in [false, true] {
            let client = {
                let path = path.clone();
                thread::spawn(move || {
                    request(&path, &json!({"op": "wake"}), Duration::from_secs(10)).unwrap()
                })
            };
            let queued = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            if claim {
                assert!(queued.claim());
            }
            drop(queued);
            let answer = client.join().unwrap();
            assert_eq!(
                answer["class"],
                if claim { "outcome_unknown" } else { "not_run" },
                "{answer}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_worst_legal_frames_travel_whole() {
        let dir = scratch("large");
        let path = socket_path(&dir);
        let (sender, receiver) = channel();
        serve(&path, sender, |request| request).unwrap();
        thread::spawn(move || {
            for request in receiver {
                assert!(request.claim());
                let answer = match request.body["op"].as_str() {
                    Some("console.input") => {
                        json!({"ok": true, "bytes": request.body["text"].as_str().unwrap().len()})
                    }
                    Some("relaunch") => {
                        let arguments = request.body["arguments"].as_array().unwrap();
                        json!({"ok": true, "count": arguments.len(),
                               "bytes": arguments.iter()
                                   .map(|a| a.as_str().unwrap().len()).sum::<usize>()})
                    }
                    Some("approvals") => json!({"ok": true, "approvals": (0..12).map(|n| json!({
                        "id": format!("a{n}"), "tool": "Bash",
                        "summary": "s".repeat(200), "detail": "d".repeat(3000),
                        "complete": false, "reason": "r".repeat(4000),
                        "reason_type": "hook", "blocked_path": null, "tool_use_id": "t",
                        "waiting_s": 1, "remaining_s": 2})).collect::<Vec<_>>()}),
                    Some("huge") => json!({"ok": true, "body": "x".repeat(MAX_RESPONSE_BYTES)}),
                    _ => json!({"ok": true}),
                };
                let _ = request.reply.send(answer);
            }
        });
        // 48 KiB of a control character: six wire bytes each, the console
        // line the old 64 KiB take answered as a shape error.
        let answer = request(
            &path,
            &json!({"op": "console.input", "text": "\u{1}".repeat(48 * 1024),
                    "user": "o", "tty": "/dev/pts/1"}),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(answer["bytes"], 48 * 1024, "{answer}");
        // A launch spec whole: four 64 KiB arguments of the same, 256 KiB
        // in all, as a large-prompt agent's relaunch may carry.
        let answer = request(
            &path,
            &json!({"op": "relaunch",
                    "arguments": vec!["\u{1}".repeat(64 * 1024); 4]}),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(answer["count"], 4, "{answer}");
        assert_eq!(answer["bytes"], 256 * 1024, "{answer}");
        // Twelve approvals at their own caps, past the nine that broke it.
        let answer = request(&path, &json!({"op": "approvals"}), Duration::from_secs(10)).unwrap();
        assert_eq!(answer["approvals"].as_array().unwrap().len(), 12);
        // An answer past the cap is a definite unknown, not a truncation.
        let answer = request(&path, &json!({"op": "huge"}), Duration::from_secs(10)).unwrap();
        assert_eq!(answer["class"], "response_too_large", "{answer}");
        assert_eq!(answer["retryable"], false);
        assert!(may_have_applied(&answer));
        // The client refuses its own oversize before connecting.
        let error = request(
            &dir.join("absent.sock"),
            &json!({"op": "console.input", "text": "x".repeat(MAX_REQUEST_BYTES)}),
            Duration::from_secs(10),
        )
        .unwrap_err();
        assert!(matches!(error, ClientError::NotSent(_)), "{error}");
        assert!(error.to_string().contains("over the"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_frame_that_is_not_one_line_is_refused_by_name() {
        let dir = scratch("frames");
        let path = socket_path(&dir);
        let (sender, receiver) = channel();
        serve(&path, sender, |request| request).unwrap();
        let cases: Vec<(&[u8], &str, &str)> = vec![
            (
                b"{\"op\": \"status\"}\nGARBAGE",
                "invalid",
                "bytes followed",
            ),
            (
                b"{\"op\": \"status\"}GARBAGE\n",
                "invalid",
                "one JSON object",
            ),
            (
                b"{\"op\": \"status\", \"op\": \"hold\"}\n",
                "invalid",
                "duplicate",
            ),
            (b"\xff\n", "invalid", "not UTF-8"),
            (b"\n", "invalid", "one JSON object"),
            (b"[]\n", "invalid", "one JSON object"),
            (b"{\"op\": 1}\n", "invalid", "one JSON object"),
            (
                b"{\"op\": \"status\", \"wait_ms\": 0}\n",
                "invalid",
                "wait_ms",
            ),
            (
                b"{\"op\": \"status\", \"wait_ms\": \"soon\"}\n",
                "invalid",
                "wait_ms",
            ),
        ];
        for (bytes, class, needle) in cases {
            let answer = raw(&path, bytes);
            assert_eq!(answer["ok"], false, "{answer}");
            assert_eq!(answer["class"], class, "{answer}");
            assert_eq!(answer["retryable"], false, "{answer}");
            assert!(
                answer["error"].as_str().unwrap().contains(needle),
                "{answer} lacks {needle:?}"
            );
        }
        // Padding to the old cap and beyond is judged whole, not taken.
        let mut padded = b"{\"op\": \"hold\"}".to_vec();
        padded.resize(64 * 1024, b' ');
        padded.extend_from_slice(b"GARBAGE\n");
        assert_eq!(raw(&path, &padded)["class"], "invalid");
        // A line that ends without its newline, and one past the cap.
        let stream = UnixStream::connect(&path).unwrap();
        (&stream).write_all(b"{\"op\": \"status\"}").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let answer = decode_frame(
            &read_frame(
                &stream,
                MAX_RESPONSE_BYTES,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            answer["error"].as_str().unwrap().contains("complete line"),
            "{answer}"
        );
        let answer = raw(&path, &vec![b'x'; MAX_REQUEST_BYTES + 1]);
        assert_eq!(answer["class"], "too_large", "{answer}");
        assert!(receiver.try_recv().is_err(), "nothing refused was queued");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_trickle_meets_one_deadline_at_both_ends() {
        // The shared reader: a byte every 100 ms extends nothing.
        let (reader, writer) = UnixStream::pair().unwrap();
        thread::spawn(move || {
            for _ in 0..30 {
                if (&writer).write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let started = Instant::now();
        let error = read_frame(
            &reader,
            MAX_REQUEST_BYTES,
            started + Duration::from_millis(350),
        )
        .unwrap_err();
        assert!(matches!(error, FrameError::Deadline), "{error:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // The client whole: a wrapper that trickles its answer past the
        // caller's deadline is unreachable, with the request sent.
        let dir = scratch("trickle");
        let path = socket_path(&dir);
        let listener = UnixListener::bind(&path).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = read_frame(
                &stream,
                MAX_REQUEST_BYTES,
                Instant::now() + Duration::from_secs(10),
            );
            for _ in 0..30 {
                if (&stream).write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let started = Instant::now();
        let error =
            request(&path, &json!({"op": "status"}), Duration::from_millis(400)).unwrap_err();
        assert!(matches!(error, ClientError::Unreachable(_)), "{error}");
        assert!(error.to_string().contains("may have applied"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // An answer past the client cap, from a wrapper that sends one.
        let dir2 = scratch("oversize-answer");
        let path2 = socket_path(&dir2);
        let listener = UnixListener::bind(&path2).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = read_frame(
                &stream,
                MAX_REQUEST_BYTES,
                Instant::now() + Duration::from_secs(10),
            );
            let _ = (&stream).write_all(&vec![b'x'; MAX_RESPONSE_BYTES + 1]);
        });
        let error = request(&path2, &json!({"op": "x"}), Duration::from_secs(10)).unwrap_err();
        assert!(matches!(error, ClientError::Unreachable(_)), "{error}");
        assert!(error.to_string().contains("larger than"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(dir2).unwrap();
    }

    #[test]
    fn a_flood_is_capped_and_a_stop_is_still_answered() {
        let dir = scratch("flood");
        let path = socket_path(&dir);
        let (sender, receiver) = channel();
        let stop_requested = Arc::new(AtomicBool::new(false));
        serve_stoppable(
            &path,
            sender,
            |request| request,
            Arc::clone(&stop_requested),
        )
        .unwrap();
        let clients: Vec<_> = (0..MAX_QUEUED_REQUESTS)
            .map(|_| {
                let path = path.clone();
                thread::spawn(move || {
                    request(&path, &json!({"op": "status"}), Duration::from_secs(30)).unwrap()
                })
            })
            .collect();
        // Holding the requests holds their places, so the cap is proved
        // by the queue itself and never by a sleep.
        let held: Vec<_> = (0..MAX_QUEUED_REQUESTS)
            .map(|_| receiver.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect();
        let answer = request(&path, &json!({"op": "wake"}), Duration::from_secs(10)).unwrap();
        assert_eq!(answer["class"], "busy", "{answer}");
        assert_eq!(answer["retryable"], true, "{answer}");
        let answer = request(&path, &json!({"op": "stop"}), Duration::from_secs(10)).unwrap();
        assert_eq!(
            answer["ok"], true,
            "a stop is never behind the cap: {answer}"
        );
        assert!(stop_requested.load(Ordering::SeqCst));
        drop(held);
        for client in clients {
            assert_eq!(client.join().unwrap()["class"], "not_run");
        }
        // The places came back with the drops.
        let client = {
            let path = path.clone();
            thread::spawn(move || {
                request(&path, &json!({"op": "wake"}), Duration::from_secs(10)).unwrap()
            })
        };
        let queued = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        queued.reply.send(json!({"ok": true})).unwrap();
        assert_eq!(client.join().unwrap()["ok"], true);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stop_marker_is_proved_or_named_damaged() {
        use std::os::unix::fs::MetadataExt;
        let dir = scratch("marker");
        assert!(!stop_marker_present(&dir).unwrap());
        clear_stop_marker(&dir).unwrap();
        write_stop_marker(&dir, "stop-request").unwrap();
        assert!(stop_marker_present(&dir).unwrap());
        assert_eq!(
            std::fs::metadata(stop_marker_path(&dir)).unwrap().mode() & 0o777,
            0o600
        );
        clear_stop_marker(&dir).unwrap();
        assert!(!stop_marker_present(&dir).unwrap());
        // A torn record still fails closed for a launch.
        std::fs::write(stop_marker_path(&dir), "").unwrap();
        assert!(stop_marker_present(&dir).unwrap());
        // A read-only directory: the clear that did not happen errors.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(clear_stop_marker(&dir).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(stop_marker_present(&dir).unwrap(), "the marker stands");
        clear_stop_marker(&dir).unwrap();
        // A directory, a dangling link and a pipe are damage, not a stop
        // a clear could silently fail to consume.
        std::fs::create_dir(stop_marker_path(&dir)).unwrap();
        let error = stop_marker_present(&dir).unwrap_err();
        assert!(error.to_string().contains("not a regular file"), "{error}");
        assert!(clear_stop_marker(&dir).is_err());
        assert!(stop_marker_path(&dir).is_dir(), "damage stands");
        std::fs::remove_dir(stop_marker_path(&dir)).unwrap();
        std::os::unix::fs::symlink(dir.join("gone"), stop_marker_path(&dir)).unwrap();
        assert!(stop_marker_present(&dir).is_err());
        assert!(clear_stop_marker(&dir).is_err());
        std::fs::remove_file(stop_marker_path(&dir)).unwrap();
        let fifo =
            std::ffi::CString::new(stop_marker_path(&dir).as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: mkfifo reads the NUL-terminated path it is given.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(stop_marker_present(&dir).is_err());
        std::fs::remove_file(stop_marker_path(&dir)).unwrap();
        // A sealed directory errors instead of reading no stop.
        write_stop_marker(&dir, "stop-request").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(stop_marker_present(&dir).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        clear_stop_marker(&dir).unwrap();
        // A hard link planted at the temp names is stepped over, never
        // truncated, and the marker keeps its own private mode. A range
        // is planted, since other tests in this process advance the
        // sequence in their own directories.
        let victim = dir.join("victim");
        std::fs::write(&victim, "the victim's own bytes\n").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
        let first = MARKER_TEMP_SEQ.load(Ordering::Relaxed);
        for seq in first..first + 64 {
            let _ = std::fs::hard_link(
                &victim,
                dir.join(format!(".{STOP_MARKER}.tmp-{}-{seq}", std::process::id())),
            );
        }
        write_stop_marker(&dir, "stop-request").unwrap();
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "the victim's own bytes\n"
        );
        let marker = std::fs::metadata(stop_marker_path(&dir)).unwrap();
        assert_eq!(marker.mode() & 0o777, 0o600);
        assert_ne!(marker.ino(), std::fs::metadata(&victim).unwrap().ino());
        assert!(stop_marker_present(&dir).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
