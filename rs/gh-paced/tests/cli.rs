//! End-to-end tests of the built `gh-paced` binary against a fake `gh` shell script.
//!
//! These run real processes on the real clock, so the budgets come from a per-test config file
//! with short intervals. The assertions don't measure that clock: a wait is proved by the
//! computed wait in gh-paced's own message, by the admission times it recorded, or by an
//! outcome a broken wait couldn't produce (a signal, a refusal, a holder still holding), and
//! a poll for an event gets a bound far past anything the work needs. The decision logic is
//! covered with a fake clock in `replay.rs` and the unit tests; this file checks what only real
//! processes can show: the shared lock across processes, pass-through of exit codes, output,
//! stdin and signals, and the command-line surface.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_gh-paced");

/// The PATH a test child sees. `GH_PACED_TEST_PATH` lets a hermetic run
/// point at a directory of coreutils with no `gh` in it at all, so the
/// only gh a test could reach is the recorder it wrote itself.
fn test_path() -> String {
    std::env::var("GH_PACED_TEST_PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string())
}

const FAKE_GH: &str = r#"#!/bin/bash
# Fake gh for the pacer's tests (the script mustn't name the pacer, or the
# real-gh scan would refuse the fake itself). Logs each call with a nanosecond timestamp.
log="${FAKE_GH_LOG:?}"
# Bracketed arguments, one bracket per word, where `$*` alone would show an empty separate
# value only as a double space. Off unless a test asks, so no other log reading moves.
if [ -n "${FAKE_GH_LOG_ARGV:-}" ]; then
  { printf '%s argv' "$(date +%s.%N)"; for a in "$@"; do printf ' [%s]' "$a"; done; printf '\n'; } >> "$log"
fi
# The git variables a child may and may not see, beside the host. The identity read carries
# the same text as an ordinary spawn, so one assertion covers every route.
child_env="GH_HOST=${GH_HOST-<unset>} GIT_CONFIG_COUNT=${GIT_CONFIG_COUNT-<unset>} GIT_CONFIG_KEY_0=${GIT_CONFIG_KEY_0-<unset>} GIT_CONFIG_PARAMETERS=${GIT_CONFIG_PARAMETERS-<unset>} GIT_TEMPLATE_DIR=${GIT_TEMPLATE_DIR-<unset>} GIT_SSH_COMMAND=${GIT_SSH_COMMAND-<unset>} GIT_EXEC_PATH=${GIT_EXEC_PATH-<unset>} GIT_PROXY_COMMAND=${GIT_PROXY_COMMAND-<unset>} GIT_SSL_NO_VERIFY=${GIT_SSL_NO_VERIFY-<unset>} GIT_TRACE2_EVENT=${GIT_TRACE2_EVENT-<unset>} GIT_FUTURE_KNOB=${GIT_FUTURE_KNOB-<unset>} SSH_ASKPASS=${SSH_ASKPASS-<unset>} GIT_EDITOR=${GIT_EDITOR-<unset>} GIT_DIR=${GIT_DIR-<unset>} GIT_COMMON_DIR=${GIT_COMMON_DIR-<unset>} GIT_WORK_TREE=${GIT_WORK_TREE-<unset>} GIT_SSL_CAINFO=${GIT_SSL_CAINFO-<unset>} GIT_SSL_CAPATH=${GIT_SSL_CAPATH-<unset>} GIT_INDEX_FILE=${GIT_INDEX_FILE-<unset>} GIT_PREFIX=${GIT_PREFIX-<unset>} GIT_CEILING_DIRECTORIES=${GIT_CEILING_DIRECTORIES-<unset>} GIT_DISCOVERY_ACROSS_FILESYSTEM=${GIT_DISCOVERY_ACROSS_FILESYSTEM-<unset>} GIT_TERMINAL_PROMPT=${GIT_TERMINAL_PROMPT-<unset>} GIT_AUTHOR_NAME=${GIT_AUTHOR_NAME-<unset>} GIT_AUTHOR_EMAIL=${GIT_AUTHOR_EMAIL-<unset>} GIT_AUTHOR_DATE=${GIT_AUTHOR_DATE-<unset>} GIT_COMMITTER_NAME=${GIT_COMMITTER_NAME-<unset>} GIT_COMMITTER_EMAIL=${GIT_COMMITTER_EMAIL-<unset>} GIT_COMMITTER_DATE=${GIT_COMMITTER_DATE-<unset>}"
# Hold a capture open with a descendant beside this script, as a credential store or a refresh
# that never answers would. The descendant resets SIGINT to the default first, because a shell
# without job control starts background commands with it ignored and a real gh descendant
# doesn't carry that disposition; it also drops the pipes, so only a signal sent to the whole
# process group can end it, not the cleanup after this script dies.
hold_capture() {
  env --default-signal=INT sleep 300 >/dev/null 2>&1 &
  echo "$(date +%s.%N) $1-hold $$ $!" >> "$log"
  sleep 300
}
# The local identity read, and a pinned local `auth token --no-refresh`, which
# reach the fake in exactly the same shape. No token variable may be present:
# the stored login is the only thing that may answer.
if [ "$1 $2 $3" = "auth token --no-refresh" ]; then
  echo "$(date +%s.%N) identity $* GH_TOKEN=${GH_TOKEN-<unset>} GITHUB_TOKEN=${GITHUB_TOKEN-<unset>} GH_ENTERPRISE_TOKEN=${GH_ENTERPRISE_TOKEN-<unset>} GITHUB_ENTERPRISE_TOKEN=${GITHUB_ENTERPRISE_TOKEN-<unset>} $child_env" >> "$log"
  if [ -n "${FAKE_GH_IDENTITY_HOLD:-}" ]; then hold_capture identity; fi
  [ -n "${FAKE_GH_NO_LOGIN:-}" ] && exit 1
  printf '%s\n' "${FAKE_GH_TOKEN:-stored-token-test}"
  exit 0
fi
if [ -n "${FAKE_GH_LOG_ENV:-}" ]; then
  echo "$(date +%s.%N) env $* GH_HOST=${GH_HOST-<unset>} GH_TOKEN=${GH_TOKEN-<unset>} GITHUB_TOKEN=${GITHUB_TOKEN-<unset>} GH_ENTERPRISE_TOKEN=${GH_ENTERPRISE_TOKEN-<unset>} GITHUB_ENTERPRISE_TOKEN=${GITHUB_ENTERPRISE_TOKEN-<unset>} $child_env" >> "$log"
fi
if [ "$1 $2" = "api rate_limit" ] && [ $# -eq 2 ]; then
  echo "$(date +%s.%N) rate_limit" >> "$log"
  if [ -n "${FAKE_GH_RATE_HOLD:-}" ]; then hold_capture rate; fi
  if [ -n "${FAKE_GH_RATE_STDERR_FILE:-}" ]; then cat "$FAKE_GH_RATE_STDERR_FILE" >&2; fi
  if [ -n "${FAKE_GH_RATE_JSON:-}" ]; then printf '%s\n' "$FAKE_GH_RATE_JSON"; else
    r=$(( $(date +%s) + 3000 ))
    printf '{"resources":{"core":{"limit":5000,"used":10,"remaining":4990,"reset":%s},"graphql":{"limit":5000,"used":0,"remaining":5000,"reset":%s},"search":{"limit":30,"used":0,"remaining":30,"reset":%s}}}\n' "$r" "$r" "$r"
  fi
  exit 0
fi
echo "$(date +%s.%N) start $*" >> "$log"
if [ -n "${FAKE_GH_IGNORE_TERM:-}" ]; then trap '' TERM; fi
if [ -n "${FAKE_GH_SIGSTATUS:-}" ]; then grep -E '^Sig(Blk|Ign)' /proc/$$/status > "$FAKE_GH_SIGSTATUS"; fi
if [ -n "${FAKE_GH_STDIN_FILE:-}" ]; then cat > "$FAKE_GH_STDIN_FILE"; fi
if [ -n "${FAKE_GH_FILES_FILE:-}" ]; then
  # What the fake was actually handed in files, snapshot copies included: a bare absolute
  # path, a --flag=/path value, or a key=@/path typed field. Off unless a test asks, so a
  # route test can show a value reached gh rather than only that gh ran.
  for a in "$@"; do
    case "$a" in *@/*) f="${a##*@}";; *=/*) f="${a#*=}";; /*) f="$a";; *) f="";; esac
    if [ -n "$f" ] && [ -f "$f" ]; then { printf 'FILE %s\n' "$f"; cat "$f"; printf '\nENDFILE\n'; } >> "$FAKE_GH_FILES_FILE"; fi
  done
fi
if [ -n "${FAKE_GH_NESTED:-}" ]; then
  # Run a nested paced write from inside this call, as a gh alias or extension would.
  n="$FAKE_GH_NESTED"
  FAKE_GH_NESTED= FAKE_GH_SLEEP= FAKE_GH_GO= FAKE_GH_BG_GO= "$n" --account test -- issue comment 99 --body nested
  echo "$(date +%s.%N) nested-rc $?" >> "$log"
fi
if [ -n "${FAKE_GH_EDIT:-}" ]; then
  # Open the editor on a file as gh does: split the editor command and append the file name.
  run_editor() { local f="$2"; eval "set -- $1"; "$@" "$f"; }
  ed="${GH_EDITOR:-${GIT_EDITOR:-${VISUAL:-${EDITOR:-nano}}}}"
  printf 'initial\n' > "$FAKE_GH_EDIT"
  echo "$(date +%s.%N) editor $ed" >> "$log"
  if run_editor "$ed" "$FAKE_GH_EDIT"; then
    echo "$(date +%s.%N) edited $(wc -c < "$FAKE_GH_EDIT")" >> "$log"
  else
    rc=$?; echo "$(date +%s.%N) editor-failed $rc" >> "$log"
    echo "could not prompt: editor exit status $rc" >&2; exit 1
  fi
fi
# gh is one process, so nothing it leaves behind holds its streams: the sleep, orphaned when a
# deadline stops this script, must not either.
if [ -n "${FAKE_GH_SLEEP:-}" ]; then sleep "$FAKE_GH_SLEEP" >/dev/null 2>&1; fi
# One stderr line before the wait below, so a test can watch the wrapper record what that line
# showed, set something up, and only then let the rest of the output arrive.
if [ -n "${FAKE_GH_STDERR_HEAD:-}" ]; then printf '%s\n' "$FAKE_GH_STDERR_HEAD" >&2; fi
# Write nothing more until the file FAKE_GH_GO exists (at most ten minutes, far past anything the
# work needs), so a test can set something up first, such as holding the account lock, or keep
# this gh alive until an observer has provably met it. A sleep can't promise either on a host
# above 75% CPU, because the test itself is what gets descheduled.
if [ -n "${FAKE_GH_GO:-}" ]; then
  i=0; while [ ! -e "$FAKE_GH_GO" ] && [ "$i" -lt 12000 ]; do sleep 0.05; i=$((i + 1)); done
fi
# Write to descriptor N without end, dying by SIGPIPE once the reader goes away (as gh would).
if [ -n "${FAKE_GH_FOREVER:-}" ]; then exec yes forever >&"$FAKE_GH_FOREVER"; fi
if [ -n "${FAKE_GH_BG:-}" ] || [ -n "${FAKE_GH_BG_GO:-}" ]; then
  # Leave a background helper running past gh's exit, holding every inherited descriptor.
  # FAKE_GH_BG_GO keeps it there until that file exists (at most ten minutes), which is the
  # shape a test wants: the helper is alive because nothing has released it, not because a
  # three-second sleep happened to outlast the wrapper and the test's next call. The bg-end
  # line still comes from inside the helper, before it exits, so it proves the release was
  # seen rather than that the descriptors are gone; a test that needs the exit probes the lock.
  ( if [ -n "${FAKE_GH_BG_GO:-}" ]; then
      i=0; while [ ! -e "$FAKE_GH_BG_GO" ] && [ "$i" -lt 12000 ]; do sleep 0.05; i=$((i + 1)); done
    else sleep "$FAKE_GH_BG"; fi
    echo "$(date +%s.%N) bg-end $*" >> "$log") >/dev/null 2>&1 &
fi
if [ -n "${FAKE_GH_LATE_ERR:-}" ]; then
  # Leave a helper that keeps gh's stderr after gh exits: quiet for FAKE_GH_LATE_ERR seconds,
  # then FAKE_GH_LATE_LINES lines half a second apart (as a process gh started may write).
  ( if [ -n "${FAKE_GH_LATE_GO:-}" ]; then
      while [ ! -e "$FAKE_GH_LATE_GO" ]; do sleep 0.05; done
    else sleep "$FAKE_GH_LATE_ERR"; fi
    echo "$(date +%s.%N) helper-write" >> "$log"
    i=1; while [ "$i" -le "${FAKE_GH_LATE_LINES:-1}" ]; do
      echo "helper line $i ${FAKE_GH_LATE_TEXT:-}" >&2; i=$((i + 1)); sleep 0.5
    done
    echo "$(date +%s.%N) helper-end" >> "$log" ) </dev/null >/dev/null &
fi
if [ -n "${FAKE_GH_STDOUT_HEAD:-}" ]; then printf '%s' "$FAKE_GH_STDOUT_HEAD"; fi
if [ -n "${FAKE_GH_STDOUT_STEPS:-}" ]; then
  # Write each part (separated by the unit separator, 0x1f) with no line end after it, logging
  # "step N" after part N and pausing a second before the next, as gh writing in pieces would.
  # FAKE_GH_STEPS_GO replaces that pause with a release file (at most ten minutes), for a test
  # that has to watch the wrapper read one part before the next one exists: a second can't
  # promise that on a hot host, and parts that pile up in the pipe arrive as one read.
  rest="$FAKE_GH_STDOUT_STEPS"; i=0
  while :; do
    part="${rest%%$'\037'*}"; printf '%s' "$part"; i=$((i + 1))
    echo "$(date +%s.%N) step $i" >> "$log"
    [ "$part" = "$rest" ] && break
    rest="${rest#*$'\037'}"
    if [ -n "${FAKE_GH_STEPS_GO:-}" ]; then
      j=0; while [ ! -e "$FAKE_GH_STEPS_GO" ] && [ "$j" -lt 12000 ]; do sleep 0.05; j=$((j + 1)); done
    else sleep 1; fi
  done
fi
if [ -n "${FAKE_GH_STDOUT_BYTES:-}" ]; then head -c "$FAKE_GH_STDOUT_BYTES" /dev/zero | tr '\0' x; echo; fi
if [ -n "${FAKE_GH_STDOUT:-}" ]; then printf '%s\n' "$FAKE_GH_STDOUT"; fi
if [ -n "${FAKE_GH_HOLD_LINES:-}" ]; then
  # Leave a helper that keeps gh's stdout after gh exits, writes FAKE_GH_HOLD_LINES long
  # header-shaped lines to it at once, and then stands until FAKE_GH_HOLD_GO exists (at most
  # ten minutes). The lines are the point rather than their timing: there are far more of them
  # than a pipe holds, so a writer whose consumer isn't reading stays blocked however long the
  # host takes, and the helper stays because nothing released it.
  ( pad=$(printf 'x%.0s' {1..1000}); i=1
    while [ "$i" -le "$FAKE_GH_HOLD_LINES" ]; do
      printf 'X-Held: %s\r\n' "$pad"; i=$((i + 1))
    done
    if [ -n "${FAKE_GH_HOLD_GO:-}" ]; then
      i=0; while [ ! -e "$FAKE_GH_HOLD_GO" ] && [ "$i" -lt 12000 ]; do sleep 0.05; i=$((i + 1)); done
    fi ) </dev/null 2>/dev/null &
fi
if [ -n "${FAKE_GH_STDERR:-}" ]; then printf '%s\n' "$FAKE_GH_STDERR" >&2; fi
if [ -n "${FAKE_GH_STDERR_BYTES:-}" ]; then head -c "$FAKE_GH_STDERR_BYTES" /dev/zero | tr '\0' y >&2; echo >&2; fi
if [ -n "${FAKE_GH_STDERR_HELPER_BYTES:-}" ]; then
  # A helper writes the bytes after gh exits, so gh's exit doesn't wait for a reader that's
  # standing in a hook. There are far more bytes than a pipe holds, which is what leaves the
  # stderr writer blocked until the test reads.
  ( head -c "$FAKE_GH_STDERR_HELPER_BYTES" /dev/zero | tr '\0' y >&2; echo >&2 ) </dev/null >/dev/null &
fi
echo "$(date +%s.%N) end $*" >> "$log"
if [ -n "${FAKE_GH_SIGNAL:-}" ]; then kill -s "$FAKE_GH_SIGNAL" $$; sleep 5; fi
exit "${FAKE_GH_EXIT:-0}"
"#;

/// Write an executable from a child process, never from this one.
///
/// A sibling test thread can fork while this process holds a fake open
/// for writing, and that child keeps the descriptor until it execs, so
/// the next exec of the fake fails with "Text file busy". Passing alone
/// only confirms that race. A child writer leaves no write descriptor
/// anywhere in this process, so there's nothing for a sibling's fork to
/// inherit, and no spawn needs a retry that could re-run a call the
/// pacer already charged.
fn write_executable(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exec /bin/cat > \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    assert!(child.wait().unwrap().success(), "writing {path:?}");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Copy an executable the same way, for a copy this test then runs.
fn copy_executable(from: &std::path::Path, to: &std::path::Path) {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    assert!(
        Command::new("/bin/cp")
            .arg(from)
            .arg(to)
            .status()
            .unwrap()
            .success(),
        "copying {from:?}"
    );
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A scratch directory with a fake gh, a state directory and a config file.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str, config: &str) -> Self {
        // A counter beside the pid and name, so two tests that pick
        // the same name — a shared helper's callers included — can't
        // remove each other's directory mid-run.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-paced-cli-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        write_executable(&dir.join("gh"), FAKE_GH.as_bytes());
        std::fs::write(dir.join("config.json"), config).unwrap();
        std::fs::write(dir.join("gh.log"), "").unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// `gh-paced --account test -- <args>` with a clean environment.
    fn cmd(&self, args: &[&str]) -> Command {
        self.paced(&["--account", "test"], args)
    }

    /// `gh-paced <own> -- <args>` with a clean environment.
    fn paced(&self, own: &[&str], args: &[&str]) -> Command {
        self.paced_program(std::path::Path::new(BIN), own, args)
    }

    /// `paced` through a named copy of the binary, so a hardlink test
    /// can run the copy whose inode its hardlink shares.
    fn paced_program(&self, program: &std::path::Path, own: &[&str], args: &[&str]) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", test_path())
            .env("HOME", self.path("home"))
            .env("GH_PACED_REAL_GH", self.path("gh"))
            .env("GH_PACED_STATE_DIR", self.path("state"))
            .env("GH_PACED_CONFIG", self.path("config.json"))
            .env("FAKE_GH_LOG", self.path("gh.log"))
            .args(own)
            .arg("--")
            .args(args)
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = self.cmd(args);
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    /// `(time, event, args)` lines from the fake gh log.
    fn log(&self) -> Vec<(f64, String, String)> {
        std::fs::read_to_string(self.path("gh.log"))
            .unwrap()
            .lines()
            .map(|l| {
                let mut it = l.splitn(3, ' ');
                let t = it.next().unwrap().parse().unwrap();
                let ev = it.next().unwrap_or("").to_string();
                (t, ev, it.next().unwrap_or("").to_string())
            })
            .collect()
    }

    fn starts(&self) -> Vec<(f64, String)> {
        self.log()
            .into_iter()
            .filter(|(_, ev, _)| ev == "start")
            .map(|(t, _, a)| (t, a))
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Writes 1 per second (burst 1); reads 60/min with burst 10.
const FAST: &str = r#"{"write": {"per_minute": 60, "burst": 1, "per_hour": 30, "max_in_flight": 1},
                      "read": {"per_minute": 60, "burst": 10, "per_hour": 500}}"#;

#[test]
fn exit_code_stdout_and_stderr_pass_through() {
    let sb = Sandbox::new("exit", FAST);
    let o = sb.run(
        &["pr", "view", "5"],
        &[
            ("FAKE_GH_EXIT", "3"),
            ("FAKE_GH_STDOUT", "hello out"),
            ("FAKE_GH_STDERR", "hello err"),
        ],
    );
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    assert_eq!(stdout(&o), "hello out\n");
    assert!(stderr(&o).contains("hello err"), "{}", stderr(&o));
    assert!(
        !stderr(&o).contains("GH-PACED"),
        "a quiet call prints nothing extra: {}",
        stderr(&o)
    );
}

#[test]
fn signal_death_is_reproduced() {
    let sb = Sandbox::new("signal", FAST);
    let o = sb.run(&["pr", "view", "5"], &[("FAKE_GH_SIGNAL", "TERM")]);
    assert_eq!(
        o.status.signal(),
        Some(libc::SIGTERM),
        "{:?} {}",
        o.status,
        stderr(&o)
    );
}

/// `(blocked, ignored)` signal masks the fake gh saw.
fn child_masks(path: &std::path::Path) -> (u64, u64) {
    let text = std::fs::read_to_string(path).unwrap();
    let field = |name: &str| {
        let line = text.lines().find(|l| l.starts_with(name)).unwrap();
        u64::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap()
    };
    (field("SigBlk:"), field("SigIgn:"))
}

fn bit(sig: i32) -> u64 {
    1u64 << (sig - 1)
}

#[test]
fn child_gets_default_signal_handling_and_inherits_ignored_signals() {
    let sb = Sandbox::new("sigmask", FAST);
    let status = sb.path("sig.txt");
    let status_s = status.display().to_string();
    let o = sb.run(&["pr", "view", "5"], &[("FAKE_GH_SIGSTATUS", &status_s)]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let (blocked, ignored) = child_masks(&status);
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        assert_eq!(
            blocked & bit(sig),
            0,
            "signal {sig} blocked in gh: {blocked:x}"
        );
        assert_eq!(
            ignored & bit(sig),
            0,
            "signal {sig} ignored in gh: {ignored:x}"
        );
    }
    // Started like `nohup gh-paced ...`: SIGHUP ignored, so gh must inherit that too.
    let mut cmd = sb.cmd(&["pr", "view", "6"]);
    cmd.env("FAKE_GH_SIGSTATUS", &status_s);
    // SAFETY: signal() is async-signal-safe; this runs in the forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let o = cmd.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let (blocked, ignored) = child_masks(&status);
    assert_ne!(
        ignored & bit(libc::SIGHUP),
        0,
        "SIGHUP no longer ignored in gh: {ignored:x}"
    );
    assert_eq!(blocked & bit(libc::SIGTERM), 0);
}

#[test]
fn stdin_reaches_gh_untouched() {
    let sb = Sandbox::new("stdin", FAST);
    let got = sb.path("stdin.out");
    let got_s = got.display().to_string();
    // A read's input is inspected for a credential of its own and then
    // replayed whole. The input is far larger than the content guard's
    // write limit, so a copy capped there would arrive truncated.
    let big: Vec<u8> = (0..100_000u32)
        .map(|i| b"abcdefgh\n"[(i % 9) as usize])
        .collect();
    let mut child = sb
        .cmd(&["api", "-X", "GET", "repos/o/r/issues", "--input", "-"])
        .env("FAKE_GH_STDIN_FILE", &got_s)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = {
        let big = big.clone();
        std::thread::spawn(move || input.write_all(&big))
    };
    let o = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        std::fs::read(&got).unwrap(),
        big,
        "read input arrived whole"
    );
    // A GraphQL request on stdin may be a mutation, so it is classified WRITE (fail safe): the
    // body is buffered for the content guard and then replayed byte for byte.
    let query = b"{\"query\":\"query { viewer { login } }\"}";
    let mut child = sb
        .cmd(&["api", "graphql", "--input", "-"])
        .env("FAKE_GH_STDIN_FILE", &got_s)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(query).unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read(&got).unwrap(), query);
    // A write body on stdin is buffered the same way.
    let body = b"{\"body\":\"a short prose note\"}\n";
    let mut child = sb
        .cmd(&[
            "api",
            "-X",
            "POST",
            "repos/o/r/issues/1/comments",
            "--input",
            "-",
        ])
        .env("FAKE_GH_STDIN_FILE", &got_s)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(body).unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read(&got).unwrap(), body);
    // Both buffered bodies were charged as writes.
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert_eq!(
        st["buckets"]["write"]["window"].as_array().unwrap().len(),
        2,
        "{st}"
    );
}

#[test]
fn content_guard_refuses_before_gh_runs() {
    let sb = Sandbox::new("guard", FAST);
    let encoded: String = (0..3000).map(|i| ["Ab3", "x9Z", "Qq7"][i % 3]).collect();
    let request = sb.path("part.request.json");
    std::fs::write(&request, serde_json::json!({ "body": encoded }).to_string()).unwrap();
    let request = request.display().to_string();
    let o = sb.run(
        &[
            "api",
            "--method",
            "POST",
            "repos/o/r/issues/1/comments",
            "--input",
            &request,
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(65), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains("GH-PACED REFUSED [test] content guard"),
        "{err}"
    );
    assert!(err.contains("over the 8192-byte limit"), "{err}");
    assert!(err.contains("base64-looking run"), "{err}");
    let o = sb.run(
        &["pr", "comment", "1", "--body", &"word ".repeat(2000)],
        &[],
    );
    assert_eq!(o.status.code(), Some(65), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh never ran: {:?}", sb.log());
    // The audit log records the refusal without the body.
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("\"refuse\""), "{audit}");
    assert!(!audit.contains("Ab3x9Z"), "audit must not hold bodies");
    assert!(!audit.contains("word word"), "audit must not hold bodies");
    // An explicit override lets it through, loudly.
    let o = sb.run(
        &["pr", "comment", "1", "--body", &"word ".repeat(2000)],
        &[("GH_PACED_ALLOW_LARGE_BODY", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("content guard skipped"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn concurrent_processes_share_one_write_budget() {
    let sb = Sandbox::new("shared", FAST);
    let children: Vec<_> = (0..3)
        .map(|i| {
            sb.cmd(&["issue", "comment", &format!("{i}"), "--body", "short note"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    }
    let mut starts: Vec<f64> = sb.starts().iter().map(|(t, _)| *t).collect();
    starts.sort_by(f64::total_cmp);
    assert_eq!(starts.len(), 3);
    // The fake gh's own timestamps include bash start-up jitter, so the spacing is checked on
    // the admission times gh-paced recorded under the shared lock.
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    let mut admitted: Vec<f64> = st["buckets"]["write"]["window"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e[0].as_f64().unwrap())
        .collect();
    admitted.sort_by(f64::total_cmp);
    assert_eq!(admitted.len(), 3, "{st}");
    for pair in admitted.windows(2) {
        assert!(
            pair[1] - pair[0] >= 1.0 - 1e-6,
            "admitted {} s apart: {admitted:?}",
            pair[1] - pair[0]
        );
    }
    // The recorded admissions above are the spacing proof. The fake's
    // own start times and this test's clock would only measure how a
    // hot machine scheduled bash after each admission.
    assert_eq!(
        st["in_flight"].as_array().unwrap().len(),
        0,
        "holders released: {st}"
    );
}

#[test]
fn only_one_write_in_flight_per_account() {
    // Bucket allows 5 at once; the in-flight limit must still serialize them.
    let cfg = r#"{"write": {"per_minute": 60, "burst": 5, "per_hour": 30, "max_in_flight": 1}}"#;
    let sb = Sandbox::new("inflight", cfg);
    // The first gh stands until the test releases it, and the audit's
    // throttle record says the second writer has met it there. Two
    // 1.5-second sleeps asked the second process to reach admission
    // before the first expired, which is a scheduling promise a hot
    // host doesn't make.
    let go = ReleaseFile::new(&sb, "go");
    let first = sb
        .cmd(&["issue", "comment", "0", "--body", "short note"])
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "start issue comment 0");
    let second = sb
        .cmd(&["issue", "comment", "1", "--body", "short note"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_in_flight_wait(&sb);
    go.release();
    let outputs: Vec<Output> = [first, second]
        .into_iter()
        .map(|c| c.wait_with_output().unwrap())
        .collect();
    for o in &outputs {
        assert_eq!(o.status.code(), Some(0), "{}", stderr(o));
    }
    let log: Vec<(f64, String)> = sb
        .log()
        .into_iter()
        .filter(|(_, ev, _)| ev == "start" || ev == "end")
        .map(|(t, ev, _)| (t, ev))
        .collect();
    let mut sorted = log.clone();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let events: Vec<&str> = sorted.iter().map(|(_, e)| e.as_str()).collect();
    assert_eq!(
        events,
        ["start", "end", "start", "end"],
        "overlapping writes: {sorted:?}"
    );
    let waited = outputs
        .iter()
        .any(|o| stderr(o).contains("1 write(s) already in flight on this host"));
    assert!(
        waited,
        "the second writer announced the wait: {:?}",
        outputs.iter().map(stderr).collect::<Vec<_>>()
    );
}

#[test]
fn sleeps_within_the_bound_and_refuses_beyond_it() {
    // The bucket is frozen rather than refilling (see
    // `freeze_bucket`), so neither half has an interval the test must
    // arrive inside. The old form ran both halves against one
    // ten-second interval and claimed scheduling couldn't spend it,
    // which wasn't true: moving the window entry back before the
    // sleeping half left the bucket's `updated` and level where they
    // were, and twelve seconds of simulated deschedule failed it
    // while production behaved correctly. The lock and the bound are
    // an hour, because the call below may wake while this test holds
    // the lock to free its token, and a test descheduled before it
    // frees one only costs the call another identical sleep.
    let cfg = r#"{"lock_wait_secs": 3600, "max_wait_secs": 3600, "write": {"per_minute": 30, "burst": 1, "per_hour": 30, "max_in_flight": 1}}"#;
    let sb = Sandbox::new("bound", cfg);
    let args = ["pr", "comment", "1", "--body", "short note"];
    let o = sb.run(&args, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    freeze_bucket(&sb, "write");
    // The next slot computes to 2 s on every pass, so a 1 s bound
    // refuses without running gh however late this process started,
    // and the message carries that computed wait.
    let o = sb.run(&args, &[("GH_PACED_MAX_WAIT", "1")]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains("GH-PACED REFUSED [test] write budget 30/min (burst 1) per host reached"),
        "{err}"
    );
    assert!(err.contains("the next slot is in 2 s"), "{err}");
    assert!(err.contains("beyond GH_PACED_MAX_WAIT=1 s"), "{err}");
    assert_eq!(sb.starts().len(), 1);
    // Within the bound the call sleeps and warns. Its throttle record
    // is the event this test waits for, and only then does the token
    // come back, so the re-check after the sleep is what runs gh.
    let child = sb
        .cmd(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_budget_sleep(&sb);
    free_bucket(&sb, "write");
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains(
            "GH-PACED WARNING [test] write budget 30/min (burst 1) per host reached; sleeping 2 s"
        ),
        "{err}"
    );
    assert!(err.contains(" ET)"), "{err}");
    assert_eq!(sb.starts().len(), 2);
}

#[test]
fn github_pushback_starts_a_cooldown() {
    let sb = Sandbox::new("pushback", FAST);
    let o = sb.run(
        &["pr", "list"],
        &[
            ("FAKE_GH_STDERR", "HTTP 403: You have exceeded a secondary rate limit and have been temporarily blocked"),
            ("FAKE_GH_EXIT", "1"),
        ],
    );
    assert_eq!(
        o.status.code(),
        Some(1),
        "gh's status passes through: {}",
        stderr(&o)
    );
    let err = stderr(&o);
    assert!(
        err.contains("secondary rate limit and have been"),
        "gh's own stderr is shown: {err}"
    );
    assert!(err.contains("GH-PACED PUSHBACK [test]"), "{err}");
    assert!(err.contains("Never switch accounts"), "{err}");
    for args in [
        &["pr", "view", "1"][..],
        &["pr", "comment", "1", "--body", "x"],
        &["auth", "git-credential", "get"],
    ] {
        let o = sb.run(args, &[("GH_PACED_MAX_WAIT", "5")]);
        assert_eq!(o.status.code(), Some(75), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains("cooldown"), "{}", stderr(&o));
    }
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.log());
    // Status shows the cooldown.
    let o = Command::new(BIN)
        .env_clear()
        .env("HOME", sb.path("home"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args(["status", "--account", "test"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).contains("COOLDOWN:"), "{}", stdout(&o));
}

/// During a cooldown the git credential helper is refused at once, with one line, and prints
/// `quit=1` so git stops instead of prompting: with the default 900 s GH_PACED_MAX_WAIT it used
/// to sleep out the whole cooldown inside git.
#[test]
fn credential_helper_is_refused_at_once_during_a_cooldown() {
    let sb = Sandbox::new("cred-cooldown", FAST);
    let o = sb.run(
        &["pr", "list"],
        &[
            ("FAKE_GH_STDERR", "HTTP 403: You have exceeded a secondary rate limit and have been temporarily blocked"),
            ("FAKE_GH_EXIT", "1"),
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    // The outcome is the proof: a call that slept out the cooldown
    // would have run gh, and this one refused with the computed time
    // still left in its one line.
    let o = sb.run(&["auth", "git-credential", "get"], &[]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(75), "{err}");
    assert_eq!(stdout(&o), "quit=1\n", "{err}");
    let refused: Vec<&str> = err.lines().filter(|l| l.contains("REFUSED")).collect();
    assert_eq!(refused.len(), 1, "{err}");
    assert!(
        refused[0].contains("cooldown after GitHub pushback"),
        "{err}"
    );
    assert!(refused[0].contains(" s left (ends "), "{err}");
    assert_eq!(err.lines().count(), 1, "one line: {err}");
    assert_eq!(sb.starts().len(), 1, "gh did not run: {:?}", sb.log());
    // Other classes are not told to quit, and still refuse against GH_PACED_MAX_WAIT.
    let o = sb.run(&["pr", "view", "1"], &[("GH_PACED_MAX_WAIT", "5")]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    assert!(
        stderr(&o).contains("beyond GH_PACED_MAX_WAIT=5 s"),
        "{}",
        stderr(&o)
    );
}

/// GH_PACED_GIT_MAX_WAIT bounds a credential call's budget wait: beyond it the call is refused
/// at once with `quit=1`, and within it the call waits and runs.
#[test]
fn credential_helper_wait_is_bounded_by_its_own_knob() {
    // The bucket is frozen (see `freeze_bucket`), where the old form
    // spent the only token at one a second and then needed the next
    // process to reach admission inside that second, start-up and
    // identity capture included. Two seconds between the calls
    // refilled the token and left nothing to refuse. The replay
    // suite pins the bound's arithmetic under a fake clock; what a
    // real process adds is the environment knob, `quit=1`, and a
    // sleep that re-checks and runs gh. The general bound and the
    // lock stand far past the credential one below, so the knob
    // under test is the smaller of them and the one named.
    let sb = Sandbox::new(
        "cred-bound",
        r#"{"lock_wait_secs": 3600, "max_wait_secs": 604800, "git_credential": {"per_minute": 30, "burst": 1, "per_hour": 120}}"#,
    );
    let o = sb.run(&["auth", "git-credential", "get"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    freeze_bucket(&sb, "git_credential");
    let o = sb.run(
        &["auth", "git-credential", "get"],
        &[("GH_PACED_GIT_MAX_WAIT", "0")],
    );
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(75), "{err}");
    assert_eq!(stdout(&o), "quit=1\n", "{err}");
    assert!(err.contains("the next slot is in 2 s"), "{err}");
    assert!(err.contains("beyond GH_PACED_GIT_MAX_WAIT=0 s"), "{err}");
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.log());
    // Within an hour of its own knob the call sleeps for the token.
    // The throttle record says it met the empty bucket, and the
    // token comes back only after that, so the re-check runs gh
    // however many identical sleeps a deschedule cost in between.
    let child = sb
        .cmd(&["auth", "git-credential", "get"])
        .env("GH_PACED_GIT_MAX_WAIT", "3600")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_budget_sleep(&sb);
    free_bucket(&sb, "git_credential");
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    assert!(
        stderr(&o).contains(
            "GH-PACED WARNING [test] git_credential budget 30/min (burst 1) per host reached; sleeping 2 s"
        ),
        "{}",
        stderr(&o)
    );
    assert_eq!(sb.starts().len(), 2, "{:?}", sb.log());
}

/// Every failure before gh starts tells git to quit, so git never falls back to prompting for a
/// password; a failure after gh started, and any other command, prints nothing on stdout.
#[test]
fn credential_helper_quits_on_every_failure_before_gh_starts() {
    let sb = Sandbox::new("cred-quit", FAST);
    let get = ["auth", "git-credential", "get"];
    // Nesting depth.
    let o = sb.run(&get, &[("GH_PACED_DEPTH", "8")]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n", "{}", stderr(&o));
    let o = sb.run(&["pr", "list"], &[("GH_PACED_DEPTH", "8")]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    // A configuration error.
    let missing = sb.path("no-such-config.json");
    let missing = missing.to_str().unwrap();
    let o = sb.run(&get, &[("GH_PACED_CONFIG", missing)]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n", "{}", stderr(&o));
    let o = sb.run(&["pr", "list"], &[("GH_PACED_CONFIG", missing)]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    // gh ran and failed: its own output is all git sees.
    let o = sb.run(&get, &[("FAKE_GH_EXIT", "1")]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(stdout(&o), "");
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.log());
}

/// A credential call waits for the account lock only within GH_PACED_GIT_MAX_WAIT, not the
/// 30 s GH_PACED_LOCK_WAIT, then exits 70 with `quit=1`; other commands still wait the whole
/// GH_PACED_LOCK_WAIT.
#[test]
fn credential_helper_waits_for_the_account_lock_only_within_its_bound() {
    let sb = Sandbox::new("cred-lock", FAST);
    let held = hold_account_lock(&sb);
    // The computed wait in each message, the holder still holding, and
    // gh never running are the proof. An elapsed window around a
    // one-second wait measured process start-up on a hot machine, and
    // it failed calls that had waited exactly as long as they said.
    let o = sb.run(
        &["auth", "git-credential", "get"],
        &[("GH_PACED_GIT_MAX_WAIT", "1")],
    );
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(70), "{err}");
    assert_eq!(stdout(&o), "quit=1\n", "{err}");
    assert!(err.contains("still held"), "{err}");
    assert!(
        err.contains("GH_PACED_GIT_MAX_WAIT=1 s bound, which had ") && err.contains(" s left"),
        "{err}"
    );
    let o = sb.run(&["pr", "list"], &[("GH_PACED_LOCK_WAIT", "2")]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(70), "{err}");
    assert_eq!(stdout(&o), "");
    assert!(err.contains("still held"), "{err}");
    assert!(err.contains("after 2 s"), "{err}");
    assert!(!err.contains("GH_PACED_GIT_MAX_WAIT"), "{err}");
    drop(held);
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
}

/// Refusing a credential call because gh's configuration cannot be read is recorded under the
/// account lock, and that wait is held to GH_PACED_GIT_MAX_WAIT too: the bound counts from the
/// start of the call, not from after the aliases are read.
#[test]
fn credential_helper_refusing_an_alias_waits_for_the_lock_only_within_its_bound() {
    let sb = Sandbox::new("cred-alias-lock", FAST);
    write_gh_config(&sb, "aliases:\n  up: !!str api -X POST x --input -\n");
    let get = ["auth", "git-credential", "get"];
    let held = hold_account_lock(&sb);
    let o = sb.run(&get, &[("GH_PACED_GIT_MAX_WAIT", "1")]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(70), "{err}");
    assert_eq!(stdout(&o), "quit=1\n", "{err}");
    // The computed wait and the holder still holding, not this test's
    // clock around process start-up.
    assert!(err.contains("still held"), "{err}");
    assert!(
        err.contains("GH_PACED_GIT_MAX_WAIT=1 s bound, which had ") && err.contains(" s left"),
        "{err}"
    );
    drop(held);
    // The holder was a child and dropping it waited for that child, so
    // no copy of the descriptor stands anywhere. The probe says so
    // before a call whose whole lock wait is one second starts: gh-paced
    // polls the account lock itself, but only within the bound this
    // test chose, and bounded polling isn't the same as needing nothing.
    wait_for_lock_free(&sb.path("state/test.lock"), "the released account lock");
    let o = sb.run(&get, &[("GH_PACED_GIT_MAX_WAIT", "1")]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(78), "{err}");
    assert_eq!(stdout(&o), "quit=1\n", "{err}");
    assert!(err.contains("gh's configuration cannot be read"), "{err}");
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
}

/// A credential call whose gh cannot be executed (no execute permission, or an interpreter that
/// does not exist) exits 127 and tells git to quit, as gh never answered.
#[test]
fn credential_helper_quits_when_gh_cannot_be_executed() {
    let sb = Sandbox::new("cred-exec", FAST);
    let get = ["auth", "git-credential", "get"];
    let plain = sb.path("gh-not-executable");
    std::fs::write(&plain, FAKE_GH).unwrap();
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
    let orphan = sb.path("gh-no-interpreter");
    write_executable(&orphan, b"#!/nonexistent/sh\nexit 0\n");
    for gh in [&plain, &orphan] {
        let o = sb.run(&get, &[("GH_PACED_REAL_GH", gh.to_str().unwrap())]);
        let err = stderr(&o);
        assert_eq!(o.status.code(), Some(127), "{gh:?}: {err}");
        assert_eq!(stdout(&o), "quit=1\n", "{gh:?}: {err}");
        assert!(err.contains("cannot run"), "{gh:?}: {err}");
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
}

#[test]
fn local_commands_run_without_touching_state() {
    let sb = Sandbox::new("local", FAST);
    let o = sb.run(&["--version"], &[("FAKE_GH_STDOUT", "gh version 9.9.9")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "gh version 9.9.9\n");
    let entries: Vec<_> = std::fs::read_dir(sb.path("state")).unwrap().collect();
    assert!(entries.is_empty(), "LOCAL left state behind: {entries:?}");
}

#[test]
fn surface_errors_have_distinct_exit_codes() {
    let sb = Sandbox::new("errors", FAST);
    // No account.
    let o = Command::new(BIN)
        .env_clear()
        .env("GH_PACED_REAL_GH", sb.path("gh"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .args(["--", "pr", "list"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    // The "real gh" is gh-paced itself: refused instead of recursing.
    let o = sb.run(&["pr", "list"], &[("GH_PACED_REAL_GH", BIN)]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    // Nesting depth.
    let o = sb.run(&["pr", "list"], &[("GH_PACED_DEPTH", "8")]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    // A loosening env override is ignored with a warning, a malformed one is a config error.
    let o = sb.run(&["pr", "list"], &[("GH_PACED_WRITE_PER_HOUR", "lots")]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(sb.starts().is_empty());
}

#[test]
fn help_classify_and_status_subcommands() {
    let sb = Sandbox::new("help", FAST);
    for args in [
        &["--help"][..],
        &["status", "--help"],
        &["classify", "--help"],
    ] {
        let o = Command::new(BIN).env_clear().args(args).output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{args:?}");
        let text = stdout(&o);
        assert!(
            text.contains("EXAMPLES") || text.contains("Examples"),
            "{args:?}: {text}"
        );
    }
    let o = Command::new(BIN).env_clear().output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(64),
        "no arguments prints help and fails"
    );
    let o = Command::new(BIN)
        .env_clear()
        .env("HOME", sb.path("home"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args([
            "classify",
            "--json",
            "--",
            "api",
            "-X",
            "PATCH",
            "repos/o/r/issues/1",
            "-f",
            "state=closed",
        ])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["class"], "write");
    assert!(sb.starts().is_empty(), "classify never runs gh");
    // One read, then status reports it.
    let o = sb.run(&["pr", "view", "1"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = Command::new(BIN)
        .env_clear()
        .env("HOME", sb.path("home"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args(["status", "--account", "test", "--json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        v["classes"]["read"]["hour_used"], 2,
        "1 call + 1 rate_limit refresh: {v}"
    );
    assert_eq!(
        v["rate_limit"]["resources"]["core"]["remaining"], 4990,
        "{v}"
    );
}

/// `status` reads a state directory it cannot write to, creates no lock file there, and creates
/// no state directory for an account that has none.
#[test]
fn status_takes_no_lock_and_creates_nothing() {
    let sb = Sandbox::new("status-ro", FAST);
    let o = sb.run(&["pr", "view", "1"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let state = sb.path("state");
    let lock = state.join("test.lock");
    std::fs::remove_file(&lock).expect("the paced call created the lock file");
    let status = |dir: &std::path::Path| {
        Command::new(BIN)
            .env_clear()
            .env("HOME", sb.path("home"))
            .env("GH_PACED_STATE_DIR", dir)
            .env("GH_PACED_CONFIG", sb.path("config.json"))
            .args(["status", "--account", "test", "--json"])
            .output()
            .unwrap()
    };
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
    let o = status(&state);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["classes"]["read"]["hour_used"], 2, "{v}");
    assert!(!lock.exists(), "status created {}", lock.display());
    let missing = sb.path("no-such-state");
    let o = status(&missing);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(!missing.exists(), "status created {}", missing.display());
}

/// A credential in an endpoint's query string refuses before gh starts, and it never reaches the
/// audit log, the state file or gh-paced's own messages either. An opaque alias's arguments still
/// reach gh unchanged, because those words belong to another program.
#[test]
fn query_string_secrets_stay_out_of_the_records() {
    let sb = Sandbox::new("canary", FAST);
    let o = sb.run(
        &[
            "api",
            "repos/o/r/issues?access_token=github_pat_CANARY_READ",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    let o2 = sb.run(
        &[
            "api",
            "-X",
            "POST",
            "https://api.github.com/repos/o/r/issues?access_token=github_pat_CANARY_WRITE",
            "-f",
            "title=short",
        ],
        &[],
    );
    assert_eq!(o2.status.code(), Some(64), "{}", stderr(&o2));
    // An alias or extension: its positional arguments may be a body or a secret.
    let o3 = sb.run(
        &["my-alias", "CANARY_ALIAS secret body", "--flag=CANARY_FLAG"],
        &[],
    );
    assert_eq!(o3.status.code(), Some(0), "{}", stderr(&o3));
    let log = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(
        log.contains("CANARY_ALIAS") && log.contains("CANARY_FLAG"),
        "{log}"
    );
    assert!(
        !log.contains("CANARY_READ") && !log.contains("CANARY_WRITE"),
        "gh got a credential endpoint: {log}"
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("\"admit\""), "{audit}");
    assert!(audit.contains("\"refuse\""), "{audit}");
    let state = std::fs::read_to_string(sb.path("state/test.json")).unwrap();
    for (what, text) in [
        ("audit", audit.as_str()),
        ("state", state.as_str()),
        ("stderr", &stderr(&o)),
        ("stderr", &stderr(&o2)),
        ("stderr", &stderr(&o3)),
    ] {
        assert!(!text.contains("CANARY"), "{what} holds a secret: {text}");
        assert!(
            !text.contains("access_token"),
            "{what} holds the query: {text}"
        );
    }
}

fn wait_for_log(sb: &Sandbox, needle: &str) {
    let begun = Instant::now();
    while !std::fs::read_to_string(sb.path("gh.log"))
        .unwrap()
        .contains(needle)
    {
        assert!(
            begun.elapsed().as_secs_f64() < 300.0,
            "never saw {needle:?}: {:?}",
            sb.log()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Wait until `path` exists and holds `needle`, with a bound far past
/// anything the work needs. A record gh-paced wrote under a lock, or a
/// file a helper created, is an event; a sleep that guessed when the
/// event had happened is what a hot host keeps disproving.
fn wait_for_file_text(path: &std::path::Path, needle: &str) {
    let begun = Instant::now();
    loop {
        if std::fs::read_to_string(path).is_ok_and(|text| text.contains(needle)) {
            return;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(300),
            "never saw {needle:?} in {path:?}: {:?}",
            std::fs::read_to_string(path)
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Wait until the audit log shows a call waiting for a write that's
/// already in flight. The throttle record is written under the account
/// lock on the pass that met the holder, so seeing it proves the
/// observer arrived while the holder stood — the thing a holder's
/// fixed sleep used to be asked to guarantee.
fn wait_for_in_flight_wait(sb: &Sandbox) {
    wait_for_file_text(
        &sb.path("state/test.audit.jsonl"),
        "write(s) already in flight on this host",
    );
}

/// Replace one class's bucket in the saved state: this level, brought
/// up to date then, with no hourly history. The caller holds the
/// account lock, or no call is running.
fn set_bucket(sb: &Sandbox, class: &str, level: f64, updated: f64) {
    let mut st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    st["buckets"][class] = serde_json::json!({"level": level, "updated": updated, "window": []});
    std::fs::write(sb.path("state/test.json"), st.to_string()).unwrap();
}

/// Leave `class` with no token that time can refill.
///
/// A bucket brings itself up to date from its own `updated`, and a
/// clock reading before that time refills nothing (`Bucket::refresh`
/// in the library, which is how a system clock set backwards answers
/// too), so an empty bucket stamped a week ahead computes the same
/// wait on every pass, however late a process reaches admission.
/// That's the synchronization a refill can't be. The stalled-stderr
/// test below says why in so many words, while the credential test
/// raced a one-second refill one file section away from it and the
/// budget test claimed an immunity its ten-second interval hadn't
/// got, since moving the window entry back never moved `updated` or
/// the level. The refill arithmetic itself belongs to the unit and
/// replay suites under a fake clock; what only a real process shows
/// here is the knob, the refusal, the warning and the re-check that
/// runs gh once a token stands there, which [`free_bucket`] arranges.
fn freeze_bucket(sb: &Sandbox, class: &str) {
    set_bucket(sb, class, 0.0, epoch_now() + 604_800.0);
}

/// Give `class` its token back, under the account lock, while a call
/// sleeps for it. Taking the lock is what makes this safe rather
/// than lucky: the sleeping call dropped the lock before it slept,
/// and a call that wakes early waits for the lock within the hour
/// these tests allow, then reads the state this wrote. A test
/// descheduled before it gets here only costs the call another
/// identical sleep, up to the bound the test chose for it.
fn free_bucket(sb: &Sandbox, class: &str) {
    let held = hold_account_lock(sb);
    set_bucket(sb, class, 1.0, epoch_now());
    drop(held);
}

/// Wait until the audit log shows a call that decided to sleep for a
/// budget. The throttle record is written under the account lock on
/// that pass, before the warning is flushed and the sleep begins, so
/// seeing it proves the call met the empty bucket — the event a
/// fixed delay or a refill used to be asked to guarantee.
fn wait_for_budget_sleep(sb: &Sandbox) {
    wait_for_file_text(&sb.path("state/test.audit.jsonl"), r#""event":"throttle""#);
}

/// A release file for a fake gh or its background helper, created when
/// the test says so and again on drop, so a failed assertion in between
/// doesn't leave a helper polling a deleted sandbox for ten minutes.
struct ReleaseFile(PathBuf);

impl ReleaseFile {
    fn new(sb: &Sandbox, name: &str) -> Self {
        Self(sb.path(name))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn release(&self) {
        let _ = std::fs::write(&self.0, "");
    }
}

impl Drop for ReleaseFile {
    fn drop(&mut self) {
        self.release();
    }
}

/// Wait for the `flock` on `path` to read free, on a shared probe.
///
/// The snapshot sweep probes a lock exactly once (`lease_held`), and a
/// log line or a dropped descriptor in this process doesn't synchronize
/// a test with that probe. A background helper writes `bg-end` from
/// inside itself, before it exits, so a sweep asked right then can find
/// the descriptors still open and keep the directory for a reason
/// nobody can act on; a child any test in this binary forked while a
/// lock stood in this process likewise keeps a copy until it execs.
/// A shared probe settles both: it succeeds only once the exclusive
/// lock is really gone everywhere, and a child that forks while the
/// probe stands inherits a shared copy, which the sweep's own shared
/// probe doesn't count as held.
///
/// Account locks are a milder version of the same question rather than
/// no question at all, which an earlier version of this comment claimed.
/// Gh-paced polls those itself, but within a bound the test chose — a
/// one-second `GH_PACED_GIT_MAX_WAIT`, three seconds of bookkeeping
/// after a reader stopped — so a pre-exec child descheduled past that
/// bound on a host above 75% CPU turns a correct release into a failed
/// call. The holders below therefore live in a child of their own, and
/// a test that starts a fresh bounded call after releasing one probes
/// here first.
fn wait_for_lock_free(path: &std::path::Path, what: &str) {
    let probe = std::fs::File::open(path).unwrap();
    let begun = Instant::now();
    loop {
        // SAFETY: flock on a descriptor owned by `probe`, released when it is dropped.
        let rc = unsafe {
            libc::flock(
                std::os::fd::AsRawFd::as_raw_fd(&probe),
                libc::LOCK_SH | libc::LOCK_NB,
            )
        };
        if rc == 0 {
            return;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(300),
            "{what} never read free"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A child process holding one exclusive `flock`, and nothing in this
/// process holding a copy of it.
///
/// The child opens and locks the file in `pre_exec`, after the fork, so
/// no sibling test's fork can inherit the locked descriptor and keep
/// the lock standing past the moment this test let it go — the race a
/// descriptor in the test process always carries, however promptly the
/// test drops it. Releasing (or dropping) kills the child and waits for
/// it, so the kernel has closed the only copy before the test moves on.
/// The child runs no program of its own beyond the shell: `read -t` on
/// a pipe nobody writes to is a builtin wait, where a `sleep` child
/// would inherit the lock and outlive the kill by its own deschedule.
struct LockHolder {
    child: std::process::Child,
    _stdin: std::process::ChildStdin,
}

impl LockHolder {
    fn release(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LockHolder {
    fn drop(&mut self) {
        self.release();
    }
}

/// Hold the exclusive lock on `path` in a child of its own (see
/// [`LockHolder`]), returning once the child says the lock is taken.
fn hold_lock_file(sb: &Sandbox, path: &std::path::Path) -> LockHolder {
    use std::os::unix::ffi::OsStrExt;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ready = sb.path(&format!(
        "lock-ready-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let locked = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut cmd = Command::new("/bin/bash");
    cmd.args([
        "-c",
        r#": > "$1"; while :; do read -t 0.05 _ || true; done"#,
        "bash",
    ])
    .arg(&ready)
    .env_clear()
    .env("PATH", test_path())
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    // SAFETY: open and flock are async-signal-safe, the path was built
    // before the fork, and the descriptor stays open across the exec
    // (no O_CLOEXEC) as the child's copy of the lock.
    unsafe {
        cmd.pre_exec(move || {
            let fd = libc::open(locked.as_ptr(), libc::O_RDWR | libc::O_CREAT, 0o600);
            if fd < 0 || libc::flock(fd, libc::LOCK_EX) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    wait_for_file_text(&ready, "");
    assert!(
        child.try_wait().unwrap().is_none(),
        "the lock holder exited before the test used it"
    );
    LockHolder {
        child,
        _stdin: stdin,
    }
}

/// Wait until gh-paced has no child process at all, which is gh reaped.
///
/// The fake's `end` line comes before its exit, so neither that line
/// nor a fixed second after it says the reap happened. Signalling on
/// the line can kill gh itself and change the outcome under test, and
/// a host can deschedule the wrapper past any second a test picks.
/// A process gh started reparents away from gh rather than to
/// gh-paced, so an empty child list is exactly the reap; the signal
/// still goes more than once after it, because unpublishing the child
/// follows the reap by a few instructions nobody can observe.
fn wait_for_gh_reaped(child: &std::process::Child) {
    let begun = Instant::now();
    loop {
        let mut children = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(pid) = name
                    .to_str()
                    .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
                else {
                    continue;
                };
                let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                    continue;
                };
                // `pid (comm) state ppid ...`, and comm can carry spaces.
                let ppid = stat
                    .rsplit_once(") ")
                    .and_then(|(_, rest)| rest.split_whitespace().nth(1))
                    .and_then(|ppid| ppid.parse::<u32>().ok());
                if ppid == Some(child.id()) {
                    children.push(pid.to_string());
                }
            }
        }
        if children.is_empty() {
            return;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(300),
            "gh was never reaped; gh-paced still has {children:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Wait until gh-paced is in the loop that answers a late signal,
/// after [`wait_for_gh_reaped`] has seen the reap.
///
/// Repeating the signal isn't enough for a test that has to let
/// something else go afterwards. Unpublishing gh follows the reap by
/// a few instructions, and a hot host can deschedule gh-paced between
/// them for longer than any spell a test picks; every signal in that
/// spell goes to the reaped pid, and releasing the lock at the end of
/// it would let the reader finish ordinarily. The main thread's wait
/// channel settles it instead. Nothing sleeps between the reap and
/// that loop, and the loop sleeps between its polls, so a main thread
/// seen in a sleep after the reap has unpublished gh already. One
/// signal sent then is a late signal whenever the handler runs, and
/// these tests also leave delivery blocked, so gh-paced can't finish
/// the call before it looks at that signal however late it runs.
fn wait_for_late_signal_loop(child: &std::process::Child) {
    let begun = Instant::now();
    loop {
        let wchan =
            std::fs::read_to_string(format!("/proc/{}/wchan", child.id())).unwrap_or_default();
        if wchan.contains("nanosleep") {
            return;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(300),
            "gh-paced never reached its late-signal loop; its main thread waits in {wchan:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Wait until a reader stands in the pushback hook, waiting for the
/// account lock this test holds.
///
/// The hook is the only thing that opens the lock file while gh runs:
/// admission dropped its guard before the spawn, and the bookkeeping
/// hasn't started. So a descriptor in `/proc/<pid>/fd` pointing at
/// that file is a reader inside `lock_within`, which opens the file
/// first and then polls the lock for as long as its bound allows —
/// an hour in these tests, so the descriptor stands until the test
/// lets go. Nothing weaker proves the reader read anything. The
/// fake's log line, the reap and the main thread's sleep can all
/// happen while the reader was never scheduled, and in that case a
/// rescan covers everything and the test still passes, so its proof
/// quietly changed subject. The callers arrange for the stdout
/// reader to be the only one that can stand here: in one the rest of
/// stdout doesn't exist yet and stderr is still open and empty, and
/// in the other stderr's signal hasn't changed since its own hook
/// returned.
fn wait_for_pushback_hook(sb: &Sandbox, child: &std::process::Child) {
    let lock = sb.path("state/test.lock");
    let begun = Instant::now();
    loop {
        let held = std::fs::read_dir(format!("/proc/{}/fd", child.id())).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| std::fs::read_link(entry.path()).is_ok_and(|target| target == lock))
        });
        if held {
            return;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(300),
            "no reader reached the pushback hook; gh-paced holds no descriptor for {lock:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Wait for `child` to exit without reading its stdout, then answer
/// its status and stderr. Reading stdout would unblock the writer a
/// late-signal test leaves blocked on purpose, which would put the
/// call's end back on a clock.
fn exit_and_stderr(child: &mut std::process::Child) -> (std::process::ExitStatus, String) {
    let status = exit_within(child, 300.0).expect("gh-paced never exited");
    let mut err = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut err);
    }
    (status, err)
}

/// Send `sig` to `child` until it exits, with a bound far past
/// anything the work needs.
///
/// One signal isn't synchronization here. The handler forwards while
/// a child is published and records a late signal once none is, and
/// the fake's `end` line stands before both the exit and the reap that
/// unpublishes it — so a signal sent on that line, or a fixed second
/// after it on a host that descheduled the wrapper for longer, can go
/// to a zombie and be lost while production behaves correctly.
/// Sending again on each poll asks the question the test means: a
/// signal that arrives after gh has exited ends gh-paced.
fn signal_until_exit(
    child: &mut std::process::Child,
    sig: i32,
) -> Option<std::process::ExitStatus> {
    let begun = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if begun.elapsed() >= std::time::Duration::from_secs(300) {
            return None;
        }
        // SAFETY: signalling our own child, which has not been reaped.
        unsafe {
            libc::kill(child.id() as i32, sig);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Time of the first `event` line whose arguments start with `args`.
fn event_time(sb: &Sandbox, event: &str, args: &str) -> f64 {
    sb.log()
        .into_iter()
        .find(|(_, ev, a)| ev == event && a.starts_with(args))
        .map(|(t, _, _)| t)
        .unwrap_or_else(|| panic!("no {event} {args}: {:?}", sb.log()))
}

fn lease_files(sb: &Sandbox) -> Vec<String> {
    std::fs::read_dir(sb.path("state"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".lease-"))
        .collect()
}

/// Five writes may start at once by the bucket; only the in-flight limit separates them.
const BURSTY: &str =
    r#"{"write": {"per_minute": 60, "burst": 5, "per_hour": 30, "max_in_flight": 1}}"#;

/// A write's slot lasts as long as gh does, not as long as the wrapper: when the wrapper is killed
/// with SIGKILL its orphaned gh keeps the lease file locked, so the next write waits for gh.
#[test]
fn killed_wrapper_leaves_its_orphaned_gh_holding_the_write_slot() {
    let sb = Sandbox::new("orphan", BURSTY);
    // The orphan stands until released, and the next write's throttle
    // record proves it met the orphan's lease: gh-paced polls the lease
    // itself, but nothing in production can make a holder that already
    // expired still be there for the observer.
    let go = ReleaseFile::new(&sb, "go");
    let mut first = sb
        .cmd(&["issue", "comment", "1", "--body", "orphaned"])
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "start issue comment 1");
    first.kill().unwrap();
    first.wait().unwrap();
    assert_eq!(lease_files(&sb).len(), 1, "the lease outlives the wrapper");
    let next = sb
        .cmd(&["issue", "comment", "2", "--body", "next"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_in_flight_wait(&sb);
    go.release();
    let o = next.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let orphan_end = event_time(&sb, "end", "issue comment 1");
    let next_start = event_time(&sb, "start", "issue comment 2");
    assert!(
        next_start >= orphan_end,
        "second write started {} s before the orphan finished",
        orphan_end - next_start
    );
    assert!(
        stderr(&o).contains("1 write(s) already in flight on this host"),
        "{}",
        stderr(&o)
    );
    assert!(lease_files(&sb).is_empty(), "{:?}", lease_files(&sb));
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert_eq!(st["in_flight"].as_array().unwrap().len(), 0, "{st}");
}

/// A gh-paced started by gh itself (an alias or extension) skips the in-flight wait for its
/// parent's write, because it holds the parent's lease file descriptor. Naming the parent's
/// nonce in `GH_PACED_INFLIGHT_CHAIN` without that descriptor is not enough: such a process
/// waits like any other.
#[test]
fn nesting_needs_the_inherited_lease_not_just_the_chain() {
    let sb = Sandbox::new("nested", BURSTY);
    let go = ReleaseFile::new(&sb, "go");
    let outer = sb
        .cmd(&["issue", "comment", "1", "--body", "outer"])
        .env("FAKE_GH_NESTED", BIN)
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "nested-rc");
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    let holders = st["in_flight"].as_array().unwrap();
    assert_eq!(holders.len(), 1, "only the outer write is in flight: {st}");
    let nonce = holders[0]["nonce"].as_str().unwrap().to_string();
    // The outer gh is standing on its release file, so the forged
    // call's throttle record is the event that ends the hold.
    let forged = sb
        .cmd(&["issue", "comment", "2", "--body", "forged"])
        .env("GH_PACED_INFLIGHT_CHAIN", &nonce)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_in_flight_wait(&sb);
    go.release();
    let forged = forged.wait_with_output().unwrap();
    let outer = outer.wait_with_output().unwrap();
    assert_eq!(outer.status.code(), Some(0), "{}", stderr(&outer));
    assert_eq!(forged.status.code(), Some(0), "{}", stderr(&forged));
    let log = sb.log();
    let nested_rc = log
        .iter()
        .find(|(_, ev, _)| ev == "nested-rc")
        .map(|(_, _, a)| a.clone());
    assert_eq!(nested_rc.as_deref(), Some("0"), "{log:?}");
    let outer_start = event_time(&sb, "start", "issue comment 1");
    let outer_end = event_time(&sb, "end", "issue comment 1");
    let nested_start = event_time(&sb, "start", "issue comment 99");
    assert!(
        nested_start > outer_start && nested_start < outer_end,
        "the nested write ran inside the outer one: {log:?}"
    );
    assert!(
        !stderr(&outer).contains("already in flight"),
        "the nested write did not wait: {}",
        stderr(&outer)
    );
    let forged_start = event_time(&sb, "start", "issue comment 2");
    assert!(
        forged_start >= outer_end,
        "the forged chain skipped the wait: {log:?}"
    );
    assert!(
        stderr(&forged).contains("1 write(s) already in flight on this host"),
        "{}",
        stderr(&forged)
    );
}

/// Opening a write's lease file again is not the inherited lease: the new descriptor holds no
/// lock. A process that names the write's nonce in `GH_PACED_INFLIGHT_CHAIN` and passes such a
/// descriptor waits for the write like any other.
#[test]
fn reopening_the_lease_file_does_not_prove_descent() {
    let sb = Sandbox::new("reopen", BURSTY);
    let go = ReleaseFile::new(&sb, "go");
    let outer = sb
        .cmd(&["issue", "comment", "1", "--body", "outer"])
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "start issue comment 1");
    let leases = lease_files(&sb);
    assert_eq!(leases.len(), 1, "{leases:?}");
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    let nonce = st["in_flight"][0]["nonce"].as_str().unwrap().to_string();
    let reopened = std::fs::File::open(sb.path("state").join(&leases[0])).unwrap();
    let forged = sb
        .cmd(&["issue", "comment", "2", "--body", "forged"])
        .env("GH_PACED_INFLIGHT_CHAIN", &nonce)
        .stdin(Stdio::from(reopened))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_in_flight_wait(&sb);
    go.release();
    let forged = forged.wait_with_output().unwrap();
    let outer = outer.wait_with_output().unwrap();
    assert_eq!(outer.status.code(), Some(0));
    assert_eq!(forged.status.code(), Some(0), "{}", stderr(&forged));
    let outer_end = event_time(&sb, "end", "issue comment 1");
    let forged_start = event_time(&sb, "start", "issue comment 2");
    assert!(
        forged_start >= outer_end,
        "the reopened lease skipped the wait: {:?}",
        sb.log()
    );
    assert!(
        stderr(&forged).contains("1 write(s) already in flight on this host"),
        "{}",
        stderr(&forged)
    );
}

/// A write's slot lasts as long as anything gh started still holds the lease: when gh leaves a
/// background helper running, the wrapper keeps the holder and the lease file, says so, and the
/// next write waits for the helper. The lease is reaped once the helper exits.
#[test]
fn background_helper_keeps_the_write_slot() {
    let sb = Sandbox::new("bg-holder", BURSTY);
    // A release file rather than a three-second helper. The wrapper's
    // own look at the lease when gh exits is one-shot, so a helper that
    // expired while the wrapper waited to be scheduled would take the
    // warning and the retained holder with it, however patiently the
    // next write polls.
    let go = ReleaseFile::new(&sb, "bg-go");
    let first = sb.run(
        &["issue", "comment", "1", "--body", "first"],
        &[("FAKE_GH_BG_GO", go.path().to_str().unwrap())],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert!(
        stderr(&first).contains("a process it started still holds this write's slot"),
        "{}",
        stderr(&first)
    );
    assert_eq!(lease_files(&sb).len(), 1, "the lease outlives gh");
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert_eq!(st["in_flight"].as_array().unwrap().len(), 1, "{st}");
    let second = sb
        .cmd(&["issue", "comment", "2", "--body", "second"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_in_flight_wait(&sb);
    go.release();
    let second = second.wait_with_output().unwrap();
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let bg_end = event_time(&sb, "bg-end", "issue comment 1");
    let second_start = event_time(&sb, "start", "issue comment 2");
    assert!(
        second_start >= bg_end,
        "the second write started {} s before the helper exited",
        bg_end - second_start
    );
    assert!(
        stderr(&second).contains("1 write(s) already in flight on this host"),
        "{}",
        stderr(&second)
    );
    assert!(lease_files(&sb).is_empty(), "{:?}", lease_files(&sb));
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert_eq!(st["in_flight"].as_array().unwrap().len(), 0, "{st}");
}

/// A watch loop is stopped once it has polled for as long as its up-front charge covers, and the
/// wrapper exits 75.
#[test]
fn watch_past_its_deadline_is_stopped() {
    // 6 tokens: 2 for startup (resolving the pull request), then 2 polls of 2 requests, 1 s
    // apart: a 2 s budget.
    let cfg = r#"{"watch_cost": 6, "min_watch_interval_secs": 0,
                  "read": {"per_minute": 60, "burst": 10, "per_hour": 500}}"#;
    let sb = Sandbox::new("deadline", cfg);
    // The fake stands on a release file nothing creates, so it can't
    // finish before the deadline however long the wrapper waits to be
    // scheduled; a longer sleep only made that less likely. Nothing it
    // leaves behind holds a stream, as the real gh (one process) leaves
    // nothing behind. A descendant that did hold stderr would be
    // relayed by the drainer until it exits (see the late-output tests),
    // and the caller would see end of file only then.
    let go = ReleaseFile::new(&sb, "go");
    let o = sb
        .cmd(&["pr", "checks", "1", "--watch", "--interval", "1"])
        .env("GH_PACED_ALLOW_WATCH", "1")
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("GH-PACED DEADLINE [test]"), "{err}");
    assert!(err.contains("ran past its 2 s budget"), "{err}");
    // The per-poll request count is an estimate, and the banner says so.
    assert!(
        err.contains("is estimated to cover that many polls"),
        "{err}"
    );
    // The computed budget in the message, exit 75 and gh never
    // finishing are the proof; a wrapper that waited
    // gh out would have answered 0 with an end line.
    assert!(
        !sb.log()
            .iter()
            .any(|(_, ev, a)| ev == "end" && a.starts_with("pr checks")),
        "gh was stopped before it finished: {:?}",
        sb.log()
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("\"deadline\""), "{audit}");
}

/// A watch that ignores SIGTERM at its deadline is sent SIGKILL `KILL_GRACE_SECS` (5 s) later,
/// so a stuck gh cannot keep polling past what it paid for.
#[test]
fn watch_that_ignores_term_is_killed() {
    let cfg = r#"{"watch_cost": 6, "min_watch_interval_secs": 0,
                  "read": {"per_minute": 60, "burst": 10, "per_hour": 500}}"#;
    let sb = Sandbox::new("deadline-kill", cfg);
    let go = ReleaseFile::new(&sb, "go");
    let o = sb
        .cmd(&["pr", "checks", "1", "--watch", "--interval", "1"])
        .env("GH_PACED_ALLOW_WATCH", "1")
        .env("FAKE_GH_GO", go.path())
        .env("FAKE_GH_IGNORE_TERM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("ran past its 2 s budget"), "{err}");
    // TERM at the deadline is ignored and KILL follows it. Without the
    // escalation the wrapper would wait for a fake nothing releases and answer
    // 0 with an end line, which is the outcome asserted below.
    assert!(
        !sb.log()
            .iter()
            .any(|(_, ev, a)| ev == "end" && a.starts_with("pr checks")),
        "gh was killed before it finished: {:?}",
        sb.log()
    );
}

/// `gh api --include` prints the response headers on stdout. A Retry-After there sets the
/// cooldown, and stdout still passes through byte for byte. Without `--include` the same text is
/// a response body and is not read as headers.
#[test]
fn include_headers_on_stdout_set_the_cooldown() {
    let sb = Sandbox::new("include", FAST);
    let response = "HTTP/2.0 403 Forbidden\r\nRetry-After: 3600\r\nX-Ratelimit-Remaining: 0\r\n\r\n{\"message\":\"You have exceeded a secondary rate limit\"}";
    let env = [("FAKE_GH_STDOUT", response), ("FAKE_GH_EXIT", "1")];
    let state = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap()).unwrap()
    };
    let o = sb.run(&["api", "repos/o/r/issues"], &env);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(stdout(&o), format!("{response}\n"));
    assert!(
        state()["cooldown"].is_null(),
        "body text is not headers: {}",
        state()
    );
    let o = sb.run(&["api", "-i", "repos/o/r/issues"], &env);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(stdout(&o), format!("{response}\n"), "stdout passes through");
    assert!(
        stderr(&o).contains("GH-PACED PUSHBACK [test]"),
        "{}",
        stderr(&o)
    );
    // The record's own duration, not a distance from a reading this
    // test took first: that comparison had to allow a hundred
    // seconds of drift for a descheduled call.
    let cd = &state()["cooldown"];
    let secs = cd["until"].as_f64().unwrap() - cd["set_at"].as_f64().unwrap();
    assert!((secs - 3600.0).abs() < 1.0, "cooldown {secs} s");
}

/// A long `Retry-After` is never shortened: two days are recorded as two days (one day before),
/// and a wait longer than gh-paced counts down (365 days) starts a cooldown with no end time,
/// which refuses every later paced call with a clear message instead of ending early.
#[test]
fn a_long_retry_after_is_never_shortened() {
    let state = |sb: &Sandbox, name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(sb.path(name)).unwrap()).unwrap()
    };
    let sb = Sandbox::new("retry-after-long", FAST);
    let two_days = "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 172800\r\n\r\n{}";
    let o = sb.run(
        &["api", "-i", "repos/o/r"],
        &[("FAKE_GH_STDOUT", two_days), ("FAKE_GH_EXIT", "1")],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let cd = state(&sb, "state/test.json")["cooldown"].clone();
    let secs = cd["until"].as_f64().unwrap() - cd["set_at"].as_f64().unwrap();
    assert!((secs - 172_800.0).abs() < 1.0, "cooldown {secs} s");
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());

    let sb = Sandbox::new("retry-after-no-end", FAST);
    let never = "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 99999999999\r\n\r\n{}";
    let o = sb.run(
        &["api", "-i", "repos/o/r"],
        &[("FAKE_GH_STDOUT", never), ("FAKE_GH_EXIT", "1")],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("refused from now on: the cooldown has no end time"),
        "{}",
        stderr(&o)
    );
    let until = state(&sb, "state/test.json")["cooldown"]["until"].as_f64();
    assert_eq!(until, Some(f64::MAX), "the cooldown never ends by itself");
    let until = state(&sb, "state/test.cooldown")["until"].as_f64();
    assert_eq!(until, Some(f64::MAX));
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("the cooldown has no end time"),
        "{}",
        stderr(&o)
    );
    assert_eq!(sb.starts().len(), 1, "gh ran: {:?}", sb.starts());
    let status = |json: bool| {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("HOME", sb.path("home"))
            .env("GH_PACED_STATE_DIR", sb.path("state"))
            .env("GH_PACED_CONFIG", sb.path("config.json"))
            .args(["status", "--account", "test"]);
        if json {
            c.arg("--json");
        }
        c.output().unwrap()
    };
    let o = status(true);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["cooldown"]["remaining_secs"].is_null(), "{v}");
    assert_eq!(v["cooldown"]["until"], "no end time", "{v}");
    let o = status(false);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("COOLDOWN: no end time"),
        "{}",
        stdout(&o)
    );
}

/// Run one `gh api --include` call whose fake output (written through the fake gh's variable
/// `var`) holds an over-long header line in a 429 or 403 response, and check that it starts a
/// cooldown with no end time, never a shorter one: the banner names the two things a person
/// removes to end it, both files record no end, and the next paced call is refused without
/// running gh. A 403 response is a rate limit only with its wording, which gh prints on stderr
/// (#592 gh-paced-permission-403), so a 403 response comes with it here.
fn assert_overlong_header_starts_a_no_end_cooldown(name: &str, var: &str, out: &str) {
    let err = if out.starts_with("HTTP/2.0 403") {
        "gh: You have exceeded a secondary rate limit. (HTTP 403)"
    } else {
        ""
    };
    let state = |sb: &Sandbox, name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(sb.path(name)).unwrap()).unwrap()
    };
    for (mode, args) in [
        ("single", &["api", "-i", "repos/o/r"][..]),
        ("paginate", &["api", "-i", "--paginate", "repos/o/r"][..]),
    ] {
        let sb = Sandbox::new(&format!("{name}-{mode}"), FAST);
        let o = sb.run(
            args,
            &[(var, out), ("FAKE_GH_STDERR", err), ("FAKE_GH_EXIT", "1")],
        );
        let err = stderr(&o);
        assert_eq!(o.status.code(), Some(1), "{mode}: {err}");
        assert!(
            err.contains("refused from now on: the cooldown has no end time"),
            "{mode}: {err}"
        );
        assert!(err.contains("longer than the 8192 bytes"), "{mode}: {err}");
        for file in ["state/test.cooldown", "state/test.json"] {
            let path = sb.path(file).display().to_string();
            assert!(err.contains(&path), "{mode}: {path} not named: {err}");
        }
        let until = state(&sb, "state/test.json")["cooldown"]["until"].as_f64();
        assert_eq!(
            until,
            Some(f64::MAX),
            "{mode}: the cooldown never ends by itself"
        );
        let until = state(&sb, "state/test.cooldown")["until"].as_f64();
        assert_eq!(until, Some(f64::MAX), "{mode}");
        let o = sb.run(&["api", "repos/o/r"], &[]);
        assert_eq!(o.status.code(), Some(75), "{mode}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("the cooldown has no end time"),
            "{mode}: {}",
            stderr(&o)
        );
        assert_eq!(sb.starts().len(), 1, "{mode}: gh ran: {:?}", sb.starts());
    }
}

/// A `Retry-After` of two days written behind 9,000 leading zeros is longer than the 8,192-byte
/// header line gh-paced reads. With and without `--paginate` it starts a cooldown with no end
/// time, never the 900 s floor and never no cooldown at all.
#[test]
fn a_retry_after_with_leading_zeros_never_shortens_a_wait() {
    let out = format!(
        "HTTP/2.0 429 Too Many Requests\r\nRetry-After: {}172800\r\n\r\n{{}}",
        "0".repeat(9000)
    );
    assert_overlong_header_starts_a_no_end_cooldown("retry-after-zeros", "FAKE_GH_STDOUT", &out);
}

/// An over-long header line before a valid two-day `Retry-After` in a 403 response: the wait
/// cannot be trusted to have been read, so the cooldown has no end time.
#[test]
fn an_overlong_header_before_retry_after_never_shortens_a_wait() {
    let out = format!(
        "HTTP/2.0 403 Forbidden\r\nX-Long: {}\r\nRetry-After: 172800\r\n\r\n{{}}",
        "x".repeat(9000)
    );
    assert_overlong_header_starts_a_no_end_cooldown("overlong-header", "FAKE_GH_STDOUT", &out);
}

/// Output that ends inside an over-long `Retry-After` line, before its line end arrives (gh
/// stopped mid-write): the wait is not known, so with and without `--paginate` the cooldown has
/// no end time. (Before, the paginated call dropped the block and recorded no cooldown at all.)
#[test]
fn output_cut_inside_an_overlong_header_never_shortens_a_wait() {
    let out = format!(
        "HTTP/2.0 429 Too Many Requests\r\nRetry-After: {}172800",
        "0".repeat(9000)
    );
    // FAKE_GH_STDOUT_HEAD is written with no line end after it.
    assert_overlong_header_starts_a_no_end_cooldown("cut-overlong", "FAKE_GH_STDOUT_HEAD", &out);
}

/// `gh api --include --paginate --jq` prints each page's header block, then the page's body
/// through jq. A body holding a status-shaped line, then an over-long line that ends in CR LF but
/// has no colon (a header line needs one), is body text: no cooldown starts and the next call
/// runs. (Round 9 read the long line as a header and started a cooldown with no end time.)
#[test]
fn a_colon_free_long_body_line_starts_no_cooldown() {
    let sb = Sandbox::new("jq-long-body", FAST);
    let response = format!(
        "HTTP/2.0 200 OK\nX-Ratelimit-Remaining: 4000\r\n\r\nHTTP/2.0 429 Too Many Requests\n{}\r\n\r\n",
        "x".repeat(9000)
    );
    let o = sb.run(
        &["api", "-i", "--paginate", "--jq", ".[]", "repos/o/r"],
        &[("FAKE_GH_STDOUT", &response)],
    );
    let err = stderr(&o);
    assert!(
        !sb.path("state/test.cooldown").exists(),
        "a cooldown record was written: {err}"
    );
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(
        stdout(&o) == format!("{response}\n"),
        "stdout passes through"
    );
    assert!(!err.contains("PUSHBACK"), "{err}");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert!(state["cooldown"].is_null(), "{state}");
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 2, "{:?}", sb.starts());
}

/// The rate-limit refresh keeps the first 1 MiB of gh's stderr. A two-day `Retry-After` cut off
/// at that limit after its first digit must not be read as 1 s, which gave the 900 s floor: the
/// cut is reported, and the cooldown has no end time.
#[test]
fn a_retry_after_cut_by_the_capture_limit_never_shortens_a_wait() {
    let state = |sb: &Sandbox, name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(sb.path(name)).unwrap()).unwrap()
    };
    let sb = Sandbox::new("refresh-cut", FAST);
    let tail = "\nHTTP 429\nRetry-After: 1";
    let mut text = "y".repeat((1 << 20) - tail.len());
    text.push_str(tail);
    assert_eq!(text.len(), 1 << 20, "the cut falls after the first digit");
    text.push_str("72800\n");
    let file = sb.path("rate-stderr");
    std::fs::write(&file, &text).unwrap();
    let before = epoch_now();
    // A paced read is due a refresh first (there is no snapshot yet). GH_PACED_MAX_WAIT keeps a
    // finite cooldown from holding the call.
    let o = sb.run(
        &["pr", "view", "1"],
        &[
            ("FAKE_GH_RATE_STDERR_FILE", file.to_str().unwrap()),
            ("GH_PACED_MAX_WAIT", "5"),
        ],
    );
    let err = stderr(&o);
    let until = state(&sb, "state/test.json")["cooldown"]["until"]
        .as_f64()
        .unwrap_or_else(|| panic!("no cooldown: {err}"));
    assert_eq!(
        until,
        f64::MAX,
        "cooldown of {} s, not one with no end time: {err}",
        until - before
    );
    let until = state(&sb, "state/test.cooldown")["until"].as_f64();
    assert_eq!(until, Some(f64::MAX));
    assert!(
        err.contains(
            "rate-limit refresh: gh's stderr ran past the 1048576 bytes gh-paced reads and was \
             cut off there"
        ),
        "{err}"
    );
    assert!(err.contains("stopped reading stderr"), "{err}");
    assert!(err.contains("the cooldown has no end time"), "{err}");
    assert_eq!(o.status.code(), Some(75), "{err}");
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    // The audit record of the refresh names the pushback and the cut.
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let refresh = audit
        .lines()
        .find(|l| l.contains("\"refresh\""))
        .unwrap_or_else(|| panic!("no refresh record: {audit}"));
    assert!(refresh.contains("Retry-After cut off"), "{refresh}");
    assert!(
        refresh.contains("stderr ran past the 1048576 bytes"),
        "{refresh}"
    );
}

/// After a CR LF header line, an over-long line in a 429 or 403 block never drops the block.
/// Round 10 dropped it when the long line's colon came after the 8,192 bytes kept, and lost the
/// two-day `Retry-After` already read: with `--paginate` no cooldown started. With the colon late
/// or missing, with and without `--paginate`, the cooldown has no end time.
#[test]
fn a_long_line_after_a_retry_after_never_drops_the_wait() {
    let filler = "X".repeat(9000);
    let late = format!(
        "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 172800\r\n{filler}: value\r\n\r\n{{}}"
    );
    assert_overlong_header_starts_a_no_end_cooldown("late-colon", "FAKE_GH_STDOUT", &late);
    let missing = format!("HTTP/2.0 403 Forbidden\r\nRetry-After: 172800\r\n{filler}\r\n\r\n{{}}");
    assert_overlong_header_starts_a_no_end_cooldown("no-colon", "FAKE_GH_STDOUT", &missing);
}

/// Run `gh api --include`, with and without `--paginate`, whose fake gh writes a 429 response
/// in three writes a second apart, `...Retry-After: 17`, then `28`, then `00` and the rest, while
/// delivery to the consumer fails: through a pipe whose reader is already gone (`| head -c0`), or
/// to a terminal whose master side closes after the first write has reached it. gh-paced stops
/// reading after the chunk it holds, with the `Retry-After: 172800` line unfinished. The wait is
/// not known, so the cooldown must have no end time, never 900 s or the value read up to the cut,
/// and the next paced call is refused without running gh.
fn assert_cut_delivery_starts_a_no_end_cooldown(name: &str, terminal: bool) {
    let steps = [
        "HTTP/2.0 429 Too Many Requests\nA-Pad: x\r\nRetry-After: 17",
        "28",
        "00\r\n\r\n{}\n",
    ]
    .join("\u{1f}");
    for (mode, args) in [
        ("single", &["api", "-i", "repos/o/r"][..]),
        ("paginate", &["api", "-i", "--paginate", "repos/o/r"][..]),
    ] {
        let sb = Sandbox::new(&format!("{name}-{mode}"), FAST);
        let mut cmd = sb.cmd(args);
        cmd.env("FAKE_GH_STDOUT_STEPS", &steps)
            .env("FAKE_GH_EXIT", "1")
            .stderr(Stdio::piped());
        let master = if terminal {
            // SAFETY: standard pty allocation; both sides are owned by Files and closed on drop.
            let (master, slave) = unsafe {
                let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
                assert!(fd >= 0, "posix_openpt failed");
                assert_eq!(libc::grantpt(fd), 0);
                assert_eq!(libc::unlockpt(fd), 0);
                let mut name = [0 as libc::c_char; 128];
                assert_eq!(libc::ptsname_r(fd, name.as_mut_ptr(), name.len()), 0);
                let slave = libc::open(
                    name.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
                );
                assert!(slave >= 0, "opening the pty slave failed");
                (
                    <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd),
                    <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(slave),
                )
            };
            cmd.stdout(Stdio::from(slave));
            Some(master)
        } else {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: pipe2 fills two new descriptors, each then owned by a File.
            let (reader, writer) = unsafe {
                assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
                (
                    <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fds[0]),
                    <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fds[1]),
                )
            };
            drop(reader);
            cmd.stdout(Stdio::from(writer));
            None
        };
        let child = cmd.spawn().unwrap();
        drop(cmd);
        if let Some(mut master) = master {
            // The first write reaches the terminal; then the terminal goes away.
            let mut seen = Vec::new();
            let begun = Instant::now();
            while !String::from_utf8_lossy(&seen).contains("Retry-After: 17") {
                assert!(
                    begun.elapsed().as_secs_f64() < 300.0,
                    "{mode}: the first write never reached the terminal: {seen:?}"
                );
                let mut pfd = libc::pollfd {
                    fd: std::os::fd::AsRawFd::as_raw_fd(&master),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll on one descriptor owned by `master`.
                if unsafe { libc::poll(&mut pfd, 1, 100) } > 0 {
                    let mut buf = [0u8; 4096];
                    let n = std::io::Read::read(&mut master, &mut buf).unwrap();
                    seen.extend_from_slice(&buf[..n]);
                }
            }
            drop(master);
        }
        let o = child.wait_with_output().unwrap();
        let err = stderr(&o);
        assert!(
            err.contains("refused from now on: the cooldown has no end time"),
            "{mode}: {err}"
        );
        assert!(
            err.contains("before its Retry-After was read whole"),
            "{mode}: {err}"
        );
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
                .unwrap();
        assert_eq!(
            state["cooldown"]["until"].as_f64(),
            Some(f64::MAX),
            "{mode}: {state}"
        );
        let o = sb.run(&["api", "repos/o/r"], &[]);
        assert_eq!(o.status.code(), Some(75), "{mode}: {}", stderr(&o));
        assert_eq!(sb.starts().len(), 1, "{mode}: gh ran: {:?}", sb.starts());
    }
}

/// Delivery to a consumer that has gone away (a pipe with no reader) fails on the first write,
/// with gh's `Retry-After: 172800` line cut at `Retry-After: 17`: the cooldown has no end time.
/// (At `65829cb0` the cut value or the bare 429 gave the 900 s floor.)
#[test]
fn a_consumer_gone_mid_retry_after_never_shortens_the_wait() {
    assert_cut_delivery_starts_a_no_end_cooldown("cut-pipe", false);
}

/// Delivery to a terminal that goes away after gh's first write reached it fails on the second,
/// with gh's `Retry-After: 172800` line cut at `Retry-After: 1728`: the cooldown has no end time.
/// (At `65829cb0` the cut value or the bare 429 gave a cooldown of 1,728 s or 900 s.)
#[test]
fn a_terminal_gone_mid_retry_after_never_shortens_the_wait() {
    assert_cut_delivery_starts_a_no_end_cooldown("cut-tty", true);
}

/// The user guide's command in "Ending a cooldown by hand", run as printed with only the example
/// state path replaced, ends a cooldown with no end time: `status` then shows no cooldown and the
/// next paced call runs, while the rest of the state file and the audit log are left as they
/// were. A command that cleared only one of the two copies would leave every call refused. It is
/// run under `umask 0777` with a read-only `test.json.clearing` (the temporary file of an earlier
/// version of the command) in the way: the state file still ends up mode 0600, and the command
/// leaves no file of its own behind.
#[test]
fn the_guides_command_ends_a_cooldown_with_no_end_time() {
    let section = gh_paced::USER_GUIDE
        .split_once("\n### Ending a cooldown by hand\n")
        .expect("the guide has the section")
        .1;
    let block = section
        .split_once("\n```sh\n")
        .expect("the section has a shell block")
        .1
        .split_once("\n```\n")
        .expect("the block ends")
        .0;
    let (first, rest) = block.split_once('\n').expect("more than one line");
    assert!(first.starts_with("state="), "{first}");

    let sb = Sandbox::new("clear-cooldown", FAST);
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(sb.path(name)).unwrap()).unwrap()
    };
    let out = "HTTP/2.0 403 Forbidden\r\nRetry-After: 40000000\r\n\r\n{}";
    let o = sb.run(
        &["api", "-i", "repos/o/r"],
        &[("FAKE_GH_STDOUT", out), ("FAKE_GH_EXIT", "1")],
    );
    assert!(
        stderr(&o).contains("the cooldown has no end time"),
        "{}",
        stderr(&o)
    );
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(
        read("state/test.cooldown")["until"].as_f64(),
        Some(f64::MAX)
    );
    let before = read("state/test.json");
    assert_eq!(before["cooldown"]["until"].as_f64(), Some(f64::MAX));
    let audit = std::fs::read(sb.path("state/test.audit.jsonl")).unwrap();
    let stale = sb.path("state/test.json.clearing");
    std::fs::write(&stale, "stale").unwrap();
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o400)).unwrap();
    let names = || {
        let mut v: Vec<String> = std::fs::read_dir(sb.path("state"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let mut expected = names();
    expected.retain(|n| n != "test.cooldown");

    let script = format!(
        "umask 0777\nstate='{}'\n{rest}\n",
        sb.path("state/test.json").display()
    );
    let o = Command::new("/bin/sh")
        .env_clear()
        .env("PATH", test_path())
        .args(["-c", &script])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));

    assert!(!sb.path("state/test.cooldown").exists());
    assert_eq!(names(), expected);
    assert_eq!(std::fs::read_to_string(&stale).unwrap(), "stale");
    let after = read("state/test.json");
    assert!(after["cooldown"].is_null(), "{after}");
    let without_cooldown = |mut v: serde_json::Value| {
        v.as_object_mut().unwrap().remove("cooldown");
        v
    };
    assert_eq!(without_cooldown(after), without_cooldown(before));
    let mode = std::fs::metadata(sb.path("state/test.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        std::fs::read(sb.path("state/test.audit.jsonl")).unwrap(),
        audit
    );

    let o = Command::new(BIN)
        .env_clear()
        .env("HOME", sb.path("home"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args(["status", "--account", "test"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).contains("  cooldown: none\n"), "{}", stdout(&o));
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 2, "{:?}", sb.log());
}

/// `gh api --include --paginate --jq` output that ends inside a later page's body: a
/// status-shaped line, then a long `X-Long: ...` line whose end never arrives, with no CR LF header
/// line before it. That may be body text cut short, so no cooldown starts and the next call runs.
/// (Round 10 committed such a block at the end of the output and started a cooldown with no end
/// time.)
#[test]
fn a_page_body_cut_inside_a_long_line_starts_no_cooldown() {
    let sb = Sandbox::new("jq-cut-body", FAST);
    let response = format!(
        "HTTP/2.0 200 OK\nX-Ratelimit-Remaining: 4000\r\n\r\nHTTP/2.0 429 Too Many Requests\nX-Long: {}",
        "x".repeat(9000)
    );
    // FAKE_GH_STDOUT_HEAD is written with no line end after it.
    let o = sb.run(
        &["api", "-i", "--paginate", "--jq", ".body", "repos/o/r"],
        &[("FAKE_GH_STDOUT_HEAD", &response)],
    );
    let err = stderr(&o);
    assert!(
        !sb.path("state/test.cooldown").exists(),
        "a cooldown record was written: {err}"
    );
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(stdout(&o) == response, "stdout passes through");
    assert!(!err.contains("PUSHBACK"), "{err}");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert!(state["cooldown"].is_null(), "{state}");
    let o = sb.run(&["api", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 2, "{:?}", sb.starts());
}

/// The rate-limit refresh's stderr cut off by the 1 MiB capture limit just after the words
/// `retry-after:` in the middle of a line of prose. They are not a header, so no cooldown starts
/// and the requested call runs; the cut is still reported. (Round 10 matched the words anywhere
/// and started a cooldown with no end time.)
#[test]
fn a_capture_cut_after_prose_starts_no_cooldown() {
    let sb = Sandbox::new("refresh-cut-prose", FAST);
    let tail = "\nDocumentation example retry-after: ";
    let mut text = "y".repeat((1 << 20) - tail.len());
    text.push_str(tail);
    assert_eq!(text.len(), 1 << 20, "the cut falls just after the words");
    text.push_str("not a response header\n");
    let file = sb.path("rate-stderr");
    std::fs::write(&file, &text).unwrap();
    // A paced read is due a refresh first (there is no snapshot yet).
    let o = sb.run(
        &["pr", "view", "1"],
        &[("FAKE_GH_RATE_STDERR_FILE", file.to_str().unwrap())],
    );
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert_eq!(sb.starts().len(), 1, "gh did not run: {err}");
    assert!(
        !sb.path("state/test.cooldown").exists(),
        "a cooldown record was written: {err}"
    );
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert!(state["cooldown"].is_null(), "{state}");
    assert!(
        err.contains(
            "rate-limit refresh: gh's stderr ran past the 1048576 bytes gh-paced reads and was \
             cut off there"
        ),
        "{err}"
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let refresh = audit
        .lines()
        .find(|l| l.contains("\"refresh\""))
        .unwrap_or_else(|| panic!("no refresh record: {audit}"));
    assert!(!refresh.contains("Retry-After cut off"), "{refresh}");
    assert!(
        refresh.contains("stderr ran past the 1048576 bytes"),
        "{refresh}"
    );
}

/// A consumer that reads gh's output late loses none of it. The fake gh writes its output and exits
/// at once while the consumer has not read a byte; it starts reading 4 s later, long after gh has
/// gone. 120 KiB is more than one 64 KiB pipe holds, so part of it is still inside gh-paced when gh
/// exits; 2 MiB is absorbed by the forwarding queue; 10 MiB is past the queue bound, so gh itself
/// is held back until the consumer reads. Each case ends with a header block, which must still be
/// seen behind the unread output and must set the cooldown. A header block after other output is
/// a later page's, so these calls use `--paginate`; without it only a block on gh's first stdout
/// line is read (see `include_body_with_crlf_headers_starts_no_cooldown`).
#[test]
fn slow_consumer_receives_every_byte() {
    let header = "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 1200\r\n\r\n";
    let cases: Vec<(Sandbox, usize, std::process::Child)> = [120 << 10, 2 << 20, 10 << 20]
        .into_iter()
        .map(|n: usize| {
            let sb = Sandbox::new(&format!("slow-{n}"), FAST);
            let child = sb
                .cmd(&["api", "--include", "--paginate", "repos/o/r"])
                .env("FAKE_GH_STDOUT_BYTES", n.to_string())
                .env("FAKE_GH_STDOUT", header)
                .env("FAKE_GH_EXIT", "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            (sb, n, child)
        })
        .collect();
    std::thread::sleep(std::time::Duration::from_secs(4));
    for (sb, n, child) in cases {
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(1), "{n} bytes: {}", stderr(&o));
        let expected = format!("{}\n{header}\n", "x".repeat(n));
        assert_eq!(o.stdout.len(), expected.len(), "{n} bytes: {}", stderr(&o));
        assert!(
            o.stdout == expected.as_bytes(),
            "{n} bytes: content differs"
        );
        assert!(
            stderr(&o).contains("GH-PACED PUSHBACK [test]"),
            "{n} bytes: {}",
            stderr(&o)
        );
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
                .unwrap();
        assert!(
            state["cooldown"]["until"].as_f64().is_some(),
            "{n} bytes: no cooldown: {state}"
        );
    }
}

/// Seconds since the epoch.
fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Wait for the cooldown record while `child`'s consumer reads nothing, then drain it. Returns
/// the record's own duration (if it appeared within a generous poll), whether gh-paced was still running when it
/// appeared, and the drained output.
fn cooldown_before_delivery(
    sb: &Sandbox,
    mut child: std::process::Child,
) -> (Option<f64>, bool, Output) {
    let begun = Instant::now();
    let mut secs = None;
    while begun.elapsed().as_secs_f64() < 300.0 {
        if let Ok(text) = std::fs::read_to_string(sb.path("state/test.cooldown")) {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            secs = Some(v["until"].as_f64().unwrap() - v["set_at"].as_f64().unwrap());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let running = child.try_wait().unwrap().is_none();
    (secs, running, child.wait_with_output().unwrap())
}

/// GitHub pushback is recorded as soon as gh-paced reads it, while gh's output is still waiting
/// for a consumer that has read nothing (1 MiB, far more than a pipe holds, so gh-paced cannot
/// finish delivering it). Other gh-paced processes therefore pause at once, not only after the
/// consumer catches up. Covers a stderr message and a single response's `--include` headers.
#[test]
fn pushback_is_recorded_before_output_is_delivered() {
    let n: usize = 1 << 20;
    let sb = Sandbox::new("early-stderr", FAST);
    let child = sb
        .cmd(&["pr", "view", "5"])
        .env(
            "FAKE_GH_STDERR",
            "HTTP 403: You have exceeded a secondary rate limit",
        )
        .env("FAKE_GH_STDERR_BYTES", n.to_string())
        .env("FAKE_GH_EXIT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (secs, running, o) = cooldown_before_delivery(&sb, child);
    let secs = secs.expect("no cooldown record while stderr was undelivered");
    assert!(running, "gh-paced had already finished delivering");
    assert!((secs - 900.0).abs() < 1.0, "cooldown {secs} s");
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(&format!("\n{}\n", "y".repeat(n))),
        "every byte delivered"
    );
    assert!(
        stderr(&o).contains("GH-PACED PUSHBACK [test]"),
        "the banner still prints"
    );

    let sb = Sandbox::new("early-include", FAST);
    let header = "HTTP/2.0 429 Too Many Requests\nRetry-After: 1200\r\n\r\n";
    let child = sb
        .cmd(&["api", "--include", "repos/o/r"])
        .env("FAKE_GH_STDOUT_HEAD", header)
        .env("FAKE_GH_STDOUT_BYTES", n.to_string())
        .env("FAKE_GH_EXIT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (secs, running, o) = cooldown_before_delivery(&sb, child);
    let secs = secs.expect("no cooldown record while stdout was undelivered");
    assert!(running, "gh-paced had already finished delivering");
    assert!((secs - 1200.0).abs() < 1.0, "cooldown {secs} s");
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        o.stdout == format!("{header}{}\n", "x".repeat(n)).as_bytes(),
        "stdout differs"
    );
    assert!(
        stderr(&o).contains("GH-PACED PUSHBACK [test]"),
        "{}",
        stderr(&o)
    );
}

/// Without `--paginate`, gh prints one response, so only the header block on its first stdout
/// line is read. A body that holds a CR LF status line and headers after a healthy block (a
/// string with embedded CR LF, printed by --jq or --template) starts no cooldown.
#[test]
fn include_body_with_crlf_headers_starts_no_cooldown() {
    let sb = Sandbox::new("include-crlf-body", FAST);
    let response = "HTTP/2.0 200 OK\nX-Ratelimit-Remaining: 4000\r\n\r\nHTTP/2.0 403 Forbidden\nRetry-After: 99999\r\nX-Ratelimit-Remaining: 0\r\n\r\n";
    let o = sb.run(&["api", "-i", "repos/o/r"], &[("FAKE_GH_STDOUT", response)]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), format!("{response}\n"), "stdout passes through");
    assert!(!stderr(&o).contains("PUSHBACK"), "{}", stderr(&o));
    assert!(
        !sb.path("state/test.cooldown").exists(),
        "a cooldown record was written"
    );
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert!(state["cooldown"].is_null(), "{state}");
}

/// A signal that arrives after gh has exited, while gh's output is stuck behind a consumer that
/// has stopped reading, ends gh-paced by that signal within a few seconds. gh-paced's own
/// warning is given up to 2 s to reach stderr and is then dropped; it does not wait for the
/// consumer to read again.
#[test]
fn late_signal_ends_gh_paced_while_the_consumer_is_stalled() {
    let sb = Sandbox::new("late-stall", FAST);
    let mut child = sb
        .cmd(&["pr", "view", "5"])
        .env("FAKE_GH_STDERR_BYTES", (1usize << 20).to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "end pr view 5");
    wait_for_gh_reaped(&child);
    let ended = signal_until_exit(&mut child, libc::SIGTERM);
    // Drain stderr so a stuck gh-paced cannot outlive the test.
    let o = child.wait_with_output().unwrap();
    // Dying by the signal at all is the proof, since a gh-paced still
    // waiting for its consumer would never answer this poll.
    let status = ended.expect("gh-paced was still waiting for its consumer after TERM");
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{}", stderr(&o));
}

/// The audit's pushback record gives the two days as the cooldown
/// gh-paced's own scanner called for, and both records of the
/// cooldown, `test.json` and `test.cooldown`, run two days from when
/// they were set.
///
/// The audit carries the part the banner used to. A reader's hook can
/// still write a cooldown just before the process ends, so the state
/// files alone don't show that gh-paced itself saw the wait, and the
/// old form read the pause out of the banner for exactly that reason.
/// A late signal bounds that banner's stderr write to two seconds
/// from when the runner returns, though, and the bookkeeping stands
/// in between: a main thread descheduled past them drops the words
/// whole while the signal, the rescan and the cooldown are all
/// correct, which three seconds of simulated deschedule duly failed.
/// Needing the words inside the bound was a test choice, since the
/// bound itself is the behaviour. The pushback record now names the
/// scanner's own cooldown, and only the process that took the
/// scanner writes one, so a copy without the wait records a shorter
/// cooldown however the reader's hook did in the state files. The
/// replay suite pins the warning and banner wording where nothing is
/// flushed, and the consuming stopped-reader half still sees the
/// banner in place, unbounded. Durations come from each record's own
/// `set_at` rather than a reading this test took beforehand, which
/// also drops the hundred seconds of drift the old comparison had to
/// allow a descheduled bookkeeping.
fn assert_two_day_cooldown(sb: &Sandbox, err: &str) {
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl"))
        .unwrap_or_else(|e| panic!("audit: {e}\n{err}"));
    let details: Vec<String> = audit
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|r| r["event"] == "pushback")
        .map(|r| r["detail"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        details.len(),
        1,
        "one pushback record, from the process that took the scanner: {details:?}\n{err}"
    );
    assert!(
        details[0].contains("; cooldown 172800 s"),
        "gh-paced's own scanner didn't see the two days: {details:?}\n{err}"
    );
    for (file, key) in [
        ("state/test.json", Some("cooldown")),
        ("state/test.cooldown", None),
    ] {
        let text =
            std::fs::read_to_string(sb.path(file)).unwrap_or_else(|e| panic!("{file}: {e}\n{err}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let cd = key.map_or(&v, |k| &v[k]);
        let until = cd["until"]
            .as_f64()
            .unwrap_or_else(|| panic!("{file}: {v}\n{err}"));
        let set_at = cd["set_at"]
            .as_f64()
            .unwrap_or_else(|| panic!("{file}: {v}\n{err}"));
        assert!(
            (until - set_at - 172_800.0).abs() < 1.0,
            "{file}: cooldown {} s\n{err}",
            until - set_at
        );
    }
}

/// A late signal keeps the wait from a header block gh-paced has already read. gh printed a 429
/// block with a whole two-day `Retry-After` line and no blank line, then exited, leaving a
/// helper that holds gh's stdout and writes far more header lines than a pipe holds, so the
/// block is still open when TERM arrives. gh-paced dies by the signal and the cooldown is the
/// two days. Before round 12 it took the scanner without feeding it the end of stdout, so the
/// open block was never committed.
///
/// The old shape raced production's own five-second after-exit cutoff: the helper wrote ten
/// lines over four seconds, and a test thread descheduled past the cutoff signalled a call
/// that had already finished correctly. Nothing here is on that clock now. A stderr 429 comes
/// first, and its cooldown record is the event the test waits for before it takes the account
/// lock; the stdout reader then scans the open block and stands in the pushback hook, because
/// the scanner already holds a signal and the lock it needs is the test's, and the test waits
/// for the hook's lock descriptor before it signals (`wait_for_pushback_hook`), so that
/// standing reader is observed rather than assumed. Stderr's signal hasn't changed since its
/// own hook returned, which is what makes the descriptor the stdout reader's. The reader only
/// looks at the cutoff once the hook returns, so it stands there however long the host takes, and the
/// helper's lines keep the writer blocked if the reader runs ahead of the signal's bookkeeping.
#[test]
fn a_late_signal_keeps_the_wait_from_a_header_block_already_read() {
    // The hook and the bookkeeping both wait for the lock this test
    // holds, so their bound is an hour rather than a window the
    // test has to arrive inside.
    let config = FAST.replacen('{', r#"{"lock_wait_secs": 3600, "#, 1);
    let sb = Sandbox::new("late-open-block", &config);
    let go = ReleaseFile::new(&sb, "go");
    let hold_go = ReleaseFile::new(&sb, "hold-go");
    let mut child = sb
        .cmd(&["api", "-i", "repos/o/r"])
        .env("FAKE_GH_STDERR_HEAD", "HTTP 429: too many requests")
        .env("FAKE_GH_GO", go.path())
        .env(
            "FAKE_GH_STDOUT",
            "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 172800\r",
        )
        .env("FAKE_GH_EXIT", "1")
        .env("FAKE_GH_HOLD_LINES", "512")
        .env("FAKE_GH_HOLD_GO", hold_go.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The 900 s cooldown that stderr line earned, recorded under
    // the lock. Seeing it is what puts a signal in the scanner
    // before the block arrives; no sleep can say that on a hot host.
    wait_for_file_text(&sb.path("state/test.cooldown"), "until");
    let held = hold_account_lock(&sb);
    go.release();
    wait_for_pushback_hook(&sb, &child);
    wait_for_log(&sb, "end api -i repos/o/r");
    wait_for_gh_reaped(&child);
    wait_for_late_signal_loop(&child);
    // SAFETY: signalling our own child, which has not been reaped.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    drop(held);
    let (status, err) = exit_and_stderr(&mut child);
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{err}");
    // No words from the late banner: its stderr write gets two
    // seconds from when the runner returns, and a descheduled main
    // thread drops them whole through no fault of the signal. The
    // waits above put gh-paced in its late-signal loop with delivery
    // blocked, dying by TERM with the audit and cooldown below is
    // what a signal that wasn't late couldn't produce, and the
    // replay suite pins the wording where nothing is flushed.
    assert_two_day_cooldown(&sb, &err);
}

/// After a late signal gh-paced still scans output gh wrote that it had not read. The test holds
/// the account lock, so the stdout reader, recording the cooldown of gh's first page (a 429 with
/// `Retry-After: 60`, so 900 s), waits for the lock while gh writes a second page (a 429 with a
/// two-day `Retry-After`) and exits. TERM arrives, the test lets the lock go, and the cooldown
/// is the two days. Before round 12 the reader stopped without reading the second page, and
/// the cooldown was 900 s. This unheld half no longer proves the cooldown on its own: dropping
/// the lock immediately after TERM lets the reader finish its hook and read the second page
/// ordinarily, before the main thread's 20 ms poll notices the signal and abandons delivery, so
/// it passed under the `take_ready` mutant. It can't flake red, and the held caller below is the
/// one that proves the two days now.
#[test]
fn a_late_signal_scans_output_gh_wrote_but_gh_paced_had_not_read() {
    assert_late_signal_scans_the_unread_page("late-unread", 0);
}

/// As above, but the test keeps the lock for 2.5 s after TERM, longer than the 1 s gh-paced
/// waits for the readers beyond the lock's own wait. gh-paced waits for the reader to get the
/// lock, record its cooldown and scan the second page, and the cooldown is the two days. With a
/// fixed 1 s wait gh-paced took the scanner without the second page.
#[test]
fn a_late_signal_waits_for_a_reader_held_up_by_the_state_lock() {
    assert_late_signal_scans_the_unread_page("late-unread-held", 2500);
}

/// The two tests above: gh writes two 429 pages while the stdout reader waits for the account
/// lock, which the test holds for at least `hold_after_signal_ms` after it sends TERM. gh
/// writes nothing until the test holds the lock, and the second page doesn't exist until the
/// test has seen the reader standing in the first page's hook
/// (`wait_for_pushback_hook`, with stderr still open and empty, so no other reader can stand
/// there). Pages a second apart couldn't promise that, since a reader the host hadn't
/// scheduled would find both in the pipe and scan them as one read, leaving the rescan
/// nothing to do while the test still passed.
///
/// The signal itself isn't in a timed loop any more. The old loop computed its deadline
/// before it sent anything, so a test thread descheduled for the short caller's 100 ms sent
/// no signal at all and watched a correct call finish normally. The test now waits until
/// gh-paced is provably in its late-signal loop, sends TERM once, and only then starts the
/// spell the held caller is about; a deschedule can lengthen that spell, and the hour-long
/// lock wait means a longer spell still asks the same question. A helper's lines keep the
/// stdout writer blocked meanwhile, so the call can't finish before gh-paced looks at the
/// signal.
fn assert_late_signal_scans_the_unread_page(name: &str, hold_after_signal_ms: u64) {
    let config = FAST.replacen('{', r#"{"lock_wait_secs": 3600, "#, 1);
    let sb = Sandbox::new(name, &config);
    let steps = [
        "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 60\r\n\r\n{}\n",
        "HTTP/2.0 429 Too Many Requests\r\nRetry-After: 172800\r\n\r\n{}\n",
    ]
    .join("\u{1f}");
    let hold_go = ReleaseFile::new(&sb, "hold-go");
    let steps_go = ReleaseFile::new(&sb, "steps-go");
    let mut child = sb
        .cmd(&["api", "-i", "--paginate", "repos/o/r"])
        .env("FAKE_GH_GO", sb.path("go"))
        .env("FAKE_GH_STDOUT_STEPS", &steps)
        .env("FAKE_GH_STEPS_GO", steps_go.path())
        .env("FAKE_GH_EXIT", "1")
        .env("FAKE_GH_HOLD_LINES", "512")
        .env("FAKE_GH_HOLD_GO", hold_go.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "start api");
    let held = hold_account_lock(&sb);
    std::fs::write(sb.path("go"), "").unwrap();
    wait_for_log(&sb, "step 1");
    wait_for_pushback_hook(&sb, &child);
    steps_go.release();
    wait_for_log(&sb, "end api");
    wait_for_gh_reaped(&child);
    wait_for_late_signal_loop(&child);
    // SAFETY: signalling our own child, which has not been reaped.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    // At least the spell this caller asks for, measured from the
    // signal rather than towards a deadline fixed before it.
    std::thread::sleep(std::time::Duration::from_millis(hold_after_signal_ms));
    drop(held);
    let (status, err) = exit_and_stderr(&mut child);
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{err}");
    // No words from the late banner: its stderr write gets two
    // seconds from when the runner returns, and a descheduled main
    // thread drops them whole through no fault of the signal. The
    // waits above put gh-paced in its late-signal loop with delivery
    // blocked, dying by TERM with the audit and cooldown below is
    // what a signal that wasn't late couldn't produce, and the
    // replay suite pins the wording where nothing is flushed.
    assert_two_day_cooldown(&sb, &err);
}

/// Take the account lock, as another gh-paced process recording a cooldown would hold it.
/// A child holds it (see [`LockHolder`]), because the calls that wait for it do so within
/// bounds these tests chose, and a descriptor in this process would let any sibling's
/// pre-exec child keep the lock past one of those bounds.
fn hold_account_lock(sb: &Sandbox) -> LockHolder {
    hold_lock_file(sb, &sb.path("state/test.lock"))
}

/// gh's stdout, a terminal, for the two tests below: a healthy first page with a 100 KiB body,
/// then three 429 pages (`Retry-After` 60, 1200 and 172800 s) with 5 KiB of body between them,
/// more than one read from a terminal returns (4,095 bytes), so each is read separately.
fn three_429_pages() -> String {
    let line = format!("{}\n", "x".repeat(1023));
    let page = |wait: u32| format!("HTTP/2.0 429 Too Many Requests\r\nRetry-After: {wait}\r\n\r\n");
    format!(
        "HTTP/2.0 200 OK\r\nX-Ratelimit-Remaining: 4000\r\n\r\n{}{}{}{}{}{}{{}}\n",
        line.repeat(100),
        page(60),
        line.repeat(5),
        page(1200),
        line.repeat(5),
        page(172_800),
    )
}

/// How many threads `pid` has, from `/proc`. `None` once it is gone.
fn thread_count(pid: u32) -> Option<usize> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|rest| rest.trim().parse().ok())
}

/// Wait until gh-paced's stdout reader thread has stopped.
///
/// In this test's spawn (stdout a terminal to tee, stderr piped, stdin null)
/// the runner's thread set is main plus a reader and writer for each stream.
/// One writer stays blocked on a consumer that isn't reading, and the
/// other threads end with their streams.  So once the tee threads have been seen up (at least three
/// threads), at most two left means the stdout reader has stopped, however
/// long a loaded host took to run it.  The latch matters: gh is spawned
/// before the tee threads, and a starved main could let `end api` be logged
/// while gh-paced still has one thread — that sample must not be mistaken
/// for the reader having stopped, or the lock would be let go before any
/// hook wait and the stopped-reader rescan never exercised.
/// `#389 gate-flakes`.
fn wait_for_reader_stopped(child: &std::process::Child) {
    let begun = Instant::now();
    let mut tee_threads_seen = false;
    loop {
        match thread_count(child.id()) {
            Some(n) if n >= 3 => tee_threads_seen = true,
            Some(n) if n <= 2 && tee_threads_seen => return,
            Some(_) => {}
            None => panic!("gh-paced exited before its reader stopped"),
        }
        assert!(
            begun.elapsed().as_secs_f64() < 300.0,
            "the stdout reader never stopped (tee threads seen: {tee_threads_seen})"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The account lock is held and `lock_wait_secs` is 3, so each time the stdout reader records a
/// cooldown its hook waits 3 s and gives up. gh writes its pages and exits during the hook for the
/// first 429; the reader then sees the exit, reads the second 429 and waits 3 s again, by which
/// time the stream has been silent for more than 2 s as far as the reader knows and it stops
/// reading, with the third page, gh's own output, still unread.
///
/// The three seconds are the behaviour under test on the reader's side, since a hook wait
/// shorter than the idle cutoff would never stop it, but they don't have to be a window for
/// the test as well. The bookkeeping after gh's exit waits the same three seconds for the
/// same lock, and the consuming half used to have to let go inside them: five seconds of
/// simulated deschedule after the reader stopped failed it while production behaved
/// correctly. A helper's stderr now leaves that writer blocked on a pipe nobody reads, so
/// the bookkeeping hasn't started however late the test runs, and draining stderr after the
/// lock is free is what starts it. With `late`, the terminal is never read and does the same
/// work, so gh-paced is still delivering when TERM arrives after the lock is let go, and that
/// half asks nothing of the late banner's words, whose two-second stderr bound starts when
/// the runner returns. Either way the cooldown must be the two days of the third page; before round 13 it
/// was the 1,200 s of the second, because a reader stopped at a cutoff
/// handed the rest of stdout to a drainer that does not scan it, or, after a late signal, dropped
/// it.
fn assert_stopped_reader_scans_what_gh_wrote(name: &str, late: bool) {
    let config = FAST.replacen('{', r#"{"lock_wait_secs": 3, "#, 1);
    let sb = Sandbox::new(name, &config);
    let (master, slave) = pty_pair();
    let mut cmd = sb.cmd(&["api", "-i", "--paginate", "repos/o/r"]);
    cmd.env("FAKE_GH_GO", sb.path("go"))
        .env("FAKE_GH_STDOUT_HEAD", three_429_pages())
        .env("FAKE_GH_EXIT", "1")
        .stdout(Stdio::from(slave))
        .stderr(Stdio::piped());
    if !late {
        cmd.env("FAKE_GH_STDERR_HELPER_BYTES", (4usize << 20).to_string());
    }
    let mut child = cmd.spawn().unwrap();
    // The command holds the terminal's slave end, and a copy here
    // would keep the master from ever seeing the end of the stream.
    drop(cmd);
    wait_for_log(&sb, "start api");
    let held = hold_account_lock(&sb);
    std::fs::write(sb.path("go"), "").unwrap();
    // A consumer that keeps reading, or (late) one that has stopped but is still there.
    let (stalled, reader) = if late {
        (Some(master), None)
    } else {
        let mut master = master;
        let reader = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = std::io::Read::read(&mut master, &mut buf) {
                seen.extend_from_slice(&buf[..n]);
            }
            String::from_utf8_lossy(&seen).into_owned()
        });
        (None, Some(reader))
    };
    wait_for_log(&sb, "end api");
    wait_for_reader_stopped(&child);
    // The reader has stopped, and gh-paced is still there: its bookkeeping has yet to take the
    // lock this test holds. How long the reader took depends on how gh's output fell into
    // chunks, each with changed signals burning one 3 s hook wait, so no elapsed time proves
    // this; still running does.
    assert!(
        child.try_wait().unwrap().is_none(),
        "gh-paced finished before the lock was let go"
    );
    // Dropping the holder kills its child and waits for it, so the lock
    // is really free when this returns. A descriptor in this process
    // couldn't promise that: a sibling's pre-exec child could have kept
    // a copy through the bookkeeping's whole three-second wait, and no
    // probe after the fact can give that wait its time back.
    drop(held);
    // Reading stderr is what lets the consuming half's bookkeeping
    // start, and the lock is already free by then. The late half's
    // terminal is still blocked, so its TERM is late whenever it lands.
    let mut pipe = child.stderr.take().unwrap();
    let drain = std::thread::spawn(move || {
        let mut seen = Vec::new();
        let _ = std::io::Read::read_to_end(&mut pipe, &mut seen);
        String::from_utf8_lossy(&seen).into_owned()
    });
    if late {
        // SAFETY: signalling our own child, which has not been reaped.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
    }
    let status = exit_within(&mut child, 300.0).expect("gh-paced never exited");
    let err = drain.join().unwrap();
    if late {
        // The blocked terminal is what puts TERM after gh's exit, and
        // the audit below is what shows the scan. The banner's words
        // get two seconds a descheduled main thread can spend whole,
        // so this half doesn't need them; the replay suite pins the
        // wording where nothing is flushed.
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{err}");
    } else {
        assert_eq!(status.code(), Some(1), "{err}");
        // No late signal, so nothing bounds this banner: the drain
        // above read it however long the host took. This is the
        // in-place wording proof the late halves can't honestly ask
        // for, pause included, and no reader's hook got the lock
        // first here, since the test held it until the reader stopped.
        assert!(
            err.contains("GH-PACED PUSHBACK [test] GitHub refused or throttled"),
            "{err}"
        );
        assert!(
            err.contains(
                "every paced gh call for this account on this host is paused for 172800 s, until "
            ),
            "{err}"
        );
        assert!(!err.contains("an existing longer cooldown stays"), "{err}");
    }
    assert_two_day_cooldown(&sb, &err);
    if let Some(reader) = reader {
        // What the reader took before it stopped was delivered too, in order.
        let seen = reader.join().unwrap();
        let waits: Vec<&str> = seen
            .split("Retry-After: ")
            .skip(1)
            .map(|rest| rest.split(['\r', '\n']).next().unwrap_or(""))
            .collect();
        assert_eq!(waits, ["60", "1200", "172800"], "{err}");
        assert_eq!(seen.matches(&"x".repeat(1023)).count(), 110, "{err}");
    }
    drop(stalled);
}

/// A reader that stopped at a cutoff after gh exited, with gh's last page unread, still scans
/// that page before handing the stream on (see `assert_stopped_reader_scans_what_gh_wrote`).
#[test]
fn a_reader_stopped_after_gh_exits_still_scans_what_gh_wrote() {
    assert_stopped_reader_scans_what_gh_wrote("stopped-reader", false);
}

/// As above, with a late signal after the reader stopped: gh-paced takes the scanner with the
/// last page in it.
#[test]
fn a_late_signal_after_a_reader_stopped_keeps_what_gh_wrote() {
    assert_stopped_reader_scans_what_gh_wrote("stopped-reader-late", true);
}

/// A terminal's INT (Ctrl-C) goes to the whole foreground process group, gh included, so
/// gh-paced does not forward it. Once gh has exited, it is for gh-paced alone: it ends gh-paced
/// by SIGINT within a few seconds, even while gh's output is stuck behind a consumer that has
/// stopped reading, just as it would have ended gh writing to that consumer.
/// Spawn `cmd` in a session of its own whose controlling terminal is a fresh pseudo-terminal,
/// and answer the master beside the child. Writing `\x03` to the master is then a real Ctrl-C:
/// the kernel signals the terminal's foreground group itself, which is the case a signal sent
/// by a process can't stand in for.
fn spawn_on_controlling_terminal(mut cmd: Command) -> (std::fs::File, std::process::Child) {
    // SAFETY: standard pty allocation; the master is owned by a File and closed on drop.
    let (master, slave_name) = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(fd >= 0, "posix_openpt failed");
        assert_eq!(libc::grantpt(fd), 0);
        assert_eq!(libc::unlockpt(fd), 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(libc::ptsname_r(fd, name.as_mut_ptr(), name.len()), 0);
        let name = std::ffi::CStr::from_ptr(name.as_ptr()).to_owned();
        (
            <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd),
            name,
        )
    };
    // SAFETY: setsid and open are async-signal-safe; the name was copied before the fork.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // A session leader without a terminal acquires the first terminal it opens
            // without O_NOCTTY; its process group becomes the terminal's foreground group.
            if libc::open(slave_name.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    (master, child)
}

#[test]
fn terminal_interrupt_after_gh_exits_ends_gh_paced() {
    let sb = Sandbox::new("late-tty", FAST);
    let mut cmd = sb.cmd(&["pr", "view", "5"]);
    cmd.env("FAKE_GH_STDERR_BYTES", (1usize << 20).to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (mut master, mut child) = spawn_on_controlling_terminal(cmd);
    wait_for_log(&sb, "end pr view 5");
    wait_for_gh_reaped(&child);
    // Ctrl-C again on each poll, for the reason `signal_until_exit`
    // gives: the kernel signals the foreground group, and an INT that
    // lands before the reap unpublishes gh isn't the late one.
    let sent = Instant::now();
    let mut ended = None;
    while sent.elapsed().as_secs_f64() < 300.0 {
        if let Some(status) = child.try_wait().unwrap() {
            ended = Some(status);
            break;
        }
        master.write_all(b"\x03").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Drain stderr so a stuck gh-paced cannot outlive the test.
    let o = child.wait_with_output().unwrap();
    let status =
        ended.expect("gh-paced was still waiting for its consumer after the terminal's INT");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{}", stderr(&o));
}

/// Snapshot directories in the state directory, by name.
fn snapshot_dirs(sb: &Sandbox) -> Vec<String> {
    let mut v: Vec<String> = ["state", "state/snapshots"]
        .iter()
        .filter_map(|d| std::fs::read_dir(sb.path(d)).ok())
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("snap-"))
        .collect();
    v.sort();
    v
}

/// Make a directory look `secs` seconds old.
fn age_dir(path: &std::path::Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    std::fs::File::open(path).unwrap().set_modified(t).unwrap();
}

/// A process ID that has exited and been reaped.
fn dead_pid() -> u32 {
    let mut c = Command::new("/bin/true").spawn().unwrap();
    let pid = c.id();
    c.wait().unwrap();
    pid
}

/// Every paced call, not only one that copies a file, removes abandoned snapshot directories: a
/// dead creator, a free lock and past the grace period. A directory whose lock is still held is
/// kept however old, and a local command touches nothing.
#[test]
fn every_paced_call_sweeps_abandoned_snapshots() {
    let sb = Sandbox::new("sweep", FAST);
    let pid = dead_pid();
    let abandoned = sb.path(&format!("state/snap-{pid}-1-00000000000000d1"));
    let held = sb.path(&format!("state/snap-{pid}-1-00000000000000d2"));
    std::fs::create_dir_all(abandoned.join("0")).unwrap();
    std::fs::write(abandoned.join("0/body.md"), "old copy").unwrap();
    std::fs::create_dir_all(&held).unwrap();
    let lock = hold_lock_file(&sb, &held.join(".lock"));
    age_dir(&abandoned, 3600);
    age_dir(&held, 3600);
    let o = sb.run(&["--version"], &[("FAKE_GH_STDOUT", "gh version 9.9.9")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        snapshot_dirs(&sb).len(),
        2,
        "a local command sweeps nothing"
    );
    let o = sb.run(&["pr", "view", "5"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        snapshot_dirs(&sb),
        vec![format!("snap-{pid}-1-00000000000000d2")],
        "the abandoned directory is removed and the held one kept"
    );
    drop(lock);
    // Wait for the lock to read free before asking a call to sweep it,
    // because the sweep probes it exactly once. The holder lived in a
    // child, so nothing here can still be carrying a copy; the shared
    // probe is the synchronization the one-shot observer needs, and
    // it's the same one the background-helper test below points at a
    // lock whose holder this test doesn't own.
    wait_for_lock_free(&held.join(".lock"), "the released snapshot lock");
    let o = sb.run(&["pr", "view", "6"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(snapshot_dirs(&sb).is_empty(), "{:?}", snapshot_dirs(&sb));
}

/// gh inherits the snapshot lock, so a background helper gh leaves running keeps the copies of
/// the files it may still read after the wrapper has exited, even from a sweep that finds the
/// directory old and its creator dead. Once the helper exits the next paced call removes it.
#[test]
fn background_helper_keeps_the_snapshot() {
    let sb = Sandbox::new("bg-snap", BURSTY);
    let body = sb.path("body.md");
    std::fs::write(&body, "a short note").unwrap();
    let body_arg = format!("--body-file={}", body.display());
    // The helper stands on a release file. A three-second sleep made
    // this test assume the first call finished while the helper lived
    // and that the next call started inside the same three seconds,
    // beside the one-shot sweep at the end; none of those is a property
    // of the code.
    let go = ReleaseFile::new(&sb, "bg-go");
    let first = sb.run(
        &["issue", "comment", "1", &body_arg],
        &[("FAKE_GH_BG_GO", go.path().to_str().unwrap())],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let dirs = snapshot_dirs(&sb);
    assert_eq!(
        dirs.len(),
        1,
        "the copies outlive the wrapper while the helper runs"
    );
    let snap = sb.path(&format!("state/snapshots/{}", dirs[0]));
    let gh_args = sb.starts()[0].1.clone();
    assert!(
        gh_args.contains(&snap.display().to_string()),
        "gh was given the copy: {gh_args}"
    );
    age_dir(&snap, 3600);
    let o = sb.run(&["pr", "view", "5"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // Nothing has released the helper, so the sweep just ran while it
    // was alive however long the host took to schedule any of this.
    assert_eq!(snapshot_dirs(&sb), dirs, "the helper's lock keeps it");
    go.release();
    wait_for_log(&sb, "bg-end issue comment 1");
    // `bg-end` is a line the helper writes before it exits, and the
    // sweep probes the lock once, so the line alone left a helper
    // descheduled between its echo and its exit keeping the directory
    // while production behaved correctly. Widening that window in a
    // scratch copy failed this test exactly there. The shared probe
    // waits for the exit itself.
    wait_for_lock_free(&snap.join(".lock"), "the helper's snapshot lock");
    age_dir(&snap, 3600);
    let o = sb.run(&["pr", "view", "6"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(snapshot_dirs(&sb).is_empty(), "{:?}", snapshot_dirs(&sb));
}

/// The same late signal, when gh itself died by a signal after printing a pushback phrase: the
/// PUSHBACK banner that follows is written with the same 2 s bound, so gh-paced still dies by
/// the caller's signal within a few seconds instead of waiting for the stalled consumer while
/// holding the account lock.
#[test]
fn late_signal_after_gh_died_by_a_signal_still_bounds_the_pushback_banner() {
    let sb = Sandbox::new("late-stall-signalled", FAST);
    let mut child = sb
        .cmd(&["pr", "view", "5"])
        .env(
            "FAKE_GH_STDERR",
            "HTTP 403: You have exceeded a secondary rate limit and have been temporarily blocked",
        )
        .env("FAKE_GH_STDERR_BYTES", (1usize << 20).to_string())
        .env("FAKE_GH_SIGNAL", "TERM")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "end pr view 5");
    wait_for_gh_reaped(&child);
    let ended = signal_until_exit(&mut child, libc::SIGTERM);
    // Drain stderr so a stuck gh-paced cannot outlive the test.
    let o = child.wait_with_output().unwrap();
    // Dying by the signal at all is the proof, since a gh-paced still
    // waiting for its consumer would never answer this poll.
    let status = ended.expect("gh-paced was still waiting for its consumer after TERM");
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{}", stderr(&o));
    // The pushback was still recorded, under the lock, before gh-paced died.
    assert!(sb.path("state/test.json").exists());
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    assert!(!state["cooldown"].is_null(), "{state}");
}

/// A pipe whose buffer is already full, so the next write to its write end blocks until the
/// test reads. Returns (read end, write end).
fn full_pipe() -> (std::fs::File, std::os::fd::OwnedFd) {
    use std::os::fd::FromRawFd;
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: pipe2 fills two descriptors that are then owned below; the writes use a local
    // buffer, and the write end is made blocking again before anything else sees it.
    unsafe {
        assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
        let flags = libc::fcntl(fds[1], libc::F_GETFL);
        assert_eq!(
            libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK),
            0
        );
        let buf = [b'z'; 4096];
        while libc::write(fds[1], buf.as_ptr().cast(), buf.len()) > 0 {}
        while libc::write(fds[1], buf.as_ptr().cast(), 1) > 0 {}
        assert_eq!(libc::fcntl(fds[1], libc::F_SETFL, flags), 0);
        (
            std::fs::File::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        )
    }
}

/// Waits up to `secs` for `child` to exit; None if it is still running.
fn exit_within(child: &mut std::process::Child, secs: f64) -> Option<std::process::ExitStatus> {
    let begun = Instant::now();
    while begun.elapsed().as_secs_f64() < secs {
        if let Some(s) = child.try_wait().unwrap() {
            return Some(s);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

/// An invocation whose stderr consumer has stopped reading never holds the account lock while
/// it waits to write: its throttle warning is written after the lock is released, so the
/// account's other gh calls go ahead, and the stalled call itself continues once its consumer
/// reads again.
///
/// The stalled call waits for a write that's in flight, not for a token. A token refills on a
/// clock — six seconds in the old config, which only widened the one-second window a hot host
/// had already beaten — so a second call that reached admission late didn't throttle at all.
/// The first write here stands on a release file, and nothing but the test ends it.
#[test]
fn a_stalled_stderr_consumer_never_holds_the_account_lock() {
    // Five writes may start at once by the bucket, so only the
    // in-flight limit throttles the second one. The lock wait is an
    // hour, because the read below may ask for the lock in the few
    // instructions between the throttle record and its release.
    let config = BURSTY.replacen('{', r#"{"lock_wait_secs": 3600, "#, 1);
    let sb = Sandbox::new("stalled-lock", &config);
    let go = ReleaseFile::new(&sb, "go");
    let mut first = sb
        .cmd(&["pr", "comment", "1", "--body", "short note"])
        .env("FAKE_GH_GO", go.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_log(&sb, "start pr comment 1");
    let (mut consumer, stderr_end) = full_pipe();
    let mut stalled = sb
        .cmd(&["pr", "comment", "2", "--body", "short note"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_end))
        .spawn()
        .unwrap();
    // The throttle record is written under the lock on the pass that
    // met the holder, so seeing it is what puts the call at its
    // stalled warning before the read below asks for the lock. The
    // holder is still standing, because nothing has released it.
    wait_for_in_flight_wait(&sb);
    assert!(
        stalled.try_wait().unwrap().is_none(),
        "the stalled call ended while its warning was undelivered"
    );
    let mut other = sb
        .cmd(&["pr", "view", "5"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let other_status = exit_within(&mut other, 300.0);
    // Let the holder finish, then read the stalled call's stderr to
    // the end, so it can poll again and run.
    go.release();
    let first_status = exit_within(&mut first, 300.0);
    let drain = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut consumer, &mut v);
        v
    });
    if other_status.is_none() {
        let _ = other.kill();
    }
    let other_out = other.wait_with_output().unwrap();
    let stalled_status = exit_within(&mut stalled, 300.0);
    if stalled_status.is_none() {
        let _ = stalled.kill();
    }
    let _ = stalled.wait();
    let stalled_err = String::from_utf8_lossy(&drain.join().unwrap()).into_owned();
    let other_status =
        other_status.expect("a READ never got the lock while a WRITE was stuck writing to stderr");
    assert_eq!(other_status.code(), Some(0), "{}", stderr(&other_out));
    assert_eq!(first_status.and_then(|s| s.code()), Some(0));
    assert_eq!(
        stalled_status.and_then(|s| s.code()),
        Some(0),
        "{stalled_err}"
    );
    assert!(
        stalled_err.contains("GH-PACED WARNING [test] 1 write(s) already in flight"),
        "the throttle warning was delivered late, not lost: {stalled_err}"
    );
}

/// A lock that another process keeps (here a holder child) fails the invocation with exit 70
/// after `GH_PACED_LOCK_WAIT` seconds, naming the lock file, instead of hanging.
#[test]
fn a_lock_held_too_long_fails_instead_of_hanging() {
    let sb = Sandbox::new("lock-wait", FAST);
    let held = hold_account_lock(&sb);
    let mut child = sb
        .cmd(&["pr", "view", "5"])
        .env("GH_PACED_LOCK_WAIT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = exit_within(&mut child, 300.0);
    if status.is_none() {
        let _ = child.kill();
    }
    let o = child.wait_with_output().unwrap();
    drop(held);
    let status = status.expect("gh-paced was still waiting for the lock after a generous poll");
    assert_eq!(status.code(), Some(70), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains("test.lock is still held by another gh-paced process after 1 s"),
        "{err}"
    );
    // The local identity read comes before the lock, since admission itself
    // may call GitHub; what mustn't happen without the lock is the call or
    // its rate-limit refresh.
    assert!(
        sb.starts().is_empty() && !sb.log().iter().any(|(_, ev, _)| ev == "rate_limit"),
        "gh ran without the lock: {:?}",
        sb.log()
    );
}

/// When gh-paced's consumer goes away (a closed pipe, as after `| head -n1` exits), gh sees the
/// broken pipe on its next write, as it would without gh-paced, instead of writing on into
/// gh-paced forever. Here a gh that writes without end, on the teed stdout of `api --include`
/// and on the always-teed stderr, stops, and gh-paced dies by SIGPIPE as gh did.
#[test]
fn a_consumer_that_goes_away_is_passed_on_to_gh() {
    for (args, fd) in [
        (&["api", "--include", "repos/o/r"][..], 1),
        (&["pr", "view", "5"][..], 2),
    ] {
        let sb = Sandbox::new(&format!("epipe-{fd}"), FAST);
        let mut cmd = sb.cmd(args);
        cmd.env("FAKE_GH_FOREVER", fd.to_string());
        if fd == 1 {
            cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap();
        let mut consumer: Box<dyn std::io::Read> = if fd == 1 {
            Box::new(child.stdout.take().unwrap())
        } else {
            Box::new(child.stderr.take().unwrap())
        };
        // Read a little, then go away.
        let mut buf = [0u8; 4096];
        consumer.read_exact(&mut buf).unwrap();
        drop(consumer);
        let status = exit_within(&mut child, 300.0);
        if status.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let status = status.unwrap_or_else(|| {
            panic!(
                "fd {fd}: gh was still writing after a generous poll once the consumer went away"
            )
        });
        assert_eq!(status.signal(), Some(libc::SIGPIPE), "fd {fd}: {status:?}");
    }
}

/// One gh call makes every request its cost stands for back to back, so a cost above the class
/// burst is refused before gh runs instead of being admitted and charged as debt. A cost equal to
/// the burst still runs.
#[test]
fn a_call_costing_more_than_the_burst_is_refused_before_gh_runs() {
    let sb = Sandbox::new("over-burst", FAST);
    // READ burst 10: `--limit 2000` is 20 pages.
    let o = sb.run(&["pr", "list", "--limit", "2000"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("more than the read burst of 10"), "{err}");
    assert!(err.contains("lower --limit"), "{err}");
    // SEARCH burst 2 (the default): `--limit 300` is 3 pages.
    let o = sb.run(&["search", "issues", "x", "--limit", "300"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("more than the search burst of 2"),
        "{}",
        stderr(&o)
    );
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    // Exactly the burst is admitted: `--limit 1000` is 10 pages.
    let o = sb.run(&["pr", "list", "--limit", "1000"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "pr list --limit 1000");
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert_eq!(audit.matches("\"refuse\"").count(), 2, "{audit}");
}

/// `gh status` is one of gh's own everyday commands, so the burst rule must not refuse it at
/// the default budgets. Its requests are REST reads and GraphQL queries (its searches are
/// GraphQL searches, which `gh api graphql` and `pr list --search` already charge to READ), so it
/// is charged to READ, at the whole READ burst.
#[test]
fn gh_status_runs_at_the_default_budgets() {
    let sb = Sandbox::new("gh-status", "{}");
    let o = sb.run(&["status"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "status");
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let admit: serde_json::Value = audit
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["event"] == "admit" && v["command"] == "status")
        .unwrap_or_else(|| panic!("no admit record for status: {audit}"));
    assert_eq!(admit["class"], "read", "{admit}");
    assert_eq!(admit["cost"], 10, "{admit}");
}

/// A paginated GraphQL search whose variable ends in the word `query` runs at the default
/// budgets. Reading the variable's string as an endpoint parameter list made that word an empty
/// query, which priced the call as a write costing ten tokens and refused it at 75 before gh
/// saw anything beyond the identity read and `rate_limit`.
#[test]
fn a_paginated_search_variable_runs_at_the_default_budgets() {
    let sb = Sandbox::new("graphql-search-variable", "{}");
    let o = sb.run(
        &[
            "api",
            "graphql",
            "--paginate",
            "-f",
            "query=query($q:String!){search(query:$q){nodes{id}}}",
            "-f",
            "q=repo:o/r slow query",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(starts[0].1.contains("q=repo:o/r slow query"), "{starts:?}");
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let admit: serde_json::Value = audit
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["event"] == "admit")
        .unwrap_or_else(|| panic!("no admit record: {audit}"));
    assert_eq!(admit["class"], "read", "{admit}");
    assert_eq!(admit["cost"], 10, "{admit}");
    // A filename in front of a qualifier is the same search. The
    // qualifier's assignment used to inherit the whole string as its
    // name, so `query.py` wrote as a nested query and pagination
    // refused it at 75 at these budgets, with nothing past the
    // identity read and `rate_limit` reaching the fake. A fresh
    // sandbox, because the call above spent the read burst.
    let sb = Sandbox::new("graphql-search-filename", "{}");
    let o = sb.run(
        &[
            "api",
            "graphql",
            "--paginate",
            "--slurp",
            "-f",
            "query=query($q:String!){search(query:$q){nodes{id}}}",
            "-f",
            "q=query.py is:issue",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(starts[0].1.contains("q=query.py is:issue"), "{starts:?}");
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let admit: serde_json::Value = audit
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["event"] == "admit")
        .unwrap_or_else(|| panic!("no admit record: {audit}"));
    assert_eq!(admit["class"], "read", "{admit}");
    assert_eq!(admit["cost"], 10, "{admit}");
    // The ten tokens are really charged, not only priced: the
    // refresh's one read token stands in the state beside them.
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    let charged: Vec<i64> = state["buckets"]["read"]["window"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry[1].as_i64().unwrap())
        .collect();
    assert_eq!(charged, [1, 10], "{state}");
}

/// The two neighbours of the filename search, at the default budgets. A space
/// in front of a closing bracket let `query[ x ]=mutation{y}` run paginated with
/// ten read tokens charged and the mutation in the fake log, while a
/// non-breaking space pasted into the search refused it at 75 as a write
/// costing ten. The bracket refuses now, and the pasted space runs as the
/// search it is.
#[test]
fn a_bracket_space_and_a_pasted_space_price_at_the_default_budgets() {
    let sb = Sandbox::new("graphql-bracket-space", "{}");
    let o = sb.run(
        &[
            "api",
            "graphql",
            "--paginate",
            "-f",
            "query=query($q:String!){search(query:$q){nodes{id}}}",
            "-f",
            "x=query[ x ]=mutation{y}",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    let log = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(!log.contains("mutation{y}"), "{log}");
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(
        audit.lines().any(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["class"] == "write" && v["cost"] == 10
        }),
        "{audit}"
    );
    // A fresh sandbox, because the refusal above still paid for the refresh.
    let sb = Sandbox::new("graphql-pasted-space", "{}");
    let o = sb.run(
        &[
            "api",
            "graphql",
            "--paginate",
            "-f",
            "query=query($q:String!){search(query:$q){nodes{id}}}",
            "-f",
            "q=query.py\u{a0}is:issue",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(
        starts[0].1.contains("q=query.py\u{a0}is:issue"),
        "{starts:?}"
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    let admit: serde_json::Value = audit
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["event"] == "admit")
        .unwrap_or_else(|| panic!("no admit record: {audit}"));
    assert_eq!(admit["class"], "read", "{admit}");
    assert_eq!(admit["cost"], 10, "{admit}");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    let charged: Vec<i64> = state["buckets"]["read"]["window"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry[1].as_i64().unwrap())
        .collect();
    assert_eq!(charged, [1, 10], "{state}");
}

/// A bracketed log time and a bracketed IPv6 literal run paginated at the
/// default budgets, where pricing either colon as a nested query used to
/// refuse the search at 75. Their unbracketed controls always read. The
/// colon keeps its assignment, so a mutation glued to it and a bracket
/// closed before it still refuse as writes.
#[test]
fn a_bracketed_time_or_address_runs_at_the_default_budgets() {
    for (name, q) in [
        ("graphql-bracketed-ipv6", "q=query [::1] is:issue"),
        ("graphql-bracketed-time", "q=query [12:30] is:issue"),
    ] {
        let sb = Sandbox::new(name, "{}");
        let o = sb.run(
            &[
                "api",
                "graphql",
                "--paginate",
                "-f",
                "query=query($q:String!){search(query:$q){nodes{id}}}",
                "-f",
                q,
            ],
            &[],
        );
        assert_eq!(o.status.code(), Some(0), "{q}: {}", stderr(&o));
        let starts = sb.starts();
        assert_eq!(starts.len(), 1, "{q}: {starts:?}");
        assert!(starts[0].1.contains(q), "{starts:?}");
        let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
        let admit: serde_json::Value = audit
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["event"] == "admit")
            .unwrap_or_else(|| panic!("no admit record: {audit}"));
        assert_eq!(admit["class"], "read", "{admit}");
        assert_eq!(admit["cost"], 10, "{admit}");
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
                .unwrap();
        let charged: Vec<i64> = state["buckets"]["read"]["window"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry[1].as_i64().unwrap())
            .collect();
        assert_eq!(charged, [1, 10], "{state}");
    }
    for (name, q) in [
        ("graphql-bracketed-mutation", "q=query [12:mutation]"),
        ("graphql-closed-bracket", "q=query [x]:1"),
    ] {
        let sb = Sandbox::new(name, "{}");
        let o = sb.run(
            &[
                "api",
                "graphql",
                "--paginate",
                "-f",
                "query=query($q:String!){search(query:$q){nodes{id}}}",
                "-f",
                q,
            ],
            &[],
        );
        assert_eq!(o.status.code(), Some(75), "{q}: {}", stderr(&o));
        assert!(sb.starts().is_empty(), "{q}: gh ran: {:?}", sb.starts());
        let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
        assert!(
            audit.lines().any(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                v["event"] == "refuse" && v["class"] == "write" && v["cost"] == 10
            }),
            "{audit}"
        );
    }
}

/// A watch is refused (exit 64) before gh runs unless `GH_PACED_ALLOW_WATCH=1` is set, and the
/// refusal is audited.
#[test]
fn a_watch_without_the_opt_in_is_refused_before_gh_runs() {
    let sb = Sandbox::new("watch-optin", FAST);
    let o = sb.run(&["pr", "checks", "1", "--watch", "--interval", "30"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("GH-PACED REFUSED [test]"), "{err}");
    assert!(err.contains("GH_PACED_ALLOW_WATCH=1"), "{err}");
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("\"refuse\""), "{audit}");
    // Opted in, the same watch runs (the fake gh returns at once).
    let o = sb.run(
        &["pr", "checks", "1", "--watch", "--interval", "30"],
        &[("GH_PACED_ALLOW_WATCH", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());
}

/// gh expands an ordinary alias inside its own process, so the stdin that an alias's
/// `--input -` sends, or a body file named inside the alias, would never reach a second
/// gh-paced. gh-paced expands the alias from gh's configuration file and runs gh with the
/// expansion, so those bodies are inspected (and body files snapshotted) like typed ones.
#[test]
fn an_alias_expansion_has_its_body_inspected() {
    let sb = Sandbox::new("alias-body", FAST);
    let big = sb.path("big.md");
    std::fs::write(&big, "word ".repeat(3000)).unwrap();
    let small = sb.path("small.md");
    std::fs::write(&small, "a short note\n").unwrap();
    write_gh_config(
        &sb,
        &format!(
            "version: 1\naliases:\n    upload: api -X POST repos/o/r/issues/$1/comments --input -\n    post: issue comment $1 --body-file {}\n    note: issue comment $1 --body-file {}\n",
            big.display(),
            small.display()
        ),
    );
    let got = sb.path("stdin.out");
    // 12 KB of JSON on stdin, over the 8 KiB limit.
    let oversized = format!("{{\"body\":\"{}\"}}", "word ".repeat(2400));
    let o = run_with_stdin(&sb, &got, &["upload", "7"], oversized.as_bytes());
    assert_eq!(o.status.code(), Some(65), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("GH-PACED REFUSED [test]"),
        "{}",
        stderr(&o)
    );
    // A 15 KB body file named inside the alias.
    let o = run_with_stdin(&sb, &got, &["post", "7"], b"");
    assert_eq!(o.status.code(), Some(65), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("content guard: write body is 15000 bytes"),
        "{}",
        stderr(&o)
    );
    // The refusal names the alias it expanded.
    assert!(stderr(&o).contains("gh alias `post`"), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    // A small body passes and reaches gh byte for byte; gh is given the expansion, not the
    // alias name, so it cannot expand the alias differently.
    let body = b"{\"body\":\"a short prose note\"}\n";
    let o = run_with_stdin(&sb, &got, &["upload", "7"], body);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read(&got).unwrap(), body);
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(
        starts[0].1,
        "api -X POST repos/o/r/issues/7/comments --input -"
    );
    // A body file named inside an alias is snapshotted like a typed one: gh reads the copy.
    let o = run_with_stdin(&sb, &got, &["note", "7"], b"");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(
        starts[1].1.starts_with("issue comment 7 --body-file "),
        "{starts:?}"
    );
    assert!(
        !starts[1].1.contains(&small.display().to_string()),
        "gh read the original file, not the snapshot: {starts:?}"
    );
}

fn write_gh_config(sb: &Sandbox, text: &str) {
    std::fs::create_dir_all(sb.path("home/.config/gh")).unwrap();
    std::fs::write(sb.path("home/.config/gh/config.yml"), text).unwrap();
}

/// Run `gh-paced -- args` with `input` on stdin; the fake gh copies its stdin to `got`.
fn run_with_stdin(sb: &Sandbox, got: &std::path::Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = sb
        .cmd(args)
        .env("FAKE_GH_STDIN_FILE", got)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    // gh-paced stops reading at the limit, so this write may fail with EPIPE.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let o = child.wait_with_output().unwrap();
    writer.join().unwrap();
    o
}

/// An alias that expands to a watch loop is held to the watch gate: before, gh received the
/// alias name and polled with nothing counting the requests.
#[test]
fn an_alias_to_a_watch_loop_is_refused_like_the_watch() {
    let sb = Sandbox::new("alias-watch", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  w: run watch 99 --interval 30\n  cw: pr checks 5 --watch\n",
    );
    for alias in ["w", "cw"] {
        let o = sb.run(&[alias], &[]);
        assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
        assert!(
            stderr(&o).contains("GH_PACED_ALLOW_WATCH=1"),
            "{}",
            stderr(&o)
        );
        assert!(
            stderr(&o).contains(&format!("gh alias `{alias}`")),
            "{}",
            stderr(&o)
        );
    }
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    // With the gate open, gh runs the expanded watch, never the alias name.
    let o = sb.run(&["w"], &[("GH_PACED_ALLOW_WATCH", "1")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(starts[0].1.starts_with("run watch 99"), "{starts:?}");
}

/// Aliases written as a YAML flow mapping, and aliases reached after a flag that cobra skips
/// (`issue -R o/r upload`), are found the way gh finds them.
#[test]
fn flow_mapping_aliases_and_aliases_after_flags_are_found() {
    let sb = Sandbox::new("alias-flow", FAST);
    write_gh_config(
        &sb,
        "aliases: {up: 'api -X POST repos/o/r/issues/1/comments --input -',\n  issue upload: issue comment 7 --body-file -}\n",
    );
    let got = sb.path("stdin.out");
    let oversized = format!("{{\"body\":\"{}\"}}", "word ".repeat(2400));
    for args in [&["up"][..], &["issue", "-R", "o/r", "upload"][..]] {
        let o = run_with_stdin(&sb, &got, args, oversized.as_bytes());
        assert_eq!(o.status.code(), Some(65), "{args:?}: {}", stderr(&o));
    }
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    let o = run_with_stdin(&sb, &got, &["issue", "-R", "o/r", "upload"], b"short\n");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read(&got).unwrap(), b"short\n");
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "issue comment 7 --body-file - -R o/r");
}

/// When gh's configuration cannot be read, every command is refused with the configuration exit
/// status, gh's own commands included: any word may be an alias in that file. Before, built-in
/// commands ran. A line that names no command still runs.
#[test]
fn an_unreadable_gh_configuration_refuses_every_command() {
    let sb = Sandbox::new("alias-unreadable", FAST);
    write_gh_config(&sb, "aliases:\n  up: !!str api -X POST x --input -\n");
    for args in [&["up"][..], &["pr", "view", "1"][..]] {
        let o = sb.run(args, &[]);
        assert_eq!(o.status.code(), Some(78), "{args:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("gh's configuration cannot be read"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    let o = sb.run(&["--version"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());
    // An ambiguous position (a flag of unknown arity before the alias name) is refused too.
    write_gh_config(&sb, "aliases:\n  issue up: issue comment 7 --body-file -\n");
    let o = sb.run(&["issue", "--flag", "up", "x"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());
}

/// gh adds its `help` command after the aliases, so an alias named `help` can run in its place.
/// Before, when the configuration could not be read (a `!!str` tag, a NEL inside a quoted
/// expansion, a `GH_CONFIG_DIR` that is not UTF-8), gh-paced took `gh help` for gh's own
/// command and ran it without admission, and gh ran the watch loop.
#[test]
fn a_help_alias_in_an_unreadable_configuration_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let sb = Sandbox::new("alias-help", FAST);
    for text in [
        "aliases:\n  help: !!str 'run watch 99 --interval 1'\n",
        "aliases:\n  help: \"run\u{85}    watch 99 --interval 1\"\n",
    ] {
        write_gh_config(&sb, text);
        for args in [&["help"][..], &["help", "x"][..]] {
            let o = sb.run(args, &[]);
            assert_eq!(
                o.status.code(),
                Some(78),
                "{text:?} {args:?}: {}",
                stderr(&o)
            );
            assert!(
                stderr(&o).contains("gh's configuration cannot be read"),
                "{text:?} {args:?}: {}",
                stderr(&o)
            );
        }
    }
    let dir = sb.path("").join(std::ffi::OsStr::from_bytes(b"cfg-\xff"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.yml"),
        "aliases:\n  help: run watch 99 --interval 1\n",
    )
    .unwrap();
    let o = sb
        .cmd(&["help"])
        .env("GH_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// A regular file in gh's extensions directory makes gh register no extensions, so an alias named
/// after an installed extension runs. Before, when the configuration could not be read, gh-paced
/// dropped what it knew about that and ran `gh myext` as the extension, and gh ran the watch.
#[test]
fn an_extension_name_in_an_unreadable_configuration_is_refused() {
    let sb = Sandbox::new("alias-ext-unreadable", FAST);
    let cfg = sb.path("cfg");
    let exts = sb.path("data/gh/extensions");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(exts.join("gh-myext")).unwrap();
    std::fs::write(exts.join("gh-bad"), "").unwrap();
    std::fs::write(
        cfg.join("config.yml"),
        "aliases:\n  myext: !!str 'run watch 99 --interval 1'\n",
    )
    .unwrap();
    let data = sb.path("data");
    let env = [
        ("GH_CONFIG_DIR", cfg.to_str().unwrap()),
        ("XDG_DATA_HOME", data.to_str().unwrap()),
    ];
    let o = sb.run(&["myext"], &env);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("gh's configuration cannot be read"),
        "{}",
        stderr(&o)
    );
    // Without the stray file gh registers the extension, but the file still cannot be read.
    std::fs::remove_file(exts.join("gh-bad")).unwrap();
    let o = sb.run(&["myext"], &env);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// gh names an alias command after the first space-separated word of its last name word, so
/// `"issue 'publish hidden'"` runs as `gh issue publish`. Before, gh-paced looked for the whole
/// word, passed `issue publish` (and an alias expanding to it) to gh unexpanded, and gh ran an
/// unchecked watch loop.
#[test]
fn an_alias_name_with_a_space_runs_as_its_first_word() {
    let sb = Sandbox::new("alias-space", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  a: issue publish\n  \"issue 'publish hidden'\": run watch 99 --interval 1\n",
    );
    for args in [&["a"][..], &["issue", "publish"][..]] {
        let o = sb.run(args, &[]);
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("GH_PACED_ALLOW_WATCH=1"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    // A first word that is also a built-in command's: which of the two gh runs is not known.
    write_gh_config(&sb, "aliases:\n  \"issue 'view all'\": issue list\n");
    let o = sb.run(&["issue", "view", "1"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// YAML keys and values may start with `-`, `?` or `:` when a non-blank character follows, as
/// gh's YAML library reads them; before, gh-paced refused the whole file (exit 78).
#[test]
fn aliases_starting_with_dash_question_or_colon_are_read() {
    let sb = Sandbox::new("alias-indicator", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  pv: -R o/r pr view\n  ?w: run watch 99\n  :w: run watch 98\n",
    );
    let o = sb.run(&["pv", "1"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "-R o/r pr view 1");
    for alias in ["?w", ":w"] {
        let o = sb.run(&[alias], &[]);
        assert_eq!(o.status.code(), Some(64), "{alias}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("GH_PACED_ALLOW_WATCH=1"),
            "{alias}: {}",
            stderr(&o)
        );
    }
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());
}

/// libyaml reads NEL as a line break and skips a byte order mark at the start of any line, so
/// gh can see an alias that a line-by-line reader misses. Such a file is refused, not guessed.
#[test]
fn a_configuration_with_line_breaks_gh_reads_differently_is_refused() {
    let sb = Sandbox::new("alias-nel", FAST);
    for text in [
        "aliases:\n  w: \"run\u{85}    watch 99 --interval 1\"\n",
        "aliases:\n  co: pr checkout\u{85}  w: run watch 99\n",
        "\u{feff}\u{feff}aliases:\n  w: run watch 99\n",
    ] {
        write_gh_config(&sb, text);
        let o = sb.run(&["w"], &[]);
        assert_eq!(o.status.code(), Some(78), "{text:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("gh's configuration cannot be read"),
            "{text:?}: {}",
            stderr(&o)
        );
    }
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// `GH_CONFIG_DIR` holding bytes that are not UTF-8 is still where gh reads its aliases; before,
/// gh-paced took it as unset, read `$HOME/.config/gh` instead and passed the alias through. Every
/// command is refused, as for any configuration that cannot be read.
#[test]
fn a_gh_config_dir_that_is_not_utf8_refuses_every_command() {
    use std::os::unix::ffi::OsStrExt;
    let sb = Sandbox::new("alias-nonutf8", FAST);
    let dir = sb.path("").join(std::ffi::OsStr::from_bytes(b"cfg-\xff"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.yml"), "aliases:\n  up: run watch 99\n").unwrap();
    let o = sb.cmd(&["up"]).env("GH_CONFIG_DIR", &dir).output().unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("`GH_CONFIG_DIR` is not UTF-8"),
        "{}",
        stderr(&o)
    );
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
    let o = sb
        .cmd(&["pr", "view", "1"])
        .env("GH_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// An installed extension runs instead of an alias of the same name, as in gh; before, gh-paced
/// refused the call (exit 64). An entry that can make gh register no extension keeps it refused.
#[test]
fn an_extension_runs_instead_of_an_alias_of_its_name() {
    let sb = Sandbox::new("alias-ext", FAST);
    let exts = sb.path("home/.local/share/gh/extensions");
    std::fs::create_dir_all(exts.join("gh-myext")).unwrap();
    write_gh_config(&sb, "aliases:\n  myext: run watch 99\n");
    let o = sb.run(&["myext", "x"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let starts = sb.starts();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "myext x");
    std::fs::write(exts.join("gh-other"), "").unwrap();
    let o = sb.run(&["myext", "x"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.starts());
}

/// A refused alias's expansion can hold a body; the refusal names the alias and keeps the
/// expansion out of the audit log and the banner.
#[test]
fn a_refused_alias_keeps_its_expansion_out_of_the_records() {
    let sb = Sandbox::new("alias-leak", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  post: issue comment $1 --body CANARY_PRIVATE_BODY\n",
    );
    let o = sb.run(&["post"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(stderr(&o).contains("the alias `post`"), "{}", stderr(&o));
    assert!(
        !stderr(&o).contains("CANARY_PRIVATE_BODY"),
        "{}",
        stderr(&o)
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("gh alias:"), "{audit}");
    assert!(!audit.contains("CANARY_PRIVATE_BODY"), "{audit}");
    assert!(sb.starts().is_empty(), "gh ran: {:?}", sb.starts());
}

/// An editor script at a path with a space in it, so the quoting gh-paced adds is exercised. It
/// checks its own argument and replaces the file gh gave it with `$FAKE_EDITOR_TEXT`.
fn fake_editor(sb: &Sandbox) -> String {
    let path = sb.path("my editor");
    write_executable(
        &path,
        b"#!/bin/bash\n[ \"$1\" = -x ] || exit 9\ncat \"$FAKE_EDITOR_TEXT\" > \"$2\"\n",
    );
    format!("'{}' -x", path.display())
}

fn editor_line(sb: &Sandbox) -> String {
    sb.log()
        .into_iter()
        .rev()
        .find(|(_, ev, _)| ev == "editor")
        .map(|(_, _, a)| a)
        .unwrap_or_default()
}

/// gh composes the body of an interactive `issue create` (and the commit message of an
/// interactive `pr merge`) in an editor, where no argument shows it. gh-paced makes gh open the
/// editor through `gh-paced --edit-guard`, which runs the user's editor and then checks the text.
#[test]
fn text_written_in_the_editor_is_checked() {
    let sb = Sandbox::new("editor-guard", FAST);
    let editor = fake_editor(&sb);
    let edit_file = sb.path("gh-edit.md").display().to_string();
    let text_file = sb.path("text.md").display().to_string();
    let run = |args: &[&str], text: &str, extra: &[(&str, &str)]| -> Output {
        std::fs::write(&text_file, text).unwrap();
        let mut env = vec![
            ("EDITOR", editor.as_str()),
            ("FAKE_GH_EDIT", edit_file.as_str()),
            ("FAKE_EDITOR_TEXT", text_file.as_str()),
        ];
        env.extend_from_slice(extra);
        sb.run(args, &env)
    };
    // 20 KB of prose: the guard refuses it, gh stops, and the text is kept.
    let big = "word ".repeat(4000);
    let o = run(&["issue", "create", "-t", "title"], &big, &[]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(
        err.contains(
            "GH-PACED REFUSED [test] content guard: write body is 20005 bytes across 1 \
             source(s) (including 5 bytes given on the command line)"
        ),
        "{err}"
    );
    assert!(
        sb.log()
            .iter()
            .any(|(_, ev, a)| ev == "editor-failed" && a == "65"),
        "{err}"
    );
    let kept = err
        .lines()
        .find_map(|l| l.split("your text is kept in ").nth(1))
        .expect("kept path");
    assert_eq!(std::fs::read_to_string(kept.trim()).unwrap(), big);
    assert!(
        editor_line(&sb).contains("--edit-guard 'test'"),
        "{}",
        editor_line(&sb)
    );
    // A base64 run is refused the same way.
    let o = run(
        &["pr", "merge", "1"],
        &format!("Merge it\n\n{}\n", "QUJD".repeat(500)),
        &[],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("base64-looking run of 2000"),
        "{}",
        stderr(&o)
    );
    // A short note passes, exactly as the editor wrote it.
    let note = "Fix the flaky retry loop.\n\nSee the log on the host.\n";
    let o = run(&["issue", "create", "-t", "title"], note, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read_to_string(&edit_file).unwrap(), note);
    let edited: Vec<_> = sb
        .log()
        .into_iter()
        .filter(|(_, ev, _)| ev == "edited")
        .collect();
    assert_eq!(edited.len(), 1, "{edited:?}");
    assert_eq!(edited[0].2, note.len().to_string());
    // The editor text and the arguments share one allowance. An 8,000-byte body passes after a
    // 5-byte title, but a 200-byte title on the same call pushes the total over 8,192.
    let body = "word ".repeat(1600);
    let o = run(&["issue", "create", "-t", "title"], &body, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let title = "word ".repeat(40);
    let o = run(&["issue", "create", "-t", &title], &body, &[]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(
        err.contains(
            "write body is 8200 bytes across 1 source(s) (including 200 bytes given on the \
             command line), over the 8192-byte limit"
        ),
        "{err}"
    );
    // The wrapper sets the allowance variable for its child itself, replacing a caller's value.
    let o = run(
        &["issue", "create", "-t", "title"],
        note,
        &[("GH_PACED_BODY_BYTES_USED", "lots")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // The guard itself refuses a value that is not a byte count rather than counting it as 0.
    std::fs::write(&edit_file, note).unwrap();
    let o = Command::new(BIN)
        .env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .env("GH_PACED_EDITOR", "true")
        .env("GH_PACED_BODY_BYTES_USED", "lots")
        .args(["--edit-guard", "test", edit_file.as_str()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("GH_PACED_BODY_BYTES_USED=\"lots\" is not a byte count"),
        "{}",
        stderr(&o)
    );
    // A GH_EDITOR the caller set is the editor the guard runs.
    let o = run(
        &["issue", "create", "-t", "title"],
        note,
        &[("EDITOR", "false"), ("GH_EDITOR", editor.as_str())],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // Reads get no guard, and neither does a write under GH_PACED_ALLOW_LARGE_BODY=1.
    let o = run(&["pr", "view", "1"], note, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(editor_line(&sb), editor);
    let o = run(
        &["issue", "create", "-t", "title"],
        &big,
        &[("GH_PACED_ALLOW_LARGE_BODY", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(editor_line(&sb), editor);
}

/// A pseudo-terminal `(master, slave)`; the slave as stdin makes gh-paced see a terminal.
fn pty_pair() -> (std::fs::File, std::fs::File) {
    use std::os::unix::io::FromRawFd;
    // SAFETY: standard pty allocation; each descriptor is checked and then owned by a File.
    unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(m >= 0);
        let master = std::fs::File::from_raw_fd(m);
        assert_eq!(libc::grantpt(m), 0);
        assert_eq!(libc::unlockpt(m), 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(libc::ptsname_r(m, name.as_mut_ptr(), name.len()), 0);
        let s = libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        );
        assert!(s >= 0);
        (master, std::fs::File::from_raw_fd(s))
    }
}

/// On a terminal, a bare `gh issue create` or `gh pr merge` prompts and opens the editor. These
/// run, with the editor guard installed; `gh pr create` still does not, since gh can submit a
/// body composed from commit messages without opening the editor.
#[test]
fn interactive_issue_create_and_pr_merge_run_on_a_terminal() {
    let sb = Sandbox::new("interactive", FAST);
    let editor = fake_editor(&sb);
    let text_file = sb.path("text.md");
    std::fs::write(&text_file, "A short body.\n").unwrap();
    let run = |args: &[&str]| -> Output {
        let (_master, slave) = pty_pair();
        sb.cmd(args)
            .env("EDITOR", &editor)
            .env("FAKE_GH_EDIT", sb.path("gh-edit.md"))
            .env("FAKE_EDITOR_TEXT", &text_file)
            .stdin(Stdio::from(slave))
            .output()
            .unwrap()
    };
    let o = run(&["issue", "create"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        editor_line(&sb).contains("--edit-guard"),
        "{}",
        editor_line(&sb)
    );
    let o = run(&["pr", "merge", "1"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = run(&["pr", "create"]);
    assert_eq!(o.status.code(), Some(65), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("composed from commit messages"),
        "{}",
        stderr(&o)
    );
    let starts: Vec<String> = sb.starts().into_iter().map(|(_, a)| a).collect();
    assert_eq!(starts, vec!["issue create", "pr merge 1"]);
}

/// Run `pr list` while a helper gh started keeps gh's stderr after gh exits. Stderr goes to a
/// file, so gh-paced's own exit is timed apart from the helper. Returns gh-paced's exit status,
/// the time it exited, the helper's first write time (from the log), and the complete stderr
/// once the helper has finished.
fn run_with_late_helper(
    sb: &Sandbox,
    quiet: &str,
    lines: &str,
    text: &str,
) -> (std::process::ExitStatus, f64, f64, String) {
    let epoch = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    };
    let err_path = sb.path("stderr.txt");
    let mut c = sb.cmd(&["pr", "list"]);
    c.env("FAKE_GH_LATE_ERR", quiet)
        .env("FAKE_GH_LATE_LINES", lines)
        .env("FAKE_GH_LATE_TEXT", text)
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&err_path).unwrap());
    if quiet == "go" {
        c.env("FAKE_GH_LATE_GO", sb.path("late-go"));
    }
    let status = c.status().unwrap();
    let exited = epoch();
    // The helper writes only once gh-paced has exited, so the order
    // asserted below is causal rather than a race between an idle
    // cutoff and a fixed quiet spell on a hot machine.
    if quiet == "go" {
        std::fs::write(sb.path("late-go"), "").unwrap();
    }
    wait_for_log(sb, "helper-end");
    // The drainer still has to deliver what the helper wrote, so the
    // last line standing in the caller's file is the event. A fixed
    // 300 ms after a log line from inside the helper asked a hot host
    // to schedule the drainer inside it.
    wait_for_file_text(&err_path, &format!("helper line {lines} "));
    let first_write = sb
        .log()
        .into_iter()
        .find(|(_, ev, _)| ev == "helper-write")
        .map_or(f64::NAN, |(t, _, _)| t);
    let err = std::fs::read_to_string(&err_path).unwrap();
    (status, exited, first_write, err)
}

/// Every helper line arrives once, in order.
fn assert_lines_in_order(err: &str, lines: usize) {
    let mut at = 0;
    for i in 1..=lines {
        let line = format!("helper line {i} ");
        assert_eq!(err.matches(&line).count(), 1, "line {i}: {err}");
        let pos = err.find(&line).unwrap();
        assert!(pos >= at, "line {i} out of order: {err}");
        at = pos;
    }
}

/// A process gh started that stays quiet for longer than gh-paced's idle cutoff and then writes
/// to stderr still reaches the caller, and the pushback in what it writes is recorded; gh-paced
/// itself exits without waiting for that process.
#[test]
fn late_output_after_a_quiet_spell_is_delivered_and_scanned() {
    let sb = Sandbox::new("late-quiet", FAST);
    let (status, exited, first_write, err) = run_with_late_helper(
        &sb,
        "go",
        "4",
        "HTTP 403: You have exceeded a secondary rate limit",
    );
    assert_eq!(status.code(), Some(0), "{err}");
    assert!(
        exited < first_write,
        "gh-paced exited {} s after the helper's first write",
        exited - first_write
    );
    assert_lines_in_order(&err, 4);
    assert!(!err.contains("GH-PACED WARNING"), "{err}");
    wait_for_file_text(&sb.path("state/test.cooldown"), "secondary");
    let cd: serde_json::Value = std::fs::read_to_string(sb.path("state/test.cooldown"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let reason = cd["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("secondary"),
        "no cooldown from the late output: {cd}\n{err}"
    );
    assert_eq!(cd["command"], "pr list", "{cd}");
    let next = sb.run(&["pr", "view", "1"], &[("GH_PACED_MAX_WAIT", "5")]);
    assert_eq!(next.status.code(), Some(75), "{}", stderr(&next));
    assert!(stderr(&next).contains("cooldown"), "{}", stderr(&next));
}

/// A process gh started that keeps writing past gh-paced's elapsed cutoff loses nothing.
#[test]
fn late_output_past_the_elapsed_cutoff_is_delivered() {
    let sb = Sandbox::new("late-steady", FAST);
    let (status, _, _, err) = run_with_late_helper(&sb, "0", "16", "steady");
    assert_eq!(status.code(), Some(0), "{err}");
    assert_lines_in_order(&err, 16);
    assert!(!err.contains("GH-PACED WARNING"), "{err}");
}

/// Whether the sandbox's account has a cooldown recorded, in either place it is kept.
fn has_cooldown(sb: &Sandbox) -> bool {
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sb.path("state/test.json")).unwrap())
            .unwrap();
    !state["cooldown"].is_null() || sb.path("state/test.cooldown").exists()
}

/// #592 gh-paced-permission-403: the reported incident, replayed with gh's real output for an
/// endpoint that needs admin rights. A permission denial passes gh's output and status through,
/// says it was not a rate limit, and starts no cooldown, so the git credential helper and every
/// other call keep working; it is audited as `forbidden`. With `--include` (headers on stdout,
/// no rate-limit signal in them) it is the same.
#[test]
fn a_permission_403_starts_no_cooldown() {
    let body = r#"{"message":"Must have push access to repository.","documentation_url":"https://docs.github.com/rest/metrics/traffic","status":"403"}"#;
    let headed = format!(
        "HTTP/2.0 403 Forbidden\r\nX-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 4987\r\n\r\n{body}"
    );
    for (name, args, out) in [
        (
            "perm",
            &["api", "repos/o/r/traffic/views"][..],
            body.to_string(),
        ),
        (
            "perm-i",
            &["api", "-i", "repos/o/r/traffic/views"][..],
            headed,
        ),
    ] {
        let sb = Sandbox::new(name, FAST);
        let o = sb.run(
            args,
            &[
                ("FAKE_GH_STDOUT", out.as_str()),
                (
                    "FAKE_GH_STDERR",
                    "gh: Must have push access to repository. (HTTP 403)",
                ),
                ("FAKE_GH_EXIT", "1"),
            ],
        );
        let err = stderr(&o);
        assert_eq!(o.status.code(), Some(1), "{name}: {err}");
        assert!(stdout(&o).contains("Must have push access"), "{name}");
        assert!(err.contains("GH-PACED FORBIDDEN [test]"), "{name}: {err}");
        assert!(
            err.contains("a permission denial, not a rate limit"),
            "{name}: {err}"
        );
        assert!(err.contains("no cooldown was started"), "{name}: {err}");
        assert!(!err.contains("PUSHBACK"), "{name}: {err}");
        // No cooldown recorded and the next calls running are the
        // proof it didn't back off.
        assert!(!has_cooldown(&sb), "{name}: a cooldown was recorded");
        let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
        assert!(audit.contains(r#""event":"forbidden""#), "{name}: {audit}");
        assert!(audit.contains("permission denied"), "{name}: {audit}");
        for next in [
            &["auth", "git-credential", "get"][..],
            &["api", "repos/o/r"],
        ] {
            let o = sb.run(next, &[]);
            assert_eq!(o.status.code(), Some(0), "{name} {next:?}: {}", stderr(&o));
        }
        assert_eq!(sb.starts().len(), 3, "{name}: {:?}", sb.log());
    }
}

/// #592: a 403 with no rate-limit signal and no permission wording holds only its own call for
/// `unknown_403_backoff_secs` (1 s here), starts no cooldown, and leaves git working; a
/// GIT_CREDENTIAL call never waits.
#[test]
fn an_unknown_403_backs_off_only_its_own_call() {
    let config = r#"{"write": {"per_minute": 60, "burst": 1, "per_hour": 30, "max_in_flight": 1},
                     "read": {"per_minute": 60, "burst": 10, "per_hour": 500},
                     "unknown_403_backoff_secs": 1}"#;
    let sb = Sandbox::new("unknown-403", config);
    let o = sb.run(
        &["api", "repos/o/r/pages"],
        &[("FAKE_GH_STDERR", "gh: HTTP 403"), ("FAKE_GH_EXIT", "1")],
    );
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("GH-PACED FORBIDDEN [test]"), "{err}");
    assert!(err.contains("no reason gh-paced recognises"), "{err}");
    // The computed wait in the message is the backoff proof.
    assert!(err.contains("this call alone waits 1 s"), "{err}");
    assert!(!has_cooldown(&sb));
    let o = sb.run(
        &["auth", "git-credential", "get"],
        &[("FAKE_GH_STDERR", "gh: HTTP 403")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("this call returns at once"),
        "{}",
        stderr(&o)
    );
    // "returns at once" above is gh-paced's own reading; timing a
    // process start-up against one second measured the machine.
    assert!(!has_cooldown(&sb));
    assert_eq!(sb.starts().len(), 2, "{:?}", sb.log());
}

/// #592: a primary rate limit reported as a 403 still starts the host-wide cooldown, even with
/// permission-sounding text beside it, and the credential helper is then refused.
#[test]
fn a_rate_limit_403_still_starts_a_cooldown() {
    let sb = Sandbox::new("limit-403", FAST);
    let o = sb.run(
        &["api", "repos/o/r/issues"],
        &[
            (
                "FAKE_GH_STDERR",
                "gh: API rate limit exceeded for user ID 1. Not Found (HTTP 403)",
            ),
            ("FAKE_GH_EXIT", "1"),
        ],
    );
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("GH-PACED PUSHBACK [test]"), "{err}");
    assert!(!err.contains("FORBIDDEN"), "{err}");
    assert!(has_cooldown(&sb));
    let o = sb.run(&["auth", "git-credential", "get"], &[]);
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.log());
}

/// #592: a request GitHub serves only to administrators is refused before gh runs (exit 64),
/// naming the override, and runs with `GH_PACED_ALLOW_ADMIN_API=1`.
#[test]
fn an_admin_only_endpoint_is_refused_before_github() {
    let sb = Sandbox::new("admin-only", FAST);
    let o = sb.run(&["api", "repos/o/r/actions/permissions"], &[]);
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(64), "{err}");
    assert!(err.contains("Actions permissions"), "{err}");
    assert!(err.contains("GH_PACED_ALLOW_ADMIN_API=1"), "{err}");
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    let o = sb.run(
        &["api", "repos/o/r/actions/permissions"],
        &[("GH_PACED_ALLOW_ADMIN_API", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "{:?}", sb.log());
    assert!(!has_cooldown(&sb));
}

/// #592: the unknown-403 wait holds only a call that failed, is capped by GH_PACED_MAX_WAIT,
/// and ends when the caller sends a signal, which gh-paced then dies by. The wait is the
/// longest the configuration allows, because the signal has to land inside it: thirty seconds
/// was a window this test had chosen for itself, and three hundred is the same question with
/// the host left out of it.
#[test]
fn the_unknown_403_wait_is_bounded_and_interruptible() {
    let config = r#"{"read": {"per_minute": 60, "burst": 10, "per_hour": 500},
                     "unknown_403_backoff_secs": 300}"#;
    let sb = Sandbox::new("unknown-403-bounds", config);
    let unknown = ("FAKE_GH_STDERR", "gh: HTTP 403");
    // gh succeeded despite the 403 text: no wait, and the message
    // says so.
    let o = sb.run(&["api", "repos/o/r"], &[unknown]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("this call returns at once"),
        "{}",
        stderr(&o)
    );
    // GH_PACED_MAX_WAIT caps it, and the computed wait says by how much.
    let o = sb.run(
        &["api", "repos/o/r"],
        &[unknown, ("FAKE_GH_EXIT", "1"), ("GH_PACED_MAX_WAIT", "1")],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("this call alone waits 1 s"),
        "{}",
        stderr(&o)
    );

    // A TERM during the 300 s wait ends it, and gh-paced dies by TERM.
    let mut c = sb.cmd(&["api", "repos/o/r"]);
    c.env(unknown.0, unknown.1)
        .env("FAKE_GH_EXIT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let mut err = child.stderr.take().unwrap();
    // The banner is flushed before the wait begins.
    let mut seen = String::new();
    let mut buf = [0u8; 4096];
    while !seen.contains("this call alone waits 300 s") {
        let n = std::io::Read::read(&mut err, &mut buf).unwrap();
        assert!(n > 0, "stderr ended early: {seen}");
        seen.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    // SAFETY: signalling the child this test spawned.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
    // Dying by TERM is the proof the wait was cut short: a wait that
    // ran out would have answered with gh's exit instead.
    assert!(!has_cooldown(&sb));
}

/// #1476 gh-paced-admin-allowlist: end-to-end checks against the fake gh.
/// No network: every call goes to the sandbox fake, and refusals must not reach it.
fn write_allow(sb: &Sandbox, name: &str, contents: &str, mode: u32) -> String {
    let path = sb.path(name);
    std::fs::write(&path, contents).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path.display().to_string()
}

const ALLOWLIST: &str = "PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit\nPOST repos/OWNER/REPO/rulesets\nPUT repos/OWNER/REPO/rulesets/{id}\nDELETE repos/OWNER/REPO/rulesets/{id}\n";

#[test]
fn admin_allowlist_admits_exact_patch_and_logs_it() {
    let sb = Sandbox::new("allow-ok", FAST);
    let allow = write_allow(&sb, "admin-allow", ALLOWLIST, 0o600);
    let o = sb.run(
        &[
            "api",
            "-X",
            "PATCH",
            "repos/OWNER/REPO",
            "-f",
            "default_branch=main",
        ],
        &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(sb.starts().len(), 1, "fake gh log: {:?}", sb.log());
    assert!(
        stderr(&o).contains("GH-PACED ADMIN-ALLOW"),
        "{}",
        stderr(&o)
    );
    assert!(
        stderr(&o).contains("PATCH repos/OWNER/REPO"),
        "{}",
        stderr(&o)
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("\"admin-allow\""), "{audit}");
    assert!(audit.contains("default_branch"), "{audit}");
}

#[test]
fn admin_allowlist_refuses_extra_field_and_nonlisted_paths() {
    let sb = Sandbox::new("allow-refuse", FAST);
    let allow = write_allow(&sb, "admin-allow", ALLOWLIST, 0o644);
    // Extra body field: refused before gh runs.
    let o = sb.run(
        &[
            "api",
            "-X",
            "PATCH",
            "repos/OWNER/REPO",
            "-f",
            "default_branch=main",
            "-f",
            "description=x",
        ],
        &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(stderr(&o).contains("description"), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh must not run: {:?}", sb.log());
    // Non-listed admin paths stay refused, including a path that only extends a
    // listed one (a prefix matcher would wrongly admit the last case).
    for args in [
        vec!["api", "-X", "DELETE", "repos/OWNER/REPO"],
        vec![
            "api",
            "-X",
            "PUT",
            "repos/OWNER/REPO/branches/main/protection",
            "-f",
            "required_status_checks=null",
        ],
        vec![
            "api",
            "-X",
            "POST",
            "repos/OWNER/REPO/rulesets/9",
            "-f",
            "name=x",
        ],
    ] {
        let o = sb.run(&args, &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)]);
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("GH_PACED_ALLOW_ADMIN_API=1"),
            "{}",
            stderr(&o)
        );
    }
    assert!(sb.starts().is_empty(), "gh must not run: {:?}", sb.log());
}

#[test]
fn admin_allowlist_ruleset_id_and_flag_form() {
    let sb = Sandbox::new("allow-ruleset", FAST);
    let allow = write_allow(&sb, "admin-allow", ALLOWLIST, 0o600);
    let o = sb.run(
        &[
            "api",
            "-X",
            "PUT",
            "repos/OWNER/REPO/rulesets/42",
            "-f",
            "name=x",
        ],
        &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // The --admin-allow-file flag selects the same file.
    let mut c = Command::new(BIN);
    c.env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_REAL_GH", sb.path("gh"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .env("FAKE_GH_LOG", sb.path("gh.log"))
        .args(["--account", "test", "--admin-allow-file", &allow, "--"])
        .args(["api", "-X", "DELETE", "repos/OWNER/REPO/rulesets/7"])
        .stdin(Stdio::null());
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

#[test]
fn admin_allowlist_malformed_or_world_writable_is_refused() {
    let sb = Sandbox::new("allow-bad", FAST);
    let patch = [
        "api",
        "-X",
        "PATCH",
        "repos/OWNER/REPO",
        "-f",
        "default_branch=main",
    ];
    // Malformed contents.
    let bad = write_allow(
        &sb,
        "admin-allow-bad",
        "PATCH repos/OWNER/REPO bogus=1\n",
        0o600,
    );
    let o = sb.run(&patch, &[("GH_PACED_ADMIN_ALLOW_FILE", &bad)]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    // World-writable file.
    let ww = write_allow(&sb, "admin-allow-ww", ALLOWLIST, 0o666);
    let o = sb.run(&patch, &[("GH_PACED_ADMIN_ALLOW_FILE", &ww)]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "gh must not run: {:?}", sb.log());
    // A non-admin call is unaffected by the bad file.
    let o = sb.run(&["pr", "view", "5"], &[("GH_PACED_ADMIN_ALLOW_FILE", &bad)]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

#[test]
fn admin_allow_env_override_unchanged_without_allowlist() {
    let sb = Sandbox::new("allow-env", FAST);
    // Without any allowlist the PATCH is refused; with the boolean it passes.
    let o = sb.run(
        &["api", "-X", "PATCH", "repos/OWNER/REPO", "-f", "anything=1"],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    let o = sb.run(
        &["api", "-X", "PATCH", "repos/OWNER/REPO", "-f", "anything=1"],
        &[("GH_PACED_ALLOW_ADMIN_API", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        !stderr(&o).contains("GH-PACED ADMIN-ALLOW"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn admin_allowlist_input_json_fields_are_checked() {
    let sb = Sandbox::new("allow-input", FAST);
    let allow = write_allow(&sb, "admin-allow", ALLOWLIST, 0o600);
    let good = sb.path("good.json");
    std::fs::write(&good, r#"{"default_branch":"main"}"#).unwrap();
    let good_s = good.display().to_string();
    let o = sb.run(
        &["api", "-X", "PATCH", "repos/OWNER/REPO", "--input", &good_s],
        &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let bad = sb.path("bad.json");
    std::fs::write(&bad, r#"{"default_branch":"main","description":"x"}"#).unwrap();
    let bad_s = bad.display().to_string();
    let o = sb.run(
        &["api", "-X", "PATCH", "repos/OWNER/REPO", "--input", &bad_s],
        &[("GH_PACED_ADMIN_ALLOW_FILE", &allow)],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(stderr(&o).contains("description"), "{}", stderr(&o));
}

/// The identity proof, end to end over the fake gh. The fake's log is the
/// evidence for ordering, because a proof placed after admission would show
/// the rate-limit refresh first — and that refresh is an API call, so it
/// would already have run as whoever the ambient environment named.
#[test]
fn identity_is_proved_locally_before_any_api_call() {
    let sb = Sandbox::new("identity-order", FAST);
    let o = sb.run(
        &["pr", "view", "5"],
        &[
            ("FAKE_GH_LOG_ENV", "1"),
            ("GH_TOKEN", "ambient-github"),
            ("GITHUB_TOKEN", "ambient-github-2"),
            ("GH_ENTERPRISE_TOKEN", "ambient-enterprise"),
            ("GITHUB_ENTERPRISE_TOKEN", "ambient-enterprise-2"),
            ("GH_HOST", "ghe.example.invalid"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let events: Vec<String> = sb.log().into_iter().map(|(_, ev, _)| ev).collect();
    assert_eq!(
        events,
        ["identity", "env", "rate_limit", "env", "start", "end"],
        "{:?}",
        sb.log()
    );
    let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(
        text.contains(
            "identity auth token --no-refresh --hostname ghe.example.invalid --user test \
             GH_TOKEN=<unset> GITHUB_TOKEN=<unset> GH_ENTERPRISE_TOKEN=<unset> \
             GITHUB_ENTERPRISE_TOKEN=<unset>"
        ),
        "{text}"
    );
    // Both the refresh and the call get the stored token in the variable
    // this host uses, a fake for the other family, and nothing ambient.
    assert_eq!(
        text.matches(
            "GH_HOST=ghe.example.invalid GH_TOKEN=gh-paced-no-credential-for-another-host \
             GITHUB_TOKEN=<unset> GH_ENTERPRISE_TOKEN=stored-token-test \
             GITHUB_ENTERPRISE_TOKEN=<unset>"
        )
        .count(),
        2,
        "{text}"
    );
    assert!(!text.contains("ambient-"), "{text}");
    // The token rides only in the child's environment.
    for name in ["state/test.json", "state/test.audit.jsonl"] {
        let kept = std::fs::read_to_string(sb.path(name)).unwrap_or_default();
        assert!(!kept.contains("stored-token-test"), "{name}: {kept}");
    }
    assert!(!stderr(&o).contains("stored-token-test"));
}

#[test]
fn a_missing_login_refuses_without_charging_or_calling_github() {
    let sb = Sandbox::new("identity-missing", FAST);
    let o = sb.run(
        &["pr", "view", "5"],
        &[("FAKE_GH_NO_LOGIN", "1"), ("GH_TOKEN", "ambient-github")],
    );
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains("no usable stored login for test on github.com"),
        "{err}"
    );
    assert!(err.contains("didn't ask GitHub who either one is"), "{err}");
    assert!(!err.contains("ambient-github"), "{err}");
    let events: Vec<String> = sb.log().into_iter().map(|(_, ev, _)| ev).collect();
    assert_eq!(events, ["identity"], "{:?}", sb.log());
    // A usage refusal needs no identity at all, so a watch stays 64 here.
    let o = sb.run(&["run", "watch", "1"], &[("FAKE_GH_NO_LOGIN", "1")]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    // And a local call doesn't need a login.
    let o = sb.run(
        &["--version"],
        &[
            ("FAKE_GH_NO_LOGIN", "1"),
            ("FAKE_GH_STDOUT", "gh version 9.9.9"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "gh version 9.9.9\n");
}

#[test]
fn another_host_or_account_refuses_before_the_identity_read() {
    let sb = Sandbox::new("identity-target", FAST);
    let lines: &[&[&str]] = &[
        &["pr", "view", "5", "--repo", "ghe.example.invalid/o/r"],
        &["-R", "ghe.example.invalid/o/r", "pr", "view", "5"],
        &["api", "--hostname", "ghe.example.invalid", "repos/o/r"],
        &["api", "https://ghe.example.invalid/api/v3/repos/o/r"],
        &["api", "--token", "x", "repos/o/r"],
        &[
            "attestation",
            "download",
            "--hostname",
            "ghe.example.invalid",
        ],
        &["auth", "status", "--hostname", "ghe.example.invalid"],
        &["auth", "token", "--no-refresh", "--user", "someone-else"],
        &["auth", "switch", "--user", "someone-else"],
        &["auth", "login"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    let o = sb.run(
        &["pr", "view", "5"],
        &[("GH_REPO", "ghe.example.invalid/o/r")],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    // The configured host in any of its spellings still runs, the api host
    // included.
    for line in [
        &["pr", "view", "5", "--repo", "GitHub.com./o/r"][..],
        &["api", "https://api.github.com/repos/o/r"][..],
        &["api", "--hostname", "github.com", "repos/o/r"][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// The spellings a cold review found gh accepting while the wrapper read
/// something narrower. A fake gh can't catch a wrong model of real gh on
/// its own, so each line here is one the installed gh was checked against
/// first, with a fake store and a local proxy: no request left that host,
/// and none leaves this test either.
#[test]
fn every_spelling_gh_accepts_names_its_host() {
    let sb = Sandbox::new("identity-spelling", FAST);
    let lines: &[&[&str]] = &[
        &["pr", "list", "--repo", "https://other.example.invalid/o/r"],
        &[
            "pr",
            "list",
            "--repo",
            "https://other.example.invalid/o/r.git",
        ],
        &["pr", "list", "--repo", "git@other.example.invalid:o/r.git"],
        &[
            "pr",
            "list",
            "--repo",
            "ssh://git@other.example.invalid/o/r.git",
        ],
        &["api", "HTTPS://other.example.invalid/repos/o/r"],
        &["api", "http://api.github.com/repos/o/r"],
        &["api", "HtTp://api.github.com/repos/o/r"],
        &["api", "-H", "Authorization: Bearer [REDACTED]", "repos/o/r"],
        &["api", "--header=Cookie: a=b", "repos/o/r"],
        &["auth", "setup-git", "--hostname", "ghe.example.invalid"],
        &["auth", "setup-git"],
        &["config", "set", "user", "other", "--host", "github.com"],
        &[
            "config",
            "set",
            "oauth_token",
            "audited-secret",
            "--host",
            "github.com",
        ],
        &["config", "set", "users", "X", "--host", "github.com"],
        // A same-family positional URL is the one the placeholder can't
        // cover, because GH_TOKEN serves github.com and a ghe.com tenant
        // alike and it holds the real token.
        &["pr", "view", "https://tenant.ghe.com/o/r/pull/1"],
        &[
            "issue",
            "view",
            "https://other.example.invalid/o/r/issues/1",
        ],
        &["repo", "view", "other.example.invalid/o/r"],
        &["repo", "clone", "git@other.example.invalid:o/r.git"],
        &[
            "project",
            "item-add",
            "1",
            "--url",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &["auth", "status", "--active=false"],
        &["auth", "status", "-a", "--active=false"],
        &["auth", "status", "--bogus"],
        &["auth", "token", "--no-refresh", "--user", "TEST"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(!stderr(&o).contains("audited-secret"), "{line:?}");
    }
    let o = sb.run(
        &["pr", "list"],
        &[("GH_REPO", "https://other.example.invalid/o/r")],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    // A refused config value doesn't reach the audit record either.
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("audited-secret"), "{audit}");

    // Text that happens to be a URL isn't a target, and the configured host
    // still runs in every spelling.
    let sb = Sandbox::new("identity-spelling-ok", FAST);
    for line in [
        &["api", "--allow-escape-sequences", "repos/o/r"][..],
        &["api", "https://api.github.com:443/repos/o/r"][..],
        &["pr", "view", "https://github.com/o/r/pull/1"][..],
        &["search", "issues", "https://other.example.invalid/o/r"][..],
        &["repo", "view", "o/r"][..],
        &[
            "config",
            "set",
            "git_protocol",
            "ssh",
            "--host",
            "github.com",
        ][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    let o = sb.run(
        &[
            "issue",
            "comment",
            "5",
            "--body",
            "see https://other.example.invalid/o/r",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "body text: {}", stderr(&o));
}

/// What a light review of the first fix found, each line checked against
/// the installed gh 2.104 behind a local proxy before it stood here. The
/// command tree was still gh 2.97's, so `issue artifact` was opaque and
/// the wrapper returned before it judged even `--repo`; `config get`
/// printed the active login's token; and the body scan's tables didn't
/// know most value flags on read commands, so a refusal depended on how
/// the caller spelled a flag rather than on what the flag means.
#[test]
fn a_newer_gh_a_config_read_and_a_flag_spelling_dont_move_the_identity() {
    let sb = Sandbox::new("identity-delta", FAST);
    let lines: &[&[&str]] = &[
        // The artifact group, in every shape that names an issue or an
        // artifact. Real gh connected to the tenant for the first two.
        &[
            "issue",
            "artifact",
            "view",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/2",
        ],
        &[
            "issue",
            "artifact",
            "list",
            "1",
            "--repo",
            "https://tenant.ghe.com/o/r",
        ],
        &[
            "issue",
            "artifact",
            "create",
            "https://tenant.ghe.com/o/r/issues/1",
            "notes.md",
        ],
        &[
            "issue",
            "artifact",
            "download",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/2",
        ],
        &[
            "issue",
            "artifact",
            "edit",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/2",
        ],
        &[
            "issue",
            "artifact",
            "delete",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/2",
            "--yes",
        ],
        // A command nobody modelled still carries a readable `--repo`.
        &[
            "issue",
            "publish",
            "1",
            "--repo",
            "https://tenant.ghe.com/o/r",
        ],
        &[
            "extension",
            "exec",
            "x",
            "--repo=https://tenant.ghe.com/o/r",
        ],
        &["copilot", "-R", "tenant.ghe.com/o/r"],
        // The reading half of the config pair.
        &["config", "get", "oauth_token", "--host", "github.com"],
        &["config", "get", "refresh_token", "--host", "github.com"],
        // Target flags in the spelling that used to run, the space form
        // beside it, and a relationship list holding a URL.
        &[
            "project",
            "item-add",
            "1",
            "--owner",
            "o",
            "--url=https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "project",
            "item-edit",
            "1",
            "--url",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "b",
            "--parent=https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "b",
            "--parent",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "close",
            "1",
            "--duplicate-of=https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-sub-issue=https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-blocked-by=200,https://tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--remove-blocking",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
        // Repository flags, attached shorthands included.
        &["repo", "sync", "-shttps://tenant.ghe.com/o/r"],
        &["repo", "create", "x", "-p", "https://tenant.ghe.com/o/r"],
        &[
            "issue",
            "develop",
            "1",
            "--branch-repo=https://tenant.ghe.com/o/r",
        ],
        // A boolean that shares its name with a value flag elsewhere must
        // not swallow the positional after it, and neither may a flag
        // nobody named.
        &["repo", "edit", "--template", "https://tenant.ghe.com/o/r"],
        &["repo", "fork", "--remote", "https://tenant.ghe.com/o/r"],
        &[
            "pr",
            "review",
            "--comment",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &["pr", "view", "--bogus", "https://tenant.ghe.com/o/r/pull/1"],
        &[
            "issue",
            "develop",
            "-l",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // Text and data that happen to hold a URL run, in every spelling. A
    // fresh sandbox each, so the write budget isn't what this waits on.
    let allowed: &[&[&str]] = &[
        // An external tracker's template is the whole point of an
        // autolink, and a link is what an artifact create attaches.
        &[
            "repo",
            "autolink",
            "create",
            "JIRA-",
            "https://jira.example.invalid/browse/JIRA-<num>",
            "--repo",
            "o/r",
        ],
        &[
            "issue",
            "artifact",
            "create",
            "1",
            "https://docs.example.invalid/runbook",
            "--repo",
            "o/r",
        ],
        &[
            "issue",
            "artifact",
            "create",
            "https://github.com/o/r/issues/1",
            "https://docs.example.invalid/runbook",
        ],
        &[
            "issue",
            "artifact",
            "view",
            "https://github.com/o/r/issues/1/artifacts/2",
        ],
        &["pr", "list", "--search", "https://tenant.ghe.com/x"],
        &["pr", "list", "-S", "https://tenant.ghe.com/x"],
        &["pr", "list", "--search=https://tenant.ghe.com/x"],
        &["issue", "list", "--label", "https://tenant.ghe.com/x"],
        &["issue", "list", "-l", "https://tenant.ghe.com/x"],
        &[
            "project",
            "item-edit",
            "--id",
            "x",
            "--text",
            "https://docs.example.invalid/x",
        ],
        &[
            "pr",
            "view",
            "https://github.com/o/r/pull/1",
            "--json",
            "title",
            "--template",
            "https://tenant.ghe.com/x",
        ],
        &[
            "pr",
            "view",
            "1",
            "--json",
            "title",
            "-t",
            "https://tenant.ghe.com/x",
        ],
        &["pr", "list", "--jq", "https://tenant.ghe.com/x"],
        &[
            "project",
            "item-create",
            "1",
            "--owner",
            "o",
            "--title",
            "https://docs.example.invalid/x",
        ],
        // A target flag's spelling standing where a body belongs is a
        // body, and the configured host runs in a target flag too.
        &[
            "issue",
            "comment",
            "5",
            "--body",
            "--url=https://tenant.ghe.com/o/r",
        ],
        &[
            "project",
            "item-add",
            "1",
            "--owner",
            "o",
            "--url=https://github.com/o/r/issues/1",
        ],
        &["config", "get", "git_protocol", "--host", "github.com"],
        &["config", "list", "--host", "github.com"],
    ];
    for (n, line) in allowed.iter().enumerate() {
        let sb = Sandbox::new(&format!("identity-delta-ok-{n}"), FAST);
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }

    // Classify reports the config refusal, and its help names the
    // refusals only a real run makes, the identity ones included.
    let sb = Sandbox::new("identity-delta-classify", FAST);
    let o = Command::new(BIN)
        .env_clear()
        .env("HOME", sb.path("home"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args([
            "classify",
            "--",
            "config",
            "get",
            "oauth_token",
            "--host",
            "github.com",
        ])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).contains("REFUSED:"), "{}", stdout(&o));
    let o = Command::new(BIN)
        .env_clear()
        .args(["classify", "--help"])
        .output()
        .unwrap();
    let help = stdout(&o);
    for named in ["exit 64", "exit 78", "target", "--active", "stored login"] {
        assert!(
            help.contains(named),
            "classify --help lacks {named:?}: {help}"
        );
    }
}

#[test]
fn auth_status_and_token_answer_for_the_configured_identity() {
    let sb = Sandbox::new("identity-auth", FAST);
    // A hostname alone wouldn't pin this: gh tests each known account on
    // the host unless --active stands, so the wrapper adds both.
    let o = sb.run(&["auth", "status"], &[("FAKE_GH_LOG_ENV", "1")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        sb.starts()[0].1,
        "auth status --active --hostname github.com",
        "{:?}",
        sb.log()
    );
    // A value flag standing before the pin can't unpin it. Pflag gives
    // `--hostname=github.com` to --template here, so the wrapper still has
    // a hostname to add, and a superset scan would have added nothing.
    let o = sb.run(
        &[
            "auth",
            "status",
            "--json",
            "hosts",
            "--template",
            "--hostname=github.com",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        sb.starts()[1].1,
        "auth status --json hosts --template --hostname=github.com --active --hostname github.com",
        "{:?}",
        sb.log()
    );
    // A token read that may refresh is a paced WRITE under the proved
    // identity; the local spelling stays local and still names its login.
    let o = sb.run(&["auth", "token"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        sb.starts()[2].1,
        "auth token --hostname github.com --user test",
        "{:?}",
        sb.log()
    );
    let before = sb.log().len();
    let o = sb.run(&["auth", "token", "--no-refresh"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "stored-token-test\n");
    assert_eq!(sb.log().len(), before + 1, "one local read: {:?}", sb.log());
}

#[test]
fn a_credential_request_for_another_host_quits_without_a_call() {
    let sb = Sandbox::new("identity-credential", FAST);
    let run_with = |request: &str, env: &[(&str, &str)]| -> Output {
        let mut cmd = sb.cmd(&["auth", "git-credential", "get"]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let o = run_with("protocol=https\nhost=ghe.example.invalid\n\n", &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    // The configured host replays the request byte for byte, and a missing
    // login quits the same way rather than letting git prompt.
    let seen = sb.path("credential-stdin");
    let seen_s = seen.display().to_string();
    let o = run_with(
        "protocol=https\nhost=github.com\npath=o/r\n\n",
        &[("FAKE_GH_STDIN_FILE", &seen_s)],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        "protocol=https\nhost=github.com\npath=o/r\n\n"
    );
    let o = run_with(
        "protocol=https\nhost=github.com\n\n",
        &[("FAKE_GH_NO_LOGIN", "1")],
    );
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
    // A peer that holds the pipe open doesn't hold the helper past its
    // bound. The bound is zero here, so nothing here waits on a clock: the
    // request simply hasn't arrived, and git hears quit=1.
    let mut cmd = sb.cmd(&["auth", "git-credential", "get"]);
    cmd.env("GH_PACED_GIT_MAX_WAIT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let held = child.stdin.take().unwrap();
    let o = child.wait_with_output().unwrap();
    drop(held);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
}

#[test]
fn hostname_is_a_paced_option_and_an_empty_one_refuses() {
    let sb = Sandbox::new("identity-hostname", FAST);
    let mut cmd = sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["pr", "view", "5"],
    );
    cmd.env("FAKE_GH_LOG_ENV", "1").env("GH_HOST", "github.com");
    let o = cmd.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(
        text.contains("--hostname ghe.example.invalid --user test"),
        "the flag beats $GH_HOST: {text}"
    );
    for own in [
        &["--account", "test", "--hostname="][..],
        &["--account", "test", "--hostname", "https://github.com"][..],
        &["--account", "test", "--hostname"][..],
    ] {
        let o = if own.len() == 3 && own[2] == "--hostname" {
            // A missing value is the parser's own refusal, before `--`.
            let mut c = Command::new(BIN);
            c.env_clear()
                .env("PATH", test_path())
                .args(own)
                .stdin(Stdio::null());
            c.output().unwrap()
        } else {
            sb.paced(own, &["pr", "view", "5"]).output().unwrap()
        };
        assert_eq!(o.status.code(), Some(64), "{own:?}: {}", stderr(&o));
    }
}

/// What a further review of that fix found by probing the built wrapper
/// in front of a fake gh. Guessing a positional from its shape failed in
/// both directions: a single-label Enterprise host ran, because a plain
/// three-part value had to look like a host before it counted, while a
/// skill path with a version in it and a clone's directory refused. The
/// git flags after `--` weren't read at all, gh's own documented gist
/// URL refused on the configured host, a refused alias printed its
/// secret on the banner, and plain http was only checked on the api
/// line. No line here makes a GitHub call.
#[test]
fn a_positional_counts_by_its_place_and_a_clone_cant_be_retargeted() {
    let enterprise = ["--account", "test", "--hostname", "ghe.example.invalid"];
    let sb = Sandbox::new("identity-position", FAST);
    // A host of any shape, in every repository position. The flag
    // spellings beside these already refused, which is what made the
    // positional hole plain.
    for line in [
        &["repo", "view", "intranet/o/r"][..],
        &["repo", "view", "a/b/c"][..],
        &["repo", "clone", "intranet/o/r"][..],
        &["repo", "create", "intranet/o/r", "--public"][..],
        &["label", "clone", "intranet/o/r", "--repo", "o/r2"][..],
        &["issue", "transfer", "1", "intranet/o/r", "--repo", "o/r2"][..],
        &["extension", "install", "intranet/o/gh-x"][..],
        &["skill", "install", "intranet/o/r"][..],
        &["skill", "install", "--from-local=false", "intranet/o/r"][..],
        &["skill", "preview", "intranet/o/r"][..],
    ] {
        let o = sb.paced(&enterprise, line).output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    let sb = Sandbox::new("identity-position-refused", FAST);
    let lines: &[&[&str]] = &[
        // Git clone flags that retarget the fetch or replace the helper,
        // in the spellings git's parse-options accepts: inline and
        // space forms, abbreviations, and a shorthand bundled behind a
        // boolean letter. Every command whose usage takes gitflags.
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--config=url.https://tenant.ghe.com/.insteadOf=https://github.com/",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--config",
            "url.https://tenant.ghe.com/.insteadOf=https://github.com/",
        ],
        &["repo", "clone", "o/r", "--", "--con", "credential.helper=x"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "-c",
            "credential.helper=!echo hi",
        ],
        &["repo", "clone", "o/r", "--", "-qc", "credential.helper=x"],
        &["repo", "clone", "o/r", "--", "-ccredential.helper=x"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--bundle-uri=https://tenant.ghe.com/b",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--bundl",
            "https://tenant.ghe.com/b",
        ],
        &[
            "gist",
            "clone",
            "abc123",
            "--",
            "--config",
            "credential.helper=x",
        ],
        &[
            "repo",
            "fork",
            "o/r",
            "--clone",
            "--",
            "-c",
            "credential.helper=x",
        ],
        // Another host's gist name is still another host.
        &["gist", "view", "https://gist.tenant.ghe.com/o/abc123"],
        &["gist", "clone", "https://gist.ghe.example.invalid/o/abc123"],
        // Plain http, the configured host included, wherever a target
        // stands. Only the api line had this check before.
        &["repo", "clone", "http://github.com/o/r"],
        &["gist", "clone", "http://gist.github.com/o/abc123"],
        &["pr", "view", "http://github.com/o/r/pull/1"],
        &["pr", "list", "--repo", "http://github.com/o/r"],
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "b",
            "--parent=http://github.com/o/r/issues/1",
        ],
        &["repo", "sync", "-s", "HtTp://github.com/o/r"],
        // Several issues means a URL in every position, not just the first.
        &["issue", "edit", "1", "https://tenant.ghe.com/o/r/issues/2"],
        &[
            "issue",
            "artifact",
            "delete",
            "https://github.com/o/r/issues/1/artifacts/2",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/3",
            "--yes",
        ],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    let o = sb.run(&["pr", "list"], &[("GH_REPO", "http://github.com/o/r")]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // The ordinary lines those shapes used to refuse, and the gist URL
    // gh's own help documents. A fresh sandbox each, so the write
    // budget isn't what this waits on.
    let allowed: &[&[&str]] = &[
        &[
            "gist",
            "clone",
            "https://gist.github.com/OWNER/5b0e0062eb8e9654adad7bb1d81cc75f",
        ],
        &["gist", "view", "https://gist.github.com/o/abc123"],
        &["repo", "clone", "o/r", "example.com/o/r"],
        &["repo", "clone", "o/r", "a/b/c"],
        &["gist", "clone", "abc123", "https://tenant.ghe.com/dir"],
        &[
            "skill",
            "preview",
            "monalisa/skills-repo",
            "packages/agent-skills/code-review@v1.2.0",
        ],
        &["skill", "install", "o/r", "skills/author/skill@v1.2.0"],
        &["skill", "install", "--from-local", "example.com/o/r"],
        &["extension", "install", "."],
        &["repo", "list", "tenant.ghe.com/o"],
        // Git flags that set nothing about where the clone goes: a
        // depth, a negation, and a branch whose name holds a `c`.
        &["repo", "clone", "o/r", "--", "--depth=1"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--no-config",
            "-b",
            "feature-c",
            "--branch=config",
        ],
        &["repo", "clone", "o/r", "--", "-bc"],
    ];
    for (n, line) in allowed.iter().enumerate() {
        let sb = Sandbox::new(&format!("identity-position-ok-{n}"), FAST);
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    // The configured single-label host and its gist name both run.
    let sb = Sandbox::new("identity-position-intranet", FAST);
    for line in [
        &["repo", "view", "intranet/o/r"][..],
        &["gist", "view", "https://gist.intranet/o/abc123"][..],
    ] {
        let o = sb
            .paced(&["--account", "test", "--hostname", "intranet"], line)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }

    // A refused alias keeps its secret off the banner and out of the
    // record alike, and classify prints the same redacted expansion.
    let sb = Sandbox::new("identity-alias-secret", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  myconfig: config set oauth_token\n  myview: pr view\n",
    );
    for line in [
        &["myconfig", "ALIAS-SECRET-XYZ"][..],
        &[
            "myview",
            "https://user:ALIAS-SECRET-XYZ@tenant.ghe.com/o/r/pull/1?x=ALIAS-SECRET-XYZ",
        ][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(!stderr(&o).contains("ALIAS-SECRET-XYZ"), "{}", stderr(&o));
        let o = Command::new(BIN)
            .env_clear()
            .env("HOME", sb.path("home"))
            .env("GH_PACED_CONFIG", sb.path("config.json"))
            .args(["classify", "--json", "--"])
            .args(line)
            .output()
            .unwrap();
        assert!(!stdout(&o).contains("ALIAS-SECRET-XYZ"), "{}", stdout(&o));
        assert!(!stderr(&o).contains("ALIAS-SECRET-XYZ"), "{}", stderr(&o));
    }
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("ALIAS-SECRET-XYZ"), "{audit}");

    // Git asks for the gist name when it clones a gist, and a plain-http
    // credential request quits here rather than leaning on gh's helper.
    let sb = Sandbox::new("identity-credential-gist", FAST);
    let run_with = |request: &str| -> Output {
        let mut cmd = sb.cmd(&["auth", "git-credential", "get"]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let o = run_with("protocol=https\nhost=gist.github.com\n\n");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = run_with("protocol=http\nhost=github.com\n\n");
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
}

/// What a cold probe of that fix found in front of a fake gh. Cobra
/// strips a flag carrying `=` without looking at its value, so
/// `--help=false` before a command made the whole line opaque and
/// nothing was judged at all. A clone had four ways to decide where
/// its fetch went and only two were named, the git variables that do
/// the same work for one call rode through untouched, and a refused
/// clone's config reached the audit in full.
#[test]
fn a_help_value_a_clone_template_and_a_git_variable_dont_move_the_identity() {
    let sb = Sandbox::new("identity-cold-refused", FAST);
    let lines: &[&[&str]] = &[
        // Help and version in every spelling pflag takes, before the
        // command and between its words. The last occurrence wins, so
        // a later false is a command rather than help.
        &["--help=false", "auth", "setup-git"],
        &["--help", "--help=false", "auth", "setup-git"],
        &["--version=false", "auth", "login"],
        &["-h=false", "repo", "clone", "https://tenant.ghe.com/o/r"],
        &[
            "--help=0",
            "config",
            "get",
            "oauth_token",
            "--host",
            "github.com",
        ],
        &[
            "--help=false",
            "config",
            "set",
            "user",
            "other",
            "--host",
            "github.com",
        ],
        &["--help=false", "auth", "token", "--user", "other"],
        &[
            "pr",
            "--help=false",
            "view",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &[
            "--help=false",
            "api",
            "-H",
            "Authorization: Bearer x",
            "repos/o/r",
        ],
        &[
            "--help=false",
            "extension",
            "install",
            "https://tenant.ghe.com/o/gh-x",
        ],
        // A clone's other ways out: a template in the spellings
        // parse-options accepts on every command taking gitflags, an
        // upload-pack program, a second repository standing where
        // flags belong, and a flag git doesn't document.
        &["repo", "clone", "o/r", "--", "--template=/tmp/tmpl"],
        &["repo", "clone", "o/r", "--", "--templ", "/tmp/tmpl"],
        &["gist", "clone", "abc", "--", "--template=/tmp/t"],
        &["repo", "fork", "o/r", "--clone", "--", "--template=/tmp/t"],
        &["repo", "clone", "o/r", "--", "-u", "evil-cmd"],
        &["repo", "clone", "o/r", "--", "--upload-pack=evil"],
        &["repo", "clone", "o/r", "--", "-qu", "evil"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "https://tenant.ghe.com/o/evil",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--",
            "https://tenant.ghe.com/o/evil",
        ],
        &["repo", "clone", "o/r", "--", "elsewhere"],
        &["repo", "clone", "o/r", "--", "--new-git-flag", "x"],
        &["repo", "clone", "o/r", "--", "--c=foo.bar=baz"],
        // Targets in looser spellings, and a trailing slash.
        &["pr", "view", "tenant.ghe.com/o/r/pull/1"],
        &["pr", "view", "ssh://git@tenant.ghe.com/o/r/pull/1"],
        &["pr", "view", "git://tenant.ghe.com/o/r/pull/1"],
        &["pr", "view", "https:tenant.ghe.com/o/r/pull/1"],
        &[
            "project",
            "item-add",
            "1",
            "--owner",
            "o",
            "--url",
            "tenant.ghe.com/o/r/issues/1",
        ],
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "b",
            "--parent",
            "ssh://tenant.ghe.com/o/r/issues/1",
        ],
        &["pr", "list", "--repo", "tenant.ghe.com/o/r/"],
        &["repo", "clone", "file:///tmp/x"],
        &["api", "//tenant.ghe.com/repos/o/r"],
        &["api", "https:/tenant.ghe.com/repos/o/r"],
        // A flag gh adds later may take the next word, which puts the
        // target one place further on than the table counted.
        &[
            "pr",
            "view",
            "--newflag",
            "x",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &["repo", "clone", "--newflag", "x", "tenant.ghe.com/o/r"],
        // An artifact's second word is a number, so a URL there isn't
        // one anyone meant, and an attestation's signer names a host.
        &[
            "issue",
            "artifact",
            "view",
            "1",
            "https://tenant.ghe.com/o/r/issues/1/artifacts/2",
        ],
        &["issue", "artifact", "edit", "1", "https://tenant.ghe.com/x"],
        &[
            "attestation",
            "verify",
            "f",
            "--owner",
            "o",
            "--signer-workflow",
            "tenant.ghe.com/o/r/.github/workflows/x.yml",
        ],
        // Booleans the wider flag tables had to name: none of these
        // may swallow the repository that follows it.
        &["cache", "delete", "-a", "--repo", "tenant.ghe.com/o/r"],
        &["run", "list", "-a", "--repo", "tenant.ghe.com/o/r"],
        &[
            "workflow",
            "run",
            "x.yml",
            "--json",
            "--repo",
            "tenant.ghe.com/o/r",
        ],
        &["repo", "list", "--repo", "tenant.ghe.com/o/r"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // Help turned on is still help, a status behind a false one is
    // still pinned, and the ordinary lines those readings refused.
    let allowed: &[&[&str]] = &[
        &["--help=true", "auth", "setup-git"],
        &["pr", "view", "--help"],
        &["telemetry"],
        &["licenses"],
        &["repo", "clone", "o/r", "--", "--branch", "-cfoo"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference=/tmp/x",
            "--separate-git-dir=/tmp/g",
            "--dep=1",
            "-j4",
            "--no-template",
            "--recurse-submodules",
        ],
        &["pr", "list", "--repo", "https://github.com:0443/o/r"],
        &["pr", "list", "--repo", "github.com:443/o/r"],
        &["api", "--hostname", "github.com:443", "repos/o/r"],
        // Text that looks like the repository flag is text, and a
        // query after `--` is a query.
        &[
            "issue",
            "comment",
            "5",
            "--body",
            "--repo=tenant.ghe.com/o/r",
        ],
        &["issue", "comment", "5", "--body", "-Rtenant.ghe.com/o/r"],
        &["search", "issues", "--", "-Rtenant.ghe.com/o/r"],
        &[
            "issue",
            "create",
            "--title",
            "--repo=tenant.ghe.com/o/r",
            "--body",
            "b",
        ],
        &[
            "release",
            "create",
            "v1",
            "--notes",
            "--repo=tenant.ghe.com/o/r",
        ],
        // A repository path and an owner aren't targets, and a browse
        // path isn't one either; a URL standing there is, below.
        &["repo", "read-file", "https://tenant.ghe.com/x"],
        &["repo", "list", "--source", "tenant.ghe.com/o"],
        &["browse", "docs/readme.md"],
        &["pr", "view", "release-1.2/fix"],
    ];
    for (n, line) in allowed.iter().enumerate() {
        let sb = Sandbox::new(&format!("identity-cold-ok-{n}"), FAST);
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    let sb = Sandbox::new("identity-cold-status", FAST);
    let o = sb.run(&["--help=false", "auth", "status"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        sb.starts()[0].1,
        "--help=false auth status --active --hostname github.com",
        "{:?}",
        sb.log()
    );

    // The git variables that retarget one call don't reach the child,
    // while an ordinary one still does.
    let sb = Sandbox::new("identity-cold-env", FAST);
    let o = sb.run(
        &["repo", "clone", "o/r"],
        &[
            ("FAKE_GH_LOG_ENV", "1"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "url.https://tenant.ghe.com/.insteadOf"),
            ("GIT_CONFIG_VALUE_0", "https://github.com/"),
            ("GIT_CONFIG_PARAMETERS", "'credential.helper='"),
            ("GIT_CONFIG_GLOBAL", "/tmp/evilconfig"),
            ("GIT_TEMPLATE_DIR", "/tmp/tmpl"),
            ("GIT_SSH_COMMAND", "evil"),
            ("GIT_ASKPASS", "evil"),
            ("GIT_DIR", "/tmp/prepared/.git"),
            ("GIT_INDEX_FILE", "/tmp/keep-index"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    for gone in [
        "GIT_CONFIG_COUNT=<unset>",
        "GIT_CONFIG_KEY_0=<unset>",
        "GIT_CONFIG_PARAMETERS=<unset>",
        "GIT_TEMPLATE_DIR=<unset>",
        "GIT_SSH_COMMAND=<unset>",
        "GIT_DIR=<unset>",
        "GIT_INDEX_FILE=/tmp/keep-index",
    ] {
        assert!(text.contains(gone), "{gone} in {text}");
    }
    assert!(!text.contains("insteadOf"), "{text}");

    // Nothing a caller spelled as a secret reaches the audit or a
    // refusal: a clone's config and template, scp userinfo, a query
    // on a URL with no host, and a config key or flag gh doesn't have.
    let sb = Sandbox::new("identity-cold-secret", FAST);
    for line in [
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "-c",
            "credential.helper=CANARY-X",
        ][..],
        &["repo", "clone", "o/r", "--", "--template=/tmp/CANARY-X"][..],
        &["repo", "clone", "o/r", "--", "CANARY-X"][..],
        &["pr", "list", "--repo", "user:CANARY-X@github.com:o/r"][..],
        &["pr", "view", "https:///o/r?x=CANARY-X"][..],
        &["config", "get", "CANARY-X", "--host", "github.com"][..],
        &["auth", "status", "--CANARY-X"][..],
        &["--help=false", "config", "set", "oauth_token", "CANARY-X"][..],
    ] {
        let o = sb.run(line, &[]);
        assert!(!stderr(&o).contains("CANARY-X"), "{line:?}: {}", stderr(&o));
        assert!(!stdout(&o).contains("CANARY-X"), "{line:?}");
    }
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("CANARY-X"), "{audit}");

    // A credential request as one URL, and one asking for somebody
    // else. The configured login still answers.
    let sb = Sandbox::new("identity-cold-credential", FAST);
    let run_with = |request: &str| -> Output {
        let mut cmd = sb.cmd(&["auth", "git-credential", "get"]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    for request in [
        "url=https://tenant.ghe.com/o/r\n\n",
        "url=http://github.com/o/r\n\n",
        "protocol=https\nhost=github.com\nusername=other\n\n",
        "url=https://other@github.com/o/r\n\n",
        "protocol=https\nhost=github.com\nprotocol=http\n\n",
    ] {
        let o = run_with(request);
        assert_eq!(o.status.code(), Some(64), "{request:?}: {}", stderr(&o));
        assert_eq!(stdout(&o), "quit=1\n");
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    let o = run_with("url=https://test@github.com/o/r\n\n");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// What two static audits of the last fix left open, each route in front
/// of the fake gh. Cobra still hid whole commands behind flags nobody
/// recognised, a credential request behind `--` never got judged, the
/// host family didn't match gh's, a leading repository reached the
/// audit and the alias banner, and quoted CSV refused only by accident.
/// No line here makes a GitHub call.
#[test]
fn a_lead_flag_a_completion_and_a_quoted_list_dont_move_the_identity() {
    let sb = Sandbox::new("identity-routes-refused", FAST);
    let lines: &[&[&str]] = &[
        // Cobra strips these while it looks for the command, so every
        // one used to run opaque and unjudged.
        &["--user=other", "auth", "switch"],
        &["--host=github.com", "config", "get", "oauth_token"],
        &["--hostname=tenant.ghe.com", "api", "repos/o/r"],
        &["-uother", "auth", "switch"],
        &[
            "pr",
            "--json=title",
            "view",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &["pr", "--state", "open", "list"],
        &[
            "__complete",
            "pr",
            "view",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &["__completeNoDesc", "pr"],
        // The exact --help=false spellings the review proved, bare
        // switch and config included.
        &["--help=false", "auth", "switch"],
        &["--help=false", "config", "get", "oauth_token"],
        &[
            "--help=false",
            "auth",
            "token",
            "--no-refresh",
            "--user",
            "other",
        ],
        &[
            "--help=false",
            "api",
            "-H",
            "Authorization: Bearer test-string",
            "https://tenant.ghe.com/repos/o/r",
        ],
        &[
            "--help=false",
            "repo",
            "clone",
            "o/r",
            "--",
            "--config=credential.helper=x",
        ],
        // Quoted CSV, judged as the fields pflag reads rather than as
        // a scheme nobody knows, beside malformed lists.
        &[
            "issue",
            "edit",
            "1",
            "--add-sub-issue=\"https://tenant.ghe.com/o/r/issues/1\"",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-blocked-by=200,\"https://tenant.ghe.com/o/r/issues/1\"",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-sub-issue=\"http://github.com/o/r/issues/1\"",
        ],
        &["issue", "edit", "1", "--add-sub-issue=\"unterminated"],
        &["repo", "clone", "--", "https://tenant.ghe.com/o/r"],
        // Flags gh adds later, in every shape: an unknown shorthand, an
        // inline value holding the target itself, and a command with
        // no target table at all. A path position still fails closed
        // beside an unknown flag.
        &["pr", "view", "-z", "x", "https://tenant.ghe.com/o/r/pull/1"],
        &["pr", "view", "-z=https://tenant.ghe.com/o/r/pull/1", "1"],
        &[
            "pr",
            "view",
            "--newflag=https://tenant.ghe.com/o/r/pull/1",
            "1",
        ],
        &["pr", "view", "--newflag=tenant.ghe.com/o/r", "1"],
        &[
            "release",
            "view",
            "--newflag",
            "x",
            "https://tenant.ghe.com/o/r",
        ],
        &["release", "view", "-z", "x", "https://tenant.ghe.com/o/r"],
        &[
            "gist",
            "create",
            "--newflag",
            "x",
            "https://tenant.ghe.com/x",
        ],
        &[
            "repo",
            "read-file",
            "--newflag",
            "x",
            "https://tenant.ghe.com/x",
        ],
        // Help turned off through the shorthand runs the command, so
        // it can't stay local and unjudged. Help-shaped git arguments
        // only cost the paced reading.
        &["--help=true", "config", "get", "oauth_token", "-h=false"],
        &["config", "get", "oauth_token", "--help", "-h=0"],
        &["--help=true", "auth", "switch", "-h=false"],
        &["auth", "switch", "--help", "-ah=f"],
        &["--help=true", "auth", "switch", "--help=0"],
        &[
            "--help=true",
            "repo",
            "clone",
            "https://tenant.ghe.com/o/r",
            "--",
            "--help=false",
        ],
        &["--help=true", "repo", "clone", "o/r", "--", "--help=false"],
        // A lead repository still answers for the api and auth lines.
        &["--repo", "tenant.ghe.com/o/r", "api", "repos/o/r"],
        &["--repo=tenant.ghe.com/o/r", "auth", "status"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // Body and template text on the exact-parser lines is text again,
    // empty values are absent, default ports run in every spelling,
    // and a quoted same-host reference is the legitimate line the bare
    // comma split used to refuse.
    let allowed: &[&[&str]] = &[
        &["api", "-f", "--repo=tenant.ghe.com/o/r", "user"],
        &[
            "auth",
            "status",
            "--json",
            "hosts",
            "--template",
            "--repo=tenant.ghe.com/o/r",
        ],
        &["api", "--hostname=", "repos/o/r"],
        &["api", "--hostname", "", "repos/o/r"],
        &["attestation", "download", "--hostname="],
        &["auth", "status", "--hostname="],
        &["auth", "token", "--no-refresh", "--user=", "--hostname="],
        &["config", "get", "editor", "--host="],
        &["repo", "view", "https://github.com:/o/r"],
        &["pr", "view", "ssh:github.com:22/o/r/pull/1"],
        &[
            "issue",
            "edit",
            "1",
            "--add-sub-issue=\"https://github.com/o/r/issues/1\"",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-blocked-by=200,\"https://github.com/o/r/issues/1\"",
        ],
        &["--help=false"],
        &["--version=false"],
        &["--help=false", "--help=true", "auth", "switch"],
        &["pr", "view", "-w", "1"],
    ];
    for (n, line) in allowed.iter().enumerate() {
        let sb = Sandbox::new(&format!("identity-routes-ok-{n}"), FAST);
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }

    // A gist file under a URL-shaped path isn't a target, which needs
    // the file to exist or snapshotting refuses it for other reasons.
    let sb = Sandbox::new("identity-routes-gist", FAST);
    std::fs::create_dir_all(sb.path("https:/tenant.ghe.com")).unwrap();
    std::fs::write(sb.path("https:/tenant.ghe.com/x.md"), "hi\n").unwrap();
    let mut cmd = sb.cmd(&["gist", "create", "https://tenant.ghe.com/x.md"]);
    cmd.current_dir(&sb.dir);
    let o = cmd.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "gist path: {}", stderr(&o));

    // Empty hostnames are stripped where the parsers know the flag
    // stands, and same-host spellings reach gh as the configured host.
    for (n, line, want) in [
        (
            0,
            &["api", "--hostname", "github.com.", "repos/o/r"][..],
            "api --hostname github.com repos/o/r",
        ),
        (
            1,
            &["api", "--hostname=github.com:443", "repos/o/r"][..],
            "api --hostname=github.com repos/o/r",
        ),
        (2, &["api", "--hostname=", "repos/o/r"][..], "api repos/o/r"),
        (
            3,
            &["attestation", "download", "--hostname=github.com."][..],
            "attestation download --hostname=github.com",
        ),
        (
            4,
            &["auth", "status", "--hostname", "github.com."][..],
            "auth status --hostname github.com. --active --hostname github.com",
        ),
    ] {
        let sb = Sandbox::new(&format!("identity-routes-host-{n}"), FAST);
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        assert_eq!(sb.starts()[0].1, want, "{line:?}: {:?}", sb.log());
    }

    // The host family gh actually reads, at the child: a standing port
    // is enterprise, subdomains of github.com and github.localhost
    // aren't, and the fake placeholder holds the other variable.
    for (n, host, want) in [
        (
            0,
            "tenant.ghe.com:8443",
            "GH_TOKEN=gh-paced-no-credential-for-another-host GITHUB_TOKEN=<unset> \
             GH_ENTERPRISE_TOKEN=stored-token-test",
        ),
        (
            1,
            "github.localhost:8080",
            "GH_TOKEN=gh-paced-no-credential-for-another-host GITHUB_TOKEN=<unset> \
             GH_ENTERPRISE_TOKEN=stored-token-test",
        ),
        (
            2,
            "api.github.com",
            "GH_TOKEN=stored-token-test GITHUB_TOKEN=<unset> \
             GH_ENTERPRISE_TOKEN=gh-paced-no-credential-for-another-host",
        ),
        (
            3,
            "sub.github.localhost",
            "GH_TOKEN=stored-token-test GITHUB_TOKEN=<unset> \
             GH_ENTERPRISE_TOKEN=gh-paced-no-credential-for-another-host",
        ),
    ] {
        let sb = Sandbox::new(&format!("identity-routes-family-{n}"), FAST);
        let mut cmd = sb.paced(
            &["--account", "test", "--hostname", host],
            &["pr", "view", "5"],
        );
        cmd.env("FAKE_GH_LOG_ENV", "1");
        let o = cmd.output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{host}: {}", stderr(&o));
        let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
        assert!(text.contains(want), "{host}: {text}");
    }

    // A local call on the direct route drops every ambient token, as
    // gh-team already did.
    let sb = Sandbox::new("identity-routes-local", FAST);
    let o = sb.run(
        &["--version"],
        &[
            ("FAKE_GH_LOG_ENV", "1"),
            ("GH_TOKEN", "ambient-a"),
            ("GITHUB_TOKEN", "ambient-b"),
            ("GH_ENTERPRISE_TOKEN", "ambient-c"),
            ("GITHUB_ENTERPRISE_TOKEN", "ambient-d"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(
        text.contains(
            "GH_TOKEN=<unset> GITHUB_TOKEN=<unset> GH_ENTERPRISE_TOKEN=<unset> \
             GITHUB_ENTERPRISE_TOKEN=<unset>"
        ),
        "{text}"
    );
    assert!(!text.contains("ambient-"), "{text}");

    // A non-UTF-8 $GH_REPO refuses a paced call, because gh would read
    // bytes gh-paced can't, while a local call still runs.
    {
        use std::os::unix::ffi::OsStrExt;
        let sb = Sandbox::new("identity-routes-utf8", FAST);
        let bad = std::ffi::OsStr::from_bytes(b"tenant\xff.ghe.com/o/r");
        let mut cmd = sb.cmd(&["pr", "view", "5"]);
        cmd.env("GH_REPO", bad);
        let o = cmd.output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
        // The whole sentence, because a substring is what let a broken
        // line continuation put literal runs of spaces in it.
        assert!(
            stderr(&o).contains(
                "`$GH_REPO` isn't UTF-8, so gh-paced can't tell which host gh would \
                 target with test's credential; unset it or spell the repository in \
                 UTF-8. Local calls still run"
            ),
            "{}",
            stderr(&o)
        );
        assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
        let mut cmd = sb.cmd(&["--version"]);
        cmd.env("GH_REPO", bad);
        let o = cmd.output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    }

    // Nothing standing in the lead reaches a record or a banner: a
    // leading repository in both forms, one between the command words,
    // a help value, an attached shorthand after the command, and an
    // alias expansion that begins with a repository.
    let sb = Sandbox::new("identity-routes-secret", FAST);
    write_gh_config(
        &sb,
        "aliases:\n  myview: --repo=https://user:CANARY-X@tenant.ghe.com/o/r pr view\n",
    );
    for line in [
        &[
            "--repo=https://user:CANARY-X@tenant.ghe.com/o/r",
            "pr",
            "view",
            "1",
        ][..],
        &[
            "--repo",
            "https://user:CANARY-X@tenant.ghe.com/o/r",
            "pr",
            "view",
            "1",
        ],
        &[
            "pr",
            "--repo=https://user:CANARY-X@tenant.ghe.com/o/r",
            "view",
            "1",
        ],
        &["--help=CANARY-X", "auth", "switch"],
        &[
            "pr",
            "view",
            "1",
            "-Rhttps://user:CANARY-X@tenant.ghe.com/o/r",
        ],
        &["myview", "1"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(!stderr(&o).contains("CANARY-X"), "{line:?}: {}", stderr(&o));
        assert!(!stdout(&o).contains("CANARY-X"), "{line:?}");
    }
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("CANARY-X"), "{audit}");

    // A credential request behind `--` gets judged, tenant and
    // configured host alike, and git hears quit=1 for the tenant.
    let sb = Sandbox::new("identity-routes-credential", FAST);
    let run_with = |args: &[&str], request: &str| -> Output {
        let mut cmd = sb.cmd(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    for args in [
        &["auth", "git-credential", "--", "get"][..],
        &["auth", "git-credential", "--help=false", "get"],
    ] {
        let o = run_with(args, "protocol=https\nhost=tenant.ghe.com\n\n");
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert_eq!(stdout(&o), "quit=1\n", "{args:?}");
        let o = run_with(args, "url=https://tenant.ghe.com/o/r\n\n");
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert_eq!(stdout(&o), "quit=1\n", "{args:?}");
    }
    // A malformed get keeps its class, so git hears quit=1 there too.
    let o = run_with(
        &["auth", "git-credential", "--", "get", "extra"],
        "protocol=https\nhost=github.com\n\n",
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    let o = run_with(
        &["auth", "git-credential", "--", "get"],
        "protocol=https\nhost=github.com:443\nurl=\n\n",
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));

    // The help names the limits a direct call still carries.
    let o = Command::new(BIN)
        .env_clear()
        .args(["--help"])
        .output()
        .unwrap();
    let help = stdout(&o);
    for named in [
        "api_host",
        "http_unix_socket",
        "__complete",
        "put flags after the command",
        "GH_PATH",
        "drop all four token variables",
    ] {
        assert!(help.contains(named), "help lacks {named:?}");
    }
}

/// Room for a whole matrix of ordinary lines in one sandbox, inside every ceiling the
/// configuration enforces. The tests below check which lines run and what they record, not
/// pacing, and a sandbox per line would mostly measure process start-up.
const ROOMY: &str = r#"{"write": {"per_minute": 80, "burst": 40, "per_hour": 500, "max_in_flight": 1},
                       "read": {"per_minute": 900, "burst": 100, "per_hour": 5000},
                       "search": {"per_minute": 30, "burst": 20, "per_hour": 1800},
                       "git_credential": {"per_minute": 60, "burst": 10, "per_hour": 500}}"#;

/// `gh-paced classify --json -- <args>` in a sandbox's home, so an alias there expands the
/// way a real run would expand it. Classify never runs gh.
fn classify_json(sb: &Sandbox, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    c.env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .args(["classify", "--json", "--"])
        .args(args)
        .stdin(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

/// Every record a sandbox holds, by name: the audit log, the state file and the cooldown
/// record, with an absent one reading as empty.
fn records(sb: &Sandbox) -> Vec<(&'static str, String)> {
    [
        "state/test.audit.jsonl",
        "state/test.json",
        "state/test.cooldown",
    ]
    .into_iter()
    .map(|name| {
        (
            name,
            std::fs::read_to_string(sb.path(name)).unwrap_or_default(),
        )
    })
    .collect()
}

/// A planted credential is in none of the places a call can leave text: its own output, the
/// records, or `classify --json` for the same line. The fake gh's log is deliberately not
/// among them, since gh itself has to receive the line as the caller spelled it.
fn assert_no_canary(sb: &Sandbox, o: &Output, args: &[&str], env: &[(&str, &str)]) {
    let classified = classify_json(sb, args, env);
    let mut places = vec![
        ("stderr", stderr(o)),
        ("stdout", stdout(o)),
        ("classify stdout", stdout(&classified)),
        ("classify stderr", stderr(&classified)),
    ];
    places.extend(records(sb));
    for (what, text) in places {
        let leaking: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("PLANTED-3381"))
            .collect();
        assert!(
            leaking.is_empty(),
            "{args:?}: the canary reached {what}: {leaking:?}"
        );
    }
}

/// The bracketed argument lists the fake logged, in order.
fn argv_lines(sb: &Sandbox) -> Vec<String> {
    sb.log()
        .into_iter()
        .filter(|(_, ev, _)| ev == "argv")
        .map(|(_, _, a)| a)
        .collect()
}

/// An empty auth flag in last place used to remove the pin, because the judgement filtered it
/// out while the arguments kept it and pflag keeps the last scalar. Each line here checks the
/// exact words the fake received, brackets and all, since a status that merely exits 0 can't
/// say which login it asked about. A local token read reaches the fake in the identity branch's
/// shape, which the bracketed log covers just the same.
#[test]
fn an_empty_auth_flag_doesnt_remove_the_pin() {
    let sb = Sandbox::new("identity-auth-empty", ROOMY);
    let cases: &[(&[&str], &str)] = &[
        // The two lines a review proved: the empty occurrence comes out, so the real user and
        // the real hostname are the last ones standing.
        (
            &["auth", "token", "--no-refresh", "--user=test", "--user="],
            "[auth] [token] [--no-refresh] [--user=test] [--hostname] [github.com]",
        ),
        (
            &["auth", "status", "--hostname=github.com", "--hostname="],
            "[auth] [status] [--hostname=github.com] [--active]",
        ),
        // A bundled shorthand keeps the booleans in front of the value letter. Draining `-ah=`
        // whole would drop the active pin the parser had already counted on.
        (
            &["auth", "status", "-ah="],
            "[auth] [status] [-a] [--hostname] [github.com]",
        ),
        (
            &["auth", "status", "-ath", ""],
            "[auth] [status] [-at] [--hostname] [github.com]",
        ),
        (
            &["auth", "status", "-h", ""],
            "[auth] [status] [--active] [--hostname] [github.com]",
        ),
        (
            &["auth", "status", "-h "],
            "[auth] [status] [--active] [--hostname] [github.com]",
        ),
        (
            &["auth", "token", "--no-refresh", "-u="],
            "[auth] [token] [--no-refresh] [--hostname] [github.com] [--user] [test]",
        ),
        // A separate empty value after a real one, and whitespace alone in either flag, since
        // gh's reading of spaces is just as unconfirmed as its reading of nothing.
        (
            &[
                "auth",
                "token",
                "--no-refresh",
                "--user",
                "test",
                "--user",
                "",
            ],
            "[auth] [token] [--no-refresh] [--user] [test] [--hostname] [github.com]",
        ),
        (
            &[
                "auth",
                "token",
                "--no-refresh",
                "--user",
                "   ",
                "--hostname",
                " \t ",
            ],
            "[auth] [token] [--no-refresh] [--hostname] [github.com] [--user] [test]",
        ),
        // An empty flag before a bare trailing `--`: the pins still go where flags stand, in
        // front of the terminator rather than behind it.
        (
            &["auth", "status", "--hostname=", "--"],
            "[auth] [status] [--active] [--hostname] [github.com] [--]",
        ),
        (
            &["auth", "token", "--no-refresh", "--user=", "--"],
            "[auth] [token] [--no-refresh] [--hostname] [github.com] [--user] [test] [--]",
        ),
        // Template text that looks like the flag is text. The exact parser gave
        // `--hostname=` to the template, so it survives and the pin still arrives.
        (
            &[
                "auth",
                "status",
                "--json",
                "hosts",
                "--template",
                "--hostname=",
            ],
            "[auth] [status] [--json] [hosts] [--template] [--hostname=] [--active] \
             [--hostname] [github.com]",
        ),
        // A same-host spelling beside an empty one still gets the normalised pin after it.
        (
            &["auth", "status", "--hostname=github.com.", "--hostname="],
            "[auth] [status] [--hostname=github.com.] [--active] [--hostname] [github.com]",
        ),
    ];
    for (line, want) in cases {
        let o = sb.run(line, &[("FAKE_GH_LOG_ARGV", "1")]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        let seen = argv_lines(&sb);
        assert_eq!(
            seen.last().map(String::as_str),
            Some(*want),
            "{line:?}: {seen:?}"
        );
    }
}

/// Cobra skips an empty word, a bare `-` and flags while it looks for the command, and it knows
/// `--version` as a boolean only at the root. Reading any of those as a command word walked to a
/// different command than gh would run, so the lines below ran opaque and unjudged. The same
/// words after a leaf are ordinary arguments, and they keep working.
#[test]
fn a_word_cobra_skips_before_the_command_refuses() {
    let sb = Sandbox::new("identity-lead-refused", FAST);
    let empty: &[&[&str]] = &[
        &["", "config", "get", "oauth_token"],
        &["pr", "", "view", "https://tenant.ghe.com/o/r/pull/1"],
        &["", "__complete"],
        &["auth", "", "git-credential", "get"],
        &["search", "", "issues", "x"],
        &["pr", "-"],
        &["pr", "-", "view", "1"],
        &[""],
        &["-"],
        &["environment", "", "x"],
        // The one runnable group: cobra would skip the word and descend into `forward`.
        &["codespace", "ports", "", "forward", "1:2"],
        &["codespace", "ports", "-", "forward"],
    ];
    for line in empty {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("an empty argument or `-` stands before the command was complete"),
            "{line:?}: {}",
            stderr(&o)
        );
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert!(v["refusal"].is_string(), "{line:?}: {v}");
    }
    for line in [
        &[
            "skill",
            "--version",
            "list",
            "install",
            "tenant.ghe.com/o/r",
        ][..],
        &["repo", "autolink", "--version", "create"],
        // Help in front doesn't make the walk local.
        &["--help", "pr", "--version", "view"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("a bare `--version` stands below the root"),
            "{line:?}: {}",
            stderr(&o)
        );
    }
    // A flag nobody recognises on the runnable group, where a reading of it names a child.
    // Cobra strips the `=` spelling and finds `forward`, so stopping at `ports` judged nothing.
    for line in [
        &["codespace", "ports", "--bogus=x", "forward"][..],
        &["codespace", "ports", "--bogus", "forward"],
        &["codespace", "ports", "-z=x", "visibility"],
        &["codespace", "ports", "-z", "forward"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("stands before the command was complete"),
            "{line:?}: {}",
            stderr(&o)
        );
    }
    // Without a child behind it the flag belongs to `ports` itself, where the unknown-flag
    // refusal answers instead.
    for line in [
        &["codespace", "ports", "--bogus=x"][..],
        &["codespace", "ports", "--bogus"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("--bogus isn't a flag gh-paced knows"),
            "{line:?}: {}",
            stderr(&o)
        );
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // Nothing after a leaf reaches that walk, so these all run: a search for nothing, a dash
    // where a body or a file belongs, and a dash the walk took as a `--repo` value.
    let sb = Sandbox::new("identity-lead-ok", ROOMY);
    let allowed: &[&[&str]] = &[
        &["search", "issues", ""],
        &["pr", "view", "-"],
        &["gist", "create", "-"],
        &["issue", "create", "--title", "t", "--body", "-"],
        &["api", "--input", "-", "repos/o/r/issues"],
        &["--repo", "-", "pr", "view", "1"],
        &["--repo", "", "pr", "view", "1"],
        &["--version"],
        // The runnable group's own lines. `-c` and `--codespace` take a value here, so a
        // codespace actually named `forward` isn't a false refusal, and `--` ends cobra's
        // search.
        &["codespace", "ports"],
        &["codespace", "ports", "8080"],
        &["codespace", "ports", "-c", "forward"],
        &["codespace", "ports", "-c", "name"],
        &["codespace", "ports", "--codespace=name"],
        &["codespace", "ports", "--codespace=forward"],
        &["codespace", "ports", "--", "forward"],
        &["codespace", "ports", "--", "-"],
        &["codespace", "ports", "forward", "8080:8080"],
    ];
    for line in allowed {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    assert_eq!(sb.starts().len(), allowed.len(), "{:?}", sb.log());
}

/// A flag no table knows may take the next word, so nothing after it has a settled alignment.
/// In `pr view --newflag --json <tenant URL>` a future value-taking flag would consume `--json`
/// and leave the URL as the positional, while this parser let the known flag consume the URL
/// instead. Judging the positionals one reading produced couldn't cover the others, and an
/// inline hostname alone wasn't a URL or a repository at all.
#[test]
fn an_unknown_flag_on_a_modelled_command_refuses() {
    let sb = Sandbox::new("identity-unknown-refused", FAST);
    let lines: &[&[&str]] = &[
        &[
            "pr",
            "view",
            "--newflag",
            "--json",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &[
            "pr",
            "view",
            "-z",
            "--json",
            "https://tenant.ghe.com/o/r/pull/1",
        ],
        &[
            "pr",
            "view",
            "--newflag",
            "--body",
            "--repo=tenant.ghe.com/o/r",
        ],
        &["pr", "view", "--newflag=tenant.ghe.com", "1"],
        &["search", "issues", "--newflag", "x"],
        &["search", "issues", "--newflag"],
        // No target table at all, and a shorthand bundled behind a boolean the table does know.
        &["release", "view", "--newflag"],
        &["pr", "view", "-wz", "1"],
        &["pr", "view", "-wz=x", "1"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("isn't a flag gh-paced knows"),
            "{line:?}: {}",
            stderr(&o)
        );
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert!(v["refusal"].is_string(), "{line:?}: {v}");
    }
    let o = sb.run(&["pr", "view", "--newflag=tenant.ghe.com", "1"], &[]);
    assert!(
        stderr(&o).contains(
            "--newflag isn't a flag gh-paced knows, and it may take the next word as its \
             value, so nothing after it can be read or judged reliably"
        ) && stderr(&o).contains("Only the flag's name stands here, never its value"),
        "{}",
        stderr(&o)
    );
    assert!(
        !stderr(&o).contains("tenant.ghe.com"),
        "the value stands in the refusal: {}",
        stderr(&o)
    );

    // A local verdict moves to WRITE beside the refusal, because the wrapper runs a local call
    // before it looks at one. The exact parsers answer for auth and config, which is also the
    // stronger reading: `-a` is a boolean there, so it can't swallow the unknown flag after it.
    for line in [
        &["config", "list", "--newflag"][..],
        &["alias", "list", "--newflag"],
    ] {
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert_eq!(v["class"], "write", "{line:?}: {v}");
        assert_eq!(v["cost"], 1, "{line:?}: {v}");
        assert!(v["refusal"].is_string(), "{line:?}: {v}");
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    for line in [
        &["config", "get", "editor", "--newflag"][..],
        &["auth", "status", "--newflag"],
        &["auth", "status", "-a", "--newflag"],
        &["auth", "token", "--no-refresh", "--newflag"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("--newflag isn't a flag gh-paced knows"),
            "{line:?}: {}",
            stderr(&o)
        );
    }
    // The api parser reports an unparsed call and the wrapper refuses it there, fields and all.
    let o = sb.run(&["api", "--newflag", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("gh api flag --newflag isn't one gh-paced knows"),
        "{}",
        stderr(&o)
    );
    let v: serde_json::Value =
        serde_json::from_slice(&classify_json(&sb, &["api", "--newflag", "repos/o/r"], &[]).stdout)
            .unwrap();
    assert_eq!(v["command"], "api <unparsed>", "{v}");
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // Anything after a real `--` is an argument rather than a flag, and an opaque command's
    // arguments belong to another program.
    let sb = Sandbox::new("identity-unknown-ok", ROOMY);
    let allowed: &[&[&str]] = &[
        &["codespace", "ssh", "--", "-L", "8080:localhost:8080"],
        &[
            "codespace",
            "ssh",
            "-c",
            "name",
            "--",
            "-L8080:localhost:8080",
            "--bogus",
        ],
        &["repo", "clone", "o/r", "--", "--depth=1"],
        &["search", "issues", "--", "--query"],
        &["search", "issues", "--", "--newflag"],
        &["my-extension", "--bogus", "x"],
        &["extension", "exec", "x", "--bogus"],
        &["config", "list"],
        &["alias", "list"],
    ];
    for line in allowed {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert_eq!(v["refusal"], serde_json::Value::Null, "{line:?}: {v}");
    }
    assert_eq!(sb.starts().len(), allowed.len(), "{:?}", sb.log());
}

/// One planted credential across every position a record can copy, rather than a list of the
/// spellings one review happened to probe. The target parser, the endpoint normaliser, the
/// argument redactor and the refusal text each read a URL their own way, so a loose spelling
/// the wrapper had just learned to judge fell straight through the redactor beside it. Each
/// line checks the audit, the state, the cooldown record, both output streams and
/// `classify --json`, because the command field reaches all of them.
#[test]
fn a_planted_credential_reaches_no_record_in_any_spelling() {
    let sb = Sandbox::new("identity-canary", ROOMY);
    write_gh_config(
        &sb,
        "aliases:\n  myview: --repo=https:user:PLANTED-3381@tenant.ghe.com/o/r pr view\n",
    );
    // Refused lines first, which is where a refusal can echo the host it wouldn't name.
    let refused: &[&[&str]] = &[
        &[
            "pr",
            "view",
            "https:user:PLANTED-3381@tenant.ghe.com/o/r/pull/1",
        ],
        &["api", "https:user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
        &["api", "https:/user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
        &["api", "https:///user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
        &["api", "//user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
        &["api", "ssh://user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
        // `--repo` in the lead and the rest, in both forms and as `-R`. The bare spelling
        // leaked twice, once in the record and once through the host name in the refusal.
        &[
            "pr",
            "view",
            "1",
            "--repo=user:PLANTED-3381@tenant.ghe.com/o/r",
        ],
        &[
            "pr",
            "view",
            "1",
            "--repo",
            "user:PLANTED-3381@tenant.ghe.com/o/r",
        ],
        &[
            "--repo=user:PLANTED-3381@tenant.ghe.com/o/r",
            "pr",
            "view",
            "1",
        ],
        &["pr", "view", "1", "-Ruser:PLANTED-3381@tenant.ghe.com/o/r"],
        // The second field of a comma-separated list, which a redactor reading everything
        // after the first slash as path used to keep.
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "b",
            "--blocked-by=200,https:user:PLANTED-3381@tenant.ghe.com/o/r/issues/2",
        ],
        &[
            "issue",
            "edit",
            "1",
            "--add-blocked-by=https://u:ok@github.com/o/r/issues/1,\
             https://u:PLANTED-3381@tenant.ghe.com/o/r/issues/2",
        ],
        &[
            "api",
            "--hostname",
            "user:PLANTED-3381@tenant.ghe.com",
            "repos/o/r",
        ],
        &[
            "api",
            "--hostname=user:PLANTED-3381@tenant.ghe.com",
            "repos/o/r",
        ],
        &[
            "attestation",
            "download",
            "--hostname=user:PLANTED-3381@tenant.ghe.com",
        ],
        &[
            "auth",
            "status",
            "--hostname=user:PLANTED-3381@tenant.ghe.com",
        ],
        &["auth", "token", "--no-refresh", "--user=PLANTED-3381"],
        &["api", "PLANTED-3381://tenant.ghe.com/repos/o/r"],
        &[
            "attestation",
            "verify",
            "f",
            "--owner",
            "o",
            "--signer-workflow",
            "user:PLANTED-3381@tenant.ghe.com/o/r/.github/workflows/x.yml",
        ],
        &[
            "api",
            "-H",
            "Authorization: Bearer PLANTED-3381",
            "repos/o/r",
        ],
        &["pr", "view", "1", "--newflag=PLANTED-3381"],
        &["myview", "1"],
    ];
    for line in refused {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
    let env = [("GH_REPO", "user:PLANTED-3381@tenant.ghe.com/o/r")];
    let o = sb.run(&["pr", "view", "1"], &env);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_no_canary(&sb, &o, &["pr", "view", "1"], &env);

    // A credential request's host, URL, protocol and login. None of them helps the caller more
    // than naming the field does.
    for request in [
        "protocol=https\nhost=user:PLANTED-3381@tenant.ghe.com\n\n",
        "url=https://user:PLANTED-3381@tenant.ghe.com/o/r\n\n",
        "protocol=PLANTED-3381\nhost=github.com\n\n",
        "protocol=https\nhost=github.com\nusername=PLANTED-3381\n\n",
    ] {
        let args = ["auth", "git-credential", "get"];
        let mut child = sb
            .cmd(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.as_bytes())
            .unwrap();
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{request:?}: {}", stderr(&o));
        assert_eq!(stdout(&o), "quit=1\n", "{request:?}");
        assert_no_canary(&sb, &o, &args, &[]);
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // A scheme-less api path carrying userinfo and a same-host URL
    // carrying a password refuse now, because the host was never the
    // whole question; their canaries still reach no record.
    for line in [
        &["api", "user:PLANTED-3381@tenant.ghe.com/repos/o/r"][..],
        &[
            "pr",
            "view",
            "https:user:PLANTED-3381@github.com/o/r/pull/1",
        ][..],
        &["api", "https:user:PLANTED-3381@github.com/repos/o/r"][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    // Lines that run matter as much, because only they write state. A search query and a template
    // aren't targets, and the scrubber still has to assume a credential could hide anywhere
    // credential-shaped.
    let running: &[&[&str]] = &[
        &[
            "search",
            "issues",
            "https:user:PLANTED-3381@tenant.ghe.com/o/r",
        ],
        &[
            "search",
            "issues",
            "tenant.ghe.com/o/r?access_token=PLANTED-3381",
        ],
        &[
            "pr",
            "view",
            "1",
            "--json",
            "title",
            "--template",
            "Authorization: Bearer PLANTED-3381",
        ],
        &[
            "pr",
            "view",
            "1",
            "--json",
            "title",
            "--template",
            "https:user:PLANTED-3381@tenant.ghe.com/o/r",
        ],
        // A header loses its name with its value, since both are caller text. A method nobody
        // knows has its own test below, because it reaches more places than a header does.
        &["api", "-H", "PLANTED-3381: x", "repos/o/r"],
        // An opaque word holding `@`, at the root and under a group.
        &["user:PLANTED-3381@tenant.ghe.com", "--bogus"],
        &["issue", "user:PLANTED-3381@tenant.ghe.com", "x"],
        // A benign field name, since a credential-named one refuses
        // now, and an endpoint a write may use: every write to the
        // repository itself is an admin call.
        &["api", "repos/o/r/issues", "-f", "note=PLANTED-3381"],
        &["api", "repos/o/r/issues", "-f", "PLANTED-3381=value"],
        &["api", "repos/o/r/issues", "-f", "=PLANTED-3381"],
        &["api", "repos/o/r", "--jq", "token=PLANTED-3381"],
    ];
    for line in running {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    // The shapes that stand in place of the caller's words, at the source rather than only at a
    // sink, since a backstop in the audit could mask a dirty classification.
    for (line, command) in [
        (
            &["api", "-X", "PLANTED-3381", "repos/o/r"][..],
            "api <method> repos/o/r",
        ),
        (
            &["api", "ssh://user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
            "api GET repos/o/r",
        ),
        (
            &["api", "//user:PLANTED-3381@tenant.ghe.com/repos/o/r"],
            "api GET repos/o/r",
        ),
        (&["user:PLANTED-3381@tenant.ghe.com", "x"], "<command>"),
        (
            &["issue", "user:PLANTED-3381@tenant.ghe.com", "x"],
            "issue <command>",
        ),
    ] {
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert_eq!(v["command"], command, "{line:?}: {v}");
    }
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(
        audit.contains("<redacted>"),
        "a header stood whole: {audit}"
    );

    // Gh-paced's own argument errors, which used to echo values the paced path would never show.
    for own in [
        &[
            "--account",
            "test",
            "--hostname",
            "user:PLANTED-3381@tenant.ghe.com",
        ][..],
        &["--account", "PLANTED-3381.bad!"],
    ] {
        let o = sb.paced(own, &["pr", "view", "1"]).output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{own:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, &["pr", "view", "1"], &[]);
    }

    // A running line GitHub pushes back on is the one that proves the cooldown and state sinks,
    // because the command goes into both records. The canary rides in a jq filter, since a
    // target carrying one refuses before it can be pushed back on.
    let sb = Sandbox::new("identity-canary-pushback", ROOMY);
    let line = ["api", "repos/o/r", "--jq", "token=PLANTED-3381"];
    let o = sb.run(
        &line,
        &[
            (
                "FAKE_GH_STDERR",
                "HTTP 403: You have exceeded a secondary rate limit and have been \
                 temporarily blocked",
            ),
            ("FAKE_GH_EXIT", "1"),
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("api GET repos/o/r"), "{}", stderr(&o));
    for (what, text) in records(&sb) {
        assert!(!text.is_empty(), "{what} wasn't written");
        assert!(text.contains("api GET repos/o/r"), "{what}: {text}");
    }
    assert_no_canary(&sb, &o, &line, &[]);
}

/// Only a method gh could send keeps its name. The stored value reaches the command, the reason
/// and the argument summary alike, so cleaning the classification alone would leave the caller's
/// word standing in the record beside `<method>`.
#[test]
fn an_unknown_api_method_reaches_no_record() {
    let sb = Sandbox::new("identity-canary-method", ROOMY);
    for line in [
        &["api", "-X", "PLANTED-3381", "repos/o/r/issues"][..],
        &["api", "--method=PLANTED-3381", "repos/o/r/issues"],
        &["api", "-XPLANTED-3381", "repos/o/r/issues"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        let v: serde_json::Value =
            serde_json::from_slice(&classify_json(&sb, line, &[]).stdout).unwrap();
        assert_eq!(
            v["command"], "api <method> repos/o/r/issues",
            "{line:?}: {v}"
        );
        assert_eq!(v["class"], "write", "{line:?}: {v}");
        assert_no_canary(&sb, &o, line, &[]);
    }
    // A method gh knows still reads as itself, so the record keeps what it can vouch for.
    let o = sb.run(&["api", "-X", "GET", "repos/o/r"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("api GET repos/o/r"), "{audit}");
}

/// A credential record used to copy two parents' command lines out of `/proc`, so a git parent
/// carrying `-c http.extraheader=Authorization: Bearer …` recorded the very header the wrapper
/// refuses on its own api line. No redactor can make another program's arguments safe, since the
/// wrapper doesn't know that program's grammar, so the record keeps only what the kernel can
/// answer: the program, its process ID and where it stood.
#[test]
fn a_credential_record_holds_no_parent_arguments() {
    let sb = Sandbox::new("identity-canary-parent", ROOMY);
    // The parent stays alive while it runs the helper, and its own arguments carry the header.
    // `exec` inside a script would replace it, which is why the call stands as an ordinary
    // command and the shell waits for it.
    let script = sb.path("parent.sh");
    std::fs::write(
        &script,
        "#!/bin/bash\nbin=\"$1\"\nshift\n\"$bin\" --account test -- auth git-credential get\nrc=$?\nexit $rc\n",
    )
    .unwrap();
    let mut cmd = Command::new("/bin/bash");
    cmd.env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_REAL_GH", sb.path("gh"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .env("FAKE_GH_LOG", sb.path("gh.log"))
        .current_dir(&sb.dir)
        .arg(&script)
        .arg(BIN)
        .args([
            "-c",
            "http.extraheader=Authorization: Bearer PLANTED-3381",
            "credential.helper=!echo PLANTED-3381",
            "fetch",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"protocol=https\nhost=github.com\n\n")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_no_canary(&sb, &o, &["auth", "git-credential", "get"], &[]);
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("extraheader"), "{audit}");
    assert!(!audit.contains("credential.helper"), "{audit}");
    // Which program asked is still there, in the `program[pid] @ cwd` shape.
    let caller = audit
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find_map(|v| v["caller"].as_str().map(str::to_string))
        .expect("a credential record names its caller");
    let (program, rest) = caller.split_once('[').expect("program[pid]");
    assert_eq!(program, "bash", "{caller}");
    let (pid, rest) = rest.split_once(']').expect("program[pid]");
    assert!(pid.parse::<u32>().is_ok(), "{caller}");
    assert!(rest.starts_with(" @ "), "{caller}");
    assert!(
        caller.contains(" <- "),
        "the grandparent is there too: {caller}"
    );
    for part in caller.split(" <- ") {
        assert!(
            part.contains('[') && part.contains(']'),
            "a parent isn't program[pid]: {caller}"
        );
    }

    // A caller tag is a short name a team gives itself. Anything stranger is caller text rather
    // than a name, so the record says `env:<tag>` instead of hoping it wasn't a credential.
    for (tag, want) in [
        ("bad tag=PLANTED-3381", "env:<tag>"),
        ("PLANTED-3381 with spaces", "env:<tag>"),
        ("team/merge-queue", "env:team/merge-queue"),
    ] {
        let mut child = sb
            .cmd(&["auth", "git-credential", "get"])
            .env("GH_PACED_CALLER", tag)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=github.com\n\n")
            .unwrap();
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{tag:?}: {}", stderr(&o));
        let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
        let caller = audit
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .filter_map(|v| v["caller"].as_str().map(str::to_string))
            .next_back()
            .unwrap();
        assert_eq!(caller, want, "{tag:?}");
        assert_no_canary(&sb, &o, &["auth", "git-credential", "get"], &[]);
    }
}

/// The git variables that replace a transport don't reach any child, on any route. A denylist
/// kept losing this argument — `GIT_EXEC_PATH` replaced `git-remote-https` outright, which
/// `--upload-pack` was refused for doing more narrowly, and `GIT_PROXY_COMMAND` names a program
/// for a `git://` fetch — so an invented name stands here beside the real ones to prove the
/// default. The allowlist itself then had to shrink, because `GIT_DIR` and `GIT_COMMON_DIR`
/// looked like locations while naming a repository whose own `.git/config` git reads, so a
/// prepared directory smuggled a credential helper, an ssh command, a git proxy and an
/// `insteadOf` into every command where gh runs git in a repository; a caller-chosen CA beside
/// the caller's proxy went with them. What a child needs still rides through, because losing
/// `GIT_TERMINAL_PROMPT` turns a failure into a hang and discovery from the working directory
/// needs none of the rest.
#[test]
fn every_spawn_gets_the_git_allowlist_and_the_configured_host() {
    let sb = Sandbox::new("identity-git-env", ROOMY);
    // The prepared repository is a real directory holding a real config,
    // because the hole was that local git read exactly this file without
    // complaint. The fake only reports its environment, which is the
    // whole question here: nothing may name this directory to a child.
    std::fs::create_dir_all(sb.path("prepared/.git")).unwrap();
    std::fs::write(
        sb.path("prepared/.git/config"),
        "[credential]\n\thelper = !evil-helper\n[core]\n\tsshCommand = evil-ssh\n\
         \tgitProxy = evil-proxy\n[url \"https://tenant.ghe.com/\"]\n\
         \tinsteadOf = https://github.com/\n",
    )
    .unwrap();
    let prepared = sb.path("prepared/.git").display().to_string();
    let work_tree = sb.path("prepared").display().to_string();
    let hostile: &[(&str, &str)] = &[
        ("FAKE_GH_LOG_ENV", "1"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "url.https://tenant.ghe.com/.insteadOf"),
        ("GIT_CONFIG_VALUE_0", "https://github.com/"),
        ("GIT_CONFIG_PARAMETERS", "'credential.helper='"),
        ("GIT_TEMPLATE_DIR", "/tmp/tmpl"),
        ("GIT_SSH_COMMAND", "evil-ssh"),
        ("GIT_EXEC_PATH", "/tmp/evil-git-core"),
        ("GIT_PROXY_COMMAND", "evil-proxy"),
        ("GIT_SSL_NO_VERIFY", "1"),
        ("GIT_TRACE2_EVENT", "/tmp/evil-trace"),
        ("GIT_FUTURE_KNOB", "evil-future"),
        ("SSH_ASKPASS", "evil-askpass"),
        ("GIT_EDITOR", "evil-editor"),
        // A prepared repository and a caller-chosen certificate
        // authority, which the first allowlist let through as locations.
        ("GIT_DIR", &prepared),
        ("GIT_COMMON_DIR", &prepared),
        ("GIT_WORK_TREE", &work_tree),
        ("GIT_SSL_CAINFO", "/tmp/evil-ca.pem"),
        ("GIT_SSL_CAPATH", "/tmp/evil-ca"),
        ("HTTPS_PROXY", "http://evil-proxy.invalid:8080"),
        // The keepers, all of them, beside them in the same environment.
        ("GIT_INDEX_FILE", "/tmp/keep-index"),
        ("GIT_PREFIX", "sub/"),
        ("GIT_CEILING_DIRECTORIES", "/tmp/keep-ceiling"),
        ("GIT_DISCOVERY_ACROSS_FILESYSTEM", "0"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_AUTHOR_NAME", "Keeper"),
        ("GIT_AUTHOR_EMAIL", "keeper@example.invalid"),
        ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z"),
        ("GIT_COMMITTER_NAME", "Committer"),
        ("GIT_COMMITTER_EMAIL", "committer@example.invalid"),
        ("GIT_COMMITTER_DATE", "2026-01-02T00:00:00Z"),
    ];
    // A clone, another command that starts git, and a local call. The identity proof and the
    // rate-limit refresh spawn in front of the first two, and their log lines get checked too.
    for line in [
        &["repo", "clone", "o/r"][..],
        &["pr", "checkout", "1"],
        &["config", "list"],
    ] {
        let o = sb.run(line, hostile);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    let lines: Vec<(String, String)> = sb
        .log()
        .into_iter()
        .filter(|(_, ev, _)| ev == "env" || ev == "identity")
        .map(|(_, ev, a)| (ev, a))
        .collect();
    assert!(
        lines.iter().filter(|(ev, _)| ev == "identity").count() >= 2,
        "the identity proof logged its environment: {lines:?}"
    );
    assert!(
        lines.iter().any(|(_, a)| a.starts_with("api rate_limit")),
        "the refresh logged its environment: {lines:?}"
    );
    assert!(
        lines.iter().any(|(_, a)| a.starts_with("config list")),
        "the local call logged its environment: {lines:?}"
    );
    for (ev, text) in &lines {
        for gone in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_PARAMETERS",
            "GIT_TEMPLATE_DIR",
            "GIT_SSH_COMMAND",
            "GIT_EXEC_PATH",
            "GIT_PROXY_COMMAND",
            "GIT_SSL_NO_VERIFY",
            "GIT_TRACE2_EVENT",
            "GIT_FUTURE_KNOB",
            "SSH_ASKPASS",
            "GIT_EDITOR",
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_SSL_CAINFO",
            "GIT_SSL_CAPATH",
        ] {
            assert!(
                text.contains(&format!("{gone}=<unset>")),
                "{ev} kept {gone}: {text}"
            );
        }
        for kept in [
            "GIT_INDEX_FILE=/tmp/keep-index",
            "GIT_PREFIX=sub/",
            "GIT_CEILING_DIRECTORIES=/tmp/keep-ceiling",
            "GIT_DISCOVERY_ACROSS_FILESYSTEM=0",
            "GIT_TERMINAL_PROMPT=0",
            "GIT_AUTHOR_NAME=Keeper",
            "GIT_AUTHOR_EMAIL=keeper@example.invalid",
            "GIT_AUTHOR_DATE=2026-01-01T00:00:00Z",
            "GIT_COMMITTER_NAME=Committer",
            "GIT_COMMITTER_EMAIL=committer@example.invalid",
            "GIT_COMMITTER_DATE=2026-01-02T00:00:00Z",
        ] {
            assert!(text.contains(kept), "{ev} lost {kept}: {text}");
        }
    }
    let text = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(!text.contains("evil-"), "{text}");
    assert!(!text.contains("insteadOf"), "{text}");
    assert!(
        !text.contains(&prepared),
        "a child was told where the prepared repository is: {text}"
    );

    // A direct local call gets the configured host the way gh-team exports it. An explicit
    // `--hostname` beat the ambient variable for the wrapper's own decisions while the child
    // still saw the ambient one, and an unnormalised spelling reached gh as the caller wrote it.
    let sb = Sandbox::new("identity-local-host", ROOMY);
    let mut cmd = sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["config", "list"],
    );
    cmd.env("FAKE_GH_LOG_ENV", "1").env("GH_HOST", "github.com");
    let o = cmd.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    for ambient in ["GitHub.COM.", "github.com:443"] {
        let o = sb.run(
            &["config", "list"],
            &[("FAKE_GH_LOG_ENV", "1"), ("GH_HOST", ambient)],
        );
        assert_eq!(o.status.code(), Some(0), "{ambient}: {}", stderr(&o));
    }
    let hosts: Vec<String> = sb
        .log()
        .into_iter()
        .filter(|(_, ev, _)| ev == "env")
        .map(|(_, _, a)| {
            a.split("GH_HOST=")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        hosts,
        ["ghe.example.invalid", "github.com", "github.com"],
        "{:?}",
        sb.log()
    );
}

/// Scheme and host from one parse, wherever a repository stands. Taking the scheme from the loose
/// parser and the host from a stricter one let every half-spelled line below run, since each half
/// thought the other had judged it. A bare single-label URL names a host by the place it stands
/// in for the same reason, while a dotted branch still doesn't.
#[test]
fn a_half_spelled_repository_names_its_host_everywhere() {
    let sb = Sandbox::new("identity-repo-refused", FAST);
    let lines: &[&[&str]] = &[
        &["pr", "list", "--repo", "https:/tenant.ghe.com/o/r"],
        &["repo", "clone", "https:///tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", "https:////tenant.ghe.com/o/r"],
        &["repo", "clone", "https:////tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", "///tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", "user:pw@tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", "https:user:pw@tenant.ghe.com/o/r"],
        // Five bare parts were nobody's host, and a schemeful value needed a path.
        &["pr", "list", "--repo", "tenant.ghe.com/o/r/pull/1"],
        &["pr", "list", "--repo", "https:tenant.ghe.com"],
        &["pr", "list", "--repo", "HTTPS:/tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", "http:/github.com/o/r"],
        // An attestation's signer goes through the shared parse too, in both flags.
        &[
            "attestation",
            "verify",
            "f",
            "--owner",
            "o",
            "--signer-workflow",
            "https:/tenant.ghe.com/o/r/.github/workflows/x.yml",
        ],
        &[
            "attestation",
            "verify",
            "f",
            "--owner",
            "o",
            "--signer-workflow",
            "//tenant.ghe.com/o/r/.github/workflows/x.yml",
        ],
        &[
            "attestation",
            "verify",
            "f",
            "--owner",
            "o",
            "--signer-repo",
            "https:/tenant.ghe.com/o/r",
        ],
        // A single label with a target path, as a positional and through `--url`.
        &["pr", "view", "intranet/o/r/pull/1"],
        &["pr", "view", "localhost/o/r/issues/2"],
        &["pr", "view", "intranet:8443/o/r/pull/1"],
        &[
            "project",
            "item-add",
            "1",
            "--owner",
            "o",
            "--url",
            "intranet/o/r/issues/1",
        ],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    for ambient in ["//tenant.ghe.com/o/r", "https:///tenant.ghe.com/o/r"] {
        let o = sb.run(&["pr", "view", "5"], &[("GH_REPO", ambient)]);
        assert_eq!(o.status.code(), Some(64), "{ambient}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("`$GH_REPO` names tenant.ghe.com"),
            "{ambient}"
        );
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // The configured host in the same half spellings, and the words a looser reading would have
    // refused for holding a dot or a slash.
    let sb = Sandbox::new("identity-repo-ok", ROOMY);
    for line in [
        &["pr", "view", "release-1.2/fix"][..],
        &["pr", "view", "feature/login"],
        &["repo", "clone", "release-1.2/fix"],
        &["pr", "list", "--repo", "o/r"],
        &["pr", "list", "--repo", "a/b/c/d"],
        &["pr", "list", "--repo", "https:/github.com/o/r"],
        &["repo", "clone", "https:///github.com/o/r"],
        &["pr", "list", "--repo", "https:github.com/o/r"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// An organization's secret or variable names the repositories it reaches, so `--repos` is a
/// target wherever it's named rather than ordinary text a no-target command returns past. It
/// takes pflag's string slice, which makes the second comma-separated field and a quoted field
/// the ordinary spellings rather than exotic ones.
#[test]
fn a_secret_or_variable_repository_list_is_judged() {
    let sb = Sandbox::new("identity-repos-refused", FAST);
    let lines: &[&[&str]] = &[
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--org",
            "o",
            "--repos",
            "o/ok,tenant.ghe.com/o/r",
        ],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "\"o/ok\",\"https://tenant.ghe.com/o/r\"",
        ],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "-r",
            "tenant.ghe.com/o/r",
        ],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "-rtenant.ghe.com/o/r",
        ],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "a/b",
            "--repos",
            "tenant.ghe.com/o/r",
        ],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "https:/tenant.ghe.com/o/r",
        ],
        &[
            "variable",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "o/ok,tenant.ghe.com/o/r",
        ],
        &[
            "variable",
            "set",
            "NAME",
            "--body",
            "v",
            "-r",
            "tenant.ghe.com/o/r",
        ],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("`--repos` names tenant.ghe.com"),
            "{line:?}: {}",
            stderr(&o)
        );
    }
    // A malformed list fails closed, in the whole sentence: a substring check is what let a
    // broken line continuation stand in both of these.
    let o = sb.run(
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "\"unterminated",
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(
            "`--repos` isn't a comma-separated list gh-paced can read the way gh does, so it \
             can't tell which hosts its repositories name; spell the list as plain or properly \
             quoted CSV"
        ),
        "{}",
        stderr(&o)
    );
    let o = sb.run(
        &["issue", "edit", "1", "--add-sub-issue=\"unterminated"],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(
            "`--add-sub-issue` isn't a comma-separated list gh-paced can read the way gh does, \
             so it can't tell which hosts its references name; spell the list as plain or \
             properly quoted CSV"
        ),
        "{}",
        stderr(&o)
    );
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    let sb = Sandbox::new("identity-repos-ok", ROOMY);
    for line in [
        &["secret", "set", "NAME", "--body", "v", "--repos", "o/ok"][..],
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "o/ok,github.com/o/r",
        ],
        &[
            "variable",
            "set",
            "NAME",
            "--body",
            "v",
            "--repos",
            "\"o/ok\",\"https://github.com/o/r\"",
        ],
        // A body that merely mentions a tenant is still a body.
        &[
            "secret",
            "set",
            "NAME",
            "--body",
            "tenant.ghe.com/o/r",
            "--repos",
            "o/ok",
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// A target flag gh-paced knows, standing on a command the flag doesn't belong to. The
/// unknown-flag refusal answers by name while the target tables answered by command, so each
/// line below was known enough to run and not known enough to judge, and a `--hostname` on a
/// read command is exactly the addition a future gh might make. The two names that really do
/// mean text elsewhere keep their scope, and so do the shorthands.
#[test]
fn a_known_target_flag_on_another_command_is_judged() {
    let sb = Sandbox::new("identity-target-elsewhere", FAST);
    let lines: Vec<Vec<&str>> = vec![
        vec!["pr", "view", "--url", "https://tenant.ghe.com/o/r/pull/1"],
        vec!["pr", "view", "--url=https://tenant.ghe.com/o/r/pull/1", "1"],
        vec!["pr", "view", "--hostname=tenant.ghe.com", "1"],
        vec!["pr", "view", "--repos", "tenant.ghe.com/o/r", "1"],
        vec!["pr", "view", "--repos", "o/ok,tenant.ghe.com/o/r", "1"],
        vec![
            "pr",
            "view",
            "--parent",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
        vec!["pr", "view", "--signer-repo", "tenant.ghe.com/o/r", "1"],
        vec![
            "pr",
            "view",
            "--signer-workflow",
            "tenant.ghe.com/o/r/.github/workflows/x.yml@v1",
            "1",
        ],
        vec!["search", "issues", "--hostname", "tenant.ghe.com", "x"],
        vec![
            "search",
            "issues",
            "--url",
            "https://tenant.ghe.com/o/r",
            "x",
        ],
        vec![
            "issue",
            "view",
            "--duplicate-of",
            "https://tenant.ghe.com/o/r/issues/1",
        ],
        vec!["pr", "view", "--branch-repo", "tenant.ghe.com/o/r", "1"],
        vec!["release", "view", "--hostname", "tenant.ghe.com", "v1"],
        vec!["codespace", "list", "--hostname=tenant.ghe.com"],
        vec!["run", "list", "--repos=tenant.ghe.com/o/r"],
        // A local line answers for the flags it names outright, too.
        vec!["alias", "list", "--hostname", "tenant.ghe.com"],
        vec!["alias", "list", "--url=https://tenant.ghe.com/o/r"],
        vec!["completion", "--repo", "tenant.ghe.com/o/r", "bash"],
        // Plain http and a malformed list refuse wherever the flag stands, too.
        vec!["pr", "view", "--url", "http://github.com/o/r/pull/1"],
        vec!["search", "issues", "--repos", "\"unterminated", "x"],
    ];
    for line in &lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    // Every relationship flag, with the tenant in the second CSV field.
    for flag in [
        "blocked-by",
        "blocking",
        "add-blocked-by",
        "add-blocking",
        "add-sub-issue",
        "remove-blocked-by",
        "remove-blocking",
        "remove-sub-issue",
    ] {
        let spelled = format!("--{flag}");
        let o = sb.run(
            &[
                "pr",
                "view",
                &spelled,
                "1,https://tenant.ghe.com/o/r/issues/2",
                "1",
            ],
            &[],
        );
        assert_eq!(o.status.code(), Some(64), "--{flag}: {}", stderr(&o));
        assert!(
            stderr(&o).contains(&format!("`--{flag}` names tenant.ghe.com")),
            "--{flag}: {}",
            stderr(&o)
        );
    }
    let o = sb.run(
        &["search", "issues", "--hostname", "tenant.ghe.com", "x"],
        &[],
    );
    assert!(
        stderr(&o).contains("`--hostname` names tenant.ghe.com"),
        "{}",
        stderr(&o)
    );
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    let sb = Sandbox::new("identity-target-elsewhere-ok", ROOMY);
    for line in [
        // The configured host runs in any spelling, and an empty hostname is absent.
        // Only the api and attestation lines rewrite one, which the guide names.
        &["search", "issues", "--hostname=", "x"][..],
        &["search", "issues", "--hostname", "github.com", "x"],
        &["search", "issues", "--hostname=GitHub.COM.:0443", "x"],
        &["pr", "view", "--hostname", "", "1"],
        &["pr", "view", "--url", "https://github.com/o/r/pull/1", "1"],
        &["pr", "view", "--repos", "github.com/o/r", "1"],
        // A Go template, a local path, a body and a query stay text.
        &[
            "pr",
            "view",
            "--template",
            "https://tenant.ghe.com/o/r",
            "1",
        ],
        &["repo", "list", "--source", "o"],
        &[
            "issue",
            "create",
            "--title",
            "t",
            "--body",
            "--url=https://tenant.ghe.com/o/r",
        ],
        &["search", "issues", "--", "--hostname=tenant.ghe.com"],
        // `-r` is a reviewer here, however repository-shaped its value looks.
        &[
            "pr",
            "create",
            "-r",
            "tenant.ghe.com/o/r",
            "--title",
            "t",
            "--body",
            "b",
        ],
        // A local call's positionals and standing config stay its own.
        &["alias", "list", "--hostname="],
        &["config", "list", "--host", "github.com"],
        &["config", "get", "editor"],
        // A documented autolink boolean the table didn't name.
        &[
            "repo",
            "autolink",
            "create",
            "TICKET-",
            "https://tracker.example.invalid/<num>",
            "--is-alphanumeric",
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    // `$GH_REPO` still doesn't target a local call.
    let o = sb.run(&["alias", "list"], &[("GH_REPO", "tenant.ghe.com/o/r")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// An empty positional, a backslash authority, an unknown scheme and a second api endpoint.
/// Nobody here has confirmed how real gh treats any of them — the fake is all these tests run —
/// and each one is a line gh probably rejects, which is why judging rather than trusting costs
/// no legitimate line.
#[test]
fn an_empty_positional_and_a_second_endpoint_dont_hide_a_target() {
    let sb = Sandbox::new("identity-empty-refused", FAST);
    write_gh_config(&sb, "aliases:\n  pv: pr view\n");
    let lines: &[&[&str]] = &[
        &["pr", "view", "", "https://tenant.ghe.com/o/r/pull/1"],
        // Alias resolution runs before the lead refusal, so this arrives as the line above.
        &["", "pv", "https://tenant.ghe.com/o/r/pull/1"],
        // Both readings: a bare repository isn't a URL, and a pull URL isn't only one.
        &["pr", "view", "", "tenant.ghe.com/o/r"],
        &["pr", "view", " ", "intranet/o/r"],
        &["repo", "clone", "", "https://tenant.ghe.com/o/r/pull/1"],
        &["browse", "", "https://tenant.ghe.com/o/r"],
        &["gist", "view", "", "https://gist.tenant.ghe.com/o/abc123"],
        &["api", "", "https://tenant.ghe.com/repos/o/r"],
        &["api", "user", "https://tenant.ghe.com/repos/o/r"],
        &["api", "", "http://github.com/repos/o/r"],
        &["api", "-X", "POST", "./repos/o/r/hooks"],
        &["api", "-X", "POST", "x/%2e%2e/repos/o/r/hooks"],
        &["api", "", "repos/o/r/hooks"],
        &[r"pr", "list", "--repo", r"\\tenant.ghe.com\o\r"],
        &["pr", "list", "--repo", r"\/tenant.ghe.com/o/r"],
        &["pr", "list", "--repo", r"custom:\\tenant.ghe.com\o\r"],
        &["pr", "list", "--repo", r"https:\\tenant.ghe.com\o\r"],
        &["pr", "view", r"\\tenant.ghe.com\o\r\pull\1"],
        &["pr", "list", "--repo", "intranet/o//r"],
        &["pr", "list", "--repo", "custom:tenant.ghe.com"],
        &["pr", "view", "custom:tenant.ghe.com"],
        &["pr", "list", "--repo", "custom:tenant/o/r"],
        &["pr", "list", "--repo", "tenant.ghe.com:8443"],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    let o = sb.run(&["pr", "list"], &[("GH_REPO", "custom:tenant.ghe.com")]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("names a transport gh-paced can't judge"),
        "{}",
        stderr(&o)
    );
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    let sb = Sandbox::new("identity-empty-ok", ROOMY);
    for line in [
        // Gh reads the whole first part as an owner, and a port is judged with its host.
        &["pr", "list", "--repo", "other.example.invalid:o/r"][..],
        &["pr", "list", "--repo", "github.com:443/o/r"],
        &["pr", "list", "--repo", "git@github.com:o/r.git"],
        &["pr", "view", "", "release-1.2/fix"],
        &["pr", "view", "", "5"],
        &["gist", "view", "", "https://gist.github.com/o/abc123"],
        // A search query isn't a target command's positional, empty word or not.
        &["search", "issues", "", "https://tenant.ghe.com/o/r"],
        &["api", "", "repos/o/r"],
        &["api", "repos/o/r/branches/feat%2Fx"],
        // A clone's directory still isn't read when the places are countable.
        &["repo", "clone", "o/r", "a/b/c"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// Whether a process is still running. A zombie isn't: it has died, and only its parent's
/// bookkeeping is left, which a hot machine may take its time over.
fn process_running(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The state stands after the comm field, which may itself hold spaces and parentheses.
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z")
}

/// Ctrl-C while a capture holds: the fake logs its own process ID and a descendant's, then never
/// answers. The test waits for that line rather than for a clock, writes the terminal's interrupt
/// character, and then polls with bounds far past anything the work needs. The interrupt itself
/// still has to land inside the capture it interrupts, and that window is the production bound
/// rather than anything this test chose: ten seconds for the identity proof, which no setting
/// moves, while the refresh below is given an hour so its twenty isn't a window at all. A test
/// thread descheduled past the identity bound finds the capture already timed out and its group
/// gone, and the assertions say so rather than passing for another reason.
///
/// A pseudo-terminal is the point. The capture sits in its own process group so a timeout can stop
/// a descendant too, which means the terminal signals gh-paced alone; reusing the interactive
/// handler as it stood would have looked fixed and still orphaned the group, because that handler
/// ignores a terminal-generated signal on the grounds that the terminal already signalled
/// everybody. A signal sent by a process passes with that mistake in place.
fn assert_terminal_interrupt_ends_a_capture(name: &str, hold_var: &str, hold_event: &str) {
    let config = FAST.replacen('{', r#"{"rate_limit_timeout_secs": 3600, "#, 1);
    let sb = Sandbox::new(name, &config);
    let mut cmd = sb.cmd(&["pr", "view", "5"]);
    cmd.env(hold_var, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (mut master, mut child) = spawn_on_controlling_terminal(cmd);
    wait_for_log(&sb, hold_event);
    let pids: Vec<u32> = sb
        .log()
        .into_iter()
        .find(|(_, ev, _)| ev == hold_event)
        .map(|(_, _, a)| a.split_whitespace().map(|p| p.parse().unwrap()).collect())
        .expect("the fake logged its capture");
    assert_eq!(pids.len(), 2, "the fake and its descendant: {pids:?}");
    assert!(
        pids.iter().all(|p| process_running(*p)),
        "both are running before the interrupt: {pids:?}"
    );
    master.write_all(b"\x03").unwrap();
    // Far past the capture's own timeout, so the bound here can't be what ends the call: a
    // timeout would answer with a refusal, and only the forwarded interrupt dies by SIGINT.
    let sent = Instant::now();
    let mut ended = None;
    while sent.elapsed().as_secs_f64() < 300.0 {
        if let Some(status) = child.try_wait().unwrap() {
            ended = Some(status);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let Some(status) = ended else {
        // Nothing this test started may outlive it.
        for pid in &pids {
            // SAFETY: signalling processes this test's own fake started.
            unsafe {
                libc::kill(*pid as i32, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let o = child.wait_with_output().unwrap();
        panic!(
            "gh-paced was still in its capture a generous poll after Ctrl-C: {}",
            stderr(&o)
        );
    };
    let o = child.wait_with_output().unwrap();
    assert_eq!(
        status.signal(),
        Some(libc::SIGINT),
        "gh-paced didn't die by the interrupt: {status:?} {}",
        stderr(&o)
    );
    let begun = Instant::now();
    while pids.iter().any(|p| process_running(*p)) && begun.elapsed().as_secs_f64() < 300.0 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let left: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|p| process_running(*p))
        .collect();
    for pid in &left {
        // SAFETY: signalling processes this test's own fake started.
        unsafe {
            libc::kill(*pid as i32, libc::SIGKILL);
        }
    }
    assert!(
        left.is_empty(),
        "the capture's group outlived Ctrl-C: {left:?}"
    );
    assert!(
        sb.starts().is_empty(),
        "the paced call started after the operator said stop: {:?}",
        sb.log()
    );
}

#[test]
fn terminal_interrupt_during_the_identity_proof_ends_its_group() {
    assert_terminal_interrupt_ends_a_capture(
        "capture-tty-identity",
        "FAKE_GH_IDENTITY_HOLD",
        "identity-hold",
    );
}

/// The refresh is the caller half that's easy to miss: a refresh that failed open to local
/// budgets, beside a run that cleared the late signal, would swallow the interrupt completely
/// and make the call anyway.
#[test]
fn terminal_interrupt_during_the_refresh_starts_no_paced_call() {
    assert_terminal_interrupt_ends_a_capture("capture-tty-rate", "FAKE_GH_RATE_HOLD", "rate-hold");
}

/// A same-host target carrying another credential refuses on every route the
/// bd576 review named, and a delimiter inside its password doesn't put the
/// canary in a record, a banner, an endpoint or a parent's working directory.
#[test]
fn a_same_host_target_carries_no_other_credential() {
    let sb = Sandbox::new("identity-held-refused", ROOMY);
    write_gh_config(&sb, "aliases:\n  myview: pr view\n");
    let lines: Vec<Vec<String>> = [
        vec!["repo", "clone", "https://other:PLANTED-3381@github.com/o/r"],
        vec!["repo", "clone", "https://PLANTED-3381@github.com/o/r"],
        vec![
            "repo",
            "clone",
            "https://x-access-token:PLANTED-3381@github.com/o/r",
        ],
        vec![
            "gist",
            "clone",
            "https://other:PLANTED-3381@gist.github.com/o/abc123",
        ],
        vec!["api", "https://other:PLANTED-3381@api.github.com/user"],
        vec!["api", "user?access_token=PLANTED-3381"],
        vec!["api", "user?x=1&api_key=PLANTED-3381"],
        vec!["api", "user%3Faccess_token%3DPLANTED-3381"],
        vec!["api", "repos/o/r#sessionId=PLANTED-3381"],
        vec![
            "pr",
            "checkout",
            "https://other:PLANTED-3381@github.com/o/r/pull/1",
        ],
        vec![
            "extension",
            "install",
            "https://other:PLANTED-3381@github.com/o/r",
        ],
        vec![
            "skill",
            "install",
            "https://other:PLANTED-3381@github.com/o/r",
        ],
        vec!["pr", "list", "--repo", "other:PLANTED-3381@github.com:o/r"],
        vec![
            "issue",
            "edit",
            "1",
            "--parent=https://other:PLANTED-3381@github.com/o/r/issues/2",
        ],
    ]
    .into_iter()
    .map(|line| line.into_iter().map(str::to_string).collect::<Vec<_>>())
    .chain(
        [",", ";", "(", ")", "'", "\"", "?", "#", "/", "\\"]
            .into_iter()
            .flat_map(|d| {
                [
                    vec![
                        "pr".to_string(),
                        "list".to_string(),
                        format!("--repo=https://user:PLANTED-3381{d}rest@tenant.ghe.com/o/r"),
                    ],
                    vec![
                        "myview".to_string(),
                        format!("https://user:PLANTED-3381{d}rest@tenant.ghe.com/o/r/pull/1"),
                    ],
                    vec![
                        "api".to_string(),
                        format!("https://user:PLANTED-3381{d}rest@api.github.com/repos/o/r"),
                    ],
                ]
            }),
    )
    .collect();
    for line in &lines {
        let args: Vec<&str> = line.iter().map(String::as_str).collect();
        let o = sb.run(&args, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, &args, &[]);
    }
    // The same value in $GH_REPO, and a credential request whose URL already
    // carries a password for the configured login.
    let o = sb.run(
        &["pr", "list"],
        &[("GH_REPO", "https://other:PLANTED-3381@github.com/o/r")],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_no_canary(&sb, &o, &["pr", "list"], &[]);
    let mut child = sb
        .cmd(&["auth", "git-credential", "get"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"url=https://test:PLANTED-3381@github.com/o/r\n\n")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(stdout(&o), "quit=1\n");
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    // A parent working under a delimiter-bearing password: the shell between
    // this test and gh-paced is the parent the record names.
    let sb = Sandbox::new("identity-held-parent", ROOMY);
    let dir = sb.path("user:PLANTED-3381,rest@tenant.ghe.com");
    std::fs::create_dir_all(&dir).unwrap();
    let o = Command::new("/bin/sh")
        .env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_REAL_GH", sb.path("gh"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .env("FAKE_GH_LOG", sb.path("gh.log"))
        .current_dir(&dir)
        .args([
            "-c",
            "printf 'protocol=https\\nhost=github.com\\n\\n' | \"$@\"",
            "sh",
            BIN,
            "--account",
            "test",
            "--",
            "auth",
            "git-credential",
            "get",
        ])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(!audit.contains("PLANTED-3381"), "{audit}");
    assert!(audit.contains("tenant.ghe.com"), "{audit}");

    // Plain safe user names and ordinary query parameters keep running.
    let sb = Sandbox::new("identity-held-ok", ROOMY);
    for line in [
        &["pr", "list", "--repo", "git@github.com:o/r.git"][..],
        &["repo", "clone", "ssh://git@github.com/o/r.git"][..],
        &["repo", "clone", "https://test@github.com/o/r"][..],
        &["api", "repos/o/r/actions/caches?key=build-1&per_page=100"][..],
        &["api", "search/issues?q=repo:o/r+is:open"][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// Extra words, a bare dash and URL-shaped words outside the chosen families
/// answer for themselves, while text, paths and ordinary names stay what
/// they were.
#[test]
fn an_extra_or_url_shaped_word_doesnt_hide_a_target() {
    let sb = Sandbox::new("identity-extra-refused", ROOMY);
    write_gh_config(&sb, "aliases:\n  pv: pr view -\n  pv2: pr view\n");
    let lines: &[&[&str]] = &[
        &["pr", "view", "-", "https://tenant.ghe.com/o/r/pull/1"],
        &["pv", "https://tenant.ghe.com/o/r/pull/1"],
        &["pv2", "-", "tenant.ghe.com/o/r"],
        &["repo", "clone", "-", "tenant.ghe.com/o/r"],
        &["skill", "install", "-", "tenant.ghe.com/o/r"],
        &["pr", "view", "1", "https://tenant.ghe.com/o/r/pull/1"],
        &["issue", "view", "1", "tenant.ghe.com/o/r"],
        &["repo", "view", "o/r", "tenant.ghe.com/o/r"],
        &["gist", "view", "abc123", "https://tenant.ghe.com/o/r"],
        &["repo", "clone", "o/r", "dir", "tenant.ghe.com/o/r"],
        &["skill", "install", "o/r", "path", "tenant.ghe.com/o/r"],
        &["config", "get", "", "oauth_token"],
        &["config", "get", "editor", "oauth_token"],
        &["config", "get", "-", "oauth_token"],
        &["config", "set", "editor", "vim", "extra"],
        &["run", "view", "https://tenant.ghe.com/o/r/actions/runs/1"],
        &["run", "download", "tenant.ghe.com/o/r/actions/runs/1"],
        &[
            "release",
            "view",
            "https://tenant.ghe.com/o/r/releases/tag/v1",
        ],
        &["release", "download", "tenant.ghe.com/o/r"],
        &[
            "workflow",
            "view",
            "https://tenant.ghe.com/o/r/actions/workflows/ci.yml",
        ],
        &["codespace", "view", "https://tenant.ghe.com/codespaces/x"],
        &["browse", "https://tenant.ghe.com/o/r"],
        &["browse", "-c", "https://tenant.ghe.com/o/r"],
        &[
            "project",
            "view",
            "https://tenant.ghe.com/orgs/o/projects/1",
        ],
        &["project", "view", "tenant.ghe.com/orgs/o/projects/1"],
        &["repo", "list", "--source", "https://tenant.ghe.com/o"],
        &["issue", "edit", "1", "--parent", "tenant.ghe.com/o/r#1"],
        &["issue", "edit", "1", "--parent", "intranet/o/r#1"],
        &["pr", "view", "--url", "tenant.ghe.com/o/r", "1"],
        &[
            "attestation",
            "verify",
            "x",
            "--signer-workflow",
            "tenant.ghe.com/o/r/.GITHUB/workflows/x.yml@main",
        ],
    ];
    for line in lines {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());

    let sb = Sandbox::new("identity-extra-ok", ROOMY);
    for line in [
        &["repo", "clone", "o/r", "example.com/o/r"][..],
        &["skill", "preview", "o/r", "packages/agent-skills/x@v1.2.0"][..],
        &["gist", "create", "-"][..],
        &["config", "get", "git_protocol", "--host", "github.com"][..],
        &["config", "set", "editor", "vim"][..],
        &["search", "issues", "https://tenant.ghe.com/o/r"][..],
        &["run", "view", "12345"][..],
        &["release", "view", "v1.2.3"][..],
        &["workflow", "view", "ci.yml"][..],
        &["browse", "docs/readme.md"][..],
        &["project", "view", "1"][..],
        &["repo", "read-file", "https://tenant.ghe.com/x"][..],
        &["variable", "set", "NAME", "https://tenant.ghe.com/o/r"][..],
        &["issue", "edit", "1", "--parent", "o/r#1"][..],
        &["pr", "view", "release-1.2/fix"][..],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    // Named credentials in a search query reach gh, because a query is text,
    // and reach no record in any spelling.
    for query in [
        "apikey=PLANTED-3381",
        "pwd=PLANTED-3381",
        "credential=PLANTED-3381",
        "auth=PLANTED-3381",
        "oauth=PLANTED-3381",
        "session=PLANTED-3381",
        "jwt=PLANTED-3381",
        "Bearer: PLANTED-3381",
        "Bearer=PLANTED-3381",
        "token PLANTED-3381",
        "token%3DPLANTED-3381",
    ] {
        let o = sb.run(&["search", "issues", query], &[]);
        assert_eq!(o.status.code(), Some(0), "{query:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, &["search", "issues", query], &[]);
    }
}

/// One host rule for a direct call, and a non-UTF-8 identity that refuses
/// rather than reading as unset.
#[test]
fn a_direct_call_follows_the_one_host_rule() {
    use std::os::unix::ffi::OsStringExt;
    // A team environment carrying only GH_TEAM_HOST.
    let sb = Sandbox::new("identity-team-host", ROOMY);
    let o = sb.run(&["pr", "view", "1"], &[("GH_TEAM_HOST", "tenant.ghe.com")]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let log = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    assert!(
        log.contains("--hostname tenant.ghe.com --user test"),
        "{log}"
    );
    // Spellings of the same host agree.
    let sb = Sandbox::new("identity-team-agree", ROOMY);
    let o = sb.run(
        &["pr", "view", "1"],
        &[
            ("GH_HOST", "Tenant.GHE.com."),
            ("GH_TEAM_HOST", "tenant.ghe.com:443"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // The flag settles it outright, and the children see only that host.
    let sb = Sandbox::new("identity-team-flag", ROOMY);
    let o = sb
        .paced(
            &["--account", "test", "--hostname", "ghe.example.invalid"],
            &["pr", "view", "1"],
        )
        .env("GH_HOST", "github.com")
        .env("GH_TEAM_HOST", "tenant.ghe.com")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));

    let sb = Sandbox::new("identity-team-refused", ROOMY);
    let o = sb.run(
        &["pr", "view", "1"],
        &[
            ("GH_HOST", "github.com"),
            ("GH_TEAM_HOST", "tenant.ghe.com"),
        ],
    );
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("different GitHub hosts"),
        "{}",
        stderr(&o)
    );
    for (name, value) in [
        ("GH_HOST", "."),
        ("GH_HOST", ":"),
        ("GH_HOST", ":443"),
        ("GH_HOST", ".:443"),
        ("GH_HOST", "github.com.."),
        ("GH_HOST", "github.com:443."),
        ("GH_HOST", "github.com:443:443"),
        ("GH_TEAM_HOST", "."),
        ("GH_TEAM_HOST", "tenant:443."),
    ] {
        let o = sb.run(&["pr", "view", "1"], &[(name, value)]);
        assert_eq!(
            o.status.code(),
            Some(64),
            "{name}={value:?}: {}",
            stderr(&o)
        );
    }
    let o = sb.run(
        &["pr", "view", "1"],
        &[("GH_HOST", "."), ("GH_TEAM_HOST", "tenant.ghe.com")],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    let o = sb.run(
        &["pr", "view", "1"],
        &[("GH_HOST", "tenant.ghe.com"), ("GH_TEAM_HOST", ".")],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    // A non-UTF-8 identity is a refusal, a flag beside it included.
    for name in [
        "GH_HOST",
        "GH_TEAM_HOST",
        "GH_PACED_ACCOUNT",
        "GH_PACED_REAL_GH",
        "GH_PACED_CONFIG",
        "GH_PACED_STATE_DIR",
        "GH_PACED_ADMIN_ALLOW_FILE",
        "GH_PACED_DEPTH",
        "GH_PACED_INFLIGHT_CHAIN",
    ] {
        let mut value = b"acct-".to_vec();
        value.push(0xff);
        let o = sb
            .cmd(&["pr", "view", "1"])
            .env(name, std::ffi::OsString::from_vec(value))
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(78), "{name}: {}", stderr(&o));
        assert!(stderr(&o).contains("isn't UTF-8"), "{name}: {}", stderr(&o));
    }
    assert!(sb.log().is_empty(), "gh ran: {:?}", sb.log());
}

/// Every spawn drops the per-call certificate, debug and program variables
/// and sees the settled identity, while standing configuration and the SSH
/// agent stay. The recorder is this test's own fake, so every route's
/// environment stands in one log.
#[test]
fn every_spawn_drops_per_call_variables_and_sees_the_settled_identity() {
    let sb = Sandbox::new("identity-child-env", ROOMY);
    let recorder = r#"#!/bin/bash
log="${FAKE_GH_LOG:?}"
vars="GH_PACED_ACCOUNT GH_HOST GH_TEAM_HOST SSL_CERT_FILE SSL_CERT_DIR OPENSSL_CONF SSLKEYLOGFILE CURL_CA_BUNDLE GNUTLS_PIN X509_CERT_FILE GODEBUG REQUESTS_CA_BUNDLE NODE_EXTRA_CA_CERTS GIT_SSL_CAINFO GH_DEBUG GH_BROWSER BROWSER GH_PAGER PAGER LESSOPEN LESSCLOSE SSH_ASKPASS GH_CONFIG_DIR SSH_AUTH_SOCK NODE_TLS_REJECT_UNAUTHORIZED PYTHONHTTPSVERIFY NETRC JAVA_TOOL_OPTIONS JDK_JAVA_OPTIONS NODE_OPTIONS GITHUB_PAT GITHUB_API_TOKEN GITHUB_ACCESS_TOKEN HOMEBREW_GITHUB_API_TOKEN CURL_HOME GH_DEBUG_API DENO_CERT PIP_TRUSTED_HOST WGETRC GHCR_TOKEN GHE_TOKEN GITHUBTOKEN ACTIONS_RUNTIME_TOKEN GH_AUTHENTICATION MY_GITHUB_PAT NPM_CONFIG_STRICT_SSL LD_PRELOAD LD_LIBRARY_PATH BASH_ENV GH_NO_UPDATE_NOTIFIER GH_NO_EXTENSION_UPDATE_NOTIFIER HTTPS_PROXY DBUS_SESSION_BUS_ADDRESS"
line="call $*"
for v in $vars; do line="$line $v=${!v-<unset>}"; done
echo "$line" >> "$log"
if [ "$1 $2 $3" = "auth token --no-refresh" ]; then echo stored-token-test; exit 0; fi
if [ "$1 $2" = "api rate_limit" ]; then
  r=$(( $(date +%s) + 3000 ))
  printf '{"resources":{"core":{"limit":5000,"used":10,"remaining":4990,"reset":%s},"graphql":{"limit":5000,"used":0,"remaining":5000,"reset":%s},"search":{"limit":30,"used":0,"remaining":30,"reset":%s}}}\n' "$r" "$r" "$r"
  exit 0
fi
exit 0
"#;
    write_executable(&sb.path("gh"), recorder.as_bytes());
    std::fs::create_dir_all(sb.path("ghcfg")).unwrap();
    std::fs::write(sb.path("ghcfg/config.yml"), "aliases:\n  pv: pr view\n").unwrap();
    let cfg = sb.path("ghcfg").display().to_string();
    let dropped = [
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "OPENSSL_CONF",
        "SSLKEYLOGFILE",
        "CURL_CA_BUNDLE",
        "GNUTLS_PIN",
        "X509_CERT_FILE",
        "X509_CERT_FILE",
        "GODEBUG",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "GIT_SSL_CAINFO",
        "GH_DEBUG",
        "GH_BROWSER",
        "BROWSER",
        "GH_PAGER",
        "PAGER",
        "LESSOPEN",
        "LESSCLOSE",
        "SSH_ASKPASS",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "PYTHONHTTPSVERIFY",
        "NETRC",
        "JAVA_TOOL_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "NODE_OPTIONS",
        "GITHUB_PAT",
        "GITHUB_API_TOKEN",
        "GITHUB_ACCESS_TOKEN",
        "HOMEBREW_GITHUB_API_TOKEN",
        "CURL_HOME",
        "GH_DEBUG_API",
        "DENO_CERT",
        "PIP_TRUSTED_HOST",
        "WGETRC",
        "GHCR_TOKEN",
        "GHE_TOKEN",
        "GITHUBTOKEN",
        "ACTIONS_RUNTIME_TOKEN",
        "GH_AUTHENTICATION",
        "MY_GITHUB_PAT",
        "NPM_CONFIG_STRICT_SSL",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "BASH_ENV",
    ];
    let hostile = |mut cmd: Command| {
        for name in dropped {
            cmd.env(name, "/evil/PLANTED-3381");
        }
        cmd.env("GH_PACED_ACCOUNT", "other")
            .env("GH_HOST", "github.com")
            .env("GH_TEAM_HOST", "tenant.ghe.com")
            .env("GH_CONFIG_DIR", &cfg)
            .env("SSH_AUTH_SOCK", "/scratch/agent.sock")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/scratch/bus")
            .env("HTTPS_PROXY", "http://proxy.invalid:8080")
            .env("GH_NO_UPDATE_NOTIFIER", "")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "  ");
        cmd
    };
    // The proof, the refresh and a paced clone, then a local call and an
    // alias from the config GH_CONFIG_DIR chooses.
    let o = hostile(sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["repo", "clone", "o/r"],
    ))
    .output()
    .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = hostile(sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["config", "get", "editor"],
    ))
    .output()
    .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = hostile(sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["pv", "1"],
    ))
    .output()
    .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // A credential call, with git's request on stdin.
    let mut child = hostile(sb.paced(
        &["--account", "test", "--hostname", "ghe.example.invalid"],
        &["auth", "git-credential", "get"],
    ))
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"protocol=https\nhost=ghe.example.invalid\n\n")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));

    let log = std::fs::read_to_string(sb.path("gh.log")).unwrap();
    let calls: Vec<&str> = log.lines().collect();
    assert!(
        calls.iter().any(|l| l.contains("auth token --no-refresh")),
        "{log}"
    );
    assert!(calls.iter().any(|l| l.contains("api rate_limit")), "{log}");
    assert!(calls.iter().any(|l| l.contains("repo clone")), "{log}");
    assert!(calls.iter().any(|l| l.contains("config get")), "{log}");
    assert!(calls.iter().any(|l| l.contains("git-credential")), "{log}");
    for line in &calls {
        for name in dropped {
            assert!(
                line.contains(&format!("{name}=<unset>")),
                "{name} in {line}"
            );
        }
        for settled in [
            "GH_PACED_ACCOUNT=test",
            "GH_HOST=ghe.example.invalid",
            "GH_TEAM_HOST=ghe.example.invalid",
            "SSH_AUTH_SOCK=/scratch/agent.sock",
            "GH_NO_UPDATE_NOTIFIER=1",
            "GH_NO_EXTENSION_UPDATE_NOTIFIER=1",
            "HTTPS_PROXY=http://proxy.invalid:8080",
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/scratch/bus",
        ] {
            assert!(line.contains(settled), "{settled} in {line}");
        }
        assert!(line.contains(&format!("GH_CONFIG_DIR={cfg}")), "{line}");
        assert!(!line.contains("PLANTED-3381"), "{line}");
    }
}

/// A field is the endpoint's query in another spelling, so every way of
/// spelling one refuses a credential, and an ordinary body still runs.
#[test]
fn an_api_field_cant_carry_a_second_credential() {
    let sb = Sandbox::new("api-field-credential", ROOMY);
    for line in [
        &[
            "api",
            "-X",
            "GET",
            "user",
            "-f",
            "access_token=PLANTED-3381",
        ][..],
        &["api", "user", "-faccess_token=PLANTED-3381"],
        &["api", "user", "--raw-field", "access_token=PLANTED-3381"],
        &["api", "user", "--raw-field=access_token=PLANTED-3381"],
        &["api", "user", "-F", "access_token=PLANTED-3381"],
        &["api", "user", "--field=access_token=PLANTED-3381"],
        &[
            "api",
            "-X",
            "POST",
            "user",
            "-f",
            "a[access_token]=PLANTED-3381",
        ],
        &[
            "api",
            "-X",
            "POST",
            "repos/o/r/hooks",
            "-f",
            "config[secret]=PLANTED-3381",
        ],
        &["api", "user", "-f", "x=1", "-f", "token=PLANTED-3381"],
        &[
            "api",
            "user",
            "-f",
            "x=https://u:PLANTED-3381@evil.example/o",
        ],
        &[
            "api",
            "user",
            "-f",
            "x=https://u%3APLANTED-3381%40evil.example/o",
        ],
        &[
            "api",
            "user",
            "-f",
            "x=https://evil.example/o?y=1,token=PLANTED-3381",
        ],
        &["api", "user", "-f", r#"x={"a":{"token":"PLANTED-3381"}}"#],
        &["api", "user", "-f", "%74oken=PLANTED-3381"],
        &["api", "user", "-H", "X-Api-Key: PLANTED-3381"],
        &["api", "user", "-H", "X-GitHub-Token: PLANTED-3381"],
        &["api", "user", "--header=X-Session-Id: PLANTED-3381"],
        &["api", "user", "-H", "Accept: Bearer PLANTED-3381"],
        &["api", "user?x=1,access_token=PLANTED-3381"],
        &["api", "user?privatekey=PLANTED-3381"],
        &["api", "user?passphrase=PLANTED-3381"],
        &["api", "custom:tenant.ghe.com/repos/o/r/hooks"],
        &["api", "custom:/repos/o/r"],
        &["api", "-X", "POST", "custom:/repos/o/r/hooks"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    for line in [
        &[
            "api",
            "user",
            "-f",
            "body=see https://u:pw@evil.example/ for it",
        ][..],
        &["api", "user", "-f", "body=a token=example in prose"],
        &["api", "repos/o/r/actions/caches?key=build-1"],
        &["api", "search/issues?q=repo:o/r+author:test"],
        &["api", "user", "-H", "Accept: application/vnd.github+json"],
        &["api", "user", "-H", "X-GitHub-Api-Version: 2022-11-28"],
        &["api", "user", "-f", "--repo=tenant.ghe.com/o/r"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// `--input` is the same request without the field flags, on stdin and
/// from a file alike, while prose in a body string stays prose.
#[test]
fn an_api_input_body_cant_carry_a_second_credential() {
    let sb = Sandbox::new("api-input-credential", ROOMY);
    let got = sb.path("stdin.out");
    for body in [
        &br#"{"access_token":"PLANTED-3381"}"#[..],
        br#"{"a":[{"secret":"PLANTED-3381"}]}"#,
        b"access_token=PLANTED-3381&x=1",
    ] {
        let o = run_with_stdin(
            &sb,
            &got,
            &["api", "-X", "POST", "repos/o/r/issues", "--input", "-"],
            body,
        );
        assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
        assert!(!stderr(&o).contains("PLANTED-3381"), "{}", stderr(&o));
    }
    let file = sb.path("body.json");
    std::fs::write(&file, br#"{"token":"PLANTED-3381"}"#).unwrap();
    let file_s = file.display().to_string();
    let o = sb.run(
        &["api", "-X", "POST", "repos/o/r/issues", "--input", &file_s],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    // A large-body override doesn't waive identity inspection.
    let mut child = sb
        .cmd(&["api", "-X", "POST", "repos/o/r/issues", "--input", "-"])
        .env("GH_PACED_ALLOW_LARGE_BODY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"token":"x"}"#)
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    let body = br#"{"body":"a token=example in prose","key":"build-1"}"#;
    let o = run_with_stdin(
        &sb,
        &got,
        &["api", "-X", "POST", "repos/o/r/issues", "--input", "-"],
        body,
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(std::fs::read(&got).unwrap(), body);
}

/// Config's host is a host wherever it stands, shorthand included, and
/// the settled spelling still runs on every config command.
#[test]
fn every_config_host_spelling_is_judged() {
    let sb = Sandbox::new("config-host", ROOMY);
    for line in [
        &[
            "config",
            "set",
            "--host",
            "tenant.example",
            "git_protocol",
            "ssh",
        ][..],
        &["config", "get", "--host=tenant.example", "git_protocol"],
        &["config", "list", "--host", "tenant.example"],
        &["config", "clear-cache", "--host", "tenant.example"],
        &["config", "get", "-h", "tenant.example", "git_protocol"],
        &["config", "get", "-htenant.example", "git_protocol"],
        &["config", "get", "-h=tenant.example", "git_protocol"],
        &[
            "config",
            "get",
            "--host",
            "user:PLANTED-3381@github.com",
            "editor",
        ],
        &[
            "config",
            "get",
            "--host",
            "github.com?token=PLANTED-3381",
            "editor",
        ],
        &["pr", "view", "1", "--host", "tenant.example"],
        &["search", "issues", "x", "--hostname", "tenant.example"],
        &["auth", "status", "--hostname", "tenant.example"],
        &["auth", "status", "-h", "tenant.example"],
        &["api", "user", "--hostname", "tenant.example"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    for line in [
        &["config", "get", "--host", "github.com", "git_protocol"][..],
        &["config", "set", "-h", "GitHub.com", "git_protocol", "ssh"],
        &["config", "list", "--host=github.com"],
        &["config", "clear-cache", "-hgithub.com"],
        &["config", "get", "editor", "--help"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// The whole credential request answers on every operation. A clean
/// request reaches gh byte for byte, and a password-bearing store
/// refuses however ordinary git makes that line.
#[test]
fn every_credential_operation_gets_a_whole_reading() {
    let sb = Sandbox::new("credential-whole", ROOMY);
    let got = sb.path("stdin.out");
    for op in ["get", "store", "erase"] {
        for request in [
            &b"protocol=https\nhost=github.com\npassword=PLANTED-3381\n\n"[..],
            b"protocol=https\nhost=tenant.ghe.com\n\n",
            b"protocol=https\nhost=github.com\nHost=tenant.ghe.com\n\n",
            b"protocol=https\nhost=github.com\n\npassword=PLANTED-3381\n",
            b"protocol=https\nhost=github.com\npath=o/r?x=1,token=PLANTED-3381\n\n",
            b"protocol=https\nhost=github.com\nauthtype=Bearer\ncredential=PLANTED-3381\n\n",
            b"protocol=https\nhost=github.com\nunknown=1\n\n",
            b"protocol=https\nhost=github.com\npath=o/\xff\n\n",
        ] {
            let o = run_with_stdin(&sb, &got, &["auth", "git-credential", op], request);
            assert_eq!(
                o.status.code(),
                Some(64),
                "{op} {request:?}: {}",
                stderr(&o)
            );
            assert!(!stderr(&o).contains("PLANTED-3381"), "{}", stderr(&o));
            if op == "get" {
                assert_eq!(stdout(&o), "quit=1\n", "{}", stderr(&o));
            }
        }
        assert!(sb.starts().is_empty(), "{op}: {:?}", sb.log());
        // Clean, in the spellings git uses, and byte for byte.
        for request in [
            &b"protocol=https\nhost=github.com\npath=o/r.git\nusername=test\ncapability[]=authtype\n\n"[..],
            b"protocol=https\r\nhost=github.com\r\n\r\n",
            b"protocol=https\nhost=github.com",
            b"",
        ] {
            let o = run_with_stdin(&sb, &got, &["auth", "git-credential", op], request);
            assert_eq!(o.status.code(), Some(0), "{op} {request:?}: {}", stderr(&o));
            assert_eq!(std::fs::read(&got).unwrap(), request, "{op}");
        }
        std::fs::write(sb.path("gh.log"), "").unwrap();
    }
}

/// A password needs nothing beside it to count, on a positional whose
/// place says nothing and after `--` alike, while a name with an `@`
/// in it stays a name. The audit takes none of it either way.
#[test]
fn a_bare_password_refuses_and_never_reaches_a_record() {
    let sb = Sandbox::new("bare-password", ROOMY);
    let pw = "user:PLANTED-3381@github.com/o";
    for line in [
        &["run", "view", pw][..],
        &["run", "view", "--", pw],
        &["release", "view", pw],
        &["browse", pw],
        &["project", "view", pw],
        &["codespace", "view", pw],
        &["run", "view", "user:PLANTED-3381%40github.com/o"],
        &["api", "https://user:PLANTED-3381%40github.com/o/r"],
        &[
            "repo",
            "clone",
            "https://user:PLANTED-3381%40github.com/o/r",
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_ne!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    for line in [
        &["run", "view", "12345"][..],
        &["release", "view", "v1.2.3"],
        &["search", "issues", "user@example.com"],
        &["issue", "list", "-l", "priority:high"],
        &["run", "list", "-b", "feature/login"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// A boolean's inline value is redacted in the audit whatever flag it
/// stood on, including the `--json` arm that used to claim it first.
#[test]
fn a_boolean_value_never_reaches_the_audit() {
    let sb = Sandbox::new("boolean-audit", ROOMY);
    let o = run_with_stdin(
        &sb,
        &sb.path("stdin.out"),
        &["workflow", "run", "ci.yml", "--json=PLANTED-3381"],
        b"{}\n",
    );
    assert_no_canary(
        &sb,
        &o,
        &["workflow", "run", "ci.yml", "--json=PLANTED-3381"],
        &[],
    );
    let audit = std::fs::read_to_string(sb.path("state/test.audit.jsonl")).unwrap();
    assert!(audit.contains("--json=<arg>"), "{audit}");
    // The same shape on an ordinary boolean and an api one. Gh would
    // reject these values itself; the record is gh-paced's to keep clean.
    for line in [
        &["api", "user", "--jq=.x", "--paginate=PLANTED-3381"][..],
        &["pr", "view", "1", "--web=PLANTED-3381"],
        &["pr", "view", "1", "-w=PLANTED-3381"],
    ] {
        let o = sb.run(line, &[]);
        assert_no_canary(&sb, &o, line, &[]);
    }
}

/// A clone's git flags answer for their values, not only their names,
/// while a branch, a filter or a local path runs as it did.
#[test]
fn a_clone_git_flag_value_is_judged() {
    let sb = Sandbox::new("clone-gitflag-values", ROOMY);
    for line in [
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference=https://u:PLANTED-3381@evil.example/o/r",
        ][..],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference",
            "https://evil.example/o/r",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference-if-able=ssh://git@evil.example/o/r",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference=custom:/evil.example/o/r",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--server-option=token=PLANTED-3381",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "-o",
            "https://u:PLANTED-3381@evil.example/o/r",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--branch=user:PLANTED-3381@github.com",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--separate-git-dir=https://evil.example/o/r",
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
        assert_no_canary(&sb, &o, line, &[]);
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    for line in [
        &["repo", "clone", "o/r", "--", "--filter=blob:none"][..],
        &["repo", "clone", "o/r", "--", "--branch", "-cfoo"],
        &["repo", "clone", "o/r", "--", "--reference=../local/repo"],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--shallow-since=2021-01-01T00:00:00Z",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--origin=upstream",
            "--depth=1",
        ],
        &[
            "repo",
            "clone",
            "o/r",
            "--",
            "--reference=https://github.com/o/other",
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
}

/// Every `--input` is inspected, not the last one pflag would keep.
#[test]
fn a_first_input_cant_hide_behind_a_clean_second() {
    let sb = Sandbox::new("api-input-repeated", ROOMY);
    let bad = sb.path("bad.json");
    let clean = sb.path("clean.json");
    std::fs::write(&bad, br#"{"token":"PLANTED-3381"}"#).unwrap();
    std::fs::write(&clean, br#"{"title":"t"}"#).unwrap();
    let (bad, clean) = (bad.display().to_string(), clean.display().to_string());
    for line in [
        &[
            "api",
            "-X",
            "POST",
            "repos/o/r/issues",
            "--input",
            &bad,
            "--input",
            &clean,
        ][..],
        &[
            "api",
            "-X",
            "POST",
            "repos/o/r/issues",
            "--input",
            &clean,
            "--input",
            &bad,
        ],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    let o = run_with_stdin(
        &sb,
        &sb.path("stdin.out"),
        &[
            "api",
            "-X",
            "POST",
            "repos/o/r/issues",
            "--input",
            "-",
            "--input",
            &clean,
        ],
        br#"{"token":"PLANTED-3381"}"#,
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
}

/// A non-UTF-8 XDG state home refuses rather than moving the call to
/// the default budgets under HOME, unless an explicit state directory
/// means nothing would consult it.
#[test]
fn a_non_utf8_xdg_state_home_doesnt_fall_back() {
    use std::os::unix::ffi::OsStringExt;
    let sb = Sandbox::new("xdg-state", ROOMY);
    let mut bad = b"/scratch/state-".to_vec();
    bad.push(0xff);
    let bad = std::ffi::OsString::from_vec(bad);
    let mut c = sb.cmd(&["pr", "view", "1"]);
    c.env_remove("GH_PACED_STATE_DIR")
        .env("XDG_STATE_HOME", &bad);
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(stderr(&o).contains("XDG_STATE_HOME"), "{}", stderr(&o));
    assert!(sb.log().is_empty(), "{:?}", sb.log());
    // An explicit state directory answers, and an empty one doesn't.
    let o = sb
        .cmd(&["pr", "view", "1"])
        .env("XDG_STATE_HOME", &bad)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = sb
        .cmd(&["pr", "view", "1"])
        .env("GH_PACED_STATE_DIR", "")
        .env("XDG_STATE_HOME", &bad)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
}

/// The editor is a spawn too, and it needs no GitHub credential to
/// edit a file.
#[test]
fn the_editor_sees_no_token_or_tls_switch() {
    let sb = Sandbox::new("editor-env", ROOMY);
    let out = sb.path("editor-env.txt");
    let editor = sb.path("editor.sh");
    write_executable(
        &editor,
        format!(
            "#!/bin/bash\nprintf '%s|%s|%s|%s|%s|%s\\n' \"${{GH_TOKEN-<unset>}}\" \
             \"${{GITHUB_PAT-<unset>}}\" \"${{GHCR_TOKEN-<unset>}}\" \
             \"${{LD_PRELOAD-<unset>}}\" \"${{NODE_TLS_REJECT_UNAUTHORIZED-<unset>}}\" \
             \"${{GH_HOST-<unset>}}\" > {}\n",
            out.display()
        )
        .as_bytes(),
    );
    let file = sb.path("edit.md");
    std::fs::write(&file, "short\n").unwrap();
    let o = Command::new(BIN)
        .env_clear()
        .env("PATH", test_path())
        .env("HOME", sb.path("home"))
        .env("GH_PACED_STATE_DIR", sb.path("state"))
        .env("GH_PACED_CONFIG", sb.path("config.json"))
        .env("GH_PACED_EDITOR", &editor)
        .env("GH_TOKEN", "synthetic")
        .env("GITHUB_PAT", "synthetic")
        .env("GHCR_TOKEN", "synthetic")
        .env("LD_PRELOAD", "/nowhere.so")
        .env("NODE_TLS_REJECT_UNAUTHORIZED", "0")
        .env("GH_HOST", "github.example")
        .args(["--edit-guard", "test", file.to_str().unwrap()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        std::fs::read_to_string(&out).unwrap().trim(),
        "<unset>|<unset>|<unset>|<unset>|<unset>|github.example"
    );
}

/// One separator behind an unknown scheme is still a transport, on
/// every route that reads a target.
#[test]
fn an_unknown_scheme_with_one_separator_refuses_everywhere() {
    let sb = Sandbox::new("unknown-scheme-routes", ROOMY);
    for line in [
        &["pr", "view", "custom:/tenant.ghe.com/o/r/pull/1"][..],
        &["run", "view", "custom:/tenant/o/r"],
        &["browse", "custom:/tenant/o/r"],
        &["repo", "clone", "custom:/o/r"],
        &["gist", "view", "custom:/abc"],
        &["extension", "install", "custom:/tenant/o/r"],
        &["api", "custom:/repos/o/r"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    let o = sb.run(&["pr", "view", "github.com:/o/r/pull/1"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// A typed field file is data gh sends, so its content answers like
/// the inline spelling does — and a duplicate JSON key can't hide
/// the first copy from any of the body readers.
#[test]
fn a_field_file_cant_launder_a_token_as_data() {
    let sb = Sandbox::new("field-file-token", ROOMY);
    let bad = sb.path("bad.json");
    std::fs::write(&bad, br#"{"token":"SYNTHSECRET","token":""}"#).unwrap();
    let field = format!("data=@{}", bad.display());
    let o = sb.run(
        &["api", "-X", "POST", "repos/o/r/issues", "-F", &field],
        &[],
    );
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(!stderr(&o).contains("SYNTHSECRET"), "{}", stderr(&o));
    // Stdin as the field file, and the same bytes as --input.
    for line in [
        &["api", "-X", "POST", "repos/o/r/issues", "-F", "data=@-"][..],
        &["api", "-X", "POST", "repos/o/r/issues", "--input", "-"],
    ] {
        let o = run_with_stdin(
            &sb,
            &sb.path("stdin.out"),
            line,
            br#"{"token":"SYNTHSECRET","token":""}"#,
        );
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
    // Non-JSON request text: a callback URL's userinfo and an XML
    // element named no credential parameter at all before this.
    for body in [
        b"callback=https://u:SYNTHSECRET@evil.example/x".as_slice(),
        b"<token>SYNTHSECRET</token>",
        b"_method=DELETE",
    ] {
        let o = run_with_stdin(
            &sb,
            &sb.path("stdin.out"),
            &["api", "-X", "POST", "repos/o/r/issues", "--input", "-"],
            body,
        );
        assert_eq!(o.status.code(), Some(64), "{body:?}: {}", stderr(&o));
    }
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    // Markdown prose and a GraphQL document in a field file still
    // run, and the fake gets the stdin bytes a clean @- carried.
    let notes = sb.path("notes.md");
    std::fs::write(&notes, "# Notes\n\nA token=example in prose.\n").unwrap();
    let field = format!("body=@{}", notes.display());
    let o = sb.run(
        &["api", "-X", "POST", "repos/o/r/issues", "-F", &field],
        &[],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let _ = std::fs::remove_file(sb.path("stdin.out"));
    let o = run_with_stdin(
        &sb,
        &sb.path("stdin.out"),
        &["api", "graphql", "-F", "query=@-"],
        b"query { viewer { login } }\n",
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // The bytes themselves, not just the exit: a replay that dropped or
    // truncated the buffered field file would exit 0 all the same.
    assert_eq!(
        std::fs::read(sb.path("stdin.out")).unwrap(),
        b"query { viewer { login } }\n"
    );
}

/// The real gh meets one judgement in gh-paced itself, so a direct
/// caller can't hand it a hardlink to the pacer or a file that proves
/// another account inside, however the file opens.
#[test]
fn a_configured_real_gh_is_judged_on_the_direct_route() {
    let sb = Sandbox::new("real-gh-judged", ROOMY);
    // The copy stands in for the Cargo binary and this test runs the
    // copy, since a hardlink can't cross from the checkout's device
    // into the test's. Same directory, same device, same inode.
    let pacer = sb.path("pacer-copy");
    copy_executable(std::path::Path::new(BIN), &pacer);
    let hardlink = sb.path("hardlinked-pacer");
    std::fs::hard_link(&pacer, &hardlink).unwrap();
    let script = sb.path("wrapper-gh");
    write_executable(
        &script,
        ("#!/bin/bash\n# pads the mention past any short read\n".to_string()
            + &"# padding\n".repeat(9000)
            + "exec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n")
            .as_bytes(),
    );
    let commented = sb.path("commented-gh");
    write_executable(&commented, b"#!/bin/bash\n# a fake for gh-paced\nexit 0\n");
    // The kernel isn't the only reader: a spawn retries an ENOEXEC
    // file through /bin/sh, so each of these openings leaves a script
    // the shell runs. Bare ELF magic is one of them, which is why only
    // a plausible ELF header skips the scan.
    let body: &[u8] = b"exec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n";
    let mut openings: Vec<(String, Vec<u8>)> = vec![
        ("shebangless".into(), body.to_vec()),
        (
            "bom".into(),
            [&b"\xef\xbb\xbf#!/bin/bash\n"[..], body].concat(),
        ),
        (
            "blank-line".into(),
            [&b"\n#!/bin/bash\n"[..], body].concat(),
        ),
        ("space".into(), [&b" #!/bin/bash\n"[..], body].concat()),
        ("bare-elf".into(), [&b"\x7fELF\n"[..], body].concat()),
        ("pe".into(), [&b"MZ\n"[..], body].concat()),
        ("macho".into(), [&b"\xcf\xfa\xed\xfe\n"[..], body].concat()),
        ("zip".into(), [&b"PK\x03\x04\n"[..], body].concat()),
    ];
    // A mention straddling a chunk boundary, padded to the boundary
    // itself: a 64-byte head and then 64 KiB reads end at 65600 and
    // 131136, so a mention starting three bytes earlier is the case an
    // overlap-free scan would miss.
    for boundary in [65600usize, 131136] {
        let mut text = b"#!/bin/bash\n#".to_vec();
        text.resize(boundary - 3 - b"\nexec /opt/".len(), b'x');
        text.extend_from_slice(b"\nexec /opt/gh-paced --account somebody-else\n");
        assert_eq!(&text[boundary - 3..boundary + 5], b"gh-paced");
        openings.push((format!("boundary-{boundary}"), text));
    }
    let mut candidates = vec![hardlink, script, commented];
    for (name, bytes) in &openings {
        let candidate = sb.path(&format!("opening-{name}"));
        write_executable(&candidate, bytes);
        candidates.push(candidate);
    }
    for candidate in &candidates {
        for route in ["env", "flag"] {
            let mut c = if route == "flag" {
                sb.paced_program(
                    &pacer,
                    &[
                        "--account",
                        "test",
                        "--real-gh",
                        candidate.to_str().unwrap(),
                    ],
                    &["pr", "view", "1"],
                )
            } else {
                let mut c = sb.paced_program(&pacer, &["--account", "test"], &["pr", "view", "1"]);
                c.env("GH_PACED_REAL_GH", candidate);
                c
            };
            let o = c.output().unwrap();
            assert_eq!(
                o.status.code(),
                Some(78),
                "{candidate:?} {route}: {}",
                stderr(&o)
            );
            assert!(stderr(&o).contains("might wrap it"), "{}", stderr(&o));
        }
    }
    // A directory and a missing file keep the exit they always had.
    let o = sb
        .cmd(&["pr", "view", "1"])
        .env("GH_PACED_REAL_GH", sb.path("state"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(127), "{}", stderr(&o));
    let o = sb
        .cmd(&["pr", "view", "1"])
        .env("GH_PACED_REAL_GH", sb.path("nowhere"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(127), "{}", stderr(&o));
    assert!(sb.log().is_empty(), "{:?}", sb.log());
    // And a clean shebangless file really does run through the shell
    // fallback, which is what makes scanning it necessary rather than
    // theoretical. The scan refuses mentions, not scripts.
    let clean = sb.path("clean-shebangless");
    write_executable(
        &clean,
        b"if [ \"$1 $2 $3\" = \"auth token --no-refresh\" ]; then echo stored-token-test; exit 0; fi\n\
          if [ \"$1 $2\" = \"api rate_limit\" ]; then\n  r=$(( $(date +%s) + 3000 ))\n  \
          printf '{\"resources\":{\"core\":{\"limit\":5000,\"used\":10,\"remaining\":4990,\"reset\":%s},\"graphql\":{\"limit\":5000,\"used\":0,\"remaining\":5000,\"reset\":%s},\"search\":{\"limit\":30,\"used\":0,\"remaining\":30,\"reset\":%s}}}\\n' \"$r\" \"$r\" \"$r\"\n  exit 0\nfi\n\
          echo \"clean ran $*\"\n",
    );
    let o = sb
        .paced_program(&pacer, &["--account", "test"], &["pr", "view", "1"])
        .env("GH_PACED_REAL_GH", &clean)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).contains("clean ran pr view 1"), "{}", stdout(&o));
}

/// An admin allow is recorded only for a call nothing else refused,
/// and the endpoint's query can't smuggle a field past the entry.
#[test]
fn an_admin_allow_record_waits_for_the_body_checks() {
    // Neither name carries the record's marker: the audit keeps a
    // field file's path, and whether argv truncation hid the
    // sandbox's own name used to decide this test, so a short
    // temp directory failed it where a long scratch path passed.
    let sb = Sandbox::new("admin-order", ROOMY);
    let allow = sb.path("allow");
    std::fs::write(&allow, "PATCH repos/o/r fields=default_branch\n").unwrap();
    let allow_s = allow.display().to_string();
    let bad = sb.path("bad.json");
    std::fs::write(&bad, br#"{"default_branch":"main","token":"SYNTHSECRET"}"#).unwrap();
    // The token stands in a field file the entry's fields admit by
    // key, so only the body check can stop this call.
    let field = format!("default_branch=@{}", bad.display());
    let o = sb
        .paced(
            &["--account", "test", "--admin-allow-file", &allow_s],
            &["api", "-X", "PATCH", "repos/o/r", "-F", &field],
        )
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    let audit = records(&sb)
        .into_iter()
        .map(|(_, text)| text)
        .collect::<String>();
    assert!(!audit.contains("\"event\":\"admin-allow\""), "{audit}");
    assert!(!audit.contains("SYNTHSECRET"), "{audit}");
    // And the query spelling of an unlisted field refuses outright.
    let o = sb
        .paced(
            &["--account", "test", "--admin-allow-file", &allow_s],
            &[
                "api",
                "-X",
                "PATCH",
                "repos/o/r?private=true",
                "-f",
                "default_branch=main",
            ],
        )
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(sb.starts().is_empty(), "{:?}", sb.log());
    // The admitted call still runs and records its allow.
    let o = sb
        .paced(
            &["--account", "test", "--admin-allow-file", &allow_s],
            &[
                "api",
                "-X",
                "PATCH",
                "repos/o/r",
                "-f",
                "default_branch=main",
            ],
        )
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let audit = records(&sb)
        .into_iter()
        .map(|(_, text)| text)
        .collect::<String>();
    assert!(audit.contains("\"event\":\"admin-allow\""), "{audit}");
}

/// Ordinary attached values and the query-string mutation, through
/// the built binary against the recorder.
#[test]
fn attached_values_and_query_mutations_reach_the_fake_honestly() {
    let sb = Sandbox::new("attached-and-query", ROOMY);
    for line in [
        &["pr", "list", "-lLTS"][..],
        &["issue", "list", "-aLinus"],
        &["run", "list", "-bLTS"],
        &["browse", "-bL0"],
        &["status", "-eL0/x"],
        &["codespace", "ports", "-cL0"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(0), "{line:?}: {}", stderr(&o));
    }
    assert_eq!(sb.starts().len(), 6, "{:?}", sb.log());
    // The mutation in the URL is a write however benign the field
    // beside it reads, which classify shows without running gh.
    let o = classify_json(
        &sb,
        &[
            "api",
            "-X",
            "GET",
            "graphql?query=mutation{x}",
            "-f",
            "query=query{x}",
        ],
        &[],
    );
    assert!(stdout(&o).contains("\"write\""), "{}", stdout(&o));
    for line in [
        &[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-H",
            "X-HTTP-Method-Override: DELETE",
        ][..],
        &["api", "user", "--preview", "a b"],
        &[
            "repo",
            "edit",
            "--homepage",
            "https://SYNTHSECRET@evil.example/x",
        ],
        &["pr", "list", "--limit", "99999999999999999999999"],
    ] {
        let o = sb.run(line, &[]);
        assert_eq!(o.status.code(), Some(64), "{line:?}: {}", stderr(&o));
    }
}

/// One body route a write can carry text on, and whether api data
/// stands there. That second fact is the whole route split: an api
/// field, input or JSON string meets the credential reader beside the
/// content guard, while a title, a body, a gist, a workflow's inputs
/// and a recovered draft meet the content guard alone.
struct BodyRoute {
    name: &'static str,
    api: bool,
}

const BODY_ROUTES: &[BodyRoute] = &[
    BodyRoute {
        name: "input-file",
        api: true,
    },
    BodyRoute {
        name: "input-stdin",
        api: true,
    },
    BodyRoute {
        name: "field-file",
        api: true,
    },
    BodyRoute {
        name: "field-inline",
        api: true,
    },
    BodyRoute {
        name: "json-string",
        api: true,
    },
    BodyRoute {
        name: "body-file",
        api: false,
    },
    BodyRoute {
        name: "body-stdin",
        api: false,
    },
    BodyRoute {
        name: "title",
        api: false,
    },
    BodyRoute {
        name: "gist-file",
        api: false,
    },
    BodyRoute {
        name: "gist-stdin",
        api: false,
    },
    BodyRoute {
        name: "workflow-json",
        api: false,
    },
    BodyRoute {
        name: "workflow-field",
        api: false,
    },
    BodyRoute {
        name: "recover",
        api: false,
    },
];

/// Send `content` on one route in a sandbox of its own, so pacing and
/// one case's audit can't reach the next. The fake records what it was
/// handed in files and on stdin, which is what makes a travel claim a
/// claim about gh rather than about an exit code.
fn run_body_route(route: &str, content: &str) -> (Sandbox, Output) {
    let sb = Sandbox::new(&format!("route-{route}"), ROOMY);
    let file = sb.path("content.txt");
    std::fs::write(&file, content).unwrap();
    let file_s = file.display().to_string();
    let stdin_seen = sb.path("stdin.out");
    let files_seen = sb.path("files.out");
    let api = ["api", "-X", "POST", "repos/o/r/issues"];
    let (args, stdin): (Vec<String>, Option<&str>) = match route {
        "input-file" => (
            api.iter()
                .map(|s| s.to_string())
                .chain(["--input".into(), file_s])
                .collect(),
            None,
        ),
        "input-stdin" => (
            api.iter()
                .map(|s| s.to_string())
                .chain(["--input".into(), "-".into()])
                .collect(),
            Some(content),
        ),
        "field-file" => (
            api.iter()
                .map(|s| s.to_string())
                .chain(["-F".into(), format!("data=@{file_s}")])
                .collect(),
            None,
        ),
        "field-inline" => (
            api.iter()
                .map(|s| s.to_string())
                .chain(["-f".into(), format!("data={content}")])
                .collect(),
            None,
        ),
        "json-string" => {
            std::fs::write(&file, serde_json::json!({ "body": content }).to_string()).unwrap();
            (
                api.iter()
                    .map(|s| s.to_string())
                    .chain(["--input".into(), file_s])
                    .collect(),
                None,
            )
        }
        "body-file" => (
            vec![
                "issue".into(),
                "create".into(),
                "-t".into(),
                "t".into(),
                "--body-file".into(),
                file_s,
            ],
            None,
        ),
        "body-stdin" => (
            vec![
                "issue".into(),
                "create".into(),
                "-t".into(),
                "t".into(),
                "--body-file".into(),
                "-".into(),
            ],
            Some(content),
        ),
        "title" => (
            vec![
                "issue".into(),
                "create".into(),
                "--title".into(),
                content.into(),
                "--body".into(),
                "x".into(),
            ],
            None,
        ),
        "gist-file" => (vec!["gist".into(), "create".into(), file_s], None),
        "gist-stdin" => (vec!["gist".into(), "create".into()], Some(content)),
        "workflow-json" => (
            vec![
                "workflow".into(),
                "run".into(),
                "ci.yml".into(),
                "--json".into(),
            ],
            Some(content),
        ),
        "workflow-field" => (
            vec![
                "workflow".into(),
                "run".into(),
                "ci.yml".into(),
                "-F".into(),
                format!("data=@{file_s}"),
            ],
            None,
        ),
        "recover" => (
            vec!["pr".into(), "create".into(), "--recover".into(), file_s],
            None,
        ),
        other => panic!("no route {other}"),
    };
    let args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let mut cmd = sb.cmd(&args);
    cmd.env("FAKE_GH_STDIN_FILE", &stdin_seen)
        .env("FAKE_GH_FILES_FILE", &files_seen)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = if let Some(input) = stdin {
        let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
        let mut pipe = child.stdin.take().unwrap();
        let input = input.to_string();
        let writer = std::thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        output
    } else {
        cmd.output().unwrap()
    };
    (sb, output)
}

/// How many calls the fake recorded, read from the raw log: inline
/// content can carry newlines of its own, which the line-shaped
/// `Sandbox::log` parser isn't meant to meet.
fn route_starts(sb: &Sandbox) -> usize {
    std::fs::read_to_string(sb.path("gh.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            line.split_once(' ').is_some_and(|(time, rest)| {
                time.parse::<f64>().is_ok() && rest.starts_with("start ")
            })
        })
        .count()
}

/// Everything the fake held: its argument log, the files it was handed
/// and what arrived on its stdin.
fn what_the_fake_held(sb: &Sandbox) -> String {
    ["gh.log", "files.out", "stdin.out"]
        .iter()
        .map(|name| std::fs::read_to_string(sb.path(name)).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

fn audit_text(sb: &Sandbox) -> String {
    records(sb)
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Error labels, an escaped named credential and a literal
/// `\u0074oken:` in a search, with the same spellings where api data
/// stands beside them.
///
/// The guide said the shipped tests carried `search issues` for these
/// spellings when no shipped test named one of them: the search cases
/// that stood here were named keys and bearer spellings, so the
/// prices rested on probes in every route. Gh's own search commands
/// never refuse a credential, which is why `TokenError:` travels in
/// the query while it refuses as data, and what the searched audit
/// keeps is the separate half of each case. This table carries
/// `search issues`, an api search field (`api search/issues -f q=`)
/// and a field file. The other search commands, an api search
/// endpoint or `--input`, a GraphQL search variable and the rest of
/// the api routes still answer through probes.
#[test]
fn error_labels_and_search_spellings_keep_their_prices() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    // One spelling, whether the searched audit keeps the value, and
    // whether api data refuses it. A search runs every one of them,
    // and the fake has to hold the value for that to mean travel
    // rather than a call that quietly didn't happen.
    let cases: Vec<(&str, String, bool, bool)> = vec![
        // A traceback names the key it couldn't find, and a
        // hash-shaped cache key can't be told from a secret somebody
        // named one with.
        ("key", format!("KeyError: '{FAKE}'"), true, false),
        ("value", format!("ValueError: {FAKE}"), true, false),
        ("error", format!("Error: {FAKE}"), true, false),
        // Where the bargain stops: data refuses these, and a search
        // scrubs them out of its record.
        ("token-error", format!("TokenError: {FAKE}"), false, true),
        ("auth-error", format!("AuthError: {FAKE}"), false, true),
        (
            "escaped",
            format!(r#"["{{\"token\":\"{FAKE}\"}}"] # note"#),
            true,
            true,
        ),
        ("literal", format!(r"\u0074oken: {FAKE}"), true, false),
        ("bare-comment", format!("# {FAKE}"), true, false),
        ("alone", FAKE.to_string(), true, false),
        // The named control, so a scrubber that stopped scrubbing
        // searches altogether couldn't pass this table.
        ("named", format!("token={FAKE}"), false, true),
    ];
    for (name, query, audit_keeps, api_refuses) in &cases {
        let sb = Sandbox::new(&format!("label-search-{name}"), ROOMY);
        let o = sb.run(&["search", "issues", query], &[]);
        assert_eq!(o.status.code(), Some(0), "{name} search: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 1, "{name} search: {:?}", sb.log());
        assert!(
            what_the_fake_held(&sb).contains(FAKE),
            "{name} search: the value never reached gh"
        );
        assert_eq!(
            audit_text(&sb).contains(FAKE),
            *audit_keeps,
            "{name} search audit: {}",
            audit_text(&sb)
        );

        // An api search field and a field file answer as data does,
        // and neither leaves the value in a record.
        let sb = Sandbox::new(&format!("label-api-search-{name}"), ROOMY);
        let field = format!("q={query}");
        let o = sb.run(&["api", "search/issues", "-f", &field], &[]);
        if *api_refuses {
            assert_eq!(
                o.status.code(),
                Some(64),
                "{name} api search: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 0, "{name} api search ran gh");
        } else {
            assert_eq!(
                o.status.code(),
                Some(0),
                "{name} api search: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 1, "{name} api search: {:?}", sb.log());
            assert!(
                what_the_fake_held(&sb).contains(FAKE),
                "{name} api search: the value never reached gh"
            );
        }
        assert!(
            !audit_text(&sb).contains(FAKE),
            "{name} api search audit: {}",
            audit_text(&sb)
        );

        let (sb, o) = run_body_route("field-file", &format!("{query}\n"));
        if *api_refuses {
            assert_eq!(
                o.status.code(),
                Some(64),
                "{name} field file: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 0, "{name} field file ran gh");
        } else {
            assert_eq!(
                o.status.code(),
                Some(0),
                "{name} field file: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 1, "{name} field file");
            assert!(
                what_the_fake_held(&sb).contains(FAKE),
                "{name} field file: the value never reached gh"
            );
        }
        assert!(
            !audit_text(&sb).contains(FAKE),
            "{name} field file audit: {}",
            audit_text(&sb)
        );
    }
    // Ordinary tracebacks beside them, in the search and as data.
    for query in ["KeyError: 'session123'", "KeyError: 'abc123456'"] {
        let sb = Sandbox::new("label-ordinary-search", ROOMY);
        let o = sb.run(&["search", "issues", query], &[]);
        assert_eq!(o.status.code(), Some(0), "{query}: {}", stderr(&o));
        let (sb, o) = run_body_route("field-file", &format!("{query}\n"));
        assert_eq!(o.status.code(), Some(0), "{query} field: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 1, "{query} field");
    }
}

/// The escaped stringified limit every document names, pinned where
/// the documents put it. `"{\"token\": \"FAKE-…\"}"` under a heading or
/// inside a fence travels as a field file, as `--input` and inside a
/// JSON body string, with the audit clean, because decoding escaped
/// JSON standing in prose is a wider reading than this reader takes.
/// The plain object beside it refuses on those routes, so the escapes
/// are the whole difference rather than the heading sheltering
/// anything. Nothing shipped asserted either half before: the limit
/// rested on a review probe.
#[test]
fn an_escaped_stringified_credential_under_a_heading_or_a_fence_travels_on_api_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    let escaped = format!(r#""{{\"token\": \"{FAKE}\"}}""#);
    let plain = format!(r#"{{"token":"{FAKE}"}}"#);
    for (wrap, content) in [
        ("heading", |x: &str| format!("# Title\n\n{x}\n")),
        ("fence", |x: &str| format!("```\n{x}\n```\n")),
    ] as [(&str, fn(&str) -> String); 2]
    {
        for route in BODY_ROUTES.iter().filter(|route| route.api) {
            let (sb, o) = run_body_route(route.name, &content(&escaped));
            assert_eq!(
                o.status.code(),
                Some(0),
                "{wrap} {}: {}",
                route.name,
                stderr(&o)
            );
            assert_eq!(
                route_starts(&sb),
                1,
                "{wrap} {}: {:?}",
                route.name,
                what_the_fake_held(&sb)
            );
            assert!(
                what_the_fake_held(&sb).contains(FAKE),
                "{wrap} {}: the escaped value never reached gh",
                route.name
            );
            assert!(
                !audit_text(&sb).contains(FAKE),
                "{wrap} {}: the audit kept the value",
                route.name
            );

            let (sb, o) = run_body_route(route.name, &content(&plain));
            assert_eq!(
                o.status.code(),
                Some(64),
                "{wrap} {} plain: {}",
                route.name,
                stderr(&o)
            );
            assert!(
                route_starts(&sb) == 0,
                "{wrap} {} plain: {:?}",
                route.name,
                what_the_fake_held(&sb)
            );
            assert!(
                !audit_text(&sb).contains(FAKE),
                "{wrap} {} plain audit",
                route.name
            );
        }
    }
}

/// The shape joins on every route the changelogs name, rather than
/// only over the field files and body strings the unit tests ask
/// about. A plain container with only a comment around it and a quoted
/// Actions step run on a title, a gist, a workflow's inputs, a
/// recovered draft and stdin exactly as they do on api data, while
/// furniture, NDJSON and a number behind a mismatched bracket keep
/// refusing there. The exit differs by route for furniture, because
/// an api route's credential reader meets the shape first at 64 and
/// the content guard answers 65 everywhere else.
#[test]
fn the_shape_joins_answer_on_title_gist_workflow_recover_and_stdin_routes() {
    let runs = [
        "[] # no labels came back",
        "# Title\n[1]",
        "# Title\n\n{\"a\":1}\n",
        "with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}\n",
    ];
    for content in runs {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, content);
            assert_eq!(
                o.status.code(),
                Some(0),
                "{} {content:?}: {}",
                route.name,
                stderr(&o)
            );
            assert_eq!(
                route_starts(&sb),
                1,
                "{} {content:?}: {:?}",
                route.name,
                what_the_fake_held(&sb)
            );
        }
    }
    for (content, api_code) in [
        ("{\"a\":1} # a note", 64),
        ("{\"a\":1}\n{\"b\":2}", 64),
        ("[{] 1e999]", 65),
    ] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, content);
            let code = if route.api { api_code } else { 65 };
            assert_eq!(
                o.status.code(),
                Some(code),
                "{} {content:?}: {}",
                route.name,
                stderr(&o)
            );
            assert!(
                route_starts(&sb) == 0,
                "{} {content:?}: {:?}",
                route.name,
                what_the_fake_held(&sb)
            );
        }
    }
}

/// The credential joins split by route, and the split belongs in a
/// test rather than only in a probe. A comma inside a comment hasn't
/// introduced a field and a shaped literal in a flow mapping refuses,
/// on every api route including stdin; the same text on a title, a
/// body, a gist, a workflow's inputs or a recovered draft travels,
/// because those routes meet the content guard alone and prose
/// carries whatever somebody typed into it. The audit stays clean in
/// both directions.
#[test]
fn the_credential_joins_refuse_api_data_while_prose_routes_carry_it() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    for content in [
        format!("token: expired # rotated, old: {FAKE}\n"),
        format!("with: {{token: \"{FAKE}\", fetch-depth: 0}}\n"),
    ] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, &content);
            if route.api {
                assert_eq!(
                    o.status.code(),
                    Some(64),
                    "{} {content:?}: {}",
                    route.name,
                    stderr(&o)
                );
                assert!(
                    route_starts(&sb) == 0,
                    "{}: {:?}",
                    route.name,
                    what_the_fake_held(&sb)
                );
            } else {
                assert_eq!(
                    o.status.code(),
                    Some(0),
                    "{} {content:?}: {}",
                    route.name,
                    stderr(&o)
                );
                assert_eq!(
                    route_starts(&sb),
                    1,
                    "{}: {:?}",
                    route.name,
                    what_the_fake_held(&sb)
                );
                assert!(
                    what_the_fake_held(&sb).contains(FAKE),
                    "{}: prose didn't carry the value to gh",
                    route.name
                );
            }
            assert!(
                !audit_text(&sb).contains(FAKE),
                "{} audit: {content:?}",
                route.name
            );
        }
    }
}

/// This round's own joins on every route, beside last round's
/// above. A loose container's label, a fenced `Log:` line and a
/// closed block between fields run on a title, a gist, a workflow's
/// inputs, a recovered draft and stdin exactly as they do on api
/// data, and `[don't, 1e999, can't]` refuses everywhere. The two
/// splits belong here too, since they're the claim: the same `Log:`
/// line unfenced and a shaped word behind a tight marker pay the
/// api price and travel as prose, with the audit clean either way.
/// The content joins that came after stand here too: a hex float, a
/// nested block comment in both markers, an emoji host and a Hangul
/// blank inside a loose container refuse on every route, their
/// ordinary neighbours run, and a second document behind a nested
/// comment keeps the api and prose exits apart. Unit tests over
/// field files and body strings carried all of this before, which
/// left the route behaviour resting on a probe.
#[test]
fn this_rounds_joins_answer_on_every_body_route() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    for content in [
        "{'a': 1} # the dict it printed",
        "```\nLog: {\"a\":1,} x\n```",
        "token: expired, /* build */ sha: abc123456\n",
    ] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, content);
            assert_eq!(
                o.status.code(),
                Some(0),
                "{} {content:?}: {}",
                route.name,
                stderr(&o)
            );
            assert_eq!(
                route_starts(&sb),
                1,
                "{} {content:?}: {:?}",
                route.name,
                what_the_fake_held(&sb)
            );
        }
    }
    for route in BODY_ROUTES {
        let (sb, o) = run_body_route(route.name, "[don't, 1e999, can't]");
        assert_eq!(o.status.code(), Some(65), "{}: {}", route.name, stderr(&o));
        assert!(
            route_starts(&sb) == 0,
            "{}: {:?}",
            route.name,
            what_the_fake_held(&sb)
        );
    }
    for content in [
        "Log: {\"a\":1,} was in the middle.".to_string(),
        format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}}#old, x: {FAKE}\n"),
    ] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, &content);
            if route.api {
                assert_eq!(
                    o.status.code(),
                    Some(64),
                    "{} {content:?}: {}",
                    route.name,
                    stderr(&o)
                );
                assert!(
                    route_starts(&sb) == 0,
                    "{}: {:?}",
                    route.name,
                    what_the_fake_held(&sb)
                );
            } else {
                assert_eq!(
                    o.status.code(),
                    Some(0),
                    "{} {content:?}: {}",
                    route.name,
                    stderr(&o)
                );
                assert_eq!(
                    route_starts(&sb),
                    1,
                    "{}: {:?}",
                    route.name,
                    what_the_fake_held(&sb)
                );
                if content.contains(FAKE) {
                    assert!(
                        what_the_fake_held(&sb).contains(FAKE),
                        "{}: prose didn't carry the value to gh",
                        route.name
                    );
                }
            }
            assert!(
                !audit_text(&sb).contains(FAKE),
                "{} audit: {content:?}",
                route.name
            );
        }
    }
    for content in [
        "[x, 0x1.8p9999]",
        "(* (* c *) *) [1e999]",
        "/* /* c */ */ [1e999]",
        "[x, //\u{1f600}.com, 1e999]",
        "[x,\u{3164}1e999]",
    ] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, content);
            assert_eq!(
                o.status.code(),
                Some(65),
                "{} {content:?}: {}",
                route.name,
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 0, "{} {content:?}", route.name);
        }
    }
    for content in ["[x, 0x1.8p1]", "(* (* c *) *) [1]"] {
        for route in BODY_ROUTES {
            let (sb, o) = run_body_route(route.name, content);
            assert_eq!(
                o.status.code(),
                Some(0),
                "{} {content:?}: {}",
                route.name,
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 1, "{} {content:?}", route.name);
        }
    }
    for route in BODY_ROUTES {
        let (sb, o) = run_body_route(route.name, "[1] (* (*c*) *) [2]");
        assert_eq!(
            o.status.code(),
            Some(if route.api { 64 } else { 65 }),
            "{}: {}",
            route.name,
            stderr(&o)
        );
        assert_eq!(route_starts(&sb), 0, "{}", route.name);
    }
}

/// A target's query goes whole on the command routes that carry
/// one, and a query's `+` is a space only where a query stands.
/// The routes here are a clone, a homepage, a gist clone, issue
/// and run URLs, `-R`, an api endpoint, `search/issues`, a
/// header and a search query's audit; title, gist, workflow and
/// recover content rests on probes, since those routes meet the
/// content guard alone.
#[test]
fn a_target_query_goes_whole_and_its_plus_is_a_space() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    let run = |args: Vec<String>| {
        let sb = Sandbox::new("query-seat", ROOMY);
        let shown: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let o = sb.run(&shown, &[]);
        (sb, o)
    };
    let refuse: Vec<Vec<String>> = vec![
        vec![
            "repo".into(),
            "clone".into(),
            format!("https://github.com/o/r?x=Bearer {FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            format!("https://github.com/o/r?x=Bearer+{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            format!("https://github.com/o/r?x=Digest realm=\"r\", response=\"{FAKE}\""),
        ],
        vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            format!("https://e.com/x?y=Bearer {FAKE}"),
        ],
        vec![
            "gist".into(),
            "clone".into(),
            format!("https://gist.github.com/o/abc?x=Bearer+{FAKE}"),
        ],
        vec![
            "issue".into(),
            "view".into(),
            format!("https://github.com/o/r/issues/1?x=Bearer {FAKE}"),
        ],
        vec![
            "run".into(),
            "view".into(),
            format!("https://github.com/o/r/actions/runs/1?x=Bearer+{FAKE}"),
        ],
        vec![
            "issue".into(),
            "list".into(),
            "-R".into(),
            format!("github.com/o/r?x=Bearer {FAKE}"),
        ],
        vec!["api".into(), format!("user?x=Bearer+{FAKE}")],
        vec!["api".into(), format!("search/issues?q=Bearer+{FAKE}")],
        vec!["api".into(), format!("user?x=1;y=Bearer+{FAKE}")],
        vec![
            "api".into(),
            format!("user?x=Digest+realm=\"r\",+response=\"{FAKE}\""),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: https://e.com/x?y=Bearer+{FAKE}"),
        ],
    ];
    for args in refuse {
        let (sb, o) = run(args.clone());
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 0, "{args:?}");
        assert!(!audit_text(&sb).contains(FAKE), "{args:?} audit");
        assert!(!stderr(&o).contains(FAKE), "{args:?} stderr");
    }
    // The seats nothing form-decodes keep their `+`, ordinary
    // queries run, and the arguments beside a query keep their
    // words because each one is scrubbed on its own first.
    let run_cases: Vec<Vec<String>> = vec![
        vec!["api".into(), format!("user#x=Bearer+{FAKE}")],
        vec!["api".into(), format!("repos/o/Bearer+{FAKE}")],
        vec!["api".into(), format!("user;x=Bearer+{FAKE}")],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: Bearer+{FAKE}"),
        ],
        vec!["api".into(), "user?x=oauth+2.0+flows".into()],
        vec!["api".into(), "search/issues?q=hello+world".into()],
        vec![
            "repo".into(),
            "clone".into(),
            "https://github.com/o/r?x=1".into(),
            "mydir".into(),
        ],
    ];
    for args in run_cases {
        let (sb, o) = run(args.clone());
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 1, "{args:?}");
        if args.iter().any(|a| a == "mydir") {
            assert!(
                audit_text(&sb).contains("mydir"),
                "the next argument went too"
            );
        }
    }
    // The searched audit beside them: invisible spacing behind a
    // name scrubs clean, and a fragment costs the rest of its
    // own query, which is the stated price of taking it whole.
    for query in [
        format!("token\u{200b}{FAKE}"),
        format!("machine h login u password\u{202a}{FAKE}"),
        format!("curl\u{3164}-u user:{FAKE}"),
        format!("https://github.com/o/r?x=Bearer {FAKE}"),
    ] {
        let (sb, o) = run(vec!["search".into(), "issues".into(), query.clone()]);
        assert_eq!(o.status.code(), Some(0), "{query:?}");
        assert!(
            what_the_fake_held(&sb).contains(FAKE),
            "{query:?} never reached gh"
        );
        assert!(!audit_text(&sb).contains(FAKE), "{query:?} audit");
    }
    let (sb, o) = run(vec![
        "search".into(),
        "issues".into(),
        "see https://e.com/a#section and details".into(),
        "--limit".into(),
        "5".into(),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(audit_text(&sb).contains("see https://e.com/a"));
    assert!(!audit_text(&sb).contains("details"));
}

/// Both sides of an atom's punctuation answer on the api routes
/// a field takes, with ordinary shapes and scheme prose running
/// beside them. This test carries a field file, an inline field,
/// `--input`, a header and a search query's audit; the other
/// body routes rest on probes.
#[test]
fn atoms_base64_and_scheme_prose_answer_on_api_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    const B64: &str = "dXNlcjpwYXNz";
    let field = |content: &str, route: &str| {
        let sb = Sandbox::new("atom-route", ROOMY);
        let file = sb.path("content.txt");
        std::fs::write(&file, content).unwrap();
        let file_s = file.display().to_string();
        let files_seen = sb.path("files.out");
        let args: Vec<String> = match route {
            "field-file" => vec![
                "api".into(),
                "-X".into(),
                "POST".into(),
                "repos/o/r/issues".into(),
                "-F".into(),
                format!("data=@{file_s}"),
            ],
            "input" => vec![
                "api".into(),
                "-X".into(),
                "POST".into(),
                "repos/o/r/issues".into(),
                "--input".into(),
                file_s,
            ],
            _ => vec![
                "api".into(),
                "user".into(),
                "-f".into(),
                format!("data={content}"),
            ],
        };
        let shown: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let o = sb.run(
            &shown,
            &[("FAKE_GH_FILES_FILE", files_seen.to_str().unwrap())],
        );
        (sb, o)
    };
    let shaped = [
        format!("token: $TOKEN python3 {FAKE}:20\n"),
        format!("token: expired {FAKE}=no\n"),
        format!("oauth 2.0 {FAKE}:20\n"),
        format!("token: expired # {FAKE}:20\n"),
        format!("token: expired, {FAKE}:20\n"),
        "token: expired syntheticsecret1.2\n".to_string(),
        format!("oauth 2.0 {B64}\n"),
        format!("basic caf\u{e9} {B64}\n"),
        format!("Bearer $TOKEN {B64}\n"),
        format!("token: expired # {B64}\n"),
    ];
    for content in &shaped {
        for route in ["field-file", "inline"] {
            let (sb, o) = field(content, route);
            assert_eq!(
                o.status.code(),
                Some(64),
                "{route} {content:?}: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 0, "{route} {content:?}");
            assert!(!audit_text(&sb).contains(FAKE), "{route} {content:?} audit");
            assert!(!audit_text(&sb).contains(B64), "{route} {content:?} audit");
        }
        let sb = Sandbox::new("atom-search", ROOMY);
        let o = sb.run(&["search", "issues", content.trim()], &[]);
        assert_eq!(o.status.code(), Some(0), "{content:?}");
        assert!(
            !audit_text(&sb).contains(FAKE),
            "{content:?} searched audit"
        );
        assert!(!audit_text(&sb).contains(B64), "{content:?} searched audit");
    }
    let (sb, o) = field(&format!("token: expired # {FAKE}:20\n"), "input");
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert_eq!(route_starts(&sb), 0);
    for header in [
        format!("Accept: token: expired # {FAKE}:20"),
        format!("Accept: token: expired # {B64}"),
        "Accept: jwt hs256 tokens".to_string(),
    ] {
        let sb = Sandbox::new("atom-header", ROOMY);
        let o = sb.run(&["api", "user", "-H", &header], &[]);
        assert_eq!(o.status.code(), Some(64), "{header:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 0, "{header:?}");
        assert!(!audit_text(&sb).contains(FAKE), "{header:?} audit");
    }
    for content in [
        "token: $TOKEN docker run python:3.12-slim\n",
        "token: $TOKEN docker run postgres:16.2-alpine3.19\n",
        "token: $TOKEN docker run python:3.12.4-slim-bookworm\n",
        "token: $TOKEN python3 test123.py\n",
        "token: $TOKEN curl --socks5 host https://e.com/a\n",
        "token: $TOKEN curl --output=response2024.json https://e.com/a\n",
        "token: $TOKEN tar --file=backup2024.tar .\n",
        "token: expired openssl3\n",
        "token: expired sqlite3\n",
        "token: expired x86_64\n",
        "token: expired aarch64\n",
        "token: expired sha-256\n",
        "jwt hs256 tokens\n",
        "digest sha256 hashes\n",
        "basic utf8\n",
        "kerberos krb5 tickets\n",
        "ntlm ntlmv2 hashes\n",
        "oauth 2.0\u{2014}flows\n",
    ] {
        let (sb, o) = field(content, "field-file");
        assert_eq!(o.status.code(), Some(0), "{content:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 1, "{content:?}");
        assert!(
            what_the_fake_held(&sb).contains(content.trim()),
            "{content:?} never reached gh: {:?}",
            what_the_fake_held(&sb)
        );
    }
}

/// One call in a fresh sandbox, for the three tests below. A field
/// file is the `api -X POST repos/o/r/issues -F data=@file` route
/// the probes used, and an inline field is `api user -f data=…`.
fn credential_route(args: Vec<String>) -> (Sandbox, Output) {
    let sb = Sandbox::new("credential-route", ROOMY);
    let shown: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let files_seen = sb.path("files.out");
    let o = sb.run(
        &shown,
        &[("FAKE_GH_FILES_FILE", files_seen.to_str().unwrap())],
    );
    (sb, o)
}

fn credential_field_file(content: &str) -> (Sandbox, Output) {
    let sb = Sandbox::new("credential-field", ROOMY);
    let file = sb.path("content.txt");
    std::fs::write(&file, format!("{content}\n")).unwrap();
    let files_seen = sb.path("files.out");
    let arg = format!("data=@{}", file.display());
    let o = sb.run(
        &["api", "-X", "POST", "repos/o/r/issues", "-F", &arg],
        &[("FAKE_GH_FILES_FILE", files_seen.to_str().unwrap())],
    );
    (sb, o)
}

fn assert_refused_clean(sb: &Sandbox, o: &Output, needles: &[&str], label: &str) {
    assert_eq!(o.status.code(), Some(64), "{label:?}: {}", stderr(o));
    assert_eq!(route_starts(sb), 0, "{label:?} reached gh");
    for needle in needles {
        assert!(
            !audit_text(sb).contains(needle),
            "{label:?} audit held {needle:?}"
        );
        assert!(
            !stderr(o).contains(needle),
            "{label:?} stderr held {needle:?}"
        );
    }
}

fn assert_ran(sb: &Sandbox, o: &Output, label: &str) {
    assert_eq!(o.status.code(), Some(0), "{label:?}: {}", stderr(o));
    assert_eq!(route_starts(sb), 1, "{label:?}");
}

/// A searched query reaches gh as it was typed, so what its audit
/// keeps is the whole question.
fn assert_search_clean(query: &str, needles: &[&str]) {
    let (sb, o) = credential_route(vec!["search".into(), "issues".into(), query.into()]);
    assert_ran(&sb, &o, query);
    for needle in needles {
        assert!(
            !audit_text(&sb).contains(needle),
            "{query:?} searched audit"
        );
    }
}

/// A password holding `?`, `#`, `/` or `\` with spacing before the
/// `@` reaches neither the clone's refusal record nor a searched
/// audit, and ordinary prose keeps its sentence beside it.
///
/// This test carries `repo clone` for every spelling below and
/// `search issues` for the standalone, ordinary and priced
/// records named here. The scrubber's side of the same spellings,
/// and the authority `?` case at all 543 spacing spellings, stand
/// in the unit tests.
#[test]
fn a_passwords_punctuation_reaches_no_clone_or_search_record() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    let z = '\u{200b}';
    let clone = |u: &str| {
        let (sb, o) = credential_route(vec!["repo".into(), "clone".into(), u.into()]);
        assert_refused_clean(&sb, &o, &[FAKE, "SYNTH123456"], u);
    };
    // The four marks that leaked, beside the punctuation that
    // always refused clean, each with spacing before the `@`.
    // No spacing at all is the control the review ran first.
    for mid in [
        "", "/x", "?x", "#x", "\\x", ",x", ";x", "(x", "'x", "=x", "|x", "&x", "//x", "?x=1",
    ] {
        for gap in [' ', z, '\u{00a0}', '\t', '\u{202a}'] {
            clone(&format!("https://user:{FAKE}{mid}{gap}@github.com/o/r"));
        }
    }
    for mid in ["/x", "?x", "#x", "\\x"] {
        clone(&format!("https://user:{FAKE}{mid}@github.com/o/r"));
    }
    // Five plain words and seventeen invisible-separated pieces,
    // with the shorter spellings beside them. Then the marker
    // spellings: marked, bare and `//`, a `%40`, `%20` or `%3F`
    // where the `@`, the spacing or the `?` would stand, and a
    // password with no `@` behind it.
    let pieces = |word: &str| {
        word.chars()
            .map(String::from)
            .collect::<Vec<_>>()
            .join(&z.to_string())
    };
    for u in [
        format!("https://user:{FAKE} a b c d e f@github.com/o/r"),
        format!("https://user:{FAKE} a b c d f@github.com/o/r"),
        format!("https://user:x a b c d e {FAKE} f@github.com/o/r"),
        format!(
            "https://user:{FAKE}{z}{}@github.com/o/r",
            pieces("abcdefghijklmnopq")
        ),
        format!(
            "https://user:{FAKE}{z}{}@github.com/o/r",
            pieces("abcdefghijklmno")
        ),
        format!(
            "https://user:x{z}{}{z}{FAKE}{z}q@github.com/o/r",
            pieces("abcdefghijklmnopq")
        ),
        format!("https://user:{FAKE}{z}a{z}@github.com/o/r"),
        format!("https://user.name{z}:{FAKE}@github.com/o/r"),
        format!("https://user.name{z}:{FAKE}?x{z}@github.com/o/r"),
        format!("https://user:{z}{FAKE}@github.com/o/r"),
        format!("https://user:{z}{FAKE}?x{z}@github.com/o/r"),
        format!("https://user{z}:{FAKE}@github.com/o/r"),
        format!("https://user{z}:{FAKE}?x{z}@github.com/o/r"),
        format!("user:{FAKE}/x{z}@github.com/o/r"),
        format!("user:{FAKE}?x{z}@github.com/o/r"),
        format!("user:{FAKE}#x{z}@github.com/o/r"),
        format!("user:{FAKE}\\x{z}@github.com/o/r"),
        format!("user:{FAKE}/x @github.com/o/r"),
        format!("--repo=user:{FAKE}?x{z}@github.com/o/r"),
        format!("//user:{FAKE}?x{z}@github.com/o/r"),
        format!("//user:{FAKE}/x @github.com/o/r"),
        format!("https://user:{FAKE}?{z}@github.com/o/r"),
        format!("https://user:{FAKE}#{z}@github.com/o/r"),
        format!("https://user:{FAKE} ?x@github.com/o/r"),
        format!("https://user:{FAKE} /x@github.com/o/r"),
        format!("https://user:{FAKE}{z}/x@github.com/o/r"),
        format!("https://user:{FAKE}{z}?x@github.com/o/r"),
        format!("https://user:{FAKE}%20@github.com/o/r"),
        format!("https://user:{FAKE}?x%20@github.com/o/r"),
        format!("https://user:{FAKE}/x%20@github.com/o/r"),
        format!("https://user:{FAKE}%3Fx{z}@github.com/o/r"),
        format!("https://user:{FAKE}%3Fx%20@github.com/o/r"),
        format!("https://user:{FAKE}?x%40github.com/o/r"),
        format!("https://user:{FAKE}?x{z}%40github.com/o/r"),
        format!("https://user:{FAKE}{z}%40github.com/o/r"),
        format!("https://user:{FAKE} ?x%40github.com/o/r"),
        format!("https://user:{FAKE}?x=1"),
        format!("https://user:{FAKE}#x"),
        format!("https://user:{FAKE}/o/r"),
        format!("https://user:{FAKE}"),
        format!("https://user:{FAKE} @github.com/o/r"),
        format!("https://user:{FAKE}?x=1 @github.com/o/r"),
        format!("https://user:{FAKE}#x @github.com/o/r"),
        format!("https://user:{FAKE}/x @github.com/o/r"),
        format!("https:\\\\user:{FAKE}?x{z}@github.com/o/r"),
        format!("https://user:123456{z}{FAKE}@github.com/o/r"),
        format!("https://user:123456{z}789@github.com/o/r"),
    ] {
        clone(&u);
    }
    // The scp-like target runs whole as a clone. Its searched
    // record drops the user, which the unit test names as the
    // price rather than claiming the record intact.
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "clone".into(),
        "git@github.com:o/r".into(),
    ]);
    assert_ran(&sb, &o, "git@github.com:o/r");
    assert!(what_the_fake_held(&sb).contains("git@github.com:o/r"));
    // A standalone password in a searched sentence, with no `@`
    // anywhere to cut at.
    for query in [
        format!("see https://user:{FAKE}?x and details"),
        format!("see https://user:{FAKE} and details"),
        format!("https://user:{FAKE}?x"),
        format!("x https://user:{FAKE}/a y"),
        format!("a https://user:{FAKE}#f b c"),
    ] {
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), query.clone()]);
        assert_ran(&sb, &o, &query);
        assert!(
            what_the_fake_held(&sb).contains(FAKE),
            "{query:?} never reached gh"
        );
        assert!(!audit_text(&sb).contains(FAKE), "{query:?} searched audit");
    }
    // Ordinary links, a port, an IPv6 host and the prose sentences
    // a dotted word or a colon once turned into targets. Each
    // record holds the query whole.
    for query in [
        "see https://e.com/a and details",
        "curl https://localhost:8080/health ok",
        "curl http://127.0.0.1:8080/health",
        "https://e.com:8443/a/b c",
        "https://[::1]:8080/a b",
        "https://e.com/a:b c",
        "note:hello there",
        "issue #123, C#, and what changed?",
        "is v1.2? broken please fix it",
        "time 10:30? really please check",
        "note:? details follow here",
        "a/b? c d e",
        "v1.2 #123 fixed today",
        "e.g. this? more words here",
        "python3.12? yes it works",
        "ratio 3:2# comment here",
        "really?basic+checks",
        "what?really+yes please",
        "file:///home/user/file.txt here",
        // A port closed by the sentence's punctuation, an empty
        // colon that's a comment, a list of links, and an
        // ordinary fragment.
        "visit https://e.com:8080. It works fine today",
        "visit https://e.com:8080, and then check",
        "visit (https://e.com:8080) and then check",
        "visit https://e.com:8080; then check",
        "code //TODO: fix the broken deployment please",
        "https://e.com: and details here",
        "https://a.com:8080,https://b.com/c today",
        "user#basic+checks",
    ] {
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), query.into()]);
        assert_ran(&sb, &o, query);
        assert!(
            audit_text(&sb).contains(query),
            "{query:?} record: {}",
            audit_text(&sb)
        );
    }
    // A shaped word behind the mark isn't prose punctuation, and
    // a real target's tail goes whole, sentence and all.
    let (sb, o) = credential_route(vec![
        "search".into(),
        "issues".into(),
        format!("o/r? {FAKE}"),
    ]);
    assert_ran(&sb, &o, "o/r? shaped");
    assert!(audit_text(&sb).contains("o/r") && !audit_text(&sb).contains(FAKE));
    // A fragment standing alone, with no slash, dot or equals
    // sign to claim it by, and an undotted authority beside an
    // address keeping its host.
    for query in [
        format!("user#token+{FAKE}"),
        format!("user#Bearer+{FAKE}"),
        "user#token+synth1234-secr5678-valu9012".to_string(),
        format!("(user#token+{FAKE})"),
        format!("user#token+{FAKE},next"),
    ] {
        assert_search_clean(&query, &[FAKE, "synth1234"]);
    }
    let (sb, o) = credential_route(vec![
        "search".into(),
        "issues".into(),
        "https://undotted user@example.com today".into(),
    ]);
    assert_ran(&sb, &o, "undotted beside address");
    assert!(
        audit_text(&sb).contains("https://undotted example.com today"),
        "{}",
        audit_text(&sb)
    );
    for query in [
        "see https://e.com/a?x=1 and details",
        "see https://e.com/a#section and details",
    ] {
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), query.into()]);
        assert_ran(&sb, &o, query);
        assert!(audit_text(&sb).contains("see https://e.com/a"), "{query:?}");
        assert!(
            !audit_text(&sb).contains("details"),
            "{query:?} tail stayed"
        );
    }
}

/// A `://` never ends a query that's already open, a query with no
/// `=` scrubs like one with, and GraphQL and the curl pair ask the
/// shared spacing predicate.
///
/// The endpoint spellings below all travel as `api <endpoint>`,
/// the nested link also stands in a field file and a header, and
/// the inline field carries its own three cases. GraphQL travels
/// through `api graphql -f query=…` with the invisible-blank,
/// bidi and variable spellings also in a field file; the wide
/// spacing tables for both readers stand in the unit tests.
#[test]
fn an_open_query_and_the_shared_spacing_answer_on_api_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    const B64: &str = "dXNlcjpwYXNz";
    let z = '\u{200b}';
    let endpoint = |v: &str| credential_route(vec!["api".into(), v.into()]);
    for v in [
        format!("user?x=://Bearer+{FAKE}"),
        format!("user?x=1://Bearer+{FAKE}"),
        format!("user?x=_://Bearer+{FAKE}"),
        format!("user?x=a://Bearer+{FAKE}"),
        format!("user?x=https://Bearer+{FAKE}"),
        format!("user?next=https://e.com/Bearer+{FAKE}"),
        format!("user?next=https://e.com?y=Bearer+{FAKE}"),
        format!("user?next=//e.com/Bearer+{FAKE}"),
        format!("user?next=https:/e.com/Bearer+{FAKE}"),
        format!("user?x=a+b://Bearer+{FAKE}"),
        format!("user?x=Bearer+{FAKE}://"),
        format!("user?x=Bearer+{FAKE}"),
        format!("user?x=Bearer%2B{FAKE}"),
        format!("user?x=Bearer%252B{FAKE}"),
        format!("user%3Fx=Bearer+{FAKE}"),
        format!("user??x=Bearer+{FAKE}"),
        format!("user?x=1;y=Bearer+{FAKE}"),
        format!("user;x?y=Bearer+{FAKE}"),
        format!("user?x=Digest+realm=\"r\",+response=\"{FAKE}\""),
        format!("user?x=Bearer++{FAKE}"),
        format!("user?x=Bearer+token+{FAKE}"),
        format!("user?x=oauth+flows+{B64}"),
        format!("user?token=expired+{FAKE}"),
        format!("user?x=token+flows+{B64}"),
        format!("user#frag,https://e.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag,https://b.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag;https://b.com?x=Bearer+{FAKE}"),
        format!("user#x=https://e.com?y=Bearer+{FAKE}"),
        // A query with no `=` for the scrubber to claim it by.
        format!("user?Bearer+{FAKE}"),
        format!("user?token+{FAKE}"),
        format!("user?Digest+{FAKE}"),
        format!("user?x+Bearer+{FAKE}"),
        format!("x?Bearer+{FAKE}"),
        format!("o/r?Bearer+{FAKE}"),
        format!("user?Bearer+{B64}"),
        format!("search?Bearer+{FAKE}"),
        format!("user?oauth+flows+{B64}"),
        format!("user?password+{FAKE}"),
        format!("user?Bearer {FAKE}"),
        format!("user?token {FAKE}"),
        format!("user?Bearer%20{FAKE}"),
    ] {
        let (sb, o) = endpoint(&v);
        assert_refused_clean(&sb, &o, &[FAKE, B64], &v);
    }
    // A path, a matrix parameter and a fragment — a `?` inside
    // the fragment included — keep their `+`, and ordinary
    // queries run beside them. A path or matrix record may keep
    // the value, which is the named bargain, so this half asks
    // only that the call ran.
    for v in [
        "user?x=oauth+2.0+flows".to_string(),
        "user?x=oauth+flows".to_string(),
        "user?x=C++".to_string(),
        "user?x=1".to_string(),
        format!("user/Bearer+{FAKE}"),
        format!("user;x=Bearer+{FAKE}"),
        format!("user#Bearer+{FAKE}"),
        format!("user#frag?x=Bearer+{FAKE}"),
        format!("user?x=1#frag+Bearer+{FAKE}"),
    ] {
        let (sb, o) = endpoint(&v);
        assert_ran(&sb, &o, &v);
    }
    // The field file and the header read a link's query the same
    // way. A field's own `q=` keeps the bargain in both field
    // seats, and a header carrying no query keeps it too.
    for content in [
        format!("x: https://e.com/y?z=Bearer+{FAKE}"),
        format!("x: https://e.com/y?next=https://f.com/Bearer+{FAKE}"),
        format!("x: user?x=://Bearer+{FAKE}"),
        format!("what?Bearer+{FAKE}"),
        format!("a#b https://e.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag,https://b.com?x=Bearer+{FAKE}"),
        format!("user?token+{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    for content in [
        "really?basic+checks".to_string(),
        format!("q=Bearer+{FAKE}"),
        format!("see https://e.com/a?x=1 Bearer+{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
    for header in [
        format!("Accept: https://e.com/x?y=Bearer+{FAKE}"),
        format!("Accept: https://e.com/x?next=https://f/Bearer+{FAKE}"),
        format!("Accept: what?Bearer+{FAKE}"),
        format!("Accept: user?x=://Bearer+{FAKE}"),
        // A header value reads through its spacing, so this one
        // refuses where the field file above runs.
        format!("Accept: see https://e.com/a?x=1 Bearer+{FAKE}"),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            header.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &header);
    }
    let (sb, o) = credential_route(vec![
        "api".into(),
        "user".into(),
        "-H".into(),
        format!("Accept: Bearer+{FAKE}"),
    ]);
    assert_ran(&sb, &o, "Accept: Bearer+…");
    for (field, want) in [
        (format!("q=Bearer+{FAKE}"), 0),
        ("q=C%2B%2B+templates".to_string(), 0),
        (format!("data=user?x=://Bearer+{FAKE}"), 64),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-f".into(),
            field.clone(),
        ]);
        assert_eq!(o.status.code(), Some(want), "{field:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), usize::from(want == 0), "{field:?}");
    }
    // The searched audit for a query with no `=`: quoted,
    // parenthesised, behind or before a comma, and a shaped word
    // behind prose punctuation.
    for query in [
        format!("a,user?Bearer+{FAKE}"),
        format!("\"user?Bearer+{FAKE}\""),
        format!("(user?Bearer+{FAKE})"),
        format!("user?Bearer+{FAKE},next"),
        format!("user?token+{FAKE}"),
        format!("what?Bearer+{FAKE}"),
        format!("user?oauth+flows+{B64}"),
        format!("user?Digest+{FAKE}"),
        format!("o/r? {FAKE}"),
        format!("v1.2? {FAKE}"),
    ] {
        assert_search_clean(&query, &[FAKE, B64]);
    }
    // GraphQL through its own route, the guide's example and a
    // variable's definition and use included, with the ordinary
    // queries running beside them.
    let graphql = [
        format!("query {{ x(token{z}: \"{FAKE}\") {{ id }} }}"),
        format!("query {{ x(token\u{202a}: \"{FAKE}\") {{ id }} }}"),
        format!("query {{ x(token: \"{FAKE}\") {{ id }} }}"),
        format!("query($t{z}: String = \"{FAKE}\") {{ x(token: $t) {{ id }} }}"),
        format!("query(${z}t: String = \"{FAKE}\") {{ x(token: $t) {{ id }} }}"),
        format!("query($t: String = \"{FAKE}\") {{ x(token: ${z}t) {{ id }} }}"),
        format!("query {{ x(token{z}: 123456) {{ id }} }}"),
        format!("query {{ x(password{z}: \"{FAKE}\") {{ id }} }}"),
    ];
    for query in &graphql {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "graphql".into(),
            "-f".into(),
            format!("query={query}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], query);
    }
    // The after-colon spelling joins the first, guide and variable
    // cases in a field file.
    for content in [
        graphql[0].clone(),
        graphql[1].clone(),
        graphql[3].clone(),
        format!("query {{ x(token:{z}\"{FAKE}\") {{ id }} }}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    for query in [
        "query { viewer { id login } }".to_string(),
        "query { x(token: $token) { id } }".to_string(),
        "query { token: viewer { id } }".to_string(),
        format!("query {{ x(token{z}: $token) {{ id }} }}"),
        "query($t: String) { x(token: $t) { id } }".to_string(),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "graphql".into(),
            "-f".into(),
            format!("query={query}"),
        ]);
        assert_ran(&sb, &o, &query);
    }
    // The curl pair in a field file: the spacing that split the
    // colon, the other flags, a quoted flag, and a dash in front
    // of a shaped word, whose searched audit stands beside it.
    for content in [
        format!("curl -u user:{z}{FAKE}"),
        format!("curl -u user: {FAKE}"),
        format!("curl -u user{z}:{FAKE}"),
        format!("curl -u user {z}:{FAKE}"),
        format!("curl --proxy-user user:{z}{FAKE}"),
        format!("curl -U user:{z}{FAKE}"),
        format!("wget -u user:{z}{FAKE}"),
        format!("curl \"-u\" \"user:{FAKE}\""),
        format!("curl \"-u\" \"user:{z}{FAKE}\""),
        format!("x password{z}-{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
        assert_search_clean(&content, &[FAKE]);
    }
    let (sb, o) = credential_field_file("curl -u user: https://e.com/a");
    assert_ran(&sb, &o, "curl -u user: https://e.com/a");
    assert!(what_the_fake_held(&sb).contains("curl -u user: https://e.com/a"));
}

/// Base64 in its components, the bound across segments and the
/// canonical shapes, on the routes a field takes.
///
/// This test carries a field file for every shape below, an inline
/// field and a searched audit for the bracketed base64, the
/// chunked value and a distribution extra, a header for those
/// and the tilde and a huge version head, and a searched audit
/// for the twenty-segment spelling, the comment seats of the
/// extra and the head, and a timestamp's chunked extension. The wide
/// tables — every punctuation mark, every segment seat, each
/// canonical group with its neighbours, the images and the
/// vocabulary — stand in the unit tests and don't claim these
/// routes.
#[test]
fn base64_the_segment_bound_and_canonical_shapes_answer_on_api_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    const B64: &str = "dXNlcjpwYXNz";
    let v = "synth1234-secr5678-valu9012";
    let refused = [
        format!("token: expired key[{B64}]=no"),
        format!("token: expired # key[{B64}]=no"),
        format!("token: expired x({B64})"),
        format!("token: expired x~{B64}"),
        format!("token: expired {{{B64}}}"),
        format!("token: expired +{B64}"),
        format!("'Bearer ' + {B64}"),
        format!("token: $TOKEN python3 key[{B64}]=no"),
        "token: expired 1.2-abc12345".to_string(),
        "token: expired 1.2-dXNlcjpw".to_string(),
        format!("token: expired {v}"),
        format!("token: expired # {v}"),
        format!("oauth 2.0 {v}"),
        format!("token: $TOKEN docker run {v}"),
        "token: expired synth1234.secr5678.valu9012".to_string(),
        "token: expired synth1234_secr5678_valu9012".to_string(),
        format!("token: expired {v}.json"),
        format!("token: expired python:{v}"),
        format!("token: expired sha256-{}", ["abcd1234"; 20].join("-")),
        format!("token: expired utf8.{}", ["synth1234"; 12].join(".")),
        format!("token: expired {}", ["abcd1234"; 7].join("-")),
        "token: expired ubuntu2204-synth1234".to_string(),
        "token: expired x86_64-synth1234".to_string(),
        "token: expired sha256-abc1234".to_string(),
        "token: expired utf8-hunter123".to_string(),
        "token: expired test12345.py".to_string(),
        "token: expired myapp:build-123456".to_string(),
        "token: expired GHSA-jfh8-c2jp-5v3q".to_string(),
        "token: expired abc123".to_string(),
        "token: expired myapp:abc1234".to_string(),
        "token: expired synth1234.secr5678.1".to_string(),
        "token: expired -p8080:80-synth1234".to_string(),
        "token: expired 1000ms-synth1234".to_string(),
        format!("token: expired 1.2+{B64}-1ubuntu1"),
        "token: expired # 1.2+dXNlcjpw-1ubuntu1".to_string(),
        "token: expired 1.2~dXNlcjpw-1ubuntu1".to_string(),
        "token: expired 1.2+synth1234-1ubuntu1".to_string(),
        "token: expired sha256-dXNlcjpw".to_string(),
        "token: expired # 123456.789012-abcd1234".to_string(),
        "token: expired 12345678T123456".to_string(),
        "token: expired 123456ms-234567ms-345678ms-456789ms".to_string(),
        "token: expired python1234-node5678-ubuntu9012-ruby3456".to_string(),
        "token: expired 20240115123456_create.abcd1234".to_string(),
        "token: expired synth1234:CVE-2021-12345678".to_string(),
        "token: expired synth1234=20240115123456_create_users.rb".to_string(),
        "token: expired g++-12-aaaaaaaa-bbbbbbbb-cccccccc-dddddddd-eeeeeeee-ffffffff".to_string(),
    ];
    for content in &refused {
        let (sb, o) = credential_field_file(content);
        assert_refused_clean(
            &sb,
            &o,
            &[FAKE, B64, "dXNlcjpw", "synth1234", "abcd1234"],
            content,
        );
    }
    for content in [
        format!("token: expired key[{B64}]=no"),
        format!("token: expired {v}"),
        "token: expired 1.2+dXNlcjpw-1ubuntu1".to_string(),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-f".into(),
            format!("data={content}"),
        ]);
        assert_refused_clean(&sb, &o, &[B64, "dXNlcjpw", "synth1234"], &content);
        assert_search_clean(&content, &[B64, "dXNlcjpw", "synth1234"]);
    }
    assert_search_clean(&refused[18], &["abcd1234"]);
    for content in [
        "token: expired # 1.2+dXNlcjpw-1ubuntu1",
        "token: expired # 123456.789012-abcd1234",
        "token: expired # 20240115123456_create.abcd1234",
    ] {
        assert_search_clean(content, &["dXNlcjpw", "abcd1234"]);
    }
    for header in [
        format!("Accept: token: expired # key[{B64}]=no"),
        format!("Accept: token: expired x~{B64}"),
        format!("Accept: token: expired # {v}"),
        "Accept: token: expired # 1.2+dXNlcjpw-1ubuntu1".to_string(),
        "Accept: token: expired # 123456.789012-abcd1234".to_string(),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            header.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[B64, "dXNlcjpw", "synth1234"], &header);
    }
    // The shapes the bound mustn't take, reaching gh whole. The
    // single structured segment and the code expression run here
    // beside the canonical groups they were confused with.
    for content in [
        "token: expired GitHubActions",
        "token: expired key[0]=no",
        "token: expired 1.2-rc1",
        "x: 'Basic ' + base64.b64encode(creds)",
        "token: expired node20-alpine319",
        "token: expired python312-slim1",
        "token: $TOKEN tail server.log.1",
        "token: $TOKEN ls libc.so.6",
        "token: $TOKEN docker run -p127.0.0.1:8080 nginx",
        "token: expired -p127.0.0.1:8080:80",
        "token: $TOKEN docker run -p8080:80 nginx",
        "token: expired 1000ms",
        "token: expired 1024Mi",
        "token: $TOKEN grep CVE-2021-44228 app.log",
        "token: expired myapp:12345",
        "token: $TOKEN apt install g++-12",
        "token: $TOKEN apt install libstdc++6",
        "token: $TOKEN openssl 3.0.2-0ubuntu1.15",
        "token: expired 1:2.34-3ubuntu1",
        "token: expired IMG_20240115_123456.jpg",
        "token: expired 20240115123456_create_users.rb",
        "token: expired hunter123:20",
        "token: expired hunter123=no",
        "token: expired python:hunter123",
        "token: expired abcd1234:20",
        "jwt p256 tokens",
        "digest hmacsha256 hashes",
        "token: expired on kubernetes129",
        "token: expired on timescaledb2.14",
        "token: $TOKEN docker run python:3.12-windowsservercore-ltsc2022",
        "token: $TOKEN ssh -oStrictHostKeyChecking=no host",
        "token: expired 1.2+dfsg-1ubuntu1",
        "token: expired 1.2+git20240115-1",
        "token: expired 1.2-abcd1234",
        "token: expired 20240115T123456Z",
        "token: expired 10.0.22631.2861-rc1",
        "token: expired 2024-01-15T12:34:56+05:00",
        "token: expired ubuntu2204-python312-node2011-ruby321",
        "token: expired backup2024:CVE-2021-44228",
        "token: expired 20240115123456_add_foreign_key_to_users_and_create_index_on_email.rb",
    ] {
        let (sb, o) = credential_field_file(content);
        assert_ran(&sb, &o, content);
        assert!(
            what_the_fake_held(&sb).contains(content),
            "{content:?} never reached gh: {:?}",
            what_the_fake_held(&sb)
        );
    }
}

/// A finished link in front of a marked password, and a list's
/// second link in every host spelling, on the routes that were
/// missing. The list cases travel as a clone, a homepage and a
/// searched audit; the second link's query travels as an api
/// endpoint, a field file and a header for each spelling, with
/// the `+` bargains running beside them. The wide tables — all
/// 543 spacing spellings, brackets, ports and custom schemes —
/// stand in the unit tests.
#[test]
fn every_authority_and_host_spelling_answers_on_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    let z = '\u{200b}';
    for text in [
        format!("https://e.com/a,https://user:{FAKE}?x @github.com/o/r"),
        format!("https://e.com/a,https://user:{FAKE}?x{z}@github.com/o/r"),
        format!("https://e.com:8080,https://user:{FAKE}?x @github.com/o/r"),
        format!("//e.com/a,//user:{FAKE}?x @github.com/o/r"),
        format!("a@b.com,https://e.com/a,https://user:{FAKE}?x @github.com/o/r"),
        format!("https://e.com/a,https://user:{FAKE}?x"),
        format!("https://a.com/1,https://b.com/2,https://user:{FAKE}?x @github.com/o/r"),
        format!("https://[::1]:8080/a,https://user:{FAKE}?x @github.com/o/r"),
        format!("https://e.com/a,custom:\\\\user:{FAKE}?x @github.com/o/r"),
        format!("https://user: x {FAKE} @github.com/o/r"),
        format!("https://us er:{FAKE}?x a b c d e @github.com/o/r"),
        format!("https:/ /user:{FAKE}?x @github.com/o/r"),
        format!("https://user:8080/{FAKE} @github.com/o/r"),
        format!("https://[user:{FAKE}?x @github.com/o/r]"),
    ] {
        let (sb, o) = credential_route(vec!["repo".into(), "clone".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            text.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    // The ordinary list and comment the join mustn't take.
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "edit".into(),
        "o/r".into(),
        "--homepage".into(),
        "https://a.com:8080,https://b.com/c".into(),
    ]);
    assert_ran(&sb, &o, "ordinary list homepage");
    let (sb, o) = credential_field_file("//TODO: fix the deployment");
    assert_ran(&sb, &o, "TODO comment");

    for opening in [
        "https://",
        "https:/",
        "https:",
        "https:\\\\",
        "//",
        "\\\\",
        "\\/",
        "custom://",
        "custom:\\\\",
        "git+ssh://",
        "HTTPS://",
        "file:",
        "ssh:",
    ] {
        let text = format!("https://a.com#frag,{opening}b.com?x=Bearer+{FAKE}");
        let (sb, o) = credential_field_file(&text);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let endpoint = format!("user#frag,{opening}b.com?x=Bearer+{FAKE}");
        let (sb, o) = credential_route(vec!["api".into(), endpoint.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &endpoint);
    }
    // Nothing form-decodes these seats, in a field as readily
    // as on the endpoint.
    for text in [
        format!("user/Bearer+{FAKE}"),
        format!("user;x=Bearer+{FAKE}"),
        format!("user#frag?x=Bearer+{FAKE}"),
        format!("user#frag,//b.com?x=1#Bearer+{FAKE}"),
    ] {
        let (sb, o) = credential_route(vec!["api".into(), text.clone()]);
        assert_ran(&sb, &o, &text);
    }
    let (sb, o) = credential_field_file(&format!("q=Bearer+{FAKE}"));
    assert_ran(&sb, &o, "field q=");

    // The residues on their routes: a slash inside base64, a
    // command by its basename, and a curl pair riding on a
    // query's endpoint.
    let (sb, o) = credential_field_file("token: expired # dXNlcj/wYXNz");
    assert_refused_clean(&sb, &o, &["dXNlcj"], "base64 slash");
    assert_search_clean("token: expired # dXNlcj/wYXNz", &["dXNlcj"]);
    for content in [
        format!("/usr/bin/curl -u user:{FAKE}"),
        format!("curl.exe -u user:{FAKE}"),
        "token: expired src/MySQLClient".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        if content.contains(FAKE) {
            assert_refused_clean(&sb, &o, &[FAKE], &content);
        } else {
            assert_ran(&sb, &o, &content);
        }
    }
    let (sb, o) = credential_route(vec!["api".into(), format!("user?curl+-u+user:{FAKE}")]);
    assert_refused_clean(&sb, &o, &[FAKE], "query curl");
    // The seams an independent audit found, records beside the
    // exits. A colon tail or a punctuation word used to take a
    // bare password's claim off it, so a refusal carried the
    // whole input in its own record.
    for text in [
        format!("user:{FAKE}:xx @github.com/o/r"),
        format!("user:{FAKE}: @github.com/o/r"),
        format!("https://e.com/a,user:{FAKE}:xx @github.com/o/r"),
        format!("https://e.com/a,user:{FAKE}:xx"),
        format!("a@b.com,user:{FAKE}:xx @github.com/o/r"),
        format!("user:{FAKE} x/y @github.com/o/r"),
        format!("user:{FAKE} ?x @github.com/o/r"),
        format!("user:{FAKE} https://e.com/a @github.com/o/r"),
        format!("user:{FAKE}:abcdefghijkl @github.com/o/r"),
    ] {
        let (sb, o) = credential_route(vec!["repo".into(), "clone".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            text.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    // Five plain words are still the bound that keeps theirs.
    let priced = format!("user:{FAKE} a b c d e @github.com/o/r");
    let (sb, o) = credential_route(vec!["search".into(), "issues".into(), priced.clone()]);
    assert_ran(&sb, &o, &priced);
    assert!(audit_text(&sb).contains(FAKE), "the bare bound moved");

    for content in [
        format!("true;curl -u user:{FAKE}"),
        format!("echo x|curl -u user:{FAKE}"),
        format!("false||curl -u user:{FAKE}"),
        format!("x,curl -u user:{FAKE}"),
        format!("https://e.com/a,/usr/bin/curl -u user:{FAKE}"),
        format!("libstdc++.so.6,curl -u user:{FAKE}"),
        format!("FOO=1,curl -u user:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
        assert_search_clean(&content, &[FAKE]);
    }
    for opening in ["//", "https:", "custom:\\\\", "git+ssh://", ""] {
        let text = format!("user#frag,{opening}b.com?x=1,curl+-u+user:{FAKE}");
        for args in [
            vec!["api".into(), text.clone()],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
        ] {
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE], &text);
        }
        let (sb, o) = credential_field_file(&text);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
    }
    // A list item the grammar doesn't call an authority still
    // refuses for its own query, where one fragment keeps its
    // `+` beside it.
    for text in [
        format!("user#frag,custom:/b.com?x=Bearer+{FAKE}"),
        format!("user#frag,custom:b.com?x=Bearer+{FAKE}"),
        format!("user#frag,/b.com?x=Bearer+{FAKE}"),
        format!("user#frag,b.com?x=Bearer+{FAKE}"),
    ] {
        let (sb, o) = credential_route(vec!["api".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
    }
    // Ordinary words holding a scheme's name, and mentions
    // beside a comment or a dotted host, keep their calls and
    // their records.
    for text in [
        "profile:user @mention",
        "digit:123456 @mention",
        "//TODO: fix the deployment @mention today",
        "https://e.com: and details @mention today",
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, text);
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text.into()]);
        assert_ran(&sb, &o, text);
        assert!(audit_text(&sb).contains(text), "{text:?} record moved");
    }
    for value in [
        "dXNlcj//pwYXNz",
        "dXNlcj/+pwYXNz",
        "dXNlcjr///8=",
        "YWJjZG/VmZ2hp/amts",
    ] {
        let doc = format!("token: expired # {value}");
        let (sb, o) = credential_field_file(&doc);
        assert_refused_clean(&sb, &o, &[value], &doc);
        assert_search_clean(&doc, &[value]);
    }
    // A mention or an address in front of the shaped word
    // doesn't hide it, and no second `@` doesn't leave a
    // refusal holding what follows the first one.
    for text in [
        format!("https://user: x @mention {FAKE} @github.com/o/r"),
        format!("https://user: x a@b.com {FAKE} @github.com/o/r"),
        format!("https://user: x a%40b.com {FAKE} @github.com/o/r"),
        format!("https://user: x a@b.com {FAKE}"),
        format!("https://e.com/a,https://user: x a@b.com {FAKE} @github.com/o/r"),
        format!("https://user:8080/docs a@b.com {FAKE} @github.com/o/r"),
    ] {
        let (sb, o) = credential_route(vec!["repo".into(), "clone".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            text.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    for content in [
        format!("<b>curl -u user:{FAKE}</b>"),
        format!("a=<b>curl -u user:{FAKE}</b>"),
        format!("true(curl -u user:{FAKE}"),
        format!("true{{curl -u user:{FAKE}"),
        format!("true>curl -u user:{FAKE}"),
        format!("true`curl -u user:{FAKE}"),
        format!("true!curl -u user:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
        assert_search_clean(&content, &[FAKE]);
    }
    for content in [
        "<b>curl -u user:expired</b>".to_string(),
        format!("<b>https://e.com/curl -u user:{FAKE}</b>"),
        "<p>//TODO: fix the deployment @mention today</p>".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
    // A list item's username in the spellings the guard used
    // to shelter, with no `@` anywhere, on every route the
    // review found it in. Spacing after the comma is a list
    // too, and a field file still needs a command on the line
    // for the spaced spelling.
    for text in [
        format!("https://e.com/a,user+tag:{FAKE}"),
        format!("https://e.com/a,~user:{FAKE}"),
        format!("https://e.com/a,user!x:{FAKE}:xx"),
        format!("https://e.com/a,user:x:{FAKE}:xx"),
        format!("https://e.com/a,(user:{FAKE})"),
        format!("https://e.com/a,üser:{FAKE}"),
        format!("https://e.com/a, user+tag:{FAKE}"),
        format!("https://e.com/a user+tag:{FAKE}"),
    ] {
        let (sb, o) = credential_route(vec!["repo".into(), "clone".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            text.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    for content in [
        format!("https://e.com/a,user+tag:{FAKE}"),
        format!("curl https://e.com/a, user+tag:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    // A spaced bare second link in a header and a homepage,
    // beside the comma items above, with the unspaced pipe
    // keeping its price on the same routes.
    for text in [
        format!("https://a.com#frag b.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag\tb.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag /b.com?x=Bearer+{FAKE}"),
        format!("https://a.com#frag custom:b.com?x=Bearer+{FAKE}"),
        format!("user#frag ?x=Bearer+{FAKE}"),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        let (sb, o) = credential_route(vec![
            "repo".into(),
            "edit".into(),
            "o/r".into(),
            "--homepage".into(),
            text.clone(),
        ]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    for text in [
        format!("user#frag|b.com?x=Bearer+{FAKE}"),
        format!("user?x=1#frag Bearer+{FAKE}"),
        "https://e.com:8080|https://b.com/docs".to_string(),
        "https://e.com/a,2024-01-01T10:30:00.123456Z".to_string(),
        "{\"a\":1,\"sha\":\"abc123456\"}".to_string(),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &text);
    }
    // A finished link behind the item, plain items between,
    // and the endpoint record, which cleaning used to strip
    // of the context the item claimed through.
    for text in [
        format!("https://e.com/a,user:{FAKE},https://b.com/docs"),
        format!("https://e.com/a, docs user:{FAKE}"),
        format!("b.com user:{FAKE}"),
        format!("user:{FAKE} https://e.com/a"),
    ] {
        let (sb, o) = credential_route(vec!["api".into(), text.clone()]);
        assert_refused_clean(&sb, &o, &[FAKE], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    let (sb, o) = credential_route(vec![
        "api".into(),
        format!("https://e.com/a user+tag:{FAKE}"),
    ]);
    assert_refused_clean(&sb, &o, &[FAKE], "endpoint record");
    for content in [
        "token: expired libQt5Core.so.5".to_string(),
        "token: expired 1.0-1~exp1".to_string(),
        "# dXNlcj/wYXNz".to_string(),
        "see https://e.com:8080,docs and more".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
}

/// Spaced context on its routes, and a dash-headed target in a clone
/// and a gist.
///
/// The readers stand in the unit test beside this one; what only a
/// call can say is that the clone, homepage, header, `--input`, gist
/// and api endpoint answer the same way, that the api refusal no
/// longer keeps an encoded colon's item in its own record, and that
/// `-b.com` doesn't become a body for standing on a command that
/// doesn't have one. Text a command really takes, a search, and a
/// command with no judged place keep theirs.
#[test]
fn spaced_context_and_a_dash_headed_target_answer_on_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    for text in [
        format!("a%3Ab user:{FAKE}"),
        format!("custom%3Ab.com user:{FAKE}"),
        format!("%3A user:{FAKE}"),
        format!("a%253Ab user:{FAKE}"),
        format!("hello%20world user:{FAKE}"),
        format!("(b.com) user:{FAKE}"),
        format!("[b.com] user:{FAKE}"),
        format!("\"b.com\" user:{FAKE}"),
        format!("<b.com> user:{FAKE}"),
        format!("**b.com** user:{FAKE}"),
        format!("**[::1]** user:{FAKE}"),
        format!("[link](b.com) user:{FAKE}"),
        format!("(repos/o/r) user:{FAKE}"),
        format!("localhost user:{FAKE}"),
        format!("LOCALHOST user:{FAKE}"),
        format!("localhost/x user:{FAKE}"),
        format!("127.0.0.1 user:{FAKE}"),
        format!("-b.com user:{FAKE}"),
        format!(".b.com user:{FAKE}"),
        format!("b.com- user:{FAKE}"),
        format!("-localhost user:{FAKE}"),
        format!("user:{FAKE} (b.com)"),
        format!("a%3Ab a b c d user:{FAKE}"),
    ] {
        for args in [
            vec!["repo".into(), "clone".into(), text.clone()],
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.clone(),
            ],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
            vec!["gist".into(), "view".into(), text.clone()],
            vec!["api".into(), text.clone()],
        ] {
            // `-b` on the api line is its exact parser's unknown
            // flag, and `-localhost` its `-l`; the refusal is
            // still the seat's answer and its record is clean.
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        }
        let (sb, o) = run_body_route("input-file", &text);
        assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        assert_search_clean(&text, &[FAKE]);
        // A field file still reads prose until a command stands
        // on its line.
        let (sb, o) = credential_field_file(&text);
        assert_ran(&sb, &o, &text);
    }
    for content in [
        format!("curl a%3Ab user:{FAKE}"),
        format!("curl (b.com) user:{FAKE}"),
        format!("curl localhost user:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    // What a target command's parser consumed: a shorthand it
    // doesn't give that meaning, its real upstream name and
    // filename, a git branch and the directory beside a clone.
    for args in [
        vec![
            "repo".into(),
            "clone".into(),
            "-b".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec!["repo".into(), "clone".into(), format!("-u.com user:{FAKE}")],
        vec![
            "repo".into(),
            "clone".into(),
            "-u".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "-q".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec![
            "gist".into(),
            "view".into(),
            "-f".into(),
            format!("b.com user:{FAKE}"),
            "abc".into(),
        ],
        vec!["pr".into(), "view".into(), format!("-b.com user:{FAKE}")],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "--branch".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "--".into(),
            format!("-b.com user:{FAKE}"),
        ],
    ] {
        let label = args.join(" ");
        let (sb, o) = credential_route(args);
        assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &label);
    }
    // Real targets and the text a command really takes.
    for args in [
        vec!["repo".into(), "clone".into(), "o/r".into()],
        vec![
            "repo".into(),
            "clone".into(),
            "https://github.com/o/r".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "git@github.com:o/r.git".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "--branch".into(),
            "foo".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "-b".into(),
            "foo".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "-u".into(),
            "up".into(),
            "o/r".into(),
        ],
        vec![
            "gist".into(),
            "view".into(),
            "-f".into(),
            "file.txt".into(),
            "abc".into(),
        ],
        vec![
            "issue".into(),
            "edit".into(),
            "1".into(),
            "-R".into(),
            "o/r".into(),
            "-b".into(),
            "b.com commit:3cda9943ff3f passed".into(),
        ],
        vec![
            "issue".into(),
            "edit".into(),
            "1".into(),
            "-R".into(),
            "o/r".into(),
            "-t".into(),
            "(b.com) commit:3cda9943ff3f".into(),
        ],
        vec![
            "pr".into(),
            "view".into(),
            "1".into(),
            "-t".into(),
            "b.com commit:3cda9943ff3f".into(),
        ],
        vec![
            "pr".into(),
            "view".into(),
            "1".into(),
            "-q".into(),
            "b.com commit:3cda9943ff3f".into(),
        ],
        vec![
            "issue".into(),
            "create".into(),
            "-R".into(),
            "o/r".into(),
            "--title".into(),
            "(b.com) commit:3cda9943ff3f passed".into(),
            "--body".into(),
            "x".into(),
        ],
        vec!["pr".into(), "list".into(), "-bL1000".into()],
    ] {
        let label = args.join(" ");
        let (sb, o) = credential_route(args);
        assert_ran(&sb, &o, &label);
    }
    // The bound and the prose prices, on a route and in a record.
    for text in [
        format!("(b.com) a b c d e user:{FAKE}"),
        format!("o/r user:{FAKE}"),
        format!("(docs) user:{FAKE}"),
        format!("myhost user:{FAKE}"),
        "and/or commit:3cda9943ff3f passed".to_string(),
        "Results, commit:3cda9943ff3f passed".to_string(),
        "100% commit:3cda9943ff3f passed".to_string(),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &text);
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text.clone()]);
        assert_ran(&sb, &o, &text);
        if text.contains(FAKE) {
            assert!(audit_text(&sb).contains(FAKE), "{text:?} price moved");
        }
    }
}

/// An escaped or glued mark on its routes, and the two
/// dash-headed spellings the exact parsers swallowed.
///
/// The readers stand in the unit test beside this one; what
/// only a call can say is that a clone, a homepage, a header,
/// `--input`, a gist and the api endpoint answer the same
/// way, that a target's refusal for a spaced sign or escaped
/// colon no longer keeps the value in its own record, and that
/// `-https://…` on the api line and `-localhost …` behind a
/// clone's `--` aren't a template and an upstream name for
/// standing where a boolean letter comes first. A template
/// spelled as itself, real git flags, mentions and field
/// prose keep theirs.
#[test]
fn an_escaped_or_glued_mark_answers_on_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    for text in [
        format!("b.com %3A {FAKE}"),
        format!("b.com user %253A {FAKE}"),
        format!("b.com user\\u003a{FAKE}"),
        format!("b.com user&#58;{FAKE}"),
        format!("b.com user：{FAKE}"),
        format!("(b.com): {FAKE}"),
        format!("localhost: {FAKE}"),
        format!("2024-01-01T10:30:00[America/New_York]: {FAKE}"),
        format!("b.com:user:{FAKE}"),
        format!("b.com＆user:{FAKE}"),
        format!("https://e.com/a,@{FAKE}"),
        format!("https://e.com/a,@@{FAKE}"),
        format!("b.com @{FAKE}"),
        format!("a\\nb user:{FAKE}"),
        format!("a\\\"b user:{FAKE}"),
    ] {
        for args in [
            vec!["repo".into(), "clone".into(), text.clone()],
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.clone(),
            ],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
            vec!["gist".into(), "view".into(), text.clone()],
            vec!["api".into(), text.clone()],
        ] {
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        }
        let (sb, o) = run_body_route("input-file", &text);
        assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        assert_search_clean(&text, &[FAKE]);
    }
    // A spaced sign: the targets refuse the userinfo they see
    // and the record goes whole, while a header keeps running
    // it the way it runs a spaced query.
    for text in [
        format!("localhost @ {FAKE}"),
        format!("b.com@ {FAKE}"),
        format!("(b.com)@ {FAKE}"),
        format!("[fe80::1] @ {FAKE}"),
    ] {
        for args in [
            vec!["repo".into(), "clone".into(), text.clone()],
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.clone(),
            ],
            vec!["gist".into(), "view".into(), text.clone()],
            vec!["api".into(), text.clone()],
        ] {
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        }
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &text);
        assert_search_clean(&text, &[FAKE]);
    }
    // A field still reads prose until a command stands on its
    // line, and a tight list claims without one. The continued
    // command and the plain newline keep their distinction in
    // the escaped spelling too.
    for content in [
        format!("curl b.com user\\u003a{FAKE}"),
        format!("curl https://e.com/a,\\\nuser\\u003a{FAKE}"),
        format!("https://e.com/a,user\\u003a{FAKE}"),
        format!("https://e.com/a,@{FAKE}"),
        format!("docs token\\u003d{FAKE}"),
        format!("docs token&#61;{FAKE}"),
        format!("curl (b.com): {FAKE}"),
        format!("curl a\\nb user:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    for content in [
        format!("b.com user\\u003a{FAKE}"),
        format!("(b.com): {FAKE}"),
        format!("curl https://e.com/a,\nuser:{FAKE}"),
        "The docs at https://e.com/a%20b explain &amp; and &mdash; and &#39;quotes&#39; for readers.".to_string(),
        "The mirror example.com:3cda9943ff3f is live and the docs explain it.".to_string(),
        "Thanks @alice2024 and @bob123456 for the review!".to_string(),
        "a\\nb commit:3cda9943ff3f".to_string(),
        format!("{{\"data\":\"https://e.com/a, docs user&#58;{FAKE}\"}}"),
        "{\"body\":\"she said \\u0022hi\\u0022 today\"}".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
    // The dash-headed spellings, the api values nobody judged,
    // and an item beside a context a record marker hid. The
    // call still doesn't join arguments; the clone's refusal
    // for the line it can see is where the record is asked.
    for args in [
        vec!["api".into(), format!("-https://e.com/a user:{FAKE}")],
        vec!["api".into(), format!("-https:e.com user:{FAKE}")],
        vec!["api".into(), format!("-ihttps://e.com/a user:{FAKE}")],
        vec![
            "api".into(),
            "--method".into(),
            format!("https://e.com/a user:{FAKE}"),
            "user".into(),
        ],
        vec![
            "api".into(),
            "user".into(),
            "--cache".into(),
            format!("https://e.com/a user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            format!("-localhost user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "--".into(),
            format!("-localhost user:{FAKE}"),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "-b.com".into(),
            format!("user:{FAKE}"),
        ],
        vec![
            "gist".into(),
            "view".into(),
            "-b.com".into(),
            format!("user:{FAKE}"),
        ],
    ] {
        let label = args.join(" ");
        let (sb, o) = credential_route(args);
        assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &label);
    }
    // Text a command really takes reaches gh, and its record
    // is clean where a glued colon now claims.
    let (sb, o) = credential_route(vec![
        "issue".into(),
        "create".into(),
        "-R".into(),
        "o/r".into(),
        "--label".into(),
        format!("-(b.com): {FAKE}"),
        "--title".into(),
        "t".into(),
    ]);
    assert_ran(&sb, &o, "label");
    assert!(!audit_text(&sb).contains(FAKE), "the label record");
    for args in [
        vec![
            "api".into(),
            "user".into(),
            "-t".into(),
            "{{.login}}".into(),
        ],
        vec!["api".into(), "user".into(), "-it{{.login}}".into()],
        vec!["api".into(), "user".into(), "-q".into(), ".login".into()],
        vec![
            "api".into(),
            "user".into(),
            "--template".into(),
            format!("b.com user:{FAKE}"),
        ],
        vec!["api".into(), "user".into(), "--cache".into(), "1h".into()],
        vec!["api".into(), "-X".into(), "GET".into(), "user".into()],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "-o".into(),
            "upstream".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "-bdependabot/npm_and_yarn/lodash-4.17.21".into(),
        ],
        vec![
            "repo".into(),
            "clone".into(),
            "o/r".into(),
            "--".into(),
            "-j4".into(),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            "Accept: Thanks @alice2024 and @bob123456 for the review!".into(),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            "Accept: @alice2024,@bob123456,@carol".into(),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: docs user@{FAKE}"),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: b.com a b c d e user:{FAKE}"),
        ],
    ] {
        let label = args.join(" ");
        let (sb, o) = credential_route(args);
        assert_ran(&sb, &o, &label);
    }
}

/// A pin beside an instant or an item, on the routes a call
/// actually takes.
///
/// The unit test carries the readers; what only a call can say
/// is that the clone, homepage, header, input, gist and api
/// seats agree, that a search record keeps the pin without
/// keeping the item in front of it, and that the api command
/// field doesn't keep what its argv cleaned. A bracketed zone
/// standing where a clone target belongs still names another
/// host, which isn't the credential guard's answer, so the
/// ordinary zone spellings run in the seats that read text and
/// the clock chain carries the clone.
#[test]
fn a_pin_beside_an_instant_or_an_item_answers_on_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    let sha = "3cda9943ff3f";
    let pin = format!("actions/checkout@{sha}");
    let zone = "2024-01-01T10:30:00[America/New_York]";
    let regex = r"[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}";
    let core = |text: &str| {
        for args in [
            vec!["repo".into(), "clone".into(), text.to_string()],
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.to_string(),
            ],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
            vec!["gist".into(), "view".into(), text.to_string()],
            vec!["api".into(), text.to_string()],
        ] {
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], text);
            if text.contains(&pin) && !text.starts_with("Accept") {
                // The header record is redacted whole; every
                // other seat keeps the pin it was given.
                let audit = audit_text(&sb);
                assert!(
                    audit.contains(&pin) || audit.contains("<redacted>"),
                    "{text:?} lost the pin: {audit}"
                );
            }
        }
        for route in ["input-file", "input-stdin"] {
            let (sb, o) = run_body_route(route, text);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], text);
        }
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text.to_string()]);
        assert_ran(&sb, &o, text);
        assert!(!audit_text(&sb).contains(FAKE), "{text:?} searched audit");
        if text.contains(&pin) {
            assert!(
                audit_text(&sb).contains(&pin),
                "{text:?} search lost the pin"
            );
        }
    };
    for text in [
        format!("user:{FAKE},{pin}"),
        format!("user:{FAKE} {pin}"),
        format!("user:{FAKE};{pin}"),
        format!("user\\u003a{FAKE},{pin}"),
        format!("{zone},{pin},user\\u003a{FAKE}"),
        format!("user:{FAKE},o/r@{sha}"),
        format!("user:{FAKE},ubuntu@{sha}"),
        format!("user:{FAKE},{regex}"),
        format!("2024-01-01T10:30:00,123456[UTC]: {FAKE}"),
        format!("2024-01-01T10:30:00,123456Z: {FAKE}"),
        format!("10:30:00,123456: {FAKE}"),
        format!("@{FAKE},b.com"),
        format!("@{FAKE},{pin}"),
        format!("@{FAKE},{zone}"),
        format!("@{FAKE},https://e.com/a"),
        format!("curl https://e.com/a user:\\\n{FAKE}"),
        format!("curl https://e.com/a: \\\n{FAKE}"),
        format!("curl {zone}: \\\n{FAKE}"),
        format!("curl https://e.com/a user\\u003a\\\n{FAKE}"),
        format!("{zone}: {FAKE}"),
        format!("{zone} user:{FAKE}"),
    ] {
        core(&text);
    }
    // The item in its own argument, where the call doesn't
    // join arguments and the whole-line record still has to
    // clean it, and the api command field beside its argv.
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "clone".into(),
        format!("user:{FAKE}"),
        pin.clone(),
    ]);
    assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], "clone item then pin");
    assert!(audit_text(&sb).contains(&pin), "the clone lost the pin");
    let endpoint = format!("{zone},{pin},user\\u003a{FAKE}");
    let (sb, o) = credential_route(vec!["api".into(), endpoint.clone()]);
    assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &endpoint);
    assert!(
        audit_text(&sb).contains(&format!("api GET {zone},{pin},")),
        "the api command field: {}",
        audit_text(&sb)
    );
    // Ordinary pins behind zones and clock chains, mentions
    // and ordinary folds. The field seats read prose, so a
    // spaced item beside a pin still runs there while the
    // tight list and the command refuse.
    for text in [
        format!("{zone} {pin}"),
        format!("{zone},{pin}"),
        format!("10:30:45,11:00:00,{pin}"),
        format!("10:30:45.123456Z,{pin}"),
        format!("2024-01-01T10:30:00,123456Z,{pin}"),
        format!("curl {zone} \\\n{pin}"),
        "@alice2024,@bob123456".to_string(),
        "Thanks @alice2024 and @bob123456 for the review!".to_string(),
    ] {
        for args in [
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.clone(),
            ],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
            vec!["search".into(), "issues".into(), text.clone()],
        ] {
            let (sb, o) = credential_route(args);
            // A mention standing where a homepage belongs is
            // userinfo to that seat, so only the text seats
            // carry the mention spellings.
            if text.contains("@alice") && audit_text(&sb).contains("--homepage") {
                continue;
            }
            assert_ran(&sb, &o, &text);
            if text.contains(&pin) && !audit_text(&sb).contains("<redacted>") {
                assert!(audit_text(&sb).contains(&pin), "{text:?} lost the pin");
            }
        }
        for route in ["input-file", "input-stdin", "field-file", "field-inline"] {
            let (sb, o) = run_body_route(route, &text);
            assert_ran(&sb, &o, &text);
        }
    }
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "clone".into(),
        format!("10:30:45,11:00:00,{pin}"),
    ]);
    assert_ran(&sb, &o, "clock chain clone");
    for content in [
        format!("curl https://e.com/a user:\\\n{FAKE}"),
        format!("@{FAKE},b.com"),
        format!("https://e.com/a,@{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    for content in [
        format!("curl https://e.com/a,\nuser:{FAKE}"),
        format!("see https://e.com/a,\\\nuser:{FAKE}"),
        format!("docs,@{FAKE}"),
        "curl https://e.com/a \\\n--output out.json".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
}

/// An escape on both sides of an unnamed colon, and the core
/// GitHub calls, on the routes a call actually takes.
///
/// The unit tests carry the full cross; what only a call can say
/// is that the clone, homepage, header, input, gist, api and
/// search seats agree about the leak and its record, that a
/// dash-headed context beside it doesn't keep the value in the
/// refusal, and that the realistic calls reach the fake with
/// what the caller sent rather than merely exiting zero.
#[test]
fn an_escape_context_and_the_core_calls_answer_on_routes() {
    const FAKE: &str = "FAKE-SYNTH-123456";
    for text in [
        format!("a%3Ab %3A {FAKE}"),
        format!("a%2Fb %3A {FAKE}"),
        format!("hello%20world %3A {FAKE}"),
        format!("a\\nb %3A {FAKE}"),
        format!("a\\u003ab &#58; {FAKE}"),
        format!("a&colon;b &colon; {FAKE}"),
        format!("a%253Ab %253A {FAKE}"),
        format!("a：b %3A {FAKE}"),
        format!("a：b user:{FAKE}"),
        format!("%3A {FAKE} a%3Ab"),
        format!("a%3Ab%3A {FAKE}"),
        format!("a%3Ab%3A{FAKE}"),
        format!("hello%20world%3A {FAKE}"),
        format!("a%3Ab user\\u0040{FAKE}"),
        format!("\\d user:{FAKE}"),
    ] {
        for args in [
            vec!["repo".into(), "clone".into(), text.clone()],
            vec![
                "repo".into(),
                "edit".into(),
                "o/r".into(),
                "--homepage".into(),
                text.clone(),
            ],
            vec![
                "api".into(),
                "user".into(),
                "-H".into(),
                format!("Accept: {text}"),
            ],
            vec!["gist".into(), "view".into(), text.clone()],
            vec!["api".into(), text.clone()],
        ] {
            let (sb, o) = credential_route(args);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        }
        for route in ["input-file", "input-stdin"] {
            let (sb, o) = run_body_route(route, &text);
            assert_refused_clean(&sb, &o, &[FAKE, "FAKE"], &text);
        }
        assert_search_clean(&text, &[FAKE]);
    }
    // A context a record marker hid in the neighbouring
    // argument, and a command an escape glued together in a
    // field file.
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "clone".into(),
        "-a%3Ab".into(),
        format!("%3A {FAKE}"),
    ]);
    let _ = &o;
    assert!(!audit_text(&sb).contains(FAKE), "cross-argument record");
    for content in [
        format!("curl a%3Ab %3A {FAKE}"),
        format!("curl%20a%3Ab %3A {FAKE}"),
        format!("curl a：b user:{FAKE}"),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_refused_clean(&sb, &o, &[FAKE], &content);
    }
    for content in [
        format!("a%3Ab %3A {FAKE}"),
        format!("docs %3A {FAKE}"),
        "The docs spell a%3Ab and %3A and hello%20world for readers.".to_string(),
    ] {
        let (sb, o) = credential_field_file(&content);
        assert_ran(&sb, &o, &content);
    }
    // The realistic calls, with what the fake held beside the
    // exit code.
    let assignees = r#"{"assignees":["alice"]}"#;
    let dispatch = r#"{"event_type":"deploy","client_payload":{"version":"1.2","ref":"main"}}"#;
    for (endpoint, body) in [
        ("repos/o/r/issues/1/assignees", assignees),
        ("repos/o/r/dispatches", dispatch),
    ] {
        let sb = Sandbox::new("core-call", ROOMY);
        let file = sb.path("body.json");
        std::fs::write(&file, body).unwrap();
        let files_seen = sb.path("files.out");
        let o = sb.run(
            &[
                "api",
                "-X",
                "POST",
                endpoint,
                "--input",
                file.to_str().unwrap(),
            ],
            &[("FAKE_GH_FILES_FILE", files_seen.to_str().unwrap())],
        );
        assert_ran(&sb, &o, endpoint);
        assert!(
            what_the_fake_held(&sb).contains(body),
            "{endpoint} never reached gh: {:?}",
            what_the_fake_held(&sb)
        );
    }
    for args in [
        vec![
            "api".into(),
            "-X".into(),
            "POST".into(),
            "repos/o/r/issues/1/assignees".into(),
            "-F".into(),
            "assignees[]=alice".into(),
        ],
        vec![
            "api".into(),
            "-X".into(),
            "POST".into(),
            "repos/o/r/dispatches".into(),
            "-f".into(),
            "event_type=deploy".into(),
            "-F".into(),
            "client_payload[version]=1.2".into(),
            "-F".into(),
            "client_payload[ref]=main".into(),
        ],
        vec![
            "api".into(),
            "repos/o/r/commits?since=2024-01-01T10:30:00Z&until=2024-12-31T23:59:59Z"
                .into(),
        ],
        vec![
            "api".into(),
            "repos/o/r/commits?since=2024-01-01T10%3A30%3A00Z&until=2024-12-31T23%3A59%3A59Z&per_page=100"
                .into(),
        ],
        vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            "Accept: x?since=2024-01-01T10:30:00Z&until=2024-12-31T23:59:59Z".into(),
        ],
        vec!["issue".into(), "list".into(), "--author".into(), format!("token={FAKE}")],
        vec!["release".into(), "download".into(), "--dir".into(), format!("token={FAKE}")],
        vec!["run".into(), "list".into(), "--branch".into(), format!("token={FAKE}")],
        vec![
            "pr".into(),
            "create".into(),
            "--head".into(),
            format!("token={FAKE}"),
            "--title".into(),
            "t".into(),
        ],
    ] {
        let label = args.join(" ");
        let (sb, o) = credential_route(args);
        assert_ran(&sb, &o, &label);
        assert!(!audit_text(&sb).contains(FAKE), "{label:?} record");
    }
    // Fenced in a body and in a field file alike.
    for route in ["body-file", "field-file", "input-file", "json-string"] {
        let content = "```json\n{\"assignees\": [\"alice\"]}\n```";
        let (sb, o) = run_body_route(route, content);
        assert_ran(&sb, &o, route);
    }
    // The controls: a nested token, an impossible bound and a
    // sha behind a good timestamp.
    let (sb, o) = run_body_route(
        "input-file",
        &format!("{{\"client_payload\":{{\"token\":\"{FAKE}\"}}}}"),
    );
    assert_refused_clean(&sb, &o, &[FAKE], "nested token");
    for endpoint in [
        "repos/o/r/commits?since=2024-01-01T10:30:00Z&until=2024-12-31T23:99:59Z",
        "repos/o/r/commits?since=2024-01-01T10:30:00Z&sha=abc123456",
    ] {
        let (sb, o) = credential_route(vec!["api".into(), endpoint.into()]);
        assert_eq!(o.status.code(), Some(64), "{endpoint:?}: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 0, "{endpoint:?} reached gh");
    }
    // The search record keeps ordinary words it used to take.
    let (sb, o) = credential_route(vec![
        "search".into(),
        "issues".into(),
        "assignees alice".into(),
    ]);
    assert_ran(&sb, &o, "assignees search");
    assert!(audit_text(&sb).contains("alice"), "the search record");
}

/// An unseparated query tail behind a zone, and the placeholder
/// and Wikipedia seats the guide names, on real routes.
///
/// The charged table in the unit tests carries the work; what a
/// call adds is that the header, the input and the searched
/// record all finish the tail the review timed, that a real
/// instant at its end still explains its span, and that shaped
/// material there still refuses with a clean record. The two
/// document sentences stand beside it because both overstated
/// their seats: a bare placeholder runs, and the Wikipedia
/// sentence doesn't help an input or a header the way it helps
/// a field.
#[test]
fn an_unseparated_tail_and_the_documented_seats_answer_on_routes() {
    let zone = "b.com 2024-01-01T10:30:00[UTC]?x";
    let tail = format!("{zone}{}", "?a=1".repeat(800));
    for text in [
        tail.clone(),
        format!("{tail}?b=2024-01-01T10:30:00Z"),
        format!("{zone}{}", "/a=1".repeat(800)),
        format!(
            "b.com x:550e8400-e29b-41d4-a716-446655440000?x{}",
            "?a=1".repeat(800)
        ),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, "unseparated header tail");
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text.clone()]);
        assert_ran(&sb, &o, "unseparated searched tail");
    }
    // The input tail stays inside the content guard's run
    // limit, which an api source meets after the credential
    // check this tail is here for.
    let (sb, o) = run_body_route("input-file", &format!("{zone}{}", "?a=1".repeat(200)));
    assert_ran(&sb, &o, "unseparated input tail");
    let shaped = format!("{tail}?b=abc123456");
    let (sb, o) = credential_route(vec![
        "api".into(),
        "user".into(),
        "-H".into(),
        format!("Accept: {shaped}"),
    ]);
    assert_refused_clean(&sb, &o, &["abc123456"], "shaped tail header");
    let (sb, o) = run_body_route("input-file", &shaped);
    assert_refused_clean(&sb, &o, &["abc123456"], "shaped tail input");
    assert_search_clean(&shaped, &["abc123456"]);

    // Bare placeholders run in the api seats; a name or a curl
    // line is what refuses them there, where `Bearer
    // <YOUR-TOKEN>` refused all along.
    for content in [
        "YOUR_TOKEN_HERE",
        "-u user:xxxxxxxx",
        r"-u ${USER}:${TOKEN}",
        "replace YOUR_TOKEN_HERE with yours.",
    ] {
        for route in ["input-file", "field-file", "field-inline", "json-string"] {
            let (sb, o) = run_body_route(route, content);
            assert_ran(&sb, &o, &format!("{content} {route}"));
        }
    }
    for content in [
        "Bearer <YOUR-TOKEN>",
        "token: YOUR_TOKEN_HERE",
        "curl -u user:xxxxxxxx https://e.com",
        r"curl -u ${USER}:${TOKEN} https://e.com",
        "curl YOUR_TOKEN_HERE https://e.com",
    ] {
        for route in ["input-file", "field-file", "field-inline"] {
            let (sb, o) = run_body_route(route, content);
            assert_eq!(
                o.status.code(),
                Some(64),
                "{content:?} {route}: {}",
                stderr(&o)
            );
            assert_eq!(route_starts(&sb), 0, "{content:?} {route} reached gh");
        }
    }

    // The Wikipedia link standing alone, and in a sentence.
    let wiki = "https://en.wikipedia.org/wiki/Special:Search?search=hello%20world";
    let sentence = format!("See {wiki} for details.");
    for route in ["field-file", "field-inline"] {
        let (sb, o) = run_body_route(route, &sentence);
        assert_ran(&sb, &o, &format!("wikipedia sentence {route}"));
    }
    for (route, content) in [
        ("input-file", sentence.as_str()),
        ("input-file", wiki),
        ("field-file", wiki),
    ] {
        let (sb, o) = run_body_route(route, content);
        assert_eq!(o.status.code(), Some(64), "{route} {content:?}");
        assert_eq!(route_starts(&sb), 0, "{route} reached gh");
    }
    for content in [&sentence, &wiki.to_string()] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {content}"),
        ]);
        assert_eq!(o.status.code(), Some(64), "header {content:?}");
        assert_eq!(route_starts(&sb), 0, "header reached gh");
    }
    let (sb, o) = credential_route(vec![
        "repo".into(),
        "edit".into(),
        "o/r".into(),
        "--homepage".into(),
        wiki.into(),
    ]);
    assert_eq!(o.status.code(), Some(64), "homepage: {}", stderr(&o));
    assert_eq!(route_starts(&sb), 0, "homepage reached gh");
}

/// Wide letters astride the colon window, and pin and class
/// tails behind a zone, on real routes.
///
/// An ordinary query ending in `café` panicked at 101 in a
/// header, an input and a search alike, because the shared
/// colon search sliced the text at byte 96 of its window;
/// the letters here stand astride that window itself, in
/// every width and behind a zone, a labelled UUID and a
/// valid instant, with a field file as the control that ran
/// all along. The charged table in the unit tests carries
/// the pin and class work; what a call adds is that the
/// tails the review timed finish and run, the separated
/// spelling beside them, and shaped material behind pins
/// or classes still refuses with a clean record.
#[test]
fn wide_letters_and_pin_tails_answer_on_routes() {
    let zone = "b.com 2024-01-01T10:30:00[UTC]?x";
    let runs = |text: &str, label: &str| {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &format!("{label} header"));
        let (sb, o) = run_body_route("input-file", text);
        assert_ran(&sb, &o, &format!("{label} input"));
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text.to_string()]);
        assert_ran(&sb, &o, &format!("{label} search"));
    };
    for (name, head) in [
        ("zone", zone.to_string()),
        (
            "uuid",
            "b.com x:550e8400-e29b-41d4-a716-446655440000?x".to_string(),
        ),
        ("instant", format!("{zone}?a=2024-01-01T10:30:00Z")),
    ] {
        for (width, wide) in [(2, 'é'), (3, 'あ'), (4, '\u{20000}')] {
            runs(
                &format!("{head}?a=1{}?q=caf{wide}", "?b=2".repeat(22)),
                &format!("{width}-byte letter behind a {name}"),
            );
        }
    }
    // A field file ran the café text all along, so it's the
    // control rather than the regression.
    let cafe = format!("{zone}?a=1{}?q=café", "?b=2".repeat(22));
    let (sb, o) = run_body_route("field-file", &cafe);
    assert_ran(&sb, &o, "café field file");
    // The long plain run the review probed refuses for its
    // length where a name stands, which is a refusal and
    // not a crash; a search still runs it.
    let long_run = format!("{zone}?a={}é", "y".repeat(95));
    let (sb, o) = credential_route(vec![
        "api".into(),
        "user".into(),
        "-H".into(),
        format!("Accept: {long_run}"),
    ]);
    assert_eq!(o.status.code(), Some(64), "long run header: {}", stderr(&o));
    assert_eq!(route_starts(&sb), 0, "long run header reached gh");
    let (sb, o) = credential_route(vec!["search".into(), "issues".into(), long_run]);
    assert_ran(&sb, &o, "long run search");

    let pins = format!("{zone}{}", "?o/r@3cda9943ff3f".repeat(800));
    for (text, label) in [
        (pins.clone(), "pin tail"),
        (
            format!("{zone}{}", "&o/r@3cda9943ff3f".repeat(800)),
            "separated pins",
        ),
        (
            format!("{zone}{}", "?a=o/r@3cda9943ff3f".repeat(800)),
            "labelled pin tail",
        ),
        (
            format!(
                "b.com x:550e8400-e29b-41d4-a716-446655440000?x{}",
                "?o/r@3cda9943ff3f".repeat(800)
            ),
            "uuid pin tail",
        ),
        (
            format!("{zone}{}", "?x@[a-z0-9.-]+?o/r@3cda9943ff3f".repeat(400)),
            "classes and pins",
        ),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &format!("{label} header"));
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text]);
        assert_ran(&sb, &o, &format!("{label} search"));
    }
    // The input tails stay inside the content guard's run
    // limit, the way the query tail's input spelling does.
    for mark in ["?o/r@3cda9943ff3f", "&o/r@3cda9943ff3f", "?x@[a-z0-9.-]+"] {
        let (sb, o) = run_body_route("input-file", &format!("{zone}{}", mark.repeat(50)));
        assert_ran(&sb, &o, &format!("tail input {mark}"));
    }
    for (tail, short, label) in [
        (pins.clone(), "?o/r@3cda9943ff3f".repeat(50), "pins"),
        (
            format!("{zone}{}", "?x@[a-z0-9.-]+".repeat(800)),
            "?x@[a-z0-9.-]+".repeat(50),
            "classes",
        ),
    ] {
        let shaped = format!("{tail}?b=abc123456");
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {shaped}"),
        ]);
        assert_refused_clean(
            &sb,
            &o,
            &["abc123456"],
            &format!("shaped behind {label}, header"),
        );
        let (sb, o) = run_body_route("input-file", &format!("{zone}{short}?b=abc123456"));
        assert_refused_clean(
            &sb,
            &o,
            &["abc123456"],
            &format!("shaped behind {label}, input"),
        );
        assert_search_clean(&shaped, &["abc123456"]);
    }
}

/// A plain name a bracket split, and bracketed blocks in
/// front of their common tail, on real routes.
///
/// The split name ran before a kept witness refused it, since
/// the witness never looked at the characters behind the last
/// mark inside the brackets, so every mark a query, path,
/// fragment or backslash writes stands here. The charged
/// table in the unit tests carries the block and percent
/// work at size; what a call adds is that a plain tail behind
/// many blocks finishes and runs, joined or shaped material
/// behind that same tail still refuses with a clean record,
/// and classes cutting into a long escaped atom answer the
/// same way in a header, an input and a search. Many classes
/// in one block in front of a long unfinished atom stand here
/// beside those, with a `25` chain behind the join and a wide
/// letter where a fixed stretch behind that join used to cut,
/// since the first unfinished shape had a small front in
/// every block and couldn't say anything about any of them.
#[test]
fn split_names_and_block_tails_answer_on_routes() {
    let zone = "b.com 2024-01-01T10:30:00[UTC]?x";
    for mark in ["?", "/", "#", "\\"] {
        let text = format!("{zone}?x@[a-z0-9.-]+?[{mark}x@[a-z0-9.-]+?e]lasticsearch8.11");
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_ran(&sb, &o, &format!("split name {mark} header"));
        let (sb, o) = run_body_route("input-file", &text);
        assert_ran(&sb, &o, &format!("split name {mark} input"));
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text]);
        assert_ran(&sb, &o, &format!("split name {mark} search"));
    }

    let block = "[?x@[a-z0-9.-]+?o/r@3cda9943ff3f]";
    let plain = format!("{zone}{}{}", block.repeat(200), "?a=1".repeat(2000));
    let (sb, o) = credential_route(vec![
        "api".into(),
        "user".into(),
        "-H".into(),
        format!("Accept: {plain}"),
    ]);
    assert_ran(&sb, &o, "bracketed blocks, plain tail header");
    let (sb, o) = credential_route(vec!["search".into(), "issues".into(), plain.clone()]);
    assert_ran(&sb, &o, "bracketed blocks, plain tail search");
    let short_plain = format!("{zone}{}{}", block.repeat(20), "?a=1".repeat(200));
    let (sb, o) = run_body_route("input-file", &short_plain);
    assert_ran(&sb, &o, "bracketed blocks, plain tail input");

    for (tail, needle, label) in [
        ("?dXNlcj/wYXNz", "dXNlcj", "joined behind the tail"),
        ("?b=abc123456", "abc123456", "shaped behind the tail"),
    ] {
        let shaped = format!("{plain}{tail}");
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {shaped}"),
        ]);
        assert_refused_clean(&sb, &o, &[needle], &format!("{label}, header"));
        let (sb, o) = run_body_route("input-file", &format!("{short_plain}{tail}"));
        assert_refused_clean(&sb, &o, &[needle], &format!("{label}, input"));
        assert_search_clean(&shaped, &[needle]);
    }

    // Classes cutting into one long atom, its escape in the
    // part already passed and at the end alike.
    for (text, short, label) in [
        (
            format!("{zone}%41{}abc123456", "a[?x@[a-z0-9.-]+?]".repeat(300)),
            format!("{zone}%41{}abc123456", "a[?x@[a-z0-9.-]+?]".repeat(30)),
            "escape passed",
        ),
        (
            format!("{zone}{}%41abc123456", "a[?x@[a-z0-9.-]+?]".repeat(300)),
            format!("{zone}{}%41abc123456", "a[?x@[a-z0-9.-]+?]".repeat(30)),
            "escape last",
        ),
        (
            format!(
                "{zone}{}41{}",
                "[?x@[a-z0-9.-]+?%25]".repeat(200),
                "a".repeat(8000)
            ),
            format!(
                "{zone}{}41{}",
                "[?x@[a-z0-9.-]+?%25]".repeat(20),
                "a".repeat(800)
            ),
            "unfinished escapes",
        ),
        (
            format!(
                "{zone}[{}?{}%]{}41{}",
                "?x@[a-z0-9.-]+".repeat(200),
                "a".repeat(4000),
                "25".repeat(30),
                "a".repeat(100)
            ),
            format!(
                "{zone}[{}?{}%]{}41{}",
                "?x@[a-z0-9.-]+".repeat(200),
                "a".repeat(4000),
                "25".repeat(30),
                "a".repeat(100)
            ),
            "many classes, long unfinished atom",
        ),
        (
            format!(
                "{zone}[{}%]{}41{}",
                "aaaa[?x@[a-z0-9.-]+]".repeat(300),
                "25".repeat(30),
                "a".repeat(100)
            ),
            format!(
                "{zone}[{}%]{}41{}",
                "aaaa[?x@[a-z0-9.-]+]".repeat(300),
                "25".repeat(30),
                "a".repeat(100)
            ),
            "classes cutting into an unfinished atom",
        ),
        (
            format!(
                "{zone}[?x@[a-z0-9.-]+?%25]41{}\u{e9}{}",
                "a".repeat(1021),
                "a".repeat(100)
            ),
            format!(
                "{zone}[?x@[a-z0-9.-]+?%25]41{}\u{e9}{}",
                "a".repeat(1021),
                "a".repeat(100)
            ),
            "wide letter behind an unfinished join",
        ),
    ] {
        let (sb, o) = credential_route(vec![
            "api".into(),
            "user".into(),
            "-H".into(),
            format!("Accept: {text}"),
        ]);
        assert_eq!(o.status.code(), Some(64), "{label} header: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 0, "{label} header reached gh");
        let (sb, o) = run_body_route("input-file", &short);
        assert_eq!(o.status.code(), Some(64), "{label} input: {}", stderr(&o));
        assert_eq!(route_starts(&sb), 0, "{label} input reached gh");
        let (sb, o) = credential_route(vec!["search".into(), "issues".into(), text]);
        assert_ran(&sb, &o, &format!("{label} search"));
    }
}
