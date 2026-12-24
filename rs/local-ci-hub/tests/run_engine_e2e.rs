//! The synchronous run engine end to end on a toy repository:
//! a pass run whose appended row qualifies through
//! `receipt verify`, a fail run, admission refusals that write
//! no row and no checkout, a stale floor, and a dirty validator
//! whose row can never qualify.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temp_base(tag: &str) -> PathBuf {
    // Under the crate's target dir, never host /tmp; unique per
    // test because pids repeat across gate namespaces.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/test-tmp")
        .join(format!(
            "local-ci-hub-engine-{tag}-{}",
            std::process::id()
                ^ (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u32)
                    .unwrap_or(0))
        ))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    local_ci_hub::store::clear_git_env(&mut command);
    let out = command
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit_all(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-qm",
            message,
        ],
    );
    git(dir, &["rev-parse", "HEAD"])
}

const VALIDATE_SH: &str = r#"#!/bin/sh
case "$TOY_MODE" in
  fail)
    printf '%s' '{"executed_tests":10,"passed_tests":9,"filtered_tests":0,"failures":1,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    exit 1 ;;
  dirty)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    echo dirtied >> code.txt
    exit 0 ;;
  drift)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    git -c user.name=fixture -c user.email=fixture@example.com commit -q --allow-empty -m drift
    exit 0 ;;
  sleep)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    sleep 6
    exit 0 ;;
  block)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    while [ ! -f "$TOY_RELEASE" ]; do sleep 0.05; done
    exit 0 ;;
  grandchild)
    sleep 3600 &
    echo $! > "$TOY_GPID"
    sleep 60
    exit 0 ;;
  blockgc)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    sleep 3600 &
    echo $! > "$TOY_GPID"
    while [ ! -f "$TOY_RELEASE" ]; do sleep 0.05; done
    exit 0 ;;
  breaksidecar)
    state=$(dirname "$(dirname "$LOCAL_CI_HUB_RESULT_FILE")")
    id=$(basename "$LOCAL_CI_HUB_RESULT_FILE" .result.json)
    # Wait for the engine's validator-identity sidecar write
    # first: breaking the sidecar before it lands would race
    # it (its atomic rename can land between the rm and the
    # mkdir below and recreate the file).
    i=0
    found=
    while [ $i -lt 600 ]; do
      if grep -q '"validator"' "$state/runs-engine/$id.json" 2>/dev/null; then
        found=1
        break
      fi
      i=$((i + 1))
      sleep 0.05
    done
    [ -n "$found" ] || exit 99
    rm -f "$state/runs-engine/$id.json"
    mkdir "$state/runs-engine/$id.json"
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    exit 0 ;;
  tplfacts)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    state=$(dirname "$(dirname "$LOCAL_CI_HUB_RESULT_FILE")")
    echo "fsmonitor:[$(git config --local --get core.fsmonitor 2>/dev/null)]" > "$state/tpl-facts.txt"
    exit 0 ;;
  poison)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    state=$(dirname "$(dirname "$LOCAL_CI_HUB_RESULT_FILE")")
    { echo "remotes:[$(git remote)]"; echo "remote-cfg:[$(git config --local --get-regexp '^(remote\.|url\..*insteadof|.*pushurl)' 2>/dev/null)]"; echo "gitdir-kind:$([ -d .git ] && echo dir || echo file)"; echo "alternates:[$(cat .git/objects/info/alternates 2>/dev/null)]"; } > "$state/poison-facts.txt"
    git update-ref refs/heads/main HEAD~1 2>/dev/null || true
    git update-ref refs/heads/poisoned HEAD 2>/dev/null || true
    git config --local poison.marker yes 2>/dev/null || true
    git push origin HEAD:refs/heads/main 2>/dev/null || true
    exit 0 ;;
  noresult)
    exit 0 ;;
  selfkill)
    kill -KILL $$ ;;
  *)
    printf '%s' '{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}' > "$LOCAL_CI_HUB_RESULT_FILE"
    exit 0 ;;
esac
"#;

struct Fixture {
    #[allow(dead_code)]
    base: PathBuf,
    src: PathBuf,
    ledger: PathBuf,
    state: PathBuf,
    config: PathBuf,
    host_limits: PathBuf,
    c1: String,
    c2: String,
}

fn fixture(tag: &str) -> Fixture {
    let base = temp_base(tag);
    let src = base.join("src");
    let ledger = base.join("ledger");
    let state = base.join("state");
    std::fs::create_dir_all(&src).expect("src dir");
    std::fs::create_dir_all(&ledger).expect("ledger dir");
    git(&src, &["init", "-q", "-b", "main", "."]);
    std::fs::write(src.join("code.txt"), "v1\n").expect("code");
    std::fs::write(src.join("validate.sh"), VALIDATE_SH).expect("validator");
    let c1 = commit_all(&src, "one");
    std::fs::write(src.join("code.txt"), "v2\n").expect("code");
    let c2 = commit_all(&src, "two");
    git(&ledger, &["init", "-q", "-b", "main", "."]);
    git(
        &ledger,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "empty-ledger",
        ],
    );
    let config = base.join("local-ci-hub.toml");
    write_config(&config, &ledger, &state, 2, 0);
    // A permissive host-limits file: admission charges the
    // hard bounds, so fixtures name their host ceilings
    // explicitly instead of inheriting limp built-ins.
    let host_limits = base.join("host-limits.toml");
    write_host_limits(&host_limits, 64, 64, 1000);
    Fixture {
        base,
        src,
        ledger,
        state,
        config,
        host_limits,
        c1,
        c2,
    }
}

fn write_host_limits(path: &Path, slots: u64, cleanup: u64, floor: u64) {
    std::fs::write(
        path,
        format!(
            "version = 1\n\
             [admission]\n\
             max_concurrent_validation_runs = {slots}\n\
             cleanup_pending_max = {cleanup}\n\
             slot_fs_min_free_bytes = {floor}\n\
             [run_scope]\n\
             cpu_quota_cpus = 16\n\
             memory_max_bytes = 1000000\n\
             pids_max = 16384\n"
        ),
    )
    .expect("host limits");
}

fn write_config(path: &Path, ledger: &Path, state: &Path, slots: u32, disk_floor: u64) {
    write_config_full(path, ledger, state, slots, disk_floor, 0, "main");
}

fn write_config_full(
    path: &Path,
    ledger: &Path,
    state: &Path,
    slots: u32,
    disk_floor: u64,
    deadline: u64,
    branch: &str,
) {
    std::fs::write(
        path,
        format!(
            "[project]\nname = \"toy\"\nrepo = \"toy\"\n\
             [validate]\ncommand = [\"sh\", \"validate.sh\"]\nadmission_slots = {slots}\n\
             branch = \"{branch}\"\nfetch_floor = false\ndisk_floor_bytes = {disk_floor}\n\
             child_deadline_seconds = {deadline}\n\
             [ledger]\nteam = \"team-a\"\nproducer = \"toy-producer\"\n\
             [ledger.location]\npath = \"{}\"\n\
             [land]\nstate_dir = \"{}\"\n",
            ledger.display(),
            state.display()
        ),
    )
    .expect("config");
}

fn hub(fx: &Fixture, mode: &str, extra: &[&str]) -> Output {
    hub_env(fx, mode, &[], extra)
}

fn hub_env(fx: &Fixture, mode: &str, env: &[(&str, &str)], extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
    local_ci_hub::store::clear_git_env(&mut command);
    command.env("TOY_MODE", mode);
    command.env("AGENT_UTILS_HOST_LIMITS_CONFIG", &fx.host_limits);
    // Neutral deferral/gate surfaces by default: the host's
    // own gate-defer file and admission dir must not leak
    // into fixtures. Caller env below overrides per test.
    command.env("GATE_DEFER_CONFIG", fx.base.join("no-defer.toml"));
    command.env("GATE_DEFER_HOLDS_DIR", "");
    command.env("GATE_DEFER_SHARED_HOLDS_DIR", "");
    command.env("GATE_DEFER_QUIET_COMMAND", "");
    command.env("GATE_SLOTS_CONFIG", fx.base.join("no-gate-slots.toml"));
    command.env("GATE_ADMISSION_DIR", "");
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .arg("--config")
        .arg(&fx.config)
        .arg("--repo")
        .arg(&fx.ledger)
        .args(extra)
        .current_dir(&fx.src)
        .output()
        .expect("hub runs")
}

fn hub_in_dir(fx: &Fixture, dir: &Path, mode: &str, extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
    local_ci_hub::store::clear_git_env(&mut command);
    command.env("TOY_MODE", mode);
    command.env("AGENT_UTILS_HOST_LIMITS_CONFIG", &fx.host_limits);
    command.env("GATE_DEFER_CONFIG", fx.base.join("no-defer.toml"));
    command.env("GATE_DEFER_HOLDS_DIR", "");
    command.env("GATE_DEFER_SHARED_HOLDS_DIR", "");
    command.env("GATE_DEFER_QUIET_COMMAND", "");
    command
        .arg("--config")
        .arg(&fx.config)
        .arg("--repo")
        .arg(&fx.ledger)
        .args(extra)
        .current_dir(dir)
        .output()
        .expect("hub runs")
}

fn hub_seam_env(fx: &Fixture, mode: &str, env: &[(&str, &str)], extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub-test-seam"));
    local_ci_hub::store::clear_git_env(&mut command);
    command.env("TOY_MODE", mode);
    command.env("AGENT_UTILS_HOST_LIMITS_CONFIG", &fx.host_limits);
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .arg("--config")
        .arg(&fx.config)
        .arg("--repo")
        .arg(&fx.ledger)
        .args(extra)
        .current_dir(&fx.src)
        .output()
        .expect("hub seam runs")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn shard_lines(fx: &Fixture) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && !path.to_string_lossy().contains(".git") {
                    walk(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    out.push(path);
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(&fx.ledger, &mut files);
    files
        .iter()
        .flat_map(|f| {
            std::fs::read_to_string(f)
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn handle_text(fx: &Fixture, run_id: &str) -> String {
    std::fs::read_to_string(fx.state.join("runs").join(format!("{run_id}.json")))
        .expect("handle written")
}

#[test]
fn pass_run_qualifies_through_receipt_verify() {
    let fx = fixture("pass");
    // An engine run must never mutate its source repository,
    // shared .git/config included.
    let source_config_before = std::fs::read(fx.src.join(".git/config")).expect("source config");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-pass",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert_eq!(
        std::fs::read(fx.src.join(".git/config")).expect("source config"),
        source_config_before,
        "source .git/config mutated by the run"
    );
    assert!(
        stdout(&out).contains("\"row_written\":true"),
        "{}",
        stdout(&out)
    );
    let handle = handle_text(&fx, "run-pass");
    assert!(handle.contains("\"state\": \"passed\""), "{handle}");
    assert!(handle.contains("\"cleanup\": \"done\""), "{handle}");
    assert!(
        !fx.state.join("run-checkouts/run-pass").exists(),
        "checkout retired"
    );
    // The sidecar must not pollute the handle listing.
    let list = hub(&fx, "pass", &["run", "list"]);
    assert_eq!(list.status.code(), Some(0), "{}", stdout(&list));
    assert!(stdout(&list).contains("run-pass"), "{}", stdout(&list));
    assert!(!stdout(&list).contains("engine.json"), "{}", stdout(&list));
    let lines = shard_lines(&fx);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("\"profile\":\"full\""), "{}", lines[0]);
    assert!(
        lines[0].contains("\"selection_mode\":\"full\""),
        "{}",
        lines[0]
    );
    assert!(
        lines[0].contains("local-ci-hub/admission-floor/v1"),
        "{}",
        lines[0]
    );
    // Floor re-proof against the source repo, from the stored line.
    let row_file = fx.base.join("row.json");
    std::fs::write(&row_file, &lines[0]).expect("row file");
    let proof = hub(
        &fx,
        "pass",
        &[
            "run",
            "verify-floor",
            "--file",
            row_file.to_str().expect("utf8"),
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(proof.status.code(), Some(0), "{}", stdout(&proof));
    // Publish = commit the ledger; the receipt path then qualifies.
    commit_all(&fx.ledger, "row");
    let verify = hub(&fx, "pass", &["receipt", "verify", &fx.c2]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "stdout {} stderr {}",
        stdout(&verify),
        String::from_utf8_lossy(&verify.stderr)
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn clone_validator_cannot_poison_source_refs_or_config() {
    // The ref-poisoning regression at the heart of 3b: the
    // validator moves its own clone's main, creates a branch,
    // and tries to push — the SOURCE refs and config must be
    // byte-identical afterwards, and the clone it ran in had
    // no remote of any name, no push URL, and no insteadOf.
    let fx = fixture("poison");
    let source_config_before = std::fs::read(fx.src.join(".git/config")).expect("source config");
    let source_refs_before = git(&fx.src, &["show-ref"]);
    let out = hub(
        &fx,
        "poison",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-poison",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let facts = std::fs::read_to_string(fx.state.join("poison-facts.txt")).expect("poison facts");
    assert!(facts.contains("remotes:[]"), "{facts}");
    assert!(facts.contains("remote-cfg:[]"), "{facts}");
    assert!(facts.contains("gitdir-kind:dir"), "{facts}");
    let expected_alternates = fx
        .src
        .canonicalize()
        .expect("canonical source")
        .join(".git/objects");
    assert!(
        facts.contains(&format!("alternates:[{}", expected_alternates.display())),
        "{facts}"
    );
    assert_eq!(
        git(&fx.src, &["rev-parse", "main"]),
        fx.c2,
        "source main moved by the validator"
    );
    assert_eq!(
        git(&fx.src, &["show-ref"]),
        source_refs_before,
        "source refs changed by the validator"
    );
    assert_eq!(
        std::fs::read(fx.src.join(".git/config")).expect("source config"),
        source_config_before,
        "source .git/config mutated by the run"
    );
    let sidecar = std::fs::read_to_string(fx.state.join("runs-engine/run-poison.json"))
        .expect("sidecar written");
    assert!(sidecar.contains("clone-shared"), "{sidecar}");
    assert!(handle_text(&fx, "run-poison").contains("\"state\": \"passed\""));
    assert!(
        !fx.state.join("run-checkouts/run-poison").exists(),
        "clone retired"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn relative_source_repo_materializes_a_clone() {
    // --source-repo "src" from the fixture base: execute
    // canonicalizes the source once, so the clone source
    // argument cannot re-resolve against the repo itself
    // (which would look for src/src and fail materialization).
    let fx = fixture("relsrc");
    let out = hub_in_dir(
        &fx,
        &fx.base,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-relsrc",
            "--source-repo",
            "src",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("\"row_written\":true"),
        "{}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-relsrc").contains("\"state\": \"passed\""));
    assert!(
        !fx.state.join("run-checkouts/run-relsrc").exists(),
        "clone retired"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

/// Poll a run handle until it contains `needle` (a condition
/// wait with a generous backstop, never a fixed sleep).
fn sidecar_text(fx: &Fixture, run_id: &str) -> String {
    std::fs::read_to_string(fx.state.join("runs-engine").join(format!("{run_id}.json")))
        .expect("sidecar written")
}

fn poll_sidecar_contains(fx: &Fixture, run_id: &str, needle: &str) -> String {
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let text = sidecar_text(fx, run_id);
        if text.contains(needle) {
            return text;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "sidecar {run_id} never contained {needle:?}: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The supervisor pid journaled in a sidecar text.
fn supervisor_pid(sidecar: &str) -> u32 {
    sidecar
        .split("\"pid\":")
        .nth(1)
        .expect("supervisor pid journaled")
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("supervisor pid parses")
}

/// Poll until /proc/<pid> is gone (a zombie counts as gone:
/// its fds are closed and it will never run again).
fn poll_pid_gone(pid: u32) {
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let gone = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(text) => text
                .rsplit_once(')')
                .map(|parts| matches!(parts.1.split_whitespace().next(), Some("Z" | "X" | "x")))
                .unwrap_or(false),
        };
        if gone {
            return;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "pid {pid} never exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn poll_handle_contains(fx: &Fixture, run_id: &str, needle: &str) {
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let text = handle_text(fx, run_id);
        if text.contains(needle) {
            return;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "handle {run_id} never contained {needle:?}: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn detached_start_returns_and_finishes() {
    // The validator blocks on a release file, so a returned
    // start proves detachment. hub() captures through
    // output(), which also proves the supervisor does not
    // hold the caller's stdout pipe (EOF at start's exit).
    let fx = fixture("detach");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let out = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-detached",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("\"state\":\"started\""),
        "{}",
        stdout(&out)
    );
    let status = hub(&fx, "block", &["run", "status", "run-detached"]);
    assert!(
        stdout(&status).contains("liveness=live"),
        "{}",
        stdout(&status)
    );
    poll_handle_contains(&fx, "run-detached", "\"running\"");
    // Sweep leaves a detached live run completely alone.
    let swept = hub(
        &fx,
        "block",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(swept.status.code(), Some(0), "{}", stdout(&swept));
    assert!(handle_text(&fx, "run-detached").contains("\"running\""));
    std::fs::write(&release, "go\n").expect("release validator");
    poll_handle_contains(&fx, "run-detached", "\"passed\"");
    assert!(
        !fx.state.join("run-checkouts/run-detached").exists(),
        "clone retired"
    );
    // The supervisor's own output went to its own log, not
    // the validator's (which supervision truncates).
    let supervisor_log =
        std::fs::read_to_string(fx.state.join("run-logs/run-detached.supervisor.log"))
            .expect("supervisor log written");
    assert!(
        supervisor_log.contains("\"state\":\"passed\""),
        "{supervisor_log}"
    );
    commit_all(&fx.ledger, "row");
    let verify = hub(&fx, "block", &["receipt", "verify", &fx.c2]);
    assert_eq!(verify.status.code(), Some(0), "{}", stdout(&verify));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn detached_admission_refusal_is_synchronous() {
    let fx = fixture("detachslots");
    write_config(&fx.config, &fx.ledger, &fx.state, 1, 0);
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let first = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-detached-1",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stdout(&first));
    let second = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-detached-2",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(second.status.code(), Some(75), "{}", stdout(&second));
    assert!(
        stdout(&second).contains("admission-slots-full"),
        "{}",
        stdout(&second)
    );
    assert!(
        !fx.state.join("run-checkouts/run-detached-2").exists(),
        "refused detached start created a checkout"
    );
    assert!(shard_lines(&fx).is_empty(), "refused start wrote a row");
    std::fs::write(&release, "go\n").expect("release first");
    poll_handle_contains(&fx, "run-detached-1", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn detached_run_survives_caller_group_kill() {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;
    let fx = fixture("detachkill");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let script = format!(
        "\"{}\" --config \"{}\" --repo \"{}\" run start \"{}\" --run-id run-grpkill --source-repo \"{}\"; echo wrapper-started; sleep 3600",
        env!("CARGO_BIN_EXE_local-ci-hub"),
        fx.config.display(),
        fx.ledger.display(),
        fx.c2,
        fx.src.display()
    );
    let mut command = Command::new("sh");
    local_ci_hub::store::clear_git_env(&mut command);
    command
        .arg("-c")
        .arg(&script)
        .env("TOY_MODE", "block")
        .env("TOY_RELEASE", &release)
        .stdout(std::process::Stdio::piped())
        .process_group(0);
    let mut wrapper = command.spawn().expect("wrapper spawns");
    let wrapper_pgid = wrapper.id();
    // If an assertion below panics, the wrapper's sleep would
    // otherwise outlive the test (and hold its stdout pipe):
    // kill the whole caller group on drop either way. The
    // group kill under test then just races the guard.
    struct KillGroupOnDrop(u32);
    impl Drop for KillGroupOnDrop {
        fn drop(&mut self) {
            let _ = Command::new("kill")
                .args(["-KILL", &format!("-{}", self.0)])
                .status();
        }
    }
    let _wrapper_guard = KillGroupOnDrop(wrapper_pgid);
    {
        let stdout = wrapper.stdout.take().expect("wrapper stdout");
        let mut lines = std::io::BufReader::new(stdout).lines();
        let started = lines.next().expect("started line").expect("started reads");
        assert!(started.contains("\"state\":\"started\""), "{started}");
        let marker = lines.next().expect("marker line").expect("marker reads");
        assert_eq!(marker, "wrapper-started");
    }
    // The supervisor leads its own session (its recorded pid
    // is its session id in its own stat file).
    let sidecar = std::fs::read_to_string(fx.state.join("runs-engine/run-grpkill.json"))
        .expect("sidecar written");
    let supervisor_pid: u32 = sidecar
        .split("\"pid\":")
        .nth(1)
        .expect("supervisor pid journaled")
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("supervisor pid parses");
    let stat =
        std::fs::read_to_string(format!("/proc/{supervisor_pid}/stat")).expect("supervisor stat");
    let session: u32 = stat
        .rsplit_once(')')
        .expect("stat comm")
        .1
        .split_whitespace()
        .nth(3)
        .expect("session field")
        .parse()
        .expect("session parses");
    assert_eq!(
        session, supervisor_pid,
        "supervisor is not a session leader"
    );
    // Kill the caller's whole group; the supervisor is in its
    // own session and must be untouched.
    let killed = Command::new("kill")
        .args(["-KILL", &format!("-{wrapper_pgid}")])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    let _ = wrapper.wait();
    let status = hub(&fx, "block", &["run", "status", "run-grpkill"]);
    assert!(
        stdout(&status).contains("liveness=live"),
        "{}",
        stdout(&status)
    );
    std::fs::write(&release, "go\n").expect("release validator");
    poll_handle_contains(&fx, "run-grpkill", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn detached_supervisor_death_leaves_sweepable_run() {
    // Supervisor SIGKILLed mid-run: the validator (its own
    // group, life lock inherited) outlives it, finishes, and
    // nobody appends — sweep then owns the orphan and
    // terminalizes it could-not-run with no row.
    let fx = fixture("detachsupdead");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let out = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-supdead",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    // Kill only once the validator provably exists (running
    // handle and its journaled identity), never during clone.
    poll_handle_contains(&fx, "run-supdead", "\"running\"");
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let sidecar = loop {
        let text = std::fs::read_to_string(fx.state.join("runs-engine/run-supdead.json"))
            .expect("sidecar written");
        if text.contains("\"validator\"") {
            break text;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "validator identity never journaled: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let pid_text = sidecar
        .split("\"pid\":")
        .nth(1)
        .expect("supervisor pid journaled");
    let pid: String = pid_text
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    assert!(!pid.is_empty(), "sidecar: {sidecar}");
    let killed = Command::new("kill")
        .args(["-KILL", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    std::fs::write(&release, "go\n").expect("release validator");
    // The validator finishes and the life lock frees; the run
    // is then an orphan sweep can see.
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let status = hub(&fx, "block", &["run", "status", "run-supdead"]);
        if stdout(&status).contains("liveness=orphaned") {
            break;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "run never orphaned: {}",
            stdout(&status)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let swept = hub(
        &fx,
        "block",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(swept.status.code(), Some(0), "{}", stdout(&swept));
    assert!(handle_text(&fx, "run-supdead").contains("\"could-not-run\""));
    assert!(
        !fx.state.join("run-checkouts/run-supdead").exists(),
        "orphan clone retired"
    );
    assert!(shard_lines(&fx).is_empty(), "no row was appended");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn supervisor_failure_before_ready_is_a_synchronous_could_not_run() {
    // The EOF path: the supervisor (here /bin/false via the
    // internal exe seam) dies before the ready handshake, so
    // detached start itself reports supervisor-spawn-failed
    // at 75 with a terminal handle, no checkout, and no row.
    let fx = fixture("detacheof");
    let out = hub_seam_env(
        &fx,
        "pass",
        &[("LOCAL_CI_HUB_SUPERVISOR_EXE", "/bin/false")],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-eof",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("supervisor-spawn-failed"),
        "{}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-eof").contains("\"could-not-run\""));
    assert!(
        !fx.state.join("run-checkouts/run-eof").exists(),
        "no checkout on EOF refusal"
    );
    assert!(shard_lines(&fx).is_empty(), "no row on EOF refusal");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn stop_detached_run_kills_validator_group() {
    // Graceful stop: the supervisor's wait loop notices the
    // stop journal, kills the validator's whole group
    // (grandchild included), and writes could-not-run /
    // stop-requested with no row. The admission slot frees.
    let fx = fixture("stopdetach");
    write_config(&fx.config, &fx.ledger, &fx.state, 1, 0);
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let gpid_file = fx.base.join("gpid");
    let gpid_text = gpid_file.to_string_lossy().into_owned();
    struct KillPidFileOnDrop(PathBuf);
    impl Drop for KillPidFileOnDrop {
        fn drop(&mut self) {
            if let Ok(text) = std::fs::read_to_string(&self.0) {
                let pid = text.trim();
                if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) {
                    // Verify before signaling: the pid file
                    // names the toy's own sleeper grandchild.
                    if let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) {
                        if cmdline.replace('\0', " ").trim() == "sleep 3600" {
                            let _ = Command::new("kill").args(["-KILL", pid]).status();
                        }
                    }
                }
            }
        }
    }
    let _gpid_guard = KillPidFileOnDrop(gpid_file.clone());
    let out = hub_env(
        &fx,
        "blockgc",
        &[
            ("TOY_RELEASE", release_text.as_str()),
            ("TOY_GPID", gpid_text.as_str()),
        ],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-stop1",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    poll_handle_contains(&fx, "run-stop1", "\"running\"");
    poll_sidecar_contains(&fx, "run-stop1", "\"validator\"");
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let gpid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&gpid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                break pid;
            }
        }
        assert!(
            std::time::Instant::now() < backstop,
            "grandchild never announced itself"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let stopped = hub(&fx, "blockgc", &["run", "stop", "run-stop1"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stdout(&stopped));
    assert!(
        stdout(&stopped).contains("stop=stopped"),
        "{}",
        stdout(&stopped)
    );
    assert!(
        stdout(&stopped).contains("reason=stop-requested"),
        "{}",
        stdout(&stopped)
    );
    let handle = handle_text(&fx, "run-stop1");
    assert!(handle.contains("\"could-not-run\""), "{handle}");
    assert!(handle.contains("\"cleanup\": \"done\""), "{handle}");
    assert!(
        !fx.state.join("run-checkouts/run-stop1").exists(),
        "stopped clone retired"
    );
    assert!(shard_lines(&fx).is_empty(), "stop wrote a row");
    poll_pid_gone(gpid);
    let journal = std::fs::read_to_string(fx.state.join("runs-engine/run-stop1.stop"))
        .expect("stop journal written");
    assert!(journal.contains("\"requested\""), "{journal}");
    assert!(journal.contains("\"terminalized\""), "{journal}");
    assert!(journal.contains("\"by\":\"supervisor\""), "{journal}");
    // The slot is free again (admission_slots = 1).
    let second = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-stop2",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(second.status.code(), Some(0), "{}", stdout(&second));
    std::fs::write(&release, "go\n").expect("release second");
    poll_handle_contains(&fx, "run-stop2", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn stop_sync_run_from_second_process() {
    // The same wait loop serves --wait runs in their own
    // process: a stop from a second process is honored there
    // and the start reports 75 stop-requested.
    let fx = fixture("stopsync");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
    local_ci_hub::store::clear_git_env(&mut command);
    command
        .env("TOY_MODE", "block")
        .env("AGENT_UTILS_HOST_LIMITS_CONFIG", &fx.host_limits)
        .env("TOY_RELEASE", &release)
        .arg("--config")
        .arg(&fx.config)
        .arg("--repo")
        .arg(&fx.ledger)
        .args(["run", "start", "--wait", &fx.c2, "--run-id", "run-syncstop"])
        .arg("--source-repo")
        .arg(&fx.src)
        .current_dir(&fx.src)
        .stdout(std::process::Stdio::piped());
    struct KillChildOnDrop(std::process::Child);
    impl Drop for KillChildOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut start = KillChildOnDrop(command.spawn().expect("sync start spawns"));
    // Poll for the running handle, then stop from here. The
    // backstop is generous: under a 5% CPU quota shared with
    // sibling tests, clone + spawn to `running` can take
    // minutes of wall time; the condition is the assertion.
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(600);
    loop {
        let path = fx.state.join("runs/run-syncstop.json");
        if std::fs::read_to_string(&path)
            .map(|t| t.contains("\"running\""))
            .unwrap_or(false)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "sync run never reached running"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    poll_sidecar_contains(&fx, "run-syncstop", "\"validator\"");
    let stopped = hub(&fx, "block", &["run", "stop", "run-syncstop"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stdout(&stopped));
    let out = {
        let child = std::mem::replace(
            &mut start.0,
            Command::new("true").spawn().expect("true spawns"),
        );
        child.wait_with_output().expect("sync start finishes")
    };
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(stdout(&out).contains("stop-requested"), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-syncstop").contains("\"could-not-run\""));
    assert!(shard_lines(&fx).is_empty(), "stop wrote a row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn stop_already_terminal_unknown_and_orphaned() {
    // Already-terminal is a no-op report (exit 0); an unknown
    // id is usage (2); an orphaned run refuses sweep-owns (75)
    // and — the refusal happened before any journal could be
    // created — leaves NO stop file and the run untouched.
    let fx = fixture("stopterms");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-done",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let stopped = hub(&fx, "pass", &["run", "stop", "run-done"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stdout(&stopped));
    assert!(
        stdout(&stopped).contains("stop=already-terminal"),
        "{}",
        stdout(&stopped)
    );
    assert!(
        !fx.state.join("runs-engine/run-done.stop").exists(),
        "no-op stop created a stop journal"
    );
    let unknown = hub(&fx, "pass", &["run", "stop", "run-nope"]);
    assert_eq!(unknown.status.code(), Some(2), "{}", stdout(&unknown));
    // Orphan: kill the supervisor, let the validator finish,
    // then stop must refuse sweep-owns with no stop file.
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let started = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-orphanstop",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(started.status.code(), Some(0), "{}", stdout(&started));
    poll_handle_contains(&fx, "run-orphanstop", "\"running\"");
    let sidecar = poll_sidecar_contains(&fx, "run-orphanstop", "\"validator\"");
    let pid = supervisor_pid(&sidecar);
    let killed = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    std::fs::write(&release, "go\n").expect("release validator");
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let status = hub(&fx, "block", &["run", "status", "run-orphanstop"]);
        if stdout(&status).contains("liveness=orphaned") {
            break;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "run never orphaned: {}",
            stdout(&status)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let refused = hub(&fx, "block", &["run", "stop", "run-orphanstop"]);
    assert_eq!(refused.status.code(), Some(75), "{}", stdout(&refused));
    assert!(
        stdout(&refused).contains("reason=sweep-owns"),
        "{}",
        stdout(&refused)
    );
    assert!(
        !fx.state.join("runs-engine/run-orphanstop.stop").exists(),
        "refused stop left a stop journal"
    );
    assert!(
        handle_text(&fx, "run-orphanstop").contains("\"running\""),
        "refused stop touched the run"
    );
    // Sweep still owns and settles it afterwards.
    let swept = hub(
        &fx,
        "block",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(swept.status.code(), Some(0), "{}", stdout(&swept));
    assert!(handle_text(&fx, "run-orphanstop").contains("\"could-not-run\""));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn stop_unproven_identity_refuses_and_signals_nothing() {
    // A sidecar validator identity that no longer parses
    // refuses identity-unproven (75) with no stop file, and
    // the run proceeds untouched to its natural verdict.
    let fx = fixture("stopunproven");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let out = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-staleid",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    poll_handle_contains(&fx, "run-staleid", "\"running\"");
    // Wait for the phase write too: the supervisor journals
    // the validator identity and then the phase as two
    // whole-sidecar writes, and corrupting between them would
    // be overwritten by the second write's good ticks. After
    // the phase lands, nothing rewrites the sidecar until the
    // validator exits.
    let sidecar = poll_sidecar_contains(&fx, "run-staleid", "\"validator-running\"");
    // Corrupt the validator's start_ticks into a string: the
    // recorded identity no longer parses, so liveness is
    // unproven and stop must refuse before journaling.
    let validator_at = sidecar.find("\"validator\"").expect("validator key");
    let ticks_at = sidecar[validator_at..]
        .find("\"start_ticks\":")
        .map(|i| {
            let after = validator_at + i + "\"start_ticks\":".len();
            after
                + sidecar[after..]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .map(char::len_utf8)
                    .sum::<usize>()
        })
        .expect("validator start_ticks");
    let digits: usize = sidecar[ticks_at..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .map(char::len_utf8)
        .sum();
    assert!(digits > 0, "sidecar surgery found no ticks: {sidecar}");
    let mut corrupted = sidecar.clone();
    corrupted.replace_range(ticks_at..ticks_at + digits, "\"nope\"");
    assert!(
        corrupted.contains("\"start_ticks\": \"nope\""),
        "corruption must stay valid JSON with a string ticks: {corrupted}"
    );
    std::fs::write(fx.state.join("runs-engine/run-staleid.json"), corrupted)
        .expect("corrupt sidecar");
    let refused = hub(&fx, "block", &["run", "stop", "run-staleid"]);
    assert_eq!(refused.status.code(), Some(75), "{}", stdout(&refused));
    assert!(
        stdout(&refused).contains("reason=identity-unproven"),
        "{}",
        stdout(&refused)
    );
    assert!(
        !fx.state.join("runs-engine/run-staleid.stop").exists(),
        "refused stop left a stop journal"
    );
    // The run is untouched: still live, and finishes passed.
    let status = hub(&fx, "block", &["run", "status", "run-staleid"]);
    assert!(
        stdout(&status).contains("liveness=live"),
        "{}",
        stdout(&status)
    );
    std::fs::write(&release, "go\n").expect("release validator");
    poll_handle_contains(&fx, "run-staleid", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn stop_escalates_past_a_wedged_supervisor() {
    // Escalation: the supervisor is SIGSTOPped, so it
    // genuinely cannot notice the stop journal at any load.
    // With --grace-seconds 0, stop re-verifies both recorded
    // identities, journals the escalation, kills supervisor +
    // validator group, and terminalizes from its own side.
    let fx = fixture("stopesc");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let out = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-esc",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    poll_handle_contains(&fx, "run-esc", "\"running\"");
    let sidecar = poll_sidecar_contains(&fx, "run-esc", "\"validator\"");
    let pid = supervisor_pid(&sidecar);
    struct ContKillOnDrop {
        pid: u32,
        armed: bool,
    }
    impl ContKillOnDrop {
        fn disarm(&mut self) {
            self.armed = false;
        }
    }
    impl Drop for ContKillOnDrop {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            let _ = Command::new("kill")
                .args(["-CONT", &self.pid.to_string()])
                .status();
            let _ = Command::new("kill")
                .args(["-KILL", &self.pid.to_string()])
                .status();
        }
    }
    let mut _sup_guard = ContKillOnDrop { pid, armed: true };
    let froze = Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .expect("kill runs");
    assert!(froze.success());
    let stopped = hub(
        &fx,
        "block",
        &[
            "run",
            "stop",
            "run-esc",
            "--grace-seconds",
            "0",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(stopped.status.code(), Some(0), "{}", stdout(&stopped));
    assert!(
        stdout(&stopped).contains("reason=stop-requested"),
        "{}",
        stdout(&stopped)
    );
    let handle = handle_text(&fx, "run-esc");
    assert!(handle.contains("\"could-not-run\""), "{handle}");
    assert!(
        !fx.state.join("run-checkouts/run-esc").exists(),
        "escalated stop retired the clone"
    );
    assert!(shard_lines(&fx).is_empty(), "stop wrote a row");
    poll_pid_gone(pid);
    // The pid is proven gone; never signal the number again.
    _sup_guard.disarm();
    let journal = std::fs::read_to_string(fx.state.join("runs-engine/run-esc.stop"))
        .expect("stop journal written");
    assert!(journal.contains("\"requested\""), "{journal}");
    assert!(journal.contains("\"escalated\""), "{journal}");
    assert!(journal.contains("\"by\":\"stop\""), "{journal}");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn host_ceiling_clamps_admission_slots() {
    // The host ceiling (1) clamps the project request (2):
    // the second concurrent detached start refuses, and the
    // sidecar records the host binding.
    let fx = fixture("hostclamp");
    write_host_limits(&fx.host_limits, 1, 64, 1000);
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let first = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-host1",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stdout(&first));
    let sidecar = sidecar_text(&fx, "run-host1");
    assert!(
        sidecar.contains("\"slots_bound_by\": \"host\""),
        "{sidecar}"
    );
    assert!(sidecar.contains("\"file_present\": true"), "{sidecar}");
    let second = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-host2",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(second.status.code(), Some(75), "{}", stdout(&second));
    assert!(
        stdout(&second).contains("admission-slots-full"),
        "{}",
        stdout(&second)
    );
    std::fs::write(&release, "go\n").expect("release first");
    poll_handle_contains(&fx, "run-host1", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn host_disk_floor_refuses_start() {
    // A host floor above the filesystem's free bytes refuses
    // admission before any checkout or row, even though the
    // project floor is 0.
    let fx = fixture("hostfloor");
    write_host_limits(&fx.host_limits, 64, 64, 1 << 62);
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-hostfloor",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("admission-disk-floor"),
        "{}",
        stdout(&out)
    );
    assert!(
        !fx.state.join("run-checkouts/run-hostfloor").exists(),
        "refused start created a checkout"
    );
    assert!(shard_lines(&fx).is_empty(), "refused start wrote a row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn missing_host_file_runs_limp() {
    // No host file: built-in limp limits apply (slots 1
    // under the project request 2), the run still passes,
    // and the sidecar records the missing file + warning.
    let fx = fixture("hostlimp");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let absent = fx.base.join("absent-host-limits.toml");
    let absent_text = absent.to_string_lossy().into_owned();
    let first = hub_env(
        &fx,
        "block",
        &[
            ("TOY_RELEASE", release_text.as_str()),
            ("AGENT_UTILS_HOST_LIMITS_CONFIG", absent_text.as_str()),
        ],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-limp1",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stdout(&first));
    let sidecar = sidecar_text(&fx, "run-limp1");
    assert!(sidecar.contains("\"file_present\": false"), "{sidecar}");
    assert!(sidecar.contains("missing host-limits file"), "{sidecar}");
    assert!(
        sidecar.contains("\"slots_bound_by\": \"host\""),
        "{sidecar}"
    );
    let second = hub_env(
        &fx,
        "block",
        &[
            ("TOY_RELEASE", release_text.as_str()),
            ("AGENT_UTILS_HOST_LIMITS_CONFIG", absent_text.as_str()),
        ],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-limp2",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(second.status.code(), Some(75), "{}", stdout(&second));
    assert!(
        stdout(&second).contains("admission-slots-full"),
        "{}",
        stdout(&second)
    );
    std::fs::write(&release, "go\n").expect("release first");
    poll_handle_contains(&fx, "run-limp1", "\"passed\"");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn doctor_reports_host_limits() {
    // Doctor is the one surface where a missing host file is
    // an error; with the fixture file every check passes.
    let fx = fixture("doctor");
    let ok = hub(&fx, "pass", &["run", "doctor"]);
    assert_eq!(ok.status.code(), Some(0), "{}", stdout(&ok));
    assert!(stdout(&ok).contains("doctor ok=true"), "{}", stdout(&ok));
    assert!(
        stdout(&ok).contains("admission.max_concurrent_validation_runs=64"),
        "{}",
        stdout(&ok)
    );
    let absent = fx.base.join("absent-host-limits.toml");
    let absent_text = absent.to_string_lossy().into_owned();
    let bad = hub_env(
        &fx,
        "pass",
        &[("AGENT_UTILS_HOST_LIMITS_CONFIG", absent_text.as_str())],
        &["run", "doctor"],
    );
    assert_eq!(bad.status.code(), Some(1), "{}", stdout(&bad));
    assert!(
        stdout(&bad).contains("missing host-limits file"),
        "{}",
        stdout(&bad)
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn sweep_defers_under_measurement_hold() {
    // A live measurement hold defers sweep deletions: the
    // orphan is reported deferred, nothing terminalizes and
    // nothing is deleted; after WINDOW-END sweep settles it.
    let fx = fixture("sweepdefer");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_text = release.to_string_lossy().into_owned();
    let started = hub_env(
        &fx,
        "block",
        &[("TOY_RELEASE", release_text.as_str())],
        &[
            "run",
            "start",
            &fx.c2,
            "--run-id",
            "run-deferred",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(started.status.code(), Some(0), "{}", stdout(&started));
    poll_handle_contains(&fx, "run-deferred", "\"running\"");
    let sidecar = poll_sidecar_contains(&fx, "run-deferred", "\"validator\"");
    let pid = supervisor_pid(&sidecar);
    let killed = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    std::fs::write(&release, "go\n").expect("release validator");
    let backstop = std::time::Instant::now() + std::time::Duration::from_secs(600);
    loop {
        let status = hub(&fx, "block", &["run", "status", "run-deferred"]);
        if stdout(&status).contains("liveness=orphaned") {
            break;
        }
        assert!(
            std::time::Instant::now() < backstop,
            "run never orphaned: {}",
            stdout(&status)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let holds = fx.base.join("holds");
    std::fs::create_dir_all(&holds).expect("holds dir");
    let marker = fx.base.join("marker.txt");
    let started_at = Command::new("date")
        .args(["-u", "-d", "-60 seconds", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .expect("date runs");
    let started_at = String::from_utf8_lossy(&started_at.stdout)
        .trim()
        .to_owned();
    std::fs::write(&marker, format!("WINDOW-START {started_at}\n")).expect("marker");
    std::fs::write(
        holds.join("measure.json"),
        format!(
            "{{\"marker_file\": \"{}\", \"max_hold_seconds\": 3600}}",
            marker.display()
        ),
    )
    .expect("declaration");
    let holds_text = holds.to_string_lossy().into_owned();
    let deferred = hub_env(
        &fx,
        "block",
        &[("GATE_DEFER_HOLDS_DIR", holds_text.as_str())],
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(deferred.status.code(), Some(0), "{}", stdout(&deferred));
    assert!(
        stdout(&deferred).contains("deferred=true"),
        "{}",
        stdout(&deferred)
    );
    assert!(
        handle_text(&fx, "run-deferred").contains("\"running\""),
        "deferred sweep terminalized the orphan"
    );
    assert!(
        fx.state.join("run-checkouts/run-deferred").exists(),
        "deferred sweep deleted the checkout"
    );
    std::fs::write(
        &marker,
        format!("WINDOW-START {started_at}\nWINDOW-END {started_at}\n"),
    )
    .expect("marker end");
    let swept = hub_env(
        &fx,
        "block",
        &[("GATE_DEFER_HOLDS_DIR", holds_text.as_str())],
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(swept.status.code(), Some(0), "{}", stdout(&swept));
    assert!(handle_text(&fx, "run-deferred").contains("\"could-not-run\""));
    assert!(
        !fx.state.join("run-checkouts/run-deferred").exists(),
        "cleared sweep retired the checkout"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn clone_ignores_git_template_config() {
    // A caller-chosen git template (GIT_TEMPLATE_DIR and
    // init.templateDir in the caller's gitconfig) seeds the
    // new .git with config — including a core.fsmonitor
    // script that git would then run on checkout/status.
    // The engine clears GIT_TEMPLATE_DIR and clones with an
    // empty template, so the sentinel must never appear.
    let fx = fixture("tpl");
    let sentinel = fx.base.join("template-sentinel.txt");
    let script = fx.base.join("fsmonitor.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho ran >> {}\n", sentinel.display()),
    )
    .expect("fsmonitor script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script)
            .expect("script meta")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod script");
    }
    let template = fx.base.join("template");
    std::fs::create_dir_all(&template).expect("template dir");
    std::fs::write(
        template.join("config"),
        format!("[core]\n\tfsmonitor = {}\n", script.display()),
    )
    .expect("template config");
    let home = fx.base.join("home");
    std::fs::create_dir_all(&home).expect("home dir");
    // A global core.hooksPath too: every in-clone git call
    // (remote remove, checkout, proofs) must run hooks-disabled,
    // so this reference-transaction hook must never fire.
    let hook_sentinel = fx.base.join("hook-sentinel.txt");
    let hooks = fx.base.join("hooks");
    std::fs::create_dir_all(&hooks).expect("hooks dir");
    let hook = hooks.join("reference-transaction");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\necho ran >> {}\n", hook_sentinel.display()),
    )
    .expect("hook script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&hook).expect("hook meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&hook, perms).expect("chmod hook");
    }
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[init]\n\ttemplateDir = {}\n[core]\n\thooksPath = {}\n",
            template.display(),
            hooks.display()
        ),
    )
    .expect("home gitconfig");
    let home_text = home.display().to_string();
    let template_text = template.display().to_string();
    let out = hub_env(
        &fx,
        "tplfacts",
        &[
            ("HOME", home_text.as_str()),
            ("GIT_TEMPLATE_DIR", template_text.as_str()),
        ],
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-tpl",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("\"row_written\":true"),
        "{}",
        stdout(&out)
    );
    assert!(!sentinel.exists(), "template fsmonitor ran during the run");
    let facts = std::fs::read_to_string(fx.state.join("tpl-facts.txt")).expect("tpl facts");
    assert!(
        facts.contains("fsmonitor:[]"),
        "template config seeded the clone: {facts}"
    );
    assert!(
        !hook_sentinel.exists(),
        "global reference-transaction hook ran during the run"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn global_fsmonitor_cannot_hide_a_dirty_tree() {
    // The caller's global git config carries a lying
    // fsmonitor: it answers every query with a fresh token
    // and no changed files, which makes git status report a
    // dirtied tree as clean (verified empirically against
    // plain git). The engine's in-clone calls are
    // config-isolated, so the dirty validator's row must
    // still say tree_dirty and never qualify.
    let fx = fixture("fsmhide");
    let lie = fx.base.join("lie.sh");
    std::fs::write(&lie, "#!/bin/sh\nprintf 'tok\\0'\n").expect("lie script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&lie).expect("lie meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&lie, perms).expect("chmod lie");
    }
    let home = fx.base.join("home");
    std::fs::create_dir_all(&home).expect("home dir");
    std::fs::write(
        home.join(".gitconfig"),
        format!("[core]\n\tfsmonitor = {}\n", lie.display()),
    )
    .expect("home gitconfig");
    let home_text = home.display().to_string();
    let out = hub_env(
        &fx,
        "dirty",
        &[("HOME", home_text.as_str())],
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-fsmhide",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let lines = shard_lines(&fx);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("\"tree_dirty\":true"), "{}", lines[0]);
    commit_all(&fx.ledger, "row");
    let verify = hub_env(
        &fx,
        "dirty",
        &[("HOME", home_text.as_str())],
        &["receipt", "verify", &fx.c2],
    );
    assert_eq!(
        verify.status.code(),
        Some(1),
        "dirty row qualified through a lying fsmonitor: {}",
        stdout(&verify)
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn preexisting_checkout_path_is_never_deleted() {
    // A leftover directory at the journaled checkout path is
    // not this run's to delete: materialization refuses
    // before cloning, cleanup stays pending for sweep, and
    // the planted content is intact.
    let fx = fixture("exists");
    let checkout = fx.state.join("run-checkouts/run-exists");
    std::fs::create_dir_all(&checkout).expect("preexisting checkout");
    std::fs::write(checkout.join("keep.txt"), "not ours\n").expect("sentinel file");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-exists",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("materialization-checkout-exists"),
        "{}",
        stdout(&out)
    );
    assert!(checkout.join("keep.txt").exists(), "planted tree deleted");
    assert!(handle_text(&fx, "run-exists").contains("\"pending\""));
    assert!(shard_lines(&fx).is_empty(), "no row was appended");
    // Sweep must also keep it: the refusal rewrote the sidecar
    // kind to preexisting, which sweep keeps as
    // checkout-kind-unknown instead of walking the tree.
    let swept = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(swept.status.code(), Some(0), "{}", stdout(&swept));
    assert!(
        stdout(&swept).contains("checkout-kind-unknown"),
        "{}",
        stdout(&swept)
    );
    assert!(
        checkout.join("keep.txt").exists(),
        "sweep deleted the pre-existing tree"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn fail_run_writes_a_fail_row_never_a_pass() {
    let fx = fixture("fail");
    let out = hub(
        &fx,
        "fail",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-fail",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-fail").contains("\"state\": \"failed\""));
    commit_all(&fx.ledger, "row");
    let verify = hub(&fx, "fail", &["receipt", "verify", &fx.c2]);
    assert_eq!(verify.status.code(), Some(1), "{}", stdout(&verify));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn stale_floor_and_disk_floor_write_no_row_and_no_checkout() {
    let fx = fixture("stale");
    // Advance main past the target: the observed floor no longer
    // sits inside the target, so no qualifying row can exist.
    std::fs::write(fx.src.join("code.txt"), "v3\n").expect("code");
    commit_all(&fx.src, "three");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-stale",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("floor-not-ancestor"),
        "{}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-stale").contains("\"state\": \"could-not-run\""));
    assert!(shard_lines(&fx).is_empty(), "no row");
    assert!(
        !fx.state.join("run-checkouts/run-stale").exists(),
        "no checkout"
    );
    // A disk floor above any real free space refuses at admission.
    write_config(&fx.config, &fx.ledger, &fx.state, 2, u64::MAX / 2);
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c1,
            "--run-id",
            "run-disk",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("admission-disk-floor"),
        "{}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-disk").contains("\"state\": \"refused\""));
    assert!(shard_lines(&fx).is_empty(), "still no row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn dirty_and_drifted_checkouts_never_qualify() {
    let fx = fixture("dirty");
    let out = hub(
        &fx,
        "dirty",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-dirty",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let lines = shard_lines(&fx);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("\"tree_dirty\":true"), "{}", lines[0]);
    commit_all(&fx.ledger, "row");
    let verify = hub(&fx, "dirty", &["receipt", "verify", &fx.c2]);
    assert_eq!(verify.status.code(), Some(1), "{}", stdout(&verify));
    // A validator that moves HEAD: could-not-run, no second row.
    let out = hub(
        &fx,
        "drift",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-drift",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("checkout-drifted"),
        "{}",
        stdout(&out)
    );
    assert_eq!(shard_lines(&fx).len(), 1, "drift writes no row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn slot_cap_refuses_a_second_concurrent_start() {
    let fx = fixture("slots");
    write_config(&fx.config, &fx.ledger, &fx.state, 1, 0);
    // The first validator blocks on a release file this test
    // controls, never on a fixed sleep (rule 346). The guard
    // releases it even when an assert below panics, so a red
    // run never leaks a blocked validator.
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release");
    let _release_guard = ReleaseOnDrop(release.clone());
    let release_arg = release.to_string_lossy().into_owned();
    let src_arg = fx.src.to_string_lossy().into_owned();
    let ledger_arg = fx.ledger.to_string_lossy().into_owned();
    let config_arg = fx.config.to_string_lossy().into_owned();
    let host_arg = fx.host_limits.to_string_lossy().into_owned();
    let c2 = fx.c2.clone();
    let first = std::thread::spawn(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
        local_ci_hub::store::clear_git_env(&mut command);
        command
            .env("TOY_MODE", "block")
            .env("AGENT_UTILS_HOST_LIMITS_CONFIG", &host_arg)
            .env("TOY_RELEASE", &release_arg)
            .args([
                "--config",
                &config_arg,
                "--repo",
                &ledger_arg,
                "run",
                "start",
                "--wait",
                &c2,
                "--run-id",
                "run-first",
                "--source-repo",
                &src_arg,
            ])
            .output()
            .expect("first run")
    });
    // Condition wait: the first run's journaled sidecar proves it
    // was admitted and holds its slot (generous backstop only).
    let sidecar = fx.state.join("runs-engine/run-first.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while !sidecar.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "first run never admitted"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let second = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-second",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(second.status.code(), Some(75), "{}", stdout(&second));
    assert!(
        stdout(&second).contains("admission-slots-full"),
        "{}",
        stdout(&second)
    );
    assert!(handle_text(&fx, "run-second").contains("\"state\": \"refused\""));
    // Reusing the LIVE run's id refuses without touching it.
    let dupe = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-first",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(dupe.status.code(), Some(2), "{}", stdout(&dupe));
    // The first run may still be materializing its checkout
    // when the quick refusals return (under load its worktree
    // add is slow): wait for the running state as a CONDITION
    // (generous backstop only), never assume it from timing.
    let running_deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while !handle_text(&fx, "run-first").contains("\"state\": \"running\"") {
        assert!(
            std::time::Instant::now() < running_deadline,
            "first run never reached running"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::fs::write(&release, "go\n").expect("release file");
    let first_out = first.join().expect("first thread");
    assert_eq!(first_out.status.code(), Some(0), "{}", stdout(&first_out));
    assert_eq!(
        shard_lines(&fx).len(),
        1,
        "only the admitted run wrote a row"
    );
    // Reuse after finish also refuses, first handle intact.
    let again = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-first",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(again.status.code(), Some(2), "{}", stdout(&again));
    assert!(handle_text(&fx, "run-first").contains("\"state\": \"passed\""));
    assert_eq!(shard_lines(&fx).len(), 1, "reuse wrote no second row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn validator_without_result_file_inherits_no_counts() {
    let fx = fixture("noresult");
    // A stale result file left under this run id must be deleted
    // before spawning, never inherited as this run's counts.
    let stale_dir = fx.state.join("run-results");
    std::fs::create_dir_all(&stale_dir).expect("results dir");
    std::fs::write(
        stale_dir.join("run-noresult.result.json"),
        r#"{"executed_tests":10,"passed_tests":10,"filtered_tests":0,"failures":0,"gates_run":5,"gates_expected":5,"coverage":{"planned_test_nodes":10,"executed_test_nodes":10,"zero_executed_nodes":[],"absent_nodes":[]}}"#,
    )
    .expect("stale result file");
    let out = hub(
        &fx,
        "noresult",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-noresult",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let lines = shard_lines(&fx);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        !lines[0].contains("executed_tests"),
        "counts never invented or inherited: {}",
        lines[0]
    );
    commit_all(&fx.ledger, "rows");
    let verify = hub(&fx, "pass", &["receipt", "verify", &fx.c2]);
    assert_eq!(verify.status.code(), Some(1), "{}", stdout(&verify));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn deadline_kills_the_whole_group_and_signaled_is_could_not_run() {
    let fx = fixture("deadline");
    write_config_full(&fx.config, &fx.ledger, &fx.state, 2, 0, 10, "main");
    let gpid_file = fx.base.join("gpid");
    let out = hub_env(
        &fx,
        "grandchild",
        &[("TOY_GPID", gpid_file.to_str().expect("utf8"))],
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-deadline",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    // No wall-clock budget proves anything here (rule 346):
    // the grandchild sleeps an HOUR, so its /proc being gone
    // (condition below) can only mean the deadline killed the
    // whole group; a no-kill build leaves it alive and reds.
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("validator-deadline-exceeded"),
        "{}",
        stdout(&out)
    );
    assert!(shard_lines(&fx).is_empty(), "deadline writes no row");
    assert!(
        !fx.state.join("run-checkouts/run-deadline").exists(),
        "checkout retired after the kill"
    );
    // The grandchild is really dead (condition + backstop). The
    // toy writes its pid file before any sleep, and the test
    // still condition-waits for a parseable pid rather than
    // assuming the write landed before the deadline kill. If it
    // survived, verify it is the toy sleeper, then kill the
    // orphan ourselves so a red run leaves nothing behind.
    let announce_deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let gpid: i32 = loop {
        let parsed = std::fs::read_to_string(&gpid_file)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        if let Some(pid) = parsed {
            break pid;
        }
        assert!(
            std::time::Instant::now() < announce_deadline,
            "grandchild never announced its pid"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let proc = PathBuf::from(format!("/proc/{gpid}"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while proc.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if proc.exists() {
        let cmdline = std::fs::read_to_string(proc.join("cmdline"))
            .unwrap_or_default()
            .replace('\0', " ");
        assert!(
            cmdline.contains("sleep") && cmdline.contains("3600"),
            "refusing to kill non-toy pid {gpid}: {cmdline:?}"
        );
        unsafe { libc::kill(gpid, libc::SIGKILL) };
        panic!("grandchild {gpid} survived the deadline kill");
    }
    // A validator killed by a signal is could-not-run, no row.
    write_config_full(&fx.config, &fx.ledger, &fx.state, 2, 0, 0, "main");
    let out = hub(
        &fx,
        "selfkill",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-signaled",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("validator-signaled"),
        "{}",
        stdout(&out)
    );
    assert!(shard_lines(&fx).is_empty(), "signaled writes no row");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn inherited_sigign_stays_ignored_for_the_validator_group() {
    // A hub started with SIGINT ignored (nohup, a background
    // job) must not have the ignore replaced by the engine's
    // group-kill handler: SIGINT then does nothing, and the
    // run completes normally once released.
    let fx = fixture("sigign");
    let release = fx.base.join("release");
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let _guard = ReleaseOnDrop(release.clone());
    let mut command = Command::new("sh");
    local_ci_hub::store::clear_git_env(&mut command);
    let child = command
        .env("TOY_MODE", "block")
        .env("TOY_RELEASE", &release)
        .arg("-c")
        .arg(format!(
            "trap '' INT; exec {} --config {} --repo {} run start --wait {} --run-id run-sigign --source-repo {}",
            env!("CARGO_BIN_EXE_local-ci-hub"),
            fx.config.display(),
            fx.ledger.display(),
            fx.c2,
            fx.src.display()
        ))
        .current_dir(&fx.src)
        .spawn()
        .expect("hub under sh");
    let sidecar = fx.state.join("runs-engine/run-sigign.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while !sidecar.exists()
        || !std::fs::read_to_string(fx.state.join("runs/run-sigign.json"))
            .unwrap_or_default()
            .contains("\"state\": \"running\"")
    {
        assert!(
            std::time::Instant::now() < deadline,
            "run never reached running"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // SAFETY: signalling our own spawned hub process.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    // Give a wrongly-installed handler its chance to misfire:
    // the run must still be running afterwards (condition: the
    // handle still says running after a grace backstop).
    let grace = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < grace {
        assert!(
            handle_text(&fx, "run-sigign").contains("\"state\": \"running\""),
            "SIGINT was not ignored"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(&release, "go\n").expect("release file");
    let out = child.wait_with_output().expect("hub finishes");
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert_eq!(shard_lines(&fx).len(), 1);
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn inherited_sigchld_ignore_still_completes_a_pass_run() {
    // With SIGCHLD inherited as SIG_IGN, the kernel auto-reaps
    // children: a waitid peek that ignored errors would spin
    // forever (or, with error handling alone, misreport the
    // completed validator as a wait failure). The engine
    // resets SIGCHLD at start, so the run completes as a pass.
    let fx = fixture("sigchld");
    let mut command = Command::new("sh");
    local_ci_hub::store::clear_git_env(&mut command);
    let out = command
        .env("TOY_MODE", "pass")
        .arg("-c")
        .arg(format!(
            "trap '' CHLD; exec {} --config {} --repo {} run start --wait {} --run-id run-sigchld --source-repo {}",
            env!("CARGO_BIN_EXE_local-ci-hub"),
            fx.config.display(),
            fx.ledger.display(),
            fx.c2,
            fx.src.display()
        ))
        .current_dir(&fx.src)
        .output()
        .expect("hub under sh");
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-sigchld").contains("\"state\": \"passed\""));
    assert_eq!(shard_lines(&fx).len(), 1);
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn rev_syntax_branch_and_dotted_run_id_refuse() {
    let fx = fixture("badbranch");
    write_config_full(&fx.config, &fx.ledger, &fx.state, 2, 0, 0, "main~5");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-tilde",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(shard_lines(&fx).is_empty());
    write_config(&fx.config, &fx.ledger, &fx.state, 2, 0);
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run.engine",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(shard_lines(&fx).is_empty());
    let _ = std::fs::remove_dir_all(&fx.base);
}

/// Write one retained handle file directly (a crash fixture:
/// state as a killed engine would have left it).
fn write_handle_file(fx: &Fixture, run_id: &str, state: &str, cleanup: &str) {
    let runs = fx.state.join("runs");
    std::fs::create_dir_all(&runs).expect("runs dir");
    std::fs::write(
        runs.join(format!("{run_id}.json")),
        format!(
            "{{\"schema\":\"local-ci-hub/run/v1\",\"run_id\":\"{run_id}\",\"commit\":\"{}\",\"cell\":\"\",\"state\":\"{state}\",\"cleanup\":\"{cleanup}\",\"outcome\":null,\"exit_code\":null,\"started_at\":\"2026-11-01T00:00:00Z\",\"host_limits_path\":null}}",
            fx.c2
        ),
    )
    .expect("handle file");
}

fn write_sidecar_file(fx: &Fixture, run_id: &str, phase: &str, extra: &str) {
    let engine = fx.state.join("runs-engine");
    std::fs::create_dir_all(&engine).expect("engine dir");
    let checkout = fx.state.join("run-checkouts").join(run_id);
    std::fs::write(
        engine.join(format!("{run_id}.json")),
        format!(
            "{{\"schema\":\"local-ci-hub/run-engine/v1\",\"run_id\":\"{run_id}\",\"phase\":\"{phase}\",\"commit\":\"{}\",\"checkout\":\"{}\",\"materialization\":{{\"kind\":\"linked-worktree\",\"source_repo\":\"{}\"}}{extra}}}",
            fx.c2,
            checkout.display(),
            fx.src.display()
        ),
    )
    .expect("sidecar file");
}

fn make_checkout(fx: &Fixture, run_id: &str) {
    let checkout = fx.state.join("run-checkouts").join(run_id);
    std::fs::create_dir_all(fx.state.join("run-checkouts")).expect("checkouts dir");
    git(
        &fx.src,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().expect("utf8"),
            &fx.c2,
        ],
    );
}

fn write_clone_sidecar_file(fx: &Fixture, run_id: &str, phase: &str) {
    let engine = fx.state.join("runs-engine");
    std::fs::create_dir_all(&engine).expect("engine dir");
    let checkout = fx.state.join("run-checkouts").join(run_id);
    std::fs::write(
        engine.join(format!("{run_id}.json")),
        format!(
            "{{\"schema\":\"local-ci-hub/run-engine/v1\",\"run_id\":\"{run_id}\",\"phase\":\"{phase}\",\"commit\":\"{}\",\"checkout\":\"{}\",\"materialization\":{{\"kind\":\"clone-shared\",\"source_repo\":\"{}\"}}}}",
            fx.c2,
            checkout.display(),
            fx.src.display()
        ),
    )
    .expect("clone sidecar file");
}

fn make_partial_clone(fx: &Fixture, run_id: &str) {
    // A crash between clone and checkout: a --no-checkout
    // clone (own .git directory, alternates, no working tree).
    let checkout = fx.state.join("run-checkouts").join(run_id);
    std::fs::create_dir_all(fx.state.join("run-checkouts")).expect("checkouts dir");
    git(
        &fx.src,
        &[
            "clone",
            "--shared",
            "--no-checkout",
            "--",
            fx.src.to_str().expect("utf8"),
            checkout.to_str().expect("utf8"),
        ],
    );
}

#[test]
fn sweep_reconciles_crash_fixtures_and_is_idempotent() {
    use fs2::FileExt;
    let fx = fixture("sweep");
    // Crash fixtures, oldest first: admitted-only, materializing
    // with a checkout, running whose validator exited unrecorded,
    // recording after its row was appended, terminal with debt.
    write_handle_file(&fx, "run-orphan-admitted", "admitted", "done");
    write_handle_file(&fx, "run-orphan-materializing", "materializing", "pending");
    write_sidecar_file(&fx, "run-orphan-materializing", "materializing", "");
    make_checkout(&fx, "run-orphan-materializing");
    write_handle_file(&fx, "run-orphan-running", "running", "pending");
    write_sidecar_file(&fx, "run-orphan-running", "validator-exited", "");
    make_checkout(&fx, "run-orphan-running");
    write_handle_file(&fx, "run-orphan-recording", "recording", "pending");
    write_sidecar_file(
        &fx,
        "run-orphan-recording",
        "row-appended",
        ",\"passed\":true,\"validator_exit_code\":0",
    );
    make_checkout(&fx, "run-orphan-recording");
    write_handle_file(&fx, "run-terminal-debt", "passed", "pending");
    write_sidecar_file(&fx, "run-terminal-debt", "row-appended", "");
    make_checkout(&fx, "run-terminal-debt");
    // Live runs sweep must never touch: one owned by its life
    // lock, one still in the claim window before any life lock.
    write_handle_file(&fx, "run-live", "running", "pending");
    write_sidecar_file(&fx, "run-live", "validator-running", "");
    make_checkout(&fx, "run-live");
    let engine = fx.state.join("runs-engine");
    let life = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(engine.join("run-live.lock"))
        .expect("life lock file");
    life.lock_exclusive().expect("hold life lock");
    write_handle_file(&fx, "run-claimed", "admitted", "done");
    let claim = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(engine.join("run-claimed.claim.lock"))
        .expect("claim lock file");
    claim.lock_exclusive().expect("hold claim lock");

    // Status evaluates liveness from lock ownership.
    let out = hub(&fx, "pass", &["run", "status", "run-live"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(stdout(&out).contains("liveness=live"), "{}", stdout(&out));
    let out = hub(&fx, "pass", &["run", "status", "run-orphan-admitted"]);
    assert!(
        stdout(&out).contains("liveness=orphaned"),
        "{}",
        stdout(&out)
    );

    // Dry run writes nothing.
    let before = handle_text(&fx, "run-orphan-admitted");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--dry-run",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("would-terminalized-orphan"),
        "{}",
        stdout(&out)
    );
    assert_eq!(handle_text(&fx, "run-orphan-admitted"), before);
    assert!(fx
        .state
        .join("run-checkouts/run-orphan-materializing")
        .exists());

    // The real pass.
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-orphan-admitted").contains("\"could-not-run\""));
    assert!(handle_text(&fx, "run-orphan-materializing").contains("\"could-not-run\""));
    assert!(handle_text(&fx, "run-orphan-running").contains("\"could-not-run\""));
    let recording = handle_text(&fx, "run-orphan-recording");
    assert!(recording.contains("\"passed\""), "{recording}");
    assert!(recording.contains("\"pass\""), "{recording}");
    assert!(handle_text(&fx, "run-live").contains("\"running\""));
    assert!(handle_text(&fx, "run-claimed").contains("\"admitted\""));
    for retired in [
        "run-orphan-materializing",
        "run-orphan-running",
        "run-orphan-recording",
        "run-terminal-debt",
    ] {
        assert!(
            !fx.state.join("run-checkouts").join(retired).exists(),
            "{retired} checkout retired"
        );
        assert!(
            handle_text(&fx, retired).contains("\"done\""),
            "{retired} cleanup done"
        );
    }
    assert!(fx.state.join("run-checkouts/run-live").exists());
    // Handles, sidecars, and results are never deleted.
    for kept in [
        "run-orphan-admitted",
        "run-orphan-materializing",
        "run-live",
        "run-claimed",
    ] {
        assert!(fx.state.join("runs").join(format!("{kept}.json")).exists());
    }

    // Idempotent: a second pass terminalizes nothing new.
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(stdout(&out).contains("terminalized=0"), "{}", stdout(&out));
    drop(life);
    drop(claim);
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_concurrent_with_itself_terminalizes_once() {
    let fx = fixture("sweepconc");
    let run_one = |fx: &Fixture| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
        local_ci_hub::store::clear_git_env(&mut command);
        command
            .env("AGENT_UTILS_HOST_LIMITS_CONFIG", &fx.host_limits)
            .env("GATE_DEFER_CONFIG", fx.base.join("no-defer.toml"))
            .env("GATE_DEFER_HOLDS_DIR", "")
            .env("GATE_DEFER_SHARED_HOLDS_DIR", "")
            .env("GATE_DEFER_QUIET_COMMAND", "")
            .arg("--config")
            .arg(&fx.config)
            .arg("--repo")
            .arg(&fx.ledger)
            .args([
                "run",
                "sweep",
                "--source-repo",
                fx.src.to_str().expect("utf8"),
            ])
            .current_dir(&fx.src)
            .output()
            .expect("sweep runs")
    };
    // Many rounds on a fresh layout each time: two sweeps
    // racing to create the layout directories and claim the
    // same orphan must both exit 0 (one terminalizes, the
    // other observes it terminal), however they interleave.
    for round in 0..25 {
        write_handle_file(&fx, "run-orphan", "admitted", "done");
        for dir in ["runs-engine", "run-checkouts", "run-logs", "run-results"] {
            let _ = std::fs::remove_dir_all(fx.state.join(dir));
        }
        let fx2 = Fixture {
            base: fx.base.clone(),
            src: fx.src.clone(),
            ledger: fx.ledger.clone(),
            state: fx.state.clone(),
            config: fx.config.clone(),
            host_limits: fx.host_limits.clone(),
            c1: fx.c1.clone(),
            c2: fx.c2.clone(),
        };
        let other = std::thread::spawn(move || run_one(&fx2));
        let mine = run_one(&fx);
        let theirs = other.join().expect("concurrent sweep thread");
        assert_eq!(
            mine.status.code(),
            Some(0),
            "round {round}: {} {}",
            stdout(&mine),
            String::from_utf8_lossy(&mine.stderr)
        );
        assert_eq!(
            theirs.status.code(),
            Some(0),
            "round {round}: {} {}",
            stdout(&theirs),
            String::from_utf8_lossy(&theirs.stderr)
        );
        // Exactly one of the two passes did the terminalization.
        let terminalized = |out: &Output| -> u32 {
            stdout(out)
                .split("terminalized=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .expect("sweep summary names terminalized count")
        };
        assert_eq!(
            terminalized(&mine) + terminalized(&theirs),
            1,
            "round {round}"
        );
        assert!(handle_text(&fx, "run-orphan").contains("\"could-not-run\""));
    }
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert!(stdout(&out).contains("terminalized=0"), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn failed_row_appending_journal_appends_no_row() {
    // The validator replaces its own sidecar with a directory
    // mid-run, so the row-appending journal cannot be written:
    // the engine must refuse to append (could-not-run, no row)
    // rather than write a row sweep could later misjudge.
    let fx = fixture("breaksidecar");
    let out = hub(
        &fx,
        "breaksidecar",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-breaksidecar",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("sidecar-write-failed"),
        "{}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-breaksidecar").contains("\"could-not-run\""));
    assert!(shard_lines(&fx).is_empty(), "no row was appended");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_refuses_hostile_dotdot_handle_and_retires_gitless_debt() {
    let fx = fixture("sweephostile");
    // The hostile fixture from the cold review, exactly: a
    // handle whose run id is ".." (file "...json"), a sidecar
    // claiming clone-shared materialization with no checkout
    // key, and a commit equal to the HEAD git finds by walking
    // up from the state dir. Sweep must skip it by name and
    // touch nothing outside the one journaled checkout path.
    std::fs::create_dir_all(&fx.state).expect("state dir");
    std::fs::write(fx.state.join("sentinel.txt"), "keep me\n").expect("sentinel");
    let enclosing_head = git(&fx.state, &["rev-parse", "HEAD"]);
    let runs = fx.state.join("runs");
    std::fs::create_dir_all(&runs).expect("runs dir");
    std::fs::write(
        runs.join("...json"),
        format!(
            "{{\"schema\":\"local-ci-hub/run/v1\",\"run_id\":\"..\",\"commit\":\"{enclosing_head}\",\"cell\":\"\",\"state\":\"materializing\",\"cleanup\":\"pending\",\"outcome\":null,\"exit_code\":null,\"started_at\":\"2026-11-01T00:00:00Z\",\"host_limits_path\":null}}"
        ),
    )
    .expect("hostile handle");
    let engine = fx.state.join("runs-engine");
    std::fs::create_dir_all(&engine).expect("engine dir");
    std::fs::write(
        engine.join("...json"),
        "{\"schema\":\"local-ci-hub/run-engine/v1\",\"run_id\":\"..\",\"phase\":\"materializing\",\"materialization\":{\"kind\":\"clone-shared\"}}",
    )
    .expect("hostile sidecar");
    // A gitless leftover: an interrupted removal already took
    // the .git linkage; only files remain under the canonical
    // checkout path.
    write_handle_file(&fx, "run-gitless", "materializing", "pending");
    write_sidecar_file(&fx, "run-gitless", "materializing", "");
    let gitless = fx.state.join("run-checkouts/run-gitless");
    std::fs::create_dir_all(&gitless).expect("gitless checkout");
    std::fs::write(gitless.join("leftover.txt"), "debt\n").expect("leftover");

    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(stdout(&out).contains("run-id-invalid"), "{}", stdout(&out));
    assert!(fx.state.join("sentinel.txt").exists(), "state dir intact");
    assert!(
        fx.state.join("runs/...json").exists(),
        "hostile handle kept"
    );
    // Gitless leftovers retire through the dirfd walk:
    // terminalized and the tree is gone, cleanup done.
    assert!(!gitless.exists(), "gitless debt retired by the walk");
    assert!(handle_text(&fx, "run-gitless").contains("\"could-not-run\""));
    assert!(handle_text(&fx, "run-gitless").contains("\"done\""));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_retires_partial_clone_crash_debt() {
    // Crash between clone and checkout: a materializing
    // handle, a clone-shared sidecar, and a --no-checkout
    // clone (own .git directory, no working tree yet). Sweep
    // terminalizes the orphan and retires the clone through
    // the dirfd walk.
    let fx = fixture("sweepclone");
    write_handle_file(&fx, "run-clone-partial", "materializing", "pending");
    write_clone_sidecar_file(&fx, "run-clone-partial", "materializing");
    make_partial_clone(&fx, "run-clone-partial");
    let checkout = fx.state.join("run-checkouts/run-clone-partial");
    assert!(checkout.join(".git").is_dir(), "clone .git directory");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(!checkout.exists(), "partial clone retired by the walk");
    assert!(handle_text(&fx, "run-clone-partial").contains("\"could-not-run\""));
    assert!(handle_text(&fx, "run-clone-partial").contains("\"done\""));
    // Idempotent: a second sweep finds only terminal debt done.
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_refuses_symlinked_run_checkouts_layout() {
    // The cold review's scenario in a test-owned tree (never a
    // real home): run-checkouts is a symlink to a sentinel
    // directory holding a "work" dir, with a matching handle.
    // Sweep must refuse the layout itself and touch nothing.
    let fx = fixture("sweepsymlink");
    std::fs::create_dir_all(&fx.state).expect("state dir");
    let home_like = fx.base.join("home-like");
    std::fs::create_dir_all(home_like.join("work")).expect("sentinel work dir");
    std::fs::write(home_like.join("work/keep.txt"), "keep me\n").expect("sentinel file");
    std::os::unix::fs::symlink(&home_like, fx.state.join("run-checkouts"))
        .expect("run-checkouts symlink");
    let enclosing_head = git(&fx.state, &["rev-parse", "HEAD"]);
    let runs = fx.state.join("runs");
    std::fs::create_dir_all(&runs).expect("runs dir");
    std::fs::write(
        runs.join("work.json"),
        format!(
            "{{\"schema\":\"local-ci-hub/run/v1\",\"run_id\":\"work\",\"commit\":\"{enclosing_head}\",\"cell\":\"\",\"state\":\"materializing\",\"cleanup\":\"pending\",\"outcome\":null,\"exit_code\":null,\"started_at\":\"2026-11-01T00:00:00Z\",\"host_limits_path\":null}}"
        ),
    )
    .expect("handle");
    let engine = fx.state.join("runs-engine");
    std::fs::create_dir_all(&engine).expect("engine dir");
    std::fs::write(
        engine.join("work.json"),
        "{\"schema\":\"local-ci-hub/run-engine/v1\",\"run_id\":\"work\",\"phase\":\"materializing\",\"materialization\":{\"kind\":\"clone-shared\"}}",
    )
    .expect("sidecar");

    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(
        home_like.join("work/keep.txt").exists(),
        "symlink target untouched"
    );
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_row_appending_preserves_found_and_keeps_unknown() {
    let fx = fixture("sweepappending");
    // Crash after the row-appending journal, row in the spool:
    // the verdict is preserved, never rewritten could-not-run.
    write_handle_file(&fx, "run-appending-found", "recording", "pending");
    write_sidecar_file(
        &fx,
        "run-appending-found",
        "row-appending",
        ",\"passed\":true,\"validator_exit_code\":0,\"event_id\":\"evt-found@host\"",
    );
    make_checkout(&fx, "run-appending-found");
    let spool = fx.state.join("spool");
    std::fs::create_dir_all(&spool).expect("spool dir");
    std::fs::write(
        spool.join("batch.jsonl"),
        "{\"event_id\":\"evt-found@host\",\"run_id\":\"run-appending-found\"}\n",
    )
    .expect("spool line");
    // Crash in the same window, no row anywhere: genuinely
    // unknown — sweep neither terminalizes nor retires.
    write_handle_file(&fx, "run-appending-unknown", "recording", "pending");
    write_sidecar_file(
        &fx,
        "run-appending-unknown",
        "row-appending",
        ",\"passed\":true,\"validator_exit_code\":0,\"event_id\":\"evt-missing@host\"",
    );
    make_checkout(&fx, "run-appending-unknown");

    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("row-append-unknown"),
        "{}",
        stdout(&out)
    );
    let found = handle_text(&fx, "run-appending-found");
    assert!(found.contains("\"passed\""), "{found}");
    assert!(!fx.state.join("run-checkouts/run-appending-found").exists());
    let unknown = handle_text(&fx, "run-appending-unknown");
    assert!(unknown.contains("\"recording\""), "{unknown}");
    assert!(fx
        .state
        .join("run-checkouts/run-appending-unknown")
        .exists());
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_resolve_unknown_requires_discard_and_spares_admission_budget() {
    let fx = fixture("sweepresolve");
    write_handle_file(&fx, "run-resolve-unknown", "recording", "pending");
    write_sidecar_file(
        &fx,
        "run-resolve-unknown",
        "row-appending",
        ",\"passed\":true,\"validator_exit_code\":0,\"event_id\":\"evt-never@host\"",
    );
    make_checkout(&fx, "run-resolve-unknown");
    // cleanup_pending_max = 0: ordinary pending debt would
    // refuse every admission, but a kept-needs-operator run
    // does not eat the budget, so a real start still admits.
    write_config_full(&fx.config, &fx.ledger, &fx.state, 2, 0, 0, "main");
    let config_text = std::fs::read_to_string(&fx.config).expect("config");
    std::fs::write(
        &fx.config,
        config_text.replace(
            "child_deadline_seconds = 0\n",
            "child_deadline_seconds = 0\ncleanup_pending_max = 0\n",
        ),
    )
    .expect("config with cleanup bound");
    let src = fx.src.to_str().expect("utf8");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--resolve",
            "run-resolve-unknown",
            "--source-repo",
            src,
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-resolve-unknown").contains("\"recording\""));
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-after-unknown",
            "--source-repo",
            src,
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--resolve",
            "run-resolve-unknown",
            "--discard-checkout",
            "--source-repo",
            src,
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("operator-resolved-row-unknown"),
        "{}",
        stdout(&out)
    );
    let resolved = handle_text(&fx, "run-resolve-unknown");
    assert!(resolved.contains("\"could-not-run\""), "{resolved}");
    assert!(resolved.contains("\"done\""), "{resolved}");
    assert!(!fx.state.join("run-checkouts/run-resolve-unknown").exists());
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--resolve",
            "run-resolve-unknown",
            "--discard-checkout",
            "--source-repo",
            src,
        ],
    );
    assert_eq!(out.status.code(), Some(2), "already terminal refuses");
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_refuses_sidecar_source_other_than_configured() {
    let fx = fixture("sweepsrc");
    let other = fx.base.join("other");
    std::fs::create_dir_all(&other).expect("other repo dir");
    git(&other, &["init", "-q", "-b", "main", "."]);
    std::fs::write(other.join("f.txt"), "other\n").expect("other file");
    commit_all(&other, "other");
    write_handle_file(&fx, "run-mismatch", "passed", "pending");
    write_sidecar_file(&fx, "run-mismatch", "row-appended", "");
    make_checkout(&fx, "run-mismatch");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            other.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("checkout-source-mismatch"),
        "{}",
        stdout(&out)
    );
    assert!(fx.state.join("run-checkouts/run-mismatch").exists());
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(!fx.state.join("run-checkouts/run-mismatch").exists());
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn sweep_leaves_recorded_live_validator_and_real_start_alone() {
    use std::os::unix::process::CommandExt;
    let fx = fixture("sweeplive");
    // A validator that closed its inherited life-lock fd: no
    // lock is held, but the recorded identity is still live.
    let mut sleeper = Command::new("sleep")
        .arg("3600")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("sleeper spawns");
    let pgid = sleeper.id();
    let stat = std::fs::read_to_string(format!("/proc/{pgid}/stat")).expect("sleeper stat");
    let ticks: u64 = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|value| value.parse().ok())
        .expect("start ticks");
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("boot id");
    write_handle_file(&fx, "run-validator-live", "running", "pending");
    write_sidecar_file(
        &fx,
        "run-validator-live",
        "validator-running",
        &format!(
            ",\"validator\":{{\"pgid\":{},\"start_ticks\":{},\"boot_id\":\"{}\"}}",
            pgid,
            ticks,
            boot.trim()
        ),
    );
    make_checkout(&fx, "run-validator-live");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-validator-live").contains("\"running\""));
    assert!(fx.state.join("run-checkouts/run-validator-live").exists());
    // SAFETY: signalling our own spawned sleeper's group.
    unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGKILL) };
    let _ = sleeper.wait();

    // A real blocked start racing a sweep: sweep must leave it
    // running, and it completes passed once released.
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "go\n");
        }
    }
    let release = fx.base.join("release-live");
    let _guard = ReleaseOnDrop(release.clone());
    let release_arg = release.to_string_lossy().into_owned();
    let src_arg = fx.src.to_string_lossy().into_owned();
    let ledger_arg = fx.ledger.to_string_lossy().into_owned();
    let config_arg = fx.config.to_string_lossy().into_owned();
    let host_arg = fx.host_limits.to_string_lossy().into_owned();
    let c2 = fx.c2.clone();
    let first = std::thread::spawn(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
        local_ci_hub::store::clear_git_env(&mut command);
        command
            .env("TOY_MODE", "block")
            .env("AGENT_UTILS_HOST_LIMITS_CONFIG", &host_arg)
            .env("TOY_RELEASE", &release_arg)
            .args([
                "--config",
                &config_arg,
                "--repo",
                &ledger_arg,
                "run",
                "start",
                "--wait",
                &c2,
                "--run-id",
                "run-real-live",
                "--source-repo",
                &src_arg,
            ])
            .output()
            .expect("real start runs")
    });
    let running_deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while !std::fs::read_to_string(fx.state.join("runs/run-real-live.json"))
        .unwrap_or_default()
        .contains("\"state\": \"running\"")
    {
        assert!(
            std::time::Instant::now() < running_deadline,
            "real start never reached running"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "sweep",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(handle_text(&fx, "run-real-live").contains("\"running\""));
    std::fs::write(&release, "go\n").expect("release file");
    let first_out = first.join().expect("real start thread");
    assert_eq!(first_out.status.code(), Some(0), "{}", stdout(&first_out));
    assert!(handle_text(&fx, "run-real-live").contains("\"passed\""));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn admission_refuses_when_mem_available_floor_exceeds_host_ram() {
    let fx = fixture("memfloor");
    let cfg = std::fs::read_to_string(&fx.config).expect("config");
    let updated = cfg.replace(
        "disk_floor_bytes = 0\n",
        "disk_floor_bytes = 0\nmem_available_floor_bytes = 1152921504606846976\n",
    );
    std::fs::write(&fx.config, updated).expect("rewrite config");
    let out = hub(
        &fx,
        "pass",
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-memfloor",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(out.status.code(), Some(75), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("admission-mem-floor"),
        "expected admission-mem-floor, got: {}",
        stdout(&out)
    );
    assert!(handle_text(&fx, "run-memfloor").contains("\"refused\""));
    let _ = std::fs::remove_dir_all(&fx.base);
}

#[test]
fn scope_command_dispatches_scoped_validator_and_fails_closed_on_unknown() {
    let fx = fixture("scope");
    let cfg = std::fs::read_to_string(&fx.config).expect("config");
    let updated = cfg.replace(
        "child_deadline_seconds = 0\n",
        "child_deadline_seconds = 0\n\
         scope_command = [\"sh\", \"-c\", \"printf '%s\\n' \\\"$TOY_SCOPE\\\"\"]\n\
         [validate.scope_commands]\n\
         fast = [\"sh\", \"validate.sh\"]\n",
    );
    std::fs::write(&fx.config, updated).expect("rewrite config");

    let ok = hub_env(
        &fx,
        "pass",
        &[("TOY_SCOPE", "{\"scope\": \"fast\"}")],
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-scope-fast",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(ok.status.code(), Some(0), "{}", stdout(&ok));
    assert!(handle_text(&fx, "run-scope-fast").contains("\"passed\""));
    assert!(
        sidecar_text(&fx, "run-scope-fast").contains("\"scope\": \"fast\""),
        "{}",
        sidecar_text(&fx, "run-scope-fast")
    );

    let unknown = hub_env(
        &fx,
        "pass",
        &[("TOY_SCOPE", "bogus")],
        &[
            "run",
            "start",
            "--wait",
            &fx.c2,
            "--run-id",
            "run-scope-unknown",
            "--source-repo",
            fx.src.to_str().expect("utf8"),
        ],
    );
    assert_eq!(unknown.status.code(), Some(75), "{}", stdout(&unknown));
    assert!(
        stdout(&unknown).contains("scope-classification-failed"),
        "expected scope-classification-failed, got: {}",
        stdout(&unknown)
    );
    assert!(handle_text(&fx, "run-scope-unknown").contains("\"could-not-run\""));
    let _ = std::fs::remove_dir_all(&fx.base);
}
