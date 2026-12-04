//! The server's durable outbox of posts handed over in one batch. `#2644
//! vibe-talk-send-backlog-server-drain`.
//!
//! The owner pressed retry once on dozens of held messages and watched them drain one at a
//! time, each waiting on its own confirmation round trip with the page. The posts should
//! already be the server's: the page hands its whole backlog over at once, this outbox files
//! each post durably before the answer, and a drainer posts them per destination in the
//! order written while different destinations run in parallel. Each settle is published on
//! the live stream as it lands; the page never waits on a round trip per message.
//!
//! One record is one post: its idempotency key (the page's outbox entry id, unchanged end
//! to end), what it was asked to post, its per-destination sequence, and where it stands.
//! Records are filed as JSON through the store's outbox methods; new fields carry serde
//! defaults, as the filed post-key records' later fields do, so a record this server writes
//! reads on any server that knows the table. An older server does not read the table at
//! all: it can neither drain nor double-post what it never sees, and queued posts wait for
//! a server that does. That is the stated rollback cost of the new table.
//!
//! Rollback safety, as the liaison's rules require: the drainer runs at startup; it posts
//! only records still queued under their own keys, and a post the store already marks
//! settled is answered from the send log, never posted again. A rollback is preceded by an
//! outbox count check (the deploy script's automatic path reads the same count), because
//! an older binary leaves this table untouched while the page still holds every handed-off
//! post as pending until its settle event arrives.

use serde::{Deserialize, Serialize};

/// The most posts one batch request may hand over. Band 32 to 256: below 32, a long
/// outage's backlog needs several requests and the per-request wait this change removes
/// comes back at exactly the wrong moment; above 256, one request body and one validation
/// pass cost more than an immediate answer may.
pub const BATCH_MAX_POSTS: usize = 100;

/// Where one filed post stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    /// Filed, not yet posted: the drainer's to take, at startup or on the next wake.
    #[default]
    Queued,
    /// Every part landed.
    Posted,
    /// Some parts landed; the unsent remainder is filed as the post's answer.
    Partial,
    /// Settled without posting: a permanent refusal, answered to the page as it stands.
    Failed,
    /// The post may have landed and no read could confirm it: the reader's to decide,
    /// never the drainer's to post again (`#2644` MUST 1).
    Unconfirmed,
}

/// What cancelling one held post came to (`#2644` MUST 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelAnswer {
    /// Still queued, now dropped: it will never be posted.
    Cancelled,
    /// Already on its way: its settle, read back, is what decides.
    InFlight,
    /// Not held: settled already, or never handed over.
    NotHeld,
}

/// One post handed over in a batch, as filed. The fingerprint fields are the ones a post
/// is claimed by elsewhere (`crate::post_keys::Fingerprint`); they are repeated here so a
/// record stands alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxPost {
    /// The post's idempotency key: the page's outbox entry id.
    pub key: String,
    /// The channel it posts to.
    pub channel: String,
    /// The thread it posts in, when it posts in one.
    #[serde(default)]
    pub thread: Option<String>,
    /// The message it answers, when it answers one.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The exact words.
    pub text: String,
    /// Land top-level answering `reply_to` by edge only. Absent in records filed before
    /// the field existed, which name ordinary posts.
    #[serde(default)]
    pub top_level: bool,
    /// Post the words exactly as typed, marked raw. Absent as `top_level` is.
    #[serde(default)]
    pub raw: bool,
    /// This post's place among its destination's queued posts: the drainer posts one
    /// destination in this order.
    pub seq: u64,
    /// Where it stands.
    #[serde(default)]
    pub state: OutboxState,
    /// Why a failed post failed, for the page's row. No words the reader did not write.
    #[serde(default)]
    pub detail: String,
}

impl OutboxPost {
    /// The destination whose posts this one queues behind: the channel, and the thread
    /// in it or the message it answers when it has no thread yet.
    #[must_use]
    pub fn destination(&self) -> (String, Option<String>) {
        let thread = self.thread.clone().or_else(|| self.reply_to.clone());
        (self.channel.clone(), thread)
    }

    /// Whether the drainer may take this post: still queued, under its own key.
    #[must_use]
    pub fn owned(&self) -> bool {
        self.state == OutboxState::Queued
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(state: OutboxState) -> OutboxPost {
        OutboxPost {
            key: "outgoing-1".to_owned(),
            channel: "C1".to_owned(),
            thread: Some("T1".to_owned()),
            reply_to: None,
            text: "hello".to_owned(),
            top_level: false,
            raw: false,
            seq: 7,
            state,
            detail: String::new(),
        }
    }

    #[test]
    fn a_record_round_trips_and_an_older_one_still_reads() {
        let filed = serde_json::to_string(&post(OutboxState::Partial)).expect("file");
        let read: OutboxPost = serde_json::from_str(&filed).expect("read back");
        assert_eq!(read, post(OutboxState::Partial));
        // A record filed before `state` and `detail` existed reads as queued, undetailed.
        let older: OutboxPost =
            serde_json::from_str("{\"key\":\"k\",\"channel\":\"C1\",\"text\":\"hi\",\"seq\":1}")
                .expect("older record reads");
        assert_eq!(older.state, OutboxState::Queued);
        assert!(older.owned());
    }

    #[test]
    fn only_a_queued_post_is_the_drainers_to_take() {
        assert!(post(OutboxState::Queued).owned());
        for state in [
            OutboxState::Posted,
            OutboxState::Partial,
            OutboxState::Failed,
        ] {
            assert!(!post(state).owned(), "{state:?} must never be posted again");
        }
    }
}
