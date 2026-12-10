//! Provider-neutral channel discovery. `#19 channel-browser`.
//!
//! A registration-capable bridge may also list the named channels its account can see, so the
//! operator can pick one instead of pasting a link. Everything provider-specific stays behind the
//! bridge: a source is an opaque string that is handed back, unchanged, to channel registration,
//! and a cursor is an opaque token that is handed back, unchanged, for the next page.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::chat::ChatError;
use crate::model::ChannelId;

/// Most characters a search may contain after trimming.
pub const MAX_QUERY_CHARS: usize = 100;
/// Most bytes an opaque source or cursor may contain.
pub const MAX_TOKEN_BYTES: usize = 2048;
/// Most characters a channel's display name may contain.
pub const MAX_NAME_CHARS: usize = 200;
/// Entries requested per page when the caller does not say.
pub const DEFAULT_LIMIT: u16 = 25;
/// Most entries one page may request.
pub const MAX_LIMIT: u16 = 50;

/// One page of the directory, as asked of the backend.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectoryRequest {
    /// Case-insensitive name filter, already trimmed; `None` lists everything.
    pub query: Option<String>,
    /// Opaque continuation from the previous page of the same query.
    pub cursor: Option<String>,
    /// Entries wanted, `1..=MAX_LIMIT`.
    pub limit: u16,
}

/// A channel the bridge's account can see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DirectoryEntry {
    /// Opaque reference accepted by channel registration.
    pub source: String,
    /// Stable display name.
    pub name: String,
    /// The bridge's existing whole-channel registration for this source, when it has one.
    pub registered_channel_id: Option<ChannelId>,
}

/// One page of discovered channels, in the bridge's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectoryPage {
    /// Entries on this page.
    pub entries: Vec<DirectoryEntry>,
    /// Continuation for the next page; `None` on the last one.
    pub next_cursor: Option<String>,
    /// Whether the bridge stopped listing before it reached the end of what the account can see.
    pub truncated: bool,
    /// Whether more of this listing is still being walked behind this answer: the answer
    /// rests on part of the listing; without `pending`, following `next_cursor` reaches the rest.
    /// `#2963 vibe-talk-directory-cold-search`.
    pub partial: bool,
    /// Whether this exact request is incomplete because a page it needs is not
    /// kept yet: the listing is being walked and named behind this answer, and
    /// the caller repolls the identical request unchanged. `pending` implies
    /// `partial`, no `next_cursor`, not `truncated`, and entries that are only
    /// the held prefix (always under the limit). `#3201
    /// vibe-talk-directory-pending-first`.
    pub pending: bool,
    /// When the oldest listing page this answer rests on was read, in milliseconds since
    /// the epoch, when any of it was answered from a kept page past its fresh keep: the
    /// answer is dated, as a cache-first answer is. `None` when every page is fresh. `#2963 vibe-talk-directory-cold-search`.
    pub as_of_ms: Option<i64>,
}

/// The name a search looks for: trimmed, and without a leading `#`, which is how a channel is
/// written (Slack names every channel `#name`) but not part of its name. `None` when nothing is
/// left, which lists everything. The case is kept: matching is case-insensitive at every provider,
/// and a bridge is handed the text to match as its own contract says. `#371 channel-search-hash`.
#[must_use]
pub fn name_filter(query: &str) -> Option<String> {
    let name = query.trim().trim_start_matches('#').trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Most answers one service's listing keeps; the oldest goes first. A bridge keeps one per search,
/// so this bounds what a client typing many searches can make it hold.
pub const MAX_KEPT: usize = 256;

/// How long a service's channel listing stays fresh: past it a kept page still
/// answers, dated at any age until evicted, while its refresh runs behind the
/// answer. `#371 channel-search-hash`, `#3201 vibe-talk-directory-pending-first`.
pub const DIRECTORY_KEEP: Duration = Duration::from_secs(120);

/// What a service answered for its channel listing, kept by what was asked, and
/// the behind work its answers recorded (`#3201
/// vibe-talk-directory-pending-first`).
///
/// A service's listing changes when its account joins or leaves a channel, which is rare, and
/// reading it can take seconds (Slack lists every conversation the app is in before one search
/// can be answered). So a read answers only from what is kept here — fresh, or dated at any
/// age until the [`MAX_KEPT`] bound evicts it — and records what it needs (`want`, a whole
/// `want_walk`) for the one claimed refresh behind it, which files each page as it lands or
/// stores its failure by key. All of it is forgotten whenever this server's own list of
/// channels changes ([`crate::chat::ChatClient::forget_channel_directory`]); the generation
/// stops a refresh begun before a forget filing anything back. A stored failure surfaces
/// only when its page is missing, and is consumed then, so a retry re-queues it. Whether an
/// entry is already on the list is decided afresh for every request, from the list, so a
/// kept listing never says "Already added" wrongly.
#[derive(Debug)]
pub struct Kept<K, V> {
    keep: Duration,
    inner: Mutex<KeptInner<K, V>>,
}

#[derive(Debug)]
struct KeptInner<K, V> {
    answers: HashMap<K, (Instant, V)>,
    /// Keys a read needs fetched, deduped, newest last.
    wanted: Vec<K>,
    /// Keys the claimed refresh is fetching now: a poll never re-queues one.
    in_flight: HashSet<K>,
    /// The behind failure per key, until a read that is missing the page takes it.
    failures: HashMap<K, ChatError>,
    /// Whether a whole-listing walk is wanted (Slack's chain; a bridge never asks).
    walk_wanted: bool,
    /// Whether the one refresh is claimed.
    claimed: bool,
    generation: u64,
}

impl<K, V> Default for KeptInner<K, V> {
    fn default() -> Self {
        Self {
            answers: HashMap::new(),
            wanted: Vec::new(),
            in_flight: HashSet::new(),
            failures: HashMap::new(),
            walk_wanted: false,
            claimed: false,
            generation: 0,
        }
    }
}

impl<K, V> Default for Kept<K, V> {
    fn default() -> Self {
        Self {
            keep: DIRECTORY_KEEP,
            inner: Mutex::new(KeptInner::default()),
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Kept<K, V> {
    /// Keep answers fresh for `keep`, retained at any age until evicted;
    /// `Duration::ZERO` means always stale, never unkept.
    #[must_use]
    pub fn new(keep: Duration) -> Self {
        Self {
            keep,
            inner: Mutex::new(KeptInner::default()),
        }
    }

    fn lock(&self) -> Option<std::sync::MutexGuard<'_, KeptInner<K, V>>> {
        self.inner.lock().ok()
    }

    /// The answer kept for `key`, while it is still fresh.
    pub fn get(&self, key: &K) -> Option<V> {
        let inner = self.lock()?;
        let (at, value) = inner.answers.get(key)?;
        (at.elapsed() < self.keep).then(|| value.clone())
    }

    /// The answer kept for `key` and how old it is, at any age still kept: a
    /// caller answers from a stale page dated while refreshing it behind the
    /// answer, and judges the age itself.
    pub fn get_kept(&self, key: &K) -> Option<(V, Duration)> {
        let inner = self.lock()?;
        let (at, value) = inner.answers.get(key)?;
        Some((value.clone(), at.elapsed()))
    }

    /// How long answers stay fresh.
    #[must_use]
    pub fn keep(&self) -> Duration {
        self.keep
    }

    /// Keep `value` as the answer for `key`, evicting only the oldest past
    /// [`MAX_KEPT`] (never by age, and never another key when replacing one).
    pub fn put(&self, key: K, value: V) {
        if let Some(mut inner) = self.lock() {
            Self::put_locked(&mut inner, key, value);
        }
    }

    fn put_locked(inner: &mut KeptInner<K, V>, key: K, value: V) {
        if !inner.answers.contains_key(&key) {
            while inner.answers.len() >= MAX_KEPT {
                let Some(oldest) = inner
                    .answers
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                inner.answers.remove(&oldest);
            }
        }
        inner.answers.insert(key, (Instant::now(), value));
    }

    /// Record that `key` is needed behind the answer, newest last. A key in
    /// flight is not re-queued, however often a poller asks.
    pub fn want(&self, key: K) {
        if let Some(mut inner) = self.lock() {
            if inner.in_flight.contains(&key) {
                return;
            }
            inner.wanted.retain(|wanted| wanted != &key);
            inner.wanted.push(key);
        }
    }

    /// Record that the whole listing wants walking behind the answer.
    pub fn want_walk(&self) {
        if let Some(mut inner) = self.lock() {
            inner.walk_wanted = true;
        }
    }

    /// Take the wanted walk, if any.
    pub fn take_walk(&self) -> bool {
        self.lock()
            .is_some_and(|mut inner| std::mem::take(&mut inner.walk_wanted))
    }

    /// Claim the one refresh; `false` when another is already running.
    pub fn claim_refresh(&self) -> bool {
        self.lock().is_some_and(|mut inner| {
            let free = !inner.claimed;
            inner.claimed = true;
            free
        })
    }

    /// End a claimed refresh pass: `true`, claim kept, when work arrived
    /// meanwhile and the caller should go round again; otherwise release.
    pub fn refresh_done(&self) -> bool {
        self.lock().is_some_and(|mut inner| {
            let more = !inner.wanted.is_empty() || inner.walk_wanted;
            inner.claimed = more;
            more
        })
    }

    /// The newest wanted key, moved in flight, if any: typing supersedes, so
    /// the current request never queues behind abandoned ones.
    pub fn take_wanted(&self) -> Option<K> {
        let mut inner = self.lock()?;
        let key = inner.wanted.pop()?;
        inner.in_flight.insert(key.clone());
        Some(key)
    }

    /// Mark `key` in flight for a walk fetch, unqueueing any want of it.
    pub fn begin(&self, key: &K) {
        if let Some(mut inner) = self.lock() {
            inner.wanted.retain(|wanted| wanted != key);
            inner.in_flight.insert(key.clone());
        }
    }

    /// The listing's generation, to hand back to [`Kept::finish`].
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.lock().map_or(0, |inner| inner.generation)
    }

    /// File one behind fetch: its page at once, or its failure by key, only
    /// while `generation` is still the listing's.
    pub fn finish(&self, key: &K, generation: u64, result: Result<V, ChatError>) {
        if let Some(mut inner) = self.lock() {
            inner.in_flight.remove(key);
            if inner.generation != generation {
                return;
            }
            match result {
                Ok(value) => {
                    inner.failures.remove(key);
                    Self::put_locked(&mut inner, key.clone(), value);
                }
                Err(error) => {
                    inner.failures.insert(key.clone(), error);
                }
            }
        }
    }

    /// Drop `key` from flight with nothing filed (it was fresh after all).
    pub fn done(&self, key: &K) {
        if let Some(mut inner) = self.lock() {
            inner.in_flight.remove(key);
        }
    }

    /// The stored behind failure for `key`, consumed: a retry re-queues it.
    pub fn take_failure(&self, key: &K) -> Option<ChatError> {
        self.lock().and_then(|mut inner| inner.failures.remove(key))
    }

    /// Forget every kept answer, want and failure, and end the generation a
    /// refresh in flight began under. The claim stands: that refresh finishes
    /// its pass, files nothing stale, and picks up any new work.
    pub fn forget(&self) {
        if let Some(mut inner) = self.lock() {
            inner.answers.clear();
            inner.wanted.clear();
            inner.in_flight.clear();
            inner.failures.clear();
            inner.walk_wanted = false;
            inner.generation = inner.generation.wrapping_add(1);
        }
    }
}

fn shape(detail: &str) -> ChatError {
    ChatError::Shape(format!("channel directory answer {detail}"))
}

fn opaque_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_TOKEN_BYTES && !value.chars().any(char::is_control)
}

/// Whether `id` is safe to place in one URL path segment, as registered channel ids must be.
#[must_use]
pub fn path_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
}

/// Read a bridge's answer to a directory request of at most `limit` entries.
///
/// Strict, because every string here is later drawn on screen or sent back upstream: a missing
/// name, an oversized token, a control character, or more entries than were asked for is a
/// malformed answer rather than something to repair.
///
/// # Errors
///
/// Returns [`ChatError::Shape`] when the answer does not follow the contract.
pub fn parse_directory_page(
    value: &serde_json::Value,
    limit: u16,
) -> Result<DirectoryPage, ChatError> {
    let raw_entries = value
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| shape("has no \"entries\" array"))?;
    if raw_entries.len() > usize::from(limit) {
        return Err(shape("has more entries than were requested"));
    }
    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let source = raw
            .get("source")
            .and_then(serde_json::Value::as_str)
            .filter(|source| opaque_token(source))
            .ok_or_else(|| shape("has an entry without a usable \"source\""))?;
        let name = raw
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| {
                !name.is_empty()
                    && name.chars().count() <= MAX_NAME_CHARS
                    && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| shape("has an entry without a usable \"name\""))?;
        let registered_channel_id = match raw.get("registered_channel_id") {
            None | Some(serde_json::Value::Null) => None,
            Some(id) => Some(
                id.as_str()
                    .filter(|id| path_safe_id(id))
                    .map(|id| ChannelId(id.to_owned()))
                    .ok_or_else(|| shape("has a malformed \"registered_channel_id\""))?,
            ),
        };
        entries.push(DirectoryEntry {
            source: source.to_owned(),
            name: name.to_owned(),
            registered_channel_id,
        });
    }
    let next_cursor = match value.get("next_cursor") {
        None | Some(serde_json::Value::Null) => None,
        Some(cursor) => Some(
            cursor
                .as_str()
                .filter(|cursor| opaque_token(cursor))
                .map(str::to_owned)
                .ok_or_else(|| shape("has a malformed \"next_cursor\""))?,
        ),
    };
    let truncated = match value.get("truncated") {
        None => false,
        Some(flag) => flag
            .as_bool()
            .ok_or_else(|| shape("has a non-boolean \"truncated\""))?,
    };
    Ok(DirectoryPage {
        entries,
        next_cursor,
        truncated,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_kept_answer_is_given_until_it_is_stale_or_forgotten() {
        let kept: Kept<&str, u32> = Kept::new(Duration::from_millis(40));
        assert_eq!(kept.get(&"a"), None);
        kept.put("a", 1);
        assert_eq!(kept.get(&"a"), Some(1));
        assert_eq!(kept.get(&"b"), None);
        kept.forget();
        assert_eq!(kept.get(&"a"), None);
        kept.put("a", 2);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(kept.get(&"a"), None, "a stale answer was given");
        // ZERO is always stale, never unkept (`#3201`): dated, not pending forever.
        let nothing: Kept<&str, u32> = Kept::new(Duration::ZERO);
        nothing.put("a", 1);
        assert_eq!(nothing.get(&"a"), None);
        assert_eq!(nothing.get_kept(&"a").map(|(value, _)| value), Some(1));
        assert_eq!(Kept::<u8, u8>::default().keep, DIRECTORY_KEEP);
    }

    /// `#3201 vibe-talk-directory-pending-first`: the behind machinery a read
    /// records and the one claimed refresh drains — newest want first, an
    /// in-flight key never re-queued by a poll, a failure stored by key and
    /// consumed once, a forget ending what an earlier generation may file,
    /// and work arriving mid-pass keeping the claim.
    #[test]
    fn kept_records_wants_failures_and_one_claimed_refresh() {
        let kept: Kept<&str, u32> = Kept::default();
        assert!(kept.claim_refresh());
        assert!(!kept.claim_refresh(), "a second refresh was claimed");
        kept.want("old");
        kept.want("new");
        kept.want("old");
        assert_eq!(kept.take_wanted(), Some("old"), "newest want first");
        kept.want("old");
        assert_eq!(
            kept.take_wanted(),
            Some("new"),
            "a poll re-queued the in-flight key"
        );
        let generation = kept.generation();
        kept.finish(
            &"old",
            generation,
            Err(ChatError::Refused("denied".to_owned())),
        );
        assert!(kept.take_failure(&"old").is_some());
        assert!(kept.take_failure(&"old").is_none(), "not consumed");
        kept.forget();
        kept.finish(&"new", generation, Ok(2));
        assert_eq!(kept.get_kept(&"new"), None, "a forgotten generation filed");
        assert!(!kept.refresh_done(), "the claim was not released");
        assert!(kept.claim_refresh());
        kept.want_walk();
        assert!(kept.refresh_done(), "work meanwhile lost the claim");
        assert!(kept.take_walk());
        assert!(!kept.refresh_done());
    }

    /// `#3201 vibe-talk-directory-pending-first`: retention is unbounded by age
    /// (only the oldest-out bound evicts), so a page far past its fresh keep
    /// survives another page being kept and still answers dated.
    #[test]
    fn a_kept_answer_is_retained_at_any_age_until_evicted() {
        let kept: Kept<&str, u32> = Kept::new(Duration::from_millis(40));
        kept.put("a", 1);
        std::thread::sleep(Duration::from_millis(80));
        kept.put("b", 2);
        assert_eq!(kept.get(&"a"), None, "a stale answer was given as fresh");
        assert_eq!(
            kept.get_kept(&"a").map(|(value, _)| value),
            Some(1),
            "an answer past its keep was evicted by age"
        );
    }

    /// `#2963 vibe-talk-directory-cold-search`: a bridge page carries no partial or
    /// dated marking of ours; those are for a bounded walk on this side.
    #[test]
    fn a_bridge_page_is_neither_partial_nor_dated() {
        let page = parse_directory_page(
            &json!({"entries": [{"source": "s", "name": "x"}], "truncated": true}),
            25,
        )
        .expect("valid page");
        assert!(!page.partial);
        assert_eq!(page.as_of_ms, None);
    }

    #[test]
    fn kept_answers_are_bounded_and_the_oldest_goes_first() {
        let kept: Kept<usize, usize> = Kept::default();
        for n in 0..=MAX_KEPT {
            kept.put(n, n);
            // Distinct instants, so "oldest" is well defined.
            std::thread::sleep(Duration::from_micros(50));
        }
        assert_eq!(kept.lock().map(|a| a.answers.len()).unwrap_or(0), MAX_KEPT);
        assert_eq!(
            kept.get(&0),
            None,
            "the oldest answer was kept past the bound"
        );
        assert_eq!(kept.get(&MAX_KEPT), Some(MAX_KEPT));
        assert_eq!(kept.get(&1), Some(1));
    }

    #[test]
    fn a_search_finds_a_name_with_or_without_its_hash() {
        assert_eq!(
            name_filter("  #Team-Builds ").as_deref(),
            Some("Team-Builds")
        );
        assert_eq!(name_filter("team-builds").as_deref(), Some("team-builds"));
        assert_eq!(name_filter("# builds").as_deref(), Some("builds"));
        assert_eq!(name_filter("##builds").as_deref(), Some("builds"));
        // Only a leading hash: one inside the name is part of it.
        assert_eq!(name_filter("c#-notes").as_deref(), Some("c#-notes"));
        assert_eq!(name_filter(" # "), None);
        assert_eq!(name_filter(""), None);
    }

    #[test]
    fn a_well_formed_page_is_read_in_the_bridges_order() {
        let page = parse_directory_page(
            &json!({
                "entries": [
                    {"source": "room/b", "name": "  Beta  ", "registered_channel_id": "reg-7"},
                    {"source": "room/a", "name": "Alpha", "registered_channel_id": null},
                    {"source": "room/c", "name": "Gamma"},
                ],
                "next_cursor": "opaque-2",
                "truncated": true,
            }),
            3,
        )
        .expect("valid page");
        assert_eq!(
            page.entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["Beta", "Alpha", "Gamma"]
        );
        assert_eq!(
            page.entries[0].registered_channel_id,
            Some(ChannelId("reg-7".to_owned()))
        );
        assert_eq!(page.entries[1].registered_channel_id, None);
        assert_eq!(page.next_cursor.as_deref(), Some("opaque-2"));
        assert!(page.truncated);

        let last = parse_directory_page(&json!({"entries": []}), 25).expect("empty last page");
        assert_eq!(last, DirectoryPage::default());
    }

    #[test]
    fn malformed_answers_are_refused_rather_than_repaired() {
        let long_name = "n".repeat(MAX_NAME_CHARS + 1);
        let long_token = "t".repeat(MAX_TOKEN_BYTES + 1);
        for (bad, why) in [
            (json!({}), "entries missing"),
            (json!({"entries": {}}), "entries not an array"),
            (json!({"entries": [{"name": "x"}]}), "source missing"),
            (
                json!({"entries": [{"source": "", "name": "x"}]}),
                "source empty",
            ),
            (
                json!({"entries": [{"source": long_token, "name": "x"}]}),
                "source too long",
            ),
            (json!({"entries": [{"source": "s"}]}), "name missing"),
            (
                json!({"entries": [{"source": "s", "name": "   "}]}),
                "name blank",
            ),
            (
                json!({"entries": [{"source": "s", "name": "a\nb"}]}),
                "name has a control",
            ),
            (
                json!({"entries": [{"source": "s", "name": long_name}]}),
                "name too long",
            ),
            (
                json!({"entries": [{"source": "s", "name": "x", "registered_channel_id": "../x"}]}),
                "registered id not path-safe",
            ),
            (
                json!({"entries": [{"source": "s", "name": "x", "registered_channel_id": 7}]}),
                "registered id not a string",
            ),
            (json!({"entries": [], "next_cursor": ""}), "cursor empty"),
            (
                json!({"entries": [], "next_cursor": 3}),
                "cursor not a string",
            ),
            (
                json!({"entries": [], "truncated": "yes"}),
                "truncated not a boolean",
            ),
            (
                json!({"entries": [{"source": "a", "name": "a"}, {"source": "b", "name": "b"}]}),
                "more entries than requested",
            ),
        ] {
            assert!(
                matches!(parse_directory_page(&bad, 1), Err(ChatError::Shape(_))),
                "{why} must be refused"
            );
        }
    }
}
