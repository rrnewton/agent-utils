//! The background poller: one process per cache directory, polling every interval so the history
//! has the samples burn rates need.

use crate::history::Lock;
use crate::model::PROVIDERS;
use crate::paths::{ensure_dir, CachePaths, Env};
use crate::poll::{step, PollOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Default polling interval: 15 minutes.
pub const DEFAULT_INTERVAL: i64 = 900;
/// Shortest interval accepted.
pub const MIN_INTERVAL: i64 = 60;

/// How a detached child learns which descriptor its parent is waiting on.
/// Internal, and named like it: the parent creates the pair, the child
/// removes the variable before it reads anything else, so no provider
/// command ever sees it.
const READY_FD: &str = "_AGENT_USAGE_DAEMON_READY_FD";

/// A cache file that's there has to be a regular file. A directory where
/// the pid or log belongs kills a daemon at its first write, and a FIFO
/// there doesn't even do that: opening it blocks until a reader that
/// isn't coming arrives.
fn regular_or_missing(path: &Path) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => Err(format!("{} isn't a regular file", path.display())),
        _ => Ok(()),
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_handlers() {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_signal as *const () as libc::sighandler_t);
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The running daemon's pid, if one holds the daemon lock.
pub fn running_pid(paths: &CachePaths) -> Option<i32> {
    if !paths.daemon_lock().exists() {
        return None;
    }
    match Lock::try_acquire(&paths.daemon_lock()) {
        Ok(Some(_free)) => None,
        // Only a regular pid file gets read, since a FIFO swapped in
        // under a running daemon would hang every status call.
        Ok(None) => std::fs::metadata(paths.daemon_pid())
            .ok()
            .filter(|m| m.is_file())
            .and_then(|_| std::fs::read_to_string(paths.daemon_pid()).ok())
            .and_then(|t| t.trim().parse().ok())
            .or(Some(0)),
        Err(_) => None,
    }
}

/// The announcement socket the parent left, when the variable names a
/// real one.
///
/// Ownership comes first, before the cache directory or the lock opens
/// anything. A number the daemon merely remembered can name a file it
/// opened itself by the time it announces itself: an invented 3 with
/// nothing inherited is exactly the number the lock file takes, so the
/// announcement would write the pid into the lock again and close the
/// descriptor the lock still owns. Duplicating at the door settles
/// that, because a number closed at entry stays discarded whatever
/// takes it later, and a real socket stays the daemon's own even once
/// the lock has its old number. Only a Unix socket qualifies, since
/// that's the one thing the parent can be waiting on; anything else
/// the variable named is closed here, so no provider command sees it.
fn take_ready_socket() -> Option<std::os::unix::net::UnixStream> {
    use std::os::unix::io::FromRawFd;
    let named = std::env::var(READY_FD)
        .ok()
        .and_then(|t| t.parse::<i32>().ok())
        .filter(|fd| *fd > 2);
    std::env::remove_var(READY_FD);
    let named = named?;
    // SAFETY: plain fcntl(2) and close(2) on a number nothing the
    // daemon opened can carry yet. A stale or invented number answers
    // EBADF to both.
    let duplicate = unsafe { libc::fcntl(named, libc::F_DUPFD_CLOEXEC, 3) };
    unsafe { libc::close(named) };
    if duplicate < 0 {
        return None;
    }
    // SAFETY: the duplication just made this descriptor, close-on-exec,
    // and nothing else owns it.
    let owned = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(duplicate) };
    // SAFETY: getsockname(2) into a zeroed storage of the length it is
    // told about. A descriptor that isn't a socket answers ENOTSOCK,
    // and the owned duplicate closes as it drops.
    let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let named_socket = unsafe {
        libc::getsockname(
            owned.as_raw_fd(),
            std::ptr::addr_of_mut!(address).cast(),
            &mut length,
        )
    };
    if named_socket != 0 || i32::from(address.ss_family) != libc::AF_UNIX {
        return None;
    }
    Some(std::os::unix::net::UnixStream::from(owned))
}

/// Run in the foreground until signalled. With `once`, poll a single time and return.
pub fn run(paths: &CachePaths, env: Env, interval: i64, once: bool) -> Result<i32, String> {
    let ready = take_ready_socket();
    ensure_dir(&paths.dir)?;
    let Some(mut held) = Lock::try_acquire(&paths.daemon_lock())? else {
        let pid = running_pid(paths).unwrap_or(0);
        eprintln!(
            "agent-usage daemon: already running (pid {pid}) for {}",
            paths.dir.display()
        );
        return Ok(75);
    };
    let pid = std::process::id();
    let _ = held.file().set_len(0);
    let _ = writeln!(held.file(), "{pid}");
    regular_or_missing(&paths.daemon_pid())?;
    std::fs::write(paths.daemon_pid(), format!("{pid}\n"))
        .map_err(|e| format!("write pid file: {e}"))?;
    install_handlers();
    // The lock is held and the pid file names this process, which is the
    // whole of what the parent's start document claims. Announcing it
    // here, before the first poll, means the parent waits on this event
    // or on the child dying, never on a guessed timeout.
    if let Some(mut ready) = ready {
        let _ = ready.write_all(format!("{pid}\n").as_bytes());
        // The drop closes the daemon's end, which is what lets the
        // parent's read end at the line rather than at the daemon.
    }
    eprintln!(
        "agent-usage daemon: pid {pid}, polling every {interval}s into {}",
        paths.dir.display()
    );
    let opts = PollOptions {
        providers: PROVIDERS.to_vec(),
        max_age: Some(0),
        scan_transcripts: true,
    };
    let mut once_failure = None;
    loop {
        let t = now();
        match step(paths, env, &opts, t) {
            Ok(result) => {
                let summary: Vec<String> = result
                    .samples
                    .iter()
                    .rev()
                    .filter(|s| s.ts == t)
                    .map(|s| format!("{}={:?}/{}ms", s.provider, s.status, s.elapsed_ms))
                    .collect();
                eprintln!(
                    "{} poll {}",
                    crate::timefmt::rfc3339_utc(t),
                    summary.join(" ")
                );
            }
            Err(e) => {
                eprintln!("{} poll failed: {e}", crate::timefmt::rfc3339_utc(t));
                // A daemon that stays up should ride out a bad poll. The
                // cron form has nobody reading its log, though, so there
                // the failure is the answer rather than a line in it.
                if once {
                    once_failure = Some(e);
                }
            }
        }
        if once {
            break;
        }
        // Sleep in short naps so a signal stops the daemon promptly. The
        // sum saturates because the interval's top end is the caller's to
        // choose: wrapping it negative would make the nap already over,
        // and the daemon would poll again at once, forever.
        let wake = t.saturating_add(interval);
        while !STOP.load(Ordering::SeqCst) && now() < wake {
            std::thread::sleep(Duration::from_millis(500));
        }
        if STOP.load(Ordering::SeqCst) {
            break;
        }
    }
    let _ = std::fs::remove_file(paths.daemon_pid());
    eprintln!("agent-usage daemon: pid {pid} stopped");
    match once_failure {
        Some(e) => Err(e),
        None => Ok(0),
    }
}

/// Start a detached daemon (new session, output to `daemon.log`) and return its pid.
///
/// The pid comes back only once the child has taken the lock and written
/// that pid into the pid file. Spawning alone proves neither, since a
/// child that finds a directory where either file belongs dies at once,
/// and a caller told a pid would have no reason to look in the log. The
/// parent therefore waits on the child's announcement, which arrives as
/// a line on a socket pair or as end of file when the child dies first,
/// so a hot machine can't make it guess wrong in either direction.
pub fn detach(paths: &CachePaths, exe: &Path, interval: i64) -> Result<u32, String> {
    ensure_dir(&paths.dir)?;
    if let Some(pid) = running_pid(paths) {
        return Err(format!("already running (pid {pid})"));
    }
    regular_or_missing(&paths.daemon_log())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.daemon_log())
        .map_err(|e| format!("open {}: {e}", paths.daemon_log().display()))?;
    let log_before = log.metadata().map(|m| m.len()).unwrap_or(0);
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let (mut ready, announce) =
        std::os::unix::net::UnixStream::pair().map_err(|e| format!("daemon readiness: {e}"))?;
    let ready_fd = announce.as_raw_fd();
    let mut cmd = Command::new(exe);
    cmd.args(["daemon", "--interval", &interval.to_string()])
        .env("AGENT_USAGE_DIR", &paths.dir)
        .env(READY_FD, ready_fd.to_string())
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log2);
    // SAFETY: setsid and fcntl are async-signal-safe, and they're the only
    // calls made in the child before exec. Clearing close-on-exec is what
    // lets the announcement end survive into the daemon; the reading end
    // keeps it, so the child can't hold its own announcement open.
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            libc::fcntl(ready_fd, libc::F_SETFD, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn daemon: {e}"))?;
    drop(announce);
    let pid = child.id();
    // This read ends at the announcement or at the child's death, and at
    // nothing else, because the child closes its end as it announces and
    // the kernel closes it if the child goes away.
    let mut said = String::new();
    let _ = ready.read_to_string(&mut said);
    if said.trim().parse::<u32>() == Ok(pid) {
        return Ok(pid);
    }
    let status = child.wait().map_err(|e| format!("wait for daemon: {e}"))?;
    if status.code() == Some(75) {
        // Another daemon took the lock between the check above and the
        // spawn, which is the one refusal that isn't a broken cache.
        return Err(match running_pid(paths) {
            Some(other) => format!("already running (pid {other})"),
            None => "already running".to_string(),
        });
    }
    // The child's own last log line names the cause, so the caller doesn't
    // have to go and find it before knowing the cache is broken.
    let mut cause = String::new();
    if let Ok(mut file) = std::fs::File::open(paths.daemon_log()) {
        let from = if file.metadata().map(|m| m.len()).unwrap_or(0) >= log_before {
            log_before
        } else {
            0
        };
        if file.seek(SeekFrom::Start(from)).is_ok() {
            let _ = std::io::Read::by_ref(&mut file)
                .take(4096)
                .read_to_string(&mut cause);
        }
    }
    let cause = cause
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    Err(format!(
        "the detached daemon exited ({status}) before it was running{}{}",
        if cause.is_empty() { "" } else { ": " },
        if cause.is_empty() {
            format!("; see {}", paths.daemon_log().display())
        } else {
            cause.trim().to_string()
        }
    ))
}

/// Stop the running daemon with SIGTERM. Returns its pid, or `None` when none runs.
pub fn stop(paths: &CachePaths) -> Result<Option<i32>, String> {
    match running_pid(paths) {
        None => Ok(None),
        Some(0) => Err("a daemon holds the lock but its pid file is missing".into()),
        Some(pid) => {
            // SAFETY: plain kill(2).
            if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
                return Err(format!("kill {pid}: {}", std::io::Error::last_os_error()));
            }
            Ok(Some(pid))
        }
    }
}
