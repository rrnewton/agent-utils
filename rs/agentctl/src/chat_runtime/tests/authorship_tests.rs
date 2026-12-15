//! #3060 chat-authorship-events, runtime layer: each post goes
//! through its real capture, storage, admission, rename, or flush
//! caller, and the recording transport reads back the whole
//! [`PostContext`] that caller handed the choke point. The queued
//! sink bytes for one proved post are read back beside the sink
//! test in the parent module; caller-proof gathering, direct
//! service notices, publish, and trace are the service layer's.

use super::*;

/// One author object in the additive v1 shape, all four keys.
fn proved_author(kind: &str, origin: &str, agent: Option<&str>, generation: Option<&str>) -> Value {
    json!({
        "kind": kind,
        "origin": origin,
        "agent": agent,
        "generation": generation,
    })
}

fn unknown_author() -> Value {
    proved_author("unknown", "unknown", None, None)
}

/// The whole context, never the author alone: a fact beside it
/// stands only where the call site proved it.
fn assert_sent_context(
    context: &PostContext,
    author: Value,
    binding_id: Option<&str>,
    reply_ordinal: Option<u32>,
    replied_to: Option<&str>,
) {
    assert_eq!(context.author_value(), author);
    assert_eq!(context.binding_id(), binding_id);
    assert_eq!(context.reply_ordinal(), reply_ordinal);
    assert_eq!(context.replied_to_message_id(), replied_to);
}

/// The context of the one sent post whose body holds `needle`.
fn sent_context<'a>(transport: &'a FakeReplyTransport, needle: &str) -> &'a PostContext {
    let index = transport
        .submissions
        .iter()
        .position(|submission| submission.2.contains(needle))
        .unwrap_or_else(|| panic!("no post holding {needle:?}: {:?}", transport.submissions));
    &transport.contexts[index]
}

/// Rewrite a stored reply's JSON in place, as another build, a
/// future build, or damage left it.
fn rewrite_reply_json(
    state: &BridgeState,
    key: &str,
    change: impl FnOnce(&mut Map<String, Value>),
) {
    let path = state.reply_path(key, 1);
    let mut document: Value =
        serde_json::from_slice(&fs::read(&path).expect("reply record")).expect("JSON");
    change(document.as_object_mut().expect("record object"));
    write_document(&path, &document).expect("rewritten reply record");
}

fn uncertain_words() -> String {
    format!(
        "{UNCERTAIN_REPORT_PREFIX} coordinator: its delivery has been uncertain \
         for a while. Please send the request again."
    )
}

/// Publish the one stored reply of `key` through a fresh transport.
fn publish_stored(state: &BridgeState, key: &str) -> FakeReplyTransport {
    let mut transport = FakeReplyTransport::default();
    assert!(
        state
            .publish_one(key, &mut transport)
            .expect("sent")
            .is_some(),
        "the stored words still send"
    );
    assert_eq!(
        transport.submissions.len(),
        1,
        "{:?}",
        transport.submissions
    );
    transport
}

#[test]
fn a_captured_reply_names_the_configured_agent_without_a_generation() {
    // The agent whose source the scan chose, stored with the reply.
    // No generation: source and record token are not one snapshot.
    let (state, key, root) = state_with_reply("authorship-capture", "captured answer");
    let captured = proved_author("agent", "captured_reply", Some("coordinator"), None);
    assert_eq!(
        state.read_reply(&key, 1).expect("stored reply").author,
        Some(captured.clone()),
        "the stamp is stored at writing, not filled at send"
    );
    let transport = publish_stored(&state, &key);
    assert_sent_context(
        &transport.contexts[0],
        captured.clone(),
        None,
        Some(1),
        Some("spaces/example/messages/1"),
    );
    fs::remove_dir_all(root).expect("cleanup");

    // The whole-snapshot scan is the other capture entry, and it
    // stamps the same proof.
    let (state, key, nonce, root) = open_request("authorship-capture-snapshot");
    let capture = state
        .capture_snapshot(&reply_block(&format!("{nonce}_1"), "snapshot answer"))
        .expect("snapshot capture");
    assert_eq!(capture.replies, [(key.clone(), vec![1])]);
    let transport = publish_stored(&state, &key);
    assert_sent_context(
        &transport.contexts[0],
        captured,
        None,
        Some(1),
        Some("spaces/example/messages/one"),
    );
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_command_reply_names_its_proved_caller_and_a_duplicate_restamps_nothing() {
    // The bridge is configured for `coordinator`; the proved caller
    // is another agent, so the routed target fills no name.
    let (state, key, nonce, root) = open_request("authorship-command");
    let id = format!("{nonce}_1");
    let proved = PostContext::agent(
        AuthorOrigin::CommandReply,
        "other-lane",
        Some("sha256:0123456789ab"),
    );
    state
        .submit_reply_authored(&key, &id, "the caller's answer", &proved)
        .expect("store the command reply");
    // The same text from a second proved caller is the stored
    // reply: the first stored text, and its stamp, win.
    let duplicate = state
        .submit_reply_authored(
            &key,
            &id,
            "the caller's answer",
            &PostContext::agent(
                AuthorOrigin::CommandReply,
                "coordinator",
                Some("sha256:ffffffffffff"),
            ),
        )
        .expect("the duplicate stores nothing new");
    assert!(
        matches!(&duplicate, ReplyStoreOutcome::Stored(reply)
            if reply.ordinal == 1 && reply.already_stored),
        "{duplicate:?}"
    );
    let caller = proved_author(
        "agent",
        "command_reply",
        Some("other-lane"),
        Some("sha256:0123456789ab"),
    );
    assert_eq!(
        state.read_reply(&key, 1).expect("stored reply").author,
        Some(caller.clone())
    );
    let transport = publish_stored(&state, &key);
    assert_sent_context(
        &transport.contexts[0],
        caller,
        None,
        Some(1),
        Some("spaces/example/messages/one"),
    );
    fs::remove_dir_all(root).expect("cleanup");

    // An unproved caller keeps its proved path family, and a proved
    // owner terminal is the operator; neither names the target.
    for (name, context, author) in [
        (
            "authorship-command-unproved",
            PostContext::unproved(AuthorOrigin::CommandReply),
            proved_author("unknown", "command_reply", None, None),
        ),
        (
            "authorship-command-operator",
            PostContext::operator(AuthorOrigin::CommandReply),
            proved_author("operator", "command_reply", None, None),
        ),
    ] {
        let (state, key, nonce, root) = open_request(name);
        state
            .submit_reply_authored(&key, &format!("{nonce}_1"), "an answer", &context)
            .expect("store the command reply");
        let transport = publish_stored(&state, &key);
        assert_sent_context(
            &transport.contexts[0],
            author,
            None,
            Some(1),
            Some("spaces/example/messages/one"),
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[test]
fn an_agent_reply_with_no_or_a_bad_author_block_still_sends_unknown() {
    // Inside the bound: a lost, future, wrong-typed, or wrong-path
    // block refuses the stamp, never the words beside it. The
    // durable ordinal and request message still stand.
    for (name, block) in [
        ("authorship-reply-no-block", None),
        (
            "authorship-reply-future",
            Some(json!({"kind": "agent", "origin": "future_origin",
                        "agent": "coordinator", "generation": null})),
        ),
        (
            "authorship-reply-wrong-typed",
            Some(json!({"kind": "agent", "origin": "command_reply",
                        "agent": 7, "generation": null})),
        ),
        (
            "authorship-reply-wrong-path",
            Some(proved_author("bridge", "bang_answer", None, None)),
        ),
    ] {
        let (state, key, nonce, root) = open_request(name);
        state
            .submit_reply(&key, &format!("{nonce}_1"), "words that still send")
            .expect("store the reply");
        rewrite_reply_json(&state, &key, |record| match block {
            Some(block) => {
                record.insert("author".to_owned(), block);
            }
            None => {
                record.remove("author");
            }
        });
        let transport = publish_stored(&state, &key);
        assert!(
            transport.submissions[0].2.contains("words that still send"),
            "{name}: {}",
            transport.submissions[0].2
        );
        assert_sent_context(
            &transport.contexts[0],
            unknown_author(),
            None,
            Some(1),
            Some("spaces/example/messages/one"),
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[test]
fn legacy_fixed_text_is_unknown_and_a_typed_bridge_origin_beats_any_block() {
    // A record with no origin is unknown, even where its old fixed
    // text tags it as a bridge notice for display. Text never stamps.
    let (state, key, nonce, root) = open_request("authorship-reply-legacy");
    state
        .submit_reply(&key, &format!("{nonce}_1"), &uncertain_words())
        .expect("store the old report");
    strip_reply_origin(&state, &key, 1);
    let transport = publish_stored(&state, &key);
    assert!(
        transport.submissions[0].2.contains("could not confirm"),
        "{}",
        transport.submissions[0].2
    );
    assert_sent_context(
        &transport.contexts[0],
        unknown_author(),
        None,
        Some(1),
        Some("spaces/example/messages/one"),
    );
    fs::remove_dir_all(root).expect("cleanup");

    // The same words under a typed bridge origin need no block, and
    // that origin beats a block another writer left beside it.
    let (state, key, nonce, root) = open_request("authorship-reply-bridge");
    state
        .submit_reply_with_origin(
            &key,
            &format!("{nonce}_1"),
            &uncertain_words(),
            ReplyOrigin::BridgeUncertainReport,
        )
        .expect("store the typed report");
    assert_eq!(
        state.read_reply(&key, 1).expect("stored reply").author,
        None
    );
    rewrite_reply_json(&state, &key, |record| {
        record.insert(
            "author".to_owned(),
            proved_author("agent", "captured_reply", Some("coordinator"), None),
        );
    });
    let transport = publish_stored(&state, &key);
    assert_sent_context(
        &transport.contexts[0],
        proved_author("bridge", "stored_bridge_notice", None, None),
        None,
        Some(1),
        Some("spaces/example/messages/one"),
    );
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn bang_answers_carry_no_row_and_an_ack_and_end_carry_their_exact_row() {
    // Help and a no-row end are bang answers, through admission and
    // the create-only queue file each one stood in.
    let root = temporary("authorship-bang-answers");
    let state = BridgeState::initialize(&root, config()).unwrap();
    state
        .admit_batch(&bang_batch("!help", "users/owner"))
        .unwrap();
    state
        .admit_batch(&bang_batch_at(
            2,
            "bang2",
            "bang1",
            "!end",
            "users/owner",
            true,
        ))
        .unwrap();
    let mut transport = FakeReplyTransport::default();
    state.send_pending_bang_posts(&mut transport).unwrap();
    for needle in ["Owner commands", "not bound"] {
        assert_sent_context(
            sent_context(&transport, needle),
            proved_author("bridge", "bang_answer", None, None),
            None,
            None,
            None,
        );
    }
    fs::remove_dir_all(root).unwrap();

    // The ack names the new row and the end the ended row. They are
    // one row, and no other row's id stands in for it.
    let registry = bang_registry("authorship-bang-registry");
    let root = temporary("authorship-bang-binding");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_latency_profile(Some(registry.clone()), false);
    state
        .admit_batch(&bang_batch("!@worker hello worker", "users/owner"))
        .unwrap();
    let row = state.thread_bindings().unwrap()[0].clone();
    let row_id = binding_health::binding_id(&row);
    let mut other = row.clone();
    other.opened_at_millis += 1;
    assert_ne!(row_id, binding_health::binding_id(&other));
    let mut transport = FakeReplyTransport::default();
    state.send_pending_bang_posts(&mut transport).unwrap();
    assert_sent_context(
        sent_context(&transport, "Bound to worker"),
        proved_author("bridge", "binding_notice", None, None),
        Some(&row_id),
        None,
        None,
    );
    state
        .admit_batch(&bang_batch_at(
            2,
            "bang2",
            "bang1",
            "!end",
            "users/owner",
            true,
        ))
        .unwrap();
    assert_eq!(state.thread_bindings().unwrap()[0].state, "ended");
    let mut transport = FakeReplyTransport::default();
    state.send_pending_bang_posts(&mut transport).unwrap();
    assert_sent_context(
        sent_context(&transport, "Binding to worker ended"),
        proved_author("bridge", "binding_notice", None, None),
        Some(&row_id),
        None,
        None,
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn a_lost_pending_notice_regenerates_proved_and_a_python_file_standing_wins_unknown() {
    // One real rename, two queue states. Rust, Python, and legacy
    // pending sources hold the same three typed fields, so a lost
    // file (the Python crash or corruption case) regenerates with that
    // origin and its row id. A file already standing wins, because
    // the queue is create-only: the four keys a Python rename
    // writes carry no author, and read unknown in plain terms.
    for standing in [false, true] {
        let root = temporary(if standing {
            "authorship-pending-python"
        } else {
            "authorship-pending-lost"
        });
        let state = BridgeState::initialize(&root, config()).unwrap();
        let row = seeded_binding("worker", "t-w", "rename1", 1_000, None);
        state
            .save_thread_bindings(std::slice::from_ref(&row))
            .unwrap();
        state
            .apply_rename_bindings(
                &["t-w".to_owned()],
                "worker",
                "reviewer",
                RenameBindingsAction::Move,
                "journal-authorship",
                Some(&[RenameBindingTarget::of(&row)]),
            )
            .unwrap();
        let row = state.thread_bindings().unwrap()[0].clone();
        let row_id = binding_health::binding_id(&row);
        let pending = row.pending_notice.clone().expect("the notice owed");
        let path = state.bang_post_path(&pending.operation_id);
        if standing {
            write_document(
                &path,
                &json!({
                    "operation_id": pending.operation_id,
                    "channel_id": row.channel_id,
                    "thread_id": row.thread_id,
                    "body": pending.body,
                }),
            )
            .unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        let mut transport = FakeReplyTransport::default();
        assert_eq!(state.send_pending_bang_posts(&mut transport).unwrap(), 1);
        assert!(
            transport.submissions[0]
                .2
                .contains("worker was renamed to reviewer"),
            "{}",
            transport.submissions[0].2
        );
        if standing {
            assert_sent_context(&transport.contexts[0], unknown_author(), None, None, None);
        } else {
            assert_sent_context(
                &transport.contexts[0],
                proved_author("bridge", "binding_notice", None, None),
                Some(&row_id),
                None,
                None,
            );
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_lost_replaced_notice_regenerates_as_a_binding_notice_for_the_ended_row() {
    let registry = bang_registry("authorship-replaced-registry");
    let root = temporary("authorship-replaced");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_latency_profile(Some(registry.clone()), false);
    state
        .admit_batch(&bang_batch("!@worker hello", "users/owner"))
        .unwrap();
    state
        .admit_batch(&bang_batch_at(
            2,
            "bang2",
            "bang2",
            "!@worker again",
            "users/owner",
            false,
        ))
        .unwrap();
    let ended = state
        .thread_bindings()
        .unwrap()
        .into_iter()
        .find(|row| row.thread_id.ends_with("bang1"))
        .expect("the ended row");
    assert_eq!(ended.ended_reason.as_deref(), Some("replaced"));
    let row_id = binding_health::binding_id(&ended);
    // Every queued file is lost. Only the replaced notice has a
    // durable source to regenerate from; the acks do not return.
    for entry in fs::read_dir(root.join("bang-posts")).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    let mut transport = FakeReplyTransport::default();
    assert_eq!(state.send_pending_bang_posts(&mut transport).unwrap(), 1);
    assert!(
        transport.submissions[0]
            .2
            .contains("ended because a new thread was started"),
        "{}",
        transport.submissions[0].2
    );
    assert_sent_context(
        &transport.contexts[0],
        proved_author("bridge", "binding_notice", None, None),
        Some(&row_id),
        None,
        None,
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn an_open_thread_root_names_the_caller_never_the_target_or_a_row() {
    // The root posts before the row stands, so it carries no
    // binding id even where the caller is proved.
    let registry = bang_registry("authorship-open-registry");
    let root = temporary("authorship-open");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_latency_profile(Some(registry.clone()), false);
    let mut transport = FakeReplyTransport::default();
    state
        .open_bound_thread(
            "spaces/example",
            "worker",
            "t-w",
            "users/owner",
            "please check the gate",
            "00000000-0000-4000-8000-000000000306",
            &[],
            &OpenBindPolicy {
                allow_existing: false,
                opened_by: Some("agent:other-lane".to_owned()),
                context: PostContext::agent(
                    AuthorOrigin::OpenThreadRoot,
                    "other-lane",
                    Some("sha256:0123456789ab"),
                ),
            },
            &mut transport,
        )
        .unwrap();
    assert_eq!(transport.submissions.len(), 1);
    assert_sent_context(
        &transport.contexts[0],
        proved_author(
            "agent",
            "open_thread_root",
            Some("other-lane"),
            Some("sha256:0123456789ab"),
        ),
        None,
        None,
        None,
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn a_durable_author_block_is_lenient_only_inside_the_record_bound() {
    // Inside the 64 KiB record bound, an oversized author block
    // refuses only the stamp and the words still send; a malformed
    // generation marker drops only the marker. Past the bound the
    // record itself is unreadable, as the guide now states: the
    // lenient decode runs after the file bound and strict parse,
    // so duplicate top-level fields and deep nesting are the
    // parser's refusal too, never a stamp.
    let (state, key, nonce, root) = open_request("authorship-durable-bound");
    state
        .submit_reply(&key, &format!("{nonce}_1"), "words inside the bound")
        .expect("store the reply");
    rewrite_reply_json(&state, &key, |record| {
        record.insert(
            "author".to_owned(),
            json!({"kind": "agent", "origin": "command_reply", "agent": "Lane_A",
                   "generation": null, "pad": "x".repeat(2000)}),
        );
    });
    assert_eq!(
        state.read_reply(&key, 1).expect("inside the bound").author,
        None
    );
    rewrite_reply_json(&state, &key, |record| {
        record.insert(
            "author".to_owned(),
            json!({"kind": "agent", "origin": "command_reply", "agent": "Lane_A",
                   "generation": "not-a-marker"}),
        );
    });
    assert_eq!(
        state.read_reply(&key, 1).expect("bad marker only").author,
        Some(proved_author(
            "agent",
            "command_reply",
            Some("Lane_A"),
            None
        ))
    );
    let transport = publish_stored(&state, &key);
    assert_sent_context(
        &transport.contexts[0],
        proved_author("agent", "command_reply", Some("Lane_A"), None),
        None,
        Some(1),
        Some("spaces/example/messages/one"),
    );
    rewrite_reply_json(&state, &key, |record| {
        record.insert(
            "author".to_owned(),
            json!({"kind": "agent", "origin": "command_reply", "agent": "Lane_A",
                   "generation": null, "pad": "x".repeat(70_000)}),
        );
    });
    assert!(state.read_reply(&key, 1).is_err(), "past the record bound");
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_legacy_backfill_retry_is_the_accepted_bridge_seam() {
    // Accepted, not proof: unknown on the pass that backfills the
    // typed origin, bridge on a later pass. No agent is claimed.
    let (state, key, nonce, root) = open_request("authorship-legacy-retry");
    state
        .submit_reply(&key, &format!("{nonce}_1"), &uncertain_words())
        .expect("store the old report");
    strip_reply_origin(&state, &key, 1);
    let mut transport = FakeReplyTransport {
        fail_once: true,
        ..FakeReplyTransport::default()
    };
    let _ = state.publish_one(&key, &mut transport);
    assert_eq!(transport.contexts.len(), 1, "{:?}", transport.submissions);
    assert_eq!(transport.contexts[0].author_value(), unknown_author());
    assert!(
        state
            .publish_one(&key, &mut transport)
            .expect("retry")
            .is_some(),
        "the retry sends"
    );
    assert_eq!(
        transport.contexts.last().expect("a retry").author_value(),
        proved_author("bridge", "stored_bridge_notice", None, None)
    );
    fs::remove_dir_all(root).expect("cleanup");
}
