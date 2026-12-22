use super::*;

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

fn write_record(fixture: &Fixture, agent_name: &str, document: &Value) {
    let directory = agent_directory(fixture, agent_name);
    if !directory.exists() {
        agent_queue::registry::prepare(&registry(fixture)).unwrap();
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
    }
    agent::atomic_json(&directory.join("agent.json"), document).unwrap();
}

/// A second record that claims the same pane as `worker`, as a corrupted registry would.
fn write_claiming_record(fixture: &Fixture, agent_name: &str) {
    let mut other = record(fixture, "worker");
    other["name"] = json!(agent_name);
    other["token"] = json!(format!("{agent_name}-generation"));
    other["terminal_id"] = Value::Null;
    write_record(fixture, agent_name, &other);
}

fn failed_documents(fixture: &Fixture, agent_name: &str) -> Vec<Value> {
    let failed = agent_directory(fixture, agent_name).join("queue/failed");
    let Ok(entries) = fs::read_dir(&failed) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .collect()
}

fn journal_count(fixture: &Fixture) -> usize {
    fs::read_dir(registry(fixture).join(".renames")).map_or(0, |entries| {
        entries
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "json")
            })
            .count()
    })
}

/// Make `worker` look like a record written before anchors existed.
fn strip_anchors(fixture: &Fixture, agent_name: &str) {
    let mut document = record(fixture, agent_name);
    for key in [
        "terminal_id",
        "harness_identity",
        "session_agent",
        "session_value",
    ] {
        document[key] = Value::Null;
    }
    write_record(fixture, agent_name, &document);
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
}

fn send(fixture: &Fixture, agent_name: &str, text: &str) -> Result<QueueResult> {
    fixture
        .manager()
        .send(agent_name, text, DrainOptions::default())
}

fn runs(fixture: &Fixture) -> Vec<String> {
    fixture.client.runs.lock().unwrap().clone()
}

fn label(fixture: &Fixture, tab: &str) -> String {
    fixture.client.labels.lock().unwrap()[tab].clone()
}

fn history_names(document: &Value) -> Vec<String> {
    document["name_history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

/// Rename `worker` to `reviewer` and fail inside it after the journal and the Herdr name.
fn crash_rename(fixture: &Fixture) {
    fixture.client.fail_rename_tab.store(true, Ordering::SeqCst);
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("injected crash");
    assert!(error.to_string().contains("simulated crash"), "{error}");
    fixture
        .client
        .fail_rename_tab
        .store(false, Ordering::SeqCst);
    assert_eq!(journal_count(fixture), 1);
}

fn fixes(report: &Value, agent_name: &str) -> Vec<Value> {
    report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == agent_name)
        .unwrap_or_else(|| panic!("no doctor row for {agent_name}: {report}"))["fixes"]
        .as_array()
        .unwrap()
        .clone()
}

fn findings(report: &Value, agent_name: &str) -> Vec<String> {
    report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == agent_name)
        .unwrap_or_else(|| panic!("no doctor row for {agent_name}: {report}"))["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding.as_str().unwrap().to_owned())
        .collect()
}

// Anchors recorded by start.

#[test]
fn start_pins_terminal_and_harness_process_and_writes_the_shared_fields() {
    let fixture = Fixture::new();
    fixture.start(None);
    let document = record(&fixture, "worker");
    assert_eq!(document["terminal_id"], "term-owned");
    assert_eq!(document["harness_identity"]["pid"], 300);
    // Like the Python edition's dataclass serialization, the list is always present.
    assert_eq!(document["name_history"], json!([]));
}

#[test]
fn start_refuses_a_pane_another_record_already_claims() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut other = record(&fixture, "worker");
    other["name"] = json!("other");
    other["token"] = json!("other-generation");
    // Only the pane and terminal claims remain; the native-session
    // check is separate. Every census field goes (#2731): start
    // capture fills the launch spec too.
    null_session_fields(&mut other);
    // The live record moves away, so only the claim on pane `owned` remains.
    fs::rename(
        registry(&fixture).join("agents/worker"),
        registry(&fixture).join("agents/other"),
    )
    .unwrap();
    agent::atomic_json(&registry(&fixture).join("agents/other/agent.json"), &other).unwrap();
    // The fake reallocates pane `owned` for the next start.
    fixture.client.panes.lock().unwrap().clear();
    let error = fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .expect_err("duplicate pane claim");
    assert!(
        error.to_string().contains("already registered as 'other'"),
        "{error}"
    );
}

// The guard before and after each effect.

#[test]
fn a_harness_replaced_before_send_types_nothing_and_stays_pending() {
    let fixture = Fixture::new();
    fixture.start(None);
    // Another program now runs in the same terminal.
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), 999);
    let error = send(&fixture, "worker", "for the original agent").expect_err("refused");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    // #831: the refusal names the process now in the pane and the command that re-pins it.
    assert!(error.to_string().contains("now runs another"), "{error}");
    assert!(error.to_string().contains("(pid 999)"), "{error}");
    assert!(
        error
            .to_string()
            .contains("`agentctl anchor worker --replace`"),
        "{error}"
    );
    assert!(!runs(&fixture).contains(&"for the original agent".to_owned()));
    assert!(fixture.client.expected_terminals.lock().unwrap().is_empty());
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_restart_resuming_the_recorded_session_is_named_as_likely_the_same_agent() {
    // #831 chat-dead-pin-reanchor: a dead pin with a live same-kind harness in the pane never
    // loops silently. The refusal says what changed and the exact fix; after the operator
    // re-pins, delivery resumes.
    let fixture = Fixture::new();
    fixture.start(None);
    // The session Herdr reports for the agent, which the record keeps.
    let session = fixture
        .manager()
        .read_record("worker")
        .unwrap()
        .session_value
        .expect("the fixture reports a native session");
    let session = session.as_str();
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), 999);
    fixture.client.command_lines.lock().unwrap().insert(
        999,
        vec![
            "claude".to_owned(),
            "--resume".to_owned(),
            session.to_owned(),
        ],
    );
    let error = send(&fixture, "worker", "after the restart").expect_err("refused");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    let text = error.to_string();
    assert!(
        text.contains(&format!(
            "which resumes worker's recorded session {session}, so it is most likely worker \
             restarted"
        )),
        "{text}"
    );
    assert!(
        text.contains("run `agentctl anchor worker --replace`"),
        "{text}"
    );
    assert!(text.contains("nothing was typed"), "{text}");
    assert!(!runs(&fixture).contains(&"after the restart".to_owned()));
    fixture.manager().anchor("worker", true, None).unwrap();
    send(&fixture, "worker", "after the re-anchor").unwrap();
    assert!(runs(&fixture).contains(&"after the re-anchor".to_owned()));
}

fn misroutes(fixture: &Fixture, agent_name: &str) -> Vec<Value> {
    let path = agent_directory(fixture, agent_name).join("misroutes.jsonl");
    fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_pane_swap_between_check_and_send_interrupts_the_wrong_agent_and_retries() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
    let fixture = Fixture::new();
    fixture.start(None);
    let pane = record(&fixture, "worker")["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let original = fixture.client.harness_pids.lock().unwrap()[&pane];
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    let error = send(&fixture, "worker", "work meant for the worker agent").expect_err("pending");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    assert_eq!(
        *fixture.client.keys_sent.lock().unwrap(),
        [(pane.clone(), "esc".to_owned())]
    );
    let all = runs(&fixture);
    assert!(all.contains(&"work meant for the worker agent".to_owned()));
    assert_eq!(all.last().map(String::as_str), Some(MISROUTE_NOTE));
    let entries = misroutes(&fixture, "worker");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["detection"], "identity-changed-after-write");
    assert_eq!(entries[0]["interrupted"], true);
    assert_eq!(entries[0]["note_sent"], true);
    assert!(entries[0]["message_id"].is_string(), "{}", entries[0]);
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane, original);
    fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("work meant for the worker agent")
    );
}

#[test]
fn a_second_misroute_of_one_message_is_quarantined() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    send(&fixture, "worker", "a message that keeps going astray").expect_err("pending");
    let pane = record(&fixture, "worker")["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let recorded = record(&fixture, "worker")["harness_identity"]["pid"]
        .as_u64()
        .unwrap();
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane, recorded);
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    let error = fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .map(|result| result.quarantined.len())
        .unwrap();
    assert_eq!(error, 1);
    let documents = failed_documents(&fixture, "worker");
    assert_eq!(documents[0]["probable_misroute"], true);
    assert_eq!(documents[0]["misroutes"].as_array().unwrap().len(), 2);
    assert_eq!(misroutes(&fixture, "worker").len(), 2);
}

#[test]
fn label_and_terminal_drift_refuse_input() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "someone-else".to_owned());
    let error = send(&fixture, "worker", "hello").expect_err("label drift");
    assert_eq!(error.outcome(), Some(agent::QueueOutcome::Pending));
    assert!(
        error.to_string().contains("tab label is 'someone-else'"),
        "{error}"
    );

    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .terminals
        .lock()
        .unwrap()
        .insert("owned".to_owned(), "term-restarted".to_owned());
    let error = send(&fixture, "worker", "hello").expect_err("terminal drift");
    assert_eq!(error.outcome(), Some(agent::QueueOutcome::Pending));
    assert!(
        error.to_string().contains("terminal is 'term-restarted'"),
        "{error}"
    );
    assert!(!runs(&fixture).contains(&"hello".to_owned()));
}

#[test]
fn the_expect_capability_is_used_and_a_herdr_refusal_types_nothing() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .expect_supported
        .store(true, Ordering::SeqCst);
    send(&fixture, "worker", "first").unwrap();
    assert_eq!(
        fixture.client.expected_terminals.lock().unwrap().last(),
        Some(&Some("term-owned".to_owned()))
    );
    fixture
        .client
        .swap_terminal_before_effect
        .store(true, Ordering::SeqCst);
    let error = send(&fixture, "worker", "second").expect_err("refused by Herdr");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    assert!(error.to_string().contains("expectation_failed"), "{error}");
    assert!(!runs(&fixture).contains(&"second".to_owned()));
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn without_the_capability_no_expectation_is_sent() {
    let fixture = Fixture::new();
    fixture.start(None);
    send(&fixture, "worker", "first").unwrap();
    assert_eq!(*fixture.client.expected_terminals.lock().unwrap(), [None]);
    assert_eq!(runs(&fixture).last().map(String::as_str), Some("first"));
}

// Legacy records and explicit anchoring.

#[test]
fn an_unanchored_record_refuses_input_until_anchored() {
    let fixture = Fixture::new();
    fixture.start(None);
    strip_anchors(&fixture, "worker");
    let error = send(&fixture, "worker", "queued until anchored").expect_err("unanchored");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    assert!(
        error.to_string().contains("agentctl anchor worker"),
        "{error}"
    );
    let result = fixture.manager().anchor("worker", false, None).unwrap();
    assert_eq!(result["harness_pid"], 300);
    assert_eq!(result["replaced"], false);
    assert_eq!(result["terminal_id"], "term-owned");
    assert_eq!(
        result["previous"],
        json!({"terminal_id": null, "harness_pid": null})
    );
    fixture
        .manager()
        .drain("worker", DrainOptions::default())
        .unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("queued until anchored")
    );
}

#[test]
fn anchor_refuses_a_changed_harness_without_replace() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), 999);
    let error = fixture
        .manager()
        .anchor("worker", false, None)
        .expect_err("changed harness");
    assert!(
        error.to_string().contains("rerun with --replace"),
        "{error}"
    );
    let result = fixture.manager().anchor("worker", true, None).unwrap();
    assert_eq!(result["replaced"], true);
    assert_eq!(result["harness_pid"], 999);
    // The re-anchor is recorded in agent.json for wrkslots' classification (#744).
    let record = fixture.manager().read_record("worker").unwrap();
    let reanchors = record.extra["reanchors"].as_array().unwrap();
    assert_eq!(reanchors.len(), 1);
    assert_eq!(reanchors[0]["reason"], "restart-same-pane");
    assert_eq!(reanchors[0]["current"]["pid"], 999);
    assert_eq!(reanchors[0]["slot_generation"], serde_json::Value::Null);
    send(&fixture, "worker", "after explicit re-anchor").unwrap();
}

#[test]
fn a_duplicate_claim_is_refused_at_anchor() {
    let fixture = Fixture::new();
    fixture.start(None);
    write_claiming_record(&fixture, "other");
    let error = fixture
        .manager()
        .anchor("worker", true, None)
        .expect_err("duplicate claim");
    assert!(
        error.to_string().contains("already registered as 'other'"),
        "{error}"
    );
}

#[test]
fn anchor_of_a_custom_pane_without_a_process_pinned_at_launch_is_refused() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut document = record(&fixture, "worker");
    document["adapter"] = json!("herdr-relay");
    document["harness_identity"] = Value::Null;
    write_record(&fixture, "worker", &document);
    let error = fixture
        .manager()
        .anchor("worker", false, None)
        .expect_err("relay");
    assert!(
        error
            .to_string()
            .contains("has no process pinned at launch to read a launch spec from"),
        "{error}"
    );
}

// Rename.

#[test]
fn rename_moves_registry_name_herdr_name_and_label_together() {
    let fixture = Fixture::new();
    fixture.start(None);
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["herdr_steps"], "done");
    assert_eq!(result["recovered"], false);
    assert_eq!(result["name"], "reviewer");
    assert_eq!(result["previous_name"], "worker");
    assert_eq!(result["pane_id"], "owned");
    assert!(result["external_references"]
        .as_str()
        .unwrap()
        .contains("'worker'"));
    assert_eq!(result["chat_bindings"]["action"], "none");
    assert_eq!(result["chat_bindings_unchecked"], json!([]));
    assert!(!registry(&fixture).join("agents/worker").exists());
    let renamed = record(&fixture, "reviewer");
    assert_eq!(renamed["name"], "reviewer");
    assert_eq!(renamed["pane_id"], "owned");
    assert_eq!(history_names(&renamed), ["worker"]);
    assert!(journal_id_pattern(
        renamed["name_history"][0]["journal_id"].as_str().unwrap()
    ));
    let names = fixture.client.agent_names().unwrap();
    assert_eq!(names.get("reviewer").map(String::as_str), Some("owned"));
    assert!(!names.contains_key("worker"));
    assert_eq!(label(&fixture, "tab"), "reviewer");
    assert_eq!(journal_count(&fixture), 0);
    send(&fixture, "reviewer", "work under the new name").unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("work under the new name")
    );
    let error = send(&fixture, "worker", "nobody").expect_err("old name is gone");
    assert!(error.to_string().contains("unknown agent"), "{error}");
}

/// A bridge under the fixture registry holding one active binding
/// for `worker` (#2818 agentctl-rename-binding-guard). Returns the
/// bridge state directory.
fn bound_bridge(fixture: &Fixture) -> PathBuf {
    let bridges = registry(fixture).join("bridges");
    fs::create_dir_all(&bridges).unwrap();
    let state_dir = bridges.join("bridge-1");
    let state = crate::chat_runtime::BridgeState::initialize(
        &state_dir,
        crate::chat_runtime::tests::config(),
    )
    .unwrap();
    let token = record(fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    state
        .save_thread_bindings(&[crate::chat_runtime::bang::ThreadBinding {
            channel_id: "spaces/example".to_owned(),
            thread_id: "spaces/example/threads/t1".to_owned(),
            agent_name: "worker".to_owned(),
            agent_token: token,
            root_message_id: "spaces/example/messages/t1".to_owned(),
            opened_at_millis: 1_000,
            state: "active".to_owned(),
            ended_reason: None,
            parent_notice_id: crate::chat_runtime::bang::parent_notice_id(
                "spaces/example/threads/t1",
            ),
            parent_notified: false,
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: Some("owner-bang".to_owned()),
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
        }])
        .unwrap();
    state_dir
}

fn bridge_bindings(state_dir: &Path) -> Vec<crate::chat_runtime::bang::ThreadBinding> {
    crate::chat_runtime::BridgeState::inspect(state_dir)
        .unwrap()
        .thread_bindings()
        .unwrap()
}

#[test]
fn rename_refuses_while_a_binding_is_active() {
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("bound rename refuses");
    assert_eq!(error.exit_code(), 1);
    let message = error.to_string();
    assert!(message.starts_with("rename refused:"), "{message}");
    assert!(message.contains("spaces/example/threads/t1"), "{message}");
    assert!(message.contains("--move-bindings"), "{message}");
    assert!(message.contains("--end-bindings"), "{message}");
    // Nothing renamed, no journal, the binding untouched.
    assert_eq!(journal_count(&fixture), 0);
    assert!(registry(&fixture).join("agents/worker").exists());
    assert_eq!(bridge_bindings(&state_dir)[0].agent_name, "worker");
    assert!(bridge_bindings(&state_dir)[0].is_active());
    // --keep-alias does not waive the refusal.
    let error = fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .expect_err("alias does not waive the binding refusal");
    assert!(error.to_string().contains("rename refused"), "{error}");
}

#[test]
fn rename_move_bindings_carries_the_thread_to_the_new_name() {
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    let result = fixture
        .manager()
        .rename_with_bindings("worker", "reviewer", None, RenameBindings::Move, &[])
        .unwrap();
    assert_eq!(result["chat_bindings"]["action"], "move");
    assert_eq!(
        result["chat_bindings"]["threads"],
        json!(["spaces/example/threads/t1"])
    );
    assert_eq!(result["chat_bindings_unchecked"], json!([]));
    let bindings = bridge_bindings(&state_dir);
    assert_eq!(bindings[0].agent_name, "reviewer");
    assert!(bindings[0].is_active());
    // One [agentctl] notice queued in the bound thread.
    let posts: Vec<String> = fs::read_dir(state_dir.join("bang-posts"))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(posts.len(), 1);
    assert!(
        posts[0].contains("[agentctl] worker was renamed to reviewer"),
        "{}",
        posts[0]
    );
}

#[test]
fn rename_end_bindings_ends_the_thread_with_the_rename() {
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    let result = fixture
        .manager()
        .rename_with_bindings("worker", "reviewer", None, RenameBindings::End, &[])
        .unwrap();
    assert_eq!(result["chat_bindings"]["action"], "end");
    let bindings = bridge_bindings(&state_dir);
    assert_eq!(bindings[0].state, "ended");
    assert_eq!(bindings[0].ended_reason.as_deref(), Some("renamed"));
    let posts: Vec<String> = fs::read_dir(state_dir.join("bang-posts"))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("binding to worker ended"), "{}", posts[0]);
}

#[test]
fn rename_reports_unchecked_bridges_prominently() {
    let fixture = Fixture::new();
    fixture.start(None);
    // A bridges/ entry discovery cannot inspect: reported as
    // unchecked, never folded into "no bindings".
    let stray = registry(&fixture).join("bridges/stray-bridge");
    fs::create_dir_all(&stray).unwrap();
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    let unchecked = result["chat_bindings_unchecked"].as_array().unwrap();
    assert_eq!(unchecked.len(), 1);
    assert!(
        unchecked[0].as_str().unwrap().contains("stray-bridge"),
        "{result}"
    );
    assert!(
        result["external_references"]
            .as_str()
            .unwrap()
            .contains("checked in 0 bridge(s)"),
        "{result}"
    );
}

#[test]
fn rename_scan_creates_no_lock_and_a_journal_or_writer_is_unchecked() {
    // #3085: the scan is a read. It makes neither lock file, a
    // writer holding the state lock refuses it unchecked instead of
    // blocking through an apply, and a journal refuses the rename.
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    for name in [".state.lock", ".mutation.lock"] {
        let _ = fs::remove_file(state_dir.join(name));
    }
    let manager = fixture.manager();
    // A tokened binding matches by token, not name, so the scan
    // needs the worker's token the way production passes it.
    let tokens = vec![record(&fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned()];
    let scan = manager.scan_chat_bindings("worker", &tokens, &[]).unwrap();
    assert_eq!(scan.matched.len(), 1);
    assert!(!state_dir.join(".state.lock").exists());
    assert!(!state_dir.join(".mutation.lock").exists());

    let lock_path = state_dir.join(".state.lock");
    fs::write(&lock_path, "").unwrap();
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
    let holder = fs::File::open(&lock_path).unwrap();
    FileExt::lock_exclusive(&holder).unwrap();
    let error = manager
        .scan_chat_bindings("worker", &tokens, &[])
        .err()
        .expect("scan refuses");
    assert!(error.to_string().contains("unchecked"), "{error}");
    drop(holder);

    // A pipe at the lock path refuses as damaged (#3085); without
    // O_NONBLOCK this scan hung forever instead.
    fs::remove_file(&lock_path).unwrap();
    let name = std::ffi::CString::new(lock_path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    let error = manager
        .scan_chat_bindings("worker", &tokens, &[])
        .err()
        .expect("scan refuses");
    assert!(
        error
            .to_string()
            .contains("not a private owner-only regular file"),
        "{error}"
    );
    fs::remove_file(&lock_path).unwrap();

    fs::write(state_dir.join("deregistration.json"), "{").unwrap();
    let error = manager.rename("worker", "reviewer").unwrap_err();
    assert!(error.to_string().contains("unchecked"), "{error}");
    assert!(
        error.to_string().contains("deregistration journal"),
        "{error}"
    );
}

#[test]
fn rename_refuses_an_explicitly_named_valid_archive() {
    // #3085: discovery refuses a journal by code, which the scan
    // test above covers with a corrupt one. An explicitly named,
    // unclaimed archive never reaches discovery, so it goes
    // through `read_rename_bindings` instead, and a valid complete
    // journal has to refuse there too: its bindings were written
    // off, not judged empty, and no rename may write them.
    use crate::chat_runtime::deregister::{deregister, DeregisterOptions};
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    let dry = DeregisterOptions {
        registry: registry(&fixture),
        bridge: Some("bridge-1".to_owned()),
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
    };
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], true, "{report}");
    assert_eq!(
        report["plan"]["open_work"]["active_thread_bindings"]["count"], 1,
        "{report}"
    );
    let apply = DeregisterOptions {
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
        ..dry
    };
    let archive = apply.archive_to.clone().unwrap();
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete", "{done}");
    assert!(!state_dir.exists(), "nothing claims the archive");
    assert!(archive.join("deregistration.json").is_file());
    let bindings_before = fs::read(archive.join("thread-bindings.json")).unwrap();
    let posts_before =
        fs::read_dir(archive.join("bang-posts")).map_or(0, |entries| entries.count());

    // Moving the bindings is the action that would write, so it is
    // the one that has to refuse.
    let error = fixture
        .manager()
        .rename_with_bindings(
            "worker",
            "reviewer",
            None,
            RenameBindings::Move,
            std::slice::from_ref(&archive),
        )
        .expect_err("a valid archive refuses the rename");
    let message = error.to_string();
    assert!(message.contains("unchecked"), "{message}");
    assert!(
        message.contains("deregistration journal (deregistered stage complete)"),
        "{message}"
    );
    assert_eq!(journal_count(&fixture), 0, "no rename journal");
    assert!(registry(&fixture).join("agents/worker").exists());
    assert!(!registry(&fixture).join("agents/reviewer").exists());
    assert_eq!(record(&fixture, "worker")["name"], "worker");
    assert_eq!(
        fs::read(archive.join("thread-bindings.json")).unwrap(),
        bindings_before,
        "the binding was not written"
    );
    let bindings = bridge_bindings(&archive);
    assert_eq!(bindings[0].agent_name, "worker");
    assert!(bindings[0].is_active());
    assert_eq!(
        fs::read_dir(archive.join("bang-posts")).map_or(0, |entries| entries.count()),
        posts_before,
        "no rename notice was queued in the archive"
    );
}

#[test]
fn an_interrupted_binding_move_reruns_exactly_once_and_plain_journals_carry_no_binding_keys() {
    // #2818: the journal records the action; a crash before the
    // binding step is finished by the exact rerun, one notice only.
    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    fixture.client.fail_rename_tab.store(true, Ordering::SeqCst);
    fixture
        .manager()
        .rename_with_bindings("worker", "reviewer", None, RenameBindings::Move, &[])
        .expect_err("injected crash");
    fixture
        .client
        .fail_rename_tab
        .store(false, Ordering::SeqCst);
    assert_eq!(journal_count(&fixture), 1);
    let journal: Value = fs::read_dir(registry(&fixture).join(".renames"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .expect("rename journal");
    assert_eq!(journal["bindings_action"], "move");
    assert_eq!(journal["binding_bridges"].as_array().unwrap().len(), 1);
    // A different flag cannot change the terms mid-flight.
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("journal action is authoritative");
    assert!(error.to_string().contains("--move-bindings"), "{error}");
    let result = fixture
        .manager()
        .rename_with_bindings("worker", "reviewer", None, RenameBindings::Move, &[])
        .unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(bridge_bindings(&state_dir)[0].agent_name, "reviewer");
    assert_eq!(
        fs::read_dir(state_dir.join("bang-posts")).unwrap().count(),
        1
    );

    // A plain rename's journal carries neither binding key, and a
    // journal without them still parses and completes.
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    let journal: Value = fs::read_dir(registry(&fixture).join(".renames"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .expect("plain journal");
    assert!(journal.get("bindings_action").is_none(), "{journal}");
    assert!(journal.get("binding_bridges").is_none(), "{journal}");
    assert!(journal.get("bindings_unchecked").is_none(), "{journal}");
    fixture.manager().rename("worker", "reviewer").unwrap();
}

#[test]
fn explicit_bridges_stay_in_scope_and_corrupt_or_foreign_rows_are_honest() {
    // #2818: a no-action crash rerun without the flag still checks
    // the explicit bridge its journal scoped and reports a late row;
    // a chosen action with no rows keeps its scope; `{}` refuses; a
    // binding under another generation is not this rename's.
    let fixture = Fixture::new();
    fixture.start(None);
    let explicit = fixture.root.join("explicit-bridge");
    let state = crate::chat_runtime::BridgeState::initialize(
        &explicit,
        crate::chat_runtime::tests::config(),
    )
    .unwrap();
    let token = record(&fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.client.fail_rename_tab.store(true, Ordering::SeqCst);
    fixture
        .manager()
        .rename_with_bindings(
            "worker",
            "reviewer",
            None,
            RenameBindings::Refuse,
            std::slice::from_ref(&explicit),
        )
        .expect_err("injected crash");
    fixture
        .client
        .fail_rename_tab
        .store(false, Ordering::SeqCst);
    let mut late = bridge_bindings(&bound_bridge(&fixture))[0].clone();
    late.agent_token = token;
    state.save_thread_bindings(&[late]).unwrap();
    fs::remove_dir_all(registry(&fixture).join("bridges")).unwrap();
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(
        result["chat_bindings"]["late_threads"],
        json!(["spaces/example/threads/t1"]),
        "{result}"
    );
    assert!(
        result["external_references"]
            .as_str()
            .unwrap()
            .contains("checked in 1 bridge(s)"),
        "{result}"
    );

    let fixture = Fixture::new();
    fixture.start(None);
    let explicit = fixture.root.join("explicit-bridge");
    crate::chat_runtime::BridgeState::initialize(&explicit, crate::chat_runtime::tests::config())
        .unwrap();
    fixture.client.fail_rename_tab.store(true, Ordering::SeqCst);
    fixture
        .manager()
        .rename_with_bindings(
            "worker",
            "reviewer",
            None,
            RenameBindings::Move,
            std::slice::from_ref(&explicit),
        )
        .expect_err("injected crash");
    fixture
        .client
        .fail_rename_tab
        .store(false, Ordering::SeqCst);
    let result = fixture
        .manager()
        .rename_with_bindings("worker", "reviewer", None, RenameBindings::Move, &[])
        .unwrap();
    assert_eq!(result["chat_bindings"]["action"], "move");
    assert_eq!(result["chat_bindings"]["threads"], json!([]));
    assert!(
        result["external_references"]
            .as_str()
            .unwrap()
            .contains("checked in 1 bridge(s)"),
        "{result}"
    );

    let fixture = Fixture::new();
    fixture.start(None);
    let explicit = fixture.root.join("explicit-bridge");
    crate::chat_runtime::BridgeState::initialize(&explicit, crate::chat_runtime::tests::config())
        .unwrap();
    fs::write(explicit.join("thread-bindings.json"), "{}").unwrap();
    let error = fixture
        .manager()
        .rename_with_bindings(
            "worker",
            "reviewer",
            None,
            RenameBindings::Refuse,
            std::slice::from_ref(&explicit),
        )
        .expect_err("empty document refuses");
    assert!(
        error.to_string().contains("bindings is not a list"),
        "{error}"
    );
    assert_eq!(journal_count(&fixture), 0);

    let fixture = Fixture::new();
    fixture.start(None);
    let state_dir = bound_bridge(&fixture);
    let mut bindings = bridge_bindings(&state_dir);
    bindings[0].agent_token = "t-other-generation".to_owned();
    crate::chat_runtime::BridgeState::inspect(&state_dir)
        .unwrap()
        .save_thread_bindings(&bindings)
        .unwrap();
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["chat_bindings"]["action"], "none");
    assert!(
        result["chat_bindings"].get("late_threads").is_none(),
        "{result}"
    );
    assert_eq!(bridge_bindings(&state_dir)[0].agent_name, "worker");
}

#[test]
fn rename_waits_on_the_chat_binding_lock() {
    // #2818: a bind holding the chat-binding lock excludes the whole
    // rename, scan included; the rename reads only after it ends.
    let fixture = Fixture::new();
    fixture.start(None);
    let lock = chat_binding_lock(&registry(&fixture)).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let result = fixture
                .manager()
                .rename("worker", "reviewer")
                .map(|_| ())
                .map_err(|error| error.to_string());
            sender.send(result).unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_millis(200)).is_err());
        drop(lock);
        assert_eq!(receiver.recv().unwrap(), Ok(()));
    });
    assert!(registry(&fixture).join("agents/reviewer").exists());
}

#[test]
fn a_layout_one_chat_binding_agent_never_shares_the_registry_lock() {
    // #2818: `chat-binding` is a valid agent name, so its layout-1
    // lifecycle lock is `.chat-binding.lock` and the fixed registry
    // lock is `.chat_binding.lock`, a name no agent may take. Were
    // they one file, the ranked lifecycle lock -- which has no
    // already-held shortcut -- would wait on this rename itself.
    // Auto-migration does not remove the case: it can be off, or
    // leave a busy agent behind, so these renames meet layout 1.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "chat-binding",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    fs::rename(
        registry(&fixture).join("agents/chat-binding"),
        registry(&fixture).join("chat-binding"),
    )
    .unwrap();
    fixture
        .manager()
        .rename("chat-binding", "reviewer")
        .unwrap();
    assert!(registry(&fixture).join("agents/reviewer").exists());
    assert!(!registry(&fixture).join("chat-binding").exists());
    assert!(registry(&fixture).join(".chat_binding.lock").exists());
    assert!(registry(&fixture).join(".chat-binding.lock").exists());

    // Into the name of a standing layout-1 agent: its lock is taken
    // before the registration refusal, so this deadlocked too.
    let fixture = Fixture::new();
    fixture.start(None);
    DirBuilder::new()
        .mode(0o700)
        .create(registry(&fixture).join("chat-binding"))
        .unwrap();
    write_claiming_record(&fixture, "chat-binding");
    let error = fixture
        .manager()
        .rename("worker", "chat-binding")
        .expect_err("the standing agent keeps its name");
    assert!(error.to_string().contains("already registered"), "{error}");
    assert!(registry(&fixture).join(".chat_binding.lock").exists());
    assert!(registry(&fixture).join(".chat-binding.lock").exists());

    // And the name itself stays usable.
    let fixture = Fixture::new();
    fixture.start(None);
    fixture.manager().rename("worker", "chat-binding").unwrap();
    assert!(registry(&fixture).join("agents/chat-binding").exists());
    assert!(registry(&fixture).join(".chat_binding.lock").exists());
    assert!(registry(&fixture).join("locks/chat-binding.lock").exists());
    assert!(!registry(&fixture).join(".chat-binding.lock").exists());
}

#[test]
fn rename_preconditions_refuse_before_any_change() {
    for (prepare, message) in [
        ("registered", "already registered"),
        ("herdr-name", "already named"),
        ("label", "already labelled"),
        ("unanchored", "agentctl anchor worker"),
    ] {
        let fixture = Fixture::new();
        fixture.start(None);
        match prepare {
            "registered" => DirBuilder::new()
                .mode(0o700)
                .create(registry(&fixture).join("agents/reviewer"))
                .unwrap(),
            "herdr-name" => {
                fixture
                    .client
                    .herdr_names
                    .lock()
                    .unwrap()
                    .insert("reviewer".to_owned(), "owned".to_owned());
            }
            "label" => {
                fixture.client.panes.lock().unwrap().push(Pane {
                    pane_id: "spare".to_owned(),
                    tab_id: "spare-tab".to_owned(),
                    workspace_id: "workspace".to_owned(),
                });
                fixture
                    .client
                    .labels
                    .lock()
                    .unwrap()
                    .insert("spare-tab".to_owned(), "reviewer".to_owned());
            }
            _ => strip_anchors(&fixture, "worker"),
        }
        let error = fixture
            .manager()
            .rename("worker", "reviewer")
            .expect_err(prepare);
        assert!(error.to_string().contains(message), "{prepare}: {error}");
        assert!(registry(&fixture).join("agents/worker/agent.json").exists());
        assert_eq!(label(&fixture, "tab"), "worker", "{prepare}");
        assert_eq!(journal_count(&fixture), 0, "{prepare}");
    }
}

#[test]
fn a_crash_after_the_journal_blocks_both_names_and_a_rerun_completes() {
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    for agent_name in ["worker", "reviewer"] {
        let error = send(&fixture, agent_name, "blocked").expect_err(agent_name);
        assert!(
            error
                .to_string()
                .contains("rerun `agentctl rename worker reviewer`"),
            "{agent_name}: {error}"
        );
    }
    let error = fixture
        .manager()
        .start(
            "reviewer",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .expect_err("start of the reserved name");
    assert!(error.to_string().contains("incomplete"), "{error}");
    assert!(!registry(&fixture).join("agents/reviewer").exists());
    let error = fixture
        .manager()
        .rename("worker", "other")
        .expect_err("a different rename");
    assert!(error.to_string().contains("rerun exactly"), "{error}");
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(result["herdr_steps"], "done");
    let renamed = record(&fixture, "reviewer");
    assert_eq!(history_names(&renamed), ["worker"]);
    assert_eq!(renamed["pane_id"], "owned");
    assert_eq!(label(&fixture, "tab"), "reviewer");
    assert_eq!(journal_count(&fixture), 0);
}

#[test]
fn a_crash_between_publication_and_the_directory_move_recovers_with_one_history_entry() {
    let fixture = Fixture::new();
    fixture.start(None);
    FAIL_RENAME_DIRECTORY_MOVE.with(|fail_once| fail_once.set(true));
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("injected crash");
    assert!(error.to_string().contains("simulated crash"), "{error}");
    // The renamed content was published inside the old directory, which did not move.
    assert_eq!(record(&fixture, "worker")["name"], "reviewer");
    assert_eq!(journal_count(&fixture), 1);
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(history_names(&record(&fixture, "reviewer")), ["worker"]);
    assert!(!registry(&fixture).join("agents/worker").exists());
}

#[test]
fn invalid_rename_journal_error_masks_the_token_in_its_path() {
    // #2743: a journal named after its token must not print the token when
    // it fails validation.
    let token = "0123456789abcdef0123456789abcdef";
    let path = PathBuf::from(format!("/registry/.renames/{token}.json"));
    let error = RenameJournal::parse(&json!({}), &path).unwrap_err();
    assert!(
        error.to_string().contains("invalid rename journal"),
        "{error}"
    );
    assert!(!error.to_string().contains(token), "{error}");
    assert!(
        error
            .to_string()
            .contains(&crate::subagents::token_marker(token)),
        "{error}"
    );
}

fn alias_document(fixture: &Fixture, old: &str) -> Value {
    agent::read_private_json(&registry(fixture).join(format!("aliases/{old}.json"))).unwrap()
}

#[test]
fn rename_with_alias_keeps_the_old_name_reaching_the_agent() {
    let fixture = Fixture::new();
    fixture.start(None);
    // A prompt queued before the rename survives in the moved queue.
    fixture
        .manager()
        .queue_identified("worker", "queued before the rename", None, None, None)
        .unwrap();
    let result = fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    assert_eq!(result["alias"]["old"], "worker");
    assert_eq!(result["alias"]["new"], "reviewer");
    assert!(result["alias"]["until"].as_f64().unwrap() > unix_seconds());
    let alias = alias_document(&fixture, "worker");
    assert_eq!(alias["schema"], "agentctl-alias/v1");
    assert_eq!(alias["new"], "reviewer");
    assert_eq!(alias["token"], record(&fixture, "reviewer")["token"]);
    // Status, send and the surviving queue all reach the renamed agent by
    // its old name.
    let manager = fixture.manager();
    let status = manager.status("worker").unwrap();
    assert_eq!(status["name"], "reviewer");
    assert_eq!(manager.alias_use().unwrap()["old"], json!("worker"));
    let pending = fixture.manager().pending_prompts("worker").unwrap();
    assert_eq!(pending.len(), 1);
    send(&fixture, "worker", "work under the old name").unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("work under the old name")
    );
    let listed = fixture.manager().alias_list().unwrap();
    assert_eq!(listed[0]["old"], "worker");
    assert_eq!(listed[0]["new"], "reviewer");
}

#[test]
fn only_a_proved_absent_record_directory_is_an_unknown_agent() {
    // #3094 bridge-herdr-path: a bridge startup exits 78 on this type
    // alone, so nothing boot recovery can heal may earn it. Ordinary
    // commands keep the old message and exit code.
    let fixture = Fixture::new();
    fixture.start(None);
    let error = fixture.manager().load("nobody").expect_err("no such agent");
    assert!(matches!(error, AgentError::UnknownAgent(_)), "{error:?}");
    assert_eq!(
        error.to_string(),
        "unknown agent \"nobody\"; use list to inspect the registry"
    );
    assert_eq!(error.exit_code(), 75);

    // A live alias loads its record, so the old name is never unknown.
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    assert_eq!(fixture.manager().load("worker").unwrap().name, "reviewer");

    // A queue left behind has a directory and no record, and a
    // corrupt record has both. Neither is proved absent.
    let queued = agent_directory(&fixture, "queued");
    DirBuilder::new().mode(0o700).create(&queued).unwrap();
    let error = fixture.manager().load("queued").expect_err("no record");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "queue only: {error:?}"
    );
    fs::write(
        agent_directory(&fixture, "reviewer").join("agent.json"),
        b"{",
    )
    .unwrap();
    let error = fixture.manager().load("reviewer").expect_err("corrupt");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "corrupt: {error:?}"
    );
}

#[test]
fn a_dead_alias_is_unknown_only_when_its_target_is_proved_absent() {
    // #3094 bridge-herdr-path: `exists()` answered false for a removed
    // target and for a registry nobody could inspect alike, and the
    // first of those reached a bridge as an ordinary failure that
    // looped at exit 1. The loader now decides both, so the type
    // survives the alias only where absence is proved.
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    let agents = registry(&fixture).join("agents");
    let target = agents.join("reviewer");

    // Sealed first: the alias still reads, and nothing below it can be
    // inspected, so no absence is proved.
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o000)).unwrap();
    let error = fixture.manager().load("worker").expect_err("sealed agents");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "sealed: {error:?}"
    );
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o700)).unwrap();

    // A queue left at the new name is not absent either, for the same
    // reason a direct name is not: a creation in flight looks the same.
    fs::remove_file(target.join("agent.json")).unwrap();
    let error = fixture.manager().load("worker").expect_err("queue only");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "queue only: {error:?}"
    );

    // Removed outright under a registry that lists, the old name is
    // unknown, with the alias remedy and the ordinary exit code.
    fs::remove_dir_all(&target).unwrap();
    let error = fixture.manager().load("worker").expect_err("dead alias");
    assert!(matches!(error, AgentError::UnknownAgent(_)), "{error:?}");
    assert_eq!(error.exit_code(), 75);
    assert_eq!(
        error.to_string(),
        "'worker' is an alias of 'reviewer', but no agent is registered as 'reviewer'; \
         use reviewer once it is registered, or remove the alias with \
         `agentctl alias rm worker`"
    );
}

#[test]
fn an_absent_or_unreadable_registry_parent_is_not_an_unknown_agent() {
    // #3094 bridge-herdr-path: `NotFound` for `agents/worker` also
    // means the registry or `agents/` is what is absent, which is how
    // a mount that is not up yet looks. A bridge that took that for an
    // unknown target would exit 78 and stay stopped after the mount
    // arrived, so only an absent record under a registry that lists
    // earns the type. The same registry proves each step, and the
    // last one shows the record really was absent all along.
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new();
    let registry = fixture.root.join("not-mounted");
    // The loader itself, since `load` refuses an absent registry
    // before it reaches the record.
    let error = read_record_at(&registry, "worker").expect_err("no registry");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "absent registry: {error:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("is not proved")
            && text.contains(&registry.display().to_string())
            && text.contains("mount is not up yet"),
        "{text}"
    );
    assert_eq!(error.exit_code(), 75);

    // The mountpoint boot leaves behind: a private registry with no
    // `agents/` in it at all.
    DirBuilder::new().mode(0o700).create(&registry).unwrap();
    let manager = ManagedAgents::new(&fixture.client, &registry).unwrap();
    let error = manager.load("worker").expect_err("no agents directory");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "absent agents: {error:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("is not proved")
            && text.contains(&registry.join("agents").display().to_string())
            && text.contains("mount is not up yet"),
        "{text}"
    );
    assert_eq!(error.exit_code(), 75);

    // An `agents/` nobody can list proves no more than an absent one,
    // even though its search bit lets the record lookup answer.
    let agents = registry.join("agents");
    DirBuilder::new().mode(0o700).create(&agents).unwrap();
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o100)).unwrap();
    let error = manager.load("worker").expect_err("unreadable agents");
    assert!(
        !matches!(error, AgentError::UnknownAgent(_)),
        "unreadable agents: {error:?}"
    );
    assert!(error.to_string().contains("is not proved"), "{error}");

    // Once that registry lists, the same absent record is unknown.
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o700)).unwrap();
    let error = manager.load("worker").expect_err("readable and empty");
    assert!(matches!(error, AgentError::UnknownAgent(_)), "{error:?}");
}

#[test]
fn an_alias_whose_agent_was_replaced_refuses() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    // The new name is reused by a different generation: the alias must not
    // deliver its predecessor's mail to it.
    let mut replaced = record(&fixture, "reviewer");
    replaced["token"] = json!("a-different-generation");
    write_record(&fixture, "reviewer", &replaced);
    let error = send(&fixture, "worker", "nobody").expect_err("replaced token");
    assert!(
        error.to_string().contains("different generation"),
        "{error}"
    );
    assert!(error.to_string().contains("reviewer"), "{error}");
    // Ordinary, never unknown (#3094 bridge-herdr-path): an agent does
    // hold that name, and naming it directly is the operator's call.
    assert!(!matches!(error, AgentError::UnknownAgent(_)), "{error:?}");
    assert!(registry(&fixture).join("aliases/worker.json").exists());
}

#[test]
fn an_expired_alias_refuses_and_is_pruned() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    let mut alias = alias_document(&fixture, "worker");
    alias["created"] = json!(0.5);
    alias["expires"] = json!(1.0);
    agent::atomic_json(&registry(&fixture).join("aliases/worker.json"), &alias).unwrap();
    let error = fixture
        .manager()
        .status("worker")
        .expect_err("expired alias");
    assert!(error.to_string().contains("expired"), "{error}");
    assert!(error.to_string().contains("reviewer"), "{error}");
    assert!(!matches!(error, AgentError::UnknownAgent(_)), "{error:?}");
    assert!(!registry(&fixture).join("aliases/worker.json").exists());
}

#[test]
fn registering_the_old_name_while_an_alias_lives_refuses() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    let error = fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .expect_err("alias owns the old name");
    assert!(error.to_string().contains("alias of 'reviewer'"), "{error}");
    // Removing the alias frees the name's resolution again.
    let removed = fixture.manager().alias_remove("worker").unwrap();
    assert_eq!(removed["removed"], true);
    let error = send(&fixture, "worker", "nobody").expect_err("alias removed");
    assert!(error.to_string().contains("unknown agent"), "{error}");
}

#[test]
fn a_crash_mid_rename_with_alias_leaves_no_alias_or_a_complete_one() {
    let fixture = Fixture::new();
    fixture.start(None);
    FAIL_RENAME_DIRECTORY_MOVE.with(|fail_once| fail_once.set(true));
    let error = fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .expect_err("injected crash");
    assert!(error.to_string().contains("simulated crash"), "{error}");
    assert_eq!(journal_count(&fixture), 1);
    assert!(!registry(&fixture).join("aliases/worker.json").exists());
    // The journal carries the alias: the plain rerun completes both.
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(result["alias"]["old"], "worker");
    let alias = alias_document(&fixture, "worker");
    assert_eq!(alias["token"], record(&fixture, "reviewer")["token"]);
    send(&fixture, "worker", "after recovery").unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("after recovery")
    );
}

#[test]
fn a_chained_rename_repoints_the_first_alias() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .manager()
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    fixture
        .manager()
        .rename_keep_alias("reviewer", "lead", Some("14d"))
        .unwrap();
    // The first old name followed the agent to its newest name, and the
    // second rename kept its own old name too.
    assert_eq!(alias_document(&fixture, "worker")["new"], "lead");
    assert_eq!(alias_document(&fixture, "reviewer")["new"], "lead");
    let status = fixture.manager().status("worker").unwrap();
    assert_eq!(status["name"], "lead");
    send(&fixture, "worker", "via both renames").unwrap();
    assert_eq!(
        runs(&fixture).last().map(String::as_str),
        Some("via both renames")
    );
}

#[test]
fn rename_without_keep_alias_keeps_the_old_behaviour() {
    let fixture = Fixture::new();
    fixture.start(None);
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert!(result.get("alias").is_none());
    assert!(!registry(&fixture).join("aliases/worker.json").exists());
    let error = send(&fixture, "worker", "nobody").expect_err("old name is gone");
    assert!(error.to_string().contains("unknown agent"), "{error}");
}

#[test]
fn rename_recovery_after_the_harness_exits_finishes_the_registry_only() {
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), 999);
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert!(
        result["herdr_steps"]
            .as_str()
            .unwrap()
            .starts_with("skipped-recipient-changed"),
        "{result}"
    );
    assert_eq!(journal_count(&fixture), 0);
    assert!(registry(&fixture).join("agents/reviewer").exists());
    assert!(!registry(&fixture).join("agents/worker").exists());
}

#[test]
fn an_existing_duplicate_claim_refuses_input() {
    let fixture = Fixture::new();
    fixture.start(None);
    write_claiming_record(&fixture, "other");
    let error = send(&fixture, "worker", "must not reach a shared pane").expect_err("claimed");
    assert_eq!(error.outcome(), Some(agent::QueueOutcome::Pending));
    assert!(error.to_string().contains("also claims pane"), "{error}");
}

#[test]
fn an_unreadable_record_refuses_input_conservatively() {
    let fixture = Fixture::new();
    fixture.start(None);
    let broken = registry(&fixture).join("agents/broken");
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join("agent.json"), "{").unwrap();
    let error = send(&fixture, "worker", "held until readable").expect_err("unreadable");
    assert_eq!(error.outcome(), Some(agent::QueueOutcome::Pending));
    assert!(
        error
            .to_string()
            .contains("cannot prove that pane ownership is unique"),
        "{error}"
    );
}

#[test]
fn rename_refuses_at_the_history_limit() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut document = record(&fixture, "worker");
    document["name_history"] = Value::Array(
        (0..256)
            .map(|index| json!({"name": "earlier", "renamed_at": 1.0, "journal_id": format!("{index:032x}")}))
            .collect(),
    );
    write_record(&fixture, "worker", &document);
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("history full");
    assert!(
        error.to_string().contains("the most a record keeps"),
        "{error}"
    );
    assert!(registry(&fixture).join("agents/worker").exists());
}

#[test]
fn rename_recovery_with_the_pane_gone_finishes_the_registry_only() {
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "owned");
    let result = fixture.manager().rename("worker", "reviewer").unwrap();
    assert_eq!(result["herdr_steps"], "skipped-pane-missing");
    assert!(registry(&fixture).join("agents/reviewer").exists());
    assert!(!registry(&fixture).join("agents/worker").exists());
    assert_eq!(journal_count(&fixture), 0);
}

#[test]
fn rename_recovery_refuses_when_both_directories_exist() {
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    DirBuilder::new()
        .mode(0o700)
        .create(registry(&fixture).join("agents/reviewer"))
        .unwrap();
    let error = fixture
        .manager()
        .rename("worker", "reviewer")
        .expect_err("both directories");
    assert!(
        error.to_string().contains("both agent directories"),
        "{error}"
    );
}

#[test]
fn an_adopted_rename_changes_only_the_registry_alias() {
    let fixture = Fixture::new();
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "human-chosen".to_owned());
    fixture.adopt();
    let result = fixture.manager().rename("foreign", "renamed").unwrap();
    assert_eq!(result["herdr_steps"], "done");
    assert_eq!(label(&fixture, "tab"), "human-chosen");
    assert_eq!(record(&fixture, "renamed")["adapter"], "herdr-foreign");
    assert!(fixture.client.agent_names().unwrap().is_empty());
}

// Doctor.

#[test]
fn doctor_reports_drift_read_only_and_repairs_only_presentation() {
    let fixture = Fixture::new();
    fixture.start(None);
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["clean"], true, "{report}");
    assert!(fixes(&report, "worker").is_empty(), "{report}");
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "retitled-by-hand".to_owned());
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["clean"], false);
    assert_eq!(findings(&report, "worker"), ["label-mismatch"]);
    assert_eq!(
        fixes(&report, "worker")[0]["command"],
        format!(
            "agentctl --registry={} --herdr-bin=herdr --term-backend=herdr doctor --repair-labels",
            registry(&fixture).display()
        ),
        "{report}"
    );
    assert_eq!(
        label(&fixture, "tab"),
        "retitled-by-hand",
        "read-only by default"
    );
    let repaired = fixture.manager().doctor(true).unwrap();
    assert_eq!(repaired["records"][0]["repaired"], true, "{repaired}");
    // A row this run already repaired prints no command back.
    assert_eq!(fixes(&repaired, "worker")[0]["command"], Value::Null);
    assert!(fixes(&repaired, "worker")[0]["note"]
        .as_str()
        .unwrap()
        .contains("already repaired"));
    assert_eq!(repaired["clean"], true);
    assert_eq!(label(&fixture, "tab"), "worker");

    // Repair is refused while another anchor fails.
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "retitled-by-hand".to_owned());
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), 999);
    let report = fixture.manager().doctor(true).unwrap();
    let mut found = findings(&report, "worker");
    found.sort();
    assert_eq!(found, ["harness-replaced", "label-mismatch"]);
    assert!(report["records"][0].get("repaired").is_none(), "{report}");
    assert_eq!(label(&fixture, "tab"), "retitled-by-hand");
    // The repair wouldn't act, and the replaced harness earns no
    // anchor --replace, so neither finding prints a command.
    assert!(
        fixes(&report, "worker")
            .iter()
            .all(|fix| fix["command"] == Value::Null),
        "{report}"
    );
}

#[test]
fn doctor_withholds_every_command_while_the_rename_journals_cant_be_read() {
    // #3354 review: an unreadable journal directory used to read
    // as an empty one, so the repair claimed no rename was standing
    // and this run would even have made it.
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "retitled-by-hand".to_owned());
    let renames = registry(&fixture).join(".renames");
    if !renames.exists() {
        DirBuilder::new().mode(0o700).create(&renames).unwrap();
    }
    fs::write(renames.join("not-a-journal.txt"), "standing rename?\n").unwrap();

    let report = fixture.manager().doctor(true).unwrap();
    assert_eq!(
        report["registry"][0]["finding"], "rename-journal-unreadable",
        "{report}"
    );
    assert_eq!(findings(&report, "worker"), ["label-mismatch"]);
    assert!(
        report["records"][0].get("repaired").is_none(),
        "the repair ran without knowing whether a rename stands: {report}"
    );
    assert_eq!(label(&fixture, "tab"), "retitled-by-hand");
    assert_eq!(fixes(&report, "worker")[0]["command"], Value::Null);
    assert!(
        fixes(&report, "worker")[0]["note"]
            .as_str()
            .unwrap()
            .contains("couldn't read the rename journals"),
        "{report}"
    );
}

#[test]
fn status_and_doctor_name_an_orphaned_harness_with_its_remedy() {
    // #1603, as in the Python edition: the client proof scripts the
    // leaderless group; status and doctor name the same row.
    let fixture = Fixture::new();
    fixture.start(None);
    let worker = record(&fixture, "worker");
    let pane = worker["pane_id"].as_str().unwrap().to_owned();
    assert!(
        fixture
            .manager()
            .status("worker")
            .unwrap()
            .get("orphaned_harness")
            .is_none(),
        "a live foreground harness is never orphaned"
    );
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(pane.clone());
    fixture
        .client
        .orphaned_harness
        .lock()
        .unwrap()
        .insert(pane, vec![302, 303]);
    let expected = json!({
        "pids": [302, 303],
        "pinned_pid": worker["harness_identity"]["pid"],
        "problem": "the pinned harness process is gone and its process \
                    group still holds a live same-kind process in the \
                    pane shell's session, outside the foreground",
        "remedy": "stop process(es) 302, 303 first, then `agentctl revive \
                   worker`; do not revive while the orphaned process \
                   group lives",
    });
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["clean"], false, "{report}");
    assert!(
        findings(&report, "worker").contains(&"harness-orphaned".to_owned()),
        "{report}"
    );
    assert_eq!(report["records"][0]["orphaned_harness"], expected);
    assert_eq!(
        fixture.manager().status("worker").unwrap()["orphaned_harness"],
        expected
    );
}

/// #1683: two registries recording one terminal (a chat bridge's
/// coordinator and the project's) is named by doctor, as a warning the
/// pairing is deliberate, so the report stays clean.
#[test]
fn doctor_names_a_terminal_shared_with_another_registry() {
    let fixture = Fixture::new();
    fixture.start(None);
    let worker = record(&fixture, "worker");
    let pane_id = worker["pane_id"].as_str().unwrap().to_owned();
    let terminal_id = worker["terminal_id"].as_str().unwrap().to_owned();

    // The bridge-shaped sibling: another registry whose agent record
    // names the same pane and terminal.
    let other = fixture.root.join("bridge-registry");
    let other_agent = other.join("agents").join("bridge-coordinator");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&other_agent)
        .unwrap();
    agent::atomic_json(
        &other_agent.join("agent.json"),
        &json!({
            "name": "bridge-coordinator",
            "pane_id": pane_id,
            "terminal_id": terminal_id,
        }),
    )
    .unwrap();
    agent::atomic_json(
        &registry(&fixture).join("restore.json"),
        &json!({
            "schema": "agentctl-restore/v1",
            "also_registered": [
                {"registry": other.to_string_lossy(), "name": "bridge-coordinator"}
            ],
        }),
    )
    .unwrap();

    let report = fixture.manager().doctor(false).unwrap();
    assert!(
        findings(&report, "worker").contains(&"terminal-shared-across-registries".to_owned()),
        "{report}"
    );
    let shared = report["shared_terminals"].as_array().unwrap();
    assert_eq!(shared.len(), 1, "{report}");
    assert_eq!(shared[0]["agent"], "worker");
    assert_eq!(shared[0]["other_agent"], "bridge-coordinator");
    assert_eq!(shared[0]["command"], Value::Null);
    assert!(shared[0]["note"]
        .as_str()
        .unwrap()
        .contains("reported rather than a fault"));
    assert_eq!(report["clean"], true, "reported, not a fault: {report}");

    let status = fixture.manager().status("worker").unwrap();
    let shared = status["shared_terminals"].as_array().unwrap();
    assert_eq!(shared.len(), 1, "{status}");
    assert_eq!(shared[0]["other_agent"], "bridge-coordinator");
    // A single agent's status doesn't move: no fix fields there.
    assert!(shared[0].get("command").is_none(), "{status}");
    assert!(shared[0].get("note").is_none(), "{status}");
}

#[test]
fn doctor_finds_missing_panes_legacy_records_and_unmanaged_tabs() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut legacy = record(&fixture, "worker");
    let object = legacy.as_object_mut().unwrap();
    for key in ["terminal_id", "harness_identity", "name_history"] {
        object.remove(key);
    }
    legacy["name"] = json!("legacy");
    legacy["token"] = json!("legacy-generation");
    legacy["pane_id"] = json!("legacy-pane");
    legacy["tab_id"] = json!("legacy-tab");
    legacy["session_agent"] = Value::Null;
    legacy["session_value"] = Value::Null;
    write_record(&fixture, "legacy", &legacy);
    {
        let mut panes = fixture.client.panes.lock().unwrap();
        panes.retain(|pane| pane.pane_id != "owned");
        for (pane, tab) in [("legacy-pane", "legacy-tab"), ("hand-pane", "hand-tab")] {
            panes.push(Pane {
                pane_id: pane.to_owned(),
                tab_id: tab.to_owned(),
                workspace_id: "workspace".to_owned(),
            });
        }
    }
    {
        let mut labels = fixture.client.labels.lock().unwrap();
        labels.insert("legacy-tab".to_owned(), "legacy".to_owned());
        labels.insert("hand-tab".to_owned(), "hand-made".to_owned());
    }
    fixture
        .client
        .herdr_names
        .lock()
        .unwrap()
        .insert("legacy".to_owned(), "legacy-pane".to_owned());
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(findings(&report, "worker"), ["pane-missing"], "{report}");
    assert_eq!(findings(&report, "legacy"), ["unanchored"], "{report}");
    let unmanaged = report["workspace"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["tab_id"] == "hand-tab")
        .unwrap();
    assert_eq!(unmanaged["finding"], "unmanaged-tab");
    assert_eq!(unmanaged["label"], "hand-made");
    assert_eq!(unmanaged["command"], Value::Null);
    assert!(unmanaged["note"]
        .as_str()
        .unwrap()
        .contains("reported rather than a fault"));
    // The missing pane earns an exact revive and the unanchored
    // legacy record an exact anchor, globals pinned before adv.
    assert_eq!(
        fixes(&report, "worker")[0]["command"],
        format!(
            "agentctl --registry={} --herdr-bin=herdr --term-backend=herdr revive worker",
            registry(&fixture).display()
        ),
        "{report}"
    );
    assert_eq!(
        fixes(&report, "legacy")[0]["command"],
        format!(
            "agentctl --registry={} --herdr-bin=herdr --term-backend=herdr adv session anchor legacy",
            registry(&fixture).display()
        ),
        "{report}"
    );
    assert_eq!(report["clean"], false);
}

#[test]
fn doctor_reports_duplicate_claims() {
    let fixture = Fixture::new();
    fixture.start(None);
    write_claiming_record(&fixture, "other");
    let report = fixture.manager().doctor(false).unwrap();
    assert!(findings(&report, "worker").contains(&"duplicate-claim".to_owned()));
    assert!(findings(&report, "other").contains(&"duplicate-claim".to_owned()));
}

#[test]
fn doctor_reports_an_incomplete_rename() {
    let fixture = Fixture::new();
    fixture.start(None);
    crash_rename(&fixture);
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(
        report["journals"],
        json!([{"old": "worker", "new": "reviewer"}])
    );
    assert!(findings(&report, "worker").contains(&"rename-incomplete".to_owned()));
    assert_eq!(report["clean"], false);
}

#[test]
fn doctor_reports_closed_workspaces_and_panes_per_record() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    let mut stale = record(&fixture, "worker");
    stale["name"] = json!("stale");
    stale["token"] = json!("stale-generation");
    stale["workspace_id"] = json!("wP"); // a workspace Herdr has since closed
    stale["pane_id"] = json!("wP:p1");
    stale["terminal_id"] = Value::Null;
    write_record(&fixture, "stale", &stale);
    // `peer` is still in the pane list but closes before its own lookup.
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .extend(["wP".to_owned(), "peer".to_owned()]);
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(findings(&report, "stale"), ["workspace-missing"]);
    assert_eq!(findings(&report, "bystander"), ["pane-missing"]);
    assert!(findings(&report, "worker").is_empty(), "{report}");
    assert_eq!(report["clean"], false);
    // Any other failure is an outage, not a finding: doctor still refuses to guess.
    fixture.client.herdr_closed.lock().unwrap().clear();
    fixture
        .client
        .fail_pane_info_once
        .store(true, Ordering::SeqCst);
    let error = fixture.manager().doctor(false).expect_err("outage");
    assert!(error.to_string().contains("pane query failed"), "{error}");
}

// Shared on-disk formats.

#[test]
fn record_identity_fields_validate_like_the_python_edition() {
    let fixture = Fixture::new();
    fixture.start(None);
    let base = record(&fixture, "worker");
    let mut python = base.clone();
    python["name_history"] = json!([{
        "name": "older",
        "renamed_at": 1_760_000_000.5,
        "journal_id": "0123456789abcdef0123456789abcdef",
    }]);
    write_record(&fixture, "worker", &python);
    let loaded = fixture.manager().get("worker").unwrap();
    assert_eq!(loaded["name_history"], python["name_history"]);
    let entry = |name: Value, renamed_at: Value, journal_id: Value| json!({"name": name, "renamed_at": renamed_at, "journal_id": journal_id});
    let good_id = json!("0123456789abcdef0123456789abcdef");
    let invalid: Vec<(&str, Value)> = vec![
        ("name_history", Value::Null),
        ("name_history", json!({})),
        (
            "name_history",
            json!([entry(
                json!("older"),
                json!(1.0),
                json!("0123456789ABCDEF0123456789ABCDEF")
            )]),
        ),
        (
            "name_history",
            json!([
                entry(json!("older"), json!(1.0), good_id.clone()),
                entry(json!("oldest"), json!(2.0), good_id.clone())
            ]),
        ),
        (
            "name_history",
            json!([entry(json!("Older"), json!(1.0), good_id.clone())]),
        ),
        (
            "name_history",
            json!([entry(json!("older"), json!("soon"), good_id.clone())]),
        ),
        ("terminal_id", json!("")),
        ("terminal_id", json!("t".repeat(129))),
        ("terminal_id", json!(7)),
        ("harness_identity", json!({"pid": 1})),
    ];
    for (key, value) in invalid {
        let mut document = base.clone();
        document[key] = value.clone();
        write_record(&fixture, "worker", &document);
        let error = fixture
            .manager()
            .get("worker")
            .expect_err(&format!("{key} = {value}"));
        assert!(error.to_string().contains("invalid"), "{key}: {error}");
    }
}

#[test]
fn rename_journals_validate_like_the_python_edition() {
    let path = Path::new("/registry/.renames/123-4.json");
    let valid = json!({
        "schema": "agentctl-rename/v1",
        "token": "123-4",
        "old": "worker",
        "new": "reviewer",
        "adapter": "herdr",
        "pane_id": "w1:p1",
        "tab_id": "w1:t1",
        "terminal_id": null,
        "workspace_id": "w1",
        "journal_id": "0123456789abcdef0123456789abcdef",
        "started_at": 1_760_000_000.25,
    });
    let journal = RenameJournal::parse(&valid, path).unwrap();
    assert_eq!(journal.document(), valid);
    // The binding keys (#2818 agentctl-rename-binding-guard) are
    // optional on the same terms: a journal without them parses with
    // no action, a journal with them round-trips, and a plain
    // rename's document carries neither key.
    assert_eq!(journal.bindings_action, None);
    assert!(journal.document().get("bindings_action").is_none());
    let mut with_bindings = valid.clone();
    with_bindings["bindings_action"] = json!("move");
    with_bindings["binding_bridges"] = json!(["/registry/bridges/bridge-1"]);
    with_bindings["bindings_unchecked"] = json!(["/registry/bridges/stray"]);
    let parsed = RenameJournal::parse(&with_bindings, path).unwrap();
    assert_eq!(parsed.bindings_action.as_deref(), Some("move"));
    assert_eq!(parsed.binding_bridges, ["/registry/bridges/bridge-1"]);
    assert_eq!(parsed.document(), with_bindings);
    let mut bad_action = valid.clone();
    bad_action["bindings_action"] = json!("keep");
    assert!(RenameJournal::parse(&bad_action, path).is_err());
    // A key a newer agentctl added is ignored (#813): the journal is read, and finishing it
    // uses the fields this build knows.
    let mut newer = valid.clone();
    newer["future_field"] = json!({"also": "rename this"});
    assert_eq!(RenameJournal::parse(&newer, path).unwrap(), journal);
    // A Muse pane renames by its tab label (#3137), in both editions,
    // so its journal is a journal either one may have to finish. A
    // relayed pane still can't rename, which is the mutation below.
    let mut pane = valid.clone();
    pane["adapter"] = json!("herdr-pane");
    assert_eq!(RenameJournal::parse(&pane, path).unwrap().document(), pane);
    let mutations: Vec<(&str, Option<Value>)> = vec![
        ("terminal_id", None),
        ("schema", Some(json!("agentctl-rename/v2"))),
        ("token", Some(json!("other-token"))),
        ("new", Some(json!("worker"))),
        ("old", Some(json!("Worker"))),
        ("adapter", Some(json!("herdr-relay"))),
        ("pane_id", Some(json!(""))),
        ("tab_id", Some(Value::Null)),
        ("terminal_id", Some(json!(5))),
        ("workspace_id", Some(json!(false))),
        ("journal_id", Some(json!("0123"))),
        ("started_at", Some(json!(true))),
        ("started_at", Some(json!("now"))),
    ];
    for (key, value) in mutations {
        let mut document = valid.clone();
        match value {
            Some(value) => document[key] = value,
            None => {
                document.as_object_mut().unwrap().remove(key);
            }
        }
        assert!(
            RenameJournal::parse(&document, path).is_err(),
            "{key} mutation accepted"
        );
    }
}

#[test]
fn the_countermand_stops_when_the_occupant_changes_after_the_interrupt() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    fixture
        .client
        .replace_harness_after_esc
        .store(true, Ordering::SeqCst);
    let error =
        send(&fixture, "worker", "work meant for the worker agent").expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(error.to_string().contains("note not sent"), "{error}");
    assert!(!runs(&fixture).contains(&MISROUTE_NOTE.to_owned()));
    let entries = misroutes(&fixture, "worker");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["interrupted"], true);
    assert_eq!(entries[0]["note_sent"], false);
    assert_eq!(
        failed_documents(&fixture, "worker")[0]["probable_misroute"],
        true
    );
}

fn add_bystander(fixture: &Fixture) {
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("peer"));
    let mut other = record(fixture, "worker");
    other["name"] = json!("bystander");
    other["token"] = json!("bystander-generation");
    other["pane_id"] = json!("peer");
    other["terminal_id"] = json!("term-peer");
    write_record(fixture, "bystander", &other);
}

const LONG: &str = "a long enough instruction for the worker only";

/// `text` as a harness draws typed input: a user turn after its input marker.
fn typed(text: &str) -> String {
    format!("❯ {text}")
}

/// A long `text` as a harness draws it in a user turn: first row after the marker,
/// the rest indented under it.
fn typed_long(text: &str) -> String {
    format!("❯ {}", text.replace('\n', "\n  "))
}

/// Two long briefs by one sender to one target, redacted from the queue records of
/// #1427 agentctl-misroute-false-positive: the same sender header, the same closing
/// boilerplate, different work in between. A fingerprint taken from the opening and
/// the ending alone cannot tell them apart.
const BRIEF_OLD: &str = "[from sender-a via agentctl · reply: agentctl send sender-a]\n\
sender-a -> target-a: REVIEW REQUEST, redacted set r9\n\
Inputs (redacted):\n\
- ALPHA-01 contents hash one\n\
- ALPHA-02 contents hash two\n\
- ALPHA-03 contents hash three\n\
- ALPHA-04 contents hash four\n\
- ALPHA-05 contents hash five\n\
- ALPHA-06 contents hash six\n\
- ALPHA-07 contents hash seven\n\
- ALPHA-08 contents hash eight\n\
Rules:\n\
- Build nothing.\n\
Write your review to a NEW file and then send its hash and the verdict.\n\
> GOALPOST-MOVING REVIEW RULE\n\
> Adversarial reviewers must look explicitly for goalpost moving. We are extremely skeptical of any goalpost moving. YOU DO NOT CLEAR THE BAR BY SIMPLY LOWERING THE BAR.\n\
> - weakening an assertion so a test passes\n\
> - deleting a check rather than satisfying it.";

const BRIEF_NEW: &str = "[from sender-a via agentctl · reply: agentctl send sender-a]\n\
sender-a -> target-a: REVIEW REQUEST, redacted set v14\n\
Inputs (redacted):\n\
- BETA-01 contents hash one\n\
- BETA-02 contents hash two\n\
- BETA-03 contents hash three\n\
- BETA-04 contents hash four\n\
- BETA-05 contents hash five\n\
- BETA-06 contents hash six\n\
- BETA-07 contents hash seven\n\
- BETA-08 contents hash eight\n\
Rules:\n\
- Build nothing.\n\
Write your review to a NEW file and then send its hash and the verdict.\n\
> GOALPOST-MOVING REVIEW RULE\n\
> Adversarial reviewers must look explicitly for goalpost moving. We are extremely skeptical of any goalpost moving. YOU DO NOT CLEAR THE BAR BY SIMPLY LOWERING THE BAR.\n\
> - weakening an assertion so a test passes\n\
> - deleting a check rather than satisfying it.";

#[test]
fn a_note_that_never_shows_in_the_wrong_pane_is_not_a_recovery() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
    TEST_READBACK.with(|limit| limit.set(Some(Duration::ZERO)));
    let fixture = Fixture::new();
    fixture.start(None);
    fixture.client.drop_note.store(true, Ordering::SeqCst);
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("recipient is unproven"),
        "{error}"
    );
    let entries = misroutes(&fixture, "worker");
    assert_eq!(entries[0]["note_sent"], true);
    assert_eq!(entries[0]["note_confirmed"], false);
}

#[test]
fn a_countermand_note_staged_in_a_muse_editor_is_not_a_recovery() {
    // #1596 review: Muse has no Claude/Codex composer recogniser in the
    // target read-back, so the whole screen counted a note still staged in
    // its editor as freshly shown and reported the misroute recovered. The
    // note counts only by Muse's own editor proofs: a new exact user turn
    // above the editor, or its queued input, never the editor itself.
    let divider = "─".repeat(100);
    let muse_screen = |above: &[String], editor: &str| {
        let mut screen = above.to_vec();
        screen.extend([
            divider.clone(),
            if editor.is_empty() {
                "❯".to_owned()
            } else {
                format!("❯ {editor}")
            },
            divider.clone(),
            "model · xhigh · /work/project · YOLO".to_owned(),
        ]);
        screen
    };
    let cases = [
        (
            "staged",
            muse_screen(&[typed(LONG), "◆ Working".to_owned()], MISROUTE_NOTE),
            false,
        ),
        (
            "turn",
            muse_screen(
                &[
                    typed(LONG),
                    "◆ Interrupted".to_owned(),
                    typed(MISROUTE_NOTE),
                    "◆ Working".to_owned(),
                ],
                "",
            ),
            true,
        ),
        (
            "queued",
            muse_screen(
                &[
                    typed(LONG),
                    "◆ Queued input · ↑ to edit".to_owned(),
                    format!("└ {MISROUTE_NOTE}"),
                ],
                "",
            ),
            true,
        ),
    ];
    for (label, screen, recovered) in cases {
        TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
        TEST_READBACK.with(|limit| limit.set(Some(Duration::ZERO)));
        let owned = format!("owned-1596-muse-note-{label}");
        let peer = format!("peer-1596-muse-note-{label}");
        let fixture = Fixture::new();
        fixture.use_pane(&owned);
        fixture.start(None);
        fixture.client.panes.lock().unwrap().push(Fake::pane(&peer));
        let mut other = record(&fixture, "worker");
        other["name"] = json!("bystander");
        other["token"] = json!("bystander-generation");
        other["pane_id"] = json!(peer);
        other["terminal_id"] = json!(format!("term-{peer}"));
        write_record(&fixture, "bystander", &other);
        fixture
            .client
            .launches
            .lock()
            .unwrap()
            .insert(peer.clone(), ("muse".to_owned(), Vec::new()));
        fixture
            .client
            .redirect_once
            .lock()
            .unwrap()
            .insert(owned, peer);
        *fixture.client.note_scrollback.lock().unwrap() = Some(screen);
        let outcome = send(&fixture, "worker", LONG);
        let entries = misroutes(&fixture, "worker");
        assert_eq!(entries.len(), 1, "{label}: {entries:?}");
        assert_eq!(entries[0]["note_sent"], true, "{label}");
        assert_eq!(entries[0]["note_confirmed"], recovered, "{label}");
        let prompts = runs(&fixture)
            .iter()
            .filter(|text| text.as_str() == LONG)
            .count();
        if recovered {
            outcome.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert!(failed_documents(&fixture, "worker").is_empty(), "{label}");
            assert_eq!(prompts, 2, "{label}: the recovered prompt is retried once");
        } else {
            let error = outcome.expect_err("quarantined");
            assert_eq!(
                error.outcome(),
                Some(agent::QueueOutcome::PossiblySubmitted),
                "{label}: {error}"
            );
            assert!(
                error.to_string().contains("recipient is unproven"),
                "{label}: {error}"
            );
            assert_eq!(prompts, 1, "{label}: never retried on a staged note");
            let failed = failed_documents(&fixture, "worker");
            assert_eq!(failed.len(), 1, "{label}");
            assert_eq!(failed[0]["probable_misroute"], true, "{label}");
        }
    }
}

#[test]
fn a_countermand_needs_the_wrong_panes_input_lock() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(true)));
    TEST_COUNTERMAND_LOCK.with(|limit| limit.set(Some(Duration::from_millis(50))));
    TEST_READBACK.with(|limit| limit.set(Some(Duration::ZERO)));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .redirect_once
        .lock()
        .unwrap()
        .insert("owned".to_owned(), "peer".to_owned());
    let held = agent::lock_target("peer", "another sender").unwrap();
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    drop(held);
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("held by another sender"),
        "{error}"
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_peer_window_moving_past_an_old_match_does_not_block_a_prompt_the_target_shows() {
    // #704 misroute-shared-text: the peer's old copy is uncertain, but one paste lands in one
    // pane and the target newly shows this one where typed input lands, so it was delivered.
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture.client.scrollback.lock().unwrap().insert(
        "peer".to_owned(),
        vec![typed(LONG), "output after the old match".to_owned()],
    );
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "peer".to_owned(),
        vec!["output after the old match".to_owned(), typed(LONG)],
    ));
    send(&fixture, "worker", LONG).expect("attributed to the target that shows it");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    assert!(!runs(&fixture).contains(&MISROUTE_NOTE.to_owned()));
}

#[test]
fn a_prompt_the_target_never_shows_with_only_an_uncertain_peer_is_unproven_not_a_misroute() {
    // #2875 agentctl-misroute-quarantine-busy-target: the same text sent to the peer earlier (a
    // copy to several agents) is still on the peer's screen, and the busy target has not drawn
    // this prompt. No pane NEWLY shows it, so nothing says it went astray: it is filed unproven,
    // not as a PROBABLE MISROUTE, and the filing says it reached the target pane. (Before, the
    // uncertain peer made it "cannot be attributed", and its sender heard only that it "may
    // have been delivered".)
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed(LONG)]);
    let error = send(&fixture, "worker", LONG).expect_err("unproven");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    let message = error.to_string();
    assert!(message.contains("delivery is unproven"), "{message}");
    assert!(!message.contains("cannot be attributed"), "{message}");
    assert!(
        message.contains("held the same text before this send"),
        "{message}"
    );
    let failed = failed_documents(&fixture, "worker");
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].get("probable_misroute").is_none(),
        "{}",
        failed[0]
    );
    assert_eq!(failed[0]["reached_pane"], "yes", "{}", failed[0]);
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_vanished_peer_does_not_downgrade_a_delivery_the_target_proves() {
    // #2875: the peer pane vanishes between the paste and the read-back (Herdr reports
    // pane_not_found). A vanished pane cannot hold this paste, and the target shows it
    // where typed input lands: delivered, never quarantined for the peer's absence.
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed(LONG)]);
    *fixture.client.close_after_effect.lock().unwrap() = Some("peer".to_owned());
    send(&fixture, "worker", LONG).expect("attributed to the target despite the vanished peer");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn an_unreadable_peer_does_not_override_typed_proof_in_the_target() {
    // #2875: the peer stays unreadable past the read-back deadline, but the target
    // shows the prompt where typed input lands: typed proof is judged first and the
    // unreadable peer cannot downgrade it.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.fail_scrollback_after_effect.lock().unwrap() =
        Some(("peer".to_owned(), usize::MAX));
    send(&fixture, "worker", LONG).expect("typed proof stands over the unreadable peer");
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn an_unreadable_peer_downgrades_a_weak_sighting_to_unproven_not_a_misroute() {
    // #2875: the target shows the words only in a tool's output (weak evidence) and
    // the peer cannot be read: unproven, never a misroute — an unreadable peer
    // creates nothing.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    *fixture.client.fail_scrollback_after_effect.lock().unwrap() =
        Some(("peer".to_owned(), usize::MAX));
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "owned".to_owned(),
        vec![
            "● Bash(herdr pane read w1:p2)".to_owned(),
            format!("  ⎿  {LONG}"),
        ],
    ));
    let error = send(&fixture, "worker", LONG).expect_err("unproven, not attributed");
    let message = error.to_string();
    assert!(message.contains("delivery is unproven"), "{message}");
    assert!(message.contains("could not be read"), "{message}");
    assert!(!message.contains("cannot be attributed"), "{message}");
    let failed = failed_documents(&fixture, "worker");
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].get("probable_misroute").is_none(),
        "{}",
        failed[0]
    );
}

#[test]
fn a_target_showing_the_prompt_only_in_tool_output_does_not_outweigh_a_peer() {
    // #704 misroute-shared-text: the target's evidence must be where typed input lands. Words
    // in a tool's output (a coordinator reading another pane) prove nothing about this paste.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed(LONG)]);
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "owned".to_owned(),
        vec![
            "● Bash(herdr pane read w1:p2)".to_owned(),
            format!("  ⎿  {LONG}"),
        ],
    ));
    let error = send(&fixture, "worker", LONG).expect_err("not attributed");
    // Not delivered on tool output, and not a misroute either: no pane newly shows it (#2875).
    let message = error.to_string();
    assert!(message.contains("delivery is unproven"), "{message}");
    assert!(failed_documents(&fixture, "worker")[0]
        .get("probable_misroute")
        .is_none());
}

#[test]
fn a_peer_holding_a_different_prompt_with_the_same_ending_is_no_misroute() {
    // Every chat-bridge prompt ends in the same reply boilerplate. A peer that ever
    // received a bridge prompt of its own therefore matches the tail of this one, and
    // matching the tail alone quarantined the target's first prompt as unattributable
    // though the target showed it. The peer's prompt differs at its head, so it counts
    // as absent and the send is attributed to the target.
    const MINE: &str = "bridge prompt for request alpha with its own reply id, print that \
reply between the two lines at the end of your turn instead.";
    const THEIRS: &str = "bridge prompt for request omega with its own reply id, print that \
reply between the two lines at the end of your turn instead.";
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed(THEIRS)]);
    send(&fixture, "worker", MINE).expect("attributed to the target");
    assert!(runs(&fixture).contains(&MINE.to_owned()));
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_full_peer_window_with_an_old_match_does_not_block_a_prompt_the_target_shows() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    let mut lines: Vec<String> = (0..SCROLLBACK_LINES - 1)
        .map(|index| format!("line {index}"))
        .collect();
    lines.push(typed(LONG));
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), lines);
    send(&fixture, "worker", LONG).expect("attributed to the target that shows it");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_peer_that_changed_after_an_old_match_does_not_block_a_prompt_the_target_shows() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture.client.scrollback.lock().unwrap().insert(
        "peer".to_owned(),
        vec![typed(LONG), "output after the old match".to_owned()],
    );
    // The peer kept printing: same count, changed window, so the old copy proves nothing.
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "peer".to_owned(),
        vec![
            typed(LONG),
            "output after the old match".to_owned(),
            "more output".to_owned(),
        ],
    ));
    send(&fixture, "worker", LONG).expect("attributed to the target that shows it");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn confirmation_with_a_replaced_harness_is_quarantined() {
    // Herdr confirms the working state, but by then another program holds the pane.
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .replace_harness_on_wait
        .store(true, Ordering::SeqCst);
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(error.to_string().contains("did not confirm"), "{error}");
    assert_eq!(failed_documents(&fixture, "worker").len(), 1);
}

#[test]
fn by_default_a_pane_swap_is_quarantined_and_nothing_is_typed() {
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(false)));
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .replace_harness_before_effect
        .store(true, Ordering::SeqCst);
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("nothing typed into any pane"),
        "{error}"
    );
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    assert!(!runs(&fixture).contains(&MISROUTE_NOTE.to_owned()));
    let entries = misroutes(&fixture, "worker");
    assert_eq!(entries[0]["interrupted"], false);
    assert!(entries[0]["skipped"]
        .as_str()
        .unwrap()
        .contains("countermand is off"));
}

#[test]
fn a_prompt_the_target_never_shows_is_quarantined_as_unproven() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .redirect_once
        .lock()
        .unwrap()
        .insert("owned".to_owned(), "void".to_owned());
    TEST_READBACK.with(|limit| limit.set(Some(Duration::ZERO)));
    let error = send(&fixture, "worker", LONG).expect_err("unproven");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("delivery is unproven"),
        "{error}"
    );
}

#[test]
fn the_prompt_printed_in_another_agents_tool_output_is_no_misroute() {
    // Another agent read this target's screen and its command output now shows the prompt, as
    // when a coordinator greps a worker's pane. Typed input lands only in a composer or a user
    // turn, so those words are no evidence that the prompt went there: the target shows it, and
    // it is delivered.
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "peer".to_owned(),
        vec![
            "● Bash(herdr pane read w1:p1 | grep instruction)".to_owned(),
            format!("  ⎿  {LONG}"),
            format!("{LONG} (quoted at the left edge)"),
        ],
    ));
    send(&fixture, "worker", LONG).expect("delivered");
    assert!(!runs(&fixture).contains(&MISROUTE_NOTE.to_owned()));
}

#[test]
fn a_prompt_new_in_target_and_peer_is_attributed_to_the_target() {
    // #704 misroute-shared-text: the same text sent to the peer at the same time (a
    // broadcast) shows newly there too; one paste lands in one pane, and the target shows
    // this one where typed input lands, so it is delivered, with no note anywhere.
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.scrollback_on_effect.lock().unwrap() =
        Some(("peer".to_owned(), vec![typed(LONG)]));
    send(&fixture, "worker", LONG).expect("attributed to the target");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    assert!(!runs(&fixture).contains(&MISROUTE_NOTE.to_owned()));
}

#[test]
fn a_new_long_brief_is_attributed_when_peers_hold_an_earlier_brief_by_the_same_sender() {
    // #1427 agentctl-misroute-false-positive, case B in fingerprint form: the target and a
    // peer already hold an earlier brief by this sender, opening and closing alike. The
    // new brief's shared ending alone raises no count anywhere; only its middle tells it
    // from the old one, in the target that now shows it.
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed_long(BRIEF_OLD)]);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("owned".to_owned(), vec![typed_long(BRIEF_OLD)]);
    send(&fixture, "worker", BRIEF_NEW).expect("attributed to the target that shows it");
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_long_brief_the_target_shows_outside_typed_input_outweighs_an_uncertain_peer() {
    // #1427 agentctl-misroute-false-positive, case A: the target shows the brief (here in
    // its transcript, not parsed as typed input), and the only peer evidence is an old
    // copy: uncertain, never fresh. A positive target sighting wins over uncertain peers.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed_long(BRIEF_NEW)]);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some((
        "owned".to_owned(),
        BRIEF_NEW.lines().map(str::to_owned).collect(),
    ));
    send(&fixture, "worker", BRIEF_NEW).expect("attributed to the target that shows it");
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_long_brief_rendering_while_the_target_screen_keeps_changing_is_attributed() {
    // #1427 agentctl-misroute-false-positive, case B in timing form: the paste takes
    // reads, not milliseconds, to render, and the target screen keeps changing while it
    // lands. No read-back budget may decide before it has rendered: the wait is on the
    // brief showing, or the screen settling, never on the clock.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(1))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed_long(BRIEF_NEW)]);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    *fixture.client.reveal_scrollback.lock().unwrap() = Some((
        "owned".to_owned(),
        BRIEF_NEW.lines().map(str::to_owned).collect(),
        5,
    ));
    send(&fixture, "worker", BRIEF_NEW).expect("attributed once the brief renders");
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn an_anchor_from_an_earlier_rule_does_not_count() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut document = record(&fixture, "worker");
    document["anchor_rule"] = Value::Null;
    document["session_agent"] = Value::Null;
    document["session_value"] = Value::Null;
    write_record(&fixture, "worker", &document);
    fixture.client.report_session.store(false, Ordering::SeqCst);
    let error = send(&fixture, "worker", "held until re-anchored").expect_err("unanchored");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    assert!(
        error.to_string().contains("agentctl anchor worker"),
        "{error}"
    );
}

#[test]
fn a_snapshot_failure_before_any_write_leaves_the_message_pending() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.fail_scrollback.lock().unwrap() = Some("peer".to_owned());
    let error = send(&fixture, "worker", LONG).expect_err("pending");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::Pending),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("cannot read scrollback before sending"),
        "{error}"
    );
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_transient_peer_read_failure_after_submission_is_retried_and_delivered() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.fail_scrollback_after_effect.lock().unwrap() = Some(("peer".to_owned(), 1));
    send(&fixture, "worker", LONG).expect("delivered after retrying the peer read");
    assert_eq!(runs(&fixture), [LONG]);
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert_eq!(
        *fixture.client.fail_scrollback_after_effect.lock().unwrap(),
        Some(("peer".to_owned(), 0))
    );
}

#[test]
fn a_peer_read_failure_that_persists_never_overrides_typed_proof() {
    // #2875: the peer cannot be read at all, but the target shows the prompt where
    // typed input lands. Typed proof is judged before peers are read, so the delivery
    // stands; before, the peer failure quarantined it as unproven and invited a
    // duplicate resend. (With only weak target evidence the same unreadable peer
    // downgrades to unproven: an_unreadable_peer_downgrades_a_weak_sighting_...)
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(250))));
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.fail_scrollback_after_effect.lock().unwrap() =
        Some(("peer".to_owned(), usize::MAX));
    send(&fixture, "worker", LONG).expect("typed proof stands over the unreadable peer");
    assert_eq!(runs(&fixture), [LONG]);
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_peer_prompt_discovered_after_a_transient_read_failure_does_not_outweigh_the_target() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    *fixture.client.scrollback_on_effect.lock().unwrap() =
        Some(("peer".to_owned(), vec![typed(LONG)]));
    *fixture.client.fail_scrollback_after_effect.lock().unwrap() = Some(("peer".to_owned(), 1));
    send(&fixture, "worker", LONG).expect("the target shows it where typed input lands");
    assert_eq!(runs(&fixture), [LONG]);
    assert!(failed_documents(&fixture, "worker").is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn a_peer_pane_herdr_reports_missing_is_skipped_by_the_snapshot() {
    let fixture = Fixture::new();
    fixture.start(None);
    add_bystander(&fixture);
    // Herdr closed the bystander's pane: it is gone from the list and reads are refused.
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "peer");
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert("peer".to_owned());
    send(&fixture, "worker", LONG).expect("delivered");
    assert!(runs(&fixture).contains(&LONG.to_owned()));
    assert!(failed_documents(&fixture, "worker").is_empty());
    let readback = fs::read_to_string(
        registry(&fixture)
            .join("agents/worker")
            .join("readback.jsonl"),
    )
    .unwrap();
    let entries: Vec<(String, String, String)> = readback
        .lines()
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            (
                text(&entry["result"]),
                text(&entry["evidence"]["peer"]),
                text(&entry["evidence"]["finding"]),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [(
            "peer-skipped".to_owned(),
            "peer".to_owned(),
            "pane-missing".to_owned()
        )]
    );
}

// The first prompt after start, and how a harness prints a prompt.

/// Start `worker` with `brief` while its harness prints each prompt `print_after` its
/// submission.
fn start_printing_late(
    fixture: &Fixture,
    print_after: Duration,
    brief: &str,
    working_timeout: Duration,
) -> Result<Value> {
    *fixture.client.print_after.lock().unwrap() = Some(print_after);
    fixture.manager().start(
        "worker",
        &fixture.root,
        StartOptions {
            workspace_id: Some("workspace".to_owned()),
            brief: Some(brief.to_owned()),
            delivery: DrainOptions {
                working_timeout,
                ..DrainOptions::default()
            },
            ..StartOptions::default()
        },
    )
}

#[test]
fn a_start_brief_a_new_harness_prints_after_five_seconds_is_delivered() {
    let fixture = Fixture::new();
    let brief = "a brief the new harness prints only after it finishes starting";
    let started = start_printing_late(
        &fixture,
        READBACK + Duration::from_secs(1),
        brief,
        Duration::from_secs(30),
    )
    .expect("delivered");
    assert_eq!(started["lifecycle"], "running");
    assert_eq!(runs(&fixture), [brief]);
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn a_start_brief_a_new_harness_never_prints_is_quarantined_once() {
    // The test read-back limit stands in for READBACK; the start brief waits its working
    // timeout instead.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(100))));
    let fixture = Fixture::new();
    let brief = "a brief the new harness never prints anywhere";
    let error = start_printing_late(&fixture, Duration::MAX, brief, Duration::from_secs(1))
        .expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("never showed in pane owned within 1s"),
        "{error}"
    );
    assert_eq!(runs(&fixture), [brief]); // never retried
    assert_eq!(
        failed_documents(&fixture, "worker")[0]["possibly_submitted"],
        true
    );
}

#[test]
fn a_later_prompt_printed_after_the_read_back_limit_stays_unproven() {
    // The longer window belongs to the start brief alone.
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(100))));
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.print_after.lock().unwrap() = Some(Duration::from_millis(600));
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("never showed in pane"),
        "{error}"
    );
}

// #953 agentctl-busy-claude-false-possibly-submitted: a Claude Code pane in the middle of a turn
// running tools takes a prompt into its queue and draws it only when the turn reaches it.

/// A busy Claude Code pane as the read-back sees it while a long tool call runs: the running
/// tool, the status row under it, and an empty composer (frames captured from a live pane).
fn busy_claude_screen() -> Vec<String> {
    let rule = "─".repeat(60);
    [
        "● Bash(python3 restart.py --apply lane-a lane-b lane-c)",
        "  ⎿  Running… (3m 52s · timeout 10m)",
        "     (ctrl+b to run in background)",
        "",
        "✻ Working… (running PreToolUse hooks…)",
        "",
        rule.as_str(),
        "❯ ",
        rule.as_str(),
        "  ⏵⏵ bypass permissions on · 1 shell · esc to interrupt · ← 1 agent · ↓ to manage",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The receipt the composer path returns when a prompt leaves the composer of a pane that was
/// already running a turn, without the pane printing it before the print grace ran out.
fn taken_into_queue(settled: bool) -> crate::submission::SubmissionReceipt {
    crate::submission::SubmissionReceipt {
        key: "Enter",
        key_presses: 1,
        elapsed: Duration::from_millis(400),
        evidence: "prompt left the composer".to_owned(),
        printed: false,
        settled,
        queued: true,
    }
}

/// A started worker whose pane is a busy Claude Code that never draws a sent prompt within the
/// read-back limit, and whose submissions return `receipt`.
fn busy_worker(receipt: crate::submission::SubmissionReceipt) -> Fixture {
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(100))));
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("owned".to_owned(), busy_claude_screen());
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    *fixture.client.receipt.lock().unwrap() = Some(receipt);
    fixture
}

fn readback_rows(fixture: &Fixture, agent_name: &str) -> Vec<Value> {
    fs::read_to_string(agent_directory(fixture, agent_name).join("readback.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn prompts_a_busy_claude_takes_into_its_queue_are_delivered_before_they_show() {
    // Three prompts in quick succession while a long tool call runs: each left the composer
    // into the turn's queue, none is drawn within the read-back limit, and each was delivered.
    let fixture = busy_worker(taken_into_queue(true));
    let prompts = [
        "[from liaison via agentctl] a long enough first status for the busy coordinator",
        "[from liaison via agentctl] a long enough second status for the busy coordinator",
        "[agentctl daemon] a long enough notice that one lane finished its turn",
    ];
    for prompt in prompts {
        send(&fixture, "worker", prompt).expect("delivered into the queue");
    }
    assert_eq!(runs(&fixture), prompts);
    assert!(failed_documents(&fixture, "worker").is_empty());
    let rows = readback_rows(&fixture, "worker");
    assert_eq!(rows.len(), 3, "{rows:?}");
    for row in rows {
        assert_eq!(row["result"], "queued", "{row}");
        assert_eq!(row["evidence"]["receipt"], true, "{row}");
    }
}

#[test]
fn a_prompt_not_proven_to_stay_out_of_a_busy_composer_is_still_unproven() {
    // An unsettled receipt did not see the composer stay clear: the prompt may be back in it,
    // so it is quarantined, and the row keeps the receipt and the screen for a fixture.
    let fixture = busy_worker(taken_into_queue(false));
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("never showed in pane"),
        "{error}"
    );
    let rows = readback_rows(&fixture, "worker");
    let row = rows.last().unwrap();
    assert_eq!(row["result"], "not-seen", "{row}");
    assert_eq!(row["evidence"]["receipt"]["queued"], true, "{row}");
    assert_eq!(row["evidence"]["receipt"]["settled"], false, "{row}");
    let screen = row["evidence"]["screen_tail"].to_string();
    assert!(screen.contains("running PreToolUse hooks"), "{row}");
}

#[test]
fn a_prompt_that_left_an_idle_composer_unseen_is_still_unproven() {
    // Leaving the composer of a pane that ran no turn queues nothing: without a sighting the
    // receipt proves nothing about the recipient.
    let fixture = busy_worker(crate::submission::SubmissionReceipt {
        queued: false,
        ..taken_into_queue(true)
    });
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert_eq!(failed_documents(&fixture, "worker").len(), 1);
}

#[test]
fn a_prompt_queued_in_the_target_outweighs_an_old_copy_in_a_peer() {
    // The receipt saw the prompt staged in the target's own composer before it was queued, so
    // a peer still showing an old copy cannot make it unattributable (#704 misroute-shared-text).
    let fixture = busy_worker(taken_into_queue(true));
    add_bystander(&fixture);
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("peer".to_owned(), vec![typed(LONG)]);
    send(&fixture, "worker", LONG).expect("attributed to the target");
    assert!(failed_documents(&fixture, "worker").is_empty());
    let rows = readback_rows(&fixture, "worker");
    assert_eq!(rows.last().unwrap()["result"], "attributed", "{rows:?}");
}

// #1009 agentctl-collapsed-paste-taken: Claude Code collapses a long paste to a numbered
// placeholder, so the prompt's words never show where it took it.

/// Five lines, which Claude Code reports as `+4 lines` (or `+5`) when it collapses the paste.
const COLLAPSED: &str = "[from lane-a via agentctl · reply: agentctl send lane-a]\n\
                         first finding of the review\nsecond finding\nthird finding\nfourth finding";

/// An idle Claude Code screen whose transcript shows `rows` above an empty composer.
fn claude_screen_showing(rows: &[&str]) -> Vec<String> {
    claude_screen(rows, "")
}

/// [`claude_screen_showing`] with `composer` still staged in the composer.
fn claude_screen(rows: &[&str], composer: &str) -> Vec<String> {
    let rule = "─".repeat(60);
    let mut screen: Vec<String> = vec!["● Earlier answer.".to_owned(), String::new()];
    screen.extend(rows.iter().map(|row| (*row).to_owned()));
    screen.extend([
        String::new(),
        rule.clone(),
        format!("❯ {composer}"),
        rule,
        "  ⏵⏵ bypass permissions on".to_owned(),
    ]);
    screen
}

/// An idle Codex screen whose transcript shows `rows`, with `composer` staged below.
fn codex_screen(rows: &[&str], composer: &str) -> Vec<String> {
    let mut screen: Vec<String> = vec!["• Earlier answer.".to_owned(), String::new()];
    screen.extend(rows.iter().map(|row| (*row).to_owned()));
    screen.extend([
        String::new(),
        format!("» {composer}"),
        "  ? for shortcuts".to_owned(),
    ]);
    screen
}

/// A started Claude Code worker whose pane shows `before` until the send and `after` once it,
/// never the prompt's words, and whose submissions prove only that the prompt left an idle
/// composer.
fn collapsing_worker(before: &[&str], after: &[&str]) -> Fixture {
    framed_worker(
        "claude",
        claude_screen_showing(before),
        claude_screen_showing(after),
    )
}

/// A started worker of `harness` whose pane shows `before` until the send and `after`
/// once it, and whose submissions prove only that the prompt left an idle composer:
/// a settled receipt with no printed copy, so read-back decides.
fn framed_worker(harness: &str, before: Vec<String>, after: Vec<String>) -> Fixture {
    TEST_READBACK.with(|limit| limit.set(Some(Duration::from_millis(100))));
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: harness.to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture
        .client
        .scrollback
        .lock()
        .unwrap()
        .insert("owned".to_owned(), before);
    *fixture.client.scrollback_on_effect.lock().unwrap() = Some(("owned".to_owned(), after));
    *fixture.client.print_after.lock().unwrap() = Some(Duration::MAX);
    *fixture.client.receipt.lock().unwrap() = Some(crate::submission::SubmissionReceipt {
        queued: false,
        ..taken_into_queue(true)
    });
    fixture
}

#[test]
fn a_prompt_claude_collapses_to_its_placeholder_is_delivered_once() {
    let fixture = collapsing_worker(&[], &["❯ [Pasted text #3 +4 lines]"]);
    send(&fixture, "worker", COLLAPSED).expect("delivered as its placeholder");
    assert_eq!(runs(&fixture), [COLLAPSED]);
    assert!(failed_documents(&fixture, "worker").is_empty());
    let rows = readback_rows(&fixture, "worker");
    let row = rows.last().unwrap();
    assert_eq!(row["result"], "collapsed-paste", "{row}");
    assert_eq!(
        row["evidence"]["placeholder"], "[Pastedtext#3+4lines]",
        "{row}"
    );
}

#[test]
fn a_placeholder_that_cannot_be_this_paste_leaves_the_prompt_unproven() {
    for (label, before, after) in [
        // Another size than this prompt's.
        ("wrong count", vec![], vec!["❯ [Pasted text #3 +9 lines]"]),
        // On screen before the send: an earlier paste.
        (
            "already shown",
            vec!["❯ [Pasted text #3 +4 lines]"],
            vec!["❯ [Pasted text #3 +4 lines]"],
        ),
        // Two new pastes of this size: either could be this one.
        (
            "another paste",
            vec![],
            vec!["❯ [Pasted text #3 +4 lines]", "❯ [Pasted text #4 +4 lines]"],
        ),
    ] {
        let fixture = collapsing_worker(&before, &after);
        let error = send(&fixture, "worker", COLLAPSED).expect_err(label);
        assert_eq!(
            error.outcome(),
            Some(agent::QueueOutcome::PossiblySubmitted),
            "{label}: {error}"
        );
        let rows = readback_rows(&fixture, "worker");
        assert_eq!(rows.last().unwrap()["result"], "not-seen", "{label}");
    }
}

// #1596 readback-composer-raw-clients, Gap 1: staged composer text is not delivery
// evidence. A settled receipt that printed nothing still needs the read-back, and
// the read-back counts Claude Code and Codex transcripts alone.

#[test]
fn a_prompt_only_in_the_targets_composer_is_quarantined_unproven() {
    for (harness, before, after) in [
        ("claude", claude_screen(&[], ""), claude_screen(&[], LONG)),
        ("codex", codex_screen(&[], ""), codex_screen(&[], LONG)),
    ] {
        let fixture = framed_worker(harness, before, after);
        let error = send(&fixture, "worker", LONG).expect_err(harness);
        assert_eq!(
            error.outcome(),
            Some(agent::QueueOutcome::PossiblySubmitted),
            "{harness}: {error}"
        );
        assert!(
            error.to_string().contains("delivery is unproven"),
            "{harness}: {error}"
        );
        assert_eq!(runs(&fixture), [LONG], "{harness}");
        let failed = failed_documents(&fixture, "worker");
        assert_eq!(failed.len(), 1, "{harness}");
        assert_eq!(failed[0]["possibly_submitted"], true, "{harness}");
        let rows = readback_rows(&fixture, "worker");
        assert_eq!(rows.last().unwrap()["result"], "not-seen", "{harness}");
    }
}

#[test]
fn a_composer_copy_before_the_send_does_not_hide_the_transcript_copy() {
    // Baseline and sighting are stripped together: the same words staged before the
    // send are no old transcript copy, so the copy the harness took is fresh.
    let claude_turn = typed(LONG);
    let codex_turn = format!("› {LONG}");
    for (harness, before, after) in [
        (
            "claude",
            claude_screen(&[], LONG),
            claude_screen(&[claude_turn.as_str()], ""),
        ),
        (
            "codex",
            codex_screen(&[], LONG),
            codex_screen(&[codex_turn.as_str()], ""),
        ),
    ] {
        let fixture = framed_worker(harness, before, after);
        send(&fixture, "worker", LONG).expect(harness);
        assert!(failed_documents(&fixture, "worker").is_empty(), "{harness}");
    }
}

#[test]
fn a_prompt_staged_in_a_peers_composer_is_still_a_misroute() {
    // Peers are never stripped: a prompt staged in another pane is valid misroute
    // evidence, unlike one staged in the target.
    TEST_COUNTERMAND.with(|enabled| enabled.set(Some(false)));
    let fixture = framed_worker("codex", codex_screen(&[], ""), codex_screen(&[], ""));
    add_bystander(&fixture);
    *fixture.client.scrollback_on_effect.lock().unwrap() =
        Some(("peer".to_owned(), codex_screen(&[], LONG)));
    let error = send(&fixture, "worker", LONG).expect_err("quarantined");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    let failed = failed_documents(&fixture, "worker");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["probable_misroute"], true, "{}", failed[0]);
}

#[test]
fn an_unrecognisable_target_screen_counts_nothing_fresh() {
    let fixture = framed_worker(
        "codex",
        vec!["• Earlier answer.".to_owned()],
        vec![format!("› {LONG}")],
    );
    fixture
        .client
        .unframed_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    let error = send(&fixture, "worker", LONG).expect_err("unproven");
    assert_eq!(
        error.outcome(),
        Some(agent::QueueOutcome::PossiblySubmitted),
        "{error}"
    );
    assert!(
        error.to_string().contains("delivery is unproven"),
        "{error}"
    );
}

#[test]
fn a_prompt_printed_without_its_markdown_markup_is_delivered() {
    // Claude prints `code` without backticks and **bold** without asterisks.
    let fixture = Fixture::new();
    *fixture.client.printed_without.lock().unwrap() = vec!['`', '*'];
    let brief = "read **issue 233** first; Eastern times come from `TZ=America/New_York date`";
    fixture.start(Some(brief.to_owned()));
    let later = "then run `make validate` and report the **head** commit";
    send(&fixture, "worker", later).expect("delivered");
    assert_eq!(runs(&fixture), [brief, later]);
    assert!(failed_documents(&fixture, "worker").is_empty());
}

#[test]
fn validation_errors_mask_token_bearing_record_paths() {
    // #2743 r6: revive validates records read from .revives/<token>/new
    // and archive paths; the error must carry the marker, not the token.
    let fixture = Fixture::new();
    fixture.start(None);
    let mut document = record(&fixture, "worker");
    document["terminal_id"] = json!("");
    let parsed: AgentRecord = serde_json::from_value(document).unwrap();
    let token = "0123456789abcdef0123456789abcdef";
    let path = PathBuf::from(format!("/r/.revives/{token}/new/agent.json"));
    let error = parsed.validate_loaded(&path, "worker").unwrap_err();
    assert!(error.to_string().contains(&token_marker(token)), "{error}");
    assert!(!error.to_string().contains(token), "{error}");
}

#[test]
fn rename_journal_exists_error_masks_the_journal_token() {
    // #2743 r6: the journal file is .renames/<token>.json; refusing a
    // second write must not print that token.
    let fixture = Fixture::new();
    fixture.start(None);
    let token = "0123456789abcdef0123456789abcdef";
    let document = json!({
        "schema": "agentctl-rename/v1",
        "token": token,
        "old": "worker",
        "new": "reviewer",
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
        .write_rename_journal(&journal)
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    assert!(error.to_string().contains(&token_marker(token)), "{error}");
    assert!(!error.to_string().contains(token), "{error}");
}

#[test]
fn live_agent_with_a_deleted_cwd_can_be_read_and_stopped() {
    // #2342 agentctl-deleted-cwd-pane-identity: status keeps Herdr's
    // verbatim cwd, read and native stop work, and typing stays refused.
    let fixture = Fixture::new();
    let work = fixture.root.join("work");
    fs::create_dir(&work).unwrap();
    *fixture.client.reported_cwd.lock().unwrap() = Some(work.display().to_string());
    fixture
        .manager()
        .start(
            "worker",
            &work,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: None,
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    let deleted = format!("{} (deleted)", record.cwd);
    fs::remove_dir(&work).unwrap();
    *fixture.client.reported_cwd.lock().unwrap() = Some(deleted.clone());

    let status = manager.status("worker").unwrap();
    assert_eq!(status["cwd"].as_str(), Some(deleted.as_str()));
    assert_eq!(status["probe_error"], Value::Null);
    assert_eq!(manager.read("worker", 10).unwrap(), "visible output");
    let error = manager
        .workspace_client(&record)
        .verify_recipient(record.pane_id.as_deref().unwrap(), true)
        .unwrap_err();
    assert!(error.to_string().contains("cwd is"), "{error}");
    assert_eq!(manager.stop("worker").unwrap()["pane_closed"], true);
    assert_eq!(
        *fixture.client.closed.lock().unwrap(),
        [record.pane_id.clone().unwrap()]
    );
}
