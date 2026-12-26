//! Which account this server posts as, and saying so when it is not the owner.
//! `#2723 vibe-talk-summaries-agent-cert-named`, posting half (liaison 1693/1743).
//!
//! After a reboot the server can come up posting as a bot account rather than the
//! owner's: every post it makes then goes out under the wrong name, and nothing on
//! the page said so. The standing here is OBSERVED, never guessed: the account
//! the provider itself reported (`ChatClient::identity`, learned at startup and
//! kept by the client), compared with the owner's configured accounts
//! ([`crate::owner::Owner`]) and with `[owner] expected_posting_account`. When it
//! is none of those and an owner account IS configured, the page health banner
//! and a Settings line name the username, and diagnostics names the username and
//! its id; the public `healthz` carries only the standing word, never a name or
//! an id. A deployment with no owner account configured has standing `unknown`:
//! no banner, and diagnostics alone says why. When it is the owner there is no
//! banner, and Settings says he is the one posting. A flip is logged once, under
//! the `posting_identity` target — including the first observation after a boot
//! that finds it is not the owner — and no timer is added: the standing is
//! re-read wherever health or client-config is read.

use std::sync::Mutex;

use serde::Serialize;

use crate::chat::ChatClient as _;
use crate::state::AppState;

/// How the posting account stands to the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Relation {
    /// It is one of the owner's configured accounts.
    Owner,
    /// It is the configured expected posting account: a bot by design.
    Expected,
    /// It is neither, while an owner account is configured: the warning case.
    Other,
    /// No owner account is configured, so no comparison can be made.
    Unknown,
}

impl Relation {
    /// The word the wire and `healthz` carry for this standing.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Expected => "expected",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

/// The posting standing, as the health surfaces report it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PostingStanding {
    /// The account's name, as the provider shows it to people.
    pub username: String,
    /// The account's provider-stable id.
    pub id: String,
    /// How this account stands to the owner.
    pub relation: Relation,
}

impl PostingStanding {
    /// The banner's one short line (`liaison 1706`), only for the warning case.
    #[must_use]
    pub fn short_line(&self) -> Option<String> {
        if self.relation == Relation::Other {
            Some(format!("Posting as {}, not you", self.username))
        } else {
            None
        }
    }

    /// The banner's full detail, behind its tap (`liaison 1693` and `1706`).
    #[must_use]
    pub fn detail_line(&self) -> Option<String> {
        if self.relation == Relation::Other {
            Some(format!(
                "Messages you send now go out under {}",
                self.username
            ))
        } else {
            None
        }
    }

    /// The Settings line: the username, or the owner's own standing.
    #[must_use]
    pub fn settings_line(&self) -> String {
        match self.relation {
            Relation::Owner => "Posting as you".to_owned(),
            Relation::Expected => format!("Posting as {}", self.username),
            Relation::Other => format!("Posting as {}, not you", self.username),
            Relation::Unknown => format!("Posting as {}", self.username),
        }
    }
}

/// The last standing one watcher observed, so a flip is logged once, not per read.
#[derive(Debug, Default)]
pub struct PostingWatch {
    seen: Mutex<Option<Relation>>,
}

impl PostingWatch {
    /// An unwatched posting account: the first observation in this process is
    /// the baseline, except a first standing of `other`, which is itself the
    /// flip to log (a process that starts posting as a bot says so at once).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            seen: Mutex::new(None),
        }
    }

    /// Observe the standing now; say the new one, when it is a flip to log.
    pub fn observe(&self, relation: Relation) -> Option<Relation> {
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let flip = match *seen {
            None if relation == Relation::Other => Some(relation),
            None => None,
            Some(was) if was != relation => Some(relation),
            Some(_) => None,
        };
        *seen = Some(relation);
        flip
    }
}

/// The one watcher this process keeps.
static WATCH: PostingWatch = PostingWatch::new();

/// How `identity` stands to the owner, with no watcher: diagnostics asks it of
/// each provider's own token, since the default provider's relation says nothing
/// about another service's account (`#3471 provider-name-from-backend`).
#[must_use]
pub fn relation_of(state: &AppState, identity: &crate::chat::ChatIdentity) -> Relation {
    let owner = crate::owner::Owner::of(state);
    let expected = state.config.owner.expected_posting_account.as_deref();
    if owner.is_owner(&identity.id) {
        Relation::Owner
    } else if expected == Some(identity.id.as_str()) {
        Relation::Expected
    } else if !owner.has_accounts() && expected.is_none() {
        Relation::Unknown
    } else {
        Relation::Other
    }
}

/// This server's posting standing, when the provider has reported its account.
/// Observing it logs a flip, once, in either direction.
#[must_use]
pub fn standing(state: &AppState) -> Option<PostingStanding> {
    let identity = state.providers.posting_identity()?;
    let expected = state.config.owner.expected_posting_account.as_deref();
    let relation = relation_of(state, &identity);
    // A configured expected account that names the username instead of the id
    // can never match; say so once rather than warn on every page forever.
    if let Some(expected) = expected {
        if expected != identity.id && expected == identity.username {
            static WARNED: Mutex<bool> = Mutex::new(false);
            let mut warned = WARNED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !*warned {
                *warned = true;
                drop(warned);
                tracing::warn!(
                    target: "posting_identity",
                    "owner.expected_posting_account names the posting account's username, not its account id, so it can never match; give the account id"
                );
            }
        }
    }
    let standing = PostingStanding {
        username: identity.username,
        id: identity.id,
        relation,
    };
    if let Some(now) = WATCH.observe(relation) {
        if now == Relation::Other {
            tracing::warn!(
                target: "posting_identity",
                username = standing.username,
                account = standing.id,
                "posting as {}, not the owner; messages sent now go out under that account",
                standing.username
            );
        } else {
            tracing::info!(
                target: "posting_identity",
                username = standing.username,
                account = standing.id,
                standing = now.as_str(),
                "the posting standing changed"
            );
        }
    }
    Some(standing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(relation: Relation) -> PostingStanding {
        PostingStanding {
            username: "fixture-bot".to_owned(),
            id: "U000FIXTURE".to_owned(),
            relation,
        }
    }

    #[test]
    fn the_lines_name_the_username_and_the_owner_reads_quietly() {
        let bot = standing(Relation::Other);
        assert_eq!(
            bot.short_line().as_deref(),
            Some("Posting as fixture-bot, not you")
        );
        assert_eq!(
            bot.detail_line().as_deref(),
            Some("Messages you send now go out under fixture-bot")
        );
        assert_eq!(bot.settings_line(), "Posting as fixture-bot, not you");
        let owner = standing(Relation::Owner);
        assert_eq!(owner.short_line(), None, "the owner earns no banner");
        assert_eq!(owner.detail_line(), None);
        assert_eq!(owner.settings_line(), "Posting as you");
        let expected = standing(Relation::Expected);
        assert_eq!(
            expected.short_line(),
            None,
            "a bot by design earns no banner"
        );
        assert_eq!(expected.settings_line(), "Posting as fixture-bot");
        let unknown = standing(Relation::Unknown);
        assert_eq!(unknown.short_line(), None, "no owner configured, no banner");
    }

    #[test]
    fn a_flip_is_reported_once_in_either_direction() {
        let watch = PostingWatch::new();
        assert_eq!(watch.observe(Relation::Owner), None, "baseline");
        assert_eq!(watch.observe(Relation::Owner), None);
        assert_eq!(watch.observe(Relation::Other), Some(Relation::Other));
        assert_eq!(watch.observe(Relation::Other), None);
        assert_eq!(watch.observe(Relation::Owner), Some(Relation::Owner));
    }

    #[test]
    fn booting_as_a_bot_is_itself_the_flip_to_log() {
        let watch = PostingWatch::new();
        assert_eq!(
            watch.observe(Relation::Other),
            Some(Relation::Other),
            "the first observation of not-the-owner must be logged"
        );
        assert_eq!(watch.observe(Relation::Other), None);
    }
}
