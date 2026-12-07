//! #2874 agentctl-send-pending-no-recipient: a prompt filed possibly submitted is never retried,
//! and its sender may have returned long before (a queue-only send returns at once). The
//! watcher tells the registered sender once, with whether the text reached the target pane
//! (#2875), which decides the resend. Passes are driven by the watcher's own clock argument.

use super::*;

const CUT: &str = "pane w1:p-target agent-prompt outcome is unknown; prompt may have been \
                   submitted: cannot invoke Herdr: control command was cancelled";

fn reached(answer: &str, evidence: &str) -> Option<(String, String)> {
    Some((answer.to_owned(), evidence.to_owned()))
}

fn cut_filing(
    id: &str,
    failed_at: f64,
    reached_pane: Option<(String, String)>,
) -> UndeliveredFiling {
    UndeliveredFiling {
        failed_at,
        reached_pane,
        ..filing(id, CUT)
    }
}

#[test]
fn a_possibly_submitted_filing_tells_its_sender_once_that_it_reached_the_pane() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    // The first pass starts the notices; nothing is filed yet.
    let mut probe = filing_probe(Vec::new());
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    probe.filings.push(cut_filing(
        "cut-1",
        1_500.0,
        reached(
            "yes",
            "Herdr confirmed the paste and a key after it in pane w1:p-target",
        ),
    ));
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
    assert_eq!(
        report["undelivered"][0]["told"],
        json!(["cl-sender"]),
        "{report}"
    );
    let to: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
    assert_eq!(to, ["cl-sender"], "only the sender: {:?}", notifier.sent);
    let text = &notifier.sent[0].1;
    assert!(text.contains("your message to cl-target"), "{text}");
    assert!(text.contains("cut-1"), "{text}");
    assert!(text.contains("It reached cl-target's pane"), "{text}");
    assert!(text.contains("Do not send it again"), "{text}");
    assert!(!text.contains("may have been delivered"), "{text}");
    // Told once, however many passes follow while it stays filed.
    watch_agents_once(&mut probe, &mut notifier, &mut state, 90_000.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
}

#[test]
fn a_filing_that_never_reached_the_pane_tells_its_sender_to_send_it_again() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = filing_probe(Vec::new());
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    probe.filings.push(cut_filing(
        "cut-2",
        1_500.0,
        reached(
            "no",
            "the paste into pane w1:p-target was cut before Herdr confirmed it",
        ),
    ));
    watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
    let text = &notifier.sent[0].1;
    assert!(text.contains("It did not reach cl-target's pane"), "{text}");
    assert!(text.contains("Send it again"), "{text}");
    assert!(text.contains("/queue/failed/cut-2.json"), "{text}");
}

#[test]
fn filings_from_before_the_first_notice_pass_are_left_to_the_recipients_digest() {
    // A new watcher must not flood senders with failed/ history: only filings made after its
    // first pass are told; the recipient's digest (#903) already covers the rest.
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = filing_probe(vec![cut_filing("old-cut", 500.0, reached("yes", "x"))]);
    let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    assert!(
        report["undelivered"].as_array().is_none_or(Vec::is_empty),
        "{report}"
    );
}

#[test]
fn an_unregistered_or_self_sender_is_not_told() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = filing_probe(Vec::new());
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    probe.filings.push(UndeliveredFiling {
        sender: "human@host".to_owned(),
        ..cut_filing("from-human", 1_500.0, reached("yes", "x"))
    });
    probe.filings.push(UndeliveredFiling {
        sender: "cl-target".to_owned(),
        ..cut_filing("from-itself", 1_500.0, reached("yes", "x"))
    });
    watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
}

#[test]
fn a_misroute_notice_says_whether_the_text_reached_the_pane() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = DeliveryProbe {
        quarantined: vec![QuarantinedPrompt {
            agent: "coord5".to_owned(),
            id: "lane-10".to_owned(),
            failed_at: 99_940.0,
            path: PathBuf::from("/r/agents/coord5/queue/failed/lane-10.json"),
            excerpt: "release the lock".to_owned(),
            error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: prompt for agent 'coord5' \
                    cannot be attributed: target does not show it, other panes \
                    {\"wJ:pGZ\":\"fresh\"}; quarantined without a note"
                .to_owned(),
            owner: false,
            reached_pane: reached("no", "it did not reach the intended program in pane wJ:pGY"),
        }],
        ..DeliveryProbe::default()
    };
    watch_agents_once(&mut probe, &mut notifier, &mut state, 100_000.0, &options);
    let (_, text, _) = notifier
        .sent
        .iter()
        .find(|(_, text, _)| text.contains("lane-10"))
        .expect("the quarantine is reported");
    assert!(text.contains("It did not reach coord5's pane"), "{text}");
    assert!(!text.contains("may have been delivered"), "{text}");
    assert!(text.contains("send it again"), "{text}");
}

/// A probe whose queues hold `states`, with `registered` agents.
struct StateProbe {
    states: Vec<SenderState>,
    registered: BTreeSet<String>,
}

impl Probe for StateProbe {
    fn observe(&mut self) -> Result<Vec<Observation>> {
        Ok(Vec::new())
    }
    fn registered_names(&mut self) -> Option<BTreeSet<String>> {
        Some(self.registered.clone())
    }
    fn sender_states(&mut self) -> Option<Vec<SenderState>> {
        Some(self.states.clone())
    }
}

fn state_probe(states: Vec<SenderState>) -> StateProbe {
    StateProbe {
        states,
        registered: ["cl-target", "cl-sender", "coordinator"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

fn item(id: &str, queued_at: f64, kind: SenderStateKind) -> SenderState {
    SenderState {
        agent: "cl-target".to_owned(),
        id: id.to_owned(),
        path: PathBuf::from(format!("/queue/inbox/{id}.json")),
        sender: "cl-sender".to_owned(),
        excerpt: "please review".to_owned(),
        queued_at,
        kind,
    }
}

#[test]
fn a_pending_prompt_past_the_stale_threshold_tells_its_sender_once() {
    // #2874 MUST (b): the threshold is the watch option (from queue_stale_seconds or the flag),
    // injected here as 600 s; the pass clock is the argument. Below it nothing is said; past it
    // the sender hears once that the prompt is still pending, not typed, and not to resend.
    let options = options();
    assert_eq!(options.queue_stale, Duration::from_secs(600));
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = state_probe(vec![item(
        "slow-1",
        1_000.0,
        SenderStateKind::Pending(Some("pane w1:p-target is working".to_owned())),
    )]);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_500.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_700.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    let (to, text, _) = &notifier.sent[0];
    assert_eq!(to, "cl-sender");
    assert!(text.contains("slow-1 to cl-target"), "{text}");
    assert!(text.contains("still pending after 11 min"), "{text}");
    assert!(text.contains("pane w1:p-target is working"), "{text}");
    assert!(text.contains("Do not resend"), "{text}");
    watch_agents_once(&mut probe, &mut notifier, &mut state, 9_000.0, &options);
    assert_eq!(notifier.sent.len(), 1, "told once: {:?}", notifier.sent);
}

#[test]
fn a_held_prompt_tells_its_sender_by_name_at_once() {
    // #2874 MUST (d): an unsure generation holds the prompt untyped and the sender is told at
    // once, by name, with what is unsure.
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = state_probe(vec![item(
        "held-1",
        1_000.0,
        SenderStateKind::Held(
            "rename of 'cl-target' to 'cl-new' is incomplete; rerun `agentctl rename cl-target \
             cl-new`"
                .to_owned(),
        ),
    )]);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_010.0, &options);
    let (to, text, _) = &notifier.sent[0];
    assert_eq!(to, "cl-sender");
    assert!(text.contains("held-1 to cl-target"), "{text}");
    assert!(text.contains("is HELD and was not typed"), "{text}");
    assert!(
        text.contains("rename of 'cl-target' to 'cl-new' is incomplete"),
        "{text}"
    );
}

#[test]
fn a_prompt_set_aside_at_the_pending_bound_tells_its_sender_to_resend() {
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = state_probe(Vec::new());
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    probe.states.push(SenderState {
        path: PathBuf::from("/queue/cancelled/old-1.json"),
        ..item(
            "old-1",
            1_000.0 - 21_600.0,
            SenderStateKind::Expired(1_100.0, "pending_expiry: queued 21600 s before".to_owned()),
        )
    });
    // An expiry from before the first notice pass is history, left alone.
    probe.states.push(item(
        "older-1",
        0.0,
        SenderStateKind::Expired(900.0, "pending_expiry: earlier".to_owned()),
    ));
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
    assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    let text = &notifier.sent[0].1;
    assert!(text.contains("old-1 to cl-target"), "{text}");
    assert!(
        text.contains("NEVER typed, so sending it again is safe"),
        "{text}"
    );
    assert!(text.contains("/queue/cancelled/old-1.json"), "{text}");
    assert!(!text.contains("older-1"), "{text}");
}

#[test]
fn an_old_filing_without_reached_pane_says_to_read_the_target_first() {
    // #2874 MUST (a), old to new: a filing made before drains recorded reached_pane still tells
    // its sender, saying what it does not know.
    let options = options();
    let mut state = WatchState::default();
    let mut notifier = RecordingNotifier::default();
    let mut probe = filing_probe(Vec::new());
    watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
    probe.filings.push(cut_filing("legacy-1", 1_500.0, None));
    watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
    let text = &notifier.sent[0].1;
    assert!(
        text.contains("does not record whether it reached"),
        "{text}"
    );
}

#[test]
fn an_older_watcher_rewriting_its_state_cannot_drop_the_notice_ledger() {
    // #2874 MUST (a): the ledger lives in delivery-notices.json, which no older watcher opens;
    // its own state file can be rewritten in the old shape and every told notice survives, so
    // none is lost or sent twice.
    let directory = std::env::temp_dir().join(format!(
        "agentctl-notice-ledger-{}-{}",
        std::process::id(),
        stable_hash("ledger-skew")
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("agent-watch-state.json");
    let mut state = WatchState::default();
    state.delivery_notices.notices_since = Some(1_000.0);
    state
        .delivery_notices
        .told
        .insert("undelivered:cl-target/cut-1->cl-sender".to_owned(), 1_500.0);
    save_state(&mut state, &path).unwrap();
    // An older watcher loads its own state and writes it back: the ledger is not in it.
    let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(written.get("delivery_notices").is_none(), "{written}");
    fs::write(&path, serde_json::to_string(&written).unwrap()).unwrap();
    let reloaded = load_state(&path);
    assert_eq!(reloaded.delivery_notices.notices_since, Some(1_000.0));
    assert!(reloaded
        .delivery_notices
        .told
        .contains_key("undelivered:cl-target/cut-1->cl-sender"));
    // And the told notice is not sent again.
    let options = options();
    let mut notifier = RecordingNotifier::default();
    let mut state = reloaded;
    let mut probe = filing_probe(vec![cut_filing("cut-1", 1_500.0, reached("yes", "x"))]);
    watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
    assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    let _ = fs::remove_dir_all(&directory);
}
