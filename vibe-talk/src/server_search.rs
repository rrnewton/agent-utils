//! Searching the server's own copy of its channels: `GET /api/v1/channels/{id}/search` and, for
//! every channel at once, `GET /api/v1/search`. `#605 server-side-search` (`#521
//! server-side-search`).
//!
//! The page searches what it has loaded; this searches what the message cache holds, which with
//! `#595 cache-full-history`'s full mode is each channel's whole history. The language and the
//! matching are [`crate::search_query`]'s, the same rules as the page's copy of them, so a message
//! either finds it or neither does.
//!
//! **Only what the cache may hand out.** A search hands rows out of the cache, so it keeps the
//! gates a served read keeps ([`crate::cache::Sink::search`]): serving on, the channel on the
//! cache's list, its provider's account checked against the file and not suspended, and nothing
//! in doubt. A channel that fails one is not searched, and its scope says why, by code; the answer
//! is still a 200, so the page can say exactly what was and was not searched. Rows not seen since
//! an offer for the channel was dropped ride flagged as stale, while texts only a push brought
//! and replies in a thread in doubt are withheld.
//!
//! **Infrastructure only when asked** (`#3468`). Each channel resolves the same classification its
//! raw surfaces ask — store rows, the copy's title candidates and forum names, the transcript
//! classes its whole rows carry, and surfacing from held replies — before the copy tests anything.
//! Hidden system traffic then leaves in the SQL, before the budget and the limit on either search
//! path, so a definition exchange can't spend the rows or slots an ordinary hit needed and its
//! capped rows don't count as hits the answer may have missed. `include_system` brings it back in
//! `hits` where it stands, marked, where it takes slots like anything else the caller asked for.
//! A configured store that can't answer refuses the search whole, as loading does everywhere:
//! guessing empty would return infrastructure exactly when something's wrong. An unavailable
//! store isn't that case, since the copy classes what it proves and an owner's held reply still
//! surfaces its thread for the answer in hand. The copy gets the same rule a channel at a time:
//! classification and search read different moments, every channel resolving first, so the resolver
//! asks the checked evidence read ([`crate::cache::Sink::try_classification_evidence`]) and a
//! refusal there is that channel's scope, however the gate stands by the time the search would have
//! run. A provider that verifies between the two reads, or a file that refuses the evidence and then
//! answers, therefore can't search a channel on classes only the store proved. This still isn't the
//! cache-only CLI's one snapshot over evidence and rows together, so a root the writer commits
//! between the two reads can arrive unclassed until the next search.
//!
//! Transcript matches keep their own bucket, and they get its own count rather than sharing the
//! ordinary one. Partitioning after the merge had cut everything to the limit was the old shape,
//! and it meant a trace saying the term often enough could answer a search with no ordinary hits
//! at all while more stood below it. The bucket's cap doesn't move where the search resumes,
//! though, and that price is named on the contract: older transcript matches inside a vouched
//! stretch aren't carried. One resume point can't cap both partitions and revisit both, and the
//! ordinary hits are what the limit was asked for.
//!
//! **Both scopes search** (`#1338 vibe-talk-search-cli`). Search is a read: a READ token already
//! reads these same messages through the channel endpoints, so searching them widens no access.
//! The one write in the old path — rendering a hit recorded its paren tag in the shared heading
//! record, confirming it for later readers — is split out: a WRITE caller renders with
//! [`crate::render::fill_page`] exactly as before, a READ caller with
//! [`crate::render::fill_page_readonly`], which finds headings only from tags already confirmed
//! and leaves the record untouched. Classification keeps that promise rather than borrowing the
//! copy reads' policy whole: only a WRITE caller may note a surfacing in this process, while a
//! READ or test caller resolves in the view it was given and writes nothing at all. Nobody records
//! a class here, since a search of the copy isn't a read of the channel. Everything else in the
//! path (the cache search itself, the stamp, the noise marking) touches only the answer's own
//! copies.
//!
//! **What it does not promise: freshness.** A served page rests on a read of the newest end made
//! seconds ago; a search reaches back through stretches the server last listed hours or days ago
//! (`as_of_ms` says when the oldest of those listings began, and `#595 cache-full-history` re-reads
//! them in tiers). A message deleted upstream since its stretch was last listed can still be a hit;
//! Show in channel reads the channel itself, and the hit is a pointer, never the message's last
//! word.
//!
//! **How far back, in the cache's own terms.** Each channel's scope says how far back every
//! message the server holds was tested (`searched_back_to_ms`), the start of what the server's
//! coverage vouches it holds (`held_from_ms`, of top-level messages only on Slack's All, whose
//! replies no claim covers), whether the server holds the channel's whole history (its walk
//! reached the channel's beginning recently and its coverage is not cut at the age limit), and
//! whether that walk is still under way, so the line can say "still expanding". Where a search
//! stopped on its budget, `resume_below_ms` says where the next continues.
//!
//! **No upstream search.** Searching the chat services themselves is deferred (owner,
//! 2026-10-27): `upstream` is always `none`, and the page says so.
//!
//! A hit held only as a push brought it may be a snippet, so it is never handed out as the message
//! (`partial` counts the rows matched on such text); a reply whose own thread is in doubt is left
//! out (`withheld`).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::auth::Scope;
use crate::cache::search::{ChannelSearch, SearchAsk, SearchRefusal, SearchView};
use crate::contract::{SearchResponse, SearchScope};
use crate::model::{ChannelInfo, Message};
use crate::ops::OpError;
use crate::search_query::Day;
use crate::state::AppState;

/// Hits one answer carries in `hits` when the caller names no limit. The
/// transcript bucket takes the same count of its own (`#3468`).
pub const DEFAULT_LIMIT: usize = 50;
/// The most hits one answer carries in either partition.
pub const MAX_LIMIT: usize = 200;
/// About how many rows of one channel one answer tests before it stops and says where to resume.
pub const BUDGET: usize = 20_000;
/// The longest query accepted, in characters.
pub const MAX_QUERY_CHARS: usize = 1_000;

/// What a caller asks.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    /// The query, in the search language.
    pub q: String,
    /// The reader's IANA time zone, for `before:` and `after:`; the server's own when absent or
    /// unknown.
    pub tz: Option<String>,
    /// Only messages created before this instant, in milliseconds (exclusive): the page's loaded
    /// floor, or where an earlier answer said to resume.
    pub below_ms: Option<i64>,
    /// Hits wanted in `hits`, clamped to [`MAX_LIMIT`]. Transcript hits
    /// take the same count of their own.
    pub limit: Option<usize>,
    /// Whether this server's own system messages stand in `hits` where
    /// they stand, marked (`#3468`). False by default, in the spelling
    /// [`crate::system_threads`] settles for every surface; transcripts
    /// aren't the flag's to bring back, since their bucket already carries
    /// them either way.
    pub include_system: bool,
}

/// Search `channels`, newest hit first.
///
/// # Errors
///
/// [`OpError::EmptyQuery`] for a query with no term, or one longer than [`MAX_QUERY_CHARS`];
/// the store's own error where a configured store can't answer a channel's
/// classification, since searching without it would show infrastructure as
/// ordinary work (`#3468`). A copy that can't answer its evidence isn't an
/// error here, because that refusal belongs to one channel's scope.
pub async fn search(
    state: &AppState,
    caller: Scope,
    channels: Vec<ChannelInfo>,
    ask: &Ask,
) -> Result<SearchResponse, OpError> {
    if ask.q.chars().count() > MAX_QUERY_CHARS {
        return Err(OpError::EmptyQuery);
    }
    // `#1825`: a `label:` slug naming any spelling of a group finds the whole
    // group; the cache's subjects carry the raw typed spellings.
    let label_groups = state
        .label_groups
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let zone = ask
        .tz
        .as_deref()
        .and_then(|name| crate::clock::zone(name).ok())
        .unwrap_or_else(|| state.config.timezone.clone());
    let now_ms = crate::store::now_ms();
    // `#2425`: relative days (`after:7d`) are read against the reader's today, in the reader's
    // zone, here, once; past this point every date is an ordinary day.
    let parsed = match zone.date_at_ms(now_ms) {
        Some((year, month, day)) => crate::search_query::parse_on(&ask.q, Day { year, month, day }),
        None => crate::search_query::parse(&ask.q),
    };
    let query = Arc::new(parsed.expand_labels(&|slug| label_groups.expand(slug)));
    if query.is_empty() {
        return Err(OpError::EmptyQuery);
    }
    // `#2425`: the query's own dates bound the rows every channel reads, in SQL, so a row
    // outside them is never read, tested or counted in `examined`, and the budget is spent only
    // inside the window. `below` (the page's floor, or a resume point) clamps from above.
    let (after_day, before_day) = query.date_bounds();
    let from_ms = after_day.map_or(i64::MIN, |day| day_start_ms(&zone, day));
    let to_ms = before_day.map_or(i64::MAX, |day| day_start_ms(&zone, day));
    let below_ms = ask.below_ms.unwrap_or(i64::MAX).min(to_ms);
    let limit = ask.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    // `#3468`: one resolved classification per channel, before any search
    // spends its budget, and every channel's at once as the searches
    // themselves run. A copy read records no class; only a WRITE caller
    // may note a surfacing in this process, because a READ search changes
    // no server state (`#1338`) and the test credential writes nothing.
    let writes = if caller == Scope::Write {
        crate::ops::Writes::Memory
    } else {
        crate::ops::Writes::Nothing
    };
    // The store's error still refuses the search whole, while a copy
    // refusal stays with its channel: the outer results collect first,
    // and the inner ones unzip into the view or the scope each channel
    // gets.
    let resolved: Vec<Result<crate::classification::Classification, SearchRefusal>> =
        futures_util::future::join_all(channels.iter().map(|channel| {
            crate::ops::resolved_classification_for_search(state, &channel.id, writes)
        }))
        .await
        .into_iter()
        .collect::<Result<_, _>>()?;
    let (classifications, refusals): (
        Vec<Option<crate::classification::Classification>>,
        Vec<Option<SearchRefusal>>,
    ) = resolved
        .into_iter()
        .map(|resolved| match resolved {
            Ok(classification) => (Some(classification), None),
            Err(refusal) => (None, Some(refusal)),
        })
        .unzip();
    // The two sets each channel's SQL binds, taken once from the view that
    // will also stamp its hits, so the rows and their marks can't disagree.
    // A refused channel has none, since no SQL of its runs.
    let classes_by_channel: Vec<
        Option<(
            Arc<crate::classification::Excluded>,
            Arc<crate::classification::Excluded>,
        )>,
    > = classifications
        .iter()
        .map(|classification| {
            classification.as_ref().map(|classification| {
                (
                    Arc::new(classification.excluded_system(ask.include_system)),
                    Arc::new(classification.transcript_rows()),
                )
            })
        })
        .collect();
    // `#1853`: only a query naming the built-in label owes each channel its
    // pin set; other searches pass an empty set and never read the store here.
    let mut pinned_by_channel: Vec<Arc<std::collections::HashSet<String>>> =
        Vec::with_capacity(channels.len());
    for channel in &channels {
        let ids = if query.mentions_pinned() {
            state
                .store
                .pins(&channel.id)
                .await
                .map(|held| {
                    held.pins
                        .iter()
                        .map(|pin| pin.snapshot.message_id.as_str().to_owned())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        pinned_by_channel.push(Arc::new(ids));
    }
    // `#2279`: each channel's menu labels, merged into every row as serving merges them.
    let manual_by_channel: Vec<Arc<std::collections::HashMap<String, Vec<String>>>> = {
        let index = state
            .manual_labels
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        channels
            .iter()
            .map(|channel| Arc::new(index.channel(channel.id.as_str())))
            .collect()
    };
    // Every channel at once, each on the blocking pool: the file's readers serve them side by side.
    let searches = channels.iter().enumerate().map(|(index, channel)| {
        let sink = Arc::clone(&state.message_cache);
        let query = Arc::clone(&query);
        let pinned_ids = Arc::clone(&pinned_by_channel[index]);
        let manual_labels = Arc::clone(&manual_by_channel[index]);
        let refusal = refusals[index];
        let classes = classes_by_channel[index].clone();
        let zone = zone.clone();
        let id = channel.id.clone();
        async move {
            // The refusal is the answer for the moment this channel
            // classed in, so it returns before any search: asking the
            // gate again here would let a provider that verified in
            // between search on evidence nobody read.
            if let Some(refusal) = refusal {
                return Err(refusal);
            }
            let (excluded, transcripts) = classes.expect("a channel with no refusal was classed");
            tokio::task::spawn_blocking(move || {
                let day_start = |day: Day| day_start_ms(&zone, day);
                sink.search(
                    &id,
                    &SearchAsk {
                        query: &query,
                        from_ms,
                        below_ms,
                        limit,
                        budget: BUDGET,
                        day_start_ms: &day_start,
                        pinned_ids: &pinned_ids,
                        manual_labels: &manual_labels,
                        excluded: &excluded,
                        transcripts: &transcripts,
                    },
                )
            })
            .await
            .unwrap_or(Err(SearchRefusal::NoCache))
        }
    });
    let searched = futures_util::future::join_all(searches).await;
    let mut scopes = Vec::with_capacity(channels.len());
    // Newest first across every channel: (created, channel index, message).
    // The partitions arrive apart from the cache (`#3468`), classed in SQL
    // before either limit, so nothing here has to guess a class from a
    // stamp a copy happened to carry or a store row on its own. That old
    // partition missed a trace only the copy's title proved, a forum name,
    // and a root no thread record in hand could place.
    let mut found: Vec<(i64, usize, Message)> = Vec::new();
    let mut transcript_found: Vec<(i64, usize, Message)> = Vec::new();
    for (index, (channel, searched)) in channels.iter().zip(searched).enumerate() {
        scopes.push(scope_of(channel, &searched, from_ms, below_ms, now_ms));
        if let Ok(searched) = searched {
            for (hits, into) in [
                (searched.outcome.hits, &mut found),
                (searched.outcome.transcript_hits, &mut transcript_found),
            ] {
                for hit in hits {
                    // As new as the read that put it in the cache, as a served page's copies are.
                    let message = Message {
                        observed_ms: Some(hit.observed_ms),
                        ..hit.message
                    };
                    into.push((hit.created_ms, index, message));
                }
            }
        }
    }
    let resume_below_ms = merge(&mut found, &mut transcript_found, &mut scopes, limit);
    // Both partitions of a channel prepare together, since a WRITE
    // caller's heading record confirms a tag from the batch it renders and
    // splitting the batch would change which headings a trace can confirm.
    // The flag rides beside each message because a threadless trace root
    // carries no stamp to partition by afterwards.
    let mut by_channel: BTreeMap<usize, Vec<(i64, bool, Message)>> = BTreeMap::new();
    for (created_ms, index, message) in found {
        by_channel
            .entry(index)
            .or_default()
            .push((created_ms, false, message));
    }
    for (created_ms, index, message) in transcript_found {
        by_channel
            .entry(index)
            .or_default()
            .push((created_ms, true, message));
    }
    let mut prepared: Vec<(i64, bool, Message)> = Vec::new();
    for (index, rows) in by_channel {
        let (marks, messages): (Vec<(i64, bool)>, Vec<Message>) = rows
            .into_iter()
            .map(|(created_ms, transcript, message)| ((created_ms, transcript), message))
            .unzip();
        let messages = prepare(
            state,
            caller,
            &channels[index],
            // Hits only come from a classed channel, since a refused
            // one returned its scope before searching.
            classifications[index]
                .as_ref()
                .expect("hits came from a classed channel"),
            messages,
        )
        .await;
        // `#3506 mobile-search-unread-only`: which of these hits
        // the reader has dismissed, for the page's Unread only. Asked over
        // the prepared messages the answer hands out, transcripts included,
        // and cut to them as a timeline cuts its marks to its page. The
        // caller is lowered to a reader's, test credential apart: searching
        // the copy isn't a read of the channel, so this answer's own
        // messages are answered as if decided now rather than recorded as
        // a read. That's narrower than recording nothing, and the
        // difference matters here: `dismissed_within` settles whatever
        // sightings the live hub had already queued before it reads the
        // marks, and settling that queue does record the marks it decides.
        // A search can therefore be the thing that brings queued own-read
        // decisions into the store, although it adds no sighting of its own
        // to them. A configured
        // store that can't answer refuses the search whole, as classification
        // does above — guessing none would stand every old read hit as unread.
        let read_caller = if caller == Scope::TestRead {
            caller
        } else {
            Scope::Read
        };
        scopes[index].dismissed = Some(
            crate::ops::dismissed_within(
                state,
                read_caller,
                &channels[index].id,
                &messages,
                classifications[index].as_ref(),
            )
            .await?,
        );
        prepared.extend(
            marks
                .into_iter()
                .zip(messages)
                .map(|((created_ms, transcript), message)| (created_ms, transcript, message)),
        );
    }
    // The cache's own creation times order the answer, rather than a time
    // re-derived from each message's id or timestamp, so the order is the
    // one the merge cut on.
    prepared.sort_by_key(|(created_ms, _, _)| std::cmp::Reverse(*created_ms));
    let (mut hits, mut transcript_hits): (Vec<Message>, Vec<Message>) = (Vec::new(), Vec::new());
    for (_, transcript, message) in prepared {
        if transcript {
            transcript_hits.push(message);
        } else {
            hits.push(message);
        }
    }
    Ok(SearchResponse {
        hits,
        transcript_hits,
        scopes,
        resume_below_ms,
        upstream: "none",
        untrusted_content_notice: crate::untrusted::NOTICE,
    })
}

/// The start of `day` in `zone`, in milliseconds; UTC's for a day the zone cannot place.
fn day_start_ms(zone: &crate::clock::Zone, day: Day) -> i64 {
    zone.day_start_ms(day.year, day.month, day.day)
        .unwrap_or_else(|| day.start_ms_at_offset(0))
}

/// Cut the hits of every channel (newest first once sorted) to one answer, and say where the next
/// resumes; each scope is then clamped to it.
///
/// The answer holds exactly the hits from where it resumes up, where every channel tested every
/// row its exclusion left standing: the newest point a channel stopped on its budget or its own
/// limit, or the millisecond of the last hit the merged limit keeps, every hit of which is kept,
/// so that the next answer, below it, skips no ordinary hit and repeats none. A channel that
/// searched further back than that point says only that point: what lies below it in that channel
/// is the next answer's.
///
/// Transcript hits don't move that point (`#3468`). They trim to the stretch the answer vouches
/// for and then take the limit again across every channel, on a whole millisecond of their own,
/// since each channel capped its bucket without knowing what the others found. Older transcript
/// matches inside the stretch aren't carried, which the contract names.
///
/// `stale` is then counted again from the hits still standing, because it's the one counter that
/// describes what the answer hands out: each scope froze it over its own channel's hits, and a
/// trim here could leave it naming a hit the next answer owns. The rest — examined, capped,
/// partial, withheld — describe rows a channel tested, which trimming the answer doesn't
/// untest, and the merge no longer holds the rows it would need to recount them anyway.
fn merge(
    found: &mut Vec<(i64, usize, Message)>,
    transcript_found: &mut Vec<(i64, usize, Message)>,
    scopes: &mut [SearchScope],
    limit: usize,
) -> Option<i64> {
    found.sort_by_key(|found| std::cmp::Reverse(found.0));
    let mut resume_below_ms = scopes.iter().filter_map(|s| s.resume_below_ms).max();
    if found.len() > limit {
        let last_ms = found[limit - 1].0;
        resume_below_ms = Some(resume_below_ms.map_or(last_ms, |at| at.max(last_ms)));
    }
    if let Some(resume) = resume_below_ms {
        found.retain(|(created_ms, _, _)| *created_ms >= resume);
        transcript_found.retain(|(created_ms, _, _)| *created_ms >= resume);
        for scope in scopes.iter_mut().filter(|scope| scope.state == "searched") {
            scope.resume_below_ms =
                Some(scope.resume_below_ms.map_or(resume, |own| own.max(resume)));
            scope.searched_back_to_ms = scope.searched_back_to_ms.map(|back| back.max(resume));
        }
    }
    transcript_found.sort_by_key(|found| std::cmp::Reverse(found.0));
    if transcript_found.len() > limit {
        let last_ms = transcript_found[limit - 1].0;
        transcript_found.retain(|(created_ms, _, _)| *created_ms >= last_ms);
    }
    // Both trims have had their say, so this counts the answer rather than
    // the searches behind it. A hit carries when the read that put it in
    // the cache ran, and its scope carries the drop, which is all the
    // cache's own count asked.
    for (index, scope) in scopes.iter_mut().enumerate() {
        let stale = found
            .iter()
            .chain(transcript_found.iter())
            .filter(|(_, channel, message)| {
                *channel == index
                    && scope.dropped_ms.is_some_and(|dropped| {
                        message.observed_ms.is_some_and(|seen| seen <= dropped)
                    })
            })
            .count();
        scope.stale = u64::try_from(stale).unwrap_or(u64::MAX);
    }
    resume_below_ms
}

/// Stamp, mark and render one channel's hits as a timeline page's messages are.
///
/// The classification that filtered the channel stamps it too (`#3468`), in
/// both directions: a shown system hit carries its mark and loses any read
/// state a copy still claimed, a trace carries the class the resolved view
/// proved, and a stamp somebody else asserted doesn't survive. Noise is
/// judged from that same view afterwards, so a placeholder in a thread this
/// very search surfaced carries its flag on the first answer rather than
/// the second, while genuine infrastructure stays out of noise.
///
/// A WRITE caller renders exactly as a timeline page does. A READ caller renders without
/// recording paren tags (`#1338 vibe-talk-search-cli`): the search changes no server state.
async fn prepare(
    state: &AppState,
    caller: Scope,
    channel: &ChannelInfo,
    classification: &crate::classification::Classification,
    messages: Vec<Message>,
) -> Vec<Message> {
    let mut page = crate::threads::TimelinePage {
        messages,
        ..crate::threads::TimelinePage::default()
    };
    crate::ops::stamp(state, &mut page.messages);
    classification.stamp_messages(&mut page.messages);
    crate::ops::noise_for(state, &channel.id, classification)
        .await
        .mark(&mut page.messages);
    if caller == Scope::Write {
        crate::render::fill_page(&state.config, &state.headings, channel, &mut page);
    } else {
        crate::render::fill_page_readonly(&state.config, &state.headings, channel, &mut page);
    }
    page.messages
}

/// What one channel's search says of itself. `[from_ms, below_ms)` is the stretch it was asked
/// to search (`#2425`: the query's dates and the page's floor).
fn scope_of(
    channel: &ChannelInfo,
    searched: &Result<ChannelSearch, SearchRefusal>,
    from_ms: i64,
    below_ms: i64,
    now_ms: i64,
) -> SearchScope {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    match searched {
        Err(refusal) => SearchScope {
            channel: channel.clone(),
            state: "not_searched",
            reason: Some(refusal.code()),
            ..SearchScope::empty(channel.clone())
        },
        Ok(searched) => {
            let outcome = &searched.outcome;
            let frontier = searched.frontier.as_ref();
            let horizon = outcome.horizon;
            // The backfill's own reading of "complete": a walk that reached the beginning with
            // every read proving its stretch, begun recently enough (`backfill::channel_history`).
            let complete = frontier
                .and_then(|f| f.complete_started_ms)
                .is_some_and(|began| {
                    now_ms.saturating_sub(began) < crate::cache::REVALIDATE_WITHIN_MS
                });
            let whole =
                !searched.stale_serve && complete && horizon.is_some_and(|h| !h.at_age_limit);
            SearchScope {
                channel: channel.clone(),
                state: "searched",
                reason: None,
                examined: count(outcome.examined),
                searched_back_to_ms: outcome.searched_back_to_ms(from_ms, below_ms),
                held_from_ms: horizon.map(|h| h.from_ms),
                as_of_ms: horizon.map(|h| h.as_of_ms),
                top_level_only: searched.view == SearchView::All,
                whole,
                expanding: frontier.is_some_and(|f| f.cursor.is_some()),
                stuck_reason: crate::backfill::stuck_reason(
                    frontier,
                    frontier.map_or(0, |f| f.effective_progress_ms()),
                    now_ms,
                ),
                capped: count(outcome.capped),
                partial: count(outcome.partial),
                withheld: count(outcome.withheld),
                stale: count(outcome.stale),
                dropped_ms: outcome.dropped_ms,
                resume_below_ms: outcome.resume_below_ms,
                stale_serve: searched.stale_serve,
                // `#3506`: searched, so the answer can prove its hits'
                // read state; `search` fills this once the merge has
                // decided which hits the answer actually hands out.
                dismissed: Some(Vec::new()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChannelId, MessageId};

    fn hit(created_ms: i64, channel: usize) -> (i64, usize, Message) {
        let mut message =
            crate::cache::fixtures::message(&format!("m{created_ms}"), "a", "x", created_ms);
        message.channel_id = ChannelId(format!("c{channel}"));
        (created_ms, channel, message)
    }

    fn scope(resume: Option<i64>, back: Option<i64>) -> SearchScope {
        SearchScope {
            state: "searched",
            resume_below_ms: resume,
            searched_back_to_ms: back,
            ..SearchScope::empty(crate::model::ChannelInfo {
                id: ChannelId("c".to_owned()),
                label: "c".to_owned(),
                writable: false,
                alias: None,
                added: false,
                provider: None,
                write_source: None,
            })
        }
    }

    fn ids(found: &[(i64, usize, Message)]) -> Vec<String> {
        found.iter().map(|(_, _, m)| m.id.0.clone()).collect()
    }

    #[test]
    fn channels_that_stop_at_different_points_answer_only_above_the_newest_stop() {
        // Channel 0 stopped on its budget at 500; channel 1 reached back to 100.
        let mut found = vec![hit(900, 0), hit(700, 1), hit(300, 1), hit(600, 0)];
        let mut scopes = [scope(Some(500), Some(500)), scope(None, Some(100))];
        let resume = merge(&mut found, &mut Vec::new(), &mut scopes, 50);
        assert_eq!(resume, Some(500));
        assert_eq!(
            ids(&found),
            ["m900", "m700", "m600"],
            "channel 1's 300 is the next answer's"
        );
        assert_eq!(
            scopes[1].searched_back_to_ms,
            Some(500),
            "channel 1 claimed past what it showed"
        );
        assert_eq!(
            scopes[1].resume_below_ms,
            Some(500),
            "channel 1 goes on from the same point"
        );
    }

    #[test]
    fn a_limit_cuts_on_a_whole_millisecond_and_clamps_every_channel() {
        let mut found = vec![hit(900, 0), hit(800, 1), hit(800, 0), hit(700, 1)];
        found[2].2.id = MessageId("m800b".to_owned());
        let mut scopes = [scope(None, Some(10)), scope(None, Some(10))];
        let resume = merge(&mut found, &mut Vec::new(), &mut scopes, 2);
        assert_eq!(resume, Some(800));
        assert_eq!(
            ids(&found),
            ["m900", "m800", "m800b"],
            "every hit of the cut millisecond is kept"
        );
        assert!(scopes
            .iter()
            .all(|s| s.searched_back_to_ms == Some(800) && s.resume_below_ms == Some(800)));
    }

    #[test]
    fn transcript_hits_take_their_own_limit_without_moving_where_the_search_resumes() {
        // `#3468`. Traces saying the term newest in both channels used to
        // fill the merged limit and then partition away, so an answer could
        // carry no ordinary hit while more stood below it. The bucket now
        // trims to the stretch the ordinary hits vouched for and takes the
        // limit again across channels, whole millisecond included.
        let mut found = vec![hit(700, 0), hit(600, 1), hit(500, 0)];
        let mut traces = vec![
            hit(990, 0),
            hit(980, 1),
            hit(980, 0),
            hit(970, 1),
            hit(400, 1),
        ];
        traces[2].2.id = MessageId("m980b".to_owned());
        let mut scopes = [scope(None, Some(10)), scope(None, Some(10))];
        let resume = merge(&mut found, &mut traces, &mut scopes, 2);
        assert_eq!(
            resume,
            Some(600),
            "a trace moved where the ordinary search resumes"
        );
        assert_eq!(ids(&found), ["m700", "m600"]);
        assert_eq!(
            ids(&traces),
            ["m990", "m980", "m980b"],
            "the bucket didn't take its own limit on a whole millisecond,              or it kept a trace below the vouched stretch"
        );
        assert!(scopes
            .iter()
            .all(|s| s.searched_back_to_ms == Some(600) && s.resume_below_ms == Some(600)));

        // A budget stop is the other way the stretch ends, and a trace
        // below it is the next answer's however much room the bucket has.
        let mut found = vec![hit(700, 0)];
        let mut traces = vec![hit(900, 0), hit(300, 1)];
        let mut scopes = [scope(Some(500), Some(500)), scope(None, Some(100))];
        assert_eq!(merge(&mut found, &mut traces, &mut scopes, 50), Some(500));
        assert_eq!(ids(&traces), ["m900"]);
    }

    #[test]
    fn stale_counts_the_hits_the_answer_hands_out_not_the_ones_it_trimmed() {
        // `#3468`: each scope froze `stale` over its own channel's hits,
        // and then both trims ran — the resume point took an ordinary hit
        // and the bucket's limit took a trace — so the counter could name
        // hits the next answer owns. The preset counts are wrong on
        // purpose, since a recount that merely adjusted them would pass a
        // fixture that started out right.
        let seen = |mut hit: (i64, usize, Message), at: i64| {
            hit.2.observed_ms = Some(at);
            hit
        };
        let mut found = vec![
            seen(hit(900, 0), 1_100),
            seen(hit(700, 1), 900),
            seen(hit(300, 1), 900),
        ];
        let mut traces = vec![
            seen(hit(990, 0), 900),
            seen(hit(980, 1), 900),
            seen(hit(970, 1), 900),
        ];
        let mut scopes = [scope(Some(500), Some(500)), scope(None, Some(100))];
        for scope in &mut scopes {
            scope.dropped_ms = Some(1_000);
            scope.stale = 5;
            scope.examined = 7;
        }
        assert_eq!(merge(&mut found, &mut traces, &mut scopes, 2), Some(700));
        assert_eq!(ids(&found), ["m900", "m700"]);
        assert_eq!(ids(&traces), ["m990", "m980"]);
        assert_eq!(
            scopes.iter().map(|scope| scope.stale).collect::<Vec<_>>(),
            [1, 2],
            "a trimmed hit still counted as handed out, or a fresh one did"
        );
        assert!(
            scopes.iter().all(|scope| scope.examined == 7),
            "trimming the answer untested rows a channel tested"
        );
    }

    #[test]
    fn with_nothing_cut_every_channel_keeps_its_own_reach() {
        let mut found = vec![hit(900, 0), hit(100, 1)];
        let mut scopes = [scope(None, Some(50)), scope(None, None)];
        assert_eq!(merge(&mut found, &mut Vec::new(), &mut scopes, 50), None);
        assert_eq!(found.len(), 2);
        assert_eq!(scopes[0].searched_back_to_ms, Some(50));
        assert_eq!(scopes[1].resume_below_ms, None);
    }
}
