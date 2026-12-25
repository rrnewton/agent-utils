//! The pin inside `save`: a journal that reserves a lane's name
//! (only a revive journal pins exact bytes by digest) or a
//! departure that owns its record refuses every writer that
//! doesn't own it,
//! automatic passes skip the lane and say so, and no creation
//! takes a name a journal reserved.

use super::*;
use crate::subagents::coordination::write_departure;

fn registry(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

fn bytes(fixture: &Fixture, name: &str) -> Vec<u8> {
    fs::read(registry(fixture).join(format!("agents/{name}/agent.json"))).unwrap()
}

/// A second live record cloned from the started worker, under its
/// own name, token, and pane, with no session of its own.
fn put(fixture: &Fixture, name: &str) {
    let mut value =
        agent::read_private_json(&registry(fixture).join("agents/worker/agent.json")).unwrap();
    value["name"] = json!(name);
    value["token"] = json!(format!("{name}-generation"));
    value["pane_id"] = json!(format!("{name}-pane"));
    value["tab_id"] = json!(format!("{name}-tab"));
    value["terminal_id"] = Value::Null;
    null_session_fields(&mut value);
    for key in ["created_by", "managed_by", "unowned", "finished"] {
        value.as_object_mut().unwrap().remove(key);
    }
    let directory = registry(fixture).join("agents").join(name);
    agent::create_private_directory(&directory, "test agent", false, false).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
}

fn restart_journal(fixture: &Fixture, file_token: &str, document: Value) {
    let directory = registry(fixture).join(".restarts");
    agent::create_private_directory(&directory, "restart journal directory", true, true).unwrap();
    agent::atomic_json(&directory.join(format!("{file_token}.json")), &document).unwrap();
}

/// An ordinary restart that crashed with the exit typed.
fn exiting(fixture: &Fixture, manager: &ManagedAgents<'_, Fake>, name: &str) {
    let token = manager.read_record(name).unwrap().token;
    restart_journal(
        fixture,
        &token,
        json!({
            "schema": "agentctl-restart/v1", "name": name, "old_token": token,
            "session": "session-1", "started_at": unix_seconds() - 60.0,
            "phase": "exiting",
        }),
    );
}

// A replace still in `planned`: its target already exists on
// paper, so both the old name and `new_name` stand reserved.
fn planned_replace(fixture: &Fixture, manager: &ManagedAgents<'_, Fake>, name: &str) {
    let token = manager.read_record(name).unwrap().token;
    restart_journal(
        fixture,
        &token,
        json!({
            "schema": "agentctl-restart/v1", "name": name, "token": token,
            "session": "session-1", "session_transcript": null,
            "started_at": unix_seconds() - 60.0,
            "harness_switch": {"from_harness": "claude", "harness": "muse",
                "arguments": [], "brief": null, "old_record": {}},
            "replace": {"new_name": format!("{name}-next"), "profile": null,
                "cwd": null, "model": null, "purpose": "the span",
                "managed_by": null, "takes_reports": false},
            "phase": "planned",
        }),
    );
}

fn revive_journal(fixture: &Fixture, manager: &ManagedAgents<'_, Fake>, name: &str) {
    use std::os::unix::fs::MetadataExt as _;
    let record = manager.read_record(name).unwrap();
    let digest = format!("{:x}", Sha256::digest(bytes(fixture, name)));
    let journals = registry(fixture).join(".revives");
    agent::create_private_directory(&journals, "revive journals", false, false).unwrap();
    let metadata = fs::metadata(registry(fixture).join("agents").join(name)).unwrap();
    agent::atomic_json(
        &journals.join(format!("{}.json", record.token)),
        &json!({
            "schema": "agentctl-revive/v1", "name": name,
            "old_token": record.token, "new_token": format!("{name}-next"),
            "phase": "ready", "started_at": 1.0,
            "old_directory_device": metadata.dev(),
            "old_directory_inode": metadata.ino(),
            "new_directory_device": metadata.dev(),
            "new_directory_inode": metadata.ino() + 1,
            "old_record_sha256": digest, "stopped_record_sha256": digest,
            "ready_record_sha256": digest,
            "proof": {"kind": "missing", "pane_id": record.pane_id,
                      "tab_id": record.tab_id, "workspace_id": "workspace",
                      "cwd": fixture.root.display().to_string(),
                      "terminal_id": null, "reported_agent": null,
                      "reported_session_agent": null, "reported_session_value": null,
                      "shell": null, "shell_executable": null},
        }),
    )
    .unwrap();
}

fn rename_journal(manager: &ManagedAgents<'_, Fake>, name: &str) {
    let record = manager.read_record(name).unwrap();
    manager
        .write_rename_journal(&RenameJournal {
            token: record.token.clone(),
            old: record.name.clone(),
            new: format!("{name}-renamed"),
            adapter: record.adapter.clone(),
            pane_id: record.pane_id.clone().unwrap(),
            tab_id: record.tab_id.clone().unwrap(),
            terminal_id: record.terminal_id.clone(),
            workspace_id: record.workspace_id.clone(),
            journal_id: new_journal_id().unwrap(),
            started_at: unix_seconds(),
            keep_alias_until: None,
            bindings_action: None,
            binding_bridges: Vec::new(),
            bindings_unchecked: Vec::new(),
            binding_scope: false,
            binding_targets: None,
        })
        .unwrap();
}

/// A changed copy of `name`'s record, ready for a writer to save.
fn changed(manager: &ManagedAgents<'_, Fake>, name: &str) -> AgentRecord {
    let mut record = manager.read_record(name).unwrap();
    record.paused = true;
    record
}

#[test]
fn guarded_save_refuses_every_pin_kind_and_the_owner_form_writes() {
    // One scene per kind, because `load` knows only two of them: a
    // refusal under a restart journal or a departure can't be the
    // load refusal a revive or rename journal gives for free.
    for (kind, needle) in [
        ("revive", "pending revive journal"),
        ("rename", "pending rename journal"),
        ("restart", "pending restart journal"),
        ("replace", "pending restart journal"),
        ("departure", "departure marker for its current token"),
        ("malformed", "malformed departure"),
    ] {
        let fixture = Fixture::new();
        fixture.start(None);
        let manager = fixture.manager();
        let token = manager.read_record("worker").unwrap().token;
        match kind {
            "revive" => revive_journal(&fixture, &manager, "worker"),
            "rename" => {
                rename_journal(&manager, "worker");
                put(&fixture, "worker-renamed");
            }
            "restart" => exiting(&fixture, &manager, "worker"),
            "replace" => {
                planned_replace(&fixture, &manager, "worker");
                put(&fixture, "worker-next");
            }
            "departure" => {
                write_departure(&registry(&fixture), "worker", &token).unwrap();
            }
            _ => {
                let directory = registry(&fixture).join("departures");
                agent::create_private_directory(&directory, "departures", true, true).unwrap();
                fs::write(directory.join("broken.json"), "{no").unwrap();
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(
                    directory.join("broken.json"),
                    fs::Permissions::from_mode(0o600),
                )
                .unwrap();
            }
        }
        let before = bytes(&fixture, "worker");
        let error = manager
            .save(&changed(&manager, "worker"))
            .unwrap_err()
            .to_string();
        assert!(error.contains(needle), "{kind}: {error}");
        assert_eq!(bytes(&fixture, "worker"), before, "{kind}");
        // Both names of a rename and of a replace stand reserved,
        // not just the lane that still holds the record.
        for other in match kind {
            "rename" => vec!["worker-renamed"],
            "replace" => vec!["worker-next"],
            _ => Vec::new(),
        } {
            let other_before = bytes(&fixture, other);
            assert!(
                manager.save(&changed(&manager, other)).is_err(),
                "{kind} {other}"
            );
            assert_eq!(bytes(&fixture, other), other_before, "{kind} {other}");
        }
        // The automatic form reports the same pin as a skip, a
        // malformed marker included, rather than failing its pass.
        let skipped = manager
            .save_skipping_pinned(&changed(&manager, "worker"))
            .unwrap();
        assert!(
            skipped
                .as_ref()
                .is_some_and(|reason| reason.contains(needle)),
            "{kind}: {skipped:?}"
        );
        assert_eq!(bytes(&fixture, "worker"), before, "{kind}");
        // The route that owns the pin still writes.
        manager.save_as_owner(&changed(&manager, "worker")).unwrap();
        assert!(manager.read_record("worker").unwrap().paused, "{kind}");
    }

    // A marker for an earlier generation pins nobody: the successor
    // answers to that token through its former tokens, and it must
    // not depart for ever.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    write_departure(&registry(&fixture), "worker", "worker-earlier").unwrap();
    manager.save(&changed(&manager, "worker")).unwrap();
    assert!(manager.read_record("worker").unwrap().paused);
    assert_eq!(
        manager
            .save_skipping_pinned(&changed(&manager, "worker"))
            .unwrap(),
        None
    );
}

#[test]
fn session_follow_skips_a_departing_lane_by_name() {
    // The watcher's writer: the pane rotated its session, and the
    // follow would rebind the queue and rewrite the record the
    // departure owns. It skips instead, with the reason the
    // watcher puts in its session_follow rows.
    let fixture = Fixture::new();
    fixture.adopt();
    let manager = fixture.manager();
    manager.anchor("foreign", false, None).unwrap();
    let record = manager.read_record("foreign").unwrap();
    fixture.client.command_lines.lock().unwrap().insert(
        record.harness_identity.as_ref().unwrap().pid,
        vec!["/opt/bin/codex".into()],
    );
    let queue = manager.queue("foreign").unwrap();
    agent::enqueue(&queue, "retained input", Some("pending")).unwrap();
    let pending = fs::read(queue.join("inbox/pending.json")).unwrap();
    write_departure(&registry(&fixture), "foreign", &record.token).unwrap();
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".into()), Some("compacted-session".into())));
    let before = bytes(&fixture, "foreign");
    let error = manager
        .follow_observed_session("foreign")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("session follow skipped") && error.contains("departing"),
        "{error}"
    );
    assert_eq!(bytes(&fixture, "foreign"), before);
    assert_eq!(fs::read(queue.join("inbox/pending.json")).unwrap(), pending);

    // The same scene without the marker follows the rotation, so
    // the skip above is the pin and nothing else.
    let fixture = Fixture::new();
    fixture.adopt();
    let manager = fixture.manager();
    manager.anchor("foreign", false, None).unwrap();
    let record = manager.read_record("foreign").unwrap();
    fixture.client.command_lines.lock().unwrap().insert(
        record.harness_identity.as_ref().unwrap().pid,
        vec!["/opt/bin/codex".into()],
    );
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("codex".into()), Some("compacted-session".into())));
    assert!(manager.follow_observed_session("foreign").unwrap());
}

/// What a fake Muse writes when it starts; returns the session lock.
/// The lock names `record`'s own runtime pid, because capture
/// attributes a held session by that line: a lock naming a peer is
/// the peer's session however many processes hold the file open.
fn muse_lock(fixture: &Fixture, id: &str, record: &AgentRecord) -> PathBuf {
    let pid = record
        .harness_anchor()
        .or(record.custom_process_identity.as_ref())
        .expect("a started muse lane pins its process")
        .pid;
    let dir = fixture.root.join("data/muse/sessions/2026/11/06").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.jsonl"), "").unwrap();
    let lock = dir.join(".session.lock");
    fs::write(&lock, format!("pid={pid}\nhost=localhost\n")).unwrap();
    lock
}

struct PretendHeld;

impl Drop for PretendHeld {
    fn drop(&mut self) {
        crate::subagents::revive::HELD_FILES.with(|cell| *cell.borrow_mut() = None);
    }
}

#[must_use]
fn pretend_held(files: Vec<PathBuf>) -> PretendHeld {
    crate::subagents::revive::HELD_FILES.with(|cell| *cell.borrow_mut() = Some(files));
    PretendHeld
}

#[test]
fn doctor_skips_a_departing_lane_by_name_and_repairs_its_neighbour() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let leaving_id = "22222222-2222-4222-8222-222222222222";
    let id = "33333333-3333-4333-8333-333333333333";
    {
        let _none = pretend_held(Vec::new());
        for name in ["leaving", "worker"] {
            fixture
                .manager()
                .start(
                    name,
                    &fixture.root,
                    StartOptions {
                        harness: "muse".to_owned(),
                        harness_args: vec!["--approval-mode=never".to_owned()],
                        ..StartOptions::default()
                    },
                )
                .unwrap();
            assert!(fixture
                .manager()
                .read_record(name)
                .unwrap()
                .native_session
                .is_none());
        }
    }
    let manager = fixture.manager();
    let leaving = manager.read_record("leaving").unwrap();
    // One held session per lane, each lock naming its own runtime:
    // the fresh presentations give the lanes different pids, so a
    // single lock could only ever be one lane's session, and the
    // departing lane needs a real capture for its skip to mean the
    // pin refused a write rather than a capture finding nothing.
    let locks = vec![
        muse_lock(&fixture, leaving_id, &leaving),
        muse_lock(&fixture, id, &manager.read_record("worker").unwrap()),
    ];
    write_departure(&registry(&fixture), "leaving", &leaving.token).unwrap();
    let before = bytes(&fixture, "leaving");
    let _held = pretend_held(locks);
    let report = manager.doctor_repairing(false, true).unwrap();
    let row = |name: &str| {
        report["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no doctor row for {name}: {report}"))
            .clone()
    };
    // One pinned lane is one row's reported skip. The pass still
    // judged the neighbour and recorded its session.
    let skipped = row("leaving");
    assert!(
        skipped["repair_skipped"]
            .as_str()
            .is_some_and(|reason| reason.contains("departing")),
        "{skipped}"
    );
    assert_eq!(bytes(&fixture, "leaving"), before);
    assert_eq!(row("worker")["native_session_repaired"], json!(id));
    assert_eq!(
        manager
            .read_record("worker")
            .unwrap()
            .native_session
            .unwrap()
            .value,
        id
    );
}

#[test]
fn creation_refuses_a_replaces_new_name_before_any_side_effect() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    planned_replace(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    let directory = registry(&fixture).join("agents/worker-next");

    // Headless start, which checked no journal at all: no record,
    // no directory, and the refusal names the replace's rerun.
    let error = manager
        .start_headless(
            "worker-next",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                record_edges: true,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("reserved") && error.contains("restart journal"),
        "{error}"
    );
    assert!(!directory.exists());

    // Cloud registration likewise, before a session can be created
    // in agentcloud, and attach-self and the ordinary start agree.
    for error in [
        manager
            .start_cloud(
                "worker-next",
                fixture.root.clone(),
                StartOptions::default(),
                None,
            )
            .unwrap_err()
            .to_string(),
        manager
            .attach_self("worker-next", &fixture.root, StartOptions::default())
            .unwrap_err()
            .to_string(),
        manager
            .start(
                "worker-next",
                &fixture.root,
                StartOptions {
                    workspace_id: Some("workspace".to_owned()),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap_err()
            .to_string(),
    ] {
        assert!(error.contains("reserved"), "{error}");
    }
    assert!(!directory.exists());
    // The old name's live record kept its bytes through all of it.
    assert_eq!(bytes(&fixture, "worker"), before);
}

#[test]
fn creation_refuses_a_renames_new_name_and_a_revive_journals_name() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    rename_journal(&manager, "worker");
    let error = manager
        .start_headless(
            "worker-renamed",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("rename journal"), "{error}");
    assert!(!registry(&fixture).join("agents/worker-renamed").exists());

    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    revive_journal(&fixture, &manager, "worker");
    // The record is gone, as a crashed revive can leave it, and the
    // name is still the journal's.
    fs::remove_dir_all(registry(&fixture).join("agents/worker")).unwrap();
    let error = manager
        .start_headless(
            "worker",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("revive journal"), "{error}");
    assert!(!registry(&fixture).join("agents/worker").exists());
}

#[test]
fn adopt_refuses_beside_a_malformed_departure_marker() {
    // The Rust half of the scene the Python reader test stages.
    // Adopt's cap warnings are best-effort, which once let a
    // recovery proceed beside a corrupt marker in Python, but the
    // record write isn't: adopt records an edge into a tree
    // nobody can judge while that marker stands, so both editions
    // refuse at the reserved-name check, before the pane is read.
    let fixture = Fixture::new();
    fixture.start(None);
    let directory = registry(&fixture).join("departures");
    agent::create_private_directory(&directory, "departures", true, true).unwrap();
    fs::write(directory.join("broken.json"), "{no").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(
        directory.join("broken.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fixture.prepare_foreign();
    let error = fixture
        .manager()
        .adopt("recovered", fixture.adopt_options())
        .unwrap_err()
        .to_string();
    assert!(error.contains("malformed departure marker"), "{error}");
    assert!(!registry(&fixture).join("agents/recovered").exists());
}

#[test]
fn resume_refuses_under_every_pin_but_a_handoff() {
    // Resume's exception is one phase wide. The switch test drives
    // the handoff it allows; here an exiting restart and a
    // departure each keep the guarded refusal: the restart still
    // builds or exits from the record, and the stop owns it.
    for kind in ["exiting", "departure"] {
        let fixture = Fixture::new();
        fixture.start(None);
        let manager = fixture.manager();
        let mut record = manager.read_record("worker").unwrap();
        record.paused = true;
        manager.save(&record).unwrap();
        let token = record.token.clone();
        if kind == "exiting" {
            exiting(&fixture, &manager, "worker");
        } else {
            write_departure(&registry(&fixture), "worker", &token).unwrap();
        }
        let before = bytes(&fixture, "worker");
        let error = manager.pause("worker", false).unwrap_err().to_string();
        assert!(error.contains("record write refused"), "{kind}: {error}");
        assert_eq!(bytes(&fixture, "worker"), before, "{kind}");
    }
}

#[test]
fn named_commands_refuse_under_a_restart_journal() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    exiting(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    // `load` knows no restart journal, so each refusal here is the
    // pin: rebind-slot, which read raw under the identity lock
    // alone, and an ordinary named command beside the guarded ones.
    for error in [
        manager.rebind_slot("worker").unwrap_err().to_string(),
        manager
            .set_effort("worker", "high", false)
            .unwrap_err()
            .to_string(),
    ] {
        assert!(error.contains("restart journal"), "{error}");
    }
    assert_eq!(bytes(&fixture, "worker"), before);

    // Cloud restart, which took no lifecycle lock at all, refuses
    // before the session halts.
    let fixture = Fixture::new();
    fixture.start(None);
    fixture.make_cloud();
    let manager = fixture.manager();
    exiting(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    let error = manager.restart_cloud("worker").unwrap_err().to_string();
    assert!(error.contains("restart journal"), "{error}");
    assert_eq!(bytes(&fixture, "worker"), before);
}

#[test]
fn stale_retirement_names_the_conditional_retirement_remedy() {
    // #3437 loser retirement, cold delta. Stale-registration
    // retirement never asks the loser judgement, and failing
    // closed beside a restart journal is right; naming only the
    // rerun wasn't, since a superseded copy has no operation a
    // rerun can finish. Tree writers and org carry the same
    // sentence, and their own tests pin it there.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    planned_replace(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    let record = manager.read_record("worker").unwrap();
    let options = RetireStaleOptions {
        expected_token: record.token,
        expected_record_sha256: format!("{:x}", Sha256::digest(&before)),
        expected_revive_sha256: None,
        replacement_pane: None,
        replacement_session: None,
        dry_run: false,
    };
    let error = manager
        .retire_stale_registration("worker", &options)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("pending restart journal")
            && error.contains("superseded switch or replace copy")
            && error.contains("a Rust revive, restart, or switch rerun of its own lane retires it")
            && error.contains("nothing was retired"),
        "{error}"
    );
    assert_eq!(bytes(&fixture, "worker"), before);
    assert!(!registry(&fixture).join("archive").exists());
}

#[test]
fn stop_and_rename_refuse_out_from_under_a_replace() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    planned_replace(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    // Neither route says it superseded anything, because neither
    // does: both refuse with the replace's rerun named, as bare
    // revive and plain restart fence behind a switch journal. The
    // stop refuses in its preflight, so no departure stands and
    // the lane is still live for that rerun.
    let error = manager.stop("worker").unwrap_err().to_string();
    assert!(
        error.contains("stop refused") && error.contains("restart journal"),
        "{error}"
    );
    assert!(!registry(&fixture).join("departures").exists());
    let error = manager
        .rename("worker", "worker-moved")
        .unwrap_err()
        .to_string();
    // The strict fence names the operation itself, which is more
    // than the generic pin the stop met: the replace, its phase,
    // and the rerun that finishes it.
    assert!(
        error.contains("rename refused")
            && error.contains("interrupted replace in its planned phase")
            && error.contains("rerun that restart, switch, or replace"),
        "{error}"
    );
    assert!(manager.rename_journals().unwrap().is_empty());
    assert_eq!(bytes(&fixture, "worker"), before);
    assert_eq!(manager.read_record("worker").unwrap().lifecycle, "running");

    // A rename onto the replace's own target refuses too, even
    // though the lane being renamed carries no pin itself.
    put(&fixture, "neighbour");
    let error = manager
        .rename("neighbour", "worker-next")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("rename refused")
            && error.contains("'worker-next'")
            && error.contains("interrupted replace in its planned phase"),
        "{error}"
    );
    assert!(manager.rename_journals().unwrap().is_empty());
}

#[test]
fn a_repeat_stop_still_converges_its_own_departure() {
    // The journal fence must not strand a lane whose stop already
    // prepared its departure: a marker is stop's own work, and the
    // owner form writes under it.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let token = manager.read_record("worker").unwrap().token;
    write_departure(&registry(&fixture), "worker", &token).unwrap();
    let stopped = manager.stop("worker").unwrap();
    assert!(stopped["archive"].is_string(), "{stopped}");
    assert!(!registry(&fixture).join("agents/worker").exists());
}

#[test]
fn the_bridge_skips_a_departing_lanes_discovered_session() {
    let fixture = Fixture::new();
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    fixture.adopt();
    let manager = fixture.manager();
    let mut record = manager.read_record("foreign").unwrap();
    record.harness = "claude".into();
    record.session_agent = None;
    record.session_value = None;
    record.native_session = None;
    manager.save(&record).unwrap();
    write_departure(&registry(&fixture), "foreign", &record.token).unwrap();
    let before = bytes(&fixture, "foreign");
    let error = manager
        .bind_discovered_session("foreign", "s-live")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("session bind skipped") && error.contains("departing"),
        "{error}"
    );
    assert_eq!(bytes(&fixture, "foreign"), before);
    fs::remove_dir_all(registry(&fixture).join("departures")).unwrap();
    assert!(manager
        .bind_discovered_session("foreign", "s-live")
        .unwrap());
}

#[test]
fn goal_and_anchor_refuse_under_a_restart_journal_before_any_side_effect() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let queue = manager.queue("worker").unwrap();
    agent::enqueue(&queue, "retained input", Some("pending")).unwrap();
    exiting(&fixture, &manager, "worker");
    let before = bytes(&fixture, "worker");
    // `load` knows no restart journal, so each refusal is the pin.
    // A goal saves before it queues and a new conversation rebinds
    // the queue before it saves, which is why both refuse up front.
    for (what, error) in [
        (
            "goal",
            manager
                .goal("worker", Some("objective"), DrainOptions::default(), None)
                .unwrap_err()
                .to_string(),
        ),
        (
            "anchor",
            manager
                .anchor("worker", false, None)
                .unwrap_err()
                .to_string(),
        ),
        (
            "anchor new conversation",
            manager
                .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
                .unwrap_err()
                .to_string(),
        ),
    ] {
        assert!(
            error.contains(&format!("{what} refused")) && error.contains("restart journal"),
            "{what}: {error}"
        );
    }
    assert_eq!(bytes(&fixture, "worker"), before);
    assert_eq!(manager.pending_prompts("worker").unwrap().len(), 1);
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn an_ordinary_pause_doesnt_retire_a_proved_loser() {
    // The fence call widened owner routes, not `save` (#3437 loser
    // retirement). The dry revive first proves this copy really is
    // a loser — filename and starting token both in the lineage
    // but not current, no marker session, no queue custody beside
    // it, no replace target — so the pause below can't pass by
    // planting a journal no route would have retired anyway.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some("worker-conversation".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    record
        .extra
        .insert("former_tokens".to_owned(), json!(["former-generation"]));
    manager.save(&record).unwrap();
    restart_journal(
        &fixture,
        "former-generation",
        json!({
            "schema": "agentctl-restart/v1", "name": "worker",
            "token": "former-generation", "session": "former-session",
            "phase": "exited",
            "discarded_queued_input": [], "stopped_background_items": [],
            "harness_switch": {"from": "codex", "from_session": "codex-session",
                "harness": "codex", "profile": "codex-fast", "session": "former-session"},
            "replace": Value::Null,
            "orphan_custody_unrestored": ["journal-1"],
        }),
    );
    let journal = registry(&fixture).join(".restarts/former-generation.json");
    let plan = manager
        .revive("worker", true, None, Duration::from_secs(30))
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    assert!(
        plan["retired_switch_journals"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["dry_run"] == true),
        "the fixture isn't a proved loser, so the pause proves nothing: {plan}"
    );

    let before = bytes(&fixture, "worker");
    let journal_bytes = fs::read(&journal).unwrap();
    let error = manager.pause("worker", true).unwrap_err().to_string();
    assert!(
        error.contains("record write refused")
            && error.contains("pending restart journal")
            && error.contains("a Rust revive, restart, or switch rerun of its own lane retires it"),
        "{error}"
    );
    assert_eq!(bytes(&fixture, "worker"), before);
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert!(
        !registry(&fixture).join(".restarts/custody").exists(),
        "an ordinary pause adopted or quarantined the loser"
    );
    assert!(!manager.read_record("worker").unwrap().paused);
}

#[test]
fn custody_directory_is_exactly_the_restart_readers_only_exemption() {
    // `.restarts/custody/` is a collection of its own beside the
    // journals (#3437 loser retirement), so the strict reader
    // doesn't recurse into it: queue custody, carries and the
    // retired copies under `custody/retired/` may hold shapes no
    // journal reader could judge, and none of them pins a lane.
    // Only the real directory earns that. A file or a symlink at
    // the name isn't the collection, wherever the link points, so
    // each fails closed as an invalid journal.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    exiting(&fixture, &manager, "worker");
    let custody = registry(&fixture).join(".restarts/custody");
    agent::create_private_directory(&custody, "test queue custody", false, false).unwrap();
    fs::write(custody.join("malformed.json"), "{no").unwrap();
    fs::write(custody.join("stray"), "not a journal\n").unwrap();
    agent::create_private_directory(&custody.join("retired"), "test retired", false, false)
        .unwrap();
    fs::write(custody.join("retired/former-generation.json"), "{no").unwrap();
    let journals = manager.restart_journals().unwrap();
    assert_eq!(journals.len(), 1, "custody lent the reader a journal");
    assert!(journals[0].names.contains("worker"));
    assert_eq!(journals[0].phase, "exiting");
    assert_eq!(journals[0].operation, "interrupted restart");

    fs::remove_dir_all(&custody).unwrap();
    fs::write(&custody, "{no").unwrap();
    let error = manager
        .restart_journals()
        .err()
        .expect("the reader accepted it")
        .to_string();
    assert!(
        error.contains("invalid restart journal") && error.contains("custody"),
        "a file at the custody name read as the directory: {error}"
    );

    fs::remove_file(&custody).unwrap();
    let elsewhere = fixture.root.join("custody-elsewhere");
    agent::create_private_directory(&elsewhere, "test custody target", false, false).unwrap();
    fs::write(elsewhere.join("malformed.json"), "{no").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &custody).unwrap();
    let error = manager
        .restart_journals()
        .err()
        .expect("the reader accepted it")
        .to_string();
    assert!(
        error.contains("invalid restart journal") && error.contains("custody"),
        "a symlink at the custody name read as the directory: {error}"
    );
}
