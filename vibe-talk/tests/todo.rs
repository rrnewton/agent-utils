//! `#50 todo-view`: the messages the owner has not dealt with, and the two acts that change that.
//!
//! Every test here is about the OVERLAY — the state Discord does not hold and this server
//! authors. `#61 unread-status` settled that it is ours: no sync-in, no sync-back, single-tenant.
//! So there is nothing upstream to reconcile against, and what these tests are actually asserting
//! is that a declaration made here is the one the reader gets back, exactly, including when it is
//! undone.
//!
//! What is deliberately NOT here: a message leaving the list because it was REPLIED to. That is
//! derived state and it needs a reply reference on `model::Message`, which is a wire-format change
//! touching every struct literal that builds one. It is a separate change and a separate issue.
//! The filtered listing that read these marks (`ops::todo`) went in #1473
//! remove-server-todo-endpoint; `left` below recomputes it from the reads that stay.

use std::sync::Arc;

use vibe_talk::auth::Scope;
use vibe_talk::model::{ChannelId, MessageId};
use vibe_talk::ops;
use vibe_talk::state::AppState;
use vibe_talk::store::fake::FakeStore;
use vibe_talk::store::{Retention, StateStore as _};
use vibe_talk::testing::{self, READ_CHANNEL};

struct Server {
    state: AppState,
    store: Arc<FakeStore>,
    channel: ChannelId,
    ids: Vec<MessageId>,
}

impl Server {
    /// A channel with `count` messages in it, oldest first, plus the store behind it.
    fn with(count: usize) -> Self {
        Self::with_retention(count, Retention::default())
    }

    fn with_retention(count: usize, retention: Retention) -> Self {
        let store = Arc::new(FakeStore::with_retention(retention));
        let (state, discord) = testing::state_with(store.clone());
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let ids = (0..count)
            .map(|n| discord.seed(&channel, "codex-eng", &format!("message {n}")))
            .collect();
        Self {
            state,
            store,
            channel,
            ids,
        }
    }

    /// What still wants attention: the window minus its dismissals, from the reads that stay.
    async fn left(&self) -> Vec<String> {
        let window = ops::messages(&self.state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("reads");
        let dismissed = ops::dismissed_within(
            &self.state,
            Scope::Read,
            &window.channel.id,
            &window.messages,
            None,
        )
        .await
        .expect("reads");
        window
            .messages
            .iter()
            .filter(|m| !dismissed.contains(&m.id))
            .map(|m| m.id.0.clone())
            .collect()
    }

    fn id(&self, n: usize) -> MessageId {
        self.ids[n].clone()
    }
}

#[tokio::test]
async fn everything_is_wanting_attention_until_somebody_says_otherwise() {
    // The floor. A filter that started empty would look like it worked and would show nothing.
    let server = Server::with(4);
    assert_eq!(server.left().await.len(), 4);
}

#[tokio::test]
async fn dismissing_one_message_removes_exactly_that_one() {
    let server = Server::with(4);
    let change = ops::dismiss(&server.state, READ_CHANNEL, &[server.id(2)])
        .await
        .expect("dismisses");
    assert_eq!(change.messages, vec![server.id(2)]);

    let left = server.left().await;
    assert_eq!(
        left,
        vec![
            server.ids[0].0.clone(),
            server.ids[1].0.clone(),
            server.ids[3].0.clone()
        ],
        "a dismissal took the wrong messages out of the list"
    );
}

#[tokio::test]
async fn undo_puts_back_exactly_what_was_taken_and_nothing_else() {
    // Archiving is easy to do by accident on a moving list, and a gesture with no way back is one
    // people learn to approach cautiously — which defeats the point of a fast list.
    let server = Server::with(4);
    ops::dismiss(&server.state, READ_CHANNEL, &[server.id(1), server.id(2)])
        .await
        .expect("dismisses");
    assert_eq!(server.left().await.len(), 2);

    let change = ops::restore(&server.state, READ_CHANNEL, &[server.id(2)])
        .await
        .expect("restores");
    assert_eq!(change.messages, vec![server.id(2)]);
    assert_eq!(
        server.left().await,
        vec![
            server.ids[0].0.clone(),
            server.ids[2].0.clone(),
            server.ids[3].0.clone()
        ],
        "undo restored the wrong message, or restored more than one"
    );
    // The other dismissal is untouched: an undo of one act must not undo the act before it.
    assert!(
        !server.left().await.contains(&server.ids[1].0),
        "undoing one dismissal resurrected another"
    );
}

#[tokio::test]
async fn bankruptcy_clears_everything_through_the_boundary_and_nothing_after_it() {
    // Tested AT the boundary, because "before" is exactly the word that hides an off-by-one: the
    // row the reader pressed is part of what they are giving up on, and a version that excluded it
    // would leave one message behind on every single use, which reads as the feature not working.
    let server = Server::with(5);
    let change = ops::declare_bankruptcy(
        &server.state,
        Scope::Write,
        READ_CHANNEL,
        &server.id(2),
        None,
    )
    .await
    .expect("declares");

    assert_eq!(
        change.messages,
        vec![server.id(0), server.id(1), server.id(2)],
        "the boundary message itself must be cleared, and nothing past it"
    );
    assert_eq!(
        server.left().await,
        vec![server.ids[3].0.clone(), server.ids[4].0.clone()],
        "bankruptcy cleared the wrong side of the boundary"
    );
}

#[tokio::test]
async fn bankruptcy_at_the_newest_message_clears_the_whole_backlog_and_undo_brings_it_all_back() {
    // The other edge, and the ordinary use: the reader gives up on everything they can see.
    let server = Server::with(5);
    let change = ops::declare_bankruptcy(
        &server.state,
        Scope::Write,
        READ_CHANNEL,
        &server.id(4),
        None,
    )
    .await
    .expect("declares");
    assert_eq!(change.messages.len(), 5);
    assert!(server.left().await.is_empty());

    // Bulk AND destructive, so the undo has to be exact rather than approximate.
    ops::restore(&server.state, READ_CHANNEL, &change.messages)
        .await
        .expect("restores");
    assert_eq!(server.left().await.len(), 5, "the undo lost messages");
}

#[tokio::test]
async fn bankruptcy_clears_only_the_window_the_reader_actually_read() {
    // THE worst failure this view has: clearing work the owner never saw. A paging client reads
    // A three-row page: the reader gives up on the three rows in front of them, and the boundary
    // they name is the newest of those three. Resolved against the DEFAULT window, that same
    // boundary means "everything through the newest message in the channel" — ten here, fifty in
    // the shipped configuration — and the rows above it are marked dealt with without ever having
    // been on screen. The undo would recover them, but only for a reader who noticed.
    let server = Server::with(10);
    let read = ops::messages(&server.state, Scope::Read, READ_CHANNEL, Some(3))
        .await
        .expect("reads");
    assert_eq!(read.messages.len(), 3, "the narrowed read is the premise");

    let change = ops::declare_bankruptcy(
        &server.state,
        Scope::Write,
        READ_CHANNEL,
        &server.id(9),
        Some(3),
    )
    .await
    .expect("declares");
    assert_eq!(
        change.messages,
        vec![server.id(7), server.id(8), server.id(9)],
        "bankruptcy cleared outside the window it was read with: {:?}",
        change.messages
    );
    assert_eq!(
        server.left().await.len(),
        7,
        "the seven messages above the reader's page were cleared unseen"
    );

    // ...and a boundary the caller could not have displayed is a refusal rather than a silent
    // widening: naming the oldest message of the channel from a three-message page is either a bug
    // in the caller or an attempt to clear what it never showed.
    assert_eq!(
        ops::declare_bankruptcy(
            &server.state,
            Scope::Write,
            READ_CHANNEL,
            &server.id(0),
            Some(3)
        )
        .await
        .expect_err("must refuse")
        .code(),
        "unknown_message"
    );

    // THE CONTROL: the same boundary with the same window the default read uses clears the lot, so
    // the assertion above is about the LIMIT and not about a bankruptcy that stopped working.
    let change = ops::declare_bankruptcy(
        &server.state,
        Scope::Write,
        READ_CHANNEL,
        &server.id(6),
        None,
    )
    .await
    .expect("declares");
    assert_eq!(change.messages.len(), 7);
    assert!(server.left().await.is_empty());
}

#[tokio::test]
async fn bankruptcy_reports_only_what_it_really_cleared_so_the_undo_cannot_resurrect_older_work() {
    // THE trap in a bulk undo. The reader dealt with one message an hour ago and then declared
    // bankruptcy through a later one. If the bankruptcy claimed the earlier message too, undoing
    // it would put back something the reader cleared deliberately and never asked to see again —
    // and nothing on the screen would explain where it came from.
    let server = Server::with(5);
    ops::dismiss(&server.state, READ_CHANNEL, &[server.id(1)])
        .await
        .expect("dismisses");

    let change = ops::declare_bankruptcy(
        &server.state,
        Scope::Write,
        READ_CHANNEL,
        &server.id(3),
        None,
    )
    .await
    .expect("declares");
    assert_eq!(
        change.messages,
        vec![server.id(0), server.id(2), server.id(3)],
        "bankruptcy claimed a message it did not change: {:?}",
        change.messages
    );

    ops::restore(&server.state, READ_CHANNEL, &change.messages)
        .await
        .expect("restores");
    assert!(
        !server.left().await.contains(&server.ids[1].0),
        "undoing the bankruptcy resurrected a message dismissed before it"
    );
    assert_eq!(server.left().await.len(), 4);
}

#[tokio::test]
async fn dismissing_the_same_message_twice_is_not_an_error_and_changes_nothing() {
    // A control the reader cannot see the result of gets tapped twice. The second tap must be a
    // no-op, or one undo would leave the message dealt with.
    let server = Server::with(3);
    ops::dismiss(&server.state, READ_CHANNEL, &[server.id(0)])
        .await
        .expect("dismisses");
    ops::dismiss(&server.state, READ_CHANNEL, &[server.id(0)])
        .await
        .expect("dismisses again");
    assert_eq!(server.left().await.len(), 2);

    ops::restore(&server.state, READ_CHANNEL, &[server.id(0)])
        .await
        .expect("restores");
    assert_eq!(
        server.left().await.len(),
        3,
        "one undo did not undo a doubled dismissal"
    );
}

#[tokio::test]
async fn an_unknown_channel_and_an_unbounded_batch_cannot_grow_the_store() {
    // Explicit dismissals are intentionally local and do not re-read the provider. The channel
    // allowlist and the batch ceiling are therefore the two synchronous bounds. The ceiling is a
    // thousand ids (`#240 reading-bookmark`), so a long "Done through here" is one request.
    let server = Server::with(2);
    assert_eq!(
        ops::dismiss(
            &server.state,
            "999999",
            &[MessageId("1000000000000000001".to_owned())]
        )
        .await
        .expect_err("must refuse")
        .code(),
        "unknown_channel"
    );
    assert_eq!(ops::MAX_DISMISS_BATCH, 1_000);
    let too_many = (0..=ops::MAX_DISMISS_BATCH)
        .map(|n| MessageId(format!("1000000000001{n:06}")))
        .collect::<Vec<_>>();
    assert_eq!(
        ops::dismiss(&server.state, READ_CHANNEL, &too_many)
            .await
            .expect_err("must refuse")
            .code(),
        "invalid_range"
    );
    assert_eq!(
        ops::restore(&server.state, READ_CHANNEL, &too_many)
            .await
            .expect_err("an undo is bounded the same way")
            .code(),
        "invalid_range"
    );
    assert_eq!(
        ops::declare_bankruptcy(
            &server.state,
            Scope::Write,
            READ_CHANNEL,
            &MessageId("1000000000000009999".to_owned()),
            None
        )
        .await
        .expect_err("must refuse")
        .code(),
        "unknown_message"
    );
    assert!(
        server
            .store
            .dismissals(&server.channel)
            .await
            .expect("reads")
            .is_empty(),
        "a refused request wrote to the store anyway"
    );
}

#[tokio::test]
async fn a_thousand_ids_are_one_dismissal_and_one_undo() {
    // `#240 reading-bookmark`. "Done through here" over a long backlog used to go out in batches of
    // 99, each its own transaction and its own pass of the retention prune. A thousand is the
    // ceiling, and it is accepted whole, counted exactly, and undone whole.
    let server = Server::with(2);
    let many = (0..ops::MAX_DISMISS_BATCH)
        .map(|n| MessageId(format!("1000000000002{n:06}")))
        .collect::<Vec<_>>();
    let change = ops::dismiss(&server.state, READ_CHANNEL, &many)
        .await
        .expect("a full batch is one request");
    assert_eq!(change.messages.len(), ops::MAX_DISMISS_BATCH);
    assert_eq!(
        server
            .store
            .dismissals(&server.channel)
            .await
            .expect("reads")
            .len(),
        ops::MAX_DISMISS_BATCH
    );
    ops::restore(&server.state, READ_CHANNEL, &many)
        .await
        .expect("and so is its undo");
    assert!(server
        .store
        .dismissals(&server.channel)
        .await
        .expect("reads")
        .is_empty());
}

#[tokio::test]
async fn explicit_dismissal_does_not_reread_the_chat_provider() {
    // A message can scroll out between the read and the tap. The authenticated local operation
    // still succeeds without asking the provider to find it again.
    let server = Server::with(3);
    let outside = MessageId("1000000000000009999".to_owned());
    let change = ops::dismiss(
        &server.state,
        READ_CHANNEL,
        &[server.id(0), outside.clone()],
    )
    .await
    .expect("local dismissal");
    assert_eq!(change.messages, vec![server.id(0), outside.clone()]);
    let stored = server
        .store
        .dismissals(&server.channel)
        .await
        .expect("reads");
    assert!(stored.contains(&outside));
}

#[tokio::test]
async fn an_undo_still_works_for_a_message_that_has_scrolled_out_of_the_window() {
    // Deliberately NOT symmetric with `dismiss`. An undo only ever removes a row, so there is
    // nothing to guard against — and refusing it because the message has since aged out of the
    // fetch window would make the undo fail exactly when the reader most needs it.
    let server = Server::with(2);
    server
        .store
        .dismiss(
            &server.channel,
            &[MessageId("1000000000000009999".to_owned())],
        )
        .await
        .expect("writes directly, as an older window once did");

    let change = ops::restore(
        &server.state,
        READ_CHANNEL,
        &[MessageId("1000000000000009999".to_owned())],
    )
    .await
    .expect("an undo must not need the message to still be fetchable");
    assert_eq!(change.messages.len(), 1);
    assert!(server
        .store
        .dismissals(&server.channel)
        .await
        .expect("reads")
        .is_empty());
}

#[tokio::test]
async fn a_dismissed_read_with_no_store_answers_none_because_there_is_no_overlay() {
    // With no overlay there really are no marks (`#3470`), and a raw read
    // has to serve store-less or hiding and showing can't work there at
    // all. Writes and the inbox still refuse by name.
    let (state, discord) = testing::state_with(Arc::new(vibe_talk::store::disabled::DisabledStore));
    discord.seed(&ChannelId(READ_CHANNEL.to_owned()), "codex-eng", "hello");
    let window = ops::messages(&state, Scope::Read, READ_CHANNEL, None)
        .await
        .expect("reads");
    assert!(ops::dismissed_within(
        &state,
        Scope::Read,
        &window.channel.id,
        &window.messages,
        None
    )
    .await
    .expect("no overlay, no marks")
    .is_empty());

    // THE CONTROL: the same channel, a store that works — and it answers.
    let (state, discord) = testing::state_with(Arc::new(FakeStore::new()));
    discord.seed(&ChannelId(READ_CHANNEL.to_owned()), "codex-eng", "hello");
    let window = ops::messages(&state, Scope::Read, READ_CHANNEL, None)
        .await
        .expect("reads");
    assert!(ops::dismissed_within(
        &state,
        Scope::Read,
        &window.channel.id,
        &window.messages,
        None
    )
    .await
    .expect("reads")
    .is_empty());
}

#[tokio::test]
async fn the_overlay_is_bounded_and_the_oldest_marks_go_first() {
    // Every table in this store is bounded on write, and this one is no exception — a caller that
    // dismisses a different message every second must not be able to grow the file forever.
    let server = Server::with_retention(
        5,
        Retention {
            max_dismissals: 3,
            ..Retention::default()
        },
    );
    for n in 0..5 {
        server
            .store
            .dismiss(&server.channel, &[server.id(n)])
            .await
            .expect("dismisses");
        // A distinct millisecond per write, so "oldest first" is an ordering rather than a tie.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let held = server
        .store
        .dismissals(&server.channel)
        .await
        .expect("reads");
    assert_eq!(held.len(), 3, "the overlay is unbounded");
    assert_eq!(
        server.left().await,
        vec![server.ids[0].0.clone(), server.ids[1].0.clone()],
        "the ceiling evicted the wrong end: the marks the reader made most recently must survive"
    );
}

#[tokio::test]
async fn a_snowflake_that_cannot_be_ordered_is_refused_before_anything_is_written() {
    // Straight at the store, because `ops::dismiss` would refuse it earlier as unknown. The store
    // has to be able to say no on its own: the shipped one indexes by numeric position so that
    // "everything through here" is a range, and an id it cannot place has nowhere to go.
    let store = FakeStore::new();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let error = store
        .dismiss(
            &channel,
            &[
                MessageId("1000000000000000001".to_owned()),
                MessageId("not-a-snowflake".to_owned()),
            ],
        )
        .await
        .expect_err("must refuse");
    assert_eq!(error.code(), "bad_id", "{error}");
    assert!(
        store.dismissals(&channel).await.expect("reads").is_empty(),
        "the orderable half of a refused batch was written anyway"
    );
}
