//! #1340 agent-model-unknown: the model the harness itself recorded is
//! captured once into `resolved_model` and read back; an older record
//! without it still loads.

use super::herdr_compatibility::{Clock, MuseEditor};
use super::*;

#[test]
fn capture_reads_the_model_the_harness_recorded_once() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = manager.load("worker").unwrap();
    assert_eq!(record.model, None);
    assert_eq!(record.resolved_model, None);
    let session = record
        .effective_native_session()
        .map(|native| native.value)
        .or_else(|| record.session_value.clone())
        .expect("a started Claude Code agent is pinned to its conversation");
    let home = fixture.root.join("claude-home");
    TEST_HARNESS_HOME.with(|slot| *slot.borrow_mut() = Some(home.clone()));
    let project: String = fixture
        .root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let directory = home.join(".claude/projects").join(project);
    fs::create_dir_all(&directory).unwrap();
    let transcript = directory.join(format!("{session}.jsonl"));
    fs::write(
        &transcript,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n\
         {\"type\":\"assistant\",\"message\":{\"model\":\"claude-resolved-1\",\"content\":[]}}\n",
    )
    .unwrap();
    record.capture_resolved_model();
    assert_eq!(record.resolved_model.as_deref(), Some("claude-resolved-1"));
    // Once held it is never re-read: a later transcript names another model.
    fs::write(
        &transcript,
        "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-other-2\",\"content\":[]}}\n",
    )
    .unwrap();
    record.capture_resolved_model();
    assert_eq!(record.resolved_model.as_deref(), Some("claude-resolved-1"));
    TEST_HARNESS_HOME.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn a_record_without_resolved_model_still_loads() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                model: Some("claude-declared-1".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = manager.load("worker").unwrap();
    assert_eq!(record.model.as_deref(), Some("claude-declared-1"));
    let mut value = serde_json::to_value(&record).unwrap();
    value.as_object_mut().unwrap().remove("resolved_model");
    let older: AgentRecord = serde_json::from_value(value).unwrap();
    assert_eq!(older.resolved_model, None);
    assert_eq!(older.model.as_deref(), Some("claude-declared-1"));
    // And the status row a reader sees names the declared model.
    let status = manager.status("worker").unwrap();
    assert_eq!(status["model"], "claude-declared-1");
}

/// One idle Muse worker on its own pane, for #2988 live model tests.
fn live_muse<'a>(fixture: &'a Fixture, pane: &str) -> ManagedAgents<'a, Fake> {
    fixture.use_pane(pane);
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                model: Some("model-first".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = manager.load("worker").unwrap();
    record.resolved_model = Some("model-first".to_owned());
    manager.save(&record).unwrap();
    *fixture.client.status.lock().unwrap() = Some("done".to_owned());
    let mut editor = MuseEditor::new("YOLO", false, None);
    editor.model = "model-first".to_owned();
    *fixture.client.muse_editor.lock().unwrap() = Some(editor);
    manager
}

fn live_input(fixture: &Fixture) -> (usize, Vec<String>) {
    (
        fixture.client.literal_pastes.lock().unwrap().len(),
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, key)| key.clone())
            .collect(),
    )
}

#[test]
fn a_live_muse_model_switch_is_proved_and_recorded_at_once() {
    let fixture = Fixture::new();
    let manager = live_muse(&fixture, "live-model-success");
    fixture
        .client
        .muse_editor
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .model_answer = Some("model-second-resolved".to_owned());
    let result = manager
        .set_model_live_with_runtime("worker", "model-second", &Clock::default())
        .unwrap();
    assert_eq!(result["live"], true);
    assert_eq!(result["model"], "model-second");
    assert_eq!(result["effective_model"], "model-second-resolved");
    assert_eq!(result["previous_model"], "model-first");
    assert_eq!(live_input(&fixture), (1, vec!["Enter".to_owned()]));
    assert!(fixture.client.literal_pastes.lock().unwrap()[0]
        .1
        .contains("/model model-second"));
    let record = manager.load("worker").unwrap();
    assert_eq!(record.model_override.as_deref(), Some("model-second"));
    assert_eq!(
        record.resolved_model.as_deref(),
        Some("model-second-resolved")
    );
    assert_eq!(record.effective_reasoning_effort.as_deref(), Some("high"));
    for row in [
        manager.status("worker").unwrap(),
        manager.list().unwrap()[0].clone(),
    ] {
        assert_eq!(row["declared_model"], "model-second");
        assert_eq!(row["effective_model"], "model-second-resolved");
        assert_eq!(row["resolved_model"], "model-second-resolved");
    }
}

#[test]
fn a_live_model_already_in_the_footer_types_nothing() {
    let fixture = Fixture::new();
    let manager = live_muse(&fixture, "live-model-same");
    let result = manager
        .set_model_live_with_runtime("worker", "model-first", &Clock::default())
        .unwrap();
    assert_eq!(result["live"], true);
    assert_eq!(live_input(&fixture), (0, Vec::<String>::new()));
    assert_eq!(
        manager.load("worker").unwrap().model_override.as_deref(),
        Some("model-first")
    );
}

#[test]
fn live_model_preflight_refusals_type_nothing_and_save_nothing() {
    for case in [
        "working",
        "draft",
        "queued",
        "inflight",
        "queued-ui",
        "paused",
        "unreachable",
        "truncated",
    ] {
        let fixture = Fixture::new();
        let manager = live_muse(&fixture, &format!("live-model-{case}"));
        match case {
            "working" => {
                fixture
                    .client
                    .muse_editor
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .busy = true
            }
            "draft" => fixture
                .client
                .muse_editor
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .draft("a person is typing"),
            "queued" => {
                agent::enqueue(
                    &manager.queue("worker").unwrap(),
                    "waiting",
                    Some("waiting"),
                )
                .unwrap();
            }
            "inflight" => {
                let directory = manager.queue("worker").unwrap().join("inflight");
                fs::create_dir_all(&directory).unwrap();
                agent::atomic_json(&directory.join("waiting.json"), &json!({"id": "waiting"}))
                    .unwrap();
            }
            "queued-ui" => fixture
                .client
                .muse_editor
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .show("◆ Queued input\n  └ waiting"),
            "paused" => {
                let mut record = manager.load("worker").unwrap();
                record.paused = true;
                manager.save(&record).unwrap();
            }
            "unreachable" => fixture.client.fail_read.store(true, Ordering::Relaxed),
            "truncated" => {
                fixture
                    .client
                    .muse_editor
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .model = "model-…".to_owned()
            }
            _ => unreachable!(),
        }
        let error = manager
            .set_model_live_with_runtime("worker", "model-second", &Clock::default())
            .unwrap_err();
        assert!(
            error.to_string().contains("metadata was not updated"),
            "{case}: {error}"
        );
        assert_eq!(live_input(&fixture), (0, Vec::<String>::new()), "{case}");
        let record = manager.load("worker").unwrap();
        assert_eq!(record.model_override, None, "{case}");
        assert_eq!(
            record.resolved_model.as_deref(),
            Some("model-first"),
            "{case}"
        );
    }
}

#[test]
fn a_live_model_refusal_and_an_unproved_switch_save_no_metadata() {
    for (case, needle) in [
        ("unavailable", "not available"),
        ("unproved", "uncertain"),
        ("ignored", "uncertain"),
    ] {
        let fixture = Fixture::new();
        let manager = live_muse(&fixture, &format!("live-model-{case}"));
        {
            let mut editor = fixture.client.muse_editor.lock().unwrap();
            let editor = editor.as_mut().unwrap();
            editor.model_unavailable = case == "unavailable";
            editor.model_unproved = case == "unproved";
            editor.ignore_enter = case == "ignored";
        }
        let error = manager
            .set_model_live_with_runtime("worker", "model-second", &Clock::default())
            .unwrap_err();
        assert!(error.to_string().contains(needle), "{case}: {error}");
        assert!(
            error.to_string().contains("metadata was not updated"),
            "{case}: {error}"
        );
        assert_eq!(
            live_input(&fixture),
            (1, vec!["Enter".to_owned()]),
            "{case}"
        );
        let record = manager.load("worker").unwrap();
        assert_eq!(record.model_override, None, "{case}");
        assert_eq!(
            record.resolved_model.as_deref(),
            Some("model-first"),
            "{case}"
        );
    }
}

#[test]
fn live_model_refuses_unproved_harnesses_and_headless_by_name() {
    for harness in ["claude", "codex"] {
        let fixture = Fixture::new();
        fixture.use_pane(&format!("live-model-{harness}"));
        let manager = fixture.manager();
        manager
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
        let error = manager
            .set_model_live_with_runtime("worker", "model-second", &Clock::default())
            .unwrap_err();
        assert!(error.to_string().contains(harness), "{error}");
        assert!(error.to_string().contains("restart"), "{error}");
        assert_eq!(manager.load("worker").unwrap().model_override, None);
    }
    let fixture = Fixture::new();
    let manager = live_muse(&fixture, "live-model-headless");
    let mut record = manager.load("worker").unwrap();
    record.adapter = crate::headless::ADAPTER.to_owned();
    record.mode = "headless".to_owned();
    record.custom_process_identity = None;
    manager.save(&record).unwrap();
    let error = manager
        .set_model_live_with_runtime("worker", "model-second", &Clock::default())
        .unwrap_err();
    assert!(error.to_string().contains("headless"), "{error}");
    assert_eq!(live_input(&fixture), (0, Vec::<String>::new()));
}

#[test]
fn live_model_menu_picker_and_ambiguous_answers_are_uncertain() {
    for case in ["menu", "picker", "two-answers"] {
        let fixture = Fixture::new();
        let manager = live_muse(&fixture, &format!("live-model-{case}"));
        {
            let mut editor = fixture.client.muse_editor.lock().unwrap();
            let editor = editor.as_mut().unwrap();
            editor.model_menu = case == "menu";
            editor.model_picker = case == "picker";
            if case == "two-answers" {
                editor.model_extra_answer = Some("model-other".to_owned());
            }
        }
        let error = manager
            .set_model_live_with_runtime("worker", "model-second", &Clock::default())
            .unwrap_err();
        assert!(error.to_string().contains("uncertain"), "{case}: {error}");
        assert!(
            error.to_string().contains("metadata was not updated"),
            "{case}: {error}"
        );
        let expected_keys = if case == "menu" {
            Vec::<String>::new()
        } else {
            vec!["Enter".to_owned()]
        };
        assert_eq!(live_input(&fixture), (1, expected_keys), "{case}");
        assert_eq!(
            manager.load("worker").unwrap().model_override,
            None,
            "{case}"
        );
    }
}

#[test]
fn a_live_exact_model_may_show_a_display_label_footer() {
    // Real agentctl smoke, 2026-12-11 ET: the answer named the exact model
    // and the footer showed only its display label.
    let fixture = Fixture::new();
    let manager = live_muse(&fixture, "live-model-label");
    fixture
        .client
        .muse_editor
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .model_footer = Some("model-second-label".to_owned());
    let result = manager
        .set_model_live_with_runtime("worker", "model-second", &Clock::default())
        .unwrap();
    assert_eq!(result["effective_model"], "model-second");
    assert!(result["evidence"]
        .as_str()
        .unwrap()
        .contains("model-second-label"));
}

#[test]
fn a_live_model_answer_bound_to_another_request_is_uncertain() {
    let fixture = Fixture::new();
    let manager = live_muse(&fixture, "live-model-other");
    {
        let mut editor = fixture.client.muse_editor.lock().unwrap();
        let editor = editor.as_mut().unwrap();
        editor.model_answer = Some("model-other".to_owned());
        editor.model_footer = Some("model-other".to_owned());
    }
    let error = manager
        .set_model_live_with_runtime("worker", "model-second", &Clock::default())
        .unwrap_err();
    assert!(error.to_string().contains("uncertain"), "{error}");
    assert_eq!(manager.load("worker").unwrap().model_override, None);
}
