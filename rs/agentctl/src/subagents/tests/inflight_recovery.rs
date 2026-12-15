//! #1434 inflight-only-queue-recovery: a watch pass recovers a queue that holds only
//! `inflight/` items, instead of skipping every agent with nothing pending.
use super::herdr_compatibility::MuseEditor;
use super::*;

/// How a drainer left the item it claimed.
#[derive(Clone, Copy)]
enum Claim {
    /// Ambiguous: no paste-tracking stamps prove whether input began, so
    /// recovery cannot safely type it again.
    Ambiguous,
    /// A tracking drainer stamped the at-most-once barrier but died before
    /// `paste_started_at`, so input provably never began.
    NeverTyped,
}

fn start_busy_muse<'a>(fixture: &'a Fixture, pane: &str) -> ManagedAgents<'a, Fake> {
    // #2575: the pane's host-wide target lock is this test's alone.
    fixture.use_pane(pane);
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let mut editor = MuseEditor::new("Launch overrides", false, None);
    editor.busy = true;
    *fixture.client.muse_editor.lock().unwrap() = Some(editor);
    manager
}

/// Leave `id` as the only item in the queue, claimed in `inflight/` by a drainer that is
/// gone: the claim file it held is still there, and nothing holds its flock. The item starts
/// as a real queued prompt, so every field besides the barrier stamps is the queue's own.
fn claim_inflight(
    manager: &ManagedAgents<'_, Fake>,
    prompt: &str,
    id: &str,
    claim: Claim,
) -> PathBuf {
    let queue = manager.queue("worker").unwrap();
    manager
        .queue_identified("worker", prompt, None, None, Some(id))
        .unwrap();
    let pending = queue.join(format!("inbox/{id}.json"));
    let mut document = match agent::read_private_json(&pending).unwrap() {
        Value::Object(document) => document,
        other => panic!("queued prompt is not an object: {other}"),
    };
    let claimed_at = agent_queue::queue::unix_seconds();
    document.insert("possibly_submitted".to_owned(), json!(true));
    document.insert("delivery_state".to_owned(), json!("inflight"));
    document.insert("inflight_at".to_owned(), json!(claimed_at));
    document.insert("delivery_claimed_at".to_owned(), json!(claimed_at));
    if matches!(claim, Claim::NeverTyped) {
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("inflight_from".to_owned(), json!("inbox"));
    }
    fs::remove_file(&pending).unwrap();
    agent::atomic_json(
        &queue.join(format!("inflight/{id}.json")),
        &Value::Object(document),
    )
    .unwrap();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(queue.join(format!("inflight/{id}.json.claim")))
        .unwrap();
    assert!(manager.pending_prompts("worker").unwrap().is_empty());
    queue
}

fn watch_pass(manager: &ManagedAgents<'_, Fake>, check_only: bool) -> Vec<Value> {
    manager.drain_pending(
        Duration::from_secs(600),
        check_only,
        crate::agent::now_millis(),
    )
}

fn no_input(fixture: &Fixture) {
    assert!(
        fixture.client.literal_pastes.lock().unwrap().is_empty(),
        "nothing was pasted: {:?}",
        fixture.client.literal_pastes.lock().unwrap()
    );
    assert!(
        fixture.client.keys_sent.lock().unwrap().is_empty(),
        "no key was sent: {:?}",
        fixture.client.keys_sent.lock().unwrap()
    );
    assert!(fixture.client.runs.lock().unwrap().is_empty());
}

/// Every file below `root`, as its relative path and its bytes.
fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(root: &Path, at: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(at)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                found.push((
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                ));
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found
}

#[test]
fn a_watch_pass_quarantines_a_dead_claimants_inflight_only_queue_without_typing() {
    let fixture = Fixture::new();
    let manager = start_busy_muse(&fixture, "inflight-dead-1434");
    let queue = claim_inflight(
        &manager,
        "the drainer that claimed me is gone",
        "dead-claim",
        Claim::Ambiguous,
    );

    let rows = watch_pass(&manager, false);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["name"], "worker");
    assert_eq!(rows[0]["inflight"], json!(["dead-claim"]), "{rows:?}");
    assert_eq!(rows[0]["quarantined"], json!(["dead-claim"]), "{rows:?}");
    assert_eq!(rows[0]["inflight_remaining"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["typed"], 0, "{rows:?}");
    assert_eq!(rows[0]["remaining"], 0, "{rows:?}");
    assert_eq!(rows[0]["drain_error"], Value::Null, "{rows:?}");
    // Filed where a possibly-submitted prompt belongs, with the sidecar saying so, and the
    // dead claim file gone with it.
    let failed = agent::read_private_json(&queue.join("failed/dead-claim.json")).unwrap();
    assert_eq!(failed["possibly_submitted"], true, "{failed}");
    let sidecar = agent::read_private_json(&queue.join("failed/dead-claim.json.error")).unwrap();
    assert_eq!(sidecar["outcome"], "possibly_submitted", "{sidecar}");
    assert!(!queue.join("inflight/dead-claim.json").exists());
    assert!(!queue.join("inflight/dead-claim.json.claim").exists());
    assert!(!queue.join("processed/dead-claim.json").exists());
    no_input(&fixture);
}

#[test]
fn a_watch_pass_leaves_a_live_claim_exactly_as_it_found_it() {
    let fixture = Fixture::new();
    let manager = start_busy_muse(&fixture, "inflight-live-1434");
    // Never-typed stamps on purpose: without the live claim this item would be typed by
    // the pass, so the claim is the only thing holding it back.
    let queue = claim_inflight(
        &manager,
        "a live drain is typing me right now",
        "live-claim",
        Claim::NeverTyped,
    );
    let directories = agent_queue::queue::QueueDirectories::new(&queue);
    let _owner =
        agent_queue::queue::take_claim_lock(&directories, std::ffi::OsStr::new("live-claim.json"))
            .unwrap()
            .expect("the claim lock is free for its owner to take");
    let item = queue.join("inflight/live-claim.json");
    let before = fs::read(&item).unwrap();

    let rows = watch_pass(&manager, false);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["inflight"], json!(["live-claim"]), "{rows:?}");
    assert_eq!(
        rows[0]["inflight_remaining"],
        json!(["live-claim"]),
        "{rows:?}"
    );
    assert_eq!(rows[0]["quarantined"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["typed"], 0, "{rows:?}");
    // The queue isn't clean, though: work it couldn't settle is still in
    // flight, so neither watcher may read this row as healthy.
    assert!(!queue_drain_row_ok(&rows[0]), "{rows:?}");
    assert_eq!(fs::read(&item).unwrap(), before, "the item is untouched");
    assert!(queue.join("inflight/live-claim.json.claim").is_file());
    assert!(!queue.join("failed/live-claim.json").exists());
    assert!(!queue.join("processed/live-claim.json").exists());
    assert!(manager.pending_prompts("worker").unwrap().is_empty());
    no_input(&fixture);
}

#[test]
fn a_check_only_watch_pass_reports_an_inflight_only_queue_and_changes_nothing() {
    let fixture = Fixture::new();
    let manager = start_busy_muse(&fixture, "inflight-check-1434");
    let queue = claim_inflight(
        &manager,
        "nobody may move me on a check-only pass",
        "check-only",
        Claim::Ambiguous,
    );
    let before = tree(&queue);

    let rows = watch_pass(&manager, true);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["inflight"], json!(["check-only"]), "{rows:?}");
    assert_eq!(
        rows[0]["inflight_remaining"],
        json!(["check-only"]),
        "{rows:?}"
    );
    assert_eq!(rows[0]["quarantined"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["typed"], 0, "{rows:?}");
    assert_eq!(tree(&queue), before, "the queue tree is unchanged");
    no_input(&fixture);
}

#[test]
fn a_watch_pass_delivers_a_provably_never_typed_inflight_item_exactly_once() {
    let fixture = Fixture::new();
    let manager = start_busy_muse(&fixture, "inflight-never-1434");
    let prompt = "claimed, then the drainer died before its first input";
    let queue = claim_inflight(&manager, prompt, "never-typed", Claim::NeverTyped);

    let rows = watch_pass(&manager, false);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["inflight"], json!(["never-typed"]), "{rows:?}");
    assert_eq!(rows[0]["inflight_remaining"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["quarantined"], json!([]), "{rows:?}");
    // Typed by the same pass that recovered it, not left pending for a later one.
    assert_eq!(rows[0]["typed"], 1, "{rows:?}");
    assert_eq!(rows[0]["remaining"], 0, "{rows:?}");
    assert_eq!(rows[0]["drain_error"], Value::Null, "{rows:?}");
    let pastes = fixture.client.literal_pastes.lock().unwrap();
    assert_eq!(
        pastes
            .iter()
            .filter(|(_, text)| text.contains(prompt))
            .count(),
        1,
        "pasted exactly once: {pastes:?}"
    );
    drop(pastes);
    assert_eq!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, key)| key == "Enter")
            .count(),
        1,
        "submitted exactly once"
    );
    let processed = agent::read_private_json(&queue.join("processed/never-typed.json")).unwrap();
    assert_eq!(processed["delivery_state"], "processed", "{processed}");
    assert!(!queue.join("failed/never-typed.json").exists());

    // A second pass finds nothing to do, so it types nothing again.
    let rows = watch_pass(&manager, false);
    assert!(rows.is_empty(), "{rows:?}");
    assert_eq!(fixture.client.literal_pastes.lock().unwrap().len(), 1);
}

#[test]
fn a_reclassified_recovery_is_not_counted_as_typed_by_the_pass() {
    // The drain quarantines this dead claimant's item, and the transcript
    // check right after it proves the pane took the prompt after all, so the
    // same drain reclassifies it into processed/. Reading filenames around
    // the drain would call that one prompt typed this pass. The pass typed
    // nothing, and the row has to say so from the drain's own result.
    let fixture = Fixture::new();
    fixture.use_pane("inflight-reclassified-1434");
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "claude".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let prompt = "the dead drainer did land me, it turns out";
    let queue = claim_inflight(&manager, prompt, "landed-claim", Claim::Ambiguous);
    // The pane shows the prompt taken, above an empty composer: that's the
    // screen proof the reclassification reads.
    let rule = "─".repeat(60);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "❯ {prompt}\n{rule}\n❯ \n{rule}\n  ⏵⏵ bypass permissions on"
    ));

    let rows = watch_pass(&manager, false);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["inflight"], json!(["landed-claim"]), "{rows:?}");
    assert_eq!(rows[0]["typed"], 0, "{rows:?}");
    assert_eq!(rows[0]["quarantined"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["reclassified"], json!(["landed-claim"]), "{rows:?}");
    assert_eq!(rows[0]["inflight_remaining"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["drain_error"], Value::Null, "{rows:?}");
    let processed = agent::read_private_json(&queue.join("processed/landed-claim.json")).unwrap();
    assert!(processed["reclassified_at"].is_number(), "{processed}");
    assert!(!queue.join("failed/landed-claim.json").exists());
    no_input(&fixture);
}

#[test]
fn earlier_filings_under_the_same_ids_do_not_count_for_the_pass() {
    // Both items stay with their live owners, so this pass neither types nor
    // quarantines anything. An earlier filing already sits in processed/
    // under one id and in failed/ under the other, though, and counting
    // filenames for the selected ids would credit the pass with both.
    let fixture = Fixture::new();
    let manager = start_busy_muse(&fixture, "inflight-earlier-1434");
    let queue = claim_inflight(
        &manager,
        "a live drain holds me, whatever processed says",
        "earlier-processed",
        Claim::NeverTyped,
    );
    claim_inflight(
        &manager,
        "a live drain holds me, whatever failed says",
        "earlier-failed",
        Claim::NeverTyped,
    );
    agent::atomic_json(
        &queue.join("processed/earlier-processed.json"),
        &json!({"id": "earlier-processed", "text": "an earlier prompt"}),
    )
    .unwrap();
    agent::atomic_json(
        &queue.join("failed/earlier-failed.json"),
        &json!({
            "id": "earlier-failed",
            "text": "an earlier prompt",
            "delivery_error": "invalid_message: filed long ago",
            "delivery_failed_at": 1.0,
        }),
    )
    .unwrap();
    // The agent was already told about that filing, so the pass queues no
    // digest for it and the counts below are the pass's alone.
    crate::failed_digest::record_shown(&queue, &["earlier-failed".to_owned()]).unwrap();
    let directories = agent_queue::queue::QueueDirectories::new(&queue);
    let _owners: Vec<_> = ["earlier-processed.json", "earlier-failed.json"]
        .into_iter()
        .map(|filename| {
            agent_queue::queue::take_claim_lock(&directories, std::ffi::OsStr::new(filename))
                .unwrap()
                .expect("the claim lock is free for its owner to take")
        })
        .collect();

    let rows = watch_pass(&manager, false);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0]["inflight_remaining"],
        json!(["earlier-failed", "earlier-processed"]),
        "{rows:?}"
    );
    assert_eq!(rows[0]["typed"], 0, "{rows:?}");
    assert_eq!(rows[0]["quarantined"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["reclassified"], json!([]), "{rows:?}");
    assert_eq!(rows[0]["remaining"], 0, "{rows:?}");
    no_input(&fixture);
}

#[test]
fn a_later_probe_keeps_what_the_earlier_one_settled() {
    // One drain probes more than once, and the watch pass retries after it.
    // Proof can arrive in between, so the item the first probe quarantined
    // is the item the next one reclassifies; the merged answer shouldn't
    // call it both, and it shouldn't lose the first probe's other work.
    let result = |delivered: &[&str], quarantined: &[&str], reclassified: &[&str]| QueueResult {
        message_id: String::new(),
        delivered: delivered.iter().map(|id| (*id).to_owned()).collect(),
        quarantined: quarantined.iter().map(|id| (*id).to_owned()).collect(),
        pending: Vec::new(),
        cancelled: Vec::new(),
        superseded: Vec::new(),
        blocked: None,
        blocked_id: None,
        reclassified: reclassified.iter().map(|id| (*id).to_owned()).collect(),
        outcome: agent::QueueOutcome::Delivered,
    };
    let mut merged = result(&["typed-first"], &["landed", "lost"], &[]);
    merged.absorb(result(&["landed", "typed-next"], &[], &["landed"]));
    assert_eq!(merged.typed(), ["typed-first", "typed-next"]);
    assert_eq!(merged.quarantined, ["lost"]);
    assert_eq!(merged.reclassified, ["landed"]);
    assert_eq!(merged.outcome, agent::QueueOutcome::PossiblySubmitted);
}
