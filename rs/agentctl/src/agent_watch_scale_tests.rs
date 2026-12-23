//! A watch pass over a large registry stays fast and bounded (#571 watch-agents-scale).
//!
//! These drive the production probe through the real [`HerdrClient`] against a Herdr stand-in
//! script, so every Herdr call is a real process, as it is in production, and the script logs
//! each one for the call-count checks.

use super::*;
use crate::client::HerdrClient;
use std::os::unix::fs::PermissionsExt;

/// Herdr stand-in that answers from files beside it and logs every call. A recent read waits
/// for the seconds in `recent-delay`, as a loaded server reading a busy pane's scrollback does.
const FAKE_HERDR: &str = r#"#!/bin/sh
dir=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$dir/calls.log"
case "$1 $2" in
  "pane list") cat "$dir/pane-list.json" ;;
  "agent list") cat "$dir/agent-list.json" ;;
  "pane get")
    if [ -f "$dir/panes/$3.json" ]; then cat "$dir/panes/$3.json"
    else echo "pane $3 not found" >&2; exit 1; fi ;;
  "agent get")
    if [ -f "$dir/agents/$3.json" ]; then cat "$dir/agents/$3.json"
    else echo "agent $3 not found" >&2; exit 1; fi ;;
  "workspace get")
    printf '{"result":{"workspace":{"workspace_id":"%s","label":"team"}}}\n' "$3" ;;
  "tab get")
    if [ -f "$dir/tabs/$3.json" ]; then cat "$dir/tabs/$3.json"
    else echo "tab $3 not found" >&2; exit 1; fi ;;
  "status server") echo "capabilities: events" ;;
  "pane read")
    if [ "$5" = recent-unwrapped ] || [ "$5" = recent ]; then sleep "$(cat "$dir/recent-delay")"; fi
    cat "$dir/screens/$3.txt" ;;
  "pane send-text")
    if [ -f "$dir/screens/$3.staged" ]; then cat "$dir/screens/$3.staged" > "$dir/screens/$3.txt"; fi ;;
  "pane send-keys")
    if [ -f "$dir/screens/$3.after" ]; then cat "$dir/screens/$3.after" > "$dir/screens/$3.txt"; fi ;;
  *) echo "fake herdr: unsupported $*" >&2; exit 2 ;;
esac
"#;

/// One registered agent of the fixture.
struct Member {
    name: String,
    lifecycle: &'static str,
    /// Herdr's agent status; `None` when its pane is gone.
    status: Option<&'static str>,
    screen: String,
    /// The pane and record pin the same native session, as a drain needs
    /// before it may type into the pane.
    session: bool,
}

struct Team {
    root: PathBuf,
    tools: PathBuf,
    registry: PathBuf,
}

impl Drop for Team {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn pane_of(index: usize) -> String {
    format!("wB:p{index}")
}

fn token_of(index: usize) -> String {
    format!("1700000000000000000-{index}")
}

impl Team {
    /// A registry of `members` (the first is the coordinator) in a workspace of `panes` panes;
    /// member `i` owns pane `i` unless its pane is gone, and every other pane runs a shell.
    fn new(label: &str, members: &[Member], panes: usize, recent_delay: f64) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-watch-scale-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tools = root.join("tools");
        let registry = root.join("registry");
        let project = root.join("project");
        private_dir(&root);
        for directory in [
            tools.join("panes"),
            tools.join("agents"),
            tools.join("screens"),
            tools.join("tabs"),
            project.clone(),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        private_dir(&registry);
        let project = fs::canonicalize(project).unwrap();
        let herdr = tools.join("herdr");
        fs::write(&herdr, FAKE_HERDR).unwrap();
        fs::set_permissions(&herdr, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(tools.join("recent-delay"), recent_delay.to_string()).unwrap();
        fs::write(tools.join("calls.log"), "").unwrap();
        let mut listed_panes = Vec::new();
        let mut listed_agents = Vec::new();
        for index in 0..panes {
            let pane = pane_of(index);
            let member = members.get(index);
            if member.is_some_and(|member| member.status.is_none()) {
                continue;
            }
            let mut entry = json!({
                "pane_id": pane,
                "tab_id": format!("wB:t{index}"),
                "workspace_id": "wB",
                "cwd": project,
                "foreground_cwd": project,
                "focused": false,
                "revision": 1,
                "scroll": {"max_offset_from_bottom": 0, "offset_from_bottom": 0, "viewport_rows": 40},
                "terminal_id": format!("term_{index}"),
                "agent_status": "unknown",
            });
            if let Some(member) = member.filter(|member| member.lifecycle == "running") {
                entry["agent"] = json!("claude");
                entry["agent_status"] = json!(member.status);
                if member.session {
                    entry["agent_session"] = json!({
                        "agent": "claude",
                        "value": format!("session-{}", member.name),
                    });
                }
                let tab = format!("wB:t{index}");
                let answer = json!({"id": "cli:tab:get", "result": {"tab": {
                    "tab_id": tab, "label": member.name,
                    "workspace_id": "wB", "pane_count": 1,
                }}});
                fs::write(
                    tools.join("tabs").join(format!("{tab}.json")),
                    answer.to_string(),
                )
                .unwrap();
                let mut named = entry.clone();
                named["name"] = json!(member.name);
                let answer = json!({"id": "cli:agent:get", "result": {"agent": named, "type": "agent_info"}});
                fs::write(
                    tools.join("agents").join(format!("{}.json", member.name)),
                    answer.to_string(),
                )
                .unwrap();
                listed_agents.push(named);
                fs::write(
                    tools.join("screens").join(format!("{pane}.txt")),
                    &member.screen,
                )
                .unwrap();
            }
            let answer =
                json!({"id": "cli:pane:get", "result": {"pane": entry, "type": "pane_info"}});
            fs::write(
                tools.join("panes").join(format!("{pane}.json")),
                answer.to_string(),
            )
            .unwrap();
            listed_panes.push(entry);
        }
        fs::write(
            tools.join("pane-list.json"),
            json!({"id": "cli:pane:list", "result": {"panes": listed_panes}}).to_string(),
        )
        .unwrap();
        fs::write(
            tools.join("agent-list.json"),
            json!({"id": "cli:agent:list", "result": {"agents": listed_agents}}).to_string(),
        )
        .unwrap();
        for (index, member) in members.iter().enumerate() {
            let directory = registry.join(&member.name);
            private_dir(&directory);
            let mut record = json!({
                "adapter": "herdr", "arguments": [], "backend": "herdr",
                "created_at": 1_700_000_000.0, "cwd": project, "environment_names": [],
                "former_names": [], "goal_messages": {}, "harness": "claude",
                "lifecycle": member.lifecycle, "mode": "interactive", "name": member.name,
                "name_history": [], "pane_id": pane_of(index),
                "pane_reported_by_agentctl": false, "paused": false, "schema": 1,
                "tab_id": format!("wB:t{index}"), "terminal_id": format!("term_{index}"),
                "token": token_of(index), "workspace_id": "wB",
            });
            for absent in [
                "anchor_rule",
                "custom_process_identity",
                "effective_reasoning_effort",
                "error",
                "foreign_shell_identity",
                "goal",
                "goal_command",
                "goal_delivery",
                "goal_message_id",
                "goal_session_id",
                "harness_identity",
                "launch_spec",
                "model",
                "native_session",
                "profile",
                "reasoning_effort",
                "resume",
                "runtime_home",
                "session_agent",
                "session_value",
                "slot",
                "slot_isolation",
                "slot_project",
                "startup_warning",
            ] {
                record[absent] = Value::Null;
            }
            if member.session {
                record["session_agent"] = json!("claude");
                record["session_value"] = json!(format!("session-{}", member.name));
            }
            if member.lifecycle == "running" {
                // A delivered brief: an agent never sent work is idle legitimately.
                let processed = directory.join("queue").join("processed");
                private_dir(&directory.join("queue"));
                private_dir(&processed);
                let brief = processed.join("brief.json");
                fs::write(&brief, "{}").unwrap();
                fs::set_permissions(&brief, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let path = directory.join("agent.json");
            fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        // The first member really is the coordinator, by a
        // designation naming its token. A pass no longer falls
        // back to the configured name when nothing resolves, so
        // without this the coordinator would be checked as an
        // ordinary lane and every count below would move for a
        // reason that isn't scale. Written directly, as the
        // records are: the production writer would hold
        // `.coordinator.lock` as the designation lock and then
        // wait on that same file again as this layout-1
        // coordinator's lifecycle lock.
        if let Some(first) = members.first() {
            crate::agent::atomic_json(
                &registry.join("coordinator.json"),
                &json!({
                    "schema": "agentctl-coordinator/v1", "name": first.name,
                    "token": token_of(0), "set_at": 1_700_000_000.0,
                }),
            )
            .unwrap();
        }
        Self {
            root,
            tools,
            registry,
        }
    }

    fn client(&self) -> HerdrClient {
        HerdrClient::with_executable("direct", &self.tools.join("herdr"))
            .unwrap()
            .snapshotting(PASS_CALL_TIMEOUT)
    }

    /// The production drain client: same Herdr, no snapshot and no pass deadline.
    fn drain_client(&self) -> HerdrClient {
        HerdrClient::with_executable("direct", &self.tools.join("herdr")).unwrap()
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.tools.join("calls.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn clear_calls(&self) {
        fs::write(self.tools.join("calls.log"), "").unwrap();
    }

    fn set_screen(&self, index: usize, screen: &str) {
        self.set_screen_file(index, "txt", screen);
    }

    fn set_screen_file(&self, index: usize, suffix: &str, screen: &str) {
        fs::write(
            self.tools
                .join("screens")
                .join(format!("{}.{suffix}", pane_of(index))),
            screen,
        )
        .unwrap();
    }

    /// What a Claude Code pane draws for `prompt`: idle, then the paste
    /// staged in its composer, then submitted as a running turn. The
    /// stand-in swaps the last two in on `send-text` and `send-keys`.
    fn typing_screens(&self, index: usize, output: &str, prompt: &str) {
        self.set_screen(index, &claude_idle(output));
        self.set_screen_file(index, "staged", &claude_staged(output, prompt));
        self.set_screen_file(index, "after", &claude_submitted(output, prompt));
    }
}

const CLAUDE_RULE: &str = "────────────────────────────────────────";

fn claude_idle(output: &str) -> String {
    format!("• {output}\n{CLAUDE_RULE}\n❯\u{a0}\n{CLAUDE_RULE}\n  ⏵⏵ auto mode on\n")
}

fn claude_staged(output: &str, prompt: &str) -> String {
    format!("• {output}\n{CLAUDE_RULE}\n❯ {prompt}\n{CLAUDE_RULE}\n  ⏵⏵ auto mode on\n")
}

fn claude_submitted(output: &str, prompt: &str) -> String {
    format!(
        "• {output}\n❯ {prompt}\n✻ Working… (running UserPromptSubmit hooks…)\n\
         {CLAUDE_RULE}\n❯\u{a0}\n{CLAUDE_RULE}\n  ⏵⏵ auto mode on · esc to interrupt\n"
    )
}

fn member(
    name: &str,
    lifecycle: &'static str,
    status: Option<&'static str>,
    screen: &str,
) -> Member {
    Member {
        name: name.to_owned(),
        lifecycle,
        status,
        screen: screen.to_owned(),
        session: false,
    }
}

/// One member whose pane a drain may type into.
fn drainable(mut member: Member) -> Member {
    member.session = true;
    member
}

const DONE_SCREEN: &str =
    "> do the task\n\n● DONE: finished the task and wrote the handoff\n\n> \n";
const IDLE_SCREEN: &str = "> do the task\n\n● Looked around; nothing to do yet.\n\n> \n";
const WORKING_SCREEN: &str =
    "> do the task\n\n● Running the gate\n✻ Working… (3m 2s · esc to interrupt)\n";

/// Sixty records, mostly finished: forty stopped, thirteen running with a verdict, three idle
/// without one, two working, one whose pane is gone, and the coordinator.
fn sixty() -> Vec<Member> {
    let mut members = vec![member("coordinator", "running", Some("idle"), IDLE_SCREEN)];
    for index in 1..60 {
        let name = format!("agent-{index:02}");
        members.push(match index {
            1..=13 => member(&name, "running", Some("done"), DONE_SCREEN),
            14..=16 => member(&name, "running", Some("idle"), IDLE_SCREEN),
            17..=18 => member(&name, "running", Some("working"), WORKING_SCREEN),
            19 => member(&name, "running", None, ""),
            _ => member(&name, "stopped", None, ""),
        });
    }
    members
}

fn watch_options() -> WatchAgentsOptions {
    WatchAgentsOptions {
        check_only: true,
        // #3059: a scale fixture never reads a live bridge index.
        no_bridge_alerts: true,
        ..tests::options()
    }
}

struct NoNotices;

impl Notifier for NoNotices {
    fn notify(&mut self, coordinator: &str, _text: &str, _message_id: &str) -> Result<String> {
        panic!("a check-only pass sent a notice to {coordinator}");
    }
}

#[test]
fn a_pass_over_sixty_records_and_a_hundred_panes_takes_seconds_and_asks_each_thing_once() {
    // Each of the eighteen reachable agents' recent reads takes 1.5 s: 27 s read one at a
    // time, as every read was before; about 4.5 s eight at a time.
    let team = Team::new("bench", &sixty(), 100, 1.5);
    let client = team.client();
    let drain_client = team.drain_client();
    let mut probe = ManagedProbe::new(&client, &drain_client, &team.registry, "coordinator")
        .with_teams_state(&team.registry.join("no-agent-teams"))
        .with_budget(Some(Duration::from_secs(60)), false);
    let mut state = WatchState::default();
    let begun = Instant::now();
    let report = watch_agents_once(
        &mut probe,
        &mut NoNotices,
        &mut state,
        2_000.0,
        &watch_options(),
    );
    let elapsed = begun.elapsed();
    assert!(
        elapsed < Duration::from_secs(15),
        "one pass took {elapsed:?}; report {report:#}"
    );
    assert!(report["probe_error"].is_null(), "{report:#}");
    assert_eq!(report["unchecked"], json!([]));
    // The eighteen reachable agents and the one whose pane is gone; never the coordinator or a
    // stopped record.
    assert_eq!(report["agents"], 19, "{report:#}");
    let kinds: BTreeMap<String, String> = report["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["agent"].as_str().unwrap().to_owned(),
                row["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        kinds.get("agent-01").map(String::as_str),
        Some("child-done"),
        "{report:#}"
    );
    assert_eq!(
        kinds.get("agent-14").map(String::as_str),
        Some("idle-no-verdict"),
        "{report:#}"
    );
    assert_eq!(
        kinds.get("agent-19").map(String::as_str),
        Some("dead"),
        "{report:#}"
    );

    let calls = team.calls();
    let count = |prefix: &str| calls.iter().filter(|call| call.starts_with(prefix)).count();
    assert_eq!(count("pane list"), 1, "{calls:#?}");
    assert_eq!(count("agent list"), 1, "{calls:#?}");
    assert!(count("workspace get") <= 1, "{calls:#?}");
    // Every pane the listing names is answered from it; only the gone agent's pane is asked
    // about, and found missing.
    assert_eq!(count("pane get"), 1, "{calls:#?}");
    // 18 reachable watched agents plus the coordinator, whose screen is read
    // for its blocked-prompt check alone (#1158).
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.contains("--source recent"))
            .count(),
        19,
        "one recent read per reachable agent: {calls:#?}"
    );
    let mut distinct = calls.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        calls.len(),
        "a call repeated within the pass: {calls:#?}"
    );
    for index in 20..60 {
        let pane = pane_of(index);
        let name = format!("agent-{index:02}");
        assert!(
            !calls
                .iter()
                .any(|call| call.split(' ').any(|word| word == pane || word == name)),
            "a stopped record cost a Herdr call: {calls:#?}"
        );
    }
}

#[test]
fn an_idle_agents_screen_is_read_again_only_when_its_visible_rows_change() {
    let members = vec![
        member("coordinator", "running", Some("idle"), IDLE_SCREEN),
        member("finished", "running", Some("done"), DONE_SCREEN),
        member("waiting", "running", Some("idle"), IDLE_SCREEN),
        member("busy", "running", Some("working"), WORKING_SCREEN),
    ];
    let team = Team::new("reuse", &members, 4, 0.0);
    let client = team.client();
    let drain_client = team.drain_client();
    let mut probe = ManagedProbe::new(&client, &drain_client, &team.registry, "coordinator")
        .with_teams_state(&team.registry.join("no-agent-teams"));
    let recent_reads = |team: &Team| -> Vec<String> {
        team.calls()
            .into_iter()
            .filter(|call| call.contains("--source recent"))
            .collect()
    };
    let first = probe.observe().unwrap();
    // The three watched agents plus the coordinator's blocked-prompt read (#1158).
    assert_eq!(recent_reads(&team).len(), 4);
    team.clear_calls();

    let second = probe.observe().unwrap();
    // The idle and finished agents show the same rows: their screens are kept. The working
    // agent is read every pass.
    assert_eq!(
        recent_reads(&team),
        vec![format!(
            "pane read {} --source recent-unwrapped --lines 200",
            pane_of(3)
        )]
    );
    for (before, after) in first.iter().zip(&second) {
        assert_eq!(before.name, after.name);
        assert_eq!(before.screen, after.screen);
    }
    team.clear_calls();

    let changed = "> do the task\n\n● DONE: finished, and then some\n\n> \n";
    team.set_screen(1, changed);
    let third = probe.observe().unwrap();
    let reads = recent_reads(&team);
    assert!(
        reads.contains(&format!(
            "pane read {} --source recent-unwrapped --lines 200",
            pane_of(1)
        )),
        "{reads:?}"
    );
    assert!(
        !reads.iter().any(|read| read.contains(&pane_of(2))),
        "{reads:?}"
    );
    let finished = third.iter().find(|row| row.name == "finished").unwrap();
    assert_eq!(finished.screen.as_deref(), Some(changed));
}

#[test]
fn agents_the_pass_has_no_time_for_are_reported_unchecked_and_keep_their_memory() {
    let mut members = vec![member("coordinator", "running", Some("idle"), IDLE_SCREEN)];
    for index in 1..=3 {
        members.push(member(
            &format!("slow-{index}"),
            "running",
            Some("working"),
            WORKING_SCREEN,
        ));
    }
    // Every recent read hangs far past the pass's budget.
    let team = Team::new("budget", &members, 4, 30.0);
    let client = team.client();
    let drain_client = team.drain_client();
    let mut probe = ManagedProbe::new(&client, &drain_client, &team.registry, "coordinator")
        .with_teams_state(&team.registry.join("no-agent-teams"))
        .with_budget(Some(Duration::from_secs(2)), false);
    let mut state = WatchState::default();
    state.agents.insert(
        "slow-1".to_owned(),
        AgentMemory {
            episode: Some(Episode {
                kind: EpisodeKind::Stalled,
                since: 100.0,
                notified: false,
                notified_at: None,
                turn: None,
                turn_stamp: None,
                window: None,
            }),
            ..AgentMemory::default()
        },
    );
    let begun = Instant::now();
    let report = watch_agents_once(
        &mut probe,
        &mut NoNotices,
        &mut state,
        2_000.0,
        &watch_options(),
    );
    let elapsed = begun.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "the pass ignored its budget: {elapsed:?}"
    );
    assert_eq!(report["ok"], false, "{report:#}");
    assert_eq!(
        report["unchecked"],
        json!(["slow-1", "slow-2", "slow-3"]),
        "{report:#}"
    );
    assert_eq!(report["episodes"], json!([]), "{report:#}");
    let kept = state.agents["slow-1"].episode.as_ref().unwrap();
    assert_eq!((kept.kind, kept.since), (EpisodeKind::Stalled, 100.0));
}

#[test]
fn a_snapshot_answers_each_read_once_and_never_keeps_input() {
    let members = vec![
        member("coordinator", "running", Some("idle"), IDLE_SCREEN),
        member("one", "running", Some("idle"), IDLE_SCREEN),
    ];
    let team = Team::new("snapshot", &members, 3, 0.0);
    let client = team.client();
    client.begin_pass(None);
    for _ in 0..3 {
        assert_eq!(client.pane_info(&pane_of(1)).unwrap().pane_id, pane_of(1));
        assert_eq!(client.panes(None).unwrap().len(), 3);
        assert_eq!(client.workspace_label("wB").unwrap(), "team");
        assert_eq!(client.agent_pane("one").unwrap(), pane_of(1));
    }
    // An input is never answered from memory: each one reaches Herdr.
    for _ in 0..2 {
        let _ = client.send_keys(&pane_of(1), "Enter");
    }
    assert_eq!(
        team.calls(),
        vec![
            "pane list".to_owned(),
            "workspace get wB".to_owned(),
            "agent list".to_owned(),
            format!("pane send-keys {} Enter", pane_of(1)),
            format!("pane send-keys {} Enter", pane_of(1)),
        ]
    );
    // A new pass asks again.
    team.clear_calls();
    client.begin_pass(None);
    client.panes(None).unwrap();
    assert_eq!(team.calls(), vec!["pane list".to_owned()]);
}

#[test]
fn a_snapshot_read_after_typing_into_the_pane_asks_herdr_again() {
    // #1323 muse-drawn-prompt-missed: an effect through the snapshotting
    // client itself, such as a delivery typing a paste or pressing Enter on
    // a draft, must not then be answered from the pass snapshot: the snapshot
    // holds the screen from before the input, which made a drawn prompt read
    // as never drawn and a submitted draft read as still staged all pass.
    // The queue drain's own client is covered by #2834 below.
    let members = vec![
        member("coordinator", "running", Some("idle"), IDLE_SCREEN),
        member("one", "running", Some("idle"), "draft drawn"),
    ];
    let team = Team::new("snapshot-input", &members, 3, 0.0);
    let client = team.client();
    client.begin_pass(None);
    let pane = pane_of(1);
    assert_eq!(
        client.read(&pane, "visible", Some(200)).unwrap(),
        "draft drawn"
    );
    assert_eq!(
        client.read(&pane, "visible", Some(200)).unwrap(),
        "draft drawn"
    );
    // Enter submits the draft: behind Herdr, the pane now shows an empty editor.
    fs::write(
        team.tools.join("screens").join(format!("{pane}.after")),
        "editor empty",
    )
    .unwrap();
    client.send_keys(&pane, "Enter").unwrap();
    assert_eq!(
        client.read(&pane, "visible", Some(200)).unwrap(),
        "editor empty"
    );
    let reads = team
        .calls()
        .iter()
        .filter(|call| call.starts_with("pane read"))
        .count();
    assert_eq!(reads, 2, "{:?}", team.calls());
}

/// #720 agentctl-muse-stale-draft: the production probe finds the owner's requests waiting in a
/// registered agent's queue, with the reason recorded, and probable-misroute quarantines; an
/// agent's own message waiting is not the owner's, and an old quarantine is not news.
#[test]
fn the_probe_reads_owner_requests_waiting_and_quarantines_from_the_queues() {
    let members = vec![member("coordinator", "running", Some("idle"), IDLE_SCREEN)];
    let team = Team::new("owner-waits", &members, 1, 0.0);
    let client = team.client();
    let drain_client = team.drain_client();
    let mut probe = ManagedProbe::new(&client, &drain_client, &team.registry, "coordinator")
        .with_teams_state(&team.registry.join("no-agent-teams"));
    let queue = agent_queue::registry::directory(&team.registry, "coordinator")
        .unwrap()
        .join("queue");
    let key = "ab".repeat(32);
    for lane in ["inbox", "failed"] {
        private_dir(&queue.join(lane));
    }
    let write = |path: PathBuf, document: Value| {
        crate::agent::atomic_json(&path, &document).unwrap();
    };
    write(
        queue.join(format!("inbox/chat-{key}.json")),
        json!({"id": format!("chat-{key}"), "text": "[from Ada via slack #team]\nhi",
               "queued_at": 1_000.0, "delivery_error": "a draft is in the editor"}),
    );
    write(
        queue.join("inbox/lane.json"),
        json!({"id": "lane", "text": "[from lane via agentctl]\nstatus", "queued_at": 900.0}),
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    write(
        queue.join("failed/lost.json"),
        json!({"id": "lost", "text": "[from lane via agentctl]\nrelease the lock\nmore",
               "probable_misroute": true, "delivery_failed_at": now - 5.0,
               "delivery_error": "PROBABLE MISROUTE, quarantined"}),
    );
    write(
        queue.join("failed/plain.json"),
        json!({"id": "plain", "text": "x", "possibly_submitted": true,
               "delivery_failed_at": now - 5.0}),
    );
    write(
        queue.join("failed/ancient.json"),
        json!({"id": "ancient", "text": "x", "probable_misroute": true,
               "delivery_failed_at": now - 2.0 * 6.0 * 3600.0}),
    );
    let waiting = probe.waiting_owner_prompts();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].agent, "coordinator");
    assert_eq!(waiting[0].id, format!("chat-{key}"));
    assert_eq!(waiting[0].queued_at, 1_000.0);
    assert_eq!(
        waiting[0].reason.as_deref(),
        Some("a draft is in the editor")
    );
    let quarantined = probe.quarantined_misroutes(now - 6.0 * 3600.0);
    assert_eq!(quarantined.len(), 1, "{quarantined:?}");
    assert_eq!(quarantined[0].id, "lost");
    assert_eq!(quarantined[0].excerpt, "release the lock");
    assert!(!quarantined[0].owner);
    assert!(quarantined[0].path.ends_with("failed/lost.json"));
}

#[test]
fn a_spent_observation_budget_still_drains_every_queued_lane_and_reads_fresh_after() {
    // #2834 agentctl-delivery-lag: observation may spend the whole pass
    // budget, but its deadline cancels no queue drain. The deadline is a
    // state already past, never time this test waits out.
    let earlier = claude_idle("earlier output");
    let two_idle = claude_idle("two output");
    let three_idle = claude_idle("three output");
    let members = vec![
        member("coordinator", "running", Some("idle"), IDLE_SCREEN),
        drainable(member("lane-one", "running", Some("idle"), &earlier)),
        drainable(member("lane-two", "running", Some("idle"), &two_idle)),
        drainable(member("lane-three", "running", Some("idle"), &three_idle)),
    ];
    let team = Team::new("drain-budget", &members, 4, 0.0);
    let observer = team.client();
    let drain_client = team.drain_client();
    let manager = ManagedAgents::new(&drain_client, &team.registry).unwrap();
    let mut probe = ManagedProbe::new(&observer, &drain_client, &team.registry, "coordinator")
        .with_teams_state(&team.registry.join("no-agent-teams"));
    let stale = Duration::from_secs(600);
    let queue = |name: &str, prompt: &str, id: &str| {
        manager
            .queue_identified(name, prompt, None, None, Some(id))
            .unwrap();
    };

    // A check-only drain types nothing, so it keeps the observer's answers:
    // the pane changes under it and the pass still reads what it kept. A
    // real drain resets them, so the next read is the submitted screen,
    // not the idle one from before the typing.
    let freshness = "freshness prompt for lane one";
    queue("lane-one", freshness, "drain-freshness");
    observer.begin_pass(None);
    assert_eq!(
        observer.read(&pane_of(1), "visible", Some(200)).unwrap(),
        earlier
    );
    let rows = probe.drain_queues(stale, true, crate::prompt_time::now_millis(), None);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0]["queued"].as_u64(), rows[0]["typed"].as_u64()),
        (Some(1), Some(0)),
        "{rows:?}"
    );
    team.typing_screens(1, "later output", freshness);
    assert_eq!(
        observer.read(&pane_of(1), "visible", Some(200)).unwrap(),
        earlier,
        "a check-only drain reset the observer"
    );
    let rows = probe.drain_queues(stale, false, crate::prompt_time::now_millis(), None);
    assert_eq!(rows.len(), 1, "{rows:?} calls {:?}", team.calls());
    assert_eq!(rows[0]["typed"], rows[0]["queued"], "{rows:?}");
    assert_eq!(rows[0]["remaining"], 0, "{rows:?}");
    assert_eq!(
        observer.read(&pane_of(1), "visible", Some(200)).unwrap(),
        claude_submitted("later output", freshness),
        "a read after the drain came from before it"
    );

    // The spent budget itself: two idle lanes queued, the observer
    // deadline already past, and a check-only drain leaves that deadline
    // in force. The real drain still types both lanes, and reads after it
    // are fresh rather than cancelled. These aren't lane-one, because the
    // freshness drain above confirmed a delivery to it moments ago and
    // pacing (#3131) rightly spaces its next update; a recipient with no
    // confirmed delivery is due at once, which is the state this half
    // needs, and it shouldn't wait out a spacing to get there.
    let prompts = [
        (2, "lane-two", "two output", "budget prompt for lane two"),
        (
            3,
            "lane-three",
            "three output",
            "budget prompt for lane three",
        ),
    ];
    for (index, name, output, prompt) in prompts {
        team.typing_screens(index, output, prompt);
        queue(name, prompt, &format!("drain-budget-{index}"));
    }
    observer.begin_pass(Some(
        Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
    ));
    team.clear_calls();
    let rows = probe.drain_queues(stale, true, crate::prompt_time::now_millis(), None);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| row["typed"] == 0 && row["queued"] == 1),
        "{rows:?}"
    );
    let refused = observer
        .read(&pane_of(2), "visible", Some(200))
        .unwrap_err();
    assert!(
        refused.to_string().contains("cancelled"),
        "a check-only drain cleared the spent deadline: {refused}"
    );

    let rows = probe.drain_queues(stale, false, crate::prompt_time::now_millis(), None);
    assert_eq!(rows.len(), 2, "{rows:?} calls {:?}", team.calls());
    for (_, name, _, _) in prompts {
        let row = rows
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no drain row for {name}: {rows:?}"));
        assert_eq!(
            row["typed"],
            row["queued"],
            "{rows:?} calls {:?}",
            team.calls()
        );
        assert_eq!(row["queued"], 1, "{rows:?}");
        assert_eq!(row["remaining"], 0, "{rows:?}");
        assert!(row["drain_error"].is_null(), "{rows:?}");
    }
    let calls = team.calls();
    for (index, _, output, prompt) in prompts {
        assert!(
            calls.iter().any(|call| {
                call.starts_with(&format!("pane send-text {} ", pane_of(index)))
                    && call.contains(prompt)
            }),
            "the drain never typed {prompt:?}: {calls:?}"
        );
        assert_eq!(
            observer
                .read(&pane_of(index), "visible", Some(200))
                .unwrap(),
            claude_submitted(output, prompt),
            "a read after the spent-budget drain was not fresh"
        );
    }
}
