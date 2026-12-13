use super::*;

const SECRET: &str = "SECRET-123456";

fn seed_history(fixture: &Fixture) -> PathBuf {
    let dir = fixture.root.join("registry/agents/worker");
    let processed = dir.join("queue/processed");
    fs::create_dir_all(&processed).unwrap();
    fs::write(
        processed.join("m1.json"),
        format!(
            r#"{{"text":"the {SECRET} and {SECRET} again","count":42,"{SECRET}":"key stays"}}"#
        ),
    )
    .unwrap();
    let events = dir.join("events");
    fs::create_dir_all(&events).unwrap();
    fs::write(
        events.join("e.jsonl"),
        format!("{{\"note\":\"a {SECRET} here\"}}\nnot json {SECRET}\n"),
    )
    .unwrap();
    dir
}

fn stop_worker(fixture: &Fixture) {
    let mut record = fixture.manager().load("worker").unwrap();
    record.lifecycle = "stopped".to_owned();
    fixture.manager().save(&record).unwrap();
}

#[test]
fn redact_rewrites_only_string_values_with_backups_and_audit() {
    let fixture = Fixture::new();
    fixture.start(None);
    seed_history(&fixture);
    stop_worker(&fixture);
    let dry = fixture
        .manager()
        .redact("worker", SECRET, false, true, false)
        .unwrap();
    assert_eq!(dry["total_matches"], 3);
    assert_eq!(dry["left_behind"]["unparseable_lines"], 1);
    assert!(!fixture.root.join("registry/backups").exists());
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 3);
    assert_eq!(result["clean"], false);
    let processed = fs::read_to_string(
        fixture
            .root
            .join("registry/agents/worker/queue/processed/m1.json"),
    )
    .unwrap();
    assert!(
        processed.contains("[redacted] and [redacted] again"),
        "{processed}"
    );
    let document: Value = serde_json::from_str(&processed).unwrap();
    assert_eq!(document["count"], 42);
    assert_eq!(document[SECRET], "key stays");
    // The key itself is reported left behind, not rewritten.
    assert_eq!(result["left_behind"]["keys"], 1);
    let audit =
        fs::read_to_string(fixture.root.join("registry/backups/redact-audit.jsonl")).unwrap();
    assert!(
        !audit.contains(SECRET),
        "audit must not hold the literal: {audit}"
    );
    assert_eq!(audit.lines().count(), 2, "started then completed: {audit}");
    let backup_dir = fixture
        .root
        .join("registry")
        .join(result["backup"].as_str().unwrap());
    assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);
}

#[test]
fn redact_refuses_events_while_running_and_short_literals() {
    let fixture = Fixture::new();
    fixture.start(None);
    seed_history(&fixture);
    // Running agent: the events rewrite is refused (blocker 1).
    assert!(fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .is_err());
    assert!(fixture
        .manager()
        .redact("worker", "short", false, true, false)
        .is_err());
    assert!(fixture
        .manager()
        .redact("worker", "running", false, true, false)
        .is_err());
}

#[test]
fn redact_refuses_mid_delivery_and_skips_archives_by_default() {
    let fixture = Fixture::new();
    fixture.start(None);
    let dir = seed_history(&fixture);
    stop_worker(&fixture);
    let archived = fixture
        .root
        .join("registry/archive/worker-1795-1234/queue/processed");
    fs::create_dir_all(&archived).unwrap();
    fs::write(
        archived.join("a.json"),
        format!(r#"{{"text":"{SECRET} archived"}}"#),
    )
    .unwrap();
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 3);
    assert!(fs::read_to_string(archived.join("a.json"))
        .unwrap()
        .contains(SECRET));
    let included = fixture
        .manager()
        .redact("worker", SECRET, true, false, false)
        .unwrap();
    assert_eq!(included["total_matches"], 1);
    let inflight = dir.join("queue/inflight");
    fs::create_dir_all(&inflight).unwrap();
    fs::write(inflight.join("x.json"), "{}").unwrap();
    assert!(fixture
        .manager()
        .redact("worker", SECRET, true, false, false)
        .is_err());
}

#[test]
fn redact_supports_a_retired_agent() {
    let fixture = Fixture::new();
    fixture.start(None);
    seed_history(&fixture);
    stop_worker(&fixture);
    // Retire by hand: move the agent directory into the archive.
    let archive = fixture.root.join("registry/archive/worker-1795-1234");
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::rename(fixture.root.join("registry/agents/worker"), &archive).unwrap();
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 3);
}

#[test]
fn redact_preserves_file_modes() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.start(None);
    let dir = seed_history(&fixture);
    stop_worker(&fixture);
    let events = dir.join("events/e.jsonl");
    let processed = dir.join("queue/processed/m1.json");
    fs::set_permissions(&events, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&processed, fs::Permissions::from_mode(0o640)).unwrap();
    fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(
        fs::metadata(&events).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&processed).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn redact_errors_mask_archived_token_paths() {
    // #2743 r6: an unreadable archived file must not print its
    // generation token in the refusal.
    let fixture = Fixture::new();
    fixture.start(None);
    seed_history(&fixture);
    stop_worker(&fixture);
    let token = "1796397645818201107-3660124";
    let archived = fixture
        .root
        .join(format!("registry/archive/worker-{token}/queue/processed"));
    fs::create_dir_all(&archived).unwrap();
    fs::write(archived.join("bad.json"), [0xff, 0xfe]).unwrap();
    let error = fixture
        .manager()
        .redact("worker", SECRET, true, true, false)
        .unwrap_err();
    assert!(error.to_string().contains("not valid UTF-8"), "{error}");
    assert!(error.to_string().contains(&token_marker(token)), "{error}");
    assert!(!error.to_string().contains(token), "{error}");
}

// #3040 redact-false-clean, mirroring the Python edition's cases.

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn archive_names() -> Vec<String> {
    vec![
        "worker-100-1".to_owned(),
        "worker-200-2".to_owned(),
        format!("worker-stale-{}", "a".repeat(64)),
        "worker-300-3-adopt-failed".to_owned(),
    ]
}

fn seed_archives(fixture: &Fixture) -> Vec<PathBuf> {
    archive_names()
        .iter()
        .map(|name| {
            put(
                &fixture
                    .root
                    .join(format!("registry/archive/{name}/queue/processed/a.json")),
                &format!(r#"{{"text":"{SECRET}"}}"#),
            )
        })
        .collect()
}

fn worker_dir(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry/agents/worker")
}

#[test]
fn redact_retired_scans_every_archive_form() {
    let fixture = Fixture::new();
    fixture.start(None);
    fs::remove_dir_all(worker_dir(&fixture)).unwrap();
    let files = seed_archives(&fixture);
    let stray = put(
        &fixture
            .root
            .join("registry/archive/worker-100/queue/processed/a.json"),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    let upper = put(
        &fixture.root.join(format!(
            "registry/archive/worker-stale-{}/queue/processed/a.json",
            "A".repeat(64)
        )),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    for include in [false, true] {
        for path in &files {
            fs::write(path, format!(r#"{{"text":"{SECRET}"}}"#)).unwrap();
        }
        let result = fixture
            .manager()
            .redact("worker", SECRET, include, false, false)
            .unwrap();
        assert_eq!(result["total_matches"], 4, "{result}");
        assert_eq!(result["clean"], true, "{result}");
        for path in &files {
            assert!(!fs::read_to_string(path).unwrap().contains(SECRET));
        }
    }
    assert!(fs::read_to_string(stray).unwrap().contains(SECRET));
    assert!(fs::read_to_string(upper).unwrap().contains(SECRET));
}

#[test]
fn redact_live_archives_are_opt_in_and_events_gate_only_the_live_log() {
    let fixture = Fixture::new();
    fixture.start(None);
    let files = seed_archives(&fixture);
    let live = put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    let manager = fixture.manager();
    assert_eq!(
        manager
            .redact("worker", SECRET, false, false, false)
            .unwrap()["total_matches"],
        1
    );
    for path in &files {
        assert!(fs::read_to_string(path).unwrap().contains(SECRET));
    }
    let archived_events = put(
        &fixture
            .root
            .join("registry/archive/worker-100-1/events/1.jsonl"),
        &format!("{{\"note\":\"{SECRET}\"}}\n"),
    );
    // The agent is running: archived events still clean.
    fs::write(&live, format!(r#"{{"text":"{SECRET}"}}"#)).unwrap();
    assert_eq!(
        manager
            .redact("worker", SECRET, true, false, false)
            .unwrap()["total_matches"],
        6
    );
    assert!(!fs::read_to_string(archived_events)
        .unwrap()
        .contains(SECRET));
    // Its own log refuses, and nothing in the run is written.
    let events = put(
        &worker_dir(&fixture).join("events/1.jsonl"),
        &format!("{{\"note\":\"{SECRET}\"}}\n"),
    );
    fs::write(&live, format!(r#"{{"text":"{SECRET}"}}"#)).unwrap();
    let before = (fs::read(&live).unwrap(), fs::read(&events).unwrap());
    assert!(manager
        .redact("worker", SECRET, true, false, false)
        .is_err());
    assert_eq!(
        (fs::read(&live).unwrap(), fs::read(&events).unwrap()),
        before
    );
}

#[test]
fn redact_corrupt_live_record_never_cleans_an_archive() {
    let fixture = Fixture::new();
    fixture.start(None);
    let live = put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    let archived = seed_archives(&fixture).remove(0);
    fs::write(worker_dir(&fixture).join("agent.json"), "{").unwrap();
    assert!(fixture
        .manager()
        .redact("worker", SECRET, true, false, false)
        .is_err());
    assert!(fs::read_to_string(live).unwrap().contains(SECRET));
    assert!(fs::read_to_string(archived).unwrap().contains(SECRET));
    assert!(!fixture.root.join("registry/backups").exists());
}

#[test]
fn redact_alias_searches_the_agents_own_archives() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "renamed", Some("14d"))
        .unwrap();
    put(
        &fixture
            .root
            .join("registry/archive/renamed-100-1/queue/processed/a.json"),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    let dry = fixture
        .manager()
        .redact("worker", SECRET, true, true, false)
        .unwrap();
    assert_eq!(dry["name"], "renamed", "{dry}");
    assert_eq!(dry["total_matches"], 1, "{dry}");
}

#[test]
fn redact_secret_name_and_identifier_are_left_behind_never_printed() {
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let original = format!(r#"{{"id":"{SECRET}","text":"{SECRET}"}}"#);
    let path = put(
        &worker_dir(&fixture).join(format!("queue/processed/{SECRET}.json")),
        &original,
    );
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 1, "{result}");
    assert_eq!(result["clean"], false, "{result}");
    assert_eq!(result["left_behind"]["names"], 2, "{result}");
    let document: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(document["id"], SECRET);
    assert_eq!(document["text"], "[redacted]");
    assert!(!result["files"].to_string().contains(SECRET), "{result}");
    let audit =
        fs::read_to_string(fixture.root.join("registry/backups/redact-audit.jsonl")).unwrap();
    assert!(!audit.contains(SECRET), "{audit}");
    let backup_dir = fixture
        .root
        .join("registry")
        .join(result["backup"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(backup_dir.join("0000.bak")).unwrap(),
        original
    );
}

#[test]
fn redact_token_archive_and_clean_content_secret_name() {
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let token = "1796397645818201107-3660124";
    put(
        &fixture.root.join(format!(
            "registry/archive/worker-{token}/queue/processed/a.json"
        )),
        &format!(r#"{{"text":"{token}"}}"#),
    );
    let result = fixture
        .manager()
        .redact("worker", token, true, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 1, "{result}");
    assert_eq!(result["clean"], false, "{result}");
    assert_eq!(result["left_behind"]["names"], 1, "{result}");
    assert!(!result["files"].to_string().contains(token), "{result}");
    assert!(
        !fs::read_to_string(fixture.root.join("registry/backups/redact-audit.jsonl"))
            .unwrap()
            .contains(token)
    );

    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    put(
        &worker_dir(&fixture).join(format!("queue/processed/{SECRET}.json")),
        r#"{"text":"clean"}"#,
    );
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 0, "{result}");
    assert_eq!(result["clean"], false, "{result}");
    assert_eq!(result["left_behind"]["names"], 1, "{result}");
    assert!(!fixture.root.join("registry/backups").exists());
}

#[test]
fn redact_rewrites_tokens_and_keeps_every_other_byte() {
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    // A shadowed duplicate, an escaped literal, a big number, order,
    // whitespace, an untouched escape and no final newline.
    let processed = put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &format!(
            r#"{{ "text" : "{SECRET}", "text":"clean", "escaped":"\u0053ECRET-123456", "n":123456789012345678901234567890, "f":1.2300e+10, "e":"\u00e9" }}"#
        ),
    );
    let events = put(
        &worker_dir(&fixture).join("events/1.jsonl"),
        &format!("{{\"a\":\"{SECRET}\",\"a\":\"x\"}}\n{{\"b\":1}}"),
    );
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 3, "{result}");
    assert_eq!(result["clean"], true, "{result}");
    assert_eq!(
        fs::read_to_string(processed).unwrap(),
        r#"{ "text" : "[redacted]", "text":"clean", "escaped":"[redacted]", "n":123456789012345678901234567890, "f":1.2300e+10, "e":"\u00e9" }"#
    );
    assert_eq!(
        fs::read_to_string(events).unwrap(),
        "{\"a\":\"[redacted]\",\"a\":\"x\"}\n{\"b\":1}"
    );
}

#[test]
fn redact_boundary_ids_keys_and_unparseable_lines() {
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let path = put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        r#"{"text":"redacted]abcdabcd"}"#,
    );
    let result = fixture
        .manager()
        .redact("worker", "redacted]abcd", false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 2, "{result}");
    let document: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(document["text"], "[[redacted]");

    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let path = put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &format!(
            r#"{{"id":"{SECRET}","\u0069d":"{SECRET}","nested":{{"id":"{SECRET}"}},"list":[{{"id":"{SECRET}"}}],"{SECRET}":"key"}}"#
        ),
    );
    let events = put(
        &worker_dir(&fixture).join("events/1.jsonl"),
        &format!("{{\"x\":NaN,\"t\":\"{SECRET}\"}}\nnot json {SECRET}\n"),
    );
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 2, "{result}");
    assert_eq!(result["clean"], false, "{result}");
    assert_eq!(result["left_behind"]["keys"], 1, "{result}");
    assert_eq!(result["left_behind"]["unparseable_lines"], 2, "{result}");
    assert_eq!(result["left_behind"]["names"], 2, "{result}");
    // The key, preserved ids and unparseable lines account for every
    // raw occurrence between them: none is counted twice as raw.
    assert_eq!(result["left_behind"]["raw"], 0, "{result}");
    assert_eq!(fs::read_to_string(path).unwrap().matches(SECRET).count(), 3);
    assert_eq!(
        fs::read_to_string(events).unwrap().matches(SECRET).count(),
        2
    );
}

#[test]
fn redact_number_grammar_is_one_plain_ascii_decimal() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    for literal in [
        "123456789012",
        "-12345678901",
        "+12345678901",
        "12345678901.",
        ".12345678901",
        "1.000000000e10",
        "1234567890e-5",
        "x[redacted]x",
    ] {
        assert!(
            manager
                .redact("worker", literal, false, true, false)
                .is_err(),
            "{literal}"
        );
    }
    for literal in [
        "1_000_000_000",
        " 1234567890 ",
        "１２３４５６７８９０１２",
        "NaNNaNNaNNaN",
        "Infinity1234",
        "0x1234567890",
        "12345678901a",
    ] {
        assert_eq!(
            manager
                .redact("worker", literal, false, true, false)
                .unwrap()["total_matches"],
            0,
            "{literal}"
        );
    }
}

#[test]
fn redact_refuses_wrong_shapes_with_bytes_alone() {
    use std::os::unix::fs::PermissionsExt;
    // A processed file where its directory belongs.
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let _ = fs::remove_dir_all(worker_dir(&fixture).join("queue"));
    let planted = put(&worker_dir(&fixture).join("queue/processed"), SECRET);
    assert!(fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .is_err());
    assert_eq!(fs::read_to_string(planted).unwrap(), SECRET);

    // Directory, pipe, link and hard-link targets.
    for tag in ["dir", "pipe", "link", "hard"] {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        let outside = put(
            &fixture.root.join("outside.json"),
            &format!(r#"{{"text":"{SECRET}"}}"#),
        );
        let target = worker_dir(&fixture).join("queue/processed/x.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        match tag {
            "dir" => fs::create_dir(&target).unwrap(),
            "pipe" => {
                let name = CString::new(target.as_os_str().as_encoded_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            "link" => std::os::unix::fs::symlink(&outside, &target).unwrap(),
            _ => fs::hard_link(&outside, &target).unwrap(),
        }
        assert!(
            fixture
                .manager()
                .redact("worker", SECRET, false, false, false)
                .is_err(),
            "{tag}"
        );
        assert!(fs::read_to_string(&outside).unwrap().contains(SECRET));
        assert!(!fixture.root.join("registry/backups").exists(), "{tag}");
    }

    // A matching archive that is a file, and an archive root that is one.
    for relative in ["registry/archive/worker-100-1", "registry/archive"] {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        put(&fixture.root.join(relative), SECRET);
        assert!(fixture
            .manager()
            .redact("worker", SECRET, true, false, false)
            .is_err());
    }

    if unsafe { libc::geteuid() } != 0 {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        let inflight = worker_dir(&fixture).join("queue/inflight");
        fs::create_dir_all(&inflight).unwrap();
        fs::set_permissions(&inflight, fs::Permissions::from_mode(0o000)).unwrap();
        let refused = fixture
            .manager()
            .redact("worker", SECRET, false, false, false)
            .is_err();
        fs::set_permissions(&inflight, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(refused);
    }
}

#[test]
fn redact_backups_and_audit_are_private() {
    use std::os::unix::fs::PermissionsExt;
    // An audit link and pipe, and a linked backups root, refuse first.
    for tag in ["audit-link", "audit-pipe", "backups-link"] {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        let path = put(
            &worker_dir(&fixture).join("queue/processed/m.json"),
            &format!(r#"{{"text":"{SECRET}"}}"#),
        );
        let outside = fixture.root.join("outside");
        if tag == "backups-link" {
            fs::create_dir(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, fixture.root.join("registry/backups")).unwrap();
        } else {
            let root = fixture.root.join("registry/backups");
            fs::create_dir(&root).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            if tag == "audit-link" {
                fs::write(&outside, "old\n").unwrap();
                std::os::unix::fs::symlink(&outside, root.join("redact-audit.jsonl")).unwrap();
            } else {
                let name = CString::new(
                    root.join("redact-audit.jsonl")
                        .as_os_str()
                        .as_encoded_bytes(),
                )
                .unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
        }
        assert!(
            fixture
                .manager()
                .redact("worker", SECRET, false, false, false)
                .is_err(),
            "{tag}"
        );
        assert!(fs::read_to_string(&path).unwrap().contains(SECRET), "{tag}");
        if tag == "audit-link" {
            assert_eq!(fs::read_to_string(&outside).unwrap(), "old\n");
        }
    }

    // A loose root and audit tighten; backups are the planned bytes.
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    let original = format!(r#"{{ "text" : "{SECRET}" }}"#);
    put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &original,
    );
    let root = fixture.root.join("registry/backups");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let audit = put(&root.join("redact-audit.jsonl"), "old\n");
    fs::set_permissions(&audit, fs::Permissions::from_mode(0o644)).unwrap();
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&audit).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let backup_dir = fixture
        .root
        .join("registry")
        .join(result["backup"].as_str().unwrap());
    assert_eq!(
        fs::metadata(&backup_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::read_to_string(backup_dir.join("0000.bak")).unwrap(),
        original
    );
}

// #3040 cold review: raw occurrences, pending journals, quiet alias.

/// Drop whatever history a start left, so a generic literal (twelve
/// spaces, the agent's own name) counts only the seeded target.
fn clear_history(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join("queue/processed"));
    let _ = fs::remove_dir_all(dir.join("events"));
}

fn only_target(fixture: &Fixture, processed: bool, content: &str) -> PathBuf {
    clear_history(&worker_dir(fixture));
    put(
        &worker_dir(fixture).join(if processed {
            "queue/processed/m.json"
        } else {
            "events/1.jsonl"
        }),
        content,
    )
}

#[test]
fn redact_raw_literal_outside_or_across_tokens_is_never_clean() {
    // A quoted token copied from JSON, a number and its punctuation,
    // whitespace, a token boundary, and keywords: no decoded string
    // holds any of these, yet each stands raw in a scanned file.
    let cases: Vec<(String, String)> = vec![
        (
            r#""abcdefghij""#.to_owned(),
            r#"{"x":"abcdefghij"}"#.to_owned(),
        ),
        (
            "12345678901,".to_owned(),
            r#"{"x":12345678901,"y":1}"#.to_owned(),
        ),
        (" ".repeat(12), format!(r#"{{"x":{}1}}"#, " ".repeat(12))),
        (
            r#"abcdefghij":"#.to_owned(),
            r#"{"abcdefghij":1}"#.to_owned(),
        ),
        ("true,false,n".to_owned(), "[true,false,null]".to_owned()),
    ];
    for (literal, content) in cases {
        for processed in [true, false] {
            let fixture = Fixture::new();
            fixture.start(None);
            stop_worker(&fixture);
            let path = only_target(&fixture, processed, &content);
            for dry in [true, false] {
                let result = fixture
                    .manager()
                    .redact("worker", &literal, false, dry, false)
                    .unwrap();
                let case = format!("{literal:?} processed={processed} dry={dry}: {result}");
                assert_eq!(result["total_matches"], 0, "{case}");
                assert_eq!(result["left_behind"]["raw"], 1, "{case}");
                assert_eq!(result["clean"], false, "{case}");
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert!(!fixture.root.join("registry/backups").exists());
        }
    }
}

#[test]
fn redact_literal_recreated_across_a_reencoded_boundary_counts_raw() {
    // The value is the literal, so it rewrites; `[redacted]` beside
    // the standing `,"y":1` spells the literal again in the final
    // text, which no per-value fixpoint can see.
    let literal = r#"cted]","y":1"#;
    for processed in [true, false] {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        let path = only_target(&fixture, processed, r#"{"x":"cted]\",\"y\":1","y":1}"#);
        for dry in [true, false] {
            let result = fixture
                .manager()
                .redact("worker", literal, false, dry, false)
                .unwrap();
            assert_eq!(result["total_matches"], 1, "dry={dry}: {result}");
            assert_eq!(result["left_behind"]["raw"], 1, "dry={dry}: {result}");
            assert_eq!(result["clean"], false, "dry={dry}: {result}");
        }
        let final_text = fs::read_to_string(&path).unwrap();
        assert_eq!(final_text, r#"{"x":"[redacted]","y":1}"#);
        assert!(final_text.contains(literal), "{final_text}");
    }
}

#[test]
fn redact_escaped_keys_stay_counted_without_raw_spans() {
    // An escaped key has no raw span; the second case also stands the
    // literal raw in the same key (an escape spelling it), which a
    // total-minus-count accounting would lose. Then an ordinary
    // multibyte key, whose span is the literal, and a surrogate pair.
    let cases: [(&str, &str, u64); 4] = [
        ("abcdefghijkl", r#"{"\u0061bcdefghijkl":1}"#, 0),
        (r"ab\ncdefghij", r#"{"ab\\ncdefghij ab\ncdefghij":1}"#, 1),
        ("ébcdefghijkl", r#"{"ébcdefghijkl":1}"#, 0),
        ("😀bcdefghijkl", r#"{"\ud83d\ude00bcdefghijkl":1}"#, 0),
    ];
    for (literal, content, raw) in cases {
        let fixture = Fixture::new();
        fixture.start(None);
        stop_worker(&fixture);
        let path = only_target(&fixture, true, content);
        let result = fixture
            .manager()
            .redact("worker", literal, false, false, false)
            .unwrap();
        assert_eq!(result["total_matches"], 0, "{literal:?}: {result}");
        assert_eq!(result["left_behind"]["keys"], 1, "{literal:?}: {result}");
        assert_eq!(result["left_behind"]["raw"], raw, "{literal:?}: {result}");
        assert_eq!(result["clean"], false, "{literal:?}: {result}");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
}

#[test]
fn redact_pending_rename_or_revive_never_falls_back_to_archives() {
    // A rename that crashed after the directory move: the old name is
    // record-absent, its old archive is clean, and the real history
    // stands under the new name beside a live journal.
    let fixture = Fixture::new();
    fixture.start(None);
    let history = format!(r#"{{"text":"{SECRET}"}}"#);
    put(
        &worker_dir(&fixture).join("queue/processed/m.json"),
        &history,
    );
    fs::rename(
        worker_dir(&fixture),
        fixture.root.join("registry/agents/renamed"),
    )
    .unwrap();
    let renamed = fixture
        .root
        .join("registry/agents/renamed/queue/processed/m.json");
    let archive = put(
        &fixture
            .root
            .join("registry/archive/worker-100-1/queue/processed/a.json"),
        r#"{"text":"clean"}"#,
    );
    let token = "0123456789abcdef0123456789abcdef";
    let document = json!({
        "schema": "agentctl-rename/v1",
        "token": token,
        "old": "worker",
        "new": "renamed",
        "adapter": "herdr",
        "pane_id": "w1:p1",
        "tab_id": "w1:t1",
        "terminal_id": null,
        "workspace_id": "w1",
        "journal_id": "0123456789abcdef0123456789abcdef",
        "started_at": 1_760_000_000.25,
    });
    let journal = RenameJournal::parse(
        &document,
        &PathBuf::from(format!("/registry/.renames/{token}.json")),
    )
    .unwrap();
    fixture.manager().write_rename_journal(&journal).unwrap();
    let error = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap_err();
    assert!(error.to_string().contains("incomplete"), "{error}");
    assert_eq!(fs::read_to_string(&renamed).unwrap(), history);
    assert_eq!(fs::read_to_string(&archive).unwrap(), r#"{"text":"clean"}"#);
    assert!(!fixture.root.join("registry/backups").exists());

    // A pending revive reserves an absent name the same way.
    let fixture = Fixture::new();
    fixture.start(None);
    fs::remove_dir_all(worker_dir(&fixture)).unwrap();
    let archive = put(
        &fixture
            .root
            .join("registry/archive/worker-100-1/queue/processed/a.json"),
        &history,
    );
    let directory = fixture.root.join("registry/.revives");
    agent::create_private_directory(&directory, "test pending revive", false, false).unwrap();
    agent::atomic_json(
        &directory.join(format!("{token}.json")),
        &json!({
            "schema": "agentctl-revive/v1",
            "name": "worker",
            "old_token": token,
            "new_token": "new-generation",
            "phase": "launching",
            "started_at": 0.0,
            "old_directory_device": 1,
            "old_directory_inode": 2,
            "new_directory_device": 1,
            "new_directory_inode": 3,
            "old_record_sha256": "0".repeat(64),
            "stopped_record_sha256": "0".repeat(64),
            "ready_record_sha256": null,
            "proof": {
                "kind": "missing",
                "pane_id": "w1:p1",
                "tab_id": "w1:t1",
                "workspace_id": "w1",
                "cwd": fixture.root.display().to_string(),
                "terminal_id": null,
                "reported_agent": null,
                "reported_session_agent": null,
                "reported_session_value": null,
                "shell": null,
                "shell_executable": null,
            },
        }),
    )
    .unwrap();
    let error = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap_err();
    assert!(error.to_string().contains("incomplete"), "{error}");
    assert_eq!(fs::read_to_string(&archive).unwrap(), history);
    assert!(!fixture.root.join("registry/backups").exists());
}

#[test]
fn redact_alias_literal_is_never_noted_or_printed() {
    // The literal is the kept old name itself. `note_alias` is the
    // only alias printer and recorder, so a fresh manager whose
    // `alias_use()` stays `None` printed no note and gives the CLI no
    // alias row to add.
    let fixture = Fixture::new();
    let literal = "secret-123456";
    fixture
        .manager()
        .start(
            literal,
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture
        .manager()
        .rename_keep_alias(literal, "renamed", Some("14d"))
        .unwrap();
    let dir = fixture.root.join("registry/agents/renamed");
    clear_history(&dir);
    let path = put(
        &dir.join("queue/processed/m.json"),
        &format!(r#"{{"text":"{literal}"}}"#),
    );
    let manager = fixture.manager();
    let result = manager
        .redact(literal, literal, false, false, false)
        .unwrap();
    assert!(manager.alias_use().is_none());
    assert_eq!(result["name"], "renamed", "{result}");
    assert_eq!(result["total_matches"], 1, "{result}");
    assert_eq!(result["clean"], true, "{result}");
    assert!(!result.to_string().contains(literal), "{result}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        r#"{"text":"[redacted]"}"#
    );
}

#[test]
fn redact_rewrites_a_non_utf8_target_name() {
    use std::os::unix::ffi::OsStringExt as _;
    let fixture = Fixture::new();
    fixture.start(None);
    stop_worker(&fixture);
    clear_history(&worker_dir(&fixture));
    let path = put(
        &worker_dir(&fixture)
            .join("queue/processed")
            .join(std::ffi::OsString::from_vec(b"m-\xff.json".to_vec())),
        &format!(r#"{{"text":"{SECRET}"}}"#),
    );
    let result = fixture
        .manager()
        .redact("worker", SECRET, false, false, false)
        .unwrap();
    assert_eq!(result["total_matches"], 1, "{result}");
    assert_eq!(result["left_behind"]["raw"], 0, "{result}");
    assert_eq!(result["clean"], true, "{result}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        r#"{"text":"[redacted]"}"#
    );
}
