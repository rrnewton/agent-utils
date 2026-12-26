//! The owner's own messages START read, as recorded state. `#549 own-read-stored`, after `#536
//! mark-own-messages-read`.
//!
//! # The rule
//!
//! There is one read bit per message, and it is this server's Done mark ([`StateStore::dismiss`]).
//! "Mark my own messages as read" decides only where that bit STARTS for a message of the owner's:
//!
//! 1. At the first sight of one of his messages here — pushed, polled, relisted, read for a page, or
//!    posted through this server — its bit is decided: Done if the setting is on, left unread if it
//!    is off. The owner, 2026-10-26: "it's just a question of whether the state starts as read or
//!    starts as unread when the message is ingested".
//! 2. Decided ONCE ([`StateStore::decide_own`] records it), never again: one he puts back stays
//!    unread across restarts, relists and re-reads, and Done, Undo and e work on his messages as on
//!    anyone's. Turning the setting on or off changes what happens to messages first seen from then
//!    on; "Apply to existing messages" ([`crate::ops::apply_own_read`]) marks his undone ones read
//!    once, on request.
//! 3. The marks it writes are held under the dismissal bound APART from the reader's own (see
//!    [`crate::store::Retention::max_dismissals`]), so a busy owner's own words never push out a
//!    mark he made himself.
//!
//! Every surface then reads the one bit: the to-do list, the page's counts, icons and thread cards,
//! and what an agent is told.
//!
//! # Where first sight is
//!
//! - **The live hub** notes every message it publishes for the first time ([`Sightings::note`],
//!   under its feed lock, never waiting), and [`run`] decides them in the background.
//! - **A write-scope read** of a window, a page or a timeline decides any message of his in it not
//!   decided yet ([`settle`]), after deciding whatever the hub has noted and not yet decided. So a
//!   message that arrived while this server was down is decided at the first read that meets it.
//! - **A post** through this server decides what it posted.
//!
//! A read-scope read writes no mark on its own account: it is answered as if the messages it meets
//! that are not decided yet were decided now, and the next write-scope read or the hub decides them
//! for real. (Before answering, any read lets the server decide what the hub has already queued:
//! those are the server's own sightings, not the reader's.) A surfacing it derives is noted in
//! this process all the same (`#3470`), since the reply that proved it may not be there next time.
//!
//! A decision needs the owner's settings: when they cannot be read, nothing is decided, and the next
//! sight decides. The record of decisions is bounded ([`crate::store::own_decided_bound`]), the
//! oldest messages going first; a message older than everything it holds is decided again at its
//! next sight.
//!
//! # Whose messages
//!
//! The accounts the page draws as his, by the page's precedence ([`Choice::owns`]):
//!
//! 1. the synced who-is-who choice (`vibe-talk.voice.identities`): an account he called "me" is his,
//!    and one he called anything else is not, whatever else says so;
//! 2. `[owner] user_ids` and every provider's `owner_user_id` ([`crate::owner::Owner::of`]), which
//!    the page is told too (`owner_author_ids` in the client configuration);
//! 3. the account this server posts as, and any message this server posted — his words, dictated or
//!    typed here — unless the configuration names that account as a coding agent
//!    (`coding_agent_user_ids`). The page draws such an account as his regardless; here, where the
//!    answer decides what an agent is told is waiting, agents posting through one shared account
//!    are not taken to be him.
//!
//! A message is decided the first time it is seen as HIS: one from an account he later calls "me"
//! is decided at the next sight after that.
//!
//! System traffic is the exception (`#3453 vibe-talk-system-messages`). A reply of his in a system
//! thread surfaces that thread first, by the strict inbound test, and whatever still stands as
//! system afterwards isn't decided at all — dropped rather than decided read, so a message that was
//! never recorded here gets decided normally at its first sight after the owner joins the thread.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::client_settings::SyncedSetting;
use crate::model::{ChannelId, Message, MessageId};
use crate::state::AppState;
use crate::store::{StateStore, StoreError};

/// The synced setting this follows: `"0"` is off, anything else or nothing at all is on.
pub const MARK_OWN_KEY: &str = "vibe-talk.voice.mark-own-read";

/// The synced who-is-who choice: a JSON object of account id to `"me"`, `"coder"`, `"human"` or
/// `"bot"`. `#488 slack-app-agents`.
pub const IDENTITY_KEY: &str = "vibe-talk.voice.identities";

/// The bucket of the who-is-who choice that is the owner.
const ME: &str = "me";

/// The owner's standing choices, as the synced settings hold them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// Whether his own messages start read.
    pub on: bool,
    /// Who is who: account id to bucket.
    pub identities: BTreeMap<String, String>,
}

impl Default for Choice {
    /// No setting held: on, as the page's default is, and nobody named.
    fn default() -> Self {
        Self {
            on: true,
            identities: BTreeMap::new(),
        }
    }
}

impl Choice {
    /// The choice the whole settings document holds.
    #[must_use]
    pub fn from_settings(settings: &[SyncedSetting]) -> Self {
        let mut choice = Self::default();
        for setting in settings {
            match setting.key.as_str() {
                MARK_OWN_KEY => choice.on = setting.value.as_deref() != Some("0"),
                IDENTITY_KEY => choice.identities = identities(setting.value.as_deref()),
                _ => {}
            }
        }
        choice
    }

    /// Whether `author_id` is one of his accounts (see the module documentation for the order).
    /// `posted_here` is whether this server posted the message.
    #[must_use]
    pub fn owns(&self, accounts: &Accounts, author_id: &str, posted_here: bool) -> bool {
        if author_id.is_empty() {
            return false;
        }
        if let Some(bucket) = self.identities.get(author_id) {
            return bucket == ME;
        }
        if accounts.owners.contains(author_id) {
            return true;
        }
        (posted_here || accounts.selves.contains(author_id)) && !accounts.agents.contains(author_id)
    }

    /// Whether an inbound message from `author_id` is the owner themselves
    /// joining a thread (`#3453 vibe-talk-system-messages`).
    ///
    /// Stricter than [`Choice::owns`] in the one way that matters here.
    /// `owns` counts anything this server posted and the account it posts
    /// as, so vibe-talk's own weekly root would surface its thread the
    /// moment it was posted. Agents and selves are therefore excluded
    /// first, before the synced choice gets a say: an owner who called a
    /// shared bot account "me" shouldn't have every agent answer surface
    /// the thread. What's left follows the usual order, the synced "me"
    /// and then the configured owners.
    ///
    /// The cost lands on a user-token deployment, where the owner's inbound
    /// reply comes from the self account and won't surface anything. A
    /// reply typed on the page still will, because the post path knows who
    /// asked for it and doesn't have to guess from an account.
    #[must_use]
    pub fn is_owner_inbound(&self, accounts: &Accounts, author_id: &str) -> bool {
        if author_id.is_empty()
            || accounts.agents.contains(author_id)
            || accounts.selves.contains(author_id)
        {
            return false;
        }
        match self.identities.get(author_id) {
            Some(bucket) => bucket == ME,
            None => accounts.owners.contains(author_id),
        }
    }

    /// Whether `message` is one of his whose read state this rule decides: his, not read as noise
    /// already (which says so for itself), and with an id the store can order.
    fn decides(&self, accounts: &Accounts, sighting: &Sighting) -> bool {
        !sighting.noise
            && sighting.id.numeric().is_some()
            && self.owns(accounts, &sighting.author_id, sighting.posted_here)
    }
}

/// The who-is-who choice as stored; a value that is not an object of strings is no choice at all,
/// as it is to the page.
fn identities(value: Option<&str>) -> BTreeMap<String, String> {
    value
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, serde_json::Value>>(raw).ok())
        .map(|held| {
            held.into_iter()
                .filter_map(|(id, bucket)| bucket.as_str().map(|bucket| (id, bucket.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// The accounts the configuration and the providers say things about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Accounts {
    /// `[owner] user_ids` and every provider's `owner_user_id`.
    pub owners: HashSet<String>,
    /// Every provider's `coding_agent_user_ids`.
    pub agents: HashSet<String>,
    /// The accounts this server posts as, where known.
    pub selves: HashSet<String>,
}

impl Accounts {
    /// The configured accounts of `config`, and `selves`, the accounts this server posts as.
    #[must_use]
    pub fn of(config: &crate::config::Config, selves: impl IntoIterator<Item = String>) -> Self {
        let agents = config
            .providers
            .iter()
            .flat_map(|p| p.coding_agent_user_ids.iter())
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        Self {
            owners: owner_ids(config).into_iter().collect(),
            agents,
            selves: selves.into_iter().filter(|id| !id.is_empty()).collect(),
        }
    }
}

/// The owner's configured accounts, `[owner] user_ids` first and then each provider's
/// `owner_user_id`, each once, in that order. What the page is told as `owner_author_ids`.
#[must_use]
pub fn owner_ids(config: &crate::config::Config) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in config
        .owner
        .user_ids
        .iter()
        .map(String::as_str)
        .chain(config.providers.iter().filter_map(|p| p.owner_user_id()))
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if !ids.iter().any(|held| held == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

/// The owner's choice as last read from the store.
#[derive(Default)]
pub struct OwnRead {
    /// `None` until read, and again whenever the settings change or are purged: the next ask
    /// reads the store afresh. A generation, moved by every change, keeps a read that was on its
    /// way back when a change landed from filing its older answer.
    choice: Mutex<(Option<Choice>, u64)>,
    /// Set once by the first ask that finds no store at all, so such a server is not asked again.
    unavailable: OnceLock<()>,
    /// Held while a decision is written, and by a put back ([`crate::ops::restore`]) while it
    /// deletes: a decision of a message already on its way to the store cannot land after the
    /// owner put that message back, and mark it Done again. `#549 own-read-stored`.
    deciding: tokio::sync::Mutex<()>,
}

impl OwnRead {
    /// The owner's synced settings changed, or were purged: forget the choice held, so the next
    /// ask reads it afresh.
    pub fn forget(&self) {
        let mut held = self
            .choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.0 = None;
        held.1 = held.1.wrapping_add(1);
    }

    /// The owner's choice: read from the store the first time it is wanted, and kept until the
    /// settings change. A store that cannot be read gives the default — on, nobody named — for this
    /// ask, which is what a page with nothing synced does, and is asked again next time.
    pub async fn choice(&self, store: &dyn StateStore) -> Choice {
        self.read_choice(store).await.unwrap_or_default()
    }

    /// [`OwnRead::choice`], or `None` when the store failed to answer: a decision that is written
    /// once and never again must not be made from a default stood in for a failed read. A server
    /// with no store at all has the default, and has nothing to write a decision in either.
    pub(crate) async fn read_choice(&self, store: &dyn StateStore) -> Option<Choice> {
        let generation = {
            let held = self
                .choice
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(choice) = &held.0 {
                return Some(choice.clone());
            }
            held.1
        };
        if self.unavailable.get().is_some() {
            return Some(Choice::default());
        }
        let choice = match store.client_settings().await {
            Ok(settings) => Choice::from_settings(&settings),
            Err(crate::store::StoreError::Unavailable(_)) => {
                let _ = self.unavailable.set(());
                return Some(Choice::default());
            }
            Err(_) => return None,
        };
        let mut held = self
            .choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Filed only if nothing changed while the store was read; otherwise the next ask reads again.
        if held.1 == generation {
            held.0 = Some(choice.clone());
        }
        Some(choice)
    }

    /// Hold off every decision while `restore` runs: see `deciding`.
    pub async fn hold_decisions(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.deciding.lock().await
    }
}

/// One message as first seen: what deciding its read state asks of it.
///
/// The thread travels with the sighting (`#3453`) because the hub notes one under its feed lock,
/// where nothing may wait for a lookup. So does the week a root's title proved, and only that: a
/// polled weekly root can reach the background decision before any read or stream has recorded its
/// title, and a sighting that knew only a thread id would decide the root read before anybody knew
/// it was infrastructure.
#[derive(Clone, Debug)]
struct Sighting {
    id: MessageId,
    author_id: String,
    noise: bool,
    posted_here: bool,
    thread: Option<String>,
    is_root: bool,
    root_message_id: Option<MessageId>,
    definition_week: Option<String>,
}

impl Sighting {
    fn of(message: &Message, posted_here: bool) -> Self {
        let thread = message.thread.as_ref();
        Self {
            id: message.id.clone(),
            author_id: message.author_id.as_str().to_owned(),
            noise: message.noise,
            posted_here,
            thread: thread.map(|thread| thread.id.clone()),
            is_root: thread.is_some_and(|thread| thread.is_root),
            root_message_id: thread.and_then(|thread| thread.root_message_id.clone()),
            // A threadless root counts (`#3470` cold review): the typed
            // entry point already refuses a reply, so gating on a thread
            // record here only lost exactly the root Discord brings
            // before a thread exists.
            definition_week: crate::system_threads::definition_week_of_root(message),
        }
    }
}

/// How many messages the live hub may have noted and not yet had decided. Past it the oldest is
/// let go; the next write-scope read that meets it decides it instead.
const MAX_WAITING: usize = 4_096;

/// The messages the live hub published for the first time, waiting for [`run`] to decide their
/// read state. `#549 own-read-stored`.
///
/// Noted under the hub's feed lock, so [`Sightings::note`] takes one brief lock of its own and never
/// waits; the store is written in the background.
#[derive(Debug, Default)]
pub struct Sightings {
    waiting: Mutex<VecDeque<(ChannelId, Sighting)>>,
    wake: tokio::sync::Notify,
}

impl Sightings {
    /// The hub published `message` to `channel` for the first time; `self_posted` is whether this
    /// server posted it.
    pub fn note(&self, channel: &ChannelId, message: &Message, self_posted: bool) {
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.push_back((channel.clone(), Sighting::of(message, self_posted)));
            while waiting.len() > MAX_WAITING {
                waiting.pop_front();
            }
        }
        self.wake.notify_one();
    }

    fn take(&self) -> Vec<(ChannelId, Sighting)> {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Put back sightings a decision could not be made for, ahead of newer ones, so the next
    /// note, read or post that wakes [`run`] decides them then. `#1881 vibe-talk-own-messages-read-on-arrival`:
    /// a sighting taken while the settings could not be read used to be dropped with the failed
    /// decision, and an own message the hub had ingested stayed unread until a write-scope read
    /// happened to meet it again — after a restart, possibly never.
    fn restore(&self, items: Vec<(ChannelId, Sighting)>) {
        if items.is_empty() {
            return;
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let mut restored: VecDeque<(ChannelId, Sighting)> = items.into_iter().collect();
        restored.append(&mut waiting);
        while restored.len() > MAX_WAITING {
            restored.pop_back();
        }
        *waiting = restored;
        drop(waiting);
        self.wake.notify_one();
    }
}

/// Decide, in the background, the read state of every message of his the live hub publishes for
/// the first time. Spawned once at startup.
pub async fn run(state: AppState) {
    let sightings = std::sync::Arc::clone(state.live.own_sightings());
    loop {
        sightings.wake.notified().await;
        decide_waiting(&state).await;
    }
}

/// Decide whatever the live hub has noted and not yet had decided. Sightings a decision
/// could not be made for — the settings unreadable, the store refusing — are put back, not
/// dropped: the hub's first sight of a message happens once, and losing it left the message
/// undecided until an unrelated write-scope read met it (`#1881`).
pub async fn decide_waiting(state: &AppState) {
    let waiting = state.live.own_sightings().take();
    if waiting.is_empty() {
        return;
    }
    let mut by_channel: BTreeMap<ChannelId, Vec<Sighting>> = BTreeMap::new();
    for (channel, sighting) in waiting {
        by_channel.entry(channel).or_default().push(sighting);
    }
    for (channel, sightings) in by_channel {
        if decide(state, true, &channel, &sightings, None)
            .await
            .is_none()
        {
            let back: Vec<(ChannelId, Sighting)> = sightings
                .into_iter()
                .map(|s| (channel.clone(), s))
                .collect();
            state.live.own_sightings().restore(back);
        }
    }
}

/// The messages among `messages`, read for `caller` in `channel`, that are Done in this answer
/// because their first read state was decided now: the owner's own, first seen here, while "Mark my
/// own messages as read" is on. A caller adds them to the store's Done marks it read, before or
/// after this, so a read is never answered without the marks its own first sight wrote.
///
/// With write scope the decision is recorded, once ([`StateStore::decide_own`]); with read scope
/// nothing is written, and the messages not yet decided are answered as if decided now. Whatever
/// the live hub has noted is decided first, so a read never answers ahead of a message the hub saw.
///
/// A caller holding the request's classification passes it (`#3470` cold review): settling used
/// to resolve a second view, which could write a mark the request's own view would have refused
/// and made every timeline pay for the whole resolution twice. Sightings still teach that clone
/// what they prove before anything is decided.
pub async fn settle(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    messages: &[Message],
    classification: Option<&crate::classification::Classification>,
) -> HashSet<MessageId> {
    // `#2060` follow-up: a test read decides nothing (its reads also
    // never reach here with a fill grant, but the skip is explicit).
    if caller == crate::auth::Scope::TestRead {
        return HashSet::new();
    }
    decide_waiting(state).await;
    let sightings: Vec<Sighting> = messages
        .iter()
        .map(|message| Sighting::of(message, state.live.is_self_posted(&message.id)))
        .collect();
    // A decision that could not be made answers nothing now; the messages stay undecided in
    // the store, so the next sight — a read, a post, the hub deciding again — decides them.
    decide(
        state,
        caller >= crate::auth::Scope::Write,
        channel,
        &sightings,
        classification.cloned(),
    )
    .await
    .unwrap_or_default()
}

/// Decide what this server just posted to `channel`.
pub async fn settle_posted(state: &AppState, channel: &ChannelId, posted: &[Message]) {
    let sightings: Vec<Sighting> = posted
        .iter()
        .map(|message| Sighting::of(message, true))
        .collect();
    decide(state, true, channel, &sightings, None).await;
}

/// Decide the first read state of each of `sightings` that is his and not decided yet, recording it
/// when `write`, and answer those that are Done because of it. `None` when no decision could be
/// made — the settings did not answer, the channel couldn't be classed, or the store refused —
/// so the caller can keep the sightings for the next sight instead of losing them (`#1881`). A store that is absent
/// (Unavailable) still decides: it answers an empty record, and has no Done at all.
async fn decide(
    state: &AppState,
    write: bool,
    channel: &ChannelId,
    sightings: &[Sighting],
    provided: Option<crate::classification::Classification>,
) -> Option<HashSet<MessageId>> {
    if sightings.is_empty() {
        return Some(HashSet::new());
    }
    let Some(choice) = state.own_read.read_choice(state.store.as_ref()).await else {
        // The settings did not answer: nothing is decided now; the next sight decides.
        return None;
    };
    let accounts = accounts_of(state);
    // `#3453`: classification before ownership, and surfacing before either
    // is acted on. A read that fails here answers `None` for the settings'
    // reason, so `decide_waiting` puts the sightings back rather than
    // losing them; a disabled store is title-only, and a read-scope call
    // surfaces in memory rather than recording anything. Read scope is the
    // only `false` that reaches here, since `settle` returns early for the
    // test credential and the server's own settling always writes, so the
    // pair below never has to name [`crate::ops::Writes::Nothing`].
    let writes = if write {
        crate::ops::Writes::Store
    } else {
        crate::ops::Writes::Memory
    };
    let mut classification = match provided {
        Some(classification) => classification,
        None => match crate::ops::resolved_classification(state, channel, writes).await {
            Ok(classification) => classification,
            Err(error) => {
                tracing::warn!(channel = %channel, %error, "could not read the channel's classification");
                return None;
            }
        },
    };
    // Joins first, then roots, so a root and a reply noted in either
    // order meet (`#3470` cold review). A threadless root files by its
    // own id where no join names it yet, which is what keeps the server's
    // own weekly root from being decided Done.
    for sighting in sightings {
        if let (Some(thread), Some(root)) = (&sighting.thread, &sighting.root_message_id) {
            if let Err(error) = classification
                .observe_thread_root(&*state.store, thread, root, write)
                .await
            {
                note_failure(channel, &error, "record a join a sighting proved");
                return None;
            }
        }
    }
    for sighting in sightings {
        let Some(week) = &sighting.definition_week else {
            continue;
        };
        let taught = match &sighting.thread {
            Some(thread) => {
                classification
                    .observe_definition_root(
                        &*state.store,
                        thread,
                        week,
                        Some(sighting.id.clone()),
                        write,
                    )
                    .await
            }
            None => {
                classification
                    .observe_definition_root_only(&*state.store, &sighting.id, week, write)
                    .await
            }
        };
        if let Err(error) = taught {
            note_failure(channel, &error, "record a system thread a sighting proved");
            return None;
        }
    }
    if classification.has_system() && accounts_for_surfacing(state, channel).is_some() {
        // A reply counts and a root doesn't, as everywhere: an owner-authored
        // root shouldn't hide and unhide itself in one decision. What this
        // server posted is out too, since the post path knows who asked for
        // it and an echo of it doesn't.
        let mut wanted: Vec<String> = Vec::new();
        for sighting in sightings {
            let Some(thread) = &sighting.thread else {
                continue;
            };
            let Some(row) = classification.system_row(thread) else {
                continue;
            };
            if sighting.is_root
                || sighting.posted_here
                || row.root_message_id.as_ref() == Some(&sighting.id)
                || !choice.is_owner_inbound(&accounts, &sighting.author_id)
            {
                continue;
            }
            if !wanted.contains(thread) {
                wanted.push(thread.clone());
            }
        }
        let mut surfaced = Vec::new();
        for thread in wanted {
            match classification
                .surface_thread(&*state.store, &thread, write)
                .await
            {
                Ok(true) => surfaced.push(thread),
                Ok(false) => {}
                Err(error) => {
                    note_failure(channel, &error, "surface a system thread the owner joined");
                    return None;
                }
            }
        }
        // Settling notes what it surfaced itself (`#3470` delta review).
        // Real callers usually surface before they settle, but the ones
        // holding no view of their own don't, and without a store even a
        // writing call is memory-only here: the clone came back ordinary
        // and nothing in the process knew why, so deleting the owner's
        // reply re-hid the exchange.
        crate::ops::note_inbound_surfacing(state, channel, &classification, &surfaced, writes);
    }
    let mut his: Vec<MessageId> = sightings
        .iter()
        // Still system, so no read state at all. Dropped rather than
        // decided, which is what leaves the first sight after surfacing
        // free to decide it normally. A transcript this view can place
        // gets the same answer (`#3470`): asking only the system half
        // let a trace whose store row was standing take marks and decided
        // rows nothing later removes. What a sighting can't answer for
        // stands as the issue names it, since it carries a definition week
        // and no trace class, so a trace this view can't place can still be
        // decided here — a threadless root settled alone included, whose
        // thread may be recorded while the join isn't anywhere the view
        // can answer for, since the store's transcript row carries no root.
        .filter(|sighting| {
            !classification.is_system_row(sighting.thread.as_deref(), sighting.id.as_str())
                && !classification
                    .is_transcript_row(sighting.thread.as_deref(), sighting.id.as_str())
        })
        .filter(|sighting| choice.decides(&accounts, sighting))
        .map(|sighting| sighting.id.clone())
        .collect();
    his.sort();
    his.dedup();
    if his.is_empty() {
        return Some(HashSet::new());
    }
    let decided: HashSet<MessageId> = match state.store.own_decided(channel, &his).await {
        Ok(decided) => decided.into_iter().collect(),
        Err(error) => {
            note_failure(
                channel,
                &error,
                "read which of the owner's messages were decided",
            );
            // No store at all is a settled answer of nothing; a refused read is not.
            return match error {
                StoreError::Unavailable(_) => Some(HashSet::new()),
                _ => None,
            };
        }
    };
    let undecided: Vec<MessageId> = his.into_iter().filter(|id| !decided.contains(id)).collect();
    if undecided.is_empty() {
        return Some(HashSet::new());
    }
    if !write {
        return Some(if choice.on {
            undecided.into_iter().collect()
        } else {
            HashSet::new()
        });
    }
    let _deciding = state.own_read.hold_decisions().await;
    if choice.on {
        // `#3453`: a legacy mark on a message first decided after its thread
        // surfaced would keep its old instant through `decide_own`, so this
        // read would answer it read and every later one wouldn't. The same
        // renewal a dismissal gets also holds an automatic mark past the
        // millisecond the thread surfaced in.
        let targets: Vec<(MessageId, Option<String>)> = undecided
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    sightings
                        .iter()
                        .find(|sighting| &sighting.id == id)
                        .and_then(|sighting| sighting.thread.clone()),
                )
            })
            .collect();
        if let Err(error) =
            crate::ops::renew_stale_dismissals(state, channel, &classification, &targets).await
        {
            note_failure(channel, &error, "renew a stale mark before deciding");
            return match error {
                StoreError::Unavailable(_) => Some(HashSet::new()),
                _ => None,
            };
        }
    }
    match state.store.decide_own(channel, &undecided, choice.on).await {
        Ok(fresh) if choice.on => Some(fresh.into_iter().collect()),
        Ok(_) => Some(HashSet::new()),
        Err(error) => {
            note_failure(
                channel,
                &error,
                "record the first read state of the owner's messages",
            );
            match error {
                StoreError::Unavailable(_) => Some(HashSet::new()),
                _ => None,
            }
        }
    }
}

/// Log a store failure, but not the absence of a store, which is a deployment's choice.
fn note_failure(channel: &ChannelId, error: &StoreError, what: &str) {
    if !matches!(error, StoreError::Unavailable(_)) {
        tracing::warn!(channel = %channel, %error, "could not {what}");
    }
}

/// [`accounts_of`] for a once-only question about `channel`, or `None`
/// while its provider hasn't learned the account it posts as (`#3470`
/// cold review). After a restart, a cache-first read before Slack's
/// `auth.test` lands could see this server's own request as the owner's
/// reply and surface the thread for good; waiting costs one read. A
/// provider that names no self at all doesn't block anything, since
/// waiting wouldn't help.
pub(crate) fn accounts_for_surfacing(state: &AppState, channel: &ChannelId) -> Option<Accounts> {
    let pending = state
        .providers
        .client_for(channel)
        .is_some_and(|client| client.self_author() == crate::chat::SelfAuthor::Pending);
    (!pending).then(|| accounts_of(state))
}

/// The configured accounts, and the accounts this server posts as.
///
/// The selves come from [`crate::chat::ChatClient::self_author`] rather
/// than `self_author_id` (`#3470` delta review). The Discord-protocol
/// client's id reads its token alone, while its self also takes an
/// identity read that already landed, so a client whose token carries no
/// snowflake — pending until that read, or a bridge that was never pending
/// at all — would otherwise lift the surfacing gate onto accounts that
/// don't name the bot. The strict inbound test would then read the bot's
/// own answer as the owner's wherever the owner side names that account,
/// and surfacing is terminal where a store stands. Own-read takes the
/// same accounts, which is what makes a learned self's ordinary messages
/// start Done exactly as a token-known one's do.
pub(crate) fn accounts_of(state: &AppState) -> Accounts {
    let selves = state
        .providers
        .entries()
        .iter()
        .filter_map(|entry| entry.client.self_author().id().map(str::to_owned))
        .chain(state.chat.self_author().id().map(str::to_owned));
    Accounts::of(&state.config, selves)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(key: &str, value: Option<&str>) -> SyncedSetting {
        SyncedSetting {
            key: key.to_owned(),
            value: value.map(str::to_owned),
            updated_ms: 1,
        }
    }

    fn accounts() -> Accounts {
        Accounts {
            owners: ["U0OWNER".to_owned()].into(),
            agents: ["U0APP".to_owned()].into(),
            selves: ["U0BRIDGE".to_owned(), "U0APP".to_owned()].into(),
        }
    }

    #[test]
    fn the_setting_is_on_unless_it_says_zero() {
        assert!(Choice::from_settings(&[]).on);
        assert!(Choice::from_settings(&[setting(MARK_OWN_KEY, Some("1"))]).on);
        assert!(Choice::from_settings(&[setting(MARK_OWN_KEY, None)]).on);
        assert!(!Choice::from_settings(&[setting(MARK_OWN_KEY, Some("0"))]).on);
    }

    #[test]
    fn whose_messages_follows_the_pages_precedence() {
        let choice = Choice::from_settings(&[setting(
            IDENTITY_KEY,
            Some(r#"{"U0PERSON":"me","U0OWNER":"human","U0BRIDGE":"coder","U0X":7}"#),
        )]);
        let accounts = accounts();
        // The reader's word first, either way.
        assert!(choice.owns(&accounts, "U0PERSON", false));
        assert!(!choice.owns(&accounts, "U0OWNER", false));
        assert!(!choice.owns(&accounts, "U0BRIDGE", true));
        let plain = Choice::default();
        // The configured owner, the account this server posts as, and what it posted.
        assert!(plain.owns(&accounts, "U0OWNER", false));
        assert!(plain.owns(&accounts, "U0BRIDGE", false));
        assert!(plain.owns(&accounts, "U0ELSE", true));
        // Never a named coding agent, though this server posts through the same account.
        assert!(!plain.owns(&accounts, "U0APP", true));
        assert!(!plain.owns(&accounts, "U0ELSE", false));
        assert!(!plain.owns(&accounts, "", true));
        // A bucket that is not a string is no choice.
        assert!(!choice.owns(&accounts, "U0X", false));
    }

    #[test]
    fn an_inbound_owner_is_never_this_server_or_a_named_agent() {
        // `#3453`: the shared bot account is synced as "me" here, which is
        // exactly the deployment where `owns` would surface a system thread
        // on an agent's answer.
        let choice = Choice::from_settings(&[setting(
            IDENTITY_KEY,
            Some(r#"{"U0PERSON":"me","U0BRIDGE":"me","U0APP":"me","U0OWNER":"human"}"#),
        )]);
        let accounts = accounts();
        assert!(
            choice.is_owner_inbound(&accounts, "U0PERSON"),
            "the synced me"
        );
        assert!(
            !choice.is_owner_inbound(&accounts, "U0BRIDGE"),
            "a self account called me is still this server posting"
        );
        assert!(
            !choice.is_owner_inbound(&accounts, "U0APP"),
            "a named coding agent called me is still an agent"
        );
        assert!(
            !choice.is_owner_inbound(&accounts, "U0OWNER"),
            "the synced choice beats the configuration, either way"
        );
        let plain = Choice::default();
        assert!(
            plain.is_owner_inbound(&accounts, "U0OWNER"),
            "a configured owner"
        );
        assert!(!plain.is_owner_inbound(&accounts, "U0BRIDGE"));
        assert!(!plain.is_owner_inbound(&accounts, "U0APP"));
        assert!(!plain.is_owner_inbound(&accounts, "U0ELSE"));
        assert!(!plain.is_owner_inbound(&accounts, ""));
        // A configured owner who is also the account this server posts as
        // doesn't surface inbound: that's the user-token cost, and the page
        // post path is what covers it.
        let user_token = Accounts {
            owners: ["U0BRIDGE".to_owned()].into(),
            ..accounts
        };
        assert!(!plain.is_owner_inbound(&user_token, "U0BRIDGE"));
    }

    #[tokio::test]
    async fn a_change_of_the_settings_is_read_afresh() {
        let store = crate::store::fake::FakeStore::default();
        store
            .apply_client_settings(&[(MARK_OWN_KEY.to_owned(), Some("0".to_owned()))], &[])
            .await
            .expect("stored");
        let own = OwnRead::default();
        assert!(!own.choice(&store).await.on);
        // Turned on again: the held choice is forgotten, and the next ask reads the store.
        store
            .apply_client_settings(&[(MARK_OWN_KEY.to_owned(), Some("1".to_owned()))], &[])
            .await
            .expect("stored");
        own.forget();
        assert!(own.choice(&store).await.on);
    }
    #[tokio::test]
    async fn system_traffic_is_dropped_rather_than_decided_and_his_reply_surfaces_it() {
        // `#3453`. The request this server posts through the shared bot
        // account would otherwise start Done as his words, and a decision
        // recorded then couldn't be taken back when he joined the thread.
        let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
        let (state, _fake, store) = crate::testing::state_with_store_from_toml(&text);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let in_weekly = |id: &str, content: &str, is_root: bool| {
            let mut message = crate::cache::fixtures::message(id, "someone", content, 1_000);
            message.author_id = crate::model::UserId("U0OWNER".to_owned());
            message.thread = Some(crate::threads::MessageThread {
                class: None,
                system: None,
                hue: None,
                display_name: None,
                summary: None,
                id: "weekly".to_owned(),
                root_message_id: Some(MessageId("100".to_owned())),
                is_root,
                broadcast: false,
                reply_count: Some(2),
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
            message
        };
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let root = in_weekly("100", &title, true);
        let request = in_weekly("101", "definition request", false);
        // A polled title root nobody has recorded yet. The week travels with
        // the sighting, so the background decision records the thread
        // instead of deciding its root read first.
        state.live.publish(&channel, root.clone());
        decide_waiting(&state).await;
        assert!(
            store
                .system_thread(&channel, "weekly")
                .await
                .expect("reads")
                .is_some(),
            "a polled title root wasn't recorded"
        );
        // This server's own request, his by the account it posts through and
        // by having been posted here, surfaces nothing and starts nowhere.
        settle_posted(&state, &channel, std::slice::from_ref(&request)).await;
        let ids = [MessageId("100".to_owned()), MessageId("101".to_owned())];
        assert!(
            store
                .own_decided(&channel, &ids)
                .await
                .expect("reads")
                .is_empty(),
            "system traffic was decided"
        );
        assert!(store.dismissals(&channel).await.expect("reads").is_empty());

        // His reply surfaces the thread first, and because nothing was
        // decided while it was system, the same sight decides all of it
        // normally.
        let joined = in_weekly("102", "thanks", false);
        let done = settle(
            &state,
            crate::auth::Scope::Write,
            &channel,
            &[root, request, joined],
            None,
        )
        .await;
        assert!(
            store
                .system_thread(&channel, "weekly")
                .await
                .expect("reads")
                .is_some_and(|row| row.surfaced_ms.is_some()),
            "his reply didn't surface the thread"
        );
        assert_eq!(
            done.len(),
            3,
            "the surfaced thread wasn't decided normally: {done:?}"
        );

        // A store failure keeps a hub sighting, as a settings failure does.
        // The choice is held by now, so the armed failure lands on the
        // classification read.
        let mut ordinary = crate::cache::fixtures::message("200", "someone", "hello", 1_000);
        ordinary.author_id = crate::model::UserId("U0OWNER".to_owned());
        state.live.publish(&channel, ordinary);
        store.fail_next("the store is busy");
        decide_waiting(&state).await;
        assert!(
            !store
                .dismissals(&channel)
                .await
                .expect("reads")
                .contains(&MessageId("200".to_owned())),
            "a decision came out of a failed classification"
        );
        decide_waiting(&state).await;
        assert!(
            store
                .dismissals(&channel)
                .await
                .expect("reads")
                .contains(&MessageId("200".to_owned())),
            "a sighting a failed decision held wasn't decided at the next sight"
        );

        // Settling on its own, with no store and no view handed to it
        // (`#3470` delta review). Even a writing call is memory-only
        // there, and the clone it surfaced the thread in used to be the
        // only place that fact stood.
        let (mut bare, _fake, _store) = crate::testing::state_with_store_from_toml(&text);
        bare.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
        let done = settle(
            &bare,
            crate::auth::Scope::Write,
            &channel,
            &[
                in_weekly("100", &title, true),
                in_weekly("102", "thanks", false),
            ],
            None,
        )
        .await;
        assert!(
            done.is_empty(),
            "a server with no store has no Done to answer with"
        );
        assert_eq!(
            bare.live
                .surfaced_in_process(&channel)
                .iter()
                .map(|(thread, _)| thread.as_str())
                .collect::<Vec<_>>(),
            ["weekly"],
            "settling left its own surfacing unnoted"
        );
    }
}
