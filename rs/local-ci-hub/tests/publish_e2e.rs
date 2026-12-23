//! Append -> spool -> publish -> receipt, end to end over a bare
//! remote and a dedicated publisher clone.

use local_ci_hub::event::parse_line;
use local_ci_hub::publish::{publish, retained_dir, spool, spooled, PublishConfig};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fixture git churn in parallel threads has been observed to lose
/// freshly created seed dirs on this host under load; serialize the
/// five end-to-end setups (still seconds in total). Temp bases also
/// carry a nanosecond uniquifier: gate boxes run in PID namespaces,
/// so process::id() collides across concurrent lanes sharing /tmp
/// (observed 2026-11-28: a foreign plugin process held our exact
/// temp dir name), and same-name fixtures deleted each other.
static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn temp_base(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "local-ci-hub-publish-{}-{}-{n}",
        tag,
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ))
}

fn git(dir: &Path, args: &[&str]) -> String {
    // Exactly one retry, only for the named transient ref-lock
    // contention ("couldn't set refs/..."), and logged. Nothing
    // else retries — a blanket retry can hide a real flake, and
    // non-idempotent commands (commit, push, clone) never retry.
    let idempotent = !matches!(args.first(), Some(&"commit" | &"push" | &"clone"));
    for attempt in 0..2 {
        let out = git_once(dir, args);
        if out.0 {
            return out.1;
        }
        let transient = out.1.contains("couldn't set 'refs/") || out.1.contains("cannot lock ref");
        if !(attempt == 0 && idempotent && transient) {
            panic!("{}", out.1);
        }
        eprintln!(
            "fixture git retry after named transient: git {args:?}: {}",
            out.1
        );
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

/// Locate the real git binary before any PATH shim is installed.
fn real_git() -> PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("git");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("git")
}

/// Write a `git` shim shell script under `base/shimbin` and return
/// that directory. `REAL` is the resolved real git; `body` runs
/// first and may exit early; control then execs the real git with
/// the original arguments. Every publisher git child has the
/// shape `git -C <repo> <cmd> ...`, so `$3` is the subcommand.
fn write_git_shim(base: &Path, body: &str) -> PathBuf {
    let dir = base.join("shimbin");
    std::fs::create_dir_all(&dir).unwrap();
    let script = format!(
        "#!/bin/sh\nREAL='{}'\n{body}\nexec \"$REAL\" \"$@\"\n",
        real_git().display()
    );
    let path = dir.join("git");
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

/// PATH with `shim_dir` first.
fn path_with_shim(shim_dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![shim_dir.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).expect("paths join")
}

/// Install a shim on this process's PATH (for in-process
/// `publish()` calls); restores PATH on drop. Callers hold
/// FIXTURE_LOCK, which serializes every test in this binary.
struct PathShim {
    old: Option<std::ffi::OsString>,
}

impl PathShim {
    fn install(base: &Path, body: &str) -> Self {
        let dir = write_git_shim(base, body);
        let old = std::env::var_os("PATH");
        // SAFETY: test-process env only, serialized by FIXTURE_LOCK,
        // restored on drop.
        unsafe { std::env::set_var("PATH", path_with_shim(&dir)) };
        Self { old }
    }
}

impl Drop for PathShim {
    fn drop(&mut self) {
        // SAFETY: see install().
        unsafe {
            match &self.old {
                Some(old) => std::env::set_var("PATH", old),
                None => std::env::remove_var("PATH"),
            }
        }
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

    // Another publisher commits a line into the same shard but
    // has NOT pushed yet: its push is injected between our fetch
    // and our push by the git shim below, so our first push meets
    // a genuine non-fast-forward rejection.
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
    // Deliberately no push here; the shim pushes it mid-publish.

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
    let marker = base.join("nff-injected");
    let shim_body = format!(
        "if [ \"$3\" = \"push\" ] && [ ! -e '{}' ]; then\n  touch '{}'\n  \"$REAL\" -C '{}' push -q origin main\nfi\n",
        marker.display(),
        marker.display(),
        seed.display()
    );
    let shim = PathShim::install(&base, &shim_body);
    let report = publish(&config).expect("re-merges and publishes");
    drop(shim);
    assert!(
        marker.is_file(),
        "the competing push was injected between our fetch and our push"
    );
    assert_eq!(
        report.attempts, 2,
        "the first push was rejected non-fast-forward and re-merged: {report:?}"
    );
    assert_eq!(report.published, 1);
    assert!(
        spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch drained after the re-merge"
    );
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
        // Wait-until-dir-exists: same-name fixtures from other PID
        // namespaces sharing /tmp have deleted just-created dirs.
        for _ in 0..100 {
            if dir.is_dir() {
                break;
            }
            std::fs::create_dir_all(dir).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(dir.is_dir(), "fixture dir never materialised");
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
    // Either one publishes both and the other re-merges onto it, or
    // both build the byte-identical commit in the same second
    // (same parent, tree, message, identity and timestamp), in
    // which case both pushes land the one commit and both report
    // it. The invariants are exactly-once on the remote and a
    // drained spool, not how the two reports split the count.
    let ra = ra.expect("publisher a succeeds");
    let rb = rb.expect("publisher b succeeds");
    assert!(
        ra.published == 2 || rb.published == 2,
        "at least one published both events: a={ra:?} b={rb:?}"
    );
    assert!(
        spooled(&spool_dir).expect("spool reads").is_empty(),
        "both batches drained"
    );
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
fn spool_batch_left_after_landed_push_republishes_without_duplicates() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // The state a death between push and drain leaves behind:
    // publish once (drains to retained/), move the batch back to
    // the spool top level, publish again. (The kill itself is
    // covered by the CLI kill tests below.)
    let base = temp_base("replay");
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

#[test]
fn two_publishers_same_checkout_serialize() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // One checkout, one spool, two publisher threads: the checkout
    // flock serializes them; the second re-reads and finds the
    // events already published. Both drained, each line once.
    let base = temp_base("samecheck");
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
    let spool_dir = base.join("spool");
    let e1 = parse_line(&qualifying_line_named("e1", &"a".repeat(40))).expect("valid");
    let e2 = parse_line(&qualifying_line_named("e2", &"b".repeat(40))).expect("valid");
    spool(&spool_dir, std::slice::from_ref(&e1)).expect("spool 1");
    spool(&spool_dir, std::slice::from_ref(&e2)).expect("spool 2");
    let mk = || PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        // Hot-host backstop: the flock holder does real work for
        // an unbounded-by-test duration under gate load; this is
        // a test configuration, not a production default change.
        lock_wait: std::time::Duration::from_secs(600),
        ..Default::default()
    };
    let (ca, cb) = (mk(), mk());
    let ta = std::thread::spawn(move || publish(&ca));
    let tb = std::thread::spawn(move || publish(&cb));
    let ra = ta.join().expect("publisher a thread");
    let rb = tb.join().expect("publisher b thread");
    // The flock serializes the whole publish, so exactly one of
    // them publishes both events and the other then finds nothing
    // new to do. An Err from either fails here, never folds to 0.
    let ra = ra.expect("publisher a succeeds");
    let rb = rb.expect("publisher b succeeds");
    assert_eq!(ra.published + rb.published, 2, "a={ra:?} b={rb:?}");
    assert!(
        ra.published == 0 || rb.published == 0,
        "serialized: one did all the work: a={ra:?} b={rb:?}"
    );
    assert!(
        spooled(&spool_dir).expect("spool reads").is_empty(),
        "both batches drained"
    );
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
fn staged_blob_mismatch_refuses_and_unwedges_the_checkout() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A clean filter that rewrites staged bytes must refuse the
    // publish by name AND leave the checkout clean for the next run.
    let base = temp_base("staged");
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
    std::fs::write(
        checkout.join(".gitattributes"),
        "ledger/**/*.jsonl filter=mangle\n",
    )
    .unwrap();
    git(
        &checkout,
        &["config", "filter.mangle.clean", "sed s/pass/MANGLED/"],
    );
    git(&checkout, &["config", "filter.mangle.required", "true"]);
    git(&checkout, &["add", ".gitattributes"]);
    git(&checkout, &["commit", "-qm", "mangle filter"]);
    git(&checkout, &["push", "-q", "origin", "main"]);
    let event = parse_line(&qualifying_line(&"a".repeat(40))).expect("valid event");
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
    let refused = publish(&config).expect_err("filter rewrite must refuse");
    assert!(
        refused.to_string().contains("staged blob"),
        "named refusal: {refused}"
    );
    // The checkout was reset: the next publish attempt refuses for
    // the same reason, never as "not clean".
    let again = publish(&config).expect_err("still refuses, by the staged check");
    assert!(
        again.to_string().contains("staged blob"),
        "second refusal is the staged check, not a wedged checkout: {again}"
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn git_env_cannot_redirect_the_publish() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Neither GIT_DIR nor config injection may redirect the
    // publish: the decoy is a seeded clone of the real remote,
    // so an inherited url.insteadOf rewrite (via GIT_CONFIG_GLOBAL
    // or the numbered GIT_CONFIG pairs) would fetch, push, AND
    // prove ancestry against the decoy while the real remote
    // stayed empty — a false publication. Publish children clear
    // the whole GIT_* location/config family, so the push must
    // land on the real remote and the decoy must gain nothing.
    let base = temp_base("gitenv");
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
    let event = parse_line(&qualifying_line(&"a".repeat(40))).expect("valid event");
    let spool_dir = base.join("spool");
    spool(&spool_dir, std::slice::from_ref(&event)).expect("spools");
    let decoy = base.join("decoy.git");
    git(
        &base,
        &[
            "clone",
            "-q",
            "--bare",
            remote.to_str().unwrap(),
            decoy.to_str().unwrap(),
        ],
    );
    let injected = base.join("injected.gitconfig");
    std::fs::write(
        &injected,
        format!(
            "[url \"{}\"]\n\tinsteadOf = {}\n",
            decoy.display(),
            remote.display()
        ),
    )
    .unwrap();
    let config = PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer.clone()),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    let injections: Vec<(&str, String)> = vec![
        ("GIT_DIR", decoy.to_string_lossy().into_owned()),
        ("GIT_CONFIG_GLOBAL", injected.to_string_lossy().into_owned()),
        ("GIT_CONFIG_SYSTEM", injected.to_string_lossy().into_owned()),
        ("GIT_CONFIG_COUNT", "1".to_owned()),
        (
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", decoy.display()),
        ),
        ("GIT_CONFIG_VALUE_0", remote.to_string_lossy().into_owned()),
        (
            "GIT_CONFIG_PARAMETERS",
            format!("'url.{}.insteadOf={}'", decoy.display(), remote.display()),
        ),
        ("GIT_SSH_COMMAND", "/bin/false".to_owned()),
    ];
    let saved: Vec<(&str, Option<String>)> = injections
        .iter()
        .map(|(name, _)| (*name, std::env::var(name).ok()))
        .collect();
    // SAFETY: test-process env only, serialized by FIXTURE_LOCK,
    // every value restored immediately after the publish.
    for (name, value) in &injections {
        unsafe { std::env::set_var(name, value) };
    }
    let report = publish(&config);
    for (name, old) in &saved {
        unsafe {
            match old {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        };
    }
    let report = report.expect("publishes to its own remote despite injected git env");
    assert_eq!(report.published, 1);
    let (ok, shown) = remote_shard(&remote);
    assert!(
        ok && shown.lines().count() == 1,
        "the event landed on the real remote: {shown}"
    );
    let (decoy_has, _) = git_once(&decoy, &["show", "main:ledger/team-a/host-1/2026-11.jsonl"]);
    assert!(!decoy_has, "nothing landed in the decoy");
    let _ = std::fs::remove_dir_all(&base);
}

/// (base, remote, seed, publisher checkout, spool dir, config).
#[allow(clippy::type_complexity)]
fn publisher_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, PublishConfig) {
    let base = temp_base(tag);
    let _ = std::fs::remove_dir_all(&base);
    let (remote, seed, producer) = seeded_remote(&base);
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
    let spool_dir = base.join("spool");
    let config = PublishConfig {
        repo: checkout.clone(),
        spool_dir: spool_dir.clone(),
        source_root: Some(producer),
        identity_name: "fixture-bot".into(),
        identity_email: "bot@example.com".into(),
        ..Default::default()
    };
    (base, remote, seed, checkout, spool_dir, config)
}

fn spool_one(spool_dir: &Path, event_id: &str, commit: &str) {
    let event = parse_line(&qualifying_line_named(event_id, commit)).expect("valid event");
    spool(spool_dir, std::slice::from_ref(&event)).expect("spools");
}

fn remote_shard(remote: &Path) -> (bool, String) {
    git_once(remote, &["show", "main:ledger/team-a/host-1/2026-11.jsonl"])
}

#[test]
fn staged_blob_unreadable_refuses_and_unwedges_the_checkout() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A failing `git show :<shard>` must refuse by name (never
    // fall back to comparing in-memory text), keep the spool, and
    // leave the checkout clean so the next run can succeed.
    let (base, _remote, _seed, _checkout, spool_dir, config) = publisher_fixture("stagedshow");
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let shim = PathShim::install(
        &base,
        "if [ \"$3\" = \"show\" ]; then\n  case \"$4\" in\n    :*) echo \"fixture: staged blob unreadable\" >&2; exit 1;;\n  esac\nfi\n",
    );
    let refused = publish(&config).expect_err("unreadable staged blob must refuse");
    assert!(
        refused.to_string().contains("cannot read the staged blob"),
        "named refusal: {refused}"
    );
    let again = publish(&config).expect_err("still refuses, by the staged check");
    assert!(
        again.to_string().contains("cannot read the staged blob"),
        "second refusal is the staged check, not a wedged checkout: {again}"
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled"
    );
    drop(shim);
    let report = publish(&config).expect("publishes once the shim is gone");
    assert_eq!(report.published, 1);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn committed_blob_mismatch_refuses_and_unwedges_the_checkout() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Bytes that differ between the verified index and the commit
    // (here a shim forging `git show HEAD:<shard>`) must refuse
    // before the push, keep the spool, and discard the bad commit.
    let (base, remote, _seed, _checkout, spool_dir, config) = publisher_fixture("commitshow");
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let shim = PathShim::install(
        &base,
        "if [ \"$3\" = \"show\" ]; then\n  case \"$4\" in\n    HEAD:*) printf 'garbage\\n'; exit 0;;\n  esac\nfi\n",
    );
    let refused = publish(&config).expect_err("committed mismatch must refuse");
    assert!(
        refused.to_string().contains("committed blob"),
        "named refusal: {refused}"
    );
    let (landed, _) = remote_shard(&remote);
    assert!(!landed, "the bad commit never reached the remote");
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled"
    );
    drop(shim);
    let report = publish(&config).expect("publishes once the shim is gone");
    assert_eq!(report.published, 1);
    let (ok, shown) = remote_shard(&remote);
    assert!(ok, "shard landed: {shown}");
    assert_eq!(shown.lines().count(), 1, "exactly one copy: {shown}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn crlf_shard_survives_byte_exact_and_eol_attribute_refuses() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A published CRLF-terminated line is kept byte for byte when
    // a later event is appended. Once the repository declares an
    // eol attribute for the shards, staging would normalize that
    // line, so the staged-blob check refuses instead of letting
    // the append-only history be rewritten.
    let (base, remote, seed, _checkout, spool_dir, config) = publisher_fixture("crlf");
    let shard_rel = "ledger/team-a/host-1/2026-11.jsonl";
    let seeded = qualifying_line_named("e0", &"d".repeat(40));
    std::fs::create_dir_all(seed.join("ledger/team-a/host-1")).unwrap();
    std::fs::write(seed.join(shard_rel), format!("{seeded}\r\n")).unwrap();
    git(&seed, &["add", shard_rel]);
    git(&seed, &["commit", "-qm", "crlf shard line"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    // The publisher checkout predates this seed commit on purpose;
    // publish fetches it itself.
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let report = publish(&config).expect("appends after the CRLF line");
    assert_eq!(report.published, 1);
    let (ok, shown) = remote_shard(&remote);
    assert!(ok, "shard landed: {shown}");
    assert_eq!(shown.lines().count(), 2, "both lines: {shown}");
    assert!(
        shown.contains("\r\n"),
        "the seeded CRLF line is byte-exact, not normalized"
    );
    // The seed must sit on the publisher's new tip before adding
    // the attribute on top of it.
    git(&seed, &["fetch", "origin"]);
    git(&seed, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(
        seed.join(".gitattributes"),
        "ledger/**/*.jsonl text eol=lf\n",
    )
    .unwrap();
    git(&seed, &["add", ".gitattributes"]);
    git(&seed, &["commit", "-qm", "eol attribute"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    spool_one(&spool_dir, "e2", &"b".repeat(40));
    let refused = publish(&config).expect_err("eol normalization must refuse at staging");
    assert!(
        refused.to_string().contains("staged blob"),
        "named refusal: {refused}"
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled"
    );
    let (ok, shown) = remote_shard(&remote);
    assert!(ok && shown.lines().count() == 2 && shown.contains("\r\n"));
    let _ = std::fs::remove_dir_all(&base);
}

/// Deployment JSON for the CLI publish tests.
fn deployment_json(base: &Path, config: &PublishConfig, producer: &Path) -> PathBuf {
    let path = base.join("deployment.json");
    let text = serde_json::json!({
        "repo": producer.display().to_string(),
        "spool_dir": config.spool_dir.display().to_string(),
        "publish": {
            "checkout": config.repo.display().to_string(),
            "identity_name": "fixture-bot",
            "identity_email": "bot@example.com",
        },
    });
    std::fs::write(&path, text.to_string()).unwrap();
    path
}

/// Spawn `ledger publish` as its own process group so a test can
/// kill it (and any shim child) mid-flight.
fn spawn_publish_cli(config_path: &Path, shim_dir: Option<&Path>) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"));
    command.args([
        "--config",
        config_path.to_str().unwrap(),
        "ledger",
        "publish",
    ]);
    if let Some(dir) = shim_dir {
        command.env("PATH", path_with_shim(dir));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn().expect("publish CLI spawns")
}

fn wait_for_marker(path: &Path, what: &str) {
    // Wait on the condition (the shim proves the publish reached
    // the step), not on a progress budget: on a hot host the CLI
    // and its git children can take minutes to get there. The
    // generous deadline only distinguishes wedged from slow.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while !path.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what} at {}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn kill_process_group(child: &mut std::process::Child) {
    // `--` before the negative pgid, as in run_engine_e2e's
    // kill_group: procps kill delivers a bare `-<pgid>` but
    // reports the outcome backwards and silently, so the
    // bare form only ever worked here because nobody read
    // the status. Output stays captured for the same reason
    // the guard there captures it.
    let pid = child.id();
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .output();
    let _ = child.wait();
}

fn run_publish_cli(config_path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "ledger",
            "publish",
        ])
        .output()
        .expect("publish CLI runs")
}

#[test]
fn kill_between_commit_and_push_recovers_without_duplicates() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A real kill: the CLI runs as a child process; a git shim
    // parks its first push (the commit already exists in the
    // checkout), the test kills the whole process group, then a
    // fresh publish must land the event exactly once.
    let (base, remote, _seed, checkout, spool_dir, config) = publisher_fixture("killcommit");
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let producer = config.source_root.clone().expect("producer");
    let config_path = deployment_json(&base, &config, &producer);
    let at_push = base.join("at-push");
    let shim_dir = write_git_shim(
        &base,
        &format!(
            "if [ \"$3\" = \"push\" ] && [ ! -e '{}' ]; then\n  touch '{}'\n  sleep 300\nfi\n",
            at_push.display(),
            at_push.display()
        ),
    );
    let mut child = spawn_publish_cli(&config_path, Some(&shim_dir));
    wait_for_marker(&at_push, "the publish to reach its push");
    let subject = git(&checkout, &["log", "-1", "--format=%s"]);
    assert!(
        subject.contains("ledger: append 1 event(s)"),
        "the commit exists before the kill: {subject}"
    );
    kill_process_group(&mut child);
    let (landed, _) = remote_shard(&remote);
    assert!(!landed, "nothing reached the remote before the push");
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled across the kill"
    );
    let out = run_publish_cli(&config_path);
    assert!(
        out.status.success(),
        "recovery publish: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (ok, shown) = remote_shard(&remote);
    assert!(ok && shown.lines().count() == 1, "exactly once: {shown}");
    assert!(spooled(&spool_dir).expect("spool reads").is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn invalid_utf8_remote_line_is_preserved_byte_exact() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A published line holding invalid UTF-8 inside a string
    // value must survive a later append byte for byte: git blob
    // capture and the merge are byte paths, never a lossy decode
    // that would silently rewrite it to U+FFFD.
    let (base, remote, seed, _checkout, spool_dir, config) = publisher_fixture("utf8");
    let shard_rel = "ledger/team-a/host-1/2026-11.jsonl";
    let seeded_valid = qualifying_line_named("e0", &"d".repeat(40));
    let mut seeded = seeded_valid.into_bytes();
    let at = seeded
        .windows(8)
        .position(|w| w == b"\"run-1\",")
        .expect("seeded line shape")
        + 2;
    seeded[at] = 0xff;
    seeded.push(b'\n');
    std::fs::create_dir_all(seed.join("ledger/team-a/host-1")).unwrap();
    std::fs::write(seed.join(shard_rel), &seeded).unwrap();
    git(&seed, &["add", shard_rel]);
    git(&seed, &["commit", "-qm", "invalid utf8 line"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let report = publish(&config).expect("appends after the invalid-UTF8 line");
    assert_eq!(report.published, 1);
    let out = Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["show", "main:ledger/team-a/host-1/2026-11.jsonl"])
        .output()
        .expect("git runs");
    assert!(out.status.success());
    assert!(
        out.stdout.starts_with(&seeded),
        "the invalid-UTF8 line is a byte-exact prefix, never lossy-decoded"
    );
    assert_eq!(
        out.stdout.iter().filter(|b| **b == b'\n').count(),
        2,
        "both lines present"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn append_spools_before_a_dead_plugin_can_cost_the_batch() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // `ledger append` spools first: with the only store a wire
    // plugin that does not exist, the command refuses, but the
    // batch is already durable in the spool.
    let base = temp_base("spoolfirst");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let spool_dir = base.join("spool");
    let config_path = base.join("deployment.json");
    let text = serde_json::json!({
        "spool_dir": spool_dir.display().to_string(),
        "stores": [{
            "id": "wire-1", "role": "record", "kind": "wire",
            "command": ["/nonexistent/ci-hub-plugin"],
        }],
    });
    std::fs::write(&config_path, text.to_string()).unwrap();
    let lines_path = base.join("lines.jsonl");
    std::fs::write(
        &lines_path,
        format!("{}\n", qualifying_line(&"a".repeat(40))),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "ledger",
            "append",
            "--file",
            lines_path.to_str().unwrap(),
        ])
        .output()
        .expect("append CLI runs");
    assert_eq!(
        out.status.code(),
        Some(2),
        "dead plugin refuses: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "the batch was spooled before the plugin spawn failed"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn kill_between_push_and_proof_recovers_without_duplicates() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A real kill after the push landed but before the ancestry
    // proof fetch: the shim parks the first fetch that follows a
    // push, the test kills the CLI's process group, and a fresh
    // publish drains the spool without duplicating the line.
    let (base, remote, _seed, _checkout, spool_dir, config) = publisher_fixture("killproof");
    spool_one(&spool_dir, "e1", &"c".repeat(40));
    let producer = config.source_root.clone().expect("producer");
    let config_path = deployment_json(&base, &config, &producer);
    let pushed = base.join("pushed");
    let at_proof = base.join("at-proof");
    let shim_dir = write_git_shim(
        &base,
        &format!(
            "if [ \"$3\" = \"push\" ]; then touch '{}'; fi\nif [ \"$3\" = \"fetch\" ] && [ -e '{}' ] && [ ! -e '{}' ]; then\n  touch '{}'\n  sleep 300\nfi\n",
            pushed.display(),
            pushed.display(),
            at_proof.display(),
            at_proof.display()
        ),
    );
    let mut child = spawn_publish_cli(&config_path, Some(&shim_dir));
    wait_for_marker(&at_proof, "the publish to reach its proof fetch");
    kill_process_group(&mut child);
    let (landed, shown) = remote_shard(&remote);
    assert!(
        landed && shown.lines().count() == 1,
        "the push landed before the kill: {shown}"
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "no drain without the proof"
    );
    let out = run_publish_cli(&config_path);
    assert!(
        out.status.success(),
        "recovery publish: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("\"published\":0"),
        "recovery only proves and drains: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let (ok, shown) = remote_shard(&remote);
    assert!(ok && shown.lines().count() == 1, "exactly once: {shown}");
    assert!(spooled(&spool_dir).expect("spool reads").is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn huge_lock_wait_refuses_by_name() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // A programmatic lock wait that would overflow the deadline
    // refuses by name (never a panic) and keeps the spool.
    let (base, _remote, _seed, _checkout, spool_dir, mut config) = publisher_fixture("lockhuge");
    config.lock_wait = std::time::Duration::MAX;
    spool_one(&spool_dir, "e1", &"a".repeat(40));
    let refused = publish(&config).expect_err("overflowing lock wait must refuse");
    assert!(
        refused.to_string().contains("lock wait is too large"),
        "named refusal: {refused}"
    );
    assert!(
        !spooled(&spool_dir).expect("spool reads").is_empty(),
        "batch stays spooled"
    );
    let _ = std::fs::remove_dir_all(&base);
}
