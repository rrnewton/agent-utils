//! #2990 agentctl-idle-measurement: row clocks, explicit nulls, the
//! headless event reduction and the bounded timeline.

use super::*;
use crate::harness::transcript::TurnEnd;
use crate::idle::Measurement;
use crate::subagents::idle_rows::{headless_measurement, idle_timeline};

fn event(seq: u64, ts: u64, kind: &str, data: Value) -> crate::headless::events::Event {
    crate::headless::events::Event {
        v: 1,
        seq,
        id: format!("evt-1-{seq}"),
        ts,
        agent: "worker".to_owned(),
        generation: 1,
        session: None,
        turn: 1,
        causation: None,
        kind: kind.to_owned(),
        data,
    }
}

#[test]
fn headless_ends_are_exact_and_open_work_nulls_idle() {
    let events = vec![
        event(1, 100_000, "turn.started", json!({})),
        event(
            2,
            400_000,
            "turn.completed",
            json!({"outcome": "interrupted"}),
        ),
    ];
    let measured = headless_measurement(1_000.0, "idle", &events);
    assert_eq!(measured.last_turn_end_at, Some(400.0));
    assert_eq!(
        measured.last_turn_end_outcome.as_deref(),
        Some("interrupted")
    );
    assert_eq!(measured.idle_seconds, Some(600.0));
    assert_eq!(measured.idle_source.as_deref(), Some("headless-events"));
    // Only the wrapper's idle/done measures idle.
    assert_eq!(
        headless_measurement(1_000.0, "dead", &events).idle_seconds,
        None
    );
    for (kind, data) in [
        ("turn.started", json!({})),
        ("input.started", json!({})),
        ("tool.started", json!({})),
        ("approval.requested", json!({"id": "a1"})),
    ] {
        let mut open = events.clone();
        open.push(event(3, 500_000, kind, data));
        let measured = headless_measurement(1_000.0, "idle", &open);
        assert_eq!(measured.last_turn_end_at, Some(400.0), "{kind}");
        assert_eq!(measured.idle_seconds, None, "{kind}");
    }
    // A harness exit mid-turn is no clean idle start.
    let mut crashed = events;
    crashed.push(event(3, 500_000, "turn.started", json!({})));
    crashed.push(event(4, 600_000, "lifecycle.harness_exited", json!({})));
    assert_eq!(
        headless_measurement(1_000.0, "idle", &crashed).idle_seconds,
        None
    );
}

#[test]
fn timeline_filters_keeps_newest_and_sorts_deterministically() {
    let measured = |ends: &[f64]| {
        Measurement::measure(
            1_000.0,
            "idle",
            ends.iter()
                .map(|at| TurnEnd {
                    at: *at,
                    outcome: "completed".to_owned(),
                })
                .collect(),
            false,
            "transcript",
        )
    };
    let document = idle_timeline(
        1_000.0,
        vec![
            (
                "zeta".to_owned(),
                "idle".to_owned(),
                measured(&[100.0, 900.0]),
            ),
            (
                "alpha".to_owned(),
                "idle".to_owned(),
                measured(&[200.0, 800.0]),
            ),
            (
                "cloud".to_owned(),
                "idle".to_owned(),
                Measurement::default(),
            ),
        ],
        Some(200.0),
        Some(900.0),
        2,
    );
    assert_eq!(document["schema"], "agentctl-idle/v1");
    assert_eq!(document["turn_ends_returned"], 2);
    assert_eq!(document["turn_ends_truncated"], true);
    let agents = document["agents"].as_array().unwrap();
    assert_eq!(
        agents
            .iter()
            .map(|a| a["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "cloud", "zeta"]
    );
    // Inclusive bounds, then the newest two across the fleet; the
    // current measurement is never filtered away.
    assert_eq!(agents[0]["turn_ends"][0]["at"], 800.0);
    assert_eq!(agents[0]["last_turn_end_at"], 800.0);
    assert_eq!(agents[2]["turn_ends"][0]["at"], 900.0);
    assert!(agents[1]["last_turn_end_at"].is_null());
    assert!(agents[1]["idle_seconds"].is_null());
    assert_eq!(agents[1]["idle_source"], "unknown");
    assert_eq!(agents[1]["turn_ends"], json!([]));
}

#[test]
fn status_and_list_carry_the_transcript_clock_and_no_probe_nulls() {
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
    let session = record
        .effective_native_session()
        .map(|native| native.value)
        .or_else(|| record.session_value.clone())
        .unwrap();
    let home = fixture.root.join("idle-home");
    let project: String = fixture
        .root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let directory = home.join(".claude/projects").join(project);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join(format!("{session}.jsonl")),
        "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n\
         {\"type\":\"system\",\"subtype\":\"turn_duration\",\"timestamp\":\"2026-01-01T00:10:00.000Z\"}\n",
    )
    .unwrap();
    record.runtime_home = Some(home.display().to_string());
    manager.save(&record).unwrap();
    let ended = crate::harness::transcript::parse_utc("2026-01-01T00:10:00.000Z").unwrap();
    // The injected clock proves the seconds; the rows prove the wiring.
    let measured = manager.idle_measurement(&record, "idle", ended + 600.0, true, None);
    assert_eq!(measured.idle_seconds, Some(600.0));
    assert_eq!(measured.ends.len(), 1);
    let status = manager.status("worker").unwrap();
    assert_eq!(status["last_turn_end_at"], ended, "{status}");
    assert_eq!(status["last_turn_end_outcome"], "completed");
    assert_eq!(status["idle_source"], "transcript");
    assert!(
        status["idle_seconds"]
            .as_f64()
            .is_some_and(|idle| idle > 0.0),
        "{status}"
    );
    let rows = manager.list().unwrap();
    assert_eq!(rows[0]["last_turn_end_at"], ended, "{rows:?}");
    assert_eq!(rows[0]["idle_source"], "transcript");
    let rows = manager.list_showing_no_probe(false).unwrap();
    for field in ["last_turn_end_at", "last_turn_end_outcome", "idle_seconds"] {
        assert!(rows[0][field].is_null(), "{field}: {rows:?}");
    }
    assert_eq!(rows[0]["idle_source"], "unknown");
    // Cloud, agy, unknown and an unprobed interactive agent: nulls.
    for (adapter, harness, probed) in [
        ("agentcloud", "claude", true),
        ("herdr", "agy", true),
        ("herdr", "unknown", true),
        ("herdr", "claude", false),
    ] {
        let mut other = record.clone();
        other.adapter = adapter.to_owned();
        other.harness = harness.to_owned();
        assert_eq!(
            manager.idle_measurement(&other, "idle", ended + 600.0, probed, None),
            Measurement::default(),
            "{adapter}/{harness}/{probed}"
        );
    }
    // A record error row carries the fields too.
    let row = ManagedAgents::<Fake>::record_error_row("broken", &fail("unreadable"));
    assert!(row["last_turn_end_at"].is_null() && row["idle_source"] == "unknown");
    // The timeline and a tabs listing agree with the status row.
    let timeline = manager
        .idle(&["worker".to_owned()], None, None, 10)
        .unwrap();
    assert_eq!(
        timeline["agents"][0]["last_turn_end_at"], ended,
        "{timeline}"
    );
    assert_eq!(timeline["agents"][0]["turn_ends"][0]["at"], ended);
    let mut listing = json!({"tabs": [
        {"workspace_id": record.workspace_id, "tab_id": record.tab_id,
         "pane_id": record.pane_id, "label": "worker", "owner": "worker",
         "foreground": "claude", "idle_seconds": null, "verdict": "keep"},
        {"workspace_id": "w1", "tab_id": "w1:t9", "pane_id": null, "label": "",
         "owner": null, "foreground": "", "idle_seconds": 42.0, "verdict": "keep"},
    ]});
    manager.enrich_tab_listing(&mut listing);
    assert_eq!(listing["tabs"][0]["last_turn_end_at"], ended, "{listing}");
    assert_eq!(listing["tabs"][0]["idle_source"], "transcript");
    assert_eq!(listing["tabs"][1]["idle_source"], "orphan");
    assert!(listing["tabs"][1]["last_turn_end_at"].is_null());
    // Refused timeline bounds.
    assert!(manager.idle(&[], Some(2.0), Some(1.0), 10).is_err());
    assert!(manager.idle(&[], None, None, 1_001).is_err());
    assert!(manager
        .idle(&["missing".to_owned()], None, None, 10)
        .is_err());
}
