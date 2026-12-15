//! The queue, concurrency, and crash matrix of `chat deregister`
//! (#3085 chat-bridge-deregister), beside the main cases in
//! `deregister_tests`. Fixtures are directory trees, and no test
//! contacts a provider, helper, terminal, or service manager: a
//! blocked helper is a transport callback, and a crash is a genuine
//! blocked apply the same command then resumes.
//!
//! The tests do not sleep, but production does. `cancel` takes a
//! settled look at the queue, so an apply over an absent or damaged
//! item sleeps about 100 ms per look (five 20 ms retries while a
//! drain move could explain what it saw), and an absent item gets
//! two such looks. A header claiming these tests never sleep would
//! be wrong; the sleep is production's bounded look, not a test
//! waiting on a clock.
//!
//! Races and queue crashes go through
//! `crate::agent::DIRECTORY_SYNC_HOOK`, which the queue crate calls
//! before each directory sync. `cancel` prepares the queue first,
//! and that ends with an unconditional sync of the queue root —
//! after the owner rescan, the journal-wait recheck, and
//! `still_registered`, yet before the tombstone — so a one-shot
//! hook keyed to the queue root places a race at a sharp, real
//! point. The hook runs under its `RefCell` borrow, so a callback
//! must not sync a directory through the queue crate; the callbacks
//! here only rename, write, or create paths directly, return an
//! error, or submit a reply the journal fence refuses before any
//! lock or sync.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::chat_runtime::deregister::{deregister, DeregisterOptions};

fn options(registry: &Path) -> DeregisterOptions {
    DeregisterOptions {
        registry: registry.to_path_buf(),
        bridge: Some("old".to_owned()),
        bridge_state: None,
        successor_state: None,
        archive_to: None,
        apply: false,
        expected_bridge_id: None,
        expected_state: None,
        expected_plan_sha256: None,
        reason: None,
        by: None,
        default_author: "operator".to_owned(),
        write_off_open_work: false,
        now_millis: 1_700_000_000_000,
        index: None,
    }
}

/// One bound request for `lane-old`/`t-lane`, opened exactly the
/// same way on every bridge that takes it. A fresh fake names the
/// root `spaces/example/messages/root1` again, and the key is a
/// hash of the channel and that message id, so a second bridge
/// opening it holds the same key for the same real target.
fn open_bound_request(state: &BridgeState) -> String {
    let mut transport = FakeReplyTransport::default();
    state
        .open_bound_thread(
            "spaces/example",
            "lane-old",
            "t-lane",
            "users/owner",
            "please rerun the shard",
            "00000000-0000-4000-8000-000000000009",
            &[],
            &crate::chat_runtime::OpenBindPolicy {
                allow_existing: true,
                opened_by: Some("owner-terminal".to_owned()),
                context: PostContext::unproved(AuthorOrigin::OpenThreadRoot),
            },
            &mut transport,
        )
        .unwrap()
        .request_key
}

fn add_agent(registry: &Path, name: &str, token: &str, adapter: &str) {
    let agent = registry.join("agents").join(name);
    crate::agent::create_private_directory(&agent.join("queue"), "test queue", true, true).unwrap();
    fs::write(
        agent.join("agent.json"),
        json!({
            "name": name, "token": token,
            "lifecycle": "running", "adapter": adapter,
        })
        .to_string(),
    )
    .unwrap();
}

/// `agents/lane-new` holding token `t-lane`, a bridge at
/// `bridges/old`, and one bound request for `lane-old` in phase
/// `pending`. The registry is canonicalised once here, because
/// deregister canonicalises it too and a sync hook keyed to a
/// differently spelled queue path would never fire. Every caller
/// gives a unique name: the temporary path carries only the pid
/// and the current millisecond beside it.
fn fixture(name: &str, adapter: &str) -> (PathBuf, PathBuf, String) {
    let registry = fs::canonicalize(temporary(name)).unwrap();
    add_agent(&registry, "lane-new", "t-lane", adapter);
    let root = registry.join("bridges/old");
    let state = BridgeState::initialize(&root, config()).unwrap();
    let key = open_bound_request(&state);
    drop(state);
    (registry, root, key)
}

fn live_queue(registry: &Path) -> PathBuf {
    registry.join("agents/lane-new/queue")
}

fn message_id(key: &str) -> String {
    format!("chat-{key}")
}

/// One queue item in `phase`, as in `retire_tests`: the phase
/// directory is private, and `load_message` wants only a nonempty
/// `text` and an `id` matching the file name.
fn queue_item(queue: &Path, phase: &str, id: &str) -> PathBuf {
    let directory = queue.join(phase);
    crate::agent::create_private_directory(&directory, "test queue phase", true, true).unwrap();
    let path = directory.join(format!("{id}.json"));
    fs::write(&path, json!({"id": id, "text": "x"}).to_string()).unwrap();
    path
}

fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Every path under `root`, with file bytes.
fn tree(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut rows = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(place) = pending.pop() {
        let metadata = fs::symlink_metadata(&place).unwrap();
        if metadata.is_dir() {
            rows.push((place.clone(), None));
            for entry in fs::read_dir(&place).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() || entry.file_type().unwrap().is_dir() {
                    pending.push(entry.path());
                } else {
                    rows.push((entry.path(), None));
                }
            }
        } else {
            rows.push((place.clone(), fs::read(&place).ok()));
        }
    }
    rows.sort();
    rows
}

/// The apply a dry report prints, refused reports included. It
/// copies neither `index` nor `successor_state`, so a caller that
/// used either sets it again by hand.
fn apply_options(registry: &Path, report: &Value) -> DeregisterOptions {
    DeregisterOptions {
        bridge: None,
        bridge_state: Some(PathBuf::from(report["state"].as_str().unwrap())),
        archive_to: Some(PathBuf::from(report["destination"].as_str().unwrap())),
        apply: true,
        expected_bridge_id: Some(report["bridge_id"].as_str().unwrap().to_owned()),
        expected_state: Some(format!(
            "{}:{}",
            report["plan"]["device"].as_str().unwrap(),
            report["plan"]["inode"].as_str().unwrap()
        )),
        expected_plan_sha256: Some(report["plan_sha256"].as_str().unwrap().to_owned()),
        reason: Some("replaced".to_owned()),
        write_off_open_work: true,
        ..options(registry)
    }
}

fn read_journal(state: &Path) -> Value {
    serde_json::from_slice(&fs::read(state.join("deregistration.json")).unwrap()).unwrap()
}

fn queue_rows(journal: &Value) -> Vec<Value> {
    journal["queue_rows"].as_array().unwrap().clone()
}

fn finals(journal: &Value) -> Vec<(Option<String>, Option<String>)> {
    queue_rows(journal)
        .iter()
        .map(|row| {
            (
                row["final_state"].as_str().map(str::to_owned),
                row["final_verdict"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn done(state: &str, verdict: &str) -> (Option<String>, Option<String>) {
    (Some(state.to_owned()), Some(verdict.to_owned()))
}

fn claim_outcomes(journal: &Value) -> Vec<Option<String>> {
    journal["claim_outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["outcome"].as_str().map(str::to_owned))
        .collect()
}

/// A blocked apply: 75, no refusal, and the reason in both the
/// report's `partial` and the journal on disk.
fn assert_blocked(report: &Value, code: i32, stage: &str, reason: &str, standing: &Path) -> Value {
    assert_eq!(code, 75, "{report}");
    assert_eq!(report["stage"], stage, "{report}");
    assert!(report["refused"].is_null(), "{report}");
    assert!(
        report["partial"].as_str().unwrap().contains(reason),
        "{report}"
    );
    let journal = read_journal(standing);
    assert_eq!(journal["stage"], stage, "{journal}");
    assert!(
        journal["blocked_reason"].as_str().unwrap().contains(reason),
        "{journal}"
    );
    journal
}

/// The directory-sync hook, cleared when the guard drops. A test
/// thread runs other tests after this one, and a hook left standing
/// by a panic would fail their syncs for no visible reason, so the
/// drop tries the borrow instead of taking it: a guard dropped
/// while its own callback unwinds must not panic a second time.
struct SyncHook;

impl SyncHook {
    fn install(hook: impl FnMut(&Path) -> io::Result<()> + 'static) -> Self {
        crate::agent::DIRECTORY_SYNC_HOOK.with(|cell| {
            let mut cell = cell.borrow_mut();
            assert!(cell.is_none(), "a sync hook from another case stands");
            *cell = Some(Box::new(hook));
        });
        Self
    }
}

impl Drop for SyncHook {
    fn drop(&mut self) {
        crate::agent::DIRECTORY_SYNC_HOOK.with(|cell| {
            if let Ok(mut cell) = cell.try_borrow_mut() {
                *cell = None;
            }
        });
    }
}

fn eio() -> io::Error {
    io::Error::from_raw_os_error(libc::EIO)
}

/// A directory made read-only (`0o500`) so one unlink inside it
/// fails, restored when the guard drops. Running the suite as root
/// would defeat this, since root unlinks regardless of the mode.
struct Sealed(PathBuf);

impl Sealed {
    fn directory(path: &Path) -> Self {
        fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap();
        Self(path.to_path_buf())
    }

    fn restore(&self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

impl Drop for Sealed {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Another bridge at `bridges/new` holding the fixture's exact key.
/// Unlike the indexed-delivery pattern, whose request targets an
/// agent the registry does not hold, this copy targets
/// `lane-old`/`t-lane`, so the live queue really is the one
/// protection has to keep the tombstone out of.
fn same_key_owner(registry: &Path, key: &str) -> (BridgeState, PathBuf) {
    let root = registry.join("bridges/new");
    let state = BridgeState::initialize(&root, config()).unwrap();
    assert_eq!(open_bound_request(&state), key, "the key must repeat");
    (state, root)
}

fn reply_nonce(root: &Path, key: &str) -> String {
    BridgeState::inspect(root)
        .unwrap()
        .read_request(key)
        .unwrap()
        .reply_nonce
}

/// Store one reply through the real path, then drop the state: a
/// `BridgeState` held across deregister keeps the shared mutation
/// gate cached, and deregister would rightly refuse.
fn store_reply(root: &Path, key: &str) {
    let state = BridgeState::inspect(root).unwrap();
    let nonce = state.read_request(key).unwrap().reply_nonce;
    state
        .submit_reply(key, &format!("{nonce}_1"), "an answer")
        .unwrap();
    drop(state);
}

fn index_entry(index: &Path, state: &Path, registry: &Path) {
    fs::create_dir_all(index).unwrap();
    fs::set_permissions(index, fs::Permissions::from_mode(0o700)).unwrap();
    write_private(
        &index.join("old.json"),
        &json!({
            "schema": crate::chat_lookup::INDEX_SCHEMA,
            "state": state, "registry": registry, "updated_at_millis": 1,
        })
        .to_string(),
    );
}

fn claim_kinds(report: &Value) -> Vec<String> {
    report["plan"]["claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn deregister_every_queue_outcome_plans_and_applies_as_judged() {
    // One fresh fixture per row (#3085). A refused row is applied
    // too, from its refused plan, because the plan refusing proves
    // little if the apply would journal it anyway. In flight and an
    // archived pending copy are the only two sources of
    // `tombstone_only`, and both stand here.
    struct Case {
        label: &'static str,
        adapter: &'static str,
        // (kind, agent, state, verdict) for every planned queue.
        queues: &'static [(&'static str, &'static str, &'static str, &'static str)],
        refusal: Option<&'static str>,
        // (final_state, final_verdict) per journal row; a refused
        // case leaves no journal, so it names none.
        finals: &'static [(&'static str, &'static str)],
    }
    const AMBIGUOUS: Option<&str> = Some("an ambiguous queue refuses");
    const fn live(
        state: &'static str,
        verdict: &'static str,
    ) -> (&'static str, &'static str, &'static str, &'static str) {
        ("live", "lane-new", state, verdict)
    }
    const fn archived(
        state: &'static str,
        verdict: &'static str,
    ) -> (&'static str, &'static str, &'static str, &'static str) {
        ("archived", "lane-old", state, verdict)
    }
    const CASES: &[Case] = &[
        Case {
            label: "absent",
            adapter: "native",
            queues: &[live("absent", "not_typed")],
            refusal: None,
            finals: &[("absent_tombstone_written", "not_typed")],
        },
        Case {
            label: "pending",
            adapter: "native",
            queues: &[live("pending", "not_typed")],
            refusal: None,
            finals: &[("set_aside_untyped", "not_typed")],
        },
        Case {
            label: "pending-v2",
            adapter: "native",
            queues: &[live("pending", "not_typed")],
            refusal: None,
            finals: &[("set_aside_untyped", "not_typed")],
        },
        Case {
            label: "cancelled",
            adapter: "native",
            queues: &[live("cancelled", "not_typed")],
            refusal: None,
            finals: &[("already_set_aside", "not_typed")],
        },
        Case {
            label: "failed",
            adapter: "native",
            queues: &[live("failed", "may_have_been_typed")],
            refusal: None,
            finals: &[("failed", "may_have_been_typed")],
        },
        Case {
            label: "delivered-copy",
            adapter: "native",
            queues: &[live("processed", "typed")],
            refusal: None,
            finals: &[("processed", "typed")],
        },
        Case {
            label: "processed-undelivered",
            adapter: "native",
            queues: &[live("processed", "typed")],
            refusal: Some("an undelivered request was typed"),
            finals: &[],
        },
        Case {
            label: "inflight",
            adapter: "native",
            queues: &[live("inflight", "tombstone_only")],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        Case {
            label: "unreadable",
            adapter: "native",
            queues: &[live("unreadable", "unknown")],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        Case {
            label: "archived-pending",
            adapter: "native",
            queues: &[
                live("absent", "not_typed"),
                archived("pending", "tombstone_only"),
            ],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        // An archived row is final in the journal as planned,
        // because nothing drains that queue again; only the live
        // row gets a tombstone.
        Case {
            label: "archived-absent",
            adapter: "native",
            queues: &[live("absent", "not_typed"), archived("absent", "not_typed")],
            refusal: None,
            finals: &[
                ("absent_tombstone_written", "not_typed"),
                ("absent", "not_typed"),
            ],
        },
        Case {
            label: "archived-cancelled",
            adapter: "native",
            queues: &[
                live("absent", "not_typed"),
                archived("cancelled", "not_typed"),
            ],
            refusal: None,
            finals: &[
                ("absent_tombstone_written", "not_typed"),
                ("cancelled", "not_typed"),
            ],
        },
        Case {
            label: "archived-inflight",
            adapter: "native",
            queues: &[
                live("absent", "not_typed"),
                archived("inflight", "may_have_been_typed"),
            ],
            refusal: None,
            finals: &[
                ("absent_tombstone_written", "not_typed"),
                ("inflight", "may_have_been_typed"),
            ],
        },
        Case {
            label: "archived-failed",
            adapter: "native",
            queues: &[
                live("absent", "not_typed"),
                archived("failed", "may_have_been_typed"),
            ],
            refusal: None,
            finals: &[
                ("absent_tombstone_written", "not_typed"),
                ("failed", "may_have_been_typed"),
            ],
        },
        Case {
            label: "archived-processed",
            adapter: "native",
            queues: &[live("absent", "not_typed"), archived("processed", "typed")],
            refusal: Some("an undelivered request was typed"),
            finals: &[],
        },
        Case {
            label: "archived-unreadable",
            adapter: "native",
            queues: &[
                live("absent", "not_typed"),
                archived("unreadable", "unknown"),
            ],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        Case {
            label: "cloud",
            adapter: "agentcloud",
            queues: &[live("not_read_cloud", "unknown")],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        Case {
            label: "headless",
            adapter: "harness-wrapper",
            queues: &[live("not_read_headless", "unknown")],
            refusal: AMBIGUOUS,
            finals: &[],
        },
        Case {
            label: "journal-wait",
            adapter: "native",
            queues: &[],
            refusal: Some("a request target is in a rename or revive journal"),
            finals: &[],
        },
    ];
    for case in CASES {
        let label = case.label;
        let (registry, root, key) = fixture(&format!("deregister-matrix-{label}"), case.adapter);
        let queue = live_queue(&registry);
        let id = message_id(&key);
        match label {
            "absent" => {}
            "pending" | "cloud" | "headless" | "journal-wait" => {
                queue_item(&queue, "inbox", &id);
            }
            "pending-v2" => {
                queue_item(&queue, "inbox.v2", &id);
            }
            "cancelled" => {
                queue_item(&queue, "cancelled", &id);
            }
            "failed" => {
                queue_item(&queue, "failed", &id);
            }
            "inflight" => {
                queue_item(&queue, "inflight", &id);
            }
            // A damaged item, not one duplicated across phases: a
            // duplicate reads unreadable in the plan, but `cancel`
            // resolves it instead of blocking.
            "unreadable" => {
                fs::write(queue_item(&queue, "inbox", &id), "{").unwrap();
            }
            "processed-undelivered" => {
                queue_item(&queue, "processed", &id);
            }
            // The same processed copy once the request itself is
            // delivered. It stays open, because its replies are not
            // closed and none was sent.
            "delivered-copy" => {
                queue_item(&queue, "processed", &id);
                let state = BridgeState::inspect(&root).unwrap();
                state
                    .set_delivery_phase(&key, RequestPhase::Delivered, None)
                    .unwrap();
                drop(state);
            }
            "archived-pending"
            | "archived-absent"
            | "archived-cancelled"
            | "archived-inflight"
            | "archived-failed"
            | "archived-processed"
            | "archived-unreadable" => {
                let archived = registry.join("archive/lane-old-t-lane");
                crate::agent::create_private_directory(
                    &archived.join("queue"),
                    "test queue",
                    true,
                    true,
                )
                .unwrap();
                fs::write(
                    archived.join("agent.json"),
                    json!({
                        "name": "lane-old", "token": "t-lane",
                        "lifecycle": "stopped", "adapter": "native",
                    })
                    .to_string(),
                )
                .unwrap();
                let queue = archived.join("queue");
                match label {
                    "archived-absent" => {}
                    "archived-pending" => {
                        queue_item(&queue, "inbox", &id);
                    }
                    "archived-unreadable" => {
                        fs::write(queue_item(&queue, "inbox", &id), "{").unwrap();
                    }
                    other => {
                        queue_item(&queue, other.strip_prefix("archived-").unwrap(), &id);
                    }
                }
            }
            other => panic!("no setup for {other}"),
        }
        if label == "journal-wait" {
            let renames = registry.join(".renames");
            crate::agent::create_private_directory(&renames, "test journals", true, true).unwrap();
            fs::write(
                renames.join("j1.json"),
                json!({"old": "lane-old", "new": "lane-new", "token": "t-lane"}).to_string(),
            )
            .unwrap();
        }
        let queue_before = tree(&queue);
        let (report, code) = deregister(&options(&registry)).unwrap();
        let refused = case.refusal.is_some();
        assert_eq!(code, i32::from(refused), "{label}: {report}");
        assert!(report["stage"].is_null(), "{label}: {report}");
        assert_eq!(report["requires_write_off"], true, "{label}: {report}");
        let request = &report["plan"]["open_requests"][0];
        assert_eq!(request["key"], key, "{label}: {report}");
        assert_eq!(
            request["phase"],
            if label == "delivered-copy" {
                "delivered"
            } else {
                "pending"
            },
            "{label}: {report}"
        );
        assert_eq!(
            request["resolution"],
            if label == "journal-wait" {
                "journal-wait"
            } else {
                "renamed"
            },
            "{label}: {report}"
        );
        let planned: Vec<(String, String, String, String)> = request["queues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap().to_owned(),
                    row["agent"].as_str().unwrap().to_owned(),
                    row["state"].as_str().unwrap().to_owned(),
                    row["verdict"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected: Vec<(String, String, String, String)> = case
            .queues
            .iter()
            .map(|(kind, agent, state, verdict)| {
                (
                    (*kind).to_owned(),
                    (*agent).to_owned(),
                    (*state).to_owned(),
                    (*verdict).to_owned(),
                )
            })
            .collect();
        assert_eq!(planned, expected, "{label}: {report}");
        if let Some(refusal) = case.refusal {
            assert!(
                report["refused"].as_str().unwrap().contains(refusal),
                "{label}: {report}"
            );
        } else {
            assert!(report["refused"].is_null(), "{label}: {report}");
        }

        let apply = apply_options(&registry, &report);
        let destination = apply.archive_to.clone().unwrap();
        let (applied, code) = deregister(&apply).unwrap();
        if let Some(refusal) = case.refusal {
            assert_eq!(code, 1, "{label}: {applied}");
            assert!(
                applied["refused"].as_str().unwrap().contains(refusal),
                "{label}: {applied}"
            );
            assert!(root.is_dir(), "{label}: the state moved");
            assert!(
                !root.join("deregistration.json").exists() && !destination.exists(),
                "{label}: a refusal journaled something"
            );
            assert_eq!(tree(&queue), queue_before, "{label}: the queue changed");
            fs::remove_dir_all(registry).unwrap();
            continue;
        }
        assert_eq!(code, 0, "{label}: {applied}");
        assert_eq!(applied["stage"], "complete", "{label}: {applied}");
        assert!(!root.exists(), "{label}: the old place stands");
        let journal = read_journal(&destination);
        assert_eq!(
            finals(&journal),
            case.finals
                .iter()
                .map(|(state, verdict)| done(state, verdict))
                .collect::<Vec<_>>(),
            "{label}: {journal}"
        );
        let tombstone = queue.join("cancel").join(format!("{id}.json"));
        let reason = format!(
            "chat deregister {}",
            journal["deregistration_id"].as_str().unwrap()
        );
        match label {
            // The tombstone stands, so a copy that arrives later is
            // set aside too. It names the deregistration and nothing
            // about the reason the operator gave. The archived rows
            // share this check, because their live queue is absent.
            "absent" | "archived-absent" | "archived-cancelled" | "archived-inflight"
            | "archived-failed" => {
                let written: Value =
                    serde_json::from_slice(&fs::read(&tombstone).unwrap()).unwrap();
                assert_eq!(written["id"], id, "{label}: {written}");
                assert_eq!(written["reason"], reason, "{label}: {written}");
            }
            // Setting the item aside does the tombstone's work, so
            // the tombstone itself goes and the item carries the
            // deregistration in its detail.
            "pending" | "pending-v2" => {
                assert!(!tombstone.exists(), "{label}: the tombstone stands");
                let written: Value = serde_json::from_slice(
                    &fs::read(queue.join("cancelled").join(format!("{id}.json"))).unwrap(),
                )
                .unwrap();
                assert_eq!(written["cancel_detail"], reason, "{label}: {written}");
            }
            // `cancel` answers a cancelled or terminal copy before
            // it makes the cancel lane, and a processed row is final
            // in the journal before any queue write at all.
            "cancelled" | "failed" | "delivered-copy" => {
                assert!(
                    !queue.join("cancel").exists(),
                    "{label}: a tombstone went in"
                );
            }
            other => panic!("no disk check for {other}"),
        }
        fs::remove_dir_all(registry).unwrap();
    }
}

#[test]
fn deregister_an_unnamed_running_same_key_owner_protects_the_real_queue() {
    // The other bridge is running, lease and all, and nobody named
    // it as the successor (#3085). Discovery still calls it a
    // candidate, because judging ignores `.run.lock`, and reading
    // it takes only a shared state lock. Its copy protects the
    // queue id without covering the work, so the plan derives no
    // queue and the write-off flag is still needed. The pending
    // item gives protection something real to protect.
    let (registry, root, key) = fixture("deregister-matrix-running-owner", "native");
    let queue = live_queue(&registry);
    let item = queue_item(&queue, "inbox", &message_id(&key));
    let bytes = fs::read(&item).unwrap();
    let (owner, owner_root) = same_key_owner(&registry, &key);
    let _lease = owner.acquire_runner_lease().unwrap();

    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let request = &report["plan"]["open_requests"][0];
    assert_eq!(request["queue_id_protected"], true, "{report}");
    assert_eq!(request["successor_covered"], false, "{report}");
    assert_eq!(request["queues"], json!([]), "{report}");
    assert_eq!(report["requires_write_off"], true, "{report}");

    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    assert!(!root.exists() && destination.is_dir());
    assert_eq!(queue_rows(&read_journal(&destination)), Vec::<Value>::new());
    assert_eq!(fs::read(&item).unwrap(), bytes, "the item was touched");
    assert!(!queue.join("cancel").exists(), "a tombstone went in");
    // The owner never stopped running: its lease still refuses a
    // second holder.
    let lease_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(owner_root.join(".run.lock"))
        .unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&lease_file).is_err());
    drop(owner);
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_key_that_gains_an_owner_before_the_resume_is_protected() {
    // The owner rescan runs immediately before the first tombstone
    // of a run (#3085). On a first apply nothing syncs through the
    // hook between the plan re-proof and that scan, and an owner
    // added before the apply would only change the digest, so this
    // case is reached honestly on a resume: a sync failure blocks
    // the first apply with the row still open, the owner appears,
    // and the same command rescans. Adding the owner inside the
    // hook would test the opposite, because the window after the
    // scan is a named limit and the tombstone would rightly go in.
    let (registry, root, key) = fixture("deregister-matrix-owner-on-resume", "native");
    let queue = live_queue(&registry);
    let item = queue_item(&queue, "inbox", &message_id(&key));
    let bytes = fs::read(&item).unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["plan"]["open_requests"][0]["queue_id_protected"], false,
        "{report}"
    );
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let hook_queue = queue.clone();
    let hook = SyncHook::install(move |path| {
        if path == hook_queue {
            Err(eio())
        } else {
            Ok(())
        }
    });
    let (blocked, code) = deregister(&apply).unwrap();
    drop(hook);
    let stopped = assert_blocked(&blocked, code, "planned", "a queue race is unknown", &root);
    assert_eq!(finals(&stopped), [(None, None)], "{stopped}");
    assert!(!queue.join("cancel").exists(), "a tombstone went in");

    let (owner, owner_root) = same_key_owner(&registry, &key);
    drop(owner);
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&destination);
    assert_eq!(
        finals(&journal),
        [done("protected", "protected")],
        "{journal}"
    );
    let rows = queue_rows(&journal);
    let row = &rows[0];
    assert_eq!(row["protected"], true, "{journal}");
    assert_eq!(row["planned_state"], "pending", "{journal}");
    assert_eq!(fs::read(&item).unwrap(), bytes, "the item was touched");
    assert!(!queue.join("cancel").exists(), "a tombstone went in");
    assert!(owner_root.is_dir(), "the owner stands");
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_drain_race_after_the_journal_does_not_undo_the_write_off() {
    // The drain takes the item between the re-proof and the
    // tombstone (#3085). The hook fires on the queue-root sync that
    // ends `cancel`'s preparation, after every recheck and before
    // the tombstone, which is exactly where a drain can be.
    // `prepare` has already made the phase directories by then, and
    // the hook is one-shot because the cancel lane syncs the queue
    // root again. An item caught in flight gets its tombstone; one
    // the drain finished first is typed, and even that does not
    // undo a write-off the plan warned about.
    for (label, phase, state, verdict, tombstone) in [
        (
            "deregister-matrix-drain-race",
            "inflight",
            "inflight_tombstone_written",
            "may_have_been_typed",
            true,
        ),
        (
            "deregister-matrix-drain-finished",
            "processed",
            "processed",
            "typed",
            false,
        ),
    ] {
        let (registry, root, key) = fixture(label, "native");
        let queue = live_queue(&registry);
        let id = message_id(&key);
        queue_item(&queue, "inbox", &id);
        let (report, code) = deregister(&options(&registry)).unwrap();
        assert_eq!(code, 0, "{label}: {report}");
        let apply = apply_options(&registry, &report);
        let destination = apply.archive_to.clone().unwrap();

        let hook_queue = queue.clone();
        let hook_id = id.clone();
        let mut fired = false;
        let hook = SyncHook::install(move |path| {
            if !fired && path == hook_queue {
                fired = true;
                // As a drain does: the item leaves the inbox before
                // it is typed, and lands where typing left it.
                fs::rename(
                    hook_queue.join("inbox").join(format!("{hook_id}.json")),
                    hook_queue.join(phase).join(format!("{hook_id}.json")),
                )
                .unwrap();
            }
            Ok(())
        });
        let (applied, code) = deregister(&apply).unwrap();
        drop(hook);
        assert_eq!(code, 0, "{label}: {applied}");
        assert_eq!(applied["stage"], "complete", "{label}: {applied}");
        assert!(!root.exists(), "{label}");
        let journal = read_journal(&destination);
        assert_eq!(
            finals(&journal),
            [done(state, verdict)],
            "{label}: {journal}"
        );
        assert!(
            queue.join(phase).join(format!("{id}.json")).is_file(),
            "{label}"
        );
        assert_eq!(
            queue.join("cancel").join(format!("{id}.json")).is_file(),
            tombstone,
            "{label}"
        );
        fs::remove_dir_all(registry).unwrap();
    }

    // The cheaper half of the same race: a drain holds the delivery
    // lock but has not taken the item yet. The plan does not change,
    // because reading the queue takes no lock, and the item stays
    // pending under its tombstone for the drain to set aside. The
    // delivery lock is unregistered on purpose, so a second
    // description on this same thread really contends.
    let (registry, _root, key) = fixture("deregister-matrix-drain-holds-queue", "native");
    let queue = live_queue(&registry);
    let id = message_id(&key);
    let item = queue_item(&queue, "inbox", &id);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let _drain = agent_queue::queue::lock_delivery(
        &queue,
        agent_queue::queue::directory_identity(&queue).unwrap(),
        &agent_queue::fsio::Blocking,
    )
    .unwrap();
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&destination);
    assert_eq!(
        finals(&journal),
        [done("pending_tombstone_written", "may_have_been_typed")],
        "{journal}"
    );
    assert!(item.is_file(), "the item stays pending");
    assert!(queue.join("cancel").join(format!("{id}.json")).is_file());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_an_unknown_queue_race_blocks_at_75_and_resumes_after_repair() {
    // The item is damaged after the re-proof, at the same sync the
    // drain race uses (#3085). A drain move cannot explain what the
    // settled look saw, however often it looks, so the race is
    // unknown and the apply blocks with the journal standing and no
    // tombstone written. The block is not terminal: repairing the
    // item and rerunning the identical command finishes it.
    let (registry, root, key) = fixture("deregister-matrix-unknown-race", "native");
    let queue = live_queue(&registry);
    let id = message_id(&key);
    let item = queue_item(&queue, "inbox", &id);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let hook_queue = queue.clone();
    let hook_item = item.clone();
    let mut fired = false;
    let hook = SyncHook::install(move |path| {
        if !fired && path == hook_queue {
            fired = true;
            fs::write(&hook_item, "{").unwrap();
        }
        Ok(())
    });
    let (blocked, code) = deregister(&apply).unwrap();
    drop(hook);
    let stopped = assert_blocked(&blocked, code, "planned", "a queue race is unknown", &root);
    assert_eq!(finals(&stopped), [(None, None)], "{stopped}");
    assert!(root.is_dir() && !destination.exists(), "the state moved");
    assert!(!queue.join("cancel").exists(), "a tombstone went in");

    // Rerunning without a repair blocks again, honestly, and still
    // moves nothing.
    let (blocked, code) = deregister(&apply).unwrap();
    assert_blocked(&blocked, code, "planned", "a queue race is unknown", &root);
    assert!(root.is_dir() && !destination.exists(), "the state moved");

    queue_item(&queue, "inbox", &id);
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&destination);
    assert_eq!(
        finals(&journal),
        [done("set_aside_untyped", "not_typed")],
        "{journal}"
    );
    assert!(journal["blocked_reason"].is_null(), "{journal}");
    assert!(queue.join("cancelled").join(format!("{id}.json")).is_file());
    fs::remove_dir_all(registry).unwrap();
}

/// A publish blocked inside its helper, without a thread or a
/// timeout: `publish_one` drops the state lock before the transport
/// call but keeps the cached mutation gate, so deregister called
/// from `send` meets exactly the locks a second process would.
struct BlockedHelper {
    dry: DeregisterOptions,
    apply: DeregisterOptions,
    seen: Vec<(Value, i32)>,
}

impl ReplyTransport for BlockedHelper {
    fn send(
        &mut self,
        _submission: ReplySubmission<'_>,
    ) -> std::result::Result<String, OutboundFailure> {
        if self.seen.is_empty() {
            for command in [self.dry.clone(), self.apply.clone()] {
                self.seen.push(deregister(&command).unwrap());
            }
        }
        Ok("messages/reply-1".to_owned())
    }
}

#[test]
fn deregister_refuses_while_a_publish_is_blocked_in_its_helper() {
    let (registry, root, key) = fixture("deregister-matrix-blocked-publish", "native");
    store_reply(&root, &key);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["plan"]["open_work"]["unsent_replies"]["count"], 1,
        "{report}"
    );
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let state = BridgeState::inspect(&root).unwrap();
    let mut helper = BlockedHelper {
        dry: options(&registry),
        apply: apply.clone(),
        seen: Vec::new(),
    };
    let sent = state.publish_one(&key, &mut helper).unwrap();
    drop(state);
    assert_eq!(sent.as_deref(), Some("messages/reply-1"));
    assert_eq!(helper.seen.len(), 2, "the helper ran both commands");
    for (refused, code) in &helper.seen {
        assert_eq!(*code, 1, "{refused}");
        assert_eq!(
            refused["refused"],
            "a bridge mutation is in flight (its mutation gate is held); nothing was changed",
            "{refused}"
        );
    }
    assert!(!root.join("deregistration.json").exists());
    assert!(!destination.exists());

    // Once the publish finishes, the plan it was made from is stale:
    // the reply is sent now, and the apply must not archive by a
    // digest that never saw that.
    let (stale, code) = deregister(&apply).unwrap();
    assert_eq!(code, 1, "{stale}");
    assert!(
        stale["refused"]
            .as_str()
            .unwrap()
            .contains("the plan changed since the dry run; review this plan"),
        "{stale}"
    );
    assert_eq!(
        stale["plan"]["open_work"]["unsent_replies"]["count"], 0,
        "{stale}"
    );
    assert!(root.is_dir() && !root.join("deregistration.json").exists());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_refuses_a_reply_stored_since_the_dry_run() {
    // The apply re-proves the whole plan before it journals
    // anything (#3085), and the unsent-reply evidence is part of
    // that proof.
    let (registry, root, key) = fixture("deregister-matrix-reply-since-dry", "native");
    let queue = live_queue(&registry);
    queue_item(&queue, "inbox", &message_id(&key));
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    store_reply(&root, &key);

    let (stale, code) = deregister(&apply).unwrap();
    assert_eq!(code, 1, "{stale}");
    assert!(
        stale["refused"]
            .as_str()
            .unwrap()
            .contains("the plan changed since the dry run; review this plan"),
        "{stale}"
    );
    assert_eq!(
        stale["plan"]["open_work"]["unsent_replies"]["count"], 1,
        "the fresh plan is in the report: {stale}"
    );
    assert_ne!(stale["plan_sha256"], report["plan_sha256"]);
    assert!(root.is_dir() && !root.join("deregistration.json").exists());
    assert!(!destination.exists() && !queue.join("cancel").exists());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_fences_a_reply_that_arrives_during_the_apply() {
    // The journal already stands when the first queue write runs, so
    // a reply stored at that point meets the fence before any flock
    // (#3085). It cannot deadlock, and it cannot land in state that
    // is on its way to the archive.
    let (registry, root, key) = fixture("deregister-matrix-reply-during-apply", "native");
    let queue = live_queue(&registry);
    queue_item(&queue, "inbox", &message_id(&key));
    let nonce = reply_nonce(&root, &key);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let seen: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let hook_seen = Rc::clone(&seen);
    let hook_queue = queue.clone();
    let hook_root = root.clone();
    let hook_key = key.clone();
    let mut fired = false;
    let hook = SyncHook::install(move |path| {
        if !fired && path == hook_queue {
            fired = true;
            let state = BridgeState::inspect(&hook_root).unwrap();
            let outcome = state
                .submit_reply(&hook_key, &format!("{nonce}_1"), "an answer")
                .map(|_| "stored".to_owned())
                .unwrap_or_else(|error| error.to_string());
            *hook_seen.borrow_mut() = Some(outcome);
        }
        Ok(())
    });
    let (applied, code) = deregister(&apply).unwrap();
    drop(hook);
    let outcome = seen.borrow_mut().take().expect("the reply was attempted");
    assert!(
        outcome.contains("holds a deregistration journal")
            && outcome.contains("it is not a live bridge"),
        "{outcome}"
    );
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    assert_eq!(
        fs::read_dir(destination.join("replies")).unwrap().count(),
        0,
        "no reply landed in the archive"
    );
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_tombstone_whose_sync_failed_resumes_as_its_own() {
    // A crash between the tombstone and its journal sync (#3085):
    // the tombstone is already hard-linked when its directory sync
    // fails, so the apply blocks with the row still open and its own
    // tombstone standing. The resume recognises that tombstone by
    // the deregistration id in it, and the verdict is never a
    // reconstructed `not_typed`, because the run that could have
    // proved that is gone. The item stays pending under it.
    let (registry, root, key) = fixture("deregister-matrix-tombstone-sync", "native");
    let queue = live_queue(&registry);
    let id = message_id(&key);
    let item = queue_item(&queue, "inbox", &id);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let cancel = queue.join("cancel");
    let hook = SyncHook::install(move |path| if path == cancel { Err(eio()) } else { Ok(()) });
    let (blocked, code) = deregister(&apply).unwrap();
    drop(hook);
    let stopped = assert_blocked(&blocked, code, "planned", "a queue race is unknown", &root);
    assert_eq!(finals(&stopped), [(None, None)], "{stopped}");
    let tombstone: Value =
        serde_json::from_slice(&fs::read(queue.join("cancel").join(format!("{id}.json"))).unwrap())
            .unwrap();
    assert_eq!(
        tombstone["reason"],
        format!(
            "chat deregister {}",
            stopped["deregistration_id"].as_str().unwrap()
        ),
        "{tombstone}"
    );
    assert!(root.is_dir() && !destination.exists(), "the state moved");

    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&destination);
    assert_eq!(
        finals(&journal),
        [done("own_tombstone", "may_have_been_typed")],
        "{journal}"
    );
    assert!(item.is_file(), "the item stays pending under the tombstone");
    assert!(queue.join("cancel").join(format!("{id}.json")).is_file());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_crash_after_some_queue_writes_keeps_the_rows_it_finished() {
    // After a rename the bridge delivers by the recorded name, so a
    // reused `lane-old` holds a second copy (#3085). The plan
    // carries `lane-new` first and the reused name second, and the
    // crash lands on the second queue's sync: one row final in the
    // journal, one still open. The resume finishes the open row
    // without rewriting the verdict the first run proved.
    let (registry, root, key) = fixture("deregister-matrix-some-queue-writes", "native");
    add_agent(&registry, "lane-old", "t-other", "native");
    let queue = live_queue(&registry);
    let reused = registry.join("agents/lane-old/queue");
    let id = message_id(&key);
    queue_item(&queue, "inbox", &id);
    queue_item(&reused, "inbox", &id);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let agents: Vec<String> = report["plan"]["open_requests"][0]["queues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["agent"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(agents, ["lane-new", "lane-old"], "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();

    let hook_queue = reused.clone();
    let hook = SyncHook::install(move |path| {
        if path == hook_queue {
            Err(eio())
        } else {
            Ok(())
        }
    });
    let (blocked, code) = deregister(&apply).unwrap();
    drop(hook);
    let stopped = assert_blocked(&blocked, code, "planned", "a queue race is unknown", &root);
    assert_eq!(
        finals(&stopped),
        [done("set_aside_untyped", "not_typed"), (None, None)],
        "{stopped}"
    );
    let finished_row = queue_rows(&stopped)[0].clone();
    assert!(queue.join("cancelled").join(format!("{id}.json")).is_file());
    assert!(reused.join("inbox").join(format!("{id}.json")).is_file());
    assert!(!reused.join("cancel").exists());

    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&destination);
    assert_eq!(
        finals(&journal),
        [
            done("set_aside_untyped", "not_typed"),
            done("set_aside_untyped", "not_typed")
        ],
        "{journal}"
    );
    assert_eq!(queue_rows(&journal)[0], finished_row, "{journal}");
    assert!(reused
        .join("cancelled")
        .join(format!("{id}.json"))
        .is_file());
    fs::remove_dir_all(registry).unwrap();
}

/// An apply blocked at `queues_done` with an empty directory
/// standing where the destination should be. The hook makes that
/// directory during the queue write, so the re-proof still saw the
/// destination absent and only the no-replace rename meets it.
fn blocked_before_rename(label: &str) -> (PathBuf, PathBuf, DeregisterOptions, PathBuf) {
    let (registry, root, key) = fixture(label, "native");
    let queue = live_queue(&registry);
    queue_item(&queue, "inbox", &message_id(&key));
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let blocker = destination.clone();
    let mut fired = false;
    let hook = SyncHook::install(move |path| {
        if !fired && path == queue {
            fired = true;
            fs::create_dir(&blocker).unwrap();
        }
        Ok(())
    });
    let (blocked, code) = deregister(&apply).unwrap();
    drop(hook);
    let stopped = assert_blocked(
        &blocked,
        code,
        "queues_done",
        "the archive rename failed",
        &root,
    );
    assert_eq!(
        finals(&stopped),
        [done("set_aside_untyped", "not_typed")],
        "{stopped}"
    );
    assert_eq!(claim_outcomes(&stopped), [None], "{stopped}");
    assert!(root.is_dir() && destination.is_dir());
    (registry, root, apply, destination)
}

#[test]
fn deregister_resumes_before_the_rename_and_after_it() {
    // There is no observable "during" to test, because the rename
    // is one `renameat2` call (#3085). Before it, the journal
    // stands at the old place with the queues done, and removing
    // the blocker lets the same command carry on.
    let (registry, root, apply, destination) =
        blocked_before_rename("deregister-matrix-before-rename");
    fs::remove_dir(&destination).unwrap();
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    assert!(!root.exists() && destination.is_dir());
    assert_eq!(
        claim_outcomes(&read_journal(&destination)),
        [Some("removed_by_rename".to_owned())]
    );
    fs::remove_dir_all(registry).unwrap();

    // After it, the state stands at the destination while its
    // journal still says `queues_done`, which is the state a crash
    // just past the rename leaves. Moving the directory by hand
    // here reproduces that state exactly; no journal is rewound.
    // The destination journal wins, the rename step skips, and the
    // run completes.
    let (registry, root, apply, destination) =
        blocked_before_rename("deregister-matrix-after-rename");
    fs::remove_dir(&destination).unwrap();
    fs::rename(&root, &destination).unwrap();
    assert_eq!(read_journal(&destination)["stage"], "queues_done");
    let (applied, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    assert!(!root.exists() && destination.is_dir());
    let journal = read_journal(&destination);
    assert_eq!(
        claim_outcomes(&journal),
        [Some("removed_by_rename".to_owned())],
        "{journal}"
    );
    assert!(journal["blocked_reason"].is_null(), "{journal}");
    fs::remove_dir_all(registry).unwrap();
}

/// The claim shapes with a request in them: index first, because
/// claims sort by kind, then the registry entry — a link to
/// `state-elsewhere`, or the state directory itself.
struct ClaimFixture {
    registry: PathBuf,
    root: PathBuf,
    state: PathBuf,
    index: PathBuf,
    apply: DeregisterOptions,
    destination: PathBuf,
}

fn claim_fixture(label: &str, linked: bool) -> ClaimFixture {
    let (registry, root, key) = fixture(label, "native");
    queue_item(&live_queue(&registry), "inbox", &message_id(&key));
    let state = if linked {
        let state = registry.join("state-elsewhere");
        fs::rename(&root, &state).unwrap();
        std::os::unix::fs::symlink(&state, &root).unwrap();
        state
    } else {
        root.clone()
    };
    let index = registry.with_file_name(format!(
        "{}-index",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    index_entry(&index, &state, &registry);
    let mut dry = options(&registry);
    dry.index = Some(index.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{label}: {report}");
    assert_eq!(
        claim_kinds(&report),
        [
            "index",
            if linked {
                "registry_link"
            } else {
                "registry_directory"
            }
        ],
        "{label}: {report}"
    );
    let mut apply = apply_options(&registry, &report);
    apply.index = Some(index.clone());
    let destination = apply.archive_to.clone().unwrap();
    ClaimFixture {
        registry,
        root,
        state,
        index,
        apply,
        destination,
    }
}

impl ClaimFixture {
    fn cleanup(self) {
        fs::remove_dir_all(&self.index).unwrap();
        fs::remove_dir_all(self.registry).unwrap();
    }
}

#[test]
fn deregister_resumes_during_link_and_index_removal() {
    // Claims sort index first, so sealing `registry/bridges` lets
    // the index removal succeed and reach the journal before the
    // link removal fails (#3085). The state has already renamed out
    // of `state-elsewhere` by then, which is why this is a genuine
    // mid-removal crash and not a rewound one: a recreated link
    // would carry a new inode, and the resume would block on a
    // claim still claiming the bridge in an altered form.
    let fixture = claim_fixture("deregister-matrix-claim-removal", true);
    let sealed = Sealed::directory(&fixture.registry.join("bridges"));
    let (blocked, code) = deregister(&fixture.apply).unwrap();
    let stopped = assert_blocked(
        &blocked,
        code,
        "renamed",
        "cannot remove claim",
        &fixture.destination,
    );
    assert_eq!(
        claim_outcomes(&stopped),
        [Some("removed".to_owned()), None],
        "{stopped}"
    );
    assert!(!fixture.index.join("old.json").exists());
    assert!(
        fs::symlink_metadata(&fixture.root).is_ok(),
        "the link stands"
    );
    assert!(!fixture.state.exists() && fixture.destination.is_dir());

    sealed.restore();
    let (applied, code) = deregister(&fixture.apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    assert_eq!(
        claim_outcomes(&read_journal(&fixture.destination)),
        [Some("removed".to_owned()), Some("removed".to_owned())]
    );
    assert!(
        fs::symlink_metadata(&fixture.root).is_err(),
        "the link is gone"
    );
    drop(sealed);
    fixture.cleanup();

    // The other boundary: a crash after the index unlink but before
    // its journal write. Sealing the index blocks the run with both
    // outcomes still null, and deleting the entry by hand leaves
    // exactly what that crash would. The resume records `absent`,
    // because a claim that is gone is done.
    let fixture = claim_fixture("deregister-matrix-index-absent", true);
    let sealed = Sealed::directory(&fixture.index);
    let (blocked, code) = deregister(&fixture.apply).unwrap();
    let stopped = assert_blocked(
        &blocked,
        code,
        "renamed",
        "cannot remove claim",
        &fixture.destination,
    );
    assert_eq!(claim_outcomes(&stopped), [None, None], "{stopped}");
    assert!(fixture.index.join("old.json").is_file());
    assert!(
        fs::symlink_metadata(&fixture.root).is_ok(),
        "the link stands"
    );

    sealed.restore();
    fs::remove_file(fixture.index.join("old.json")).unwrap();
    let (applied, code) = deregister(&fixture.apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&fixture.destination);
    assert_eq!(
        claim_outcomes(&journal),
        [Some("absent".to_owned()), Some("removed".to_owned())],
        "{journal}"
    );
    assert!(
        fs::symlink_metadata(&fixture.root).is_err(),
        "the link is gone"
    );
    drop(sealed);
    fixture.cleanup();
}

#[test]
fn deregister_leaves_a_new_bridge_at_the_old_place_untouched() {
    // A new bridge takes the old name while the deregistration sits
    // blocked (#3085). The index entry still names that place, but
    // it resolves to a different inode now, so the resume records
    // it superseded and touches neither the entry nor the bridge
    // behind it. The subject still stands at the destination, so
    // the new directory cannot have reused its inode.
    let fixture = claim_fixture("deregister-matrix-new-bridge", false);
    let sealed = Sealed::directory(&fixture.index);
    let (blocked, code) = deregister(&fixture.apply).unwrap();
    let stopped = assert_blocked(
        &blocked,
        code,
        "renamed",
        "cannot remove claim",
        &fixture.destination,
    );
    assert_eq!(claim_outcomes(&stopped), [None, None], "{stopped}");
    assert!(!fixture.root.exists(), "the old place is empty");
    sealed.restore();

    drop(BridgeState::initialize(&fixture.root, config()).unwrap());
    let new_bridge = tree(&fixture.root);
    let index_bytes = fs::read(fixture.index.join("old.json")).unwrap();
    let (applied, code) = deregister(&fixture.apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&fixture.destination);
    assert_eq!(
        claim_outcomes(&journal),
        [
            Some("superseded".to_owned()),
            Some("removed_by_rename".to_owned())
        ],
        "{journal}"
    );
    assert_eq!(tree(&fixture.root), new_bridge, "the new bridge changed");
    assert_eq!(
        fs::read(fixture.index.join("old.json")).unwrap(),
        index_bytes,
        "the index entry changed"
    );
    drop(sealed);
    fixture.cleanup();

    // Through a link, both claims are superseded: the index names
    // `state-elsewhere` and the link points there, and a new bridge
    // is what stands there now.
    let fixture = claim_fixture("deregister-matrix-new-linked-bridge", true);
    let sealed = Sealed::directory(&fixture.index);
    let (blocked, code) = deregister(&fixture.apply).unwrap();
    assert_blocked(
        &blocked,
        code,
        "renamed",
        "cannot remove claim",
        &fixture.destination,
    );
    sealed.restore();
    drop(BridgeState::initialize(&fixture.state, config()).unwrap());
    let new_bridge = tree(&fixture.state);
    let index_bytes = fs::read(fixture.index.join("old.json")).unwrap();
    let (applied, code) = deregister(&fixture.apply).unwrap();
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["stage"], "complete", "{applied}");
    let journal = read_journal(&fixture.destination);
    assert_eq!(
        claim_outcomes(&journal),
        [Some("superseded".to_owned()), Some("superseded".to_owned())],
        "{journal}"
    );
    assert_eq!(tree(&fixture.state), new_bridge, "the new bridge changed");
    assert_eq!(fs::read_link(&fixture.root).unwrap(), fixture.state);
    assert_eq!(
        fs::read(fixture.index.join("old.json")).unwrap(),
        index_bytes,
        "the index entry changed"
    );
    drop(sealed);
    fixture.cleanup();
}
