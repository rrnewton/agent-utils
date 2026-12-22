//! The synchronous run engine: admission, exact-commit
//! materialization, one validator run, and the terminal row.
//!
//! Responsibilities stay separate even though they ship in one
//! binary: admission (slot count, cleanup debt, disk floor, and the
//! current-main floor observed under the admission lock),
//! materialization (journal first, then a shared clone with its
//! own ref store whose commit and tree are verified), supervision (the validator in
//! its own process group with output streamed to a durable log),
//! and finalization (the result adapter, the writer-constructed
//! `run.result` event, spool-then-fan-out through the caller's
//! append path).
//!
//! Could-not-run is load-bearing: admission refusal, an
//! unprovable floor, materialization failure, checkout drift, and
//! deadline expiry write a terminal handle (`refused` or
//! `could-not-run`, exit 75) and NO ledger row — never a failure
//! row and never a pass. A run that cannot prove its floor writes
//! no qualifying row; the non-qualifying verdict it writes instead
//! is exactly that handle state.
//!
//! Engine-private state lives in a `run-engine/v1` sidecar beside
//! each handle; the public `local-ci-hub/run/v1` handle is not
//! widened. No submodule initialization happens in v1 (named in
//! the sidecar); a validator that needs submodules initializes
//! them itself inside its own checkout.
//!
//! Ownership is lock-based end to end: a per-run claim lock is
//! held from the run-id claim until the life lock takes over
//! after journaling, and the validator inherits the life-lock
//! fd, so a run is live exactly while one of those locks is
//! held. [`sweep`] reconciles whatever a crash leaves behind
//! on that basis — never a bare stored pid, and never a /proc
//! scan: identity checks read only a recorded pid's own
//! `/proc/<pid>/stat` plus the boot id.

use crate::event::RawEvent;
use crate::project_config::ProjectConfig;
use crate::pyjson::{dumps_sorted, parse, PyValue};
use crate::run_handle::{CleanupState, RunHandle, RunState, SCHEMA};
use crate::store::clear_git_env;
use crate::verdict::ADMISSION_FLOOR_CONTRACT;
use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Sidecar schema tag for engine-private run state.
pub const ENGINE_SCHEMA: &str = "local-ci-hub/run-engine/v1";

/// Environment variable naming the validator's result file,
/// spelled as the Python edition spells it.
pub const RESULT_FILE_ENV: &str = "LOCAL_CI_HUB_RESULT_FILE";

/// Environment variable carrying the classified validation scope
/// into the validator when `[validate] scope_command` is set.
pub const SCOPE_ENV: &str = "LOCAL_CI_HUB_SCOPE";

/// Environment variables passed to `[validate] scope_command`.
pub const COMMIT_ENV: &str = "LOCAL_CI_HUB_COMMIT";
/// Observed floor commit SHA passed to `[validate] scope_command`.
pub const FLOOR_SHA_ENV: &str = "LOCAL_CI_HUB_FLOOR_SHA";
/// Configured landing branch passed to `[validate] scope_command`.
pub const BRANCH_ENV: &str = "LOCAL_CI_HUB_BRANCH";
/// Requested cell name passed to `[validate] scope_command`.
pub const CELL_ENV: &str = "LOCAL_CI_HUB_CELL";

/// Environment naming the inherited life-lock fd number for a
/// detached supervisor (internal; set only by `run start`
/// when it spawns its supervisor).
pub const SUPERVISOR_LIFE_FD_ENV: &str = "LOCAL_CI_HUB_SUPERVISOR_LIFE_FD";

/// Environment naming the inherited ready-pipe write fd
/// number for a detached supervisor.
pub const SUPERVISOR_READY_FD_ENV: &str = "LOCAL_CI_HUB_SUPERVISOR_READY_FD";

/// Fixed fd the supervisor inherits the life lock on.
pub const SUPERVISOR_LIFE_FD: i32 = 100;

/// Fixed fd the supervisor inherits the ready pipe on.
pub const SUPERVISOR_READY_FD: i32 = 101;

/// Environment naming a supervisor binary override. Only
/// the separate `local-ci-hub-test-seam` bin reads it; the
/// variable is stripped from the supervisor's and the
/// validator's environment either way.
pub const SUPERVISOR_EXE_ENV: &str = "LOCAL_CI_HUB_SUPERVISOR_EXE";

/// One synchronous run request.
#[derive(Clone, Debug)]
pub struct RunRequest {
    /// Repository holding the target commit and the floor branch.
    pub source_repo: PathBuf,
    /// Requested commit (an exact id or a rev the source resolves).
    pub commit: String,
    /// Explicit run id; minted when absent.
    pub run_id: Option<String>,
    /// Cell or profile name carried on the handle (may be empty).
    pub cell: String,
    /// Whether to fetch the floor ref under the admission lock
    /// (config default when `None`).
    pub fetch_floor: Option<bool>,
}

/// What one finished `execute` call decided, for the CLI to print.
#[derive(Clone, Debug)]
pub struct RunReport {
    /// The run's id (its handle file stem).
    pub run_id: String,
    /// Terminal handle state, wire spelling (`passed`, `failed`,
    /// `could-not-run`, `refused`).
    pub state: String,
    /// Process exit code the CLI should return: 0 pass, 1 fail or
    /// an append refusal, 75 could-not-run / refused.
    pub exit_code: i32,
    /// Whether a terminal ledger row was spooled and fanned out.
    pub row_written: bool,
    /// Stable short reason for the outcome.
    pub reason: String,
    /// The materialized checkout, when one was created.
    pub checkout: Option<PathBuf>,
    /// The validator log path (retained under `run-logs/`).
    pub log: PathBuf,
}

/// One admitted run: admission (claim, slot, disk floor,
/// floor proof, journal, life lock) is complete and durable,
/// supervision (materialize, validator, terminal row) has
/// not started. Returned by [`admit`] so a detached start can
/// hand the run to a supervisor process without ever leaving
/// it unowned.
pub struct AdmittedRun {
    layout: Layout,
    handle: RunHandle,
    sidecar: serde_json::Value,
    repo_buf: PathBuf,
    target: String,
    target_tree: String,
    floor_sha: String,
    floor_tree: String,
    observed_at: String,
    fetched: bool,
    checkout: PathBuf,
    log: PathBuf,
    result_file: PathBuf,
    started_at: String,
    host: String,
    claim_file: Option<File>,
    admission_file: Option<File>,
    life_file: File,
}

impl AdmittedRun {
    /// The admitted run's id.
    pub fn run_id(&self) -> &str {
        &self.handle.run_id
    }

    /// The journaled checkout path.
    pub fn checkout_path(&self) -> &Path {
        &self.checkout
    }

    /// The validator log path.
    pub fn log_path(&self) -> &Path {
        &self.log
    }

    /// The canonicalized source repository.
    pub fn source_repo(&self) -> &Path {
        &self.repo_buf
    }

    /// Raw fd of the held life lock, for a supervisor spawn
    /// to inherit (the supervisor receives it dup'd onto
    /// [`SUPERVISOR_LIFE_FD`]).
    pub fn life_fd_raw(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.life_file.as_raw_fd()
    }

    /// The report a detached start returns once its
    /// supervisor has confirmed the handoff.
    pub fn started_report(&self) -> RunReport {
        RunReport {
            run_id: self.handle.run_id.clone(),
            state: "started".to_owned(),
            exit_code: 0,
            row_written: false,
            reason: "detached".to_owned(),
            checkout: Some(self.checkout.clone()),
            log: self.log.clone(),
        }
    }

    /// Release this process's ownership to the supervisor:
    /// the claim and admission locks go, and this copy of the
    /// life lock closes (the supervisor's inherited copy of
    /// the same open file description keeps it held).
    pub fn release_to_supervisor(self) {
        drop(self.claim_file);
        if let Some(file) = &self.admission_file {
            let _ = fs2::FileExt::unlock(file);
        }
        drop(self.admission_file);
        drop(self.life_file);
    }

    /// Terminal could-not-run for a detached start whose
    /// supervisor never confirmed: no checkout was created
    /// yet, so cleanup is already done.
    pub fn fail(mut self, reason: &str) -> Result<RunReport, String> {
        self.handle.cleanup = CleanupState::Done;
        let log = self.log.clone();
        no_row_finish(
            &self.layout,
            &mut self.handle,
            RunState::CouldNotRun,
            reason,
            None,
            log,
        )
    }

    /// Terminal could-not-run that keeps cleanup pending for
    /// sweep: the supervisor confirmed (racing the parent's
    /// backstop kill) and may have materialized, so only
    /// sweep's proofs may delete what it left.
    pub fn fail_pending(mut self, reason: &str) -> Result<RunReport, String> {
        self.handle.cleanup = CleanupState::Pending;
        let log = self.log.clone();
        no_row_finish(
            &self.layout,
            &mut self.handle,
            RunState::CouldNotRun,
            reason,
            Some(self.checkout.clone()),
            log,
        )
    }
}

/// What [`admit`] decided: the run is admitted and journaled,
/// or it already finished synchronously (refused /
/// could-not-run, no supervisor to spawn).
pub enum AdmitOutcome {
    /// Admission complete; supervision has not started.
    Admitted(Box<AdmittedRun>),
    /// A terminal report (refused or could-not-run).
    Finished(RunReport),
}

/// Days from civil date (Howard Hinnant's algorithm), for
/// formatting a UTC timestamp without a date library.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Now as an RFC 3339 UTC string with second precision.
fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Run one git command in `repo` under the sanitized environment,
/// returning trimmed stdout. `lazy_fetch` is set only for the one
/// deliberate `fetch` call; every other call must never touch the
/// network or write through a promisor.
fn git(repo: &Path, args: &[&str], lazy_fetch: bool) -> Result<String, String> {
    git_inner(repo, args, lazy_fetch, false)
}

fn git_inner(
    repo: &Path,
    args: &[&str],
    lazy_fetch: bool,
    isolate_config: bool,
) -> Result<String, String> {
    let mut command = Command::new("git");
    clear_git_env(&mut command);
    if isolate_config {
        // No global or system config at all: clearing the
        // GIT_CONFIG_* env only falls back to $HOME/.gitconfig
        // and /etc/gitconfig, whose fsmonitor/attributes/filter
        // settings must never run inside (or while creating) a
        // materialized clone. Set AFTER the clear.
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
    }
    command
        .arg("-C")
        .arg(repo)
        .arg("--no-replace-objects")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    if !lazy_fetch {
        command.env("GIT_NO_LAZY_FETCH", "1");
    }
    let out = command
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// One git call inside a materialized clone (or creating
/// one). Every such call runs config-isolated: no global or
/// system config, hooks disabled, no fsmonitor (one that
/// answers "nothing changed" could hide a validator's edits
/// from the tree-dirty proof), and no global attributes file
/// (whose filter drivers would smudge during checkout). The
/// clone's own local config was written by clone itself with
/// an empty template; these `-c` values pin the rest.
fn git_in_clone(checkout: &Path, args: &[&str]) -> Result<String, String> {
    let mut full = vec![
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.attributesFile=/dev/null",
    ];
    full.extend_from_slice(args);
    git_inner(checkout, &full, false, true)
}

/// Whether `ancestor` is an ancestor of `descendant` (merge-base).
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    let mut command = Command::new("git");
    clear_git_env(&mut command);
    command
        .arg("-C")
        .arg(repo)
        .arg("--no-replace-objects")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(command.status(), Ok(status) if status.success())
}

/// Free bytes on the filesystem holding `path` (statvfs), or 0
/// when the call fails (admission then refuses a nonzero floor).
fn free_bytes(path: &Path) -> u64 {
    let Ok(cpath) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
        return 0;
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return 0;
    }
    (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64)
}

/// Directory layout under the configured state root: handles in
/// `runs/`, engine-private per-run files in `runs-engine/`,
/// validator result files in `run-results/` (every growing
/// per-run collection in its own directory, never beside the
/// fixed admission lock at the root).
struct Layout {
    // Canonical anchor every layout path was derived from, and
    // the root retirement containment is judged against: it is
    // captured once by Layout::validated, never re-derived by
    // canonicalizing a layout path at retire time (a swapped
    // symlink would resolve both sides of that comparison).
    state_dir: PathBuf,
    state_identity: Option<(u64, u64)>,
    checkouts_identity: Option<(u64, u64)>,
    runs: PathBuf,
    engine: PathBuf,
    checkouts: PathBuf,
    logs: PathBuf,
    results: PathBuf,
    admission_lock: PathBuf,
}

/// (device, inode) identity carried by a metadata value the
/// caller already holds (an lstat in layout validation, an
/// fstat on an opened fd in the walk).
fn identity_of(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// (device, inode) identity of the directory a path resolves
/// to. Used only to compare against an identity captured at
/// layout validation time.
fn dir_identity(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_dir().then_some(identity_of(&meta))
}

impl Layout {
    fn for_state_dir(state_dir: &Path) -> Layout {
        Layout {
            state_dir: state_dir.to_path_buf(),
            state_identity: None,
            checkouts_identity: None,
            runs: state_dir.join("runs"),
            engine: state_dir.join("runs-engine"),
            checkouts: state_dir.join("run-checkouts"),
            logs: state_dir.join("run-logs"),
            results: state_dir.join("run-results"),
            admission_lock: state_dir.join("admission.lock"),
        }
    }

    /// Build a layout anchored at the canonical configured
    /// state root, refusing any layout directory that is a
    /// symlink or resolves anywhere but exactly
    /// `<canonical state>/<name>`. Sweep deletes under these
    /// directories, so a symlinked `run-checkouts` must never
    /// be able to point retirement at an unrelated tree.
    fn validated(state_dir: &Path, create: bool) -> Result<Layout, String> {
        if create {
            std::fs::create_dir_all(state_dir)
                .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
        }
        let canonical_state = state_dir
            .canonicalize()
            .map_err(|e| format!("cannot resolve state dir {}: {e}", state_dir.display()))?;
        if !canonical_state.is_dir() {
            return Err(format!(
                "state dir {} is not a directory",
                state_dir.display()
            ));
        }
        let mut layout = Self::for_state_dir(&canonical_state);
        layout.state_identity = dir_identity(&canonical_state);
        for (name, dir) in [
            ("runs", &layout.runs),
            ("runs-engine", &layout.engine),
            ("run-checkouts", &layout.checkouts),
            ("run-logs", &layout.logs),
            ("run-results", &layout.results),
        ] {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(format!(
                        "state layout directory {} is not a plain directory",
                        dir.display()
                    ));
                }
                Ok(meta) => {
                    let canonical = dir
                        .canonicalize()
                        .map_err(|e| format!("cannot resolve {}: {e}", dir.display()))?;
                    if canonical != canonical_state.join(name) {
                        return Err(format!(
                            "state layout directory {} escapes the state root",
                            dir.display()
                        ));
                    }
                    if name == "run-checkouts" {
                        // The lstat meta already held, not a
                        // second symlink-following metadata().
                        layout.checkouts_identity = Some(identity_of(&meta));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
                    // create_dir_all is idempotent when a
                    // concurrent sweep/start creates the same
                    // layout directory first; the canonical and
                    // symlink checks below still refuse anything
                    // that is not the expected plain directory.
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                    let canonical = dir
                        .canonicalize()
                        .map_err(|e| format!("cannot resolve {}: {e}", dir.display()))?;
                    if canonical != canonical_state.join(name) {
                        return Err(format!(
                            "state layout directory {} escapes the state root",
                            dir.display()
                        ));
                    }
                    if name == "run-checkouts" {
                        // Freshly created: take the identity
                        // from an lstat of the new directory.
                        let meta = std::fs::symlink_metadata(dir)
                            .map_err(|e| format!("cannot stat {}: {e}", dir.display()))?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(format!(
                                "state layout directory {} is not a plain directory",
                                dir.display()
                            ));
                        }
                        layout.checkouts_identity = Some(identity_of(&meta));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot stat {}: {e}", dir.display())),
            }
        }
        Ok(layout)
    }

    fn open(state_dir: &Path) -> Result<Layout, String> {
        Self::validated(state_dir, true)
    }
}

/// Write `text` durably at `path` (temp file, fsync, rename).
/// The temp name is unique (pid, nanoseconds and a per-process
/// sequence) but not a secret: the safety is `create_new` with
/// `O_NOFOLLOW`, so a planted FIFO or symlink at any temp name
/// can neither block the writer nor receive its bytes. The
/// temp is removed on any error after creation; a crash
/// between create and rename can still leave a `.tmp-*` file
/// behind for an operator to clean up.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("tmp-{}-{nanos:x}-{sequence:x}", std::process::id()));
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot rename {}: {e}", tmp.display())
    })
}

/// Open a path only if it is a regular file, without following
/// a final symlink and without blocking on a FIFO or device.
fn open_regular_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Read a regular file with a byte cap. Every reader that acts
/// while holding the admission lock goes through here, so a
/// planted FIFO can neither hang admission nor make it allocate
/// without bound.
fn read_regular_file_to_string(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::Read;
    let file = open_regular_file(path)?;
    if file.metadata()?.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size cap",
        ));
    }
    let mut text = String::new();
    file.take(max_bytes + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size cap",
        ));
    }
    Ok(text)
}

const MAX_STATE_JSON_BYTES: u64 = 1024 * 1024;

/// Persist one handle under `runs/<run_id>.json`.
fn write_handle(layout: &Layout, handle: &RunHandle) -> Result<(), String> {
    let text = serde_json::to_string_pretty(handle).map_err(|e| format!("handle: {e}"))?;
    write_atomic(&layout.runs.join(format!("{}.json", handle.run_id)), &text)
}

/// Persist one engine sidecar under `runs-engine/<run_id>.json`.
fn write_sidecar(layout: &Layout, run_id: &str, sidecar: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(sidecar).map_err(|e| format!("sidecar: {e}"))?;
    write_atomic(&layout.engine.join(format!("{run_id}.json")), &text)
}

/// Read one engine sidecar, when it exists and parses as an object.
fn read_sidecar(layout: &Layout, run_id: &str) -> Option<serde_json::Value> {
    let text = read_regular_file_to_string(
        &layout.engine.join(format!("{run_id}.json")),
        MAX_STATE_JSON_BYTES,
    )
    .ok()?;
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value @ serde_json::Value::Object(_)) => Some(value),
        _ => None,
    }
}

/// Set one top-level sidecar field and persist the sidecar.
fn set_sidecar_field(
    layout: &Layout,
    run_id: &str,
    sidecar: &mut serde_json::Value,
    key: &str,
    value: serde_json::Value,
) -> Result<(), String> {
    match sidecar {
        serde_json::Value::Object(fields) => {
            fields.insert(key.to_owned(), value);
        }
        _ => return Err("sidecar is not an object".to_owned()),
    }
    write_sidecar(layout, run_id, sidecar)
}

/// Whether a regular lock file is held (liveness is lock
/// ownership, never a bare stored pid). The nonblocking open
/// means a FIFO or other special file planted at a lock path is
/// reported unheld instead of hanging the probe.
fn lock_held(path: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let Ok(file) = options.open(path) else {
        return false;
    };
    if !file.metadata().map(|meta| meta.is_file()).unwrap_or(false) {
        return false;
    }
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

fn is_terminal(state: RunState) -> bool {
    matches!(
        state,
        RunState::Passed
            | RunState::Failed
            | RunState::CouldNotRun
            | RunState::Refused
            | RunState::Finished
            | RunState::Stopped
            | RunState::Stale
    )
}

/// Open a lock file without following a final symlink: a
/// planted symlink at a lock path must fail closed instead of
/// locking (or being locked as) some other file.
fn open_lock_file(path: &Path, create: bool) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    options.open(path)
}

/// Engine-private directory belonging to a handles directory:
/// the sibling `runs-engine/` for the standard `<state>/runs`
/// layout. Reading lock ownership never enumerates processes.
pub fn engine_dir_for_runs_dir(runs_dir: &Path) -> PathBuf {
    match runs_dir.parent() {
        Some(parent) if runs_dir.file_name().and_then(|name| name.to_str()) == Some("runs") => {
            parent.join("runs-engine")
        }
        _ => runs_dir.join("runs-engine"),
    }
}

fn claim_lock_path(engine_dir: &Path, run_id: &str) -> PathBuf {
    engine_dir.join(format!("{run_id}.claim.lock"))
}

fn life_lock_path(engine_dir: &Path, run_id: &str) -> PathBuf {
    engine_dir.join(format!("{run_id}.lock"))
}

fn ownership_lock_held(layout: &Layout, run_id: &str) -> bool {
    lock_held(&claim_lock_path(&layout.engine, run_id))
        || lock_held(&life_lock_path(&layout.engine, run_id))
}

/// Admission-lock guard for external liveness probes. Holding
/// it closes the race where a probe's own try-lock lands
/// between a start creating a claim/life lock file and locking
/// it: starts create those files only under this same lock.
pub struct LivenessProbe {
    _admission: Option<File>,
}

fn state_dir_for_runs_dir(runs_dir: &Path) -> &Path {
    if runs_dir.file_name().and_then(|name| name.to_str()) == Some("runs") {
        runs_dir.parent().unwrap_or(runs_dir)
    } else {
        runs_dir
    }
}

/// Whether a cleanup-pending run is debt an operator must
/// resolve rather than ordinary admission debt: its verdict is
/// unknown (row-appending) or its checkout is a kept gitless /
/// unknown-kind leftover. Kept kinds are reported separately
/// (list/status `needs_operator`) and do NOT count toward
/// `cleanup_pending_max`, so enough of them can never refuse
/// every admission forever; `run sweep --resolve` is the
/// operator path for the unknown-verdict kind.
fn kept_needs_operator(layout: &Layout, handle: &RunHandle) -> bool {
    if handle.cleanup != CleanupState::Pending {
        return false;
    }
    let Some(sidecar) = read_sidecar(layout, &handle.run_id) else {
        return false;
    };
    if sidecar.get("phase").and_then(|p| p.as_str()) == Some("row-appending") {
        return true;
    }
    matches!(
        sidecar
            .get("sweep")
            .and_then(|s| s.get("kept_reason"))
            .and_then(|r| r.as_str()),
        Some(reason)
            if reason == "checkout-gitless-leftover"
                || reason.starts_with("checkout-gitless-leftover: ")
                || matches!(reason, "checkout-kind-unknown" | "row-append-unknown")
    )
}

/// Whether `run list`/`run status` should flag this handle as
/// kept-needs-operator (see [`kept_needs_operator`]).
pub fn needs_operator(runs_dir: &Path, handle: &RunHandle) -> bool {
    if !valid_run_id(&handle.run_id) || handle.cleanup != CleanupState::Pending {
        return false;
    }
    let layout = Layout::for_state_dir(state_dir_for_runs_dir(runs_dir));
    kept_needs_operator(&layout, handle)
}

/// Lock the admission file beside a handles directory, when it
/// already exists, for a consistent liveness snapshot. A
/// missing lock file is not created: listing stays read-only.
pub fn lock_liveness_probe(runs_dir: &Path) -> LivenessProbe {
    let state_dir = state_dir_for_runs_dir(runs_dir);
    let admission = open_lock_file(&state_dir.join("admission.lock"), false)
        .ok()
        .and_then(|file| file.lock_exclusive().ok().map(|()| file));
    LivenessProbe {
        _admission: admission,
    }
}

/// Lock-ownership liveness for one handle: `terminal` for a
/// terminal verdict, `live` while a claim or life lock is held,
/// `orphaned` for a non-terminal run nobody owns, and `invalid`
/// for a run id that cannot name engine files. The caller holds
/// a [`LivenessProbe`] for the whole listing. This reads only
/// the two recorded lock paths; it never scans /proc.
pub fn liveness(runs_dir: &Path, handle: &RunHandle, _probe: &LivenessProbe) -> &'static str {
    if !valid_run_id(&handle.run_id) {
        return "invalid";
    }
    if is_terminal(handle.state) {
        return "terminal";
    }
    let engine_dir = engine_dir_for_runs_dir(runs_dir);
    if lock_held(&claim_lock_path(&engine_dir, &handle.run_id))
        || lock_held(&life_lock_path(&engine_dir, &handle.run_id))
    {
        "live"
    } else {
        "orphaned"
    }
}

/// (live runs, cleanup-pending runs) over the retained handles.
/// A non-terminal handle counts as live only while its claim or
/// life lock is held by the executing process. The run being
/// admitted excludes itself by id: it already holds its claim
/// lock when admission counts, and must not consume its own
/// slot. Separate opens conflict even inside one process, and
/// filesystems that emulate flock (NFS) make probing our own
/// lock unreliable in the other direction, so identity is the
/// only sound self-test.
fn count_runs(layout: &Layout, exclude_run_id: Option<&str>) -> (u32, u32) {
    let (mut live, mut pending) = (0u32, 0u32);
    let Ok(entries) = std::fs::read_dir(&layout.runs) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = read_regular_file_to_string(&path, MAX_STATE_JSON_BYTES) else {
            continue;
        };
        let Ok(handle) = serde_json::from_str::<RunHandle>(&text) else {
            continue;
        };
        // Never let JSON content name lock paths: the id must be
        // a valid run id and the very file it was read from.
        let stem = path.file_stem().and_then(|name| name.to_str());
        if !valid_run_id(&handle.run_id) || stem != Some(handle.run_id.as_str()) {
            continue;
        }
        if exclude_run_id == Some(handle.run_id.as_str()) {
            continue;
        }
        if handle.cleanup == CleanupState::Pending && !kept_needs_operator(layout, &handle) {
            pending += 1;
        }
        let non_terminal = matches!(
            handle.state,
            RunState::Admitted
                | RunState::Materializing
                | RunState::Running
                | RunState::Extracting
                | RunState::Recording
        );
        if non_terminal && ownership_lock_held(layout, &handle.run_id) {
            live += 1;
        }
    }
    (live, pending)
}

/// One node count from a validator result value: an integer, or a
/// list whose length is the count. Mirrors the Python adapter.
fn adapt_count(value: Option<&PyValue>) -> Option<i64> {
    match value {
        Some(PyValue::Int(text)) => text.parse::<i64>().ok(),
        Some(PyValue::Array(items)) => Some(items.len() as i64),
        _ => None,
    }
}

/// Map one validator result object to receipt record fields.
/// Unknown or malformed values are dropped, never invented: a
/// missing total stays missing. Mirrors `result_adapter.adapt`.
pub fn adapt_result(raw: &PyValue) -> Vec<(String, PyValue)> {
    let mut out: Vec<(String, PyValue)> = Vec::new();
    let totals = raw.get("test_results");
    let nested = totals.and_then(|t| t.get("totals"));
    for name in [
        "executed_tests",
        "passed_tests",
        "filtered_tests",
        "failures",
        "gates_run",
        "gates_expected",
        "intentional_skipped_nodes",
    ] {
        let mut value = adapt_count(raw.get(name));
        if value.is_none() || matches!(value, Some(v) if v < 0) {
            value = adapt_count(nested.and_then(|n| n.get(name)));
        }
        if let Some(v) = value.filter(|v| *v >= 0) {
            out.push((name.to_owned(), PyValue::Int(v.to_string())));
        }
    }
    for name in ["profile", "selection_mode", "release_builder"] {
        if let Some(PyValue::Str(text)) = raw.get(name) {
            if !text.is_empty() {
                out.push((name.to_owned(), PyValue::Str(text.clone())));
            }
        }
    }
    // Verbatim objects are size-capped: an oversized blob is
    // dropped, never copied wholesale into a ledger row.
    const MAX_ADAPTED_BYTES: usize = 256 * 1024;
    for name in ["e2e_payload", "coverage", "cell_results"] {
        if let Some(obj @ PyValue::Object(_)) = raw.get(name) {
            if dumps_sorted(obj).len() <= MAX_ADAPTED_BYTES {
                out.push((name.to_owned(), obj.clone()));
            }
        }
    }
    let gaps = raw
        .get("known_gaps")
        .or_else(|| nested.and_then(|n| n.get("known_gaps")));
    if let Some(PyValue::Array(items)) = gaps {
        if items.iter().all(|i| matches!(i, PyValue::Str(_))) {
            out.push(("known_gaps".to_owned(), PyValue::Array(items.clone())));
        }
    }
    if let Some(PyValue::Array(items)) = raw.get("gates") {
        let gates = PyValue::Array(items.clone());
        if dumps_sorted(&gates).len() <= MAX_ADAPTED_BYTES {
            out.push(("gates".to_owned(), gates));
        }
    }
    out
}

/// Deepest bracket nesting in a JSON text (strings and escapes
/// honoured), so a hostile result file cannot drive the
/// recursive parser past its stack before we ever call it.
pub fn json_bracket_depth(text: &str) -> usize {
    let (mut depth, mut deepest, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for byte in text.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// Adapt a validator-written result file, or no fields when the
/// file is absent or unreadable (counts unknown, never invented).
/// The file is validator-controlled, so the read is defensive:
/// no-follow, regular file only, a 16 MiB cap, and a bracket
/// depth ceiling checked before the recursive parser runs.
fn adapt_result_file(path: &Path) -> Vec<(String, PyValue)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    const MAX_RESULT_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_RESULT_DEPTH: usize = 128;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let Ok(file) = options.open(path) else {
        return Vec::new();
    };
    let Ok(metadata) = file.metadata() else {
        return Vec::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_RESULT_BYTES {
        return Vec::new();
    }
    let mut text = String::new();
    if file
        .take(MAX_RESULT_BYTES + 1)
        .read_to_string(&mut text)
        .is_err()
        || text.len() as u64 > MAX_RESULT_BYTES
        || json_bracket_depth(&text) > MAX_RESULT_DEPTH
    {
        return Vec::new();
    }
    match parse(&text) {
        Ok(value @ PyValue::Object(_)) => adapt_result(&value),
        _ => Vec::new(),
    }
}

/// Short host name for row and envelope routing (no domain).
fn short_hostname() -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_else(|_| std::env::var("HOSTNAME").unwrap_or_default());
    let short = raw.trim().split('.').next().unwrap_or("").to_owned();
    if short.is_empty() {
        "unknown".to_owned()
    } else {
        short
    }
}

/// Set `key` on an object under construction (last write wins).
fn obj_set(pairs: &mut Vec<(String, PyValue)>, key: &str, value: PyValue) {
    pairs.retain(|(name, _)| name != key);
    pairs.push((key.to_owned(), value));
}

fn s(text: &str) -> PyValue {
    PyValue::Str(text.to_owned())
}

/// The writer-constructed terminal `run.result` event: envelope
/// fields plus the folded row under `legacy_row`, with `profile`
/// and `selection_mode` always present at BOTH levels so no
/// reader has to restore the row to filter scope. The floor is
/// the row's base evidence (`base_sha`/`base_tree`) and is also
/// bound as evaluated `admission_floor_evidence`.
#[allow(clippy::too_many_arguments)]
fn build_event(
    project: &ProjectConfig,
    run_id: &str,
    commit: &str,
    tree: &str,
    floor_sha: &str,
    floor_tree: &str,
    observed_at: &str,
    fetched: bool,
    started_at: &str,
    finished_at: &str,
    host: &str,
    passed: bool,
    tree_dirty: bool,
    real_seconds: f64,
    adapted: Vec<(String, PyValue)>,
) -> Result<RawEvent, String> {
    let evidence = PyValue::Object(vec![
        ("contract".to_owned(), s(ADMISSION_FLOOR_CONTRACT)),
        ("kind".to_owned(), s("current-main")),
        ("target_sha".to_owned(), s(commit)),
        ("target_tree".to_owned(), s(tree)),
        ("floor_sha".to_owned(), s(floor_sha)),
        ("floor_tree".to_owned(), s(floor_tree)),
        ("observed_main_sha".to_owned(), s(floor_sha)),
        ("observed_at".to_owned(), s(observed_at)),
        ("run_id".to_owned(), s(run_id)),
        ("fetched".to_owned(), PyValue::Bool(fetched)),
    ]);
    let mut row: Vec<(String, PyValue)> = vec![
        ("schema_version".to_owned(), PyValue::Int("6".into())),
        ("producer".to_owned(), s(&project.producer)),
        ("record_id".to_owned(), s(&format!("rec-{run_id}"))),
        ("run_id".to_owned(), s(run_id)),
        ("commit".to_owned(), s(commit)),
        ("tree".to_owned(), s(tree)),
        ("base_sha".to_owned(), s(floor_sha)),
        ("base_tree".to_owned(), s(floor_tree)),
        ("commit_anchored".to_owned(), PyValue::Bool(true)),
        ("tree_dirty".to_owned(), PyValue::Bool(tree_dirty)),
        ("admission".to_owned(), s("host-limits-live")),
        ("admission_floor_evidence".to_owned(), evidence),
        ("log_identity".to_owned(), s(&format!("{run_id}.log"))),
        ("host".to_owned(), s(host)),
        ("started_at".to_owned(), s(started_at)),
        ("finished_at".to_owned(), s(finished_at)),
        ("result".to_owned(), s(if passed { "pass" } else { "fail" })),
        ("real_seconds".to_owned(), PyValue::Float(real_seconds)),
        ("profile".to_owned(), s("full")),
        ("selection_mode".to_owned(), s("full")),
    ];
    if let Some(repo) = &project.repo {
        obj_set(&mut row, "repo", s(repo));
    }
    // Adapted fields override the engine defaults, as in the
    // Python runner; cell_results merges over its identity pair.
    let mut cells: Vec<(String, PyValue)> = vec![
        ("run_id".to_owned(), s(run_id)),
        ("commit".to_owned(), s(commit)),
    ];
    for (key, value) in adapted {
        if key == "cell_results" {
            if let PyValue::Object(pairs) = value {
                for (k, v) in pairs {
                    obj_set(&mut cells, &k, v);
                }
            }
        } else {
            obj_set(&mut row, &key, value);
        }
    }
    // The cell block's identity is the engine's, never the
    // validator's: an adapted cell_results cannot rebind the
    // row to a different run or commit.
    obj_set(&mut cells, "run_id", s(run_id));
    obj_set(&mut cells, "commit", s(commit));
    obj_set(&mut row, "cell_results", PyValue::Object(cells));
    let row_value = PyValue::Object(row);
    let scope = |key: &str| {
        row_value
            .get(key)
            .and_then(PyValue::as_str)
            .unwrap_or("")
            .to_owned()
    };
    // The event id is host-namespaced: an explicit --run-id is
    // only unique per host, and two bodies under one event_id on
    // a shared ledger would refuse the whole read union. The
    // run_id field inside stays the bare run id.
    let event = PyValue::Object(vec![
        ("schema".to_owned(), s(crate::event::SCHEMA)),
        ("event_id".to_owned(), s(&format!("{run_id}@{host}"))),
        ("event_type".to_owned(), s("run.result")),
        ("emitted_at".to_owned(), s(finished_at)),
        ("team".to_owned(), s(&project.team)),
        ("host".to_owned(), s(host)),
        ("run_id".to_owned(), s(run_id)),
        (
            "producer".to_owned(),
            PyValue::Object(vec![
                ("source".to_owned(), s("observed")),
                ("tool".to_owned(), s(&project.producer)),
                ("tool_version".to_owned(), s(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
        ("commit".to_owned(), s(commit)),
        (
            "outcome".to_owned(),
            s(if passed { "pass" } else { "fail" }),
        ),
        ("profile".to_owned(), s(&scope("profile"))),
        ("selection_mode".to_owned(), s(&scope("selection_mode"))),
        ("legacy_row".to_owned(), row_value),
    ]);
    let line = dumps_sorted(&event);
    let raw = crate::event::parse_line(&line).map_err(|e| format!("constructed event: {e}"))?;
    let codes = crate::event::event_codes(&raw);
    if !codes.is_empty() {
        return Err(format!("constructed event violates [{}]", codes.join(", ")));
    }
    Ok(raw)
}

/// Whether a run id is one safe path segment. Dots are refused:
/// an id like `x.engine` would name a file that handle readers
/// must not have to distinguish from engine-private files, and
/// reserved stems would collide with fixed state names.
fn valid_run_id(text: &str) -> bool {
    !text.is_empty()
        && text != "admission"
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Mint a run id unique across hosts and pid namespaces:
/// seconds, sanitized short host, pid, and random hex.
fn mint_run_id() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let host: String = short_hostname()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    let mut random = [0u8; 6];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut random))
        .is_ok();
    if !filled {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        random.copy_from_slice(&(nanos as u64 ^ u64::from(std::process::id())).to_le_bytes()[..6]);
    }
    let rand_hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("run-{secs}-{host}-{}-{rand_hex}", std::process::id())
}

/// Process group of the live validator child, for the signal
/// handler; -1 when no child is running.
static CHILD_PGID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// On SIGINT/SIGTERM/SIGHUP the engine must not orphan its
/// validator: kill the child's whole group, then re-raise with
/// the default disposition so the exit status stays honest.
extern "C" fn kill_child_group_on_signal(sig: libc::c_int) {
    let pgid = CHILD_PGID.load(std::sync::atomic::Ordering::SeqCst);
    if pgid > 0 {
        // SAFETY: killpg on our own child's group; signal-safe.
        unsafe { libc::killpg(pgid, libc::SIGKILL) };
    }
    // SAFETY: restoring the default handler and re-raising.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Install the group-kill handler for the stopping signals.
/// An inherited `SIG_IGN` (nohup, a background job) stays
/// ignored: the guard replaces dispositions, never un-ignores.
fn install_signal_guard() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: plain handler registration for this process.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut old) == 0
                && old.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            libc::signal(
                sig,
                kill_child_group_on_signal as extern "C" fn(libc::c_int) as usize
                    as libc::sighandler_t,
            )
        };
    }
}

/// The stopping-signal set, for masking around spawn.
fn stopping_signal_set() -> libc::sigset_t {
    // SAFETY: plain sigset construction.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        set
    }
}

/// This boot's id, from its single well-known file (never a scan).
fn boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// This process's pid-namespace inode, from its own namespace
/// link (`pid:[<inode>]`). Pids are only comparable inside one
/// namespace: a reader in another namespace would read every
/// recorded identity as dead (or worse, as a stranger), so a
/// recorded namespace that differs is unproven, never dead.
fn pid_namespace() -> Option<u64> {
    let target = std::fs::read_link("/proc/self/ns/pid").ok()?;
    let text = target.to_str()?;
    text.strip_prefix("pid:[")?.strip_suffix(']')?.parse().ok()
}

/// Start ticks for one recorded pid, from only that pid's own
/// /proc/<pid>/stat (field 22). Identity checks read exactly the
/// pids the engine itself recorded; /proc is never enumerated.
fn process_start_ticks(pid: libc::pid_t) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = text.rsplit_once(')')?.1;
    // Tokens after comm start at field 3 (state); field 22 is
    // therefore token index 19.
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

/// Boot id + start ticks naming one recorded validator group
/// leader (its pgid is its pid, by process_group(0)).
fn validator_identity(pgid: libc::pid_t) -> Option<serde_json::Value> {
    Some(serde_json::json!({
        "pgid": pgid,
        "start_ticks": process_start_ticks(pgid)?,
        "boot_id": boot_id()?,
        "pid_ns": pid_namespace()?,
    }))
}

/// Boot id + start ticks naming this supervisor process.
fn supervisor_identity() -> Option<serde_json::Value> {
    let pid = std::process::id() as libc::pid_t;
    Some(serde_json::json!({
        "pid": pid,
        "start_ticks": process_start_ticks(pid)?,
        "boot_id": boot_id()?,
        "pid_ns": pid_namespace()?,
    }))
}

/// Whether one recorded process identity (a pid under
/// `pid_key`, with start ticks, boot id, and pid namespace)
/// still names a process that EXISTS — zombie included: a
/// zombie leader still pins its process group, so it stays a
/// valid group-kill target. `None` means the recorded
/// identity is malformed (or this reader's boot/namespace
/// cannot be established) and presence is unproven. Reads
/// only that recorded pid's stat file and this process's own
/// namespace link — never a /proc enumeration.
fn recorded_identity_present(identity: &serde_json::Value, pid_key: &str) -> Option<bool> {
    let pid = identity.get(pid_key)?.as_i64()?;
    let pid = libc::pid_t::try_from(pid).ok()?;
    let ticks = identity.get("start_ticks")?.as_u64()?;
    let recorded_boot = identity.get("boot_id")?.as_str()?;
    match boot_id() {
        Some(current) if current != recorded_boot => return Some(false),
        Some(_) => {}
        None => return None,
    }
    if let Some(recorded_ns) = identity.get("pid_ns") {
        match (recorded_ns.as_u64(), pid_namespace()) {
            (Some(recorded), Some(current)) if recorded == current => {}
            (Some(_), Some(_)) => return None,
            _ => return None,
        }
    }
    match process_start_ticks(pid) {
        Some(current) => Some(current == ticks),
        None => Some(false),
    }
}

/// Whether one recorded process identity is still the LIVE
/// process: present, and not a zombie. A zombie still has a
/// stat file with its start ticks but is dead: its fds are
/// closed (the life lock already reads free) and it will
/// never run again. Counting it live would stall sweep until
/// its adoptive parent reaps it, which under load can lag
/// the lock by seconds.
fn recorded_identity_alive(identity: &serde_json::Value, pid_key: &str) -> Option<bool> {
    match recorded_identity_present(identity, pid_key) {
        Some(true) => {
            let pid = libc::pid_t::try_from(identity.get(pid_key)?.as_i64()?).ok()?;
            Some(!process_is_zombie(pid))
        }
        other => other,
    }
}

/// Whether the recorded pid currently sits in zombie (or
/// dead) state in its own stat file. An unreadable stat is
/// not a zombie; the start-ticks comparison decides.
fn process_is_zombie(pid: libc::pid_t) -> bool {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(after_comm) = text.rsplit_once(')').map(|parts| parts.1) else {
        return false;
    };
    matches!(after_comm.split_whitespace().next(), Some("Z" | "X" | "x"))
}

/// Whether the recorded validator is still live.
fn recorded_validator_alive(sidecar: &serde_json::Value) -> Option<bool> {
    recorded_identity_alive(sidecar.get("validator")?, "pgid")
}

/// Whether the recorded detached supervisor is still live.
fn recorded_supervisor_alive(sidecar: &serde_json::Value) -> Option<bool> {
    recorded_identity_alive(sidecar.get("supervisor")?, "pid")
}

// A pidfd pins the process it was opened for: the number
// can be reused by a stranger afterwards without the fd
// ever naming it, which is what makes check-then-signal
// race-free. Syscall numbers come from libc, never literals.
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = libc::SYS_pidfd_send_signal;
const SYS_PIDFD_OPEN: libc::c_long = libc::SYS_pidfd_open;
/// pidfd_send_signal flag: signal the whole process group.
/// Kernels older than 6.9 refuse it with EINVAL; the caller
/// treats that as an escalation failure, never as success.
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// A kill target pinned by pidfd: the fd names exactly the
/// process whose identity was verified after the open, no
/// matter what the numeric pid names by signal time.
struct VerifiedPid {
    fd: std::os::unix::io::OwnedFd,
}

/// Outcome of resolving one recorded identity to a kill
/// target.
enum KillTarget {
    /// Pinned and identity-verified; safe to signal.
    Pinned(VerifiedPid),
    /// The recorded process is provably gone (or never was
    /// this pid); nothing to signal.
    Gone,
    /// The identity cannot be judged; signal nothing.
    Unproven,
}

/// Open a pidfd for one recorded identity and verify it AFTER
/// the open. Guards first: a recorded pid of 1 or below, this
/// process itself, or this process's own group is never a
/// target (a corrupt or hostile sidecar must not talk stop
/// into signaling init or itself). `group` selects which
/// self-guard applies (group leaders are compared to our
/// pgid, single pids to our pid).
fn pidfd_target(identity: &serde_json::Value, pid_key: &str, group: bool) -> KillTarget {
    use std::os::unix::io::{FromRawFd, OwnedFd};
    let Some(pid) = recorded_pid(identity, pid_key) else {
        return KillTarget::Unproven;
    };
    // SAFETY: getpid/getpgrp are plain queries.
    let (me, my_group) = unsafe { (libc::getpid(), libc::getpgrp()) };
    if pid <= 1 || pid == me || (group && pid == my_group) {
        return KillTarget::Unproven;
    }
    // SAFETY: pidfd_open on a numeric pid; the result is
    // checked before the fd is owned.
    let raw = unsafe { libc::syscall(SYS_PIDFD_OPEN, pid, 0 as libc::c_uint) };
    if raw < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => KillTarget::Gone,
            _ => KillTarget::Unproven,
        };
    }
    // SAFETY: raw is a fresh pidfd owned by this call.
    let fd = unsafe { OwnedFd::from_raw_fd(raw as libc::c_int) };
    match recorded_identity_present(identity, pid_key) {
        Some(true) => KillTarget::Pinned(VerifiedPid { fd }),
        Some(false) => KillTarget::Gone,
        None => KillTarget::Unproven,
    }
}

/// Map one pidfd_send_signal result to stop's verdict: 0 and
/// ESRCH (already gone) are success; anything else (EINVAL
/// for the group flag on a pre-6.9 kernel, EPERM, ...) is a
/// failure the caller must journal and refuse on, never a
/// silently skipped kill.
fn pidfd_kill_result(raw: libc::c_long, errno: Option<i32>) -> Result<(), i32> {
    if raw == 0 || errno == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(errno.unwrap_or(libc::EIO))
    }
}

/// SIGKILL one pinned target, or its whole process group.
fn pidfd_kill(target: &VerifiedPid, group: bool) -> Result<(), i32> {
    use std::os::unix::io::AsRawFd;
    let flags = if group { PIDFD_SIGNAL_PROCESS_GROUP } else { 0 };
    // SAFETY: pidfd_send_signal on our own pinned fd with a
    // null siginfo (kernel fills si_pid/si_uid).
    let raw = unsafe {
        libc::syscall(
            SYS_PIDFD_SEND_SIGNAL,
            target.fd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            flags,
        )
    };
    let errno = if raw < 0 {
        std::io::Error::last_os_error().raw_os_error()
    } else {
        None
    };
    pidfd_kill_result(raw, errno)
}

/// What a non-reaping peek at the validator leader found.
enum Peek {
    /// Still running (or the peek was interrupted; retry).
    Running,
    /// Exited and still a zombie: safe to kill the group, then reap.
    Exited,
    /// waitid itself failed for a reason other than interruption
    /// (e.g. ECHILD after an inherited SIGCHLD SIG_IGN auto-reaped
    /// the child — execute() resets that disposition, so this is
    /// a belt-and-suspenders wait failure, never a spin).
    Failed,
}

/// Peek at `pid` WITHOUT reaping it: waitid with WNOWAIT leaves
/// the zombie in place, so its pid (and process group) cannot be
/// recycled before the group kill that follows.
fn peek_exited(pid: libc::pid_t) -> Peek {
    // SAFETY: waitid on our own child with a zeroed siginfo.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
        {
            if info.si_signo == libc::SIGCHLD {
                Peek::Exited
            } else {
                Peek::Running
            }
        } else if *libc::__errno_location() == libc::EINTR {
            Peek::Running
        } else {
            Peek::Failed
        }
    }
}

/// Kills the validator's process group while armed, so no exit
/// path (error, panic unwind, early return) leaves the group
/// running under a checkout that is about to be removed. The
/// guard is armed only until the leader is reaped: once reaped,
/// its pgid may be recycled by an unrelated process, and a late
/// killpg would hit that stranger — so the wait loop kills once
/// (leader still an un-reaped zombie), disarms, and only then
/// reaps. A grandchild that calls `setsid` escapes a
/// process-group kill by design; only a cgroup would close
/// that, and so would a `SIGKILL` of the engine itself — both
/// are named limits of this slice.
struct GroupGuard {
    pgid: libc::pid_t,
    armed: bool,
}

impl GroupGuard {
    fn new(pgid: libc::pid_t) -> Self {
        GroupGuard { pgid, armed: true }
    }

    /// Stand down without killing: the pgid stops naming our
    /// group for the signal handler, and Drop becomes a no-op.
    fn disarm(&mut self) {
        CHILD_PGID.store(-1, std::sync::atomic::Ordering::SeqCst);
        self.armed = false;
    }

    /// Kill the group once and disarm: after this the leader may
    /// be reaped, and neither Drop nor the signal handler (via
    /// CHILD_PGID) can ever signal this pgid again.
    fn kill_and_disarm(&mut self) {
        if self.armed {
            // SAFETY: pgid is our own child's not-yet-reaped
            // group; ESRCH is fine.
            unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
            self.disarm();
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        // Only an armed guard kills: its leader was never reaped
        // through the wait loop (error or unwind path), so the
        // pgid still names our own group.
        self.kill_and_disarm();
    }
}

/// One run's sweep outcome, for `run sweep` output.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SweepEntry {
    /// The run this entry names.
    pub run_id: String,
    /// What sweep did (or, in dry-run, would do): `live`,
    /// `terminal`, `terminalized-orphan`, `preserved-row-appended`,
    /// `retired-checkout`, `kept-pending`, `skipped`, each
    /// `would-…` in dry-run.
    pub action: String,
    /// Stable short reason for the action.
    pub reason: String,
}

/// What one `run sweep` pass found and did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SweepReport {
    /// Whether this was a dry run (no writes, no deletes).
    pub dry_run: bool,
    /// Handle files scanned.
    pub scanned: usize,
    /// Runs left running under a live owner.
    pub live: usize,
    /// Orphans moved to a terminal verdict in this pass.
    pub terminalized: usize,
    /// Checkouts retired in this pass.
    pub retired: usize,
    /// Runs still carrying cleanup debt afterwards.
    pub kept_pending: usize,
    /// Entries skipped as unreadable or identity-mismatched.
    pub skipped: usize,
    /// Per-run outcomes, oldest journaled debt first.
    pub entries: Vec<SweepEntry>,
    /// Whether deletions deferred under a measurement hold
    /// or an unquiet host (nothing was deleted or written).
    pub deferred: bool,
    /// Deferral sources naming why (hold labels, quiet
    /// command outcome).
    pub defer_sources: Vec<String>,
    /// The consulted host-limits path.
    pub host_limits_path: String,
}

enum RetireOutcome {
    Retired,
    Absent,
    Kept(String),
}

/// Mount identity (device, mount id) of an open directory,
/// from statx on the fd itself. `None` when the kernel or
/// filesystem does not report a mount id.
fn mount_identity(dir: &File) -> Option<(u64, u64)> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: statx on our own open fd with a zeroed buffer.
    unsafe {
        let mut stat: libc::statx = std::mem::zeroed();
        let empty = std::ffi::CString::new("").ok()?;
        if libc::statx(
            dir.as_raw_fd(),
            empty.as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_MNT_ID,
            &mut stat,
        ) != 0
            || stat.stx_mask & libc::STATX_MNT_ID == 0
        {
            return None;
        }
        Some((
            libc::makedev(stat.stx_dev_major, stat.stx_dev_minor) as u64,
            stat.stx_mnt_id,
        ))
    }
}

/// Whether a child directory may be descended into: same
/// mount as the root, proven. An unreported mount id is a
/// refusal, exactly like a different mount.
fn same_mount(root_mount: (u64, u64), child_mount: Option<(u64, u64)>) -> Result<(), String> {
    match child_mount {
        Some(child) if child == root_mount => Ok(()),
        Some(_) => Err("checkout crosses a mount boundary".to_owned()),
        None => Err("checkout mount identity unproven".to_owned()),
    }
}

/// Open a directory strictly beneath `parent` with openat2:
/// no symlink traversal, no escaping the parent, no crossing
/// a mount boundary. This is the only way sweep opens
/// directories it is about to delete from.
fn open_dir_beneath(parent: &File, name: &std::ffi::CStr) -> std::io::Result<File> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    // open_how is non-exhaustive: zero it, then set fields.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: openat2 with a valid dirfd, a NUL-terminated name,
    // and a correctly sized open_how.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh open file description we own.
    Ok(unsafe { File::from_raw_fd(fd as std::os::unix::io::RawFd) })
}

/// Entries of an open directory as raw names, via a dup'd fd
/// (fdopendir takes ownership of its fd).
fn list_dir(dir: &File, budget: &mut u64) -> Result<Vec<std::ffi::CString>, String> {
    use std::os::unix::io::AsRawFd;
    let dup = dir
        .try_clone()
        .map_err(|e| format!("cannot dup directory: {e}"))?;
    // SAFETY: fdopendir takes ownership of the dup'd fd.
    let stream = unsafe { libc::fdopendir(dup.as_raw_fd()) };
    if stream.is_null() {
        return Err("cannot open directory stream".to_owned());
    }
    std::mem::forget(dup);
    let mut names = Vec::new();
    loop {
        // SAFETY: readdir on a live stream; errno distinguishes
        // end-of-directory from a read error.
        let entry = unsafe {
            *libc::__errno_location() = 0;
            libc::readdir(stream)
        };
        if entry.is_null() {
            let errno = unsafe { *libc::__errno_location() };
            // SAFETY: closing our own directory stream.
            unsafe { libc::closedir(stream) };
            if errno != 0 {
                return Err("cannot read directory".to_owned());
            }
            return Ok(names);
        }
        // SAFETY: d_name is NUL-terminated within the entry.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            if *budget == 0 {
                // SAFETY: closing our own directory stream.
                unsafe { libc::closedir(stream) };
                return Err("checkout tree exceeds the sweep entry bound".to_owned());
            }
            *budget -= 1;
            names.push(name.to_owned());
        }
    }
}

/// Remove the tree at `run_id` under the layout's checkouts
/// directory, dirfd-relative from the first open to the final
/// unlinkat: no path is ever re-resolved, so an ancestor or
/// child swapped for a symlink between calls cannot redirect
/// the deletion (the threat model's static case is closed by
/// construction here, not by rechecking paths). Depth and
/// entry counts are bounded with a clear refusal; read-only
/// directories are made owner-writable through their own fd
/// (fchmod) before descending; special files (FIFO, socket,
/// device, symlink) are unlinked by name and never opened.
/// One active-race limit remains, as with `rm -rf`: a
/// subdirectory renamed out of the tree after it was opened is
/// still emptied through its fd (an actively racing writer is
/// outside the static threat model in the README). The root
/// directory must sit on the same mount as run-checkouts
/// itself. An unsupported openat2 (ENOSYS/EINVAL) is an error
/// the caller keeps pending — there is no path-based
/// fallback. A directory without the owner read bit cannot
/// be opened to fchmod it and refuses. Identity is compared
/// by (dev, inode) at open time; the validation-time
/// run-checkouts fd is not held open, so an inode freed and
/// reused between validation and the walk could in theory
/// alias (holding that fd would close this).
fn remove_tree_at(
    layout: &Layout,
    run_id: &str,
    expected_root_identity: (u64, u64),
) -> Result<(), String> {
    remove_tree_bounded(layout, run_id, expected_root_identity, 200_000)
}

fn remove_tree_bounded(
    layout: &Layout,
    run_id: &str,
    expected_root_identity: (u64, u64),
    max_entries: u64,
) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    if !valid_run_id(run_id) {
        return Err("run id cannot name a directory".to_owned());
    }
    // Fail closed: a layout that never captured the
    // run-checkouts identity cannot prove the first path open
    // landed in the validated tree, so it may not walk.
    let Some(expected_checkouts_identity) = layout.checkouts_identity else {
        return Err("run-checkouts identity unproven".to_owned());
    };
    const MAX_DEPTH: usize = 64;
    fn walk(
        dir: &File,
        root_mount: (u64, u64),
        depth: usize,
        count: &mut u64,
        max_entries: u64,
    ) -> Result<(), String> {
        // A read-only directory cannot have its entries
        // unlinked: make it owner-writable through its fd.
        // SAFETY: fstat/fchmod on our own directory fd.
        let mode = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(dir.as_raw_fd(), &mut stat) != 0 {
                return Err("cannot stat checkout directory".to_owned());
            }
            stat.st_mode
        };
        if mode & 0o300 != 0o300 {
            // SAFETY: fchmod on our own directory fd.
            if unsafe { libc::fchmod(dir.as_raw_fd(), (mode | 0o300) as libc::mode_t) } != 0 {
                return Err("cannot make checkout directory writable".to_owned());
            }
        }
        let mut remaining = max_entries - *count;
        let names = list_dir(dir, &mut remaining)?;
        *count = max_entries - remaining;
        for name in names {
            // SAFETY: fstatat on our own dirfd with a name we
            // just read from it, never following symlinks.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    &mut stat,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return Err("cannot stat checkout entry".to_owned());
            }
            if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                if depth + 1 > MAX_DEPTH {
                    return Err("checkout tree exceeds the sweep depth bound".to_owned());
                }
                let child = open_dir_beneath(dir, &name)
                    .map_err(|e| format!("cannot open checkout entry: {e}"))?;
                same_mount(root_mount, mount_identity(&child))?;
                walk(&child, root_mount, depth + 1, count, max_entries)?;
                // SAFETY: unlinkat relative to our own dirfd.
                if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
                    != 0
                {
                    return Err("cannot remove checkout directory".to_owned());
                }
            } else {
                // SAFETY: unlinkat relative to our own dirfd;
                // the name is never opened.
                if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                    return Err("cannot remove checkout entry".to_owned());
                }
            }
        }
        Ok(())
    }
    let mut root_options = OpenOptions::new();
    root_options
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let checkouts = root_options
        .open(&layout.checkouts)
        .map_err(|e| format!("cannot open run-checkouts: {e}"))?;
    // The first open above is necessarily by path, so prove on
    // the opened fd itself that it is still the run-checkouts
    // directory the layout validated: an ancestor swapped for
    // a symlink since validation would otherwise let this one
    // path resolution land the walk in a different tree.
    {
        let actual = checkouts.metadata().map(|meta| identity_of(&meta)).ok();
        if actual != Some(expected_checkouts_identity) {
            return Err("run-checkouts identity changed".to_owned());
        }
    }
    let name =
        std::ffi::CString::new(run_id).map_err(|_| "run id cannot name a directory".to_owned())?;
    let root =
        open_dir_beneath(&checkouts, &name).map_err(|e| format!("cannot open checkout: {e}"))?;
    // The opened root must be the directory the caller just
    // proved identity on, not a swapped namesake.
    {
        let actual = root.metadata().map(|meta| identity_of(&meta)).ok();
        if actual != Some(expected_root_identity) {
            return Err("checkout root identity changed".to_owned());
        }
    }
    let (Some(root_mount), Some(parent_mount)) =
        (mount_identity(&root), mount_identity(&checkouts))
    else {
        return Err("checkout mount identity unproven".to_owned());
    };
    if root_mount != parent_mount {
        return Err("checkout crosses a mount boundary".to_owned());
    }
    let mut count = 0u64;
    walk(&root, root_mount, 0, &mut count, max_entries)?;
    drop(root);
    // SAFETY: unlinkat relative to our own dirfd.
    if unsafe { libc::unlinkat(checkouts.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
        return Err("cannot remove checkout directory".to_owned());
    }
    Ok(())
}

/// The admin directory a linked worktree's `.git` file names,
/// resolved lexically when relative.
fn linked_worktree_admin(checkout: &Path) -> Option<PathBuf> {
    let text = read_regular_file_to_string(&checkout.join(".git"), 64 * 1024).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let target = PathBuf::from(target);
    Some(if target.is_absolute() {
        target
    } else {
        checkout.join(target)
    })
}

/// Source repository that owns a linked-worktree admin dir of
/// the form `<source>/.git/worktrees/<name>`.
fn source_from_admin(admin: &Path) -> Option<PathBuf> {
    let worktrees = admin.parent()?;
    if worktrees.file_name().and_then(|n| n.to_str()) != Some("worktrees") {
        return None;
    }
    let dotgit = worktrees.parent()?;
    if dotgit.file_name().and_then(|n| n.to_str()) != Some(".git") {
        return None;
    }
    dotgit.parent().map(Path::to_path_buf)
}

/// Retire one journaled checkout for sweep, only after identity
/// proofs: the run id is valid, the checkout is exactly the
/// canonical `<state>/run-checkouts/<id>` (so a hostile id or a
/// symlinked path can never name the state directory itself),
/// a git-backed checkout's own top level is itself (a HEAD read
/// that walks up to a parent repository is no identity at all)
/// and equals the handle's exact commit, and the recorded
/// validator (when the sidecar carries one) is provably dead
/// by recorded-pid identity. Linked worktrees (journaled by
/// the previous materializer) and clones retire here; any
/// other materialization kind is kept pending until the slice
/// that writes it teaches sweep to retire it. A half-removed
/// checkout whose git linkage is already gone retires through
/// the dirfd walk.
fn retire_journaled_checkout(
    layout: &Layout,
    handle: &RunHandle,
    sidecar: Option<&serde_json::Value>,
    configured_source: &Path,
    dry_run: bool,
) -> RetireOutcome {
    if !valid_run_id(&handle.run_id) {
        return RetireOutcome::Kept("run-id-invalid".to_owned());
    }
    let checkout = layout.checkouts.join(&handle.run_id);
    let Ok(meta) = std::fs::symlink_metadata(&checkout) else {
        return RetireOutcome::Absent;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return RetireOutcome::Kept("checkout-not-a-directory".to_owned());
    }
    let expected_root_identity = identity_of(&meta);
    // The roots themselves must still be the directories the
    // layout validated: a swapped state or run-checkouts
    // directory (same canonical names, different inodes) is
    // refused before any deletion is contemplated. A layout
    // that never captured either identity proves nothing and
    // refuses the same way (fail closed, never a quiet skip).
    let (Some(state_identity), Some(checkouts_identity)) =
        (layout.state_identity, layout.checkouts_identity)
    else {
        return RetireOutcome::Kept("checkout-path-unproven".to_owned());
    };
    if dir_identity(&layout.state_dir) != Some(state_identity)
        || dir_identity(&layout.checkouts) != Some(checkouts_identity)
    {
        return RetireOutcome::Kept("checkout-path-unproven".to_owned());
    }
    // Containment is judged against the canonical state root
    // captured when the layout was validated, never by
    // canonicalizing layout.checkouts again here: if
    // run-checkouts were swapped for a symlink since, a fresh
    // canonicalize would resolve both sides through it and
    // "prove" containment of a tree outside the state root.
    let expected = layout.state_dir.join("run-checkouts").join(&handle.run_id);
    let Ok(actual) = checkout.canonicalize() else {
        return RetireOutcome::Kept("checkout-path-unproven".to_owned());
    };
    if actual != expected {
        return RetireOutcome::Kept("checkout-path-mismatch".to_owned());
    }
    // A missing sidecar (or kind) predates clone
    // materialization, so it defaults to the linked kind; a
    // clone tree under that default fails the linked proofs
    // closed instead of deleting as a clone.
    let kind = sidecar
        .and_then(|s| s.get("materialization"))
        .and_then(|m| m.get("kind"))
        .and_then(|k| k.as_str())
        .unwrap_or("linked-worktree");
    if kind != "linked-worktree" && kind != "clone-shared" {
        return RetireOutcome::Kept("checkout-kind-unknown".to_owned());
    }
    let is_clone = kind == "clone-shared";
    if let Some(sidecar) = sidecar {
        if let Some(recorded) = sidecar.get("checkout").and_then(|v| v.as_str()) {
            let recorded_ok = match Path::new(recorded).canonicalize() {
                Ok(canonical) => canonical == actual,
                Err(_) => Path::new(recorded) == checkout,
            };
            if !recorded_ok {
                return RetireOutcome::Kept("checkout-path-mismatch".to_owned());
            }
        }
        if sidecar.get("validator").is_some() {
            match recorded_validator_alive(sidecar) {
                Some(true) => return RetireOutcome::Kept("validator-alive".to_owned()),
                Some(false) => {}
                None => return RetireOutcome::Kept("validator-identity-unproven".to_owned()),
            }
        }
        if sidecar.get("supervisor").is_some() {
            match recorded_supervisor_alive(sidecar) {
                Some(true) => return RetireOutcome::Kept("supervisor-alive".to_owned()),
                Some(false) => {}
                None => return RetireOutcome::Kept("supervisor-identity-unproven".to_owned()),
            }
        }
    }
    // The repository git worktree remove runs from is the
    // CONFIGURED source, never a value taken from the sidecar
    // or derived from the checkout's own .git file: a buggy or
    // planted sidecar naming another repository must not get
    // sweep to remove a worktree there. Any derived source is
    // only a cross-check and must agree with the configured
    // one, both canonicalized.
    let Ok(configured) = configured_source.canonicalize() else {
        return RetireOutcome::Kept("checkout-source-unknown".to_owned());
    };
    // A clone's only source evidence is its journaled
    // source_repo: its own .git common dir points at itself,
    // never at the source, so the linked-worktree derivation
    // fallbacks must not run for it. A clone sidecar without
    // a recorded source proves nothing.
    let derived = sidecar
        .and_then(|s| s.get("materialization"))
        .and_then(|m| m.get("source_repo"))
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .or_else(|| {
            if is_clone {
                None
            } else {
                linked_worktree_admin(&checkout).and_then(|a| source_from_admin(&a))
            }
        })
        .or_else(|| {
            if is_clone {
                return None;
            }
            let common = git(
                &checkout,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                false,
            )
            .ok()?;
            let common = PathBuf::from(common);
            (common.file_name().and_then(|n| n.to_str()) == Some(".git"))
                .then(|| common.parent().map(Path::to_path_buf))?
        });
    if is_clone && derived.is_none() {
        return RetireOutcome::Kept("checkout-source-unknown".to_owned());
    }
    if let Some(derived) = &derived {
        match derived.canonicalize() {
            Ok(canonical) if canonical == configured => {}
            _ => return RetireOutcome::Kept("checkout-source-mismatch".to_owned()),
        }
    }
    if is_clone {
        return retire_clone_checkout(
            layout,
            handle,
            &checkout,
            &actual,
            &configured,
            expected_root_identity,
            dry_run,
        );
    }
    let source = Some(configured);
    // A gitless leftover is what an interrupted `worktree
    // remove` leaves behind: no .git entry at all, or a .git
    // file whose admin dir (or its backlink) is already gone.
    // Its HEAD cannot be proven by git — a parent repository's
    // HEAD would answer instead — so the canonical journaled
    // path proven above is its identity.
    let marker = checkout.join(".git");
    let gitless = match std::fs::symlink_metadata(&marker) {
        Err(_) => true,
        Ok(meta) if meta.is_file() => match linked_worktree_admin(&checkout) {
            Some(admin) => !admin.join("gitdir").exists(),
            None => return RetireOutcome::Kept("checkout-git-marker-unproven".to_owned()),
        },
        Ok(_) => false,
    };
    if !gitless {
        let top = git(
            &checkout,
            &["rev-parse", "--path-format=absolute", "--show-toplevel"],
            false,
        )
        .ok()
        .and_then(|top| PathBuf::from(top).canonicalize().ok());
        if top.as_deref() != Some(actual.as_path()) {
            return RetireOutcome::Kept("checkout-toplevel-mismatch".to_owned());
        }
        match git(&checkout, &["rev-parse", "HEAD^{commit}"], false) {
            Ok(head) if head == handle.commit => {}
            _ => return RetireOutcome::Kept("checkout-commit-mismatch".to_owned()),
        }
        return match source {
            Some(_) if dry_run => RetireOutcome::Retired,
            Some(source) if retire_checkout(&source, &checkout) => RetireOutcome::Retired,
            Some(_) => RetireOutcome::Kept("checkout-remove-failed".to_owned()),
            None => RetireOutcome::Kept("checkout-source-unknown".to_owned()),
        };
    }
    if dry_run {
        return RetireOutcome::Retired;
    }
    // Give git its chance to clean its own registration first.
    // If git can no longer see the checkout, the dirfd-relative
    // walk removes the leftover tree itself.
    if let Some(source) = &source {
        if retire_checkout(source, &checkout) && !checkout.exists() {
            return RetireOutcome::Retired;
        }
    }
    match remove_tree_at(layout, &handle.run_id, expected_root_identity) {
        Ok(()) => RetireOutcome::Retired,
        // Keep the stable operator class and carry the walk's
        // own reason after it (a bound, a mount crossing, an
        // identity change): the class is what admission uses
        // to keep this debt out of the pending budget, and
        // the detail is what an operator acts on.
        Err(reason) => RetireOutcome::Kept(format!("checkout-gitless-leftover: {reason}")),
    }
}

/// Whether a checkout directory is provably a `--shared`
/// clone of the configured source: its recorded origin (still
/// present between clone and checkout, removed after) resolves
/// to the configured source, or its alternates borrow the
/// source's object directory. Either proof binds the
/// directory itself to this engine's materialization; the
/// canonical journaled path alone does not.
fn clone_borrow_proven(checkout: &Path, configured_source: &Path) -> bool {
    let origin_ok = git_in_clone(
        checkout,
        &["config", "--local", "--get", "remote.origin.url"],
    )
    .ok()
    .and_then(|url| Path::new(url.trim()).canonicalize().ok())
    .as_deref()
        == Some(configured_source);
    if origin_ok {
        return true;
    }
    let Some(objects) = git(
        configured_source,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        false,
    )
    .ok()
    .and_then(|common| PathBuf::from(common).join("objects").canonicalize().ok()) else {
        return false;
    };
    read_regular_file_to_string(&checkout.join(".git/objects/info/alternates"), 64 * 1024)
        .map(|text| {
            text.lines()
                .any(|line| Path::new(line.trim()).canonicalize().ok().as_ref() == Some(&objects))
        })
        .unwrap_or(false)
}

/// Retire one journaled clone-shared checkout for sweep,
/// after the shared identity proofs in
/// `retire_journaled_checkout`. A clone is never removed
/// through git's worktree registry: an intact clone (its own
/// `.git` directory, its own top level, HEAD at the handle's
/// commit) and a partial clone left by a crash between clone
/// and checkout (no `.git` yet, an unusable `.git`, or — while
/// still materializing — a HEAD that is not the target yet)
/// both delete through the dirfd walk. A `.git` file or
/// symlink is not clone-shaped and stays pending, as does a
/// post-materialization HEAD that resolves elsewhere.
fn retire_clone_checkout(
    layout: &Layout,
    handle: &RunHandle,
    checkout: &Path,
    actual: &Path,
    configured_source: &Path,
    expected_root_identity: (u64, u64),
    dry_run: bool,
) -> RetireOutcome {
    let marker = checkout.join(".git");
    match std::fs::symlink_metadata(&marker) {
        Err(_) => {}
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            if let Some(top) = git_in_clone(
                checkout,
                &["rev-parse", "--path-format=absolute", "--show-toplevel"],
            )
            .ok()
            .and_then(|top| PathBuf::from(top).canonicalize().ok())
            {
                if top.as_path() != actual {
                    return RetireOutcome::Kept("checkout-toplevel-mismatch".to_owned());
                }
                match git_in_clone(checkout, &["rev-parse", "HEAD^{commit}"]) {
                    Ok(head) if head == handle.commit => {}
                    // The materializing relaxation (crash
                    // between clone and checkout) still has to
                    // prove this directory is OUR clone of the
                    // configured source — origin still in place
                    // at that point, or alternates borrowing the
                    // source's objects — never the path alone.
                    _ if handle.state == RunState::Materializing
                        && clone_borrow_proven(checkout, configured_source) => {}
                    _ if handle.state == RunState::Materializing => {
                        return RetireOutcome::Kept("checkout-clone-unproven".to_owned());
                    }
                    _ => return RetireOutcome::Kept("checkout-commit-mismatch".to_owned()),
                }
            } else if !clone_borrow_proven(checkout, configured_source) {
                // An unusable .git with no borrow proof is not
                // identifiable as our clone; keep it for an
                // operator instead of walking it.
                return RetireOutcome::Kept("checkout-clone-unproven".to_owned());
            }
        }
        Ok(_) => return RetireOutcome::Kept("checkout-git-marker-unproven".to_owned()),
    }
    if dry_run {
        return RetireOutcome::Retired;
    }
    match remove_tree_at(layout, &handle.run_id, expected_root_identity) {
        Ok(()) => RetireOutcome::Retired,
        Err(reason) => RetireOutcome::Kept(format!("checkout-gitless-leftover: {reason}")),
    }
}

/// Remove a clone checkout whose child is known dead, through
/// the dirfd walk under the caller's already-validated layout
/// (never a layout re-derived from the checkout path). An
/// absent tree is done; anything not a plain directory, or a
/// walk refusal, stays pending for sweep.
fn retire_clone_known_dead(layout: &Layout, run_id: &str, checkout: &Path) -> CleanupState {
    match std::fs::symlink_metadata(checkout) {
        Err(_) => CleanupState::Done,
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            let root_identity = identity_of(&meta);
            if remove_tree_at(layout, run_id, root_identity).is_ok() {
                CleanupState::Done
            } else {
                CleanupState::Pending
            }
        }
        Ok(_) => CleanupState::Pending,
    }
}

/// Remove a linked-worktree checkout whose child is known
/// dead, through git's own worktree registry. Sweep's
/// linked-worktree retirement only; new runs materialize
/// clones and retire through `retire_clone_known_dead`.
fn retire_checkout(repo: &Path, checkout: &Path) -> bool {
    git(
        repo,
        &[
            "worktree",
            "remove",
            "--force",
            &checkout.display().to_string(),
        ],
        false,
    )
    .is_ok()
}

/// Wire spelling of a run state, for orphan reason strings.
fn state_wire(state: RunState) -> &'static str {
    match state {
        RunState::Admitted => "admitted",
        RunState::Materializing => "materializing",
        RunState::Running => "running",
        RunState::Extracting => "extracting",
        RunState::Recording => "recording",
        RunState::Passed => "passed",
        RunState::Failed => "failed",
        RunState::CouldNotRun => "could-not-run",
        RunState::Refused => "refused",
        RunState::Finished => "finished",
        RunState::Stopped => "stopped",
        RunState::Stale => "stale",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKnowledge {
    NotAppended,
    Appended,
    Appending,
}

struct SweepWork {
    run_id: String,
    handle: RunHandle,
    sidecar: Option<serde_json::Value>,
    // Held only for its flock; dropped after writeback.
    _claim: Option<File>,
    terminal: bool,
    row: RowKnowledge,
    row_found: bool,
    retire: Option<RetireOutcome>,
    prune_locks_only: bool,
}

/// Whether any spool or ledger JSONL line names this run's
/// appended event, by its recorded event id or by run id at the
/// top level / inside `legacy_row`. Read-only; `.git` internals
/// are never entered.
fn find_appended_row(
    spool_dir: &Path,
    ledger_dir: &Path,
    sidecar: Option<&serde_json::Value>,
    run_id: &str,
) -> bool {
    let event_id = sidecar
        .and_then(|s| s.get("event_id"))
        .and_then(|v| v.as_str());
    let mut stack = vec![spool_dir.to_path_buf(), ledger_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) != Some(".git") {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(file) = open_regular_file(&path) else {
                continue;
            };
            // Cap both axes: a planted or corrupt shard must
            // not make the search allocate without bound, and a
            // read error ends this file's search (never loops).
            const MAX_SEARCH_FILE_BYTES: u64 = 256 * 1024 * 1024;
            const MAX_SEARCH_LINE_BYTES: u64 = 16 * 1024 * 1024;
            if file
                .metadata()
                .map(|meta| meta.len() > MAX_SEARCH_FILE_BYTES)
                .unwrap_or(true)
            {
                continue;
            }
            let mut reader = std::io::BufReader::new(file);
            loop {
                use std::io::{BufRead, Read};
                let mut raw = Vec::new();
                match reader
                    .by_ref()
                    .take(MAX_SEARCH_LINE_BYTES + 1)
                    .read_until(b'\n', &mut raw)
                {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
                if raw.len() as u64 > MAX_SEARCH_LINE_BYTES {
                    continue;
                }
                let Ok(line) = std::str::from_utf8(&raw) else {
                    continue;
                };
                let line = line.trim_end();
                let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                // A recorded event id is authoritative: the
                // run-id fallback (which another host's row in a
                // shared ledger could also match) applies only
                // when no event id was journaled.
                let by_event = event_id.is_some()
                    && value.get("event_id").and_then(|v| v.as_str()) == event_id;
                let by_run = event_id.is_none()
                    && (value.get("run_id").and_then(|v| v.as_str()) == Some(run_id)
                        || value
                            .get("legacy_row")
                            .and_then(|row| row.get("run_id"))
                            .and_then(|v| v.as_str())
                            == Some(run_id));
                if by_event || by_run {
                    return true;
                }
            }
        }
    }
    false
}

/// Remove a terminal run's claim and life lock files. Only the
/// caller (sweep, under the admission lock, after proving the
/// run terminal with cleanup done) may prune: the files are
/// the liveness evidence while a run is live.
fn prune_lock_files(layout: &Layout, run_id: &str) {
    let _ = std::fs::remove_file(claim_lock_path(&layout.engine, run_id));
    let _ = std::fs::remove_file(life_lock_path(&layout.engine, run_id));
}

/// One sweep pass over the retained handles: terminalize runs
/// nobody owns and retire their journaled checkouts, oldest
/// debt first. Idempotent (a second pass finds only terminal
/// handles with cleanup done) and safe to run concurrently
/// with itself: decisions are made under the admission lock,
/// each acted-on run is then claimed with its per-run claim
/// lock while the (slow) retirement happens outside the
/// admission lock, and verdicts are written back under the
/// lock again. Claim/life lock ownership is what "live" means,
/// never a stored pid. Sweep never deletes handles, logs, or
/// results. Dry-run reports the same entries as `would-…` and
/// writes nothing.
pub fn sweep(
    project: &ProjectConfig,
    spool_dir: &Path,
    source_repo: &Path,
    dry_run: bool,
) -> Result<SweepReport, String> {
    let mut report = SweepReport {
        dry_run,
        ..SweepReport::default()
    };
    // Deletions defer while a measurement hold or host quiet
    // is active on the generic defer surface: nothing is
    // deleted, terminalized, or written (the check runs
    // before layout validation creates any directory), and
    // the deferral and its sources are reported. Fail-closed
    // throughout.
    let sweep_limits = crate::host_limits::load_effective(crate::host_limits::Reader::Sweep, None);
    report.host_limits_path = sweep_limits.path.display().to_string();
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let (deferred, defer_sources) = crate::host_limits::sweep_deferral(now_epoch);
    if deferred {
        report.deferred = true;
        report.defer_sources = defer_sources;
        return Ok(report);
    }
    if !project.state_dir.exists() {
        return Ok(report);
    }
    let layout = Layout::validated(&project.state_dir, !dry_run)?;
    let lock_admission = |layout: &Layout| -> Result<Option<File>, String> {
        if dry_run && !layout.admission_lock.exists() {
            return Ok(None);
        }
        let file = open_lock_file(&layout.admission_lock, !dry_run)
            .map_err(|e| format!("admission lock: {e}"))?;
        file.lock_exclusive()
            .map_err(|e| format!("admission lock: {e}"))?;
        Ok(Some(file))
    };
    let mut work: Vec<SweepWork> = Vec::new();
    // Phase A — decide under the admission lock.
    {
        let _admission = lock_admission(&layout)?;
        let mut handles: Vec<(String, RunHandle)> = Vec::new();
        let entries = match std::fs::read_dir(&layout.runs) {
            Ok(entries) => entries,
            Err(_) if dry_run => return Ok(report),
            Err(e) => return Err(format!("cannot list run handles: {e}")),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            report.scanned += 1;
            if !valid_run_id(&stem) {
                report.skipped += 1;
                report.entries.push(SweepEntry {
                    run_id: stem,
                    action: "skipped".to_owned(),
                    reason: "run-id-invalid".to_owned(),
                });
                continue;
            }
            let parsed = read_regular_file_to_string(&path, MAX_STATE_JSON_BYTES)
                .ok()
                .and_then(|text| serde_json::from_str::<RunHandle>(&text).ok());
            match parsed {
                Some(handle) if handle.run_id == stem => handles.push((stem, handle)),
                Some(_) => {
                    report.skipped += 1;
                    report.entries.push(SweepEntry {
                        run_id: stem,
                        action: "skipped".to_owned(),
                        reason: "run-id-mismatch".to_owned(),
                    });
                }
                None => {
                    report.skipped += 1;
                    report.entries.push(SweepEntry {
                        run_id: stem,
                        action: "skipped".to_owned(),
                        reason: "handle-unreadable".to_owned(),
                    });
                }
            }
        }
        handles.sort_by(|a, b| {
            a.1.started_at
                .cmp(&b.1.started_at)
                .then_with(|| a.0.cmp(&b.0))
        });
        for (run_id, handle) in handles {
            let sidecar_path = layout.engine.join(format!("{run_id}.json"));
            let sidecar = if sidecar_path.exists() {
                match read_sidecar(&layout, &run_id) {
                    Some(value) => {
                        let named = value.get("run_id").and_then(|v| v.as_str());
                        if named.is_some() && named != Some(run_id.as_str()) {
                            report.skipped += 1;
                            report.entries.push(SweepEntry {
                                run_id,
                                action: "skipped".to_owned(),
                                reason: "sidecar-run-id-mismatch".to_owned(),
                            });
                            continue;
                        }
                        Some(value)
                    }
                    None => {
                        report.skipped += 1;
                        report.entries.push(SweepEntry {
                            run_id,
                            action: "skipped".to_owned(),
                            reason: "sidecar-unreadable".to_owned(),
                        });
                        continue;
                    }
                }
            } else {
                None
            };
            if ownership_lock_held(&layout, &run_id) {
                report.live += 1;
                report.entries.push(SweepEntry {
                    run_id,
                    action: "live".to_owned(),
                    reason: "ownership-lock-held".to_owned(),
                });
                continue;
            }
            // Never terminalize while either recorded
            // identity — supervisor or validator — is live.
            let validator_live = sidecar
                .as_ref()
                .and_then(recorded_validator_alive)
                .unwrap_or(false);
            let supervisor_live = sidecar
                .as_ref()
                .and_then(recorded_supervisor_alive)
                .unwrap_or(false);
            if validator_live || supervisor_live {
                report.live += 1;
                report.entries.push(SweepEntry {
                    run_id,
                    action: "live".to_owned(),
                    reason: if supervisor_live && !validator_live {
                        "supervisor-alive".to_owned()
                    } else {
                        "validator-alive".to_owned()
                    },
                });
                continue;
            }
            let unproven_reason = sidecar.as_ref().and_then(|s| {
                if s.get("supervisor").is_some() && recorded_supervisor_alive(s).is_none() {
                    Some("supervisor-identity-unproven")
                } else if s.get("validator").is_some() && recorded_validator_alive(s).is_none() {
                    Some("validator-identity-unproven")
                } else {
                    None
                }
            });
            if let Some(reason) = unproven_reason {
                if handle.cleanup == CleanupState::Pending || !is_terminal(handle.state) {
                    report.kept_pending += 1;
                }
                report.entries.push(SweepEntry {
                    run_id,
                    action: "kept-pending".to_owned(),
                    reason: reason.to_owned(),
                });
                continue;
            }
            let terminal = is_terminal(handle.state);
            let checkout = layout.checkouts.join(&run_id);
            if terminal && handle.cleanup != CleanupState::Pending && !checkout.exists() {
                work.push(SweepWork {
                    run_id,
                    handle,
                    sidecar,
                    _claim: None,
                    terminal,
                    row: RowKnowledge::NotAppended,
                    row_found: false,
                    retire: None,
                    prune_locks_only: true,
                });
                continue;
            }
            // Claim the run before releasing the admission lock,
            // so a concurrent sweep cannot also act on it.
            let claim = if dry_run {
                None
            } else {
                let file = match open_lock_file(&claim_lock_path(&layout.engine, &run_id), true) {
                    Ok(file) => file,
                    Err(_) => {
                        report.kept_pending += 1;
                        report.entries.push(SweepEntry {
                            run_id,
                            action: "kept-pending".to_owned(),
                            reason: "claim-lock-failed".to_owned(),
                        });
                        continue;
                    }
                };
                match file.try_lock_exclusive() {
                    Ok(()) => Some(file),
                    Err(error) if error.raw_os_error() == Some(libc::EWOULDBLOCK) => {
                        report.live += 1;
                        report.entries.push(SweepEntry {
                            run_id,
                            action: "live".to_owned(),
                            reason: "claim-lock-held".to_owned(),
                        });
                        continue;
                    }
                    Err(_) => {
                        report.kept_pending += 1;
                        report.entries.push(SweepEntry {
                            run_id,
                            action: "kept-pending".to_owned(),
                            reason: "claim-lock-failed".to_owned(),
                        });
                        continue;
                    }
                }
            };
            let row = match sidecar
                .as_ref()
                .and_then(|s| s.get("phase"))
                .and_then(|p| p.as_str())
            {
                Some("row-appended") => RowKnowledge::Appended,
                Some("row-appending") => RowKnowledge::Appending,
                _ => RowKnowledge::NotAppended,
            };
            work.push(SweepWork {
                run_id,
                handle,
                sidecar,
                _claim: claim,
                terminal,
                row,
                row_found: false,
                retire: None,
                prune_locks_only: false,
            });
        }
    }
    // Phase B — slow work outside the admission lock, each run
    // held by its claim lock: row searches and checkout
    // retirement never block a start's admission.
    for item in &mut work {
        if item.prune_locks_only {
            continue;
        }
        if item.row == RowKnowledge::Appending {
            item.row_found = find_appended_row(
                spool_dir,
                &project.ledger_dir,
                item.sidecar.as_ref(),
                &item.run_id,
            );
            if !item.row_found {
                continue;
            }
            item.row = RowKnowledge::Appended;
        }
        item.retire = Some(retire_journaled_checkout(
            &layout,
            &item.handle,
            item.sidecar.as_ref(),
            source_repo,
            dry_run,
        ));
    }
    // Phase C — write verdicts back under the admission lock.
    {
        let _admission = if dry_run {
            None
        } else {
            lock_admission(&layout)?
        };
        let would = |action: &str| -> String {
            if dry_run {
                format!("would-{action}")
            } else {
                action.to_owned()
            }
        };
        for mut item in work {
            let run_id = item.run_id.clone();
            if item.prune_locks_only {
                report.entries.push(SweepEntry {
                    run_id,
                    action: "terminal".to_owned(),
                    reason: "already-terminal".to_owned(),
                });
                if !dry_run && !ownership_lock_held(&layout, &item.run_id) {
                    prune_lock_files(&layout, &item.run_id);
                }
                continue;
            }
            if item.row == RowKnowledge::Appending {
                // The verdict is genuinely unknown: a crash may
                // have landed between the row-appending journal
                // and the spool write, or the row may surface on
                // a later publish. Neither terminalize nor retire.
                report.kept_pending += 1;
                report.entries.push(SweepEntry {
                    run_id,
                    action: would("kept-pending"),
                    reason: "row-append-unknown".to_owned(),
                });
                continue;
            }
            let (new_state, action, reason) = if item.terminal {
                (
                    item.handle.state,
                    "retired-checkout",
                    "cleanup-pending".to_owned(),
                )
            } else if item.row == RowKnowledge::Appended {
                let passed = item
                    .sidecar
                    .as_ref()
                    .and_then(|s| s.get("passed"))
                    .and_then(|p| p.as_bool())
                    .unwrap_or_else(|| {
                        item.sidecar
                            .as_ref()
                            .and_then(|s| s.get("validator_exit_code"))
                            .and_then(|v| v.as_i64())
                            == Some(0)
                    });
                (
                    if passed {
                        RunState::Passed
                    } else {
                        RunState::Failed
                    },
                    "preserved-row-appended",
                    "orphaned-after-row-appended".to_owned(),
                )
            } else {
                (
                    RunState::CouldNotRun,
                    "terminalized-orphan",
                    format!("orphaned-{}", state_wire(item.handle.state)),
                )
            };
            let (cleanup, retired_here, kept_reason) =
                match item.retire.take().expect("phase B retire decision") {
                    RetireOutcome::Retired => (CleanupState::Done, true, None),
                    RetireOutcome::Absent => (CleanupState::Done, false, None),
                    RetireOutcome::Kept(why) => (CleanupState::Pending, false, Some(why)),
                };
            if retired_here {
                report.retired += 1;
            }
            let mut counted_kept = false;
            let kept_reason_text = kept_reason.clone();
            if let Some(why) = kept_reason {
                report.kept_pending += 1;
                counted_kept = true;
                report.entries.push(SweepEntry {
                    run_id: run_id.clone(),
                    action: would("kept-pending"),
                    reason: why,
                });
                if item.terminal {
                    continue;
                }
            }
            if !item.terminal {
                report.terminalized += 1;
            }
            if cleanup == CleanupState::Pending && !counted_kept {
                report.kept_pending += 1;
                counted_kept = true;
            }
            report.entries.push(SweepEntry {
                run_id: run_id.clone(),
                action: would(action),
                reason: reason.clone(),
            });
            if dry_run {
                continue;
            }
            // Re-read under the lock before writing the
            // verdict: retirement already happened in phase B
            // under the claim lock, so this guards the write,
            // not the deletion. Anything changed underneath us
            // (the claim lock makes this ours alone, so a change
            // is external tampering) is left for the next pass.
            let current = read_regular_file_to_string(
                &layout.runs.join(format!("{run_id}.json")),
                MAX_STATE_JSON_BYTES,
            )
            .ok()
            .and_then(|text| serde_json::from_str::<RunHandle>(&text).ok());
            let unchanged = matches!(
                &current,
                Some(current)
                    if current.run_id == item.handle.run_id
                        && current.state == item.handle.state
                        && current.commit == item.handle.commit
                        && current.started_at == item.handle.started_at
                        && current.cleanup == item.handle.cleanup
            );
            if !unchanged {
                if !counted_kept {
                    report.kept_pending += 1;
                }
                report.entries.push(SweepEntry {
                    run_id,
                    action: "kept-pending".to_owned(),
                    reason: "handle-changed-under-sweep".to_owned(),
                });
                continue;
            }
            item.handle.state = new_state;
            if new_state == RunState::CouldNotRun {
                item.handle.outcome = Some("no_result".to_owned());
                item.handle.exit_code = Some(75);
            } else if !item.terminal {
                let passed = new_state == RunState::Passed;
                item.handle.outcome = Some(if passed { "pass" } else { "fail" }.to_owned());
                item.handle.exit_code = item
                    .sidecar
                    .as_ref()
                    .and_then(|s| s.get("validator_exit_code"))
                    .and_then(|v| v.as_i64())
                    .or(Some(if passed { 0 } else { 1 }));
            }
            item.handle.cleanup = cleanup;
            if write_handle(&layout, &item.handle).is_err() {
                if !counted_kept {
                    report.kept_pending += 1;
                }
                report.entries.push(SweepEntry {
                    run_id,
                    action: "kept-pending".to_owned(),
                    reason: "handle-write-failed".to_owned(),
                });
                continue;
            }
            let mut sidecar = item.sidecar.take().unwrap_or_else(|| {
                serde_json::json!({
                    "schema": ENGINE_SCHEMA,
                    "run_id": run_id.as_str(),
                })
            });
            let mut sweep_note = serde_json::json!({
                "action": action,
                "reason": reason,
                "at": now_rfc3339(),
            });
            if let Some(why) = &kept_reason_text {
                if let serde_json::Value::Object(fields) = &mut sweep_note {
                    fields.insert("kept_reason".to_owned(), serde_json::json!(why));
                }
            }
            let _ = set_sidecar_field(&layout, &run_id, &mut sidecar, "sweep", sweep_note);
            if cleanup == CleanupState::Done {
                // Our claim lock is still held (its File drops
                // with the work item); unlinking the paths now
                // cannot resurrect them for this terminal run.
                prune_lock_files(&layout, &run_id);
            }
        }
    }
    Ok(report)
}

/// Operator resolution for one `row-append-unknown` run. The
/// spool and ledger are searched first: a row that surfaces is
/// preserved exactly as sweep would. Only when no row is found
/// does the operator's assertion terminalize the run as
/// could-not-run, reason `operator-resolved-row-unknown`; a
/// present checkout must be explicitly discarded
/// (`discard_checkout`), and retirement still has to pass the
/// same identity proofs as sweep. This is the documented way
/// out of kept-pending for verdicts no evidence will ever
/// settle — there is deliberately no silent timeout.
pub fn resolve_row_append_unknown(
    project: &ProjectConfig,
    spool_dir: &Path,
    source_repo: &Path,
    run_id: &str,
    discard_checkout: bool,
) -> Result<SweepEntry, String> {
    if !valid_run_id(run_id) {
        return Err(format!("invalid run id {run_id:?}"));
    }
    if !project.state_dir.exists() {
        return Err(format!("no such run {run_id}"));
    }
    let layout = Layout::validated(&project.state_dir, true)?;
    let admission_file =
        open_lock_file(&layout.admission_lock, true).map_err(|e| format!("admission lock: {e}"))?;
    admission_file
        .lock_exclusive()
        .map_err(|e| format!("admission lock: {e}"))?;
    let handle_text = read_regular_file_to_string(
        &layout.runs.join(format!("{run_id}.json")),
        MAX_STATE_JSON_BYTES,
    )
    .map_err(|_| format!("no such run {run_id}"))?;
    let mut handle: RunHandle =
        serde_json::from_str(&handle_text).map_err(|e| format!("run {run_id} handle: {e}"))?;
    if handle.run_id != run_id {
        return Err(format!("run {run_id} handle names a different run"));
    }
    if is_terminal(handle.state) {
        return Err(format!("run {run_id} is already terminal"));
    }
    let sidecar_path = layout.engine.join(format!("{run_id}.json"));
    let mut sidecar = read_sidecar(&layout, run_id)
        .ok_or_else(|| format!("run {run_id} has no readable sidecar"))?;
    if sidecar.get("phase").and_then(|p| p.as_str()) != Some("row-appending") {
        return Err(format!("run {run_id} is not a row-append-unknown run"));
    }
    if ownership_lock_held(&layout, run_id) {
        return Err(format!("run {run_id} is live or claimed"));
    }
    // Claim the run for the whole resolve, like sweep phase A.
    let claim_file = open_lock_file(&claim_lock_path(&layout.engine, run_id), true)
        .map_err(|e| format!("run claim lock: {e}"))?;
    if claim_file.try_lock_exclusive().is_err() {
        return Err(format!("run {run_id} is live or claimed"));
    }
    let checkout = layout.checkouts.join(run_id);
    let found = find_appended_row(spool_dir, &project.ledger_dir, Some(&sidecar), run_id);
    let retire = if found || discard_checkout || !checkout.exists() {
        Some(retire_journaled_checkout(
            &layout,
            &handle,
            Some(&sidecar),
            source_repo,
            false,
        ))
    } else {
        return Err(format!(
            "run {run_id}: row-append-unknown with a present checkout; \
             pass --discard-checkout to retire it, or publish the spooled row and rerun sweep"
        ));
    };
    let (cleanup, kept) = match retire.expect("retire decision") {
        RetireOutcome::Retired | RetireOutcome::Absent => (CleanupState::Done, None),
        RetireOutcome::Kept(why) => (CleanupState::Pending, Some(why)),
    };
    let (state, action, reason) = if found {
        let passed = sidecar
            .get("passed")
            .and_then(|p| p.as_bool())
            .unwrap_or_else(|| {
                sidecar.get("validator_exit_code").and_then(|v| v.as_i64()) == Some(0)
            });
        handle.outcome = Some(if passed { "pass" } else { "fail" }.to_owned());
        handle.exit_code = sidecar
            .get("validator_exit_code")
            .and_then(|v| v.as_i64())
            .or(Some(if passed { 0 } else { 1 }));
        (
            if passed {
                RunState::Passed
            } else {
                RunState::Failed
            },
            "preserved-row-appended",
            "resolved-after-row-found",
        )
    } else {
        handle.outcome = Some("no_result".to_owned());
        handle.exit_code = Some(75);
        (
            RunState::CouldNotRun,
            "operator-resolved",
            "operator-resolved-row-unknown",
        )
    };
    handle.state = state;
    handle.cleanup = cleanup;
    write_handle(&layout, &handle)?;
    let _ = set_sidecar_field(
        &layout,
        run_id,
        &mut sidecar,
        "phase",
        if found {
            serde_json::json!("row-appended")
        } else {
            serde_json::json!("operator-resolved")
        },
    );
    let _ = set_sidecar_field(
        &layout,
        run_id,
        &mut sidecar,
        "sweep",
        serde_json::json!({"action": action, "reason": reason, "at": now_rfc3339()}),
    );
    if cleanup == CleanupState::Done {
        prune_lock_files(&layout, run_id);
    }
    let _ = sidecar_path;
    Ok(SweepEntry {
        run_id: run_id.to_owned(),
        action: action.to_owned(),
        reason: kept.unwrap_or_else(|| reason.to_owned()),
    })
}

/// Path of one run's stop journal: an append-only JSON-lines
/// file beside its sidecar. `run stop` creates it (create_new)
/// to request a stop; every stop event (requested, escalated
/// with the identities verified at signal time, terminalized,
/// escalation-refused) is appended as one line, so a later
/// reader can tell who killed what. It is deliberately NOT a
/// sidecar field: the supervisor rewrites the whole sidecar
/// from its in-memory copy on every journal write, which could
/// clobber a concurrently written field. A stop journal beside
/// a terminal handle is inert; sweep ignores it.
fn stop_journal_path(engine_dir: &Path, run_id: &str) -> PathBuf {
    engine_dir.join(format!("{run_id}.stop"))
}

/// Whether a stop has been requested for this run (a regular
/// stop-journal file exists). Existence is all the supervisor
/// acts on; the journal's contents are for readers.
fn stop_requested(layout: &Layout, run_id: &str) -> bool {
    std::fs::symlink_metadata(stop_journal_path(&layout.engine, run_id))
        .map(|meta| meta.is_file() && !meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Append one event line to the stop journal. Best effort for
/// post-request events: the journal explains a stop, it never
/// gates one, so a failed append cannot fail supervision.
fn append_stop_event(layout: &Layout, run_id: &str, event: serde_json::Value) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    if let Ok(mut file) = options.open(stop_journal_path(&layout.engine, run_id)) {
        let _ = writeln!(file, "{event}");
    }
}

/// Create the stop journal with its `requested` event. Ok(true)
/// when this call created it, Ok(false) when a regular journal
/// already exists (a concurrent stop joins the same wait).
/// Anything else at the path (a symlink, a directory) refuses.
fn create_stop_journal(layout: &Layout, run_id: &str, grace_seconds: u64) -> Result<bool, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = stop_journal_path(&layout.engine, run_id);
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    match options.open(&path) {
        Ok(mut file) => {
            let line = serde_json::json!({
                "event": "requested",
                "at": now_rfc3339(),
                "grace_seconds": grace_seconds,
            });
            writeln!(file, "{line}")
                .and_then(|()| file.sync_all())
                .map_err(|e| {
                    let _ = std::fs::remove_file(&path);
                    format!("run {run_id} stop journal: {e}")
                })?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(false),
                _ => Err(format!("run {run_id} stop journal is not a regular file")),
            }
        }
        Err(e) => Err(format!("run {run_id} stop journal: {e}")),
    }
}

/// What one `stop_run` call decided, for the CLI to print.
/// Exit 0: the run is terminal (stopped, finished on its own,
/// or already terminal). Exit 75: refused by name, nothing
/// signaled (or, after escalation, still not terminal).
#[derive(Clone, Debug)]
pub struct StopReport {
    /// The run's id.
    pub run_id: String,
    /// Handle state at report time, wire spelling.
    pub state: String,
    /// `stopped`, `already-terminal`, `finished`, or `refused`.
    pub action: String,
    /// Stable short reason (`stop-requested`,
    /// `identity-unproven`, `sweep-owns`, `stop-too-early`, ...).
    pub reason: String,
    /// Process exit code the CLI should return: 0 or 75.
    pub exit_code: i32,
}

fn stop_refusal(run_id: &str, handle: Option<&RunHandle>, reason: &str) -> StopReport {
    StopReport {
        run_id: run_id.to_owned(),
        state: handle
            .map(|h| state_wire(h.state).to_owned())
            .unwrap_or_default(),
        action: "refused".to_owned(),
        reason: reason.to_owned(),
        exit_code: 75,
    }
}

/// Read and parse one handle by exact run id (the file stem is
/// the id; the JSON's own id must agree).
fn read_handle_by_id(layout: &Layout, run_id: &str) -> Result<RunHandle, String> {
    let text = read_regular_file_to_string(
        &layout.runs.join(format!("{run_id}.json")),
        MAX_STATE_JSON_BYTES,
    )
    .map_err(|_| format!("no such run {run_id}"))?;
    let handle: RunHandle =
        serde_json::from_str(&text).map_err(|e| format!("run {run_id} handle: {e}"))?;
    if handle.run_id != run_id {
        return Err(format!("run {run_id} handle names a different run"));
    }
    Ok(handle)
}

/// The recorded pid under `pid_key`, when it parses.
fn recorded_pid(identity: &serde_json::Value, pid_key: &str) -> Option<libc::pid_t> {
    libc::pid_t::try_from(identity.get(pid_key)?.as_i64()?).ok()
}

/// Whether this run's stop journal records a `terminalized`
/// event (graceful attribution for the stop report).
fn stop_journal_terminalized(layout: &Layout, run_id: &str) -> bool {
    read_regular_file_to_string(
        &stop_journal_path(&layout.engine, run_id),
        MAX_STATE_JSON_BYTES,
    )
    .map(|text| {
        text.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|v| v.get("event").and_then(|e| e.as_str()).map(str::to_owned))
                .as_deref()
                == Some("terminalized")
        })
    })
    .unwrap_or(false)
}

/// Report a handle that is terminal by the time stop looks.
fn stop_terminal_report(layout: &Layout, handle: &RunHandle, fresh: bool) -> StopReport {
    let (action, reason) = if !fresh {
        ("already-terminal", "already-terminal")
    } else if handle.state == RunState::Passed {
        ("finished", "validator-passed")
    } else if handle.state == RunState::Failed {
        ("finished", "validator-failed")
    } else if stop_journal_terminalized(layout, &handle.run_id) {
        ("stopped", "stop-requested")
    } else {
        ("finished", "could-not-run")
    };
    StopReport {
        run_id: handle.run_id.clone(),
        state: state_wire(handle.state).to_owned(),
        action: action.to_owned(),
        reason: reason.to_owned(),
        exit_code: 0,
    }
}

/// Write this run's terminal stop verdict from the stop side
/// (escalation only: the recorded owners are proven dead and
/// the caller holds the admission and claim locks, having
/// already retired the checkout under the claim lock alone —
/// sweep's decide/delete/writeback lock order). A
/// `row-appending` run is never rewritten here — its verdict
/// is genuinely unknown and sweep's row search owns it; a
/// `row-appended` verdict is preserved from the sidecar
/// exactly as sweep preserves it.
fn terminalize_stopped(
    layout: &Layout,
    handle: &mut RunHandle,
    sidecar: Option<&serde_json::Value>,
    cleanup: CleanupState,
    kept_reason: Option<String>,
) -> Result<CleanupState, String> {
    let phase = sidecar
        .and_then(|s| s.get("phase"))
        .and_then(|p| p.as_str());
    if phase == Some("row-appending") {
        return Err("row-append-unknown".to_owned());
    }
    if phase == Some("row-appended") {
        let passed = sidecar
            .and_then(|s| s.get("passed"))
            .and_then(|p| p.as_bool())
            .unwrap_or_else(|| {
                sidecar
                    .and_then(|s| s.get("validator_exit_code"))
                    .and_then(|v| v.as_i64())
                    == Some(0)
            });
        handle.state = if passed {
            RunState::Passed
        } else {
            RunState::Failed
        };
        handle.outcome = Some(if passed { "pass" } else { "fail" }.to_owned());
        handle.exit_code = sidecar
            .and_then(|s| s.get("validator_exit_code"))
            .and_then(|v| v.as_i64())
            .or(Some(if passed { 0 } else { 1 }));
    } else {
        handle.state = RunState::CouldNotRun;
        handle.outcome = Some("no_result".to_owned());
        handle.exit_code = Some(75);
    }
    handle.cleanup = cleanup;
    write_handle(layout, handle)?;
    let mut sidecar = sidecar.cloned().unwrap_or_else(
        || serde_json::json!({"schema": ENGINE_SCHEMA, "run_id": handle.run_id.as_str()}),
    );
    let mut stop_note = serde_json::json!({
        "action": "terminalized",
        "reason": "stop-requested",
        "by": "stop",
        "at": now_rfc3339(),
    });
    if let Some(why) = &kept_reason {
        if let serde_json::Value::Object(fields) = &mut stop_note {
            fields.insert("kept_reason".to_owned(), serde_json::json!(why));
        }
    }
    let _ = set_sidecar_field(layout, &handle.run_id, &mut sidecar, "stop", stop_note);
    if cleanup == CleanupState::Done {
        prune_lock_files(layout, &handle.run_id);
    }
    append_stop_event(
        layout,
        &handle.run_id,
        serde_json::json!({
            "event": "terminalized",
            "at": now_rfc3339(),
            "by": "stop",
            "state": state_wire(handle.state),
        }),
    );
    Ok(cleanup)
}

/// Stop one run: journal the request, let its supervisor kill
/// the validator group and write `could-not-run` /
/// `stop-requested`, and escalate only when that does not
/// happen within `grace_seconds` (0 escalates at once; the
/// grace is an operator control, never a progress budget).
///
/// Nothing is signaled on any refusal, and every refusal
/// before the journal exists leaves no stop file behind:
/// a malformed recorded identity is `identity-unproven`, a
/// run nobody owns is `sweep-owns`, and a run still inside its
/// admission window (claim held, life lock not yet taken) is
/// `stop-too-early`. Escalation re-verifies the recorded
/// supervisor/validator identities (pid + start ticks + boot
/// id, recorded pids only) immediately before signaling,
/// journals exactly what it verified, kills the supervisor
/// pid and then the validator's process group, and — once
/// both are proven dead and the life lock is free —
/// terminalizes from this side under the claim lock through
/// the same retirement proofs sweep uses. A grandchild that
/// called `setsid` escapes the group kill by design; if it
/// also holds the inherited life fd the run stays
/// nonterminal and this reports `stop-incomplete`.
/// `Err` is the usage class (CLI exit 2).
pub fn stop_run(
    project: &ProjectConfig,
    source_repo: &Path,
    run_id: &str,
    grace_seconds: u64,
) -> Result<StopReport, String> {
    if !valid_run_id(run_id) {
        return Err(format!("invalid run id {run_id:?}"));
    }
    if !project.state_dir.exists() {
        return Err(format!("no such run {run_id}"));
    }
    let layout = Layout::validated(&project.state_dir, false)?;
    // Phase 1 — validate and journal under the admission lock,
    // so the probe cannot race a start's lock creation and the
    // decision cannot race sweep's phase A. Every refusal in
    // this phase returns before the stop file is created.
    {
        let admission_file = open_lock_file(&layout.admission_lock, false)
            .map_err(|_| format!("no such run {run_id}"))?;
        admission_file
            .lock_exclusive()
            .map_err(|e| format!("admission lock: {e}"))?;
        let handle = read_handle_by_id(&layout, run_id)?;
        if is_terminal(handle.state) {
            return Ok(stop_terminal_report(&layout, &handle, false));
        }
        let sidecar = read_sidecar(&layout, run_id);
        if layout.engine.join(format!("{run_id}.json")).exists() && sidecar.is_none() {
            return Ok(stop_refusal(run_id, Some(&handle), "identity-unproven"));
        }
        let life_held = lock_held(&life_lock_path(&layout.engine, run_id));
        // `stop-too-early` below also covers a claim held by
        // an in-flight sweep: either way, retry once the run
        // is owned or settled — never guess at ownership here.
        let claim_held = lock_held(&claim_lock_path(&layout.engine, run_id));
        if !life_held && claim_held {
            return Ok(stop_refusal(run_id, Some(&handle), "stop-too-early"));
        }
        if !life_held {
            return Ok(stop_refusal(run_id, Some(&handle), "sweep-owns"));
        }
        let unproven = sidecar.as_ref().is_some_and(|s| {
            (s.get("supervisor").is_some() && recorded_supervisor_alive(s).is_none())
                || (s.get("validator").is_some() && recorded_validator_alive(s).is_none())
        });
        if unproven {
            return Ok(stop_refusal(run_id, Some(&handle), "identity-unproven"));
        }
        create_stop_journal(&layout, run_id, grace_seconds)?;
    }
    // Phase 2 — graceful condition wait: the supervisor's own
    // wait loop polls the stop journal and terminalizes. The
    // owner vanishing (both locks free, still nonterminal)
    // short-circuits to escalation, never a spin.
    let grace_deadline = Instant::now().checked_add(Duration::from_secs(grace_seconds));
    loop {
        if let Ok(handle) = read_handle_by_id(&layout, run_id) {
            if is_terminal(handle.state) {
                return Ok(stop_terminal_report(&layout, &handle, true));
            }
        }
        if !lock_held(&life_lock_path(&layout.engine, run_id))
            && !lock_held(&claim_lock_path(&layout.engine, run_id))
        {
            break;
        }
        if matches!(grace_deadline, Some(d) if Instant::now() >= d) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Phase 3 — escalation. A supervisor that is already
    // finishing (validator exited, row append in flight or
    // done) is never killed: its verdict is real or genuinely
    // unknown, and the settle wait below reports it. Otherwise
    // pin both recorded identities by pidfd FIRST (verified
    // after the open, so the numbers can be reused by
    // strangers afterwards without the fds ever naming them),
    // journal what was verified, and only then signal — the
    // validator group BEFORE the supervisor, so a zombie
    // leader's still-pinned group (whose members may hold no
    // life fd, like Python test workers) dies before its
    // parent is killed and the leader reaped.
    let mut handle = read_handle_by_id(&layout, run_id)?;
    if is_terminal(handle.state) {
        return Ok(stop_terminal_report(&layout, &handle, true));
    }
    let sidecar = read_sidecar(&layout, run_id);
    let phase = sidecar
        .as_ref()
        .and_then(|s| s.get("phase"))
        .and_then(|p| p.as_str());
    let finishing = matches!(
        phase,
        Some("validator-exited" | "row-appending" | "row-appended")
    );
    if !finishing {
        let supervisor = sidecar.as_ref().and_then(|s| s.get("supervisor")).cloned();
        let validator = sidecar.as_ref().and_then(|s| s.get("validator")).cloned();
        let supervisor_target = supervisor
            .as_ref()
            .map(|identity| pidfd_target(identity, "pid", false));
        let validator_target = validator
            .as_ref()
            .map(|identity| pidfd_target(identity, "pgid", true));
        if matches!(supervisor_target, Some(KillTarget::Unproven))
            || matches!(validator_target, Some(KillTarget::Unproven))
        {
            // The journal stays in place: the supervisor may
            // still honor the request on its own.
            append_stop_event(
                &layout,
                run_id,
                serde_json::json!({
                    "event": "escalation-refused",
                    "at": now_rfc3339(),
                    "reason": "identity-unproven",
                }),
            );
            return Ok(stop_refusal(run_id, Some(&handle), "identity-unproven"));
        }
        if matches!(validator_target, Some(KillTarget::Pinned(_)))
            || matches!(supervisor_target, Some(KillTarget::Pinned(_)))
        {
            append_stop_event(
                &layout,
                run_id,
                serde_json::json!({
                    "event": "escalated",
                    "at": now_rfc3339(),
                    "supervisor": supervisor,
                    "validator": validator,
                }),
            );
        }
        let mut kill_failed: Option<(&str, i32)> = None;
        if let Some(KillTarget::Pinned(target)) = &validator_target {
            if let Err(errno) = pidfd_kill(target, true) {
                kill_failed = Some(("validator-group", errno));
            }
        }
        if kill_failed.is_none() {
            if let Some(KillTarget::Pinned(target)) = &supervisor_target {
                if let Err(errno) = pidfd_kill(target, false) {
                    kill_failed = Some(("supervisor", errno));
                }
            }
        }
        if let Some((which, errno)) = kill_failed {
            // The journal already says `escalated`; record
            // that the signal did not land and refuse rather
            // than terminalize over processes that may live.
            append_stop_event(
                &layout,
                run_id,
                serde_json::json!({
                    "event": "escalation-failed",
                    "at": now_rfc3339(),
                    "target": which,
                    "errno": errno,
                }),
            );
            return Ok(stop_refusal(run_id, Some(&handle), "escalation-failed"));
        }
    }
    // Settle: the owner may still write the verdict (the sync
    // path after its validator group dies); only when both
    // recorded identities are proven dead and the life lock is
    // free does this side terminalize, under admission + claim.
    let settle_deadline = Instant::now().checked_add(Duration::from_secs(600));
    loop {
        if let Ok(current) = read_handle_by_id(&layout, run_id) {
            if is_terminal(current.state) {
                return Ok(stop_terminal_report(&layout, &current, true));
            }
            handle = current;
        }
        let sidecar_now = read_sidecar(&layout, run_id);
        let supervisor_dead = sidecar_now
            .as_ref()
            .map(|s| s.get("supervisor").is_none() || recorded_supervisor_alive(s) == Some(false))
            .unwrap_or(true);
        let validator_dead = sidecar_now
            .as_ref()
            .map(|s| s.get("validator").is_none() || recorded_validator_alive(s) == Some(false))
            .unwrap_or(true);
        if supervisor_dead && validator_dead && !lock_held(&life_lock_path(&layout.engine, run_id))
        {
            // Sweep's lock order: decide and claim under the
            // admission lock, delete under the claim lock
            // alone (a tree walk must never block every start),
            // then write the verdict back under admission.
            let decided = {
                let admission_file = open_lock_file(&layout.admission_lock, false).ok();
                let admitted = admission_file
                    .as_ref()
                    .map(|f| f.lock_exclusive().is_ok())
                    .unwrap_or(false);
                if admitted {
                    if let Ok(current) = read_handle_by_id(&layout, run_id) {
                        if is_terminal(current.state) {
                            return Ok(stop_terminal_report(&layout, &current, true));
                        }
                        handle = current;
                    }
                    open_lock_file(&claim_lock_path(&layout.engine, run_id), true)
                        .ok()
                        .and_then(|f| f.try_lock_exclusive().ok().map(|()| f))
                } else {
                    None
                }
            };
            if let Some(_claim) = decided {
                let sidecar_now = read_sidecar(&layout, run_id);
                let phase_now = sidecar_now
                    .as_ref()
                    .and_then(|s| s.get("phase"))
                    .and_then(|p| p.as_str());
                if phase_now == Some("row-appending") {
                    return Ok(stop_refusal(run_id, Some(&handle), "row-append-unknown"));
                }
                let (cleanup, kept_reason) = match retire_journaled_checkout(
                    &layout,
                    &handle,
                    sidecar_now.as_ref(),
                    source_repo,
                    false,
                ) {
                    RetireOutcome::Retired | RetireOutcome::Absent => (CleanupState::Done, None),
                    RetireOutcome::Kept(why) => (CleanupState::Pending, Some(why)),
                };
                let admission_file = open_lock_file(&layout.admission_lock, false).ok();
                let admitted = admission_file
                    .as_ref()
                    .map(|f| f.lock_exclusive().is_ok())
                    .unwrap_or(false);
                if admitted {
                    if let Ok(current) = read_handle_by_id(&layout, run_id) {
                        if is_terminal(current.state) {
                            return Ok(stop_terminal_report(&layout, &current, true));
                        }
                        // The claim lock makes this run ours
                        // alone; a changed handle is external
                        // tampering — leave it for sweep.
                        if current.state != handle.state || current.commit != handle.commit {
                            return Ok(stop_refusal(
                                run_id,
                                Some(&handle),
                                "handle-changed-under-stop",
                            ));
                        }
                        handle = current;
                    }
                    let sidecar_now = read_sidecar(&layout, run_id);
                    match terminalize_stopped(
                        &layout,
                        &mut handle,
                        sidecar_now.as_ref(),
                        cleanup,
                        kept_reason,
                    ) {
                        Ok(_) => return Ok(stop_terminal_report(&layout, &handle, true)),
                        Err(reason) => {
                            return Ok(stop_refusal(run_id, Some(&handle), &reason));
                        }
                    }
                }
            }
        }
        if matches!(settle_deadline, Some(d) if Instant::now() >= d) {
            return Ok(stop_refusal(run_id, Some(&handle), "stop-incomplete"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Terminal handle write + report for the no-row outcomes
/// (refused / could-not-run). Never writes a ledger row.
#[allow(clippy::too_many_arguments)]
fn no_row_finish(
    layout: &Layout,
    handle: &mut RunHandle,
    state: RunState,
    reason: &str,
    checkout: Option<PathBuf>,
    log: PathBuf,
) -> Result<RunReport, String> {
    handle.state = state;
    handle.outcome = Some("no_result".to_owned());
    handle.exit_code = Some(75);
    // A failed terminal-handle write (a full disk is exactly when
    // could-not-run happens) must not turn this outcome into a
    // usage error: report 75 and name the stale handle, exactly
    // as the appended-row path does.
    let reason = if write_handle(layout, handle).is_ok() {
        reason.to_owned()
    } else {
        format!("{reason}; terminal-handle-write-failed")
    };
    Ok(RunReport {
        run_id: handle.run_id.clone(),
        state: if state == RunState::Refused {
            "refused".to_owned()
        } else {
            "could-not-run".to_owned()
        },
        exit_code: 75,
        row_written: false,
        reason,
        checkout,
        log,
    })
}

/// Reset SIGCHLD to its default disposition for this
/// process. The wait loop peeks at the validator with waitid
/// WNOWAIT and reaps it itself; an inherited SIGCHLD SIG_IGN
/// would auto-reap children under it (ECHILD forever, and
/// the pgid recyclable before the kill). peek_exited still
/// treats any residual waitid failure as a wait failure
/// rather than spinning.
fn reset_sigchld() {
    // SAFETY: plain disposition reset for this process.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
}

/// Execute one synchronous run. `append` spools and fans out the
/// terminal event (the caller owns writer construction); its
/// error names the refusal while the batch stays spooled.
/// `Err` is the usage/config class (CLI exit 2): an unresolvable
/// commit, an empty validate command, an invalid branch or run
/// id, or state that cannot be created.
pub fn execute(
    project: &ProjectConfig,
    request: &RunRequest,
    append: &mut dyn FnMut(&RawEvent) -> Result<(), String>,
) -> Result<RunReport, String> {
    match admit(project, request)? {
        AdmitOutcome::Finished(report) => Ok(report),
        AdmitOutcome::Admitted(admitted) => supervise_admitted(project, *admitted, append, false),
    }
}

/// Set close-on-exec on one inherited supervisor fd. The
/// parent's dup2 onto the fixed fd numbers clears the flag
/// so the fds survive exec into this process; restoring it
/// here — before anything is spawned — keeps every child
/// this supervisor ever starts (git, connectors, anything
/// they daemonize) from inheriting the life lock. The
/// validator's own pre_exec clears it again, for the
/// validator only, by design.
fn set_fd_cloexec(fd: i32) -> Result<(), String> {
    // SAFETY: fcntl on an fd number the parent handed us.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(format!(
            "supervisor fd {fd} cloexec: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Verify an inherited fd really is this run's held life
/// lock: same (dev, inode) as the lock path, and flock-able
/// on the same open file description the parent locked (a
/// different description of the same file would block).
fn verify_life_fd(layout: &Layout, run_id: &str, life_file: &File) -> Result<(), String> {
    use fs2::FileExt;
    let expected = std::fs::symlink_metadata(life_lock_path(&layout.engine, run_id))
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| identity_of(&meta));
    let actual = life_file.metadata().ok().map(|meta| identity_of(&meta));
    if expected.is_none() || actual != expected {
        return Err(format!("run {run_id} supervisor life lock fd mismatch"));
    }
    life_file
        .try_lock_exclusive()
        .map_err(|e| format!("run {run_id} supervisor life lock not held: {e}"))?;
    Ok(())
}

/// Detached supervisor entry: reconstruct one admitted run
/// from its journal in a fresh process and supervise it. The
/// life lock arrives as an inherited fd (the same open file
/// description the admitting parent locked, so ownership
/// never lapses). The whole admitted run is rebuilt and
/// verified BEFORE the ready handshake is written, so a
/// corrupt journal takes the parent's EOF path to a
/// synchronous could-not-run; materialize happens only after
/// the handshake.
pub fn supervise_detached(
    project: &ProjectConfig,
    run_id: &str,
    source_repo: &Path,
    life_fd_raw: i32,
    ready_fd_raw: i32,
    append: &mut dyn FnMut(&RawEvent) -> Result<(), String>,
) -> Result<RunReport, String> {
    use std::os::unix::io::{FromRawFd, OwnedFd};
    // FIRST, before any child can be spawned: the inherited
    // fds arrived with close-on-exec cleared (dup2); restore
    // it so nothing this process ever execs inherits the life
    // lock. (The fd-number environment is stripped by the
    // supervisor's own entry point, not here, so this
    // function stays free of process-global mutation and is
    // safe to call from a multi-threaded test binary.)
    set_fd_cloexec(life_fd_raw)?;
    set_fd_cloexec(ready_fd_raw)?;
    // Own both inherited fds from here on: every early
    // refusal below closes them instead of leaking the raw
    // numbers for the life of the process.
    // SAFETY: the parent spawned this process with exactly
    // these inherited fds.
    let life_owned = unsafe { OwnedFd::from_raw_fd(life_fd_raw) };
    let ready_owned = unsafe { OwnedFd::from_raw_fd(ready_fd_raw) };
    reset_sigchld();
    // Belt to the parent's pre_exec ignore: a detached
    // supervisor must never die with its caller's terminal.
    // SAFETY: plain disposition set for this process.
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    if !valid_run_id(run_id) {
        return Err(format!("invalid run id {run_id:?}"));
    }
    let layout = Layout::validated(&project.state_dir, false)?;
    let handle_text = read_regular_file_to_string(
        &layout.runs.join(format!("{run_id}.json")),
        MAX_STATE_JSON_BYTES,
    )
    .map_err(|_| format!("no such run {run_id}"))?;
    let handle: RunHandle =
        serde_json::from_str(&handle_text).map_err(|e| format!("run {run_id} handle: {e}"))?;
    if handle.run_id != run_id {
        return Err(format!("run {run_id} handle names a different run"));
    }
    if handle.state != RunState::Materializing {
        return Err(format!(
            "run {run_id} is not awaiting supervision (state {:?})",
            handle.state
        ));
    }
    let mut sidecar = read_sidecar(&layout, run_id)
        .ok_or_else(|| format!("run {run_id} has no readable sidecar"))?;
    let life_file = File::from(life_owned);
    verify_life_fd(&layout, run_id, &life_file)?;
    let identity = supervisor_identity()
        .ok_or_else(|| format!("run {run_id} supervisor identity unproven"))?;
    set_sidecar_field(&layout, run_id, &mut sidecar, "supervisor", identity)?;
    let floor = sidecar
        .get("floor")
        .ok_or_else(|| format!("run {run_id} sidecar has no floor"))?;
    let text = |value: Option<&serde_json::Value>| -> Result<String, String> {
        value
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .ok_or_else(|| format!("run {run_id} sidecar is incomplete"))
    };
    let admitted = AdmittedRun {
        checkout: layout.checkouts.join(run_id),
        log: layout.logs.join(format!("{run_id}.log")),
        result_file: PathBuf::from(text(sidecar.get("result_file"))?),
        target: handle.commit.clone(),
        target_tree: text(sidecar.get("target_tree"))?,
        floor_sha: text(floor.get("sha"))?,
        floor_tree: text(floor.get("tree"))?,
        observed_at: text(floor.get("observed_at"))?,
        fetched: floor
            .get("fetched")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| format!("run {run_id} sidecar is incomplete"))?,
        started_at: handle
            .started_at
            .clone()
            .ok_or_else(|| format!("run {run_id} sidecar is incomplete"))?,
        host: short_hostname(),
        claim_file: None,
        admission_file: None,
        repo_buf: source_repo
            .canonicalize()
            .unwrap_or_else(|_| source_repo.to_path_buf()),
        layout,
        handle,
        sidecar,
        life_file,
    };
    let ready_result = {
        let mut ready = File::from(ready_owned);
        ready.write_all(b"ready\n").and_then(|()| ready.flush())
    };
    if let Err(error) = ready_result {
        let _ = admitted.fail("supervisor-spawn-failed");
        return Err(format!("supervisor ready handshake: {error}"));
    }
    supervise_admitted(project, admitted, append, true)
}

/// Admission half of a run: claim the run id, fetch and prove
/// the floor under the admission lock, journal handle and
/// sidecar, and take the life lock. Refusals finish
/// synchronously ([`AdmitOutcome::Finished`]) with no checkout
/// and no row; an admitted run is durable and owned (claim +
/// admission + life locks held) and supervision has not
/// started, so it can be handed to a detached supervisor.
pub fn admit(project: &ProjectConfig, request: &RunRequest) -> Result<AdmitOutcome, String> {
    reset_sigchld();
    if project.validate_command.is_empty() {
        return Err("no validate command configured ([validate] command)".to_owned());
    }
    let branch = project.validate_branch.as_str();
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid [validate] branch {branch:?}"));
    }
    if let Some(remote) = &project.validate_remote {
        if remote.is_empty() || remote.starts_with('-') || remote.contains('/') {
            return Err(format!("invalid [validate] remote {remote:?}"));
        }
    }
    let run_id = match &request.run_id {
        Some(id) if valid_run_id(id) => id.clone(),
        Some(id) => return Err(format!("invalid run id {id:?}")),
        None => mint_run_id(),
    };
    // Canonicalize the source once: every later git call runs
    // with `-C <repo>`, so a relative source path would
    // re-resolve against the repo itself when used as the
    // clone source argument. An unresolvable path keeps its
    // given spelling and fails at the first git call as before.
    let repo_buf = request
        .source_repo
        .canonicalize()
        .unwrap_or_else(|_| request.source_repo.clone());
    let repo = &repo_buf;
    // The branch must be a real branch name, never a rev syntax
    // trick: "main~5" would silently lower the floor.
    match git(repo, &["check-ref-format", "--branch", branch], false) {
        Ok(name) if name == branch => {}
        _ => return Err(format!("invalid [validate] branch {branch:?}")),
    }
    let target = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{}^{{commit}}", request.commit),
        ],
        false,
    )?;
    if !crate::event::is_lower_hex40(&target) {
        return Err(format!(
            "commit {:?} did not resolve to an exact id",
            request.commit
        ));
    }
    let layout = Layout::open(&project.state_dir)?;
    // Host limits: one read per admission. The hard bounds
    // (host ceilings over the project request) decide beside
    // the floor proof below; warnings ride every run's
    // sidecar, and a missing file warns here too.
    let host_limits = crate::host_limits::load_effective(
        crate::host_limits::Reader::Run,
        crate::host_limits::slot_total_bytes(&project.state_dir),
    );
    for warning in &host_limits.warnings {
        eprintln!("local-ci-hub: warning: {warning}");
    }
    let bounds = crate::host_limits::admission_bounds(
        project.admission_slots,
        project.cleanup_pending_max,
        project.disk_floor_bytes,
        &host_limits,
    );
    let gate = crate::host_limits::count_gate_runs();
    let host = short_hostname();
    let started_at = now_rfc3339();
    let log = layout.logs.join(format!("{run_id}.log"));
    let checkout = layout.checkouts.join(&run_id);
    let mut handle = RunHandle {
        schema: SCHEMA.to_owned(),
        run_id: run_id.clone(),
        commit: target.clone(),
        cell: request.cell.clone(),
        state: RunState::Admitted,
        cleanup: CleanupState::Done,
        outcome: None,
        exit_code: None,
        started_at: Some(started_at.clone()),
        host_limits_path: Some(host_limits.path.display().to_string()),
    };
    // Claim the run id under the admission lock BEFORE writing
    // anything else: a reused id refuses without touching the
    // existing run's handle, sidecar, log, or slot accounting
    // (the event_id is this host's namespaced run id, so reuse
    // here would also poison the ledger read path with two
    // bodies under one id).
    let admission_file =
        open_lock_file(&layout.admission_lock, true).map_err(|e| format!("admission lock: {e}"))?;
    admission_file
        .lock_exclusive()
        .map_err(|e| format!("admission lock: {e}"))?;
    if layout.runs.join(format!("{run_id}.json")).exists()
        || layout.engine.join(format!("{run_id}.json")).exists()
        || stop_journal_path(&layout.engine, &run_id).exists()
    {
        return Err(format!("run id {run_id} is already used"));
    }
    // Hold the per-run claim lock from this claim until the life
    // lock takes over after journaling. Sweep treats a held claim
    // lock as live ownership, so the fetch/admission window
    // between the Admitted handle and the life lock can never be
    // reconciled as an orphan under a live start.
    let claim_file = open_lock_file(&claim_lock_path(&layout.engine, &run_id), true)
        .map_err(|e| format!("run claim lock: {e}"))?;
    if claim_file.try_lock_exclusive().is_err() {
        return Err(format!("run id {run_id} is already used"));
    }
    write_handle(&layout, &handle)?;
    let _admission_unlock = fs2::FileExt::unlock(&admission_file);
    // Fetch BEFORE admission proper: a stalled fetch must never
    // block every other run start behind the global lock. Only
    // the floor observation and proof need the lock.
    let fetch = request.fetch_floor.unwrap_or(project.fetch_floor);
    let observed_ref = match &project.validate_remote {
        Some(remote) => format!("refs/remotes/{remote}/{branch}"),
        None => format!("refs/heads/{branch}"),
    };
    if fetch {
        if let Some(remote) = &project.validate_remote {
            let refspec = format!("+refs/heads/{branch}:{observed_ref}");
            // Concurrent fetches into the same tracking ref can
            // lose the ref lock; that one transient failure is
            // retried once (bounded git generally is #2543).
            let fetch_once =
                |repo: &Path| git(repo, &["fetch", "--no-tags", remote, &refspec], true);
            let fetched = match fetch_once(repo) {
                Ok(_) => Ok(()),
                Err(error)
                    if error.contains("cannot lock ref")
                        || error.contains("Unable to create") && error.contains(".lock") =>
                {
                    fetch_once(repo).map(|_| ())
                }
                Err(error) => Err(error),
            };
            if fetched.is_err() {
                return Ok(AdmitOutcome::Finished(no_row_finish(
                    &layout,
                    &mut handle,
                    RunState::CouldNotRun,
                    "floor-fetch-failed",
                    None,
                    log,
                )?));
            }
        }
    }
    // Admission: one lock serializes the count, the floor
    // observation, and the journal write, so two concurrent starts
    // cannot both pass the cap or observe different floors.
    admission_file
        .lock_exclusive()
        .map_err(|e| format!("admission lock: {e}"))?;
    let (live, pending) = count_runs(&layout, Some(&run_id));
    if let Some(reason) =
        crate::host_limits::bounds_refusal(&bounds, live, pending, free_bytes(&project.state_dir))
    {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::Refused,
            reason,
            None,
            log,
        )?));
    }
    if project.mem_available_floor_bytes > 0 || project.max_loadavg_1m.is_some() {
        let mem_avail = if project.mem_available_floor_bytes > 0 {
            Some(crate::host_limits::mem_available_bytes())
        } else {
            None
        };
        let load_1m = if project.max_loadavg_1m.is_some() {
            crate::host_limits::loadavg_1m()
        } else {
            None
        };
        if let Some(reason) = crate::host_limits::host_headroom_refusal(
            project.mem_available_floor_bytes,
            project.max_loadavg_1m,
            mem_avail,
            load_1m,
        ) {
            return Ok(AdmitOutcome::Finished(no_row_finish(
                &layout,
                &mut handle,
                RunState::Refused,
                reason,
                None,
                log,
            )?));
        }
    }
    // Floor observation, under the lock: prove the target
    // contains the observed tip.
    let floor_sha = match git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{observed_ref}^{{commit}}"),
        ],
        false,
    ) {
        Ok(sha) if crate::event::is_lower_hex40(&sha) => sha,
        _ => {
            return Ok(AdmitOutcome::Finished(no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "floor-unobservable",
                None,
                log,
            )?));
        }
    };
    let (Ok(floor_tree), Ok(target_tree)) = (
        git(
            repo,
            &["rev-parse", &format!("{floor_sha}^{{tree}}")],
            false,
        ),
        git(repo, &["rev-parse", &format!("{target}^{{tree}}")], false),
    ) else {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "floor-tree-unobservable",
            None,
            log,
        )?));
    };
    if !is_ancestor(repo, &floor_sha, &target) {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "floor-not-ancestor",
            None,
            log,
        )?));
    }
    let observed_at = now_rfc3339();
    // Journal BEFORE the checkout exists: handle (cleanup pending)
    // and sidecar are durable first, so a kill at any later point
    // leaves sweepable debt, never silent litter.
    let result_file = layout.results.join(format!("{run_id}.result.json"));
    handle.state = RunState::Materializing;
    handle.cleanup = CleanupState::Pending;
    if write_handle(&layout, &handle).is_err() {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "handle-write-failed",
            None,
            log,
        )?));
    }
    let sidecar = serde_json::json!({
            "schema": ENGINE_SCHEMA,
            "run_id": run_id.as_str(),
            "phase": "materializing",
            "materialization": {
                "kind": "clone-shared",
                "source_repo": repo.display().to_string(),
            },
            "commit": target.as_str(),
            "target_tree": target_tree.as_str(),
            "checkout": checkout.display().to_string(),
            "log": format!("{run_id}.log"),
            "result_file": result_file.display().to_string(),
            "command": project.validate_command,
            "floor": {
                "ref": observed_ref.as_str(),
                "sha": floor_sha.as_str(),
                "tree": floor_tree.as_str(),
                "observed_at": observed_at.as_str(),
                "fetched": fetch && project.validate_remote.is_some(),
            },
            "submodules": "not-initialized",
            "host_limits": host_limits.sidecar_json(&bounds, &gate),
            "live_at_admission": live,
            "cleanup_pending_at_admission": pending,
    });
    let sidecar_result = write_sidecar(&layout, &run_id, &sidecar);
    if sidecar_result.is_err() {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "sidecar-write-failed",
            None,
            log,
        )?));
    }
    // The life lock marks this supervisor as the run's owner for
    // admission counting; held until the terminal handle lands.
    // From the journal on, failures are could-not-run, not usage.
    let life_file = match open_lock_file(&life_lock_path(&layout.engine, &run_id), true) {
        Ok(file) => file,
        Err(_) => {
            return Ok(AdmitOutcome::Finished(no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "life-lock-failed",
                None,
                log,
            )?));
        }
    };
    if life_file.try_lock_exclusive().is_err() {
        return Ok(AdmitOutcome::Finished(no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "run-already-executing",
            None,
            log,
        )?));
    }
    Ok(AdmitOutcome::Admitted(Box::new(AdmittedRun {
        layout,
        handle,
        sidecar,
        repo_buf,
        target,
        target_tree,
        floor_sha,
        floor_tree,
        observed_at,
        fetched: fetch && project.validate_remote.is_some(),
        checkout,
        log,
        result_file,
        started_at,
        host,
        claim_file: Some(claim_file),
        admission_file: Some(admission_file),
        life_file,
    })))
}

/// Supervision half of a run: materialize, run the validator,
/// append the terminal row, and write the terminal handle.
/// Runs in the admitting process for a synchronous start, or
/// in a detached supervisor process (which reconstructed the
/// admitted run from its journal) for a detached start.
fn supervise_admitted(
    project: &ProjectConfig,
    admitted: AdmittedRun,
    append: &mut dyn FnMut(&RawEvent) -> Result<(), String>,
    detached: bool,
) -> Result<RunReport, String> {
    use std::os::unix::process::CommandExt;
    reset_sigchld();
    let AdmittedRun {
        layout,
        mut handle,
        mut sidecar,
        repo_buf,
        target,
        target_tree,
        floor_sha,
        floor_tree,
        observed_at,
        fetched,
        checkout,
        log,
        result_file,
        started_at,
        host,
        claim_file,
        admission_file,
        life_file,
    } = admitted;
    let repo = &repo_buf;
    let run_id = handle.run_id.clone();
    // Ownership handoff: the life lock is held (by this
    // process, or inherited by the supervisor), so the claim
    // lock and the admission lock can both go. In a detached
    // supervisor both are None here: the parent released them
    // after the ready handshake.
    drop(claim_file);
    if let Some(file) = &admission_file {
        let _ = fs2::FileExt::unlock(file);
    }
    drop(admission_file);
    // Materialize the exact commit and prove it. From here on
    // the run is journaled: every engine error is a terminal
    // could-not-run (75), never a usage error, and a checkout
    // whose child is known dead is removed at once.
    let checkout_text = checkout.display().to_string();
    let repo_text = repo.display().to_string();
    // The checkout path must be absent before cloning: clone
    // refuses a non-empty destination, and the known-dead
    // cleanup below may only ever delete a tree this run
    // created. Anything already there is not ours to delete
    // — finish could-not-run with cleanup pending and let
    // sweep's proofs decide. The sidecar kind is rewritten
    // first: journaled as clone-shared, sweep would route
    // this pre-existing directory to the clone walk and
    // delete it; as "preexisting" it falls into
    // checkout-kind-unknown and sweep keeps it for good.
    if std::fs::symlink_metadata(&checkout).is_ok() {
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "materialization",
            serde_json::json!({
                "kind": "preexisting",
                "source_repo": repo.display().to_string(),
            }),
        );
        handle.cleanup = CleanupState::Pending;
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "materialization-checkout-exists",
            Some(checkout),
            log,
        );
    }
    // Clone with its own ref store: --shared only borrows the
    // source object store through alternates, so materializing
    // reads the source and never writes its refs or config.
    // The clone runs from run-checkouts (never inside the
    // source), with an empty template so no caller-chosen
    // config or hooks seed the new .git. Origin is removed
    // before the detached checkout, so the validator has no
    // configured remote, push URL, or fetch path back into
    // the source at any point.
    let materialized = git_in_clone(
        &layout.checkouts,
        &[
            "clone",
            "--shared",
            "--no-checkout",
            "--template=",
            "--",
            &repo_text,
            &checkout_text,
        ],
    )
    .is_ok()
        && git_in_clone(&checkout, &["remote", "remove", "origin"]).is_ok()
        && git_in_clone(&checkout, &["checkout", "--detach", &target]).is_ok();
    if !materialized {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "materialization-failed",
            Some(checkout),
            log,
        );
    }
    // A fresh clone inherits no sparse config from the source,
    // so there is no sparse-disable step (and no shared-config
    // hazard) here. Any skip-worktree entry still means the
    // materialized tree is partial: refuse it as unproven
    // rather than run in it.
    let has_skip_worktree = git_in_clone(&checkout, &["ls-files", "-v"])
        .map(|listing| listing.lines().any(|line| line.starts_with('S')))
        .unwrap_or(true);
    if has_skip_worktree {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "materialization-sparse",
            Some(checkout),
            log,
        );
    }
    let head = git_in_clone(&checkout, &["rev-parse", "HEAD^{commit}"]).unwrap_or_default();
    let status = git_in_clone(
        &checkout,
        &["status", "--porcelain", "--untracked-files=no"],
    )
    .unwrap_or_else(|_| "?".to_owned());
    if head != target || !status.is_empty() {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "materialization-unproven",
            Some(checkout),
            log,
        );
    }
    handle.state = RunState::Running;
    if write_handle(&layout, &handle).is_err() {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "handle-write-failed",
            Some(checkout),
            log,
        );
    }
    // A stop that landed during materialization is honored
    // before anything spawns: no validator, no row.
    if stop_requested(&layout, &run_id) {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        append_stop_event(
            &layout,
            &run_id,
            serde_json::json!({
                "event": "terminalized",
                "at": now_rfc3339(),
                "by": "supervisor",
                "state": "could-not-run",
            }),
        );
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "stop-requested",
            Some(checkout),
            log,
        );
    }
    let classified_scope =
        match classify_scope(project, &checkout, &target, &floor_sha, &handle.cell) {
            Ok(scope) => scope,
            Err(_) => {
                handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
                return no_row_finish(
                    &layout,
                    &mut handle,
                    RunState::CouldNotRun,
                    "scope-classification-failed",
                    Some(checkout),
                    log,
                );
            }
        };
    let resolved_command = match resolve_scoped_command(project, classified_scope.as_deref()) {
        Ok(cmd) => cmd,
        Err(_) => {
            handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
            return no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "scope-classification-failed",
                Some(checkout),
                log,
            );
        }
    };
    if let Some(scope) = &classified_scope {
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "scope",
            serde_json::json!(scope),
        );
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "command",
            serde_json::json!(&resolved_command),
        );
    }
    // Supervise: own process group, streamed log, sanitized env.
    // A stale result file under this id can never be inherited:
    // the validator starts from absence.
    let _ = std::fs::remove_file(&result_file);
    install_signal_guard();
    let (log_file, log_err) = match File::create(&log).and_then(|f| f.try_clone().map(|c| (f, c))) {
        Ok(pair) => pair,
        Err(_) => {
            handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
            return no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "log-create-failed",
                Some(checkout),
                log,
            );
        }
    };
    let mut command = Command::new(&resolved_command[0]);
    clear_git_env(&mut command);
    command
        .args(&resolved_command[1..])
        .current_dir(&checkout)
        .env(RESULT_FILE_ENV, &result_file)
        .env_remove(SUPERVISOR_LIFE_FD_ENV)
        .env_remove(SUPERVISOR_READY_FD_ENV)
        .env_remove(SUPERVISOR_EXE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err))
        .process_group(0);
    if let Some(scope) = &classified_scope {
        command.env(SCOPE_ENV, scope);
    }
    // The validator (and only the validator) inherits the
    // life-lock fd: CLOEXEC is cleared in its pre_exec, after
    // fork, so no git child or daemon spawned earlier by this
    // engine can pin the slot. Slot liveness then follows the
    // whole group — the flock frees when the last holder exits
    // (a validator could flock-unlock the shared description;
    // that is trusted-code territory, like moving refs).
    {
        use std::os::unix::io::AsRawFd;
        let life_fd = life_file.as_raw_fd();
        // SAFETY: the closure runs in the child between fork and
        // exec and only calls fcntl on the inherited fd.
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(life_fd, libc::F_SETFD, 0);
                if detached {
                    // The supervisor ignores SIGHUP and an
                    // ignored disposition survives exec; the
                    // detached validator gets the default back.
                    // The synchronous path never touches it: an
                    // inherited SIG_IGN (nohup) stays ignored
                    // there, exactly as install_signal_guard
                    // promises. sigaction, not signal().
                    // SAFETY: zeroed is a valid empty action;
                    // only the disposition is replaced.
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = libc::SIG_DFL;
                    libc::sigemptyset(&mut action.sa_mask);
                    libc::sigaction(libc::SIGHUP, &action, std::ptr::null_mut());
                }
                Ok(())
            });
        }
    }
    // Block the stopping signals across spawn + pgid publish so
    // a signal in that window cannot orphan the validator (the
    // child's own mask is reset by Rust's spawn).
    let signal_set = stopping_signal_set();
    // SAFETY: zeroed is a valid empty sigset placeholder;
    // pthread_sigmask overwrites it with the previous mask.
    let mut previous_set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: plain mask manipulation in this thread.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &signal_set, &mut previous_set) };
    let run_started = Instant::now();
    let spawn_result = command.spawn();
    let mut child = match spawn_result {
        Ok(child) => child,
        Err(_) => {
            // Restore the mask before retiring/reporting, or the
            // rest of this path runs with stopping signals blocked
            // and a caller's Ctrl-C is silently lost.
            // SAFETY: restoring the caller's signal mask.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &previous_set, std::ptr::null_mut())
            };
            handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
            return no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "validator-spawn-failed",
                Some(checkout),
                log,
            );
        }
    };
    let pgid = child.id() as libc::pid_t;
    CHILD_PGID.store(pgid, std::sync::atomic::Ordering::SeqCst);
    // Journal the validator phase and identity for sweep/stop:
    // recorded-pid checks read only this pid's own stat file.
    if let Some(identity) = validator_identity(pgid) {
        let _ = set_sidecar_field(&layout, &run_id, &mut sidecar, "validator", identity);
    }
    let _ = set_sidecar_field(
        &layout,
        &run_id,
        &mut sidecar,
        "phase",
        serde_json::json!("validator-running"),
    );
    // While armed, the guard kills the group on every exit path
    // from here (error or unwind); the wait loop disarms it at
    // the one kill before the reap. Nothing removes the
    // checkout while the group may still live in it.
    let mut guard = GroupGuard::new(pgid);
    // SAFETY: restoring the caller's signal mask after publish.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &previous_set, std::ptr::null_mut()) };
    let deadline = (project.child_deadline_seconds > 0)
        .then(|| Duration::from_secs(project.child_deadline_seconds));
    let mut expired = false;
    let mut stopped = false;
    // Wait WITHOUT reaping first (WNOWAIT peek): the un-reaped
    // zombie pins its pid/pgid, so the group kill can never hit
    // a recycled pgid. Kill (and disarm) first, then reap; after
    // the reap the guard can never signal this pgid again. A
    // waitid failure is a wait failure, never a spin: with the
    // leader possibly auto-reaped, killing the group is still
    // the safer side (no orphaned grandchildren), and the reap
    // attempt yields no status, landing in validator-wait-failed.
    let exit_status = loop {
        match peek_exited(pgid) {
            Peek::Exited | Peek::Failed => {
                guard.kill_and_disarm();
                break child.wait().ok();
            }
            Peek::Running => {}
        }
        if matches!(deadline, Some(d) if run_started.elapsed() > d) {
            expired = true;
            guard.kill_and_disarm();
            break child.wait().ok();
        }
        // The peek above runs first on purpose: a validator
        // that already exited keeps its real verdict (the stop
        // arrived too late), never an invented could-not-run.
        if stop_requested(&layout, &run_id) {
            stopped = true;
            guard.kill_and_disarm();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let real_seconds = run_started.elapsed().as_secs_f64();
    // Journal the exit before any terminal path: a crash from
    // here on is what lets sweep preserve a row-appended verdict
    // instead of inventing could-not-run over a finished run.
    if let Some(status) = &exit_status {
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "validator_exit_code",
            serde_json::json!(status.code()),
        );
    }
    let _ = set_sidecar_field(
        &layout,
        &run_id,
        &mut sidecar,
        "phase",
        serde_json::json!("validator-exited"),
    );
    if expired {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "validator-deadline-exceeded",
            Some(checkout),
            log,
        );
    }
    let Some(exit_status) = exit_status else {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "validator-wait-failed",
            Some(checkout),
            log,
        );
    };
    // A requested stop owns this exit only when the validator
    // died by signal: either the loop above killed the group
    // for it, or `run stop`'s escalation did. A clean exit
    // code is never rewritten — a validator that exited
    // normally in the same instant the stop landed keeps its
    // real verdict, loop-side `stopped` notwithstanding.
    let stopped = exit_status.code().is_none() && (stopped || stop_requested(&layout, &run_id));
    if stopped {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        append_stop_event(
            &layout,
            &run_id,
            serde_json::json!({
                "event": "terminalized",
                "at": now_rfc3339(),
                "by": "supervisor",
                "state": "could-not-run",
            }),
        );
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "stop-requested",
            Some(checkout),
            log,
        );
    }
    // A signal-killed validator (OOM, an external kill) produced
    // no verdict: could-not-run, never a fail row.
    if exit_status.code().is_none() {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "validator-signaled",
            Some(checkout),
            log,
        );
    }
    let passed = exit_status.success();
    let validator_exit = exit_status.code().unwrap_or(1);
    // A moved checkout can never produce a row; a dirty one writes
    // an honest tree_dirty row that can never qualify.
    let head_after = git_in_clone(&checkout, &["rev-parse", "HEAD^{commit}"]).unwrap_or_default();
    if head_after != target {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "checkout-drifted",
            Some(checkout),
            log,
        );
    }
    let status_after = git_in_clone(
        &checkout,
        &["status", "--porcelain", "--untracked-files=no"],
    )
    .unwrap_or_else(|_| "?".to_owned());
    let tree_dirty = !status_after.is_empty();
    handle.state = RunState::Recording;
    if write_handle(&layout, &handle).is_err() {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "handle-write-failed",
            Some(checkout),
            log,
        );
    }
    let adapted = adapt_result_file(&result_file);
    let finished_at = now_rfc3339();
    let event = match build_event(
        project,
        &run_id,
        &target,
        &target_tree,
        &floor_sha,
        &floor_tree,
        &observed_at,
        fetched,
        &started_at,
        &finished_at,
        &host,
        passed,
        tree_dirty,
        real_seconds,
        adapted,
    ) {
        Ok(event) => event,
        Err(error) => {
            eprintln!("local-ci-hub: constructed row refused: {error}");
            handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
            return no_row_finish(
                &layout,
                &mut handle,
                RunState::CouldNotRun,
                "row-construction-failed",
                Some(checkout),
                log,
            );
        }
    };
    // Journal row-appending (with the event id) BEFORE the
    // append: a crash in between leaves the verdict genuinely
    // unknown, and sweep must search the spool/ledger for this
    // event instead of inventing could-not-run over a real row.
    // The journal is fail-closed: if it cannot be written, the
    // row is NOT appended — a row sweep cannot attribute is
    // worse than no row.
    let journaled = (|| -> Result<(), String> {
        if let Some(event_id) = event.get_str("event_id") {
            set_sidecar_field(
                &layout,
                &run_id,
                &mut sidecar,
                "event_id",
                serde_json::json!(event_id),
            )?;
        }
        set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "passed",
            serde_json::json!(passed),
        )?;
        set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "phase",
            serde_json::json!("row-appending"),
        )
    })();
    if journaled.is_err() {
        handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
        return no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "sidecar-write-failed",
            Some(checkout),
            log,
        );
    }
    let append_result = append(&event);
    if append_result.is_ok() {
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "passed",
            serde_json::json!(passed),
        );
        let _ = set_sidecar_field(
            &layout,
            &run_id,
            &mut sidecar,
            "phase",
            serde_json::json!("row-appended"),
        );
    }
    // Retire the checkout now (the group is already killed);
    // failure leaves journaled debt for sweep and never touches
    // the recorded verdict.
    handle.cleanup = retire_clone_known_dead(&layout, &run_id, &checkout);
    handle.state = if passed {
        RunState::Passed
    } else {
        RunState::Failed
    };
    handle.outcome = Some(if passed { "pass" } else { "fail" }.to_owned());
    handle.exit_code = Some(i64::from(validator_exit));
    // The append already happened: a failed terminal-handle
    // write must never report could-not-run / no-row over a row
    // that IS in the ledger. Report the run honestly and name
    // the stale handle (sweep reconciles it later).
    let handle_written = write_handle(&layout, &handle).is_ok();
    drop(guard);
    drop(life_file);
    let stale = if handle_written {
        String::new()
    } else {
        "; terminal-handle-write-failed".to_owned()
    };
    match append_result {
        Ok(()) => Ok(RunReport {
            run_id,
            state: if passed { "passed" } else { "failed" }.to_owned(),
            exit_code: if passed { 0 } else { 1 },
            row_written: true,
            reason: format!(
                "{}{stale}",
                if passed {
                    "validator-passed"
                } else {
                    "validator-failed"
                }
            ),
            checkout: Some(checkout),
            log,
        }),
        Err(reason) => Ok(RunReport {
            run_id,
            state: if passed { "passed" } else { "failed" }.to_owned(),
            exit_code: 1,
            row_written: false,
            reason: format!("append-refused: {reason}{stale}"),
            checkout: Some(checkout),
            log,
        }),
    }
}

/// `run doctor`: the host-limits report (the Python doctor's
/// host section): consulted path and file checks, every
/// effective value with its source, unknown keys and
/// fallbacks, charged versus parsed-not-enforced keys, the
/// resolved state root and any divergence, the read-only
/// gate count, free bytes against the floor, and the sweep
/// deferral state. Live headroom sampling is not evaluated
/// in v1 (no sampler lands with the hard bounds). Returns
/// the report JSON and whether every check passed; a missing
/// host file is an error here and only here.
pub fn doctor(project: &ProjectConfig) -> (serde_json::Value, bool) {
    let eff = crate::host_limits::load_effective(
        crate::host_limits::Reader::Doctor,
        crate::host_limits::slot_total_bytes(&project.state_dir),
    );
    let bounds = crate::host_limits::admission_bounds(
        project.admission_slots,
        project.cleanup_pending_max,
        project.disk_floor_bytes,
        &eff,
    );
    let (live, pending) = if project.state_dir.exists() {
        match Layout::validated(&project.state_dir, false) {
            Ok(layout) => count_runs(&layout, None),
            Err(_) => (0, 0),
        }
    } else {
        (0, 0)
    };
    let measure_root = if project.state_dir.exists() {
        &project.state_dir
    } else {
        &project.root
    };
    let (free, free_components) = crate::host_limits::measure_free_bytes(measure_root);
    let gate = crate::host_limits::count_gate_runs();
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let (deferred, defer_sources) = crate::host_limits::sweep_deferral(now_epoch);
    let mem_total = crate::host_limits::mem_total_bytes();
    let mut sanity: Vec<String> = Vec::new();
    if mem_total > 0 && eff.memory_max_bytes > mem_total {
        sanity.push("run_scope.memory_max_bytes exceeds MemTotal".to_owned());
    }
    let host_runs = eff.state_root.join("runs");
    let project_runs = project.state_dir.join("runs");
    let same_root = host_runs.canonicalize().ok() == project_runs.canonicalize().ok()
        && host_runs.canonicalize().is_ok();
    let other_handles = if !same_root && project_runs.is_dir() {
        std::fs::read_dir(&project_runs)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .map(|name| name.ends_with(".json"))
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let git_ok = Command::new("git")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let mut host_section = serde_json::json!({
        "limits": eff.as_json(),
        "headroom": {
            "signal": "not-evaluated",
            "note": "no live sampling in v1; admission charges hard bounds only",
        },
        "live": {
            "v": live,
            "p": pending,
            "cleanup_pending_max": eff.cleanup_pending_max,
        },
        "bounds": {
            "slots": bounds.slots,
            "slots_bound_by": bounds.slots_bound_by,
            "cleanup_threshold": bounds.cleanup_threshold,
            "disk_floor_bytes": bounds.disk_floor_bytes,
        },
        "charged_keys": [
            "admission.max_concurrent_validation_runs",
            "admission.cleanup_pending_max",
            "admission.slot_fs_min_free_bytes",
            "paths.state_root",
        ],
        "parsed_not_enforced_keys": [
            "run_scope.cpu_quota_cpus",
            "run_scope.memory_max_bytes",
            "run_scope.pids_max",
        ],
        "free": {
            "bytes": free,
            "floor": eff.slot_fs_min_free_bytes,
            "components": free_components,
        },
        "gate": {
            "g": match gate.runs { Some(n) => serde_json::json!(n), None => serde_json::json!("unknown") },
            "g_cap": gate.cap,
            "note": gate.note,
            "reads_host_limits": false,
        },
        "sweep_deferral": {"deferred": deferred, "sources": defer_sources},
        "other_root_handles": other_handles,
        "state_dir_explicit": project.state_dir_explicit,
        "mem_total_bytes": mem_total,
        "sanity_errors": sanity,
        "unknown_key_errors": eff.unknown_keys,
        "state_root_problems": crate::host_limits::check_state_root(&eff.state_root),
    });
    if other_handles > 0 {
        host_section["other_root_error"] = serde_json::json!(format!(
            "run handles exist under another root {}; \
             cleanup debt there stays visible until swept or retired",
            project_runs.display()
        ));
    }
    let ok = git_ok
        && eff.errors.is_empty()
        && host_section["sanity_errors"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(false)
        && other_handles == 0;
    let report = serde_json::json!({
        "schema": "local-ci-hub/doctor/v1",
        "ok": ok,
        "checks": {
            "git": git_ok,
            "config": project.path.display().to_string(),
            "validate_command": project.validate_command,
            "provider": project.provider,
            "ledger": project.ledger_dir.display().to_string(),
            "host_limits": host_section,
        },
    });
    (report, ok)
}

/// Parse stdout from `[validate] scope_command`: either a single
/// non-empty scope token (no whitespace) or a JSON object with a
/// non-empty string `"scope"` field.
pub fn parse_scope_output(stdout: &str) -> Result<String, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("scope_command produced empty output".to_owned());
    }
    let scope = if trimmed.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("scope_command produced invalid JSON: {e}"))?;
        let Some(raw) = value.get("scope").and_then(serde_json::Value::as_str) else {
            return Err("scope_command JSON must contain a string \"scope\" field".to_owned());
        };
        raw.trim().to_owned()
    } else {
        trimmed.to_owned()
    };
    if scope.is_empty() || scope.chars().any(char::is_whitespace) {
        return Err(format!("scope_command produced invalid scope {scope:?}"));
    }
    Ok(scope)
}

/// Resolve the validator command argv for an optional classified
/// scope. When `scope_commands` is configured and non-empty, an
/// unknown scope fails closed.
pub fn resolve_scoped_command(
    project: &ProjectConfig,
    scope: Option<&str>,
) -> Result<Vec<String>, String> {
    match scope {
        None => Ok(project.validate_command.clone()),
        Some(name) => {
            if project.scope_commands.is_empty() {
                Ok(project.validate_command.clone())
            } else if let Some(cmd) = project.scope_commands.get(name) {
                Ok(cmd.clone())
            } else {
                Err(format!(
                    "classified scope {name:?} is not configured in [validate] scope_commands"
                ))
            }
        }
    }
}

fn classify_scope(
    project: &ProjectConfig,
    checkout: &Path,
    target: &str,
    floor_sha: &str,
    cell: &str,
) -> Result<Option<String>, String> {
    let Some(argv) = &project.scope_command else {
        return Ok(None);
    };
    if argv.is_empty() {
        return Err("empty [validate] scope_command".to_owned());
    }
    let mut cmd = Command::new(&argv[0]);
    clear_git_env(&mut cmd);
    let output = cmd
        .args(&argv[1..])
        .current_dir(checkout)
        .env(COMMIT_ENV, target)
        .env(FLOOR_SHA_ENV, floor_sha)
        .env(BRANCH_ENV, &project.validate_branch)
        .env(CELL_ENV, cell)
        .env_remove(SUPERVISOR_LIFE_FD_ENV)
        .env_remove(SUPERVISOR_READY_FD_ENV)
        .env_remove(SUPERVISOR_EXE_ENV)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("scope_command spawn failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "scope_command exited with status {:?}",
            output.status.code()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_scope_output(&stdout).map(Some)
}

/// Re-prove one row's floor evidence against a repository: the
/// shared shape/binding validator, then git proofs (floor is an
/// ancestor of target; both recorded trees match). This is the
/// CLI-layer verification command's core; `assess` never does I/O.
pub fn reprove_floor(row: &PyValue, source_repo: &Path) -> Result<(), String> {
    if let Some(reason) = crate::verdict::admission_floor_refusal(row) {
        return Err(reason);
    }
    let Some(evidence) = row.get("admission_floor_evidence") else {
        return Err("admission-floor-absent".to_owned());
    };
    let get = |key: &str| evidence.get(key).and_then(PyValue::as_str).unwrap_or("");
    let (target, floor) = (get("target_sha"), get("floor_sha"));
    if !is_ancestor(source_repo, floor, target) {
        return Err("floor-not-ancestor".to_owned());
    }
    for (sha, tree, name) in [
        (target, get("target_tree"), "target-tree-mismatch"),
        (floor, get("floor_tree"), "floor-tree-mismatch"),
    ] {
        match git(
            source_repo,
            &["rev-parse", &format!("{sha}^{{tree}}")],
            false,
        ) {
            Ok(actual) if actual == tree => {}
            _ => return Err(name.to_owned()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ProjectConfig {
        let mut project = ProjectConfig::defaults(&PathBuf::from("."));
        project.repo = Some("toy".to_owned());
        project.team = "team".to_owned();
        project.producer = "toy-producer".to_owned();
        project
    }

    #[test]
    fn adapt_result_mirrors_the_python_adapter() {
        let raw = parse(
            r#"{"executed_tests": 10, "passed_tests": -1,
                "test_results": {"totals": {"passed_tests": 10, "filtered_tests": 0}},
                "failures": ["a", "b"], "profile": "full", "selection_mode": "",
                "coverage": {"x": 1}, "known_gaps": ["g1"], "junk": true}"#,
        )
        .expect("parses");
        let adapted: std::collections::BTreeMap<String, PyValue> =
            adapt_result(&raw).into_iter().collect();
        assert_eq!(adapted["executed_tests"], PyValue::Int("10".into()));
        // Negative top-level value falls back to the nested totals.
        assert_eq!(adapted["passed_tests"], PyValue::Int("10".into()));
        assert_eq!(adapted["filtered_tests"], PyValue::Int("0".into()));
        // A list counts by length; an empty string is dropped.
        assert_eq!(adapted["failures"], PyValue::Int("2".into()));
        assert_eq!(adapted["profile"], s("full"));
        assert!(!adapted.contains_key("selection_mode"));
        assert!(!adapted.contains_key("junk"));
        assert_eq!(adapted["known_gaps"], PyValue::Array(vec![s("g1")]));
    }

    #[test]
    fn constructed_event_carries_top_level_scope_and_valid_evidence() {
        let sha = "a".repeat(40);
        let floor = "b".repeat(40);
        let event = build_event(
            &project(),
            "run-1",
            &sha,
            &"c".repeat(40),
            &floor,
            &"d".repeat(40),
            "2030-01-01T00:00:00Z",
            false,
            "2030-01-01T00:00:00Z",
            "2030-01-01T00:01:00Z",
            "host1",
            true,
            false,
            60.0,
            vec![
                ("executed_tests".to_owned(), PyValue::Int("10".into())),
                ("passed_tests".to_owned(), PyValue::Int("10".into())),
                ("filtered_tests".to_owned(), PyValue::Int("0".into())),
                ("gates_run".to_owned(), PyValue::Int("5".into())),
                ("gates_expected".to_owned(), PyValue::Int("5".into())),
                (
                    "coverage".to_owned(),
                    PyValue::Object(vec![
                        ("planned_test_nodes".to_owned(), PyValue::Int("10".into())),
                        ("executed_test_nodes".to_owned(), PyValue::Int("10".into())),
                        ("zero_executed_nodes".to_owned(), PyValue::Array(vec![])),
                        ("absent_nodes".to_owned(), PyValue::Array(vec![])),
                    ]),
                ),
            ],
        )
        .expect("event builds");
        assert_eq!(event.get_str("profile"), Some("full"));
        assert_eq!(event.get_str("selection_mode"), Some("full"));
        let row = event.get("legacy_row").expect("legacy_row");
        assert_eq!(row.get("profile").and_then(PyValue::as_str), Some("full"));
        assert_eq!(
            row.get("selection_mode").and_then(PyValue::as_str),
            Some("full")
        );
        assert_eq!(crate::verdict::admission_floor_refusal(row), None);
        let (ok, reason) =
            crate::verdict::row_qualifies(row, &sha, &crate::verdict::Policy::default());
        assert!(ok, "writer-constructed row qualifies: {reason}");
    }

    #[test]
    fn run_id_validation_rejects_path_escapes_and_dots() {
        assert!(valid_run_id("run-1_ok"));
        assert!(!valid_run_id("run-1.engine"));
        assert!(!valid_run_id("admission"));
        assert!(!valid_run_id("../x"));
        assert!(!valid_run_id("a/b"));
        assert!(!valid_run_id(".hidden"));
        assert!(!valid_run_id(""));
        assert!(valid_run_id(&mint_run_id()));
    }

    #[test]
    fn regular_file_reads_refuse_a_fifo_without_hanging() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/test-tmp");
        std::fs::create_dir_all(&dir).expect("test tmp dir");
        let fifo = dir.join(format!("guard-fifo-{}", std::process::id()));
        let _ = std::fs::remove_file(&fifo);
        let made = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        assert!(read_regular_file_to_string(&fifo, 1024).is_err());
        assert!(!lock_held(&fifo));
        let _ = std::fs::remove_file(&fifo);
    }

    #[test]
    fn dirfd_walk_removes_specials_and_readonly_dirs_without_following() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state = base.join("state");
        let checkout = state.join("run-checkouts/run-walk");
        std::fs::create_dir_all(checkout.join("readonly/sub")).expect("tree dirs");
        std::fs::write(checkout.join("readonly/sub/file.txt"), "x\n").expect("file");
        // A 0o600 directory has no search bit: descend only
        // after fchmod adds owner wx through its own fd.
        std::fs::create_dir_all(checkout.join("nosearch")).expect("nosearch dir");
        std::fs::write(checkout.join("nosearch/file.txt"), "x\n").expect("nosearch file");
        {
            let mut perms = std::fs::metadata(checkout.join("nosearch"))
                .expect("nosearch meta")
                .permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o600);
            std::fs::set_permissions(checkout.join("nosearch"), perms).expect("chmod 600");
        }
        // A symlink pointing outside, a FIFO, and a socket are
        // unlinked by name, never opened.
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).expect("outside dir");
        std::fs::write(outside.join("keep.txt"), "keep\n").expect("outside file");
        std::os::unix::fs::symlink(&outside, checkout.join("escape")).expect("symlink");
        let made = Command::new("mkfifo")
            .arg(checkout.join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        // Bind via a short relative name in a child: this
        // worktree's absolute path exceeds SUN_LEN. The guard
        // kills the holder even if an assertion below panics,
        // so a failed run never leaks a 3600-second sleeper.
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let listener = KillOnDrop(
            Command::new("/usr/bin/python3")
                .arg("-c")
                .arg("import socket,time; s=socket.socket(socket.AF_UNIX); s.bind('sock'); time.sleep(3600)")
                .current_dir(&checkout)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("socket holder spawns"),
        );
        let sock_deadline = Instant::now() + Duration::from_secs(120);
        while !checkout.join("sock").exists() {
            assert!(Instant::now() < sock_deadline, "socket never appeared");
            std::thread::sleep(Duration::from_millis(25));
        }
        // Read-only directories once the tree is built.
        for dir in [checkout.join("readonly/sub"), checkout.join("readonly")] {
            let mut perms = std::fs::metadata(&dir).expect("dir meta").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o500);
            std::fs::set_permissions(&dir, perms).expect("chmod readonly");
        }
        let layout = Layout::validated(&state, true).expect("layout validates");
        let root_identity = dir_identity(&checkout).expect("checkout identity");
        remove_tree_at(&layout, "run-walk", root_identity).expect("walk removes the tree");
        assert!(!checkout.exists());
        assert!(outside.join("keep.txt").exists(), "symlink target intact");
        // The checkout root itself as a symlink is refused,
        // never followed into its target.
        std::os::unix::fs::symlink(&outside, state.join("run-checkouts/run-walk"))
            .expect("root symlink");
        let outside_identity = dir_identity(&outside).expect("outside identity");
        assert!(remove_tree_at(&layout, "run-walk", outside_identity).is_err());
        assert!(
            outside.join("keep.txt").exists(),
            "root symlink target intact"
        );
        drop(listener);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dirfd_walk_identity_guards_refuse() {
        // A slash in the run id can never name a directory.
        let layout = Layout::for_state_dir(Path::new("/nonexistent-state"));
        assert!(remove_tree_at(&layout, "a/b", (0, 0)).is_err());
        // An unreported child mount id is a refusal, exactly
        // like a different mount.
        assert!(same_mount((1, 2), None).is_err());
        assert!(same_mount((1, 2), Some((1, 3))).is_err());
        assert!(same_mount((1, 2), Some((1, 2))).is_ok());
        // The entry bound fires inside list_dir, before a whole
        // directory is read into memory, and leaves the tree.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("walk-bound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let checkout = base.join("state/run-checkouts/run-bound");
        std::fs::create_dir_all(&checkout).expect("bound tree");
        for i in 0..5 {
            std::fs::write(checkout.join(format!("f{i}.txt")), "x\n").expect("bound file");
        }
        let layout = Layout::validated(&base.join("state"), true).expect("layout validates");
        let root_identity = dir_identity(&checkout).expect("checkout identity");
        // A layout that never captured the run-checkouts
        // identity refuses before any open (fail closed, never
        // a quiet skip of the compare).
        let unproven = Layout::for_state_dir(&base.join("state"));
        let err = remove_tree_at(&unproven, "run-bound", root_identity)
            .expect_err("unproven layout refuses");
        assert!(err.contains("identity unproven"), "{err}");
        assert!(checkout.exists(), "unproven refusal leaves the tree");
        let err = remove_tree_bounded(&layout, "run-bound", root_identity, 3)
            .expect_err("entry bound refuses");
        assert!(err.contains("entry bound"), "{err}");
        assert!(checkout.exists(), "bound refusal leaves the tree");
        // The opened run-checkouts fd itself must still be the
        // directory the layout validated: a layout carrying a
        // different directory's identity refuses before the
        // walk opens the checkout root.
        let mut wrong = Layout::validated(&base.join("state"), true).expect("layout validates");
        wrong.checkouts_identity = dir_identity(&base);
        let err = remove_tree_at(&wrong, "run-bound", root_identity)
            .expect_err("checkouts identity refuses");
        assert!(err.contains("identity changed"), "{err}");
        assert!(checkout.exists(), "identity refusal leaves the tree");
        // The opened checkout root must be the directory the
        // caller proved identity on: a different expected
        // identity refuses and leaves the tree.
        let wrong_root = dir_identity(&base).expect("base identity");
        let err =
            remove_tree_at(&layout, "run-bound", wrong_root).expect_err("root identity refuses");
        assert!(err.contains("root identity changed"), "{err}");
        assert!(checkout.exists(), "root identity refusal leaves the tree");
        remove_tree_at(&layout, "run-bound", root_identity)
            .expect("unbounded-enough walk removes it");
        // A slash run id against a real nested tree: the walk
        // validates the id itself, so RESOLVE_BENEATH never
        // gets to accept "a/b" as a two-component path.
        let nested = base.join("state/run-checkouts/a/b");
        std::fs::create_dir_all(&nested).expect("nested tree");
        std::fs::write(nested.join("keep.txt"), "keep\n").expect("nested file");
        assert!(remove_tree_at(&layout, "a/b", (0, 0)).is_err());
        assert!(nested.join("keep.txt").exists(), "slash id deletes nothing");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retire_refuses_swapped_run_checkouts() {
        // Layout validated against the real dirs; then
        // run-checkouts is swapped for a symlink to a sentinel
        // tree. Retirement must refuse on the stored identity,
        // before any deletion is contemplated.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state = base.join("state");
        let layout = Layout::validated(&state, true).expect("layout validates");
        let sentinel = base.join("sentinel");
        std::fs::create_dir_all(sentinel.join("run-swap")).expect("sentinel tree");
        std::fs::write(sentinel.join("run-swap/keep.txt"), "keep\n").expect("sentinel file");
        std::fs::rename(&layout.checkouts, base.join("real-checkouts")).expect("move real");
        std::os::unix::fs::symlink(&sentinel, &layout.checkouts).expect("swap in symlink");
        let handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: "run-swap".to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Materializing,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        let outcome = retire_journaled_checkout(&layout, &handle, None, &state, false);
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why) if why == "checkout-path-unproven"),
            "swapped root must refuse"
        );
        assert!(
            sentinel.join("run-swap/keep.txt").exists(),
            "sentinel intact"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retire_refuses_unproven_layout_identities() {
        // A layout that never captured its root identities
        // proves nothing: retirement refuses before any git or
        // walk step, and the checkout stays.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("unproven-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state = base.join("state");
        let validated = Layout::validated(&state, true).expect("layout validates");
        let checkout = validated.checkouts.join("run-unproven");
        std::fs::create_dir_all(&checkout).expect("checkout dir");
        std::fs::write(checkout.join("keep.txt"), "keep\n").expect("checkout file");
        let unproven = Layout::for_state_dir(&validated.state_dir);
        let handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: "run-unproven".to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Materializing,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        let outcome =
            retire_journaled_checkout(&unproven, &handle, None, &validated.state_dir, false);
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why) if why == "checkout-path-unproven"),
            "unproven layout must refuse"
        );
        assert!(checkout.join("keep.txt").exists(), "checkout intact");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retire_clone_shared_states() {
        // Clone retirement at every state a crash can leave:
        // between clone and checkout (HEAD is still the clone
        // default, not the target), an intact clone at the
        // target, a drifted post-materialization HEAD, and a
        // sidecar naming another source. Only the first two
        // delete, and always through the walk.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("cloneretire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let source = base.join("source");
        std::fs::create_dir_all(&source).expect("source dir");
        git(&source, &["init", "-q", "-b", "main", "."], false).expect("source init");
        std::fs::write(source.join("code.txt"), "v1\n").expect("code v1");
        git(&source, &["add", "-A"], false).expect("add v1");
        git(
            &source,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-qm",
                "one",
            ],
            false,
        )
        .expect("commit one");
        let c1 = git(&source, &["rev-parse", "HEAD"], false).expect("c1");
        std::fs::write(source.join("code.txt"), "v2\n").expect("code v2");
        git(&source, &["add", "-A"], false).expect("add v2");
        git(
            &source,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-qm",
                "two",
            ],
            false,
        )
        .expect("commit two");
        let c2 = git(&source, &["rev-parse", "HEAD"], false).expect("c2");
        let layout = Layout::validated(&base.join("state"), true).expect("layout validates");
        let clone_into = |run_id: &str, checkout_target: Option<&str>| -> PathBuf {
            let checkout = layout.checkouts.join(run_id);
            git(
                &source,
                &[
                    "clone",
                    "--shared",
                    "--no-checkout",
                    "--",
                    &source.display().to_string(),
                    &checkout.display().to_string(),
                ],
                false,
            )
            .expect("clone");
            if let Some(target) = checkout_target {
                git(&checkout, &["checkout", "--detach", target], false).expect("checkout");
                git(&checkout, &["remote", "remove", "origin"], false).expect("remove origin");
            }
            checkout
        };
        let handle = |run_id: &str, commit: &str, state: RunState| RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: run_id.to_owned(),
            commit: commit.to_owned(),
            cell: String::new(),
            state,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        let sidecar = |source_repo: &Path| {
            serde_json::json!({
                "materialization": {
                    "kind": "clone-shared",
                    "source_repo": source_repo.display().to_string()
                }
            })
        };
        // Crash between clone and checkout: HEAD is the clone
        // default (c2), the journaled target is c1, and the run
        // never left materializing. The walk retires it.
        let partial = clone_into("run-clone-partial", None);
        let outcome = retire_journaled_checkout(
            &layout,
            &handle("run-clone-partial", &c1, RunState::Materializing),
            Some(&sidecar(&source)),
            &source,
            false,
        );
        assert!(
            matches!(outcome, RetireOutcome::Retired),
            "partial clone retires"
        );
        assert!(!partial.exists(), "partial clone gone");
        // Intact clone at the target, terminal handle.
        let intact = clone_into("run-clone-intact", Some(&c2));
        let outcome = retire_journaled_checkout(
            &layout,
            &handle("run-clone-intact", &c2, RunState::Passed),
            Some(&sidecar(&source)),
            &source,
            false,
        );
        assert!(
            matches!(outcome, RetireOutcome::Retired),
            "intact clone retires"
        );
        assert!(!intact.exists(), "intact clone gone");
        // Post-materialization HEAD elsewhere: kept by name.
        let drifted = clone_into("run-clone-drifted", Some(&c2));
        let outcome = retire_journaled_checkout(
            &layout,
            &handle("run-clone-drifted", &c1, RunState::Passed),
            Some(&sidecar(&source)),
            &source,
            false,
        );
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why) if why == "checkout-commit-mismatch"),
            "drifted clone kept"
        );
        assert!(drifted.exists(), "drifted clone intact");
        // Sidecar naming another source: kept by name.
        let outcome = retire_journaled_checkout(
            &layout,
            &handle("run-clone-drifted", &c2, RunState::Passed),
            Some(&sidecar(&base)),
            &source,
            false,
        );
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why) if why == "checkout-source-mismatch"),
            "source mismatch kept"
        );
        assert!(drifted.exists(), "mismatched clone intact");
        // A planted unrelated repository at the journaled
        // path, under a Materializing handle: no origin and
        // no alternates tie it to the configured source, so
        // the materializing relaxation must not delete it.
        let planted = layout.checkouts.join("run-clone-planted");
        std::fs::create_dir_all(&planted).expect("planted dir");
        git(&planted, &["init", "-q", "-b", "main", "."], false).expect("planted init");
        std::fs::write(planted.join("x.txt"), "unrelated\n").expect("planted file");
        git(&planted, &["add", "-A"], false).expect("planted add");
        git(
            &planted,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-qm",
                "unrelated",
            ],
            false,
        )
        .expect("planted commit");
        let outcome = retire_journaled_checkout(
            &layout,
            &handle("run-clone-planted", &c1, RunState::Materializing),
            Some(&sidecar(&source)),
            &source,
            false,
        );
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why) if why == "checkout-clone-unproven"),
            "planted repo kept"
        );
        assert!(planted.join("x.txt").exists(), "planted repo intact");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn kept_needs_operator_matches_only_the_stable_classes() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("keptclass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let layout = Layout::validated(&base.join("state"), true).expect("layout validates");
        let handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: "run-kept".to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::CouldNotRun,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        for (reason, expected) in [
            ("checkout-gitless-leftover", true),
            ("checkout-gitless-leftover: depth bound", true),
            ("checkout-kind-unknown", true),
            ("row-append-unknown", true),
            ("unbound", false),
            ("bounded-by-nothing", false),
            ("checkout-gitless-leftoverXYZ", false),
            ("checkout-gitless-leftover:no-space", false),
        ] {
            let sidecar = serde_json::json!({"sweep": {"kept_reason": reason}});
            write_sidecar(&layout, "run-kept", &sidecar).expect("sidecar writes");
            assert_eq!(
                kept_needs_operator(&layout, &handle),
                expected,
                "reason {reason:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retire_carries_walk_bound_reason() {
        // A gitless leftover past the walk's depth bound stays
        // pending with the walk's own reason carried after the
        // stable operator class, not a generic label alone.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("retirebound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state = base.join("state");
        let layout = Layout::validated(&state, true).expect("layout validates");
        // The configured source is this test's own scratch
        // repository: retire's `git worktree remove` must
        // never run against the enclosing real repository
        // (the state dir lives under its target tree).
        let source = base.join("source");
        std::fs::create_dir_all(&source).expect("scratch source dir");
        git(&source, &["init", "-q", "-b", "main", "."], false).expect("scratch source init");
        let checkout = layout.checkouts.join("run-deepbound");
        let mut deep = checkout.clone();
        for _ in 0..70 {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).expect("deep gitless tree");
        let handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: "run-deepbound".to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Materializing,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        let sidecar = serde_json::json!({
            "materialization": {
                "kind": "linked-worktree",
                "source_repo": source.display().to_string()
            }
        });
        let outcome = retire_journaled_checkout(&layout, &handle, Some(&sidecar), &source, false);
        assert!(
            matches!(outcome, RetireOutcome::Kept(ref why)
                if why.starts_with("checkout-gitless-leftover:") && why.contains("depth bound")),
            "walk bound reason must reach the operator"
        );
        assert!(checkout.exists(), "bound refusal leaves the tree");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn write_atomic_never_uses_the_predictable_temp_name() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("atomic-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("atomic dir");
        let target = base.join("handle.json");
        // Occupy the old predictable temp name with a FIFO: a
        // writer still using it would block or fail here.
        let predictable = base.join(format!("handle.tmp-{}", std::process::id()));
        let made = Command::new("mkfifo")
            .arg(&predictable)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        write_atomic(&target, "{\"ok\":true}").expect("atomic write succeeds");
        assert_eq!(
            std::fs::read_to_string(&target).expect("written"),
            "{\"ok\":true}"
        );
        assert!(predictable.exists(), "predictable temp untouched");
        let leftovers = std::fs::read_dir(&base)
            .expect("list dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 1, "only the planted FIFO remains");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn find_appended_row_caps_oversized_lines_and_files() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("findrow-{}", std::process::id()));
        let spool = base.join("spool");
        let ledger = base.join("ledger");
        std::fs::create_dir_all(&spool).expect("spool dir");
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        // One line past the per-line cap, then the wanted row
        // in a second file: the search completes and finds it.
        let big = "a".repeat(17 * 1024 * 1024);
        std::fs::write(spool.join("big.jsonl"), format!("{big}\n")).expect("big line");
        std::fs::write(
            spool.join("row.jsonl"),
            "{\"event_id\":\"evt-x@h\",\"run_id\":\"run-x\"}\n",
        )
        .expect("row line");
        let sidecar = serde_json::json!({"event_id": "evt-x@h"});
        assert!(find_appended_row(&spool, &ledger, Some(&sidecar), "run-x"));
        // With no journaled event id, the run-id fallback does
        // not match a different run.
        assert!(!find_appended_row(&spool, &ledger, None, "run-y"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dirfd_walk_refuses_beyond_depth_bound() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("walk-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state = base.join("state");
        let mut deep = state.join("run-checkouts/run-deep");
        std::fs::create_dir_all(&deep).expect("deep root");
        for _ in 0..70 {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).expect("deep tree");
        let layout = Layout::validated(&state, true).expect("layout validates");
        let root_identity =
            dir_identity(&state.join("run-checkouts/run-deep")).expect("deep root identity");
        let err =
            remove_tree_at(&layout, "run-deep", root_identity).expect_err("depth bound refuses");
        assert!(err.contains("depth bound"), "{err}");
        assert!(
            state.join("run-checkouts/run-deep").exists(),
            "refused walk leaves the tree"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bracket_depth_ignores_strings() {
        assert_eq!(json_bracket_depth(r#"{"a": ["[[[", {"b": 1}]}"#), 3);
        assert_eq!(json_bracket_depth("[[[[x"), 4);
        assert_eq!(json_bracket_depth(r#""\"[[""#), 0);
    }

    #[test]
    fn recorded_supervisor_and_validator_liveness() {
        // Both recorded identities report live for a running
        // sleeper and dead after it is reaped; a malformed
        // identity is unproven, never alive.
        let mut child = Command::new("sleep")
            .arg("3600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sleep spawns");
        let pid = child.id() as libc::pid_t;
        let ticks = process_start_ticks(pid).expect("start ticks");
        let boot = boot_id().expect("boot id");
        let sidecar = serde_json::json!({
            "supervisor": {"pid": pid, "start_ticks": ticks, "boot_id": boot},
            "validator": {"pgid": pid, "start_ticks": ticks, "boot_id": boot},
        });
        assert_eq!(recorded_supervisor_alive(&sidecar), Some(true));
        assert_eq!(recorded_validator_alive(&sidecar), Some(true));
        child.kill().expect("kill sleeper");
        // Killed but not yet reaped by us: a zombie still has
        // a stat file with its start ticks, but it is dead and
        // must not read as live (its adoptive parent may lag
        // reaping under load, and sweep must not stall on it).
        let backstop = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            // An independent read of the stat state field, not
            // the helper under test, so a broken helper cannot
            // make this wait spin into its backstop.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let state = stat
                .rsplit_once(')')
                .map(|parts| parts.1)
                .and_then(|rest| rest.split_whitespace().next());
            if matches!(state, Some("Z" | "X" | "x")) {
                break;
            }
            assert!(
                std::time::Instant::now() < backstop,
                "killed sleeper never became a zombie"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(process_is_zombie(pid));
        assert_eq!(recorded_supervisor_alive(&sidecar), Some(false));
        assert_eq!(recorded_validator_alive(&sidecar), Some(false));
        child.wait().expect("reap sleeper");
        assert_eq!(recorded_supervisor_alive(&sidecar), Some(false));
        assert_eq!(recorded_validator_alive(&sidecar), Some(false));
        let malformed = serde_json::json!({"supervisor": {"pid": "nope"}});
        assert_eq!(recorded_supervisor_alive(&malformed), None);
    }

    #[test]
    fn restored_cloexec_keeps_supervisor_children_off_the_life_lock() {
        // The supervisor arrives with the life fd's CLOEXEC
        // cleared by the parent's dup2. Restoring it first
        // thing means a child it spawns (and anything that
        // child daemonizes) cannot hold the lock past the
        // supervisor's own exit.
        use std::os::unix::io::AsRawFd;
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("cloexec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("base dir");
        let lock_path = base.join("life.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .expect("lock file");
        use fs2::FileExt;
        file.try_lock_exclusive().expect("lock held");
        // Simulate arrival: CLOEXEC cleared by the parent dup2.
        // SAFETY: fcntl on our own open fd.
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
        set_fd_cloexec(file.as_raw_fd()).expect("cloexec restored");
        let child = KillOnDrop(
            Command::new("sleep")
                .arg("3600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("sleeper spawns"),
        );
        // Wait until the child has actually exec'd sleep:
        // before exec its fd table still mirrors this
        // process, cloexec fds included.
        let comm_path = format!("/proc/{}/comm", child.0.id());
        let backstop = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if std::fs::read_to_string(&comm_path)
                .map(|comm| comm.trim() == "sleep")
                .unwrap_or(false)
            {
                break;
            }
            assert!(
                std::time::Instant::now() < backstop,
                "spawned child never exec'd sleep"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let fd_dir = format!("/proc/{}/fd", child.0.id());
        let canonical = lock_path.canonicalize().expect("canonical lock");
        let holds = std::fs::read_dir(&fd_dir)
            .expect("child fd dir")
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                std::fs::read_link(entry.path())
                    .map(|target| target == canonical)
                    .unwrap_or(false)
            });
        assert!(!holds, "spawned child inherited the life lock fd");
        drop(file);
        let second = std::fs::OpenOptions::new()
            .write(true)
            .open(&lock_path)
            .expect("second open");
        // Condition wait, not a single try: a sibling test's
        // child spawned inside the brief cleared-CLOEXEC
        // window above can hold the lock until it exits, which
        // its own test bounds to seconds.
        let backstop = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match second.try_lock_exclusive() {
                Ok(()) => break,
                Err(error) => {
                    assert!(
                        std::time::Instant::now() < backstop,
                        "lock never freed while the child still sleeps: {error}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
        drop(child);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn supervise_detached_refuses_wrong_life_fd_and_incomplete_sidecar() {
        // Reconstruction refusals happen BEFORE the ready
        // byte: a wrong life fd mismatches, and a sidecar
        // missing fetched refuses as incomplete (never a
        // silently defaulted floor).
        use std::os::unix::io::AsRawFd;
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("suprefuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut project = ProjectConfig::defaults(&base);
        project.state_dir = base.join("state");
        let layout = Layout::validated(&project.state_dir, true).expect("layout validates");
        let run_id = "run-suprefuse";
        let mut handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: run_id.to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Materializing,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: Some("2026-11-30T00:00:00Z".to_owned()),
            host_limits_path: None,
        };
        write_handle(&layout, &handle).expect("handle writes");
        handle.state = RunState::Materializing;
        let sidecar = serde_json::json!({
            "schema": ENGINE_SCHEMA,
            "run_id": run_id,
            "phase": "materializing",
            "commit": handle.commit.clone(),
            "target_tree": "b".repeat(40),
            "checkout": layout.checkouts.join(run_id).display().to_string(),
            "result_file": layout.results.join(format!("{run_id}.result.json")).display().to_string(),
            "floor": {"sha": "c".repeat(40), "tree": "d".repeat(40), "observed_at": "2026-11-30T00:00:00Z"},
            "materialization": {"kind": "clone-shared", "source_repo": base.display().to_string()},
        });
        write_sidecar(&layout, run_id, &sidecar).expect("sidecar writes");
        // Wrong life fd: an unrelated temp file.
        let wrong = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(base.join("wrong.lock"))
            .expect("wrong file");
        // SAFETY: dup of our own open fd for the call to own.
        let wrong_dup = unsafe { libc::fcntl(wrong.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        assert!(wrong_dup >= 0);
        let mut pipe_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let mut append = |_event: &RawEvent| Ok(());
        let err = supervise_detached(&project, run_id, &base, wrong_dup, pipe_fds[1], &mut append)
            .expect_err("wrong life fd refuses");
        assert!(err.contains("life lock fd mismatch"), "{err}");
        // A second, independent open of the real lock file
        // while the first open still holds it: same identity,
        // but a different open file description, so the
        // supervisor must refuse it as not held.
        use fs2::FileExt;
        let life =
            open_lock_file(&life_lock_path(&layout.engine, run_id), true).expect("life lock opens");
        life.try_lock_exclusive().expect("life lock held");
        let second_life = open_lock_file(&life_lock_path(&layout.engine, run_id), true)
            .expect("second life lock opens");
        // SAFETY: dup of our own independent open fd for the
        // call to own; the dup keeps the second description.
        let second_dup = unsafe { libc::fcntl(second_life.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        assert!(second_dup >= 0);
        let mut pipe2_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe2_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let err = supervise_detached(
            &project,
            run_id,
            &base,
            second_dup,
            pipe2_fds[1],
            &mut append,
        )
        .expect_err("second open of held life lock refuses");
        assert!(err.contains("life lock not held"), "{err}");
        drop(second_life);
        // Correct life fd, incomplete sidecar (no fetched).
        let life_dup = unsafe { libc::fcntl(life.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        assert!(life_dup >= 0);
        let mut pipe3_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe3_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let err = supervise_detached(&project, run_id, &base, life_dup, pipe3_fds[1], &mut append)
            .expect_err("incomplete sidecar refuses");
        assert!(err.contains("sidecar is incomplete"), "{err}");
        // The ready pipes saw no ready byte. Their write ends
        // were owned (and closed) by the calls above; only
        // our read ends remain to close.
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe2_fds[0]);
            libc::close(pipe3_fds[0]);
        }
        drop(life);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pidfd_target_pins_and_kills_only_the_verified_process() {
        // The MUST-fix mechanism: open the pidfd first, verify
        // ticks/boot/namespace after the open, then signal
        // through the fd. A single kill reaches exactly the
        // sleeper; a group kill reaches leader + grandchild;
        // pid 1 and this process itself are never targets.
        use std::os::unix::process::CommandExt;
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let identity_for = |pid: libc::pid_t, key: &str| {
            let mut identity = serde_json::json!({
                "start_ticks": process_start_ticks(pid).expect("ticks"),
                "boot_id": boot_id().expect("boot"),
                "pid_ns": pid_namespace().expect("ns"),
            });
            identity[key] = serde_json::json!(pid);
            identity
        };
        // Guards: init and self are unproven, never signaled.
        let init = serde_json::json!({"pid": 1, "start_ticks": 0, "boot_id": "x"});
        assert!(matches!(
            pidfd_target(&init, "pid", false),
            KillTarget::Unproven
        ));
        let me = identity_for(std::process::id() as libc::pid_t, "pid");
        assert!(matches!(
            pidfd_target(&me, "pid", false),
            KillTarget::Unproven
        ));
        // Single kill through the pinned fd.
        let mut sleeper = KillOnDrop(
            Command::new("sleep")
                .arg("3600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("sleeper spawns"),
        );
        let pid = sleeper.0.id() as libc::pid_t;
        let identity = identity_for(pid, "pid");
        let KillTarget::Pinned(target) = pidfd_target(&identity, "pid", false) else {
            panic!("sleeper identity must pin");
        };
        pidfd_kill(&target, false).expect("single kill lands");
        // A second signal on the same pinned fd after the
        // reap is ESRCH, which is success for stop.
        let status = sleeper.0.wait().expect("sleeper reaped");
        pidfd_kill(&target, false).expect("ESRCH counts as killed");
        assert!(status.code().is_none(), "sleeper died by signal: {status}");
        // Group kill: leader in its own group with a grandchild.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("pidfd-grp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("base dir");
        let gpid_file = base.join("gpid");
        struct KillPidFileOnDrop(PathBuf);
        impl Drop for KillPidFileOnDrop {
            fn drop(&mut self) {
                if let Ok(text) = std::fs::read_to_string(&self.0) {
                    let pid = text.trim();
                    if pid.chars().all(|c| c.is_ascii_digit()) && !pid.is_empty() {
                        if let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline"))
                        {
                            if cmdline.replace('\0', " ").trim() == "sleep 3600" {
                                // SAFETY: cmdline-verified fixture pid.
                                unsafe { libc::kill(pid.parse().unwrap_or(0), libc::SIGKILL) };
                            }
                        }
                    }
                }
            }
        }
        let _gpid_guard = KillPidFileOnDrop(gpid_file.clone());
        let mut leader = KillOnDrop(
            Command::new("sh")
                .arg("-c")
                .arg(format!(
                    "sleep 3600 & echo $! > {}; sleep 3600",
                    gpid_file.display()
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("leader spawns"),
        );
        let pgid = leader.0.id() as libc::pid_t;
        let backstop = Instant::now() + Duration::from_secs(120);
        let gpid: libc::pid_t = loop {
            if let Ok(text) = std::fs::read_to_string(&gpid_file) {
                if let Ok(pid) = text.trim().parse() {
                    break pid;
                }
            }
            assert!(Instant::now() < backstop, "grandchild never announced");
            std::thread::sleep(Duration::from_millis(20));
        };
        let identity = identity_for(pgid, "pgid");
        let KillTarget::Pinned(target) = pidfd_target(&identity, "pgid", true) else {
            panic!("leader identity must pin");
        };
        pidfd_kill(&target, true).expect("group kill lands");
        let status = leader.0.wait().expect("leader reaped");
        assert!(status.code().is_none(), "leader died by signal: {status}");
        let backstop = Instant::now() + Duration::from_secs(120);
        loop {
            if !Path::new(&format!("/proc/{gpid}")).exists() || process_is_zombie(gpid) {
                break;
            }
            assert!(Instant::now() < backstop, "grandchild survived group kill");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pidfd_kill_result_maps_only_success_and_esrch_to_ok() {
        // The pre-6.9 group-flag failure (EINVAL) and every
        // other errno must refuse, never read as a landed kill.
        assert_eq!(pidfd_kill_result(0, None), Ok(()));
        assert_eq!(pidfd_kill_result(-1, Some(libc::ESRCH)), Ok(()));
        assert_eq!(pidfd_kill_result(-1, Some(libc::EINVAL)), Err(libc::EINVAL));
        assert_eq!(pidfd_kill_result(-1, Some(libc::EPERM)), Err(libc::EPERM));
        assert_eq!(pidfd_kill_result(-1, None), Err(libc::EIO));
    }

    #[test]
    fn recorded_identity_from_another_pid_namespace_is_unproven() {
        // A reader in a different pid namespace must not judge
        // recorded pids at all: mismatch is unproven (None),
        // never dead — sweep and stop both fail closed on it.
        let mut identity = supervisor_identity().expect("own identity");
        assert_eq!(recorded_identity_alive(&identity, "pid"), Some(true));
        let other = pid_namespace().expect("ns") + 1;
        identity["pid_ns"] = serde_json::json!(other);
        assert_eq!(recorded_identity_present(&identity, "pid"), None);
        assert_eq!(recorded_identity_alive(&identity, "pid"), None);
    }

    #[test]
    fn stop_before_life_lock_refuses_without_a_journal() {
        // The two pre-journal refusals: claim held but life
        // lock not yet taken (the admission window) is
        // stop-too-early; both locks free is sweep-owns.
        // Neither creates a stop file nor touches the handle.
        use fs2::FileExt;
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("stoptooearly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut project = ProjectConfig::defaults(&base);
        project.state_dir = base.join("state");
        let layout = Layout::validated(&project.state_dir, true).expect("layout validates");
        let run_id = "run-stoptooearly";
        let handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: run_id.to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Admitted,
            cleanup: CleanupState::Pending,
            outcome: None,
            exit_code: None,
            started_at: Some("2026-12-01T00:00:00Z".to_owned()),
            host_limits_path: None,
        };
        write_handle(&layout, &handle).expect("handle writes");
        // Admission always creates its lock file; stop opens
        // it without creating.
        let _ = open_lock_file(&layout.admission_lock, true).expect("admission lock file");
        let claim =
            open_lock_file(&claim_lock_path(&layout.engine, run_id), true).expect("claim opens");
        claim.try_lock_exclusive().expect("claim held");
        let report = stop_run(&project, &base, run_id, 0).expect("stop decides");
        assert_eq!(report.exit_code, 75, "{report:?}");
        assert_eq!(report.reason, "stop-too-early", "{report:?}");
        assert!(
            !stop_journal_path(&layout.engine, run_id).exists(),
            "stop-too-early left a stop journal"
        );
        drop(claim);
        let report = stop_run(&project, &base, run_id, 0).expect("stop decides");
        assert_eq!(report.exit_code, 75, "{report:?}");
        assert_eq!(report.reason, "sweep-owns", "{report:?}");
        assert!(
            !stop_journal_path(&layout.engine, run_id).exists(),
            "sweep-owns left a stop journal"
        );
        let after = read_handle_by_id(&layout, run_id).expect("handle still reads");
        assert_eq!(after.state, RunState::Admitted, "refusals touched the run");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn supervise_detached_children_do_not_inherit_the_life_lock() {
        // The real supervisor path: admit in this process,
        // hand the life fd (CLOEXEC cleared, as the parent's
        // dup2 left it) to supervise_detached, and prove a
        // child the supervisor spawns — here the append
        // closure's sleeper, standing in for any git or
        // connector child — does not inherit the lock fd.
        use std::io::Read;
        use std::os::unix::io::FromRawFd;
        struct KillOnDrop(Option<std::process::Child>);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                if let Some(child) = &mut self.0 {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("supchild-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let source = base.join("source");
        std::fs::create_dir_all(&source).expect("source dir");
        git(&source, &["init", "-q", "-b", "main", "."], false).expect("source init");
        std::fs::write(source.join("code.txt"), "v1\n").expect("code");
        git(&source, &["add", "-A"], false).expect("add");
        git(
            &source,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-qm",
                "one",
            ],
            false,
        )
        .expect("commit");
        let target = git(&source, &["rev-parse", "HEAD"], false).expect("target");
        let script = base.join("validate.sh");
        std::fs::write(
            &script,
            "printf '%s' '{\"executed_tests\":1,\"passed_tests\":1,\"filtered_tests\":0,\"failures\":0}' > \"$LOCAL_CI_HUB_RESULT_FILE\"\n",
        )
        .expect("validate script");
        let mut project = ProjectConfig::defaults(&source);
        project.state_dir = base.join("state");
        project.validate_command = vec!["sh".to_owned(), script.display().to_string()];
        let request = RunRequest {
            source_repo: source.clone(),
            commit: target.clone(),
            run_id: Some("run-supchild".to_owned()),
            cell: String::new(),
            fetch_floor: Some(false),
        };
        let admitted = match admit(&project, &request).expect("admit") {
            AdmitOutcome::Admitted(admitted) => admitted,
            AdmitOutcome::Finished(report) => {
                panic!("admission finished instead: {}", report.reason)
            }
        };
        // Simulate the parent's dup2 arrival state on a dup
        // of the held life fd, then hand that dup over.
        // SAFETY: dup of our own open fd.
        let life_dup = unsafe { libc::fcntl(admitted.life_fd_raw(), libc::F_DUPFD_CLOEXEC, 0) };
        assert!(life_dup >= 0);
        // SAFETY: flag toggle on the dup we just made.
        assert_eq!(unsafe { libc::fcntl(life_dup, libc::F_SETFD, 0) }, 0);
        let mut pipe_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        // SAFETY: both pipe ends are fresh and owned here.
        let mut ready_read = unsafe { File::from_raw_fd(pipe_fds[0]) };
        let lock_canonical = life_lock_path(&admitted.layout.engine, "run-supchild")
            .canonicalize()
            .expect("canonical lock");
        let mut append = |_event: &RawEvent| -> Result<(), String> {
            let sleeper = KillOnDrop(Some(
                Command::new("sleep")
                    .arg("3600")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("sleeper spawns"),
            ));
            let fd_dir = format!("/proc/{}/fd", sleeper.0.as_ref().expect("sleeper").id());
            let holds = std::fs::read_dir(&fd_dir)
                .expect("sleeper fd dir")
                .filter_map(|entry| entry.ok())
                .any(|entry| {
                    std::fs::read_link(entry.path())
                        .map(|target| target == lock_canonical)
                        .unwrap_or(false)
                });
            assert!(
                !holds,
                "a supervisor-spawned child inherited the life lock fd"
            );
            Ok(())
        };
        let report = supervise_detached(
            &project,
            "run-supchild",
            &source,
            life_dup,
            pipe_fds[1],
            &mut append,
        )
        .expect("supervise detached");
        assert_eq!(report.state, "passed", "{report:?}");
        let mut ready_text = String::new();
        ready_read
            .read_to_string(&mut ready_text)
            .expect("ready reads");
        assert_eq!(ready_text, "ready\n");
        admitted.release_to_supervisor();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn group_guard_kills_on_drop_only_while_armed() {
        use std::os::unix::process::CommandExt;
        fn spawn_sleeper() -> std::process::Child {
            Command::new("sleep")
                .arg("3600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("sleep spawns")
        }
        // Armed drop kills the group leader.
        let mut child = spawn_sleeper();
        {
            let _guard = GroupGuard::new(child.id() as libc::pid_t);
        }
        let status = child.wait().expect("reap killed sleeper");
        assert!(status.code().is_none(), "armed drop must kill: {status}");
        // Disarmed drop leaves it running; kill it by hand.
        // Liveness is proven by a heartbeat file the child keeps
        // rewriting (a condition, with a backstop): an immediate
        // try_wait or /proc check cannot distinguish "alive" from
        // "SIGKILL sent but not yet delivered / zombie".
        let heartbeat = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("guard-heartbeat-{}", std::process::id()));
        let _ = std::fs::remove_file(&heartbeat);
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("while :; do date +%s%N > \"$1\"; sleep 0.05; done")
            .arg("sh")
            .arg(&heartbeat)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("heartbeat spawns");
        let pid = child.id() as libc::pid_t;
        {
            let mut guard = GroupGuard::new(pid);
            guard.disarm();
        }
        // Two successive heartbeat changes after the drop can
        // only happen if the child is still alive.
        let read_beat = || std::fs::read_to_string(&heartbeat).unwrap_or_default();
        let backstop = Instant::now() + Duration::from_secs(120);
        let mut last = read_beat();
        let mut changes = 0;
        while changes < 2 {
            assert!(
                Instant::now() < backstop,
                "disarmed drop killed the child (heartbeat froze at {last:?})"
            );
            std::thread::sleep(Duration::from_millis(25));
            let now = read_beat();
            if !now.is_empty() && now != last {
                changes += 1;
                last = now;
            }
        }
        let _ = std::fs::remove_file(&heartbeat);
        // SAFETY: signalling our own spawned sleeper.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
        let _ = child.wait();
    }

    #[test]
    fn no_row_finish_reports_could_not_run_when_handle_write_fails() {
        // Point every layout dir under a regular file so the
        // terminal handle write cannot succeed (ENOTDIR), as a
        // full disk would: the outcome is an honest 75 report
        // naming the stale handle, never a usage-class Err.
        let blocker_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/test-tmp");
        std::fs::create_dir_all(&blocker_dir).expect("test tmp dir");
        let blocker = blocker_dir.join(format!(
            "local-ci-hub-engine-blocker-{}",
            std::process::id()
        ));
        std::fs::write(&blocker, "not a dir\n").expect("blocker file");
        let layout = Layout {
            state_dir: blocker.clone(),
            state_identity: None,
            checkouts_identity: None,
            runs: blocker.join("runs"),
            engine: blocker.join("runs-engine"),
            checkouts: blocker.join("run-checkouts"),
            logs: blocker.join("run-logs"),
            results: blocker.join("run-results"),
            admission_lock: blocker.join("admission.lock"),
        };
        let mut handle = RunHandle {
            schema: SCHEMA.to_owned(),
            run_id: "run-probe".to_owned(),
            commit: "a".repeat(40),
            cell: String::new(),
            state: RunState::Running,
            cleanup: CleanupState::Done,
            outcome: None,
            exit_code: None,
            started_at: None,
            host_limits_path: None,
        };
        let report = no_row_finish(
            &layout,
            &mut handle,
            RunState::CouldNotRun,
            "probe-reason",
            None,
            blocker.join("run.log"),
        )
        .expect("could-not-run report, not a usage error");
        assert_eq!(report.exit_code, 75);
        assert_eq!(report.state, "could-not-run");
        assert!(
            report.reason.contains("terminal-handle-write-failed"),
            "{}",
            report.reason
        );
        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn parse_scope_output_handles_plain_json_and_errors() {
        assert_eq!(parse_scope_output("engine\n").unwrap(), "engine");
        assert_eq!(
            parse_scope_output("  {\"scope\": \"regular\", \"reason\": \"web\"}  \n").unwrap(),
            "regular"
        );
        assert!(parse_scope_output("").is_err());
        assert!(parse_scope_output("   \n").is_err());
        assert!(parse_scope_output("two words").is_err());
        assert!(parse_scope_output("{\"scope\": \"\"}").is_err());
        assert!(parse_scope_output("{\"tier\": \"engine\"}").is_err());
        assert!(parse_scope_output("{not-json").is_err());
    }

    #[test]
    fn resolve_scoped_command_selects_override_and_fails_closed() {
        let base = ProjectConfig::from_toml(
            "[validate]\ncommand = [\"make\", \"validate\"]\n",
            Path::new("/proj"),
        )
        .unwrap();
        assert_eq!(
            resolve_scoped_command(&base, None).unwrap(),
            vec!["make", "validate"]
        );
        // Without scope_commands, any classified scope keeps the base command.
        assert_eq!(
            resolve_scoped_command(&base, Some("engine")).unwrap(),
            vec!["make", "validate"]
        );

        let scoped = ProjectConfig::from_toml(
            "[validate]\ncommand = [\"make\", \"validate\"]\n\
             [validate.scope_commands]\n\
             engine = [\"make\", \"validate-engine\"]\n\
             regular = [\"make\", \"validate\"]\n",
            Path::new("/proj"),
        )
        .unwrap();
        assert_eq!(
            resolve_scoped_command(&scoped, Some("engine")).unwrap(),
            vec!["make", "validate-engine"]
        );
        assert_eq!(
            resolve_scoped_command(&scoped, Some("regular")).unwrap(),
            vec!["make", "validate"]
        );
        let err = resolve_scoped_command(&scoped, Some("unknown"))
            .expect_err("unknown scope must fail closed");
        assert!(err.contains("unknown"), "{err}");
    }
}
