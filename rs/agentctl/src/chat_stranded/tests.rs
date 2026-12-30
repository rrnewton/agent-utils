//! Tests of `chat stranded` (#2809 chat-bridge-rename-strands-requests). Every fixture is a
//! directory tree under the test's temporary directory, and every time is a fixed number: no
//! test reads the clock or sleeps.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;

/// The fixed "now" of every test, Unix milliseconds.
const NOW: u64 = 1_800_000_000_000;
const MINUTE: u64 = 60_000;

static FIXTURE: AtomicUsize = AtomicUsize::new(0);

/// A fresh private directory for one test, removed (permissions restored first) on drop.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-stranded-{label}-{}-{}",
            std::process::id(),
            FIXTURE.fetch_add(1, Ordering::SeqCst)
        ));
        crate::agent::create_private_directory(&root, "test fixture", true, true)
            .expect("fixture root");
        Self { root }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn registry(&self) -> PathBuf {
        self.root.join("registry")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        set_tree_mode(&self.root, 0o700, 0o600);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn private_directory(path: &Path) {
    crate::agent::create_private_directory(path, "test directory", true, true)
        .expect("private directory");
}

fn write_json(path: &Path, value: &Value) {
    private_directory(path.parent().expect("parent"));
    std::fs::write(path, serde_json::to_vec_pretty(value).expect("encode")).expect("write");
}

fn key(seed: u8) -> String {
    format!("{seed:02x}").repeat(32)
}

/// A request record as the bridge writes one, with the fields this listing reads.
fn request(key: &str, phase: &str, admitted: u64, error: Option<&str>) -> Value {
    let mut value = json!({
        "version": 1,
        "key": key,
        "phase": phase,
        "message": {"thread_id": format!("thread-{}", &key[..4]), "text": "please look at the build"},
        "admitted_at_millis": admitted,
        "delivery_started_at_millis": admitted + 1_000,
        "delivery_message_id": format!("chat-{key}"),
        "message_number": 7,
    });
    if let Some(error) = error {
        value["delivery_error"] = json!(error);
    }
    value
}

fn bound(mut value: Value, agent: &str, token: &str) -> Value {
    value["target_agent"] = json!(agent);
    value["target_token"] = json!(token);
    value
}

fn agent(registry: &Path, name: &str, token: &str, extra: Value) {
    let mut record =
        json!({"name": name, "token": token, "lifecycle": "running", "adapter": "native"});
    if let Value::Object(fields) = extra {
        for (field, value) in fields {
            record[field] = value;
        }
    }
    write_json(
        &registry.join("agents").join(name).join("agent.json"),
        &record,
    );
    private_directory(&registry.join("agents").join(name).join("queue"));
}

fn archived(registry: &Path, name: &str, token: &str, extra: Value) -> PathBuf {
    let entry = registry.join("archive").join(format!("{name}-{token}"));
    let mut record =
        json!({"name": name, "token": token, "lifecycle": "stopped", "adapter": "native"});
    if let Value::Object(fields) = extra {
        for (field, value) in fields {
            record[field] = value;
        }
    }
    write_json(&entry.join("agent.json"), &record);
    entry.join("queue")
}

/// Put queue item `id` in `phase` (`inbox`, `processed`, ...) of the queue at `queue`.
fn queued(queue: &Path, phase: &str, id: &str) {
    private_directory(queue);
    write_json(
        &queue.join(phase).join(format!("{id}.json")),
        &json!({"id": id, "text": "x"}),
    );
}

fn bridge(state: &Path, agent: &str) {
    write_json(
        &state.join("bridge.json"),
        &json!({"version": 1, "config": {"agent_name": agent}}),
    );
    private_directory(&state.join("requests"));
}

fn options(all: bool) -> Options {
    Options {
        older_than: STRANDED_AFTER,
        all,
        now_millis: NOW,
    }
}

fn set_tree_mode(root: &Path, directory: u32, file: u32) {
    let Ok(metadata) = std::fs::symlink_metadata(root) else {
        return;
    };
    if metadata.is_dir() {
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                set_tree_mode(&entry.path(), directory, file);
            }
        }
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(directory));
    } else if metadata.is_file() {
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(file));
    }
}

/// Every path under `root` with its kind, size, mode, modification time and content digest.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(root: &Path, path: &Path, into: &mut BTreeMap<PathBuf, String>) {
        let metadata = std::fs::symlink_metadata(path).expect("metadata");
        let modified = metadata
            .modified()
            .expect("mtime")
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after the epoch")
            .as_nanos();
        let digest = if metadata.is_file() {
            Sha256::digest(std::fs::read(path).expect("read"))
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        } else {
            String::new()
        };
        into.insert(
            path.strip_prefix(root).expect("under root").to_path_buf(),
            format!(
                "dir={} len={} mode={:o} ino={} mtime={modified} ctime={}.{} sha256={digest}",
                metadata.is_dir(),
                metadata.len(),
                metadata.permissions().mode() & 0o7777,
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec()
            ),
        );
        if metadata.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .expect("list")
                .map(|entry| entry.expect("entry").path())
                .collect();
            entries.sort();
            for entry in entries {
                walk(root, &entry, into);
            }
        }
    }
    let mut into = BTreeMap::new();
    walk(root, root, &mut into);
    into
}

fn generation(name: &str, token: &str) -> Generation {
    Generation {
        name: name.to_owned(),
        token: token.to_owned(),
        lifecycle: "running".to_owned(),
        adapter: "native".to_owned(),
        revived_from: None,
        former_tokens: Vec::new(),
        queue: None,
        archive_entry: None,
    }
}

// ---------------------------------------------------------------------------------------------

#[test]
fn the_default_bound_is_thirty_minutes_and_the_argument_says_so() {
    assert_eq!(STRANDED_AFTER, Duration::from_secs(30 * 60));
    assert_eq!(
        crate::chat_runtime::parse_grant_duration(STRANDED_AFTER_ARGUMENT),
        Ok(STRANDED_AFTER)
    );
}

/// Every path `source` names after `prefix` (a path prefix such as `crate::` or `std::fs::`), up
/// to the first character that cannot be part of a path.
fn paths_after(source: &str, prefix: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = source;
    while let Some(at) = rest.find(prefix) {
        let before = rest[..at].chars().next_back();
        let tail = &rest[at..];
        let end = tail
            .find(|character: char| {
                !(character.is_ascii_alphanumeric() || character == '_' || character == ':')
            })
            .unwrap_or(tail.len());
        if !before.is_some_and(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == ':'
        }) {
            found.insert(tail[..end].trim_end_matches(':').to_owned());
        }
        rest = &rest[at + prefix.len()..];
    }
    found
}

/// The listing must be safe on another team's bridge, so the module's source may name only a
/// reviewed set of crate and queue-library paths (each read-only or pure, checked by review), only
/// the read-only filesystem calls, and none of the APIs that write, lock, signal or run programs.
/// A new call fails this test until it is reviewed and added here.
#[test]
fn the_module_names_only_reviewed_read_only_apis() {
    let source = include_str!("../chat_stranded.rs");
    let expect = |paths: &[&str]| {
        paths
            .iter()
            .map(|path| (*path).to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        paths_after(source, "crate::"),
        expect(&[
            // Reviewed for #3085 chat-bridge-deregister: the journal
            // is statted, read read-only with O_NOFOLLOW, decoded and
            // validated against the directory, and the status shapes
            // that answer; neither writes, locks, signals nor spawns.
            // Reviewed for #3454: a pure function over the envelope
            // value this listing already read, giving the synthetic
            // summary or one fixed line. It touches no file.
            "crate::chat_runtime::definition_request::synthetic_summary_of_saved",
            "crate::chat_runtime::deregister::deregistration",
            "crate::chat_runtime::deregister::deregistration_status",
            "crate::chat_runtime::format_reply_alias",
            "crate::chat_service::age_text",
            "crate::chat_service::owner_alarm::waiting_on_busy_agent",
            "crate::chat_trace::et_stamp",
            "crate::cli::tokens_shown",
            "crate::headless::ADAPTER",
            // Reviewed for #3437: the bounded nonblocking
            // regular-file reader the document scan reads through.
            // It opens read-only, judges the descriptor, and
            // writes, locks and spawns nothing.
            "crate::subagents::display_token_shapes",
            "crate::subagents::read_regular_file_up_to",
            "crate::subagents::token_marker",
        ])
    );
    assert_eq!(
        paths_after(source, "agent_queue::"),
        expect(&[
            "agent_queue::error::display_path",
            "agent_queue::fsio::atomic_temporary_name",
            "agent_queue::queue::MessageState::Cancelled",
            "agent_queue::queue::MessageState::Failed",
            "agent_queue::queue::MessageState::Inflight",
            "agent_queue::queue::MessageState::Pending",
            "agent_queue::queue::MessageState::Processed",
            "agent_queue::queue::message_state",
            "agent_queue::registry::aliases_directory",
            "agent_queue::registry::directory",
            "agent_queue::registry::names",
            "agent_queue::text::show_controls",
        ])
    );
    assert_eq!(
        paths_after(source, "std::fs::"),
        expect(&[
            "std::fs::canonicalize",
            "std::fs::read_dir",
            "std::fs::symlink_metadata"
        ])
    );
    // Every filesystem call is spelled `std::fs::...`, so the set above is all of them.
    assert_eq!(
        source.matches("fs::").count(),
        source.matches("std::fs::").count()
    );
    for banned in [
        "OpenOptions",
        "File::",
        "std::process",
        "Command",
        "libc",
        "rustix",
        "unsafe",
        "io::Write",
        "set_times",
        "set_modified",
        "set_permissions",
        "set_len",
        "hard_link",
        "symlink(",
        "lock_exclusive",
        "lock_shared",
        "try_lock",
        ".lock(",
        "flock",
        "service_log",
        "ManagedAgents",
        "BridgeState",
        "atomic_json",
        "write_document",
        "withdraw",
        "cancel(",
    ] {
        assert!(
            !source.contains(banned),
            "chat_stranded.rs names {banned:?}"
        );
    }
}

#[test]
fn stranded_needs_the_bound_a_waiting_phase_and_a_cause_other_than_a_busy_agent() {
    let key = key(1);
    let unknown = Some("unknown agent \"old-lane\"; use list to inspect the registry");
    let at = |minutes: u64, phase: &str, error: Option<&str>| {
        Request::from_document(&key, &request(&key, phase, NOW - minutes * MINUTE, error))
    };
    assert!(!at(29, "submitting", unknown).stranded(NOW, STRANDED_AFTER));
    assert!(at(30, "submitting", unknown).stranded(NOW, STRANDED_AFTER));
    assert!(at(31, "pending", unknown).stranded(NOW, STRANDED_AFTER));
    // A busy agent is no fault (the owner alarm's rule).
    let busy = Some("coordinator is not ready; request remains pending");
    assert!(at(31, "pending", busy).busy());
    assert!(!at(31, "pending", busy).stranded(NOW, STRANDED_AFTER));
    // No attempt recorded at all, past the bound: listed.
    assert!(!at(31, "pending", None).busy());
    assert!(at(31, "pending", None).stranded(NOW, STRANDED_AFTER));
    // Typed, uncertain, or settled: not waiting.
    assert!(!at(90, "delivered", None).stranded(NOW, STRANDED_AFTER));
    assert!(!at(90, "delivery_uncertain", unknown).stranded(NOW, STRANDED_AFTER));
    let mut settled = request(&key, "submitting", NOW - 90 * MINUTE, unknown);
    settled["settlement"] = json!({"as": "abandoned", "by": "op", "at_millis": NOW});
    assert!(!Request::from_document(&key, &settled).stranded(NOW, STRANDED_AFTER));
}

#[test]
fn a_record_is_read_by_field_name_so_older_and_newer_formats_both_list() {
    let key = key(2);
    // An older record: no target, token, number or delivery id; plus a key from a newer build.
    let value = json!({
        "key": key,
        "phase": "submitting",
        "message": {"text": "  line one\n\tline two  "},
        "admitted_at_millis": NOW - 40 * MINUTE,
        "a_key_from_a_newer_build": {"anything": true},
    });
    let request = Request::from_document(&key, &value);
    assert_eq!(request.phase, "submitting");
    assert_eq!(request.target_agent, None);
    assert_eq!(request.target_token, None);
    assert_eq!(request.message_number, None);
    assert_eq!(request.message_id, format!("chat-{key}"));
    assert_eq!(request.excerpt, "line one line two");
    assert!(request.stranded(NOW, STRANDED_AFTER));
    // A record with no phase or time is unknown, not refused, and never stranded.
    let bare = Request::from_document(&key, &json!({}));
    assert_eq!(bare.phase, "unknown");
    assert!(!bare.stranded(NOW, STRANDED_AFTER));
}

#[test]
fn a_definition_request_lists_its_synthetic_line_and_a_damaged_one_fails_closed() {
    // #3454: presence of the field classifies the record, and the
    // message beside it is the bot's unvalidated human line in every
    // row. A usable id and term count list the synthetic summary;
    // anything else lists one fixed line rather than falling back.
    use crate::chat_runtime::tests::definition_request_tests::{
        HOSTILE_HUMAN_LINE, HOSTILE_NEEDLES,
    };
    let key = key(3);
    let excerpt = |envelope: Value| {
        let value = json!({
            "key": key,
            "phase": "pending",
            "message": {"text": HOSTILE_HUMAN_LINE},
            "admitted_at_millis": NOW - 40 * MINUTE,
            "definition_request": envelope,
        });
        Request::from_document(&key, &value).excerpt
    };
    // The contents aren't read, and both boundaries still list.
    assert_eq!(
        excerpt(json!({"id": "def-1", "terms": [{}, {}]})),
        "vibe-talk infrastructure asked for 2 glossary definition(s), request def-1"
    );
    assert_eq!(
        excerpt(json!({"id": "a".repeat(128), "terms": vec![json!({}); 10]})),
        "vibe-talk infrastructure asked for 10 glossary definition(s), request aaaaaaaaaa…"
    );
    let fixed = "vibe-talk infrastructure asked for glossary definitions (unreadable request)";
    let terms = || json!([{}]);
    let malformed = [
        json!(null),
        json!("def-1"),
        json!([{"id": "def-1"}]),
        json!(42),
        json!({}),
        json!({"terms": terms()}),
        json!({"id": 42, "terms": terms()}),
        json!({"id": "", "terms": terms()}),
        json!({"id": "has space", "terms": terms()}),
        json!({"id": "a/b", "terms": terms()}),
        json!({"id": "<CHAT_REPLY_999>", "terms": terms()}),
        json!({"id": "~~~", "terms": terms()}),
        json!({"id": "a".repeat(129), "terms": terms()}),
        json!({"id": "def-1"}),
        json!({"id": "def-1", "terms": "2"}),
        json!({"id": "def-1", "terms": 2}),
        json!({"id": "def-1", "terms": {}}),
        json!({"id": "def-1", "terms": []}),
        json!({"id": "def-1", "terms": vec![json!({}); 11]}),
    ];
    for envelope in malformed {
        let listed = excerpt(envelope.clone());
        assert_eq!(listed, fixed, "{envelope} didn't fail closed");
        for needle in HOSTILE_NEEDLES {
            assert!(!listed.contains(needle), "{needle} reached {listed}");
        }
    }
}

#[test]
fn the_exact_token_decides_same_or_renamed_before_any_reused_name() {
    let mut registry = Registry::default();
    registry.live.push(generation("lane-new", "100-1"));
    assert_eq!(
        classify("lane-new", Some("100-1"), &registry, 0.0),
        Resolution::Same {
            name: "lane-new".to_owned()
        }
    );
    // The old name now held by another generation does not hide the rename.
    registry.live.push(generation("lane-old", "200-2"));
    assert_eq!(
        classify("lane-old", Some("100-1"), &registry, 0.0),
        Resolution::Renamed {
            from: "lane-old".to_owned(),
            to: "lane-new".to_owned()
        }
    );
}

#[test]
fn a_revive_is_followed_through_revived_from_former_tokens_and_archived_hops() {
    let mut registry = Registry::default();
    let mut successor = generation("lane", "300-3");
    successor.revived_from = Some("100-1".to_owned());
    registry.live.push(successor);
    assert_eq!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Revived {
            from: "lane".to_owned(),
            successor: "lane".to_owned(),
            chain: vec!["300-3".to_owned()]
        }
    );
    // Through an archived middle generation: 100-1 -> 200-2 (archived) -> 300-3.
    let mut registry = Registry::default();
    let mut middle = generation("lane", "200-2");
    middle.revived_from = Some("100-1".to_owned());
    middle.archive_entry = Some("lane-200-2".to_owned());
    registry.archived.push(middle);
    let mut last = generation("lane-renamed", "300-3");
    last.revived_from = Some("200-2".to_owned());
    registry.live.push(last);
    assert_eq!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Revived {
            from: "lane".to_owned(),
            successor: "lane-renamed".to_owned(),
            chain: vec!["200-2".to_owned(), "300-3".to_owned()]
        }
    );
    // A successor that keeps the token among its former tokens counts too.
    let mut registry = Registry::default();
    let mut keeper = generation("lane", "400-4");
    keeper.former_tokens = vec!["100-1".to_owned()];
    registry.live.push(keeper);
    assert!(matches!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Revived { successor, .. } if successor == "lane"
    ));
}

#[test]
fn a_name_held_by_another_generation_is_reused_and_no_answer_is_gone() {
    let mut registry = Registry::default();
    registry.live.push(generation("lane", "900-9"));
    assert_eq!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::NameReused {
            name: "lane".to_owned(),
            recorded_token: "100-1".to_owned(),
            current_token: "900-9".to_owned()
        }
    );
    assert_eq!(
        classify("other", Some("100-1"), &registry, 0.0),
        Resolution::Gone {
            name: "other".to_owned()
        }
    );
}

#[test]
fn two_records_answering_one_token_are_ambiguous() {
    let mut registry = Registry::default();
    registry.live.push(generation("lane-a", "100-1"));
    registry.live.push(generation("lane-b", "100-1"));
    assert!(matches!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Ambiguous { candidates, .. } if candidates == ["lane-a", "lane-b"]
    ));
    let mut registry = Registry::default();
    for name in ["lane-a", "lane-b"] {
        let mut successor = generation(name, &format!("{name}-tok"));
        successor.revived_from = Some("100-1".to_owned());
        registry.live.push(successor);
    }
    assert!(matches!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Ambiguous { .. }
    ));
}

#[test]
fn an_incomplete_rename_or_revive_comes_first() {
    let mut registry = Registry::default();
    registry.live.push(generation("lane-new", "100-1"));
    registry.rename_journals.push((
        "lane-old".to_owned(),
        "lane-new".to_owned(),
        "100-1".to_owned(),
    ));
    assert_eq!(
        classify("lane-old", Some("100-1"), &registry, 0.0).class(),
        "journal-wait"
    );
    let mut registry = Registry::default();
    registry
        .revive_journals
        .push(("lane".to_owned(), "100-1".to_owned()));
    assert_eq!(
        classify("lane", Some("100-1"), &registry, 0.0).class(),
        "journal-wait"
    );
}

#[test]
fn an_untracked_request_follows_only_a_live_alias_of_the_same_generation() {
    let mut registry = Registry::default();
    registry.live.push(generation("coord-new", "100-1"));
    registry.aliases.push(Alias {
        old: "coord".to_owned(),
        new: "coord-new".to_owned(),
        token: "100-1".to_owned(),
        expires: 2_000.0,
    });
    assert_eq!(
        classify("coord", None, &registry, 1_000.0),
        Resolution::Untracked {
            name: "coord".to_owned(),
            registered: false,
            alias_of: Some("coord-new".to_owned())
        }
    );
    // Expired, or naming a generation the new name no longer holds: no alias.
    assert!(matches!(
        classify("coord", None, &registry, 3_000.0),
        Resolution::Untracked { alias_of: None, .. }
    ));
    registry.aliases[0].token = "999-9".to_owned();
    assert!(matches!(
        classify("coord", None, &registry, 1_000.0),
        Resolution::Untracked { alias_of: None, .. }
    ));
}

/// The whole listing over a write-protected bridge state and registry: every class, with queue
/// evidence from registered and archived queues, and the tree byte-for-byte and
/// mtime-for-mtime the same afterwards.
#[test]
fn the_listing_reads_a_write_protected_tree_and_leaves_it_unchanged() {
    let fixture = Fixture::new("readonly");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    // A lane renamed from lane-old to lane-new (the same generation).
    agent(
        &registry,
        "lane-new",
        "100-1",
        json!({"name_history": [{"name": "lane-old", "renamed_at": 1.0, "journal_id": "j1"}]}),
    );
    // A lane revived (old generation archived, its queue holding the prompt as processed).
    agent(&registry, "rev", "300-3", json!({"revived_from": "200-2"}));
    let old_queue = archived(&registry, "rev", "200-2", json!({}));
    // A name another generation holds.
    agent(&registry, "reused", "900-9", json!({}));
    let unknown = "unknown agent \"lane-old\"; use list to inspect the registry";
    let old = NOW - 24 * 60 * MINUTE;
    let (renamed, revived, reused, gone, busy, young, typed) =
        (key(1), key(2), key(3), key(4), key(5), key(6), key(7));
    let requests = state.join("requests");
    write_json(
        &requests.join(format!("{renamed}.json")),
        &bound(
            request(&renamed, "submitting", old, Some(unknown)),
            "lane-old",
            "100-1",
        ),
    );
    write_json(
        &requests.join(format!("{revived}.json")),
        &bound(
            request(&revived, "submitting", old + 1, Some("error")),
            "rev",
            "200-2",
        ),
    );
    queued(&old_queue, "processed", &format!("chat-{revived}"));
    write_json(
        &requests.join(format!("{reused}.json")),
        &bound(
            request(&reused, "pending", old + 2, Some("error")),
            "reused",
            "800-8",
        ),
    );
    write_json(
        &requests.join(format!("{gone}.json")),
        &bound(
            request(&gone, "submitting", old + 3, Some("error")),
            "nobody",
            "700-7",
        ),
    );
    write_json(
        &requests.join(format!("{busy}.json")),
        &request(
            &busy,
            "pending",
            old + 4,
            Some("coordinator is not ready; request remains pending"),
        ),
    );
    write_json(
        &requests.join(format!("{young}.json")),
        &request(&young, "pending", NOW - MINUTE, Some("error")),
    );
    write_json(
        &requests.join(format!("{typed}.json")),
        &request(&typed, "delivered", old + 5, None),
    );
    write_json(
        &state.join("reply-aliases.json"),
        &json!({"version": 1, "next_alias": 2, "aliases": [{"alias": 1, "request_key": renamed}], "burned": []}),
    );

    // Writable first, where a write would succeed and show; then write-protected, where one
    // would fail. The tree must be the same after each, and so must the two listings.
    let before = snapshot(&fixture.root);
    let writable = report(&state, &registry, &options(true));
    assert_eq!(
        before,
        snapshot(&fixture.root),
        "the listing changed the writable tree"
    );
    set_tree_mode(&fixture.root, 0o500, 0o400);
    let before = snapshot(&fixture.root);
    let report = report(&state, &registry, &options(true));
    let after = snapshot(&fixture.root);
    set_tree_mode(&fixture.root, 0o700, 0o600);
    assert_eq!(
        before, after,
        "the listing changed the write-protected tree"
    );
    assert_eq!(writable.document, report.document);
    assert_eq!(report.document["problems"], json!([]), "{}", report.text);
    assert_eq!(report.document["complete"], true, "{}", report.text);

    assert_eq!(report.exit_code, EXIT_STRANDED, "{}", report.text);
    let stranded = report.document["stranded"].as_array().expect("stranded");
    let class_of = |key: &str| {
        stranded
            .iter()
            .find(|entry| entry["key"] == key)
            .map(|entry| {
                entry["resolution"]["class"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
    };
    assert_eq!(class_of(&renamed).as_deref(), Some("renamed"));
    assert_eq!(class_of(&revived).as_deref(), Some("revived"));
    assert_eq!(class_of(&reused).as_deref(), Some("name-reused"));
    assert_eq!(class_of(&gone).as_deref(), Some("gone"));
    assert_eq!(stranded.len(), 4, "{}", report.text);
    // Oldest admission first.
    assert_eq!(stranded[0]["key"], renamed);
    let renamed_entry = &stranded[0];
    assert_eq!(renamed_entry["reply_id"], "001");
    assert_eq!(renamed_entry["resolution"]["to"], "lane-new");
    assert_eq!(renamed_entry["evidence"][0]["state"], "absent");
    let revived_entry = stranded
        .iter()
        .find(|entry| entry["key"] == revived)
        .expect("revived");
    assert!(revived_entry["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .any(|found| found["state"] == "processed"
            && found["queue"]
                .as_str()
                .is_some_and(|queue| queue.contains(&format!(
                    "archived as rev-{}",
                    crate::subagents::token_marker("200-2")
                )))));
    let reused_entry = stranded
        .iter()
        .find(|entry| entry["key"] == reused)
        .expect("reused");
    assert_eq!(reused_entry["resolution"]["recorded_token"], "800-8");
    assert_eq!(reused_entry["resolution"]["current_token"], "900-9");
    // --all lists the busy and the young request as waiting; the typed one nowhere.
    let waiting: Vec<&Value> = report.document["waiting"]
        .as_array()
        .expect("waiting")
        .iter()
        .collect();
    assert!(waiting
        .iter()
        .any(|entry| entry["key"] == busy && entry["busy"] == true));
    assert!(waiting.iter().any(|entry| entry["key"] == young));
    assert!(!report.text.contains(&typed[..12]));
    assert!(
        report.text.contains("lane-old was renamed to lane-new"),
        "{}",
        report.text
    );
}

#[test]
fn nothing_stranded_exits_zero_and_unlistable_requests_exit_one() {
    let fixture = Fixture::new("exits");
    let (state, registry) = (fixture.state(), fixture.registry());
    let missing = report(&state, &registry, &options(false));
    assert_eq!(missing.exit_code, EXIT_UNREADABLE, "{}", missing.text);
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    let young = key(9);
    write_json(
        &state.join("requests").join(format!("{young}.json")),
        &request(&young, "pending", NOW - MINUTE, None),
    );
    let report = report(&state, &registry, &options(false));
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["counts"]["retained"], 1);
    assert_eq!(report.document["schema"], SCHEMA);
    assert_eq!(report.document["complete"], true);
    assert!(report.document["waiting"].is_null());
}

#[test]
fn a_state_under_another_registry_says_which_registry_to_pass() {
    let fixture = Fixture::new("home");
    let home = fixture.root.join("home-registry");
    let state = home.join("bridges").join("coord");
    bridge(&state, "coord");
    let report = report(&state, &fixture.registry(), &options(false));
    assert!(
        report
            .text
            .contains(&format!("pass --registry {}", home.display())),
        "{}",
        report.text
    );
}

#[test]
fn an_unreadable_or_oversized_record_makes_the_listing_incomplete() {
    let fixture = Fixture::new("unreadable");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    let (corrupt, large) = (key(1), key(2));
    let requests = state.join("requests");
    std::fs::write(requests.join(format!("{corrupt}.json")), b"{ not json").expect("corrupt");
    std::fs::write(
        requests.join(format!("{large}.json")),
        vec![b' '; usize::try_from(MAX_DOCUMENT_BYTES).expect("fits") + 1],
    )
    .expect("large");
    let report = report(&state, &registry, &options(false));
    assert_eq!(report.exit_code, EXIT_UNREADABLE, "{}", report.text);
    assert!(
        report
            .text
            .starts_with("chat stranded: INCOMPLETE: 2 record(s)"),
        "{}",
        report.text
    );
    assert!(
        report.text.contains(&format!("- cannot judge {corrupt}")),
        "{}",
        report.text
    );
    assert!(
        report.text.contains(&format!("- cannot judge {large}")),
        "{}",
        report.text
    );
    assert_eq!(report.document["complete"], false);
    assert_eq!(
        report.document["unjudged"].as_array().map(Vec::len),
        Some(2)
    );
}

#[test]
fn an_unknown_phase_or_a_waiting_record_without_an_admission_time_makes_it_incomplete() {
    let fixture = Fixture::new("unjudged");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    let (odd, timeless) = (key(3), key(4));
    let requests = state.join("requests");
    write_json(
        &requests.join(format!("{odd}.json")),
        &request(&odd, "parked", NOW - 90 * MINUTE, None),
    );
    let mut no_time = request(&timeless, "submitting", NOW, Some("error"));
    no_time
        .as_object_mut()
        .expect("object")
        .remove("admitted_at_millis");
    write_json(&requests.join(format!("{timeless}.json")), &no_time);
    let report = report(&state, &registry, &options(false));
    assert_eq!(report.exit_code, EXIT_UNREADABLE, "{}", report.text);
    assert!(
        report
            .text
            .contains("its phase \"parked\" is not one this listing knows"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("it waits, but its record has no admission time"),
        "{}",
        report.text
    );
}

#[test]
fn a_missing_registry_makes_it_incomplete_and_an_empty_one_is_noted() {
    let fixture = Fixture::new("registry");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    let missing = report(&state, &registry, &options(false));
    assert_eq!(missing.exit_code, EXIT_UNREADABLE, "{}", missing.text);
    assert!(
        missing
            .text
            .contains("does not exist, so no agent can be resolved"),
        "{}",
        missing.text
    );
    private_directory(&registry);
    let empty = report(&state, &registry, &options(false));
    assert_eq!(empty.exit_code, 0, "{}", empty.text);
    assert!(
        empty
            .text
            .contains("note: registry: the registry holds no agents"),
        "{}",
        empty.text
    );
}

/// Text from a record or the registry cannot move the cursor, recolour the terminal, reorder
/// what is shown, or forge a line.
#[test]
fn record_text_cannot_move_the_cursor_or_forge_a_line() {
    let fixture = Fixture::new("controls");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    let hostile = key(5);
    let mut value = request(
        &hostile,
        "submitting",
        NOW - 90 * MINUTE,
        Some("bad \u{1b}[31mred\u{1b}[0m and \u{202e}reversed"),
    );
    value["message"]["thread_id"] = json!("thread\n- forged entry\r\u{7}");
    value["message"]["text"] = json!("hi \u{1b}]0;title\u{7} there");
    value["target_agent"] = json!("lane\u{1b}[2J");
    value["target_token"] = json!("100-1");
    write_json(
        &state.join("requests").join(format!("{hostile}.json")),
        &value,
    );
    let report = report(&state, &registry, &options(false));
    assert_eq!(report.exit_code, EXIT_STRANDED, "{}", report.text);
    assert!(
        !report.text.chars().any(|character| character != '\n'
            && (character.is_control() || agent_queue::text::is_direction_control(character))),
        "{:?}",
        report.text
    );
    assert!(
        report
            .text
            .lines()
            .all(|line| !line.starts_with("- forged")),
        "{}",
        report.text
    );
    assert!(report.text.contains("\\u{1b}"), "{}", report.text);
}

#[test]
fn duplicate_archive_entries_of_one_generation_are_one_and_two_generations_are_ambiguous() {
    let mut registry = Registry::default();
    let mut live = generation("lane", "300-3");
    live.revived_from = Some("200-2".to_owned());
    registry.live.push(live);
    for entry in ["lane-200-2", "lane-200-2-adopt-failed"] {
        let mut middle = generation("lane", "200-2");
        middle.revived_from = Some("100-1".to_owned());
        middle.archive_entry = Some(entry.to_owned());
        registry.archived.push(middle);
    }
    assert!(matches!(
        classify("lane", Some("100-1"), &registry, 0.0),
        Resolution::Revived { successor, .. } if successor == "lane"
    ));
    let mut other = generation("lane", "250-5");
    other.revived_from = Some("100-1".to_owned());
    other.archive_entry = Some("lane-250-5".to_owned());
    registry.archived.push(other);
    assert_eq!(
        classify("lane", Some("100-1"), &registry, 0.0).class(),
        "ambiguous"
    );
}

#[test]
fn stranded_text_last_error_masks_known_tokens_like_json() {
    // #2743 r7 B-A/B-C: the text last-error line replaces the entry's
    // known tokens (unshaped and short alike) like the JSON scrub,
    // and nested .revives/.abandoned paths mask through the scan.
    let fixture = Fixture::new("lasterror");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(&registry, "lane", "abc123xy", json!({}));
    agent(&registry, "lane2", "200-2", json!({}));
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(11);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some(
                    "delivery failed for generation abc123xy at \
                     /r/.revives/.abandoned/abc123xy-4242/state.json",
                ),
            ),
            "lane",
            "abc123xy",
        ),
    );
    let short = key(12);
    write_json(
        &state.join("requests").join(format!("{short}.json")),
        &bound(
            request(
                &short,
                "submitting",
                old + 1,
                Some("generation 200-2 was replaced before delivery; x200-2 is a word"),
            ),
            "lane2",
            "200-2",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let text = &report.text;
    assert!(
        text.contains(&crate::subagents::token_marker("abc123xy")),
        "{text}"
    );
    // The known token replaces first (dash delimits), leaving the
    // abandon suffix visible: marker-4242, as in JSON.
    assert!(
        text.contains(&format!(
            ".abandoned/{}-4242/state.json",
            crate::subagents::token_marker("abc123xy")
        )),
        "{text}"
    );
    assert!(!text.contains("abc123xy-4242"), "{text}");
    // The short known generation masks in prose at boundaries only.
    assert!(
        text.contains(&format!(
            "generation {} was replaced",
            crate::subagents::token_marker("200-2")
        )),
        "{text}"
    );
    assert!(text.contains("x200-2 is a word"), "{text}");
    assert!(!text.contains("generation abc123xy"), "{text}");
}

#[test]
fn stranded_ambiguous_candidate_tokens_mask_in_text_and_json() {
    // #2743 r8 R8-4: stored error text masks against every
    // generation token in the registry snapshot, including an
    // ambiguous candidate the resolution never names as a token.
    let fixture = Fixture::new("ambiguous");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(
        &registry,
        "lane-a",
        "candaaa1",
        json!({"revived_from": "base111"}),
    );
    agent(
        &registry,
        "lane-b",
        "candbbb2",
        json!({"revived_from": "base111"}),
    );
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(21);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some("candidate candbbb2 refused the prompt; candaaa1 also named"),
            ),
            "lane",
            "base111",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let entry = report.document["stranded"]
        .as_array()
        .expect("stranded")
        .iter()
        .find(|entry| entry["key"] == stuck)
        .expect("entry");
    assert_eq!(
        entry["resolution"]["class"],
        json!("ambiguous"),
        "{}",
        report.text
    );
    let last_error = entry["last_error"].as_str().expect("last_error");
    assert!(
        last_error.contains(&crate::subagents::token_marker("candbbb2")),
        "{last_error}"
    );
    assert!(
        last_error.contains(&crate::subagents::token_marker("candaaa1")),
        "{last_error}"
    );
    assert!(!last_error.contains("candbbb2"), "{last_error}");
    assert!(!report.text.contains("candbbb2"), "{}", report.text);
    assert!(
        report
            .text
            .contains(&crate::subagents::token_marker("candbbb2")),
        "{}",
        report.text
    );
}

#[test]
fn stranded_journal_candidate_tokens_mask_in_stored_errors() {
    // #2743 r9 R9-1(a): a revive journal's candidate generation
    // (`new_token`) is collected for masking, snapshot-wide, even
    // though no live or archived generation carries it yet.
    let fixture = Fixture::new("journalcand");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(&registry, "lane", "base111", json!({}));
    write_json(
        &registry.join(".revives").join("old111x.json"),
        &json!({"name": "other", "old_token": "old111x", "new_token": "candnew9"}),
    );
    write_json(
        &registry.join(".restarts").join("old222x.json"),
        &json!({"name": "other2", "old_token": "old222x", "new_token": "rstnew77"}),
    );
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(31);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some("candidate candnew9 refused; restart rstnew77 also named"),
            ),
            "lane",
            "base111",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let entry = report.document["stranded"]
        .as_array()
        .expect("stranded")
        .iter()
        .find(|entry| entry["key"] == stuck)
        .expect("entry");
    let last_error = entry["last_error"].as_str().expect("last_error");
    for token in ["candnew9", "rstnew77"] {
        assert!(
            last_error.contains(&crate::subagents::token_marker(token)),
            "{last_error}"
        );
        assert!(!last_error.contains(token), "{last_error}");
        assert!(!report.text.contains(token), "{}", report.text);
        assert!(
            report.text.contains(&crate::subagents::token_marker(token)),
            "{}",
            report.text
        );
    }
}

#[test]
fn stranded_abandoned_attempt_tokens_mask_in_stored_errors() {
    // #2743 r9 R9-1(b): tokens kept as evidence under
    // `.revives/.abandoned/*` (abandoned.json, journal.json, and the
    // candidate record) mask in stored error text.
    let fixture = Fixture::new("abandonedcand");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(&registry, "lane", "base111", json!({}));
    let attempt = registry
        .join(".revives")
        .join(".abandoned")
        .join("old333x-4242");
    write_json(
        &attempt.join("abandoned.json"),
        &json!({"name": "gone", "old_token": "old333x", "new_token": "abandnew7"}),
    );
    write_json(
        &attempt.join("journal.json"),
        &json!({"name": "gone", "old_token": "old333x", "new_token": "abandnew7"}),
    );
    write_json(
        &attempt.join("operation/new/agent.json"),
        &json!({"name": "gone", "token": "abandnew7", "lifecycle": "starting"}),
    );
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(32);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some("abandoned candidate abandnew7 of old333x refused the prompt"),
            ),
            "lane",
            "base111",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let entry = report.document["stranded"]
        .as_array()
        .expect("stranded")
        .iter()
        .find(|entry| entry["key"] == stuck)
        .expect("entry");
    let last_error = entry["last_error"].as_str().expect("last_error");
    for token in ["abandnew7", "old333x"] {
        assert!(
            last_error.contains(&crate::subagents::token_marker(token)),
            "{last_error}"
        );
        assert!(!last_error.contains(token), "{last_error}");
        assert!(!report.text.contains(token), "{}", report.text);
    }
}

#[test]
fn stranded_unparsed_record_tokens_mask_in_stored_errors() {
    // #2743 r9 R9-1(c): a live or archive record that does not parse
    // as a generation (here: no name) still contributes its token
    // fields to the masking set.
    let fixture = Fixture::new("unparsedcand");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(&registry, "lane", "base111", json!({}));
    write_json(
        &registry.join("agents/ghost/agent.json"),
        &json!({"token": "orphan99", "former_tokens": ["former88"]}),
    );
    write_json(
        &registry.join("archive/ghost2-orphan77/agent.json"),
        &json!({"token": "orphan77"}),
    );
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(33);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some("generations orphan99, former88 and orphan77 were named"),
            ),
            "lane",
            "base111",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let entry = report.document["stranded"]
        .as_array()
        .expect("stranded")
        .iter()
        .find(|entry| entry["key"] == stuck)
        .expect("entry");
    let last_error = entry["last_error"].as_str().expect("last_error");
    for token in ["orphan99", "former88", "orphan77"] {
        assert!(
            last_error.contains(&crate::subagents::token_marker(token)),
            "{last_error}"
        );
        assert!(!last_error.contains(token), "{last_error}");
        assert!(!report.text.contains(token), "{}", report.text);
    }
}

#[test]
fn stranded_nested_and_extension_tokens_mask_in_stored_errors() {
    // #2743 r10 R10-1: token values collect by meaning from every
    // record document, parsed or not, mirroring the JSON redactor:
    // a nested takeover mark, extension token fields, a token list,
    // and a chain entry all mask in stored error text, while a
    // token-naming field whose value is not loader-valid does not.
    let fixture = Fixture::new("nestedcand");
    let (state, registry) = (fixture.state(), fixture.registry());
    bridge(&state, "coord");
    agent(&registry, "coord", "1-1", json!({}));
    agent(
        &registry,
        "lane",
        "base111",
        json!({
            "headless": {"takeover": {"schema": "takeover/v1", "token": "takeover9x"}},
            "extensions": {
                "sync": {"auth_token": "exttoken42"},
                "token_list": ["extlist77"],
                "chain": ["chaintok5"],
                "token_note": "NotALoaderToken!"
            }
        }),
    );
    let old = NOW - 24 * 60 * MINUTE;
    let stuck = key(34);
    write_json(
        &state.join("requests").join(format!("{stuck}.json")),
        &bound(
            request(
                &stuck,
                "submitting",
                old,
                Some(
                    "takeover takeover9x stalled; exttoken42, extlist77 and chaintok5 named; \
                     NotALoaderToken! is prose",
                ),
            ),
            "lane",
            "base111",
        ),
    );
    let report = report(&state, &registry, &options(true));
    let entry = report.document["stranded"]
        .as_array()
        .expect("stranded")
        .iter()
        .find(|entry| entry["key"] == stuck)
        .expect("entry");
    let last_error = entry["last_error"].as_str().expect("last_error");
    for token in ["takeover9x", "exttoken42", "extlist77", "chaintok5"] {
        assert!(
            last_error.contains(&crate::subagents::token_marker(token)),
            "{last_error}"
        );
        assert!(!last_error.contains(token), "{last_error}");
        assert!(!report.text.contains(token), "{}", report.text);
        assert!(
            report.text.contains(&crate::subagents::token_marker(token)),
            "{}",
            report.text
        );
    }
    assert!(
        last_error.contains("NotALoaderToken! is prose"),
        "{last_error}"
    );
}

#[test]
fn a_piped_document_is_reported_instead_of_hanging_the_listing() {
    // #3437 review: the stat kept a link from counting, and a
    // plain read after it hung when the file became a FIFO
    // between the two steps. The swap itself needs a hook inside
    // the function, so this pins every shape the two steps can
    // answer for, cap included.
    let fixture = Fixture::new("piped-document");
    let path = fixture.root.join("request.json");
    crate::restore::pipe_at(&path);
    let piped = path.clone();
    let error = crate::restore::without_hanging(
        "stranded document read",
        std::slice::from_ref(&path),
        move || read_document(&piped).unwrap_err(),
    );
    assert!(error.contains("not a regular file"), "{error}");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(fixture.root.join("aside.json"), "{}").unwrap();
    std::os::unix::fs::symlink(fixture.root.join("aside.json"), &path).unwrap();
    assert!(read_document(&path).is_err(), "a link counted");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, vec![b' '; (MAX_DOCUMENT_BYTES + 1) as usize]).unwrap();
    let error = read_document(&path).unwrap_err();
    assert!(error.contains("larger than"), "{error}");
    std::fs::write(&path, r#"{"phase": "pending"}"#).unwrap();
    assert_eq!(read_document(&path).unwrap(), json!({"phase": "pending"}));
    assert!(read_document(&fixture.root.join("absent.json")).is_err());
}
