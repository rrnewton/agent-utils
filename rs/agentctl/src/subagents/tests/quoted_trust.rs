//! #3474 false-approval-prompt: a send into an idle Claude Code pane refuses at its folder-trust
//! screen, and only there. A pane that printed that file's changed-files view over its drawn input
//! box is not at the screen, so its queue is not held.
use super::*;

const TRUST: &str = include_str!("../../../tests/fixtures/tui/claude-folder-trust.txt");
const RULE: &str = "────────────────────────────────────────";

/// Claude Code idle over the changed-files view of a whole file, every row numbered and marked `+`.
fn idle_over_a_changed_file(file: &str) -> String {
    let rows: Vec<&str> = file.lines().collect();
    let mut screen = vec![
        "● Bash(cat fixture.txt)".to_owned(),
        format!("  ⎿  Created repro/fixture.txt +{}", rows.len()),
    ];
    screen.extend(
        rows.iter()
            .enumerate()
            .map(|(index, row)| format!("{:>8} +{row}", index + 1)),
    );
    screen.extend(["", RULE, "❯ ", RULE, "  ? for shortcuts"].map(str::to_owned));
    screen.join("\n")
}

#[test]
fn only_the_real_trust_screen_holds_a_send_to_an_idle_claude() {
    let fixture = Fixture::new();
    fixture.use_pane("quoted-trust-3474");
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
    *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
    let options = || DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_millis(50),
        ..DrainOptions::default()
    };

    *fixture.client.screen.lock().unwrap() = Some(idle_over_a_changed_file(TRUST));
    let delivered = manager
        .send("worker", "past the quoted file", options())
        .unwrap();
    assert_eq!(
        delivered.delivered,
        std::slice::from_ref(&delivered.message_id),
        "{delivered:?}"
    );
    assert!(delivered.pending.is_empty(), "{delivered:?}");
    assert!(
        manager.pending_prompts("worker").unwrap().is_empty(),
        "the quoted trust file must hold nothing in the queue"
    );

    *fixture.client.screen.lock().unwrap() = Some(TRUST.to_owned());
    let error = manager
        .send("worker", "at the trust screen", options())
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Claude workspace trust prompt requires human attention"),
        "{error}"
    );
}
