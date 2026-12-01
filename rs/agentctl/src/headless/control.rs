//! The headless wrapper's control socket, `<registry>/<agent>/control.sock`.
//!
//! A Unix stream socket, mode 0600 in the owner-only agent directory, with no network listener.
//! Each connection carries one JSON request line and gets one JSON response line. Requests:
//! `{"op": "wake"}` (look at the queue now), `{"op": "status"}`, `{"op": "interrupt"}` (stop the
//! running turn), `{"op": "stop"}` (finish cleanly and exit), `{"op": "approvals"}` (the pending
//! permission prompts) and `{"op": "approval", ...}` (answer one: see [`super::approval`]). Every
//! response has `ok`; a refused request has `ok: false` and `error`. Each request carries the
//! peer's process ID (`SO_PEERCRED`), which the wrapper checks before it accepts an answer.
//!
//! A `stop` is also recorded as `stop-requested.json` in the agent directory (#2695), so a
//! stop accepted now, or attempted while no wrapper listens between generations, is honored
//! by the next wrapper start instead of being lost; an explicit start clears the marker.

use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// File name of the socket inside the agent directory.
pub const SOCKET: &str = "control.sock";
/// Longest request line accepted.
const MAX_REQUEST: u64 = 64 * 1024;
/// How long the server waits for the wrapper's answer before replying `busy`.
const ANSWER_WAIT: Duration = Duration::from_secs(15);

/// One request handed to the wrapper's main loop, with the channel for its answer.
#[derive(Debug)]
pub struct Request {
    /// The parsed request object.
    pub body: Value,
    /// Where the main loop sends the response.
    pub reply: SyncSender<Value>,
    /// The process ID of the connecting peer, when the kernel reported one.
    pub peer: Option<u32>,
    /// The user ID of the connecting peer, when the kernel reported one.
    pub peer_uid: Option<u32>,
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

/// Whether a recorded stop for the agent is in effect.
#[must_use]
pub fn stop_marker_present(agent_directory: &Path) -> bool {
    stop_marker_path(agent_directory).symlink_metadata().is_ok()
}

/// Record a stop for the agent: the next wrapper start honors it (and consumes it)
/// instead of launching the harness, and an explicit start clears it without the extra
/// exit. Written when a wrapper accepts a stop and by a stop client that found no
/// wrapper listening (between generations); a wrapper that completes the stop clears
/// it again, so it outlives only a stop no wrapper carried out. The write is a
/// no-follow temp file renamed into place, mode 0600.
pub fn write_stop_marker(agent_directory: &Path, cause: &str) -> io::Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let document = json!({"cause": cause, "at": at, "pid": std::process::id()});
    let mut bytes = serde_json::to_vec(&document)?;
    bytes.push(b'\n');
    // Per-process-unique temp name: connection threads and the run loop can record a
    // stop concurrently, and a shared temp makes the second rename lose with ENOENT.
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = agent_directory.join(format!(
        ".{STOP_MARKER}.tmp-{}-{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, stop_marker_path(agent_directory)).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Clear a recorded stop (an explicit start supersedes it).
pub fn clear_stop_marker(agent_directory: &Path) {
    let _ = std::fs::remove_file(stop_marker_path(agent_directory));
}

/// Bind the socket (replacing a stale one; the caller holds the headless lock) and serve it on a
/// background thread, handing each request to `sink`. Returns the bound path.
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
/// (#2695), so a stop must never wait in its channel.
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
    thread::Builder::new()
        .name("headless-control".to_owned())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let sink = sink.clone();
                let stop_requested = stop_requested.clone();
                let marker_directory = marker_directory.clone();
                let _ = thread::Builder::new()
                    .name("headless-control-conn".to_owned())
                    .spawn(move || {
                        let _ = handle(
                            stream,
                            &sink,
                            wrap,
                            stop_requested.as_ref(),
                            marker_directory.as_deref(),
                        );
                    });
            }
        })?;
    Ok(path.to_path_buf())
}

fn handle<T>(
    stream: UnixStream,
    sink: &Sender<T>,
    wrap: fn(Request) -> T,
    stop_requested: Option<&Arc<AtomicBool>>,
    marker_directory: Option<&Path>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (peer, peer_uid) = match super::approval::peer_credentials(&stream) {
        Some((pid, uid)) => (Some(pid), Some(uid)),
        None => (None, None),
    };
    let mut line = String::new();
    {
        let mut reader = BufReader::new(io::Read::take(&stream, MAX_REQUEST));
        reader.read_line(&mut line)?;
    }
    let response = match serde_json::from_str::<Value>(line.trim()) {
        Ok(body)
            if body.get("op").and_then(Value::as_str) == Some("stop")
                && stop_requested.is_some() =>
        {
            // Answered here, never queued behind the run loop (#2695): record the stop
            // durably first (the loop records it again when it observes the flag), then
            // flag it. `recorded` tells the caller whether the durable record landed;
            // the flag alone still stops this wrapper.
            let recorded = match marker_directory {
                Some(directory) => write_stop_marker(directory, "stop-request").is_ok(),
                None => false,
            };
            if let Some(flag) = stop_requested {
                flag.store(true, Ordering::SeqCst);
            }
            json!({"ok": true, "stopping": true, "recorded": recorded})
        }
        Ok(body) if body.get("op").and_then(Value::as_str).is_some() => {
            let (reply, answer) = mpsc::sync_channel(1);
            if sink
                .send(wrap(Request {
                    body,
                    reply,
                    peer,
                    peer_uid,
                }))
                .is_err()
            {
                json!({"ok": false, "error": "the wrapper is shutting down"})
            } else {
                answer.recv_timeout(ANSWER_WAIT).unwrap_or_else(|_| {
                    json!({"ok": false, "error": "the wrapper did not answer in time", "retryable": true})
                })
            }
        }
        _ => json!({"ok": false, "error": "a request is one JSON object with an \"op\" string"}),
    };
    let mut stream = stream;
    let mut bytes = serde_json::to_vec(&response)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

/// Why a control request got no answer.
#[derive(Debug)]
pub enum ClientError {
    /// No wrapper listens: the socket is absent or refuses connections.
    NotRunning(String),
    /// A wrapper is there but did not answer properly in time.
    Unreachable(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning(detail) => {
                write!(formatter, "the headless wrapper is not running ({detail})")
            }
            Self::Unreachable(detail) => {
                write!(formatter, "the headless wrapper did not answer ({detail})")
            }
        }
    }
}

/// Send one request to the wrapper at `path` and return its response.
pub fn request(path: &Path, body: &Value, timeout: Duration) -> Result<Value, ClientError> {
    let mut stream = UnixStream::connect(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            ClientError::NotRunning(error.to_string())
        }
        _ => ClientError::Unreachable(error.to_string()),
    })?;
    let unreachable = |error: io::Error| ClientError::Unreachable(error.to_string());
    stream
        .set_read_timeout(Some(timeout))
        .map_err(unreachable)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(unreachable)?;
    let mut bytes =
        serde_json::to_vec(body).map_err(|error| ClientError::Unreachable(error.to_string()))?;
    bytes.push(b'\n');
    stream.write_all(&bytes).map_err(unreachable)?;
    let mut line = String::new();
    BufReader::new(io::Read::take(&stream, MAX_REQUEST))
        .read_line(&mut line)
        .map_err(unreachable)?;
    serde_json::from_str(line.trim())
        .map_err(|error| ClientError::Unreachable(format!("unreadable answer: {error}")))
}

/// A receiver of requests for tests and simple callers.
pub fn channel() -> (Sender<Request>, Receiver<Request>) {
    mpsc::channel()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_absent_socket_is_not_running() {
        let dir = std::env::temp_dir().join(format!("agentctl-control-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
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
            assert_eq!(request.body["op"], "status");
            assert_eq!(request.peer, Some(std::process::id()));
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
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let dir =
            std::env::temp_dir().join(format!("agentctl-control-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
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
        assert!(
            stop_requested.load(Ordering::SeqCst),
            "the loop sees the stop"
        );
        assert!(
            receiver.try_recv().is_err(),
            "the stop never waited in the run loop's channel"
        );
        assert!(
            stop_marker_present(&dir),
            "an accepted stop is durable across a wrapper restart"
        );
        // Other ops still go through the channel.
        let server = thread::spawn(move || {
            let request = receiver.recv().unwrap();
            assert_eq!(request.body["op"], "status");
            request.reply.send(json!({"ok": true})).unwrap();
        });
        let answer = request(&path, &json!({"op": "status"}), Duration::from_secs(5)).unwrap();
        assert_eq!(answer["ok"], true);
        server.join().unwrap();
        clear_stop_marker(&dir);
        assert!(!stop_marker_present(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stop_whose_marker_cannot_be_written_says_so() {
        // The flag still stops this wrapper, but the caller must not be told the stop
        // is durable when the record did not land (#2695).
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let dir =
            std::env::temp_dir().join(format!("agentctl-control-stop-ro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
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
}
