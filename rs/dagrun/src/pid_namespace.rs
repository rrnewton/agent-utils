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

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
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
    executable: PathBuf,
}

impl PidNamespaceWrapper {
    /// The exact wrapper argv around `base_cmd`.
    ///
    /// The cancellation grace is derived from the scheduler's outer SIGTERM
    /// grace plus a two-second cushion, so the outer teardown always gets its
    /// full diagnostic window before the init escalates to SIGKILL itself.
    fn argv(&self, base_cmd: &str) -> Vec<String> {
        let grace = crate::scheduler::REAP_TERM_GRACE.as_secs() + 2;
        vec![
            self.unshare.display().to_string(),
            "--user".to_string(),
            "--map-current-user".to_string(),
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
            "--".to_string(),
            "bash".to_string(),
            "-c".to_string(),
            base_cmd.to_string(),
        ]
    }

    /// Wrap `base_cmd` as one shell command, every argv element quoted.
    ///
    /// `exec` replaces the step's bash leader, so the PID the runner reports
    /// is the wrapper (unshare parent) host PID: the process-group leader and
    /// tree root, not a namespace PID.
    ///
    /// `bash_env` is the `BASH_ENV` the caller held out of the outer bash's
    /// environment, reintroduced quoted immediately before the `exec` so
    /// only the inner bash sources it. Both shells are non-interactive
    /// `bash -c`, and `BASH_ENV` is the one file such a bash sources at
    /// startup: `ENV` needs an interactive POSIX shell, `ZDOTDIR` is zsh's,
    /// and POSIX mode suppresses `BASH_ENV` itself. Quoting keeps a value
    /// holding expansions literal until the inner bash expands it, as bash
    /// would anyway.
    pub(crate) fn wrap(&self, base_cmd: &str, bash_env: Option<&str>) -> String {
        let quoted: Vec<String> = self.argv(base_cmd).iter().map(|a| shell_quote(a)).collect();
        let command = format!("exec {}", quoted.join(" "));
        match bash_env {
            Some(value) => format!("export BASH_ENV={}\n{command}", shell_quote(value)),
            None => command,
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
/// The same default the Python edition's `shutil.which` and `execvp` use,
/// with the same `/bin:/usr/bin` fallback Python keeps as `os.defpath`.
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

fn find_unshare(path_var: &OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        // An empty entry is skipped, never read as the current directory:
        // the wrapper binary must not be whatever a checkout holds.
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join("unshare");
        let executable = std::fs::metadata(&candidate)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if executable {
            return Some(absolute(candidate));
        }
    }
    None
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
        executable: std::env::current_exe()
            .map(absolute)
            .map_err(|error| format!("current executable could not be resolved: {error}"))?,
    };
    let argv = wrapper.argv(PROBE_PAYLOAD);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("unshare probe could not start: {error}"))?;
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
    if !stdout.lines().any(|line| line.trim() == PROBE_TOKEN) {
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
            "usage: pid_namespace_init --cancellation-grace-seconds SECONDS -- COMMAND [ARG ...]"
        );
        2
    };
    if args.len() < 4 || args[0] != "--cancellation-grace-seconds" || args[2] != "--" {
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
    let command = &args[3..];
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
    let child = match Command::new(&command[0]).args(&command[1..]).spawn() {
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

    fn wrapper() -> PidNamespaceWrapper {
        PidNamespaceWrapper {
            unshare: PathBuf::from("/usr/bin/unshare"),
            executable: PathBuf::from("/opt/dag run/dagrun"),
        }
    }

    #[test]
    fn wrapper_argv_and_quoting_are_exact() {
        assert_eq!(
            wrapper().argv("echo hi"),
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
                "--",
                "bash",
                "-c",
                "echo hi",
            ]
        );
        let wrapped = wrapper().wrap("echo 'hi there'; x=$(y)", None);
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
        // A held-back BASH_ENV comes back quoted, immediately before the
        // exec, never as shell syntax of its own.
        let held = wrapper().wrap("true", Some("/tmp/a b/$(danger)'quoted"));
        assert!(
            held.starts_with(
                "export BASH_ENV='/tmp/a b/$(danger)'\"'\"'quoted'\nexec '/usr/bin/unshare' "
            ),
            "{held}"
        );
        assert_eq!(
            wrapper().wrap("true", Some("")).lines().next(),
            Some("export BASH_ENV=''")
        );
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
        let (dir, script) = fake_unshare("path", "exit 0");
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
