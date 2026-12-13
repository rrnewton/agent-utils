//! Single per-pane admission point for every prompt typed into a TUI.
//!
//! Every sender (agentctl send, chat bridge, agent-teams drain, watch-agents
//! notices, herdr-agent prompts, tui_prompts answers) must go through
//! [`admit`] so that, per pane: admissions are serialised under a
//! cross-process flock, at most one admission starts per pacing interval,
//! and each admission is audit-logged. The closure runs while the lock is
//! held; it must type into an empty composer and confirm submission before
//! returning (see `submission::submit_verified`).
//!
//! The lock is never held long: waiting for it is bounded (see
//! [`PaneAdmission::acquire`]), the pacing sleep is one interval, and the
//! closure's own phases are bounded by
//! `submission::SubmitTimeouts::hold_bound` — for a drain under the pane's
//! locks, `submission::in_lock_hold_bound` (#1683
//! pane-lock-held-by-stuck-sender). A sender whose prompt cannot be
//! observed releases the lock and leaves the prompt stranded in the
//! queue records, recoverable by a later pass, instead of waiting under
//! the lock.
//!
//! The state itself can neither hang, panic nor lose the pacing silently
//! (#3029 pane-admission-state-failures). The pane directory is private,
//! and the lock and pace stamp are regular files of this account with one
//! link, opened without following a link or waiting on a pipe, with a
//! public mode already there tightened in place. A stamp that is there but
//! cannot be trusted waits one full interval and is then repaired,
//! rather than bricking the pane or admitting at once, and every failure
//! before typing is `NotStaged`, so the prompt stays pending. The audit
//! log stays best-effort after delivery, because changing a typed result
//! could type the prompt twice, but it is opened the same bounded way
//! and encoded as JSON, so it can lose only its own line.

use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fs2::FileExt;

use crate::error::{AdapterError, Result};

/// Default per-pane pacing interval.
pub const DEFAULT_PACE: Duration = Duration::from_millis(1000);
/// Configurable pacing floor.
pub const MIN_PACE: Duration = Duration::from_millis(500);
/// Bare-Enter retry budget under uncertainty (shared with unknown harnesses):
/// first retry after 1 s, doubling to 4 s, at most 5 presses, never a re-paste.
pub const ENTER_RETRY_FIRST: Duration = Duration::from_millis(1000);
/// Slowest bare-Enter retry interval.
pub const ENTER_RETRY_MAX: Duration = Duration::from_millis(4000);
/// Most bare-Enter presses under uncertainty.
pub const ENTER_RETRY_MAX_PRESSES: u32 = 5;
/// Most bytes a pace stamp may hold. A written stamp is a short decimal,
/// so this is headroom for its spelling, not a new size policy.
const MAX_STAMP_BYTES: u64 = 64;

/// One failure before anything was typed: the prompt stays pending,
/// never outcome-unknown, and the message says so.
fn not_staged(message: String) -> AdapterError {
    AdapterError::not_staged(format!("{message}; nothing was typed"))
}

fn sanitised(pane_id: &str) -> String {
    pane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The directory name `pane_id` admits under, refusing an id whose
/// sanitised form is empty, `.` or `..`: those reuse or escape the base
/// directory, so they are refused before anything is created. Ids that
/// sanitise alike still share one lock, as before.
fn checked_leaf(pane_id: &str) -> Result<String> {
    let leaf = sanitised(pane_id);
    if leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(not_staged(format!(
            "pane admission: pane id {pane_id:?} names no pane directory"
        )));
    }
    Ok(leaf)
}

/// Whether `exe` is a cargo test binary's path, in either layout:
/// under `deps/`, or under cargo 1.100's strict
/// `build/<package>/<16hex>/out/` shape (#3001
/// cargo-build-dir-layout). `cfg!(test)` alone would miss an
/// integration-test binary linking this library.
fn is_test_binary_path(exe: &Path) -> bool {
    if exe.to_string_lossy().contains("/deps/") {
        return true;
    }
    let parts: Vec<&str> = exe
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str().unwrap_or(""),
            _ => "",
        })
        .collect();
    parts.windows(5).any(|window| {
        window[0] == "build"
            && !window[1].is_empty()
            && window[2].len() == 16
            && window[2]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && window[3] == "out"
    })
}

/// Directory holding one pane's lock, pace stamp and audit log. An
/// empty state environment value is no value, never a directory relative
/// to the working directory. [`PaneAdmission::acquire`] refuses an id
/// that names no pane directory before it uses this path.
pub fn pane_dir(pane_id: &str) -> PathBuf {
    pane_dir_for(&sanitised(pane_id))
}

fn pane_dir_for(leaf: &str) -> PathBuf {
    // Tests must never write the real per-user state directory: test
    // binaries (unit and integration) live in cargo's unit directories.
    let test_root = std::env::current_exe()
        .is_ok_and(|exe| is_test_binary_path(&exe))
        .then(|| {
            std::env::temp_dir().join(format!(
                "agentctl-test-panes-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ))
        });
    pane_dir_from(
        leaf,
        std::env::var_os("AGENTCTL_PANE_ADMISSION_DIR"),
        test_root,
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
    )
}

fn pane_dir_from(
    leaf: &str,
    configured: Option<OsString>,
    test_root: Option<PathBuf>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> PathBuf {
    let present = |value: Option<OsString>| value.filter(|value| !value.is_empty());
    if let Some(dir) = present(configured) {
        return PathBuf::from(dir).join(leaf);
    }
    if let Some(root) = test_root {
        return root.join(leaf);
    }
    let state = present(xdg)
        .map(PathBuf::from)
        .or_else(|| present(home).map(|h| PathBuf::from(h).join(".local/state")));
    state
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("agentctl/panes")
        .join(leaf)
}

/// Pacing interval from `AGENTCTL_PANE_PACE_SECONDS` (default 1.0, floor 0.5).
pub fn pace_interval() -> Duration {
    pace_from(std::env::var("AGENTCTL_PANE_PACE_SECONDS").ok().as_deref())
}

/// The interval one configured value names: a positive value a duration
/// can hold, at the floor, and the default for anything else. A finite
/// value past every duration is the default, never a panic; a huge value
/// a duration can hold is still the operator's explicit wait.
fn pace_from(value: Option<&str>) -> Duration {
    value
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs > 0.0)
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .map_or(DEFAULT_PACE, |interval| interval.max(MIN_PACE))
}

fn lock_timeout() -> Duration {
    std::env::var("AGENTCTL_PANE_LOCK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(10))
}

/// How long to wait before the next admission, given the last start.
pub fn pace_wait(last: Option<Duration>, now: Duration, interval: Duration) -> Duration {
    match last {
        Some(last) => interval.saturating_sub(now.saturating_sub(last)),
        None => Duration::ZERO,
    }
}

fn now_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Require the opened `file` to be a regular file of this account with
/// one link, and make its mode private. A 644 file written under the
/// usual umask is tightened in place rather than refused for ever. The
/// metadata returned is the one before the tightening, so a stamp
/// others could write still shows it.
fn checked_file(file: &File, path: &Path, purpose: &str) -> Result<Metadata> {
    let metadata = file
        .metadata()
        .map_err(|e| not_staged(format!("{purpose} {}: {e}", path.display())))?;
    // SAFETY: getuid takes no arguments and cannot fail. The directory
    // helper judges the same uid.
    if !metadata.is_file() || metadata.uid() != unsafe { libc::getuid() } || metadata.nlink() != 1 {
        return Err(not_staged(format!(
            "{purpose} {} is not a regular file of this account with one link",
            path.display()
        )));
    }
    if metadata.permissions().mode() & 0o7777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| not_staged(format!("{purpose} {}: {e}", path.display())))?;
    }
    Ok(metadata)
}

/// The flags every admission file opens with: no link is followed, and a
/// pipe is refused by its type instead of waited on.
const BOUNDED: i32 = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;

/// What the pace stamp on disk can prove about the last start.
enum Stamp {
    /// No stamp was there, so nothing has started through it.
    Missing,
    /// A start a duration can hold.
    At(Duration),
    /// A stamp was there and cannot be trusted: empty, torn, garbage,
    /// over the cap, or a time no duration can hold.
    Untrusted,
}

fn classify_stamp(bytes: &[u8]) -> Stamp {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_STAMP_BYTES {
        return Stamp::Untrusted;
    }
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.trim().parse::<f64>().ok())
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .map_or(Stamp::Untrusted, Stamp::At)
}

/// How long this admission waits. A missing stamp waits nothing and a
/// trusted one paces from its start, a future start for the full
/// interval. An untrusted stamp waits the full interval too: a start
/// may have happened inside it, and the repair that follows keeps a
/// crash-torn stamp from bricking the pane.
fn stamp_wait(stamp: &Stamp, now: Duration, interval: Duration) -> Duration {
    match stamp {
        Stamp::Missing => Duration::ZERO,
        Stamp::At(last) => pace_wait(Some(*last), now, interval),
        Stamp::Untrusted => interval,
    }
}

/// The checked stamp descriptor and what its bytes prove. A missing
/// stamp is created new, so a stamp that appears in the gap is a refusal
/// to retry, never an unseen start. A pipe, directory, link, hard link
/// or unreadable stamp is refused before typing; a stamp group or others
/// could write is untrusted, however well it would parse.
fn open_stamp(path: &Path) -> Result<(File, Stamp)> {
    let purpose = "pane admission stamp";
    let mut file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(BOUNDED)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let file = OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(BOUNDED)
                .open(path)
                .map_err(|e| not_staged(format!("{purpose} {}: {e}", path.display())))?;
            checked_file(&file, path, purpose)?;
            return Ok((file, Stamp::Missing));
        }
        Err(e) => return Err(not_staged(format!("{purpose} {}: {e}", path.display()))),
    };
    let metadata = checked_file(&file, path, purpose)?;
    if metadata.permissions().mode() & 0o022 != 0 || metadata.len() > MAX_STAMP_BYTES {
        return Ok((file, Stamp::Untrusted));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_STAMP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| not_staged(format!("{purpose} {}: {e}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Ok((file, Stamp::Untrusted));
    }
    Ok((file, classify_stamp(&bytes)))
}

/// Record this start through the checked descriptor, then set its
/// length, so no trailing bytes of an older stamp survive. A failure is
/// before typing: pacing the next admission cannot read is never
/// promised silently.
fn write_stamp(file: &mut File, path: &Path, at: Duration) -> Result<()> {
    let text = format!("{:.3}", at.as_secs_f64());
    let fail =
        |e: std::io::Error| not_staged(format!("pane admission stamp {}: {e}", path.display()));
    file.seek(SeekFrom::Start(0)).map_err(fail)?;
    file.write_all(text.as_bytes()).map_err(fail)?;
    file.set_len(u64::try_from(text.len()).unwrap_or(u64::MAX))
        .map_err(fail)
}

/// Held for the whole admission; dropping unlocks the flock (#1032).
pub struct PaneAdmission {
    _lock: agent_queue::fsio::HeldLock,
    dir: PathBuf,
}

impl PaneAdmission {
    /// Acquire the pane lock, pace, and return the held admission.
    /// Every failure is before typing, so every failure is `NotStaged`.
    pub fn acquire(pane_id: &str) -> Result<Self> {
        Self::acquire_in(
            pane_dir_for(&checked_leaf(pane_id)?),
            pace_interval(),
            lock_timeout(),
            &now_epoch,
            &std::thread::sleep,
        )
    }

    fn acquire_in(
        dir: PathBuf,
        interval: Duration,
        lock_timeout: Duration,
        now: &dyn Fn() -> Duration,
        sleep: &dyn Fn(Duration),
    ) -> Result<Self> {
        // The private-directory helper creates or tightens the leaf and
        // refuses a link where it belongs; the parents stay unvalidated.
        agent_queue::fsio::create_private_directory(&dir, "pane admission directory", true, true)
            .map_err(|e| not_staged(format!("pane admission dir: {e}")))?;
        let lock_path = dir.join("admission.lock");
        // Read-write, so a pipe opens only to be refused by its type.
        // `open_private_lock` would refuse the 644 locks admission itself
        // wrote under the usual umask, so the checked file is tightened.
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(BOUNDED)
            .open(&lock_path)
            .map_err(|e| not_staged(format!("pane admission lock {}: {e}", lock_path.display())))?;
        checked_file(&lock, &lock_path, "pane admission lock")?;
        // Bounded wait: an unbounded flock here made `chat run` hang on
        // shutdown until systemd's stop timeout when another sender held
        // the pane. Try-lock in short naps up to the deadline instead.
        let lock_deadline = std::time::Instant::now() + lock_timeout;
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= lock_deadline {
                        // Nothing was typed: the prompt stays pending (#884).
                        return Err(not_staged(format!(
                            "pane admission flock timed out after {lock_timeout:?}: {e}"
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(not_staged(format!("pane admission flock: {e}"))),
            }
        }
        let lock = agent_queue::fsio::HeldLock::new(lock);
        // Pace while holding the lock so starts are serialised at >= interval.
        let stamp_path = dir.join("last-admission");
        let (mut stamp_file, stamp) = open_stamp(&stamp_path)?;
        let wait = stamp_wait(&stamp, now(), interval);
        if !wait.is_zero() {
            sleep(wait);
        }
        write_stamp(&mut stamp_file, &stamp_path, now())?;
        Ok(Self { _lock: lock, dir })
    }

    /// Append one audit line, best-effort: delivery already happened, so
    /// a failure here loses only the line and can never change the typed
    /// result or hold the pane lock on a pipe.
    fn audit(&self, at: Duration, kind: &str, id: &str, outcome: &str) {
        let path = self.dir.join("admissions.jsonl");
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(BOUNDED)
            .open(&path)
        else {
            return;
        };
        if checked_file(&file, &path, "pane admission audit").is_err() {
            return;
        }
        let _ = file.write_all(audit_line(at, kind, id, outcome).as_bytes());
    }
}

/// One audit record in the written shape, with every string encoded as
/// JSON rather than Rust debug text: a control character in a sender, id
/// or error stays a valid record.
fn audit_line(at: Duration, kind: &str, id: &str, outcome: &str) -> String {
    let string = |value: &str| serde_json::Value::String(value.to_owned());
    format!(
        "{{\"at\":{:.3},\"sender\":{},\"id\":{},\"outcome\":{}}}\n",
        at.as_secs_f64(),
        string(kind),
        string(id),
        string(outcome)
    )
}

/// Admit one delivery to `pane_id`: lock, pace, run `deliver`, audit, unlock.
///
/// `strategy` names the per-harness submit seam: `verified` for
/// Claude/Codex/Muse (`submission::submit_verified`), `unknown` for
/// `unknown_harness::submit`. Admission itself is harness-agnostic; the
/// empty-composer gate and stranded-paste reconciliation live in the
/// strategy, parameterised by that harness's composer predicate.
pub fn admit<T>(
    pane_id: &str,
    sender: &str,
    message_id: &str,
    strategy: &str,
    deliver: impl FnOnce() -> Result<T>,
) -> Result<T> {
    admit_in(
        pane_dir_for(&checked_leaf(pane_id)?),
        pace_interval(),
        lock_timeout(),
        &now_epoch,
        &std::thread::sleep,
        sender,
        message_id,
        strategy,
        deliver,
    )
}

#[allow(clippy::too_many_arguments)]
fn admit_in<T>(
    dir: PathBuf,
    interval: Duration,
    lock_timeout: Duration,
    now: &dyn Fn() -> Duration,
    sleep: &dyn Fn(Duration),
    sender: &str,
    message_id: &str,
    strategy: &str,
    deliver: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let admission = PaneAdmission::acquire_in(dir, interval, lock_timeout, now, sleep)?;
    let outcome = deliver();
    let label = match &outcome {
        Ok(_) => format!("delivered:{strategy}"),
        Err(e) => format!("error:{strategy}:{e}"),
    };
    admission.audit(now(), sender, message_id, &label);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AdapterErrorKind;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// The interval the fixed-clock tests pace at: far longer than any
    /// test runs, so a real sleep could never hide in one.
    const INTERVAL: Duration = Duration::from_secs(5);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "agentctl-pane-admission-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir(&path).expect("scratch");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                .expect("private scratch");
            Self(path)
        }

        fn pane(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A clock a sleep advances at once, recording every wait.
    struct Clock {
        now: Cell<Duration>,
        sleeps: RefCell<Vec<Duration>>,
    }

    impl Clock {
        fn at(secs: u64) -> Self {
            Self {
                now: Cell::new(Duration::from_secs(secs)),
                sleeps: RefCell::new(Vec::new()),
            }
        }

        fn sleep(&self, wait: Duration) {
            self.sleeps.borrow_mut().push(wait);
            self.now.set(self.now.get() + wait);
        }
    }

    fn acquire_fixed(dir: &Path, clock: &Clock) -> Result<PaneAdmission> {
        PaneAdmission::acquire_in(
            dir.to_path_buf(),
            INTERVAL,
            Duration::from_millis(200),
            &|| clock.now.get(),
            &|wait| clock.sleep(wait),
        )
    }

    fn admit_clock<T>(
        dir: &Path,
        clock: &Clock,
        sender: &str,
        id: &str,
        deliver: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        admit_in(
            dir.to_path_buf(),
            INTERVAL,
            Duration::from_millis(200),
            &|| clock.now.get(),
            &|wait| clock.sleep(wait),
            sender,
            id,
            "verified",
            deliver,
        )
    }

    fn admit_fixed(dir: &Path, clock: &Clock, called: &Cell<bool>) -> Result<i32> {
        admit_clock(dir, clock, "sender", "msg-1", || {
            called.set(true);
            Ok(42)
        })
    }

    /// Admission on a thread, so a pipe regression fails this test
    /// instead of hanging the suite in the open.
    fn admit_on_thread(dir: PathBuf) -> (Result<i32>, bool) {
        let called = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&called);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let clock = Clock::at(100);
            let _ = sender.send(admit_clock(&dir, &clock, "sender", "msg-1", || {
                flag.store(true, Ordering::Relaxed);
                Ok(42)
            }));
        });
        let result = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("admission must not block on a pipe");
        (result, called.load(Ordering::Relaxed))
    }

    fn plant(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        if !dir.exists() {
            std::fs::create_dir_all(dir).expect("fixture pane");
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .expect("private pane");
        }
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("fixture file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("fixture mode");
        path
    }

    fn make_fifo(path: &Path) {
        std::fs::create_dir_all(path.parent().expect("pane")).expect("fixture pane");
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o7777
    }

    fn assert_untyped(result: Result<i32>, called: bool, case: &str) {
        let error = result.expect_err(case);
        assert_eq!(error.kind(), AdapterErrorKind::NotStaged, "{case}: {error}");
        assert!(
            error.to_string().contains("nothing was typed"),
            "{case}: {error}"
        );
        assert!(!called, "{case}: delivery ran");
    }

    #[test]
    fn a_test_binary_is_recognised_in_both_cargo_layouts() {
        // #3001 cargo-build-dir-layout: the new unit directory counts,
        // the uplifted binary and weaker shapes do not.
        for path in [
            "/w/rs/target/debug/deps/agentctl-0123456789abcdef",
            "/w/rs/target/debug/build/agentctl/0123456789abcdef/out/agentctl-0123456789abcdef",
            "/w/rs/target/x86_64-unknown-linux-gnu/release/build/tick-hub/0123456789abcdef/out/t",
        ] {
            assert!(is_test_binary_path(Path::new(path)), "{path}");
        }
        for path in [
            "/w/rs/target/debug/agentctl",
            "/w/rs/target/debug/examples/agentctl",
            "/w/rs/target/debug/build/agentctl/0123456789abcde/out/agentctl",
            "/w/rs/target/debug/build/agentctl/0123456789ABCDEF/out/agentctl",
            "/w/rs/target/debug/build/agentctl/0123456789abcdef/fingerprint/agentctl",
            "/w/rs/target/debug/build/agentctl/0123456789abcdef/out",
            "/w/build/agentctl/../0123456789abcdef/out/agentctl",
        ] {
            assert!(!is_test_binary_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn pace_wait_enforces_the_interval() {
        let interval = Duration::from_millis(1000);
        assert_eq!(
            pace_wait(None, Duration::from_secs(10), interval),
            Duration::ZERO
        );
        assert_eq!(
            pace_wait(
                Some(Duration::from_secs(10)),
                Duration::from_millis(10_400),
                interval
            ),
            Duration::from_millis(600)
        );
        assert_eq!(
            pace_wait(
                Some(Duration::from_secs(10)),
                Duration::from_secs(11),
                interval
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn a_burst_of_five_starts_at_least_one_second_apart() {
        // Simulate five admissions through the pacer: each start is the
        // previous start plus at least the interval, so they can never
        // merge into one composer session.
        let interval = Duration::from_millis(1000);
        let mut last: Option<Duration> = None;
        let mut now = Duration::from_secs(100);
        let mut starts = Vec::new();
        for _ in 0..5 {
            now += pace_wait(last, now, interval);
            starts.push(now);
            last = Some(now);
            now += Duration::from_millis(100); // delivery work
        }
        for pair in starts.windows(2) {
            assert!(pair[1] - pair[0] >= interval, "{starts:?}");
        }
        assert_eq!(starts.len(), 5);
    }

    #[test]
    fn no_new_path_types_into_a_pane_outside_the_admission_funnel() {
        // Every prompt typed into a TUI must reach `admit` (or the
        // PaneAdmission lock in tui_prompts::answer or live_model). Direct terminal
        // input is allowed only in the transport and in the admitted
        // strategy bodies; a new call site anywhere else fails here.
        const ALLOWED: &[&str] = &[
            "client.rs",          // Herdr transport primitives
            "term.rs",            // term-backend transport
            "submission.rs",      // verified strategy (admitted closure)
            "unknown_harness.rs", // unknown strategy (admitted closure)
            "subagents.rs",       // GuardedInput transport + admitted callers
            "tui_prompts.rs",     // answer() holds PaneAdmission
            "live_model.rs",      // set-model --live holds PaneAdmission
            "stale_composer.rs",  // deterministic sweep keys, not prompts
            "pane_admission.rs",
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read src") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if ALLOWED.contains(&name.as_str()) || name.contains("test") {
                    continue;
                }
                let body = std::fs::read_to_string(&path).expect("read rs");
                // Tests and fakes type into fake panes, never real ones.
                let body = body.split("#[cfg(test)]").next().unwrap_or("");
                for needle in [
                    ".send_text(",
                    ".send_keys(",
                    ".native_prompt(",
                    ".agent_prompt(",
                ] {
                    if body.contains(needle) {
                        offenders.push(format!("{}: {needle}", path.display()));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "direct pane input outside admission: {offenders:?}"
        );
    }

    #[test]
    fn a_held_admission_lock_times_out_instead_of_hanging() {
        std::env::set_var("AGENTCTL_PANE_LOCK_TIMEOUT_MS", "300");
        let held = PaneAdmission::acquire("w9:p9").expect("first acquire");
        let started = std::time::Instant::now();
        let outcome = PaneAdmission::acquire("w9:p9");
        assert!(outcome.is_err(), "second acquire must time out");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        drop(held);
        std::env::remove_var("AGENTCTL_PANE_LOCK_TIMEOUT_MS");
    }

    #[test]
    fn pace_interval_has_a_half_second_floor() {
        assert!(
            pace_interval() >= MIN_PACE || std::env::var("AGENTCTL_PANE_PACE_SECONDS").is_err()
        );
        assert_eq!(DEFAULT_PACE, Duration::from_millis(1000));
        assert_eq!(ENTER_RETRY_MAX_PRESSES, 5);
    }
    #[test]
    fn an_unconvertible_pace_or_stamp_never_panics() {
        for value in [
            None,
            Some(""),
            Some("garbage"),
            Some("0"),
            Some("-1"),
            Some("NaN"),
            Some("inf"),
            Some("1e100"),
        ] {
            assert_eq!(pace_from(value), DEFAULT_PACE, "{value:?}");
        }
        assert_eq!(pace_from(Some("0.1")), MIN_PACE);
        assert_eq!(pace_from(Some("0.5")), MIN_PACE);
        assert_eq!(pace_from(Some("2.5")), Duration::from_millis(2500));

        let now = Duration::from_secs(100);
        assert_eq!(stamp_wait(&Stamp::Missing, now, INTERVAL), Duration::ZERO);
        // Old, recent, this instant, future, and a convertible stamp
        // far in the future: at most one interval is ever waited.
        for (bytes, wait) in [
            (&b"90.000"[..], Duration::ZERO),
            (b"95", Duration::ZERO),
            (b"98.000\n", Duration::from_secs(3)),
            (b"100", INTERVAL),
            (b"200", INTERVAL),
            (b"1000000000000000000", INTERVAL),
        ] {
            assert_eq!(
                stamp_wait(&classify_stamp(bytes), now, INTERVAL),
                wait,
                "{bytes:?}"
            );
        }
        // Exactly the cap still parses; one byte past it is untrusted.
        let capped = format!("98{}", " ".repeat(62));
        assert_eq!(capped.len(), 64);
        assert_eq!(
            stamp_wait(&classify_stamp(capped.as_bytes()), now, INTERVAL),
            Duration::from_secs(3)
        );
        let over = format!("98{}", " ".repeat(63));
        for bytes in [
            &b""[..],
            b" ",
            b"garbage",
            b"100.00x",
            b"NaN",
            b"inf",
            b"-inf",
            b"-1",
            b"1e100",
            b"\xff",
            over.as_bytes(),
        ] {
            assert_eq!(
                stamp_wait(&classify_stamp(bytes), now, INTERVAL),
                INTERVAL,
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn empty_state_values_and_unsafe_pane_ids_name_no_directory() {
        let empty = || Some(OsString::new());
        let value = |text: &str| Some(OsString::from(text));
        assert_eq!(
            pane_dir_from(
                "w1_p1",
                value("/state"),
                None,
                value("/xdg"),
                value("/home")
            ),
            PathBuf::from("/state/w1_p1")
        );
        assert_eq!(
            pane_dir_from(
                "w1_p1",
                empty(),
                Some(PathBuf::from("/test")),
                value("/xdg"),
                None
            ),
            PathBuf::from("/test/w1_p1")
        );
        assert_eq!(
            pane_dir_from("w1_p1", empty(), None, empty(), value("/home")),
            PathBuf::from("/home/.local/state/agentctl/panes/w1_p1")
        );
        assert_eq!(
            pane_dir_from("w1_p1", empty(), None, empty(), empty()),
            PathBuf::from("/tmp/agentctl/panes/w1_p1")
        );
        assert_eq!(
            pane_dir_from("w1_p1", None, None, value("/xdg"), value("/home")),
            PathBuf::from("/xdg/agentctl/panes/w1_p1")
        );

        assert_eq!(checked_leaf("w1:p1").expect("leaf"), "w1_p1");
        assert_eq!(checked_leaf("...").expect("leaf"), "...");
        for pane in ["", ".", ".."] {
            let called = Cell::new(false);
            let result = admit(pane, "sender", "msg-1", "verified", || {
                called.set(true);
                Ok(42)
            });
            assert_untyped(result, called.get(), pane);
        }
    }

    #[test]
    fn a_missing_or_untrusted_stamp_waits_once_and_is_repaired() {
        let scratch = Scratch::new();
        // Fresh state is private from the start and waits nothing.
        let dir = scratch.pane("fresh");
        let clock = Clock::at(100);
        let called = Cell::new(false);
        assert_eq!(admit_fixed(&dir, &clock, &called).expect("fresh"), 42);
        assert!(called.get());
        assert!(
            clock.sleeps.borrow().is_empty(),
            "{:?}",
            clock.sleeps.borrow()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("last-admission")).expect("stamp"),
            "100.000"
        );
        assert_eq!(mode(&dir), 0o700);
        for name in ["admission.lock", "last-admission", "admissions.jsonl"] {
            assert_eq!(mode(&dir.join(name)), 0o600, "{name}");
        }

        // Every stamp that is there but cannot prove an old start waits
        // the full interval, and a trusted one paces from its start.
        // The longer garbage also pins the repair's length: no trailing
        // bytes of it survive the new stamp.
        for (case, bytes, wait) in [
            (
                "garbage",
                &b"garbage-garbage-garbage-garbage-garbage"[..],
                INTERVAL,
            ),
            ("empty", b"", INTERVAL),
            ("nan", b"NaN", INTERVAL),
            ("huge", b"1e100", INTERVAL),
            ("negative", b"-1", INTERVAL),
            ("nonutf8", b"\xff", INTERVAL),
            ("future", b"200", INTERVAL),
            ("recent", b"98.000", Duration::from_secs(3)),
            ("old", b"90.000", Duration::ZERO),
        ] {
            let dir = scratch.pane(case);
            plant(&dir, "last-admission", bytes, 0o600);
            let clock = Clock::at(100);
            let admission = acquire_fixed(&dir, &clock).expect(case);
            let expected = if wait.is_zero() {
                Vec::new()
            } else {
                vec![wait]
            };
            assert_eq!(*clock.sleeps.borrow(), expected, "{case}");
            assert_eq!(
                std::fs::read_to_string(dir.join("last-admission")).expect("stamp"),
                format!("{:.3}", (Duration::from_secs(100) + wait).as_secs_f64()),
                "{case}"
            );
            drop(admission);
        }
        // Over the cap is untrusted without the bytes being read as one.
        let dir = scratch.pane("over-cap");
        plant(&dir, "last-admission", &b"9".repeat(4096), 0o600);
        let clock = Clock::at(100);
        drop(acquire_fixed(&dir, &clock).expect("over cap"));
        assert_eq!(*clock.sleeps.borrow(), vec![INTERVAL]);
        assert_eq!(
            std::fs::read_to_string(dir.join("last-admission")).expect("stamp"),
            "105.000"
        );

        // The layout admission itself wrote under the usual umask is
        // tightened in place, and its old stamp still paces.
        let dir = scratch.pane("legacy");
        plant(&dir, "admission.lock", b"", 0o644);
        plant(&dir, "last-admission", b"90.000", 0o644);
        plant(&dir, "admissions.jsonl", b"{\"old\":true}\n", 0o644);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("legacy dir");
        let clock = Clock::at(100);
        let called = Cell::new(false);
        assert_eq!(admit_fixed(&dir, &clock, &called).expect("legacy"), 42);
        assert!(
            clock.sleeps.borrow().is_empty(),
            "{:?}",
            clock.sleeps.borrow()
        );
        assert_eq!(mode(&dir), 0o700);
        for name in ["admission.lock", "last-admission", "admissions.jsonl"] {
            assert_eq!(mode(&dir.join(name)), 0o600, "{name}");
        }
        assert!(std::fs::read_to_string(dir.join("admissions.jsonl"))
            .expect("audit")
            .starts_with("{\"old\":true}\n"));

        // A stamp others could write proves no start, however old and
        // well-formed it reads.
        let dir = scratch.pane("writable");
        plant(&dir, "last-admission", b"90.000", 0o666);
        let clock = Clock::at(100);
        drop(acquire_fixed(&dir, &clock).expect("writable"));
        assert_eq!(*clock.sleeps.borrow(), vec![INTERVAL]);
        assert_eq!(mode(&dir.join("last-admission")), 0o600);
    }

    #[test]
    fn every_failure_before_typing_stays_untyped() {
        let scratch = Scratch::new();
        let victim = scratch.pane("victim.txt");
        std::fs::write(&victim, "VICTIM").expect("victim");
        let mut cases: Vec<(&str, PathBuf)> = Vec::new();
        let mut case = |name: &'static str, setup: &dyn Fn(&Path)| {
            let dir = scratch.pane(name);
            setup(&dir);
            cases.push((name, dir));
        };
        case("dir-link", &|dir| {
            let elsewhere = scratch.pane("elsewhere");
            std::fs::create_dir_all(&elsewhere).expect("target");
            std::os::unix::fs::symlink(&elsewhere, dir).expect("link");
        });
        case("dir-file", &|dir| std::fs::write(dir, "x").expect("file"));
        case("lock-dir", &|dir| {
            std::fs::create_dir_all(dir.join("admission.lock")).expect("lock dir");
        });
        case("lock-link", &|dir| {
            std::fs::create_dir_all(dir).expect("pane");
            std::os::unix::fs::symlink(&victim, dir.join("admission.lock")).expect("link");
        });
        case("lock-hard", &|dir| {
            let lock = plant(dir, "admission.lock", b"", 0o600);
            std::fs::hard_link(&lock, dir.join("again")).expect("hard link");
        });
        case("lock-unreadable", &|dir| {
            plant(dir, "admission.lock", b"", 0o000);
        });
        case("stamp-dir", &|dir| {
            std::fs::create_dir_all(dir.join("last-admission")).expect("stamp dir");
        });
        case("stamp-link", &|dir| {
            std::fs::create_dir_all(dir).expect("pane");
            std::os::unix::fs::symlink(&victim, dir.join("last-admission")).expect("link");
        });
        case("stamp-dangling", &|dir| {
            std::fs::create_dir_all(dir).expect("pane");
            std::os::unix::fs::symlink(dir.join("gone"), dir.join("last-admission")).expect("link");
        });
        case("stamp-hard", &|dir| {
            let stamp = plant(dir, "last-admission", b"90.000", 0o600);
            std::fs::hard_link(&stamp, dir.join("again")).expect("hard link");
        });
        case("stamp-unreadable", &|dir| {
            plant(dir, "last-admission", b"100.000", 0o000);
        });
        // A stamp that cannot be created is a refusal, not pacing the
        // next admission cannot read. The lock is already there, so the
        // stamp is the only file the read-only directory refuses.
        let readonly = scratch.pane("stamp-unwritable");
        plant(&readonly, "admission.lock", b"", 0o600);
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o500))
            .expect("read-only pane");
        cases.push(("stamp-unwritable", readonly.clone()));
        // A base that is a file can hold no pane directory.
        let base = scratch.pane("base-file");
        std::fs::write(&base, "x").expect("base");
        cases.push(("base-file", base.join("pane")));

        for (name, dir) in &cases {
            let clock = Clock::at(100);
            let called = Cell::new(false);
            assert_untyped(admit_fixed(dir, &clock, &called), called.get(), name);
            assert!(clock.sleeps.borrow().is_empty(), "{name}: paced a refusal");
        }
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o700))
            .expect("restore pane");
        assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "VICTIM");

        // Contention is the same untyped answer, in bounded time.
        let dir = scratch.pane("held");
        let clock = Clock::at(100);
        let held = acquire_fixed(&dir, &clock).expect("held");
        let called = Cell::new(false);
        assert_untyped(admit_fixed(&dir, &clock, &called), called.get(), "held");
        drop(held);
    }

    #[test]
    fn a_pipe_never_holds_the_pane_and_the_audit_stays_best_effort() {
        let scratch = Scratch::new();
        for name in ["admission.lock", "last-admission"] {
            let dir = scratch.pane(if name == "admission.lock" {
                "fifo-lock"
            } else {
                "fifo-stamp"
            });
            make_fifo(&dir.join(name));
            let (result, called) = admit_on_thread(dir);
            assert_untyped(result, called, name);
        }
        // A pipe where the audit belongs loses only the line: the typed
        // result comes back and the lock was never held on it.
        let dir = scratch.pane("fifo-audit");
        make_fifo(&dir.join("admissions.jsonl"));
        let (result, called) = admit_on_thread(dir);
        assert_eq!(result.expect("typed"), 42);
        assert!(called);

        let victim = scratch.pane("audit-victim.txt");
        std::fs::write(&victim, "VICTIM").expect("victim");
        for case in ["audit-dir", "audit-link", "audit-hard"] {
            let dir = scratch.pane(case);
            std::fs::create_dir_all(&dir).expect("pane");
            match case {
                "audit-dir" => std::fs::create_dir(dir.join("admissions.jsonl")).expect("dir"),
                "audit-link" => {
                    std::os::unix::fs::symlink(&victim, dir.join("admissions.jsonl")).expect("link")
                }
                _ => std::fs::hard_link(&victim, dir.join("admissions.jsonl")).expect("hard link"),
            }
            let clock = Clock::at(100);
            let called = Cell::new(false);
            assert_eq!(
                admit_fixed(&dir, &clock, &called).expect(case),
                42,
                "{case}"
            );
            assert!(called.get(), "{case}");
        }
        assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "VICTIM");

        // Control characters, quotes and newlines are one valid record,
        // in a sender and id here and in an error outcome below.
        let line = audit_line(Duration::from_millis(100_500), "a\u{1}b\"c", "x\ny", "café");
        let record: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
        assert_eq!(record["at"], serde_json::json!(100.5));
        assert_eq!(record["sender"], "a\u{1}b\"c");
        assert_eq!(record["id"], "x\ny");
        assert_eq!(record["outcome"], "café");
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");

        let dir = scratch.pane("audit-json");
        let clock = Clock::at(100);
        let outcome = admit_clock(&dir, &clock, "a\u{1}b", "msg-1", || {
            Err::<i32, _>(AdapterError::unavailable("pane\u{2}gone"))
        });
        assert!(outcome.is_err());
        let text = std::fs::read_to_string(dir.join("admissions.jsonl")).expect("audit");
        let record: serde_json::Value = serde_json::from_str(text.trim()).expect("valid JSON");
        assert_eq!(record["at"], serde_json::json!(100.0));
        assert_eq!(record["sender"], "a\u{1}b");
        assert_eq!(record["id"], "msg-1");
        assert_eq!(record["outcome"], "error:verified:pane\u{2}gone");
    }
}
