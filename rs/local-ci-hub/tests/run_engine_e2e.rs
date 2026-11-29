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
    sh -c 'echo $$ > "$1"; sleep 60' sh "$TOY_GPID" &
    sleep 60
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
    Fixture {
        base,
        src,
        ledger,
        state,
        config,
        c1,
        c2,
    }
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
    // controls, never on a fixed sleep (rule 346).
    let release = fx.base.join("release");
    let release_arg = release.to_string_lossy().into_owned();
    let src_arg = fx.src.to_string_lossy().into_owned();
    let ledger_arg = fx.ledger.to_string_lossy().into_owned();
    let config_arg = fx.config.to_string_lossy().into_owned();
    let c2 = fx.c2.clone();
    let first = std::thread::spawn(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
        local_ci_hub::store::clear_git_env(&mut command);
        command
            .env("TOY_MODE", "block")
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
    assert!(
        handle_text(&fx, "run-first").contains("\"state\": \"running\""),
        "live handle untouched"
    );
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
    write_config_full(&fx.config, &fx.ledger, &fx.state, 2, 0, 1, "main");
    let gpid_file = fx.base.join("gpid");
    let run_started = std::time::Instant::now();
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
    // The validator and its grandchild both sleep 60 s; the hub
    // returning far inside that proves the deadline KILLED the
    // group rather than outwaiting it (a no-kill build returns
    // only after ~60 s and fails here, however loaded the host).
    assert!(
        run_started.elapsed() < std::time::Duration::from_secs(45),
        "hub took {:?}: deadline did not kill the group",
        run_started.elapsed()
    );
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
    // The grandchild is really dead (condition + backstop). If
    // it survived, kill the orphan ourselves so a red run
    // leaves nothing behind.
    let gpid: i32 = std::fs::read_to_string(&gpid_file)
        .expect("grandchild announced itself")
        .trim()
        .parse()
        .expect("numeric grandchild pid");
    let proc = PathBuf::from(format!("/proc/{gpid}"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while proc.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if proc.exists() {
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
