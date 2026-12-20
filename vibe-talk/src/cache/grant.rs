//! Who may write to the message cache: a [`FillGrant`]. `#208 persistent-cache`.
//!
//! Whatever an upstream read sees may be offered to the cache only under a grant, and every
//! grant is the server's own, named by [`ServerFill`]: a foreground read a request asked for
//! fills under [`ServerFill::Refresher`] (`#2846 serve-off-upstream-first`), for the request's
//! own token-checked channel, re-verified at [`super::sink::Sink::begin`]. No caller scope
//! carries a grant of its own, and the test credential's reads mint none.
//!
//! The grant's one field, and its type, are private and there is no other constructor, so code
//! outside this module cannot make one up:
//!
//! ```
//! use vibe_talk::cache::grant::{FillGrant, ServerFill};
//!
//! assert_eq!(FillGrant::server(ServerFill::Poller).label(), "poller");
//! assert_eq!(FillGrant::server(ServerFill::Refresher).server_fill(), ServerFill::Refresher);
//! ```
//!
//! ```compile_fail
//! use vibe_talk::cache::grant::FillGrant;
//!
//! // Refused: the field, and the type it holds, are private to this module.
//! let _forged = FillGrant { authority: unreachable!() };
//! ```
//!
//! ```compile_fail
//! use vibe_talk::cache::grant::FillGrant;
//!
//! // Refused: there is no default grant either.
//! let _forged = FillGrant::default();
//! ```

/// The authority under which a read's observations may be written to the message cache.
///
/// Minted only by [`FillGrant::server`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillGrant {
    kind: ServerFill,
}

/// The reads the server makes on its own account, each of which may fill the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServerFill {
    /// The live poller's reads of a polled channel.
    Poller,
    /// Changes an authenticated provider adapter pushed to the ingest routes.
    Ingest,
    /// New messages a provider's own event stream delivered with their text (`#452
    /// slack-live-ingest`). Offered as an adapter's push, whose text a later read proves whole,
    /// but never as a feed that vouches for what it did not report: the stream carries no edits,
    /// deletions or other bots' posts.
    Stream,
    /// Creations received from the Discord Gateway. Like Stream, this grants no feed coverage.
    Gateway,
    /// The messages this server posted itself.
    OwnPost,
    /// A scheduled read that keeps spans already held current.
    Refresher,
    /// A walk into a channel's older history that the server starts itself.
    Backfill,
    /// The reads a voice session starts ahead of its agent's first question.
    VoiceWarmup,
}

impl ServerFill {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 8] = [
        Self::Poller,
        Self::Ingest,
        Self::Stream,
        Self::Gateway,
        Self::OwnPost,
        Self::Refresher,
        Self::Backfill,
        Self::VoiceWarmup,
    ];

    /// A short, stable name for logs and counters: lowercase words joined by hyphens.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Poller => "poller",
            Self::Ingest => "ingest",
            Self::Stream => "stream",
            Self::Gateway => "push",
            Self::OwnPost => "own-post",
            Self::Refresher => "refresher",
            Self::Backfill => "backfill",
            Self::VoiceWarmup => "voice-warmup",
        }
    }
}

impl FillGrant {
    /// The grant for a read the server makes on its own account.
    #[must_use]
    pub fn server(kind: ServerFill) -> Self {
        Self { kind }
    }

    /// Which server read this grant is for.
    #[must_use]
    pub fn server_fill(&self) -> ServerFill {
        self.kind
    }

    /// A short, stable name for logs and counters: [`ServerFill::label`].
    #[must_use]
    pub fn label(&self) -> &'static str {
        self.kind.label()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_server_kind_is_labelled_and_carried_by_its_grant() {
        let mut labels = HashSet::new();
        for kind in ServerFill::ALL {
            let label = kind.label();
            assert!(
                !label.is_empty()
                    && label.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                    && !label.starts_with('-')
                    && !label.ends_with('-'),
                "{kind:?} has the label {label:?}"
            );
            assert!(labels.insert(label), "{label:?} is used twice");
            let grant = FillGrant::server(kind);
            assert_eq!(grant.label(), label);
            assert_eq!(grant.server_fill(), kind);
        }
        assert_eq!(
            labels,
            HashSet::from([
                "poller",
                "ingest",
                "stream",
                "push",
                "own-post",
                "refresher",
                "backfill",
                "voice-warmup",
            ])
        );
    }
}
