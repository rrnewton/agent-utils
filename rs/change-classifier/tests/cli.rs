//! The golden vectors, and `change-classify` end to end.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "change-classify-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn classify_bin(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_change-classify"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The sample policy from the vectors, written to a file.
fn sample_policy(dir: &Path) -> PathBuf {
    let vectors: Value = serde_json::from_str(change_classifier::VECTORS).unwrap();
    let path = dir.join("policy.json");
    std::fs::write(&path, vectors["policies"]["sample"].to_string()).unwrap();
    path
}

#[test]
fn the_shipped_vectors_all_pass() {
    let (checked, failures) = change_classifier::check_vectors(change_classifier::VECTORS).unwrap();
    assert!(failures.is_empty(), "{failures:#?}");
    assert!(checked >= 40, "only {checked} cases");
    let out = classify_bin(&["check-vectors"], Path::new("."));
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains(", 0 failed"));
}

#[test]
fn a_changed_expectation_fails_by_name() {
    let dir = temp("vectors");
    let tampered = change_classifier::VECTORS.replace(
        r#"{"pattern": "*.md", "path": "docs/x.md", "match": false"#,
        r#"{"pattern": "*.md", "path": "docs/x.md", "match": true"#,
    );
    assert_ne!(tampered, change_classifier::VECTORS);
    let file = dir.join("vectors.json");
    std::fs::write(&file, tampered).unwrap();
    let out = classify_bin(&["check-vectors", file.to_str().unwrap()], &dir);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(r#"FAIL glob "*.md" vs "docs/x.md""#),
        "{text}"
    );
}

#[test]
fn glob_answers_with_its_exit_status() {
    let here = Path::new(".");
    assert!(classify_bin(&["glob", "docs/**", "docs/a/b.md"], here)
        .status
        .success());
    assert_eq!(
        classify_bin(&["glob", "*.md", "docs/x.md"], here)
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn classify_reads_a_change_from_git_and_counts_renames_at_both_ends() {
    let dir = temp("git");
    let policy = sample_policy(&dir);
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("core/src")).unwrap();
    std::fs::write(repo.join("core/src/old.rs"), "fn old() {}\n".repeat(20)).unwrap();
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["checkout", "-q", "-b", "change"]);
    std::fs::create_dir_all(repo.join("engine-fast/src")).unwrap();
    git(&repo, &["mv", "core/src/old.rs", "engine-fast/src/new.rs"]);
    git(&repo, &["commit", "-q", "-m", "move"]);
    let out = classify_bin(
        &[
            "classify",
            "--policy",
            policy.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--base",
            "main",
            "--head",
            "change",
            "--json",
        ],
        &dir,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got["verdict"], "selective", "{got}");
    assert_eq!(
        got["components"],
        serde_json::json!(["backend:fast", "core"])
    );
    let paths: Vec<&str> = got["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["core/src/old.rs", "engine-fast/src/new.rs"]);
}

#[test]
fn classify_reads_paths_from_arguments_or_standard_input() {
    let dir = temp("paths");
    let policy = sample_policy(&dir);
    let out = classify_bin(
        &[
            "classify",
            "--policy",
            policy.to_str().unwrap(),
            "--paths",
            "docs/a.md",
            "README.md",
        ],
        &dir,
    );
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("skip\n"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_change-classify"))
        .args([
            "classify",
            "--policy",
            policy.to_str().unwrap(),
            "--paths",
            "-",
            "--json",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"M\tcli/src/main.rs\nA\tscripts/new.sh\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let got: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got["verdict"], "full");
    assert_eq!(got["unknown"], serde_json::json!(["scripts/new.sh"]));
    // A bare path is a path whatever letter it starts with: `Cargo.lock` is not a copy status,
    // and dropping it would select only the command-line tests.
    let mut child = Command::new(env!("CARGO_BIN_EXE_change-classify"))
        .args([
            "classify",
            "--policy",
            policy.to_str().unwrap(),
            "--paths",
            "-",
            "--json",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Cargo.lock\ncli/src/main.rs\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let got: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got["verdict"], "full", "{got}");
    assert!(
        got["reasons"]
            .to_string()
            .contains("Cargo.lock → force_full"),
        "{got}"
    );
    // No paths at all is a usage error, not a verdict.
    let out = classify_bin(&["classify", "--policy", policy.to_str().unwrap()], &dir);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn known_nodes_refuse_a_stale_rule_and_otherwise_change_nothing() {
    let dir = temp("known");
    let policy = sample_policy(&dir);
    let policy = policy.to_str().unwrap();
    let all = dir.join("all.json");
    std::fs::write(
        &all,
        r#"["build.workspace", "test.core", "lint.fmt", "lint.clippy", "test.cli"]"#,
    )
    .unwrap();
    let stale = dir.join("stale.txt");
    std::fs::write(
        &stale,
        "# current nodes\ntest.core\n\nbuild.workspace\nlint.fmt\n",
    )
    .unwrap();
    let args = [
        "classify",
        "--policy",
        policy,
        "--json",
        "--paths",
        "core/src/a.rs",
    ];

    // Every named node known: the same classification as without the list.
    let plain = classify_bin(&args, &dir);
    let mut with_all = args.to_vec();
    with_all.extend(["--known-nodes", all.to_str().unwrap()]);
    let checked = classify_bin(&with_all, &dir);
    assert!(plain.status.success() && checked.status.success());
    assert_eq!(plain.stdout, checked.stdout);

    // A node the list lacks: refused, naming the node and the rule; nothing trimmed.
    let mut with_stale = args.to_vec();
    with_stale.extend(["--known-nodes", stale.to_str().unwrap()]);
    let out = classify_bin(&with_stale, &dir);
    assert_eq!(out.status.code(), Some(3));
    let got: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        got,
        serde_json::json!({"refused": "unknown-nodes",
            "unknown_nodes": [{"node": "lint.clippy", "rule": "footprint 0 (core)"}]})
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("`lint.clippy` (named by footprint 0 (core))"),
        "{stderr}"
    );
    let text = classify_bin(
        &[
            "classify",
            "--policy",
            policy,
            "--known-nodes",
            stale.to_str().unwrap(),
            "--paths",
            "core/src/a.rs",
        ],
        &dir,
    );
    assert_eq!(text.status.code(), Some(3));
    assert!(text.stdout.is_empty());

    // An unreadable or malformed list is an error, not a verdict.
    let bad = dir.join("bad.json");
    std::fs::write(&bad, r#"["test.core", 7]"#).unwrap();
    let mut with_bad = args.to_vec();
    with_bad.extend(["--known-nodes", bad.to_str().unwrap()]);
    let out = classify_bin(&with_bad, &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a JSON array of strings"));
}

#[test]
fn a_changed_refusal_expectation_fails_by_name() {
    let dir = temp("refusal-vectors");
    let tampered = change_classifier::VECTORS.replace(
        r#""expect": {"refused": [{"node": "e2e.fast", "rule": "backend rule fast"}]}"#,
        r#""expect": {"refused": [{"node": "e2e.fast", "rule": "footprint 9 (x)"}]}"#,
    );
    assert_ne!(tampered, change_classifier::VECTORS);
    let file = dir.join("vectors.json");
    std::fs::write(&file, tampered).unwrap();
    let out = classify_bin(&["check-vectors", file.to_str().unwrap()], &dir);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("FAIL known nodes: a backend rule's extra node is refused"),
        "{text}"
    );
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

/// Standard output as the one JSON document it has to be, or a loud failure.
fn document(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

/// An exit-status-2 failure under `--json`: exact keys, and a needle only the
/// real refusal names, checked in the document and on standard error alike.
fn error_document(out: &Output, needle: &str) -> Value {
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = document(out);
    assert_eq!(
        keys(&value),
        BTreeSet::from(["schema", "command", "error", "exit_code"])
    );
    assert_eq!(value["schema"], "change-classify-error/v1");
    assert_eq!(value["exit_code"], 2);
    assert!(
        value["error"].as_str().unwrap().contains(needle),
        "the document should name {needle:?}: {value}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(needle),
        "stderr should name {needle:?} too: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    value
}

fn stdin_bin(args: &[&str], cwd: &Path, input: &[u8]) -> Output {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_change-classify"))
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

/// Every `--flag` a text names, so help and the guides can be held to the parser.
fn flags(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut found = BTreeSet::new();
    let mut index = 0;
    while index + 2 < bytes.len() {
        if bytes[index] == b'-' && bytes[index + 1] == b'-' && bytes[index + 2].is_ascii_lowercase()
        {
            let mut end = index + 2;
            while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'-') {
                end += 1;
            }
            while bytes[end - 1] == b'-' {
                end -= 1;
            }
            found.insert(text[index..end].to_owned());
            index = end;
        } else {
            index += 1;
        }
    }
    found
}

/// Help wraps where the terminal says, so prose is judged on one line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn glob_and_vectors_answer_json_at_the_status_their_report_earns() {
    let dir = temp("json-reports");
    // The flag stands on either side of the command, and both spellings print
    // the same bytes. A glob that didn't match is a report at 1 rather than an
    // error envelope, because the caller asked a yes-or-no question.
    let before = classify_bin(&["--json", "glob", "docs/**", "docs/a/b.md"], &dir);
    let after = classify_bin(&["glob", "docs/**", "docs/a/b.md", "--json"], &dir);
    assert!(before.status.success() && after.status.success());
    assert_eq!(before.stdout, after.stdout);
    assert!(before.stderr.is_empty());
    assert_eq!(
        document(&before),
        serde_json::json!({"schema": "change-classify-glob/v1", "pattern": "docs/**",
            "path": "docs/a/b.md", "match": true})
    );
    let out = classify_bin(&["glob", "*.md", "docs/x.md", "--json"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    assert_eq!(
        document(&out),
        serde_json::json!({"schema": "change-classify-glob/v1", "pattern": "*.md",
            "path": "docs/x.md", "match": false})
    );
    // Text still prints nothing at all, and after `--` the flag is a pattern.
    for args in [
        vec!["glob", "docs/**", "docs/a/b.md"],
        vec!["glob", "*.md", "docs/x.md"],
        vec!["glob", "--", "--json", "--json"],
    ] {
        let out = classify_bin(&args, &dir);
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{args:?}");
    }
    assert!(classify_bin(&["glob", "--", "--json", "--json"], &dir)
        .status
        .success());

    let out = classify_bin(&["--json", "check-vectors"], &dir);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let got = document(&out);
    assert_eq!(
        keys(&got),
        BTreeSet::from(["schema", "checked", "failed", "failures"])
    );
    assert_eq!(got["schema"], "change-classify-vectors-check/v1");
    assert!(got["checked"].as_u64().unwrap() >= 40, "{got}");
    assert_eq!(got["failed"], 0);
    assert_eq!(got["failures"], serde_json::json!([]));

    // One tampered expectation: the failing case is the finding, so it rides
    // in the document at 1 instead of hiding behind an error shape.
    let tampered = change_classifier::VECTORS.replace(
        r#"{"pattern": "*.md", "path": "docs/x.md", "match": false"#,
        r#"{"pattern": "*.md", "path": "docs/x.md", "match": true"#,
    );
    assert_ne!(tampered, change_classifier::VECTORS);
    let file = dir.join("vectors.json");
    std::fs::write(&file, tampered).unwrap();
    let out = classify_bin(&["check-vectors", file.to_str().unwrap(), "--json"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let got = document(&out);
    assert_eq!(got["failed"], 1, "{got}");
    assert_eq!(
        got["checked"],
        document(&classify_bin(&["--json", "check-vectors"], &dir))["checked"]
    );
    assert_eq!(
        keys(&got["failures"][0]),
        BTreeSet::from(["case", "detail"])
    );
    assert!(
        got["failures"][0]["case"]
            .as_str()
            .unwrap()
            .contains(r#"glob "*.md" vs "docs/x.md""#),
        "{got}"
    );
    assert!(
        got["failures"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("expected match=true"),
        "{got}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn json_failures_are_one_document_and_plain_failures_stay_plain() {
    let dir = temp("json-failures");
    let policy = sample_policy(&dir);
    let p = policy.to_str().unwrap();
    let missing = dir.join("nope.json");
    let m = missing.to_str().unwrap();
    let future = dir.join("future.json");
    std::fs::write(&future, r#"{"version": 3}"#).unwrap();
    let future = future.to_str().unwrap().to_owned();
    let bad_nodes = dir.join("bad.json");
    std::fs::write(&bad_nodes, r#"["test.core", 7]"#).unwrap();
    let bad_nodes = bad_nodes.to_str().unwrap().to_owned();
    let not_vectors = dir.join("vectors.json");
    std::fs::write(&not_vectors, r#"{"schema": "something-else/v9"}"#).unwrap();
    let not_vectors = not_vectors.to_str().unwrap().to_owned();
    let d = dir.to_str().unwrap();

    // The failures the tool raises itself. The contradictory lines point at a
    // policy that doesn't exist, so their needle also proves the line was
    // judged before any file was read.
    for (args, command, needle) in [
        (
            vec!["--json", "classify", "--policy", m, "--paths", "a"],
            "classify",
            "cannot read",
        ),
        (
            vec!["classify", "--policy", &future, "--paths", "a", "--json"],
            "classify",
            "policy version 3",
        ),
        (
            vec![
                "classify",
                "--policy",
                p,
                "--known-nodes",
                &bad_nodes,
                "--paths",
                "core/src/a.rs",
                "--json",
            ],
            "classify",
            "not a JSON array of strings",
        ),
        (
            vec![
                "classify", "--policy", m, "--head", "HEAD", "--paths", "a", "--json",
            ],
            "classify",
            "--head goes with --base",
        ),
        (
            vec![
                "classify", "--policy", m, "--repo", d, "--paths", "a", "--json",
            ],
            "classify",
            "--repo goes with --base",
        ),
        (
            vec![
                "classify", "--policy", m, "--head", "X", "--repo", d, "--json",
            ],
            "classify",
            "--head and --repo go with --base",
        ),
        (
            vec!["classify", "--policy", m, "--paths", "-", "a.rs", "--json"],
            "classify",
            "must stand alone",
        ),
        (
            vec!["classify", "--policy", m, "--paths", "a.rs", "-", "--json"],
            "classify",
            "must stand alone",
        ),
        (
            vec!["classify", "--policy", m, "--json"],
            "classify",
            "give --base REV or --paths",
        ),
        (
            vec![
                "classify",
                "--policy",
                p,
                "--repo",
                d,
                "--base",
                "no-such-rev",
                "--json",
            ],
            "classify",
            "git diff no-such-rev...HEAD failed",
        ),
        (
            vec!["--json", "check-vectors", m],
            "check-vectors",
            "cannot read",
        ),
        (
            vec!["check-vectors", &not_vectors, "--json"],
            "check-vectors",
            "vectors schema must be",
        ),
        (
            vec!["--json", "quickstart"],
            "quickstart",
            "doesn't take --json",
        ),
        (
            vec!["userguide", "--json"],
            "userguide",
            "doesn't take --json",
        ),
    ] {
        let out = classify_bin(&args, &dir);
        let v = error_document(&out, needle);
        assert_eq!(v["command"], command, "{args:?}: {v}");
        if needle.contains("goes with")
            || needle.contains("go with")
            || needle.contains("stand alone")
        {
            assert!(
                !v["error"].as_str().unwrap().contains("cannot read"),
                "a contradictory line does no work: {v}"
            );
        }
    }

    // And the parser's own, in its own words. `--bogus` before `--json` is the
    // ordering that matters, since the parser stops at the unknown flag and
    // only a prescan of the whole line still sees the request behind it. The
    // misspelling never spells `--known-nodes`, so that needle can only come
    // from the parser's suggestion.
    for (args, command, needle) in [
        (
            vec!["classify", "--json", "--bogus"],
            Some("classify"),
            "--bogus",
        ),
        (
            vec!["classify", "--bogus", "--json"],
            Some("classify"),
            "--bogus",
        ),
        (
            vec!["classify", "--policy", p, "--known-node", "x", "--json"],
            Some("classify"),
            "--known-nodes",
        ),
        (
            vec!["classify", "--json", "--policy"],
            Some("classify"),
            "--policy",
        ),
        (
            vec!["classify", "--paths", "a", "--json"],
            Some("classify"),
            "--policy",
        ),
        (
            vec![
                "classify", "--policy", p, "--base", "A", "--paths", "a", "--json",
            ],
            Some("classify"),
            "--paths",
        ),
        (vec!["glob", "--json", "docs/**"], Some("glob"), "PATH"),
        (vec!["--json", "glob", "a", "b", "c"], Some("glob"), "c"),
        (
            vec!["check-vectors", "a", "b", "--json"],
            Some("check-vectors"),
            "b",
        ),
        (vec!["--bogus", "--json", "classify"], None, "--bogus"),
        (vec!["clasify", "--json"], None, "clasify"),
        (vec!["--json"], None, "change-classify"),
    ] {
        let out = classify_bin(&args, &dir);
        let v = error_document(&out, needle);
        match command {
            Some(name) => assert_eq!(v["command"], name, "{args:?}: {v}"),
            None => assert!(v["command"].is_null(), "{args:?}: {v}"),
        }
    }

    // Without the exact flag nothing changes: prose on stderr, stdout empty.
    // `--json=true` doesn't earn a document for the line it breaks, and after
    // `--` the word is a pattern or a file name that simply isn't there.
    for args in [
        vec![],
        vec!["--bogus"],
        vec!["--json=true", "glob", "a", "b"],
        vec!["classify", "--policy", m, "--paths", "a"],
        vec!["classify", "--policy", m, "--head", "HEAD", "--paths", "a"],
        vec!["classify", "--policy", m, "--paths", "-", "a"],
        vec!["glob", "--", "--json"],
        vec!["check-vectors", "--", "--json"],
        vec!["quickstart", "--bogus"],
    ] {
        let out = classify_bin(&args, &dir);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_classification_shape_does_not_move_and_the_flag_stands_either_side() {
    let dir = temp("json-shape");
    let policy = sample_policy(&dir);
    let p = policy.to_str().unwrap();

    // Consumers already read this object, so it gains no schema and no wrapper.
    let before = classify_bin(
        &[
            "--json",
            "classify",
            "--policy",
            p,
            "--paths",
            "core/src/a.rs",
        ],
        &dir,
    );
    let after = classify_bin(
        &[
            "classify",
            "--policy",
            p,
            "--paths",
            "core/src/a.rs",
            "--json",
        ],
        &dir,
    );
    assert!(before.status.success() && after.status.success());
    assert_eq!(before.stdout, after.stdout);
    assert!(before.stderr.is_empty());
    let got = document(&before);
    assert_eq!(
        keys(&got),
        BTreeSet::from([
            "verdict",
            "nodes",
            "e2e_all",
            "e2e_backends",
            "backend_rules",
            "backend_lanes",
            "components",
            "unknown",
            "paths",
            "reasons",
        ])
    );
    assert_eq!(got["verdict"], "selective");
    assert_eq!(
        keys(&got["paths"][0]),
        BTreeSet::from(["path", "class", "footprints"])
    );

    // An unknown path and an empty list are both verdicts at 0, not errors:
    // nothing to go on is an answer, and it's `full`.
    let out = classify_bin(
        &[
            "classify",
            "--policy",
            p,
            "--paths",
            "scripts/new.sh",
            "--json",
        ],
        &dir,
    );
    assert!(out.status.success());
    assert_eq!(document(&out)["verdict"], "full");
    let out = stdin_bin(
        &["classify", "--policy", p, "--paths", "-", "--json"],
        &dir,
        b"",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = document(&out);
    assert_eq!(got["verdict"], "full");
    assert_eq!(got["paths"], serde_json::json!([]));

    // A policy path that isn't UTF-8 still classifies, which is why the error
    // prescan reads `OsString`s rather than `args()`.
    use std::os::unix::ffi::OsStringExt;
    let odd = dir.join(OsString::from_vec(b"policy-\xff.json".to_vec()));
    std::fs::copy(&policy, &odd).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_change-classify"))
        .args(["--json", "classify", "--policy"])
        .arg(&odd)
        .args(["--paths", "docs/a.md"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(document(&out)["verdict"], "skip");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn help_the_parser_and_the_guides_agree() {
    let dir = temp("help");
    let text = |args: &[&str]| {
        let out = classify_bin(args, &dir);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let help = text(&["--help"]);
    let helps = [
        help.clone(),
        text(&["classify", "--help"]),
        text(&["glob", "--help"]),
        text(&["check-vectors", "--help"]),
        text(&["quickstart", "--help"]),
        text(&["userguide", "--help"]),
    ];
    let quickstart = text(&["quickstart"]);
    let guide = text(&["userguide"]);

    // The parser builds the help and the guides are links to the documented
    // files, so the remaining drift is a text naming a flag the parser doesn't
    // have, or missing one it does. The extras belong to `git diff` examples
    // and, in the quickstart, to the merge queue's own option.
    let parser: BTreeSet<String> = [
        "--base",
        "--head",
        "--help",
        "--json",
        "--known-nodes",
        "--paths",
        "--policy",
        "--repo",
        "--version",
    ]
    .iter()
    .map(|flag| (*flag).to_owned())
    .collect();
    let mut helped = parser.clone();
    helped.extend(["--name-only".to_owned(), "--name-status".to_owned()]);
    let named: BTreeSet<String> = helps.iter().flat_map(|h| flags(h)).collect();
    assert_eq!(named, helped, "{}", helps.join("\n"));
    let mut guided = parser.clone();
    guided.insert("--name-status".to_owned());
    assert_eq!(flags(&guide), guided, "{guide}");
    guided.insert("--classifier-policy".to_owned());
    assert!(flags(&quickstart).is_subset(&guided), "{quickstart}");

    // A command at the head of its own line, since a plain search would settle
    // for the prose that already names them.
    for command in [
        "classify",
        "glob",
        "check-vectors",
        "quickstart",
        "userguide",
        "help",
    ] {
        assert!(
            help.lines().any(|line| {
                let line = line.trim_start();
                line == command
                    || line
                        .strip_prefix(command)
                        .is_some_and(|rest| rest.starts_with(' '))
            }),
            "{command}: {help}"
        );
    }
    let flat = one_line(&help);
    for needle in [
        "no project to find",
        "no dry run",
        "adv",
        "change-classify-error/v1",
        "Exit status 0",
        "3, from `classify` alone",
    ] {
        assert!(flat.contains(needle), "{needle:?}: {help}");
    }
    assert!(
        one_line(&helps[1]).contains("must stand alone"),
        "{}",
        helps[1]
    );
    assert!(
        one_line(&helps[2]).contains("change-classify-glob/v1"),
        "{}",
        helps[2]
    );
    assert!(
        one_line(&helps[3]).contains("change-classify-vectors-check/v1"),
        "{}",
        helps[3]
    );
    for needle in [
        "change-classify-error/v1",
        "change-classify-glob/v1",
        "vectors-check/v1",
    ] {
        assert!(guide.contains(needle), "{needle}: {guide}");
    }
    assert!(classify_bin(&["help", "classify"], &dir).status.success());

    // Help and version aren't reports, so they stay text beside --json.
    for args in [vec!["--json", "--help"], vec!["--json", "--version"]] {
        let out = classify_bin(&args, &dir);
        assert!(out.status.success(), "{args:?}");
        assert!(
            serde_json::from_slice::<Value>(&out.stdout).is_err(),
            "{args:?}"
        );
        assert!(out.stderr.is_empty(), "{args:?}");
    }
    // A shape check only: an unstamped build says `commit unknown`, so this
    // can't show the recorded commit, which the provenance tests own.
    let version = text(&["--version"]);
    assert!(version.contains("commit "), "{version}");
    std::fs::remove_dir_all(&dir).unwrap();
}
