//! Finished stamps, parked holds and the designation a pass reads.
//!
//! Two probes share this file, because they prove different things.
//! `ControlProbe` owns a control view and records the writes a pass
//! asks for, which suits pass order and routing. Its stamp doesn't
//! keep a second copy of the tree rules: it stands the facts up as
//! the control layer's own nodes, simulates the subject finished,
//! and asks the production roll-up and eligibility predicate where
//! each report goes. A pass-order test can therefore fail when a
//! report (or the notice about it) lands somewhere production
//! wouldn't send it, where the recorded-chain copy this replaced
//! agreed with itself and not with the tree. Its report selection
//! is still its own, though: it skips journalled and departing
//! reports with warnings it writes itself, and the nodes it stands
//! up drop former tokens, provenance, malformed edges, and unowned
//! markers on the way across, so deleting `plan_rehome`'s pin
//! filter wouldn't redden it. It also can't fail when locks or the
//! queue scan are wrong. `RegistryProbe` therefore scripts only the observations and hands the control
//! view, the stamp, and the clear to the production probe over a
//! real registry, where the transaction reads real records and real
//! queue documents and chooses the destinations itself.

use super::*;
use crate::subagents::{
    controller_of, test_effective_tree, test_rehome_destination, Finished, FinishedTransaction,
    ManagerRole, Parked, RehomedReport, RoleRoot, TestControlNode, TestEdge, TestRehomeDestination,
    Unowned, MANAGER_ROLE_SCHEMA, PARKED_SCHEMA, UNOWNED_SCHEMA,
};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
// Directly, because `finished` in this module names this test
// module itself, not the production one.
use crate::agent_watch::finished::{
    recorded_report_findings, refresh_parked_holds, same_finished_stamp,
};

#[derive(Default)]
struct ControlProbe {
    passes: Vec<Vec<Observation>>,
    facts: ControlFacts,
    stamps: Vec<(String, Finished, usize)>,
    clears: Vec<String>,
    visible: Vec<(String, String)>,
    /// The outcome every stamp answers with, by name.
    outcome: &'static str,
    fail_observe: bool,
    fail_rebuild: bool,
    /// The token each stamp was asked to bind to.
    stamp_tokens: Vec<Option<String>>,
    /// Lanes holding a current grant, which the narrow control view
    /// deliberately doesn't carry. Nobody is granted by default, so
    /// a fixture that wants an eligible ancestor has to say so.
    granted: BTreeSet<String>,
    /// Lanes a pending revive, rename or restart journal pins,
    /// which the narrow control view deliberately doesn't carry:
    /// production reads the pins again inside the transaction,
    /// under its locks, so the fixture states them beside the
    /// probe whose stamp simulates that transaction.
    journalled: BTreeSet<String>,
    terminal_unjudged: bool,
    /// Status-file changes the rest between passes wakes for.
    status_changes: usize,
}

impl ControlProbe {
    /// The control layer's own nodes over these facts, at `now`.
    /// Only the facts a fixture states ride across: a grant under
    /// the designated root where the fixture granted somebody, the
    /// recorded and remembered edges by token, and whether a lane
    /// is parked, finished, departing, standing or terminal. A
    /// lane the fixture never gave an edge is free-floating rather
    /// than deliberately unowned, since the narrow view can't tell
    /// those apart and free is what its recipients already assumed.
    fn control_nodes(&self, now: f64) -> Vec<TestControlNode> {
        let registry = "/registry".to_owned();
        let root = self
            .facts
            .designated
            .clone()
            .unwrap_or_else(|| "coordinator".to_owned());
        let root_token = self
            .facts
            .node(&root)
            .map_or_else(|| format!("token-{root}"), |node| node.token.clone());
        let edge = |name: &str| TestEdge {
            agent: name.to_owned(),
            registry: registry.clone(),
            token: self
                .facts
                .node(name)
                .map_or_else(|| format!("token-{name}"), |node| node.token.clone()),
            proof: "assigned".to_owned(),
            unknown: Default::default(),
        };
        self.facts
            .nodes
            .iter()
            .map(|fact| TestControlNode {
                name: fact.name.clone(),
                token: fact.token.clone(),
                former_tokens: Vec::new(),
                managed_by: fact.recorded_manager.as_deref().map(&edge),
                managed_by_malformed: false,
                created_by: None,
                lifecycle: fact.lifecycle.clone(),
                manager_role: self.granted.contains(&fact.name).then(|| ManagerRole {
                    schema: MANAGER_ROLE_SCHEMA.to_owned(),
                    state: "granted".to_owned(),
                    grant_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
                    root: Some(RoleRoot {
                        name: root.clone(),
                        registry: registry.clone(),
                        token: root_token.clone(),
                        unknown: Default::default(),
                    }),
                    changed_at: 1.0,
                    proof: json!({
                        "kind": "designated-coordinator",
                        "agent": root.clone(),
                        "token": root_token.clone(),
                    }),
                    charter_message_id: None,
                    charter_attempt: Some(1),
                    brief_sha256: None,
                    unknown: Default::default(),
                }),
                parked: fact.parked_review_at.map(|review_at| Parked {
                    schema: PARKED_SCHEMA.to_owned(),
                    parked_at: 1.0,
                    parked_by: json!({"kind": "owner-console", "user": "owner"}),
                    reason: "finished".to_owned(),
                    review_at,
                    previous_managed_by: fact.parked_manager.as_deref().map(&edge),
                    unknown: Default::default(),
                }),
                unowned: None,
                finished: fact.finished.clone(),
                departing: fact.departing,
                standing: fact.standing,
                now,
                reachable: matches!(fact.lifecycle.as_str(), "running" | "starting"),
            })
            .collect()
    }
}

impl Probe for ControlProbe {
    fn observe(&mut self) -> Result<Vec<Observation>> {
        if self.fail_observe {
            return Err(fail("the team could not be listed"));
        }
        Ok(if self.passes.is_empty() {
            Vec::new()
        } else {
            self.passes.remove(0)
        })
    }
    fn visible_screens(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.visible)
    }
    fn terminal_server_unjudged(&mut self) -> bool {
        self.terminal_unjudged
    }
    fn wait_for_status_change(&mut self, clock: &dyn Clock, duration: Duration) -> bool {
        if self.status_changes > 0 {
            self.status_changes -= 1;
            return true;
        }
        clock.sleep(duration);
        false
    }
    fn control_facts(&mut self) -> Option<ControlFacts> {
        Some(self.facts.clone())
    }
    fn rebuild_control_facts(&mut self) -> Option<Result<ControlFacts>> {
        if self.fail_rebuild {
            return Some(Err(fail("the control view could not be read")));
        }
        Some(Ok(self.facts.clone()))
    }
    fn stamp_finished(
        &mut self,
        agent: &str,
        stamp: &StampRequest,
        queued_inputs: usize,
        expected_token: Option<&str>,
        now: f64,
    ) -> Option<Result<StampOutcome>> {
        let stamp = &stamp.0;
        self.stamp_tokens.push(expected_token.map(str::to_owned));
        self.stamps
            .push((agent.to_owned(), stamp.clone(), queued_inputs));
        if self.outcome == "cancelled" {
            return Some(Ok(StampOutcome(FinishedTransaction::CancelledByWork {
                items: vec!["brief-1".to_owned()],
                queued_inputs,
                unreadable_queue: vec!["inbox.v2/broken.json".to_owned()],
            })));
        }
        // The production plan, over control nodes: simulate the
        // subject finished, then place each report against the tree
        // the previous report's write left. A parked report takes
        // its chain from the subject's effective ancestors and every
        // other report from its own roll-up, which is the
        // distinction a recorded chain can't make at all. A report a
        // journal or its own stop pins isn't rewritten, and the
        // warning names it the way the transaction's does.
        let registry = Path::new("/registry");
        let mut nodes = self.control_nodes(now);
        for node in &mut nodes {
            if node.name == agent {
                node.finished = Some(stamp.clone());
            }
        }
        let mut warnings = Vec::new();
        let mut report_names = Vec::new();
        for fact in &self.facts.nodes {
            if fact.name == agent
                || (fact.recorded_manager.as_deref() != Some(agent)
                    && fact.parked_manager.as_deref() != Some(agent))
            {
                continue;
            }
            if self.journalled.contains(&fact.name) {
                warnings.push(format!(
                    "direct reports: {:?} carries a pending revive, rename, or restart \
                     journal, so it wasn't rewritten",
                    fact.name
                ));
                continue;
            }
            if fact.departing {
                warnings.push(format!(
                    "direct reports: {:?} is departing, so it wasn't rewritten",
                    fact.name
                ));
                continue;
            }
            report_names.push(fact.name.clone());
        }
        let mut reports = Vec::new();
        for report in &report_names {
            let tree = test_effective_tree(&nodes, registry, self.facts.designated.as_deref());
            let parked = nodes
                .iter()
                .find(|node| &node.name == report)
                .is_some_and(|node| node.parked.is_some());
            let chain = if parked {
                tree.ancestors(agent)
            } else {
                tree.ancestors(report)
            };
            let destination = match test_rehome_destination(
                &nodes,
                &tree,
                registry,
                self.facts.designated.as_deref(),
                &chain,
                Some(agent),
                report,
            ) {
                TestRehomeDestination::Manager(manager) => Some(manager),
                TestRehomeDestination::Unowned => None,
            };
            let destination_edge = destination.as_deref().map(|manager| TestEdge {
                agent: manager.to_owned(),
                registry: "/registry".to_owned(),
                token: nodes
                    .iter()
                    .find(|node| node.name == manager)
                    .map_or_else(|| format!("token-{manager}"), |node| node.token.clone()),
                proof: "assigned".to_owned(),
                unknown: Default::default(),
            });
            for node in &mut nodes {
                if &node.name != report {
                    continue;
                }
                if let Some(parked) = &mut node.parked {
                    // The park stands; its memory settles on the
                    // destination and any stray recorded edge goes.
                    parked.previous_managed_by = destination_edge.clone();
                    node.managed_by = None;
                    node.unowned = None;
                } else {
                    node.unowned = destination_edge.is_none().then(|| Unowned {
                        schema: UNOWNED_SCHEMA.to_owned(),
                        unowned_at: now,
                        proof: json!({"kind": "stop"}),
                        reason: Some("stop".to_owned()),
                        unknown: Default::default(),
                    });
                    node.managed_by = destination_edge.clone();
                }
            }
            reports.push(RehomedReport {
                name: report.clone(),
                destination,
            });
        }
        // Back into the narrow facts, with each moved report's
        // recipient re-read from the production walk over the tree
        // its write left rather than assumed to be its destination.
        for fact in &mut self.facts.nodes {
            if fact.name == agent {
                fact.finished = Some(stamp.clone());
                continue;
            }
            if !reports.iter().any(|report| report.name == fact.name) {
                continue;
            }
            let node = nodes
                .iter()
                .find(|node| node.name == fact.name)
                .expect("a moved report is a control node");
            fact.recorded_manager = node.managed_by.as_ref().map(|edge| edge.agent.clone());
            fact.parked_manager = node
                .parked
                .as_ref()
                .and_then(|parked| parked.previous_managed_by.as_ref())
                .map(|edge| edge.agent.clone());
            fact.recipient = controller_of(
                &nodes,
                registry,
                self.facts.designated.as_deref(),
                &fact.name,
            );
        }
        Some(Ok(StampOutcome(FinishedTransaction::Stamped {
            reports,
            warnings,
            unreadable: Vec::new(),
            unreadable_queue: Vec::new(),
        })))
    }
    fn clear_finished(
        &mut self,
        agent: &str,
        _expected_token: Option<&str>,
    ) -> Option<Result<bool>> {
        self.clears.push(agent.to_owned());
        let mut cleared = false;
        for node in &mut self.facts.nodes {
            if node.name == agent {
                cleared = node.finished.take().is_some();
            }
        }
        Some(Ok(cleared))
    }
}

/// A lane the pass checked properly, unless a test says otherwise:
/// a recognised harness, and the token its status row carried.
fn observation(name: &str, status: &str, screen: Option<&str>) -> Observation {
    let mut row = super::observation(name, status, screen);
    row.harness = Some("muse".to_owned());
    row.record_token = Some(format!("token-{name}"));
    row
}

fn node(name: &str) -> ControlFact {
    ControlFact {
        name: name.to_owned(),
        token: format!("token-{name}"),
        lifecycle: "running".to_owned(),
        ..ControlFact::default()
    }
}

fn facts(nodes: Vec<ControlFact>) -> ControlFacts {
    ControlFacts {
        designated: Some("coordinator".to_owned()),
        nodes,
    }
}

fn notice(agent: &str, kind: EpisodeKind, detail: &str) -> PendingNotice {
    PendingNotice {
        not_before: None,
        parked_review: false,
        agent: agent.to_owned(),
        kind,
        since: 0.0,
        detail: detail.to_owned(),
        next: Vec::new(),
        recipient: None,
        redirected: false,
        redirected_from: None,
        delivery: None,
        retry: Retry::default(),
        idle_level: kind.idle_escalation().then_some(0),
        due_at: Some(0.0),
        turn_end_at: None,
        turn_stamp: None,
    }
}

/// A clock tests move by hand, so no test here waits on a wall clock.
struct FixedClock(std::cell::Cell<f64>);

impl Clock for FixedClock {
    fn now(&self) -> f64 {
        self.0.get()
    }
    fn sleep(&self, duration: Duration) {
        self.0.set(self.0.get() + duration.as_secs_f64());
    }
}

#[test]
fn a_verdict_stamps_before_its_notice_is_due_and_work_cancels_it_by_name() {
    let mut options = options();
    options.child_done = Duration::from_secs(3600);
    // The watcher flag shapes notices only. Record standing is the
    // exemption, and this record doesn't carry it.
    options.standing = vec!["lane".to_owned()];
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = ControlProbe {
        passes: vec![vec![observation("lane", "idle", Some(DONE_SCREEN))]],
        facts: facts(vec![node("coordinator"), node("lane")]),
        ..ControlProbe::default()
    };
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(probe.stamps.len(), 1, "{report}");
    let (agent, stamp, queued) = &probe.stamps[0];
    assert_eq!(agent, "lane");
    assert_eq!(stamp.kind, "done");
    assert_eq!(
        stamp.verdict.as_deref(),
        Some("DONE: the thing is complete")
    );
    assert_eq!(*queued, 0);
    assert!(notifier.sent.is_empty(), "the notice isn't due for an hour");
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "stamped",
        "{report}"
    );

    // Work standing in the queue cancels a verdict, and the pass
    // report names the items and the document nobody could read.
    let mut probe = ControlProbe {
        passes: vec![vec![observation("lane", "idle", Some(DONE_SCREEN))]],
        facts: facts(vec![node("coordinator"), node("lane")]),
        outcome: "cancelled",
        ..ControlProbe::default()
    };
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cancelled-by-work",
        "{report}"
    );
    assert_eq!(report["finished_stamps"][0]["items"][0], "brief-1");
    assert_eq!(
        report["finished_stamps"][0]["unreadable_queue"][0],
        "inbox.v2/broken.json"
    );
}

#[test]
fn a_dead_harness_stamps_only_when_its_episode_comes_due() {
    let mut options = options();
    options.dead = Duration::from_secs(300);
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let gone = || {
        let mut row = observation("lane", "gone", None);
        row.detail = "the pane is gone".to_owned();
        vec![row]
    };
    let mut probe = ControlProbe {
        passes: vec![gone(), gone(), gone()],
        facts: facts(vec![node("coordinator"), node("lane")]),
        ..ControlProbe::default()
    };
    watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 299.0, &options);
    assert!(probe.stamps.is_empty(), "gone isn't due yet");
    watch_agents_once(&mut probe, &mut notifier, &mut state, 300.0, &options);
    assert_eq!(probe.stamps.len(), 1);
    assert_eq!(probe.stamps[0].1.kind, "dead");
    assert_eq!(probe.stamps[0].1.since, 0.0);
    assert!(probe.stamps[0].1.verdict.is_none());
}

#[test]
fn the_same_finish_is_judged_per_kind() {
    // A rewrapped prefix, with no turn identity on either read: the
    // screen-only lane settles on its words.
    let full = Finished::verdict(false, 100.0, None, None, "DONE: the thing is complete now");
    let prefix = Finished::verdict(false, 400.0, None, None, "DONE: the thing is");
    assert!(same_finished_stamp(&full, &prefix));
    // A turn end arriving late moves `since` under the same verdict,
    // and `since` isn't verdict identity.
    let early = Finished::verdict(
        false,
        500.0,
        None,
        Some(90.0),
        "DONE: the thing is complete",
    );
    let late = Finished::verdict(false, 90.0, None, Some(90.0), "DONE: the thing is complete");
    assert!(same_finished_stamp(&early, &late));
    // Turn ends that disagree are two turns, however alike the words.
    let newer = Finished::verdict(
        false,
        900.0,
        None,
        Some(900.0),
        "DONE: the thing is complete",
    );
    assert!(!same_finished_stamp(&late, &newer));
    // Turn stamps decide where both exist, words included.
    let stamped = Finished::verdict(true, 90.0, Some(7.0), Some(90.0), "BLOCKED: a decision");
    let same_turn = Finished::verdict(false, 95.0, Some(7.0), Some(95.0), "DONE: other words");
    let other_turn = Finished::verdict(true, 90.0, Some(8.0), Some(90.0), "BLOCKED: a decision");
    assert!(same_finished_stamp(&stamped, &same_turn));
    assert!(!same_finished_stamp(&stamped, &other_turn));
    // A dead stamp stands with its episode, and a harness that came
    // back and died again has a new one. Dead never matches a verdict.
    assert!(same_finished_stamp(
        &Finished::dead(10.0),
        &Finished::dead(10.0)
    ));
    assert!(!same_finished_stamp(
        &Finished::dead(10.0),
        &Finished::dead(20.0)
    ));
    assert!(!same_finished_stamp(&Finished::dead(90.0), &late));
}

#[test]
fn check_only_the_quick_check_unchecked_and_a_probe_error_stamp_nothing() {
    let mut options = options();
    options.approval = Duration::ZERO;
    let seen = || vec![observation("lane", "idle", Some(DONE_SCREEN))];

    let mut check_only = options.clone();
    check_only.check_only = true;
    let mut probe = ControlProbe {
        passes: vec![seen()],
        facts: facts(vec![node("coordinator"), node("lane")]),
        ..ControlProbe::default()
    };
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &check_only,
    );
    assert!(probe.stamps.is_empty() && probe.clears.is_empty());

    // Unchecked: the pass ran out of time, so it proved nothing.
    let mut unchecked = observation("lane", UNCHECKED, None);
    unchecked.detail = "the budget ran out".to_owned();
    let mut probe = ControlProbe {
        passes: vec![vec![unchecked]],
        facts: facts(vec![node("coordinator"), node("lane")]),
        ..ControlProbe::default()
    };
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert!(probe.stamps.is_empty());

    let mut probe = ControlProbe {
        facts: facts(vec![node("coordinator"), node("lane")]),
        fail_observe: true,
        ..ControlProbe::default()
    };
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert!(probe.stamps.is_empty());

    // An unreadable screen holds the episode and proves neither side.
    let mut probe = ControlProbe {
        passes: vec![vec![observation("lane", "idle", None)]],
        facts: facts(vec![node("coordinator"), node("lane")]),
        ..ControlProbe::default()
    };
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert!(probe.stamps.is_empty());

    // The quick check reports the prompt and writes no stamp.
    let mut state = WatchState::default();
    state.agents.entry("lane".to_owned()).or_default();
    let mut probe = ControlProbe {
        facts: facts(vec![node("coordinator"), node("lane")]),
        visible: vec![("lane".to_owned(), PROMPT_SCREEN.to_owned())],
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let quick = check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options);
    assert!(quick.is_some(), "the prompt was found");
    assert!(probe.stamps.is_empty() && probe.clears.is_empty());
}

#[test]
fn record_standing_and_the_designation_exempt_and_work_clears_a_stamp() {
    let options = options();
    let mut standing = node("standing-lane");
    standing.standing = true;
    let mut probe = ControlProbe {
        passes: vec![vec![
            observation("standing-lane", "idle", Some(DONE_SCREEN)),
            observation("coord2", "idle", Some(DONE_SCREEN)),
        ]],
        facts: ControlFacts {
            designated: Some("coord2".to_owned()),
            nodes: vec![node("coordinator"), node("coord2"), standing],
        },
        ..ControlProbe::default()
    };
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert!(probe.stamps.is_empty(), "{report}");
    let rows = report["finished_stamps"].as_array().unwrap();
    assert!(
        rows.iter().all(|row| row["outcome"] == "exempt"),
        "{report}"
    );

    // Sustained work clears, and so does idle on a newer turn. One
    // working pass is a flicker, and idleness on the stamped turn,
    // or with no turn identity at all, doesn't clear either.
    let finished_node = |name: &str| {
        let mut lane = node(name);
        lane.finished = Some(Finished::verdict(
            false,
            100.0,
            Some(50.0),
            Some(100.0),
            "DONE: old",
        ));
        lane
    };
    let mut newer = observation("newer", "idle", Some(IDLE_SCREEN));
    newer.transcript = Some(Activity {
        prompt_at: Some(200.0),
        turn_ends: vec![crate::harness::transcript::TurnEnd {
            at: 300.0,
            outcome: "completed".to_owned(),
        }],
        ..Activity::default()
    });
    // The same newer turn under a predecessor's token proves
    // nothing about the successor now carrying the name, so its
    // stamp isn't judged here at all.
    let mut successor = observation("successor", "idle", Some(IDLE_SCREEN));
    successor.record_token = Some("token-predecessor".to_owned());
    successor.transcript = newer.transcript.clone();
    let mut probe = ControlProbe {
        passes: vec![
            vec![
                observation("worker", "working", Some("◆ building\n")),
                newer,
                successor,
                observation("quiet", "idle", Some(IDLE_SCREEN)),
            ],
            vec![observation("worker", "working", Some("◆ building\n"))],
        ],
        facts: facts(vec![
            node("coordinator"),
            finished_node("worker"),
            finished_node("newer"),
            finished_node("successor"),
            finished_node("quiet"),
        ]),
        ..ControlProbe::default()
    };
    let mut state = WatchState::default();
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut state,
        400.0,
        &options,
    );
    assert_eq!(
        probe.clears,
        ["newer"],
        "one working pass doesn't clear a stamp"
    );
    watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut state,
        500.0,
        &options,
    );
    assert_eq!(probe.clears, ["newer", "worker"]);
}

#[test]
fn a_lane_finished_this_pass_doesnt_take_this_passs_notices() {
    let mut options = options();
    options.idle = Duration::ZERO;
    let mut manager = node("manager");
    manager.recipient = Some("coordinator".to_owned());
    let mut worker = node("worker");
    worker.recorded_manager = Some("manager".to_owned());
    worker.recipient = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![vec![
            observation("manager", "idle", Some(DONE_SCREEN)),
            observation("worker", "idle", Some(IDLE_SCREEN)),
        ]],
        facts: facts(vec![node("coordinator"), manager, worker]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(
        &mut probe,
        &mut notifier,
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert_eq!(probe.stamps.len(), 1, "{report}");
    assert!(
        notifier.sent.iter().all(|(to, ..)| to == "coordinator"),
        "{report} {:?}",
        notifier.sent
    );
    assert!(
        notifier
            .sent
            .iter()
            .any(|(_, text, _)| text.contains("- worker:")),
        "{:?}",
        notifier.sent
    );
    assert_eq!(
        report["finished_stamps"][0]["reports"][0]["destination"], "coordinator",
        "{report}"
    );
}

#[test]
fn a_report_skips_ineligible_ancestors_and_its_notice_follows_it() {
    // coordinator -> lieutenant (granted) -> parked-chief (granted,
    // parked) -> nominal (no grant) -> manager -> worker. The
    // destination the pass owes is the lieutenant: a probe that
    // rehomed everything to the coordinator would send the worker's
    // notice there instead, and one that took the nearest ancestor
    // would land the report on a lane that can't hold it.
    let mut options = options();
    options.idle = Duration::ZERO;
    let mut lieutenant = node("lieutenant");
    lieutenant.recorded_manager = Some("coordinator".to_owned());
    lieutenant.recipient = Some("coordinator".to_owned());
    let mut parked = node("parked-chief");
    parked.recorded_manager = Some("lieutenant".to_owned());
    parked.parked_review_at = Some(90_000.0);
    let mut nominal = node("nominal");
    nominal.recorded_manager = Some("parked-chief".to_owned());
    let mut manager = node("manager");
    manager.recorded_manager = Some("nominal".to_owned());
    manager.recipient = Some("lieutenant".to_owned());
    let mut worker = node("worker");
    worker.recorded_manager = Some("manager".to_owned());
    worker.recipient = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![vec![
            observation("manager", "idle", Some(DONE_SCREEN)),
            observation("worker", "idle", Some(IDLE_SCREEN)),
        ]],
        facts: facts(vec![
            node("coordinator"),
            lieutenant,
            parked,
            nominal,
            manager,
            worker,
        ]),
        granted: BTreeSet::from(["lieutenant".to_owned(), "parked-chief".to_owned()]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(
        &mut probe,
        &mut notifier,
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["reports"][0]["destination"], "lieutenant",
        "{report}"
    );
    assert_eq!(
        probe
            .facts
            .node("worker")
            .unwrap()
            .recorded_manager
            .as_deref(),
        Some("lieutenant")
    );
    let worker_notice = notifier
        .sent
        .iter()
        .find(|(_, text, _)| text.contains("- worker:"))
        .expect("the worker's notice went out");
    assert_eq!(
        worker_notice.0, "lieutenant",
        "the notice followed the report, not the old tree: {:?}",
        notifier.sent
    );

    // Nobody eligible anywhere, the designated coordinator included:
    // the report takes the unowned marker, and its notice still sinks
    // to the configured coordinator, because a sink needs a recipient
    // even when the tree hasn't got one.
    let mut stopped = node("coordinator");
    stopped.lifecycle = "stopped".to_owned();
    let mut manager = node("manager");
    manager.recorded_manager = Some("coordinator".to_owned());
    let mut worker = node("worker");
    worker.recorded_manager = Some("manager".to_owned());
    worker.recipient = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![vec![
            observation("manager", "idle", Some(DONE_SCREEN)),
            observation("worker", "idle", Some(IDLE_SCREEN)),
        ]],
        facts: facts(vec![stopped, manager, worker]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(
        &mut probe,
        &mut notifier,
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert!(
        report["finished_stamps"][0]["reports"][0]["destination"].is_null(),
        "a stopped coordinator isn't a destination: {report}"
    );
    assert!(
        notifier.sent.iter().all(|(to, ..)| to == "coordinator"),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn parked_notices_wait_for_the_review_and_alarms_never_do() {
    let mut options = options();
    options.approval = Duration::ZERO;
    options.dead = Duration::ZERO;
    let parked = |name: &str| {
        let mut lane = node(name);
        lane.parked_review_at = Some(10_000.0);
        lane.recipient = Some("coordinator".to_owned());
        lane
    };
    let mut gone = observation("dead-lane", "gone", None);
    gone.detail = "the pane is gone".to_owned();
    let mut probe = ControlProbe {
        passes: vec![
            vec![
                observation("done-lane", "idle", Some(DONE_SCREEN)),
                observation("prompt-lane", "idle", Some(PROMPT_SCREEN)),
                gone,
            ],
            vec![observation("done-lane", "idle", Some(DONE_SCREEN))],
        ],
        facts: facts(vec![
            node("coordinator"),
            parked("done-lane"),
            parked("prompt-lane"),
            parked("dead-lane"),
        ]),
        ..ControlProbe::default()
    };
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 10.0, &options);
    let sent: String = notifier
        .sent
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect();
    assert!(sent.contains("- prompt-lane:"), "{report} {sent}");
    assert!(sent.contains("- dead-lane:"), "{report} {sent}");
    assert!(!sent.contains("- done-lane:"), "a finish waits: {sent}");
    assert_eq!(state.pending.len(), 1);
    assert_eq!(state.pending[0].not_before, Some(10_000.0));

    // The review passes, and what's still current goes out marked.
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 10_000.0, &options);
    let sent: String = notifier
        .sent
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect();
    assert!(
        sent.contains("- done-lane: parked review:"),
        "{report} {sent}"
    );
    assert!(state.pending.is_empty(), "{report}");
}

#[test]
fn an_unpark_releases_a_repark_extends_and_a_red_alert_waits() {
    let options = options();
    let mut red = notice("lane", EpisodeKind::IdleNoVerdict, "idle");
    red.idle_level = Some(3);
    red.since = -90_000.0;
    let mut state = WatchState {
        pending: vec![
            red,
            notice("blocked", EpisodeKind::ChildDone, "BLOCKED: a decision"),
        ],
        ..Default::default()
    };
    let view = |review: Option<f64>| {
        let mut lane = node("lane");
        lane.parked_review_at = review;
        let mut blocked = node("blocked");
        blocked.parked_review_at = review;
        facts(vec![node("coordinator"), lane, blocked])
    };
    refresh_parked_holds(&mut state, Some(&view(Some(5_000.0))), &[], 100.0, &options);
    assert_eq!(state.pending[0].not_before, Some(5_000.0), "red waits too");
    assert_eq!(
        state.pending[1].not_before, None,
        "a blocked verdict never waits"
    );
    // A re-park extends the hold rather than leaving the old date.
    refresh_parked_holds(&mut state, Some(&view(Some(9_000.0))), &[], 100.0, &options);
    assert_eq!(state.pending[0].not_before, Some(9_000.0));
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 5_000.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("- blocked:"));
    assert_eq!(state.pending.len(), 1, "the red alert is still held");

    // The unpark releases it in the next pass, unmarked.
    refresh_parked_holds(&mut state, Some(&view(None)), &[], 5_100.0, &options);
    assert_eq!(state.pending[0].not_before, None);
    flush_notices(&mut state, &mut notifier, 5_100.0, &options);
    assert!(state.pending.is_empty(), "{:?}", notifier.sent);
    assert!(notifier.sent[1].1.contains("RED ALERT"));
    assert!(!notifier.sent[1].1.contains("parked review"));
}

#[test]
fn a_held_notice_stays_out_of_tier0_and_older_state_reads_unchanged() {
    let options = WatchAgentsOptions {
        pacing: agent_queue::pacing::Policy::default(),
        ..options()
    };
    let mut state = WatchState::default();
    state
        .agents
        .entry("coordinator".to_owned())
        .or_default()
        .last_status = Some("idle".to_owned());
    let mut held = notice("lane-a", EpisodeKind::ChildDone, "DONE: a");
    held.not_before = Some(10_000.0);
    state.pending = vec![held, notice("lane-b", EpisodeKind::ChildDone, "DONE: b")];
    let mut notifier = RecordingNotifier::default();
    flush_notices(&mut state, &mut notifier, 100.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("lane-b"));
    assert!(!notifier.sent[0].1.contains("lane-a"));
    assert_eq!(state.pending.len(), 1, "the held entry keeps its timer");

    // State an older watcher wrote carries neither field.
    let old: PendingNotice = serde_json::from_value(json!({
        "agent": "lane", "kind": "child-done", "since": 1.0, "detail": "DONE: x",
    }))
    .unwrap();
    assert_eq!(old.not_before, None);
    assert!(!old.parked_review);
}

#[test]
fn the_designation_is_read_every_pass_and_a_stale_sink_is_named() {
    let options = options();
    let mut manager = node("manager");
    manager.recipient = Some("coordinator".to_owned());
    let mut lane_a = node("lane-a");
    lane_a.recipient = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![
            vec![
                observation("manager", "working", Some("◆ dispatching\n")),
                observation("lane-a", "idle", Some(DONE_SCREEN)),
            ],
            vec![observation("lane-b", "idle", Some(DONE_SCREEN))],
        ],
        facts: facts(vec![node("coordinator"), manager, lane_a, node("lane-b")]),
        ..ControlProbe::default()
    };
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    watch_agents_once(&mut probe, &mut notifier, &mut state, 10.0, &options);
    assert_eq!(notifier.sent[0].0, "manager", "{:?}", notifier.sent);

    // A handover under the running watcher: the walk now sinks
    // lane-b to the new designated coordinator, and the configured
    // `--coordinator` overrides that sink alone. The report names the
    // disagreement instead of letting the flag become the tree.
    probe.facts.designated = Some("coord2".to_owned());
    probe.facts.nodes.push(node("coord2"));
    for node in &mut probe.facts.nodes {
        if node.name == "lane-b" {
            node.recipient = Some("coord2".to_owned());
        }
    }
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 20.0, &options);
    assert_eq!(
        notifier.sent[1].0, "coordinator",
        "{report} {:?}",
        notifier.sent
    );
    assert_eq!(report["designation"]["designated"], "coord2", "{report}");
    assert_eq!(
        report["designation"]["configured_coordinator"], "coordinator",
        "{report}"
    );
    assert!(
        report["designation"]["disagreement"]
            .as_str()
            .is_some_and(|text| text.contains("coord2")),
        "{report}"
    );
}

#[test]
fn the_health_sweep_names_recorded_reports_and_cloud_stays_unproved() {
    let mut finished_manager = node("old-manager");
    finished_manager.finished = Some(Finished::dead(10.0));
    let mut stopping = node("stopping-manager");
    stopping.lifecycle = "stopping".to_owned();
    let mut under_finished = node("report-a");
    under_finished.recorded_manager = Some("old-manager".to_owned());
    let mut under_stopping = node("report-b");
    under_stopping.recorded_manager = Some("stopping-manager".to_owned());
    let mut under_absent = node("report-c");
    under_absent.recorded_manager_absent = Some("archived-manager".to_owned());
    let view = facts(vec![
        node("coordinator"),
        finished_manager,
        stopping,
        under_finished,
        under_stopping,
        under_absent,
    ]);
    let findings = recorded_report_findings(&view);
    assert_eq!(findings.len(), 3, "{findings:?}");
    assert_eq!(findings[0]["manager_state"], "finished");
    assert_eq!(findings[1]["manager_state"], "stopping");
    assert_eq!(findings[2]["manager_state"], "archived-or-absent");
    for finding in &findings {
        assert!(
            finding["remedy"]
                .as_str()
                .is_some_and(|text| text.contains("agentctl manage")),
            "{finding}"
        );
    }

    let cloud = cloud_health_row(&json!({
        "name": "cloud-lane", "lifecycle": "running", "agent_status": "done",
        "cloud": {"harness": "muse", "status": "done", "last_activity_unix_ms": 1,
                  "activity": "idle", "last_outcome": "completed"},
    }));
    assert_eq!(cloud["finished"], "unproved", "{cloud}");
    assert!(
        cloud["finished_proof"]
            .as_str()
            .is_some_and(|text| text.contains("until somebody stops them")),
        "{cloud}"
    );
}

/// A notifier that keeps the send kind beside every message.
#[derive(Default)]
struct KindNotifier {
    sent: Vec<(String, SendKind)>,
}

impl Notifier for KindNotifier {
    fn notify(&mut self, _to: &str, _text: &str, message_id: &str) -> Result<String> {
        self.sent.push((message_id.to_owned(), SendKind::Ordinary));
        Ok("pending".to_owned())
    }
    fn notify_expiring_with_kind(
        &mut self,
        kind: SendKind,
        _to: &str,
        _text: &str,
        message_id: &str,
        _ttl: Option<Duration>,
        _supersede_key: Option<&str>,
    ) -> Result<String> {
        self.sent.push((message_id.to_owned(), kind));
        Ok("pending".to_owned())
    }
    fn notify_tier0_with_kind(
        &mut self,
        kind: SendKind,
        _to: &str,
        _text: &str,
        message_id: &str,
        _owed_since: f64,
        _entry_count: usize,
        _supersede_key: &str,
    ) -> Result<String> {
        self.sent.push((message_id.to_owned(), kind));
        Ok("pending".to_owned())
    }
}

#[test]
fn digests_and_tier0_are_watcher_notices_not_work() {
    let options = WatchAgentsOptions {
        pacing: agent_queue::pacing::Policy::default(),
        ..options()
    };
    let mut state = WatchState::default();
    state
        .agents
        .entry("coordinator".to_owned())
        .or_default()
        .last_status = Some("idle".to_owned());
    state.pending = vec![
        notice("lane-a", EpisodeKind::ChildDone, "DONE: a"),
        notice("lane-b", EpisodeKind::Dead, "the pane is gone"),
    ];
    let mut notifier = KindNotifier::default();
    flush_notices(&mut state, &mut notifier, 100.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier
            .sent
            .iter()
            .all(|(_, kind)| *kind == SendKind::WatcherNotice && !kind.work_bearing()),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn anything_pending_keeps_the_verdict_and_raises_the_queue_beside_it() {
    let options = options();
    let memory = AgentMemory::default();
    // Interactive: a verdict beside a waiting digest, and idleness
    // beside one, which stays the delivery path's business.
    let mut done = observation("lane", "idle", Some(DONE_SCREEN));
    done.has_pending = true;
    assert_eq!(
        classify(&done, &options, &memory, 1_000.0).map(|found| found.kind),
        Some(EpisodeKind::ChildDone)
    );
    let mut quiet = observation("lane", "idle", Some(IDLE_SCREEN));
    quiet.has_pending = true;
    assert!(classify(&quiet, &options, &memory, 1_000.0).is_none());

    // An unrecognised harness takes the same line: the still screen's
    // verdict is an episode whatever waits, and plain idleness isn't.
    let still = AgentMemory {
        screen_changed_at: 0.0,
        ..AgentMemory::default()
    };
    let mut generic = observation("lane", "unknown", Some("work\nDONE: shipped\n"));
    generic.harness = Some("unknown".to_owned());
    generic.has_pending = true;
    assert_eq!(
        classify(&generic, &options, &still, 1_000.0).map(|found| found.kind),
        Some(EpisodeKind::ChildDone)
    );
    generic.screen = Some("work\n".to_owned());
    assert!(classify(&generic, &options, &still, 1_000.0).is_none());

    // Headless: the log's verdict is the primary finding and the
    // undelivered queue raises its own episode beside it, while a
    // typed failure keeps the plain stalled finding and plain
    // waiting keeps it too.
    let view = |text: &str, error: Option<Value>| crate::headless::watch::View {
        last_seq: 9,
        last_event_at: Some(100.0),
        turn: 7,
        turn_completed_at: Some(100.0),
        last_outcome: Some("completed".to_owned()),
        last_error: error,
        last_text: vec![text.to_owned()],
        ..crate::headless::watch::View::default()
    };
    let mut headless = observation("lane", "idle", None);
    headless.has_pending = true;
    headless.backlog.waiting = 2;
    headless.backlog.deliverable = 2;
    headless.backlog.oldest_waiting_seconds = Some(400.0);
    headless.headless = Some(view("DONE: shipped", None));
    assert_eq!(
        classify(&headless, &options, &memory, 1_000.0).map(|found| found.kind),
        Some(EpisodeKind::ChildDone),
        "the verdict stays primary, so its stamp proof stands"
    );
    // Judged as episodes, both facts owe a notice. The queue's oldest
    // item is 400 s old against a 300 s window, so a watcher that let
    // the verdict swallow the queue would owe the finish alone here.
    let mut state = WatchState::default();
    let row = update_episode(&mut state, &headless, 1_000.0, &options).unwrap();
    assert_eq!(row["kind"], "child-done", "{row}");
    assert_eq!(row["undelivered"]["kind"], "stalled", "{row}");
    assert_eq!(row["undelivered"]["due"], true, "{row}");
    let kinds: Vec<EpisodeKind> = state.pending.iter().map(|notice| notice.kind).collect();
    assert!(
        kinds.contains(&EpisodeKind::ChildDone) && kinds.contains(&EpisodeKind::Stalled),
        "{kinds:?}"
    );
    assert!(
        state.pending.iter().any(|notice| {
            notice.kind == EpisodeKind::Stalled
                && notice.detail.contains("beside its verdict")
                && notice.detail.contains("has not delivered them")
        }),
        "{:?}",
        state.pending
    );
    headless.headless = Some(view("I looked at it.", None));
    assert_eq!(
        classify(&headless, &options, &memory, 1_000.0).map(|found| found.kind),
        Some(EpisodeKind::Stalled)
    );
    headless.headless = Some(view(
        "DONE: earlier",
        Some(json!({"class": "rate_limit", "message": "slow down"})),
    ));
    assert_eq!(
        classify(&headless, &options, &memory, 1_000.0).map(|found| found.kind),
        Some(EpisodeKind::Stalled),
        "a failed turn with input waiting keeps its old finding"
    );
}

#[test]
fn a_headless_queue_alarms_once_beside_its_verdict_and_then_clears() {
    let options = options();
    // One wrapper, one verdict at 100, and a queue whose oldest item
    // arrived at 300. The transaction cancels the stamp for the work
    // standing there; the notices are the watcher's own business.
    let lane = |oldest: Option<f64>| {
        let mut row = observation("lane", "idle", None);
        row.has_pending = oldest.is_some();
        row.backlog.waiting = usize::from(oldest.is_some()) * 2;
        row.backlog.deliverable = row.backlog.waiting;
        row.backlog.oldest_waiting_seconds = oldest;
        row.headless = Some(crate::headless::watch::View {
            last_seq: 9,
            last_event_at: Some(100.0),
            turn: 7,
            turn_completed_at: Some(100.0),
            last_outcome: Some("completed".to_owned()),
            last_text: vec!["DONE: shipped".to_owned()],
            ..crate::headless::watch::View::default()
        });
        vec![row]
    };
    let mut probe = ControlProbe {
        passes: vec![
            lane(Some(100.0)),
            lane(Some(400.0)),
            lane(Some(500.0)),
            lane(None),
        ],
        facts: facts(vec![node("coordinator"), node("lane")]),
        outcome: "cancelled",
        ..ControlProbe::default()
    };
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    // Young work beside a verdict is the wrapper's ordinary lag: the
    // finish goes out, the queue doesn't alarm yet, and the pass
    // isn't called a fault for it.
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 400.0, &options);
    assert_eq!(
        report["episodes"][0]["undelivered"]["due"], false,
        "{report}"
    );
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    assert!(notifier.sent[0].1.contains("DONE: shipped"));
    assert!(!notifier.sent[0].1.contains("has not delivered them"));
    // Past the window the queue alarms on its own. This is the pass
    // the old code stayed silent on, however long the work waited.
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 700.0, &options);
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(
        report["episodes"][0]["undelivered"]["reported"], true,
        "{report}"
    );
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    assert!(
        notifier.sent[1].1.contains("beside its verdict"),
        "{:?}",
        notifier.sent
    );
    assert!(
        !notifier.sent[1].1.contains("DONE: shipped"),
        "the finish isn't told twice: {:?}",
        notifier.sent
    );
    // One alarm per oldest-item clock, and delivery ends the episode
    // rather than leaving it to alarm about a queue that moved.
    watch_agents_once(&mut probe, &mut notifier, &mut state, 800.0, &options);
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 900.0, &options);
    assert!(report["episodes"][0]["undelivered"].is_null(), "{report}");
    assert!(state.agents["lane"].undelivered.is_none());
    assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
}

#[test]
fn a_fallback_marker_notices_but_never_stamps() {
    let options = options();
    // A recognised harness whose reply scrolled away: no reply row
    // stands anywhere, so the marker near the bottom could be tool
    // output or an echoed prompt. A transcript naming a turn doesn't
    // put the marker in that turn's prose, and the old proof — the
    // harness's name alone — stamped it anyway.
    let mut fallback = observation(
        "fallback",
        "idle",
        Some("tool output from an old log\nDONE: shipped\n❯\n"),
    );
    fallback.transcript = Some(Activity {
        prompt_at: Some(50.0),
        turn_ends: vec![crate::harness::transcript::TurnEnd {
            at: 100.0,
            outcome: "completed".to_owned(),
        }],
        ..Activity::default()
    });
    let mut probe = ControlProbe {
        passes: vec![vec![
            fallback,
            observation("proved", "idle", Some(DONE_SCREEN)),
        ]],
        facts: facts(vec![node("coordinator"), node("fallback"), node("proved")]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(
        probe
            .stamps
            .iter()
            .map(|(agent, ..)| agent.as_str())
            .collect::<Vec<_>>(),
        ["proved"],
        "{report}"
    );
    assert!(
        report["finished_stamps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["agent"] == "fallback" && row["outcome"] == "unproved" }),
        "{report}"
    );
    // Notice-only, not nothing: the episode stands and somebody hears
    // about the lane, because only the irreversible rewrite needed
    // the stronger proof.
    assert_eq!(
        state.agents["fallback"]
            .episode
            .as_ref()
            .map(|episode| episode.kind),
        Some(EpisodeKind::ChildDone)
    );
    assert!(
        notifier
            .sent
            .iter()
            .any(|(_, text, _)| text.contains("- fallback:")),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn a_budget_cut_paused_lane_doesnt_suppress_the_down_server_judgement() {
    // Rows in the shape a pass really builds, adapter included,
    // because the adapter is the whole question for a headless lane.
    let row = |name: &str, adapter: &str, paused: bool| json!({"name": name, "adapter": adapter, "paused": paused});
    let rows = vec![
        row("a", "herdr", false),
        row("b", "herdr", false),
        row("c", "herdr", false),
        row("paused", "herdr", true),
        row("wrapper", crate::headless::ADAPTER, false),
    ];
    let gone = |name: &str| observation(name, "gone", None);
    let all_gone = vec![gone("a"), gone("b"), gone("c")];
    // A pass whose sole cut was paused is down, where the old
    // `unchecked.is_empty()` called the same pass partial and let the
    // ordinary lanes take dead stamps.
    assert_eq!(
        terminal_server_judgement(&rows, &all_gone, &[3]),
        TerminalServer::Down
    );
    assert_eq!(
        terminal_server_judgement(&rows, &all_gone[..2], &[2]),
        TerminalServer::Unjudged
    );
    let mut answered = all_gone[..2].to_vec();
    answered.push(observation("c", "idle", Some(IDLE_SCREEN)));
    assert_eq!(
        terminal_server_judgement(&rows, &answered, &[3]),
        TerminalServer::Judged
    );
    assert_eq!(
        terminal_server_judgement(&rows, &[], &[]),
        TerminalServer::Judged
    );
    // One live wrapper beside an all-gone interactive team. The
    // wrapper never needed the terminal server, so its answer isn't
    // evidence Herdr is up; counting it ordinary kept this team
    // reading as judged and let every lane take a dead stamp. A
    // headless lane the budget cut suppresses nothing either, and a
    // gone wrapper — observed with no headless view at all, which
    // is why the row decides — doesn't make an answering team down.
    let mut live_wrapper = all_gone.clone();
    live_wrapper.push(observation("wrapper", "working", None));
    assert_eq!(
        terminal_server_judgement(&rows, &live_wrapper, &[]),
        TerminalServer::Down,
        "a live wrapper kept an all-gone team judged"
    );
    assert_eq!(
        terminal_server_judgement(&rows, &all_gone, &[4]),
        TerminalServer::Down,
        "a cut headless lane suppressed the judgement"
    );
    let mut gone_wrapper = answered.clone();
    gone_wrapper.push(gone("wrapper"));
    assert_eq!(
        terminal_server_judgement(&rows, &gone_wrapper, &[]),
        TerminalServer::Judged
    );

    // Unjudged stamps no death. A paused lane's verdict still stands,
    // because the pass did reach its pane; only the inference from
    // silence is the one nobody can make.
    let mut options = options();
    options.dead = Duration::ZERO;
    let mut gone = observation("gone-lane", "gone", None);
    gone.detail = "the pane is gone".to_owned();
    let mut paused = observation("paused-lane", "idle", Some(DONE_SCREEN));
    paused.finish_only = true;
    let mut probe = ControlProbe {
        passes: vec![vec![gone, paused]],
        facts: facts(vec![
            node("coordinator"),
            node("gone-lane"),
            node("paused-lane"),
        ]),
        terminal_unjudged: true,
        ..ControlProbe::default()
    };
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        probe
            .stamps
            .iter()
            .map(|(agent, ..)| agent.as_str())
            .collect::<Vec<_>>(),
        ["paused-lane"],
        "{report}"
    );
    assert!(
        report["finished_stamps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["agent"] == "gone-lane" && row["outcome"] == "unjudged" }),
        "{report}"
    );
}

#[test]
fn a_kept_screen_never_answers_for_a_successor() {
    // Same name, same pane, same status, same visible rows: every
    // part of the old key matches, so the old cache handed this
    // screen to the successor as its own evidence.
    let kept = KeptScreen {
        pane: "w1:p1".to_owned(),
        status: "idle".to_owned(),
        visible: 42,
        token: "predecessor".to_owned(),
        recent: DONE_SCREEN.to_owned(),
    };
    assert!(kept.answers_for("w1:p1", "idle", 42, Some("predecessor")));
    assert!(!kept.answers_for("w1:p1", "idle", 42, Some("successor")));
    assert!(!kept.answers_for("w1:p1", "idle", 42, None));
    assert!(!kept.answers_for("w1:p2", "idle", 42, Some("predecessor")));
    assert!(!kept.answers_for("w1:p1", "idle", 43, Some("predecessor")));
}

#[test]
fn a_lane_reusing_a_dead_coordinators_name_finishes_and_the_sink_still_answers() {
    // Nobody's designation resolves, and the fresh lane carries the
    // configured sink's name. It was checked as an ordinary lane
    // (`check_role` above), so its verdict stamps, its notice sinks
    // to that configured name, and the health sweep holds no
    // coordinator row it could turn over.
    let options = options();
    let mut probe = ControlProbe {
        passes: vec![vec![observation("coordinator", "idle", Some(DONE_SCREEN))]],
        facts: ControlFacts {
            designated: None,
            nodes: vec![node("coordinator")],
        },
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(
        &mut probe,
        &mut notifier,
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(probe.stamps.len(), 1, "{report}");
    assert_eq!(probe.stamps[0].0, "coordinator");
    assert!(report["designation"]["designated"].is_null(), "{report}");
    assert!(
        report["health_sweep"]["rows"]
            .as_array()
            .is_none_or(|rows| rows.iter().all(|row| row["coordinator"] != true)),
        "{report}"
    );
    assert!(
        notifier.sent.iter().all(|(to, ..)| to == "coordinator"),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn the_designation_decides_who_is_watched_and_a_pause_only_hides_the_news() {
    let row = |fields: Value| {
        let mut row = json!({
            "name": "lane", "lifecycle": "running", "adapter": "herdr",
            "agent_status": "idle", "paused": false, "move_pending": false,
        });
        for (key, value) in fields.as_object().unwrap() {
            row[key.as_str()] = value.clone();
        }
        row
    };
    // A stale `--coordinator` can't exempt anybody: the lane the
    // registry used to designate is ordinary now, and the new
    // coordinator is the one with no episodes.
    assert_eq!(
        check_role(&row(json!({"name": "old-coordinator"})), Some("coord2")),
        CheckRole::Ordinary
    );
    assert_eq!(
        check_role(&row(json!({"name": "coord2"})), Some("coord2")),
        CheckRole::Coordinator
    );
    assert_eq!(
        check_role(&row(json!({"paused": true})), Some("coord2")),
        CheckRole::FinishOnly
    );
    // The exclusions that stay are the ones where nobody can trust
    // the evidence, a paused lane among them included.
    for fields in [
        json!({"move_pending": true, "agent_status": "unknown"}),
        json!({"agent_status": "turning-over"}),
        json!({"agent_status": "taken-over"}),
        json!({"paused": true, "move_pending": true}),
        json!({"lifecycle": "stopped"}),
        json!({"adapter": "agentcloud"}),
    ] {
        assert_eq!(
            check_role(&row(fields.clone()), Some("coord2")),
            CheckRole::Unwatched,
            "{fields}"
        );
    }
    assert_eq!(
        check_role(
            &row(json!({"agent_status": "taken-over", "takeover_needs_handback": true})),
            Some("coord2")
        ),
        CheckRole::Ordinary,
        "a takeover that needs handback was always watched"
    );
    // Nobody designated is nobody exempt. A fresh lane reusing the
    // dead coordinator's name — the configured sink's name, even —
    // is ordinary, and a paused one still finishes; the old fallback
    // to that name made both the coordinator, so neither could ever
    // finish and the first could reach the health sweep as a
    // turnover candidate.
    assert_eq!(
        check_role(&row(json!({"name": "coordinator"})), None),
        CheckRole::Ordinary
    );
    assert_eq!(
        check_role(&row(json!({"name": "coordinator", "paused": true})), None),
        CheckRole::FinishOnly
    );
    // The sink is a separate question, and it still has an answer:
    // with nobody designated, a walk that lands nowhere goes to the
    // configured coordinator, while a manager the walk chose keeps
    // its notice.
    assert_eq!(
        crate::agent_watch::finished::sink_recipient(None, None, "coordinator"),
        None,
        "None is the configured sink, as batches have always spelled it"
    );
    assert_eq!(
        crate::agent_watch::finished::sink_recipient(Some("manager"), None, "coordinator")
            .as_deref(),
        Some("manager")
    );
}

#[test]
fn a_paused_lane_stamps_its_finish_and_owes_nothing_else() {
    let mut options = options();
    options.approval = Duration::ZERO;
    let mut paused = observation("paused-manager", "idle", Some(DONE_SCREEN));
    paused.finish_only = true;
    paused.has_pending = true;
    // A prompt on another paused lane isn't news either, and the deny
    // sweep never sees its screen.
    let mut prompted = observation("paused-prompt", "idle", Some(PROMPT_SCREEN));
    prompted.finish_only = true;
    let mut probe = ControlProbe {
        passes: vec![vec![paused, prompted]],
        facts: facts(vec![
            node("coordinator"),
            node("paused-manager"),
            node("paused-prompt"),
        ]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(probe.stamps.len(), 1, "{report}");
    assert_eq!(probe.stamps[0].0, "paused-manager");
    assert_eq!(
        probe.stamp_tokens,
        [Some("token-paused-manager".to_owned())],
        "the token captured at check time goes through as read"
    );
    assert!(state.pending.is_empty(), "{report}");
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    assert!(notifier.denials.is_empty() && notifier.presses.is_empty());
    assert!(
        state.agents["paused-prompt"].episode.is_none(),
        "a paused lane at a prompt holds no episode"
    );
    assert_eq!(
        report["activity"].as_array().map(Vec::len),
        Some(0),
        "the ordinary sweeps never saw either lane: {report}"
    );
}

#[test]
fn an_echoed_marker_and_a_missing_token_stamp_nothing() {
    let options = options();
    let mut state = WatchState::default();
    // The generic lane's screen has to stand still first, so the
    // first pass only starts its clock.
    let generic = || {
        let mut row = observation("generic", "unknown", Some("please print\nDONE: shipped\n"));
        row.harness = Some("unknown".to_owned());
        row
    };
    let mut tokenless = observation("tokenless", "idle", Some(DONE_SCREEN));
    tokenless.record_token = None;
    let mut probe = ControlProbe {
        passes: vec![vec![generic()], vec![generic(), tokenless]],
        facts: facts(vec![
            node("coordinator"),
            node("generic"),
            node("tokenless"),
        ]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert!(probe.stamps.is_empty(), "{report}");
    let rows = report["finished_stamps"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["agent"] == "generic" && row["outcome"] == "unproved"),
        "{report}"
    );
    assert!(
        rows.iter()
            .any(|row| row["agent"] == "tokenless" && row["outcome"] == "no-token"),
        "{report}"
    );
    // The episode and its notice are what the generic rules always
    // gave, so both stand.
    assert_eq!(
        state.agents["generic"]
            .episode
            .as_ref()
            .map(|episode| episode.kind),
        Some(EpisodeKind::ChildDone)
    );
    assert!(
        notifier
            .sent
            .iter()
            .any(|(_, text, _)| text.contains("- generic:")),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn unlike_turn_stamps_never_clear_a_stamp() {
    let options = options();
    let finished_node = |name: &str| {
        let mut lane = node(name);
        lane.finished = Some(Finished::verdict(
            false,
            100.0,
            Some(50.0),
            Some(100.0),
            "DONE: old",
        ));
        lane
    };
    // Progress hours after the turn, with no prompt named: the old
    // fallback would have compared that progress with the stamped
    // prompt and called one idle turn newer than itself.
    let mut progressed = observation("progressed", "idle", Some(IDLE_SCREEN));
    progressed.transcript = Some(Activity {
        last_progress_at: Some(90_000.0),
        ..Activity::default()
    });
    // Working for two passes inside the stamped turn itself.
    let flicker = || {
        let mut row = observation("flicker", "working", Some("◆ building\n"));
        row.transcript = Some(Activity {
            prompt_at: Some(50.0),
            last_progress_at: Some(90_000.0),
            ..Activity::default()
        });
        row
    };
    // An idle lane whose only news is a prompt that arrived after
    // the stamped turn ended really did run another turn.
    let mut reprompted = observation("reprompted", "idle", Some(IDLE_SCREEN));
    reprompted.transcript = Some(Activity {
        prompt_at: Some(200.0),
        ..Activity::default()
    });
    let mut probe = ControlProbe {
        passes: vec![vec![progressed, flicker(), reprompted], vec![flicker()]],
        facts: facts(vec![
            node("coordinator"),
            finished_node("progressed"),
            finished_node("flicker"),
            finished_node("reprompted"),
        ]),
        ..ControlProbe::default()
    };
    let mut state = WatchState::default();
    for now in [400.0, 500.0] {
        watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut state,
            now,
            &options,
        );
    }
    assert_eq!(probe.clears, ["reprompted"]);
}

#[test]
fn a_failed_rebuild_routes_and_sends_nothing_by_the_old_tree() {
    let mut options = options();
    options.idle = Duration::ZERO;
    options.approval = Duration::ZERO;
    let mut manager = node("manager");
    manager.recipient = Some("coordinator".to_owned());
    let mut worker = node("worker");
    worker.recorded_manager = Some("manager".to_owned());
    worker.recipient = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![
            vec![
                observation("manager", "idle", Some(DONE_SCREEN)),
                observation("worker", "idle", Some(IDLE_SCREEN)),
            ],
            vec![observation("worker", "idle", Some(IDLE_SCREEN))],
        ],
        facts: facts(vec![node("coordinator"), manager, worker]),
        fail_rebuild: true,
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 10.0, &options);
    assert_eq!(report["ok"], false, "{report}");
    assert!(
        report["probe_error"]
            .as_str()
            .is_some_and(|text| text.contains("nothing was routed or sent")),
        "{report}"
    );
    assert_eq!(probe.stamps.len(), 1, "the stamp itself is durable");
    assert!(
        notifier.sent.is_empty() && notifier.alarms.is_empty(),
        "{:?}",
        notifier.sent
    );
    assert!(!state.pending.is_empty(), "the notices stand for later");
    assert_eq!(
        report["finished_stamps"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["outcome"],
        "control-view-error"
    );

    assert!(state.routing_blocked.is_some(), "the guard is in the state");
    // The guard outlives the pass that set it. A quick check minutes
    // later finds a real prompt and still flushes nothing, because
    // every recipient it holds predates the stamp; the rest between
    // passes, woken by a status file, is the same flush and sends
    // the same nothing. Both used to route the worker's notice to
    // the manager who had just finished.
    probe.visible = vec![("worker".to_owned(), PROMPT_SCREEN.to_owned())];
    let quick = check_blocked(&mut probe, &mut notifier, &mut state, 70.0, &options)
        .expect("the prompt was found");
    assert_eq!(
        quick["notice"]["reason"], "the control view couldn't be rebuilt",
        "{quick}"
    );
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    probe.status_changes = 1;
    rest(
        &mut probe,
        &mut notifier,
        &FixedClock(std::cell::Cell::new(80.0)),
        &mut state,
        None,
        Duration::from_secs(60),
        &options,
    );
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    assert!(!state.pending.is_empty(), "nothing was dropped either");

    // The next pass reads a tree it can trust, which lifts the guard,
    // and the waiting notices go where that tree puts them.
    probe.fail_rebuild = false;
    watch_agents_once(&mut probe, &mut notifier, &mut state, 200.0, &options);
    assert!(state.routing_blocked.is_none());
    assert!(
        !notifier.sent.is_empty(),
        "the notices weren't held for ever"
    );
    assert!(
        notifier.sent.iter().all(|(to, ..)| to == "coordinator"),
        "{:?}",
        notifier.sent
    );
}

#[test]
fn unbatched_notices_follow_the_fresh_tree_even_unobserved() {
    let options = options();
    // One notice about a lane this pass never observes, one the sink
    // took from a manager the tree has since replaced, one still
    // routed to the manager it was redirected from, and one inside a
    // batch already formed.
    let mut unobserved = notice("unobserved", EpisodeKind::IdleNoVerdict, "idle");
    unobserved.recipient = Some("finished-manager".to_owned());
    let mut redirected = notice("moved", EpisodeKind::IdleNoVerdict, "idle");
    redirected.redirected = true;
    redirected.redirected_from = Some("finished-manager".to_owned());
    let mut looping = notice("stuck", EpisodeKind::IdleNoVerdict, "idle");
    looping.redirected = true;
    looping.redirected_from = Some("manager".to_owned());
    let mut batched = notice("batched", EpisodeKind::IdleNoVerdict, "idle");
    batched.recipient = Some("finished-manager".to_owned());
    let mut state = WatchState {
        batches: vec![InflightBatch {
            message_id: "agent-watch-batch".to_owned(),
            keys: vec![batched.key()],
            recipient: Some("finished-manager".to_owned()),
            retry: Retry {
                failures: 1,
                at: Some(90_000.0),
                error: Some("the manager could not take it".to_owned()),
            },
            generation: 0,
        }],
        pending: vec![unobserved, redirected, looping, batched],
        ..Default::default()
    };
    let routed = |name: &str| {
        let mut lane = node(name);
        lane.recipient = Some("manager".to_owned());
        lane
    };
    let mut probe = ControlProbe {
        passes: vec![vec![observation(
            "manager",
            "working",
            Some("◆ dispatching\n"),
        )]],
        facts: facts(vec![
            node("coordinator"),
            node("manager"),
            routed("unobserved"),
            routed("moved"),
            routed("stuck"),
            routed("batched"),
        ]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    let sent_to = |agent: &str| {
        notifier
            .sent
            .iter()
            .find(|(_, text, _)| text.contains(&format!("- {agent}:")))
            .map(|(to, ..)| to.clone())
    };
    assert_eq!(
        sent_to("unobserved").as_deref(),
        Some("manager"),
        "{report}"
    );
    assert_eq!(sent_to("moved").as_deref(), Some("manager"), "{report}");
    assert_eq!(
        sent_to("stuck").as_deref(),
        Some("coordinator"),
        "the tree still names the manager who couldn't take it: {report}"
    );
    assert_eq!(
        sent_to("batched"),
        None,
        "a formed batch keeps its identity and its schedule"
    );
    assert_eq!(
        state.batches[0].recipient.as_deref(),
        Some("finished-manager")
    );
}

#[test]
fn a_parked_report_still_recorded_under_a_finish_runs_the_transaction_again() {
    let options = options();
    let mut manager = node("manager");
    manager.finished = Some(Finished::verdict(
        false,
        10.0,
        None,
        None,
        "DONE: the thing is complete",
    ));
    let mut parked = node("parked-report");
    parked.parked_review_at = Some(90_000.0);
    // Ordinary parking cleared the recorded edge; the memory is
    // what still names the finished manager.
    parked.parked_manager = Some("manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![vec![observation("manager", "idle", Some(DONE_SCREEN))]],
        facts: facts(vec![node("coordinator"), manager, parked]),
        ..ControlProbe::default()
    };
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        10.0,
        &options,
    );
    assert_eq!(
        probe.stamps.len(),
        1,
        "the same finish converges the parked report instead of reading as done: {report}"
    );
}

/// A pass over a real registry: the observations are scripted, and
/// everything the finished invariant depends on — the control view,
/// the stamp transaction, the clear, the queues — is the production
/// probe's own work over real records.
struct RegistryProbe<'a> {
    passes: Vec<Vec<Observation>>,
    real: ManagedProbe<'a, crate::subagents::tests::Fake>,
    /// Deliveries the drain makes, as `(agent, id, kind, confirmed
    /// at)`: the drain writes the real `processed/` document a typed
    /// prompt leaves, so the pass judges the same evidence a real
    /// drain (or a headless wrapper) would leave behind.
    deliver_on_drain: Vec<(String, String, SendKind, f64)>,
    /// Whole queue documents the drain leaves, as `(agent, lane, id,
    /// document)`, for the phases and shapes a confirmation alone
    /// can't spell: a claim still inflight, a deadline's failed
    /// filing, a broken document beside a proving one.
    file_on_drain: Vec<(String, String, String, Value)>,
    /// What a fresh read of a lane answers just before its stamp,
    /// by name. Absent is a probe that can't re-observe, which is
    /// what every test that isn't about the window wants; the
    /// production probe always answers, and its own read over the
    /// fake client wouldn't describe the scripted pane anyway.
    reobservations: BTreeMap<String, Result<Observation>>,
}

impl Probe for RegistryProbe<'_> {
    fn observe(&mut self) -> Result<Vec<Observation>> {
        Ok(if self.passes.is_empty() {
            Vec::new()
        } else {
            self.passes.remove(0)
        })
    }
    fn reobserve(&mut self, agent: &str) -> Option<Result<Observation>> {
        self.reobservations.remove(agent)
    }
    fn control_facts(&mut self) -> Option<ControlFacts> {
        match self.real.rebuild_control_facts() {
            Some(Ok(facts)) => Some(facts),
            _ => None,
        }
    }
    fn rebuild_control_facts(&mut self) -> Option<Result<ControlFacts>> {
        self.real.rebuild_control_facts()
    }
    fn stamp_finished(
        &mut self,
        agent: &str,
        stamp: &StampRequest,
        queued_inputs: usize,
        expected_token: Option<&str>,
        now: f64,
    ) -> Option<Result<StampOutcome>> {
        self.real
            .stamp_finished(agent, stamp, queued_inputs, expected_token, now)
    }
    fn clear_finished(
        &mut self,
        agent: &str,
        expected_token: Option<&str>,
    ) -> Option<Result<bool>> {
        self.real.clear_finished(agent, expected_token)
    }
    fn registered_names(&mut self) -> Option<BTreeSet<String>> {
        self.real.registered_names()
    }
    fn designated_coordinator(&mut self) -> Option<String> {
        self.real.designated_coordinator()
    }
    fn agent_queue(&self, agent: &str) -> Option<PathBuf> {
        self.real.agent_queue(agent)
    }
    fn drain_queues(
        &mut self,
        _stale: Duration,
        check_only: bool,
        _now_millis: u64,
        _pacing_state_dir: Option<Arc<Path>>,
    ) -> Vec<Value> {
        if check_only {
            return Vec::new();
        }
        for (agent, lane, id, document) in std::mem::take(&mut self.file_on_drain) {
            let directory = self.real.agent_queue(&agent).unwrap().join(&lane);
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&directory)
                .unwrap();
            if document.is_string() {
                let path = directory.join(format!("{id}.json"));
                fs::write(&path, document.as_str().unwrap()).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            } else {
                crate::agent::atomic_json(&directory.join(format!("{id}.json")), &document)
                    .unwrap();
            }
        }
        std::mem::take(&mut self.deliver_on_drain)
            .into_iter()
            .map(|(agent, id, kind, confirmed_at)| {
                let queue = self.real.agent_queue(&agent).unwrap();
                let processed = queue.join("processed");
                fs::DirBuilder::new()
                    .mode(0o700)
                    .recursive(true)
                    .create(&processed)
                    .unwrap();
                crate::agent::atomic_json(
                    &processed.join(format!("{id}.json")),
                    &json!({
                        "id": id, "text": "delivered during the pass",
                        "send_kind": kind.as_str(), "queued_at": confirmed_at - 5.0,
                        "confirmed_at": confirmed_at,
                    }),
                )
                .unwrap();
                json!({
                    "name": agent, "queued": 1, "typed": 1, "remaining": 0,
                    "oldest_seconds": null, "stale": false, "drain_error": null,
                })
            })
            .collect()
    }
}

type Fixture = crate::subagents::tests::Fixture;

fn registry_of(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

fn record_of(fixture: &Fixture, name: &str) -> Value {
    let directory = agent_queue::registry::directory(&registry_of(fixture), name).unwrap();
    crate::agent::read_private_json(&directory.join("agent.json")).unwrap()
}

fn edit_record(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
    let directory = agent_queue::registry::directory(&registry_of(fixture), name).unwrap();
    let mut value = record_of(fixture, name);
    change(&mut value);
    crate::agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
}

/// A real registry holding `names`, each record cloned from one the
/// fixture really started, with its own token, pane, and harness
/// process. Tokens read `<name>-generation` throughout.
fn real_registry(names: &[&str]) -> Fixture {
    let fixture = Fixture::new();
    // Start the template as Muse, the harness the scripted screens
    // name, rather than relabelling a Codex record afterwards: the
    // harness also stands in the launch spec and decides the adapter,
    // so rewriting the one field leaves a record its own loader
    // refuses.
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            crate::subagents::StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..crate::subagents::StartOptions::default()
            },
        )
        .unwrap();
    let template = record_of(&fixture, "worker");
    if !names.contains(&"worker") {
        let directory = agent_queue::registry::directory(&registry_of(&fixture), "worker").unwrap();
        fs::remove_dir_all(directory).unwrap();
    }
    for (index, name) in names.iter().enumerate() {
        let mut value = template.clone();
        value["name"] = json!(name);
        value["token"] = json!(format!("{name}-generation"));
        value["pane_id"] = json!(format!("{name}-pane"));
        value["tab_id"] = json!(format!("{name}-tab"));
        value["terminal_id"] = Value::Null;
        value["lifecycle"] = json!("running");
        value["paused"] = json!(false);
        value["cwd"] = json!(fixture.root.display().to_string());
        // A Muse start pins its process beside the harness identity,
        // and clones sharing either one would claim one process.
        for key in ["harness_identity", "custom_process_identity"] {
            if let Some(identity) = value[key].as_object_mut() {
                let pid = 20_000 + index as u64 * 17;
                identity.insert("pid".to_owned(), json!(pid));
                identity.insert("starttime_ticks".to_owned(), json!(pid));
            }
        }
        for key in [
            "created_by",
            "managed_by",
            "purpose",
            "team_speaker",
            "manager_role",
            "parked",
            "unowned",
            "finished",
            "native_session",
            "session_agent",
            "session_value",
            "goal_session_id",
            "resume",
        ] {
            value.as_object_mut().unwrap().remove(key);
        }
        if let Some(spec) = value["launch_spec"].as_object_mut() {
            spec.insert("native_session".to_owned(), Value::Null);
        }
        value["slot"] = Value::Null;
        agent_queue::registry::prepare(&registry_of(&fixture)).unwrap();
        let directory = agent_queue::registry::directory(&registry_of(&fixture), name).unwrap();
        if !directory.exists() {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
        }
        crate::agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
    }
    fixture
}

fn real_edge(fixture: &Fixture, agent: &str) -> Value {
    json!({
        "agent": agent,
        "registry": fs::canonicalize(registry_of(fixture)).unwrap().display().to_string(),
        "token": format!("{agent}-generation"),
        "proof": "assigned",
    })
}

/// An assigned edge alone creates no authority, so a real manager
/// holds a current grant under `coord` as well.
fn grant_real(fixture: &Fixture, manager: &str) {
    let registry = fs::canonicalize(registry_of(fixture))
        .unwrap()
        .display()
        .to_string();
    edit_record(fixture, manager, |document| {
        document["manager_role"] = json!({
            "schema": "agentctl-manager-role/v1", "state": "granted",
            "grant_id": "0123456789abcdef0123456789abcdef",
            "root": {"name": "coord", "registry": registry, "token": "coord-generation"},
            "changed_at": 1.0,
            "proof": {"kind": "designated-coordinator", "agent": "coord",
                      "token": "coord-generation"},
            "charter_attempt": 1,
        });
    });
}

fn manage_real(fixture: &Fixture, name: &str, manager: &str) {
    if manager != "coord" {
        grant_real(fixture, manager);
    }
    let edge = real_edge(fixture, manager);
    edit_record(fixture, name, |document| document["managed_by"] = edge);
}

fn designate_real(fixture: &Fixture, name: &str) {
    fixture
        .manager()
        .coordinator_set_in(name, &fixture.root.join("none"))
        .unwrap();
}

fn real_observation(name: &str, status: &str, screen: Option<&str>) -> Observation {
    let mut row = observation(name, status, screen);
    row.record_token = Some(format!("{name}-generation"));
    row
}

fn registry_probe<'a>(
    fixture: &'a Fixture,
    coordinator: &str,
    passes: Vec<Vec<Observation>>,
) -> RegistryProbe<'a> {
    RegistryProbe {
        passes,
        real: ManagedProbe::new(
            &fixture.client,
            &fixture.client,
            &registry_of(fixture),
            coordinator,
        ),
        deliver_on_drain: Vec::new(),
        file_on_drain: Vec::new(),
        reobservations: BTreeMap::new(),
    }
}

fn queue_real(fixture: &Fixture, name: &str, id: &str, kind: SendKind, not_after: Option<u64>) {
    fixture
        .manager()
        .queue_identified_kind(name, "queued input", not_after, None, Some(id), kind)
        .unwrap();
}

#[test]
fn a_waiting_digest_never_cancels_a_real_stamp_or_its_rehomes() {
    // coord -> lieutenant -> manager -> worker, with a parked lane
    // still recorded under the manager beside the worker. The
    // destination the transaction owes is the lieutenant, never the
    // coordinator a mock would have chosen for it.
    let fixture = real_registry(&[
        "coord",
        "lieutenant",
        "manager",
        "worker",
        "parked-report",
        "parked-memory",
    ]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "lieutenant", "coord");
    manage_real(&fixture, "manager", "lieutenant");
    manage_real(&fixture, "worker", "manager");
    manage_real(&fixture, "parked-report", "manager");
    edit_record(&fixture, "parked-report", |document| {
        document["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": 1.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": 90_000.0,
        });
    });
    // A normally parked lane carries no recorded edge at all; its
    // memory alone names the manager.
    let remembered = real_edge(&fixture, "manager");
    edit_record(&fixture, "parked-memory", |document| {
        document["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": 1.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": 90_000.0,
            "previous_managed_by": remembered,
        });
    });
    // An old watcher digest and a charter wait in the manager's real
    // queue, beside ordinary work whose deadline already passed.
    queue_real(
        &fixture,
        "manager",
        "agent-watch-digest",
        SendKind::WatcherNotice,
        None,
    );
    queue_real(&fixture, "manager", "charter-1", SendKind::Charter, None);
    queue_real(
        &fixture,
        "manager",
        "expired-work",
        SendKind::Ordinary,
        Some(500_000),
    );

    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut done = real_observation("manager", "idle", Some(DONE_SCREEN));
    done.has_pending = true;
    let mut probe = registry_probe(&fixture, "coord", vec![vec![done]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "stamped",
        "{report}"
    );
    assert_eq!(record_of(&fixture, "manager")["finished"]["kind"], "done");
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "lieutenant",
        "the worker didn't reach the nearest eligible ancestor"
    );
    // The parked lane stays parked, its stray recorded edge goes,
    // and its memory settles on the same destination.
    let parked = record_of(&fixture, "parked-report");
    assert!(parked["parked"].is_object(), "the park itself stands");
    assert!(parked["managed_by"].is_null(), "{parked}");
    assert_eq!(
        parked["parked"]["previous_managed_by"]["agent"], "lieutenant",
        "{parked}"
    );
    assert_eq!(
        record_of(&fixture, "parked-memory")["parked"]["previous_managed_by"]["agent"],
        "lieutenant",
        "a normally parked report's memory converges too"
    );
}

#[test]
fn real_work_a_stale_token_and_a_paused_finish_judge_themselves() {
    let mut options = options();
    options.coordinator = "coord".to_owned();

    // Ordinary work that still counts cancels the verdict, by name,
    // and the span stays where it was.
    let fixture = real_registry(&["coord", "manager", "worker"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    manage_real(&fixture, "worker", "manager");
    queue_real(&fixture, "manager", "brief-1", SendKind::Brief, None);
    let mut done = real_observation("manager", "idle", Some(DONE_SCREEN));
    done.has_pending = true;
    let mut probe = registry_probe(&fixture, "coord", vec![vec![done]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cancelled-by-work",
        "{report}"
    );
    assert_eq!(report["finished_stamps"][0]["items"][0], "brief-1");
    assert!(record_of(&fixture, "manager")["finished"].is_null());
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "manager"
    );

    // The generation captured at check time is the one that has to
    // answer. A successor under the same name gets neither its
    // predecessor's proof nor a rewritten span, and the successor's
    // own standing doesn't turn the refusal into an exemption: the
    // control view's token says that node isn't the lane the pass
    // proved, so the transaction judges the replacement itself.
    let fixture = real_registry(&["coord", "manager", "worker"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    manage_real(&fixture, "worker", "manager");
    fixture.manager().set_standing("manager", true).unwrap();
    let mut stale = real_observation("manager", "idle", Some(DONE_SCREEN));
    stale.record_token = Some("manager-predecessor".to_owned());
    let mut probe = registry_probe(&fixture, "coord", vec![vec![stale]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "changed",
        "{report}"
    );
    assert!(record_of(&fixture, "manager")["finished"].is_null());
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "manager"
    );

    // A paused manager that already finished stops authorizing,
    // through the same real transaction, and owes no notice for it.
    let fixture = real_registry(&["coord", "manager", "worker"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    manage_real(&fixture, "worker", "manager");
    edit_record(&fixture, "manager", |document| {
        document["paused"] = json!(true);
    });
    let mut paused = real_observation("manager", "idle", Some(DONE_SCREEN));
    paused.finish_only = true;
    let mut probe = registry_probe(&fixture, "coord", vec![vec![paused]]);
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "stamped",
        "{report}"
    );
    assert_eq!(record_of(&fixture, "manager")["finished"]["kind"], "done");
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "coord"
    );
    assert!(state.pending.is_empty() && notifier.sent.is_empty());
}

#[test]
fn a_former_coordinator_finishes_under_a_stale_sink() {
    // The watcher still names the old coordinator, and the registry
    // designates coord2. The old lane is ordinary, its span moves to
    // the designated coordinator, and only sink notices follow the
    // stale flag.
    let fixture = real_registry(&["coord", "coord2", "worker"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "worker", "coord");
    designate_real(&fixture, "coord2");
    // The handover rewired the worker, so put a fresh granted span
    // under the former coordinator the way a later delegate could.
    grant_real(&fixture, "coord");
    let edge = real_edge(&fixture, "coord");
    edit_record(&fixture, "worker", |document| document["managed_by"] = edge);

    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![real_observation("coord", "idle", Some(DONE_SCREEN))]],
    );
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "stamped",
        "{report}"
    );
    assert_eq!(report["designation"]["designated"], "coord2", "{report}");
    assert_eq!(record_of(&fixture, "coord")["finished"]["kind"], "done");
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "coord2"
    );
}

#[test]
fn reading_a_digest_never_clears_a_real_stamp() {
    let fixture = real_registry(&["coord", "manager"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    edit_record(&fixture, "manager", |document| {
        document["finished"] = json!({
            "schema": "agentctl-finished/v1", "kind": "done", "since": 100.0,
            "turn_stamp": 50.0, "turn_end": 100.0, "verdict": "DONE: old",
        });
    });
    // One watcher digest, delivered after the stamped turn. The lane
    // works through it for two passes and then sits idle on the turn
    // it created; neither reading is work.
    let queue = agent_queue::registry::directory(&registry_of(&fixture), "manager")
        .unwrap()
        .join("queue")
        .join("processed");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&queue)
        .unwrap();
    crate::agent::atomic_json(
        &queue.join("agent-watch-digest.json"),
        &json!({
            "id": "agent-watch-digest", "text": "[agentctl daemon] a digest",
            "send_kind": "watcher-notice", "queued_at": 190.0, "confirmed_at": 200.0,
        }),
    )
    .unwrap();

    let mut options = options();
    options.coordinator = "coord".to_owned();
    let working = || {
        let mut row = real_observation("manager", "working", Some("◆ reading mail\n"));
        row.transcript = Some(Activity {
            prompt_at: Some(200.0),
            // The stamped turn's own end, which a real tail that
            // still covers the period always carries.
            turn_ends: vec![crate::harness::transcript::TurnEnd {
                at: 100.0,
                outcome: "completed".to_owned(),
            }],
            turn_open: true,
            ..Activity::default()
        });
        row
    };
    let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
    idle.transcript = Some(Activity {
        prompt_at: Some(200.0),
        turn_ends: vec![
            crate::harness::transcript::TurnEnd {
                at: 100.0,
                outcome: "completed".to_owned(),
            },
            crate::harness::transcript::TurnEnd {
                at: 300.0,
                outcome: "completed".to_owned(),
            },
        ],
        ..Activity::default()
    });
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![working()], vec![working()], vec![idle]],
    );
    let mut state = WatchState::default();
    let mut last = Value::Null;
    for now in [400.0, 500.0, 600.0] {
        last = watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut state,
            now,
            &options,
        );
    }
    assert_eq!(
        record_of(&fixture, "manager")["finished"]["kind"],
        "done",
        "a digest cleared the stamp: {last}"
    );
    assert_eq!(last["finished_stamps"][0]["outcome"], "kept", "{last}");
}

/// A stamped manager with one watcher digest delivered after its
/// verdict, ready for a pass to judge what happened since.
fn stamped_manager_with_a_digest() -> Fixture {
    let fixture = real_registry(&["coord", "manager"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    edit_record(&fixture, "manager", |document| {
        document["finished"] = json!({
            "schema": "agentctl-finished/v1", "kind": "done", "since": 100.0,
            "turn_stamp": 50.0, "turn_end": 100.0, "verdict": "DONE: old",
        });
    });
    let queue = agent_queue::registry::directory(&registry_of(&fixture), "manager")
        .unwrap()
        .join("queue")
        .join("processed");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&queue)
        .unwrap();
    crate::agent::atomic_json(
        &queue.join("agent-watch-digest.json"),
        &json!({
            "id": "agent-watch-digest", "text": "[agentctl daemon] a digest",
            "send_kind": "watcher-notice", "queued_at": 190.0, "confirmed_at": 200.0,
        }),
    )
    .unwrap();
    fixture
}

#[test]
fn work_typed_at_the_pane_beside_a_digest_clears_a_real_stamp() {
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let end = |at: f64| crate::harness::transcript::TurnEnd {
        at,
        outcome: "completed".to_owned(),
    };
    // The digest explains the turn that ended at 300, and nothing
    // explains the one that ended at 600: two turns since the stamp,
    // one notice delivered. The queue scan alone saw one digest and
    // no work, so it kept this stamp for ever however much real work
    // somebody typed at the pane afterwards.
    let fixture = stamped_manager_with_a_digest();
    let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
    idle.transcript = Some(Activity {
        prompt_at: Some(500.0),
        turn_ends: vec![end(100.0), end(300.0), end(600.0)],
        ..Activity::default()
    });
    let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        700.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cleared",
        "{report}"
    );
    assert!(record_of(&fixture, "manager")["finished"].is_null());

    // The open turn counts too. The digest's turn ended, and the lane
    // is working on a prompt that arrived after every end, so the
    // stamp doesn't wait for that turn to finish before it goes.
    let fixture = stamped_manager_with_a_digest();
    let working = || {
        let mut row = real_observation("manager", "working", Some("◆ building\n"));
        row.transcript = Some(Activity {
            prompt_at: Some(500.0),
            turn_ends: vec![end(100.0), end(300.0)],
            turn_open: true,
            ..Activity::default()
        });
        row
    };
    let mut probe = registry_probe(&fixture, "coord", vec![vec![working()], vec![working()]]);
    let mut state = WatchState::default();
    for now in [700.0, 800.0] {
        watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut state,
            now,
            &options,
        );
    }
    assert!(
        record_of(&fixture, "manager")["finished"].is_null(),
        "sustained work on an unexplained turn kept the stamp"
    );
}

#[test]
fn a_finish_the_drain_gave_work_never_flushes_as_finished() {
    // Three lanes finish in one pass. The drain then delivers a brief
    // to one and a digest to another, and a headless wrapper delivers
    // ordinary work to the third while the pass runs — the same
    // `processed/` document, since the drain row never names a send
    // kind and the wrapper leaves no row at all. Only the digest
    // lane's finish is still true by the time anything sends; the
    // old pass flushed all three.
    let fixture = real_registry(&["coord", "manager", "reader", "headless-lane", "worker"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    manage_real(&fixture, "worker", "manager");
    manage_real(&fixture, "reader", "coord");
    manage_real(&fixture, "headless-lane", "coord");
    // The reader also carries an old brief a transcript proof only
    // reclassified during this pass. Its confirmation is new and
    // its claim isn't, and the watcher dates it by the claim
    // exactly as the stamp transaction does, so the one old prompt
    // neither cancels the stamp nor withdraws the finish.
    let processed = agent_queue::registry::directory(&registry_of(&fixture), "reader")
        .unwrap()
        .join("queue")
        .join("processed");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&processed)
        .unwrap();
    crate::agent::atomic_json(
        &processed.join("old-brief.json"),
        &json!({
            "id": "old-brief", "text": "work from long ago",
            "send_kind": "brief", "queued_at": 5.0, "inflight_at": 10.0,
            "reclassified_at": 1_005.0, "confirmed_at": 1_005.0,
        }),
    )
    .unwrap();
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut headless = real_observation("headless-lane", "idle", None);
    headless.headless = Some(crate::headless::watch::View {
        last_seq: 9,
        last_event_at: Some(100.0),
        turn: 7,
        turn_completed_at: Some(100.0),
        last_outcome: Some("completed".to_owned()),
        last_text: vec!["DONE: the headless thing".to_owned()],
        ..crate::headless::watch::View::default()
    });
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![
            real_observation("manager", "idle", Some(DONE_SCREEN)),
            real_observation("reader", "idle", Some(DONE_SCREEN)),
            headless,
        ]],
    );
    probe.deliver_on_drain = vec![
        (
            "manager".to_owned(),
            "brief-1".to_owned(),
            SendKind::Brief,
            1_005.0,
        ),
        (
            "reader".to_owned(),
            "agent-watch-digest".to_owned(),
            SendKind::WatcherNotice,
            1_005.0,
        ),
        (
            "headless-lane".to_owned(),
            "ordinary-1".to_owned(),
            SendKind::Ordinary,
            500.0,
        ),
    ];
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    let sent: String = notifier
        .sent
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect();
    assert!(sent.contains("- reader:"), "{report} {sent}");
    assert!(
        !sent.contains("- manager:") && !sent.contains("- headless-lane:"),
        "a lane that just got work flushed as finished: {report} {sent}"
    );
    assert!(
        state
            .pending
            .iter()
            .all(|notice| notice.kind != EpisodeKind::ChildDone),
        "the withdrawn finishes aren't owed either: {:?}",
        state.pending
    );
    assert!(
        report["child_done"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["agent"] == "reader")),
        "{report}"
    );
}

#[test]
fn a_failed_designation_read_stops_the_pass_before_it_writes() {
    // The assembler's question, answered by the probe: a designation
    // nobody could read is an error the observation returns, with the
    // cached root and coordinator screen dropped first. The pass
    // above it therefore moves no episode or health row and stamps or
    // rehomes nothing, where the old `.ok().flatten()` read the same
    // failure as nobody designated and checked the whole team on it.
    let fixture = real_registry(&["coord", "manager"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    let mut probe = ManagedProbe::new(
        &fixture.client,
        &fixture.client,
        &registry_of(&fixture),
        "coord",
    );
    assert_eq!(probe.designated_coordinator().as_deref(), Some("coord"));

    // Fresh evidence first: a handover is seen at once, never from a
    // cache kept across passes, and the move drops the cached
    // screen beside a loss — it names the lane that held the role
    // when a pass last read it, so keeping it would page the owner
    // about the old coordinator under the new one's name.
    probe.coordinator_latest = Some((
        "coord".to_owned(),
        Some("❯\n".to_owned()),
        "idle".to_owned(),
    ));
    probe.coordinator_observation_latest = Some(observation("coord", "idle", Some("❯\n")));
    designate_real(&fixture, "manager");
    assert_eq!(probe.designated_coordinator().as_deref(), Some("manager"));
    assert!(
        probe.coordinator_screen().is_none() && probe.coordinator_observation().is_none(),
        "the old coordinator's screen stood through the handover"
    );

    let path = registry_of(&fixture).join("coordinator.json");
    fs::write(
        &path,
        json!({
            "schema": "agentctl-coordinator/v1", "name": "manager",
            "token": "", "set_at": 0,
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        probe.observe().is_err(),
        "a failed designation read checked the team anyway"
    );
    assert!(probe.designated_latest.is_none(), "the stale root stands");
    assert!(probe.coordinator_observation().is_none());
    assert!(
        probe.visible_screens().is_empty(),
        "the quick check guessed"
    );
    assert_eq!(probe.designated_coordinator(), None);
}

/// One queue document in a real lane, in the shape its drainer
/// writes.
fn file_queue(fixture: &Fixture, name: &str, lane: &str, id: &str, document: Value) {
    let directory = agent_queue::registry::directory(&registry_of(fixture), name)
        .unwrap()
        .join("queue")
        .join(lane);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&directory)
        .unwrap();
    if let Some(text) = document.as_str() {
        let path = directory.join(format!("{id}.json"));
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    } else {
        crate::agent::atomic_json(&directory.join(format!("{id}.json")), &document).unwrap();
    }
}

fn activity(prompt: Option<f64>, ends: &[f64], open: bool) -> Activity {
    Activity {
        prompt_at: prompt,
        turn_ends: ends
            .iter()
            .map(|at| crate::harness::transcript::TurnEnd {
                at: *at,
                outcome: "completed".to_owned(),
            })
            .collect(),
        turn_open: open,
        ..Activity::default()
    }
}

/// A stamped manager with nothing in its queue yet, for a test that
/// files its own deliveries.
fn stamped_manager() -> Fixture {
    let fixture = real_registry(&["coord", "manager"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    edit_record(&fixture, "manager", |document| {
        document["finished"] = json!({
            "schema": "agentctl-finished/v1", "kind": "done", "since": 100.0,
            "turn_stamp": 50.0, "turn_end": 100.0, "verdict": "DONE: old",
        });
    });
    fixture
}

#[test]
fn a_digest_that_hasnt_run_cant_explain_a_typed_turn() {
    // Work typed at the pane starts a turn at 200, and the drain
    // queues a digest behind it at 500. One notice against one turn
    // read as explained under the old count, however long the typed
    // turn ran; the digest began after that turn's prompt and the
    // harness still holds it, so it explains nothing here.
    let fixture = stamped_manager();
    file_queue(
        &fixture,
        "manager",
        "processed",
        "agent-watch-digest",
        json!({
            "id": "agent-watch-digest", "text": "[agentctl daemon] a digest",
            "send_kind": "watcher-notice", "queued_at": 490.0,
            "inflight_at": 500.0, "delivery_state": "queued", "confirmed_at": 510.0,
        }),
    );
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let working = || {
        let mut row = real_observation(
            "manager",
            "working",
            Some("◆ building\n◆ Queued input · ↑ to edit\n└ a digest\n❯\n"),
        );
        row.transcript = Some(activity(Some(200.0), &[100.0], true));
        row
    };
    let mut probe = registry_probe(&fixture, "coord", vec![vec![working()], vec![working()]]);
    let mut state = WatchState::default();
    for now in [700.0, 800.0] {
        watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut state,
            now,
            &options,
        );
    }
    assert!(
        record_of(&fixture, "manager")["finished"].is_null(),
        "a digest still in the harness's queue explained the turn it queued behind"
    );
}

#[test]
fn two_notices_in_one_prompt_explain_one_turn_between_them() {
    // A batch shares one claim and one combined text across its
    // members, which is the shape an interactive drain writes. Two
    // documents against two turns read as explained under the old
    // count, where the batch started the first turn and work typed
    // at the pane started the second.
    let fixture = stamped_manager();
    for (id, text) in [("digest-a", "a digest"), ("digest-b", "another digest")] {
        file_queue(
            &fixture,
            "manager",
            "processed",
            id,
            json!({
                "id": id, "text": text, "send_kind": "watcher-notice",
                "queued_at": 180.0, "inflight_at": 190.0,
                "typed_as": "2 queued messages:\n\na digest\n\nanother digest",
                "possibly_submitted": true, "confirmed_at": 200.0,
            }),
        );
    }
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
    idle.transcript = Some(activity(Some(500.0), &[100.0, 300.0, 600.0], false));
    let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        700.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cleared",
        "one combined prompt explained two turns: {report}"
    );
    assert!(record_of(&fixture, "manager")["finished"].is_null());
}

#[test]
fn notices_cant_outnumber_a_tail_that_lost_the_stamped_turn() {
    // Five digests and a tail whose oldest end is long after the
    // stamp: however many turns ran between, only two still show,
    // so a count lets the digests explain turns nobody can see. The
    // tail has to reach the stamped turn before it proves anything.
    let fixture = stamped_manager();
    for index in 0..5 {
        let at = 150.0 + index as f64 * 100.0;
        file_queue(
            &fixture,
            "manager",
            "processed",
            &format!("digest-{index}"),
            json!({
                "id": format!("digest-{index}"), "text": "a digest",
                "send_kind": "watcher-notice", "queued_at": at - 10.0,
                "inflight_at": at, "confirmed_at": at + 10.0,
            }),
        );
    }
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
    idle.transcript = Some(activity(Some(850.0), &[800.0, 900.0], false));
    let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cleared",
        "a truncated tail explained itself: {report}"
    );

    // A screen-only lane has no tail at all, so nothing bounds what
    // somebody typed at its pane and the queue alone won't keep it.
    let fixture = stamped_manager_with_a_digest();
    let working = || real_observation("manager", "working", Some("◆ building\n"));
    let mut probe = registry_probe(&fixture, "coord", vec![vec![working()], vec![working()]]);
    let mut state = WatchState::default();
    for now in [700.0, 800.0] {
        watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut state,
            now,
            &options,
        );
    }
    assert!(
        record_of(&fixture, "manager")["finished"].is_null(),
        "the queue alone kept a screen-only lane's stamp"
    );
}

#[test]
fn only_a_confirmed_digest_explains_a_turn() {
    // Work detection takes anything that may have been typed, and
    // explaining a turn can't: an inflight digest may carry nothing
    // but a claim written before any typing, and a failed one is
    // filed because nobody proved whether it arrived. The
    // processed control with the same clocks is
    // `reading_a_digest_never_clears_a_real_stamp`.
    let mut options = options();
    options.coordinator = "coord".to_owned();
    for (lane, document) in [
        (
            "inflight",
            json!({
                "id": "digest", "text": "a digest", "send_kind": "watcher-notice",
                "queued_at": 180.0, "inflight_at": 190.0,
                "paste_started_at": 191.0, "possibly_submitted": true,
            }),
        ),
        (
            "failed",
            json!({
                "id": "digest", "text": "a digest", "send_kind": "watcher-notice",
                "queued_at": 180.0, "inflight_at": 190.0,
                "possibly_submitted": true, "reached_target": "unproven",
                "delivery_failed_at": 220.0,
            }),
        ),
        (
            // The unproven interactive shape too, whose only clock
            // is its filing.
            "failed",
            json!({
                "id": "digest", "text": "a digest", "send_kind": "watcher-notice",
                "queued_at": 180.0, "possibly_submitted": true,
                "typing_began": true, "reached_target": "unproven",
                "delivery_failed_at": 190.0,
            }),
        ),
    ] {
        let fixture = stamped_manager();
        file_queue(&fixture, "manager", lane, "digest", document);
        let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
        idle.transcript = Some(activity(Some(200.0), &[100.0, 300.0], false));
        let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
        let report = watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut WatchState::default(),
            700.0,
            &options,
        );
        assert_eq!(
            report["finished_stamps"][0]["outcome"], "cleared",
            "a {lane} digest explained a turn it may never have run: {report}"
        );
        assert!(record_of(&fixture, "manager")["finished"].is_null());
    }

    // A held count the screen can't make exact is only a lower
    // bound. Two confirmed digests and one open turn: Claude Code's
    // hint proves at least one input waits, so both digests could
    // be waiting and the stamp clears, where a block drawing
    // exactly one item takes the newer digest off and the older
    // keeps it. The pair is what proves the flag is being read.
    for (screen, kept) in [
        (
            "◆ building\n◆ Queued input · ↑ to edit\n└ a digest\n❯\n",
            true,
        ),
        ("◆ building\nPress up to edit queued messages\n❯\n", false),
    ] {
        let fixture = stamped_manager();
        for (id, began) in [("digest-a", 190.0), ("digest-b", 490.0)] {
            file_queue(
                &fixture,
                "manager",
                "processed",
                id,
                json!({
                    "id": id, "text": "a digest", "send_kind": "watcher-notice",
                    "queued_at": began - 10.0, "inflight_at": began,
                    "confirmed_at": began + 10.0,
                }),
            );
        }
        let working = || {
            let mut row = real_observation("manager", "working", Some(screen));
            row.transcript = Some(activity(Some(200.0), &[100.0], true));
            row
        };
        let mut probe = registry_probe(&fixture, "coord", vec![vec![working()], vec![working()]]);
        let mut state = WatchState::default();
        let mut last = Value::Null;
        for now in [700.0, 800.0] {
            last = watch_agents_once(
                &mut probe,
                &mut RecordingNotifier::default(),
                &mut state,
                now,
                &options,
            );
        }
        assert_eq!(
            record_of(&fixture, "manager")["finished"]["kind"] == "done",
            kept,
            "screen {screen:?}: {last}"
        );
    }

    // A digest queued during a digest turn and run as the next.
    // Thirty seconds of slack covers the ordinary queueing,
    // equality included, and clearing happens only when the digest
    // began more than thirty seconds before that turn ended.
    for (began, outcome) in [(285.0, "kept"), (270.0, "kept"), (260.0, "cleared")] {
        let fixture = stamped_manager();
        for (id, at) in [("digest-a", 190.0), ("digest-b", began)] {
            file_queue(
                &fixture,
                "manager",
                "processed",
                id,
                json!({
                    "id": id, "text": "a digest", "send_kind": "watcher-notice",
                    "queued_at": at - 10.0, "inflight_at": at,
                    "confirmed_at": at + 10.0,
                }),
            );
        }
        let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
        idle.transcript = Some(activity(Some(500.0), &[100.0, 300.0, 600.0], false));
        let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
        let report = watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut WatchState::default(),
            700.0,
            &options,
        );
        assert_eq!(
            report["finished_stamps"][0]["outcome"], outcome,
            "a digest begun at {began} against a turn ending at 300: {report}"
        );
    }
}

#[test]
fn claimed_and_failed_work_withdraw_a_finish_beside_a_broken_document() {
    // The drain leaves four different queues behind. One brief is
    // still claimed, one was filed failed by an acknowledgement
    // deadline, one proving brief stands beside a document nobody
    // can decode, and one queue holds the broken document alone
    // beside an old failed filing from before the verdict. Only the
    // last finish is still true: a broken document is unknown
    // rather than proof, where the old scan answered `None` for the
    // whole queue and flushed the proving one as finished too.
    let fixture = real_registry(&["coord", "claimed", "failed-lane", "broken", "quiet"]);
    designate_real(&fixture, "coord");
    for name in ["claimed", "failed-lane", "broken", "quiet"] {
        manage_real(&fixture, name, "coord");
    }
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let done_at_100 = |name: &str| {
        let mut row = real_observation(name, "idle", Some(DONE_SCREEN));
        row.transcript = Some(activity(Some(50.0), &[100.0], false));
        row
    };
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![
            done_at_100("claimed"),
            done_at_100("failed-lane"),
            done_at_100("broken"),
            done_at_100("quiet"),
        ]],
    );
    probe.file_on_drain = vec![
        (
            "claimed".to_owned(),
            "inflight".to_owned(),
            "brief-1".to_owned(),
            json!({
                "id": "brief-1", "text": "new work", "send_kind": "brief",
                "queued_at": 990.0, "inflight_at": 1_005.0,
                "paste_started_at": 1_006.0, "possibly_submitted": true,
            }),
        ),
        (
            "failed-lane".to_owned(),
            "failed".to_owned(),
            "brief-2".to_owned(),
            json!({
                "id": "brief-2", "text": "new work", "send_kind": "brief",
                "queued_at": 990.0, "inflight_at": 1_005.0,
                "possibly_submitted": true, "delivery_failed_at": 1_020.0,
                "reached_target": "unproven",
            }),
        ),
        (
            "broken".to_owned(),
            "processed".to_owned(),
            "brief-3".to_owned(),
            json!({
                "id": "brief-3", "text": "new work", "send_kind": "brief",
                "queued_at": 990.0, "inflight_at": 1_005.0, "confirmed_at": 1_010.0,
            }),
        ),
        (
            "broken".to_owned(),
            "processed".to_owned(),
            "unreadable".to_owned(),
            json!("{not json"),
        ),
        (
            "quiet".to_owned(),
            "processed".to_owned(),
            "unreadable".to_owned(),
            json!("{not json"),
        ),
        (
            // Typed before the verdict and only filed during this
            // pass, so it belongs to the stamped turn however new
            // its filing stamp is.
            "quiet".to_owned(),
            "failed".to_owned(),
            "old-brief".to_owned(),
            json!({
                "id": "old-brief", "text": "the stamped work", "send_kind": "brief",
                "queued_at": 10.0, "inflight_at": 20.0,
                "possibly_submitted": true, "delivery_failed_at": 1_020.0,
                "reached_target": "unproven",
            }),
        ),
    ];
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    let sent: String = notifier
        .sent
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect();
    assert!(sent.contains("- quiet:"), "{report} {sent}");
    for name in ["claimed", "failed-lane", "broken"] {
        assert!(
            !sent.contains(&format!("- {name}:")),
            "{name} flushed as finished beside work that crossed the barrier: {report} {sent}"
        );
    }
    assert!(
        state
            .pending
            .iter()
            .all(|notice| notice.kind != EpisodeKind::ChildDone),
        "a withdrawn finish is still owed: {:?}",
        state.pending
    );
}

#[test]
fn work_typed_between_classification_and_the_stamp_stops_the_stamp() {
    // The queue can't see a pane, and a pass classifies a lane long
    // before it stamps it. Each case here classifies the same idle
    // verdict and then answers the fresh read differently, so a
    // pass that trusted the classification would stamp every one.
    let mut options = options();
    options.coordinator = "coord".to_owned();
    options.dead = Duration::ZERO;
    let classified = |name: &str| {
        let mut row = real_observation(name, "idle", Some(DONE_SCREEN));
        row.transcript = Some(activity(Some(50.0), &[100.0], false));
        row
    };
    let stamp_row = |report: &Value, name: &str| {
        report["finished_stamps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == name)
            .cloned()
            .unwrap_or(Value::Null)
    };

    // Typed and running, typed and already finished, held in the
    // harness's queue, and a lane nobody could read again.
    let fixture = real_registry(&[
        "coord",
        "typed",
        "fast",
        "held",
        "gone-quiet",
        "unreadable",
        "worker",
    ]);
    designate_real(&fixture, "coord");
    for name in ["typed", "fast", "held", "gone-quiet", "unreadable"] {
        manage_real(&fixture, name, "coord");
    }
    manage_real(&fixture, "worker", "typed");
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![
            classified("typed"),
            classified("fast"),
            classified("held"),
            classified("unreadable"),
            {
                let mut row = real_observation("gone-quiet", "gone", None);
                row.detail = "the pane is gone".to_owned();
                row
            },
        ]],
    );
    let mut typed = real_observation("typed", "working", Some("◆ building the typed thing\n"));
    typed.transcript = Some(activity(Some(500.0), &[100.0], true));
    let mut fast = real_observation("fast", "idle", Some(IDLE_SCREEN));
    fast.transcript = Some(activity(Some(500.0), &[100.0, 600.0], false));
    let mut held = real_observation(
        "held",
        "idle",
        Some(
            "◆ finished the thing\nDONE: the thing is complete\n\
             ◆ Queued input · ↑ to edit\n└ typed while the pass ran\n❯\n",
        ),
    );
    held.transcript = Some(activity(Some(50.0), &[100.0], false));
    probe.reobservations = BTreeMap::from([
        ("typed".to_owned(), Ok(typed)),
        ("fast".to_owned(), Ok(fast)),
        ("held".to_owned(), Ok(held)),
        (
            "unreadable".to_owned(),
            Err(fail("herdr didn't answer the pane read")),
        ),
        (
            "gone-quiet".to_owned(),
            Ok(real_observation("gone-quiet", "working", Some("◆ back\n"))),
        ),
    ]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        stamp_row(&report, "typed")["outcome"],
        "changed",
        "{report}"
    );
    assert_eq!(stamp_row(&report, "fast")["outcome"], "changed", "{report}");
    // Held input goes to the transaction, which is what cancels by
    // name under its locks; the fresh count is the whole point,
    // since the classification's screen held nothing.
    assert_eq!(
        stamp_row(&report, "held")["outcome"],
        "cancelled-by-work",
        "{report}"
    );
    assert_eq!(stamp_row(&report, "held")["queued_inputs"], 1, "{report}");
    assert_eq!(
        stamp_row(&report, "unreadable")["outcome"],
        "unjudged",
        "{report}"
    );
    assert_eq!(
        stamp_row(&report, "gone-quiet")["outcome"],
        "changed",
        "a harness that answered again took a dead stamp: {report}"
    );
    for name in ["typed", "fast", "held", "unreadable", "gone-quiet"] {
        assert!(
            record_of(&fixture, name)["finished"].is_null(),
            "{name} was stamped on the classification alone"
        );
    }
    assert_eq!(
        record_of(&fixture, "worker")["managed_by"]["agent"],
        "typed",
        "the span moved under a lane that had just taken typed work"
    );

    // A digest turn is the other side of that judgement. The lane is
    // working when the pass looks again, and the queue explains the
    // turn, so the stamp lands rather than waiting for a verdict
    // the digest turn is about to scroll away.
    let fixture = real_registry(&["coord", "reader"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "reader", "coord");
    file_queue(
        &fixture,
        "reader",
        "processed",
        "agent-watch-digest",
        json!({
            "id": "agent-watch-digest", "text": "[agentctl daemon] a digest",
            "send_kind": "watcher-notice", "queued_at": 490.0,
            "inflight_at": 495.0, "confirmed_at": 510.0,
        }),
    );
    let mut probe = registry_probe(&fixture, "coord", vec![vec![classified("reader")]]);
    let mut reading = real_observation("reader", "working", Some("◆ reading mail\n"));
    reading.transcript = Some(activity(Some(500.0), &[100.0], true));
    probe.reobservations = BTreeMap::from([("reader".to_owned(), Ok(reading))]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        stamp_row(&report, "reader")["outcome"],
        "stamped",
        "a digest turn stopped a stamp it explains: {report}"
    );

    // The same scene with the digest still claimed. A claim is
    // written before any typing, so it can't explain the running
    // turn here either; a fix that only tightened the clearing
    // helper's own test would still stamp this lane.
    let fixture = real_registry(&["coord", "reader"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "reader", "coord");
    file_queue(
        &fixture,
        "reader",
        "inflight",
        "agent-watch-digest",
        json!({
            "id": "agent-watch-digest", "text": "[agentctl daemon] a digest",
            "send_kind": "watcher-notice", "queued_at": 490.0,
            "inflight_at": 495.0, "paste_started_at": 496.0,
            "possibly_submitted": true,
        }),
    );
    let mut probe = registry_probe(&fixture, "coord", vec![vec![classified("reader")]]);
    let mut reading = real_observation("reader", "working", Some("◆ reading mail\n"));
    reading.transcript = Some(activity(Some(500.0), &[100.0], true));
    probe.reobservations = BTreeMap::from([("reader".to_owned(), Ok(reading))]);
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    assert_eq!(
        stamp_row(&report, "reader")["outcome"],
        "changed",
        "a claimed digest explained the running turn: {report}"
    );
    assert!(record_of(&fixture, "reader")["finished"].is_null());
}

#[test]
fn the_probe_follows_the_roll_up_and_leaves_pinned_reports_alone() {
    // A parked manager finishes. Its recorded chain names the
    // granted lieutenant, and that's where the probe's old copy
    // sent the parked report; a parked lane's effective parent is
    // the coordinator by construction, so production takes the
    // chain from the subject's roll-up and the coordinator is the
    // destination. Beside it stand the two reports production pins,
    // one under a journal and one departing under its own stop.
    let options = options();
    let mut lieutenant = node("lieutenant");
    lieutenant.recorded_manager = Some("coordinator".to_owned());
    let mut manager = node("manager");
    manager.recorded_manager = Some("lieutenant".to_owned());
    manager.parked_review_at = Some(90_000.0);
    manager.parked_manager = Some("lieutenant".to_owned());
    let mut parked = node("parked-report");
    parked.parked_review_at = Some(90_000.0);
    parked.parked_manager = Some("manager".to_owned());
    let mut journalled = node("journalled");
    journalled.recorded_manager = Some("manager".to_owned());
    let mut departing = node("departing");
    departing.recorded_manager = Some("manager".to_owned());
    departing.departing = true;
    let mut probe = ControlProbe {
        passes: vec![vec![observation("manager", "idle", Some(DONE_SCREEN))]],
        facts: facts(vec![
            node("coordinator"),
            lieutenant,
            manager,
            parked,
            journalled,
            departing,
        ]),
        granted: BTreeSet::from(["lieutenant".to_owned(), "manager".to_owned()]),
        journalled: BTreeSet::from(["journalled".to_owned()]),
        ..ControlProbe::default()
    };
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    let fact = |name: &str| probe.facts.node(name).unwrap().clone();
    assert_eq!(
        fact("parked-report").parked_manager.as_deref(),
        Some("coordinator"),
        "the recorded chain sent a parked report where production wouldn't: {report}"
    );
    assert_eq!(
        fact("journalled").recorded_manager.as_deref(),
        Some("manager"),
        "a journal-pinned report moved"
    );
    assert_eq!(
        fact("departing").recorded_manager.as_deref(),
        Some("manager"),
        "a departing report moved"
    );
    let row = &report["finished_stamps"][0];
    assert_eq!(row["outcome"], "stamped", "{report}");
    assert_eq!(
        row["reports"].as_array().map(Vec::len),
        Some(1),
        "only the unpinned report moved: {report}"
    );
}

#[test]
fn a_denial_fyi_follows_the_routes_this_pass_rebuilt() {
    // A real pass, not a hand-built map. The manager changes
    // between passes, and the denial sweep runs before the late
    // recipient re-decision, so only the early populate can explain
    // where the FYI goes. Seeding a stale route before the first
    // pass would prove nothing, since that pass fixes it late.
    let options = options();
    let blocked = || {
        let mut row = observation("lane", "blocked", Some(HOOK_SCREEN));
        row.harness = Some("claude".to_owned());
        row
    };
    let mut lane = node("lane");
    lane.recorded_manager = Some("old-manager".to_owned());
    lane.recipient = Some("old-manager".to_owned());
    let mut probe = ControlProbe {
        passes: vec![vec![blocked()], vec![blocked()]],
        facts: facts(vec![
            node("coordinator"),
            node("old-manager"),
            node("new-manager"),
            lane,
        ]),
        ..ControlProbe::default()
    };
    let mut notifier = RecordingNotifier {
        deny_ok: true,
        ..Default::default()
    };
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert_eq!(
        report["permission_denials"][0]["action"], "waiting",
        "{report}"
    );
    assert_eq!(
        state.pass_routes.get("lane"),
        Some(&Some("old-manager".to_owned()))
    );
    let lane = probe
        .facts
        .nodes
        .iter_mut()
        .find(|n| n.name == "lane")
        .unwrap();
    lane.recorded_manager = Some("new-manager".to_owned());
    lane.recipient = Some("new-manager".to_owned());
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
    let row = &report["permission_denials"][0];
    assert_eq!(row["action"], "denied", "{report}");
    assert_eq!(
        row["fyi"]["to"], "new-manager",
        "the denial sweep ran on the previous pass's routes: {report}"
    );
    assert!(notifier
        .sent
        .iter()
        .any(|(to, _, id)| to == "new-manager" && id.starts_with("agent-watch-deny-fyi-lane-")));
    assert!(!notifier
        .sent
        .iter()
        .any(|(to, _, id)| to == "old-manager" && id.starts_with("agent-watch-deny-fyi-lane-")));
}

#[test]
fn a_parked_managers_finish_sends_its_parked_report_to_the_coordinator() {
    // The production half of the probe scene: real records, real
    // locks, and the transaction choosing destinations itself, so
    // deleting `plan_rehome`'s pin filter or its parked-chain rule
    // reddens this where the probe's own selection wouldn't notice.
    let fixture = real_registry(&[
        "coord",
        "lieutenant",
        "manager",
        "parked-report",
        "journalled",
        "departing",
    ]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "lieutenant", "coord");
    manage_real(&fixture, "manager", "lieutenant");
    manage_real(&fixture, "journalled", "manager");
    manage_real(&fixture, "departing", "manager");
    let remembered = real_edge(&fixture, "lieutenant");
    edit_record(&fixture, "manager", |document| {
        document["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": 1.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": 90_000.0,
            "previous_managed_by": remembered,
        });
    });
    let remembered = real_edge(&fixture, "manager");
    edit_record(&fixture, "parked-report", |document| {
        document["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": 1.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": 90_000.0,
            "previous_managed_by": remembered,
        });
    });
    let journals = registry_of(&fixture).join(".restarts");
    crate::agent::create_private_directory(&journals, "restart journal directory", true, true)
        .unwrap();
    crate::agent::atomic_json(
        &journals.join("journalled-generation.json"),
        &json!({
            "schema": "agentctl-restart/v1", "name": "journalled",
            "old_token": "journalled-generation", "session": "session-1",
            "started_at": 1.0, "phase": "exiting",
        }),
    )
    .unwrap();
    crate::subagents::write_departure(&registry_of(&fixture), "departing", "departing-generation")
        .unwrap();
    let pinned_bytes = |name: &str| {
        fs::read(registry_of(&fixture).join(format!("agents/{name}/agent.json"))).unwrap()
    };
    let (journalled_before, departing_before) =
        (pinned_bytes("journalled"), pinned_bytes("departing"));
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![real_observation("manager", "idle", Some(DONE_SCREEN))]],
    );
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    let row = &report["finished_stamps"][0];
    assert_eq!(row["outcome"], "stamped", "{report}");
    assert_eq!(
        row["reports"],
        json!([{"name": "parked-report", "destination": "coord"}]),
        "only the unpinned report moved, and not to the lieutenant: {report}"
    );
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.contains("journalled") && warnings.contains("departing"),
        "{warnings}"
    );
    assert_eq!(record_of(&fixture, "manager")["finished"]["kind"], "done");
    assert!(record_of(&fixture, "manager")["parked"].is_object());
    let parked = record_of(&fixture, "parked-report");
    assert!(
        parked["parked"].is_object() && parked["managed_by"].is_null(),
        "{parked}"
    );
    assert_eq!(
        parked["parked"]["previous_managed_by"]["agent"], "coord",
        "{parked}"
    );
    assert_eq!(
        parked["parked"]["previous_managed_by"]["token"],
        "coord-generation"
    );
    assert_eq!(pinned_bytes("journalled"), journalled_before);
    assert_eq!(pinned_bytes("departing"), departing_before);
}

#[test]
fn a_verdict_the_reread_couldnt_reach_waits_unless_the_pane_is_proved_gone() {
    // Gone is only an unknown status beside a probe error, so a
    // terminal server that went down between classification and the
    // stamp (or any timeout) records the same word as a pane Herdr
    // positively named missing. Stamping both rewrote spans for
    // work typed in that window nobody ever read; the proved lane
    // still stamps, since its finish is true and its reports
    // shouldn't wait for a dead episode.
    let fixture = real_registry(&["coord", "transient", "proved"]);
    designate_real(&fixture, "coord");
    for name in ["transient", "proved"] {
        manage_real(&fixture, name, "coord");
    }
    let classified = |name: &str| {
        let mut row = real_observation(name, "idle", Some(DONE_SCREEN));
        row.transcript = Some(activity(Some(50.0), &[100.0], false));
        row
    };
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![classified("transient"), classified("proved")]],
    );
    let mut proved = real_observation("proved", "gone", None);
    proved.proved_gone = true;
    probe.reobservations = BTreeMap::from([
        (
            "transient".to_owned(),
            Ok(real_observation("transient", "gone", None)),
        ),
        ("proved".to_owned(), Ok(proved)),
    ]);
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let report = watch_agents_once(
        &mut probe,
        &mut RecordingNotifier::default(),
        &mut WatchState::default(),
        1_000.0,
        &options,
    );
    let outcome = |name: &str| {
        report["finished_stamps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == name)
            .map(|row| row["outcome"].clone())
    };
    assert_eq!(outcome("transient"), Some(json!("unjudged")), "{report}");
    assert_eq!(outcome("proved"), Some(json!("stamped")), "{report}");
    assert!(record_of(&fixture, "transient")["finished"].is_null());
    assert_eq!(record_of(&fixture, "proved")["finished"]["kind"], "done");
}

#[test]
fn the_production_reread_tells_a_down_server_from_a_missing_pane() {
    // The re-observation seam itself, over a lane the fixture really
    // started: a scripted observation can't fail for the reason the
    // split exists, which is that the status row folds every probe
    // error into one unknown status. A live pane reads whole, a
    // failing Herdr is gone and unproved, and a pane Herdr names
    // missing is gone and proved.
    let fixture = Fixture::new();
    fixture.start(None);
    let pane = record_of(&fixture, "worker")["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = record_of(&fixture, "worker")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut probe = ManagedProbe::new(
        &fixture.client,
        &fixture.client,
        &registry_of(&fixture),
        "coordinator",
    );
    let live = probe.reobserve("worker").unwrap().unwrap();
    assert_ne!(live.status, "gone", "{}", live.detail);
    assert!(live.screen.is_some(), "the reread kept no screen");
    assert_eq!(live.record_token.as_deref(), Some(token.as_str()));

    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let down = probe.reobserve("worker").unwrap().unwrap();
    assert_eq!(down.status, "gone", "{}", down.detail);
    assert!(
        !down.proved_gone,
        "a failing Herdr proved the pane gone: {}",
        down.detail
    );

    fixture.client.fail_panes.store(false, Ordering::Relaxed);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let missing = probe.reobserve("worker").unwrap().unwrap();
    assert_eq!(missing.status, "gone", "{}", missing.detail);
    assert!(
        missing.proved_gone,
        "pane_not_found wasn't proof: {}",
        missing.detail
    );
}

#[test]
fn a_blocked_pass_sends_directly_to_the_sink_and_a_corrupt_record_proves_nothing() {
    // Two guards the sweeps need beside the episode notices. A pass
    // whose control read failed still carries an earlier tree in
    // its routes, so a direct send has to sink rather than mail a
    // manager nobody proved; and a record-error row names no
    // adapter, so counting it ordinary made one corrupt record
    // beside live wrappers read as a down terminal server.
    let options = options();
    let mut state = WatchState {
        pass_designated: Some("coord".to_owned()),
        pass_routes: BTreeMap::from([("lane".to_owned(), Some("manager".to_owned()))]),
        ..WatchState::default()
    };
    assert_eq!(
        direct_routes(&state)
            .route("lane", &BTreeSet::new(), &options)
            .as_deref(),
        Some("manager")
    );
    state.routing_blocked = Some("the control read failed".to_owned());
    assert_eq!(
        direct_routes(&state)
            .route("lane", &BTreeSet::new(), &options)
            .as_deref(),
        Some(options.coordinator.as_str()),
        "a blocked pass mailed the stale tree's manager"
    );

    let rows = vec![
        json!({"name": "wrapper", "adapter": crate::headless::ADAPTER}),
        json!({"name": "corrupt", "record_error": true}),
    ];
    let observations = vec![
        observation("wrapper", "idle", None),
        observation("corrupt", "gone", None),
    ];
    assert_eq!(
        terminal_server_judgement(&rows, &observations, &[]),
        TerminalServer::Judged,
        "one corrupt record downed the terminal server"
    );
    assert_eq!(
        terminal_server_judgement(&rows, &observations, &[1]),
        TerminalServer::Judged,
        "a cut corrupt record left the server unjudged"
    );
}

#[test]
fn a_screen_only_stamp_cant_enumerate_turns_and_an_old_broken_filing_refuses_nothing() {
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let digest = |fixture: &Fixture, claimed: f64| {
        file_queue(
            fixture,
            "manager",
            "processed",
            "digest",
            json!({
                "id": "digest", "text": "[agentctl daemon] a digest",
                "send_kind": "watcher-notice", "queued_at": claimed - 10.0,
                "inflight_at": claimed, "possibly_submitted": true,
                "confirmed_at": claimed + 10.0,
            }),
        );
    };
    let run = |fixture: &Fixture, transcript: Activity, now: f64| {
        let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
        idle.transcript = Some(transcript);
        let mut probe = registry_probe(fixture, "coord", vec![vec![idle]]);
        watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut WatchState::default(),
            now,
            &options,
        )
    };

    // A verdict seen on screen at 1000, work typed minutes later
    // and ended at 1200, then a digest turn ended at 2000. The
    // slack past `since` only says the 1200 end doesn't prove a
    // newer turn by itself; dropping it from the enumeration left
    // the digest explaining the one turn that remained, so the
    // typed work read as explained.
    let fixture = stamped_manager();
    edit_record(&fixture, "manager", |document| {
        document["finished"] = json!({
            "schema": "agentctl-finished/v1", "kind": "done",
            "since": 1_000.0, "verdict": "DONE: old",
        });
    });
    digest(&fixture, 1_900.0);
    let report = run(
        &fixture,
        activity(Some(1_900.0), &[900.0, 1_200.0, 2_000.0], false),
        2_100.0,
    );
    assert_eq!(
        report["finished_stamps"][0]["outcome"], "cleared",
        "work inside the slack window read as a digest: {report}"
    );

    // The same accounting beside a broken filing from before the
    // stamped turn. It can't hide anything since that turn, and
    // refusing on unreadable documents at any age meant one old
    // corrupt document cleared the stamp for reading mail, for
    // ever; a broken filing dated after the turn still refuses.
    for (modified, outcome) in [(50, "kept"), (150, "cleared")] {
        let fixture = stamped_manager();
        digest(&fixture, 190.0);
        file_queue(
            &fixture,
            "manager",
            "processed",
            "broken",
            json!("{ not json"),
        );
        let broken = agent_queue::registry::directory(&registry_of(&fixture), "manager")
            .unwrap()
            .join("queue/processed/broken.json");
        OpenOptions::new()
            .write(true)
            .open(&broken)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
        let report = run(
            &fixture,
            activity(Some(200.0), &[100.0, 300.0], false),
            700.0,
        );
        assert_eq!(
            report["finished_stamps"][0]["outcome"], outcome,
            "a broken filing modified at {modified}: {report}"
        );
    }
}

#[test]
fn a_neighbours_closed_pane_doesnt_prove_a_live_lane_gone() {
    // The discriminating production scene: a lane with a recorded
    // session, so every status read scans the fleet, and a
    // neighbour whose pane closed between the listing and its read,
    // listed first so the scan really meets it. The scan used to
    // end on that refusal, status folded it into `unknown`, and
    // proved-gone read a neighbour's close as this lane's death.
    let fixture = Fixture::new();
    fixture.start(None);
    let record = record_of(&fixture, "worker");
    assert!(
        record["session_value"].as_str().is_some(),
        "the worker carries no recorded session, so no scan runs: {record}"
    );
    let pane = record["pane_id"].as_str().unwrap().to_owned();
    fixture.client.panes.lock().unwrap().insert(
        0,
        crate::client::Pane {
            pane_id: "neighbour".to_owned(),
            tab_id: "neighbour-tab".to_owned(),
            workspace_id: "workspace".to_owned(),
        },
    );
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert("neighbour".to_owned());
    let mut probe = ManagedProbe::new(
        &fixture.client,
        &fixture.client,
        &registry_of(&fixture),
        "coordinator",
    );
    let live = probe.reobserve("worker").unwrap().unwrap();
    assert_ne!(
        live.status, "gone",
        "a neighbour's closed pane killed a live lane: {}",
        live.detail
    );
    assert!(!live.proved_gone, "{}", live.detail);
    assert!(live.screen.is_some(), "the reread kept no screen");

    // A neighbour nobody could read still ends the scan, because it
    // might be reporting this session. Only a positively missing
    // pane is skipped, and the failure stays unproved.
    fixture.client.herdr_closed.lock().unwrap().clear();
    fixture
        .client
        .fail_pane_info_once
        .store(true, Ordering::Relaxed);
    let unreadable = probe.reobserve("worker").unwrap().unwrap();
    assert_eq!(unreadable.status, "gone", "{}", unreadable.detail);
    assert!(
        !unreadable.proved_gone,
        "a transient neighbour read proved the lane gone: {}",
        unreadable.detail
    );

    // The asserted pane keeps its refusal beside the same neighbour,
    // and the fake's exact message binds it to this lane.
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
    let missing = probe.reobserve("worker").unwrap().unwrap();
    assert_eq!(missing.status, "gone", "{}", missing.detail);
    assert!(
        missing.proved_gone,
        "the lane's own missing pane wasn't proof: {}",
        missing.detail
    );
}

#[test]
fn proved_gone_names_the_rows_own_pane_tab_or_workspace() {
    // Herdr's real message can say only `pane not found`, so the
    // client's operation label carries the subject; where a listing
    // label doesn't, the parsed message has to name it exactly.
    let row = |error: &str| {
        json!({
            "agent_status": "unknown", "probe_error": error,
            "pane_id": "w1:p1", "tab_id": "w1:t1", "workspace_id": "w1",
        })
    };
    let herdr = |label: &str, code: &str, message: &str| {
        format!(r#"{label}: {{"error": {{"code": "{code}", "message": "{message}"}}}}"#)
    };
    for error in [
        herdr("pane get w1:p1", "pane_not_found", "pane not found"),
        herdr("pane read w1:p1", "pane_not_found", "pane not found"),
        herdr(
            "pane process-info w1:p1",
            "pane_not_found",
            "pane not found",
        ),
        herdr("agent explain w1:p1", "pane_not_found", "pane not found"),
        herdr(
            "report custom agent w1:p1",
            "pane_not_found",
            "pane not found",
        ),
        // A pane operation may report an ancestor missing instead.
        herdr(
            "pane get w1:p1",
            "workspace_not_found",
            "workspace not found",
        ),
        herdr("tab get w1:t1", "tab_not_found", "tab not found"),
        herdr(
            "workspace get w1",
            "workspace_not_found",
            "workspace not found",
        ),
        // The fake client's shape, and a listing's: no subject in
        // the label, the exact id in the parsed message.
        herdr("pane get", "pane_not_found", "pane w1:p1 not found"),
        herdr("tab list", "workspace_not_found", "workspace w1 not found"),
    ] {
        assert!(
            proved_gone(&row(&error)),
            "own absence wasn't proof: {error}"
        );
    }
    for error in [
        herdr("pane get w1:p2", "pane_not_found", "pane not found"),
        // Prefixes aren't subjects, in either place an id can stand.
        herdr("pane get w1:p10", "pane_not_found", "pane not found"),
        herdr("pane get", "pane_not_found", "pane w1:p10 not found"),
        herdr("tab get w1:t10", "tab_not_found", "tab not found"),
        herdr("workspace get w10", "workspace_not_found", "workspace not found"),
        // The own id mentioned elsewhere in the object isn't a subject.
        r#"pane get w1:p2: {"error": {"code": "pane_not_found", "message": "pane not found", "detail": "w1:p1"}}"#
            .to_owned(),
        // A workspace operation reporting a pane missing names no
        // pane, and an agent name isn't any of these ids.
        herdr("workspace get w1", "pane_not_found", "pane not found"),
        herdr(r#"agent get "worker""#, "agent_not_found", "agent not found"),
        herdr("pane get", "pane_not_found", "pane not found"),
        "pane_not_found".to_owned(),
        "pane-missing".to_owned(),
        "no such pane".to_owned(),
        "expected exactly one live pane for session \"thread\", found 0".to_owned(),
    ] {
        assert!(!proved_gone(&row(&error)), "somebody else's absence proved it: {error}");
    }

    // Tmux spells the whole refusal, quoted window and session
    // included, so only the whole form counts.
    let tmux = |error: &str| {
        json!({
            "agent_status": "unknown", "probe_error": error,
            "pane_id": "%5", "tab_id": "@2", "workspace_id": "$1",
        })
    };
    for error in [
        "tmux pane %5 not found",
        r#"tmux window "@2" not found"#,
        r#"tmux session "$1" not found"#,
    ] {
        assert!(
            proved_gone(&tmux(error)),
            "own tmux absence wasn't proof: {error}"
        );
    }
    for error in [
        "tmux pane %50 not found",
        "tmux pane %6 not found",
        r#"tmux window "@20" not found"#,
        r#"tmux session "$10" not found"#,
        "tmux capture-pane: can't find pane: %5",
    ] {
        assert!(
            !proved_gone(&tmux(error)),
            "another tmux target proved it: {error}"
        );
    }

    // A headless dead is genuine proof and needs no terminal ids.
    assert!(proved_gone(&json!({"agent_status": "dead"})));
    assert!(!proved_gone(&json!({
        "agent_status": "unknown",
        "probe_error": herdr("pane get w1:p1", "pane_not_found", "pane not found"),
    })));
}

#[test]
fn a_stranded_paste_withdraws_a_finish_and_a_requeue_doesnt() {
    // Four lanes finish, and the drain leaves a different pending
    // shape in each queue. A stranded paste crossed the barrier
    // after the verdict, however long the prompt had waited before
    // it, so its finish goes. A proven-not-arrived requeue of the
    // same age is waiting work again, a paste stranded before the
    // stamped turn belongs to that turn, and a stranded digest
    // isn't work however it landed.
    let fixture = real_registry(&["coord", "stranded", "requeued", "earlier", "noticed"]);
    designate_real(&fixture, "coord");
    for name in ["stranded", "requeued", "earlier", "noticed"] {
        manage_real(&fixture, name, "coord");
    }
    let mut options = options();
    options.coordinator = "coord".to_owned();
    let done_at_100 = |name: &str| {
        let mut row = real_observation(name, "idle", Some(DONE_SCREEN));
        row.transcript = Some(activity(Some(50.0), &[100.0], false));
        row
    };
    let mut probe = registry_probe(
        &fixture,
        "coord",
        vec![vec![
            done_at_100("stranded"),
            done_at_100("requeued"),
            done_at_100("earlier"),
            done_at_100("noticed"),
        ]],
    );
    let stranded = |id: &str, kind: &str, at: f64| {
        json!({
            "id": id, "text": "new work", "send_kind": kind,
            "queued_at": 10.0, "delivery_state": "pending",
            "stranded_at": at, "typed_as": "new work",
        })
    };
    probe.file_on_drain = vec![
        (
            "stranded".to_owned(),
            "inbox".to_owned(),
            "brief-1".to_owned(),
            stranded("brief-1", "brief", 1_005.0),
        ),
        (
            "requeued".to_owned(),
            "inbox".to_owned(),
            "brief-2".to_owned(),
            json!({
                "id": "brief-2", "text": "new work", "send_kind": "brief",
                "queued_at": 10.0, "delivery_state": "pending",
                "delivery_attempts": 0, "requeued_at": 1_005.0, "requeues": 1,
            }),
        ),
        (
            "earlier".to_owned(),
            "inbox".to_owned(),
            "brief-3".to_owned(),
            stranded("brief-3", "brief", 90.0),
        ),
        (
            "noticed".to_owned(),
            "inbox".to_owned(),
            "digest-1".to_owned(),
            stranded("digest-1", "watcher-notice", 1_005.0),
        ),
    ];
    let mut notifier = RecordingNotifier::default();
    let mut state = WatchState::default();
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    let sent: String = notifier
        .sent
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect();
    assert!(
        !sent.contains("- stranded:"),
        "a paste stranded after the verdict flushed as finished: {report} {sent}"
    );
    for name in ["requeued", "earlier", "noticed"] {
        assert!(
            sent.contains(&format!("- {name}:")),
            "{name} lost its finish to work that hadn't crossed: {report} {sent}"
        );
    }
    assert!(
        state
            .pending
            .iter()
            .all(|notice| notice.kind != EpisodeKind::ChildDone),
        "a withdrawn finish is still owed: {:?}",
        state.pending
    );
}

#[test]
fn a_stranded_paste_counts_crossed_for_the_stamp_and_the_digest() {
    // The same scan serves every judgement, so a stranded paste
    // can't withdraw a finish here and read as waiting work there.
    // A verdict already took pending work at any age; a dead stamp
    // is the case that changes, since typing that reached the
    // composer during the pass means the harness was there to take
    // it. A requeue of the same age still leaves the span free to move.
    for (document, cancelled) in [
        (
            json!({
                "id": "brief", "text": "new work", "send_kind": "brief",
                "queued_at": 10.0, "delivery_state": "pending",
                "stranded_at": 1_005.0, "typed_as": "new work",
            }),
            true,
        ),
        (
            json!({
                "id": "brief", "text": "new work", "send_kind": "brief",
                "queued_at": 10.0, "delivery_state": "pending",
                "delivery_attempts": 0, "requeued_at": 1_005.0, "requeues": 1,
            }),
            false,
        ),
    ] {
        let fixture = real_registry(&["coord", "manager", "worker"]);
        designate_real(&fixture, "coord");
        manage_real(&fixture, "manager", "coord");
        manage_real(&fixture, "worker", "manager");
        file_queue(&fixture, "manager", "inbox", "brief", document);
        let outcome = fixture
            .manager()
            .stamp_finished_and_rehome(
                "manager",
                &Finished::dead(100.0),
                0,
                Some("manager-generation"),
                1_000.0,
            )
            .unwrap();
        if cancelled {
            assert!(
                matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
                    if items == &vec!["brief".to_owned()]),
                "a paste stranded during the pass spared nobody: {outcome:?}"
            );
            assert!(record_of(&fixture, "manager")["finished"].is_null());
        } else {
            assert!(
                matches!(outcome, FinishedTransaction::Stamped { .. }),
                "waiting work kept a dead lane's span: {outcome:?}"
            );
        }
    }

    // Digest accounting dates a pending unknown like a crossed one,
    // because it may be the stranded paste. One written before the
    // stamped turn still refuses nothing, so an old corrupt inbox
    // document can't clear a stamp for reading mail.
    let mut options = options();
    options.coordinator = "coord".to_owned();
    for (modified, outcome) in [(50, "kept"), (150, "cleared")] {
        let fixture = stamped_manager();
        file_queue(
            &fixture,
            "manager",
            "processed",
            "digest",
            json!({
                "id": "digest", "text": "[agentctl daemon] a digest",
                "send_kind": "watcher-notice", "queued_at": 180.0,
                "inflight_at": 190.0, "possibly_submitted": true,
                "confirmed_at": 200.0,
            }),
        );
        file_queue(&fixture, "manager", "inbox", "broken", json!("{ not json"));
        let broken = agent_queue::registry::directory(&registry_of(&fixture), "manager")
            .unwrap()
            .join("queue/inbox/broken.json");
        OpenOptions::new()
            .write(true)
            .open(&broken)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
        let mut idle = real_observation("manager", "idle", Some(IDLE_SCREEN));
        idle.transcript = Some(activity(Some(200.0), &[100.0, 300.0], false));
        let mut probe = registry_probe(&fixture, "coord", vec![vec![idle]]);
        let report = watch_agents_once(
            &mut probe,
            &mut RecordingNotifier::default(),
            &mut WatchState::default(),
            700.0,
            &options,
        );
        assert_eq!(
            report["finished_stamps"][0]["outcome"], outcome,
            "a broken inbox document modified at {modified}: {report}"
        );
    }
}

#[test]
fn a_handover_during_the_rebuild_drops_the_old_coordinators_screen() {
    // The rebuild after a pass's stamps reads the designation
    // again, and it used to assign the new name alone. The old
    // coordinator's screen and health observation then stood for
    // the rest of that pass, and the next read saw the new name
    // already cached, so nothing cleared them while the new
    // coordinator couldn't be read.
    let fixture = real_registry(&["coord", "manager"]);
    designate_real(&fixture, "coord");
    manage_real(&fixture, "manager", "coord");
    let mut probe = ManagedProbe::new(
        &fixture.client,
        &fixture.client,
        &registry_of(&fixture),
        "coord",
    );
    assert_eq!(probe.designated_coordinator().as_deref(), Some("coord"));
    probe.coordinator_latest = Some((
        "coord".to_owned(),
        Some("muse".to_owned()),
        "the old coordinator's screen\n".to_owned(),
    ));
    probe.coordinator_observation_latest =
        Some(observation("coord", "blocked", Some("a prompt\n")));

    designate_real(&fixture, "manager");
    let facts = probe.rebuild_control_facts().unwrap().unwrap();
    assert_eq!(facts.designated.as_deref(), Some("manager"));
    assert!(
        probe.coordinator_screen().is_none() && probe.coordinator_observation().is_none(),
        "the old coordinator's screen stood through the rebuild"
    );

    // The new coordinator's pane is gone, so the quick check can't
    // refill either cache. It has to stay empty rather than
    // resurrecting what the rebuild dropped.
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert("manager-pane".to_owned());
    assert!(probe.visible_screens().is_empty());
    assert_eq!(probe.designated_coordinator().as_deref(), Some("manager"));
    assert!(
        probe.coordinator_screen().is_none() && probe.coordinator_observation().is_none(),
        "an unreadable coordinator brought the old screen back"
    );
}
