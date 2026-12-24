//! #2874 agentctl-send-pending-no-recipient: every send ends in a state its sender can read.
//!
//! A `send --queue-only` returns before any drain, with outcome `pending`. It must name its
//! recipient (agent and pane) and the `agentctl receipt` command that follows the prompt to a
//! definite end: delivered to a pane, still in transit, filed failed with whether it reached the
//! pane, or set aside. This drives the real binary against a scratch registry with a stand-in
//! `herdr` that answers nothing, so nothing live is touched: the queue states the receipt reads
//! are the real queue directories, moved the way a drain moves them.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-send-definite-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        for directory in ["registry/agents", "home"] {
            fs::create_dir_all(root.join(directory)).expect("create scratch directory");
        }
        for directory in ["", "registry", "registry/agents"] {
            fs::set_permissions(root.join(directory), fs::Permissions::from_mode(0o700))
                .expect("make scratch directory private");
        }
        let herdr = root.join("herdr");
        fs::write(&herdr, "#!/bin/sh\nexit 1\n").expect("write stand-in herdr");
        fs::set_permissions(&herdr, fs::Permissions::from_mode(0o700)).expect("herdr mode");
        let scratch = Self { root };
        for (name, token) in [
            ("sender", "00000000000000000000000000000001"),
            ("lane-a", "00000000000000000000000000000002"),
        ] {
            scratch.register(name, token);
        }
        scratch
    }

    fn register(&self, name: &str, token: &str) {
        let directory = self.root.join("registry/agents").join(name);
        fs::create_dir_all(&directory).expect("create agent directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .expect("agent directory mode");
        let record = serde_json::json!({
            "schema": 1,
            "name": name,
            "token": token,
            "harness": "claude",
            "adapter": "herdr",
            "backend": "herdr",
            "mode": "interactive",
            "cwd": self.root,
            "created_at": 1_793_806_065.0,
            "lifecycle": "running",
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "pane_id": format!("w1:p-{name}"),
            "arguments": [],
        });
        let path = directory.join("agent.json");
        fs::write(&path, record.to_string()).expect("write agent record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("record mode");
    }

    fn agentctl(&self, arguments: &[&str]) -> Output {
        let home = self.root.join("home");
        Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("AGENTCTL_HOME", home.join(".agentctl"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("AGENTCTL_AGENT", "sender")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_PANE_ID")
            .env_remove("AGENTCLOUD_SESSION_ID")
            .arg("--registry")
            .arg(self.root.join("registry"))
            .arg("--herdr-bin")
            .arg(self.root.join("herdr"))
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .expect("run agentctl")
    }

    fn queue(&self) -> PathBuf {
        self.root.join("registry/agents/lane-a/queue")
    }

    /// Move the queued item `id` from `inbox/` to `phase/`, rewriting its record with `fields`
    /// added, as a drain moves and annotates it.
    fn settle(&self, id: &str, phase: &str, fields: &serde_json::Value) {
        let queue = self.queue();
        let from = queue.join("inbox").join(format!("{id}.json"));
        let mut document: serde_json::Value =
            serde_json::from_slice(&fs::read(&from).expect("queued item")).expect("item JSON");
        for (key, value) in fields.as_object().expect("fields object") {
            document[key] = value.clone();
        }
        let directory = queue.join(phase);
        fs::create_dir_all(&directory).expect("phase directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).expect("phase mode");
        let to = directory.join(format!("{id}.json"));
        fs::write(&to, document.to_string()).expect("write settled item");
        fs::set_permissions(&to, fs::Permissions::from_mode(0o600)).expect("item mode");
        fs::remove_file(&from).expect("remove queued item");
    }

    fn queue_only(&self, id: &str, text: &str) -> serde_json::Value {
        let sent = self.agentctl(&["send", "lane-a", "--queue-only", "--message-id", id, text]);
        assert!(sent.status.success(), "{}", text_of(&sent.stderr));
        serde_json::from_slice(&sent.stdout).expect("send JSON")
    }

    fn receipt(&self, id: &str) -> (Option<i32>, serde_json::Value) {
        let output = self.agentctl(&["receipt", "lane-a", id]);
        let document = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            serde_json::json!({"unparsed_stdout": text_of(&output.stdout),
                               "stderr": text_of(&output.stderr)})
        });
        (output.status.code(), document)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[test]
fn a_queue_only_send_names_its_recipient_and_the_receipt_that_follows_it() {
    // The evidence shape: outcome pending, its own id pending, nothing naming where it went.
    let scratch = Scratch::new("names");
    let document = scratch.queue_only("m-names", "a prompt for lane a");
    assert_eq!(document["outcome"], "pending", "{document}");
    assert_eq!(
        document["pending"],
        serde_json::json!(["m-names"]),
        "{document}"
    );
    assert_eq!(
        document["agent"], "lane-a",
        "the recipient is named: {document}"
    );
    assert_eq!(
        document["pane"], "w1:p-lane-a",
        "its pane is named: {document}"
    );
    assert_eq!(
        document["receipt"], "agentctl receipt lane-a m-names",
        "the follow-up is named: {document}"
    );
    assert!(exists(&scratch.queue().join("inbox/m-names.json")));
}

#[test]
fn the_receipt_reports_each_end_of_a_prompt_with_a_definite_exit_status() {
    let scratch = Scratch::new("receipt");

    // Still queued: in transit, 75, never resend.
    scratch.queue_only("m-pending", "still waiting");
    let (code, document) = scratch.receipt("m-pending");
    assert_eq!(code, Some(75), "{document}");
    assert_eq!(document["state"], "pending", "{document}");
    assert_eq!(document["agent"], "lane-a", "{document}");
    assert_eq!(document["sender"], "sender", "{document}");
    assert!(
        document["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no"),
        "{document}"
    );

    // Delivered, with the pane the delivery recorded: 0.
    scratch.queue_only("m-delivered", "taken into a running turn");
    scratch.settle(
        "m-delivered",
        "processed",
        &serde_json::json!({"delivery_state": "queued", "confirmed_at": 1_796_601_900.0,
                            "delivery_pane": "w1:p-lane-a"}),
    );
    let (code, document) = scratch.receipt("m-delivered");
    assert_eq!(code, Some(0), "{document}");
    assert_eq!(document["state"], "delivered", "{document}");
    assert_eq!(document["delivery_state"], "queued", "{document}");
    assert_eq!(document["pane"], "w1:p-lane-a", "{document}");

    // Filed failed after its text reached the pane: 76, do not resend.
    scratch.queue_only("m-reached", "pasted and then cut");
    scratch.settle(
        "m-reached",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "pane w1:p-lane-a agent-prompt outcome is unknown; prompt may have \
                               been submitted: cannot invoke Herdr: control command was cancelled",
            "reached_pane": "yes",
            "reached_pane_evidence": "Herdr confirmed the paste and a key after it in pane \
                                      w1:p-lane-a, and its composer no longer holds it",
            "delivery_pane": "w1:p-lane-a"}),
    );
    let (code, document) = scratch.receipt("m-reached");
    assert_eq!(code, Some(76), "{document}");
    assert_eq!(document["state"], "failed", "{document}");
    assert_eq!(document["reached_pane"], "yes", "{document}");
    assert!(
        document["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("no"),
        "a prompt that reached the pane is never resent: {document}"
    );

    // Filed failed and never reached the pane: 76, resending is safe.
    scratch.queue_only("m-missed", "cut before the paste landed");
    scratch.settle(
        "m-missed",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "cannot invoke Herdr: control command was cancelled",
            "reached_target": "proven_not",
            "reached_pane": "no",
            "reached_pane_evidence": "the paste into pane w1:p-lane-a was cut before Herdr \
                                      confirmed it, no key followed it, and its composer does \
                                      not hold the prompt"}),
    );
    let (code, document) = scratch.receipt("m-missed");
    assert_eq!(code, Some(76), "{document}");
    assert_eq!(document["reached_pane"], "no", "{document}");
    assert!(
        document["resend"]
            .as_str()
            .unwrap_or_default()
            .starts_with("yes"),
        "a prompt that never reached the pane may be resent: {document}"
    );

    // A legacy filing with only the binary `reached_pane: "no"` (G1): that
    // `no` also covered unproven cases, so the receipt reads unproven and
    // resends only through the same-id recheck.
    scratch.queue_only("m-legacy", "filed by the binary writers");
    scratch.settle(
        "m-legacy",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "cannot invoke Herdr: control command was cancelled",
            "reached_pane": "no",
            "reached_pane_evidence": "cut before Herdr confirmed it",
            "delivery_pane": "w1:p-lane-a"}),
    );
    let (code, document) = scratch.receipt("m-legacy");
    assert_eq!(code, Some(76), "{document}");
    assert_eq!(document["reached_pane"], "unproven", "{document}");
    assert_eq!(document["reached_target"], "unproven", "{document}");
    assert!(
        document["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("same id, which rechecks arrival"),
        "a legacy no never invites a bare resend: {document}"
    );

    // Set aside untyped: 65, with the reason.
    scratch.queue_only("m-expired", "expired before it was typed");
    scratch.settle(
        "m-expired",
        "cancelled",
        &serde_json::json!({"cancel_reason": "expired", "cancel_detail": "ttl passed"}),
    );
    let (code, document) = scratch.receipt("m-expired");
    assert_eq!(code, Some(65), "{document}");
    assert_eq!(document["state"], "cancelled", "{document}");
    assert_eq!(document["reason"], "expired", "{document}");

    // Never held: 1.
    let (code, document) = scratch.receipt("m-never");
    assert_eq!(code, Some(1), "{document}");
    assert_eq!(document["state"], "unknown", "{document}");
}

#[test]
fn enqueue_records_the_recipient_and_the_pending_receipt_names_the_deadline() {
    // #2874: the item records who it is for (agent + token marker, never the raw token)
    // and who sent it, at enqueue; the pending receipt names the deadline it ends at.
    let scratch = Scratch::new("stamps");
    scratch.queue_only("m-stamped", "a stamped prompt");
    let item: serde_json::Value = serde_json::from_slice(
        &fs::read(scratch.queue().join("inbox/m-stamped.json")).expect("queued item"),
    )
    .expect("item JSON");
    assert_eq!(item["recipient_agent"], "lane-a", "{item}");
    assert_eq!(item["sender_agent"], "sender", "{item}");
    let marker = item["recipient_token"].as_str().unwrap_or_default();
    assert!(marker.starts_with("sha256:"), "{marker}");
    assert_eq!(marker.len(), "sha256:".len() + 12, "{marker}");
    assert!(
        marker[7..].chars().all(|c| c.is_ascii_hexdigit()),
        "{marker}"
    );
    let raw_token = "00000000000000000000000000000002";
    assert!(!item.to_string().contains(raw_token), "{item}");
    let (code, document) = scratch.receipt("m-stamped");
    assert_eq!(code, Some(75), "{document}");
    assert_eq!(document["recipient_agent"], "lane-a", "{document}");
    assert_eq!(document["recipient_token"], marker, "{document}");
    assert_eq!(document["sender"], "sender", "{document}");
    let queued_at = item["queued_at"].as_f64().expect("queued_at");
    let deadline = document["deadline"].as_f64().expect("a deadline");
    assert!(
        (deadline - queued_at - 21_600.0).abs() < 2.0,
        "deadline is queued_at plus the bound: {document}"
    );
    assert!(!document.to_string().contains(raw_token), "{document}");
}

#[test]
fn status_message_prints_the_receipt_document_with_its_exit_status() {
    // #2874: `status NAME --message ID` is the same definite state as `receipt`.
    let scratch = Scratch::new("status-message");
    scratch.queue_only("m-status", "follow me");
    let output = scratch.agentctl(&["status", "lane-a", "--message", "m-status"]);
    assert_eq!(
        output.status.code(),
        Some(75),
        "{}",
        text_of(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
    assert_eq!(document["state"], "pending", "{document}");
    assert_eq!(document["message_id"], "m-status", "{document}");
    assert!(document["deadline"].is_number(), "{document}");
    assert!(
        document["recipient_token"]
            .as_str()
            .is_some_and(|marker| marker.starts_with("sha256:")),
        "{document}"
    );
}

#[test]
fn the_receipt_answers_from_the_archive_after_the_agent_is_stopped() {
    // #2874: stopping archives the agent; its prompts' receipts answer from the
    // archive record instead of "unknown agent".
    let scratch = Scratch::new("archived-receipt");
    scratch.queue_only("m-archived", "filed before the stop");
    scratch.settle(
        "m-archived",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "cannot invoke Herdr: control command was cancelled",
            "reached_target": "unproven", "reached_pane": "yes",
            "reached_pane_evidence": "its composer could not be read",
            "delivery_pane": "w1:p-lane-a"}),
    );
    let registry = scratch.root.join("registry");
    let archive = registry.join("archive/lane-a-00000000000000000000000000000002");
    fs::create_dir_all(registry.join("archive")).expect("archive directory");
    fs::rename(registry.join("agents/lane-a"), &archive).expect("archive the agent");
    let (code, document) = scratch.receipt("m-archived");
    assert_eq!(code, Some(76), "{document}");
    assert_eq!(document["state"], "failed", "{document}");
    assert_eq!(document["archived"], true, "{document}");
    assert_eq!(document["agent"], "lane-a", "{document}");
    assert_eq!(document["reached_pane"], "unproven", "{document}");
    // Owner 358: an archived recipient offers neither a cancel nor a
    // same-id recheck, since neither can run against an agent that no
    // longer exists, so the receipt says to inspect the record.
    assert!(
        document["resend"]
            .as_str()
            .unwrap_or_default()
            .contains("no cancel or same-id recheck can run against it"),
        "{document}"
    );
    assert!(
        document["recipient_token"]
            .as_str()
            .is_some_and(|marker| marker.starts_with("sha256:")),
        "{document}"
    );
}

#[test]
fn a_same_id_resend_answers_the_existing_state_and_types_nothing_new() {
    // #2874: reusing an ID never queues or types a second copy.
    let scratch = Scratch::new("same-id");
    // Pending: the resend answers pending; one copy queues.
    scratch.queue_only("m-same", "only once");
    let document = scratch.queue_only("m-same", "only once");
    assert_eq!(document["outcome"], "pending", "{document}");
    assert_eq!(
        document["pending"],
        serde_json::json!(["m-same"]),
        "{document}"
    );
    let inbox = scratch.queue().join("inbox");
    assert_eq!(fs::read_dir(&inbox).expect("inbox").count(), 1);
    // Delivered: the resend answers delivered.
    scratch.settle(
        "m-same",
        "processed",
        &serde_json::json!({"delivery_state": "queued", "confirmed_at": 1.0,
                            "delivery_pane": "w1:p-lane-a"}),
    );
    let document = scratch.queue_only("m-same", "only once");
    assert_eq!(document["outcome"], "delivered", "{document}");
    assert_eq!(
        document["delivered"],
        serde_json::json!(["m-same"]),
        "{document}"
    );
    // A draining send of the delivered id also answers delivered, exit 0.
    let sent = scratch.agentctl(&["send", "lane-a", "--message-id", "m-same", "only once"]);
    assert!(sent.status.success(), "{}", text_of(&sent.stderr));
}

#[test]
fn a_same_id_resend_of_a_failed_filing_requeues_only_on_proven_non_arrival() {
    // #2874: the recheck needs the target as it is now. This fixture's herdr answers
    // nothing, so non-arrival cannot be proved here and the filing stands, answered
    // with its state; the requeue on proof is covered where a pane can be read
    // (agent::tests::definite_state).
    let scratch = Scratch::new("same-id-failed");
    scratch.queue_only("m-no", "cut before it landed");
    scratch.settle(
        "m-no",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "cannot invoke Herdr: control command was cancelled",
            "reached_target": "proven_not", "reached_pane": "no",
            "reached_pane_evidence": "nothing was typed", "typing_began": true}),
    );
    let sent = scratch.agentctl(&[
        "send",
        "lane-a",
        "--queue-only",
        "--message-id",
        "m-no",
        "cut before it landed",
    ]);
    assert_eq!(sent.status.code(), Some(76), "{}", text_of(&sent.stderr));
    assert!(exists(&scratch.queue().join("failed/m-no.json")));
    assert!(!exists(&scratch.queue().join("inbox/m-no.json")));

    scratch.queue_only("m-yes", "pasted then cut");
    scratch.settle(
        "m-yes",
        "failed",
        &serde_json::json!({
            "possibly_submitted": true,
            "delivery_error": "cannot invoke Herdr: control command was cancelled",
            "reached_target": "proven", "reached_pane": "yes",
            "reached_pane_evidence": "Herdr confirmed the paste",
            "paste_written_at": 5.0, "typing_began": true}),
    );
    let sent = scratch.agentctl(&[
        "send",
        "lane-a",
        "--queue-only",
        "--message-id",
        "m-yes",
        "pasted then cut",
    ]);
    assert_eq!(sent.status.code(), Some(76), "{}", text_of(&sent.stderr));
    let document: serde_json::Value = serde_json::from_slice(&sent.stdout).expect("failure JSON");
    assert_eq!(document["outcome"], "possibly_submitted", "{document}");
    assert_eq!(document["still_queued"], false, "{document}");
    assert!(exists(&scratch.queue().join("failed/m-yes.json")));
    assert!(!exists(&scratch.queue().join("inbox/m-yes.json")));
}
