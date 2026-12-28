use super::*;
use crate::subagents::control::{harness_repo_origins, host_index_path};
use agent_queue::identity::{Ancestor, Ancestry};

const FAKE_BOOT: &str = "22222222-3333-4444-5555-666666666666";

fn registry(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

/// Agent `agent_name`'s directory, where the registry layout puts it.
fn agent_directory(fixture: &Fixture, agent_name: &str) -> PathBuf {
    agent_queue::registry::directory(&registry(fixture), agent_name).unwrap()
}

fn record(fixture: &Fixture, agent_name: &str) -> Value {
    agent::read_private_json(&agent_directory(fixture, agent_name).join("agent.json")).unwrap()
}

/// The prompts an unrestored-custody carry file holds now.
fn carry_ids(carry: &Path) -> Value {
    let doc: Value = serde_json::from_slice(&fs::read(carry).unwrap()).unwrap();
    doc["orphan_custody_unrestored"].clone()
}

/// A registered agent `agent_name` whose pinned harness is process `pid`, copied from a worker
/// started in a scratch fixture, so a test can make it an ancestor of the caller.
fn register(fixture: &Fixture, agent_name: &str, pid: u64) -> String {
    let scratch = Fixture::new();
    scratch.start(None);
    let mut document = record(&scratch, "worker");
    let token = format!("{agent_name}-generation");
    document["name"] = json!(agent_name);
    document["token"] = json!(token);
    document["pane_id"] = json!(format!("{agent_name}-pane"));
    document["tab_id"] = json!(format!("{agent_name}-tab"));
    document["terminal_id"] = Value::Null;
    // Every census field (#2731): start capture fills the launch
    // spec too, so a copy naming it would bind the scratch session.
    null_session_fields(&mut document);
    document["harness_identity"] = json!(Fake::harness(pid));
    for key in [
        crate::subagents::control::CREATED_BY,
        crate::subagents::control::MANAGED_BY,
    ] {
        document.as_object_mut().unwrap().remove(key);
    }
    agent_queue::registry::prepare(&registry(fixture)).unwrap();
    // These fixtures mean real managers, and an assigned edge alone
    // creates no authority any more.
    document["manager_role"] = json!({
        "schema": "agentctl-manager-role/v1", "state": "granted",
        "grant_id": "0123456789abcdef0123456789abcdef",
        "root": {"name": "coordinator",
            "registry": fs::canonicalize(registry(fixture)).unwrap().display().to_string(),
            "token": "coordinator-generation"},
        "changed_at": 1.0,
        "proof": {"kind": "designated-coordinator", "agent": "coordinator",
            "token": "coordinator-generation"},
        "charter_attempt": 1,
    });
    let directory = agent_directory(fixture, agent_name);
    DirBuilder::new().mode(0o700).create(&directory).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &document).unwrap();
    token
}

/// A caller whose ancestors are this test process and then the harness processes `pids`.
fn called_from(pids: &[u64]) -> Option<Option<Ancestry>> {
    let mut links = vec![Ancestor {
        pid: 999_999,
        starttime_ticks: 999_999,
    }];
    links.extend(pids.iter().map(|pid| Ancestor {
        pid: *pid,
        starttime_ticks: *pid,
    }));
    Some(Some(Ancestry {
        boot_id: FAKE_BOOT.to_owned(),
        links,
    }))
}

/// A registered cloud agent answering to `session`; returns its token.
fn register_cloud(
    fixture: &Fixture,
    manager: &ManagedAgents<'_, Fake>,
    name: &str,
    pid: u64,
    session: &str,
) -> String {
    let token = register(fixture, name, pid);
    let mut record = manager.load(name).unwrap();
    record.adapter = "agentcloud".to_owned();
    record.harness = "agentcloud".to_owned();
    record.foreign_shell_identity = None;
    record.harness_identity = None;
    record.anchor_rule = None;
    record.launch_spec = None;
    record.session_agent = Some("agentcloud".to_owned());
    record.session_value = Some(session.to_owned());
    record.native_session = Some(NativeSession::new("agentcloud", session, "observed"));
    record.agentcloud = Some(cloud::CloudRecord {
        unknown: Default::default(),
        launch: cloud::CloudLaunch::default(),
        agentterm: "/agentterm".to_owned(),
        endpoint: Some("wss://example.invalid/ws".to_owned()),
        create_exit: Some(0),
        verified: Some(true),
        create_note: None,
        terminal_identity: None,
        halted: false,
        attached_self: false,
    });
    manager.save(&record).unwrap();
    token
}

fn canonical_registry(fixture: &Fixture) -> String {
    fs::canonicalize(registry(fixture))
        .unwrap()
        .display()
        .to_string()
}

#[test]
fn start_records_the_calling_agent_as_creator_and_manager_unless_told_not_to() {
    let fixture = Fixture::new();
    let token = register(&fixture, "lieutenant", 77);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    let started = manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let expected = json!({
        "agent": "lieutenant",
        "registry": canonical_registry(&fixture),
        "token": token,
        "proof": "harness-ancestry",
    });
    let document = record(&fixture, "worker");
    assert_eq!(document["created_by"], expected);
    assert_eq!(document["managed_by"], expected);
    assert_eq!(
        started["managed_by"], expected,
        "status shows the edge: {started}"
    );

    // No proved caller, or --no-edges, records nothing.
    let quiet = Fixture::new();
    register(&quiet, "lieutenant", 77);
    let mut manager = quiet.manager();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .start(
            "worker",
            &quiet.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                record_edges: false,
                ..StartOptions::default()
            },
        )
        .unwrap();
    let document = record(&quiet, "worker");
    assert!(document.get("created_by").is_none() && document.get("managed_by").is_none());
    let human = Fixture::new();
    register(&human, "lieutenant", 77);
    human.start(None);
    assert!(record(&human, "worker").get("managed_by").is_none());
}

#[test]
fn adopt_records_only_the_adopting_agent_as_manager() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("owned"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[88]);
    manager.adopt("foreign", fixture.adopt_options()).unwrap();
    let document = record(&fixture, "foreign");
    assert_eq!(document["managed_by"]["agent"], "coordinator");
    assert_eq!(document["managed_by"]["token"], json!(token));
    assert!(document.get("created_by").is_none());
}

#[test]
fn coordinator_set_refuses_a_launch_failed_target() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    register(&fixture, "coordinator", 88);
    let mut record = manager.load("coordinator").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    manager.save(&record).unwrap();
    let error = manager.coordinator_set("coordinator").unwrap_err();
    assert!(error.to_string().contains("not alive"), "{error}");
    assert_eq!(manager.coordinator_show().unwrap()["designated"], false);
}

#[test]
fn handover_designates_the_new_coordinator_before_stopping_the_old() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let old_token = register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 99);
    register(&fixture, "lane", 100);
    manager.coordinator_set("coord-old").unwrap();
    // The lane reports to the old generation, and nobody else is
    // recorded anywhere: a handover used to zero the counted span
    // while the lane kept reporting here (#3129).
    let mut lane = record(&fixture, "lane");
    lane["managed_by"] = json!({
        "agent": "coord-old", "registry": canonical_registry(&fixture),
        "token": old_token, "proof": "assigned",
    });
    agent::atomic_json(&agent_directory(&fixture, "lane").join("agent.json"), &lane).unwrap();
    let report = manager.handover("coord-old", "coord-new").unwrap();
    assert_eq!(report["new"], "coord-new");
    assert_eq!(
        report["designation"]["direct_reports"]["rewired"],
        json!(["lane"]),
        "{report}"
    );
    assert_eq!(record(&fixture, "lane")["managed_by"]["agent"], "coord-new");
    assert_eq!(manager.children_count("coord-new"), 1);
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new")
    );
}

/// A dead new coordinator holding an unrestored-custody carry, and
/// the old one designated. The launch-spec tests settle real
/// custody into this carry; the revive a handover runs here is a
/// real one against the fake.
fn handover_with_carry() -> (Fixture, String, PathBuf, String) {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start(
            "coord-new",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let new = manager.load("coord-new").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(new.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    let carry = super::unrestored_carry(&registry(&fixture), "coord-new", &new.token, &["old-1"]);
    let old_token = register(&fixture, "coord-old", 88);
    manager.coordinator_set("coord-old").unwrap();
    (fixture, new.token, carry, old_token)
}

#[test]
fn handover_names_the_custody_its_revive_couldnt_put_back() {
    // #3437 replace-custody. A handover that revives the new
    // coordinator can be the operation that finishes its lane, and
    // the boolean it used to keep meant those prompts reached
    // nobody. The report has to name the set beside the boolean,
    // and only that finished report consumes the carry.
    let (fixture, new_token, carry, _old_token) = handover_with_carry();
    let manager = fixture.manager();
    let report = manager.handover("coord-old", "coord-new").unwrap();
    assert_eq!(report["revived_new"], true, "{report}");
    assert_eq!(
        report["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    let warnings = report["warnings"].to_string();
    assert!(warnings.contains("except old-1"), "{report}");
    assert!(
        warnings.contains("a later decision had set aside"),
        "{report}"
    );
    assert!(!carry.exists(), "the finished handover left the carry");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new")
    );
    let published = manager.load("coord-new").unwrap();
    assert_ne!(published.token, new_token);
    assert!(
        !registry(&fixture)
            .join(".restarts/custody")
            .join(format!("{}.unrestored.json", published.token))
            .exists(),
        "the finished handover left the carry it named: {report}"
    );
}

/// The exact `retired_switch_journals` row for a planted loser
/// whose judged bytes are `bytes` (#3437 loser retirement).
fn expected_loser_row(registry: &Path, token: &str, bytes: &[u8], ids: &[&str]) -> Value {
    let digest = format!("{:x}", Sha256::digest(bytes));
    json!({
        "journal": format!(
            "{}/{}.json",
            registry.join(".restarts").display(),
            crate::subagents::token_marker(token),
        ),
        "journal_sha256": digest,
        "quarantine": format!(
            "{}/{}.json",
            registry.join(".restarts/custody/retired").display(),
            crate::subagents::token_marker(&format!("{token}.{digest}")),
        ),
        "operation": "interrupted replace",
        "phase": "exited",
        "unrestored": ids,
        "dry_run": false,
    })
}

#[test]
fn a_handover_reports_a_real_retirement_and_its_replacement_refusal_names_it() {
    // #3437 loser retirement. The handover's revive retires a
    // proved loser for the dead target, and the finished report has
    // to move that real row beside both prompts, with the carry
    // spent only by that report. The old lane's stop preflight
    // fences the old name alone, so a loser reserving only the
    // target reaches the revive even though the preflight reads the
    // whole registry's journals strictly.
    let (fixture, _new_token, carry, _old_token) = handover_with_carry();
    let loser = super::launch_spec::loser_journal_for(
        &fixture,
        "coord-new",
        "former-generation",
        &["journal-1"],
    );
    let bytes = fs::read(&loser).unwrap();
    let manager = fixture.manager();
    let report = manager.handover("coord-old", "coord-new").unwrap();
    assert_eq!(report["revived_new"], true, "{report}");
    assert_eq!(
        report["retired_switch_journals"],
        json!([expected_loser_row(
            &registry(&fixture),
            "former-generation",
            &bytes,
            &["journal-1"]
        )]),
        "{report}"
    );
    let ids = report["orphan_custody_unrestored"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        ids.contains(&"old-1") && ids.contains(&"journal-1"),
        "{report}"
    );
    assert!(!loser.exists(), "the loser still pins the lane");
    let retired = super::launch_spec::retired_files(&fixture);
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert_eq!(fs::read(&retired[0]).unwrap(), bytes);
    assert!(!carry.exists(), "the finished handover left the carry");
    assert!(
        !report.to_string().contains("former-generation"),
        "a raw former token reached the report: {report}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new")
    );

    // A replacement landing after the revive clears the custody
    // ids, since neither set belongs to the lane now answering,
    // but the retirement still happened and the refusal names it.
    let (fixture, _new_token, _carry, _old_token) = handover_with_carry();
    let loser = super::launch_spec::loser_journal_for(
        &fixture,
        "coord-new",
        "former-generation",
        &["journal-1"],
    );
    let bytes = fs::read(&loser).unwrap();
    let path = agent_directory(&fixture, "coord-new").join("agent.json");
    let settled_registry = registry(&fixture);
    super::super::revive::act_once("handover-before-final-journal-list", move || {
        let mut document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document["token"] = json!("replacement-generation");
        agent::atomic_json(&path, &document).unwrap();
        super::unrestored_carry(
            &settled_registry,
            "coord-new",
            "replacement-generation",
            &["winner-1"],
        );
    });
    let manager = fixture.manager();
    let error = manager
        .handover("coord-old", "coord-new")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("was replaced after it was judged"),
        "{error}"
    );
    assert!(
        error.contains("superseded switch journal retirement:") && error.contains("(journal-1)"),
        "the replacement refusal dropped the retirement: {error}"
    );
    assert!(
        !error.contains("except") && !error.contains("winner-1"),
        "the bare refusal quoted a custody set: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    assert!(!loser.exists());
    let retired = super::launch_spec::retired_files(&fixture);
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert_eq!(fs::read(&retired[0]).unwrap(), bytes);
    // The published carry stands unspent beside the winner's own.
    let carries: Vec<_> = fs::read_dir(registry(&fixture).join(".restarts/custody"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".unrestored.json"))
        })
        .collect();
    let sets: Vec<Value> = carries.iter().map(|path| carry_ids(path)).collect();
    assert!(
        sets.iter().any(|set| {
            set.as_array().is_some_and(|ids| {
                ids.contains(&json!("old-1")) && ids.contains(&json!("journal-1"))
            })
        }),
        "the published carry was spent or lost a prompt: {sets:?}"
    );
    assert!(sets.contains(&json!(["winner-1"])), "{sets:?}");
}

#[test]
fn a_failing_handover_step_names_the_custody_and_keeps_its_carry() {
    // The step after the revive. The old lane's stop was judged
    // before anything moved, but its archive can still be taken
    // while the new coordinator revives, and that stop then fails
    // with the designation already moved. The error has to name the
    // prompts the revive finished, and the carry has to stand under
    // the published token besides, since no report consumed it.
    let (fixture, new_token, carry, old_token) = handover_with_carry();
    let archive = registry(&fixture)
        .join("archive")
        .join(format!("coord-old-{old_token}"));
    super::super::revive::act_once("published", move || {
        fs::create_dir_all(&archive).unwrap();
    });
    let manager = fixture.manager();
    let error = manager
        .handover("coord-old", "coord-new")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("refusing to overwrite existing agent archive"),
        "{error}"
    );
    assert!(error.contains("except old-1"), "{error}");
    assert!(error.contains("a later decision had set aside"), "{error}");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new"),
        "the designation didn't move before the stop failed"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    let published = manager.load("coord-new").unwrap();
    assert_ne!(published.token, new_token);
    assert!(!carry.exists(), "the carry stayed under the old token");
    let moved = registry(&fixture)
        .join(".restarts/custody")
        .join(format!("{}.unrestored.json", published.token));
    let doc: Value = serde_json::from_slice(&fs::read(&moved).unwrap()).unwrap();
    assert_eq!(doc["orphan_custody_unrestored"], json!(["old-1"]), "{doc}");
    assert_eq!(doc["token"], json!(published.token), "{doc}");
}

#[test]
fn handover_names_revive_damage_beside_the_ids_and_with_none_left() {
    // #3437 review. The handover kept only its revive's ids, so the
    // damage that revive came back with reached nobody, and the
    // shape that produced it on a success was an abandonment: both
    // copies read strictly under the locks, the dead candidate's
    // prompts were retracted, the recursive revive found the lane
    // headless and relaunched its wrapper past a copy that no longer
    // read, where the pane plan says blocked. A dead wrapper's
    // preflight now reads the carry strictly too, so the wrapper
    // doesn't launch and the handover refuses with the old set the
    // abandonment judged beside the refusal. With the old carry gone
    // before the handover, the candidate held the only ids, so no
    // ids remain beside the damage. A live target beside the same
    // journals meets the designation's journal fence instead, with
    // the set and damage named; the pane-journal test below keeps
    // that shape.
    for old_ids in [true, false] {
        let (fixture, token, journal, carry, candidate) =
            super::launch_spec::dead_candidate_custody();
        if !old_ids {
            fs::remove_file(&carry).unwrap();
        }
        register(&fixture, "coord-old", 88);
        fixture.manager().coordinator_set("coord-old").unwrap();
        let document =
            super::launch_spec::headless_record_document("mu-worker", &token, &fixture.root);
        let path = fixture.root.join("registry/agents/mu-worker/agent.json");
        let damaged = carry.clone();
        // The outer action installs the inner one, so only the
        // recursive revive meets the damaged copy and the headless
        // record: one action point stands at a time.
        super::super::revive::act_once("revive-before-locks", move || {
            super::super::revive::act_once("revive-before-first-capture", move || {
                fs::write(&damaged, "{ not json\n").unwrap();
                agent::atomic_json(&path, &document).unwrap();
            });
        });
        let launches =
            super::headless::pretend_wrapper_launch(super::launch_spec::custody_spawned_wrapper());
        let manager = fixture.manager();
        let error = manager
            .handover("coord-old", "mu-worker")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("the unrestored replace queue custody carry")
                && error.contains("can't be used (it isn't JSON")
                && error.contains("nothing finished past it"),
            "old_ids={old_ids}: the strict headless refusal didn't reach the handover: {error}"
        );
        if old_ids {
            assert!(
                error.contains("except old-1"),
                "the refusal dropped the set the abandonment judged: {error}"
            );
        } else {
            assert!(
                !error.contains("except old-"),
                "the handover named prompts nobody could read: {error}"
            );
        }
        assert!(
            !error.contains("old-9"),
            "old_ids={old_ids}: the abandoned candidate's prompt reached the error: {error}"
        );
        assert!(
            launches.calls().is_empty(),
            "old_ids={old_ids}: a wrapper launched past damaged custody"
        );
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some("coord-old"),
            "old_ids={old_ids}: the designation moved"
        );
        assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
        // The abandonment itself stood, since both copies read
        // strictly before it; nothing after it published or spent
        // anything, so the damaged copy and the candidate's copy
        // stand as they were.
        assert!(!journal.exists(), "old_ids={old_ids}");
        assert!(
            registry(&fixture).join(".revives/.abandoned").is_dir(),
            "old_ids={old_ids}"
        );
        assert_eq!(fs::read_to_string(&carry).unwrap(), "{ not json\n");
        let doc: Value = serde_json::from_slice(&fs::read(&candidate).unwrap()).unwrap();
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-9"]), "{doc}");
        assert_eq!(manager.load("mu-worker").unwrap().token, token);
    }
}

#[test]
fn handover_names_a_pane_journals_custody_dead_or_alive() {
    // A pane journal beside a headless record (#3437 review). Dead,
    // its revive blocks before any capture the pane path runs, and
    // the handover returned that bare error clone-and-all. Alive, no
    // revive runs at all, and the composition started from an empty
    // set even though the journal plainly stood there. The handover
    // used to open through `load`, though, so neither shape reached
    // any of that: the load refused the journal by name alone, the
    // wrapper check's own load read a dead target as alive, and the
    // designation loaded the target a second time. Main's journal
    // pins settled what the alive shape may do with that set: the
    // designation refuses whole beside a pending revive or switch
    // journal, since either rewrite it might make breaks the
    // completion that still owes the lane, and judging the custody
    // first earns no exemption. The standing reading is what names
    // the ids and damage in that fence. A prompt only a switch
    // journal holds rides beside the carry here, and neither shape
    // may spend what it names, since nothing published a generation
    // for the set. A lone carry isn't a journal, and the late-carry
    // test below keeps its successful handover.
    for alive in [false, true] {
        let (fixture, token, revive_journal, carry, candidate) =
            super::launch_spec::dead_candidate_custody();
        fs::write(&candidate, "{ not json\n").unwrap();
        register(&fixture, "coord-old", 88);
        fixture.manager().coordinator_set("coord-old").unwrap();
        let document =
            super::launch_spec::headless_record_document("mu-worker", &token, &fixture.root);
        agent::atomic_json(
            &fixture.root.join("registry/agents/mu-worker/agent.json"),
            &document,
        )
        .unwrap();
        let switch = fixture
            .root
            .join(format!("registry/.restarts/{token}.json"));
        super::launch_spec::same_harness_switch_journal(&fixture, &switch, &["journal-1"]);
        let manager = fixture.manager();
        if alive {
            // Not `load`: the pane journal beside this record is the
            // whole point, and the ordinary load refuses it.
            let record = manager.read_record("mu-worker").unwrap();
            super::headless::serve_fake_wrapper(
                &manager.directory("mu-worker").unwrap(),
                json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
                       "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
            );
        }
        let launches =
            super::headless::pretend_wrapper_launch(super::launch_spec::custody_spawned_wrapper());
        if alive {
            // The journals fence the designation whole, and the
            // standing reading names what the fence leaves standing:
            // the carry, the prompt only the switch journal holds,
            // and the candidate copy nobody could read.
            let error = manager
                .handover("coord-old", "mu-worker")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(
                    "coordinator set refused: \"mu-worker\" carries a pending revive, \
                     rename, or restart journal, which reserves the name and still owes \
                     its operation; finish that journal first; if it's a superseded \
                     switch or replace copy no operation can finish, a Rust revive, \
                     restart, or switch rerun of its own lane retires it into \
                     `.restarts/custody/retired/` and reports it; nothing was changed"
                ),
                "{error}"
            );
            assert!(
                error.contains("except old-1, journal-1")
                    && error.contains("may stand unnamed")
                    && error.contains("it isn't JSON"),
                "the journal fence dropped the standing set or its damage: {error}"
            );
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("coord-old"),
                "a fenced handover moved the designation"
            );
            assert_eq!(
                manager.read_record("coord-old").unwrap().lifecycle,
                "running"
            );
        } else {
            let error = manager
                .handover("coord-old", "mu-worker")
                .unwrap_err()
                .to_string();
            assert!(error.contains("interrupted pane revive"), "{error}");
            assert!(
                error.contains("except old-1, journal-1")
                    && error.contains("may stand unnamed")
                    && error.contains("it isn't JSON"),
                "the blocked revive dropped the journal's custody: {error}"
            );
            // A plain set still refuses the journal, now with the
            // same set beside its reason rather than the load's bare
            // refusal.
            let plain = manager
                .coordinator_set("mu-worker")
                .unwrap_err()
                .to_string();
            assert!(
                plain.contains("is incomplete")
                    && plain.contains("except old-1, journal-1")
                    && plain.contains("it isn't JSON"),
                "{plain}"
            );
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("coord-old"),
                "a blocked handover moved the designation"
            );
        }
        assert!(
            launches.calls().is_empty(),
            "alive={alive}: a wrapper launched"
        );
        assert!(revive_journal.is_file(), "alive={alive}");
        let doc: Value = serde_json::from_slice(&fs::read(&carry).unwrap()).unwrap();
        assert_eq!(
            doc["orphan_custody_unrestored"],
            json!(["old-1"]),
            "alive={alive}"
        );
        assert_eq!(fs::read_to_string(&candidate).unwrap(), "{ not json\n");
        let switch_doc: Value = serde_json::from_slice(&fs::read(&switch).unwrap()).unwrap();
        assert_eq!(
            switch_doc["orphan_custody_unrestored"],
            json!(["journal-1"]),
            "alive={alive}: the handover spent the switch journal's copy"
        );
        assert_eq!(manager.read_record("mu-worker").unwrap().token, token);
    }
}

#[test]
fn handover_judges_the_old_stop_before_it_designates() {
    // #3328 review: designating first left a taken-over old
    // coordinator running with its designation gone, because the stop
    // was the first thing to learn it couldn't stop.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "coord-old",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    register(&fixture, "coord-new", 99);
    manager.coordinator_set("coord-old").unwrap();
    let mut old = manager.load("coord-old").unwrap();
    old.extra.get_mut("headless").unwrap()["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1", "token": "t-1",
        "state": "interactive", "tab": "w9:t9", "pane": "w9:p9",
    });
    manager.save(&old).unwrap();

    let error = manager
        .handover("coord-old", "coord-new")
        .unwrap_err()
        .to_string();
    assert!(error.contains("taken over"), "{error}");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved beside a lane that couldn't stop"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");

    // A missing old lane is the same lesson, learned at the same time.
    let error = manager
        .handover("nobody", "coord-new")
        .unwrap_err()
        .to_string();
    assert!(error.contains("nobody"), "{error}");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old")
    );
}

#[test]
fn handover_refuses_a_journal_list_that_wont_list_before_it_designates() {
    // #3437 review. A stray entry standing in `.revives` at entry
    // used to die in the old lane's preflight, whose ordinary load
    // propagates the list error bare, so the refusal named no set
    // at all. The same entry landing after the preflight was worse:
    // the standing reading swallowed it into damage, the designation
    // skips the pending judgement, and the old coordinator came out
    // running with its designation gone when its stop met the list.
    // Both shapes refuse before anything moves now, and both name
    // the target's carry beside the list's damage. A third window
    // opens after the standing reading itself, below, where the
    // fresh refusal is the narrower of the two readings. The list
    // failure isn't the only refusal any more — the designation
    // fences a readable journal whole, as the test above keeps —
    // but a list nobody can read still has to refuse before that
    // fence can be asked whose journal stands.
    for after_preflight in [false, true] {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        register(&fixture, "coord-old", 88);
        let new_token = register(&fixture, "coord-new", 99);
        let carry =
            super::unrestored_carry(&registry(&fixture), "coord-new", &new_token, &["old-1"]);
        manager.coordinator_set("coord-old").unwrap();
        let revives = registry(&fixture).join(".revives");
        let plant = move || {
            agent::create_private_directory(&revives, "revive journal directory", false, false)
                .unwrap();
            fs::write(revives.join("stray"), "not a journal\n").unwrap();
        };
        if after_preflight {
            super::super::revive::act_once("handover-after-stop-preflight", plant);
        } else {
            plant();
        }
        let error = manager
            .handover("coord-old", "coord-new")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unexpected entry in revive journal directory"),
            "after_preflight={after_preflight}: {error}"
        );
        assert!(
            error.contains("except old-1")
                && error.contains("may stand unnamed")
                && error.contains("the revive journal list couldn't be read"),
            "after_preflight={after_preflight}: the refusal named no set: {error}"
        );
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some("coord-old"),
            "after_preflight={after_preflight}: the designation moved"
        );
        // Not `load`, which refuses the stray itself.
        assert_eq!(
            manager.read_record("coord-old").unwrap().lifecycle,
            "running",
            "after_preflight={after_preflight}"
        );
        assert_eq!(
            manager.read_record("coord-new").unwrap().lifecycle,
            "running",
            "after_preflight={after_preflight}"
        );
        assert!(carry.is_file(), "after_preflight={after_preflight}");
    }

    // A stray landing later still, after an alive target's standing
    // reading and before the final list check (#3437 review). That
    // reading saw the pending journal whole — the candidate copy's
    // prompt, and the damage from a torn journal standing under the
    // candidate's token — while the fresh refusal reaches only the
    // record's carry and switch journal, so printing the fresh set
    // alone lost both. The error has to name the union, and the
    // designation still mustn't move. The torn journal can't stand
    // there from entry, though: the old lane's stop fence reads the
    // whole registry's journals strictly and stops the handover at
    // its preflight, so that shape answers first below, and the
    // union window is the same journal landing after the preflight
    // and before the standing reading.
    let (fixture, token, revive_journal, carry, candidate) =
        super::launch_spec::dead_candidate_custody();
    register(&fixture, "coord-old", 88);
    fixture.manager().coordinator_set("coord-old").unwrap();
    let document = super::launch_spec::headless_record_document("mu-worker", &token, &fixture.root);
    agent::atomic_json(
        &fixture.root.join("registry/agents/mu-worker/agent.json"),
        &document,
    )
    .unwrap();
    let candidate_token = super::launch_spec::journal_new_token(&revive_journal);
    let torn = fixture
        .root
        .join(format!("registry/.restarts/{candidate_token}.json"));
    fs::write(&torn, "{ not json\n").unwrap();
    let manager = fixture.manager();
    let record = manager.read_record("mu-worker").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("mu-worker").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
    );
    let launches =
        super::headless::pretend_wrapper_launch(super::launch_spec::custody_spawned_wrapper());
    // At entry, the stop preflight's strict reader is the first
    // thing to meet the torn journal, and it names the old lane's
    // custody beside its errors. The handover replaces that with
    // the target's standing set: both carries the pending journal
    // reaches, and the torn journal's own damage. Nothing reaches
    // a standing reading, a final list check or a designation, so
    // no list damage belongs in this answer.
    let error = manager
        .handover("coord-old", "mu-worker")
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid restart journal:"), "{error}");
    assert!(
        error.contains("except old-1, old-9")
            && error.contains("may stand unnamed")
            && error.contains("any prompts only it holds couldn't be checked")
            && !error.contains("the revive journal list couldn't be read"),
        "the preflight's strict error escaped without the target's set: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(
        manager.read_record("coord-old").unwrap().lifecycle,
        "running"
    );
    assert!(launches.calls().is_empty(), "a wrapper launched");
    assert!(revive_journal.is_file() && carry.is_file() && candidate.is_file() && torn.is_file());
    assert_eq!(manager.read_record("mu-worker").unwrap().token, token);
    // The union window: the same torn journal lands after that
    // preflight, so the standing reading sees it, and the stray
    // lands at the final check. The outer action installs the
    // inner one, since one action point stands at a time.
    fs::remove_file(&torn).unwrap();
    let revives = registry(&fixture).join(".revives");
    super::super::revive::act_once("handover-after-stop-preflight", move || {
        fs::write(&torn, "{ not json\n").unwrap();
        super::super::revive::act_once("handover-before-final-journal-list", move || {
            fs::write(revives.join("stray"), "not a journal\n").unwrap();
        });
    });
    let error = manager
        .handover("coord-old", "mu-worker")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unexpected entry in revive journal directory"),
        "{error}"
    );
    assert!(
        error.contains("except old-1, old-9"),
        "the final check dropped the standing reading's candidate copy: {error}"
    );
    assert!(
        error.contains("may stand unnamed")
            && error.contains("the revive journal list couldn't be read")
            && error.contains("any prompts only it holds couldn't be checked"),
        "the final check dropped a reading's damage: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert!(launches.calls().is_empty(), "a wrapper launched");
    assert!(revive_journal.is_file() && carry.is_file() && candidate.is_file());
    assert_eq!(manager.read_record("mu-worker").unwrap().token, token);
}

#[test]
fn a_handover_refuses_a_journal_or_record_that_moved_after_it_was_judged() {
    // #3437 review. The final check used to refuse only a journal
    // list that wouldn't list, and the designation skips the pending
    // judgement, so a readable journal landing after the custody
    // reading rode through unnamed beside a record nobody had read
    // it with. The handover now judges one exact record beside one
    // exact journal pair — an alive target's snapshot taken before
    // its standing reading, a revived target's published token with
    // no journal — and a changed journal beside the same record
    // refuses with the fresh set unioned in, while a changed record
    // is a replacement and names nothing.
    //
    // Alive: the fixture's real journal stands aside while the
    // handover reads the lane, so that reading reaches only the
    // record's carry, and the journal returns at the final check
    // with the candidate copy only it can reach.
    let (fixture, token, revive_journal, carry, candidate) =
        super::launch_spec::dead_candidate_custody();
    register(&fixture, "coord-old", 88);
    fixture.manager().coordinator_set("coord-old").unwrap();
    let document = super::launch_spec::headless_record_document("mu-worker", &token, &fixture.root);
    agent::atomic_json(
        &fixture.root.join("registry/agents/mu-worker/agent.json"),
        &document,
    )
    .unwrap();
    let manager = fixture.manager();
    let record = manager.read_record("mu-worker").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("mu-worker").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242}),
    );
    let aside = fixture.root.join("revive-journal-aside.json");
    fs::rename(&revive_journal, &aside).unwrap();
    let restored = revive_journal.clone();
    super::super::revive::act_once("handover-before-final-journal-list", move || {
        fs::rename(&aside, &restored).unwrap();
    });
    let launches =
        super::headless::pretend_wrapper_launch(super::launch_spec::custody_spawned_wrapper());
    let error = manager
        .handover("coord-old", "mu-worker")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "a revive journal for handover target \"mu-worker\" changed after it was \
             judged, so nothing was designated; rerun the handover"
        ),
        "{error}"
    );
    assert!(
        error.contains("except old-1, old-9"),
        "the refusal didn't union the journal that arrived: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    assert!(launches.calls().is_empty(), "a wrapper launched");
    assert!(revive_journal.is_file());
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate), json!(["old-9"]));
    assert_eq!(manager.read_record("mu-worker").unwrap().token, token);

    // Revived: the handover's own revive abandons the dead
    // candidate and publishes a fresh generation, so what it judged
    // is that token with no journal standing. A copy of the real
    // journal the abandonment moved away returns at the final
    // check, beside a settle only that journal can reach. The
    // retraction still wins for the candidate's own prompt, and the
    // published carry stands unspent, since no report named it.
    let (fixture, token, revive_journal, _carry, candidate) =
        super::launch_spec::dead_candidate_custody();
    register(&fixture, "coord-old", 88);
    fixture.manager().coordinator_set("coord-old").unwrap();
    // The candidate relaunched in the old pane, so taking it out of
    // the census took the old record's pane with it; Herdr's own
    // `pane_not_found` is what lets the recursion relaunch the lane,
    // as in the reused-candidate test.
    let pane = fixture
        .manager()
        .read_record("mu-worker")
        .unwrap()
        .pane_id
        .unwrap();
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let candidate_token = super::launch_spec::journal_new_token(&revive_journal);
    let aside = fixture.root.join("revive-journal-aside.json");
    fs::copy(&revive_journal, &aside).unwrap();
    let restored = revive_journal.clone();
    let settled_registry = registry(&fixture);
    super::super::revive::act_once("handover-before-final-journal-list", move || {
        fs::rename(&aside, &restored).unwrap();
        super::unrestored_carry(&settled_registry, "mu-worker", &candidate_token, &["old-7"]);
    });
    let manager = fixture.manager();
    let error = manager
        .handover("coord-old", "mu-worker")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "a revive journal for handover target \"mu-worker\" changed after it was \
             judged, so nothing was designated; rerun the handover"
        ),
        "{error}"
    );
    assert!(
        error.contains("except old-1, old-7") && !error.contains("old-9"),
        "the refusal didn't union the fresh set under the retraction: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    let published = manager.read_record("mu-worker").unwrap();
    assert_ne!(published.token, token, "the revive didn't publish");
    assert!(revive_journal.is_file());
    assert_eq!(
        carry_ids(
            &registry(&fixture)
                .join(".restarts/custody")
                .join(format!("{}.unrestored.json", published.token))
        ),
        json!(["old-1"]),
        "the refusal spent the published carry"
    );
    assert_eq!(carry_ids(&candidate), json!(["old-9", "old-7"]));

    // A record replaced in the same window is another lane, so the
    // refusal stays bare: quoting the judged set would lend it to
    // the winner, and quoting the winner's would name a lane this
    // handover never judged.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    register(&fixture, "coord-old", 88);
    let new_token = register(&fixture, "coord-new", 99);
    let carry = super::unrestored_carry(&registry(&fixture), "coord-new", &new_token, &["old-1"]);
    manager.coordinator_set("coord-old").unwrap();
    let path = agent_directory(&fixture, "coord-new").join("agent.json");
    let settled_registry = registry(&fixture);
    let replaced = new_token.clone();
    super::super::revive::act_once("handover-before-final-journal-list", move || {
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&replaced, "replacement-generation")).unwrap();
        super::unrestored_carry(
            &settled_registry,
            "coord-new",
            "replacement-generation",
            &["winner-1"],
        );
    });
    let error = manager
        .handover("coord-old", "coord-new")
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "handover target \"coord-new\" was replaced after it was judged, so nothing \
         was designated; rerun the handover"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(
        carry_ids(
            &registry(&fixture).join(".restarts/custody/replacement-generation.unrestored.json")
        ),
        json!(["winner-1"])
    );
    assert_eq!(
        manager.load("coord-new").unwrap().token,
        "replacement-generation"
    );
}

#[test]
fn a_handover_refuses_custody_that_arrived_after_its_reading() {
    // #3437 review. The handover proof recorded only three tokens,
    // and neither a carry nor a switch journal moves one, so either
    // could arrive after the standing reading and ride through the
    // designation unnamed, although a readable revive journal in
    // the same window already refused. The proof keeps the custody
    // files the reading reached, absence included, the final check
    // refuses with the fresh set unioned in, and the designation
    // proves the same files again under the target's lock before it
    // writes. A switch journal holding no prompts counts too: the
    // lane the handover judged isn't the lane standing there, even
    // though no id would say so. What a rerun may then do splits on
    // main's journal pins: a lone carry owes no operation, so it
    // hands over with its set named, while the switch journal
    // fences the designation whole, prompts or none.
    for shape in ["carry", "switch", "switch-empty"] {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        register(&fixture, "coord-old", 88);
        let new_token = register(&fixture, "coord-new", 99);
        let carry =
            super::unrestored_carry(&registry(&fixture), "coord-new", &new_token, &["old-1"]);
        manager.coordinator_set("coord-old").unwrap();
        let window_registry = registry(&fixture);
        let window_token = new_token.clone();
        super::super::revive::act_once("handover-before-final-journal-list", move || {
            if shape == "carry" {
                super::unrestored_carry(&window_registry, "coord-new", &window_token, &["late-1"]);
            } else {
                let journal = window_registry.join(format!(".restarts/{window_token}.json"));
                agent::atomic_json(
                    &journal,
                    &json!({
                        "schema": "agentctl-restart/v1", "name": "coord-new",
                        "token": window_token, "phase": "handoff",
                        "discarded_queued_input": [], "stopped_background_items": [],
                        "harness_switch": {"from": "muse", "harness": "codex",
                                           "profile": "codex-fast", "session": "late-session"},
                        "replace": Value::Null,
                        "orphan_custody_unrestored": if shape == "switch" {
                            json!(["switch-1"])
                        } else {
                            json!([])
                        },
                    }),
                )
                .unwrap();
            }
        });

        let error = manager
            .handover("coord-old", "coord-new")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "the custody standing for handover target \"coord-new\" changed after it was \
                 judged, so nothing was designated; rerun the handover"
            ),
            "{shape}: {error}"
        );
        let named = match shape {
            "carry" => "except old-1, late-1",
            "switch" => "except old-1, switch-1",
            _ => "except old-1",
        };
        assert!(
            error.contains(named),
            "{shape}: the refusal didn't union the fresh set: {error}"
        );
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some("coord-old"),
            "{shape}: the designation moved"
        );
        assert_eq!(
            manager.load("coord-old").unwrap().lifecycle,
            "running",
            "{shape}"
        );
        assert_eq!(
            manager.load("coord-new").unwrap().token,
            new_token,
            "{shape}"
        );
        if shape == "carry" {
            assert_eq!(carry_ids(&carry), json!(["old-1", "late-1"]), "{shape}");
        } else {
            assert!(
                registry(&fixture)
                    .join(format!(".restarts/{new_token}.json"))
                    .is_file(),
                "{shape}: the refusal took the late journal"
            );
        }

        // A rerun judges the lane as it stands now, so the set the
        // refusal named reaches the designation's own answer. A lone
        // carry hands over, since it owes no operation; a switch
        // journal fences the designation whole instead, and the
        // rerun's standing reading names the same set in that fence.
        if shape == "carry" {
            let result = manager.handover("coord-old", "coord-new").unwrap();
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("coord-new"),
                "{shape}: {result}"
            );
            assert_eq!(
                result["orphan_custody_unrestored"],
                json!(["old-1", "late-1"]),
                "{shape}: {result}"
            );
        } else {
            let error = manager
                .handover("coord-old", "coord-new")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(
                    "coordinator set refused: \"coord-new\" carries a pending revive, \
                     rename, or restart journal, which reserves the name and still owes \
                     its operation; finish that journal first; if it's a superseded \
                     switch or replace copy no operation can finish, a Rust revive, \
                     restart, or switch rerun of its own lane retires it into \
                     `.restarts/custody/retired/` and reports it; nothing was changed"
                ),
                "{shape}: {error}"
            );
            assert!(
                error.contains(named),
                "{shape}: the journal fence didn't name the set it leaves standing: {error}"
            );
            if shape == "switch-empty" {
                assert!(
                    !error.contains("switch-1"),
                    "{shape}: the fence named a prompt nobody holds: {error}"
                );
            }
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("coord-old"),
                "{shape}: a fenced rerun moved the designation"
            );
            assert_eq!(
                manager.load("coord-old").unwrap().lifecycle,
                "running",
                "{shape}"
            );
            assert_eq!(
                manager.load("coord-new").unwrap().token,
                new_token,
                "{shape}"
            );
            assert_eq!(carry_ids(&carry), json!(["old-1"]), "{shape}");
            assert_eq!(
                carry_ids(&registry(&fixture).join(format!(".restarts/{new_token}.json"))),
                if shape == "switch" {
                    json!(["switch-1"])
                } else {
                    json!([])
                },
                "{shape}: the fence spent the journal's copy"
            );
        }
    }

    // A revived target gets the same proof (#3437 review). Its
    // outcome was the reading, so a carry settled under the
    // published token after the revive used to ride through beside
    // a record and a journal pair that hadn't moved at all.
    let (fixture, token, revive_journal, _carry, _candidate) =
        super::launch_spec::dead_candidate_custody();
    register(&fixture, "coord-old", 88);
    fixture.manager().coordinator_set("coord-old").unwrap();
    let pane = fixture
        .manager()
        .read_record("mu-worker")
        .unwrap()
        .pane_id
        .unwrap();
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let window_registry = registry(&fixture);
    let path = registry(&fixture).join("agents/mu-worker/agent.json");
    super::super::revive::act_once("handover-before-final-journal-list", move || {
        let doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let published = doc["token"].as_str().unwrap().to_owned();
        super::unrestored_carry(&window_registry, "mu-worker", &published, &["late-1"]);
    });
    let manager = fixture.manager();
    let error = manager
        .handover("coord-old", "mu-worker")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "the custody standing for handover target \"mu-worker\" changed after it was \
             judged, so nothing was designated; rerun the handover"
        ),
        "{error}"
    );
    assert!(
        error.contains("except old-1, late-1") && !error.contains("old-9"),
        "the refusal didn't union the late carry under the retraction: {error}"
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-old"),
        "the designation moved"
    );
    assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
    let published = manager.read_record("mu-worker").unwrap();
    assert_ne!(published.token, token, "the revive didn't publish");
    assert!(!revive_journal.exists(), "the revive left its journal");
    assert_eq!(
        carry_ids(
            &registry(&fixture)
                .join(".restarts/custody")
                .join(format!("{}.unrestored.json", published.token))
        ),
        json!(["old-1", "late-1"]),
        "the refusal spent the published carry"
    );
}

#[test]
fn handover_refuses_a_kept_old_name_of_the_same_lane() {
    // #3437 review. The raw comparison was the only same-lane check,
    // and the very next step canonicalised the target, so a kept old
    // name in either position designated the old lane as its own
    // successor and then stopped it. The stop guard already compared
    // canonical names, which is why `stop --handover-to` refused the
    // alias while `handover` didn't.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    manager
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    for (old, new) in [("reviewer", "worker"), ("worker", "reviewer")] {
        let error = manager.handover(old, new).unwrap_err().to_string();
        assert!(
            error.contains("handover needs two different agent names"),
            "{old} -> {new}: {error}"
        );
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some("reviewer"),
            "{old} -> {new}: the designation moved"
        );
        assert_eq!(
            manager.load("reviewer").unwrap().lifecycle,
            "running",
            "{old} -> {new}: the lane stopped itself"
        );
    }
}

#[test]
fn a_handover_stop_refuses_before_the_designation_moves() {
    // #3328 review. The guard preflighted `--keep-slot` alone, and
    // skipped the dead paths outright, so a wrong token or digest
    // moved the designation and only then refused. Each case here is
    // a stop that can't run, and the old coordinator has to come out
    // of every one still designated and still running.
    fn refused(manager: &ManagedAgents<'_, Fake>, old: &str, mut options: StopOptions) -> String {
        match crate::cli::guard_designated_coordinator_stop(
            manager,
            old,
            Some("coord-new"),
            false,
            &mut options,
        ) {
            Err(crate::cli::CoordinatorStopError::Usage(message)) => message,
            Err(crate::cli::CoordinatorStopError::Agent(error)) => error.to_string(),
            Ok(_) => panic!("the guard handed over for a stop that can't run"),
        }
    }
    fn still_old(fixture: &Fixture, old: &str) {
        let manager = fixture.manager();
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some(old),
            "the designation moved"
        );
        assert_eq!(manager.load(old).unwrap().lifecycle, "running");
    }
    // An archive standing where this record would go, built the way
    // production builds it (#3328 review). A plain `create_dir_all`
    // leaves `archive/` at 0755 under an ordinary umask, and the
    // private-directory refusal then arrives before the collision
    // these cases exist to prove — in the cloud case too, which the
    // first failure never reached.
    fn standing_archive(fixture: &Fixture, name: &str, token: &str) {
        let archive = registry(fixture).join("archive");
        agent::create_private_directory(&archive, "agent archive", false, false).unwrap();
        DirBuilder::new()
            .mode(0o700)
            .create(archive.join(format!("{name}-{token}")))
            .unwrap();
    }
    let wrong_token = || StopOptions {
        expected_token: Some("someone-elses-generation".to_owned()),
        ..StopOptions::default()
    };

    // A pane, a headless lane and a cloud record each refuse a wrong
    // generation through their own guards.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let old_token = register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 99);
    manager.coordinator_set("coord-old").unwrap();
    assert!(refused(&manager, "coord-old", wrong_token()).contains("was replaced"));
    still_old(&fixture, "coord-old");
    // The dead path's exact bytes are the likeliest refusal of all,
    // and they used to be the one thing never judged.
    let error = refused(
        &manager,
        "coord-old",
        StopOptions {
            expected_token: Some(old_token.clone()),
            retire_dead_native: true,
            expected_record_sha256: Some("a".repeat(64)),
            ..StopOptions::default()
        },
    );
    assert!(error.contains("record changed"), "{error}");
    still_old(&fixture, "coord-old");
    // A flag for another runtime, and an archive already standing
    // where this record would go.
    let error = refused(
        &manager,
        "coord-old",
        StopOptions {
            skip_cloud_halt: true,
            ..StopOptions::default()
        },
    );
    assert!(error.contains("only to agentcloud"), "{error}");
    still_old(&fixture, "coord-old");
    standing_archive(&fixture, "coord-old", &old_token);
    let error = refused(&manager, "coord-old", StopOptions::default());
    assert!(error.contains("existing agent archive"), "{error}");
    still_old(&fixture, "coord-old");

    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "coord-old",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    register(&fixture, "coord-new", 99);
    manager.coordinator_set("coord-old").unwrap();
    assert!(refused(&manager, "coord-old", wrong_token()).contains("was replaced"));
    still_old(&fixture, "coord-old");

    let fixture = Fixture::new();
    let manager = fixture.manager();
    register_cloud(
        &fixture,
        &manager,
        "coord-old",
        88,
        "11111111-2222-3333-4444-555555555555",
    );
    register(&fixture, "coord-new", 99);
    manager.coordinator_set("coord-old").unwrap();
    assert!(refused(&manager, "coord-old", wrong_token()).contains("was replaced"));
    still_old(&fixture, "coord-old");
    // The cloud stop only reaches its archive after the halt, so a
    // collision there is exactly what a preflight is for. Skipping
    // the halt keeps agentcloud out of it entirely.
    let token = manager.load("coord-old").unwrap().token;
    standing_archive(&fixture, "coord-old", &token);
    let error = refused(
        &manager,
        "coord-old",
        StopOptions {
            skip_cloud_halt: true,
            ..StopOptions::default()
        },
    );
    assert!(error.contains("existing agent archive"), "{error}");
    still_old(&fixture, "coord-old");
}

#[test]
fn the_designation_names_one_generation_and_reports_what_became_of_it() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    assert_eq!(manager.coordinator_show().unwrap()["designated"], false);
    assert!(manager.coordinator_set("nobody").is_err());
    let token = register(&fixture, "coordinator", 88);
    let shown = manager.coordinator_set("coordinator").unwrap();
    assert_eq!(shown["designated"], true);
    assert_eq!(shown["name"], "coordinator");
    assert_eq!(shown["token"], json!(token));
    assert_eq!(shown["state"], "running");
    // The fixture's harness belongs to another boot, so no process ID is offered for it.
    assert_eq!(shown["harness_pid"], Value::Null);
    let file = agent::read_private_json(&registry(&fixture).join("coordinator.json")).unwrap();
    assert_eq!(file["schema"], "agentctl-coordinator/v1");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coordinator")
    );

    // The same name with another token is another agent.
    let mut document = record(&fixture, "coordinator");
    document["token"] = json!("someone-else");
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    assert_eq!(manager.coordinator_show().unwrap()["state"], "replaced");
    assert_eq!(manager.designated_coordinator().unwrap(), None);

    // Stopped: its record is archived under NAME-TOKEN.
    fs::rename(
        registry(&fixture).join("agents/coordinator"),
        registry(&fixture).join("agents/stale-copy"),
    )
    .unwrap();
    assert_eq!(manager.coordinator_show().unwrap()["state"], "missing");
    let archive = registry(&fixture).join("archive");
    agent::create_private_directory(&archive, "archive", false, false).unwrap();
    DirBuilder::new()
        .mode(0o700)
        .create(archive.join(format!("coordinator-{token}")))
        .unwrap();
    assert_eq!(
        manager.coordinator_show().unwrap()["state"],
        "coordinator-stopped"
    );

    let cleared = manager.coordinator_clear().unwrap();
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["previous"]["name"], "coordinator");
    assert_eq!(manager.coordinator_clear().unwrap()["cleared"], false);
    assert!(!registry(&fixture).join("coordinator.json").exists());
}

/// #721: `coordinator set NEW` fixes agent-teams declarations pinned to
/// the old coordinator (pin dropped) and flags any pinned elsewhere.
#[test]
fn coordinator_set_fixes_declarations_pinned_to_the_old_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    // Declarations under a scratch agent-teams state dir naming this registry.
    let state = fixture.root.join("teams-state");
    let registry_text = canonical_registry(&fixture);
    let write_declaration = |team: &str, pinned: Option<&str>| {
        let dir = state.join("teams.d").join(team);
        fs::create_dir_all(&dir).unwrap();
        let mut deliverer = json!({"kind": "agentctl-queue", "registry": registry_text});
        if let Some(agent) = pinned {
            deliverer["agent"] = json!(agent);
        }
        let document = json!({
            "schema": "agent-teams-declaration/v1", "team": team,
            "deliverer": deliverer, "coordinator": {"designation": "registry"},
            "accepts_from": [], "limits": {},
        });
        agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
        dir.join("declaration.json")
    };
    let pinned_old = write_declaration("tools", Some("coord-old"));
    let pinned_other = write_declaration("sim", Some("someone-else"));
    let _unpinned = write_declaration("plain", None);
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 3, "{report}");
    assert_eq!(handover["fixed"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(handover["fixed"][0]["team"], "tools");
    assert_eq!(handover["flagged"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(handover["flagged"][0]["team"], "sim");
    let fixed_doc = agent::read_private_json(&pinned_old).unwrap();
    assert!(fixed_doc["deliverer"].get("agent").is_none(), "{fixed_doc}");
    assert_eq!(fixed_doc["deliverer"]["registry"], json!(registry_text));
    let flagged_doc = agent::read_private_json(&pinned_other).unwrap();
    assert_eq!(flagged_doc["deliverer"]["agent"], "someone-else");
}

#[test]
fn the_designation_follows_a_revived_generation_through_its_former_tokens() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    let mut document = record(&fixture, "coordinator");
    document["token"] = json!("coordinator-revived");
    document["former_tokens"] = json!([token]);
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    let shown = manager.coordinator_show().unwrap();
    assert_eq!(shown["state"], "running");
    assert_eq!(shown["token"], "coordinator-revived");
    assert_eq!(shown["designated_token"], json!(token));
}

/// One flat record in the canonical nested v2 shape, as the nested
/// tests encode it, carrying `extensions`.
pub(super) fn nested_v2_record(flat: &Value, extensions: Value) -> Value {
    let mut argv = vec![flat["harness"].clone()];
    argv.extend(flat["arguments"].as_array().unwrap().iter().cloned());
    json!({
        "schema": "agentctl-session/v2",
        "name": flat["name"],
        "token": flat["token"],
        "created_at": flat["created_at"],
        "lifecycle": flat["lifecycle"],
        "launch": {
            "schema": "agentctl-launch/v1",
            "harness": flat["harness"],
            "cwd": flat["cwd"],
            "adapter": flat["adapter"],
            "mode": flat["mode"],
            "backend": flat["backend"],
            "model": flat["model"],
            "resume": flat["resume"],
            "profile": null,
            "argv": argv,
            "environment_names": [],
            "runtime_home": flat["runtime_home"],
            "runtime_ownership": "owned",
            "executable": null,
        },
        "workspace_id": flat["workspace_id"],
        "tab_id": flat["tab_id"],
        "pane_id": flat["pane_id"],
        "session_agent": flat["session_agent"],
        "session_value": flat["session_value"],
        "startup_warning": flat["startup_warning"],
        "effective_reasoning_effort": flat["effective_reasoning_effort"],
        "error": flat["error"],
        "goal": flat["goal"],
        "goal_delivery": flat["goal_delivery"],
        "goal_session_id": flat["goal_session_id"],
        "goal_command": flat["goal_command"],
        "goal_messages": flat["goal_messages"],
        "goal_message_id": flat["goal_message_id"],
        "paused": flat["paused"],
        "pane_reported_by_agentctl": flat["pane_reported_by_agentctl"],
        "custom_process_identity": flat["custom_process_identity"],
        "foreign_shell_identity": flat["foreign_shell_identity"],
        "runner_identity": null,
        "extensions": extensions,
    })
}

#[test]
fn a_nested_parents_former_tokens_resolve_its_children_and_designation() {
    // #2950 round 3: a nested row keeps its former tokens in its
    // extensions, and they resolve exactly as a flat record's do —
    // a child's edge naming the parent's earlier token counts the
    // child as its report, and a designation naming that token
    // still designates the parent.
    let fixture = Fixture::new();
    register(&fixture, "nested-parent", 88);
    register(&fixture, "child", 66);
    let manager = fixture.manager();
    // The grant rides in the extensions beside the former tokens,
    // as a real nested row keeps both. Dropping it here would make
    // the parent nominal, and the child would roll up for a reason
    // this case doesn't mean to test.
    let flat = record(&fixture, "nested-parent");
    let nested = nested_v2_record(
        &flat,
        json!({
            "former_tokens": ["nested-parent-old"],
            "manager_role": flat["manager_role"],
        }),
    );
    agent::atomic_json(
        &registry(&fixture).join("agents/nested-parent/agent.json"),
        &nested,
    )
    .unwrap();
    let mut child = record(&fixture, "child");
    child["managed_by"] = json!({
        "agent": "nested-parent",
        "registry": canonical_registry(&fixture),
        "token": "nested-parent-old",
        "proof": "assigned",
    });
    agent::atomic_json(&registry(&fixture).join("agents/child/agent.json"), &child).unwrap();

    let facts = manager.ordering_facts();
    assert_eq!(
        facts.parents.get("child").map(String::as_str),
        Some("nested-parent")
    );
    assert_eq!(facts.counts()["nested-parent"].direct, 1);
    assert_eq!(manager.counted_direct_reports("nested-parent"), ["child"]);
    let tree = manager.tree().unwrap();
    let roots = tree["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{tree}");
    assert_eq!(roots[0]["name"], "nested-parent");
    assert_eq!(roots[0]["children"][0]["name"], "child");

    agent::atomic_json(
        &registry(&fixture).join("coordinator.json"),
        &json!({
            "schema": "agentctl-coordinator/v1", "name": "nested-parent",
            "token": "nested-parent-old", "set_at": 0,
        }),
    )
    .unwrap();
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("nested-parent")
    );
}

#[test]
fn an_empty_token_or_nonfinite_set_at_designation_designates_nobody() {
    // #2950 round 3: an empty designation token must not match a
    // record whose former tokens carry an empty string, a reserved
    // name designates nobody, and a `set_at` of `1e999` is no
    // designation — the strict read refuses each, and the
    // best-effort ordering read answers nobody designated.
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    let mut document = record(&fixture, "coordinator");
    document["former_tokens"] = json!([""]);
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    let designation_path = registry(&fixture).join("coordinator.json");
    let write_designation = |text: String| {
        fs::write(&designation_path, text).unwrap();
        fs::set_permissions(&designation_path, fs::Permissions::from_mode(0o600)).unwrap();
    };

    write_designation(
        json!({
            "schema": "agentctl-coordinator/v1", "name": "coordinator",
            "token": "", "set_at": 0,
        })
        .to_string(),
    );
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);
    assert_eq!(
        crate::subagents::registry_tree_view(&registry(&fixture)).designated,
        None
    );

    write_designation(
        json!({
            "schema": "agentctl-coordinator/v1", "name": "agents",
            "token": token, "set_at": 0,
        })
        .to_string(),
    );
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);

    write_designation(format!(
        "{{\"schema\": \"agentctl-coordinator/v1\", \"name\": \"coordinator\", \
         \"token\": \"{token}\", \"set_at\": 1e999}}"
    ));
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);

    manager.coordinator_set("coordinator").unwrap();
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coordinator")
    );
}

#[test]
fn coordinator_set_writes_only_the_fixture_index() {
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    let result = manager.coordinator_set("coordinator").unwrap();
    let index = fixture.root.join("coordinator-index");
    assert!(std::fs::read_dir(&index).unwrap().count() == 1, "{result}");
}

#[test]
fn manage_moves_control_and_refuses_itself_cycles_and_an_unproved_caller() {
    let fixture = Fixture::new();
    let coordinator = register(&fixture, "coordinator", 88);
    let lieutenant = register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    let mut manager = fixture.manager();

    let error = manager.manage("worker", ManageAction::Caller).unwrap_err();
    assert!(error.to_string().contains("--by NAME"), "{error}");
    manager.caller_ancestry = called_from(&[77, 88]);
    let changed = manager.manage("worker", ManageAction::Caller).unwrap();
    assert_eq!(
        changed["managed_by"]["agent"], "lieutenant",
        "the nearest ancestor wins"
    );
    assert_eq!(changed["managed_by"]["token"], json!(lieutenant));
    assert_eq!(changed["previous"], Value::Null);

    let changed = manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    assert_eq!(changed["managed_by"]["proof"], "assigned");
    assert_eq!(changed["managed_by"]["token"], json!(coordinator));

    let error = manager
        .manage("coordinator", ManageAction::By("worker".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("cycle"), "{error}");
    let error = manager
        .manage("worker", ManageAction::By("worker".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("itself"), "{error}");
    assert!(manager
        .manage("worker", ManageAction::By("nobody".to_owned()))
        .is_err());

    // #2750: --pin only pins; a plain manage then moves it and keeps the pin.
    manager
        .manage("worker", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager.manage("worker", ManageAction::Pin).unwrap();
    assert_eq!(
        record(&fixture, "worker")["managed_by"]["agent"],
        "coordinator"
    );
    let moved = manager.manage("worker", ManageAction::Caller).unwrap();
    assert_eq!(moved["managed_by"]["agent"], "lieutenant");
    assert_eq!(record(&fixture, "worker")["pinned"], true);
    let cleared = manager.manage("worker", ManageAction::Clear).unwrap();
    assert_eq!(cleared["managed_by"], Value::Null);
    assert_eq!(cleared["previous"]["agent"], "lieutenant");
    assert!(record(&fixture, "worker").get("managed_by").is_none());
}

#[test]
fn the_tree_hangs_every_agent_under_its_manager_and_the_rest_under_the_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    register(&fixture, "loner", 55);
    // Only the lieutenant manages a span here. The fixture grants
    // everyone, and this case reads the rendered words whole, so
    // the other rows drop the role the case doesn't mean them to
    // hold rather than teaching the expectation to call a loner a
    // granted manager.
    for name in ["coordinator", "worker", "loner"] {
        let mut document = record(&fixture, name);
        document.as_object_mut().unwrap().remove("manager_role");
        agent::atomic_json(
            &agent_directory(&fixture, name).join("agent.json"),
            &document,
        )
        .unwrap();
    }
    let manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("worker", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    let tree = manager.tree().unwrap();
    assert_eq!(tree["coordinator"], "coordinator");
    assert_eq!(tree["owner_principal"], "owner");
    assert_eq!(
        manager.status("coordinator").unwrap()["owner_principal"],
        "owner"
    );
    assert!(manager
        .status("worker")
        .unwrap()
        .get("owner_principal")
        .is_none());
    assert_eq!(tree["agents"], 4);
    let roots = tree["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["name"], "coordinator");
    assert_eq!(roots[0]["control"], "designated-coordinator");
    let children: Vec<&str> = roots[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["name"].as_str().unwrap())
        .collect();
    assert_eq!(children, ["lieutenant", "loner"]);
    let lieutenant = &roots[0]["children"][0];
    assert_eq!(lieutenant["children"][0]["name"], "worker");
    assert_eq!(lieutenant["children"][0]["harness_pid"], Value::Null);
    assert_eq!(roots[0]["children"][1]["control"], "unmanaged");
    assert_eq!(roots[0]["pinned"], true);
    assert_eq!(roots[0]["pinned_source"], "coordinator");
    assert_eq!(lieutenant["pinned"], true);
    assert_eq!(lieutenant["pinned_source"], "manager");
    let text = render_tree(&tree);
    assert_eq!(
        text,
        "owner (principal)\ncoordinator (designated coordinator; running; pinned)\n\
         ├── lieutenant (running; pinned; granted manager)\n\
         │   └── worker (running)\n\
         └── loner (running; no manager recorded)\n"
    );

    // A manager that is gone leaves its worker under the coordinator, said as such.
    fs::rename(
        registry(&fixture).join("agents/lieutenant"),
        registry(&fixture).join("agents/gone"),
    )
    .unwrap();
    let mut gone = record(&fixture, "gone");
    gone["name"] = json!("gone");
    gone["token"] = json!("gone-generation");
    agent::atomic_json(&registry(&fixture).join("agents/gone/agent.json"), &gone).unwrap();
    let text = render_tree(&manager.tree().unwrap());
    assert!(
        text.contains("worker (running; managed by lieutenant outside this registry or stopped)"),
        "{text}"
    );
    manager.coordinator_clear().unwrap();
    assert!(render_tree(&manager.tree().unwrap()).starts_with("(no coordinator designated"));
}

#[test]
fn relationship_sends_resolve_manager_children_and_skip_level() {
    // #1904: a three-level scratch tree coordinator -> lieutenant -> lane,
    // plus a second lane and an unmanaged agent.
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "lane", 66);
    register(&fixture, "lane-b", 65);
    register(&fixture, "loner", 55);
    let mut manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("lane", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    manager
        .manage("lane-b", ManageAction::By("lieutenant".to_owned()))
        .unwrap();

    // The proved caller is the nearest registered harness ancestor.
    manager.caller_ancestry = called_from(&[66]);
    assert_eq!(manager.proved_caller().unwrap(), "lane");
    // --to-manager from the lane reaches the lieutenant, not the coordinator.
    assert_eq!(
        manager.manager_target("lane").unwrap(),
        ("lieutenant".to_owned(), false)
    );
    // --to-manager with no manager falls back to the designated coordinator.
    assert_eq!(
        manager.manager_target("loner").unwrap(),
        ("coordinator".to_owned(), true)
    );
    assert_eq!(
        manager.manager_target("lieutenant").unwrap(),
        ("coordinator".to_owned(), false)
    );

    // --to-children reaches proved reports only. The loner hangs
    // under the coordinator for display, and that placement alone
    // doesn't put it in the coordinator's broadcast.
    assert_eq!(
        manager.live_children("lieutenant").unwrap(),
        ["lane", "lane-b"]
    );
    assert_eq!(
        manager.live_children("coordinator").unwrap(),
        ["lieutenant"]
    );
    assert!(manager.live_children("lane").unwrap().is_empty());
    assert!(!manager.manages("coordinator", "loner"));

    // list/status nesting counts the loner where the tree hung
    // it, while the counted span doesn't.
    assert_eq!(manager.children_count("coordinator"), 2);
    assert_eq!(
        manager.counted_direct_reports("coordinator"),
        ["lieutenant"]
    );
    assert_eq!(manager.children_count("lieutenant"), 2);
    assert_eq!(manager.children_count("lane"), 0);
    let status = manager.status("lieutenant").unwrap();
    assert_eq!(status["managed_by"]["agent"], "coordinator");
    assert_eq!(status["children_count"], 2);

    // Skip-level is computed at send time: grandparent and grandchild sends
    // are marked with the chain, direct and peer sends stay plain.
    assert_eq!(
        manager.skip_level_for("coordinator", "lane").as_deref(),
        Some("coordinator -> lane via lieutenant")
    );
    assert_eq!(
        manager.skip_level_for("lane", "coordinator").as_deref(),
        Some("lane -> coordinator via lieutenant")
    );
    assert_eq!(manager.skip_level_for("lane", "lieutenant"), None);
    assert_eq!(manager.skip_level_for("lieutenant", "lane"), None);
    assert_eq!(manager.skip_level_for("lane", "lane-b"), None);
    assert_eq!(manager.skip_level_for("coordinator", "loner"), None);
    assert_eq!(manager.skip_level_for("lane", "lane"), None);

    // A durable copy queued for the lane carries the skip-level header and
    // parses back with the field intact.
    let mark = manager.skip_level_for("coordinator", "lane").unwrap();
    let stamped = crate::sender_header::stamp_with_fields(
        "report when the gate lands",
        &crate::sender_header::Sender::Agent("coordinator".to_owned()),
        crate::sender_header::ROUTE,
        &[("skip-level".to_owned(), mark)],
    );
    manager
        .queue_identified("lane", &stamped, None, None, Some("skip-1"))
        .unwrap();
    let pending = manager.pending_prompts("lane").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, "skip-1");
    let header = crate::sender_header::parse(stamped.lines().next().unwrap()).unwrap();
    assert_eq!(header.sender, "coordinator");
    assert_eq!(
        header.field("skip-level"),
        Some("coordinator -> lane via lieutenant")
    );

    // An unproved caller is refused, as with manage.
    let human = fixture.manager();
    assert!(human.proved_caller().is_err());
}

#[test]
fn restore_accepts_a_coordinator_named_by_a_live_alias() {
    use crate::restore::RestoreConfig;
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    manager
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    // The designation followed the rename by token; restore.json still
    // names the old name, kept as an alias of the same agent.
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("reviewer")
    );
    let mut config = RestoreConfig::load(&registry(&fixture)).unwrap();
    config.coordinator = Some("worker".to_owned());
    config.resolve_coordinator_alias(&manager, Some("reviewer"));
    assert_eq!(config.coordinator.as_deref(), Some("reviewer"));
    config
        .follow_designation(Some("reviewer".to_owned()))
        .unwrap();
}

#[test]
fn restore_follows_the_designation_and_keeps_its_own_coordinator_on_a_conflict() {
    use crate::restore::RestoreConfig;
    let fixture = Fixture::new();
    agent::create_private_directory(&registry(&fixture), "agent registry", true, true).unwrap();
    let mut config = RestoreConfig::load(&registry(&fixture)).unwrap();
    config
        .follow_designation(Some("coordinator".to_owned()))
        .unwrap();
    assert_eq!(config.coordinator.as_deref(), Some("coordinator"));
    config.follow_designation(None).unwrap();
    assert_eq!(config.coordinator.as_deref(), Some("coordinator"));
    let error = config
        .follow_designation(Some("other".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("disagree") || error.to_string().contains("designates"));
    assert_eq!(
        config.coordinator.as_deref(),
        Some("coordinator"),
        "restore.json wins"
    );
    let mut excluding = RestoreConfig::load(&registry(&fixture)).unwrap();
    excluding.exclude = vec!["stale".to_owned()];
    assert!(excluding
        .follow_designation(Some("stale".to_owned()))
        .is_err());
    assert_eq!(
        excluding.coordinator, None,
        "an excluded designation is not taken"
    );
}

#[test]
fn host_index_names_one_file_per_registry() {
    let dir = PathBuf::from("/tmp/index");
    let a = host_index_path(&dir, "/home/u/work/one/.agentctl");
    let b = host_index_path(&dir, "/home/u/work/two/.agentctl");
    assert_ne!(a, b);
    assert_eq!(
        a,
        host_index_path(&dir, "/home/u/work/one/.agentctl"),
        "same registry, same file"
    );
    assert!(a.extension().is_some_and(|ext| ext == "json"));
}

#[test]
fn harness_repo_origins_reads_dotgit_configs() {
    let root = std::env::temp_dir().join(format!(
        "agentctl-origins-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    let checkout = root.join("agent-utils");
    fs::create_dir_all(checkout.join(".git")).unwrap();
    fs::write(
        checkout.join(".git/config"),
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.invalid/org/repo\n[remote \"upstream\"]\n\turl = https://example.invalid/other/repo\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("plain")).unwrap();
    assert_eq!(
        harness_repo_origins(&root),
        vec!["https://example.invalid/org/repo".to_string()]
    );
    let _ = fs::remove_dir_all(&root);
}

/// #721: watch-agents' declaration flags name the pinned, retired target
/// and the fix, in `agent-teams check` vocabulary.
#[test]
fn team_declaration_flags_name_the_pinned_retired_target() {
    use crate::subagents::team_declaration_flags;
    let fixture = Fixture::new();
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager.coordinator_set("coord-new").unwrap();
    let state = fixture.root.join("teams-state-flags");
    let dir = state.join("teams.d").join("tools");
    fs::create_dir_all(&dir).unwrap();
    let document = json!({
        "schema": "agent-teams-declaration/v1", "team": "tools",
        "deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coord-old"},
        "coordinator": {"designation": "registry"},
        "accepts_from": [], "limits": {},
    });
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    let flags = team_declaration_flags(&registry(&fixture), &state);
    let kinds: Vec<&str> = flags
        .iter()
        .map(|flag| flag["kind"].as_str().unwrap_or("?"))
        .collect();
    assert!(kinds.contains(&"pinned-agent"), "{flags:?}");
    assert!(kinds.contains(&"target-not-designated"), "{flags:?}");
    assert!(kinds.contains(&"target-missing"), "{flags:?}");
    assert!(
        flags
            .iter()
            .all(|flag| flag["fix"].as_str().is_some_and(|fix| !fix.is_empty())),
        "every flag names its fix: {flags:?}"
    );
}

/// A declaration under `state` for `team`, delivering through `registry_text`.
fn write_team_declaration(state: &Path, team: &str, registry_text: &str, extra: Value) -> PathBuf {
    let dir = state.join("teams.d").join(team);
    fs::create_dir_all(&dir).unwrap();
    let mut document = json!({
        "schema": "agent-teams-declaration/v1", "team": team,
        "deliverer": {"kind": "agentctl-queue", "registry": registry_text},
        "coordinator": {"designation": "registry"},
        "accepts_from": [], "limits": {},
    });
    for (key, value) in extra.as_object().unwrap() {
        document[key] = value.clone();
    }
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    dir.join("declaration.json")
}

/// Review finding 3: a handover also rewrites a declaration's pinned coordinator process (the
/// old coordinator's harness) to the registry designation, so the new coordinator may send;
/// a pin to some other live process is flagged, not rewritten. A differently spelled path to
/// the registry (trailing slash, symlink) is still matched.
#[test]
fn coordinator_set_rewrites_a_pinned_designation_of_the_old_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-pinned");
    let link = fixture.root.join("registry-link");
    std::os::unix::fs::symlink(registry(&fixture), &link).unwrap();
    let pinned_old = write_team_declaration(
        &state,
        "tools",
        &format!("{}/", canonical_registry(&fixture)),
        json!({"coordinator": {"designation": "pinned", "harness_identity": Fake::harness(88)}}),
    );
    let pinned_other = write_team_declaration(
        &state,
        "sim",
        &link.display().to_string(),
        json!({"coordinator": {"designation": "pinned", "harness_identity": Fake::harness(77)}}),
    );
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 2, "{report}");
    assert_eq!(handover["fixed"][0]["team"], "tools", "{report}");
    assert_eq!(
        handover["fixed"][0]["unpinned_designation"], true,
        "{report}"
    );
    assert_eq!(handover["flagged"][0]["team"], "sim", "{report}");
    let fixed = agent::read_private_json(&pinned_old).unwrap();
    assert_eq!(fixed["coordinator"]["designation"], "registry", "{fixed}");
    let flagged = agent::read_private_json(&pinned_other).unwrap();
    assert_eq!(flagged["coordinator"]["designation"], "pinned", "{flagged}");
}

/// Review finding 1, in watch-agents' copy of the checks: a live coordinator beside an archived
/// predecessor of the same name and an archived agent its name prefixes raises no target flag;
/// flags carry a severity, and a pinned name is only a warning.
#[test]
fn team_declaration_flags_match_the_archive_exactly_and_carry_severity() {
    use crate::subagents::team_declaration_flags;
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coordinator", &fixture.root.join("none"))
        .unwrap();
    let archive = registry(&fixture).join("archive");
    for (entry, name) in [
        ("coordinator-1792931619150276422-1347278", "coordinator"),
        (
            "coordinator-tail-1792931619150276999-1347279",
            "coordinator-tail",
        ),
    ] {
        fs::create_dir_all(archive.join(entry)).unwrap();
        fs::write(
            archive.join(entry).join("agent.json"),
            json!({"name": name}).to_string(),
        )
        .unwrap();
    }
    let state = fixture.root.join("teams-state-archive");
    write_team_declaration(&state, "tools", &canonical_registry(&fixture), json!({}));
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert!(flags.is_empty(), "{flags:?}");
    write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coordinator"}}),
    );
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert_eq!(flags[0]["kind"], "pinned-agent");
    assert_eq!(flags[0]["severity"], "warning");
    // A queue recreated for an archived name after its stop leaves it archived.
    fs::create_dir_all(archive.join("old-17-42")).unwrap();
    fs::write(
        archive.join("old-17-42/agent.json"),
        json!({"name": "old"}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(
        agent_queue::registry::directory(&registry(&fixture), "old")
            .unwrap()
            .join("queue"),
    )
    .unwrap();
    write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "old"}}),
    );
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert!(
        flags
            .iter()
            .any(|flag| flag["kind"] == "target-archived" && flag["severity"] == "error"),
        "{flags:?}"
    );
}

/// Review finding 2: watch-agents reads the receiving host's undeliverable notices for teams
/// delivering through its registry, and sets each aside once told.
#[test]
fn team_undeliverable_notices_are_listed_and_set_aside() {
    use crate::subagents::{acknowledge_team_notice, team_undeliverable_notices};
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 89);
    let state = fixture.root.join("teams-state-notices");
    write_team_declaration(&state, "tools", &canonical_registry(&fixture), json!({}));
    write_team_declaration(&state, "elsewhere", "/nonexistent/registry", json!({}));
    for team in ["tools", "elsewhere"] {
        let notices = state.join("teams.d").join(team).join("notices");
        fs::create_dir_all(&notices).unwrap();
        fs::write(
            notices.join("tm-a.json"),
            json!({"event": "undeliverable-notice", "team": team, "id": "tm-a"}).to_string(),
        )
        .unwrap();
    }
    let found = team_undeliverable_notices(&registry(&fixture), &state);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["team"], "tools");
    assert_eq!(found[0].1.get("repeat"), None);
    acknowledge_team_notice(&found[0].0).unwrap();
    assert!(team_undeliverable_notices(&registry(&fixture), &state).is_empty());
    assert!(state.join("teams.d/tools/notices-told/tm-a.json").exists());
    // The sender's retry is refused again: the same message, marked as a repeat.
    fs::write(
        &found[0].0,
        json!({"event": "undeliverable-notice", "team": "tools", "id": "tm-a"}).to_string(),
    )
    .unwrap();
    let again = team_undeliverable_notices(&registry(&fixture), &state);
    assert_eq!(again[0].1["repeat"], true, "{again:?}");
}

/// An agent whose pinned harness the fake client cannot prove gone is not dead.
#[test]
fn unknown_liveness_is_not_dead() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    assert!(!fixture.manager().harness_dead("coord-old"));
}

/// Review of the fix, finding 3: `agent-teams init --coordinator-self` writes a pinned process
/// and no registry. A handover moves a pin to exactly the old coordinator's harness onto the
/// new one's, and leaves a pin to any other process alone.
#[test]
fn coordinator_set_moves_a_registryless_pin_from_the_old_harness_to_the_new() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-self");
    let pinned = |team: &str, pid: u64| {
        let dir = state.join("teams.d").join(team);
        fs::create_dir_all(&dir).unwrap();
        let document = json!({
            "schema": "agent-teams-declaration/v1", "team": team,
            "deliverer": {"kind": "hook-inbox"},
            "coordinator": {"designation": "pinned", "harness_identity": Fake::harness(pid)},
            "accepts_from": [], "limits": {},
        });
        agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
        dir.join("declaration.json")
    };
    let ours = pinned("tools", 88);
    let theirs = pinned("other", 77);
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 1, "{report}");
    assert_eq!(
        handover["fixed"][0]["repinned_designation"], true,
        "{report}"
    );
    let moved = agent::read_private_json(&ours).unwrap();
    assert_eq!(
        moved["coordinator"]["harness_identity"],
        json!(Fake::harness(89))
    );
    let left = agent::read_private_json(&theirs).unwrap();
    assert_eq!(
        left["coordinator"]["harness_identity"],
        json!(Fake::harness(77))
    );
}

/// Review of the fix, finding G: when the old coordinator's record is already gone (stopped
/// first, or retired dead), a deliverer pinned to its name is still recognised and unpinned.
#[test]
fn coordinator_set_unpins_the_old_name_after_its_record_is_gone() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-gone");
    let path = write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coord-old"}}),
    );
    fs::remove_dir_all(agent_directory(&fixture, "coord-old")).unwrap();
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    assert_eq!(
        report["team_declarations"]["fixed"][0]["was_pinned"], "coord-old",
        "{report}"
    );
    let fixed = agent::read_private_json(&path).unwrap();
    assert!(fixed["deliverer"].get("agent").is_none(), "{fixed}");
}

/// Review round 2, finding G: a registry-less pin to the old coordinator's harness is moved
/// even when the old coordinator was stopped (archived) before `coordinator set`.
#[test]
fn coordinator_set_moves_a_registryless_pin_of_an_archived_coordinator() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    // Archive the old record as a stop does.
    let archive = registry(&fixture).join("archive");
    fs::create_dir_all(&archive).unwrap();
    fs::rename(
        agent_directory(&fixture, "coord-old"),
        archive.join(format!("coord-old-{token}")),
    )
    .unwrap();
    let state = fixture.root.join("teams-state-archived-self");
    let dir = state.join("teams.d").join("tools");
    fs::create_dir_all(&dir).unwrap();
    let document = json!({
        "schema": "agent-teams-declaration/v1", "team": "tools",
        "deliverer": {"kind": "hook-inbox"},
        "coordinator": {"designation": "pinned", "harness_identity": Fake::harness(88)},
        "accepts_from": [], "limits": {},
    });
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    assert_eq!(
        report["team_declarations"]["fixed"][0]["repinned_designation"], true,
        "{report}"
    );
    let moved = agent::read_private_json(&dir.join("declaration.json")).unwrap();
    assert_eq!(
        moved["coordinator"]["harness_identity"],
        json!(Fake::harness(89))
    );
}

/// A fake Herdr socket at `path` that answers `connections` requests, `tab.list` with `tabs`
/// (tab IDs of workspace `workspace`, front first) and `tab.move` with success, and records
/// every request.
fn fake_herdr_socket(
    path: &Path,
    workspace: &str,
    tabs: &[&str],
    connections: usize,
) -> (Arc<Mutex<Vec<Value>>>, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let listed: Vec<Value> = tabs
        .iter()
        .enumerate()
        // Creation numbers that run against the shown order, as after a tab was moved.
        .map(
            |(index, tab)| json!({"tab_id": tab, "workspace_id": workspace, "number": 100 - index}),
        )
        .collect();
    let server = std::thread::spawn(move || {
        for _ in 0..connections {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str() {
                Some("tab.list") => json!({"tabs": listed}),
                _ => json!({"tabs": []}),
            };
            let mut reply =
                serde_json::to_vec(&json!({"id": request["id"], "result": result})).unwrap();
            reply.push(b'\n');
            (&stream).write_all(&reply).unwrap();
            seen.lock().unwrap().push(request);
        }
    });
    (requests, server)
}

/// Register `agent_name` in Herdr workspace `workspace`, launched with `profile`.
fn register_in(fixture: &Fixture, agent_name: &str, pid: u64, profile: Option<&str>) {
    register(fixture, agent_name, pid);
    let manager = fixture.manager();
    let mut record = manager.load(agent_name).unwrap();
    record.workspace_id = Some("w1".to_owned());
    record.profile = profile.map(str::to_owned);
    manager.save(&record).unwrap();
}

#[test]
fn a_subcoord_tab_moves_to_its_canonical_index() {
    // #2950 agentctl-tab-ordering-policy: `sub` is a coordinator because
    // `leaf` reports to it. Its tab moves just after the designated
    // lead's tab, ahead of the workers.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "sub", 83, None);
    register_in(&fixture, "leaf", 84, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(
        &socket,
        "w1",
        &["lead-tab", "worker-1-tab", "sub-tab", "leaf-tab"],
        3,
    );
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("sub", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, Some(1));
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0]["method"], "tab.list");
    assert_eq!(requests[0]["params"], json!({"workspace_id": "w1"}));
    assert_eq!(requests[1]["method"], "tab.move");
    assert_eq!(
        requests[1]["params"],
        json!({"tab_id": "sub-tab", "insert_index": 1})
    );
    // Bring-forward canonicalises the workspace, so the worker that
    // sat between the subcoord and its report also moves behind it.
    assert_eq!(
        requests[2]["params"],
        json!({"tab_id": "leaf-tab", "insert_index": 2})
    );
}

#[test]
fn a_stale_claimant_cannot_downgrade_a_tabs_key_in_bring_forward() {
    // #2950 agentctl-tab-ordering-policy: duplicate tab claims in
    // bring-forward count only as hygiene counts them — verified
    // claims only, a verified seat claim over a viewer claim, and
    // the strongest verified key of one kind — so neither a stale
    // seat duplicate nor a viewer claim on the lead's tab can
    // downgrade the lead tab to a worker's key.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "sub", 82, None);
    register_in(&fixture, "leaf", 83, None);
    register_in(&fixture, "aa-stale", 84, None);
    register_in(&fixture, "zz-stale", 85, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    // `aa-stale` seat-claims the lead's tab; `zz-stale` viewer-claims it.
    let mut stale = manager.load("aa-stale").unwrap();
    stale.tab_id = Some("lead-tab".to_owned());
    manager.save(&stale).unwrap();
    manager
        .set_viewer_tab("zz-stale", Some("lead-tab".to_owned()))
        .unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(
        &socket,
        "w1",
        &["zz-stale-tab", "lead-tab", "sub-tab", "leaf-tab"],
        4,
    );
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("sub", &socket)
        .unwrap();
    server.join().unwrap();
    // The lead tab keeps the lead key, so the subcoord's canonical
    // index is 1, behind it — not 0, ahead of a downgraded tab.
    assert_eq!(moved, Some(1));
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[1]["params"],
        json!({"tab_id": "lead-tab", "insert_index": 0})
    );
    assert_eq!(
        requests[2]["params"],
        json!({"tab_id": "sub-tab", "insert_index": 1})
    );
}

#[test]
fn the_designated_coordinator_tab_moves_to_the_front_whatever_its_profile() {
    let fixture = Fixture::new();
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "lead", 84, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(&socket, "w1", &["worker-1-tab", "lead-tab"], 2);
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, Some(0));
    assert_eq!(
        requests.lock().unwrap()[1]["params"],
        json!({"tab_id": "lead-tab", "insert_index": 0})
    );
}

#[test]
fn a_coordinator_profile_with_zero_reports_no_longer_moves_its_tab() {
    // #2950: the owner definition governs — a coordinator profile with
    // no direct reports ranks as a worker, so its tab stays. The same
    // holds for a plain worker, and for a designated coordinator
    // already first (the socket is listed, nothing moves).
    let fixture = Fixture::new();
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "coord-a", 81, Some("coordinator"));
    register_in(&fixture, "lead", 84, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("herdr.sock");
    for name in ["worker-1", "coord-a"] {
        assert_eq!(
            fixture
                .manager()
                .bring_coordinator_tab_forward_through(name, &socket),
            Ok(None),
            "{name} is no coordinator or liaison: Herdr is never asked"
        );
    }
    let (requests, server) = fake_herdr_socket(&socket, "w1", &["lead-tab", "worker-1-tab"], 1);
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, None);
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn an_unreachable_herdr_socket_is_an_error_for_the_caller_to_report() {
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("no-such-herdr.sock");
    let error = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap_err();
    assert!(error.contains("cannot connect"), "{error}");
}

#[test]
fn list_order_matches_tab_order_under_the_owner_policy() {
    // #2950 agentctl-tab-ordering-policy, end to end on one fixture:
    // the designated lead (two transitive reports through `sub`), the
    // bridge-target liaison, the subcoord, the thread-pinned worker,
    // then workers by name — and the `list` order equals the canonical
    // tab order of the same agents.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "liaison", 82, None);
    register_in(&fixture, "sub", 83, None);
    register_in(&fixture, "leaf", 84, None);
    let pinned_token = register(&fixture, "pinned-one", 85);
    let ended_token = register(&fixture, "ended-one", 86);
    register_in(&fixture, "aardvark", 87, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    // One discovered bridge targeting the liaison, with an active
    // binding pinning `pinned-one` and an ended one for `ended-one`.
    let state_dir = registry(&fixture).join("bridges").join("slack");
    let mut config = crate::chat_runtime::tests::config();
    config.agent_name = "liaison".to_owned();
    let state = crate::chat_runtime::BridgeState::initialize(&state_dir, config).unwrap();
    let binding = |thread: &str, name: &str, token: &str, state_name: &str| {
        crate::chat_runtime::bang::ThreadBinding {
            channel_id: "c1".to_owned(),
            thread_id: thread.to_owned(),
            agent_name: name.to_owned(),
            agent_token: token.to_owned(),
            root_message_id: format!("m-{thread}"),
            opened_at_millis: 1,
            state: state_name.to_owned(),
            ended_reason: (state_name == "ended").then(|| "agent-stopped".to_owned()),
            parent_notice_id: format!("chat-bind-{thread}"),
            parent_notified: true,
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: None,
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
        }
    };
    state
        .save_thread_bindings(&[
            binding("t1", "pinned-one", &pinned_token, "active"),
            binding("t2", "ended-one", &ended_token, "ended"),
        ])
        .unwrap();

    let listed: Vec<String> = manager
        .list_showing_no_probe(false)
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    let want = vec![
        "lead".to_owned(),
        "liaison".to_owned(),
        "sub".to_owned(),
        "pinned-one".to_owned(),
        "aardvark".to_owned(),
        "ended-one".to_owned(),
        "leaf".to_owned(),
    ];
    assert_eq!(listed, want, "list order");
    // The same fixture's canonical tab order agrees agent for agent.
    let facts = manager.ordering_facts();
    let keys = facts.key_map(&listed);
    let tab_entries: Vec<(String, crate::tab_order::OrderKey)> = listed
        .iter()
        .rev()
        .map(|name| (format!("t-{name}"), keys[name].clone()))
        .collect();
    let tab_order: Vec<String> = crate::tab_order::canonical_tabs(&tab_entries)
        .into_iter()
        .map(|tab| tab.trim_start_matches("t-").to_owned())
        .collect();
    assert_eq!(tab_order, want, "tab order matches list order");
}

#[test]
fn tree_children_order_coordinators_before_workers() {
    // #2950: siblings in the control tree order by the shared key, so
    // the subcoord precedes the worker whose name sorts earlier.
    let fixture = Fixture::new();
    register(&fixture, "lead", 81);
    register(&fixture, "sub", 82);
    register(&fixture, "leaf", 83);
    register(&fixture, "aardvark", 84);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    manager
        .manage("aardvark", ManageAction::By("lead".to_owned()))
        .unwrap();
    let tree = manager.tree().unwrap();
    let children: Vec<&str> = tree["roots"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["name"].as_str().unwrap())
        .collect();
    assert_eq!(children, ["sub", "aardvark"]);
}

#[test]
fn an_invalid_designation_designates_nobody_and_keeps_children_counts() {
    // #2950: a designation whose schema the Rust validation rejects
    // designates nobody for ordering, and children counts read a
    // tree with no root instead of zeroing, since granted reports
    // don't need one. Both managers here hold grants.
    let fixture = Fixture::new();
    register(&fixture, "lead", 81);
    register(&fixture, "sub", 82);
    register(&fixture, "leaf", 83);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    let path = registry(&fixture).join("coordinator.json");
    let mut designation: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    designation["schema"] = json!("agentctl-coordinator/v2");
    agent::atomic_json(&path, &designation).unwrap();
    let manager = fixture.manager();
    assert_eq!(manager.ordering_facts().designated, None);
    assert_eq!(manager.children_count("lead"), 1);
    assert_eq!(
        manager.children_counts(),
        BTreeMap::from([
            ("lead".to_owned(), 1),
            ("leaf".to_owned(), 0),
            ("sub".to_owned(), 1),
        ])
    );
}

#[test]
fn manages_follows_managed_by_edges_at_any_depth() {
    // #2322: the coordinator-lean hook lets send and interrupt name only an
    // agent whose managed_by chain leads to the lean agent.
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    register(&fixture, "stranger", 55);
    let manager = fixture.manager();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("worker", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    assert!(manager.manages("lieutenant", "worker"));
    assert!(manager.manages("coordinator", "worker"), "two levels down");
    assert!(manager.manages("coordinator", "lieutenant"));
    assert!(
        !manager.manages("worker", "coordinator"),
        "edges point up only"
    );
    assert!(!manager.manages("coordinator", "stranger"));
    assert!(!manager.manages("coordinator", "coordinator"));
    assert!(!manager.manages("coordinator", "nobody"));
}

#[test]
fn start_managed_by_is_explicit_and_ancestry_disagreement_warns() {
    // #2996: --managed-by records the lieutenant with proof assigned,
    // created_by keeps the ancestry-proved caller, and the mismatch
    // is said. No environment name is ever proof.
    let fixture = Fixture::new();
    register(&fixture, "caller", 77);
    let lieutenant = register(&fixture, "lieutenant", 88);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .set_start_managed_by("worker", Some("lieutenant"))
        .unwrap();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let document = record(&fixture, "worker");
    assert_eq!(document["created_by"]["agent"], "caller");
    assert_eq!(document["created_by"]["proof"], "harness-ancestry");
    assert_eq!(document["managed_by"]["agent"], "lieutenant");
    assert_eq!(document["managed_by"]["token"], lieutenant);
    assert_eq!(document["managed_by"]["proof"], "assigned");
    let warning = manager.take_start_edge_warning().expect("mismatch warns");
    assert!(
        warning.contains("lieutenant") && warning.contains("caller"),
        "{warning}"
    );
    assert!(manager.take_start_edge_warning().is_none());
    assert!(manager
        .set_start_managed_by("next", Some("missing"))
        .is_err());
    assert!(manager
        .set_start_managed_by("lieutenant", Some("lieutenant"))
        .is_err());

    // No proved caller and no explicit manager warns too, instead of
    // silently losing the edge; --no-edges stays quiet.
    let human = Fixture::new();
    let manager = human.manager();
    manager
        .start(
            "worker",
            &human.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert!(record(&human, "worker").get("managed_by").is_none());
    assert!(manager
        .take_start_edge_warning()
        .is_some_and(|warning| warning.contains("--managed-by")),);
}

/// The owner-console proof a raw-slash test passes in, as the CLI
/// computes it from the console's own authentication.
fn owner_console_ok() -> std::result::Result<(String, String), String> {
    Ok(("owner".to_owned(), "/dev/pts/1".to_owned()))
}

fn owner_console_err() -> std::result::Result<(String, String), String> {
    Err("console needs a terminal on standard input".to_owned())
}

#[test]
fn raw_slash_standing_is_designated_then_manager_then_coordinator_tier() {
    // #2838 agentctl-model-failure-idle: a designated coordinator
    // beside boss -> lieutenant -> lane, plus an unmanaged agent.
    let fixture = Fixture::new();
    let coordinator = register(&fixture, "coordinator", 88);
    let boss = register(&fixture, "boss", 99);
    let lieutenant = register(&fixture, "lieutenant", 77);
    register(&fixture, "lane", 66);
    register(&fixture, "loner", 55);
    let mut manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("boss".to_owned()))
        .unwrap();
    manager
        .manage("lane", ManageAction::By("lieutenant".to_owned()))
        .unwrap();

    manager.caller_ancestry = called_from(&[88]);
    let proven = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "coordinator");
    assert_eq!(proven.proof, "designated-coordinator");
    assert_eq!(proven.sender_token.as_deref(), Some(coordinator.as_str()));

    // The boss manages the lane only indirectly, and also has a live
    // direct report: manager standing wins the precedence.
    manager.caller_ancestry = called_from(&[99]);
    let proven = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "boss");
    assert_eq!(proven.proof, "manager");
    assert_eq!(proven.sender_token.as_deref(), Some(boss.as_str()));

    // The queue reauthorizes inside the delivery lock and queues the
    // bare line in inbox.v2 under that fresh provenance, recorded.
    manager
        .queue_identified_raw_slash(
            "lane",
            "/compact",
            None,
            None,
            Some("raw-1"),
            &owner_console_err,
        )
        .unwrap();
    let queue = manager.queue("lane").unwrap();
    let item: Value =
        serde_json::from_slice(&fs::read(queue.join("inbox.v2/raw-1.json")).unwrap()).unwrap();
    assert_eq!(item["text"], "/compact", "{item}");
    assert_eq!(item["raw"], true, "{item}");
    assert_eq!(item["sender_agent"], "boss", "{item}");
    assert_eq!(
        item["raw_slash"],
        json!({"sender": "boss", "proof": "manager", "sender_token": boss}),
        "{item}"
    );
    assert!(!queue.join("inbox/raw-1.json").exists());

    // The lieutenant does not manage the loner, but its live direct
    // report puts it in the coordinator tier.
    manager.caller_ancestry = called_from(&[77]);
    let proven = manager
        .authorize_raw_slash("loner", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "lieutenant");
    assert_eq!(proven.proof, "coordinator-tier");
    assert_eq!(proven.sender_token.as_deref(), Some(lieutenant.as_str()));

    // A proved worker with no standing refuses, even with the owner
    // console in hand: a lane never borrows the owner's terminal.
    manager.caller_ancestry = called_from(&[66]);
    let error = manager
        .authorize_raw_slash("loner", owner_console_ok())
        .unwrap_err();
    assert!(
        error.to_string().contains("no live direct report"),
        "{error}"
    );
}

#[test]
fn raw_slash_refuses_stale_stopped_and_ambiguous_callers_without_owner_fallthrough() {
    let fixture = Fixture::new();
    register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();

    // A stale token (a former generation, or the name reused since a
    // relay captured it) refuses through the shared snapshot check.
    let error = manager
        .authorize_raw_slash_with_proved_caller(
            "target",
            Some(("lead".to_owned(), "lead-earlier-generation".to_owned())),
            owner_console_ok(),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("not its current token"),
        "{error}"
    );

    // A stopped direct report is no coordinator tier.
    let mut child = manager.load("child").unwrap();
    child.lifecycle = "stopped".to_owned();
    manager.save(&child).unwrap();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(
        error.to_string().contains("no live direct report"),
        "{error}"
    );

    // A proved but stopped caller refuses as stopped, not as owner.
    let mut lead = manager.load("lead").unwrap();
    lead.lifecycle = "stopped".to_owned();
    manager.save(&lead).unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("stopped"), "{error}");

    // Two records pinning the same nearest harness prove nobody.
    let ambiguous = Fixture::new();
    register(&ambiguous, "one", 77);
    register(&ambiguous, "two", 77);
    register(&ambiguous, "target", 55);
    let mut manager = ambiguous.manager();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");
}

#[test]
fn raw_slash_without_a_registered_caller_needs_the_owner_console() {
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    // No ancestry pin at any depth. The authorization never reads the
    // environment, so an AGENTCTL_AGENT naming the lane would prove
    // nothing either; the tests do not mutate process-global env.
    manager.caller_ancestry = called_from(&[]);
    let error = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("proved coordinator"), "{message}");
    assert!(message.contains("owner console"), "{message}");
    assert!(message.contains("needs a terminal"), "{message}");

    let proven = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap();
    assert_eq!(proven.sender, "owner");
    assert_eq!(proven.proof, "owner-console");
    assert_eq!(proven.sender_token, None);
}

#[test]
fn raw_slash_refuses_an_unprovable_target_before_queueing() {
    // #2838: eligibility is preflight, not a not-staged refusal repeated
    // by every drain behind a pending item.
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[]);
    for (harness, adapter, wanted) in [
        ("agy", "herdr", "agy"),
        ("unknown", "herdr", "unknown"),
        ("codex", "herdr-relay", "root slot relay"),
    ] {
        let mut record = manager.load("lane").unwrap();
        record.harness = harness.to_owned();
        record.adapter = adapter.to_owned();
        record.launch_spec = None;
        manager.save(&record).unwrap();
        let error = manager
            .authorize_raw_slash("lane", owner_console_ok())
            .unwrap_err();
        assert!(error.to_string().contains(wanted), "{harness}: {error}");
        assert!(
            error.to_string().contains("nothing was queued"),
            "{harness}: {error}"
        );
    }
    // The record's own gates ride the same preflight, so a multi-target
    // send refuses a paused later target before an earlier copy is typed.
    let mut record = manager.load("lane").unwrap();
    record.adapter = "herdr".to_owned();
    record.paused = true;
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("paused"), "{error}");
    record.paused = false;
    record.lifecycle = "stopped".to_owned();
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("stopped"), "{error}");
    record.lifecycle = "running".to_owned();
    record.pane_id = None;
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("no confirmed pane"), "{error}");
}

#[test]
fn a_raw_slash_id_is_never_urgent_and_a_failed_one_is_never_another_command() {
    // #2838: naming a pending raw slash id on an ordinary urgent send
    // must not press Escape to free its pane, and a queue-only `/clear`
    // must not requeue a failed untyped `/compact` under that id.
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[]);
    manager
        .queue_identified_raw_slash(
            "lane",
            "/compact",
            None,
            None,
            Some("raw-1"),
            &owner_console_ok,
        )
        .unwrap();
    let queue = manager.queue("lane").unwrap();
    let error = manager
        .send_urgent(
            "lane",
            "an ordinary urgent prompt",
            DrainOptions::default(),
            Some("raw-1"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(error.to_string().contains("never urgent"), "{error}");
    assert!(queue.join("inbox.v2/raw-1.json").exists());
    assert!(fixture.client.runs.lock().unwrap().is_empty());

    fs::rename(
        queue.join("inbox.v2/raw-1.json"),
        queue.join("failed/raw-1.json"),
    )
    .unwrap();
    let error = manager
        .queue_identified_raw_slash(
            "lane",
            "/clear",
            None,
            None,
            Some("raw-1"),
            &owner_console_ok,
        )
        .unwrap_err();
    assert!(error.to_string().contains("different item"), "{error}");
    assert!(queue.join("failed/raw-1.json").exists());
    assert!(!queue.join("inbox.v2/raw-1.json").exists());
}

#[test]
fn raw_slash_refuses_an_edge_token_two_records_answer_to() {
    // #2838: a former token held twice makes the managed_by edge naming
    // it ambiguous, whichever record lookup order would reach first.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "other", 44);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    let mut other = manager.load("other").unwrap();
    other
        .extra
        .insert("former_tokens".to_owned(), json!([lead]));
    manager.save(&other).unwrap();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");
}

#[test]
fn a_relay_holder_pinned_by_two_generations_proves_nobody() {
    // #2838: a worker and an agent with standing, distinct tokens,
    // pinning one harness. The local check always refused that tie;
    // the relay's holder lookup took whichever record came first, so
    // the same process could authorize through the box.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    let worker = register(&fixture, "worker", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    assert_ne!(lead, worker);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    let ancestry = called_from(&[77]).unwrap().unwrap();
    let error = manager.agent_for_holder_ancestry(&ancestry).unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    // Ordinary ancestry attribution proves nobody either, and a proof
    // captured before the second pin appeared refuses in the snapshot.
    manager.caller_ancestry = called_from(&[77]);
    assert!(manager.caller_edge().is_none());
    let error = manager
        .authorize_raw_slash_with_proved_caller(
            "target",
            Some(("lead".to_owned(), lead)),
            owner_console_ok(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");

    // One pin at the nearest harness still proves that agent.
    let alone = Fixture::new();
    register(&alone, "lead", 77);
    register(&alone, "target", 55);
    assert_eq!(
        alone
            .manager()
            .agent_for_holder_ancestry(&ancestry)
            .unwrap()
            .map(|record| record.name),
        Some("lead".to_owned())
    );
}

#[test]
fn a_relay_holder_proof_keeps_the_record_its_ancestry_matched() {
    // #2838: capture took the matched name and read the record again,
    // so a same-name replacement between the two reads lent the proof
    // a token and identity that were never the holder's ancestor —
    // and the re-assertion then confirmed the replacement.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    register(&fixture, "target", 55);
    let manager = fixture.manager();
    let ancestry = called_from(&[77]).unwrap().unwrap();
    let matched = manager
        .agent_for_holder_ancestry(&ancestry)
        .unwrap()
        .expect("the holder's ancestor");
    assert_eq!(matched.name, "lead");
    assert_eq!(matched.token, lead);
    assert_eq!(matched.identity, Some((77, 77)));

    // The name is replaced by another generation, pinning a process
    // that is no ancestor of the holder.
    let path = agent_directory(&fixture, "lead").join("agent.json");
    let mut document = record(&fixture, "lead");
    document["token"] = json!("replacement-generation");
    document["harness_identity"] = json!(Fake::harness(88));
    agent::atomic_json(&path, &document).unwrap();

    let now = manager.relay_sender_record("lead").unwrap();
    assert_ne!(now, matched, "not vacuous: the name names another record");
    assert_eq!(matched.token, lead);
    assert_eq!(matched.identity, Some((77, 77)));
    assert_eq!(
        manager.agent_for_holder_ancestry(&ancestry).unwrap(),
        None,
        "the replacement was never the holder's ancestor"
    );
}

#[test]
fn raw_slash_refuses_a_registry_snapshot_with_an_unreadable_record() {
    // #2838: dropped, a malformed record pinning the caller's harness
    // (or answering to a resolved token) made an ambiguous registry
    // read as a clean one. Listings may skip it; authorization may not.
    let fixture = Fixture::new();
    register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .authorize_raw_slash("target", owner_console_err())
        .unwrap();

    register(&fixture, "broken", 77);
    let path = agent_directory(&fixture, "broken").join("agent.json");
    let mut document = record(&fixture, "broken");
    document["token"] = json!(7);
    agent::atomic_json(&path, &document).unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("broken") && message.contains("cannot be read"),
        "{message}"
    );
    assert!(message.contains("nothing was queued"), "{message}");

    fs::write(&path, "{ not json").unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("cannot be read"), "{error}");
}

#[test]
fn raw_slash_authorizes_after_the_delivery_lock_wait_not_before_it() {
    // #2838: the send is visibly waiting for the target's lifecycle
    // lock when the registry changes under it, so only an authorization
    // inside that lock can see the change. Before, eligibility alone
    // was rechecked there and the stale provenance queued against the
    // new record.
    for (case, queue_only, wanted) in [
        ("revoked", true, "no live direct report"),
        ("stopped", false, "stopped"),
        ("replaced", true, "does not manage"),
    ] {
        let fixture = Fixture::new();
        register(&fixture, "lead", 77);
        register(&fixture, "child", 66);
        register(&fixture, "lane", 55);
        let mut manager = fixture.manager();
        let managed = if case == "revoked" { "child" } else { "lane" };
        manager
            .manage(managed, ManageAction::By("lead".to_owned()))
            .unwrap();
        manager.caller_ancestry = called_from(&[77]);
        // The preflight a caller runs first passes, every time.
        manager
            .authorize_raw_slash("lane", owner_console_err())
            .unwrap();
        let holder = manager.lock("lane").expect("first lock is free");
        let outcome = std::thread::scope(|scope| {
            let sender = scope.spawn(|| {
                let mut manager = fixture.manager();
                manager.caller_ancestry = called_from(&[77]);
                let sent = if queue_only {
                    manager.queue_identified_raw_slash(
                        "lane",
                        "/compact",
                        None,
                        None,
                        Some("raw-lock"),
                        &owner_console_err,
                    )
                } else {
                    manager.send_identified_raw_slash(
                        "lane",
                        "/compact",
                        DrainOptions::default(),
                        Some("raw-lock"),
                        None,
                        &owner_console_err,
                    )
                };
                sent.map(|_| ()).map_err(|error| error.to_string())
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while crate::lock_wait::contention(&registry(&fixture), "lane")["waiters"]
                .as_array()
                .map_or(0, Vec::len)
                < 1
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                crate::lock_wait::contention(&registry(&fixture), "lane")["waiters"]
                    .as_array()
                    .map_or(0, Vec::len),
                1,
                "{case}: the send must be waiting for the lock"
            );
            match case {
                "revoked" => {
                    let mut child = manager.load("child").unwrap();
                    child.lifecycle = "stopped".to_owned();
                    manager.save(&child).unwrap();
                }
                "stopped" => {
                    let mut lane = manager.load("lane").unwrap();
                    lane.lifecycle = "stopped".to_owned();
                    manager.save(&lane).unwrap();
                }
                _ => {
                    // A new generation under the name, managing nobody
                    // and managed by nobody.
                    let mut lane = manager.load("lane").unwrap();
                    lane.token = "lane-replacement".to_owned();
                    lane.set_edge(crate::subagents::control::MANAGED_BY, None);
                    manager.save(&lane).unwrap();
                }
            }
            drop(holder);
            sender.join().unwrap()
        });
        let error = outcome.unwrap_err();
        assert!(error.contains(wanted), "{case}: {error}");
        assert!(
            !manager
                .queue("lane")
                .unwrap()
                .join("inbox.v2/raw-lock.json")
                .exists(),
            "{case}: nothing was queued"
        );
    }
}

#[test]
fn a_checked_caller_proves_the_registry_or_names_why_not() {
    // #3049 chat-lookup-state-failures, directly: absence alone is
    // nobody. A registry that cannot be inspected, a public or corrupt
    // one, an ambiguous pin and a session two records answer to are
    // named errors, never an empty pool another bridge can win.
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new();
    let at = |path: &Path| ManagedAgents::new(&fixture.client, path).unwrap();
    assert_eq!(
        at(&fixture.root.join("absent")).caller_agent_checked(None),
        Ok(None)
    );
    let sealed = fixture.root.join("sealed");
    fs::create_dir_all(sealed.join("registry")).unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
    let file = fixture.root.join("file");
    fs::write(&file, b"x").unwrap();
    let loop_path = fixture.root.join("loop");
    std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
    let dangling = fixture.root.join("dangling");
    std::os::unix::fs::symlink(fixture.root.join("gone"), &dangling).unwrap();
    for (label, path) in [
        ("sealed ancestor", sealed.join("registry")),
        ("below a file", file.join("registry")),
        ("link loop", loop_path.join("registry")),
        ("dangling link", dangling),
    ] {
        let error = at(&path).caller_agent_checked(None).unwrap_err();
        assert!(
            error.contains(&path.display().to_string()),
            "{label}: {error}"
        );
    }
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();

    register(&fixture, "worker", 77);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    assert_eq!(
        manager.caller_agent_checked(None).unwrap().as_deref(),
        Some("worker")
    );
    fs::set_permissions(registry(&fixture), fs::Permissions::from_mode(0o755)).unwrap();
    let error = manager.caller_agent_checked(None).unwrap_err();
    assert!(error.contains("not private"), "{error}");
    fs::set_permissions(registry(&fixture), fs::Permissions::from_mode(0o700)).unwrap();

    register(&fixture, "broken", 88);
    fs::write(agent_directory(&fixture, "broken").join("agent.json"), b"{").unwrap();
    let error = manager.caller_agent_checked(None).unwrap_err();
    assert!(error.contains("broken"), "{error}");
    fs::remove_dir_all(agent_directory(&fixture, "broken")).unwrap();

    register(&fixture, "rival", 77);
    let error = manager.caller_agent_checked(None).unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    fs::remove_dir_all(agent_directory(&fixture, "rival")).unwrap();

    // A relay proof names its sender only where that exact generation
    // stands: another registry, or a same-named replacement, is
    // nobody rather than the name or this process's ancestry.
    let proof = crate::relay::RelayProof {
        holder_pid: 999,
        holder_start_ticks: 999,
        sender: "worker".to_owned(),
        sender_token: "worker-generation".to_owned(),
        sender_identity: (77, 77),
        slot: None,
    };
    assert_eq!(
        manager
            .caller_agent_checked_with_proof(None, Some(proof.clone()))
            .unwrap()
            .as_deref(),
        Some("worker")
    );
    assert_eq!(
        at(&fixture.root.join("absent")).caller_agent_checked_with_proof(None, Some(proof.clone())),
        Ok(None)
    );
    let replacement = crate::relay::RelayProof {
        sender_token: "another-generation".to_owned(),
        ..proof
    };
    assert_eq!(
        manager.caller_agent_checked_with_proof(None, Some(replacement)),
        Ok(None)
    );

    let session = "11111111-2222-3333-4444-555555555555";
    register_cloud(&fixture, &manager, "cloud-one", 91, session);
    // Ancestry outranks the session word (#3060).
    assert_eq!(
        manager
            .caller_agent_checked(Some(session))
            .unwrap()
            .as_deref(),
        Some("worker")
    );
    manager.caller_ancestry = called_from(&[]);
    assert_eq!(
        manager
            .caller_agent_checked(Some(session))
            .unwrap()
            .as_deref(),
        Some("cloud-one")
    );
    register_cloud(&fixture, &manager, "cloud-two", 92, session);
    let error = manager.caller_agent_checked(Some(session)).unwrap_err();
    assert!(error.contains("more than one"), "{error}");
}

#[test]
fn bind_caller_proof_gathers_checked_ancestry_before_the_cloud_word() {
    // #3060 gathering integration: ancestry wins over a duplicate
    // session word, and a consulted duplicate, an ambiguous pin, or
    // one unreadable pinning record is unproved, never the injected
    // owner terminal. The generation is the proving record's marker.
    use crate::chat_service::BindCallerProof;
    use crate::cli::bind_caller_proof_from as gather;

    let fixture = Fixture::new();
    let session = "11111111-2222-3333-4444-555555555555";
    let worker = register(&fixture, "worker", 77);
    let mut manager = fixture.manager();
    let cloud = register_cloud(&fixture, &manager, "cloud-one", 91, session);
    register_cloud(&fixture, &manager, "cloud-two", 92, session);
    let proved = |name: &str, token: &str| BindCallerProof::ProvedAgent {
        name: name.to_owned(),
        generation: Some(crate::subagents::token_marker(token)),
    };
    manager.caller_ancestry = called_from(&[77]);
    assert_eq!(
        gather(&manager, Some(session), true),
        proved("worker", &worker)
    );
    manager.caller_ancestry = called_from(&[]);
    assert_eq!(
        gather(&manager, Some(session), true),
        BindCallerProof::Unproved
    );
    fs::remove_dir_all(agent_directory(&fixture, "cloud-two")).unwrap();
    assert_eq!(
        gather(&manager, Some(session), true),
        proved("cloud-one", &cloud)
    );
    register(&fixture, "rival", 77);
    manager.caller_ancestry = called_from(&[77]);
    assert_eq!(
        gather(&manager, Some(session), true),
        BindCallerProof::Unproved
    );
    fs::remove_dir_all(agent_directory(&fixture, "rival")).unwrap();
    register(&fixture, "broken", 77);
    fs::write(agent_directory(&fixture, "broken").join("agent.json"), b"{").unwrap();
    assert_eq!(
        gather(&manager, Some(session), true),
        BindCallerProof::Unproved
    );
    fs::remove_dir_all(agent_directory(&fixture, "broken")).unwrap();
    manager.caller_ancestry = called_from(&[]);
    assert_eq!(gather(&manager, None, true), BindCallerProof::OwnerTerminal);
    assert_eq!(gather(&manager, None, false), BindCallerProof::Unproved);
}

// Owner 358: one orientation for a fresh conversation, and nothing
// routine repeats it.

/// Every queued item's text in `name`'s queue, by phase then the
/// order it was queued in.
fn queued_texts(fixture: &Fixture, name: &str) -> Vec<(String, String)> {
    let queue = fixture.manager().queue(name).unwrap();
    let mut out = Vec::new();
    for phase in ["inbox", "inbox.v2", "inflight", "processed", "failed"] {
        let Ok(entries) = fs::read_dir(queue.join(phase)) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        let mut items: Vec<(f64, String)> = paths
            .iter()
            .map(|path| {
                let document: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                (
                    document["queued_at"].as_f64().unwrap_or_default(),
                    document["text"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        items.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.extend(items.into_iter().map(|(_, text)| (phase.to_owned(), text)));
    }
    out
}

fn taught(name: &str, manager: Option<&str>) -> String {
    crate::orientation::render(
        Some(name),
        manager,
        &crate::orientation::default_markers(),
        false,
    )
}

#[test]
fn a_fresh_start_is_taught_once_and_a_resumed_one_is_not() {
    let fixture = Fixture::new();
    register(&fixture, "lieutenant", 77);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    let brief = "Fix the parser\n\nDetails follow.";
    let started = manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some(brief.to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    // Exact bytes: the renderer's text naming the recorded manager,
    // the brief verbatim below it. The purpose still comes from the
    // brief's own first line, because composition happens late.
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [crate::orientation::with_brief(
            &taught("worker", Some("lieutenant")),
            brief
        )]
    );
    assert_eq!(started["purpose"], "Fix the parser", "{started}");
    // A later send carries no teaching at all.
    manager
        .send("worker", "one more thing", DrainOptions::default())
        .unwrap();
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1], "one more thing");

    // A resumed conversation already holds it, and a start with no
    // brief wakes no turn just to teach.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                resume: Some("worker-conversation".to_owned()),
                brief: Some(brief.to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert_eq!(*fixture.client.runs.lock().unwrap(), [brief]);
    let fixture = Fixture::new();
    fixture.start(None);
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(queued_texts(&fixture, "worker").is_empty());
}

#[test]
fn a_raw_resume_selector_gets_no_orientation() {
    // Owner 358 review: raw `resume ID` is allowed and launches the
    // old conversation, so it suppresses teaching as --resume does.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("carry on".to_owned()),
                harness_args: vec!["resume".to_owned(), "raw-conversation".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["carry on"]);
    assert!(
        queued_texts(&fixture, "worker")
            .iter()
            .all(|(phase, _)| !phase.starts_with("inbox")),
        "no teaching stands pending"
    );
    for (harness, argv, resumes) in [
        ("codex", &["resume", "x"][..], true),
        ("muse", &["resume", "x"][..], true),
        ("claude", &["--resume=x"][..], true),
        ("claude", &["--session-id=x"][..], false),
        ("agy", &["--conversation=x"][..], true),
        ("pi", &["--session=x"][..], true),
        ("pi", &["--no-session"][..], false),
        ("codex", &["--yolo"][..], false),
    ] {
        let argv: Vec<String> = argv.iter().map(|v| (*v).to_owned()).collect();
        assert_eq!(
            crate::profiles::raw_resume_selector(harness, &argv),
            resumes,
            "{harness} {argv:?}"
        );
    }
}

#[test]
fn a_slash_brief_travels_bare_with_the_orientation_queued_behind_it() {
    let fixture = Fixture::new();
    fixture.start(Some("/compact\n".to_owned()));
    // Typed bare, trailing newline and all, exactly as given.
    assert_eq!(*fixture.client.runs.lock().unwrap(), ["/compact\n"]);
    let queued = queued_texts(&fixture, "worker");
    let pending: Vec<&str> = queued
        .iter()
        .filter(|(phase, _)| phase.starts_with("inbox"))
        .map(|(_, text)| text.as_str())
        .collect();
    assert_eq!(pending, [taught("worker", None).as_str()], "{queued:?}");
}

#[test]
fn a_slash_brief_and_its_teaching_stay_durable_on_a_working_pane() {
    // MUST 2: the old start sent the slash first and queued the
    // teaching after it, so a working pane lost the teaching to the
    // error. Both items now queue before anything drains, and only
    // the brief drains, so the start still fails while the queue
    // keeps the pair in order.
    let fixture = Fixture::new();
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let error = fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("/goal finish this task\n".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                delivery: DrainOptions {
                    ready_timeout: Duration::ZERO,
                    ..DrainOptions::default()
                },
                ..StartOptions::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(!error.is_empty());
    let queue = fixture.manager().queue("worker").unwrap();
    let pending: Vec<Value> = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(pending.len(), 2, "{pending:?}");
    let brief = pending
        .iter()
        .find(|item| {
            item["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("brief-"))
        })
        .expect("brief item");
    let teaching = pending
        .iter()
        .find(|item| {
            item["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("orientation-"))
        })
        .expect("orientation item");
    assert_eq!(
        teaching["delivery_order"],
        json!({"kind": "after", "id": brief["id"].as_str().unwrap()})
    );
    assert!(teaching.get("sender_agent").is_none(), "{teaching}");
    assert!(!queue.join("inbox.v2").exists(), "ordinary inbox");
    assert_eq!(
        agent::receipt(&queue, teaching["id"].as_str().unwrap())
            .unwrap()
            .0["state"],
        "held"
    );
    // The pane frees. A later ordinary drain types the slash and
    // then its teaching, in one drain.
    *fixture.client.status.lock().unwrap() = None;
    fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["/goal finish this task".to_owned(), taught("worker", None)]
    );
}

#[test]
fn a_near_limit_start_refuses_before_the_name_is_taken() {
    // The composed prompt is what's measured: a brief that fits alone
    // can refuse with its teaching, and it must refuse while no
    // record exists. A resumed brief takes the same preflight.
    for (label, resume, brief_len) in [
        ("fresh", None, agent::MAX_TYPED_PROMPT_BYTES - 200),
        (
            "resumed",
            Some("worker-conversation"),
            agent::MAX_TYPED_PROMPT_BYTES + 1,
        ),
    ] {
        let fixture = Fixture::new();
        let brief = "x".repeat(brief_len);
        if resume.is_none() {
            assert!(
                agent::enqueue_refusal(&brief, false, Some(agent::MAX_TYPED_PROMPT_BYTES))
                    .is_none(),
                "the brief alone fits"
            );
        }
        let error = fixture
            .manager()
            .start(
                "worker",
                &fixture.root,
                StartOptions {
                    workspace_id: Some("workspace".to_owned()),
                    resume: resume.map(str::to_owned),
                    brief: Some(brief),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("limit for one typed prompt"),
            "{label}: {error}"
        );
        assert!(
            fixture.manager().load("worker").is_err(),
            "{label}: no record stands"
        );
        assert!(
            !fixture.root.join("registry/agents/worker").exists(),
            "{label}: the name is still free"
        );
    }
    // A whitespace-only brief refuses on its own bytes, because an
    // orientation above it isn't blank.
    let fixture = Fixture::new();
    let error = fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("  \n\t\u{2028} ".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("empty or blank"), "{error}");
    assert!(!fixture.root.join("registry/agents/worker").exists());
}

#[test]
fn a_hand_written_brief_header_still_stamps_its_sender() {
    let fixture = Fixture::new();
    let brief = "[from coord-hand via agentctl \u{b7} reply: agentctl send coord-hand]\nReview the parser change\n";
    fixture.start(Some(brief.to_owned()));
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [crate::orientation::with_brief(
            &taught("worker", None),
            brief
        )]
    );
    // The orientation took the first line, where enqueue reads a
    // sender header, so the start stamps the pristine brief's
    // sender explicitly; Python's start does the same.
    let queue = fixture.manager().queue("worker").unwrap();
    let processed: Vec<Value> = fs::read_dir(queue.join("processed"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(processed.len(), 1, "{processed:?}");
    assert_eq!(processed[0]["sender_agent"], "coord-hand", "{processed:?}");
    assert_eq!(processed[0]["recipient_agent"], "worker");
}

#[test]
fn the_designated_coordinator_answers_when_no_edge_does() {
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    fixture.start(Some("the task".to_owned()));
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [crate::orientation::with_brief(
            &taught("worker", Some("coordinator")),
            "the task"
        )]
    );
    // The coordinator itself answers to nobody.
    assert_eq!(
        manager.orientation_for_caller(Some("coordinator")),
        taught("coordinator", None)
    );
    // A proved caller reads its own names; an unknown one gets blanks,
    // and a name no record answers to proves nobody.
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[88]);
    assert_eq!(
        manager.orientation_for_caller(None),
        taught("coordinator", None)
    );
    let manager = fixture.manager();
    assert_eq!(
        manager.orientation_for_caller(Some("worker")),
        taught("worker", Some("coordinator"))
    );
    for unknown in [None, Some("nobody"), Some("Not A Name")] {
        assert_eq!(
            manager.orientation_for_caller(unknown),
            crate::orientation::render(None, None, &crate::orientation::default_markers(), false),
            "{unknown:?}"
        );
    }
}

/// Point `name`'s recorded manager edge at `agent`/`token`.
fn teach_edge(fixture: &Fixture, name: &str, agent: &str, token: &str) {
    let mut document = record(fixture, name);
    document["managed_by"] = json!({
        "agent": agent, "registry": canonical_registry(fixture),
        "token": token, "proof": "assigned",
    });
    agent::atomic_json(
        &agent_directory(fixture, name).join("agent.json"),
        &document,
    )
    .unwrap();
}

fn teach_lifecycle(fixture: &Fixture, name: &str, lifecycle: &str) {
    let manager = fixture.manager();
    let mut record = manager.load(name).unwrap();
    record.lifecycle = lifecycle.to_owned();
    manager.save(&record).unwrap();
}

#[test]
fn the_orientation_names_someone_who_can_be_messaged() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let coordinator = register(&fixture, "coordinator", 88);
    let lead = register(&fixture, "lead", 99);
    let mid = register(&fixture, "mid", 77);
    register(&fixture, "worker", 66);
    manager.coordinator_set("coordinator").unwrap();
    teach_edge(&fixture, "worker", "mid", &mid);
    teach_edge(&fixture, "mid", "lead", &lead);
    let worker = || fixture.manager().load("worker").unwrap();
    // A live direct manager, paused included: paused is still the
    // organizational truth, so reachability stays lifecycle only.
    assert_eq!(
        manager.orientation_for_record(&worker(), "worker", false),
        taught("worker", Some("mid"))
    );
    let mut paused = manager.load("mid").unwrap();
    paused.paused = true;
    manager.save(&paused).unwrap();
    assert_eq!(
        manager.orientation_for_record(&worker(), "worker", false),
        taught("worker", Some("mid"))
    );
    // A launch-failed manager can't be messaged, so the walk takes
    // the nearest reachable agent above it, not the coordinator.
    teach_lifecycle(&fixture, "mid", "launch_failed");
    assert_eq!(
        manager.orientation_for_record(&worker(), "worker", false),
        taught("worker", Some("lead"))
    );
    let _ = coordinator;
    // No reachable chain at all: the coordinator answers, until the
    // coordinator itself can't be reached, when nobody is honest.
    teach_lifecycle(&fixture, "lead", "stopped");
    assert_eq!(
        manager.orientation_for_record(&worker(), "worker", false),
        taught("worker", Some("coordinator"))
    );
    teach_lifecycle(&fixture, "coordinator", "stopped");
    assert_eq!(
        manager.orientation_for_record(&worker(), "worker", false),
        taught("worker", None)
    );
}

#[test]
fn a_self_edge_never_teaches_a_replace_its_old_name() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    register(&fixture, "coordinator", 88);
    let token = register(&fixture, "old-name", 66);
    manager.coordinator_set("coordinator").unwrap();
    teach_edge(&fixture, "old-name", "old-name", &token);
    let old = manager.load("old-name").unwrap();
    // The name filter alone would pass this: the lane is taught as
    // new-name while the record, and its self-edge, still say
    // old-name. The token is what catches it.
    assert_eq!(
        manager.orientation_for_record(&old, "new-name", false),
        taught("new-name", Some("coordinator"))
    );
    // Former tokens count as itself too, on the edge and on the
    // designation side of the walk.
    let mut document = record(&fixture, "old-name");
    document["former_tokens"] = json!(["old-former"]);
    agent::atomic_json(
        &agent_directory(&fixture, "old-name").join("agent.json"),
        &document,
    )
    .unwrap();
    teach_edge(&fixture, "old-name", "old-name", "old-former");
    let edge = crate::subagents::control::Edge {
        agent: "old-name".to_owned(),
        registry: canonical_registry(&fixture),
        token: "old-former".to_owned(),
        proof: "assigned".to_owned(),
        unknown: Default::default(),
    };
    assert_eq!(
        manager.orientation_manager("new-name", Some(&edge), Some("old-former")),
        Some("coordinator".to_owned())
    );
    assert_eq!(
        manager.orientation_manager("new-name", Some(&edge), Some(&token)),
        Some("coordinator".to_owned())
    );
    // A coordinator whose former token is the lane's own isn't its
    // manager either.
    let mut document = record(&fixture, "coordinator");
    document["former_tokens"] = json!(["coord-former"]);
    agent::atomic_json(
        &agent_directory(&fixture, "coordinator").join("agent.json"),
        &document,
    )
    .unwrap();
    assert_eq!(
        manager.orientation_manager("coord-new", None, Some("coord-former")),
        None
    );
}

#[test]
fn an_unreadable_registry_gets_blanks_from_the_orientation_command() {
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "broken", 77);
    fs::write(agent_directory(&fixture, "broken").join("agent.json"), b"{").unwrap();
    // The checked caller errors rather than answering from a partial
    // registry; the help text maps that to blanks, environment word
    // included, because it must never fail.
    let manager = fixture.manager();
    assert!(manager.caller_agent_checked(None).is_err());
    assert_eq!(
        manager.orientation_for_caller(Some("coordinator")),
        crate::orientation::render(None, None, &crate::orientation::default_markers(), false)
    );
}

#[test]
fn custom_done_markers_teach_the_registrys_words() {
    let fixture = Fixture::new();
    agent_queue::registry::prepare(&registry(&fixture)).unwrap();
    fs::write(
        registry(&fixture).join("settings.json"),
        r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#,
    )
    .unwrap();
    fixture.start(Some("the task".to_owned()));
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        [crate::orientation::with_brief(
            &crate::orientation::render(
                Some("worker"),
                None,
                &["FINISHED:".to_owned(), "STUCK:".to_owned()],
                false,
            ),
            "the task"
        )]
    );
    assert_eq!(
        crate::orientation::markers(&registry(&fixture)),
        (vec!["FINISHED:".to_owned(), "STUCK:".to_owned()], None)
    );
}

#[test]
fn a_headless_brief_carries_its_orientation_in_its_own_item() {
    let headless = |brief: Option<&str>, session: Option<&str>| HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        launch: false,
        brief: brief.map(str::to_owned),
        session: session.map(str::to_owned),
        ..HeadlessStart::default()
    };
    let fixture = Fixture::new();
    let started = fixture
        .manager()
        .start_headless(
            "worker",
            &fixture.root,
            headless(Some("Fix the parser\n\nDetails."), None),
        )
        .unwrap();
    // One item, so batching can't split the teaching from the task,
    // and the purpose still comes from the brief.
    let queued = queued_texts(&fixture, "worker");
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(
        queued[0].1,
        crate::orientation::with_brief(&taught("worker", None), "Fix the parser\n\nDetails.")
    );
    assert_eq!(started["purpose"], "Fix the parser", "{started}");

    // A slash brief and its orientation queue whole before any
    // wrapper exists, orientation first in ordinary inbox/ with an
    // `after` naming the brief's deterministic id, so the wrapper
    // can't run the teaching ahead of the command and a crash
    // mid-pair leaves teaching rather than an untaught slash. The
    // orientation is agentctl's own words, so it doesn't borrow the
    // shell that started the lane.
    let fixture = Fixture::new();
    let started = fixture
        .manager()
        .start_headless("worker", &fixture.root, headless(Some("/compact"), None))
        .unwrap();
    let queue = fixture.manager().queue("worker").unwrap();
    let documents = |phase: &str| -> Vec<Value> {
        fs::read_dir(queue.join(phase))
            .map(|entries| {
                entries
                    .map(|entry| {
                        serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let teaching = documents("inbox");
    let briefs = documents("inbox.v2");
    assert_eq!(teaching.len(), 1, "{teaching:?}");
    assert_eq!(briefs.len(), 1, "{briefs:?}");
    assert_eq!(briefs[0]["text"], "/compact");
    assert_eq!(briefs[0]["id"], started["brief_message_id"]);
    assert!(
        briefs[0]["id"].as_str().unwrap().starts_with("brief-"),
        "{briefs:?}"
    );
    assert_eq!(teaching[0]["text"], taught("worker", None));
    assert_eq!(
        teaching[0]["delivery_order"],
        json!({"kind": "after", "id": briefs[0]["id"]})
    );
    assert_eq!(teaching[0]["from"], "agentctl");
    assert!(
        teaching[0]["queued_at"].as_f64().unwrap() <= briefs[0]["queued_at"].as_f64().unwrap(),
        "the orientation was written first"
    );

    // Resumed and brief-less headless starts queue what they always did.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start_headless(
            "worker",
            &fixture.root,
            headless(
                Some("the task"),
                Some("11111111-1111-4111-8111-111111111111"),
            ),
        )
        .unwrap();
    let queued = queued_texts(&fixture, "worker");
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].1, "the task");
    let fixture = Fixture::new();
    fixture
        .manager()
        .start_headless("worker", &fixture.root, headless(None, None))
        .unwrap();
    assert!(queued_texts(&fixture, "worker").is_empty());
}

#[test]
fn a_piped_restore_list_doesnt_hang_the_tree_or_shutdown() {
    // #3437 review: classification degrades to nobody listed,
    // because a tree or a watch pass shouldn't fail over a hint,
    // while the checked reading and the shutdown that uses it
    // refuse by name instead of exiting nobody. Neither waits.
    let fixture = Fixture::new();
    let registry = registry(&fixture);
    fs::create_dir_all(&registry).unwrap();
    let path = registry.join("restore.json");
    crate::restore::pipe_at(&path);
    let read_registry = registry.clone();
    let (checked, best_effort) = crate::restore::without_hanging(
        "restore_agent_names",
        std::slice::from_ref(&path),
        move || {
            (
                crate::subagents::control::restore_agent_names_checked(&read_registry)
                    .unwrap_err()
                    .to_string(),
                crate::subagents::control::restore_agent_names(&read_registry),
            )
        },
    );
    assert!(checked.contains("not a regular file"), "{checked}");
    assert!(best_effort.is_empty());
    let error = fixture
        .manager()
        .shutdown_team("caller", Duration::from_secs(1))
        .unwrap_err()
        .to_string();
    assert!(error.contains("restore.json"), "{error}");
    // Absence and a file without a list still name nobody, and a
    // sound list answers whole.
    fs::remove_file(&path).unwrap();
    assert!(
        crate::subagents::control::restore_agent_names_checked(&registry)
            .unwrap()
            .is_empty()
    );
    fs::write(&path, r#"{"schema": "agentctl-restore/v1"}"#).unwrap();
    assert!(
        crate::subagents::control::restore_agent_names_checked(&registry)
            .unwrap()
            .is_empty()
    );
    fs::write(&path, r#"{"agents": ["lane-b", "lane-a", 3]}"#).unwrap();
    assert_eq!(
        crate::subagents::control::restore_agent_names_checked(&registry).unwrap(),
        BTreeSet::from(["lane-a".to_owned(), "lane-b".to_owned()])
    );
    fs::write(&path, "{ not json").unwrap();
    assert!(crate::subagents::control::restore_agent_names_checked(&registry).is_err());
    assert!(crate::subagents::control::restore_agent_names(&registry).is_empty());
}

#[test]
fn a_failed_shutdown_row_names_the_custody_nobody_else_reads() {
    // #3437 review. Only a lane that wouldn't load named its set,
    // while a loadable lane the exit couldn't bring down — or one
    // with no recorded pane — got a bare failed row, although that's
    // exactly the lane whose carry nobody else reads. The reading
    // runs after the exit attempt and answers to the record's own
    // name, because restore.json still lists the alias the load
    // resolved and no directory stands under it; the row keeps the
    // listed name.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    let reviewer = manager.load("reviewer").unwrap();
    let carry =
        super::unrestored_carry(&registry(&fixture), "reviewer", &reviewer.token, &["old-1"]);
    // A queued prompt is the blocker the first poll names, and a
    // zero wait means its monotonic deadline has already passed by
    // then. The exit failure needs no timing: nothing sleeps, and a
    // slower machine only makes the deadline older.
    manager
        .queue_identified("reviewer", "still to do", None, None, Some("queued-1"))
        .unwrap();
    let paneless = register(&fixture, "paneless", 77);
    let mut record = manager.load("paneless").unwrap();
    record.pane_id = None;
    manager.save(&record).unwrap();
    let paneless_carry =
        super::unrestored_carry(&registry(&fixture), "paneless", &paneless, &["old-8"]);
    fs::write(
        registry(&fixture).join("restore.json"),
        r#"{"agents": ["worker", "paneless"]}"#,
    )
    .unwrap();

    let report = manager.shutdown_team("caller", Duration::ZERO).unwrap();
    let row = |name: &str| {
        report["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no shutdown row for {name}: {report}"))
            .clone()
    };
    let failed = row("worker");
    assert_eq!(failed["action"], "failed", "{report}");
    let reason = failed["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("did not become idle") && reason.contains("1 prompt(s) queued"),
        "{failed}"
    );
    assert_eq!(
        failed["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the exit failure named no set, or read under the alias: {failed}"
    );
    assert!(reason.contains("except old-1"), "{failed}");
    assert!(
        failed["warnings"].to_string().contains("except old-1"),
        "{failed}"
    );
    assert_eq!(failed["pane_id"], json!(reviewer.pane_id), "{failed}");

    let failed = row("paneless");
    assert_eq!(failed["action"], "failed", "{report}");
    let reason = failed["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("no recorded pane") && reason.contains("except old-8"),
        "{failed}"
    );
    assert_eq!(
        failed["orphan_custody_unrestored"],
        json!(["old-8"]),
        "{failed}"
    );

    // Naming a set in a failed row spends none of it.
    for (carry, ids) in [
        (&carry, json!(["old-1"])),
        (&paneless_carry, json!(["old-8"])),
    ] {
        let doc: Value = serde_json::from_slice(&fs::read(carry).unwrap()).unwrap();
        assert_eq!(doc["orphan_custody_unrestored"], ids, "{doc}");
    }
    assert_eq!(manager.load("reviewer").unwrap().token, reviewer.token);
}

#[test]
fn launch_args_refuse_a_kept_old_names_journal_and_a_pipe_at_the_lanes_own() {
    // #3437 review. The lock resolved a kept old name, but the
    // journal refusal still asked under the raw one, so it found no
    // journal and the load then met the bare incomplete refusal
    // with no set beside it. A rename refuses a pending revive, so
    // the alias here is planted the way the org tests plant one,
    // with the record's own token: what matters is that the lock
    // resolves it to the lane whose journal stands.
    let (fixture, token, revive_journal, carry, candidate) =
        super::launch_spec::dead_candidate_custody();
    let before = fixture.manager().read_record("mu-worker").unwrap();
    let aliases = registry(&fixture).join("aliases");
    fs::create_dir_all(&aliases).unwrap();
    agent::atomic_json(
        &aliases.join("mu-old.json"),
        &json!({"schema": "agentctl-alias/v1", "old": "mu-old", "new": "mu-worker",
                "token": token, "created": 1.0, "expires": 9_999_999_999.0}),
    )
    .unwrap();
    let error = fixture
        .manager()
        .set_launch_args("mu-old", &LaunchArgsChange::Add("--verbose".to_owned()))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "agent 'mu-worker' has an interrupted revive; run `agentctl revive \
             mu-worker --expected-token sha256:"
        ),
        "{error}"
    );
    assert!(
        error.contains("except old-1, old-9"),
        "the alias refusal named no set: {error}"
    );
    assert!(
        !error.contains("revive of 'mu-worker' is incomplete"),
        "the bare load refusal answered instead: {error}"
    );
    let record = fixture.manager().read_record("mu-worker").unwrap();
    assert_eq!(record.token, token);
    assert_eq!(record.arguments, before.arguments);
    assert!(revive_journal.is_file());
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(carry_ids(&candidate), json!(["old-9"]));

    // A pipe at the lane's own restart journal refuses the change
    // too, a clear included, since either one writes the record
    // beside a journal nobody could judge. The sound carry answers
    // beside the refusal, and neither change lands.
    let fixture = Fixture::new();
    fixture.start(None);
    let before = fixture.manager().load("worker").unwrap();
    let carry = super::unrestored_carry(&registry(&fixture), "worker", &before.token, &["old-1"]);
    let journal = registry(&fixture).join(format!(".restarts/{}.json", before.token));
    crate::restore::pipe_at(&journal);
    let pipes = vec![journal.clone()];
    let (fixture, errors) =
        crate::restore::without_hanging("launch args past a pipe journal", &pipes, move || {
            let errors = [
                LaunchArgsChange::Add("--verbose".to_owned()),
                LaunchArgsChange::Clear,
            ]
            .iter()
            .map(|change| {
                fixture
                    .manager()
                    .set_launch_args("worker", change)
                    .unwrap_err()
                    .to_string()
            })
            .collect::<Vec<_>>();
            (fixture, errors)
        });
    for error in &errors {
        assert!(
            error.contains("stands there and couldn't be read (not a regular file)")
                && error.contains(
                    "nothing finished, restarted or revived past a journal it couldn't judge"
                ),
            "{error}"
        );
        assert!(
            error.contains("except old-1") && error.contains("may stand unnamed"),
            "the pipe refusal dropped the sound half or its damage: {error}"
        );
        assert!(
            !error.contains(&before.token),
            "the error printed a token: {error}"
        );
    }
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.token, before.token);
    assert_eq!(record.arguments, before.arguments);
    assert!(
        journal.symlink_metadata().is_ok(),
        "the change replaced the pipe"
    );
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
}

/// A machine whose link is gone for five minutes is told in the same words
/// until it is back; a link closed on purpose and other teams' are not.
#[test]
fn a_machine_out_of_contact_is_a_red_flag() {
    use crate::subagents::team_declaration_flags;
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coordinator", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-links");
    write_team_declaration(&state, "tools", &canonical_registry(&fixture), json!({}));
    fs::create_dir_all(state.join("machines")).unwrap();
    fs::create_dir_all(state.join("links")).unwrap();
    let machine = |name: &str, team: &str, link: Value| {
        fs::write(
            state.join(format!("machines/{name}.json")),
            json!({"name": name, "team": team}).to_string(),
        )
        .unwrap();
        fs::write(
            state.join(format!("links/machine-{name}.json")),
            link.to_string(),
        )
        .unwrap();
    };
    let flags = || team_declaration_flags(&registry(&fixture), &state);
    let long_ago = "2026-01-02T03:04:05.000Z";
    let soon = "2999-01-02T03:04:05.000Z";
    machine(
        "burst-1",
        "tools",
        json!({"state": "down", "last_ok": soon}),
    );
    machine(
        "burst-2",
        "other",
        json!({"state": "down", "last_ok": long_ago}),
    );
    machine(
        "burst-3",
        "tools",
        json!({"state": "down", "manual": true, "last_ok": long_ago}),
    );
    assert_eq!(flags(), Vec::<Value>::new());
    // The state word alone may be as old as the last contact.
    machine(
        "burst-1",
        "tools",
        json!({"state": "up", "last_ok": long_ago}),
    );
    let told = flags();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["kind"], "link-down");
    assert_eq!(told[0]["severity"], "error");
    let detail = told[0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("burst-1") && detail.contains(long_ago),
        "{detail}"
    );
    machine(
        "burst-1",
        "tools",
        json!({"state": "down", "last_ok": long_ago, "consecutive_failures": 9}),
    );
    assert_eq!(flags(), told, "the same words each pass");
}
