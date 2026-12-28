//! `watch-agents --notify-team`: what the coordinator would get goes to a
//! team over `agent-teams`, and the coordinator itself is watched.

use super::*;
use crate::agent_watch::{team_sink, ManagedNotifier, ManagedProbe, Notifier as _, Probe as _};

/// An `agent-teams` that writes down its arguments and answers from a file.
fn program(fixture: &Fixture, answer: &str) -> PathBuf {
    let path = fixture.root.join("agent-teams");
    let log = fixture.root.join("sent");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n{answer}\n",
            log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[test]
fn a_notice_for_the_team_goes_over_the_bus_once() {
    let fixture = Fixture::new();
    fixture.start(None);
    let registry = fixture.manager().registry.clone();
    let send = |answer: &str, text: &str| {
        ManagedNotifier::new(&fixture.client, &registry)
            .with_team(Some("crew@home".to_owned()))
            .with_team_program(program(&fixture, answer), fixture.root.join("state"))
            .notify_urgent_expiring(&team_sink("crew@home"), text, "watch-1", None, Some("k"))
    };
    let stored = r#"echo '{"id": "tm-1", "state": "waiting"}'"#;
    assert_eq!(send(stored, "lane x waits").unwrap(), "team:waiting");
    let sent = fs::read_to_string(fixture.root.join("sent")).unwrap();
    let state = fixture.root.join("state");
    let words = [
        "--state-dir",
        &state.display().to_string(),
        "send",
        "crew@home",
        "--from-service",
        "agentctl-watch",
        "--kind",
        "info",
        "--key",
        "watch-1",
        "--queue-anyway",
        "--json",
        "--text",
        "lane x waits",
    ]
    .join("\n");
    assert_eq!(sent, format!("{words}\n"));

    // Kept in the outbox while the other side is away: it is on its way.
    let away = r#"echo '{"id": "tm-1", "state": "deferred"}'; exit 75"#;
    assert_eq!(send(away, "x").unwrap(), "team:deferred");
    // The same notice in other words is the message stored before.
    let known = "echo 'refused: conflict (key \"watch-1\" already sent)' >&2; exit 1";
    assert_eq!(send(known, "x").unwrap(), "already-queued");
    // Not taken: an error, so that the next pass tries again.
    let refused = "echo 'refused: sender-not-service' >&2; exit 1";
    let error = send(refused, "x").unwrap_err().to_string();
    assert!(error.contains("sender-not-service"), "{error}");
    let refused = r#"echo '{"id": "tm-1", "state": "refused"}'; exit 1"#;
    assert!(send(refused, "x").is_err());

    // A long one is cut, and says so.
    send(stored, &"\u{e9}".repeat(20_000)).unwrap();
    let sent = fs::read_to_string(fixture.root.join("sent")).unwrap();
    assert!(sent.ends_with("[cut here: 12000 of 40000 bytes]\n"));

    // Another recipient is an agent of this host, as before.
    fs::remove_file(fixture.root.join("sent")).unwrap();
    let mut notifier = ManagedNotifier::new(&fixture.client, &registry)
        .with_team(Some("crew@home".to_owned()))
        .with_team_program(program(&fixture, stored), state);
    notifier.notify("worker", "for you", "watch-2").unwrap();
    assert!(!fixture.root.join("sent").exists());
}

#[test]
fn with_a_team_the_designated_coordinator_is_watched_too() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    let names = |team: bool| {
        let sink = if team {
            team_sink("crew@home")
        } else {
            "worker".to_owned()
        };
        let mut probe =
            ManagedProbe::new(&fixture.client, &fixture.client, &manager.registry, &sink)
                .watching_designated(team);
        let rows = probe.observe().unwrap();
        let facts = probe.control_facts().unwrap();
        assert_eq!(facts.designated.is_none(), team);
        rows.into_iter()
            .map(|row| (row.name, row.recipient))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(false), []);
    // No recipient of its own: its notices go to the configured one, the team.
    assert_eq!(names(true), [("worker".to_owned(), None)]);
}
