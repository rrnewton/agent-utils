//! A background reader that keeps the live feed and the message cache honest about what a
//! provider's event stream leaves out at the newest end: the relist (`#452 slack-live-ingest`).
//!
//! # The relist
//!
//! A provider's event stream carries new messages, and the server now publishes them as they
//! arrive ([`crate::live_tail`]). It does not carry edits, deletions or other bots' posts. The
//! live poller's walk forward from its cursor publishes the other bots' posts, and nothing at all
//! published an edit or a deletion of a message already out until a page read it again.
//!
//! So every `[ingest] relist_seconds`, each channel of a provider that takes pushed messages has
//! its newest page read once, and each of its threads a reply was pushed in recently has its
//! newest page read too (at most `[ingest] relist_threads` a channel). Each read is offered to
//! the message cache like any other server read, under the refresher's grant, and compared with
//! what the hub gave readers ([`crate::live::LiveHub::publish_relisted`]): a message the read
//! holds differently goes out as an update, one gone from inside the read's span as a deletion.
//! A stream that says it lost records asks for its channels' relist at once
//! ([`crate::live::LiveHub::request_relist`]).
//!
//! What it costs: one newest-page read per watched channel per interval (of [`RELIST_LIMIT`]
//! rows; a channel nobody watches every [`RELIST_UNWATCHED_EVERY`]th interval), plus one per
//! recently active thread, one channel at a time. A read that fails is left for the next pass.
//!
//! # The backfill
//!
//! The walks back through older pages that fill the cache and keep what it holds checked live in
//! [`crate::backfill`].

use std::collections::BTreeSet;
use std::time::Duration;

use crate::cache::observe::TimelineRead;
use crate::cache::{FillGrant, ServerFill};
use crate::chat::{ChatClient as _, ChatError};
use crate::model::{ChannelId, ChannelInfo};
use crate::read_reason::ReadReason;
use crate::state::AppState;
use crate::threads::{TimelineRequest, TimelineView};

/// How recently a reply must have been pushed in a thread for the relist to read that thread:
/// this many relist intervals, and never less than [`ACTIVE_THREAD_FLOOR`].
pub const ACTIVE_THREAD_INTERVALS: u32 = 4;
/// The least time a thread stays recently active after a pushed reply.
pub const ACTIVE_THREAD_FLOOR: Duration = Duration::from_secs(10 * 60);
/// The pause between one channel's relist and the next's.
pub const RELIST_SPACING: Duration = Duration::from_millis(250);
/// How often a relist loop looks for a relist asked for early.
pub const RELIST_WAKE: Duration = Duration::from_secs(1);
/// How long before a relist read began a message must have been created for its absence from
/// the read to count as a deletion: a provider, or a bridge in front of it, may take a moment to
/// list a message it has just accepted.
pub const RELIST_SETTLE: Duration = Duration::from_secs(30);

/// The most rows a relist read asks for (`#617 cold-load-first-paint`): one page of a bridge that
/// answers twenty rows a call, the row past the page that says whether there is more included.
/// The edits and deletions the relist exists for are of the newest messages; a page of fifty, three
/// calls through such a bridge, made the relist the largest spender of Slack's history allowance.
pub const RELIST_LIMIT: u16 = 19;
/// A channel nobody is watching (no live stream open on it, [`crate::live::LiveHub::is_watched`])
/// is relisted on every this many passes, not every pass: its edits reach a reader at the next read
/// of it anyway. `#617 cold-load-first-paint`.
pub const RELIST_UNWATCHED_EVERY: u32 = 10;

/// How a relist reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelistOptions {
    /// Rows each read asks for.
    pub limit: u16,
    /// The most recently active threads of one channel a pass reads.
    pub threads: usize,
    /// The relist interval, which decides how long a thread stays recently active.
    pub interval: Duration,
    /// [`RELIST_SETTLE`], except in a test.
    pub settle: Duration,
}

/// The most pages one walk of the backfill reads of one channel.
pub const BACKFILL_PAGES: usize = 20;
/// The least time between two backfill reads.
pub const BACKFILL_SPACING: Duration = Duration::from_secs(1);
/// How long the provider must have had nothing else running before the backfill reads.
pub const BACKFILL_IDLE: Duration = Duration::from_secs(2);
/// How long a channel whose backfill read failed waits before it is read again.
pub const BACKFILL_RETRY: Duration = Duration::from_secs(10 * 60);
/// How long after a walk of every channel ends the backfill walks them all again.
pub const BACKFILL_REWALK: Duration = Duration::from_secs(6 * 60 * 60);

/// What one relist pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelistPass {
    /// Scopes read: newest pages and threads.
    pub reads: usize,
    /// Reads that failed.
    pub failed: usize,
    /// Updates published.
    pub updates: usize,
    /// Deletions published.
    pub deletes: usize,
}

/// The channels a relist reads: the configured channels of every provider that takes pushed
/// messages.
fn relisted_channels(state: &AppState) -> Vec<ChannelInfo> {
    state
        .all_channels()
        .into_iter()
        .filter(|channel| {
            state
                .providers
                .client_for(&channel.id)
                .is_some_and(|client| client.takes_pushed_messages(&channel.id))
        })
        .collect()
}

/// Read one scope of `channel` again, offer the read to the cache, and publish what changed.
async fn relist_scope(
    state: &AppState,
    channel: &ChannelId,
    request: TimelineRequest,
    settle: Duration,
) -> Result<(usize, usize), ChatError> {
    let fill = state
        .message_cache
        .begin(&FillGrant::server(ServerFill::Refresher), channel);
    let began_ms = jiff::Timestamp::now().as_millisecond();
    let mut page = state.providers.fetch_timeline(channel, &request).await?;
    if let Some(fill) = fill {
        fill.offer_timeline(&request, TimelineRead::Newest, &page);
    }
    // `#3470`: the listing is classed whole before its updates meet the
    // hub funnel, summaries included, since a name a provider holds
    // separately may stand only in one of those. A trace-classed reply in
    // the weekly thread whose text moved would otherwise vanish as an
    // update, exactly as it did as a create, and an owner's reply in the
    // listing surfaces its thread at publish time. The stamp is the hub's
    // own, which adds no transcript class a message didn't arrive with,
    // and the request decides how the page classes, so a thread-scoped
    // relist reaches its held root where bridge replies name none and a
    // channel listing reaches the roots only the hub holds.
    // A store that can't answer doesn't lose the relist, though the hub
    // was never what saved it: the funnel holds an update it would drop,
    // where before the update came back only while the thread stayed
    // recently active and the pass cleared its mark as though it had
    // succeeded whole.
    let unclassed = match crate::ops::classification_for_request_page(
        state,
        channel,
        &request,
        &page,
        crate::ops::Writes::Store,
    )
    .await
    {
        Ok(classification) => {
            classification.stamp_page_for_hub(&mut page);
            false
        }
        Err(error) => {
            tracing::warn!(%error, %channel, "a relist could not be classed; the funnel holds what it would drop");
            true
        }
    };
    // A page the provider served from a copy it could not bring up to date, or with a notice,
    // proves nothing past its own newest message.
    let proven_until_ms = if page.as_of.is_some() || page.notice.is_some() {
        0
    } else {
        began_ms.saturating_sub(i64::try_from(settle.as_millis()).unwrap_or(i64::MAX))
    };
    Ok(state.live.publish_relisted_inner(
        channel,
        &page.messages,
        request.thread_id.as_deref(),
        proven_until_ms,
        unclassed,
    ))
}

/// Relist one channel: its newest page, and each thread a reply was pushed in since `since_ms`,
/// at most `threads` of them.
async fn relist_channel(
    state: &AppState,
    channel: &ChannelId,
    options: RelistOptions,
    since_ms: i64,
    pass: &mut RelistPass,
) {
    let RelistOptions {
        limit,
        threads,
        settle,
        ..
    } = options;
    let began_ms = state.live.now_ms();
    let mut failed = false;
    let mut requests = vec![TimelineRequest {
        view: TimelineView::Main,
        limit,
        ..TimelineRequest::default()
    }];
    // A channel narrowed to one thread reads that thread as its own timeline already.
    let whole = crate::slack::ids::ChannelRef::parse(channel.as_str())
        .is_some_and(|target| target.thread_ts.is_none());
    if whole {
        requests.extend(
            state
                .live
                .active_threads(channel, since_ms)
                .into_iter()
                .take(threads)
                .map(|thread| TimelineRequest {
                    view: TimelineView::Thread,
                    thread_id: Some(thread),
                    limit,
                    ..TimelineRequest::default()
                }),
        );
    }
    for request in requests {
        pass.reads += 1;
        match relist_scope(state, channel, request, settle).await {
            Ok((updates, deletes)) => {
                pass.updates += updates;
                pass.deletes += deletes;
            }
            Err(error) => {
                pass.failed += 1;
                failed = true;
                tracing::debug!(channel = %channel, %error, "a relist read failed; the next pass reads it");
            }
        }
    }
    // `#708 vt-live-push`: what the event stream lost before this relist began is read now, as far
    // as a relist reads.
    if !failed {
        state.live.note_relisted(channel, began_ms);
    }
}

/// One relist pass over `channels`, or every relisted channel when `None`, at `now_ms`.
pub async fn relist_once(
    state: &AppState,
    channels: Option<&BTreeSet<ChannelId>>,
    options: RelistOptions,
    now_ms: i64,
) -> RelistPass {
    let active = options
        .interval
        .saturating_mul(ACTIVE_THREAD_INTERVALS)
        .max(ACTIVE_THREAD_FLOOR);
    let since_ms = now_ms.saturating_sub(i64::try_from(active.as_millis()).unwrap_or(i64::MAX));
    let mut pass = RelistPass::default();
    let mut first = true;
    for channel in relisted_channels(state) {
        if channels.is_some_and(|wanted| !wanted.contains(&channel.id)) {
            continue;
        }
        if !first {
            tokio::time::sleep(RELIST_SPACING).await;
        }
        first = false;
        ReadReason::Relist
            .scope(relist_channel(
                state,
                &channel.id,
                options,
                since_ms,
                &mut pass,
            ))
            .await;
    }
    if pass.updates + pass.deletes > 0 {
        tracing::info!(
            reads = pass.reads,
            updates = pass.updates,
            deletes = pass.deletes,
            "the relist found edits or deletions the event stream did not carry"
        );
    }
    pass
}

/// Relist every channel a provider's stream feeds every `interval`, and any channel asked for
/// early as soon as it is asked for. Never returns; spawned by `main` when `[ingest]
/// relist_seconds` is set.
///
/// Each read asks for at most [`RELIST_LIMIT`] rows, and a channel nobody is watching is relisted on
/// every [`RELIST_UNWATCHED_EVERY`]th pass only. `#617 cold-load-first-paint`.
pub async fn relist_forever(state: AppState, interval: Duration, limit: u16, threads: usize) {
    let options = RelistOptions {
        limit: limit.min(RELIST_LIMIT),
        threads,
        interval,
        settle: RELIST_SETTLE,
    };
    state.live.note_relist_running();
    let mut next = tokio::time::Instant::now() + interval;
    let mut passes: u32 = 0;
    loop {
        let wanted = state.live.take_relist_requests();
        let now_ms = jiff::Timestamp::now().as_millisecond();
        if tokio::time::Instant::now() >= next {
            let every = passes % RELIST_UNWATCHED_EVERY == 0;
            passes = passes.wrapping_add(1);
            let watched: BTreeSet<ChannelId> = relisted_channels(&state)
                .into_iter()
                .map(|channel| channel.id)
                .filter(|channel| state.live.is_watched(channel))
                .collect();
            relist_once(&state, (!every).then_some(&watched), options, now_ms).await;
            next = tokio::time::Instant::now() + interval;
        } else if !wanted.is_empty() {
            relist_once(&state, Some(&wanted), options, now_ms).await;
        }
        tokio::time::sleep(RELIST_WAKE.min(interval)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, READ_CHANNEL};

    #[tokio::test]
    async fn a_relist_update_in_the_weekly_thread_arrives_classed() {
        // `#3470`: the listing classes from its own title, with no record
        // standing beforehand and no cache to consult, so the edit reaches
        // the tail stamped rather than meeting the funnel bare.
        let (state, fake) = testing::state();
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let root = fake.seed_thread_at(&channel, "ada", &title, "weekly", true, None, None);
        let answer = fake.seed_thread_at(
            &channel,
            "agent",
            "the answer",
            "weekly",
            false,
            Some(&root),
            None,
        );
        state
            .live
            .publish(&channel, fake.message(&root).expect("held"));
        state
            .live
            .publish_reply(&channel, fake.message(&answer).expect("held"));
        fake.edit(&answer, "the edited answer");

        let (updates, deletes) = relist_scope(
            &state,
            &channel,
            TimelineRequest {
                view: TimelineView::Thread,
                thread_id: Some("weekly".to_owned()),
                limit: RELIST_LIMIT,
                ..TimelineRequest::default()
            },
            Duration::ZERO,
        )
        .await
        .expect("the thread relists");
        assert_eq!((updates, deletes), (1, 0));
        let tail = state.live.subscribe(&channel, None).replay;
        let last = tail.last().expect("an update");
        assert_eq!(last.message.content, "the edited answer");
        assert!(
            last.message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some()),
            "the relist published its update unclassed"
        );
    }

    #[tokio::test]
    async fn a_relist_classes_from_a_root_only_the_hub_holds() {
        // `#3470`: the listing above carries its own root, which is why it
        // passed while this one didn't. Here the root was pushed a moment
        // ago, the provider's thread page reaches only the edited answer,
        // and neither the store nor the copy knows the thread.
        let (state, fake) = testing::state();
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let root_id = crate::model::MessageId("100".to_owned());
        let mut root = crate::cache::fixtures::message("100", "ada", &title, 1_790_812_800_000);
        root.channel_id = channel.clone();
        root.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: "weekly".to_owned(),
            root_message_id: Some(root_id.clone()),
            is_root: true,
            broadcast: false,
            reply_count: Some(1),
            reply_count_exact: true,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        });
        state.live.publish(&channel, root);
        let answer = fake.seed_thread_at(
            &channel,
            "agent",
            "the answer",
            "weekly",
            false,
            Some(&root_id),
            None,
        );
        state
            .live
            .publish_reply(&channel, fake.message(&answer).expect("held"));
        fake.edit(&answer, "the edited answer");

        let (updates, deletes) = relist_scope(
            &state,
            &channel,
            TimelineRequest {
                view: TimelineView::Thread,
                thread_id: Some("weekly".to_owned()),
                limit: RELIST_LIMIT,
                ..TimelineRequest::default()
            },
            Duration::ZERO,
        )
        .await
        .expect("the thread relists");
        assert_eq!((updates, deletes), (1, 0));
        let tail = state.live.subscribe(&channel, None).replay;
        let last = tail.last().expect("an update");
        assert_eq!(last.message.content, "the edited answer");
        assert!(
            last.message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some()),
            "the relist never asked the hub for the root"
        );
    }
}
