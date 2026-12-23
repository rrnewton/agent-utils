//! `#1973 agentctl-headless-single-start-path-console-tab`: the ONE viewer path every
//! headless start goes through. It creates a missing console tab, replaces a blank, dead
//! or tail viewer, and leaves a live console untouched, so a wrapper that starts outside
//! Herdr (its systemd unit at boot) heals its own tab when Herdr appears.

use super::*;
use crate::subagents::control::{protected_tail_listing, DESIGNATION_FILE};

fn headless_agent(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    // Viewer replacement closes whole tabs; the Fake keeps a tripwire panic for
    // every other path, so these tests opt in explicitly (#1973 review).
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
}

fn record_viewer(manager: &ManagedAgents<'_, Fake>, tab: &str, kind: &str) {
    manager
        .set_viewer_tab_kind("lead", Some(tab.to_owned()), Some(kind))
        .unwrap();
}

/// A young creation time on the recorded viewer, truncated so the
/// record round-trips it exactly.
fn plant_young_viewer_created(manager: &ManagedAgents<'_, Fake>) -> f64 {
    let young = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        .trunc();
    let mut record = manager.load("lead").unwrap();
    record.set_viewer_created_at(Some(young));
    manager.save(&record).unwrap();
    young
}

fn push_pane(fixture: &Fixture, pane: &str, tab: &str, workspace: &str) {
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.to_owned(),
        tab_id: tab.to_owned(),
        workspace_id: workspace.to_owned(),
    });
    // A viewer tab carries its agent's name: that label is the ownership proof.
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab.to_owned(), "lead".to_owned());
}

fn relabel(fixture: &Fixture, tab: &str, label: &str) {
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab.to_owned(), label.to_owned());
}

/// The pane runs a real process (a live console), not its bare shell.
fn pane_busy(fixture: &Fixture) {
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
}

/// The pane is a blank shell: only its shell is in the foreground.
fn pane_blank(fixture: &Fixture) {
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
}

/// Herdr's own report on `tab` (#2807): `panes` panes, no agent status,
/// in `workspace`. Viewer replacement closes a tab only on this report.
fn report(fixture: &Fixture, tab: &str, workspace: &str, panes: u64) {
    fixture.client.tab_infos.lock().unwrap().insert(
        tab.to_owned(),
        crate::client::TabInfo {
            workspace_id: Some(workspace.to_owned()),
            pane_count: Some(panes),
            agent_status: None,
        },
    );
}

fn creates(fixture: &Fixture) -> usize {
    fixture.client.environments.lock().unwrap().len()
}

#[test]
fn a_missing_viewer_is_created_as_a_console() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some(tab.as_str()));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    let commands = fixture.client.viewer_commands.lock().unwrap();
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert!(commands[0].1.contains(" console lead"), "{commands:?}");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
}

#[test]
fn a_killed_viewer_comes_back() {
    // The recorded tab has no live pane (killed, or Herdr restarted): a fresh console
    // tab replaces the stale record instead of the record vetoing recreation forever.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some(tab.as_str()));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn a_blank_shell_viewer_is_replaced_by_a_console() {
    // Restore-after-reboot shape: Herdr brings the tab back as a blank shell while the
    // record still calls it a console. The blank tab closes and a console takes its place.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    assert_eq!(
        *fixture.client.closed_tabs.lock().unwrap(),
        ["w1:t5".to_owned()]
    );
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some(tab.as_str()));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn a_tail_viewer_is_replaced_by_a_console() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    // The pane provably runs `agentctl tail lead --follow` in its foreground.
    fixture
        .client
        .tail_panes
        .lock()
        .unwrap()
        .insert("w1:p5".to_owned());
    report(&fixture, "w1:t5", "w1", 1);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    assert_eq!(
        *fixture.client.closed_tabs.lock().unwrap(),
        ["w1:t5".to_owned()]
    );
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    let commands = fixture.client.viewer_commands.lock().unwrap();
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert!(commands[0].1.contains(" console lead"), "{commands:?}");
    assert!(
        !commands[0].1.contains("tail"),
        "never a tail viewer: {commands:?}"
    );
}

#[test]
fn a_live_console_is_untouched() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_eq!(tab, "w1:t5", "the live console keeps its tab");
    assert_eq!(creates(&fixture), 0, "no duplicate tab was created");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    // A second pass is equally quiet: no duplicates accumulate.
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_eq!(tab, "w1:t5");
    assert_eq!(creates(&fixture), 0);
}

#[test]
fn the_workspace_resolving_entry_point_creates_the_console() {
    // `ensure_headless_console_tab` is what start and the wrapper call: it finds the
    // workspace itself (here through the designated coordinator's record).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.workspace_id = Some("w1".to_owned());
    manager.save(&record).unwrap();
    fs::write(
        manager.registry.join(DESIGNATION_FILE),
        json!({"name": "lead"}).to_string(),
    )
    .unwrap();
    let tab = manager
        .ensure_headless_console_tab("lead")
        .unwrap()
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some(tab.as_str()));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn a_recycled_tab_id_naming_another_agent_is_never_closed_or_claimed() {
    // After a reboot the recorded id can name a restored tab of someone else's:
    // its label is not this agent's name, so it is left exactly as found and a
    // fresh console tab is created instead (cold-review B1).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    relabel(&fixture, "w1:t5", "coord");
    pane_busy(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "the other agent's tab was closed"
    );
    assert_eq!(
        fixture.client.panes.lock().unwrap().len(),
        2,
        "the other tab's pane survives beside the new console"
    );
}

#[test]
fn a_hand_run_console_tab_does_not_carry_the_old_tabs_creation_grace() {
    // #1225 Phase 1: the console's own tab replaces a stale recorded
    // one, and the old tab's young creation time goes with it, so its
    // grace cannot call a dead new viewer unproven. The same tab keeps
    // its time, because an ensure-created console may still be starting.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    plant_young_viewer_created(&manager);
    assert!(manager.record_console_viewer("lead", "w1:t9").unwrap());
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t9"));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(record.viewer_created_at(), None);
    let young = plant_young_viewer_created(&manager);
    assert!(manager.record_console_viewer("lead", "w1:t9").unwrap());
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t9"));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(record.viewer_created_at(), Some(young));
}

#[test]
fn a_console_defers_to_a_running_viewer_pass() {
    // #1225 Phase 1: a held viewer lock is contention, not an error,
    // and changes no field; once the holder drops, the same call
    // records, so the case proves contention, not a broken registry.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    let young = plant_young_viewer_created(&manager);
    let holder = manager.viewer_lock("lead").unwrap();
    assert!(!manager.record_console_viewer("lead", "w1:t9").unwrap());
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t5"));
    assert_eq!(record.viewer_kind().as_deref(), Some("tail"));
    assert_eq!(record.viewer_created_at(), Some(young));
    drop(holder);
    assert!(manager.record_console_viewer("lead", "w1:t9").unwrap());
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t9"));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(record.viewer_created_at(), None);
}

#[test]
fn a_proved_console_is_kept_whatever_its_tab_label_says() {
    // #1225 Phase 1: a hand-run console commonly sits in a shell tab
    // with another label. Its foreground argv already proved this
    // agent and this registry, so the wrapper ensure path keeps that
    // tab instead of leaving it open beside a fresh duplicate. The
    // recycled-id case above stays the negative control for a busy
    // non-console tab, and another agent's console proves nothing here.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    relabel(&fixture, "w1:t5", "scratch");
    pane_busy(&fixture);
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "lead"));
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_eq!(tab, "w1:t5", "the proved console keeps its tab");
    assert_eq!(creates(&fixture), 0, "no duplicate tab was created");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    // The same tab running another agent's console is a recycled id:
    // left open, never closed, while a fresh console is recorded.
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "other"));
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    assert_eq!(creates(&fixture), 1);
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "the other agent's console tab was closed"
    );
}

#[test]
fn a_tail_id_holding_a_live_program_is_never_closed_even_with_our_label() {
    // Hygiene label-sync renames a recorded viewer tab to the agent's name, so a
    // recycled tail id holding a live program can carry our label. Its foreground
    // is neither an idle shell nor `agentctl tail lead`: never closed (#1973).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5", "a fresh console is created instead");
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "the live program's tab was closed"
    );
    assert_eq!(fixture.client.panes.lock().unwrap().len(), 2);
}

#[test]
fn a_multi_pane_tab_is_never_closed() {
    // A split tab holding another live pane keeps both panes; only a fresh
    // console tab is created (cold-review B2).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    push_pane(&fixture, "w1:p6", "w1:t5", "w1");
    pane_busy(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_ne!(tab, "w1:t5");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(fixture.client.panes.lock().unwrap().len(), 3);
}

#[test]
fn a_just_created_console_within_its_grace_is_not_judged_blank() {
    // The start/wrapper race: a second ensure while the first console is still
    // starting (its pane still a shell) must not close and recreate it (#1973/7).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    let mut record = manager.load("lead").unwrap();
    record.set_viewer_created_at(Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64(),
    ));
    manager.save(&record).unwrap();
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
    assert_eq!(tab, "w1:t5");
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
}

#[test]
fn without_close_permission_a_tail_viewer_is_left_and_a_console_created() {
    // Restore hygiene with close_bare_shells off: no tab is closed, ever (#1973/6).
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    let tab = manager
        .ensure_headless_viewer_with_close("lead", "w1", false)
        .unwrap();
    assert_ne!(tab, "w1:t5");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
}

fn plant_foreground(fixture: &Fixture, pane: &str, argv: Vec<String>) {
    fixture
        .client
        .foreground_argv
        .lock()
        .unwrap()
        .insert(pane.to_owned(), vec![argv]);
}

fn console_argv(fixture: &Fixture, agent: &str) -> Vec<String> {
    let registry = fixture.root.join("registry");
    vec![
        "agentctl".to_owned(),
        "--registry".to_owned(),
        registry.display().to_string(),
        "console".to_owned(),
        agent.to_owned(),
    ]
}

#[test]
fn restore_proves_an_idle_shell_viewer_dead_and_recreates_it_in_its_tab() {
    // #2214, the reboot shape from the issue: the recorded console tab
    // holds only an empty shell. A dry run reports it dead; a real
    // restore starts the console in that same tab, and the record still
    // names it. No tab is created or closed, and no harness is started.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert!(
        matches!(proof, HeadlessViewerProof::Dead(ref reason) if reason.contains("idle shell")),
        "{proof:?}"
    );
    let row = manager.restore_headless_viewer("lead", true).unwrap();
    assert_eq!(row["state"], "dead", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    let row = manager.restore_headless_viewer("lead", false).unwrap();
    assert_eq!(row["state"], "recreated", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5", "the recorded tab is reused");
    let commands = fixture.client.viewer_commands.lock().unwrap();
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].0, "w1:p5");
    assert!(commands[0].1.contains(" console lead"), "{commands:?}");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(creates(&fixture), 0, "no new tab was created");
    let record = manager.load("lead").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t5"));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
}

#[test]
fn restore_leaves_a_proven_live_console_and_a_follow_tail_untouched() {
    // #2214: a pane provably running the agent's console (or its follow
    // tail) for this registry is live; restore touches nothing.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "lead"));
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert_eq!(proof, HeadlessViewerProof::Live);
    let row = manager.restore_headless_viewer("lead", false).unwrap();
    assert_eq!(row["state"], "live", "{row}");
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    // The same pane running the follow tail is a live viewer too.
    plant_foreground(
        &fixture,
        "w1:p5",
        vec![
            "agentctl".to_owned(),
            "tail".to_owned(),
            "lead".to_owned(),
            "--follow".to_owned(),
        ],
    );
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert_eq!(proof, HeadlessViewerProof::Live);
    let row = manager.restore_headless_viewer("lead", false).unwrap();
    assert_eq!(row["state"], "live", "{row}");
    assert_eq!(creates(&fixture), 0);
}

#[test]
fn restore_recreates_a_missing_viewer_tab_and_records_the_new_one() {
    // #2214: the recorded tab is gone entirely; the ensure path creates
    // a console tab and the record names the new tab.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t9", "console");
    let row = manager.restore_headless_viewer("lead", true).unwrap();
    assert_eq!(row["state"], "dead", "{row}");
    let row = manager.restore_headless_viewer("lead", false).unwrap();
    assert_eq!(row["state"], "recreated", "{row}");
    let record = manager.load("lead").unwrap();
    let tab = record.viewer_tab().unwrap();
    assert_ne!(tab, "w1:t9");
    assert_eq!(row["viewer_tab_id"], tab);
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn a_viewer_showing_another_agent_is_not_live_and_is_never_closed() {
    // #2214: the recorded tab's pane runs another agent's console. It
    // does not count as this agent's viewer; restore records a fresh
    // console tab and leaves the other agent's viewer exactly as found.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "other"));
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert!(matches!(proof, HeadlessViewerProof::Dead(_)), "{proof:?}");
    let row = manager.restore_headless_viewer("lead", false).unwrap();
    assert_eq!(row["state"], "recreated", "{row}");
    assert_ne!(row["viewer_tab_id"], "w1:t5");
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "the other agent's viewer tab was closed"
    );
    assert_eq!(
        manager.load("lead").unwrap().viewer_tab().as_deref(),
        row["viewer_tab_id"].as_str()
    );
    // A console for the same name in ANOTHER registry is not live here.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    plant_foreground(
        &fixture,
        "w1:p5",
        vec![
            "agentctl".to_owned(),
            "--registry".to_owned(),
            "/some/other/registry".to_owned(),
            "console".to_owned(),
            "lead".to_owned(),
        ],
    );
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert!(matches!(proof, HeadlessViewerProof::Dead(_)), "{proof:?}");
}

#[test]
fn herdr_down_is_an_error_the_caller_can_retry_not_a_panic() {
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    assert!(manager.ensure_headless_viewer("lead", "w1").is_err());
    // Nothing was created or recorded over the existing viewer.
    assert_eq!(creates(&fixture), 0);
    assert_eq!(
        manager.load("lead").unwrap().viewer_tab().as_deref(),
        Some("w1:t5")
    );
}

/// A tail viewer w1:t5 of `lead` whose pane w1:p5 runs `agentctl tail lead`.
fn tail_viewer(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    let manager = headless_agent(fixture);
    record_viewer(&manager, "w1:t5", "tail");
    push_pane(fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(fixture);
    fixture
        .client
        .tail_panes
        .lock()
        .unwrap()
        .insert("w1:p5".to_owned());
    manager
}

#[test]
fn a_viewer_tab_with_a_pane_the_listing_missed_is_never_closed() {
    // #2807 M1': our agent-labelled tail viewer tab holds pane A, which runs
    // `agentctl tail lead`, and a live pane B that every pane listing
    // misses. `panes()` shows one pane; Herdr's own report counts two.
    // The tab is not closed (B would die with it); a console is created.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 2);
    let tab = manager
        .ensure_headless_viewer_with_close("lead", "w1", true)
        .unwrap();
    assert_ne!(tab, "w1:t5");
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{:?}",
        fixture.client.closed_tabs.lock().unwrap()
    );
}

#[test]
fn a_viewer_close_needs_every_last_proof() {
    // #2807 M1'/S13: an agent status, another workspace, an unreadable or
    // partial report each refuse the close; one pane, no status, this
    // workspace closes as before.
    let one = crate::client::TabInfo {
        workspace_id: Some("w1".to_owned()),
        pane_count: Some(1),
        agent_status: None,
    };
    let closes = |info: Option<crate::client::TabInfo>| {
        let fixture = Fixture::new();
        let manager = tail_viewer(&fixture);
        if let Some(info) = info {
            fixture
                .client
                .tab_infos
                .lock()
                .unwrap()
                .insert("w1:t5".to_owned(), info);
        }
        manager
            .ensure_headless_viewer_with_close("lead", "w1", true)
            .unwrap();
        let closed = !fixture.client.closed_tabs.lock().unwrap().is_empty();
        closed
    };
    assert!(!closes(Some(crate::client::TabInfo {
        agent_status: Some("working".to_owned()),
        ..one.clone()
    })));
    assert!(!closes(Some(crate::client::TabInfo {
        workspace_id: Some("w2".to_owned()),
        ..one.clone()
    })));
    assert!(!closes(Some(crate::client::TabInfo {
        pane_count: None,
        ..one.clone()
    })));
    assert!(!closes(None), "no report: refused");
    assert!(closes(Some(one)), "every proof holds: closes");
}

#[test]
fn repair_recreates_a_dead_headless_viewer_and_names_every_refusal() {
    // #2791: repair on a harness-wrapper record answers one schema,
    // never the turn-runner refusal. A dead viewer is recreated in its
    // pane with the dead reason kept; live, no-viewer and unproven
    // touch nothing; paused, non-running and cloud refuse by name.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    let row = manager.repair("lead").unwrap();
    assert_eq!(row["state"], "recreated", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5", "{row}");
    assert!(
        row["reason"].as_str().unwrap().contains("idle shell"),
        "{row}"
    );
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);

    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    assert_eq!(manager.repair("lead").unwrap()["state"], "no-viewer");
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_busy(&fixture);
    // Non-idle with no readable foreground: unproven, untouched.
    let row = manager.repair("lead").unwrap();
    assert_eq!(row["state"], "unproven", "{row}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "lead"));
    let row = manager.repair("lead").unwrap();
    assert_eq!(row["state"], "live", "{row}");
    assert_eq!(row["reason"], Value::Null, "{row}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    for (mutate, needle) in [
        ("paused", "paused for human input"),
        ("stopped", "rather than running"),
    ] {
        let fixture = Fixture::new();
        let manager = headless_agent(&fixture);
        record_viewer(&manager, "w1:t5", "console");
        let mut record = manager.load("lead").unwrap();
        match mutate {
            "paused" => record.paused = true,
            _ => record.lifecycle = "stopped".to_owned(),
        }
        manager.save(&record).unwrap();
        let error = manager.repair("lead").unwrap_err().to_string();
        assert!(error.contains(needle), "{mutate}: {error}");
        assert!(!error.contains("turn-runner session"), "{mutate}: {error}");
        assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    }
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    record.adapter = "agentcloud".to_owned();
    record.harness = "agentcloud".to_owned();
    record.foreign_shell_identity = None;
    record.harness_identity = None;
    record.anchor_rule = None;
    record.session_agent = Some("agentcloud".to_owned());
    record.session_value = None;
    record.native_session = None;
    record.launch_spec = None;
    record.agentcloud = Some(cloud::CloudRecord {
        unknown: Default::default(),
        launch: cloud::CloudLaunch::default(),
        agentterm: "/bin/true".to_owned(),
        endpoint: Some("wss://example.invalid/ws".to_owned()),
        create_exit: Some(0),
        verified: Some(true),
        create_note: None,
        terminal_identity: None,
        halted: false,
        attached_self: false,
    });
    manager.save(&record).unwrap();
    let error = manager.repair("worker").unwrap_err().to_string();
    assert!(error.contains("agentcloud session"), "{error}");
    assert!(error.contains("#2793"), "{error}");
}

#[test]
fn the_proof_judges_stale_tails_splits_and_young_viewers() {
    // #2791: a recorded tail viewer running its follow tail is stale,
    // a split with any non-idle pane is alive, and a just-created idle
    // viewer is unproven.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    let (_, proof) = manager.headless_viewer_proof("lead").unwrap();
    assert!(
        matches!(proof, HeadlessViewerProof::StaleTail(ref reason) if reason.contains("stale tail")),
        "{proof:?}"
    );
    // The console itself is the paved view, whatever the record says.
    plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "lead"));
    assert_eq!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Live
    );

    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    push_pane(&fixture, "w1:p6", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_foreground(
        &fixture,
        "w1:p6",
        vec!["muse".to_owned(), "--resume".to_owned()],
    );
    assert_eq!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Live,
        "any non-idle split pane keeps the viewer alive"
    );

    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    let mut record = manager.load("lead").unwrap();
    record.set_viewer_created_at(Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64(),
    ));
    manager.save(&record).unwrap();
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Unproven(_)
    ));
}

/// Production shape (#2791): Herdr reports an idle shell itself in the
/// foreground, argv and all.
fn plant_shell(fixture: &Fixture, pane: &str) {
    plant_foreground(fixture, pane, vec!["/bin/bash".to_owned(), "-l".to_owned()]);
}

fn set_viewer_age(manager: &ManagedAgents<'_, Fake>, young: bool) {
    let mut record = manager.load("lead").unwrap();
    record.set_viewer_created_at(young.then(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    }));
    manager.save(&record).unwrap();
}

#[test]
fn shell_argv_idle_viewers_are_judged_by_age_and_split_in_both_paths() {
    // #2791: a nonempty shell argv is never foreign. A young idle
    // console is unproven and the ensure path leaves it; an old one is
    // dead and replaced; an all-idle split is dead, never live, and a
    // fresh tab is created without closing the split.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    report(&fixture, "w1:t5", "w1", 1);
    set_viewer_age(&manager, true);
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Unproven(_)
    ));
    assert_eq!(
        manager.ensure_headless_viewer("lead", "w1").unwrap(),
        "w1:t5"
    );
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    // A young recorded tail is still starting too.
    record_viewer(&manager, "w1:t5", "tail");
    set_viewer_age(&manager, true);
    assert_eq!(
        manager.ensure_headless_viewer("lead", "w1").unwrap(),
        "w1:t5"
    );
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    record_viewer(&manager, "w1:t5", "console");

    set_viewer_age(&manager, false);
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Dead(ref reason) if reason.contains("idle shell")
    ));
    assert_ne!(
        manager.ensure_headless_viewer("lead", "w1").unwrap(),
        "w1:t5"
    );
    assert_eq!(
        *fixture.client.closed_tabs.lock().unwrap(),
        ["w1:t5".to_owned()]
    );
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);

    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    push_pane(&fixture, "w1:p6", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    plant_shell(&fixture, "w1:p6");
    set_viewer_age(&manager, true);
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Unproven(_)
    ));
    set_viewer_age(&manager, false);
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Dead(ref reason) if reason.contains("idle shell")
    ));
    assert_ne!(
        manager.ensure_headless_viewer("lead", "w1").unwrap(),
        "w1:t5"
    );
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn the_viewer_lock_serializes_the_final_recheck_and_typing() {
    // #2791: recreate (watch and repair) and the ensure path (the
    // wrapper) share one lock. While it is held neither acts; the
    // viewer becoming live meanwhile is what their final recheck
    // sees, so no second console line is typed.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    let held = manager.viewer_lock("lead").unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for recreate in [true, false] {
            let started_tx = started_tx.clone();
            let done_tx = done_tx.clone();
            let manager = &manager;
            scope.spawn(move || {
                let _ = started_tx.send(());
                let outcome = if recreate {
                    format!(
                        "{:?}",
                        manager.recreate_headless_viewer("lead", true).unwrap().1
                    )
                } else {
                    manager.ensure_headless_viewer("lead", "w1").unwrap()
                };
                let _ = done_tx.send(outcome);
            });
        }
        started_rx.recv().unwrap();
        started_rx.recv().unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(500)).is_err(),
            "a viewer path acted while the viewer lock was held"
        );
        pane_busy(&fixture);
        plant_foreground(&fixture, "w1:p5", console_argv(&fixture, "lead"));
        drop(held);
        let mut outcomes = vec![
            done_rx.recv_timeout(Duration::from_secs(30)).unwrap(),
            done_rx.recv_timeout(Duration::from_secs(30)).unwrap(),
        ];
        outcomes.sort();
        assert_eq!(outcomes, ["AlreadyLive".to_owned(), "w1:t5".to_owned()]);
    });
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
}

#[test]
fn an_unproven_recheck_is_typed_and_never_failed() {
    // #2791: dead first, then unproven under the lock, an unreadable
    // second proof in repair, and an unreadable reproof of a tab the
    // ensure path kept are all unproven. A reproved-dead kept tab is
    // the contrasting typed failure.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    assert!(matches!(
        manager.headless_viewer_proof("lead").unwrap().1,
        HeadlessViewerProof::Dead(_)
    ));
    pane_busy(&fixture);
    fixture
        .client
        .foreground_argv
        .lock()
        .unwrap()
        .remove("w1:p5");
    assert!(matches!(
        manager.recreate_headless_viewer("lead", true).unwrap().1,
        ViewerRecreation::Unproven(_)
    ));
    assert_eq!(
        manager.restore_headless_viewer("lead", false).unwrap()["state"],
        "unproven"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    // Repair's first proof lists panes once; the proof under the lock
    // is the next listing, and it fails.
    let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
    fixture
        .client
        .panes_fail_on_call
        .store(calls + 2, Ordering::Relaxed);
    let row = manager.repair("lead").unwrap();
    assert_eq!(row["state"], "unproven", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5", "{row}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    for fail_reproof in [false, true] {
        let fixture = Fixture::new();
        let manager = headless_agent(&fixture);
        record_viewer(&manager, "w1:t5", "console");
        push_pane(&fixture, "w1:p5", "w1:t5", "w1");
        // A foreign pane whose label cannot be read: the ensure path
        // keeps the recorded tab rather than closing or claiming it.
        fixture.client.labels.lock().unwrap().remove("w1:t5");
        pane_busy(&fixture);
        plant_foreground(&fixture, "w1:p5", vec!["muse".to_owned()]);
        if fail_reproof {
            // Proof, in-place recheck, ensure, then the reproof.
            let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
            fixture
                .client
                .panes_fail_on_call
                .store(calls + 4, Ordering::Relaxed);
        }
        let how = manager.recreate_headless_viewer("lead", true).unwrap().1;
        if fail_reproof {
            assert!(matches!(how, ViewerRecreation::Unproven(_)), "{how:?}");
        } else {
            assert!(matches!(how, ViewerRecreation::StillDead(_)), "{how:?}");
        }
        assert_eq!(creates(&fixture), 0);
        assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    }
}

#[test]
fn ensure_judges_every_pane_in_both_orders_and_still_replaces_stale_tails() {
    // #2791: pane listing order decides nothing. A split the proof
    // calls live is kept by the wrapper and start ensure path too,
    // whichever pane is listed first; a stale tail split is still
    // replaced, unless a pane runs the console itself.
    for (kind, pair, keep) in [
        ("console", ["idle", "console"], true),
        ("console", ["idle", "foreign"], true),
        ("console", ["foreign", "console"], true),
        ("console", ["idle", "tail"], true),
        ("tail", ["idle", "tail"], false),
        ("tail", ["idle", "foreign"], false),
        ("tail", ["idle", "console"], true),
    ] {
        for order in [pair, [pair[1], pair[0]]] {
            let fixture = Fixture::new();
            let manager = headless_agent(&fixture);
            record_viewer(&manager, "w1:t5", kind);
            pane_blank(&fixture);
            for (pane, state) in ["w1:p5", "w1:p6"].iter().zip(order) {
                push_pane(&fixture, pane, "w1:t5", "w1");
                match state {
                    "idle" => plant_shell(&fixture, pane),
                    "console" => {
                        plant_foreground(&fixture, pane, console_argv(&fixture, "lead"));
                    }
                    "foreign" => {
                        plant_foreground(&fixture, pane, vec!["muse".to_owned()]);
                    }
                    _ => plant_foreground(
                        &fixture,
                        pane,
                        vec![
                            "agentctl".to_owned(),
                            "tail".to_owned(),
                            "lead".to_owned(),
                            "--follow".to_owned(),
                        ],
                    ),
                }
            }
            let proof = manager.headless_viewer_proof("lead").unwrap().1;
            if keep {
                assert_eq!(proof, HeadlessViewerProof::Live, "{kind} {order:?}");
            } else {
                assert!(
                    matches!(proof, HeadlessViewerProof::StaleTail(_)),
                    "{kind} {order:?}: {proof:?}"
                );
            }
            let tab = manager.ensure_headless_viewer("lead", "w1").unwrap();
            if keep {
                assert_eq!(tab, "w1:t5", "{kind} {order:?}");
                assert_eq!(creates(&fixture), 0, "{kind} {order:?}");
                assert!(
                    fixture.client.viewer_commands.lock().unwrap().is_empty(),
                    "{kind} {order:?}"
                );
            } else {
                assert_ne!(tab, "w1:t5", "{kind} {order:?}");
                assert_eq!(creates(&fixture), 1, "{kind} {order:?}");
                assert_eq!(
                    fixture.client.viewer_commands.lock().unwrap().len(),
                    1,
                    "{kind} {order:?}"
                );
                assert_eq!(
                    manager.load("lead").unwrap().viewer_kind().as_deref(),
                    Some("console"),
                    "{kind} {order:?}"
                );
            }
            assert!(
                fixture.client.closed_tabs.lock().unwrap().is_empty(),
                "{kind} {order:?}: a split is never closed"
            );
            assert_eq!(
                manager.load("lead").unwrap().viewer_tab().as_deref(),
                Some(tab.as_str()),
                "{kind} {order:?}"
            );
        }
    }
    // A just-created all-idle split is still starting in ensure too.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(&fixture, "w1:p5", "w1:t5", "w1");
    push_pane(&fixture, "w1:p6", "w1:t5", "w1");
    pane_blank(&fixture);
    plant_shell(&fixture, "w1:p5");
    plant_shell(&fixture, "w1:p6");
    set_viewer_age(&manager, true);
    assert_eq!(
        manager.ensure_headless_viewer("lead", "w1").unwrap(),
        "w1:t5"
    );
    assert_eq!(creates(&fixture), 0);
}

/// A sole foreign viewer pane; with `label` false its tab label cannot
/// be read, so the ensure path would keep the recorded tab.
fn sole_foreign_viewer(fixture: &Fixture, label: bool) -> ManagedAgents<'_, Fake> {
    let manager = headless_agent(fixture);
    record_viewer(&manager, "w1:t5", "console");
    push_pane(fixture, "w1:p5", "w1:t5", "w1");
    if !label {
        fixture.client.labels.lock().unwrap().remove("w1:t5");
    }
    pane_busy(fixture);
    plant_foreground(fixture, "w1:p5", vec!["muse".to_owned()]);
    manager
}

#[test]
fn an_unreadable_ensure_inspection_is_unproven_in_every_caller() {
    // #2791: the ensure recheck itself can be unreadable. Failing its
    // pane listing (the third in recreate, after the proof and the
    // in-place recheck) is typed unproven in the census and recorded
    // workspaces alike, so repair and restore row it unproven too.
    for workspace in [None, Some("w1")] {
        let fixture = Fixture::new();
        let manager = sole_foreign_viewer(&fixture, false);
        let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
        fixture
            .client
            .panes_fail_on_call
            .store(calls + 3, Ordering::Relaxed);
        let (tab, how) = manager
            .recreate_headless_viewer_in_workspace("lead", true, false, workspace)
            .unwrap();
        assert_eq!(tab.as_deref(), Some("w1:t5"), "{workspace:?}");
        assert!(matches!(how, ViewerRecreation::Unproven(_)), "{how:?}");
        assert_eq!(creates(&fixture), 0, "{workspace:?}");
        assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    }
    for caller in ["repair", "restore"] {
        let fixture = Fixture::new();
        let manager = sole_foreign_viewer(&fixture, false);
        // The caller's own proof lists panes once before recreate's three.
        let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
        fixture
            .client
            .panes_fail_on_call
            .store(calls + 4, Ordering::Relaxed);
        let row = if caller == "repair" {
            manager.repair("lead").unwrap()
        } else {
            manager.restore_headless_viewer("lead", false).unwrap()
        };
        assert_eq!(row["state"], "unproven", "{caller}: {row}");
        assert_eq!(row["viewer_tab_id"], "w1:t5", "{caller}: {row}");
        assert_eq!(creates(&fixture), 0, "{caller}");
        assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    }
    // The typed stage itself: a record or a pane listing that cannot
    // be read before any action.
    let fixture = Fixture::new();
    let manager = sole_foreign_viewer(&fixture, true);
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    assert!(matches!(
        manager.ensure_headless_viewer_typed("lead", "w1", true, false),
        Err(ViewerEnsureError::InspectionUnproven(_))
    ));
    let fixture = Fixture::new();
    let manager = sole_foreign_viewer(&fixture, true);
    fs::write(
        fixture.root.join("registry/agents/lead/agent.json"),
        "not json",
    )
    .unwrap();
    assert!(matches!(
        manager.ensure_headless_viewer_typed("lead", "w1", true, false),
        Err(ViewerEnsureError::InspectionUnproven(_))
    ));
    assert_eq!(creates(&fixture), 0);
}

#[test]
fn viewer_close_create_typing_and_save_errors_stay_failures() {
    // #2791: only inspection is unproven. Each action the ensure path
    // takes propagates its error, so watch and restore can row it
    // failed and repair can report it as an error.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    fixture.client.fail_close_tab.store(true, Ordering::Relaxed);
    let error = manager
        .recreate_headless_viewer_in_workspace("lead", true, false, Some("w1"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("tab close failed"), "{error}");
    assert_eq!(creates(&fixture), 0);

    let fixture = Fixture::new();
    let manager = sole_foreign_viewer(&fixture, true);
    fixture
        .client
        .fail_create_tab
        .store(true, Ordering::Relaxed);
    let error = manager
        .recreate_headless_viewer_in_workspace("lead", true, false, Some("w1"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("tab creation failed"), "{error}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    let fixture = Fixture::new();
    let manager = sole_foreign_viewer(&fixture, true);
    fixture
        .client
        .fail_viewer_typing
        .store(true, Ordering::Relaxed);
    let error = manager
        .recreate_headless_viewer_in_workspace("lead", true, false, Some("w1"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("viewer typing failed"), "{error}");
    assert_eq!(creates(&fixture), 1);
    assert_eq!(
        *fixture.client.closed_tabs.lock().unwrap(),
        ["tab".to_owned()],
        "the unrecorded tab is closed again"
    );

    let fixture = Fixture::new();
    let manager = sole_foreign_viewer(&fixture, true);
    let directory = fixture.root.join("registry/agents/lead");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
    let outcome = manager.recreate_headless_viewer_in_workspace("lead", true, false, Some("w1"));
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(outcome.is_err(), "a save error is a failure: {outcome:?}");
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
    assert_eq!(
        manager.load("lead").unwrap().viewer_tab().as_deref(),
        Some("w1:t5"),
        "nothing was recorded"
    );
    assert_eq!(
        *fixture.client.closed_tabs.lock().unwrap(),
        ["tab".to_owned()],
        "the unrecorded tab is closed again"
    );
}

#[test]
fn a_fallback_inspection_error_after_a_close_is_a_failure_not_unproven() {
    // #2791: creation failing in the recorded workspace falls back to
    // the resolved workspace, whose pane listing then cannot be read.
    // That inspection is pre-action only when nothing was closed: a
    // recorded tab the first attempt already closed makes it a
    // failure, never an unproven outcome that claims nothing changed.
    for closed in [true, false] {
        let fixture = Fixture::new();
        let manager = tail_viewer(&fixture);
        if closed {
            // Herdr's report proves the close; without it nothing is.
            report(&fixture, "w1:t5", "w1", 1);
        }
        // The recorded tab names w1; the designated record resolves
        // the fallback workspace to w2.
        let mut record = manager.load("lead").unwrap();
        record.workspace_id = Some("w2".to_owned());
        manager.save(&record).unwrap();
        fs::write(
            manager.registry.join(DESIGNATION_FILE),
            json!({"name": "lead"}).to_string(),
        )
        .unwrap();
        fixture
            .client
            .fail_create_tab
            .store(true, Ordering::Relaxed);
        // Proof, in-place recheck, recorded-workspace ensure, then
        // the fallback inspection, which fails.
        let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
        fixture
            .client
            .panes_fail_on_call
            .store(calls + 4, Ordering::Relaxed);
        let outcome = manager.recreate_headless_viewer("lead", true);
        if closed {
            let error = outcome.unwrap_err().to_string();
            assert!(
                error.contains("pane query failed on the numbered call"),
                "{error}"
            );
            assert_eq!(
                *fixture.client.closed_tabs.lock().unwrap(),
                ["w1:t5".to_owned()]
            );
        } else {
            let (tab, how) = outcome.unwrap();
            assert_eq!(tab.as_deref(), Some("w1:t5"));
            assert!(
                matches!(&how, ViewerRecreation::Unproven(reason)
                    if reason.contains("pane query failed on the numbered call")),
                "{how:?}"
            );
            assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
        }
        assert_eq!(creates(&fixture), 0, "closed={closed}");
        assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    }
}

#[test]
fn automatic_paths_keep_a_protected_stale_tail_and_repair_turns_it_over() {
    // #2733: restore.json's coordinator, a live stale tail. The
    // wrapper's periodic ensure and restore's viewer row keep it
    // exactly as found; a deliberate repair replaces it.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    fs::write(
        manager.registry.join("restore.json"),
        json!({"schema": "agentctl-restore/v1", "coordinator": "lead"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        manager
            .ensure_headless_console_tab_automatic("lead")
            .unwrap(),
        Some("w1:t5".to_owned())
    );
    let row = manager
        .restore_headless_viewer_with_close("lead", false, false, true)
        .unwrap();
    assert_eq!(row["state"], "stale-tail-protected", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5");
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    let repaired = manager.repair_headless_viewer("lead").unwrap();
    assert_eq!(repaired["state"], "recreated", "{repaired}");
    assert_ne!(repaired["viewer_tab_id"], "w1:t5");
}

#[test]
fn a_stale_tail_only_the_locked_proof_sees_is_never_healed() {
    // #2733 review: protection judges in the final locked proof, not
    // only a caller's earlier one, and the listing is corroborated
    // with Herdr's tab report. Restore's row first lists nothing
    // while the report counts the tail, so it is unproven, not dead.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
    fixture
        .client
        .panes_empty_before_call
        .store(calls + 2, Ordering::Relaxed);
    let row = manager
        .restore_headless_viewer_with_close("lead", false, false, true)
        .unwrap();
    assert_eq!(row["state"], "unproven", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t5");
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    // Deeper: the locked proof itself lists nothing while the report
    // counts the tail. Withholding the close alone would create and
    // record a console over it.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    let calls = fixture.client.panes_calls.load(Ordering::Relaxed);
    fixture
        .client
        .panes_empty_before_call
        .store(calls + 3, Ordering::Relaxed);
    let (tab, how) = manager
        .recreate_headless_viewer_in_workspace("lead", false, true, Some("w1"))
        .unwrap();
    assert_eq!(tab.as_deref(), Some("w1:t5"));
    assert!(matches!(how, ViewerRecreation::Unproven(_)), "{how:?}");
    assert_eq!(
        manager.load("lead").unwrap().viewer_kind().as_deref(),
        Some("tail")
    );
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
}

#[test]
fn an_unreadable_restore_config_errors_instead_of_dropping_protection() {
    // #2733 review: a restore-only coordinator whose restore.json
    // the other commands refuse must not be healed by the wrapper's
    // periodic tick under the ordinary rules; the error is what the
    // wrapper backs off on.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    report(&fixture, "w1:t5", "w1", 1);
    fs::write(
        manager.registry.join("restore.json"),
        json!({"schema": "wrong", "coordinator": "lead"}).to_string(),
    )
    .unwrap();
    let error = manager
        .ensure_headless_console_tab_automatic("lead")
        .unwrap_err()
        .to_string();
    assert!(error.contains("restore.json"), "{error}");
    assert_eq!(creates(&fixture), 0);
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    // A valid file with a key this build does not know still protects
    // on the quiet periodic reload.
    fs::write(
        manager.registry.join("restore.json"),
        json!({
            "schema": "agentctl-restore/v1",
            "coordinator": "lead",
            "from_a_newer_agentctl": true
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        manager
            .ensure_headless_console_tab_automatic("lead")
            .unwrap(),
        Some("w1:t5".to_owned())
    );
    assert_eq!(creates(&fixture), 0);
}

#[test]
fn a_protected_tail_listing_needs_herdrs_tab_report() {
    // #2733 review, the shared helper: empty proves dead only on
    // positive absence or zero panes, nonempty only on an equal
    // count. A missing count, an agent status beside zero panes, a
    // disagreement, or an unreadable report is unproven.
    let info = |pane_count, agent_status| {
        Ok(crate::client::TabInfo {
            workspace_id: Some("w1".to_owned()),
            pane_count,
            agent_status,
        })
    };
    let missing = |code: &str| {
        Err(format!(
            r#"tab get: {{"error": {{"code": "{code}", "message": "gone"}}}}"#
        ))
    };
    assert!(protected_tail_listing("w1:t5", 0, &missing("tab_not_found")).is_ok());
    assert!(protected_tail_listing("w1:t5", 0, &missing("workspace_not_found")).is_ok());
    assert!(protected_tail_listing("w1:t5", 0, &info(Some(0), None)).is_ok());
    assert!(protected_tail_listing("w1:t5", 2, &info(Some(2), None)).is_ok());
    for (listed, report) in [
        (0, info(Some(1), None)),
        (0, info(Some(0), Some("working".to_owned()))),
        (0, info(None, None)),
        (0, Err("connection reset".to_owned())),
        (1, info(Some(2), None)),
        (1, info(Some(0), None)),
        (1, info(None, None)),
        (1, missing("tab_not_found")),
        (1, Err("connection reset".to_owned())),
    ] {
        assert!(
            protected_tail_listing("w1:t5", listed, &report).is_err(),
            "{listed}: {report:?}"
        );
    }
}

#[test]
fn automatic_paths_never_heal_a_protected_tail_the_listing_missed() {
    // #2733 review: the wrapper's ensure and restore's row, with
    // every listing persistently missing the tail, then with only an
    // idle sibling listed while Herdr counts two panes. Neither
    // creates, types into the sibling, closes, or re-records.
    for case in ["empty", "count-disagreeing"] {
        let fixture = Fixture::new();
        let manager = tail_viewer(&fixture);
        fixture
            .client
            .unlisted_panes
            .lock()
            .unwrap()
            .insert("w1:p5".to_owned());
        if case == "count-disagreeing" {
            push_pane(&fixture, "w1:p6", "w1:t5", "w1");
            pane_blank(&fixture);
            report(&fixture, "w1:t5", "w1", 2);
        } else {
            report(&fixture, "w1:t5", "w1", 1);
        }
        fs::write(
            manager.registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "coordinator": "lead"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            manager
                .ensure_headless_console_tab_automatic("lead")
                .unwrap(),
            Some("w1:t5".to_owned()),
            "{case}"
        );
        let row = manager
            .restore_headless_viewer_with_close("lead", false, false, true)
            .unwrap();
        assert_eq!(row["state"], "unproven", "{case}: {row}");
        assert_eq!(row["viewer_tab_id"], "w1:t5", "{case}: {row}");
        let (tab, how) = manager
            .recreate_headless_viewer_in_workspace("lead", false, true, Some("w1"))
            .unwrap();
        assert_eq!(tab.as_deref(), Some("w1:t5"), "{case}");
        assert!(
            matches!(how, ViewerRecreation::Unproven(_)),
            "{case}: {how:?}"
        );
        assert_eq!(creates(&fixture), 0, "{case}");
        assert!(
            fixture.client.closed_tabs.lock().unwrap().is_empty(),
            "{case}"
        );
        assert!(
            fixture.client.viewer_commands.lock().unwrap().is_empty(),
            "{case}"
        );
        let record = manager.load("lead").unwrap();
        assert_eq!(record.viewer_tab().as_deref(), Some("w1:t5"), "{case}");
        assert_eq!(record.viewer_kind().as_deref(), Some("tail"), "{case}");
    }
}

#[test]
fn a_proven_dead_protected_tail_heals_and_repair_stays_unprotected() {
    // #2733 review: a zero-pane report corroborates the empty
    // listing, so the proven-dead protected tail still heals; a
    // deliberate repair is not corroborated at all and turns the
    // count-disagreeing idle sibling over in place.
    let fixture = Fixture::new();
    let manager = headless_agent(&fixture);
    record_viewer(&manager, "w1:t5", "tail");
    report(&fixture, "w1:t5", "w1", 0);
    let row = manager
        .restore_headless_viewer_with_close("lead", false, false, true)
        .unwrap();
    assert_eq!(row["state"], "recreated", "{row}");
    assert_ne!(row["viewer_tab_id"], "w1:t5", "{row}");

    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    fixture
        .client
        .unlisted_panes
        .lock()
        .unwrap()
        .insert("w1:p5".to_owned());
    push_pane(&fixture, "w1:p6", "w1:t5", "w1");
    pane_blank(&fixture);
    report(&fixture, "w1:t5", "w1", 2);
    let repaired = manager.repair_headless_viewer("lead").unwrap();
    assert_eq!(repaired["state"], "recreated", "{repaired}");
    assert_eq!(repaired["viewer_tab_id"], "w1:t5", "{repaired}");
    assert_eq!(
        manager.load("lead").unwrap().viewer_kind().as_deref(),
        Some("console")
    );
}

#[test]
fn doctor_calls_a_live_stale_tail_stale_on_its_own_census() {
    // #3091 review: viewer-missing for a tab standing right there,
    // proved by a fresh panes() on top of doctor's census.
    let fixture = Fixture::new();
    let manager = tail_viewer(&fixture);
    let before = fixture.client.panes_calls.load(Ordering::Relaxed);
    let report = manager.doctor(false).unwrap();
    let row = report["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "lead")
        .unwrap();
    assert!(
        row["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding == "viewer-stale-tail"),
        "{row}"
    );
    assert_eq!(
        row["headless"]["viewer_state"]["state"], "stale-tail",
        "{row}"
    );
    assert_eq!(
        fixture.client.panes_calls.load(Ordering::Relaxed) - before,
        1,
        "one census for the whole report"
    );
}
