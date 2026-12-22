//! Opt-in per-step user, PID and mount namespaces behind a dagrun PID 1.
//!
//! `--pid-namespaces` wraps each step that did not report an opt-out reason in
//! `unshare --user --map-current-user --pid --fork --mount-proc --kill-child
//! --propagation slave`, with this binary's hidden init verb as namespace PID 1
//! and the step command as its primary child. The command is therefore never
//! PID 1 itself: the init reaps adoptees, cleans the namespace up after the
//! primary exits, and translates a signal death to `128 + signal`.
//!
//! This is accident containment, not a security boundary. It removes host
//! PIDs from a step's addressing; the filesystem, sockets, network and cgroup
//! filesystem remain shared. Availability is proven once per run before any
//! step starts, and an unavailable namespace refuses the run rather than
//! degrading it to host processes.
//!
//! No ambient or step environment reaches a host-side process. The outer
//! shell (an absolute path resolved in preflight, running only the trusted
//! cgroup prefix's builtins and the `exec`) and `unshare` start with an
//! *empty* environment, so no variable class needs enumerating: `PATH`
//! shims, `BASH_ENV`/`ENV`, `SHELLOPTS`+`PS4`, exported `BASH_FUNC_*`
//! functions, loader variables (`LD_*`/`DYLD_*`), `IFS` and friends, and
//! interpreter-startup variables are all absent by construction, not by a
//! denylist that a new name could slip past. The step's whole environment
//! travels instead over an inherited pipe -- never argv, so it cannot land
//! in the journal or
//! `/proc` cmdlines -- and PID 1 installs it only for the primary child,
//! inside the namespace. The one name carried back from the outer shell is
//! the cgroup prefix's own build-jobs export, named explicitly in the
//! wrapper argv. The preflight probe is controlled the same way in both
//! editions: empty outer and piped environments, null stdin, and the token
//! accepted only as an exact output line.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::io::FromRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::cgroup::shell_quote;
use crate::model::Step;

/// Hidden subprocess mode used as PID 1 inside one step's PID namespace.
#[doc(hidden)]
pub const PID_NAMESPACE_INIT_COMMAND: &str = "__pid-namespace-init";

const PROBE_TOKEN: &str = "DAGRUN_PID_NAMESPACE_OK";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_PAYLOAD: &str = "read -r self _ < /proc/self/stat; \
    if [ \"$PPID\" = 1 ] && [ \"$$\" != 1 ] && [ -d /proc/1 ] && [ \"$self\" = \"$$\" ]; \
    then echo DAGRUN_PID_NAMESPACE_OK; \
    else echo \"pid namespace probe: ppid=$PPID pid=$$ proc_self=$self\" >&2; exit 97; fi";
const POLL: Duration = Duration::from_millis(10);
const TERM_GRACE: Duration = Duration::from_secs(1);
const KILL_GRACE: Duration = Duration::from_secs(1);
const REAP_BATCH_SIZE: usize = 128;

/// The resolved wrapper one run proved in preflight and reuses for every step.
#[derive(Clone, Debug)]
pub(crate) struct PidNamespaceWrapper {
    unshare: PathBuf,
    pub(crate) bash: PathBuf,
    executable: PathBuf,
}

impl PidNamespaceWrapper {
    /// The exact wrapper argv around `base_cmd`.
    ///
    /// The cancellation grace is derived from the scheduler's outer SIGTERM
    /// grace plus a two-second cushion, so the outer teardown always gets its
    /// full diagnostic window before the init escalates to SIGKILL itself.
    /// `env_fd` is the inherited pipe PID 1 reads the step environment
    /// from; both shells are the same absolute, preflight-resolved bash,
    /// so a step `PATH` shim named `bash` runs on neither side.
    fn argv(&self, base_cmd: &str, env_fd: i32, masked: bool) -> Vec<String> {
        let grace = crate::scheduler::REAP_TERM_GRACE.as_secs() + 2;
        vec![
            self.unshare.display().to_string(),
            "--user".to_string(),
            if masked {
                "--map-root-user"
            } else {
                "--map-current-user"
            }
            .to_string(),
            "--pid".to_string(),
            "--fork".to_string(),
            "--mount-proc".to_string(),
            "--kill-child".to_string(),
            "--propagation".to_string(),
            "slave".to_string(),
            "--".to_string(),
            self.executable.display().to_string(),
            PID_NAMESPACE_INIT_COMMAND.to_string(),
            "--cancellation-grace-seconds".to_string(),
            grace.to_string(),
            "--env-fd".to_string(),
            env_fd.to_string(),
            // The one name the trusted cgroup prefix exports after the
            // outer shell starts empty; PID 1 carries it over the piped
            // step environment. A future prefix export must be named here.
            "--prefix-env".to_string(),
            crate::sizing::BUILD_JOBS_ENV.to_string(),
            "--".to_string(),
            self.bash.display().to_string(),
            "-c".to_string(),
            base_cmd.to_string(),
        ]
    }

    /// Wrap `base_cmd` as one shell command, every argv element quoted.
    ///
    /// `exec` replaces the step's bash leader, so the PID the runner reports
    /// is the wrapper (unshare parent) host PID: the process-group leader and
    /// tree root, not a namespace PID. No environment value is in the text:
    /// it travels over `env_fd`.
    pub(crate) fn wrap(&self, base_cmd: &str, env_fd: i32, masked: bool) -> String {
        let quoted: Vec<String> = self
            .argv(base_cmd, env_fd, masked)
            .iter()
            .map(|a| shell_quote(a))
            .collect();
        format!("exec {}", quoted.join(" "))
    }
}

/// One step environment as NUL-separated `key=value` bytes.
///
/// A trailing empty entry marks a complete stream, so PID 1 can refuse a
/// truncated one instead of running with half an environment. Names an
/// `exec` could never carry (empty, `=`, NUL) refuse here, before any
/// process spawns.
pub(crate) fn encode_step_env(env: &[(OsString, OsString)]) -> std::io::Result<Vec<u8>> {
    let mut payload = Vec::new();
    for (key, value) in env {
        let (key, value) = (key.as_os_str().as_bytes(), value.as_os_str().as_bytes());
        if key.is_empty() || key.contains(&b'=') || key.contains(&0) || value.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "illegal environment variable name or value",
            ));
        }
        payload.extend(key);
        payload.push(b'=');
        payload.extend(value);
        payload.push(0);
    }
    payload.push(0);
    Ok(payload)
}

/// The environment `cmd` would spawn with: ambient, with its modifications.
pub(crate) fn command_env(cmd: &Command) -> Vec<(OsString, OsString)> {
    let mut env: HashMap<OsString, OsString> = std::env::vars_os().collect();
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => env.insert(key.to_os_string(), value.to_os_string()),
            None => env.remove(key),
        };
    }
    env.into_iter().collect()
}

/// The inherited pipe one step's environment crosses the boundary on.
///
/// Created when the command is wrapped (the argv names its read fd),
/// delivered after the spawn from a writer thread, because an environment
/// can exceed the pipe buffer while PID 1 is still starting. Both ends are
/// close-on-exec in this process; only the read end is inherited, and PID 1
/// closes it before spawning the step.
pub(crate) struct StepEnvChannel {
    read_fd: Option<i32>,
    write_fd: Option<i32>,
}

impl StepEnvChannel {
    pub(crate) fn new() -> std::io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a live two-element array for pipe2 to fill.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut read_fd = fds[0];
        if read_fd <= 2 {
            // A closed standard stream must not be reused.
            // SAFETY: `read_fd` is the live pipe end just created, and
            // F_DUPFD_CLOEXEC with a floor of 3 is documented.
            let moved = unsafe { libc::fcntl(read_fd, libc::F_DUPFD_CLOEXEC, 3) };
            if moved < 0 {
                let error = std::io::Error::last_os_error();
                // SAFETY: both are the live pipe ends just created.
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(error);
            }
            // SAFETY: the original end, now duplicated above 2.
            unsafe { libc::close(read_fd) };
            read_fd = moved;
        }
        Ok(Self {
            read_fd: Some(read_fd),
            write_fd: Some(fds[1]),
        })
    }

    pub(crate) fn read_fd(&self) -> i32 {
        self.read_fd.expect("env channel read end taken")
    }

    /// Inherit only the read end into `cmd`'s child.
    pub(crate) fn inherit(&self, cmd: &mut Command) {
        let read_fd = self.read_fd();
        // SAFETY: the child-only closure calls async-signal-safe fcntl on
        // the inherited read end before exec and captures only its number.
        unsafe {
            cmd.pre_exec(move || {
                let flags = libc::fcntl(read_fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(read_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// Close the parent's read end and write `payload` off-thread.
    pub(crate) fn deliver(mut self, payload: Vec<u8>) {
        if let Some(fd) = self.read_fd.take() {
            // SAFETY: this channel owns the fd and takes it exactly once.
            unsafe { libc::close(fd) };
        }
        let write_fd = self.write_fd.take().expect("env channel write end taken");
        thread::spawn(move || {
            // SAFETY: ownership of the write end moves into the File.
            let mut pipe = unsafe { std::fs::File::from_raw_fd(write_fd) };
            match pipe.write_all(&payload) {
                Ok(()) => {}
                // The wrapper died first; its own failure is reported.
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(error) => eprintln!("dagrun: step environment pipe failed: {error}"),
            }
        });
    }
}

impl Drop for StepEnvChannel {
    fn drop(&mut self) {
        for fd in [self.read_fd.take(), self.write_fd.take()]
            .into_iter()
            .flatten()
        {
            // SAFETY: this channel owns each fd and takes it exactly once.
            unsafe { libc::close(fd) };
        }
    }
}

/// The journal state of one step: `namespace`, `host-opt-out` or `host-default`.
pub(crate) fn step_state(requested: bool, step: &Step) -> &'static str {
    match (requested, &step.pid_namespace_opt_out_reason) {
        (true, None) => "namespace",
        (true, Some(_)) => "host-opt-out",
        (false, _) => "host-default",
    }
}

/// The one run-start console line, in config order, opt-out reasons included.
pub(crate) fn console_line(steps: &[Step]) -> String {
    let namespaced = steps
        .iter()
        .filter(|step| step.pid_namespace_opt_out_reason.is_none())
        .count();
    let opt_outs: Vec<String> = steps
        .iter()
        .filter_map(|step| {
            step.pid_namespace_opt_out_reason
                .as_ref()
                .map(|reason| format!("{} ({reason})", step.tag()))
        })
        .collect();
    let opt_outs = if opt_outs.is_empty() {
        "none".to_string()
    } else {
        opt_outs.join(", ")
    };
    format!("[scheduler] pid namespaces: {namespaced} step(s) namespaced; opt-outs: {opt_outs}")
}

fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(&path))
            .unwrap_or(path)
    }
}

/// The platform default search path, `confstr(_CS_PATH)`.
///
/// The default `execvp` uses, with a `/bin:/usr/bin` fallback.
fn platform_default_path() -> OsString {
    let mut buffer: Vec<libc::c_char> = vec![0; 256];
    loop {
        // SAFETY: `buffer` is a live, writable allocation of the length
        // passed, and `_CS_PATH` is a documented confstr name. The return
        // is the size the value needs including its NUL, or 0 on error.
        let needed = unsafe { libc::confstr(libc::_CS_PATH, buffer.as_mut_ptr(), buffer.len()) };
        if needed == 0 {
            return OsString::from("/bin:/usr/bin");
        }
        if needed > buffer.len() {
            buffer.resize(needed, 0);
            continue;
        }
        buffer.truncate(needed - 1);
        return OsString::from_vec(buffer.iter().map(|&byte| byte.to_ne_bytes()[0]).collect());
    }
}

/// The search path for `unshare`: the platform default only when `PATH` is
/// unset. A `PATH` set empty stays empty and finds nothing.
fn unshare_search_path(path_var: Option<OsString>) -> OsString {
    path_var.unwrap_or_else(platform_default_path)
}

fn find_on_path(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        // Only absolute entries are searched: an empty entry is the current
        // directory and a relative one (`.`, `bin`) resolves against it,
        // and a wrapper binary must not be whatever a checkout holds.
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(name);
        let Ok(path) = std::ffi::CString::new(candidate.as_os_str().as_bytes()) else {
            continue;
        };
        // X_OK for this process, not any execute bit.
        // SAFETY: `path` is a live NUL-terminated string.
        let executable =
            candidate.is_file() && unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0;
        if executable {
            return Some(candidate);
        }
    }
    None
}

fn find_unshare(path_var: &OsStr) -> Option<PathBuf> {
    find_on_path("unshare", path_var)
}

fn resolve_unshare(unshare_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = unshare_override {
        return Ok(absolute(path.to_path_buf()));
    }
    find_unshare(&unshare_search_path(std::env::var_os("PATH")))
        .ok_or_else(|| "unshare was not found on PATH".to_string())
}

fn spawn_reader<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn join_reader(handle: Option<thread::JoinHandle<String>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

/// Prove pid namespaces work here, once, in the exact wrapper form steps use.
///
/// `unshare_override` is an internal test seam (a fake `unshare` script); it
/// is not a CLI flag or an environment variable. The error is the detail the
/// scheduler places inside its refusal, never a degradation decision.
pub(crate) fn preflight(unshare_override: Option<&Path>) -> Result<PidNamespaceWrapper, String> {
    preflight_with_timeout(unshare_override, PROBE_TIMEOUT)
}

fn preflight_with_timeout(
    unshare_override: Option<&Path>,
    timeout: Duration,
) -> Result<PidNamespaceWrapper, String> {
    let wrapper = PidNamespaceWrapper {
        unshare: resolve_unshare(unshare_override)?,
        bash: find_on_path("bash", &unshare_search_path(std::env::var_os("PATH")))
            .ok_or_else(|| "bash was not found on PATH".to_string())?,
        executable: std::env::current_exe()
            .map(absolute)
            .map_err(|error| format!("current executable could not be resolved: {error}"))?,
    };
    // Controlled identically in both editions: empty outer and piped
    // environments (ambient BASH_ENV can neither fail nor spoof the probe;
    // the payload needs only bash builtins), null stdin, exact token line.
    let channel =
        StepEnvChannel::new().map_err(|error| format!("unshare probe could not start: {error}"))?;
    let argv = wrapper.argv(PROBE_PAYLOAD, channel.read_fd(), false);
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    channel.inherit(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("unshare probe could not start: {error}"))?;
    channel.deliver(encode_step_env(&[]).expect("empty env encodes"));
    let stdout = child.stdout.take().map(spawn_reader);
    let stderr = child.stderr.take().map(spawn_reader);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                // Kill the wrapper child itself. The reader threads are left
                // detached: a descendant holding a pipe must not turn a
                // bounded probe into an unbounded join.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "unshare probe timed out after {}s (no result; availability unknown)",
                    timeout.as_secs()
                ));
            }
            Ok(None) => thread::sleep(POLL),
            Err(error) => return Err(format!("unshare probe could not be waited for: {error}")),
        }
    };
    let stdout = join_reader(stdout);
    let stderr = join_reader(stderr);
    if !status.success() {
        let rc = match status.code() {
            Some(code) => code.to_string(),
            None => match status.signal() {
                Some(signal) => format!("signal {signal}"),
                None => "unknown".to_string(),
            },
        };
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            "<no stderr>"
        } else {
            detail
        };
        return Err(format!("unshare probe exited {rc}: {detail}"));
    }
    if !stdout.lines().any(|line| line == PROBE_TOKEN) {
        let shown = |text: &str| {
            let text = text.trim();
            if text.is_empty() {
                "<empty>".to_string()
            } else {
                text.to_string()
            }
        };
        return Err(format!(
            "unshare probe did not prove namespace PID 1 with its own /proc \
             (stdout: {}; stderr: {})",
            shown(&stdout),
            shown(&stderr)
        ));
    }
    Ok(wrapper)
}

/// Own every wait status in one bounded batch; report whether children remain.
fn reap(primary: i32, mut status: Option<i32>) -> (Option<i32>, bool) {
    for _ in 0..REAP_BATCH_SIZE {
        let mut raw: libc::c_int = 0;
        // SAFETY: `raw` is a live, writable status word and -1/WNOHANG is the
        // documented nonblocking any-child form. The kernel writes only there.
        let pid = unsafe { libc::waitpid(-1, &mut raw, libc::WNOHANG) };
        if pid == 0 {
            return (status, true);
        }
        if pid < 0 {
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => return (status, false),
                _ => {
                    eprintln!("pid_namespace_init: waitpid failed: {error}");
                    return (status, false);
                }
            }
        }
        if pid == primary && status.is_none() {
            status = Some(raw);
        }
    }
    // A busy producer must not prevent the caller from handling cancellation
    // or checking cleanup deadlines. The next batch discovers what remains.
    (status, true)
}

fn signal_namespace(signum: i32) {
    // Linux confines this to the caller's PID namespace and excludes PID 1.
    // Keep the guard here too: this operation must never reach host processes.
    // SAFETY: getpid takes no arguments and cannot fail.
    if unsafe { libc::getpid() } != 1 {
        eprintln!("pid_namespace_init: namespace-wide signal requires namespace PID 1");
        return;
    }
    // SAFETY: the guard directly above proved this process is namespace
    // PID 1, so -1 addresses only that namespace, never the host.
    if unsafe { libc::kill(-1, signum) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            eprintln!("pid_namespace_init: namespace signal {signum} failed: {error}");
        }
    }
}

fn exit_code(status: Option<i32>, cancellation: Option<i32>) -> i32 {
    let Some(status) = status else {
        return cancellation.map(|signal| 128 + signal).unwrap_or(1);
    };
    let code = if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    };
    match (code, cancellation) {
        (0, Some(signal)) => 128 + signal,
        _ => code,
    }
}

fn take_pending(pending: &Arc<Mutex<Vec<i32>>>) -> Vec<i32> {
    let mut pending = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    std::mem::take(&mut *pending)
}

/// The piped step environment, or `None` for a truncated/malformed one.
///
/// This process starts empty apart from shell bookkeeping and the trusted
/// cgroup prefix's exports; the one `--prefix-env` name is carried over
/// the piped environment, which is installed only for the primary child.
fn read_step_env(env_fd: i32, prefix_name: &str) -> Option<Vec<(OsString, OsString)>> {
    // SAFETY: ownership of the inherited read end moves into the File,
    // which closes it before the primary spawns.
    let mut pipe = unsafe { std::fs::File::from_raw_fd(env_fd) };
    let mut raw = Vec::new();
    pipe.read_to_end(&mut raw).ok()?;
    let mut entries: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
    // A complete stream ends with the empty terminator entry (and the split
    // of its final NUL): exactly two trailing empties, no empty elsewhere.
    if entries.len() < 2 || entries[entries.len() - 2..] != [b"".as_slice(), b"".as_slice()] {
        return None;
    }
    entries.truncate(entries.len() - 2);
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    for entry in entries {
        let equals = entry.iter().position(|byte| *byte == b'=')?;
        if equals == 0 {
            return None;
        }
        env.push((
            OsString::from_vec(entry[..equals].to_vec()),
            OsString::from_vec(entry[equals + 1..].to_vec()),
        ));
    }
    if let Some(value) = std::env::var_os(prefix_name) {
        env.retain(|(key, _)| key != prefix_name);
        env.push((OsString::from(prefix_name), value));
    }
    Some(env)
}

fn valid_job_id(value: &str, uid: bool) -> bool {
    (1..=10).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_digit())
        && value
            .parse::<u32>()
            .map(|n| n != u32::MAX && !(uid && n == 0))
            .unwrap_or(false)
}

/// Execute the private PID 1 mode: reap adoptees around one primary command.
///
/// Handlers are installed before the primary spawns. `Command` spawn is used
/// rather than a manual fork: exec resets caught handlers in the primary, so
/// it starts with default dispositions while this process keeps recording
/// cancellation. The primary's exit is preserved, a signal becomes
/// `128 + signal`, and cancellation can never turn into success.
#[doc(hidden)]
pub fn run_pid_namespace_init(args: &[String]) -> i32 {
    // SAFETY: getpid takes no arguments and cannot fail.
    if unsafe { libc::getpid() } != 1 {
        eprintln!("pid_namespace_init: refused: must run as namespace PID 1");
        return 2;
    }
    let usage = || {
        eprintln!(
            "usage: pid_namespace_init --cancellation-grace-seconds SECONDS --env-fd FD --prefix-env NAME -- COMMAND [ARG ...]"
        );
        2
    };
    if args.len() < 8
        || args[0] != "--cancellation-grace-seconds"
        || args[2] != "--env-fd"
        || args[4] != "--prefix-env"
        || args[5].is_empty()
        || args[6] != "--"
    {
        return usage();
    }
    let Ok(seconds) = args[1].parse::<f64>() else {
        return usage();
    };
    if !seconds.is_finite() || !(0.0..=86400.0).contains(&seconds) {
        return usage();
    }
    let Ok(cancellation_grace) = Duration::try_from_secs_f64(seconds) else {
        return usage();
    };
    let Ok(env_fd) = args[3].parse::<i32>() else {
        return usage();
    };
    if env_fd <= 2 {
        return usage();
    }
    let command = &args[7..];
    let mut signals =
        match signal_hook::iterator::Signals::new([libc::SIGINT, libc::SIGTERM, libc::SIGHUP]) {
            Ok(signals) => signals,
            Err(error) => {
                eprintln!("pid_namespace_init: cannot install signal handlers: {error}");
                return 1;
            }
        };
    let pending: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&pending);
    thread::spawn(move || {
        for signum in signals.forever() {
            let mut pending = recorded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !pending.contains(&signum) {
                pending.push(signum);
            }
        }
    });
    // Handlers first: a cancellation during the pipe read is recorded,
    // never dropped by PID 1's unhandled-signal rule.
    let Some(step_env) = read_step_env(env_fd, &args[5]) else {
        eprintln!("pid_namespace_init: step environment pipe was incomplete");
        return 1;
    };
    if let Some((_, runtime)) = step_env
        .iter()
        .find(|(k, _)| k == "DAGRUN_BUS_MASK_RUNTIME")
    {
        let identity = [("DAGRUN_BUS_JOB_UID", true), ("DAGRUN_BUS_JOB_GID", false)]
            .iter()
            .all(|(name, uid)| {
                step_env
                    .iter()
                    .find(|(k, _)| k == name)
                    .and_then(|(_, v)| v.to_str())
                    .map(|v| valid_job_id(v, *uid))
                    .unwrap_or(false)
            });
        if !identity {
            eprintln!("bus-masking-identity");
            return 1;
        }
        let Some(runtime) = runtime.to_str() else {
            eprintln!("bus-masking-path");
            return 1;
        };
        if let Err(error) = crate::bus_masking::apply_mask(runtime) {
            eprintln!("{error}");
            return 1;
        }
    }
    let masked = step_env.iter().any(|(k, _)| k == "DAGRUN_BUS_MASK_RUNTIME");
    let get = |n: &str| {
        step_env
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.to_string_lossy().into_owned())
            .unwrap_or_else(|| "1000".into())
    };
    let inner: Vec<String> = if masked {
        let mut v = vec![
            "--user".into(),
            format!("--map-user={}", get("DAGRUN_BUS_JOB_UID")),
            format!("--map-group={}", get("DAGRUN_BUS_JOB_GID")),
            "--".into(),
        ];
        v.extend(command.iter().cloned());
        v
    } else {
        command[1..].to_vec()
    };
    let child = match Command::new(if masked {
        "/usr/bin/unshare"
    } else {
        &command[0]
    })
    .args(&inner)
    .env_clear()
    .envs(step_env)
    .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("pid_namespace_init: cannot execute {}: {error}", command[0]);
            return if error.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            };
        }
    };
    let primary = child.id() as i32;
    // This init owns every wait status through `reap`; std's Child drop
    // neither waits nor kills, so dropping it hands reaping to the loop.
    drop(child);

    let mut status: Option<i32> = None;
    let mut cancellation: Option<i32> = None;
    let mut shutdown_started: Option<Instant> = None;
    let mut shutdown_grace = TERM_GRACE;
    let mut killed = false;
    loop {
        let (reaped, has_children) = reap(primary, status);
        status = reaped;
        // A bounded snapshot, even when a sender continuously signals us.
        for cancelled_by in take_pending(&pending) {
            if cancellation.is_none() {
                cancellation = Some(cancelled_by);
                eprintln!("pid_namespace_init: cancellation signal {cancelled_by}");
            }
            if shutdown_started.is_none() {
                // Cancellation started this shutdown, so its grace governs
                // even if the primary then exits inside it.
                shutdown_started = Some(Instant::now());
                shutdown_grace = cancellation_grace;
            }
            signal_namespace(cancelled_by);
        }
        if !has_children {
            // Do not lose a delivery that landed after the snapshot above.
            if let (None, Some(cancelled_by)) =
                (cancellation, take_pending(&pending).first().copied())
            {
                cancellation = Some(cancelled_by);
                eprintln!("pid_namespace_init: cancellation signal {cancelled_by}");
            }
            if status.is_none() {
                eprintln!("pid_namespace_init: primary wait status is missing");
                return 1;
            }
            return exit_code(status, cancellation);
        }
        if status.is_some() && shutdown_started.is_none() {
            shutdown_started = Some(Instant::now());
            shutdown_grace = TERM_GRACE;
            signal_namespace(libc::SIGTERM);
        }
        if let Some(started) = shutdown_started {
            let elapsed = started.elapsed();
            if elapsed >= shutdown_grace && !killed {
                signal_namespace(libc::SIGKILL);
                killed = true;
            }
            if elapsed >= shutdown_grace + KILL_GRACE {
                eprintln!("pid_namespace_init: descendants did not reap after SIGKILL");
                let code = exit_code(status, cancellation);
                return if code == 0 { 1 } else { code };
            }
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn wrapper() -> PidNamespaceWrapper {
        PidNamespaceWrapper {
            unshare: PathBuf::from("/usr/bin/unshare"),
            bash: PathBuf::from("/bin/bash"),
            executable: PathBuf::from("/opt/dag run/dagrun"),
        }
    }

    #[test]
    fn bus_job_identity() {
        for bad in [
            "",
            "0",
            "4294967295",
            "4294967296",
            "+1",
            "1x",
            "00000000001",
        ] {
            assert!(!valid_job_id(bad, true), "{bad}");
        }
        for good in ["1", "1000000000", "4294967294", "0000000001"] {
            assert!(valid_job_id(good, true) && valid_job_id(good, false));
        }
        assert!(valid_job_id("0", false));
        assert!(!valid_job_id("4294967295", false));
    }

    #[test]
    fn bus_init_identity_refusal() {
        if std::env::var_os("BUS_INIT_TEST").is_some() {
            let fd = std::env::var("BUS_INIT_FD").unwrap();
            let args: Vec<String> = [
                "--cancellation-grace-seconds",
                "7",
                "--env-fd",
                &fd,
                "--prefix-env",
                "CARGO_BUILD_JOBS",
                "--",
                "/bin/true",
            ]
            .iter()
            .map(|x| x.to_string())
            .collect();
            std::process::exit(run_pid_namespace_init(&args));
        }
        let probe = Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
                "--kill-child",
                "--propagation",
                "slave",
                "--",
                "/bin/true",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let probe = probe.and_then(|mut child| {
            let out = child.stdout.take().map(spawn_reader);
            let err = child.stderr.take().map(spawn_reader);
            let started = Instant::now();
            let status = loop {
                match child.try_wait()? {
                    Some(s) => break s,
                    None if started.elapsed() >= PROBE_TIMEOUT => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "probe timed out",
                        ));
                    }
                    None => thread::sleep(POLL),
                }
            };
            let bounded = |h: Option<thread::JoinHandle<String>>| {
                let started = Instant::now();
                match h {
                    Some(h)
                        if {
                            while !h.is_finished() && started.elapsed() < Duration::from_secs(2) {
                                thread::sleep(POLL);
                            }
                            h.is_finished()
                        } =>
                    {
                        h.join().unwrap_or_default()
                    }
                    _ => "<pipe held>".to_string(),
                }
            };
            Ok((status, bounded(out), bounded(err)))
        });
        if !matches!(probe, Ok(ref o) if o.0.success()) {
            eprintln!("SKIP bus_init_identity_refusal: {probe:?}");
            return;
        }
        // Path sentinel: valid identity falls through to path, bad names identity.
        for (uid, gid, want) in [
            (Some("1"), Some("4294967295"), "bus-masking-identity\n"),
            (Some("0"), Some("0"), "bus-masking-identity\n"),
            (None, Some("0"), "bus-masking-identity\n"),
            (
                Some("4294967294"),
                Some("0"),
                "bus-masking-path: /run//user\n",
            ),
        ] {
            let channel = StepEnvChannel::new().unwrap();
            let mut cmd = Command::new("unshare");
            cmd.args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
                "--kill-child",
                "--propagation",
                "slave",
                "--",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pid_namespace::tests::bus_init_identity_refusal",
                "--nocapture",
            ])
            .env("BUS_INIT_TEST", "1")
            .env("BUS_INIT_FD", channel.read_fd().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
            channel.inherit(&mut cmd);
            let mut child = cmd.spawn().unwrap();
            let mut env = vec![(
                OsString::from("DAGRUN_BUS_MASK_RUNTIME"),
                OsString::from("/run//user"),
            )];
            if let Some(uid) = uid {
                env.push((OsString::from("DAGRUN_BUS_JOB_UID"), OsString::from(uid)));
            }
            if let Some(gid) = gid {
                env.push((OsString::from("DAGRUN_BUS_JOB_GID"), OsString::from(gid)));
            }
            channel.deliver(encode_step_env(&env).unwrap());
            let started = Instant::now();
            while child.try_wait().unwrap().is_none() {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "init child hung"
                );
                thread::sleep(POLL);
            }
            let out = child.wait_with_output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(1),
                "{uid:?} {gid:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                want,
                "{uid:?} {gid:?}"
            );
        }
    }

    #[test]
    fn wrapper_argv_and_quoting_are_exact() {
        assert_eq!(
            wrapper().argv("echo hi", 11, false),
            vec![
                "/usr/bin/unshare",
                "--user",
                "--map-current-user",
                "--pid",
                "--fork",
                "--mount-proc",
                "--kill-child",
                "--propagation",
                "slave",
                "--",
                "/opt/dag run/dagrun",
                "__pid-namespace-init",
                "--cancellation-grace-seconds",
                "7",
                "--env-fd",
                "11",
                "--prefix-env",
                "CARGO_BUILD_JOBS",
                "--",
                "/bin/bash",
                "-c",
                "echo hi",
            ]
        );
        let mut masked = wrapper().argv("echo hi", 11, false);
        masked[2] = "--map-root-user".to_string();
        assert_eq!(wrapper().argv("echo hi", 11, true), masked);
        assert_eq!(
            wrapper().wrap("echo hi", 11, true),
            "exec '/usr/bin/unshare' '--user' '--map-root-user' '--pid' '--fork' '--mount-proc' '--kill-child' '--propagation' 'slave' '--' '/opt/dag run/dagrun' '__pid-namespace-init' '--cancellation-grace-seconds' '7' '--env-fd' '11' '--prefix-env' 'CARGO_BUILD_JOBS' '--' '/bin/bash' '-c' 'echo hi'"
        );
        assert_eq!(
            wrapper().wrap("echo hi", 11, false),
            "exec '/usr/bin/unshare' '--user' '--map-current-user' '--pid' '--fork' '--mount-proc' '--kill-child' '--propagation' 'slave' '--' '/opt/dag run/dagrun' '__pid-namespace-init' '--cancellation-grace-seconds' '7' '--env-fd' '11' '--prefix-env' 'CARGO_BUILD_JOBS' '--' '/bin/bash' '-c' 'echo hi'"
        );
        let wrapped = wrapper().wrap("echo 'hi there'; x=$(y)", 7, false);
        assert!(
            wrapped.starts_with("exec '/usr/bin/unshare' '--user' "),
            "{wrapped}"
        );
        assert!(wrapped.contains("'/opt/dag run/dagrun'"), "{wrapped}");
        // The embedded single quotes are escaped, not left as shell syntax.
        assert!(wrapped.contains("'\"'\"'hi there'\"'\"'"), "{wrapped}");
        assert!(
            wrapped.ends_with("'echo '\"'\"'hi there'\"'\"'; x=$(y)'"),
            "{wrapped}"
        );
        // No environment value is in the command text (or so the
        // journal): the whole step environment crosses on the pipe.
        assert_eq!(encode_step_env(&[]).unwrap(), b"\0");
        assert_eq!(
            encode_step_env(&[
                (OsString::from("A"), OsString::from("x y")),
                (OsString::from("B"), OsString::new()),
            ])
            .unwrap(),
            b"A=x y\0B=\0\0"
        );
        assert!(encode_step_env(&[(OsString::from("A=B"), OsString::from("x"))]).is_err());
    }

    #[test]
    fn unshare_path_default_is_unset_only_and_empty_entries_are_not_cwd() {
        // Unset gets the platform default; set, even empty, is kept as set.
        let default = unshare_search_path(None);
        assert_eq!(default, platform_default_path());
        assert!(!default.is_empty());
        assert!(
            std::env::split_paths(&default).all(|dir| dir.is_absolute()),
            "{default:?}"
        );
        assert_eq!(unshare_search_path(Some(OsString::new())), OsString::new());
        assert_eq!(find_unshare(OsStr::new("")), None);
        // Empty entries find nothing by themselves, whatever the current
        // directory holds, and do not shadow a real entry after them.
        assert_eq!(find_unshare(OsStr::new("::")), None);
        // Relative entries resolve against the cwd, so they never search.
        assert_eq!(find_unshare(OsStr::new(".:bin:./tools")), None);
        let (dir, script) = fake_unshare("path", "exit 0");
        // An execute bit this process cannot use is not X_OK.
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o010)).unwrap();
        assert_eq!(find_unshare(dir.as_os_str()), None);
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let search = OsString::from(format!("::{}:", dir.display()));
        assert_eq!(find_unshare(&search), Some(script));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn console_line_and_step_states_name_every_opt_out() {
        let cfg = crate::io::dag_from_json(
            r#"{"steps":[
                {"group":"g","job":"a","cmd":"true"},
                {"group":"g","job":"b","cmd":"true","pid_namespace_opt_out_reason":"host pids"},
                {"group":"g","job":"c","cmd":"true","pid_namespace_opt_out_reason":"setuid helper"}]}"#,
        )
        .unwrap();
        assert_eq!(
            console_line(&cfg.steps),
            "[scheduler] pid namespaces: 1 step(s) namespaced; \
             opt-outs: g.b (host pids), g.c (setuid helper)"
        );
        assert_eq!(
            console_line(&cfg.steps[..1]),
            "[scheduler] pid namespaces: 1 step(s) namespaced; opt-outs: none"
        );
        assert_eq!(step_state(true, &cfg.steps[0]), "namespace");
        assert_eq!(step_state(true, &cfg.steps[1]), "host-opt-out");
        assert_eq!(step_state(false, &cfg.steps[1]), "host-default");
    }

    #[test]
    fn exit_code_preserves_exit_signal_and_cancellation() {
        assert_eq!(exit_code(Some(7 << 8), None), 7);
        assert_eq!(exit_code(Some(libc::SIGTERM), None), 143);
        assert_eq!(exit_code(Some(0), Some(libc::SIGTERM)), 143);
        assert_eq!(exit_code(Some(7 << 8), Some(libc::SIGTERM)), 7);
        assert_eq!(exit_code(None, Some(libc::SIGINT)), 130);
        assert_eq!(exit_code(None, None), 1);
        // Not PID 1 in a test harness (or a usage error if it somehow is).
        assert_eq!(run_pid_namespace_init(&[]), 2);
    }

    fn fake_unshare(name: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("dagrun_pid_ns_fake_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("unshare");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, script)
    }

    #[test]
    fn preflight_refuses_a_failing_or_unproven_unshare() {
        let (dir, script) = fake_unshare("denied", "echo 'user namespaces denied' >&2; exit 3");
        let error = preflight(Some(&script)).unwrap_err();
        assert_eq!(error, "unshare probe exited 3: user namespaces denied");
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, script) = fake_unshare("quiet", "exit 3");
        assert_eq!(
            preflight(Some(&script)).unwrap_err(),
            "unshare probe exited 3: <no stderr>"
        );
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, script) = fake_unshare("notoken", "echo hello");
        let error = preflight(Some(&script)).unwrap_err();
        assert!(
            error.contains("did not prove namespace PID 1 with its own /proc"),
            "{error}"
        );
        assert!(error.contains("stdout: hello"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);

        // The token must be an exact line, never a substring.
        for (name, body) in [
            ("substring", "echo xDAGRUN_PID_NAMESPACE_OKx"),
            ("padded", "echo ' DAGRUN_PID_NAMESPACE_OK '"),
        ] {
            let (dir, script) = fake_unshare(name, body);
            let error = preflight(Some(&script)).unwrap_err();
            assert!(error.contains("did not prove"), "{error}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        let error = preflight(Some(Path::new("/definitely/missing/unshare"))).unwrap_err();
        assert!(
            error.starts_with("unshare probe could not start: "),
            "{error}"
        );
    }

    #[test]
    fn preflight_accepts_the_token_and_bounds_a_hanging_probe() {
        let (dir, script) = fake_unshare("ok", "echo DAGRUN_PID_NAMESPACE_OK");
        let proved = preflight(Some(&script)).unwrap();
        assert_eq!(proved.unshare, script);
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, script) = fake_unshare("hang", "exec sleep 30");
        let error = preflight_with_timeout(Some(&script), Duration::from_secs(1)).unwrap_err();
        assert_eq!(
            error,
            "unshare probe timed out after 1s (no result; availability unknown)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
