use super::*;
use agent_queue::identity::{Ancestor, Ancestry};

fn registry(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

fn directory(fixture: &Fixture, name: &str) -> PathBuf {
    agent_queue::registry::directory(&registry(fixture), name).unwrap()
}

fn document(fixture: &Fixture, name: &str) -> Value {
    agent::read_private_json(&directory(fixture, name).join("agent.json")).unwrap()
}

fn edit(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
    let mut value = document(fixture, name);
    change(&mut value);
    agent::atomic_json(&directory(fixture, name).join("agent.json"), &value).unwrap();
}

/// One scratch record document, copied for every synthetic agent so a
/// large registry costs one fixture start, not one per record.
fn template() -> Value {
    let scratch = Fixture::new();
    scratch.start(None);
    document(&scratch, "worker")
}

fn put(fixture: &Fixture, template: &Value, name: &str) -> String {
    let mut value = template.clone();
    let token = format!("{name}-generation");
    value["name"] = json!(name);
    value["token"] = json!(token);
    value["pane_id"] = json!(format!("{name}-pane"));
    value["tab_id"] = json!(format!("{name}-tab"));
    value["terminal_id"] = Value::Null;
    value["lifecycle"] = json!("running");
    value["paused"] = json!(false);
    value["cwd"] = json!(fixture.root.display().to_string());
    null_session_fields(&mut value);
    for key in ["created_by", "managed_by", "purpose", "slot"] {
        value.as_object_mut().unwrap().remove(key);
    }
    value["slot"] = Value::Null;
    agent_queue::registry::prepare(&registry(fixture)).unwrap();
    let directory = directory(fixture, name);
    if !directory.exists() {
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
    }
    agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
    token
}

fn lanes(fixture: &Fixture, template: &Value, prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            let name = format!("{prefix}-{}", (b'a' + index as u8) as char);
            put(fixture, template, &name);
            managed(fixture, &name, "coord");
            name
        })
        .collect()
}

fn edge(fixture: &Fixture, agent: &str) -> Value {
    json!({
        "agent": agent,
        "registry": fs::canonicalize(registry(fixture)).unwrap().display().to_string(),
        "token": format!("{agent}-generation"),
        "proof": "assigned",
    })
}

fn managed(fixture: &Fixture, name: &str, manager: &str) {
    let value = edge(fixture, manager);
    edit(fixture, name, |document| document["managed_by"] = value);
}

fn settings(fixture: &Fixture, text: &str) {
    fs::create_dir_all(registry(fixture)).unwrap();
    fs::write(registry(fixture).join("settings.json"), text).unwrap();
}

fn headless(brief: Option<&str>) -> HeadlessStart {
    HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        launch: false,
        brief: brief.map(str::to_owned),
        record_edges: true,
        ..HeadlessStart::default()
    }
}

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
        boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
        links,
    }))
}

fn queued(fixture: &Fixture, name: &str) -> Vec<Value> {
    let queue = directory(fixture, name).join("queue");
    let mut items = Vec::new();
    for lane in ["inbox", "inbox.v2"] {
        if let Ok(entries) = fs::read_dir(queue.join(lane)) {
            for entry in entries.flatten() {
                if entry.path().extension().is_some_and(|ext| ext == "json") {
                    if let Ok(value) = agent::read_private_json(&entry.path()) {
                        items.push(value);
                    }
                }
            }
        }
    }
    items
}

fn sender() -> crate::sender_header::Sender {
    crate::sender_header::Sender::Agent("coord".to_owned())
}

/// Run `send` behind a held lifecycle lock, prove it registered as a
/// waiter, replace the record's generation under that lock (the stop
/// and same-name start that win the wait), then release it. A token
/// check made before the lock wait passes here, so only a check under
/// the lock can refuse.
fn replaced_during_lock_wait<T: Send>(
    fixture: &Fixture,
    holder: LifecycleLock,
    name: &str,
    send: impl FnOnce() -> T + Send,
) -> T {
    std::thread::scope(|scope| {
        let waiting = scope.spawn(send);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let report = crate::lock_wait::contention(&registry(fixture), name);
            if report["waiters"]
                .as_array()
                .is_some_and(|list| !list.is_empty())
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the send never registered as a waiter: {report}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        edit(fixture, name, |d| {
            d["token"] = json!("replacement-generation");
        });
        drop(holder);
        waiting.join().unwrap()
    })
}

#[test]
fn direct_report_settings_are_tolerant_and_integer_only() {
    let fixture = Fixture::new();
    let registry = registry(&fixture);
    assert_eq!(
        crate::profiles::direct_report_cap(&registry),
        (Some(8), None)
    );
    fs::create_dir_all(&registry).unwrap();
    for (text, expected) in [
        ("{}", Some(8)),
        ("{\"direct_report_cap\": null}", Some(8)),
        ("{\"direct_report_cap\": 0}", None),
        ("{\"direct_report_cap\": 3}", Some(3)),
        ("{\"direct_report_cap\": 1000000}", Some(1_000_000)),
        ("{\"unknown\": 1}", Some(8)),
    ] {
        fs::write(registry.join("settings.json"), text).unwrap();
        assert_eq!(
            crate::profiles::direct_report_cap(&registry),
            (expected, None),
            "{text}"
        );
    }
    for text in [
        "{\"direct_report_cap\": true}",
        "{\"direct_report_cap\": 8.0}",
        "{\"direct_report_cap\": -1}",
        "{\"direct_report_cap\": 1000001}",
        "{\"direct_report_cap\": \"8\"}",
        "not json",
        "[1]",
    ] {
        fs::write(registry.join("settings.json"), text).unwrap();
        let (cap, warning) = crate::profiles::direct_report_cap(&registry);
        assert_eq!(cap, Some(8), "{text}");
        assert!(
            warning
                .unwrap()
                .ends_with("; using the default direct-report cap of 8"),
            "{text}"
        );
    }
    fs::write(
        registry.join("settings.json"),
        "{\"direct_report_cap\": \"8\"}",
    )
    .unwrap();
    let warning = crate::profiles::direct_report_cap(&registry).1.unwrap();
    assert!(
        warning.contains("must be an integer from 0 to 1000000 (0 turns the cap off), got \"8\""),
        "{warning}"
    );
    // #3015 review probes, pinned in both editions: serde_json without
    // `unbounded_depth` refuses the 128th nested container, a lone
    // surrogate, and a number out of range anywhere in the file, so a
    // valid cap beside one falls back to 8; the boundary is honoured.
    // The Python edition refuses the same files itself.
    let nested = |count: usize| {
        format!(
            "{{\"direct_report_cap\": 2, \"x\": {}1{}}}",
            "[".repeat(count),
            "]".repeat(count)
        )
    };
    for (text, expected) in [
        (nested(126), Some(2)), // the top object is the 127th container
        (nested(127), Some(8)),
        (nested(200), Some(8)),
        (
            "{\"direct_report_cap\": 2, \"x\": \"\\ud800\"}".to_owned(),
            Some(8),
        ),
        (
            "{\"direct_report_cap\": 2, \"\\udc00\": 1}".to_owned(),
            Some(8),
        ),
        (
            "{\"direct_report_cap\": 2, \"x\": \"\\ud83d\\ude00\"}".to_owned(),
            Some(2),
        ),
        (
            "{\"direct_report_cap\": 2, \"x\": 1e999}".to_owned(),
            Some(8),
        ),
        (
            format!("{{\"direct_report_cap\": 2, \"x\": {}}}", "9".repeat(400)),
            Some(8),
        ),
        ("{\"direct_report_cap\": -0}".to_owned(), Some(8)),
        // A discarded duplicate is read before it is lost, in both.
        (
            format!(
                "{{\"x\": {}1{}, \"x\": 1, \"direct_report_cap\": 2}}",
                "[".repeat(127),
                "]".repeat(127)
            ),
            Some(8),
        ),
        (
            "{\"x\": \"\\ud800\", \"x\": 1, \"direct_report_cap\": 2}".to_owned(),
            Some(8),
        ),
        (
            format!(
                "{{\"direct_report_cap\": 2, \"x\": \"{}\"}}",
                "[".repeat(200)
            ),
            Some(2),
        ),
    ] {
        fs::write(registry.join("settings.json"), &text).unwrap();
        let (cap, warning) = crate::profiles::direct_report_cap(&registry);
        assert_eq!(cap, expected, "{text}");
        assert_eq!(warning.is_none(), expected == Some(2), "{text}");
        if let Some(warning) = warning {
            assert!(
                warning.ends_with("; using the default direct-report cap of 8"),
                "{text}: {warning}"
            );
        }
    }
    fs::write(registry.join("settings.json"), "x".repeat(64 * 1024 + 1)).unwrap();
    assert!(crate::profiles::direct_report_cap(&registry)
        .1
        .unwrap()
        .contains("larger than"));
    fs::remove_file(registry.join("settings.json")).unwrap();
    fs::create_dir(registry.join("settings.json")).unwrap();
    assert!(crate::profiles::direct_report_cap(&registry)
        .1
        .unwrap()
        .contains("cannot read"));
}

#[test]
fn direct_report_eighth_warns_from_sixth_and_ninth_refuses_before_anything() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 5);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .start_headless("sixth", &fixture.root, headless(None))
        .unwrap();
    let warnings = manager.take_direct_report_warnings();
    // The warning before the cap carries the fitted split (#3129),
    // named from counted reports only: "sixth" counted for its own
    // check, records no edge, and cannot be taken.
    assert!(
        warnings.iter().any(|w| w.contains("now has 6 effective")
            && w.contains(
                "start SUB --cwd DIR --profile PROFILE --managed-by coord \
                 --file BRIEF_FILE --takes-reports lane-a,lane-b"
            )
            && !w.contains("sixth")),
        "{warnings:?}"
    );
    managed(&fixture, "sixth", "coord");
    put(&fixture, &template, "seventh");
    managed(&fixture, "seventh", "coord");
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let warnings = manager.take_direct_report_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("now has 8 effective")),
        "{warnings:?}"
    );

    managed(&fixture, "worker", "coord");
    let panes = fixture.client.panes.lock().unwrap().len();
    let runs = fixture.client.runs.lock().unwrap().len();
    let project = fixture.root.join("project");
    fs::create_dir_all(&project).unwrap();
    let executable = fake_wrkslots(&fixture.root, &fixture.root, "ok");
    let error = manager
        .start(
            "ninth",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("a brief that must never be typed".to_owned()),
                slot: Some(SlotLaunch {
                    slot: "s1".to_owned(),
                    isolation: Some("cgroup".to_owned()),
                    project: Some(project),
                    executable: Some(executable),
                    ..SlotLaunch::default()
                }),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    let text = error.to_string();
    for needle in [
        "manager \"coord\" has 8 effective direct reports",
        "this start would make 9, over direct_report_cap 8",
        "settings.json",
        // Creating the sub-coordinator comes first (#3129): delegate
        // alone assumes one already exists, which a full coordinator
        // often has not got, and a plain start of one refuses too.
        "create a sub-coordinator that takes a subset in one start",
        "start SUB --cwd DIR --profile PROFILE --managed-by coord --file BRIEF_FILE \
         --takes-reports lane-a,lane-b",
        "an existing live sub-coordinator with room",
        "delegate --to SUB lane-a lane-b --brief-file BRIEF_FILE",
        // Or no new span at all: a matching lane goes wide, with only
        // the ultra switch agentctl actually has (#2924 is open).
        "widen an existing lane (LANE)",
        "set-effort LANE ultra",
        "Claude Code has no agentctl ultra or ultracode switch yet",
        "send LANE --file LANE_BRIEF_FILE",
        "its own internal subagents or dynamic workflows and report one summary",
        "stop lane-a",
        "deliberately change direct_report_cap",
    ] {
        assert!(text.contains(needle), "{needle} in {text}");
    }
    assert!(
        !text.contains("finished")
            && !text.contains("idle")
            && !text.contains("set-effort LANE ultracode"),
        "{text}"
    );
    assert!(!directory(&fixture, "ninth").exists(), "no record");
    assert_eq!(fixture.client.panes.lock().unwrap().len(), panes, "no pane");
    assert_eq!(fixture.client.runs.lock().unwrap().len(), runs, "no brief");
    assert!(
        !fixture.root.join("argv-ok").exists(),
        "no slot shell-command"
    );
    // An existing name keeps its own error, never a cap verdict.
    let existing = manager
        .start_headless("worker", &fixture.root, headless(None))
        .unwrap_err();
    assert!(
        existing.to_string().contains("already registered"),
        "{existing}"
    );
}

#[test]
fn direct_report_counting_ignores_free_stale_foreign_and_counts_cycle_cut() {
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "coord",
        "sub",
        "sub-lane",
        "free",
        "stale",
        "foreign",
        "cycle-a",
        "cycle-b",
        "stopped",
        "failed",
        "old-parent",
        "old-child",
    ] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "sub", "coord");
    managed(&fixture, "sub-lane", "sub");
    edit(&fixture, "stale", |d| {
        d["managed_by"] = json!({"agent": "gone", "registry": "/elsewhere", "token": "gone-1", "proof": "assigned"});
        d["managed_by"]["registry"] = json!(fs::canonicalize(registry(&fixture))
            .unwrap()
            .display()
            .to_string());
    });
    edit(
        &fixture,
        "foreign",
        |d| d["managed_by"] = json!({"agent": "coord", "registry": "/other/registry", "token": "coord-generation", "proof": "assigned"}),
    );
    managed(&fixture, "cycle-a", "cycle-b");
    managed(&fixture, "cycle-b", "cycle-a");
    edit(&fixture, "stopped", |d| d["lifecycle"] = json!("stopped"));
    edit(&fixture, "failed", |d| {
        d["lifecycle"] = json!("launch_failed")
    });
    edit(&fixture, "old-parent", |d| {
        d["lifecycle"] = json!("stopped")
    });
    managed(&fixture, "old-child", "old-parent");
    // A corrupt record counts for nobody and is named.
    let corrupt = directory(&fixture, "corrupt");
    DirBuilder::new().mode(0o700).create(&corrupt).unwrap();
    fs::write(corrupt.join("agent.json"), "{nope").unwrap();
    fs::set_permissions(
        corrupt.join("agent.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    // A queue-only directory holds no agent.json and is no agent.
    fs::create_dir_all(registry(&fixture).join("agents/queue-only/queue")).unwrap();
    settings(&fixture, "{\"direct_report_cap\": 2}");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err()
        .to_string();
    // Root: sub and cycle-a only (#3103). Not free, stale, foreign,
    // sub-lane (sub's),
    // cycle-b (cycle-a's), old-child (a stopped parent keeps it),
    // stopped, or failed.
    assert!(
        error.contains("has 2 effective direct reports (cycle-a, sub)"),
        "{error}"
    );
    assert!(
        error.contains("unreadable records count for nobody and were not guessed: corrupt"),
        "{error}"
    );
    assert!(!error.contains("queue-only"), "{error}");
    assert!(!directory(&fixture, "new-lane").exists());
}

#[test]
fn direct_report_zero_disables_and_unusable_warns_in_the_refusal() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 8);
    let corrupt = directory(&fixture, "corrupt");
    DirBuilder::new().mode(0o700).create(&corrupt).unwrap();
    fs::write(corrupt.join("agent.json"), "{nope").unwrap();
    fs::set_permissions(
        corrupt.join("agent.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    settings(&fixture, "{\"direct_report_cap\": \"many\"}");
    let error = manager
        .start_headless("ninth", &fixture.root, headless(None))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("using the default direct-report cap of 8"),
        "{error}"
    );
    settings(&fixture, "{\"direct_report_cap\": 0}");
    manager
        .start_headless("ninth", &fixture.root, headless(None))
        .unwrap();
    // Cap off: no snapshot warnings on a plain start or a manage.
    assert!(manager.take_direct_report_warnings().is_empty());
    let result = manager.manage("lane-a", ManageAction::Clear).unwrap();
    assert!(result.get("direct_report_warnings").is_none(), "{result}");
}

#[test]
fn direct_report_effective_manager_explicit_caller_no_edges_and_no_root() {
    // Explicit: the sub-coordinator is full, the root is not.
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    managed(&fixture, "sub", "coord");
    for name in lanes(&fixture, &template, "lane", 8) {
        managed(&fixture, &name, "sub");
    }
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .set_start_managed_by("new-lane", Some("sub"))
        .unwrap();
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err();
    assert!(
        error.to_string().contains("manager \"sub\" has 8"),
        "{error}"
    );
    // A stale explicit token refuses rather than counting at the root.
    manager
        .set_start_managed_by("new-lane", Some("sub"))
        .unwrap();
    edit(&fixture, "sub", |d| d["token"] = json!("sub-replaced"));
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("stale"), "{error}");

    // Caller: ancestry counts under the caller when edges are
    // recorded, and at the root with no edges (a no-edges profile
    // reaches the same record_edges: false).
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    managed(&fixture, "sub", "coord");
    edit(&fixture, "sub", |d| {
        d["harness_identity"] = json!(Fake::harness(77))
    });
    for name in lanes(&fixture, &template, "lane", 8) {
        managed(&fixture, &name, "sub");
    }
    let mut manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err();
    assert!(
        error.to_string().contains("manager \"sub\" has 8"),
        "{error}"
    );
    let mut no_edges = headless(None);
    no_edges.record_edges = false;
    manager
        .start_headless("new-lane", &fixture.root, no_edges)
        .unwrap();
    assert!(document(&fixture, "new-lane").get("managed_by").is_none());

    // No root and no manager: nobody to cap.
    let fixture = Fixture::new();
    lanes(&fixture, &template, "lane", 8);
    lanes(&fixture, &template, "more", 4);
    fixture
        .manager()
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap();
}

#[test]
fn direct_report_adopt_warns_and_rename_is_exempt() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 8);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("owned"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let result = manager.adopt("foreign", fixture.adopt_options()).unwrap();
    let warnings = result["direct_report_warnings"].to_string();
    assert!(
        warnings.contains("adopt leaves manager") && warnings.contains("over direct_report_cap 8"),
        "{result}"
    );

    // Rename creates no new load, over the cap included.
    let fixture = Fixture::new();
    fixture.start(None);
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 8);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .rename_keep_alias("worker", "reviewer", None)
        .unwrap();
    assert!(directory(&fixture, "reviewer").exists());
}

#[test]
fn direct_report_manage_cap_clear_and_no_increase() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    put(&fixture, &template, "outsider");
    managed(&fixture, "sub", "coord");
    let under = lanes(&fixture, &template, "lane", 8);
    for name in &under {
        managed(&fixture, name, "sub");
    }
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let error = manager
        .manage("outsider", ManageAction::By("sub".to_owned()))
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    // The split names the full destination, not the caller (#3129).
    assert!(
        error
            .to_string()
            .contains("--managed-by sub --file BRIEF_FILE --takes-reports lane-a,lane-b"),
        "{error}"
    );
    assert!(document(&fixture, "outsider").get("managed_by").is_none());
    // No increase: the same manager again, a stopped lane, and pin.
    manager
        .manage(&under[0], ManageAction::By("sub".to_owned()))
        .unwrap();
    edit(&fixture, "outsider", |d| d["lifecycle"] = json!("stopped"));
    manager
        .manage("outsider", ManageAction::By("sub".to_owned()))
        .unwrap();
    manager.manage("outsider", ManageAction::Pin).unwrap();
    manager.manage("outsider", ManageAction::Unpin).unwrap();
    // A cycle still gets the existing error.
    let error = manager
        .manage("sub", ManageAction::By(under[0].clone()))
        .unwrap_err();
    assert!(error.to_string().contains("would make a cycle"), "{error}");

    // Clearing un-owns a lane and is never refused by the root (#3103).
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    put(&fixture, &template, "lane");
    managed(&fixture, "sub", "coord");
    managed(&fixture, "lane", "sub");
    lanes(&fixture, &template, "free", 7);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager.manage("lane", ManageAction::Clear).unwrap();
    assert!(document(&fixture, "lane").get("managed_by").is_none());
}

#[test]
fn direct_report_concurrent_unowned_starts_do_not_count_each_other() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 7);
    fixture.manager().coordinator_set("coord").unwrap();
    // The cap lock held outside both starts is the barrier: each
    // start's lifecycle lock file can appear only after its unlocked
    // preflight passed, and no record can be written until the cap
    // lock is dropped, so both provably preflighted on the same
    // seven-report tree before either recorded. This bounds cap
    // participants only; stop, rename, designation, adopt, and
    // restore outside the lock remain the documented residual race.
    let barrier = fixture.manager().direct_reports_lock().unwrap();
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = ["race-a", "race-b"]
            .iter()
            .map(|name| {
                let fixture = &fixture;
                scope.spawn(move || {
                    fixture
                        .manager()
                        .start_headless(name, &fixture.root, headless(None))
                })
            })
            .collect();
        let locks = registry(&fixture).join("locks");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !["race-a", "race-b"]
            .iter()
            .all(|name| locks.join(format!("{name}.lock")).exists())
        {
            assert!(
                Instant::now() < deadline,
                "both starts reach their lifecycle locks"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        for name in ["race-a", "race-b"] {
            assert!(!directory(&fixture, name).exists(), "{name} recorded early");
        }
        drop(barrier);
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    // Each subject counts for its own check; the unowned record it
    // leaves counts for nobody (#3103).
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        2,
        "{results:?}"
    );
}

fn all_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&path) {
            for entry in entries.flatten() {
                found.insert(entry.path());
                if entry.path().is_dir() {
                    stack.push(entry.path());
                }
            }
        }
    }
    found
}

#[test]
fn direct_report_delegate_dry_run_writes_nothing_and_bad_subset_moves_nothing() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    put(&fixture, &template, "other");
    managed(&fixture, "sub", "coord");
    managed(&fixture, "other", "coord");
    let names = lanes(&fixture, &template, "lane", 3);
    put(&fixture, &template, "foreign");
    managed(&fixture, "foreign", "other");
    edit(&fixture, "lane-a", |d| {
        d["purpose"] = json!("the parser\nlane");
        d["slot"] = json!("slot-a");
    });
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take the parser lanes.\n").unwrap();
    let before = all_files(&registry(&fixture));
    let dry = manager
        .delegate(
            "sub",
            &names,
            "Take the parser lanes.\n",
            &brief,
            &sender(),
            true,
        )
        .unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["source"], "coord");
    assert_eq!(dry["counts"]["source"]["before"], 5, "{dry}");
    assert_eq!(dry["counts"]["source"]["after"], 2);
    assert_eq!(dry["counts"]["target"]["after"], 3);
    assert_eq!(dry["roster"][0]["purpose"], "the parser lane");
    assert_eq!(dry["roster"][0]["slot"], "slot-a");
    assert_eq!(dry["message"], Value::Null);
    assert_eq!(
        all_files(&registry(&fixture)),
        before,
        "dry run wrote a file or lock"
    );

    // One bad name refuses the whole command.
    let mut bad = names.clone();
    bad.push("foreign".to_owned());
    let error = manager
        .delegate("sub", &bad, "Take them.", &brief, &sender(), false)
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    for name in &names {
        assert_eq!(document(&fixture, name)["managed_by"]["agent"], "coord");
    }
    assert!(queued(&fixture, "sub").is_empty());
}

#[test]
fn direct_report_delegate_moves_free_floating_with_one_brief_and_repeat_is_safe() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("sub", &fixture.root, headless(None))
        .unwrap();
    let template = template();
    put(&fixture, &template, "coord");
    let names = lanes(&fixture, &template, "lane", 3);
    for name in &names {
        edit(&fixture, name, |d| {
            d.as_object_mut().unwrap().remove("managed_by");
        });
    }
    // Free-floating lanes answer to the root; one keeps provenance.
    let created = edge(&fixture, "coord");
    edit(&fixture, "lane-a", |d| {
        d["created_by"] = created;
        d["purpose"] = json!("parser work");
    });
    manager.coordinator_set("coord").unwrap();
    // A partial earlier attempt: one lane already moved.
    manager
        .manage("lane-c", ManageAction::By("sub".to_owned()))
        .unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take the parser lanes.\n").unwrap();
    let result = manager
        .delegate(
            "sub",
            &names,
            "Take the parser lanes.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(result["moved"], json!(["lane-a", "lane-b"]), "{result}");
    assert_eq!(result["already"], json!(["lane-c"]));
    assert_eq!(result["direct_report_cap"], 8);
    assert_eq!(document(&fixture, "lane-a")["created_by"]["agent"], "coord");
    assert_eq!(
        document(&fixture, "lane-a")["managed_by"]["proof"],
        "assigned"
    );
    let items = queued(&fixture, "sub");
    assert_eq!(items.len(), 1, "{items:?}");
    let text = items[0]["text"].as_str().unwrap();
    assert!(text.starts_with("[from coord via agentctl"), "{text}");
    for needle in [
        "Take the parser lanes.",
        "- lane-a — parser work; lifecycle: running",
        "notice digests",
        "questions",
        "retire",
        "summary to your manager",
    ] {
        assert!(text.contains(needle), "{needle} in {text}");
    }
    for name in &names {
        assert!(
            queued(&fixture, name).is_empty(),
            "a moved lane got a prompt"
        );
    }
    // The tree and --to-manager resolution follow the new edge; the
    // watcher routes by the same controller walk.
    assert_eq!(
        manager.manager_target("lane-a").unwrap(),
        ("sub".to_owned(), false)
    );
    let tree = manager.tree().unwrap();
    let child_names = |node: &Value| {
        node["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| child["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let roots = tree["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{tree}");
    assert_eq!(roots[0]["name"], "coord");
    assert_eq!(child_names(&roots[0]), ["sub"], "{tree}");
    assert_eq!(
        child_names(&roots[0]["children"][0]),
        ["lane-a", "lane-b", "lane-c"],
        "{tree}"
    );
    let rendered = render_tree(&tree);
    assert!(rendered.contains("    └── lane-c"), "{rendered}");
    // A repeat accepts every lane and briefs nobody twice.
    let again = manager
        .delegate(
            "sub",
            &names,
            "Take the parser lanes.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(again["source"], Value::Null, "{again}");
    assert_eq!(again["counts"]["source"], Value::Null);
    assert_eq!(again["message_id"], result["message_id"]);
    assert_eq!(queued(&fixture, "sub").len(), 1);
    // A cancelled roster is an error, never a successful repeat, and
    // the same brief is not offered again.
    agent::cancel(
        &directory(&fixture, "sub").join("queue"),
        result["message_id"].as_str().unwrap(),
        "not wanted",
    )
    .unwrap();
    let error = manager
        .delegate(
            "sub",
            &names,
            "Take the parser lanes.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap_err();
    let text = error.to_string();
    assert!(text.contains("is cancelled"), "{text}");
    assert!(text.contains("change the brief file"), "{text}");
    assert!(!text.contains("repeat '"), "{text}");
}

#[test]
fn direct_report_delegate_cycle_cap_and_stopped_lane() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    put(&fixture, &template, "lane");
    managed(&fixture, "lane", "coord");
    managed(&fixture, "sub", "lane");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.\n").unwrap();
    let error = manager
        .delegate(
            "sub",
            &["lane".to_owned()],
            "Take it.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap_err();
    assert!(error.to_string().contains("cycle"), "{error}");

    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("sub", &fixture.root, headless(None))
        .unwrap();
    put(&fixture, &template, "coord");
    // The real sub record's token is not the synthetic spelling.
    let sub_token = document(&fixture, "sub")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    for name in lanes(&fixture, &template, "lane", 8) {
        edit(
            &fixture,
            &name,
            |d| d["managed_by"] = json!({"agent": "sub", "registry": registry_text, "token": sub_token, "proof": "assigned"}),
        );
    }
    put(&fixture, &template, "extra");
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.\n").unwrap();
    let error = manager
        .delegate(
            "sub",
            &["extra".to_owned()],
            "Take it.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(
        error
            .to_string()
            .contains("--managed-by sub --file BRIEF_FILE --takes-reports lane-a,lane-b"),
        "{error}"
    );
    // A stopped lane adds no counted load and may move.
    edit(&fixture, "extra", |d| d["lifecycle"] = json!("stopped"));
    manager
        .delegate(
            "sub",
            &["extra".to_owned()],
            "Take it.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(document(&fixture, "extra")["managed_by"]["agent"], "sub");
}

#[test]
fn direct_report_takes_reports_creates_the_exit_while_over_the_cap() {
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    let names = lanes(&fixture, &template, "lane", 8);
    lanes(&fixture, &template, "more", 2);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    let text = "Coordinate the parser area, uniquely briefed.\n";
    fs::write(&brief, text).unwrap();
    manager.set_start_takes_reports(names[..3].to_vec(), brief.clone(), sender());
    let started = manager
        .start_headless("sub", &fixture.root, headless(Some(text)))
        .unwrap();
    let delegation = &started["delegation"];
    // Ten recorded reports minus three taken; the unowned
    // sub-coordinator counts for nobody in the counts (#3103).
    assert_eq!(delegation["counts"]["source"]["after"], 7, "{started}");
    assert_eq!(delegation["counts"]["target"]["after"], 3);
    assert_eq!(delegation["moved"].as_array().unwrap().len(), 3);
    let items = queued(&fixture, "sub");
    assert_eq!(items.len(), 2, "the start brief and the roster: {items:?}");
    let roster = items
        .iter()
        .find(|item| item["id"] == delegation["message_id"])
        .expect("roster message");
    let roster_text = roster["text"].as_str().unwrap();
    assert!(
        roster_text.contains("named at your start now answer to you"),
        "{roster_text}"
    );
    assert!(
        !roster_text.contains("uniquely briefed"),
        "the start brief was repeated"
    );
    assert_eq!(manager.manager_target("lane-a").unwrap().0, "sub");
}

#[test]
fn direct_report_takes_reports_refusals_and_launch_failure_move_nothing() {
    let template = template();
    // One report, a foreign report, and far over the cap.
    for (count, takes, foreign) in [(8, 1, false), (8, 2, true), (12, 2, false)] {
        let fixture = Fixture::new();
        put(&fixture, &template, "coord");
        let mut names = lanes(&fixture, &template, "lane", count.min(8));
        if count > 8 {
            names.extend(lanes(&fixture, &template, "more", count - 8));
        }
        if foreign {
            put(&fixture, &template, "other");
            managed(&fixture, "other", "coord");
            managed(&fixture, &names[1], "other");
            // Even with the cap off, the subset itself is validated.
            settings(&fixture, "{\"direct_report_cap\": 0}");
        }
        let manager = fixture.manager();
        manager.coordinator_set("coord").unwrap();
        let brief = fixture.root.join("brief.md");
        fs::write(&brief, "Coordinate.\n").unwrap();
        manager.set_start_takes_reports(names[..takes].to_vec(), brief, sender());
        let error = manager
            .start_headless("sub", &fixture.root, headless(Some("Coordinate.\n")))
            .unwrap_err();
        assert_eq!(error.exit_code(), 1, "count {count} takes {takes}: {error}");
        assert!(!directory(&fixture, "sub").exists());
        assert_eq!(
            document(&fixture, &names[0])["managed_by"]["agent"],
            "coord"
        );
    }
    // A launch failure (the slot manager refuses) moves nothing.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    let names = lanes(&fixture, &template, "lane", 8);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Coordinate.\n").unwrap();
    manager.set_start_takes_reports(names[..2].to_vec(), brief, sender());
    let project = fixture.root.join("project");
    fs::create_dir_all(&project).unwrap();
    let executable = fake_wrkslots(&fixture.root, &fixture.root, "fail");
    let error = manager
        .start(
            "sub",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("Coordinate.\n".to_owned()),
                slot: Some(SlotLaunch {
                    slot: "s9".to_owned(),
                    isolation: Some("cgroup".to_owned()),
                    project: Some(project),
                    executable: Some(executable),
                    ..SlotLaunch::default()
                }),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap_err();
    assert!(!error.to_string().is_empty());
    for name in &names[..2] {
        assert_eq!(document(&fixture, name)["managed_by"]["agent"], "coord");
    }
}

#[test]
fn direct_report_existing_takes_gets_no_remedy_and_loose_registry_tightens() {
    let template = template();
    // An existing live name created no token, so its error stands
    // alone: no retained agent, no finishing delegate to it.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    let names = lanes(&fixture, &template, "lane", 3);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Coordinate.\n").unwrap();
    manager.set_start_takes_reports(names[..2].to_vec(), brief, sender());
    let error = manager
        .start_headless("sub", &fixture.root, headless(Some("Coordinate.\n")))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already registered"), "{error}");
    assert!(!error.contains("live and retained"), "{error}");
    assert!(!error.contains("delegate --to"), "{error}");

    // A loose existing registry is tightened as the lifecycle lock
    // would, never refused by the preflight snapshot.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    fs::set_permissions(registry(&fixture), fs::Permissions::from_mode(0o755)).unwrap();
    manager
        .start_headless("lane", &fixture.root, headless(None))
        .unwrap();
    assert_eq!(
        fs::metadata(registry(&fixture))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(directory(&fixture, "lane").exists());
}

#[test]
fn direct_report_headless_alias_refused_and_dry_run_prunes_nothing() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    let error = manager
        .start_headless("worker", &fixture.root, headless(None))
        .unwrap_err()
        .to_string();
    assert!(error.contains("is an alias of 'reviewer'"), "{error}");
    assert!(!directory(&fixture, "worker").exists());

    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "lane");
    manager.coordinator_set("coord").unwrap();
    let alias = agent_queue::registry::alias_path(&registry(&fixture), "worker");
    let mut document = agent::read_private_json(&alias).unwrap();
    document["created"] = json!(1000.0);
    document["expires"] = json!(2000.0);
    agent::atomic_json(&alias, &document).unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.\n").unwrap();
    let error = manager
        .delegate(
            "worker",
            &["lane".to_owned()],
            "Take it.\n",
            &brief,
            &sender(),
            true,
        )
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(error.to_string().contains("has expired"), "{error}");
    assert!(alias.exists(), "a dry run pruned the expired alias");
}

#[test]
fn direct_report_takes_refusal_names_before_and_the_impossible_case() {
    let template = template();
    for (count, takes, needles) in [
        (
            12,
            2,
            vec![
                "manager \"coord\" has 12 effective direct reports (lane-a",
                // The attempted names kept, corrected to the nearest
                // count that fits (#3129), on the caller's own start.
                "take more reports (a subset that fits is --takes-reports \
                 lane-a,lane-b,lane-c,lane-d,lane-e on the same start command)",
                "stop lane-a",
                "delegate --to SUB lane-a lane-b lane-c lane-d lane-e \
                 --brief-file BRIEF_FILE",
            ],
        ),
        (
            10,
            9,
            vec![
                "manager \"coord\" has 10 effective direct reports (lane-a",
                "take fewer reports (a subset that fits is --takes-reports \
                 lane-a,lane-b,lane-c,lane-d,lane-e,lane-f,lane-g,lane-h on the \
                 same start command)",
                "stop lane-a",
            ],
        ),
        (
            16,
            8,
            vec![
                "manager \"coord\" has 16 effective direct reports (lane-a",
                "no single start can satisfy both managers",
                "delegate to an existing agent first",
                "stop lane-a",
                "delegate --to SUB lane-a lane-b lane-c lane-d lane-e lane-f \
                 lane-g lane-h --brief-file BRIEF_FILE",
            ],
        ),
    ] {
        let fixture = Fixture::new();
        put(&fixture, &template, "coord");
        let mut names = lanes(&fixture, &template, "lane", 8);
        names.extend(lanes(&fixture, &template, "more", count - 8));
        let manager = fixture.manager();
        manager.coordinator_set("coord").unwrap();
        let brief = fixture.root.join("brief.md");
        fs::write(&brief, "Coordinate.\n").unwrap();
        manager.set_start_takes_reports(names[..takes].to_vec(), brief, sender());
        let error = manager
            .start_headless("sub", &fixture.root, headless(Some("Coordinate.\n")))
            .unwrap_err();
        assert_eq!(error.exit_code(), 1, "{error}");
        let text = error.to_string();
        for needle in needles {
            assert!(text.contains(needle), "{needle} in {text}");
        }
        assert!(!directory(&fixture, "sub").exists());
    }
}

#[test]
fn direct_report_interactive_delegate_and_transformed_size() {
    let fixture = Fixture::new();
    fixture.use_pane("direct-report-3015");
    fixture.start(None);
    let template = template();
    put(&fixture, &template, "coord");
    let names = lanes(&fixture, &template, "lane", 2);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    // Raw well under the typed limit; shown as escapes, well over it.
    let oversized = format!("Take them.\n{}", "\u{1b}".repeat(30_000));
    fs::write(&brief, &oversized).unwrap();
    let error = manager
        .delegate("worker", &names, &oversized, &brief, &sender(), false)
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(error.to_string().contains("shown as"), "{error}");
    for name in &names {
        assert_eq!(document(&fixture, name)["managed_by"]["agent"], "coord");
    }
    fs::write(&brief, "Take them.\n").unwrap();
    let result = manager
        .delegate("worker", &names, "Take them.\n", &brief, &sender(), false)
        .unwrap();
    assert_eq!(result["moved"], json!(names), "{result}");
    assert_eq!(manager.manager_target("lane-a").unwrap().0, "worker");
    let items = queued(&fixture, "worker");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["id"], result["message_id"]);
}

#[test]
fn direct_report_manage_stale_edge_and_designated_root_warnings() {
    let template = template();
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    put(&fixture, &template, "lane");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .manage("lane", ManageAction::By("sub".to_owned()))
        .unwrap();
    let record = manager.load("lane").unwrap();
    let edge = record.edge("managed_by").unwrap();
    // The manager is replaced after the edge was loaded, as a wait
    // for the lane and leaf locks allows.
    edit(&fixture, "sub", |d| d["token"] = json!("sub-replaced"));
    let error = manager
        .manage_direct_report_warnings("lane", &record, Some(&edge))
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(error.to_string().contains("token is stale"), "{error}");

    // A root designated over manager-not-here agents gains no counted
    // span (#3103), and the designation warns about the tree instead
    // of leaving that load silent (#3129).
    let fixture = Fixture::new();
    put(&fixture, &template, "root");
    lanes(&fixture, &template, "lane", 8);
    put(&fixture, &template, "ninth");
    let manager = fixture.manager();
    assert!(manager.designated_direct_report_warnings("root").is_empty());
    let report = manager.coordinator_set("root").unwrap();
    assert_eq!(report["direct_reports"]["rewired"], json!([]), "{report}");
    let warnings = manager.designated_direct_report_warnings("root");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("has 9 live tree children, but the cap counts only 0"),
        "{warnings:?}"
    );
    assert_eq!(manager.children_count("root"), 0);
}

#[test]
fn direct_report_revive_is_exempt_over_the_cap() {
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
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("worker").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(old.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    let template = template();
    put(&fixture, &template, "coord");
    lanes(&fixture, &template, "lane", 8);
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    // Nine counted reports at the root; revive creates no new load
    // and is not cap-checked.
    manager
        .revive("worker", false, Some(&old.token), Duration::from_secs(30))
        .unwrap();
    assert_eq!(manager.load("worker").unwrap().lifecycle, "running");
}

#[test]
fn direct_report_interactive_roster_brief_never_goes_to_a_replacement_that_won_the_lock_wait() {
    // The headless arm is below and the cloud arm is proved with the
    // cloud fixture, in cloud.rs. Matching tokens queueing normally
    // is the delegate tests above.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();

    let token = manager.load("worker").unwrap().token;
    let holder = manager.lock("worker").unwrap();
    let error = replaced_during_lock_wait(&fixture, holder, "worker", || {
        manager
            .queue_identified_for_generation("worker", "the roster", Some("roster-1"), &token)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
    .unwrap_err();
    assert!(error.contains("was replaced before this send"), "{error}");
    assert!(
        queued(&fixture, "worker").is_empty(),
        "the interactive replacement was queued the roster"
    );
}

#[test]
fn direct_report_headless_roster_brief_never_goes_to_a_replacement_that_won_the_lock_wait() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("sub", &fixture.root, headless(None))
        .unwrap();
    let token = manager.load("sub").unwrap().token;
    let holder = manager.lock("sub").unwrap();
    let error = replaced_during_lock_wait(&fixture, holder, "sub", || {
        manager
            .send_headless_for_generation("sub", "the roster", Some("roster-1"), &token)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
    .unwrap_err();
    assert!(error.contains("was replaced before this send"), "{error}");
    assert!(
        queued(&fixture, "sub").is_empty(),
        "the headless replacement was queued the roster"
    );
}

#[test]
fn direct_report_unowned_lanes_neither_fill_the_cap_nor_qualify_to_take() {
    let template = template();
    // Eight unowned lanes: the root's own start succeeds (#3103).
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    for name in lanes(&fixture, &template, "lane", 8) {
        edit(&fixture, &name, |d| {
            d.as_object_mut().unwrap().remove("managed_by");
        });
    }
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .start_headless("own", &fixture.root, headless(None))
        .unwrap();

    // Eight recorded plus one unowned: taking one recorded and the
    // unowned lane is not two counted reports.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    let names = lanes(&fixture, &template, "lane", 8);
    put(&fixture, &template, "unowned");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Coordinate.\n").unwrap();
    manager.set_start_takes_reports(
        vec![names[0].clone(), "unowned".to_owned()],
        brief,
        sender(),
    );
    let error = manager
        .start_headless("sub", &fixture.root, headless(Some("Coordinate.\n")))
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(error.to_string().contains("not a counted"), "{error}");
    assert!(!directory(&fixture, "sub").exists());
}

#[test]
fn direct_report_refusal_split_fits_or_says_no_single_start_can() {
    let template = template();
    // Twelve at a cap of 8: taking two leaves the source over, so the
    // refusal names six, which leaves a slot for the refused start.
    // Sixteen plus the sub-coordinator cannot fit two caps, and a cap
    // of 1 cannot take the two reports a split start requires; both
    // say so rather than print a start the cap would refuse again.
    for (count, cap, needles, absent) in [
        (
            12,
            8,
            vec![
                "--takes-reports lane-a,lane-b,lane-c,lane-d,lane-e,lane-f",
                "delegate --to SUB lane-a lane-b lane-c lane-d lane-e lane-f \
                 --brief-file BRIEF_FILE",
            ],
            "no single sub-coordinator start",
        ),
        (
            16,
            8,
            vec![
                "no single sub-coordinator start can leave both managers inside \
                 direct_report_cap 8",
                "delegate --to SUB lane-a lane-b lane-c lane-d lane-e lane-f \
                 lane-g lane-h --brief-file BRIEF_FILE",
            ],
            "start SUB",
        ),
        (
            1,
            1,
            vec![
                "no single sub-coordinator start can leave both managers inside \
                 direct_report_cap 1",
                "delegate --to SUB lane-a --brief-file BRIEF_FILE",
            ],
            "start SUB",
        ),
    ] {
        let fixture = Fixture::new();
        put(&fixture, &template, "coord");
        lanes(&fixture, &template, "lane", count.min(8));
        if count > 8 {
            lanes(&fixture, &template, "more", count - 8);
        }
        settings(&fixture, &format!("{{\"direct_report_cap\": {cap}}}"));
        let manager = fixture.manager();
        manager.coordinator_set("coord").unwrap();
        let text = manager
            .start_headless("new-lane", &fixture.root, headless(None))
            .unwrap_err()
            .to_string();
        for needle in needles {
            assert!(text.contains(needle), "{needle} in {text}");
        }
        assert!(!text.contains(absent), "{absent} in {text}");
        assert!(!directory(&fixture, "new-lane").exists());
    }

    // A delegate into an empty destination has no counted report of
    // that destination to take, so the subset comes from the lanes
    // the delegate would have moved.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    managed(&fixture, "sub", "coord");
    let mut names = lanes(&fixture, &template, "lane", 8);
    names.extend(lanes(&fixture, &template, "more", 1));
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.\n").unwrap();
    let text = manager
        .delegate("sub", &names, "Take it.\n", &brief, &sender(), false)
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("manager \"sub\" has 0 effective direct reports")
            && text.contains("no single sub-coordinator start")
            && text.contains(
                "delegate --to SUB lane-a lane-b lane-c lane-d lane-e lane-f \
                 lane-g lane-h --brief-file BRIEF_FILE"
            )
            && !text.contains("start SUB"),
        "{text}"
    );
}

#[test]
fn direct_report_coordinator_replacement_rewires_old_token_reports_only() {
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "coord-old",
        "coord-new",
        "lane-a",
        "lane-b",
        "former",
        "sub",
        "sub-lane",
        "stopped",
        "unowned",
        "foreign",
        "stale-other",
        "stranded-new",
    ] {
        put(&fixture, &template, name);
    }
    edit(&fixture, "coord-old", |d| {
        d["former_tokens"] = json!(["coord-older-generation"]);
    });
    managed(&fixture, "coord-new", "coord-old");
    for name in ["lane-a", "lane-b", "sub", "stopped"] {
        managed(&fixture, name, "coord-old");
    }
    managed(&fixture, "sub-lane", "sub");
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    // A lane from before a revive and a rename: the token, not the
    // name the edge was written with, proves the old generation.
    edit(&fixture, "former", |d| {
        d["managed_by"] = json!({"agent": "coord-before", "registry": registry_text,
            "token": "coord-older-generation", "proof": "harness-ancestry"});
    });
    edit(&fixture, "stopped", |d| d["lifecycle"] = json!("stopped"));
    edit(&fixture, "foreign", |d| {
        d["managed_by"] = json!({"agent": "coord-old", "registry": "/other/registry",
            "token": "coord-old-generation", "proof": "assigned"});
    });
    edit(&fixture, "stale-other", |d| {
        d["managed_by"] = json!({"agent": "gone", "registry": registry_text,
            "token": "gone-1", "proof": "assigned"});
    });
    edit(&fixture, "stranded-new", |d| {
        d["managed_by"] = json!({"agent": "coord-new", "registry": registry_text,
            "token": "coord-new-old", "proof": "assigned"});
    });
    let created = edge(&fixture, "coord-old");
    edit(&fixture, "lane-a", |d| d["created_by"] = created.clone());
    settings(&fixture, "{\"direct_report_cap\": 3}");
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    let report = manager.coordinator_set("coord-new").unwrap();
    assert_eq!(
        report["direct_reports"]["rewired"],
        json!(["former", "lane-a", "lane-b", "stopped", "sub"]),
        "{report}"
    );
    for name in ["former", "lane-a", "lane-b", "stopped", "sub"] {
        assert_eq!(
            document(&fixture, name)["managed_by"],
            edge(&fixture, "coord-new"),
            "{name}"
        );
    }
    // Provenance, the sub-coordinator's own lane, the new root's own
    // edge, and every lane the token does not prove stay as they were:
    // unowned and other-team lanes are never claimed (#3103).
    assert_eq!(document(&fixture, "lane-a")["created_by"], created);
    assert_eq!(document(&fixture, "sub-lane")["managed_by"]["agent"], "sub");
    assert_eq!(
        document(&fixture, "coord-new")["managed_by"]["agent"],
        "coord-old"
    );
    assert!(document(&fixture, "unowned").get("managed_by").is_none());
    assert_eq!(
        document(&fixture, "foreign")["managed_by"]["registry"],
        "/other/registry"
    );
    assert_eq!(
        document(&fixture, "stale-other")["managed_by"]["agent"],
        "gone"
    );
    assert_eq!(
        document(&fixture, "stranded-new")["managed_by"]["token"],
        "coord-new-old"
    );
    // The replaced span counts again, over the cap included, and the
    // set itself warns that the tree shows materially more.
    let warnings = report["direct_report_warnings"].to_string();
    assert!(warnings.contains("live tree children"), "{report}");
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("has 4 effective direct reports (former, lane-a, lane-b, sub)"),
        "{error}"
    );
}

#[test]
fn direct_report_same_name_turnover_rewires_archived_generation() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "lane-a", "lane-b", "unowned"] {
        put(&fixture, &template, name);
    }
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    // The coordinator was revived after its designation, so lanes
    // carry either token, and then stopped: health turnover archives
    // it and starts its name again before designating the replacement.
    edit(&fixture, "coord", |d| {
        d["token"] = json!("coord-revived");
        d["former_tokens"] = json!(["coord-generation"]);
    });
    managed(&fixture, "lane-a", "coord");
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    edit(&fixture, "lane-b", |d| {
        d["managed_by"] = json!({"agent": "coord", "registry": registry_text,
            "token": "coord-revived", "proof": "harness-ancestry"});
    });
    let archive = registry(&fixture).join("archive/coord-coord-revived");
    DirBuilder::new()
        .mode(0o700)
        .create(registry(&fixture).join("archive"))
        .unwrap();
    DirBuilder::new().mode(0o700).create(&archive).unwrap();
    agent::atomic_json(&archive.join("agent.json"), &document(&fixture, "coord")).unwrap();
    fs::remove_dir_all(directory(&fixture, "coord")).unwrap();
    put(&fixture, &template, "coord");
    edit(&fixture, "coord", |d| {
        d["token"] = json!("coord-replacement")
    });
    let report = manager.coordinator_set("coord").unwrap();
    assert_eq!(
        report["direct_reports"]["rewired"],
        json!(["lane-a", "lane-b"]),
        "{report}"
    );
    for name in ["lane-a", "lane-b"] {
        assert_eq!(document(&fixture, name)["managed_by"]["agent"], "coord");
        assert_eq!(
            document(&fixture, name)["managed_by"]["token"],
            "coord-replacement"
        );
    }
    assert!(document(&fixture, "unowned").get("managed_by").is_none());
    assert_eq!(manager.children_count("coord"), 2);
}

#[test]
fn direct_report_tree_children_warn_only_when_materially_uncounted() {
    let template = template();
    // Two uncounted tree children after the start: no warning, because
    // one stray lane beside the subject is not a hidden span.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "free-a");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .start_headless("own", &fixture.root, headless(None))
        .unwrap();
    assert!(
        !manager
            .take_direct_report_warnings()
            .iter()
            .any(|w| w.contains("live tree children")),
        "two uncounted tree children warned"
    );

    // Stranded and other-registry lanes make the tree materially
    // wider than the counted span. The start still succeeds, because
    // unowned lanes count for nobody (#3103), and the warning names
    // the stranded set with its audit and repair commands.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    for name in ["lane-a", "lane-b", "foreign"] {
        put(&fixture, &template, name);
    }
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    for name in ["lane-a", "lane-b"] {
        edit(&fixture, name, |d| {
            d["managed_by"] = json!({"agent": "coord", "registry": registry_text,
                "token": "coord-earlier", "proof": "harness-ancestry"});
        });
    }
    edit(&fixture, "foreign", |d| {
        d["managed_by"] = json!({"agent": "coord", "registry": "/other/registry",
            "token": "coord-generation", "proof": "assigned"});
    });
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    manager
        .start_headless("own", &fixture.root, headless(None))
        .unwrap();
    let warnings = manager.take_direct_report_warnings();
    let warning = warnings
        .iter()
        .find(|w| w.contains("live tree children"))
        .unwrap_or_else(|| panic!("no tree warning in {warnings:?}"));
    assert!(
        warning.contains(
            "manager \"coord\" has 4 live tree children, but the cap counts only 0 \
             recorded direct reports"
        ) && warning.contains("(foreign, lane-a, lane-b, own)")
            && warning.contains("count for nobody")
            && warning.contains("lane-a, lane-b")
            && warning.contains("coordinator repair-reports'")
            && warning.contains("coordinator repair-reports --apply'"),
        "{warning}"
    );
    // The cap off says nothing about the tree either.
    settings(&fixture, "{\"direct_report_cap\": 0}");
    manager
        .start_headless("more", &fixture.root, headless(None))
        .unwrap();
    assert!(manager.take_direct_report_warnings().is_empty());
}

#[test]
fn direct_report_repair_reports_audits_without_writing_then_rewires_stranded_only() {
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "coord",
        "counted",
        "lane-a",
        "lane-b",
        "stopped",
        "unowned",
        "foreign",
        "stale-other",
        "selfish",
    ] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "counted", "coord");
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    for name in ["lane-a", "lane-b", "stopped"] {
        edit(&fixture, name, |d| {
            d["managed_by"] = json!({"agent": "coord", "registry": registry_text,
                "token": "coord-earlier", "proof": "harness-ancestry"});
        });
    }
    // A hand-edited proof is never printed verbatim (#3129 review):
    // only the two proofs an edge can carry reach the report.
    edit(&fixture, "lane-b", |d| {
        d["managed_by"]["proof"] = json!("hand-edited-secret-proof");
    });
    edit(&fixture, "stopped", |d| d["lifecycle"] = json!("stopped"));
    edit(&fixture, "foreign", |d| {
        d["managed_by"] = json!({"agent": "coord", "registry": "/other/registry",
            "token": "coord-earlier", "proof": "assigned"});
    });
    edit(&fixture, "stale-other", |d| {
        d["managed_by"] = json!({"agent": "coord-old", "registry": registry_text,
            "token": "coord-old-1", "proof": "assigned"});
    });
    // A token some readable record still answers to is not stranded, the
    // lane's own token included.
    edit(&fixture, "selfish", |d| {
        d["managed_by"] = json!({"agent": "coord", "registry": registry_text,
            "token": "selfish-generation", "proof": "assigned"});
    });
    settings(&fixture, "{\"direct_report_cap\": 2}");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let contents = |root: &Path| -> BTreeMap<PathBuf, Vec<u8>> {
        all_files(root)
            .into_iter()
            .filter(|path| path.is_file())
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    };
    let before = contents(&registry(&fixture));
    let audit = manager.coordinator_repair_reports(None, false).unwrap();
    assert_eq!(audit["schema"], "agentctl-coordinator-repair-reports/v1");
    assert_eq!(audit["apply"], false);
    assert_eq!(audit["from"], "coord");
    assert_eq!(
        audit["would_rewire"],
        json!(["lane-a", "lane-b", "stopped"]),
        "{audit}"
    );
    assert!(audit.get("rewired").is_none(), "{audit}");
    assert_eq!(audit["stranded"][2]["lifecycle"], "stopped");
    assert_eq!(audit["stranded"][0]["proof"], "harness-ancestry");
    assert_eq!(audit["stranded"][1]["proof"], "unknown", "{audit}");
    assert!(
        !audit.to_string().contains("hand-edited-secret-proof"),
        "{audit}"
    );
    assert_eq!(audit["would_clear_coordinator_edge"], false, "{audit}");
    assert!(
        audit["stranded"][0]["edge_token"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"),
        "a stale token is a marker, never a value: {audit}"
    );
    assert_eq!(
        audit["counts"],
        json!({"counted_before": 1, "counted_after": 3,
               "tree_children_before": 7, "tree_children_after": 7}),
        "{audit}"
    );
    assert_eq!(
        audit["uncounted_tree_children"],
        json!([
            "foreign",
            "lane-a",
            "lane-b",
            "selfish",
            "stale-other",
            "unowned"
        ])
    );
    assert!(
        audit["repair_command"]
            .as_str()
            .unwrap()
            .ends_with("coordinator repair-reports --apply"),
        "{audit}"
    );
    assert!(
        audit["warnings"].to_string().contains("live tree children"),
        "{audit}"
    );
    assert_eq!(
        contents(&registry(&fixture)),
        before,
        "the audit wrote a file or a lock"
    );
    // A `--from OLD` report warns about OLD's set with OLD's
    // commands, never the designated name's stranded subset, even
    // while both stand in the same uncounted tree (#3129 review).
    let old = manager
        .coordinator_repair_reports(Some("coord-old"), false)
        .unwrap();
    assert_eq!(old["would_rewire"], json!(["stale-other"]), "{old}");
    let warnings = old["warnings"].to_string();
    assert!(
        warnings.contains("1 of them names \\\"coord-old\\\"")
            && warnings.contains("coordinator repair-reports --from coord-old'")
            && warnings.contains("coordinator repair-reports --from coord-old --apply'"),
        "{old}"
    );
    assert!(
        !warnings.contains("name this coordinator"),
        "the --from warning named the default set: {old}"
    );

    // The apply rewires the stranded set over the cap rather than
    // refusing, and claims nothing else.
    let applied = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(applied["rewired"], json!(["lane-a", "lane-b", "stopped"]));
    assert_eq!(applied["failed"], json!([]));
    assert_eq!(applied["counts"]["counted_after"], 3, "{applied}");
    for name in ["lane-a", "lane-b", "stopped"] {
        assert_eq!(
            document(&fixture, name)["managed_by"],
            edge(&fixture, "coord")
        );
    }
    assert!(document(&fixture, "unowned").get("managed_by").is_none());
    assert_eq!(
        document(&fixture, "foreign")["managed_by"]["registry"],
        "/other/registry"
    );
    assert_eq!(
        document(&fixture, "stale-other")["managed_by"]["agent"],
        "coord-old"
    );
    assert_eq!(
        document(&fixture, "selfish")["managed_by"]["token"],
        "selfish-generation"
    );
    // Repeating it is safe, and the repaired span now counts.
    let again = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(again["rewired"], json!([]), "{again}");
    let error = manager
        .start_headless("new-lane", &fixture.root, headless(None))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("has 3 effective direct reports (counted, lane-a, lane-b)"),
        "{error}"
    );

    // A different-name handover from before the rewire existed is
    // repaired by the literal name its edges carry, registered or not.
    let old = manager
        .coordinator_repair_reports(Some("coord-old"), false)
        .unwrap();
    assert_eq!(old["would_rewire"], json!(["stale-other"]), "{old}");
    assert!(
        old["repair_command"]
            .as_str()
            .unwrap()
            .ends_with("coordinator repair-reports --from coord-old --apply"),
        "{old}"
    );
    let old = manager
        .coordinator_repair_reports(Some("coord-old"), true)
        .unwrap();
    assert_eq!(old["rewired"], json!(["stale-other"]));
    assert_eq!(
        document(&fixture, "stale-other")["managed_by"],
        edge(&fixture, "coord")
    );

    // Nobody to answer to, and a name no edge could carry, refuse.
    let fixture = Fixture::new();
    put(&fixture, &template, "coord");
    let manager = fixture.manager();
    let error = manager.coordinator_repair_reports(None, false).unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(
        error.to_string().contains("no designated coordinator"),
        "{error}"
    );
    manager.coordinator_set("coord").unwrap();
    let error = manager
        .coordinator_repair_reports(Some("Not A Name"), false)
        .unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
}

#[test]
fn direct_report_tree_warning_judges_the_tree_a_delegate_leaves() {
    // Three unowned lanes hang at the root, and the delegate moves
    // exactly them: the tree it leaves is not wider than the counted
    // span, so no warning names the tree it started from.
    let fixture = Fixture::new();
    let template = template();
    put(&fixture, &template, "coord");
    put(&fixture, &template, "sub");
    managed(&fixture, "sub", "coord");
    let names: Vec<String> = ["free-a", "free-b", "free-c"]
        .iter()
        .map(|name| {
            put(&fixture, &template, name);
            (*name).to_owned()
        })
        .collect();
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take the free lanes.\n").unwrap();
    let dry = manager
        .delegate(
            "sub",
            &names,
            "Take the free lanes.\n",
            &brief,
            &sender(),
            true,
        )
        .unwrap();
    assert!(
        !dry["warnings"].to_string().contains("live tree children"),
        "{dry}"
    );
}

/// The warnings one report carries, as the lines an operator reads.
fn warnings_text(report: &Value, key: &str) -> String {
    report[key]
        .as_array()
        .map(|warnings| {
            warnings
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Run the sub-coordinator split a warning printed (#3129 review):
/// its manager and its `--takes-reports` subset come out of the text
/// itself, with the manager explicit as the printed start spells it,
/// because guidance the strict cycle checks would refuse is exactly
/// the defect. Only the launch choices the text leaves as
/// placeholders are the test's own.
fn run_printed_split(
    fixture: &Fixture,
    manager: &ManagedAgents<'_, Fake>,
    warnings: &str,
    sub: &str,
) -> Value {
    let word = |flag: &str| -> String {
        warnings
            .split_once(flag)
            .unwrap_or_else(|| panic!("no {flag} in {warnings}"))
            .1
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ','))
            .collect()
    };
    let source = word("--managed-by ");
    let names: Vec<String> = word("--takes-reports ")
        .split(',')
        .map(str::to_owned)
        .collect();
    let brief = fixture.root.join(format!("{sub}-brief.md"));
    let text = "Coordinate the split lanes.\n";
    fs::write(&brief, text).unwrap();
    manager.set_start_managed_by(sub, Some(&source)).unwrap();
    manager.set_start_takes_reports(
        names.clone(),
        brief,
        crate::sender_header::Sender::Agent(source),
    );
    let started = manager
        .start_headless(sub, &fixture.root, headless(Some(text)))
        .unwrap_or_else(|error| panic!("the printed split refused: {error}\n{warnings}"));
    assert_eq!(started["delegation"]["moved"], json!(names), "{started}");
    started
}

#[test]
fn direct_report_nested_promotion_clears_the_cycle_and_the_printed_split_runs() {
    // Root, sub-coordinator, and a lane under the sub (#3129 review):
    // promoting that lane rewires the sub to it, and the lane's own
    // edge back to the sub would close a raw cycle the split the
    // warning prints then refuses.
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "coord-old",
        "coord-new",
        "aaa-sub",
        "lane-a",
        "lane-b",
        "lane-c",
    ] {
        put(&fixture, &template, name);
    }
    for name in ["aaa-sub", "lane-a", "lane-b", "lane-c"] {
        managed(&fixture, name, "coord-old");
    }
    managed(&fixture, "coord-new", "aaa-sub");
    settings(&fixture, "{\"direct_report_cap\": 3}");
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    // Even a self-referential old coordinator is never claimed.
    managed(&fixture, "coord-old", "coord-old");
    edit(&fixture, "coord-old", |d| d["lifecycle"] = json!("stopped"));
    let report = manager.coordinator_set("coord-new").unwrap();
    assert_eq!(
        report["direct_reports"]["rewired"],
        json!(["aaa-sub", "lane-a", "lane-b", "lane-c"]),
        "{report}"
    );
    assert_eq!(
        report["direct_reports"]["coordinator_edge_cleared"], true,
        "{report}"
    );
    assert!(document(&fixture, "coord-new").get("managed_by").is_none());
    assert_eq!(
        document(&fixture, "coord-old")["managed_by"]["agent"],
        "coord-old",
        "the old coordinator itself kept its edge"
    );
    let warnings = warnings_text(&report, "direct_report_warnings");
    assert!(warnings.contains("over direct_report_cap 3"), "{warnings}");
    run_printed_split(&fixture, &manager, &warnings, "split-sub");
    assert_eq!(
        document(&fixture, "aaa-sub")["managed_by"]["agent"],
        "split-sub"
    );
    assert_eq!(
        document(&fixture, "split-sub")["managed_by"]["agent"],
        "coord-new"
    );
}

/// One lane stranded on `from` in this registry, its token answered
/// by no readable record.
fn strand(fixture: &Fixture, name: &str, from: &str) {
    let registry_text = fs::canonicalize(registry(fixture))
        .unwrap()
        .display()
        .to_string();
    edit(fixture, name, |d| {
        d["managed_by"] = json!({"agent": from, "registry": registry_text,
            "token": format!("{from}-earlier"), "proof": "harness-ancestry"});
    });
}

#[test]
fn direct_report_repair_of_a_stranded_manager_clears_the_cycle_and_the_split_runs() {
    // The repair twin of the nested promotion (#3129 review): the
    // designated coordinator's recorded manager is itself a stranded
    // lane, so rewiring that lane to the coordinator alone would
    // close the loop the printed split refuses.
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "aaa-lane", "lane-b", "lane-c", "lane-d"] {
        put(&fixture, &template, name);
    }
    for name in ["aaa-lane", "lane-b", "lane-c", "lane-d"] {
        strand(&fixture, name, "coord");
    }
    settings(&fixture, "{\"direct_report_cap\": 3}");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    managed(&fixture, "coord", "aaa-lane");
    let audit = manager.coordinator_repair_reports(None, false).unwrap();
    assert_eq!(
        audit["would_rewire"],
        json!(["aaa-lane", "lane-b", "lane-c", "lane-d"]),
        "{audit}"
    );
    assert_eq!(audit["would_clear_coordinator_edge"], true, "{audit}");
    assert_eq!(audit["counts"]["counted_after"], 4, "{audit}");
    assert_eq!(
        document(&fixture, "coord")["managed_by"]["agent"],
        "aaa-lane"
    );

    let applied = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(
        applied["rewired"],
        json!(["aaa-lane", "lane-b", "lane-c", "lane-d"]),
        "{applied}"
    );
    assert_eq!(applied["coordinator_edge_cleared"], true, "{applied}");
    assert_eq!(applied["failed"], json!([]));
    assert!(document(&fixture, "coord").get("managed_by").is_none());
    let warnings = warnings_text(&applied, "warnings");
    assert!(warnings.contains("over direct_report_cap 3"), "{warnings}");
    run_printed_split(&fixture, &manager, &warnings, "split-sub");
    assert_eq!(
        document(&fixture, "aaa-lane")["managed_by"]["agent"],
        "split-sub"
    );
}

#[test]
fn direct_report_repair_apply_refuses_while_a_record_is_unreadable() {
    // No readable record answers to the stale token is all the audit
    // proves (#3129 review): the corrupt record might, former tokens
    // included, so `--apply` guesses nothing and writes nothing,
    // while the audit still names the set beside it.
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "lane-a", "broken"] {
        put(&fixture, &template, name);
    }
    strand(&fixture, "lane-a", "coord");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    fs::write(
        directory(&fixture, "broken").join("agent.json"),
        "not json\n",
    )
    .unwrap();
    let audit = manager.coordinator_repair_reports(None, false).unwrap();
    assert_eq!(audit["would_rewire"], json!(["lane-a"]), "{audit}");
    assert_eq!(audit["unreadable"], json!(["broken"]), "{audit}");
    let error = manager.coordinator_repair_reports(None, true).unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    let text = error.to_string();
    assert!(
        text.contains("broken") && text.contains("might answer") && text.contains("doctor"),
        "{text}"
    );
    assert_eq!(
        document(&fixture, "lane-a")["managed_by"]["token"],
        "coord-earlier",
        "the refusal wrote an edge"
    );
    // Readable again, the same command repairs it.
    put(&fixture, &template, "broken");
    let applied = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(applied["rewired"], json!(["lane-a"]), "{applied}");
}

#[test]
fn direct_report_repair_names_a_failed_write_and_a_repeat_finishes_it() {
    // A lane whose directory cannot be written is named in `failed`
    // while the rest move (#3129 review), which the CLI turns into
    // exit 1; the repeat plans only what is left.
    let template = template();
    let fixture = Fixture::new();
    for name in ["coord", "lane-a", "lane-b"] {
        put(&fixture, &template, name);
    }
    strand(&fixture, "lane-a", "coord");
    strand(&fixture, "lane-b", "coord");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    fs::set_permissions(
        directory(&fixture, "lane-b"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let applied = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(applied["rewired"], json!(["lane-a"]), "{applied}");
    assert_eq!(applied["failed"][0]["name"], "lane-b", "{applied}");
    assert!(
        !applied["failed"][0]["error"].as_str().unwrap().is_empty(),
        "{applied}"
    );
    assert_eq!(applied["counts"]["counted_after"], 1, "{applied}");
    fs::set_permissions(
        directory(&fixture, "lane-b"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let again = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(again["rewired"], json!(["lane-b"]), "{again}");
    assert_eq!(again["failed"], json!([]));

    // The coordinator's own cycle-clearing write can fail the same
    // way, and then no lane is stranded any more: the repeat must
    // still find the cycle its plan no longer names and clear it.
    let fixture = Fixture::new();
    for name in ["coord", "aaa-lane", "lane-b"] {
        put(&fixture, &template, name);
    }
    strand(&fixture, "aaa-lane", "coord");
    strand(&fixture, "lane-b", "coord");
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    managed(&fixture, "coord", "aaa-lane");
    fs::set_permissions(
        directory(&fixture, "coord"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let applied = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(
        applied["rewired"],
        json!(["aaa-lane", "lane-b"]),
        "{applied}"
    );
    assert_eq!(applied["coordinator_edge_cleared"], false, "{applied}");
    assert_eq!(applied["failed"][0]["name"], "coord", "{applied}");
    fs::set_permissions(
        directory(&fixture, "coord"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let again = manager.coordinator_repair_reports(None, true).unwrap();
    assert_eq!(again["rewired"], json!([]), "{again}");
    assert_eq!(again["coordinator_edge_cleared"], true, "{again}");
    assert!(document(&fixture, "coord").get("managed_by").is_none());
}

#[test]
fn direct_report_stop_handover_and_as_coordinator_rewire_the_old_reports() {
    // The paths that shared the set seam without a direct test
    // (#3129 review): the stop guard `stop --handover-to` runs on
    // both CLIs, and an adopt's `--as-coordinator`.
    let template = template();
    let fixture = Fixture::new();
    for name in ["coord-old", "coord-new", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "lane", "coord-old");
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    let mut options = StopOptions::default();
    let handed = crate::cli::guard_designated_coordinator_stop(
        &manager,
        "coord-old",
        Some("coord-new"),
        false,
        &mut options,
    );
    assert!(matches!(handed, Ok(true)));
    assert_eq!(
        options.expected_token.as_deref(),
        Some("coord-old-generation"),
        "the guard pinned the generation it judged"
    );
    assert_eq!(
        document(&fixture, "lane")["managed_by"],
        edge(&fixture, "coord-new")
    );
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new")
    );

    let fixture = Fixture::new();
    for name in ["coord-old", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "lane", "coord-old");
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("owned"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let mut result = manager.adopt("foreign", fixture.adopt_options()).unwrap();
    manager.designate_after(&mut result, "foreign", true);
    assert_eq!(
        result["coordinator"]["direct_reports"]["rewired"],
        json!(["lane"]),
        "{result}"
    );
    assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "foreign");
    assert_eq!(manager.children_count("foreign"), 1);
}

#[test]
fn direct_report_adopt_and_a_real_delegate_carry_the_tree_warning() {
    // Adopt is a named warning path in the guide, and the delegate
    // warning was pinned on a dry run only (#3129 review).
    let template = template();
    let fixture = Fixture::new();
    for name in ["coord", "free-a", "free-b"] {
        put(&fixture, &template, name);
    }
    let manager = fixture.manager();
    manager.coordinator_set("coord").unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("owned"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let result = manager.adopt("foreign", fixture.adopt_options()).unwrap();
    let warnings = warnings_text(&result, "direct_report_warnings");
    assert!(
        warnings.contains("manager \"coord\" has 3 live tree children, but the cap counts only 0")
            && warnings.contains("(foreign, free-a, free-b)"),
        "{result}"
    );

    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("sub", &fixture.root, headless(None))
        .unwrap();
    for name in ["coord", "free-a", "free-b", "free-c", "free-d"] {
        put(&fixture, &template, name);
    }
    manager.coordinator_set("coord").unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take one free lane.\n").unwrap();
    let result = manager
        .delegate(
            "sub",
            &["free-a".to_owned()],
            "Take one free lane.\n",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(result["moved"], json!(["free-a"]), "{result}");
    let warnings = warnings_text(&result, "warnings");
    assert!(
        warnings.contains("manager \"coord\" has 4 live tree children")
            && warnings.contains("(free-b, free-c, free-d, sub)"),
        "{result}"
    );
    assert_eq!(queued(&fixture, "sub").len(), 1);
}

#[test]
fn direct_report_health_turnover_itself_rewires_the_stopped_coordinators_reports() {
    // `turnover_coordinator` itself, not a synthetic archive beside
    // `coordinator_set` (#3129 review): it stops the coordinator,
    // which archives it, starts its name again from the profile, and
    // designates the replacement.
    use crate::agent_watch::{ManagedNotifier, Notifier as _};
    let fixture = Fixture::new();
    let template = template();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.start(None);
    put(&fixture, &template, "lane");
    let old_token = document(&fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    edit(&fixture, "lane", |d| {
        d["managed_by"] = json!({"agent": "worker", "registry": registry_text,
            "token": old_token, "proof": "harness-ancestry"});
    });
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let profiles = fixture.root.join(".agentctl");
    agent::create_private_directory(&profiles, "test launch profiles", false, false).unwrap();
    agent::atomic_json(
        &profiles.join("profiles.json"),
        &json!({"schema": "agentctl-profiles/v1", "profiles": {
            "coordinator": {"harness": "codex", "mode": "interactive",
                "argv": ["--yolo"]}
        }}),
    )
    .unwrap();
    let mut notifier = ManagedNotifier::new(&fixture.client, &registry(&fixture));
    let report = notifier
        .turnover_coordinator("worker", "coordinator", &json!({"dead": true}))
        .unwrap();
    assert_eq!(
        report["designated"]["direct_reports"]["rewired"],
        json!(["lane"]),
        "{report}"
    );
    let new_token = document(&fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(new_token, old_token);
    assert_eq!(document(&fixture, "lane")["managed_by"]["token"], new_token);
    assert_eq!(manager.children_count("worker"), 1);
}

#[test]
fn direct_report_a_set_and_a_repair_take_binding_before_designation() {
    // The one global order (#3135 review): a tree move holding the
    // chat-binding lock while it waits for designation must not meet
    // a set holding designation while it waits for binding. With
    // binding held here, neither command may have taken designation
    // yet, which a try-lock on its file proves directly.
    let template = template();
    for repair in [false, true] {
        let fixture = Fixture::new();
        for name in ["coord-old", "coord-new", "lane"] {
            put(&fixture, &template, name);
        }
        managed(&fixture, "lane", "coord-old");
        let manager = fixture.manager();
        manager.coordinator_set("coord-old").unwrap();
        if repair {
            strand(&fixture, "lane", "coord-old");
        }
        let binding = chat_binding_lock(&registry(&fixture)).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let result = if repair {
                    fixture
                        .manager()
                        .coordinator_repair_reports(None, true)
                        .map(|_| ())
                } else {
                    fixture.manager().coordinator_set("coord-new").map(|_| ())
                };
                sender
                    .send(result.map_err(|error| error.to_string()))
                    .unwrap();
            });
            assert!(receiver.recv_timeout(Duration::from_millis(200)).is_err());
            let designation = agent::open_private_lock(
                &registry(&fixture).join(".coordinator.lock"),
                "coordinator designation lock",
            )
            .unwrap();
            assert!(
                fs2::FileExt::try_lock_exclusive(&designation).is_ok(),
                "repair {repair}: designation was taken under a held binding lock"
            );
            fs2::FileExt::unlock(&designation).unwrap();
            drop(binding);
            assert_eq!(receiver.recv().unwrap(), Ok(()));
        });
    }
}

#[test]
fn direct_report_a_live_alias_beside_a_lane_does_not_hang_the_rewire() {
    // A sorted lock set over records must lock exact names (#3129,
    // #3135). Here lane-a is both a live record and a live alias of
    // lane-b, so the alias-resolving lock would take lane-b's flock
    // for lane-a and then wait on itself at lane-b, with no timeout
    // anywhere in the flock. The snapshot read records, never old
    // names, and the rewire locks the records it read. The thread
    // is detached and the receive is bounded, because a scoped join
    // would turn the hang back into a hung suite.
    let template = template();
    for repair in [false, true] {
        let fixture = Arc::new(Fixture::new());
        for name in ["coord-old", "coord-new", "lane-a", "lane-b"] {
            put(&fixture, &template, name);
        }
        managed(&fixture, "lane-a", "coord-old");
        managed(&fixture, "lane-b", "coord-old");
        let manager = fixture.manager();
        manager
            .coordinator_set_in("coord-old", &fixture.root.join("none"))
            .unwrap();
        if repair {
            strand(&fixture, "lane-a", "coord-old");
            strand(&fixture, "lane-b", "coord-old");
        }
        let aliases = registry(&fixture).join("aliases");
        fs::create_dir_all(&aliases).unwrap();
        agent::atomic_json(
            &aliases.join("lane-a.json"),
            &json!({"schema": "agentctl-alias/v1", "old": "lane-a", "new": "lane-b",
                    "token": "lane-b-generation", "created": 1.0, "expires": 9_999_999_999.0}),
        )
        .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let waiting = Arc::clone(&fixture);
        std::thread::spawn(move || {
            let result = if repair {
                waiting.manager().coordinator_repair_reports(None, true)
            } else {
                waiting
                    .manager()
                    .coordinator_set_in("coord-new", &waiting.root.join("none"))
            };
            let _ = sender.send(result.map_err(|error| error.to_string()));
        });
        let done = receiver
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| panic!("repair {repair}: the rewire hung on its own alias"))
            .unwrap_or_else(|error| panic!("repair {repair}: the rewire refused: {error}"));
        let rewired = if repair {
            &done["rewired"]
        } else {
            &done["direct_reports"]["rewired"]
        };
        assert_eq!(
            rewired,
            &json!(["lane-a", "lane-b"]),
            "repair {repair}: {done}"
        );
        let target = if repair { "coord-old" } else { "coord-new" };
        for name in ["lane-a", "lane-b"] {
            assert_eq!(
                document(&fixture, name)["managed_by"]["agent"],
                target,
                "repair {repair}: {name}"
            );
        }
        assert!(aliases.join("lane-a.json").exists(), "repair {repair}");
    }
}
