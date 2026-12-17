//! `!nobots` anywhere in a message keeps it from the bots (#3171
//! chat-nobots-token).
//!
//! These drive the bridge's one admission, which is where a live batch, a
//! provider's rescan and a gap's backfill all arrive, and where a bound
//! thread would otherwise route a message to its agent. The bundled
//! providers have their own tests for the earlier drop they need, since a
//! rejection they build carries no text for admission to judge.

use super::*;

/// One batch of `(message, thread, text, sender, thread reply)` in the
/// owner channel.
fn nobots_batch(
    sequence: u64,
    id: &str,
    messages: &[(&str, &str, &str, &str, bool)],
) -> DeliveryBatch {
    let events = messages
        .iter()
        .map(|(message, thread, text, sender, reply)| {
            CommittableEvent::message_created(
                InboundMessage::new(
                    ChannelId::new("spaces/example").expect("channel"),
                    MessageId::new(format!("spaces/example/messages/{message}")).expect("message"),
                    ThreadId::new(format!("spaces/example/threads/{thread}")).expect("thread"),
                    SenderId::new(*sender).expect("sender"),
                    *text,
                    "2026-09-21T12:00:00Z",
                    *reply,
                )
                .expect("normalized message"),
            )
        })
        .collect();
    DeliveryBatch::new(
        EventSequence::new(sequence).expect("sequence"),
        ProviderCursor::new(format!("cursor-{id}")).expect("cursor"),
        DeliveryId::new(format!("delivery-{id}")).expect("delivery"),
        events,
    )
    .expect("nobots delivery")
}

/// Silence, in full. A request is what carries an acknowledgement, so the
/// request and reaction halves are separate records here and both have to
/// stay empty.
fn assert_silent(admission: &BatchAdmission) {
    assert!(admission.new_request_keys.is_empty(), "{admission:?}");
    assert!(admission.bang_posts.is_empty(), "{admission:?}");
    assert!(admission.new_bindings.is_empty(), "{admission:?}");
    assert!(admission.relay_dispatches.is_empty(), "{admission:?}");
    assert!(admission.rejection_saves.saved.is_empty(), "{admission:?}");
    assert!(admission.rejection_saves.errors.is_empty(), "{admission:?}");
    assert_eq!(admission.rejection_saves.dropped, 0, "{admission:?}");
}

#[test]
fn nobots_anywhere_is_silent_whoever_sent_it_and_the_rest_delivers() {
    let root = temporary("nobots-live");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_ignored_text_prefixes(vec!["[bridge]".to_owned()])
        .unwrap();
    state
        .grant_senders(
            &["users/grantee".to_owned()],
            std::time::Duration::from_secs(3600),
            None,
        )
        .unwrap();
    // Every one of these has a voice without the token. The owner's become
    // requests or bang answers, the stranger earns a rejection reaction,
    // and so does the operator's ignored prefix.
    let tagged = nobots_batch(
        1,
        "nobots1",
        &[
            (
                "m1",
                "one",
                "humans only !nobots please",
                "users/owner",
                false,
            ),
            ("m2", "two", "!nobots humans only", "users/owner", false),
            ("m3", "three", "humans only !nobots.", "users/owner", false),
            (
                "m4",
                "four",
                "not for the bots !nobots",
                "users/guest",
                false,
            ),
            ("m5", "five", "grantee here !nobots", "users/grantee", false),
            ("m6", "six", "[bridge] !nobots", "users/owner", false),
            ("m7", "seven", "!help !nobots", "users/owner", false),
            ("m8", "eight", "!who !nobots", "users/grantee", false),
        ],
    );
    let admission = state.admit_batch(&tagged).unwrap();
    assert_silent(&admission);
    assert_eq!(state.cursor().unwrap().as_deref(), Some("cursor-nobots1"));
    // The messages still stand in the replay boundary, as ignored text
    // does, so the cursor commits and an identical replay verifies.
    assert_eq!(state.read_checkpoint().unwrap().boundary_messages.len(), 8);
    assert!(state.request_keys().unwrap().is_empty());
    assert!(state.pending_ack_keys().unwrap().is_empty());
    assert!(state.pending_work_keys().unwrap().is_empty());
    assert!(stored_bang_posts(&root).is_empty());
    assert_silent(&state.admit_batch(&tagged).unwrap());

    // A longer word isn't the token, and ordinary work still arrives with
    // its acknowledgement. The substring sits mid-message on purpose: a
    // leading `!nobotsx` is an unrecognised bang command, as any other is.
    let admission = state
        .admit_batch(&nobots_batch(
            2,
            "nobots2",
            &[
                ("m9", "nine", "this !nobotsx delivers", "users/owner", false),
                ("m10", "ten", "run the tests", "users/owner", false),
            ],
        ))
        .unwrap();
    assert_eq!(admission.new_request_keys.len(), 2, "{admission:?}");
    assert_eq!(state.pending_ack_keys().unwrap().len(), 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nobots_opens_no_bound_thread_and_silences_the_one_that_stands() {
    let registry = bang_registry("nobots-bound-registry");
    let root = temporary("nobots-bound");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_latency_profile(Some(registry.clone()), false);

    // The opener itself: no binding, no acknowledgement post, no request.
    let admission = state
        .admit_batch(&nobots_batch(
            1,
            "bound1",
            &[(
                "open1",
                "bang1",
                "!@worker secret !nobots",
                "users/owner",
                false,
            )],
        ))
        .unwrap();
    assert_silent(&admission);
    assert!(state.thread_bindings().unwrap().is_empty());

    let opened = state
        .admit_batch(&nobots_batch(
            2,
            "bound2",
            &[(
                "open2",
                "bang1",
                "!@worker hello worker",
                "users/owner",
                false,
            )],
        ))
        .unwrap();
    assert_eq!(opened.new_request_keys.len(), 1, "{opened:?}");
    assert_eq!(opened.new_bindings.len(), 1, "{opened:?}");
    let posts_before = stored_bang_posts(&root);

    // Inside the bound thread, an ordinary message and a command alike.
    let admission = state
        .admit_batch(&nobots_batch(
            3,
            "bound3",
            &[
                (
                    "in1",
                    "bang1",
                    "just between us !nobots",
                    "users/owner",
                    true,
                ),
                ("in2", "bang1", "!who !nobots", "users/owner", true),
            ],
        ))
        .unwrap();
    assert_silent(&admission);
    assert_eq!(stored_bang_posts(&root), posts_before);
    assert_eq!(state.request_keys().unwrap().len(), 1);
    let bindings = state.thread_bindings().unwrap();
    assert_eq!(bindings.len(), 1);
    assert!(bindings[0].is_active(), "the thread is still bound");

    // The next ordinary message still goes to the bound agent.
    let admission = state
        .admit_batch(&nobots_batch(
            4,
            "bound4",
            &[("in3", "bang1", "for worker", "users/owner", true)],
        ))
        .unwrap();
    assert_eq!(admission.new_request_keys.len(), 1, "{admission:?}");
    let record = state.read_request(&admission.new_request_keys[0]).unwrap();
    assert_eq!(record.target_agent.as_deref(), Some("worker"));
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn nobots_survives_a_rescan_note_and_a_second_offer() {
    // The live shape of a rescued message: the caption the person wrote,
    // then the note the Slack plugin appends. The plugin drops this one
    // before it queues it, and admission has to drop it as well, because a
    // rescue an older plugin left pending is offered again without another
    // look at its text, and an unbundled provider may not check at all.
    let root = temporary("nobots-rescan");
    let state = BridgeState::initialize(&root, config()).unwrap();
    let note = "\n\n[agentctl] This message reached the bridge through the periodic rescan; \
                the live event stream did not carry it.\nThis message has 1 attached file: \
                F0AAAAAAAA1.";
    let tagged = format!("the photo is for the humans !nobots{note}");
    let admission = state
        .admit_batch(&nobots_batch(
            1,
            "rescan1",
            &[("photo", "one", &tagged, "users/owner", false)],
        ))
        .unwrap();
    assert_silent(&admission);
    assert!(state.request_keys().unwrap().is_empty());

    // The same provider message in a later batch, as a restart offers an
    // unacknowledged rescue again. No request stands for admission to
    // dedupe against, so the token is the only thing that stops it.
    let admission = state
        .admit_batch(&nobots_batch(
            2,
            "rescan2",
            &[("photo", "one", &tagged, "users/owner", false)],
        ))
        .unwrap();
    assert_silent(&admission);
    assert!(state.request_keys().unwrap().is_empty());

    let ordinary = format!("the photo the stream missed{note}");
    let admission = state
        .admit_batch(&nobots_batch(
            3,
            "rescan3",
            &[("other", "two", &ordinary, "users/owner", false)],
        ))
        .unwrap();
    assert_eq!(admission.new_request_keys.len(), 1, "{admission:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nobots_drops_with_outbound_off_too() {
    // With no way to answer, bang text falls through to ordinary admission.
    // The token can't fall through with it.
    let root = temporary("nobots-inbound-only");
    let mut configuration = config();
    configuration.outbound_enabled = false;
    configuration.ack_reaction = ReactionSetting::Disabled;
    let state = BridgeState::initialize(&root, configuration).unwrap();
    let admission = state
        .admit_batch(&nobots_batch(
            1,
            "inbound1",
            &[
                ("m1", "one", "!help !nobots", "users/owner", false),
                ("m2", "two", "humans only !nobots", "users/owner", false),
            ],
        ))
        .unwrap();
    assert_silent(&admission);
    let admission = state
        .admit_batch(&nobots_batch(
            2,
            "inbound2",
            &[("m3", "three", "run the tests", "users/owner", false)],
        ))
        .unwrap();
    assert_eq!(admission.new_request_keys.len(), 1, "{admission:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_listed_relay_peer_still_delivers_its_envelope() {
    // The one exemption. A peer's post is another team's signed mail, and
    // the token in it is prose; anyone else in that channel gets silence
    // rather than a reaction or a quarantine alarm.
    let script_root = temporary("nobots-relay-command");
    fs::create_dir_all(&script_root).expect("script root");
    let record = script_root.join("record.txt");
    let script = format!(
        "cat >> {}\nprintf '{{\"outcome\":\"accepted\"}}\\n'\\n",
        record.display()
    );
    let script_path = script_root.join("relay.sh");
    fs::write(&script_path, script).expect("relay script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o600))
            .expect("script permissions");
    }
    let mut configuration = config();
    configuration.channel_ids = vec!["spaces/example".to_owned(), "relay/channel".to_owned()];
    configuration.relay_channels = vec![RelayChannelConfig {
        unknown: Default::default(),
        channel: "relay/channel".to_owned(),
        peer_senders: BTreeMap::from([("bots/peer".to_owned(), "sim@host-b".to_owned())]),
        command: shell_script_command(&script_path),
    }];
    let root = temporary("nobots-relay");
    let state = BridgeState::initialize(&root, configuration).expect("initialize state");
    let batch = |sequence: u64, sender: &str, text: &str| {
        DeliveryBatch::new(
            EventSequence::new(sequence).expect("sequence"),
            ProviderCursor::new(format!("cursor-relay-{sequence}")).expect("cursor"),
            DeliveryId::new(format!("delivery-relay-{sequence}")).expect("delivery"),
            vec![CommittableEvent::message_created(
                InboundMessage::new(
                    ChannelId::new("relay/channel").expect("channel"),
                    MessageId::new(format!("relay/channel/messages/{sequence}")).expect("message"),
                    ThreadId::new(format!("relay/channel/threads/{sequence}")).expect("thread"),
                    SenderId::new(sender).expect("sender"),
                    text,
                    "2026-09-21T12:00:00Z",
                    false,
                )
                .expect("normalized message"),
            )],
        )
        .expect("delivery")
    };

    let admission = state
        .admit_batch(&batch(
            1,
            "bots/peer",
            "relay envelope quoting !nobots as prose",
        ))
        .expect("peer envelope");
    assert_eq!(admission.relay_dispatches.len(), 1, "{admission:?}");
    assert_eq!(admission.relay_dispatches[0].outcome, "accepted");

    for (sequence, sender, text) in [
        (2, "users/owner", "owner in the relay channel !nobots"),
        (3, "users/guest", "stranger in the relay channel !nobots"),
    ] {
        assert_silent(&state.admit_batch(&batch(sequence, sender, text)).unwrap());
    }
    // Untagged, the owner in a relay channel still sees the rejection, so
    // the silence above is the token's doing and not a blanket skip.
    let admission = state
        .admit_batch(&batch(4, "users/owner", "owner in the relay channel"))
        .unwrap();
    assert_eq!(admission.rejection_saves.saved.len(), 1, "{admission:?}");
    let recorded = fs::read_to_string(&record).expect("command record");
    assert!(recorded.contains("relay envelope quoting"), "{recorded}");
    assert!(!recorded.contains("stranger"), "{recorded}");
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(script_root).unwrap();
}

#[test]
fn opening_a_thread_refuses_tagged_text_before_it_posts() {
    // The local path a coordinator uses for the owner's plain words. It's
    // the one road to a request with no provider event on it.
    let registry = bang_registry("nobots-open-registry");
    let root = temporary("nobots-open");
    let state = BridgeState::initialize(&root, config())
        .unwrap()
        .with_latency_profile(Some(registry.clone()), false);
    let snapshot = bang::snapshot(&registry);
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.name == "worker")
        .expect("worker registered");
    let mut transport = FakeReplyTransport::default();
    let error = state
        .open_bound_thread(
            "spaces/example",
            &agent.name,
            &agent.token,
            "users/owner",
            "please check the gate !nobots",
            "00000000-0000-4000-8000-000000000001",
            &[],
            &OpenBindPolicy {
                allow_existing: false,
                opened_by: Some("agent:coordinator".to_owned()),
                context: PostContext::unproved(AuthorOrigin::OpenThreadRoot),
            },
            &mut transport,
        )
        .expect_err("tagged text opens nothing");
    assert!(error.to_string().contains("!nobots"), "{error}");
    assert!(transport.submissions.is_empty(), "nothing was posted");
    assert!(state.thread_bindings().unwrap().is_empty());
    assert!(state.request_keys().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}
