//! One channel's thread classification, resolved once. `#3453
//! vibe-talk-system-messages`.
//!
//! Every surface that has to keep transcripts or this server's own
//! infrastructure out of the way asks the same question, and until now each
//! one answered it for itself: the routes re-read every channel's transcript
//! index, only Slack and the live funnel derived a title, and the cache's
//! thread list dropped from a summary the class its root still carried. A
//! cached, backfilled or Discord root therefore stayed ordinary depending on
//! which door it came through. [`Classification`] is the one resolved view a
//! request or a stream loads, teaches with what it's holding, and then
//! stamps and excludes from.
//!
//! # Showing is not unclassing
//!
//! [`Classification::is_system`] takes no display flag, and that's the
//! load-bearing distinction. Showing system messages changes which rows a
//! page carries and what its row counts say; it shouldn't give the thread a
//! read state, an unread count or a fold. Only
//! [`Classification::excluded`] knows about the flag, because rows are the
//! one thing the flag is for.
//!
//! # What this server decides, and what it merely carries
//!
//! A transcript class may arrive on a message, since Slack's trace metadata
//! is evidence this server can't re-derive from text. A system stamp never
//! may. Only this server's store record and a title this module derives
//! itself class a thread as system, so a carried stamp is ignored here and
//! cleared by the stamp functions, quite apart from the scrubbing at ingest.
//! The one exception proves the rule: a copy the live hub holds can only
//! carry a stamp this server put there, so the live decisions may teach
//! that stamp back in memory
//! ([`Classification::observe_hub_stamp`]), where an ordinary read never
//! does and goes on following the copy's evidence instead.
//!
//! A thread can still earn both rows — a root edited between the two fixed
//! titles, a trace-classed reply in the weekly thread — and the system row
//! wins here, surfaced or not. Transcripts always leave a view, so letting
//! the transcript class stand would keep the thread hidden with system
//! messages shown and hidden again after the owner joined it, which is the
//! one thing surfacing has to undo. The stored transcript row stays where
//! it is; this view simply never holds the two together.
//!
//! # Loading fails closed, recording doesn't
//!
//! Loading a configured store that can't answer is an error, because
//! guessing empty would show infrastructure as ordinary work. A recording
//! is different: this view has already made the decision from evidence in
//! hand, so a write the store refuses — a full disk, one malformed
//! candidate naming an empty thread — leaves the decision standing in
//! memory, marked unrecorded so a later recording pass tries again, rather
//! than taking the whole channel away over a write nobody needed for this
//! answer.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::model::{ChannelId, Message, MessageId};
use crate::own_read::{Accounts, Choice};
use crate::store::{
    merge_system_thread, now_ms, StateStore, StoreError, SystemThreadRecord, SystemThreadRow,
    TranscriptThreadRow,
};
use crate::system_threads::{
    definition_week_of_root, definition_week_of_summary, held_name_of_summary, source_rank,
    HeldNameObservation, SystemThread,
};
use crate::threads::{MessageThread, ThreadSummary, TimelinePage};
use crate::transcripts::{class_of_title, ClassSource, ThreadClass};

/// The threads and roots one view leaves out.
///
/// Root message ids stand beside thread ids because an unanswered root has
/// no thread column in the message cache, and the weekly definition thread
/// is in precisely that state before the first request lands. A set of
/// thread ids alone would let layout count a root the timeline hides, which
/// is worse than either answer on its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Excluded {
    /// Threads left out whole, by thread id.
    pub thread_ids: HashSet<String>,
    /// Roots left out by their own message id, for rows that name no thread.
    pub root_message_ids: HashSet<String>,
}

impl Excluded {
    /// Whether nothing is left out, so a caller can skip a filter whole.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.thread_ids.is_empty() && self.root_message_ids.is_empty()
    }

    /// Whether `thread_id` is left out.
    #[must_use]
    pub fn contains_thread(&self, thread_id: &str) -> bool {
        self.thread_ids.contains(thread_id)
    }

    /// Whether `message_id` is a root left out by its own id.
    #[must_use]
    pub fn contains_root(&self, message_id: &str) -> bool {
        self.root_message_ids.contains(message_id)
    }

    /// Whether a row is left out, from the two things a held row knows about
    /// itself: its thread column, which an unanswered root doesn't have, and
    /// its own id.
    #[must_use]
    pub fn covers(&self, thread_id: Option<&str>, message_id: &str) -> bool {
        thread_id.is_some_and(|thread| self.contains_thread(thread))
            || self.contains_root(message_id)
    }

    /// Whether `message` is left out.
    #[must_use]
    pub fn excludes_message(&self, message: &Message) -> bool {
        self.covers(
            message.thread.as_ref().map(|thread| thread.id.as_str()),
            message.id.as_str(),
        )
    }

    /// The thread ids as a list, sorted so two identical views build
    /// identical queries.
    #[must_use]
    pub fn thread_id_list(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.thread_ids.iter().cloned().collect();
        ids.sort();
        ids
    }

    /// The root message ids as a list, sorted as [`Self::thread_id_list`] is.
    #[must_use]
    pub fn root_message_id_list(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.root_message_ids.iter().cloned().collect();
        ids.sort();
        ids
    }
}

/// Everything one channel's copy can teach a classification, in the shape
/// [`Classification::observe_copy_evidence`] takes it (`#3468`).
///
/// Tuples and summaries rather than the cache's own types, as the joins and
/// the carried transcript classes already were: this module stays free of
/// cache types, and the running server and the cache-only CLI can each
/// hand over what their own read of the file found without either one
/// inventing a second feeding order.
pub(crate) struct CopyEvidence<'a> {
    /// Whole roots whose text might be either fixed title, the weekly
    /// roots first.
    pub(crate) candidates: &'a [Message],
    /// The plausible held names as summaries a classifier can judge, each
    /// beside the root id its record names — a rootless summary can't
    /// carry that id, and the join shouldn't be lost with the root's text.
    pub(crate) held_names: &'a [(ThreadSummary, Option<MessageId>)],
    /// The transcript classes whole rows carry, as `(thread_id, class)`.
    pub(crate) transcripts: &'a [(String, ThreadClass)],
    /// The `(thread_id, root_id)` joins the thread records and the classed
    /// rows name.
    pub(crate) joins: &'a [(String, MessageId)],
}

/// One channel's classifications: what the store stood behind when it was
/// loaded, plus whatever the messages and summaries observed since taught
/// it.
///
/// Surfaced system threads keep their rows here rather than dropping to a
/// bare set of ids. The row is what says whether a root sighting still has a
/// fact to backfill, and it's what vetoes a title re-read hiding the thread
/// again; an id alone could do the second and guess at the first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Classification {
    channel: ChannelId,
    transcripts: BTreeMap<String, ThreadClass>,
    system: BTreeMap<String, SystemThreadRow>,
    surfaced: BTreeMap<String, SystemThreadRow>,
    /// Decisions this view made that no store holds yet, because the caller
    /// may not record or there was no store to record in. Without these, a
    /// later recording pass over the same view would see a sighting that
    /// changes nothing, skip its write, and leave the decision in memory.
    unrecorded_transcripts: HashSet<String>,
    unrecorded_system: HashSet<String>,
    /// Roots a provider brought without any thread record, by their own
    /// message id (`#3470`). The landed contract says such a root still
    /// counts, and nothing keyed on a thread id can hold it, so the view
    /// keeps it in memory alone, week and all where the sighting proved
    /// one: the week is what lets a later join promote it to an ordinary
    /// recordable row instead of a row that has forgotten which week it
    /// was for, while a root learned from a hub stamp alone carries no
    /// week, because a stamp doesn't. It never persists on its own,
    /// because there's no thread to record, and the moment anything names
    /// both halves — a reply, a summary, a cache record — the ordinary row
    /// takes over. A shown one carries its wire stamp on the message itself
    /// (`#3468`), since it has no thread record to carry one. One may stand beside an unsurfaced
    /// validated row that no weaker sighting may fill in, since that row
    /// can't answer for a bare copy of its root; it never stands beside a
    /// surfaced one.
    root_only: BTreeMap<String, RootOnly>,
    /// Transcript roots in that same state, by their own message id, with
    /// the class their whole title proved (`#3470`).
    ///
    /// A Discord root whose entries live in a thread the provider created
    /// apart from it arrives with no thread record, and an unanswered one
    /// has no thread at all yet. The first classes through the join a reply
    /// or a cache record names, whichever half this view met first; the
    /// second hides by its own id here, exactly as its weekly twin does,
    /// because a trace nobody has answered is still a trace and showing it
    /// would make the answer depend on whether the bridge had spoken yet.
    /// It can't join the Transcripts index in this state, since the index
    /// lists threads and there's no thread to open. The moment anything
    /// names both halves the ordinary class takes over, class kept, and a
    /// system row for that thread vetoes it as it vetoes any other
    /// transcript class.
    transcript_root_only: BTreeMap<String, ThreadClass>,
    /// Which thread each root this view has seen named belongs to, by root
    /// message id. A reply read before its root is ordinary provider state,
    /// and without this the root would arrive threadless and stay that way,
    /// so the join is remembered across observe calls and the later root
    /// promotes straight into its thread. The same joins name a transcript's
    /// root, which the store's transcript row doesn't carry, and fill the
    /// root a rootless summary couldn't name where a reply already did. A
    /// join classes nothing on its own.
    joins: BTreeMap<String, String>,
    /// Threads this view has seen where nothing has named their root yet:
    /// a reply whose copy carries no `root_message_id`, a rootless
    /// summary, or a store row missing its root (`#3468` review).
    ///
    /// Discord uses the starter message's id as the thread id, and a
    /// Discord-protocol bridge copy can keep that id while dropping the
    /// root field the native client always derives from it. The hub
    /// already places a threadless copy in the thread of its own id
    /// (`LiveHub::known_thread`), so this view makes the same join when
    /// the two halves meet, in either order: a stamped or titled root
    /// whose id is standing here lands in that thread, and a thread
    /// arriving after the root promotes the entry the root was holding.
    /// An explicit root always wins, because a join takes the thread out
    /// of here and nothing puts a joined thread back. Slack never needs
    /// this — its thread id is the root's `ts`, not the root's message
    /// id, and every reply derives `root_message_id` from that `ts` —
    /// and a bridge whose thread ids are opaque and whose replies name
    /// no root offers no link at all, which the hub-stamp documentation
    /// states as the residual rather than guessing around.
    rootless_threads: HashSet<String>,
}

/// A system root no thread has claimed yet: the stamp it earns, and the
/// week its title proved where one did, kept so promotion doesn't lose it.
///
/// The week is optional in the same shape the store's own row takes
/// (`SystemThreadRecord::week`), and for its reason. A hub stamp names a
/// kind and a source and no week, so a root egress learns from that stamp
/// alone has none to give; inventing one would put a date nobody proved
/// into the row a later join promotes, where `None` leaves the gap a
/// later sighting may still backfill. Nothing serializes this entry — it
/// lives in one view, in memory — so the optional week reaches the wire
/// nowhere.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RootOnly {
    system: SystemThread,
    week: Option<String>,
}

impl Classification {
    /// A channel with nothing classed. What an unavailable store answers,
    /// and a starting point a caller can still teach from the rows it holds.
    #[must_use]
    pub fn empty(channel: &ChannelId) -> Self {
        Self {
            channel: channel.clone(),
            transcripts: BTreeMap::new(),
            system: BTreeMap::new(),
            surfaced: BTreeMap::new(),
            unrecorded_transcripts: HashSet::new(),
            unrecorded_system: HashSet::new(),
            root_only: BTreeMap::new(),
            transcript_root_only: BTreeMap::new(),
            joins: BTreeMap::new(),
            rootless_threads: HashSet::new(),
        }
    }

    /// One channel's classification as the store stands behind it.
    ///
    /// A deployment with no store has nothing classed, which is a settled
    /// answer rather than a failure. Every other error propagates, because
    /// failing open here would show infrastructure exactly when something's
    /// already wrong — and it would show it as ordinary unread work, which
    /// is the state the whole feature exists to prevent.
    ///
    /// # Errors
    ///
    /// The store's own error, when a configured store can't answer.
    pub async fn load(store: &dyn StateStore, channel: &ChannelId) -> Result<Self, StoreError> {
        let transcripts = match store.channel_transcript_threads(channel).await {
            Ok(rows) => rows,
            Err(StoreError::Unavailable(_)) => return Ok(Self::empty(channel)),
            Err(error) => return Err(error),
        };
        let system = match store.system_threads(channel).await {
            Ok(rows) => rows,
            Err(StoreError::Unavailable(_)) => return Ok(Self::empty(channel)),
            Err(error) => return Err(error),
        };
        Ok(Self::from_rows(channel, transcripts, system))
    }

    /// One channel's classification from rows the caller already holds
    /// (`#3468`): [`Self::load`]'s placing, for a reader that took the
    /// rows from the store file read-only rather than through a
    /// [`StateStore`].
    ///
    /// The cache-only CLI is that reader. Opening the store the way the
    /// server does would create and migrate a file a local reader has no
    /// business touching, so the CLI reads the additive tables as they
    /// stand and hands the rows here. Placing them in one place is what
    /// keeps the system veto over a transcript class — and every other
    /// rule `place` states — the same offline as it is on the server. The
    /// caller owes this channel's rows alone; a row for another channel
    /// would class its thread here, since nothing in the view rechecks
    /// where a row came from.
    #[must_use]
    pub(crate) fn from_rows(
        channel: &ChannelId,
        transcripts: Vec<TranscriptThreadRow>,
        system: Vec<SystemThreadRow>,
    ) -> Self {
        let mut classification = Self::empty(channel);
        classification.transcripts = transcripts
            .into_iter()
            .map(|row| (row.thread_id, row.class))
            .collect();
        // A transcript row doesn't carry its root, and a system row the
        // `place` calls below file without one is in the same state: each
        // is a thread this view has seen whose root only its own id can
        // still name. A rooted system row takes its thread back out.
        classification.rootless_threads = classification.transcripts.keys().cloned().collect();
        for row in system {
            classification.place(row);
        }
        classification
    }

    /// Every thread this view already knows, of any class: what a resolver
    /// asks the copy for joins about (`#3468`), since a thread only a store
    /// row names may have its root named by a record alone.
    #[must_use]
    pub(crate) fn known_thread_ids(&self) -> Vec<String> {
        self.system_thread_ids()
            .into_iter()
            .chain(self.surfaced_thread_ids())
            .chain(self.transcript_thread_ids())
            .collect()
    }

    /// The classification one message needs, by point lookup (`#3453`).
    ///
    /// What live egress asks for. A view loaded once per stream would go
    /// stale the moment this server creates a weekly thread or an owner
    /// reply surfaces one mid-connection, while [`Self::load`] per message
    /// would reread the channel's whole transcript index for every frame of
    /// a replay burst. So a message naming its thread reads that thread's
    /// two rows, and only a root a provider brought without one scans the
    /// channel's system rows for its own id — weekly rows, not an index.
    /// The view holds nothing else, and a caller mustn't count from it.
    ///
    /// # Errors
    ///
    /// The store's own error, as [`Self::load`] gives it.
    pub async fn load_for_message(
        store: &dyn StateStore,
        channel: &ChannelId,
        message: &Message,
    ) -> Result<Self, StoreError> {
        let mut classification = Self::empty(channel);
        let Some(thread) = &message.thread else {
            let rows = match store.system_threads(channel).await {
                Ok(rows) => rows,
                Err(StoreError::Unavailable(_)) => return Ok(classification),
                Err(error) => return Err(error),
            };
            for row in rows {
                // The thread a rootless row names by the root's own id
                // counts beside the row naming the root itself (`#3468`
                // review): Discord's thread id is its starter's id, so a
                // surfaced row missing its root would otherwise let a
                // stamped copy of that root hide again at egress.
                if row.root_message_id.as_ref() == Some(&message.id)
                    || row.thread_id == message.id.as_str()
                {
                    classification.place(row);
                }
            }
            return Ok(classification);
        };
        match store.thread_class(channel, &thread.id).await {
            Ok(Some(class)) => {
                classification.transcripts.insert(thread.id.clone(), class);
                // As in `from_rows`: the row names no root, so its own id
                // is the only link a threadless root can still claim it
                // through. A rooted system row below takes it back out.
                classification.rootless_threads.insert(thread.id.clone());
            }
            Ok(None) => {}
            Err(StoreError::Unavailable(_)) => return Ok(classification),
            Err(error) => return Err(error),
        }
        match store.system_thread(channel, &thread.id).await {
            Ok(Some(row)) => classification.place(row),
            Ok(None) => {}
            Err(StoreError::Unavailable(_)) => return Ok(Self::empty(channel)),
            Err(error) => return Err(error),
        }
        Ok(classification)
    }

    /// Whether `thread_id` is unsurfaced system traffic.
    ///
    /// No display flag, deliberately: see the module documentation. A
    /// caller deciding rows wants [`Self::excluded`]; a caller deciding
    /// read state, unread counts, naming or a model window wants this one,
    /// whichever way the toggle stands.
    #[must_use]
    pub fn is_system(&self, thread_id: &str) -> bool {
        self.system.contains_key(thread_id)
    }

    /// Whether this view holds any unsurfaced system thread at all, so a
    /// caller can skip a cache lookup that couldn't drop anything.
    #[must_use]
    pub fn has_system(&self) -> bool {
        !self.system.is_empty() || !self.root_only.is_empty()
    }

    /// Whether this view holds any system row at all, surfaced included.
    /// What a mark filter gates on: a channel whose only system thread has
    /// surfaced is exactly the case a legacy mark resurrects in, so gating
    /// on [`Self::has_system`] would skip the filter where it's needed.
    #[must_use]
    pub fn has_system_rows(&self) -> bool {
        !self.system.is_empty() || !self.surfaced.is_empty() || !self.root_only.is_empty()
    }

    /// Whether any thread here has surfaced, so a dismissal writer can skip
    /// placing its ids when no mark could be stale.
    #[must_use]
    pub fn has_surfaced(&self) -> bool {
        !self.surfaced.is_empty()
    }

    /// Whether `thread_id` has a system row on either side of surfacing.
    /// Such a thread is never a transcript in this view, whatever class a
    /// copy of one of its messages still carries.
    #[must_use]
    pub fn has_system_row(&self, thread_id: &str) -> bool {
        self.system.contains_key(thread_id) || self.surfaced.contains_key(thread_id)
    }

    /// The system thread `message_id` roots, surfaced rows included, when a
    /// store row names that root or a join places a threadless root in a
    /// thread that has one. What a post answering a bare root id asks
    /// before it needs the cache to place the message.
    #[must_use]
    pub fn thread_of_root(&self, message_id: &str) -> Option<String> {
        self.system
            .values()
            .chain(self.surfaced.values())
            .find(|row| row.root_message_id.as_ref().map(MessageId::as_str) == Some(message_id))
            .map(|row| row.thread_id.clone())
            .or_else(|| {
                self.joins
                    .get(message_id)
                    .filter(|thread| self.has_system_row(thread))
                    .cloned()
            })
    }

    /// The thread a message stands in as this view knows it, and every
    /// root id that thread is known by (`#3468`).
    ///
    /// What a live connection keys its suppressed system traffic on. The
    /// copy alone isn't enough for that, because its halves arrive at
    /// different times: a stamped threadless root goes by hidden under
    /// its own id, and the owner's later reply names a thread and no
    /// root, so keys taken from each copy never meet and the reply goes
    /// out without the exchange ahead of it. This view does know the
    /// join by then, through a reply, a record or a row, so the identity
    /// comes from it rather than from comparing a thread id with a root
    /// id — a record can just as well join that root to a thread named
    /// nothing like it.
    ///
    /// The roots stay plural for the same reason. A validated row may
    /// refuse the root a join proves, and a stale join can stand beside
    /// a corrected one, so picking one root first would drop whichever
    /// half an earlier frame was noted under.
    #[must_use]
    pub(crate) fn system_identity(&self, message: &Message) -> (Option<String>, BTreeSet<String>) {
        let mut roots = BTreeSet::new();
        let thread = match &message.thread {
            Some(thread) => {
                if thread.is_root {
                    roots.insert(message.id.as_str().to_owned());
                } else if let Some(root) = &thread.root_message_id {
                    roots.insert(root.as_str().to_owned());
                }
                Some(thread.id.clone())
            }
            None => {
                // A threadless message names itself as the root, which is
                // the only identity a root-only decision has.
                roots.insert(message.id.as_str().to_owned());
                self.joins
                    .get(message.id.as_str())
                    .cloned()
                    .or_else(|| self.thread_of_root(message.id.as_str()))
            }
        };
        if let Some(thread_id) = &thread {
            if let Some(root) = self
                .system_row(thread_id)
                .or_else(|| self.surfaced_row(thread_id))
                .and_then(|row| row.root_message_id.as_ref())
            {
                roots.insert(root.as_str().to_owned());
            }
            roots.extend(
                self.joins
                    .iter()
                    .filter(|(_, joined)| *joined == thread_id)
                    .map(|(root, _)| root.clone()),
            );
        }
        (thread, roots)
    }

    /// The classed roots no thread has claimed in this view yet, weekly and
    /// transcript alike, sorted by id. What a resolver asks the message
    /// cache to join from its thread records
    /// ([`Self::observe_thread_root`]): a reply the copy holds wrote a
    /// record naming both halves, even where no read in hand carries the
    /// reply itself.
    #[must_use]
    pub fn root_only_message_ids(&self) -> Vec<MessageId> {
        let mut ids: Vec<MessageId> = self
            .root_only
            .keys()
            .chain(self.transcript_root_only.keys())
            .map(|id| MessageId(id.clone()))
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// The thread a root belongs to where a join names both halves, however
    /// the row standing for either half records it. Every row accessor below
    /// asks this beside the row's own thread and root, since a validated
    /// system row may refuse the root a join proves and a transcript row
    /// doesn't carry one at all (`#3470`).
    fn joined_thread(&self, message_id: &str) -> Option<&str> {
        self.joins.get(message_id).map(String::as_str)
    }

    /// Whether `thread_id` was system until the owner joined it. Such a
    /// thread is ordinary in every respect; the row stays only so a title
    /// re-read can't hide it and the week's thread stays findable.
    #[must_use]
    pub fn is_surfaced(&self, thread_id: &str) -> bool {
        self.surfaced.contains_key(thread_id)
    }

    /// Whether `thread_id` is an agent transcript.
    #[must_use]
    pub fn is_transcript(&self, thread_id: &str) -> bool {
        self.transcripts.contains_key(thread_id)
    }

    /// Whether `message` stands in unsurfaced system traffic, by its thread
    /// or by being a system root a provider brought without one.
    #[must_use]
    pub fn is_system_message(&self, message: &Message) -> bool {
        self.system_stamp(message).is_some()
    }

    /// Whether a held row is system traffic, from the two things it knows
    /// about itself. What a caller holding bare ids and a cache mapping
    /// asks, where there's no whole message to stamp.
    #[must_use]
    pub fn is_system_row(&self, thread_id: Option<&str>, message_id: &str) -> bool {
        self.system_stamp_row(thread_id, message_id).is_some()
    }

    /// The system stamp a held row earns, from the two things it knows about
    /// itself: its thread's, the thread a join puts its root in, or the row
    /// whose root it is. What a message pin asks, since its snapshot holds
    /// ids rather than a whole message.
    #[must_use]
    pub fn system_stamp_row(
        &self,
        thread_id: Option<&str>,
        message_id: &str,
    ) -> Option<SystemThread> {
        if let Some(row) = thread_id
            .and_then(|thread| self.system.get(thread))
            .or_else(|| {
                self.joined_thread(message_id)
                    .and_then(|t| self.system.get(t))
            })
        {
            return Some(row.system.clone());
        }
        self.system
            .values()
            .find(|row| row.root_message_id.as_ref().map(MessageId::as_str) == Some(message_id))
            .map(|row| row.system.clone())
            .or_else(|| {
                self.root_only
                    .get(message_id)
                    .map(|root| root.system.clone())
            })
    }

    /// The system stamp a row earns from every thread a copy places it
    /// in (`#3468` review), where [`Self::system_stamp_row`] takes the
    /// one thread a whole message carries.
    ///
    /// A held root with no column can stand in several threads at once —
    /// its `extra`, and every record naming it — and the server's layout
    /// leaves the row out where any of those threads is excluded, so any
    /// of them classing it is enough here too. Picking one placement
    /// first is what let an ordinary record carry a root, unmarked, for
    /// a hidden thread beside it. The join, a row naming the root and a
    /// root no thread has claimed answer after the placements, for a
    /// copy that places the row nowhere the classification didn't
    /// already know better.
    #[must_use]
    pub(crate) fn system_stamp_placed(
        &self,
        threads: &[String],
        message_id: &str,
    ) -> Option<SystemThread> {
        threads
            .iter()
            .find_map(|thread| self.system.get(thread))
            .map(|row| row.system.clone())
            .or_else(|| self.system_stamp_row(None, message_id))
    }

    /// The system stamp one thread carries in its own right: its
    /// unsurfaced row, or a root no thread has claimed where `roots`
    /// names one this thread holds. What a thread list marks a line
    /// with, since a root hidden through another record mustn't mark
    /// the ordinary thread beside it — the row goes, the thread stays
    /// ordinary.
    #[must_use]
    pub(crate) fn system_stamp_thread(
        &self,
        thread_id: &str,
        roots: &[String],
    ) -> Option<SystemThread> {
        self.system
            .get(thread_id)
            .map(|row| row.system.clone())
            .or_else(|| {
                roots
                    .iter()
                    .find_map(|root| self.root_only.get(root))
                    .map(|root| root.system.clone())
            })
    }

    /// When the thread a held row stands in surfaced, by its thread or by
    /// being that thread's root, when it has.
    #[must_use]
    pub fn surfaced_ms_row(&self, thread_id: Option<&str>, message_id: &str) -> Option<i64> {
        if let Some(row) = thread_id
            .and_then(|thread| self.surfaced.get(thread))
            .or_else(|| {
                self.joined_thread(message_id)
                    .and_then(|thread| self.surfaced.get(thread))
            })
        {
            return row.surfaced_ms;
        }
        self.surfaced
            .values()
            .find(|row| row.root_message_id.as_ref().map(MessageId::as_str) == Some(message_id))
            .and_then(|row| row.surfaced_ms)
    }

    /// Whether `message` stands in a thread with a system row on either
    /// side of surfacing, by its thread or by being a row's root.
    #[must_use]
    pub fn has_system_row_for(&self, message: &Message) -> bool {
        let thread = message.thread.as_ref().map(|thread| thread.id.as_str());
        self.is_system_row(thread, message.id.as_str())
            || self.is_surfaced_row(thread, message.id.as_str())
    }

    /// Whether a Done mark written at `at_ms` counts for a held row
    /// (`#3453`).
    ///
    /// Unsurfaced system traffic carries no read state, so no mark counts
    /// there however it was written. A surfaced thread is ordinary, but
    /// only from the moment the owner joined it: a mark at or before that
    /// instant — an exchange dismissed before anyone classed it, an
    /// unknown id, a voice hook whose surfacing failed — was written
    /// against infrastructure, and counting it would grey the exchange
    /// the moment surfacing brought the thread back. One written after
    /// stands, the old envelope included, because by then the reader was
    /// looking at an ordinary thread. An unsurfaced row covering the id
    /// wins over a surfaced one, should both somehow name it.
    ///
    /// A row this view can't place counts. Refusing unknown ids would break
    /// local Done on a copy that's merely behind, and the same mark drops
    /// once the cache can place it.
    #[must_use]
    pub fn mark_counts(&self, thread_id: Option<&str>, message_id: &str, at_ms: i64) -> bool {
        if self.is_system_row(thread_id, message_id) {
            return false;
        }
        self.surfaced_ms_row(thread_id, message_id)
            .is_none_or(|surfaced_ms| at_ms > surfaced_ms)
    }

    /// Whether a held row belongs to a thread the owner has surfaced, by
    /// its thread or by being that thread's root. What a caller deriving a
    /// class from a bare copy asks first, since a surfaced thread's title
    /// must not hide it again.
    #[must_use]
    pub fn is_surfaced_row(&self, thread_id: Option<&str>, message_id: &str) -> bool {
        thread_id.is_some_and(|thread| self.is_surfaced(thread))
            || self
                .joined_thread(message_id)
                .is_some_and(|thread| self.is_surfaced(thread))
            || self
                .surfaced
                .values()
                .any(|row| row.root_message_id.as_ref().map(MessageId::as_str) == Some(message_id))
    }

    /// Whether a held row stands in a transcript, from the two things it
    /// knows about itself: its thread, the thread a join puts its root in,
    /// or a trace root no thread has claimed yet (`#3470`). A threadless
    /// root answered no to all of these while only its own thread record
    /// was asked, which is the shape a Discord trace arrives in.
    #[must_use]
    pub fn is_transcript_row(&self, thread_id: Option<&str>, message_id: &str) -> bool {
        thread_id.is_some_and(|thread| self.is_transcript(thread))
            || self
                .joined_thread(message_id)
                .is_some_and(|thread| self.is_transcript(thread))
            || self.transcript_root_only.contains_key(message_id)
    }

    /// Whether `message` stands in a transcript thread, or is a trace root
    /// no thread has claimed yet.
    #[must_use]
    pub fn is_transcript_message(&self, message: &Message) -> bool {
        self.is_transcript_row(
            message.thread.as_ref().map(|thread| thread.id.as_str()),
            message.id.as_str(),
        )
    }

    /// The unsurfaced system row for `thread_id`, when one stands.
    #[must_use]
    pub fn system_row(&self, thread_id: &str) -> Option<&SystemThreadRow> {
        self.system.get(thread_id)
    }

    /// The surfaced row for `thread_id`, when the owner has joined it.
    #[must_use]
    pub fn surfaced_row(&self, thread_id: &str) -> Option<&SystemThreadRow> {
        self.surfaced.get(thread_id)
    }

    /// The transcript class of `thread_id`, when it has one.
    #[must_use]
    pub fn transcript_class(&self, thread_id: &str) -> Option<&ThreadClass> {
        self.transcripts.get(thread_id)
    }

    /// This channel's transcript threads and their classes, by thread id:
    /// exactly the transcript threads this resolved view classes. The
    /// Transcripts index builds that view from the copy and the store
    /// (`#3470`), store or no store, and that isn't the same set a raw
    /// surface excludes. An unanswered threadless root is excluded
    /// everywhere and isn't here, by design, since there's no thread to
    /// open, and with no cache the index can't see a trace only the page
    /// in hand or the hub holds, where a raw read teaches itself both.
    #[must_use]
    pub fn transcripts(&self) -> &BTreeMap<String, ThreadClass> {
        &self.transcripts
    }

    /// This channel's transcript thread ids.
    #[must_use]
    pub fn transcript_thread_ids(&self) -> HashSet<String> {
        self.transcripts.keys().cloned().collect()
    }

    /// This channel's unsurfaced system thread ids.
    #[must_use]
    pub fn system_thread_ids(&self) -> HashSet<String> {
        self.system.keys().cloned().collect()
    }

    /// The root message ids of the unsurfaced system threads that know one,
    /// the roots only a join names included: a validated row refuses the
    /// root a weaker sighting brings, and leaving that root to the row's own
    /// column let a bare copy of it stand in a view its thread had left.
    #[must_use]
    pub fn system_root_message_ids(&self) -> HashSet<String> {
        self.system
            .values()
            .filter_map(|row| row.root_message_id.as_ref())
            .map(|id| id.as_str().to_owned())
            .chain(self.root_only.keys().cloned())
            .chain(
                self.joins
                    .iter()
                    .filter(|(_, thread)| self.system.contains_key(*thread))
                    .map(|(root, _)| root.clone()),
            )
            .collect()
    }

    /// The threads the owner has surfaced.
    #[must_use]
    pub fn surfaced_thread_ids(&self) -> HashSet<String> {
        self.surfaced.keys().cloned().collect()
    }

    /// What one view leaves out. Transcripts always go, since their home is
    /// another view whatever the reader asked for here; system threads and
    /// their roots go only while they're hidden, so a shown thread counts in
    /// row counts beside its rows.
    ///
    /// Bang bindings and anything else that must never act on infrastructure
    /// ask for `excluded(false)` whatever the flag says.
    #[must_use]
    pub fn excluded(&self, show_system: bool) -> Excluded {
        let mut excluded = self.excluded_system(show_system);
        let transcripts = self.transcript_rows();
        excluded.thread_ids.extend(transcripts.thread_ids);
        excluded
            .root_message_ids
            .extend(transcripts.root_message_ids);
        excluded
    }

    /// The transcript threads and roots alone (`#3468`), in the shape a
    /// cache query binds. Search partitions these into their own bucket
    /// rather than leaving them out, and asking for `excluded(true)` there
    /// would name the flag's side effect instead of the set it means.
    ///
    /// A transcript's known root stands beside its thread, for the same
    /// reason a system root does: an unanswered root names no thread in
    /// the cache's column, and leaving the root ids to system alone let
    /// a trace root stand in a view its thread had left. The joins are
    /// what know it, since the store's transcript row doesn't carry a
    /// root.
    #[must_use]
    pub fn transcript_rows(&self) -> Excluded {
        Excluded {
            thread_ids: self.transcript_thread_ids(),
            root_message_ids: self
                .joins
                .iter()
                .filter(|(_, thread)| self.transcripts.contains_key(*thread))
                .map(|(root, _)| root.clone())
                .chain(self.transcript_root_only.keys().cloned())
                .collect(),
        }
    }

    /// What a surface holding the owner's own records leaves out: system
    /// traffic while it's hidden, and nothing else (`#3470`).
    ///
    /// A pin or a label isn't a view. It's a choice the owner made about one
    /// message, and dropping a transcript's from the list leaves a revision
    /// counting a pin nobody can see or unpin, with no flag on those routes
    /// to ask for it back. System traffic has the flag, so it follows it
    /// here exactly as [`Self::excluded`] has it.
    #[must_use]
    pub fn excluded_system(&self, show_system: bool) -> Excluded {
        if show_system {
            return Excluded::default();
        }
        Excluded {
            thread_ids: self.system.keys().cloned().collect(),
            root_message_ids: self.system_root_message_ids(),
        }
    }

    /// The system stamp `message` earns: its thread's, or the row whose root
    /// it is.
    fn system_stamp(&self, message: &Message) -> Option<SystemThread> {
        self.system_stamp_row(
            message.thread.as_ref().map(|thread| thread.id.as_str()),
            message.id.as_str(),
        )
    }

    /// File one row on whichever side of surfacing it stands, dropping any
    /// transcript class the thread also holds: the system row vetoes it, so
    /// no accessor here can answer with both. A stored transcript row stays
    /// in the store, since it's still true that a trace entry classed the
    /// thread; it just isn't what this view shows.
    fn place(&mut self, row: SystemThreadRow) {
        self.system.remove(&row.thread_id);
        self.surfaced.remove(&row.thread_id);
        self.transcripts.remove(&row.thread_id);
        self.unrecorded_transcripts.remove(&row.thread_id);
        if let Some(root) = &row.root_message_id {
            self.root_only.remove(root.as_str());
            self.joins
                .insert(root.as_str().to_owned(), row.thread_id.clone());
            self.rootless_threads.remove(&row.thread_id);
        } else if !self.joins.values().any(|thread| thread == &row.thread_id) {
            // A row missing its root is still a thread this view has
            // seen, so a root arriving under the thread's own id joins
            // it rather than standing beside it (`#3468` review).
            self.rootless_threads.insert(row.thread_id.clone());
        }
        // The veto reaches a trace root this view knows only by its own id
        // too, whichever half named it. Keeping one beside the system row
        // would hide the root even with system messages shown, and again
        // after the owner joined the thread.
        let joined: Vec<String> = self
            .joins
            .iter()
            .filter(|(_, thread)| *thread == &row.thread_id)
            .map(|(root, _)| root.clone())
            .collect();
        for root in &joined {
            self.transcript_root_only.remove(root);
        }
        if row.surfaced_ms.is_some() {
            // The owner joined it, so no threadless copy of its root stays
            // infrastructure beside the ordinary thread — including the
            // one a validated row missing its root kept in memory.
            for root in joined {
                self.root_only.remove(&root);
            }
        }
        if row.surfaced_ms.is_some() {
            self.surfaced.insert(row.thread_id.clone(), row);
        } else {
            self.system.insert(row.thread_id.clone(), row);
        }
    }
}

impl Classification {
    /// The thread a threadless root belongs to, where anything names
    /// one: an explicit join first, then a thread this view has seen
    /// under the root's own id (`#3468` review). Discord's thread id is
    /// its starter's message id, which is the link a bridge copy keeps
    /// even where it drops `root_message_id`.
    fn thread_claiming_root(&self, root: &str) -> Option<String> {
        self.joins.get(root).cloned().or_else(|| {
            self.rootless_threads
                .contains(root)
                .then(|| root.to_owned())
        })
    }

    /// Note a thread this view has seen where nothing named its root,
    /// promoting a root already standing under the thread's own id
    /// (`#3468` review).
    ///
    /// This is the other arrival order from
    /// [`Self::thread_claiming_root`]: the stamped forum root reached
    /// the view first and filed by its own id, and the reply naming
    /// only the thread arrives now. Promotion goes through
    /// [`Self::observe_thread_root`], so the week, the class and the
    /// system veto all answer as they do for an explicit join, and a
    /// surfacing over the same reply finds an ordinary system row to
    /// surface. A thread an explicit join already roots isn't noted,
    /// whatever a rootless copy of one of its replies says, because the
    /// explicit root is the stronger claim.
    async fn note_rootless_thread(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        record: bool,
    ) -> Result<(), StoreError> {
        if thread_id.is_empty() || self.joins.values().any(|thread| thread == thread_id) {
            return Ok(());
        }
        if self.root_only.contains_key(thread_id)
            || self.transcript_root_only.contains_key(thread_id)
        {
            return self
                .observe_thread_root(store, thread_id, &MessageId(thread_id.to_owned()), record)
                .await;
        }
        self.rootless_threads.insert(thread_id.to_owned());
        Ok(())
    }

    /// Teach this view that `root` belongs to `thread_id`, from anything that
    /// names both halves: a reply, a summary standing beside its root, or a
    /// message-cache thread record (`#3470`).
    ///
    /// This is the join the classification couldn't make before. A weekly
    /// root this view knows only by its own id promotes here to an ordinary
    /// row under the thread — week kept, recorded when `record` — so its
    /// replies, its thread detail, its pin and an owner's reply in it all
    /// answer as they would for a thread that was never split. A trace root
    /// in that state promotes the same way, class kept, unless the thread
    /// already holds a system row, where the veto drops the class rather
    /// than leaving the root hidden as a transcript. A thread that
    /// already has a row learns the root it was missing, at the title's rank
    /// ([`Self::backfill_root`]); where a validated row refuses that, an
    /// unsurfaced threadless root stays in memory beside it and a surfaced
    /// one goes. The join itself is remembered whatever else stands, so a
    /// root read in a later observe call still finds its thread, and a
    /// transcript's root joins its thread in [`Self::excluded`]. A join
    /// classes nothing on its own, and the latest naming of a root wins.
    ///
    /// # Errors
    ///
    /// None for a recording the store refuses: the decision degrades to
    /// memory, as the module documentation says. Loading is what fails
    /// closed.
    pub(crate) async fn observe_thread_root(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        root: &MessageId,
        record: bool,
    ) -> Result<(), StoreError> {
        self.joins
            .insert(root.as_str().to_owned(), thread_id.to_owned());
        self.rootless_threads.remove(thread_id);
        if let Some(held) = self.root_only.get(root.as_str()).cloned() {
            self.apply_system(
                store,
                SystemThreadRecord {
                    thread_id: thread_id.to_owned(),
                    system: held.system,
                    week: held.week,
                    root_message_id: Some(root.clone()),
                },
                record,
            )
            .await?;
            if self.is_surfaced(thread_id) {
                self.root_only.remove(root.as_str());
            }
            return Ok(());
        }
        // The weekly half goes first above, so a root that somehow earned
        // both entries — its text edited between two reads of one view,
        // say — promotes as system and this class never lands. Taking the
        // entry out before applying it is what lets a system row already
        // standing for the thread veto the class whole, instead of the
        // root staying hidden beside a shown or surfaced thread.
        if let Some(class) = self.transcript_root_only.remove(root.as_str()) {
            self.apply_transcript(store, thread_id, &class, record)
                .await?;
        } else if record {
            // A promotion an earlier pass made in memory alone reaches the
            // store on the first recording pass over the same join, as a
            // system row does through the backfill below. Without this the
            // entry's removal would be the one decision a later recording
            // read couldn't see again.
            if let Some(class) = self
                .unrecorded_transcripts
                .contains(thread_id)
                .then(|| self.transcripts.get(thread_id).cloned())
                .flatten()
            {
                self.apply_transcript(store, thread_id, &class, record)
                    .await?;
            }
        }
        self.backfill_root(store, thread_id, root.clone(), record)
            .await
    }

    /// [`Self::observe_thread_root`] for a list of joins, as a resolver reads
    /// them from the message cache's thread records: each `(thread_id,
    /// root)` in turn. Feed it the records for
    /// [`Self::root_only_message_ids`] to promote threadless roots no read in
    /// hand joins, and the records for known transcript or system threads to
    /// name their roots.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`].
    pub(crate) async fn observe_thread_roots(
        &mut self,
        store: &dyn StateStore,
        joins: &[(String, MessageId)],
        record: bool,
    ) -> Result<(), StoreError> {
        for (thread_id, root) in joins {
            self.observe_thread_root(store, thread_id, root, record)
                .await?;
        }
        Ok(())
    }

    /// Teach this view the transcript classes whole rows in the copy carry,
    /// as `(thread_id, class)` pairs, and record what's new when `record`
    /// (`#3470`).
    ///
    /// Tuples rather than the cache's own type, so this module stays free of
    /// cache types as the joins already keep it. Each class goes through the
    /// same stickiness a class standing on a message does, which is what
    /// makes the caller's order matter: a resolver teaches these after the
    /// held names and the title candidates, so a system row is already
    /// standing and the veto refuses the class instead of writing the
    /// transcript row it exists to prevent. Surfacing runs after all of it,
    /// so a thread that holds both classes still comes back ordinary once
    /// the owner joins it, rather than staying hidden as a transcript.
    ///
    /// `record: false` leaves the decision in this view, as everywhere
    /// else here. Layout depends on exactly that: it resolves the whole
    /// view before it counts a single row and records no class, and
    /// without a store it re-derives the same answer from the copy on
    /// every read.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub(crate) async fn observe_transcripts(
        &mut self,
        store: &dyn StateStore,
        transcripts: &[(String, ThreadClass)],
        record: bool,
    ) -> Result<(), StoreError> {
        for (thread_id, class) in transcripts {
            self.note_rootless_thread(store, thread_id, record).await?;
            self.apply_transcript(store, thread_id, class, record)
                .await?;
        }
        Ok(())
    }

    /// Teach this view everything one channel's copy proved, in the one
    /// order that order can go in (`#3468`, the server resolver's sequence
    /// from `#3470`).
    ///
    /// Joins first, so a threadless candidate promotes as it's observed;
    /// summaries before candidates, as a page teaches, with the held
    /// names' own joins right after their summaries; the carried
    /// transcript classes after both, and joins again at the end for a
    /// rootless summary whose root only the record names. That middle step
    /// is the load-bearing one. System evidence has to land first, because
    /// the classification refuses a transcript class for a thread holding
    /// a system row, surfaced included, and teaching the classes earlier
    /// would write the transcript row the veto exists to prevent.
    /// Surfacing runs after this whole base, in the caller, so a thread
    /// that holds both classes still comes back ordinary once the owner
    /// joins it.
    ///
    /// The sequence lives here rather than in each resolver because the
    /// cache-only CLI resolves the same view offline, and two copies of a
    /// load-bearing order are two chances for one of them to drift into
    /// showing infrastructure the other hides. `record: false` never
    /// touches the store, as everywhere else here, which is what lets a
    /// reader holding no store at all pass a disabled one.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub(crate) async fn observe_copy_evidence(
        &mut self,
        store: &dyn StateStore,
        evidence: &CopyEvidence<'_>,
        record: bool,
    ) -> Result<(), StoreError> {
        self.observe_thread_roots(store, evidence.joins, record)
            .await?;
        let summaries: Vec<ThreadSummary> = evidence
            .held_names
            .iter()
            .map(|(summary, _)| summary.clone())
            .collect();
        self.observe_summaries(store, &summaries, record).await?;
        let named: Vec<(String, MessageId)> = evidence
            .held_names
            .iter()
            .filter_map(|(summary, root)| root.clone().map(|root| (summary.id.clone(), root)))
            .collect();
        self.observe_thread_roots(store, &named, record).await?;
        if !evidence.candidates.is_empty() {
            self.observe_messages(store, evidence.candidates, record)
                .await?;
        }
        self.observe_transcripts(store, evidence.transcripts, record)
            .await?;
        self.observe_thread_roots(store, evidence.joins, record)
            .await?;
        Ok(())
    }

    /// Teach this view the system stamp on a copy the live hub holds, in
    /// memory alone (`#3470`).
    ///
    /// [`Self::observe_messages`] deliberately doesn't read
    /// `thread.system`, and that stays right for a read. A hub copy is a
    /// different thing, though, because only this server stamps system:
    /// ingest scrubs a carried stamp, Discord's parser and Slack's builder
    /// never set one, and the cache scrubs on the way in. So a stamped forum
    /// root in the tail is this server's own decision, and egress throwing
    /// it away was what leaked the thread whenever the copy's offer hadn't
    /// landed yet, or there was no copy to land in.
    ///
    /// Callers are the live decisions and nothing else — stream egress, a
    /// replay, the held-publish drain, and the older and labels events —
    /// and they call it before surfacing runs, so an owner's reply still
    /// brings the thread back. Keeping it out of the general resolvers is
    /// what protects renames: layout and the timeline go on following the
    /// copy's evidence, while a live connection may keep hiding a renamed
    /// forum thread until its stamped copies fall out of the replay tail,
    /// created memory and the held window. No week rides along, since a
    /// stamp doesn't carry one, and nothing here records the row: a
    /// surfacing that follows is a real decision and records as it would
    /// anywhere, but the stamp alone writes nothing.
    ///
    /// A copy with no thread record counts too (`#3468`), which is the
    /// shape `Message.system` exists for: a behind-page read can class a
    /// forum root from the name the provider holds separately, stamp the
    /// message it publishes, and still have no thread to put on it, while
    /// the cache offer sits in the queue. Asking for a thread first threw
    /// that stamp away, and the stamp pass at egress then cleared the mark
    /// the view had never learned, so a hidden subscriber got the root and
    /// a shown one got it unmarked. Where anything names the root's thread
    /// the stamp lands there, surfaced rows included: an explicit join, a
    /// store row, or a thread this view has seen under the root's own id,
    /// which is the link Discord always offers and a bridge copy keeps
    /// where it drops the reply's `root_message_id` (`#3468` review). A
    /// thread arriving after the root promotes it the same way, so an
    /// owner's reply in the same replay tail surfaces the exchange
    /// whole in either order. The claim stops there. A bridge whose
    /// thread ids are opaque — the adapter contract's `thread-1` beside
    /// root `9001` — and whose replies name no root, with no record and
    /// no store row either, offers nothing that links the root to the
    /// thread: the stamped root then stands by its own id, week absent,
    /// and an owner's rootless reply emits while the root stays hidden
    /// until a copy, a record or a read names both halves. Hiding joined
    /// work for that stretch is the residual; guessing a join from
    /// neighbouring rows would hide ordinary threads instead.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`], though an in-memory row has no
    /// recording to refuse.
    pub(crate) async fn observe_hub_stamp(
        &mut self,
        store: &dyn StateStore,
        message: &Message,
    ) -> Result<(), StoreError> {
        let Some(system) = message.system.clone().or_else(|| {
            message
                .thread
                .as_ref()
                .and_then(|thread| thread.system.clone())
        }) else {
            return Ok(());
        };
        let Some(thread) = &message.thread else {
            // The stamp is the whole evidence, so it files the root by its
            // own id — or under a thread anything already claimed it for,
            // a reply naming only the thread of the root's own id
            // included, where a surfaced row absorbs it rather than the
            // root hiding again beside an ordinary thread.
            if let Some(thread_id) = self.thread_claiming_root(message.id.as_str()) {
                return self
                    .apply_system(
                        store,
                        SystemThreadRecord {
                            thread_id,
                            system,
                            week: None,
                            root_message_id: Some(message.id.clone()),
                        },
                        false,
                    )
                    .await;
            }
            if self.thread_of_root(message.id.as_str()).is_some() {
                return Ok(());
            }
            self.transcript_root_only.remove(message.id.as_str());
            match self.root_only.get_mut(message.id.as_str()) {
                // A title this view already derived keeps its week, which
                // the stamp can't improve on; only a stronger source
                // replaces the class, as the store's merge has it.
                Some(held) => {
                    if source_rank(&system.source) > source_rank(&held.system.source) {
                        held.system = system;
                    }
                }
                None => {
                    self.root_only.insert(
                        message.id.as_str().to_owned(),
                        RootOnly { system, week: None },
                    );
                }
            }
            return Ok(());
        };
        let root = if thread.is_root {
            Some(message.id.clone())
        } else {
            thread.root_message_id.clone()
        };
        if root.is_none() {
            // A stamped reply naming no root is still a thread this view
            // has seen, and it promotes a root standing under that id
            // before the stamp below can file the thread rootless.
            self.note_rootless_thread(store, &thread.id, false).await?;
        }
        self.apply_system(
            store,
            SystemThreadRecord {
                thread_id: thread.id.clone(),
                system,
                week: None,
                root_message_id: root,
            },
            false,
        )
        .await
    }

    /// Teach this view a name a provider holds separately for `thread_id`,
    /// with the root where the caller has it (`#3470`).
    ///
    /// The Discord Gateway is the caller: every thread sync carries the
    /// whole channel object, name included, and throwing that name away
    /// left a forum reply unknown until a summary read filled the copy. The
    /// name goes through as a summary rather than through a parser of its
    /// own, so `definition_week_of_summary` still decides it — the root
    /// answers first where one stands beside the name, and a rootless name
    /// stands on the obligation that function states, which a name Discord
    /// itself holds satisfies.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub(crate) async fn observe_thread_name(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        name: &str,
        root: Option<Message>,
        record: bool,
    ) -> Result<(), StoreError> {
        let summary = ThreadSummary {
            class: None,
            system: None,
            id: thread_id.to_owned(),
            title: name.to_owned(),
            reply_count: None,
            reply_count_exact: false,
            updated_at: root
                .as_ref()
                .map_or_else(String::new, |root| root.timestamp.clone()),
            root,
            display_name: None,
            summary: None,
            hue: None,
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
        };
        self.observe_summary(store, &summary, record).await
    }

    /// Teach this view what `messages` prove, and record what's new when
    /// `record`.
    ///
    /// Roots get their titles derived here, system and transcript alike, so
    /// a cached or backfilled root classes the same way a fresh Slack read
    /// does. A carried transcript class counts wherever it stands, because
    /// an entry read before its root still classes its thread. A carried
    /// system stamp counts for nothing.
    ///
    /// `record` says only whether the store may be written, and
    /// `crate::ops::Writes` is where a caller tells a copy read apart from
    /// the test credential. Either way the decision still stands in this
    /// view, so the answer is the one a recorded read would have given. An
    /// unavailable store does the same, and so does a recording a
    /// configured store refuses.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub async fn observe_messages(
        &mut self,
        store: &dyn StateStore,
        messages: &[Message],
        record: bool,
    ) -> Result<(), StoreError> {
        // Joins first, so either arrival order inside one call answers the
        // same way, and a reply met in an earlier call has already left its
        // join behind for the root met now (`#3470`). A threadless weekly
        // root an earlier call filed by its own id promotes here, before any
        // transcript class in the same page can be written for its thread.
        for message in messages {
            if let Some((thread_id, root)) = message.thread.as_ref().and_then(|thread| {
                let root = if thread.is_root {
                    Some(message.id.clone())
                } else {
                    thread.root_message_id.clone()
                };
                root.map(|root| (thread.id.clone(), root))
            }) {
                self.observe_thread_root(store, &thread_id, &root, record)
                    .await?;
            }
        }
        // Then the threads no copy here roots (`#3468` review). A reply
        // whose bridge copy names the thread but no root still proves
        // the thread stands in this view, and where the root is standing
        // under that id — Discord's starter id is the thread id — this
        // is what joins the two before any title or stamp below can file
        // them apart. Explicit joins went first above, so a thread one
        // of them rooted isn't noted here.
        let mut rootless: Vec<String> = messages
            .iter()
            .filter_map(|message| message.thread.as_ref())
            .filter(|thread| !thread.is_root && thread.root_message_id.is_none())
            .map(|thread| thread.id.clone())
            .collect();
        rootless.sort();
        rootless.dedup();
        for thread_id in &rootless {
            self.note_rootless_thread(store, thread_id, record).await?;
        }
        for message in messages {
            let Some(thread) = &message.thread else {
                // No thread record at all still counts (`#3470`): an
                // unanswered root is exactly the one a provider may not
                // have given a thread to yet. Where a reply or a record
                // already named its thread it records as the ordinary row;
                // otherwise it stands in memory by its own id, week kept,
                // unless a row already names that root. A trace title gets
                // the same reading, through the same joins: asking only the
                // weekly title here dropped the candidate and the join the
                // resolver had just taught this view, so a Discord trace
                // root leaked whole beside a threaded twin that hid.
                // Weekly first, as everywhere, and each parser wants the
                // root's whole text, so a long root discussing traces
                // classes nothing however it opens.
                if let Some(week) = definition_week_of_root(message) {
                    self.observe_definition_root_only(store, &message.id, &week, record)
                        .await?;
                } else if let Some(class) = class_of_title(&message.content) {
                    self.observe_transcript_root_only(store, &message.id, &class, record)
                        .await?;
                }
                continue;
            };
            // System before transcripts, so the first sighting that proves
            // both doesn't write the transcript row the veto exists to
            // prevent. The typed entry point, never the parser: it refuses
            // a reply quoting the title and wants the root's whole text.
            // `thread.system` is deliberately not read. Only this server
            // decides system, and ingest scrubbing is a second lock rather
            // than the only one.
            if let Some(week) = definition_week_of_root(message) {
                self.observe_definition_root(
                    store,
                    &thread.id,
                    &week,
                    Some(message.id.clone()),
                    record,
                )
                .await?;
            }
            if let Some(class) = &thread.class {
                self.apply_transcript(store, &thread.id, class, record)
                    .await?;
            }
            if thread.is_root {
                self.observe_transcript_title(store, &thread.id, &message.content, record)
                    .await?;
            }
        }
        // Roots backfill in a last pass too, so a thread this page's own
        // titles classed still gives up the root id a reply was carrying,
        // and a decision made in memory reaches the store on the first
        // recording pass over the same sightings.
        for message in messages {
            let Some(thread) = &message.thread else {
                continue;
            };
            let root = if thread.is_root {
                Some(message.id.clone())
            } else {
                thread.root_message_id.clone()
            };
            if let Some(root) = root {
                self.backfill_root(store, &thread.id, root, record).await?;
            }
        }
        Ok(())
    }

    /// Teach this view what `summaries` prove, under
    /// [`Self::observe_messages`]'s recording rule.
    ///
    /// A summary's root is read as carefully as the summary: the cache's
    /// thread list builds summaries with no class while the root beside them
    /// may carry one, so `root.thread.class` counts. The system title goes
    /// through `definition_week_of_summary` alone (`#3470`), which lets the
    /// root answer first and counts the title only when the root can't
    /// explain it: a long root with the fixed title on its first line, or
    /// under a quote, classes nothing, while a name the provider holds
    /// separately — a Discord forum thread's, say — still does. The
    /// transcript title answers in that same order and under that same
    /// guard, since a forum trace carries its title as the held name and
    /// its first entry as the root; nothing in the transcript design
    /// reserves the title fallback for roots a provider happened to give
    /// the title to as text.
    ///
    /// The message cache keeps a name the root can't explain on the thread
    /// record itself (`#3470`), and a resolver feeds those names back
    /// through here as summaries, root attached where the copy holds it
    /// whole. That's what lets a forum thread class without a store and
    /// without a fresh provider read, while this same guard still refuses a
    /// name the held root turns out to explain.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub async fn observe_summaries(
        &mut self,
        store: &dyn StateStore,
        summaries: &[ThreadSummary],
        record: bool,
    ) -> Result<(), StoreError> {
        for summary in summaries {
            self.observe_summary(store, summary, record).await?;
        }
        Ok(())
    }

    /// Teach this view a whole page: its summaries, the thread it selected,
    /// and its messages, in that order so a message can backfill a root a
    /// rootless summary couldn't name.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub async fn observe_page(
        &mut self,
        store: &dyn StateStore,
        page: &TimelinePage,
        record: bool,
    ) -> Result<(), StoreError> {
        for summary in page.threads.iter().chain(page.thread.iter()) {
            self.observe_summary(store, summary, record).await?;
        }
        self.observe_messages(store, &page.messages, record).await
    }

    async fn observe_summary(
        &mut self,
        store: &dyn StateStore,
        summary: &ThreadSummary,
        record: bool,
    ) -> Result<(), StoreError> {
        // The join first: a summary standing beside its root names both
        // halves, so a weekly root known only by its own id promotes here
        // even where its text has since been edited away from the title.
        if let Some(root) = &summary.root {
            self.observe_thread_root(store, &summary.id, &root.id, record)
                .await?;
        } else {
            // A rootless summary still proves the thread stands in this
            // view, under the id its root may be holding alone.
            self.note_rootless_thread(store, &summary.id, record)
                .await?;
        }
        // System first, for `observe_messages`' reason, and it goes through the typed entry point alone (`#3470`). It lets
        // the root answer first and counts the title only when the root
        // can't explain it, so a long root with the fixed title on its first
        // line, or under a quote, classes nothing however this server or a
        // bridge derived the summary's title from it. The root the summary
        // carries rides along, since layout needs it beside the thread id.
        if let Some(week) = definition_week_of_summary(summary) {
            self.observe_definition_root(
                store,
                &summary.id,
                &week,
                summary.root.as_ref().map(|root| root.id.clone()),
                record,
            )
            .await?;
        }
        if let Some(class) = &summary.class {
            self.apply_transcript(store, &summary.id, class, record)
                .await?;
        }
        if let Some(class) = summary
            .root
            .as_ref()
            .and_then(|root| root.thread.as_ref())
            .and_then(|thread| thread.class.as_ref())
        {
            self.apply_transcript(store, &summary.id, class, record)
                .await?;
        }
        // Neither `summary.system` nor its root's is read, as in
        // `observe_messages`. The transcript title answers in the weekly
        // title's order (`#3470`): the root's whole text first, then a name
        // the provider holds separately where the root can't explain it.
        // Reading the root alone where one stood missed a Discord forum
        // trace whole, since Discord holds that title as the thread's name
        // and the root is its first entry. `held_name_of_summary` is the
        // guard rather than a second copy of it, so a long root with the
        // trace title on its first line, or under a quote, classes nothing
        // however this server or a bridge derived the summary's title from
        // it, and a rootless name stands on the obligation that function
        // states. The system half above has already landed either way, so
        // a forum weekly name whose root is a trace title — and the mirror
        // — stays system through the veto.
        let rooted = summary
            .root
            .as_ref()
            .filter(|root| root.thread.as_ref().is_none_or(|thread| thread.is_root))
            .and_then(|root| class_of_title(&root.content));
        match rooted {
            Some(class) => {
                self.apply_transcript(store, &summary.id, &class, record)
                    .await?;
            }
            None => {
                if let HeldNameObservation::Named(name) = held_name_of_summary(summary) {
                    self.observe_transcript_title(store, &summary.id, &name, record)
                        .await?;
                }
            }
        }
        match &summary.root {
            // A title row whose root was edited away from the title still
            // learns its root id from standing here. A validated row doesn't:
            // no weaker sighting fills one in, which is why its caller brings
            // the root it can see.
            Some(root) => {
                self.backfill_root(store, &summary.id, root.id.clone(), record)
                    .await
            }
            None => Ok(()),
        }
    }

    /// Class `thread_id` as a transcript from a whole title, when the text
    /// is one. System titles don't come through here: their parser is
    /// private, and the typed entry points decide what may reach it.
    async fn observe_transcript_title(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        text: &str,
        record: bool,
    ) -> Result<(), StoreError> {
        if let Some(class) = class_of_title(text) {
            self.apply_transcript(store, thread_id, &class, record)
                .await?;
        }
        Ok(())
    }

    /// Class `thread_id` from a weekly title a caller has already derived,
    /// when the text itself didn't travel with the sighting. An own-read
    /// sighting is that case: the hub notes one under its feed lock, so it
    /// carries the thread, the root flag and the week its title proved,
    /// never the message.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub(crate) async fn observe_definition_root(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        week: &str,
        root: Option<MessageId>,
        record: bool,
    ) -> Result<(), StoreError> {
        if root.is_none() {
            self.note_rootless_thread(store, thread_id, record).await?;
        }
        self.apply_system(
            store,
            SystemThreadRecord {
                thread_id: thread_id.to_owned(),
                system: SystemThread {
                    kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: crate::system_threads::SOURCE_TITLE.to_owned(),
                },
                week: Some(week.to_owned()),
                root_message_id: root.clone(),
            },
            record,
        )
        .await?;
        // A validated row no weaker sighting may fill in can still be
        // missing this root, and then nothing in the row answers for a bare
        // copy of it. The threadless entry stands beside an unsurfaced row
        // for exactly that copy; a surfaced thread keeps none.
        if let Some(root) = root {
            if self
                .system
                .get(thread_id)
                .is_some_and(|row| row.root_message_id.as_ref() != Some(&root))
            {
                self.root_only.insert(
                    root.as_str().to_owned(),
                    RootOnly {
                        system: SystemThread {
                            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                            source: crate::system_threads::SOURCE_TITLE.to_owned(),
                        },
                        week: Some(week.to_owned()),
                    },
                );
            }
        }
        Ok(())
    }

    /// File a weekly root that arrived without a thread, from the week a
    /// caller already derived (`#3470`).
    ///
    /// An own-read sighting is the case, as it is for
    /// [`Self::observe_definition_root`]: the hub notes one under its feed
    /// lock, so a threadless root reaches the decision as an id and a week,
    /// never a message. Where a join already names its thread — a reply's
    /// sighting taught through [`Self::observe_thread_root`], say — it
    /// records as the ordinary row instead, and where a row already names
    /// the root nothing stands beside it. Teach the sightings' joins first
    /// and this never depends on which of them the feed noted first.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: recording degrades to memory.
    pub(crate) async fn observe_definition_root_only(
        &mut self,
        store: &dyn StateStore,
        root: &MessageId,
        week: &str,
        record: bool,
    ) -> Result<(), StoreError> {
        match self.thread_claiming_root(root.as_str()) {
            Some(thread_id) => {
                self.observe_definition_root(store, &thread_id, week, Some(root.clone()), record)
                    .await
            }
            None => {
                if self.thread_of_root(root.as_str()).is_none() {
                    // System wins a root whose text moved between the two
                    // titles inside one view, as it wins a thread holding
                    // both rows.
                    self.transcript_root_only.remove(root.as_str());
                    self.root_only.insert(
                        root.as_str().to_owned(),
                        RootOnly {
                            system: SystemThread {
                                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                                source: crate::system_threads::SOURCE_TITLE.to_owned(),
                            },
                            week: Some(week.to_owned()),
                        },
                    );
                }
                Ok(())
            }
        }
    }

    /// File a trace root that arrived without a thread, under
    /// [`Self::observe_definition_root_only`]'s rule (`#3470`).
    ///
    /// Where a join already names its thread — a reply, a summary, or a
    /// cache record this view was taught first — the class lands on that
    /// thread and records as the ordinary one, with the system veto in
    /// [`Self::apply_transcript`] deciding it whole. Where nothing names a
    /// thread, the root hides by its own id and the class waits with it, so
    /// a join met in a later call promotes it instead of finding a root
    /// that has forgotten which agent and day it was for. A weekly entry or
    /// a system row already naming the root refuses the entry, and a class
    /// already standing keeps the title's stickiness: only the owner's
    /// override changes one, and a title never is that.
    async fn observe_transcript_root_only(
        &mut self,
        store: &dyn StateStore,
        root: &MessageId,
        class: &ThreadClass,
        record: bool,
    ) -> Result<(), StoreError> {
        match self.thread_claiming_root(root.as_str()) {
            Some(thread_id) => {
                self.transcript_root_only.remove(root.as_str());
                // The claim is a join, and it has to land as one. A
                // transcript row carries no root, so classing the thread
                // without remembering which root claimed it would leave
                // the bare copy unexcluded — worse than the entry it
                // replaced, which at least hid by its own id. The system
                // twins get this from `apply_system`; here it stands on
                // its own, before the veto can refuse the class, since
                // the join is still true of a thread that turns out to
                // be infrastructure.
                self.joins
                    .insert(root.as_str().to_owned(), thread_id.clone());
                self.rootless_threads.remove(&thread_id);
                self.apply_transcript(store, &thread_id, class, record)
                    .await
            }
            None => {
                if !self.root_only.contains_key(root.as_str())
                    && self.thread_of_root(root.as_str()).is_none()
                {
                    self.transcript_root_only
                        .entry(root.as_str().to_owned())
                        .or_insert_with(|| class.clone());
                }
                Ok(())
            }
        }
    }

    /// Keep a transcript class under the store's own stickiness: an existing
    /// class stands unless the new one is the owner's override. A sighting
    /// that changes nothing writes nothing, since every reply in a trace
    /// thread carries the same class and a read shouldn't cost a write per
    /// row.
    async fn apply_transcript(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        class: &ThreadClass,
        record: bool,
    ) -> Result<(), StoreError> {
        // A system row vetoes the class, surfaced included, so nothing here
        // records a fresh one for a thread the view holds as infrastructure.
        // Recording it and then pruning the map would also make every later
        // sighting look changed, which is a write per trace entry.
        if self.has_system_row(thread_id) {
            return Ok(());
        }
        let standing = match self.transcripts.get(thread_id) {
            Some(standing) if class.source != ClassSource::Owner || standing == class => {
                standing.clone()
            }
            _ => class.clone(),
        };
        let changed = self.transcripts.get(thread_id) != Some(&standing);
        if !changed && !(record && self.unrecorded_transcripts.contains(thread_id)) {
            return Ok(());
        }
        if record {
            match store
                .set_thread_class(&self.channel, thread_id, &standing)
                .await
            {
                Ok(()) => {
                    self.unrecorded_transcripts.remove(thread_id);
                }
                Err(StoreError::Unavailable(_)) => {
                    self.unrecorded_transcripts.insert(thread_id.to_owned());
                }
                Err(error) => {
                    tracing::warn!(
                        channel = %self.channel, %error,
                        "a transcript class could not be recorded; it stands in memory for this view"
                    );
                    self.unrecorded_transcripts.insert(thread_id.to_owned());
                }
            }
        } else {
            self.unrecorded_transcripts.insert(thread_id.to_owned());
        }
        self.transcripts.insert(thread_id.to_owned(), standing);
        Ok(())
    }

    /// Fold one sighting into this view, recording it when it changes
    /// something. A recorded answer is the store's row rather than this
    /// view's guess at it, so a thread another request surfaced or upgraded
    /// in the meantime lands here as it really stands.
    async fn apply_system(
        &mut self,
        store: &dyn StateStore,
        mut sighting: SystemThreadRecord,
        record: bool,
    ) -> Result<(), StoreError> {
        // A rootless summary classes a thread a reply may already have
        // joined to its root, and a sighting naming both halves leaves the
        // join behind for whatever meets the root next.
        if sighting.root_message_id.is_none() {
            sighting.root_message_id = self
                .joins
                .iter()
                .find(|(_, thread)| *thread == &sighting.thread_id)
                .map(|(root, _)| MessageId(root.clone()));
        }
        if let Some(root) = &sighting.root_message_id {
            self.joins
                .insert(root.as_str().to_owned(), sighting.thread_id.clone());
            // Before the unchanged-row return below, which is exactly the
            // validated row that refuses this root: the sighting still
            // proves the thread is system, so no trace entry for its root
            // may stand beside that.
            self.transcript_root_only.remove(root.as_str());
            self.rootless_threads.remove(&sighting.thread_id);
        }
        let standing = self
            .system
            .get(&sighting.thread_id)
            .or_else(|| self.surfaced.get(&sighting.thread_id))
            .cloned();
        let mut merged = standing.clone().unwrap_or_else(|| SystemThreadRow {
            channel: self.channel.clone(),
            thread_id: sighting.thread_id.clone(),
            system: sighting.system.clone(),
            week: sighting.week.clone(),
            root_message_id: sighting.root_message_id.clone(),
            decided_ms: now_ms(),
            surfaced_ms: None,
        });
        merge_system_thread(&mut merged, &sighting);
        if standing.as_ref() == Some(&merged)
            && !(record && self.unrecorded_system.contains(&sighting.thread_id))
        {
            return Ok(());
        }
        if !record {
            self.unrecorded_system.insert(merged.thread_id.clone());
            self.place(merged);
            return Ok(());
        }
        match self.persist_system(store, &merged).await {
            Some(row) => {
                self.unrecorded_system.remove(&row.thread_id);
                self.place(row);
            }
            None => {
                self.unrecorded_system.insert(merged.thread_id.clone());
                self.place(merged);
            }
        }
        Ok(())
    }

    /// Write one row as this view holds it, whole, and answer the store's
    /// row — or `None` when there's no store to write in, or the store
    /// refused the recording. Refusal covers the read of what's standing
    /// as much as the write, and one malformed row the store won't take:
    /// the caller keeps its own row in memory, marked unrecorded, because
    /// this answer never needed the write.
    ///
    /// The whole row rather than the sighting that prompted it, because a
    /// decision made in memory may already know a root the current sighting
    /// doesn't. A row surfaced in memory needs the second call too: recording
    /// it alone would leave the store holding an unsurfaced thread, and this
    /// view would take that answer and hide it again.
    ///
    /// Facts the store already holds stand, though. An own record corrects a
    /// standing week or root, and this view may be the stale one — loaded
    /// before another request corrected the root, now surfacing the thread —
    /// so echoing its own row back whole would undo that correction. Nothing
    /// here is an own record in its own right: the poster records one
    /// directly, and a backfilled root only ever fills a gap.
    async fn persist_system(
        &self,
        store: &dyn StateStore,
        row: &SystemThreadRow,
    ) -> Option<SystemThreadRow> {
        let refused = |error: &StoreError| {
            if !matches!(error, StoreError::Unavailable(_)) {
                tracing::warn!(
                    channel = %self.channel, %error,
                    "a system thread could not be recorded; it stands in memory for this view"
                );
            }
        };
        let existing = match store.system_thread(&self.channel, &row.thread_id).await {
            Ok(existing) => existing,
            Err(error) => {
                refused(&error);
                return None;
            }
        };
        let record = SystemThreadRecord {
            thread_id: row.thread_id.clone(),
            system: row.system.clone(),
            week: existing
                .as_ref()
                .and_then(|held| held.week.clone())
                .or_else(|| row.week.clone()),
            root_message_id: existing
                .and_then(|held| held.root_message_id)
                .or_else(|| row.root_message_id.clone()),
        };
        let standing = match store.record_system_thread(&self.channel, &record).await {
            Ok(standing) => standing,
            Err(error) => {
                refused(&error);
                return None;
            }
        };
        if row.surfaced_ms.is_none() || standing.surfaced_ms.is_some() {
            return Some(standing);
        }
        match store
            .surface_system_thread(&self.channel, &row.thread_id)
            .await
        {
            Ok(Some(surfaced)) => Some(surfaced),
            // The row was standing a moment ago, so a purge took it. Next
            // load it's ordinary anyway; this view shouldn't go on hiding a
            // thread on the strength of a row that no longer exists.
            Ok(None) => Some(row.clone()),
            Err(error) => {
                refused(&error);
                None
            }
        }
    }

    /// Give a classed thread the root id a sighting just proved, when it
    /// hasn't got one. Surfaced rows backfill too: the request loop still
    /// wants the week's root after the owner joins it, and backfilling a
    /// fact isn't re-hiding anything.
    ///
    /// The sighting stands at the title's rank, whatever row it's offered
    /// to. Echoing the row's own source back would forge a validated
    /// record out of a title anybody could have posted, and the store's
    /// merge refuses exactly that: a validated row missing its root stays
    /// missing it until a validated caller brings the root it can see.
    async fn backfill_root(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        root: MessageId,
        record: bool,
    ) -> Result<(), StoreError> {
        let Some(row) = self
            .system
            .get(thread_id)
            .or_else(|| self.surfaced.get(thread_id))
        else {
            return Ok(());
        };
        if row.root_message_id.is_some() && !(record && self.unrecorded_system.contains(thread_id))
        {
            return Ok(());
        }
        let sighting = SystemThreadRecord {
            thread_id: thread_id.to_owned(),
            system: SystemThread {
                kind: row.system.kind.clone(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            },
            week: row.week.clone(),
            // A root already standing wins here, since a sighting isn't a
            // validated record; only one of those corrects a standing root.
            root_message_id: row.root_message_id.clone().or(Some(root)),
        };
        self.apply_system(store, sighting, record).await
    }
}

/// Take the name, the sentence and every reading fact off a system
/// thread's record, whoever supplied them.
///
/// Name and sentence belong on a root, and a system reply carrying either
/// is somebody else's claim about a thread nobody names, so both clear
/// either way; the counts go wherever they stand for the same reason. Row
/// facts stay — reply count, the latest reply, participants, hue — because
/// they describe the thread rather than the reading of it, and `pinned`
/// stays because an explicit pin record is the owner's choice.
///
/// `binding` becomes `Some(None)` rather than `None`. An absent key says
/// nobody computed a binding, and the page keeps the one it already holds
/// across such a copy, so only the null the facts pass writes for a system
/// thread actually clears a held binding.
fn clear_thread_reading(thread: &mut MessageThread) {
    thread.display_name = None;
    thread.summary = None;
    thread.unread_count = None;
    thread.unread_exact = false;
    thread.root_done = None;
    thread.replies_done = None;
    thread.binding = Some(None);
}

impl Classification {
    /// Put this view's answer on one message, in both directions.
    ///
    /// Clearing matters as much as setting: a copy carrying a stamp somebody
    /// else asserted, or one this server has since surfaced, leaves here
    /// ordinary. A system message also loses its noise flags, because noise
    /// means read already and system traffic carries no read state at all,
    /// and it loses any name, sentence or reading fact a bridge, an adapter
    /// or an earlier naming pass gave it. Ingest scrubs a binding from a
    /// bridge copy but not its unread and Done counts, and the cache keeps
    /// those, so the stamp is the one place every surface can rely on;
    /// leaving the repair to the thread-facts pass cleaned a card while its
    /// own root still claimed three unread.
    pub fn stamp_message(&self, message: &mut Message) {
        let system = self.system_stamp(message);
        // `#3468`: the message carries it beside the thread's copy, so an
        // unanswered root with no thread record is still marked wherever
        // it's shown.
        message.system = system.clone();
        if let Some(thread) = &mut message.thread {
            thread.class = self.transcripts.get(&thread.id).cloned();
            thread.system = system.clone();
            if system.is_some() {
                clear_thread_reading(thread);
            }
        }
        if system.is_some() {
            message.noise = false;
            message.bridge_warning = false;
        }
    }

    /// Stamp every message, as [`Self::stamp_message`] does.
    pub fn stamp_messages(&self, messages: &mut [Message]) {
        for message in messages {
            self.stamp_message(message);
        }
    }

    /// Put this view's answer on one summary and on the root it carries.
    ///
    /// The root takes the summary's classes rather than whatever its own
    /// copy claimed, since the summary's id is the thread's identity and a
    /// card disagreeing with its root is how a system thread gets an unread
    /// count on one surface and not another.
    pub fn stamp_summary(&self, summary: &mut ThreadSummary) {
        let class = self.transcripts.get(&summary.id).cloned();
        let system = self.system.get(&summary.id).map(|row| row.system.clone());
        summary.class = class.clone();
        summary.system = system.clone();
        if system.is_some() {
            summary.display_name = None;
            summary.summary = None;
            summary.unread_count = None;
            summary.unread_exact = false;
            summary.root_done = None;
            summary.replies_done = None;
            summary.binding = None;
            // `pinned` stands, on the summary and its root alike. An explicit
            // pin record is the owner's own choice rather than a reading
            // fact, and the facts pass resolves it from the store while
            // refusing a bang default for infrastructure.
        }
        if let Some(root) = &mut summary.root {
            self.stamp_message(root);
            root.system = system.clone();
            if let Some(thread) = &mut root.thread {
                thread.class = class;
                thread.system = system.clone();
                if system.is_some() {
                    // Again, not only in `stamp_message`: a root whose own
                    // copy names another thread wasn't system to that call,
                    // and this branch is what stamps it.
                    clear_thread_reading(thread);
                }
            }
            if system.is_some() {
                root.noise = false;
                root.bridge_warning = false;
            }
        }
    }

    /// Stamp every summary, as [`Self::stamp_summary`] does.
    pub fn stamp_summaries(&self, summaries: &mut [ThreadSummary]) {
        for summary in summaries {
            self.stamp_summary(summary);
        }
    }

    /// Stamp a whole page: its messages, its summaries, and the thread it
    /// selected.
    pub fn stamp_page(&self, page: &mut TimelinePage) {
        self.stamp_messages(&mut page.messages);
        self.stamp_summaries(&mut page.threads);
        if let Some(thread) = &mut page.thread {
            self.stamp_summary(thread);
        }
    }

    /// [`Self::stamp_page`] for a page on its way into the live hub, where
    /// every message keeps the transcript class it arrived with.
    ///
    /// The distinction is load-bearing. The hub funnel drops any message
    /// carrying a class before the cache offer and both replay tails, so
    /// adding a store-known class to a reply here would quietly change
    /// what the hub keeps, where leaving it unclassed lets egress suppress
    /// it per subscription as it always has. A root edited away from its
    /// title is the same case in miniature, and a summary's root goes
    /// through the hub as a message too, so neither gains one. System
    /// stamps go on whole — egress and the threads event need them, and
    /// the cache drops a system stamp on the way in anyway — and a summary
    /// itself takes the full stamp, since no funnel reads it.
    ///
    /// A thread with a system row is the one exception to keeping the
    /// arrived class. The system row vetoes it, and restoring a carried
    /// trace class here would let the funnel drop a definition answer
    /// before the cache ever saw it — or keep dropping an ordinary thread's
    /// messages after the owner surfaced it.
    pub fn stamp_page_for_hub(&self, page: &mut TimelinePage) {
        let arrived =
            |message: &Message| message.thread.as_ref().map(|thread| thread.class.clone());
        let restore = |message: &mut Message, class: Option<Option<ThreadClass>>, vetoed: bool| {
            if vetoed {
                return;
            }
            if let (Some(class), Some(thread)) = (class, &mut message.thread) {
                thread.class = class;
            }
        };
        for message in &mut page.messages {
            self.stamp_message_for_hub(message);
        }
        for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
            let class = summary.root.as_ref().map(arrived);
            let vetoed = self.has_system_row(&summary.id)
                || summary
                    .root
                    .as_ref()
                    .is_some_and(|root| self.has_system_row_for(root));
            self.stamp_summary(summary);
            if let (Some(root), Some(class)) = (&mut summary.root, class) {
                restore(root, class, vetoed);
            }
        }
    }

    /// [`Self::stamp_page_for_hub`]'s rule for one message on its way into
    /// the live hub: the system stamp whole, and the transcript class it
    /// arrived with kept — unless a system row vetoes that class, where
    /// restoring it would let the funnel drop a definition answer, or keep
    /// dropping an ordinary thread's messages after the owner surfaced it.
    ///
    /// What a cache correction asks (`#3470`): the copy scrubbed the stamp
    /// on the way in while keeping a trace class a reply carried, so
    /// publishing it raw lost the correction to the funnel, and stamping it
    /// whole would add store-known classes to replies and quietly change
    /// what the hub keeps.
    pub fn stamp_message_for_hub(&self, message: &mut Message) {
        let arrived = message.thread.as_ref().map(|thread| thread.class.clone());
        let vetoed = self.has_system_row_for(message);
        self.stamp_message(message);
        if !vetoed {
            if let (Some(class), Some(thread)) = (arrived, &mut message.thread) {
                thread.class = class;
            }
        }
    }

    /// Make one system thread ordinary for good, in this view and in the
    /// store when `record`. Answers whether this view held it as system, so
    /// an ordinary or already surfaced thread is a plain `false` rather than
    /// an error.
    ///
    /// The post path is the caller this is shaped for: a page reply goes out
    /// as the bot account, so no inbound test can recognise the owner in it,
    /// and the post itself knows. A row this view decided in memory is
    /// recorded before it's surfaced, because the store surfaces only what
    /// stands.
    ///
    /// # Errors
    ///
    /// As [`Self::observe_thread_root`]: a surfacing the store refuses, or
    /// has no store to land in, stands in memory.
    pub async fn surface_thread(
        &mut self,
        store: &dyn StateStore,
        thread_id: &str,
        record: bool,
    ) -> Result<bool, StoreError> {
        let was_system = self.system.contains_key(thread_id);
        let mut local = match self.system.get(thread_id) {
            Some(row) => {
                let mut local = row.clone();
                local.surfaced_ms = Some(now_ms());
                local
            }
            // Already ordinary here. The one case still worth a write is a
            // surfacing this view made in memory, which a recording caller
            // shouldn't have to know about to make it stick.
            None => match self.surfaced.get(thread_id) {
                Some(row) if record && self.unrecorded_system.contains(thread_id) => row.clone(),
                _ => return Ok(false),
            },
        };
        if !record {
            self.unrecorded_system.insert(thread_id.to_owned());
            self.place(local);
            return Ok(true);
        }
        match self.persist_system(store, &local).await {
            Some(row) => {
                self.unrecorded_system.remove(thread_id);
                local = row;
            }
            None => {
                self.unrecorded_system.insert(thread_id.to_owned());
            }
        }
        self.place(local);
        Ok(was_system)
    }

    /// File `thread_id` as surfaced at `at_ms` in this view alone, when it
    /// stands as system (`#3470`): what a landed post surfaced in this
    /// process, where no store holds the fact.
    pub fn surface_in_memory(&mut self, thread_id: &str, at_ms: i64) {
        if let Some(row) = self.system.get(thread_id) {
            let mut row = row.clone();
            row.surfaced_ms = Some(at_ms);
            self.unrecorded_system.insert(thread_id.to_owned());
            self.place(row);
        }
    }

    /// Surface every system thread `messages` show the owner replying in, and
    /// answer the threads surfaced, in the order their replies stand.
    ///
    /// A reply counts and a root doesn't. An owner-authored root shouldn't
    /// surface anything, or a title posted by hand would hide and unhide
    /// itself in one read, and vibe-talk's own root in a user-token
    /// deployment would do the same. Who the owner is comes from
    /// [`Choice::is_owner_inbound`], the strict test, since the read-state
    /// one counts this server's own posts as theirs.
    ///
    /// Call it after observing and before excluding anything: the read that
    /// first meets the owner's reply has to answer with it, not the read
    /// after.
    ///
    /// # Errors
    ///
    /// As [`Self::surface_thread`].
    pub async fn surface_owner_replies(
        &mut self,
        store: &dyn StateStore,
        messages: &[Message],
        choice: &Choice,
        accounts: &Accounts,
        record: bool,
    ) -> Result<Vec<String>, StoreError> {
        let mut wanted: Vec<String> = Vec::new();
        for message in messages {
            let Some(thread) = &message.thread else {
                continue;
            };
            let Some(row) = self.system.get(&thread.id) else {
                continue;
            };
            if thread.is_root || row.root_message_id.as_ref() == Some(&message.id) {
                continue;
            }
            if !choice.is_owner_inbound(accounts, message.author_id.as_str()) {
                continue;
            }
            if !wanted.contains(&thread.id) {
                wanted.push(thread.id.clone());
            }
        }
        let mut surfaced = Vec::new();
        for thread_id in wanted {
            if self.surface_thread(store, &thread_id, record).await? {
                surfaced.push(thread_id);
            }
        }
        Ok(surfaced)
    }

    /// Surface every system thread whose held replies show the owner
    /// joining, and answer the threads surfaced (`#3468`, the server
    /// resolver's loop from `#3470`).
    ///
    /// `held` is one indexed facts read in tuples — `(thread_id, [(reply
    /// id, author id)])` — so this module doesn't learn the cache's fact
    /// type, and only threads that stand as system are worth asking the
    /// copy about. The strict inbound test decides, as everywhere, and
    /// the recorded root doesn't count even where the copy holds it as a
    /// reply. `self_posted` is the caller's own knowledge that a reply
    /// went out from this process: the running server has it, because a
    /// page post knows who asked for it, while a reader of the file alone
    /// has no such notes and passes a predicate that never fires. The
    /// accounts still exclude the posting account wherever the caller can
    /// name it, so what's lost offline is the surfacing the post itself
    /// earned, until the server records it. The predicate is `Sync`
    /// because this holds it across the surfacing writes, and a server
    /// handler's future has to be `Send`.
    ///
    /// A held reply since deleted upstream can surface a thread before a
    /// relist catches up, though a cached reply standing in a read
    /// already carries that risk.
    ///
    /// # Errors
    ///
    /// As [`Self::surface_thread`].
    pub(crate) async fn surface_held_replies(
        &mut self,
        store: &dyn StateStore,
        held: &[(String, Vec<(MessageId, String)>)],
        choice: &Choice,
        accounts: &Accounts,
        self_posted: &(dyn Fn(&MessageId) -> bool + Sync),
        record: bool,
    ) -> Result<Vec<String>, StoreError> {
        let mut surfaced = Vec::new();
        for (thread_id, replies) in held {
            let root = self
                .system_row(thread_id)
                .and_then(|row| row.root_message_id.clone());
            let joined = replies.iter().any(|(id, author_id)| {
                root.as_ref() != Some(id)
                    && !self_posted(id)
                    && choice.is_owner_inbound(accounts, author_id)
            });
            if joined && self.surface_thread(store, thread_id, record).await? {
                surfaced.push(thread_id.clone());
            }
        }
        Ok(surfaced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::UserId;
    use crate::store::disabled::DisabledStore;
    use crate::store::fake::FakeStore;
    use crate::system_threads::{glossary_definition_title, SOURCE_OWN_RECORD, SOURCE_TITLE};
    use crate::threads::MessageThread;

    fn channel() -> ChannelId {
        ChannelId("C1".to_owned())
    }

    fn membership(id: &str, is_root: bool) -> MessageThread {
        MessageThread {
            class: None,
            system: None,
            id: id.to_owned(),
            root_message_id: Some(MessageId(format!("root-{id}"))),
            is_root,
            broadcast: false,
            reply_count: Some(1),
            reply_count_exact: true,
            hue: None,
            display_name: None,
            summary: None,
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
        }
    }

    fn message(id: &str, author_id: &str, content: &str, thread: Option<MessageThread>) -> Message {
        let mut message = crate::cache::fixtures::message(id, "someone", content, 1_000);
        message.author_id = UserId(author_id.to_owned());
        message.thread = thread;
        message
    }

    fn root(id: &str, thread: &str, content: &str) -> Message {
        message(id, "bridge", content, Some(membership(thread, true)))
    }

    fn reply(id: &str, author: &str, thread: &str, content: &str) -> Message {
        message(id, author, content, Some(membership(thread, false)))
    }

    fn summary(id: &str, title: &str, root: Option<Message>) -> ThreadSummary {
        ThreadSummary {
            class: None,
            system: None,
            id: id.to_owned(),
            root,
            title: title.to_owned(),
            reply_count: Some(1),
            reply_count_exact: true,
            updated_at: "2026-12-25T12:00:00Z".to_owned(),
            display_name: None,
            summary: None,
            hue: None,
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
        }
    }

    fn trace_class() -> ThreadClass {
        ThreadClass {
            agent: "coordx".to_owned(),
            team: None,
            day: "2026-12-25".to_owned(),
            source: ClassSource::Metadata,
        }
    }

    fn accounts() -> Accounts {
        Accounts {
            owners: ["owner".to_owned()].into(),
            agents: ["agent".to_owned()].into(),
            selves: ["bridge".to_owned()].into(),
        }
    }

    #[tokio::test]
    async fn no_store_means_nothing_classed_and_a_broken_one_says_so() {
        let view = Classification::load(&DisabledStore, &channel())
            .await
            .expect("an unavailable store is a settled answer");
        assert!(view.excluded(false).is_empty());

        let store = FakeStore::new();
        store.fail_next("the disk is full");
        assert!(
            matches!(
                Classification::load(&store, &channel()).await,
                Err(StoreError::Backend(_))
            ),
            "failing open would show infrastructure as unread work"
        );
        // Recording is the other half (`#3470`): the view made this
        // decision from the root in hand, so a refused write leaves it
        // standing in memory rather than taking the channel away, and a
        // later recording pass over the same sighting tries again.
        let mut view = Classification::empty(&channel());
        let weekly = root("r1", "t1", &glossary_definition_title("2026-12-21"));
        store.fail_next("the disk is full");
        // A rootless summary, so no backfill pass in the same call retries
        // the write and hides what the refusal left behind.
        view.observe_summaries(
            &store,
            &[summary(
                "t1",
                &glossary_definition_title("2026-12-21"),
                None,
            )],
            true,
        )
        .await
        .expect("a refused recording isn't a refused channel");
        assert!(view.is_system("t1"));
        assert!(store
            .system_threads(&channel())
            .await
            .expect("list")
            .is_empty());
        view.observe_messages(&store, &[weekly], true)
            .await
            .expect("the store takes writes again");
        assert!(
            store
                .system_thread(&channel(), "t1")
                .await
                .expect("read")
                .is_some(),
            "the unrecorded decision reached the store on the next pass"
        );
        // One malformed candidate degrades the same way: an empty thread id
        // is a row the store won't take, and it mustn't cost the ordinary
        // decision standing beside it, or this one in memory.
        let mut view = Classification::empty(&channel());
        view.observe_messages(
            &store,
            &[
                root("r2", "", &glossary_definition_title("2026-12-21")),
                root("r3", "t3", &glossary_definition_title("2026-12-28")),
            ],
            true,
        )
        .await
        .expect("a malformed candidate isn't a refused channel");
        assert!(view.is_system(""));
        assert!(view.is_system("t3"));
        assert!(store
            .system_thread(&channel(), "t3")
            .await
            .expect("read")
            .is_some());
        // A refused transcript write and a refused surfacing stand in
        // memory too.
        let mut view = Classification::empty(&channel());
        store.fail_next("the disk is full");
        view.observe_messages(
            &store,
            &[root("r4", "t4", "coordx main session trace, 2026-12-25 ET")],
            true,
        )
        .await
        .expect("observe");
        assert!(view.is_transcript("t4"));
        let mut view = Classification::empty(&channel());
        view.observe_messages(
            &DisabledStore,
            &[root("r5", "t5", &glossary_definition_title("2026-12-21"))],
            true,
        )
        .await
        .expect("in memory");
        store.fail_next("the disk is full");
        assert!(view
            .surface_thread(&store, "t5", true)
            .await
            .expect("a refused surfacing still surfaces here"));
        assert!(view.is_surfaced("t5"));
    }

    #[tokio::test]
    async fn a_title_root_classes_its_thread_and_a_carried_stamp_classes_nothing() {
        let store = FakeStore::new();
        let mut view = Classification::load(&store, &channel())
            .await
            .expect("load");
        let weekly = root("r1", "t1", &glossary_definition_title("2026-12-21"));
        let trace = root("r2", "t2", "coordx main session trace, 2026-12-25 ET");
        let mut claimed = root("r3", "t3", "ordinary work");
        claimed.thread.as_mut().expect("thread").system = Some(SystemThread {
            kind: "glossary_definitions".to_owned(),
            source: SOURCE_OWN_RECORD.to_owned(),
        });
        // A trace entry read before its root classes its thread from the
        // class it carries.
        let mut entry = reply("e1", "agent", "t4", "thinking");
        entry.thread.as_mut().expect("thread").class = Some(trace_class());
        view.observe_messages(&store, &[weekly, trace, claimed, entry], true)
            .await
            .expect("observe");

        assert!(view.is_system("t1"));
        assert!(
            view.is_transcript("t2"),
            "a transcript title is derived here too"
        );
        assert!(view.is_transcript("t4"));
        assert!(!view.is_system("t3"), "only this server decides system");
        let row = store
            .system_thread(&channel(), "t1")
            .await
            .expect("read")
            .expect("recorded");
        assert_eq!(row.system.source, SOURCE_TITLE);
        assert_eq!(row.week.as_deref(), Some("2026-12-21"));
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("r1")
        );
        assert!(store.system_threads(&channel()).await.expect("list").len() == 1);

        // Rows follow the flag. The class doesn't.
        let hidden = view.excluded(false);
        assert_eq!(hidden.thread_id_list(), ["t1", "t2", "t4"]);
        assert_eq!(
            hidden.root_message_id_list(),
            ["r1", "r2", "root-t4"],
            "a transcript's known root goes with its thread, as a system root does"
        );
        assert!(
            hidden.covers(None, "r1"),
            "an unanswered root has no thread column"
        );
        let shown = view.excluded(true);
        assert_eq!(
            shown.thread_id_list(),
            ["t2", "t4"],
            "transcripts always go"
        );
        assert_eq!(
            shown.root_message_id_list(),
            ["r2", "root-t4"],
            "and it stays gone with system messages shown"
        );
        assert!(
            view.is_system("t1"),
            "showing shouldn't give it a read state"
        );
        // The owner's own records: a transcript pin stays reachable, and
        // system traffic still follows the flag.
        assert_eq!(view.excluded_system(false).thread_id_list(), ["t1"]);
        assert_eq!(view.excluded_system(false).root_message_id_list(), ["r1"]);
        assert!(view.excluded_system(true).is_empty());

        let mut envelope = reply("m1", "agent", "t1", "Working…");
        envelope.noise = true;
        envelope.bridge_warning = true;
        envelope.thread.as_mut().expect("thread").display_name = Some("named".to_owned());
        envelope.thread.as_mut().expect("thread").summary = Some("a sentence".to_owned());
        assert!(view.is_system_message(&envelope));
        view.stamp_message(&mut envelope);
        let thread = envelope.thread.as_ref().expect("thread");
        assert_eq!(
            thread.system.as_ref().map(|s| s.source.as_str()),
            Some(SOURCE_TITLE)
        );
        assert_eq!(thread.display_name, None);
        assert_eq!(thread.summary, None);
        assert!(!envelope.noise && !envelope.bridge_warning);

        // A root a provider brought without a thread record is still system
        // by its own id, and a stamp nobody here decided clears.
        let mut bare = message("r1", "bridge", "Working…", None);
        bare.noise = true;
        assert!(view.is_system_message(&bare));
        view.stamp_message(&mut bare);
        assert!(!bare.noise);
        let mut claimed = root("r3", "t3", "ordinary work");
        claimed.thread.as_mut().expect("thread").system = Some(SystemThread {
            kind: "glossary_definitions".to_owned(),
            source: SOURCE_OWN_RECORD.to_owned(),
        });
        view.stamp_message(&mut claimed);
        assert_eq!(claimed.thread.expect("thread").system, None);
    }

    #[tokio::test]
    async fn summaries_read_their_root_and_only_a_rootless_one_reads_its_title() {
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let title = glossary_definition_title("2026-12-21");
        // Discord's shape: the thread's name, and no root at all.
        let rootless = summary("d1", &title, None);
        // A root whose first line is the title and whose rest is
        // conversation. Its summary title is that first line exactly, which
        // is why the title mustn't be checked when a root stands.
        let quoted = summary(
            "d2",
            &title,
            Some(root("r2", "d2", &format!("{title}\nwhat does it do?"))),
        );
        // The cache's thread list: no class on the summary, the class still
        // on the root it carries.
        let mut cached_root = root("r3", "d3", "thinking");
        cached_root.thread.as_mut().expect("thread").class = Some(trace_class());
        let cached = summary("d3", "thinking", Some(cached_root));
        let mut page = TimelinePage {
            threads: vec![rootless, quoted],
            thread: Some(cached),
            messages: vec![{
                let mut answer = reply("m1", "agent", "d1", "a definition");
                answer.thread.as_mut().expect("thread").root_message_id =
                    Some(MessageId("r1".to_owned()));
                answer
            }],
            ..TimelinePage::default()
        };
        view.observe_page(&store, &page, true)
            .await
            .expect("observe");
        assert!(view.is_system("d1"));
        assert!(
            !view.is_system("d2"),
            "conversation about the title isn't the thread"
        );
        assert!(view.is_transcript("d3"), "the root's carried class counts");
        let row = view.system_row("d1").expect("system");
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("r1"),
            "a reply backfilled the root a rootless summary couldn't name"
        );
        assert_eq!(
            store
                .system_thread(&channel(), "d1")
                .await
                .expect("read")
                .expect("row")
                .root_message_id,
            row.root_message_id,
            "and the store learned it too"
        );

        page.threads[0].display_name = Some("named".to_owned());
        page.threads[0].summary = Some("a sentence".to_owned());
        view.stamp_page(&mut page);
        assert!(page.threads[0].system.is_some());
        assert_eq!(page.threads[0].display_name, None);
        assert_eq!(page.threads[0].summary, None);
        assert_eq!(page.threads[1].system, None);
        let cached = page.thread.as_ref().expect("selected");
        assert!(cached.class.is_some());
        assert!(
            cached
                .root
                .as_ref()
                .expect("root")
                .thread
                .as_ref()
                .expect("thread")
                .class
                .is_some(),
            "a card and its root don't disagree"
        );

        // A whole root title on a summary, with a name a naming pass filed
        // before anyone classed it.
        let mut named = summary("d4", &title, Some(root("r4", "d4", &title)));
        named.display_name = Some("glossary".to_owned());
        named
            .root
            .as_mut()
            .expect("root")
            .thread
            .as_mut()
            .expect("thread")
            .display_name = Some("glossary".to_owned());
        named.root.as_mut().expect("root").noise = true;
        view.observe_summaries(&store, std::slice::from_ref(&named), true)
            .await
            .expect("observe");
        view.stamp_summary(&mut named);
        assert!(named.system.is_some());
        assert_eq!(named.display_name, None);
        let root = named.root.expect("root");
        assert_eq!(root.thread.expect("thread").display_name, None);
        assert!(!root.noise);
    }

    #[tokio::test]
    async fn a_read_that_may_not_record_still_decides_in_memory() {
        let title = glossary_definition_title("2026-12-21");
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[root("r1", "t1", &title)], false)
            .await
            .expect("the test credential");
        assert!(view.is_system("t1"));
        assert!(
            store
                .system_threads(&channel())
                .await
                .expect("list")
                .is_empty(),
            "its reads write nothing"
        );
        // Surfacing in memory doesn't invent a store row either.
        assert!(view
            .surface_thread(&store, "t1", false)
            .await
            .expect("surface"));
        assert!(view.is_surfaced("t1"));
        assert!(store
            .system_threads(&channel())
            .await
            .expect("list")
            .is_empty());

        let mut view = Classification::empty(&channel());
        view.observe_messages(&DisabledStore, &[root("r1", "t1", &title)], true)
            .await
            .expect("no store to record in");
        assert!(view.is_system("t1"));
        assert!(view
            .surface_thread(&DisabledStore, "t1", true)
            .await
            .expect("surface"));
        assert!(view.is_surfaced("t1"));
        assert!(!view
            .surface_thread(&DisabledStore, "t1", true)
            .await
            .expect("again"));
        assert!(!view
            .surface_thread(&DisabledStore, "ordinary", true)
            .await
            .expect("ordinary"));
    }

    #[tokio::test]
    async fn a_later_recording_pass_writes_what_memory_decided() {
        // A view taught without recording and then recorded from mustn't
        // skip its writes because the sightings change nothing, and a
        // thread surfaced in memory mustn't come back hidden when the store
        // first hears about it.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let weekly = root("r1", "t1", &glossary_definition_title("2026-12-21"));
        let trace = root("r2", "t2", "coordx main session trace, 2026-12-25 ET");
        view.observe_messages(&store, &[weekly.clone(), trace.clone()], false)
            .await
            .expect("in memory");
        assert!(view
            .surface_thread(&store, "t1", false)
            .await
            .expect("surface"));
        view.observe_messages(&store, &[weekly, trace], true)
            .await
            .expect("the same sightings, recording");
        assert!(view.is_surfaced("t1"));
        let row = store
            .system_thread(&channel(), "t1")
            .await
            .expect("read")
            .expect("the decision reached the store");
        assert!(row.surfaced_ms.is_some(), "and it arrived surfaced");
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("r1")
        );
        assert!(store
            .thread_class(&channel(), "t2")
            .await
            .expect("read")
            .is_some());
    }

    #[tokio::test]
    async fn a_surfaced_row_vetoes_re_hiding_and_no_weaker_sighting_fills_a_validated_one() {
        let store = FakeStore::new();
        store
            .record_system_thread(
                &channel(),
                &SystemThreadRecord {
                    thread_id: "t1".to_owned(),
                    system: SystemThread {
                        kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                        source: SOURCE_OWN_RECORD.to_owned(),
                    },
                    week: Some("2026-12-21".to_owned()),
                    root_message_id: None,
                },
            )
            .await
            .expect("this server's own root");
        let surfaced = store
            .surface_system_thread(&channel(), "t1")
            .await
            .expect("surface")
            .expect("row");
        let mut view = Classification::load(&store, &channel())
            .await
            .expect("load");
        assert!(view.is_surfaced("t1"));
        view.observe_messages(
            &store,
            &[root("r1", "t1", &glossary_definition_title("2026-12-21"))],
            true,
        )
        .await
        .expect("a title re-read");
        assert!(
            !view.is_system("t1"),
            "the owner joined it; a title can't hide it again"
        );
        assert!(view.excluded(false).is_empty());
        let row = store
            .system_thread(&channel(), "t1")
            .await
            .expect("read")
            .expect("row");
        assert_eq!(row.surfaced_ms, surfaced.surfaced_ms);
        assert_eq!(row.system.source, SOURCE_OWN_RECORD);
        assert_eq!(
            row.root_message_id, None,
            "a title anybody could have posted doesn't fill a validated row in"
        );
        // The validated half: a caller that can see the root brings it,
        // and that record corrects the row.
        let row = store
            .record_system_thread(
                &channel(),
                &SystemThreadRecord {
                    thread_id: "t1".to_owned(),
                    system: SystemThread {
                        kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                        source: SOURCE_OWN_RECORD.to_owned(),
                    },
                    week: Some("2026-12-21".to_owned()),
                    root_message_id: Some(MessageId("r1".to_owned())),
                },
            )
            .await
            .expect("the validated record");
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("r1")
        );
        assert_eq!(row.surfaced_ms, surfaced.surfaced_ms, "still surfaced");
        // A title row does learn its root from standing here, since that
        // sighting is its own rank.
        store
            .record_system_thread(
                &channel(),
                &SystemThreadRecord {
                    thread_id: "t2".to_owned(),
                    system: SystemThread {
                        kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                        source: SOURCE_TITLE.to_owned(),
                    },
                    week: Some("2026-12-28".to_owned()),
                    root_message_id: None,
                },
            )
            .await
            .expect("a rootless summary classed it");
        let mut view = Classification::load(&store, &channel())
            .await
            .expect("load");
        view.observe_messages(
            &store,
            &[root("r2", "t2", "edited away from the title")],
            true,
        )
        .await
        .expect("the root stands here");
        assert_eq!(
            store
                .system_thread(&channel(), "t2")
                .await
                .expect("read")
                .expect("row")
                .root_message_id
                .as_ref()
                .map(MessageId::as_str),
            Some("r2")
        );
    }

    #[tokio::test]
    async fn a_root_without_a_thread_record_still_classes_by_its_own_id() {
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let title = glossary_definition_title("2026-12-21");
        let bare = message("r1", "bridge", &title, None);
        let quoted = message("r2", "bridge", &format!("{title}\nand what it means"), None);
        view.observe_messages(&store, &[bare.clone(), quoted], true)
            .await
            .expect("observe");
        assert!(view.is_system_message(&bare));
        assert!(view.excluded(false).covers(None, "r1"));
        assert!(!view.excluded(true).covers(None, "r1"), "shown when asked");
        assert!(
            !view.excluded(false).covers(None, "r2"),
            "conversation isn't"
        );
        assert!(!view.mark_counts(None, "r1", i64::MAX), "no read state");
        // The moment a sighting names its thread, the ordinary row takes
        // over and the in-memory entry goes.
        view.observe_messages(&store, &[root("r1", "t1", &title)], true)
            .await
            .expect("the provider gave it a thread");
        assert!(view.is_system("t1"));
        assert!(view.excluded(false).covers(Some("t1"), "r1"));
        assert!(store
            .system_thread(&channel(), "t1")
            .await
            .expect("read")
            .is_some());
    }

    #[tokio::test]
    async fn only_the_owners_reply_surfaces_a_thread() {
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let title = glossary_definition_title("2026-12-21");
        let mut weekly = root("r1", "t1", &title);
        weekly.author_id = UserId("owner".to_owned());
        view.observe_messages(&store, std::slice::from_ref(&weekly), true)
            .await
            .expect("observe");
        let choice = Choice::default();
        // The owner's own root, an agent's answer, and this server posting
        // through the bridge account: none of them joins the thread.
        let quiet = vec![
            weekly,
            reply("m1", "agent", "t1", "a definition"),
            reply("m2", "bridge", "t1", "another request"),
            reply("m3", "someone", "t1", "hello"),
        ];
        assert!(view
            .surface_owner_replies(&store, &quiet, &choice, &accounts(), true)
            .await
            .expect("nobody joined")
            .is_empty());
        assert!(view.is_system("t1"));

        let joined = vec![
            reply("m4", "owner", "t1", "thanks"),
            reply("m5", "owner", "t1", "one more"),
        ];
        assert_eq!(
            view.surface_owner_replies(&store, &joined, &choice, &accounts(), true)
                .await
                .expect("the owner joined"),
            ["t1"],
            "one thread, however many replies"
        );
        assert!(!view.is_system("t1") && view.is_surfaced("t1"));
        assert!(
            store
                .system_thread(&channel(), "t1")
                .await
                .expect("read")
                .expect("row")
                .surfaced_ms
                .is_some(),
            "and the store knows, so the next request agrees"
        );
        let reloaded = Classification::load(&store, &channel())
            .await
            .expect("load");
        assert!(reloaded.is_surfaced("t1"));
    }
    #[tokio::test]
    async fn a_page_for_the_hub_keeps_its_messages_transcript_classes_as_they_arrived() {
        // `#3453`. The hub funnel drops any message carrying a class before
        // the cache and the tails, so a behind read that added a store-known
        // class to a reply would change what the hub keeps. System stamps
        // go on whole, since egress needs them, and a summary itself takes
        // the full stamp because no funnel reads it.
        let store = FakeStore::new();
        store
            .set_thread_class(&channel(), "trace", &trace_class())
            .await
            .expect("class the trace");
        let mut view = Classification::load(&store, &channel())
            .await
            .expect("load");
        let title = glossary_definition_title("2026-12-21");
        let mut carried = reply("e2", "agent", "trace", "classed already");
        carried.thread.as_mut().expect("thread").class = Some(trace_class());
        let mut page = TimelinePage {
            messages: vec![
                root("r1", "weekly", &title),
                reply("m1", "agent", "weekly", "a definition"),
                reply("e1", "agent", "trace", "thinking"),
                carried,
            ],
            threads: vec![
                summary("weekly", &title, Some(root("r1", "weekly", &title))),
                summary(
                    "trace",
                    "thinking",
                    Some(root("e0", "trace", "edited away")),
                ),
            ],
            ..TimelinePage::default()
        };
        view.observe_page(&store, &page, true)
            .await
            .expect("observe");
        view.stamp_page_for_hub(&mut page);

        let thread = |message: &Message| message.thread.clone().expect("thread");
        assert!(thread(&page.messages[1]).system.is_some());
        assert_eq!(
            thread(&page.messages[2]).class,
            None,
            "a store-known class reached a reply on its way into the hub"
        );
        assert!(
            thread(&page.messages[3]).class.is_some(),
            "and one that arrived classed keeps it, so the funnel still drops it"
        );
        assert!(page.threads[0].system.is_some());
        assert!(page.threads[1].class.is_some(), "the summary is whole");
        assert_eq!(
            thread(page.threads[1].root.as_ref().expect("root")).class,
            None,
            "but its root goes through the hub as a message"
        );
        // One message at a time, as a cache correction asks: a trace class
        // the copy kept on a definition answer goes, and an ordinary trace
        // reply keeps exactly what it arrived with.
        let mut correction = reply("m9", "agent", "weekly", "a definition, corrected");
        correction.thread.as_mut().expect("thread").class = Some(trace_class());
        view.stamp_message_for_hub(&mut correction);
        assert_eq!(thread(&correction).class, None);
        assert!(thread(&correction).system.is_some());
        let mut trace = reply("e9", "agent", "trace", "thinking");
        view.stamp_message_for_hub(&mut trace);
        assert_eq!(thread(&trace).class, None, "no store-known class was added");
    }
    fn system_row(thread: &str, root: Option<&str>, surfaced_ms: Option<i64>) -> SystemThreadRow {
        SystemThreadRow {
            channel: channel(),
            thread_id: thread.to_owned(),
            system: SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: SOURCE_TITLE.to_owned(),
            },
            week: Some("2026-12-21".to_owned()),
            root_message_id: root.map(|id| MessageId(id.to_owned())),
            decided_ms: 1_000,
            surfaced_ms,
        }
    }

    fn binding() -> crate::threads::ThreadBindingState {
        crate::threads::ThreadBindingState {
            agent: "coordx".to_owned(),
            state: crate::threads::BindingState::Live,
            ended_reason: None,
            superseded_by: None,
            source: crate::threads::BindingSource::Bridge,
        }
    }

    /// Every reading fact a bridge could claim, plus the pin that stands.
    fn dirty(thread: &mut MessageThread) {
        thread.display_name = Some("named".to_owned());
        thread.summary = Some("a sentence".to_owned());
        thread.unread_count = Some(3);
        thread.unread_exact = true;
        thread.root_done = Some(true);
        thread.replies_done = Some(2);
        thread.binding = Some(Some(binding()));
        thread.pinned = Some(true);
        thread.last_reply_excerpt = Some("a definition".to_owned());
    }

    #[test]
    fn a_mark_counts_only_from_the_moment_the_owner_joined() {
        // The pure rule, with chosen instants: there's no injectable clock,
        // so this is the only honest home for the equal instant.
        let mut view = Classification::empty(&channel());
        view.place(system_row("joined", Some("r1"), Some(5_000)));
        assert!(
            view.has_system_rows() && !view.has_system(),
            "a surfaced-only channel is exactly the case a legacy mark resurrects in"
        );
        assert!(!view.mark_counts(Some("joined"), "m1", 4_999));
        assert!(
            !view.mark_counts(Some("joined"), "m1", 5_000),
            "a mark at the surfacing was written against infrastructure"
        );
        assert!(view.mark_counts(Some("joined"), "m1", 5_001));
        // By root id too, for a copy that names no thread.
        assert!(!view.mark_counts(None, "r1", 5_000));
        assert!(view.mark_counts(None, "r1", 5_001));
        // An id this view can't place stands, or local Done would break on a
        // copy that's merely behind.
        assert!(view.mark_counts(None, "unknown", 1));
        assert!(view.mark_counts(Some("ordinary"), "m2", 1));

        view.place(system_row("weekly", Some("r2"), None));
        assert!(!view.mark_counts(Some("weekly"), "m3", i64::MAX));
        assert!(!view.mark_counts(None, "r2", i64::MAX));
        // An unsurfaced row naming the id wins over a surfaced one.
        view.place(system_row("other", Some("r1"), None));
        assert!(!view.mark_counts(Some("joined"), "r1", 9_000));
    }

    #[tokio::test]
    async fn stamping_takes_bridge_reading_facts_off_a_message_a_card_and_its_root() {
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let title = glossary_definition_title("2026-12-21");
        view.observe_messages(&store, &[root("r1", "weekly", &title)], true)
            .await
            .expect("observe");

        // A reply carrying root-only facts, as a bridge copy can.
        let mut answer = reply("m1", "agent", "weekly", "a definition");
        answer.noise = true;
        dirty(answer.thread.as_mut().expect("thread"));
        view.stamp_message(&mut answer);
        let thread = answer.thread.clone().expect("thread");
        assert!(thread.system.is_some());
        assert_eq!(thread.unread_count, None);
        assert!(!thread.unread_exact);
        assert_eq!(thread.root_done, None);
        assert_eq!(thread.replies_done, None);
        assert_eq!(thread.binding, Some(None));
        assert_eq!(thread.display_name, None);
        assert_eq!(thread.summary, None);
        assert_eq!(thread.pinned, Some(true), "an explicit pin still stands");
        assert_eq!(
            thread.last_reply_excerpt.as_deref(),
            Some("a definition"),
            "row facts describe the thread, not the reading of it"
        );
        assert!(!answer.noise);
        // The wire says null rather than saying nothing, since an absent key
        // would leave the page holding a binding it already had.
        let wire = serde_json::to_value(&answer).expect("serializes");
        assert!(wire["thread"]
            .get("binding")
            .is_some_and(serde_json::Value::is_null));
        assert!(wire["thread"].get("unread_count").is_none());

        // The card and its root, where the root's own copy names another
        // thread: the forced branch is the one under test, since the root
        // isn't system to a stamp of its own.
        let mut carried = root("r1", "somewhere-else", &title);
        dirty(carried.thread.as_mut().expect("thread"));
        carried.noise = true;
        let mut card = summary("weekly", &title, Some(carried));
        card.display_name = Some("named".to_owned());
        card.summary = Some("a sentence".to_owned());
        card.unread_count = Some(3);
        card.unread_exact = true;
        card.root_done = Some(true);
        card.replies_done = Some(2);
        card.binding = Some(binding());
        card.pinned = Some(true);
        view.stamp_summary(&mut card);
        assert!(card.system.is_some());
        assert_eq!(card.unread_count, None);
        assert!(!card.unread_exact);
        assert_eq!(card.root_done, None);
        assert_eq!(card.replies_done, None);
        assert_eq!(card.binding, None);
        assert_eq!(card.display_name, None);
        assert_eq!(card.summary, None);
        assert_eq!(card.pinned, Some(true));
        let card_root = card.root.expect("root");
        let thread = card_root.thread.expect("thread");
        assert!(
            thread.system.is_some(),
            "a card and its root don't disagree"
        );
        assert_eq!(thread.unread_count, None, "the root claimed three unread");
        assert_eq!(thread.root_done, None);
        assert_eq!(thread.replies_done, None);
        assert_eq!(thread.binding, Some(None));
        assert_eq!(thread.pinned, Some(true));
        assert!(!card_root.noise);

        // An ordinary control keeps everything, so the clearing above means
        // something about the class rather than about stamping.
        let mut ordinary = root("r9", "work", "ordinary work");
        dirty(ordinary.thread.as_mut().expect("thread"));
        view.stamp_message(&mut ordinary);
        let thread = ordinary.thread.expect("thread");
        assert_eq!(thread.unread_count, Some(3));
        assert_eq!(thread.root_done, Some(true));
        assert!(matches!(thread.binding, Some(Some(_))));
    }

    #[tokio::test]
    async fn a_provider_name_classes_a_rooted_thread_and_a_derived_title_doesnt() {
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let title = glossary_definition_title("2026-12-21");
        // A Discord forum thread: the name stands apart from the first
        // message, which a native read fetches beside the summary. This is
        // the shape a store loss leaves behind.
        let forum = summary(
            "d1",
            &title,
            Some(root("r1", "d1", "what does a widget mean?")),
        );
        // The Slack control: the title is the root's first line exactly,
        // because this server derived it from that root.
        let quoted = summary(
            "d2",
            &title,
            Some(root("r2", "d2", &format!("{title}\nwhat does it do?"))),
        );
        // And a root that's only a quote of the title derives the bare title
        // too, which a naive first-line check wouldn't see.
        let only_quote = summary("d3", &title, Some(root("r3", "d3", &format!("> {title}"))));
        // A forum trace stands in the weekly thread's own shape (`#3470`):
        // Discord holds the trace title as the thread's name and the root
        // is its first entry, so reading the root alone missed it whole.
        let trace = "coordx main session trace, 2026-12-25 ET";
        let trace_named = summary("d4", trace, Some(root("r4", "d4", "thinking")));
        // Its derived controls, in the weekly controls' shapes: a long
        // root discussing traces with the title on its first line, and a
        // root that's only a quote of it.
        let trace_talk = summary(
            "d5",
            trace,
            Some(root("r5", "d5", &format!("{trace}\nand why traces leak"))),
        );
        let trace_quote = summary("d6", trace, Some(root("r6", "d6", &format!("> {trace}"))));
        // Both titles on one thread, each way round. The system half lands
        // first inside one summary, so neither may write the transcript
        // row the veto exists to prevent.
        let weekly_name_trace_root = summary("d7", &title, Some(root("r7", "d7", trace)));
        let trace_name_weekly_root = summary("d8", trace, Some(root("r8", "d8", &title)));
        view.observe_summaries(
            &store,
            &[
                forum,
                quoted,
                only_quote,
                trace_named,
                trace_talk,
                trace_quote,
                weekly_name_trace_root,
                trace_name_weekly_root,
            ],
            true,
        )
        .await
        .expect("observe");
        assert!(
            view.is_system("d1"),
            "the forum name didn't class its thread"
        );
        let row = store
            .system_thread(&channel(), "d1")
            .await
            .expect("read")
            .expect("recorded");
        assert_eq!(row.week.as_deref(), Some("2026-12-21"));
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("r1")
        );
        assert_eq!(row.system.source, SOURCE_TITLE);
        assert!(
            !view.is_system("d2"),
            "conversation about the title isn't the thread"
        );
        assert!(
            !view.is_system("d3"),
            "a quoted title is still conversation"
        );
        assert!(
            view.is_transcript("d4"),
            "the held trace name didn't class its thread"
        );
        assert_eq!(
            store
                .thread_class(&channel(), "d4")
                .await
                .expect("read")
                .map(|class| (class.agent, class.day, class.source)),
            Some((
                "coordx".to_owned(),
                "2026-12-25".to_owned(),
                ClassSource::Title
            )),
            "the forum trace wasn't recorded from its name"
        );
        assert!(
            !view.is_transcript("d5") && !view.is_transcript("d6"),
            "a derived trace title classed conversation about traces"
        );
        for thread in ["d7", "d8"] {
            assert!(
                view.is_system(thread) && !view.is_transcript(thread),
                "{thread} didn't stay system"
            );
            assert!(
                store
                    .thread_class(&channel(), thread)
                    .await
                    .expect("read")
                    .is_none(),
                "{thread} wrote the transcript row the veto prevents"
            );
            assert!(
                !view.excluded(true).contains_thread(thread),
                "{thread} stayed hidden with system messages shown"
            );
        }
    }

    #[tokio::test]
    async fn a_system_row_vetoes_a_transcript_class_in_either_order_and_after_surfacing() {
        let title = glossary_definition_title("2026-12-21");
        for trace_first in [true, false] {
            let store = FakeStore::new();
            if trace_first {
                store
                    .set_thread_class(&channel(), "weekly", &trace_class())
                    .await
                    .expect("a trace entry classed it first");
            }
            let mut view = Classification::load(&store, &channel())
                .await
                .expect("load");
            view.observe_messages(&store, &[root("r1", "weekly", &title)], true)
                .await
                .expect("observe");
            if !trace_first {
                // A trace-classed reply arriving in a known weekly thread,
                // and a stored row beside it, as another request could leave.
                let mut entry = reply("e1", "agent", "weekly", "thinking");
                entry.thread.as_mut().expect("thread").class = Some(trace_class());
                view.observe_messages(&store, &[entry], true)
                    .await
                    .expect("observe");
                store
                    .set_thread_class(&channel(), "weekly", &trace_class())
                    .await
                    .expect("the store holds both rows");
                view = Classification::load(&store, &channel())
                    .await
                    .expect("reload");
            }
            assert!(view.is_system("weekly"), "trace first: {trace_first}");
            assert!(!view.is_transcript("weekly"));
            assert_eq!(
                view.excluded(true).thread_id_list(),
                Vec::<String>::new(),
                "showing system messages still couldn't show it"
            );
            assert_eq!(view.excluded(false).thread_id_list(), ["weekly"]);
            let mut answer = reply("m1", "agent", "weekly", "a definition");
            answer.thread.as_mut().expect("thread").class = Some(trace_class());
            view.stamp_message(&mut answer);
            let thread = answer.thread.expect("thread");
            assert_eq!(thread.class, None);
            assert!(thread.system.is_some());

            // The owner joining has to bring it back as an ordinary thread.
            assert!(view
                .surface_thread(&store, "weekly", true)
                .await
                .expect("surface"));
            assert!(!view.is_system("weekly") && !view.is_transcript("weekly"));
            assert!(view.excluded(false).is_empty());
            let reloaded = Classification::load(&store, &channel())
                .await
                .expect("reload");
            assert!(reloaded.is_surfaced("weekly") && !reloaded.is_transcript("weekly"));
            assert!(
                store
                    .thread_class(&channel(), "weekly")
                    .await
                    .expect("read")
                    .is_some(),
                "the stored transcript row stays; the view ignores it"
            );
            // And a behind page doesn't hand the hub a carried trace class
            // to drop the ordinary thread's messages by.
            let mut entry = reply("e2", "agent", "weekly", "thinking");
            entry.thread.as_mut().expect("thread").class = Some(trace_class());
            let mut page = TimelinePage {
                messages: vec![entry],
                ..TimelinePage::default()
            };
            reloaded.stamp_page_for_hub(&mut page);
            assert_eq!(
                page.messages[0].thread.as_ref().expect("thread").class,
                None
            );
        }
    }
    #[tokio::test]
    async fn a_threadless_root_joins_its_thread_in_either_order_and_across_calls() {
        // `#3470`, the cold review's first blocker, through the real code:
        // Discord's parser gives a top-level message no thread until one
        // exists, so the root hides by its own id while a reply names a
        // thread nothing has classed. Every door that names both halves has
        // to promote it, and a reply read first has to be remembered.
        let title = glossary_definition_title("2026-12-21");
        let bare = |id: &str| message(id, "bridge", &title, None);
        let answer = |id: &str, thread: &str, root: &str, author: &str| {
            let mut reply = reply(id, author, thread, "a definition");
            reply.thread.as_mut().expect("thread").root_message_id =
                Some(MessageId(root.to_owned()));
            reply
        };

        // Root first, then a reply in a separate call. The owner joining
        // the promoted thread surfaces it, which no surfacing path could
        // do while the root stood alone.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[bare("100")], true)
            .await
            .expect("the threadless root");
        assert!(view.is_system_message(&bare("100")));
        assert_eq!(view.root_only_message_ids(), [MessageId("100".to_owned())]);
        let held = answer("101", "100-thread", "100", "agent");
        view.observe_messages(&store, std::slice::from_ref(&held), true)
            .await
            .expect("a later reply, in its own call");
        assert!(view.is_system("100-thread"), "the root didn't promote");
        assert!(view.is_system_message(&held));
        assert!(view.root_only_message_ids().is_empty());
        assert!(!view.mark_counts(Some("100-thread"), "101", i64::MAX));
        let row = store
            .system_thread(&channel(), "100-thread")
            .await
            .expect("read")
            .expect("promotion recorded an ordinary row");
        assert_eq!(
            row.week.as_deref(),
            Some("2026-12-21"),
            "the week came with it"
        );
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("100")
        );
        assert_eq!(
            view.surface_owner_replies(
                &store,
                &[answer("102", "100-thread", "100", "owner")],
                &Choice::default(),
                &accounts(),
                true,
            )
            .await
            .expect("the owner joined"),
            ["100-thread"]
        );
        assert!(!view.is_system("100-thread") && view.excluded(false).is_empty());

        // Reply first, in its own call and in one page ahead of its root:
        // the join is what the later threadless root finds.
        for together in [false, true] {
            let store = FakeStore::new();
            let mut view = Classification::empty(&channel());
            let held = answer("201", "200-thread", "200", "agent");
            if together {
                view.observe_messages(&store, &[held.clone(), bare("200")], true)
                    .await
                    .expect("one page, reply ahead of its root");
            } else {
                view.observe_messages(&store, std::slice::from_ref(&held), true)
                    .await
                    .expect("the reply alone classes nothing");
                assert!(!view.is_system("200-thread"));
                view.observe_messages(&store, &[bare("200")], true)
                    .await
                    .expect("the root, in a later call");
            }
            assert!(view.is_system("200-thread"), "together: {together}");
            assert!(view.is_system_message(&held));
            assert_eq!(
                store
                    .system_thread(&channel(), "200-thread")
                    .await
                    .expect("read")
                    .expect("recorded")
                    .week
                    .as_deref(),
                Some("2026-12-21")
            );
        }

        // A summary beside its root, and a cache thread record, join the
        // same way — the summary even where the root's text was edited away
        // from the title after this view filed it.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[bare("300"), bare("400")], true)
            .await
            .expect("two threadless roots");
        view.observe_summaries(
            &store,
            &[summary(
                "300-thread",
                "edited away",
                Some(message("300", "bridge", "edited away", None)),
            )],
            true,
        )
        .await
        .expect("a summary names both halves");
        assert!(view.is_system("300-thread"));
        view.observe_thread_roots(
            &store,
            &[("400-thread".to_owned(), MessageId("400".to_owned()))],
            true,
        )
        .await
        .expect("a cache record names both halves");
        assert!(view.is_system("400-thread"));
        assert!(view.is_system_message(&answer("401", "400-thread", "400", "agent")));

        // A rootless summary (Discord's shape, the lookup withheld the
        // root) takes the root an earlier reply joined to its thread, so
        // the row doesn't stand rootless beside a copy that holds it.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[answer("501", "500-thread", "500", "agent")], true)
            .await
            .expect("the reply");
        view.observe_summaries(&store, &[summary("500-thread", &title, None)], true)
            .await
            .expect("the rootless held name");
        assert_eq!(
            view.system_row("500-thread")
                .expect("system")
                .root_message_id
                .as_ref()
                .map(MessageId::as_str),
            Some("500")
        );

        // A sighting with no message behind it (own-read): joins first, so
        // the threadless root promotes in either order too.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_thread_root(&store, "600-thread", &MessageId("600".to_owned()), true)
            .await
            .expect("a reply's sighting");
        view.observe_definition_root_only(&store, &MessageId("600".to_owned()), "2026-12-21", true)
            .await
            .expect("the root's sighting");
        assert!(view.is_system("600-thread"));
        let mut view = Classification::empty(&channel());
        view.observe_definition_root_only(&store, &MessageId("700".to_owned()), "2026-12-21", true)
            .await
            .expect("the root alone");
        assert!(
            !view.mark_counts(None, "700", i64::MAX),
            "no read state by its own id"
        );
        view.observe_thread_root(&store, "700-thread", &MessageId("700".to_owned()), true)
            .await
            .expect("then the reply's join");
        assert!(view.is_system("700-thread"));

        // A transcript's root arrives by join too, whichever half classes
        // first, and it leaves every view with its thread.
        let store = FakeStore::new();
        store
            .set_thread_class(&channel(), "trace", &trace_class())
            .await
            .expect("a trace entry classed it");
        let mut view = Classification::load(&store, &channel())
            .await
            .expect("load");
        assert!(view.excluded(true).root_message_ids.is_empty());
        view.observe_thread_root(&store, "trace", &MessageId("t-root".to_owned()), true)
            .await
            .expect("the cache record");
        assert_eq!(view.excluded(true).root_message_id_list(), ["t-root"]);
        assert_eq!(view.excluded(false).root_message_id_list(), ["t-root"]);
    }

    #[tokio::test]
    async fn a_threadless_hub_stamp_classes_by_its_own_id_without_inventing_a_week() {
        // `#3468`: `Message.system` standing alone is the only evidence a
        // stamped forum root carries, and a stamp names no week. The root
        // therefore files by its own id with the week absent, in the shape
        // the store's row already takes: a join promotes it with the gap
        // still open, and a sighting that does prove a week backfills it.
        let title = glossary_definition_title("2026-12-21");
        let stamped = |id: &str, content: &str, source: &str| {
            let mut root = message(id, "bridge", content, None);
            root.system = Some(SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: source.to_owned(),
            });
            root
        };

        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let forum = stamped("100", "what does kvm mean", SOURCE_TITLE);
        view.observe_hub_stamp(&store, &forum)
            .await
            .expect("the stamp alone");
        assert!(view.is_system_message(&forum));
        assert_eq!(view.root_only_message_ids(), [MessageId("100".to_owned())]);
        assert_eq!(view.excluded(false).root_message_id_list(), ["100"]);
        let mut shown = forum.clone();
        shown.system = None;
        view.stamp_message(&mut shown);
        assert_eq!(
            shown.system, forum.system,
            "a shown threadless root didn't get its mark back"
        );
        view.observe_thread_root(&store, "forum", &MessageId("100".to_owned()), true)
            .await
            .expect("a reply names both halves");
        assert!(view.is_system("forum") && view.root_only_message_ids().is_empty());
        let row = store
            .system_thread(&channel(), "forum")
            .await
            .expect("read")
            .expect("promotion recorded an ordinary row");
        assert_eq!(row.week, None, "promotion invented a week");
        assert_eq!(
            row.root_message_id.as_ref().map(MessageId::as_str),
            Some("100")
        );
        view.observe_summaries(&store, &[summary("forum", &title, None)], true)
            .await
            .expect("the held name turns up");
        assert_eq!(
            store
                .system_thread(&channel(), "forum")
                .await
                .expect("read")
                .expect("recorded")
                .week
                .as_deref(),
            Some("2026-12-21"),
            "the absent week didn't stay backfillable"
        );

        // A week this view already derived survives a stronger stamp, since
        // the stamp has nothing to say about it either way.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[message("200", "bridge", &title, None)], true)
            .await
            .expect("the title root");
        view.observe_hub_stamp(&store, &stamped("200", &title, SOURCE_OWN_RECORD))
            .await
            .expect("the hub copy");
        view.observe_thread_root(&store, "weekly", &MessageId("200".to_owned()), true)
            .await
            .expect("the join");
        let row = store
            .system_thread(&channel(), "weekly")
            .await
            .expect("read")
            .expect("recorded");
        assert_eq!(row.week.as_deref(), Some("2026-12-21"));
        assert_eq!(row.system.source, SOURCE_OWN_RECORD);

        // A surfaced thread absorbs the stamp through its join. Filing the
        // root by its own id here would hide it again beside the ordinary
        // thread the owner is reading.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_summaries(
            &store,
            &[summary(
                "forum",
                &title,
                Some(root("300", "forum", "what does kvm mean")),
            )],
            true,
        )
        .await
        .expect("the forum name");
        assert!(view
            .surface_thread(&store, "forum", true)
            .await
            .expect("the owner joined"));
        let mut bare = stamped("300", "what does kvm mean", SOURCE_TITLE);
        view.observe_hub_stamp(&store, &bare)
            .await
            .expect("a stamped copy from before the reply");
        assert!(!view.is_system_message(&bare) && view.excluded(false).is_empty());
        view.stamp_message(&mut bare);
        assert_eq!(bare.system, None, "a surfaced root kept its mark");
    }

    #[tokio::test]
    async fn a_rootless_reply_joins_a_root_under_the_threads_own_id() {
        // `#3468` review: a bridge copy of a reply can name the thread
        // and no root, where Discord's own client always derives the
        // root from the thread id. The thread id is the starter's id
        // either way, so it's the link, and the view makes the join in
        // either arrival order — the stamped root first, the reply
        // first, and a rootless summary standing in for the reply. An
        // explicit root still wins, and an opaque bridge id joins
        // nothing, which is the residual the hub-stamp documentation
        // states.
        let stamped_root = |id: &str| {
            let mut root = message(id, "bridge", "what does kvm mean", None);
            root.system = Some(SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: SOURCE_TITLE.to_owned(),
            });
            root
        };
        let rootless_reply = |id: &str, author: &str, thread: &str| {
            let mut reply = reply(id, author, thread, "thank you");
            reply.thread.as_mut().expect("thread").root_message_id = None;
            reply
        };

        for order in ["root first", "reply first", "summary first"] {
            let store = FakeStore::new();
            let mut view = Classification::empty(&channel());
            let root = stamped_root("400");
            let owner = rootless_reply("401", "owner", "400");
            match order {
                "root first" => {
                    view.observe_hub_stamp(&store, &root).await.expect("stamp");
                    assert_eq!(view.root_only_message_ids().len(), 1, "{order}");
                    view.observe_messages(&store, std::slice::from_ref(&owner), true)
                        .await
                        .expect("the rootless reply");
                }
                "reply first" => {
                    view.observe_messages(&store, std::slice::from_ref(&owner), true)
                        .await
                        .expect("the rootless reply");
                    view.observe_hub_stamp(&store, &root).await.expect("stamp");
                }
                _ => {
                    view.observe_summaries(&store, &[summary("400", "a forum thread", None)], true)
                        .await
                        .expect("the rootless summary");
                    view.observe_hub_stamp(&store, &root).await.expect("stamp");
                    view.observe_messages(&store, std::slice::from_ref(&owner), true)
                        .await
                        .expect("the rootless reply");
                }
            }
            assert!(
                view.is_system("400") && view.root_only_message_ids().is_empty(),
                "{order}: the root didn't join the thread of its own id"
            );
            // Surfacing covers it now, where a root-only entry never
            // could: the owner's reply brings the exchange back whole.
            let surfaced = view
                .surface_owner_replies(
                    &store,
                    std::slice::from_ref(&owner),
                    &Choice::default(),
                    &accounts(),
                    true,
                )
                .await
                .expect("surfacing");
            assert_eq!(surfaced, ["400"], "{order}");
            assert!(!view.is_system_message(&root), "{order}: root still hidden");
            assert!(view.excluded(false).is_empty(), "{order}");
        }

        // An explicit root is the stronger claim. A thread one reply
        // rooted at "other" doesn't claim a stamped root that happens
        // to carry the thread's id, in either order.
        for order in ["explicit first", "explicit after"] {
            let store = FakeStore::new();
            let mut view = Classification::empty(&channel());
            let mut explicit = reply("402", "agent", "400", "an answer");
            explicit.thread.as_mut().expect("thread").root_message_id =
                Some(MessageId("other".to_owned()));
            let rootless = rootless_reply("401", "owner", "400");
            let msgs = if order == "explicit first" {
                vec![explicit.clone(), rootless.clone()]
            } else {
                vec![rootless.clone(), explicit.clone()]
            };
            for one in &msgs {
                view.observe_messages(&store, std::slice::from_ref(one), true)
                    .await
                    .expect("one copy");
            }
            view.observe_hub_stamp(&store, &stamped_root("400"))
                .await
                .expect("stamp");
            assert!(
                !view.is_system("400") && view.root_only_message_ids().len() == 1,
                "{order}: an explicit root lost to the id link"
            );
        }

        // The transcript twin, root after the rootless entry that named
        // its thread. A transcript row carries no root, so the claim has
        // to land as a join or the bare copy stops hiding altogether —
        // worse than the root-only entry the claim replaced.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let trace = "coordx main session trace, 2026-12-25 ET";
        view.observe_messages(&store, &[rootless_reply("501", "agent", "500")], true)
            .await
            .expect("the rootless entry");
        view.observe_messages(&store, &[message("500", "bridge", trace, None)], true)
            .await
            .expect("the trace root, after its entry");
        assert!(
            view.is_transcript("500"),
            "the root didn't class its thread"
        );
        assert!(
            view.is_transcript_message(&message("500", "bridge", trace, None)),
            "the bare trace root leaked beside its own thread"
        );
        assert_eq!(view.excluded(true).root_message_id_list(), ["500"]);
        assert!(view.root_only_message_ids().is_empty());

        // The residual: an opaque thread id and a reply naming no root
        // link nothing, so the stamped root stays by its own id and the
        // owner's reply surfaces no thread. Nothing here guesses.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let owner = rootless_reply("401", "owner", "thread-1");
        view.observe_messages(&store, std::slice::from_ref(&owner), true)
            .await
            .expect("the opaque reply");
        view.observe_hub_stamp(&store, &stamped_root("400"))
            .await
            .expect("stamp");
        assert!(view.is_system_message(&stamped_root("400")));
        assert!(
            view.surface_owner_replies(
                &store,
                std::slice::from_ref(&owner),
                &Choice::default(),
                &accounts(),
                true,
            )
            .await
            .expect("surfacing")
            .is_empty(),
            "an opaque id guessed a join"
        );
    }

    #[tokio::test]
    async fn a_threadless_trace_title_classes_through_the_joins_in_either_order() {
        // `#3470`, the delta-2 blocker. The resolver handed this view the
        // candidate and the join together, and the threadless branch asked
        // only the weekly title, so the Discord shape the transcript
        // phrase was added for was the one shape that leaked. Every order
        // a join can arrive in gets a view of its own here, because a
        // shared one could pass through a class an earlier order recorded.
        let title = "coordx main session trace, 2026-12-25 ET";
        let bare = |id: &str| message(id, "bridge", title, None);
        let entry = |id: &str, thread: &str, root: &str| {
            let mut reply = reply(id, "agent", thread, "a trace entry");
            reply.thread.as_mut().expect("thread").root_message_id =
                Some(MessageId(root.to_owned()));
            reply
        };

        // The join first, as the resolver teaches the copy's records, and
        // a reply first in its own call and in one page ahead of its root.
        for order in ["record", "reply", "one page"] {
            let store = FakeStore::new();
            let mut view = Classification::empty(&channel());
            match order {
                "record" => {
                    view.observe_thread_roots(
                        &store,
                        &[("trace".to_owned(), MessageId("100".to_owned()))],
                        true,
                    )
                    .await
                    .expect("the cache record");
                    assert!(!view.is_transcript("trace"), "a join classes nothing");
                    view.observe_messages(&store, &[bare("100")], true)
                        .await
                        .expect("the candidate");
                }
                "reply" => {
                    view.observe_messages(&store, &[entry("101", "trace", "100")], true)
                        .await
                        .expect("the entry alone");
                    view.observe_messages(&store, &[bare("100")], true)
                        .await
                        .expect("the root, in a later call");
                }
                _ => {
                    view.observe_messages(
                        &store,
                        &[entry("101", "trace", "100"), bare("100")],
                        true,
                    )
                    .await
                    .expect("one page, entry ahead of its root");
                }
            }
            assert!(
                view.is_transcript("trace"),
                "{order}: the root didn't class"
            );
            assert!(view.is_transcript_message(&bare("100")), "{order}");
            assert!(view.is_transcript_message(&entry("101", "trace", "100")));
            assert_eq!(view.excluded(true).thread_id_list(), ["trace"], "{order}");
            assert_eq!(
                view.excluded(true).root_message_id_list(),
                ["100"],
                "{order}"
            );
            assert_eq!(
                store
                    .thread_class(&channel(), "trace")
                    .await
                    .expect("read")
                    .map(|class| (class.agent, class.source)),
                Some(("coordx".to_owned(), ClassSource::Title)),
                "{order}: the ordinary class wasn't recorded"
            );
        }

        // The root first and unanswered, beside conversation about traces.
        // It hides by its own id like its weekly twin, in both flag states,
        // and a layout-shaped pass that records nothing still promotes it
        // when a join arrives — after which the first recording pass over
        // that same join is what writes the class.
        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        let talk = message(
            "102",
            "bridge",
            &format!("{title}\nand why a long root discussing traces isn't one"),
            None,
        );
        let quoted = message("103", "bridge", &format!("> {title}"), None);
        view.observe_messages(&store, &[bare("100"), talk.clone(), quoted], false)
            .await
            .expect("the unanswered root");
        assert!(view.is_transcript_message(&bare("100")));
        assert!(!view.is_transcript_message(&talk), "conversation classed");
        assert_eq!(view.root_only_message_ids(), [MessageId("100".to_owned())]);
        for shown in [false, true] {
            assert!(view.excluded(shown).covers(None, "100"), "shown: {shown}");
            assert!(!view.excluded(shown).covers(None, "102"), "shown: {shown}");
            assert!(!view.excluded(shown).covers(None, "103"), "shown: {shown}");
        }
        assert!(
            view.transcript_thread_ids().is_empty(),
            "no thread stands yet, so the index has nothing to open"
        );
        view.observe_thread_root(&store, "trace", &MessageId("100".to_owned()), false)
            .await
            .expect("a join, in memory alone");
        assert!(view.is_transcript("trace"));
        assert!(view.root_only_message_ids().is_empty());
        assert!(store
            .thread_class(&channel(), "trace")
            .await
            .expect("read")
            .is_none());
        view.observe_thread_root(&store, "trace", &MessageId("100".to_owned()), true)
            .await
            .expect("the same join, recording");
        assert!(
            store
                .thread_class(&channel(), "trace")
                .await
                .expect("read")
                .is_some(),
            "the in-memory promotion never reached the store"
        );

        // A system row already standing for the thread vetoes the promotion
        // whole, and a weekly title met afterwards wins a root that held a
        // trace entry: neither may leave the root hidden as a transcript
        // with system messages shown.
        let store = FakeStore::new();
        let weekly = glossary_definition_title("2026-12-21");
        let mut view = Classification::empty(&channel());
        view.observe_summaries(
            &store,
            &[summary(
                "both",
                &weekly,
                Some(root("r7", "both", "what does gate mean?")),
            )],
            true,
        )
        .await
        .expect("the forum weekly name");
        view.observe_messages(&store, &[bare("100")], true)
            .await
            .expect("a trace root nobody has claimed");
        view.observe_thread_root(&store, "both", &MessageId("100".to_owned()), true)
            .await
            .expect("the join puts it in the weekly thread");
        assert!(view.is_system("both") && !view.is_transcript("both"));
        assert!(!view.is_transcript_message(&bare("100")));
        assert!(view.excluded(true).is_empty(), "{:?}", view.excluded(true));
        assert!(store
            .thread_class(&channel(), "both")
            .await
            .expect("read")
            .is_none());

        let store = FakeStore::new();
        let mut view = Classification::empty(&channel());
        view.observe_messages(&store, &[bare("100")], true)
            .await
            .expect("the trace title first");
        view.observe_messages(&store, &[message("100", "bridge", &weekly, None)], true)
            .await
            .expect("the root edited to the weekly title");
        assert!(view.is_system_message(&bare("100")));
        assert!(!view.is_transcript_message(&bare("100")));
        assert!(view.excluded(true).is_empty());
    }
}
