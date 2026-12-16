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
    // The warning before the cap carries the fitted split (#3128),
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
        // Creating the sub-coordinator comes first (#3128): delegate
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
    // The split names the full destination, not the caller (#3128).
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
                // count that fits (#3128), on the caller's own start.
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

    // A root designated over manager-not-here agents gains no span (#3103).
    let fixture = Fixture::new();
    put(&fixture, &template, "root");
    lanes(&fixture, &template, "lane", 8);
    put(&fixture, &template, "ninth");
    let manager = fixture.manager();
    assert!(manager.designated_direct_report_warnings("root").is_empty());
    manager.coordinator_set("root").unwrap();
    assert!(manager.designated_direct_report_warnings("root").is_empty());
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
