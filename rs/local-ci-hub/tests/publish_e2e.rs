//! Append -> spool -> publish -> receipt, end to end over a bare
//! remote and a dedicated publisher clone.

use local_ci_hub::event::parse_line;
use local_ci_hub::publish::{publish, retained_dir, spool, PublishConfig};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fixture git churn in parallel threads has been observed to lose
/// freshly created seed dirs on this host under load; serialize the
/// five end-to-end setups (still seconds in total).
static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn temp_base(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "local-ci-hub-publish-{}-{}-{n}",
        tag,
        std::process::id()
    ))
}

fn git(dir: &Path, args: &[&str]) -> String {
    // One retry: fixture git operations race the host's own load
    // (ref locks, slow forks) when the whole suite runs in parallel.
    for attempt in 0..2 {
        let out = git_once(dir, args);
        if out.0 {
            return out.1;
        }
        if attempt == 1 {
            panic!("{}", out.1);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    unreachable!("retry loop returns")
}

fn git_once(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "user.email")
        .env("GIT_CONFIG_VALUE_0", "t@example.com")
        .env("GIT_CONFIG_KEY_1", "user.name")
        .env("GIT_CONFIG_VALUE_1", "t")
        .output()
        .expect("git runs");
    if out.status.success() {
        (true, String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        (
            false,
            format!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)),
        )
    }
}

fn qualifying_line(commit: &str) -> String {
    qualifying_line_named("e1", commit)
}

fn qualifying_line_named(event_id: &str, commit: &str) -> String {
    let legacy = format!(
        "{{\"run_id\":\"run-1\",\"commit\":\"{commit}\",\"commit_anchored\":true,\"tree_dirty\":false,\
         \"profile\":\"full\",\"selection_mode\":\"full\",\"result\":\"pass\",\"schema_version\":5,\
         \"failures\":0,\"executed_tests\":10,\"passed_tests\":10,\"filtered_tests\":0,\
         \"gates_run\":5,\"gates_expected\":5,\"checks\":5,\"host\":\"host-1\",\
         \"finished_at\":\"2026-11-01T00:01:00Z\",\"base_sha\":\"{commit}\",\"base_tree\":\"{commit}\",\
         \"coverage\":{{\"planned_test_nodes\":3,\"executed_test_nodes\":3,\"zero_executed_nodes\":[],\"absent_nodes\":[]}}}}"
    );
    [
        format!(
            "{{\"schema\":\"validate-ledger/v1\",\"event_id\":\"{event_id}\",\"event_type\":\"run.result\","
        )
        .as_str(),
        "\"emitted_at\":\"2026-11-01T00:01:00Z\",\"team\":\"team-a\",\"host\":\"host-1\",\"run_id\":\"run-1\",",
        "\"producer\":{\"source\":\"observed\",\"tool\":\"fixture\",\"tool_version\":\"1\"},\"commit\":\"",
        commit,
        "\",\"outcome\":\"pass\",\"legacy_row\":",
        legacy.as_str(),
        "}",
    ]
    .concat()
}

#[test]
fn spool_publish_then_receipt_qualifies() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = temp_base("main");
    let _ = std::fs::remove_dir_all(&base);
    let remote = base.join("remote.git");
    let seed = base.join("seed");
    let checkout = base.join("publisher");
    let producer = base.join("producer");
    for dir in [&seed, &producer] {
        std::fs::create_dir_all(dir).unwrap();
    }
    git(
        &base,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    git(&seed, &["init", "-q", "-b", "main", "."]);
    std::fs::create_dir_all(seed.join("ledger")).unwrap();
    std::fs::write(seed.join("ledger/.keep"), "").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "seed"]);
    git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "origin", "main"]);
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            producer.to_str().unwrap(),
        ],
    );

    let commit = "a".repeat(40);
    let event = parse_line(&qualifying_line(&commit)).expect("valid event");
    let spool_dir = base.join("spool");
    let batch = spool(&spool_dir, std::slice::from_ref(&event)).expect("spools");
    assert_eq!(batch.len(), 1);
    let batch = batch.into_iter().next().expect("one batch");
    assert!(
        batch.is_file(),
        "spool first: the event is on disk before git"
    );

    let config = PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    let report = publish(&config).expect("publishes");
    assert_eq!(report.published, 1);
    assert!(report.commit.is_some());
    assert_eq!(report.retained, 1);
    assert!(report.left_spooled.is_empty(), "{report:?}");
    assert!(
        retained_dir(&spool_dir)
            .join(batch.file_name().unwrap())
            .is_file(),
        "proven batch retained, not deleted"
    );

    // A second publish is a no-op report, never a second copy.
    let again = publish(&config).expect("republishes");
    assert_eq!(again.published, 0);

    // The binary qualifies the receipt from a fresh clone's objects.
    let reader = base.join("reader");
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            reader.to_str().unwrap(),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args([
            &format!("--repo={}", reader.display()),
            "receipt",
            "verify",
            commit.as_str(),
        ])
        .output()
        .expect("binary runs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn non_fast_forward_remerges_without_duplicates() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = temp_base("nff");
    let _ = std::fs::remove_dir_all(&base);
    let remote = base.join("remote.git");
    let seed = base.join("seed");
    let checkout = base.join("publisher");
    let producer = base.join("producer");
    for dir in [&seed, &producer] {
        std::fs::create_dir_all(dir).unwrap();
    }
    git(
        &base,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    git(&seed, &["init", "-q", "-b", "main", "."]);
    std::fs::create_dir_all(seed.join("ledger")).unwrap();
    std::fs::write(seed.join("ledger/.keep"), "").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "seed"]);
    git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "origin", "main"]);
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            producer.to_str().unwrap(),
        ],
    );

    // Another publisher lands a line in the same shard first.
    let other = qualifying_line(&"b".repeat(40));
    let shard_rel = "ledger/team-a/host-1/2026-11.jsonl";
    std::fs::create_dir_all(seed.join("ledger/team-a/host-1")).unwrap();
    std::fs::write(seed.join(shard_rel), format!("{other}\n")).unwrap();
    // qualifying_line is an envelope; the ledger stores its legacy row.
    let other_row = {
        let v: serde_json::Value = serde_json::from_str(&other).unwrap();
        serde_json::to_string(&v["legacy_row"]).unwrap()
    };
    std::fs::write(seed.join(shard_rel), format!("{other_row}\n")).unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "other publisher"]);
    git(&seed, &["push", "-q", "origin", "main"]);

    // Our spool was written against the older world; publish must
    // re-merge on top, keeping the other line exactly once.
    let commit = "a".repeat(40);
    let event = parse_line(&qualifying_line(&commit)).expect("valid event");
    let spool_dir = base.join("spool");
    spool(&spool_dir, std::slice::from_ref(&event)).expect("spools");
    let config = PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    let report = publish(&config).expect("re-merges and publishes");
    assert_eq!(report.published, 1);
    let shown = git(&checkout, &["show", &format!("origin/main:{shard_rel}")]);
    assert_eq!(
        shown.lines().count(),
        2,
        "both rows, no duplicates: {shown}"
    );
    assert!(
        shown.starts_with(&other_row),
        "remote line stays first, untouched"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn refused_publish_keeps_the_spool() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Kill point: configuration refuses (checkout == source); the
    // spooled batch must still be there afterwards.
    let base = temp_base("kill");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("repo")).unwrap();
    git(&base.join("repo"), &["init", "-q", "-b", "main", "."]);
    let event = parse_line(&qualifying_line(&"a".repeat(40))).expect("valid event");
    let spool_dir = base.join("spool");
    let batch = spool(&spool_dir, std::slice::from_ref(&event)).expect("spools");
    let config = PublishConfig {
        repo: base.join("repo"),
        spool_dir: spool_dir.clone(),
        source_root: Some(base.join("repo")),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    assert!(publish(&config).is_err());
    assert!(
        batch[0].is_file(),
        "refused publish leaves the spool intact"
    );
    let _ = std::fs::remove_dir_all(&base);
}

fn seeded_remote(base: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
    // A killed earlier run may leave ref locks behind; always start clean.
    let _ = std::fs::remove_dir_all(base);
    let remote = base.join("remote.git");
    let seed = base.join("seed");
    let producer = base.join("producer");
    for dir in [&seed, &producer] {
        std::fs::create_dir_all(dir).unwrap();
    }
    git(
        base,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    git(&seed, &["init", "-q", "-b", "main", "."]);
    std::fs::create_dir_all(seed.join("ledger")).unwrap();
    std::fs::write(seed.join("ledger/.keep"), "").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "seed"]);
    git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "origin", "main"]);
    git(
        base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            producer.to_str().unwrap(),
        ],
    );
    (remote, seed, producer)
}

#[test]
fn two_publishers_never_lose_or_duplicate_a_line() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = temp_base("conc");
    let _ = std::fs::remove_dir_all(&base);
    let (remote, seed, producer) = seeded_remote(&base);
    let checkout_a = base.join("pub-a");
    let checkout_b = base.join("pub-b");
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            checkout_a.to_str().unwrap(),
        ],
    );
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            checkout_b.to_str().unwrap(),
        ],
    );
    let _ = seed;
    let spool_dir = base.join("spool");
    let e1 = parse_line(&qualifying_line_named("e1", &"a".repeat(40))).expect("valid");
    let e2 = parse_line(&qualifying_line_named("e2", &"b".repeat(40))).expect("valid");

    spool(&spool_dir, std::slice::from_ref(&e1)).expect("spool 1");
    spool(&spool_dir, std::slice::from_ref(&e2)).expect("spool 2");
    let config = |repo: PathBuf| PublishConfig {
        repo,
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    let a = config(checkout_a.clone());
    let b = config(checkout_b.clone());
    let ta = std::thread::spawn(move || publish(&a));
    let tb = std::thread::spawn(move || publish(&b));
    let ra = ta.join().expect("publisher a");
    let rb = tb.join().expect("publisher b");
    // Serialized by the checkout flock + non-FF re-merge: at least
    // one publishes both; the other finds them already published.
    let total = ra.as_ref().map(|r| r.published).unwrap_or(0)
        + rb.as_ref().map(|r| r.published).unwrap_or(0);
    assert_eq!(total, 2, "a={ra:?} b={rb:?}");
    let reader = base.join("reader");
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            reader.to_str().unwrap(),
        ],
    );
    let shown = git(
        &reader,
        &["show", "origin/main:ledger/team-a/host-1/2026-11.jsonl"],
    );
    assert_eq!(shown.lines().count(), 2, "exactly one copy each: {shown}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn kill_between_push_and_proof_recovers_without_duplicates() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Simulate dying after the push landed but before the drain:
    // publish once (drains to retained/), move the batch back to
    // the spool top level as the crash left it, publish again.
    let base = temp_base("kill");
    let _ = std::fs::remove_dir_all(&base);
    let (remote, _seed, producer) = seeded_remote(&base);
    let checkout = base.join("publisher");
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    let commit = "c".repeat(40);
    let event = parse_line(&qualifying_line(&commit)).expect("valid event");
    let spool_dir = base.join("spool");
    spool(&spool_dir, std::slice::from_ref(&event)).expect("spools");
    let config = PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    let first = publish(&config).expect("publishes");
    assert_eq!(first.published, 1);
    // Crash window: the batch is back at the spool top level.
    let retained = retained_dir(&spool_dir);
    for entry in std::fs::read_dir(&retained).unwrap().flatten() {
        std::fs::rename(entry.path(), spool_dir.join(entry.file_name())).unwrap();
    }
    let second = publish(&config).expect("republishes cleanly");
    assert_eq!(second.published, 0, "already published, drains only");
    let reader = base.join("reader");
    git(
        &base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            reader.to_str().unwrap(),
        ],
    );
    let shown = git(
        &reader,
        &["show", "origin/main:ledger/team-a/host-1/2026-11.jsonl"],
    );
    assert_eq!(
        shown.lines().count(),
        1,
        "no duplicate after recovery: {shown}"
    );
    let _ = std::fs::remove_dir_all(&base);
}
