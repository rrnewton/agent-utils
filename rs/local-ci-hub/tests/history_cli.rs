//! Read-only history and run-handle CLI end to end: exit codes,
//! the explicit not-evaluated contract, and byte-for-byte proof
//! that step 1 writes nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_base(tag: &str) -> PathBuf {
    // Under the crate's target dir, never host /tmp.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/test-tmp")
        .join(format!(
            "local-ci-hub-history-{tag}-{}",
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

fn event_line(id: &str, commit: &str, result: &str, gates: &[(&str, &str)]) -> String {
    let gates_json = gates
        .iter()
        .map(|(name, outcome)| format!("{{\"name\":\"{name}\",\"result\":\"{outcome}\"}}"))
        .collect::<Vec<_>>()
        .join(",");
    let passed = if result == "pass" { 10 } else { 9 };
    let failures = if result == "pass" { 0 } else { 1 };
    format!(
        "{{\"event_id\":\"{id}\",\"event_type\":\"run.result\",\"schema\":\"validate-ledger/v1\",\
\"emitted_at\":\"2026-11-01T00:00:00Z\",\"team\":\"team-a\",\"host\":\"host-1\",\"run_id\":\"run-{id}\",\
\"producer\":{{\"source\":\"observed\",\"tool\":\"fixture\",\"tool_version\":\"1\"}},\
\"commit\":\"{commit}\",\"outcome\":\"{result}\",\
\"legacy_row\":{{\"host\":\"host-1\",\"run_id\":\"run-{id}\",\"commit\":\"{commit}\",\"commit_anchored\":true,\
\"tree_dirty\":false,\"profile\":\"full\",\"selection_mode\":\"full\",\"result\":\"{result}\",\
\"failures\":{failures},\"executed_tests\":10,\"passed_tests\":{passed},\"filtered_tests\":0,\"schema_version\":5,\
\"gates_run\":5,\"gates_expected\":5,\"finished_at\":\"2026-11-01T00:00:00Z\",\
\"base_sha\":\"{}\",\"base_tree\":\"{}\",\
\"coverage\":{{\"planned_test_nodes\":10,\"executed_test_nodes\":10,\"zero_executed_nodes\":[],\"absent_nodes\":[]}},\
\"gates\":[{gates_json}]}}}}",
        "b".repeat(40),
        "c".repeat(40)
    )
}

fn hub(repo: &Path, extra: &[&str]) -> std::process::Output {
    let mut args = vec![
        "--repo".to_owned(),
        repo.to_string_lossy().into_owned(),
        "--git-ref".to_owned(),
        "HEAD".to_owned(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    // Run from inside the source repository: the default source
    // for branch history is the project root / cwd, while --repo
    // still names the ledger read authority explicitly.
    Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("hub runs")
}

fn hub_json(repo: &Path, extra: &[&str]) -> std::process::Output {
    let mut args = vec![
        "--json".to_owned(),
        "--repo".to_owned(),
        repo.to_string_lossy().into_owned(),
        "--git-ref".to_owned(),
        "HEAD".to_owned(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("hub runs")
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    // Never open a non-regular file for the snapshot either: the
    // runs fixture includes a symlink, and opening special files
    // could block or spin exactly like the code under test must not.
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.file_type().is_symlink() {
                out.insert(
                    rel,
                    format!("symlink->{}", std::fs::read_link(&path).unwrap().display())
                        .into_bytes(),
                );
            } else if metadata.is_dir() {
                walk(&path, root, out);
            } else if metadata.is_file() {
                out.insert(rel, std::fs::read(&path).unwrap());
            } else {
                out.insert(rel, b"<non-regular>".to_vec());
            }
        }
    }
    let mut out = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut out);
    }
    out
}

#[test]
fn history_and_run_verbs_are_read_only_with_named_exits() {
    let base = temp_base("e2e");
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main", "."]);
    let mut commits = Vec::new();
    for n in 1..=4 {
        std::fs::write(repo.join("code.txt"), format!("v{n}\n")).unwrap();
        commits.push(commit_all(&repo, &format!("code {n}")));
    }
    let shard_dir = repo.join("ledger/team-a/host-1");
    std::fs::create_dir_all(&shard_dir).unwrap();
    let lines = [
        event_line(
            "e1",
            &commits[0],
            "pass",
            &[("cell-a", "pass"), ("cell-b", "pass"), ("cell-d", "pass")],
        ),
        event_line(
            "e2",
            &commits[1],
            "fail",
            &[("cell-a", "fail"), ("cell-d", "fail")],
        ),
        event_line(
            "e3",
            &commits[2],
            "pass",
            &[
                ("cell-a", "pass"),
                ("cell-b", "fail"),
                ("cell-c", "fail"),
                ("cell-d", "fail"),
            ],
        ),
    ];
    std::fs::write(
        shard_dir.join("2026-11.jsonl"),
        format!("{}\n", lines.join("\n")),
    )
    .unwrap();
    commit_all(&repo, "ledger rows");

    let runs_dir = base.join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    std::fs::write(
        runs_dir.join("run-old.json"),
        r#"{"schema":"local-ci-hub/run/v1","run_id":"run-old","commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","cell":"","state":"passed","cleanup":"done","outcome":"pass","exit_code":0,"started_at":"2026-11-01T00:00:00Z","host_limits_path":null}"#,
    )
    .unwrap();
    std::fs::write(
        runs_dir.join("run-new.json"),
        r#"{"schema":"local-ci-hub/run/v1","run_id":"run-new","commit":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","cell":"full","state":"running","cleanup":"none","outcome":null,"exit_code":null,"started_at":"2026-11-02T00:00:00Z","host_limits_path":"/fixture/host-limits.toml"}"#,
    )
    .unwrap();
    std::fs::write(runs_dir.join("broken.json"), "not json").unwrap();
    // A duplicate of run-old under another file name, a symlink
    // to a valid handle outside the directory, and an oversize
    // file: list must keep the duplicate visible and report the
    // other two unreadable without following or reading them.
    std::fs::copy(
        runs_dir.join("run-old.json"),
        runs_dir.join("run-old-copy.json"),
    )
    .unwrap();
    let outside = base.join("outside-handle.json");
    std::fs::copy(runs_dir.join("run-new.json"), &outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, runs_dir.join("link.json")).unwrap();
    let oversize = std::fs::File::create(runs_dir.join("oversize.json")).unwrap();
    oversize.set_len(1_048_577).unwrap();
    #[cfg(unix)]
    assert!(
        Command::new("mkfifo")
            .arg(runs_dir.join("fifo.json"))
            .status()
            .unwrap()
            .success(),
        "mkfifo fixture"
    );
    // A non-SQLite persistent-index sentinel: history must skip
    // the persistent index, never delete or rewrite this file.
    let index_path = base.join("index.sqlite3");
    std::fs::write(&index_path, "not-sqlite").unwrap();
    let index_arg = index_path.to_string_lossy().into_owned();

    let before = snapshot(&base);

    // newest-green: code commit 3, with the ledger commit and
    // unrecorded commit 4 above it.
    let out = hub(
        &repo,
        &[
            "history",
            "newest-green",
            "--branch",
            "main",
            "--index",
            &index_arg,
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("NEWEST-GREEN GREEN"), "{text}");
    assert!(text.contains(&commits[2]), "{text}");
    for name in [
        "tree-match",
        "gate-schema-floors",
        "ledger-freshness",
        "answer-cache",
        "admission-floor-proofs",
    ] {
        assert!(text.contains(name), "human output names {name}: {text}");
    }
    let out = hub_json(&repo, &["history", "newest-green", "--branch", "main"]);
    assert_eq!(out.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json report");
    assert_eq!(
        parsed["not_evaluated"],
        serde_json::json!([
            "tree-match",
            "gate-schema-floors",
            "ledger-freshness",
            "answer-cache",
            "admission-floor-proofs"
        ]),
        "json names every not-evaluated item exactly: {parsed}"
    );

    // A window too small to reach any row is NOT-VALIDATED (4),
    // never a green.
    let out = hub(
        &repo,
        &[
            "history",
            "newest-green",
            "--branch",
            "main",
            "--max-commits",
            "1",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // first-bad is tip-anchored: cell-a healed (its newest
    // record passes), cell-d is the adjacent current break.
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-a"]);
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("FIRST-BAD TIP-GREEN"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-d"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("FIRST-BAD FIRST-BAD"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-b"]);
    assert_eq!(
        out.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("INDETERMINATE"));
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-c"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = hub_json(&repo, &["history", "first-bad", "--cell", "cell-d"]);
    assert_eq!(out.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json report");
    assert_eq!(
        parsed["not_evaluated"],
        serde_json::json!([
            "tree-match",
            "gate-schema-floors",
            "ledger-freshness",
            "answer-cache",
            "admission-floor-proofs"
        ]),
        "first-bad json names every not-evaluated item exactly: {parsed}"
    );
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-d"]);
    for name in [
        "tree-match",
        "gate-schema-floors",
        "ledger-freshness",
        "answer-cache",
        "admission-floor-proofs",
    ] {
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(name),
            "first-bad human output names {name}"
        );
    }
    let out = hub(&repo, &["history", "first-bad", "--cell", "cell-none"]);
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // run list/status: newest first, unreadable kept visible,
    // liveness from lock ownership (running with no lock held
    // is orphaned; a passed handle is terminal).
    let runs = runs_dir.to_string_lossy().into_owned();
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args(["run", "list", "--runs-dir", &runs])
        .output()
        .expect("hub runs");
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let new_at = text.find("run-new").expect("lists new run");
    let old_at = text.find("run-old").expect("lists old run");
    assert!(new_at < old_at, "newest first: {text}");
    assert!(text.contains("UNREADABLE broken.json"), "{text}");
    assert!(
        text.contains("UNREADABLE link.json: not a regular file"),
        "{text}"
    );
    assert!(text.contains("UNREADABLE oversize.json"), "{text}");
    #[cfg(unix)]
    assert!(
        text.contains("UNREADABLE fifo.json: not a regular file"),
        "{text}"
    );
    assert!(text.contains("liveness=orphaned"), "{text}");
    assert!(text.contains("liveness=terminal"), "{text}");

    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args(["--json", "run", "status", "run-new", "--runs-dir", &runs])
        .output()
        .expect("hub runs");
    assert_eq!(out.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json status");
    assert_eq!(parsed["found"], true);
    assert_eq!(parsed["run"]["handle"]["run_id"], "run-new");
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args(["run", "status", "run-missing", "--runs-dir", &runs])
        .output()
        .expect("hub runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("UNREADABLE broken.json"),
        "missing status keeps unreadable handles visible: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Duplicate run ids refuse by name instead of picking one.
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args(["run", "status", "run-old", "--runs-dir", &runs])
        .output()
        .expect("hub runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("duplicate run handle run-old"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The whole surface is read-only: every byte of the fixture
    // (repo including .git, and the runs directory) is unchanged.
    assert_eq!(snapshot(&base), before, "history/run verbs wrote nothing");
    let _ = std::fs::remove_dir_all(&base);
}
