//! Cache-only read CLI: `search`, `threads` and `thread`. `#2106 vibe-talk-unified-cache-read-cli`.
//!
//! One reader over the local message cache for three jobs the owner kept
//! doing by hand: keyword search at MESSAGE granularity, enumerating the
//! threads active in a window, and reading or searching one thread. It
//! refines the two older readers in place: `prompts` (cache-only, owner
//! messages, no keyword filter) and the server `search` (rich language,
//! but only through a running server with a read token).
//!
//! Cache-only by construction: this module opens the cache file and,
//! where one is configured, the state store read-only, and reads
//! short-ref files from disk. It names no server
//! address, no token and no provider, and makes no network call; the
//! parse rejects the old server flags (`--server`, `--token-file`,
//! `--base-url`) so no caller can drift back to the running server.
//!
//! System traffic (`#3468`): `search`, `threads` and `thread` hide the
//! app's own infrastructure threads — the weekly glossary definition
//! thread is the first kind — unless the caller passes
//! `--include-system`, which shows them where they stand and marked.
//! Agent transcripts stay in every answer either way, because only the
//! system class is filtered here: a transcript is work the owner asked an
//! agent to do, and `thread <trace>` is the most direct way anyone has to
//! read one. `search --mine` and `thread --mine` aren't filtered at all,
//! in any form, since an owner reply in a definition thread is intent no
//! server has surfaced yet; those runs don't even class the channels,
//! which is also what keeps them answering a cache too old to class.
//!
//! The classification is nearly the server's own resolver, run offline
//! (`Reader::classify`): the store's rows read read-only, the copy's
//! title candidates, held names, carried transcript classes and joins fed
//! in the server's order, and surfacing re-derived from the owner's held
//! replies. Reading `system_thread` and nothing else was the smaller
//! change and the wrong one, since it would show a title-only weekly
//! thread nobody has recorded and hide one the owner joined below the
//! store's knowledge. What a file can't carry is the running process's
//! own notes — a thread it surfaced from its own post, a reply the cache
//! no longer holds — and the help says so where a caller will read it.
//! The whole of a run reads the cache in one snapshot, slugs and channel
//! list through to the final listing, because the live writer commits
//! beside these commands and a classification taken a moment before the
//! rows it filters is a classification of a different file.
//!
//! Search semantics (the owner's rule): a hit is a whole MESSAGE. Bare
//! terms are ANDed — a message holding `foo` in one line and `bar` in
//! another is a hit, which neither line grep nor paragraph grep gives —
//! `--any` makes them OR, `"quoted text"` is one contiguous phrase, and
//! matching is case-insensitive (the shared [`crate::search_query::fold`],
//! so accents fold too). The haystack is the author name and the message
//! text, as the page searches. Times are ET wall times: `--since` (end
//! defaults to now), `--until`, `--range FROM..TO`, `--hours`; a date or
//! `"date HH:MM"` in ET. A date-only `--until`/`TO` covers its whole day.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::Context as _;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::cache::ChanKey;
use crate::classification::{Classification, CopyEvidence};
use crate::model::{ChannelId, MessageId};
use crate::prompts::{
    channel_matches, placed_threads, PromptsConfig, IS_PLACED_ROOT, PLACED_IN_THREAD,
    PLACED_THREADS,
};
use crate::system_threads::SystemThread;

/// Help for `vibe-talk search --help` (cache-only).
pub const SEARCH_USAGE: &str = "\
vibe-talk search — search the local message cache, whole messages, no server

USAGE:
    vibe-talk search [TERM...] [\"quoted phrase\"...] [--any] [--mine]
                     [--include-system] [--brief]
                     [--channel <id|name|#name|label|alias>]
                     [--hours N | --since WHEN | --until WHEN | --range FROM..TO]
                     [--limit N] [--json]
                     [--config PATH] [--config-overlay PATH]... [--cache PATH]
                     [--short-refs PATH]...

Reads ONLY local files — the message cache, and the state store beside it where
one is configured, both opened read-only: no server, no provider calls, no
token. A hit is a whole message holding every term (AND);
--any asks for any term. Terms are case-insensitive substrings of the author
and text; a quoted phrase must appear contiguously, and a space at the edge of a term
(or of the whole quoted query) asks for a word boundary on that side, so ' fused'
excludes refused. With no terms and --mine
this is `vibe-talk prompts`: the owner's own messages in the window.

Each hit prints its ET time, channel, author, the whole message (or one line
with --brief), and its thread as long id + slug + :thread: short id
when known. --json prints structured hits.

The app's own infrastructure threads (a glossary definition thread, say) are
hidden unless you pass --include-system, which shows them where they stand,
marked [system: ...]; agent transcripts stay in the answer either way. --mine is
never filtered, plain, --json, --brief or with terms, because an owner reply in a
definition thread is intent no server has surfaced yet, and it carries no mark.
This command classes threads from the cache and the state store alone, so a thread
the running server surfaced from its own post, or from a reply the cache no longer
holds, can still read as system here until the server records it.

TIME (ET, America/New_York; a date or \"date HH:MM\"):
    --hours N        the last N hours, 1 to 168 (default window: 24h)
    --since WHEN     from WHEN to now
    --until WHEN     up to WHEN (a date alone covers its whole day)
    --range F..T     from F to T (a date-alone T covers its whole day)

OPTIONS:
    --mine             only the owner's own messages (configured owner ids),
                       never filtered for system traffic
    --include-system   include the app's own infrastructure threads, marked
    --any              OR the terms instead of AND
    --brief            one line per hit instead of the whole message
    --channel WHICH    only this channel (id, label, alias, or #name)
    --limit N          hits at most, newest first (default: 200; 1 to 1000)
    --cache PATH       the message cache file (else config [message_cache])
    --short-refs PATH  a short-refs.json (agentctl-short-refs/v1); repeatable.
                       Default: the config's [render] short_refs_files
    --json             structured JSON instead of text
    --help             print this message and exit

EXAMPLES:
    vibe-talk search foo bar
    vibe-talk search \"deploy freeze\" --any --since 2026-11-01
    vibe-talk search --mine --hours 48 --brief
";

/// Help for `vibe-talk threads --help`.
pub const THREADS_USAGE: &str = "\
vibe-talk threads — threads active in a window, from the local cache only

USAGE:
    vibe-talk threads [--include-system]
                      [--channel <id|name|#name|label|alias>]
                      [--hours N | --since WHEN | --until WHEN | --range FROM..TO]
                      [--limit N] [--json]
                      [--config PATH] [--config-overlay PATH]... [--cache PATH]
                      [--short-refs PATH]...

Lists every thread with a cached message in the window, newest activity
first: channel, long id, slug and :thread: short id when known, the
message count in the window, and last activity in ET. Cache-only: no
server, no provider calls. Time flags as in `vibe-talk search --help`;
the default window is the last 24 hours. --limit defaults to 200.

The app's own infrastructure threads aren't listed unless you pass
--include-system, which lists them where they stand, marked [system: ...] and
counted like any other thread; agent transcripts list either way.
This command classes threads from the cache and the state store alone, so a thread
the running server surfaced from its own post, or from a reply the cache no longer
holds, can still read as system here until the server records it.

EXAMPLES:
    vibe-talk threads --hours 72
    vibe-talk threads --range 2026-11-01..2026-11-07 --json
";

/// Help for `vibe-talk thread --help`.
pub const THREAD_USAGE: &str = "\
vibe-talk thread — read or search one thread, from the local cache only

USAGE:
    vibe-talk thread <long-id|slug|:thread:N|N> [TERM...] [--any] [--mine]
                     [--include-system] [--brief]
                     [--channel <id|name|#name|label|alias>]
                     [--hours N | --since WHEN | --until WHEN | --range FROM..TO]
                     [--json]
                     [--config PATH] [--config-overlay PATH]... [--cache PATH]
                     [--short-refs PATH]...

Names one thread by its long id (the provider's own thread id), its slug, or its
:thread: short id (a bare number reads as one). Prints the thread's
messages oldest first, whole (or one line each with --brief); with terms,
only the messages holding them (AND, or --any for OR; quoted phrases as in
`vibe-talk search`). Without time flags the whole cached thread is read.
Cache-only: no server, no provider calls.

Naming a system thread without --include-system answers a notice rather than the
thread, as the raw thread detail does, and the notice names neither its count,
its window, its slug nor its channel; --include-system opens it, marked. A
name several threads share is judged over the threads you may see, so a hidden
one doesn't join the count an ambiguity error names. An agent transcript opens
in both states, and --mine shows the owner's own messages in either,
unfiltered and unmarked.
This command classes threads from the cache and the state store alone, so a thread
the running server surfaced from its own post, or from a reply the cache no longer
holds, can still read as system here until the server records it.

EXAMPLES:
    vibe-talk thread 1730000000.000100
    vibe-talk thread runner-wedged --brief
    vibe-talk thread :thread:60 deploy freeze
";

/// One search term: a word, or a quoted phrase that must appear whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    /// The term as typed (unquoted).
    pub text: String,
    /// Whether it was quoted, and so must match contiguously. A bare word
    /// also matches contiguously (substring), so this only records intent
    /// for display; matching treats both as folded substrings.
    pub phrase: bool,
}

/// Split one query string into terms, honouring `"quoted phrases"`.
/// An unclosed quote runs to the end, as the search language does.
#[must_use]
pub fn split_query(input: &str) -> Vec<Term> {
    let mut terms = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut in_quote = false;
    let mut has = false;
    for c in input.chars() {
        if in_quote {
            if c == '"' {
                in_quote = false;
            } else {
                current.push(c);
            }
        } else if c == '"' {
            if !current.is_empty() {
                // `a"b c"`: the word before the quote stands alone.
                terms.push(Term {
                    text: std::mem::take(&mut current),
                    phrase: false,
                });
            }
            in_quote = true;
            quoted = true;
            has = true;
        } else if c.is_whitespace() {
            if has || !current.is_empty() {
                terms.push(Term {
                    text: std::mem::take(&mut current),
                    phrase: quoted,
                });
                quoted = false;
                has = false;
            }
        } else {
            current.push(c);
            has = true;
        }
    }
    if has || !current.is_empty() {
        terms.push(Term {
            text: current,
            phrase: quoted,
        });
    }
    let mut terms: Vec<Term> = terms
        .into_iter()
        .filter(|t| !t.text.trim().is_empty())
        .collect();
    // `#3364 search-spaces`, as the shared language: whitespace at the very edge of the
    // whole query binds the first or last term. A quoted term may already carry the
    // space just inside its quotes; folding makes either one space, so no doubling.
    if input.starts_with(crate::search_query::is_space) {
        if let Some(first) = terms.first_mut() {
            if !first.text.starts_with(crate::search_query::is_space) {
                first.text.insert(0, ' ');
            }
        }
    }
    if input.ends_with(crate::search_query::is_space) {
        if let Some(last) = terms.last_mut() {
            if !last.text.ends_with(crate::search_query::is_space) {
                last.text.push(' ');
            }
        }
    }
    terms
}

/// Terms from positional arguments: several arguments are one term each
/// (a space inside one makes it a phrase); a single argument is split as
/// a query string so typed quotes survive.
fn terms_from(words: &[String]) -> Vec<Term> {
    if words.len() == 1 {
        return split_query(&words[0]);
    }
    let mut terms: Vec<Term> = words
        .iter()
        .map(|w| Term {
            text: w.clone(),
            phrase: w.contains(char::is_whitespace),
        })
        .filter(|t| !t.text.trim().is_empty())
        .collect();
    // `#3364`: a blank first or last argument is still an edge space.
    if words
        .first()
        .is_some_and(|w| w.starts_with(crate::search_query::is_space))
    {
        if let Some(first) = terms.first_mut() {
            if !first.text.starts_with(crate::search_query::is_space) {
                first.text.insert(0, ' ');
            }
        }
    }
    if words
        .last()
        .is_some_and(|w| w.ends_with(crate::search_query::is_space))
    {
        if let Some(last) = terms.last_mut() {
            if !last.text.ends_with(crate::search_query::is_space) {
                last.text.push(' ');
            }
        }
    }
    terms
}

/// Whether a message matches: every term (or any, with `any`) occurs in the
/// folded author + text haystack, an edge space asking for a word boundary on
/// that side (`#3364`, the shared language's own test) and the rest a plain
/// substring. Message granularity: terms may sit anywhere in the one message.
#[must_use]
pub fn message_matches(author: &str, content: &str, terms: &[Term], any: bool) -> bool {
    if terms.is_empty() {
        return true;
    }
    let haystack = crate::search_query::fold(&format!("{author}\n{content}"));
    let hit = |term: &Term| {
        crate::search_query::term_matches(&haystack, &crate::search_query::fold(&term.text))
    };
    if any {
        terms.iter().any(hit)
    } else {
        terms.iter().all(hit)
    }
}

/// Flags shared by the three commands.
#[derive(Debug, Default)]
pub struct Common {
    /// `--config`.
    pub config: Option<PathBuf>,
    /// `--config-overlay`, in order.
    pub overlays: Vec<PathBuf>,
    /// `--cache`.
    pub cache: Option<PathBuf>,
    /// `--short-refs`, in order.
    pub short_refs: Vec<PathBuf>,
    /// `--channel`, as written.
    pub channel: Option<String>,
    /// `--hours`.
    pub hours: Option<u64>,
    /// `--since`, as written.
    pub since: Option<String>,
    /// `--until`, as written.
    pub until: Option<String>,
    /// `--range`, as written (`FROM..TO`).
    pub range: Option<String>,
    /// `--json`.
    pub json: bool,
    /// `--brief`.
    pub brief: bool,
    /// `--mine`.
    pub mine: bool,
    /// `--include-system` (`#3468`), standalone as the other hand-written
    /// commands take it. `search --mine` and `thread --mine` accept it and
    /// have nothing to do with it, since those runs aren't filtered in the
    /// first place, and `threads` goes on ignoring `--mine` as it always
    /// has, so the flag still decides there.
    pub include_system: bool,
    /// `--any`.
    pub any: bool,
    /// `--limit`.
    pub limit: Option<usize>,
}

/// What `search` was asked to do.
#[derive(Debug, Default)]
pub struct SearchOptions {
    /// Shared flags.
    pub common: Common,
    /// The positional terms.
    pub terms: Vec<Term>,
}

/// What `thread` was asked to do.
#[derive(Debug, Default)]
pub struct ThreadOptions {
    /// Shared flags.
    pub common: Common,
    /// The thread reference as written.
    pub reference: String,
    /// The positional terms after the reference.
    pub terms: Vec<Term>,
}

fn take_common(
    arg: String,
    args: &mut std::vec::IntoIter<String>,
    common: &mut Common,
    usage: &str,
) -> anyhow::Result<Option<String>> {
    // Returns Some(word) for a positional, None when a flag was consumed.
    match arg.as_str() {
        "--config" => common.config = Some(args.next().context("--config needs a path")?.into()),
        "--config-overlay" => common
            .overlays
            .push(args.next().context("--config-overlay needs a path")?.into()),
        "--cache" => common.cache = Some(args.next().context("--cache needs a path")?.into()),
        "--short-refs" => common
            .short_refs
            .push(args.next().context("--short-refs needs a path")?.into()),
        "--channel" => common.channel = Some(args.next().context("--channel needs a value")?),
        "--since" => common.since = Some(args.next().context("--since needs a value")?),
        "--until" => common.until = Some(args.next().context("--until needs a value")?),
        "--range" => common.range = Some(args.next().context("--range needs FROM..TO")?),
        "--hours" => {
            let value = args.next().context("--hours needs a number")?;
            common.hours = Some(
                value
                    .parse::<u64>()
                    .with_context(|| format!("--hours takes whole hours, not {value:?}"))?,
            );
        }
        "--limit" => {
            let value = args.next().context("--limit needs a number")?;
            let limit = value
                .parse::<usize>()
                .with_context(|| format!("--limit takes a count, not {value:?}"))?;
            if !(1..=1000).contains(&limit) {
                anyhow::bail!("--limit must be between 1 and 1000, not {limit}");
            }
            common.limit = Some(limit);
        }
        "--json" => common.json = true,
        "--brief" => common.brief = true,
        "--mine" => common.mine = true,
        "--include-system" => common.include_system = true,
        "--any" => common.any = true,
        "--server" | "--token-file" | "--base-url" => anyhow::bail!(
            "{arg} belongs to the old server search; this command is cache-only and never \
             reaches a server\n\n{usage}"
        ),
        other if other.starts_with("--") => {
            anyhow::bail!("unrecognized argument {other:?}\n\n{usage}")
        }
        other => return Ok(Some(other.to_owned())),
    }
    Ok(None)
}

fn check_common(common: &Common) -> anyhow::Result<()> {
    let windows = usize::from(common.hours.is_some())
        + usize::from(common.since.is_some() || common.until.is_some())
        + usize::from(common.range.is_some());
    if common.range.is_some() && (common.since.is_some() || common.until.is_some()) {
        anyhow::bail!("--range already names both ends; drop --since/--until");
    }
    if common.hours.is_some() && windows > 1 {
        anyhow::bail!("--hours names the whole window; drop --since/--until/--range");
    }
    if let Some(hours) = common.hours {
        if !(1..=168).contains(&hours) {
            anyhow::bail!("--hours must be between 1 and 168, not {hours}");
        }
    }
    Ok(())
}

/// Parse the arguments after `search`. `Ok(None)` means `--help` was printed.
///
/// # Errors
///
/// An unknown argument, a flag without its value, or conflicting windows.
pub fn parse_search(
    args: impl IntoIterator<Item = String>,
) -> anyhow::Result<Option<SearchOptions>> {
    let mut options = SearchOptions::default();
    let mut words: Vec<String> = Vec::new();
    // `--help` anywhere prints and exits, as the older commands do.
    let collected: Vec<String> = args.into_iter().collect();
    if collected.iter().any(|a| a == "--help" || a == "-h") {
        print!("{SEARCH_USAGE}");
        return Ok(None);
    }
    let mut iter = collected.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(word) = take_common(arg, &mut iter, &mut options.common, SEARCH_USAGE)? {
            words.push(word);
        }
    }
    check_common(&options.common)?;
    options.terms = terms_from(&words);
    Ok(Some(options))
}

/// Parse the arguments after `threads`. `Ok(None)` means `--help` was printed.
///
/// # Errors
///
/// As [`parse_search`], plus a positional (threads takes none).
pub fn parse_threads(args: impl IntoIterator<Item = String>) -> anyhow::Result<Option<Common>> {
    let mut common = Common::default();
    let collected: Vec<String> = args.into_iter().collect();
    if collected.iter().any(|a| a == "--help" || a == "-h") {
        print!("{THREADS_USAGE}");
        return Ok(None);
    }
    let mut iter = collected.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(word) = take_common(arg, &mut iter, &mut common, THREADS_USAGE)? {
            anyhow::bail!("threads takes no query, got {word:?}\n\n{THREADS_USAGE}");
        }
    }
    check_common(&common)?;
    Ok(Some(common))
}

/// Parse the arguments after `thread`. `Ok(None)` means `--help` was printed.
///
/// # Errors
///
/// As [`parse_search`], plus no thread reference.
pub fn parse_thread(
    args: impl IntoIterator<Item = String>,
) -> anyhow::Result<Option<ThreadOptions>> {
    let mut options = ThreadOptions::default();
    let collected: Vec<String> = args.into_iter().collect();
    if collected.iter().any(|a| a == "--help" || a == "-h") {
        print!("{THREAD_USAGE}");
        return Ok(None);
    }
    let mut iter = collected.into_iter();
    let mut words: Vec<String> = Vec::new();
    while let Some(arg) = iter.next() {
        if let Some(word) = take_common(arg, &mut iter, &mut options.common, THREAD_USAGE)? {
            words.push(word);
        }
    }
    check_common(&options.common)?;
    let Some(reference) = words.first().cloned() else {
        anyhow::bail!("a thread reference is required\n\n{THREAD_USAGE}");
    };
    options.reference = reference;
    options.terms = terms_from(&words[1..]);
    Ok(Some(options))
}

/// Parse an ET instant: RFC 3339, or `YYYY-MM-DD[ HH:MM]` in ET.
/// Reuses the prompts window parser so both commands read times alike.
///
/// # Errors
///
/// The value is neither form.
pub fn parse_instant(raw: &str) -> anyhow::Result<i64> {
    crate::prompts::parse_since(raw)
}

/// Whether `raw` is a bare date (no time of day), and so an `--until`
/// bound covers its whole day.
fn is_date_only(raw: &str) -> bool {
    let raw = raw.trim();
    !raw.contains([' ', 'T']) && crate::search_query::Day::parse(raw).is_some()
}

/// The exclusive end an `--until`/`TO` value names: a bare date ends at
/// the next ET midnight; a date-time is itself.
fn until_bound(raw: &str) -> anyhow::Result<i64> {
    let start = parse_instant(raw)?;
    if is_date_only(raw) {
        Ok(start + 86_400_000)
    } else {
        Ok(start)
    }
}

/// The `[since_ms, until_ms)` window the flags name, at `now_ms`.
///
/// # Errors
///
/// An unreadable time, or an empty or backwards window.
pub fn resolve_window(common: &Common, now_ms: i64) -> anyhow::Result<(i64, i64)> {
    let (since_ms, until_ms) = if let Some(range) = &common.range {
        let Some((from, to)) = range.split_once("..") else {
            anyhow::bail!("--range takes FROM..TO, not {range:?}");
        };
        (parse_instant(from)?, until_bound(to)?)
    } else if common.since.is_some() || common.until.is_some() {
        let since = match &common.since {
            Some(raw) => parse_instant(raw)?,
            None => i64::MIN,
        };
        let until = match &common.until {
            Some(raw) => until_bound(raw)?,
            None => now_ms,
        };
        (since, until)
    } else {
        let hours = common.hours.unwrap_or(24);
        (
            now_ms - i64::try_from(hours).unwrap_or(24) * 3_600_000,
            now_ms,
        )
    };
    if since_ms >= until_ms {
        anyhow::bail!("the window is empty: its start is not before its end");
    }
    Ok((since_ms, until_ms))
}

/// Short references read from `short-refs.json` files: the bridge's
/// `(channel, number)` assignments, kept both ways round. A missing or
/// unparsable file contributes nothing, never a wrong link, exactly as
/// [`crate::short_refs`] treats one.
#[derive(Default)]
struct ShortRefsLite {
    /// `(channel, root ts)` → `:thread:` number.
    by_thread: HashMap<(String, String), u64>,
    /// Number → `(channel, root ts)` candidates.
    by_number: HashMap<u64, Vec<(String, String)>>,
    /// Slug → `(channel, thread)` candidates, from cached root names. The
    /// channel is whole, provider included, because the root that carried
    /// the slug stood in one provider's channel and no other.
    by_slug: HashMap<String, Vec<(ChanKey, String)>>,
}

impl ShortRefsLite {
    fn load(files: &[PathBuf]) -> Self {
        #[derive(serde::Deserialize)]
        struct File {
            schema: String,
            #[serde(default)]
            threads: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            n: u64,
            channel: String,
            root_ts: String,
        }
        let mut out = Self::default();
        for path in files {
            let Ok(body) = std::fs::read_to_string(path) else {
                continue;
            };
            let Ok(file) = serde_json::from_str::<File>(&body) else {
                continue;
            };
            if file.schema != crate::short_refs::SCHEMA {
                continue;
            }
            for entry in file.threads {
                out.by_thread
                    .insert((entry.channel.clone(), entry.root_ts.clone()), entry.n);
                out.by_number
                    .entry(entry.n)
                    .or_default()
                    .push((entry.channel, entry.root_ts));
            }
        }
        out
    }

    /// The `:thread:N` label for a thread, when a file assigns one.
    fn label(&self, channel_id: &str, thread_id: &str) -> Option<String> {
        self.by_thread
            .get(&(channel_id.to_owned(), thread_id.to_owned()))
            .map(|n| format!(":thread:{n}"))
    }
}

/// One cached message as the read CLI hands it out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hit {
    /// Provider channel id.
    pub channel_id: String,
    /// Configured channel label, when configured.
    pub channel: Option<String>,
    /// Provider message id.
    pub message_id: String,
    /// Creation instant, Unix ms.
    pub created_ms: i64,
    /// ET time label, e.g. `2026-11-12 14:24 ET`.
    pub et: String,
    /// Author display name as cached.
    pub author: String,
    /// Author id as cached.
    pub author_id: String,
    /// Message text, whole.
    pub content: String,
    /// Thread long id (the provider's own), when in a thread.
    pub thread_id: Option<String>,
    /// The thread's slug, when a name is filed for it.
    pub thread_slug: Option<String>,
    /// The thread's `:thread:N` short id, when assigned.
    pub thread_short: Option<String>,
    /// Whether the message is its thread's root.
    pub is_root: bool,
    /// Whether the cached text may be partial.
    pub content_partial: bool,
    /// The system class the hit stands in (`#3468`), where the caller
    /// asked for infrastructure with `--include-system`. `None` — and
    /// JSON `null`, as the other absent fields here read — for ordinary
    /// work, for a transcript, and for every `--mine` hit, since those
    /// runs class nothing and mark nothing.
    pub system: Option<SystemThread>,
}

/// A search answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchAnswer {
    /// Window start, Unix ms.
    pub since_ms: i64,
    /// Window end, Unix ms.
    pub until_ms: i64,
    /// Matching messages (newest first; oldest first for a thread read).
    pub hits: Vec<Hit>,
    /// Whether `--limit` cut the answer short.
    pub truncated: bool,
}

/// One thread active in a window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ThreadRow {
    /// Provider channel id.
    pub channel_id: String,
    /// Configured channel label, when configured.
    pub channel: Option<String>,
    /// Thread long id (the provider's own).
    pub thread_id: String,
    /// The thread's slug, when filed.
    pub slug: Option<String>,
    /// The thread's `:thread:N` short id, when assigned.
    pub short_id: Option<String>,
    /// Cached messages of the thread inside the window.
    pub message_count: i64,
    /// Last activity inside the window, Unix ms.
    pub last_activity_ms: i64,
    /// Last activity as an ET label.
    pub last_et: String,
    /// The thread's system class (`#3468`), where `--include-system`
    /// listed it; `None`, and JSON `null`, otherwise.
    pub system: Option<SystemThread>,
}

/// Open the cache read-only. This is the module's only cache door:
/// read-only flags, no writer, no network.
///
/// The per-open pragmas are the cache's own (`#3468`), because the busy
/// timeout in them is what a reader sitting beside a live writer needs.
/// Without it a resolve that met the writer mid-batch answered "database
/// is locked" where the server's own readers would simply have waited,
/// and classing every channel makes that meeting likelier rather than
/// rarer. They go on before the run's snapshot opens, since a pragma is
/// the connection's own setting rather than a reading of the file.
fn open_cache(cache_file: &std::path::Path) -> anyhow::Result<Connection> {
    let connection = Connection::open_with_flags(
        cache_file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("cannot open cache {} read-only", cache_file.display()))?;
    crate::cache::schema::apply_per_open(&connection)
        .with_context(|| format!("preparing cache {} for reading", cache_file.display()))?;
    Ok(connection)
}

fn has_column(connection: &Connection, table: &str, column: &str) -> bool {
    connection
        .query_row(
            &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{column}'"),
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .unwrap_or(false)
}

/// Channel labels: the config's, widened by the state store's learned
/// names when that file is there (as `prompts` reads them).
fn channel_labels(config: &PromptsConfig) -> HashMap<String, String> {
    let mut labels: HashMap<String, String> = config
        .channels
        .iter()
        .map(|c| (c.id.as_str().to_owned(), c.display_name().to_owned()))
        .collect();
    if let Some(store_path) = &config.storage_path {
        if let Ok(store) = Connection::open_with_flags(
            store_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            for sql in [
                "SELECT channel_id, label FROM added_channels",
                "SELECT channel_id, alias FROM channel_aliases",
            ] {
                if let Ok(mut statement) = store.prepare(sql) {
                    if let Ok(rows) = statement.query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    }) {
                        for row in rows.flatten() {
                            labels.insert(row.0, row.1.trim_start_matches('#').to_owned());
                        }
                    }
                }
            }
        }
    }
    labels
}

/// The configured channel ids a `--channel` value selects; an unknown
/// name selects the value itself as a channel id (a cached channel the
/// config does not list still answers to its id, as in `prompts`).
fn selected_channels(config: &PromptsConfig, want: Option<&str>) -> Option<Vec<String>> {
    let want = want?;
    let ids: Vec<String> = config
        .channels
        .iter()
        .filter(|c| channel_matches(want, c))
        .map(|c| c.id.as_str().to_owned())
        .collect();
    if ids.is_empty() {
        Some(vec![want.trim().trim_start_matches('#').trim().to_owned()])
    } else {
        Some(ids)
    }
}

/// Thread slugs from cached roots: a root's stored `thread.display_name`,
/// held to slug shape. Built once per run from the `extra` column, with
/// the root placed by [`PLACED_THREADS`] so an unanswered root's slug
/// names its thread as its long id already could — every thread it
/// stands in, where two records claim one root, leaving resolution to
/// judge the candidates — and keyed by the whole channel so one
/// provider's slug can't label another's thread of the same name.
fn thread_slugs(connection: &Connection) -> HashMap<(ChanKey, String), String> {
    let mut out = HashMap::new();
    if !has_column(connection, "message", "extra") {
        return out;
    }
    let Ok(mut statement) = connection.prepare(&format!(
        "SELECT c.provider_key, c.channel_id, placed.value, m.extra \
         FROM message m JOIN channel c ON c.chan = m.chan, \
              json_each({PLACED_THREADS}) placed \
         WHERE {IS_PLACED_ROOT}"
    )) else {
        return out;
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            ChanKey::new(row.get::<_, String>(0)?, row.get::<_, String>(1)?),
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return out;
    };
    for row in rows.flatten() {
        #[derive(serde::Deserialize)]
        struct Extra {
            thread: Option<Thread>,
        }
        #[derive(serde::Deserialize)]
        struct Thread {
            display_name: Option<String>,
        }
        if let Ok(extra) = serde_json::from_str::<Extra>(&row.2) {
            if let Some(name) = extra.thread.and_then(|t| t.display_name) {
                if crate::summarize::threads::valid_thread_slug(&name) {
                    out.insert((row.0, row.1), name);
                }
            }
        }
    }
    out
}

/// One message listing: a window, its filters, its order and its cap.
struct MessageQuery<'a> {
    since_ms: i64,
    until_ms: i64,
    /// One thread in one channel (`#3468`). The channel travels with the
    /// id because two providers can hold a channel of one id, and a thread
    /// read that asked the bare id would quietly merge their threads.
    thread: Option<(&'a ChanKey, &'a str)>,
    terms: &'a [Term],
    any: bool,
    mine: bool,
    newest_first: bool,
    limit: usize,
}

/// One cached message row, as the listing query reads it (`#3468`).
struct MessageRow {
    /// Which provider's channel it stands in. The provider half matters
    /// here and nowhere else in the answer: classes are keyed by it, since
    /// two providers can hold a channel of one id.
    chan: ChanKey,
    message_id: String,
    created_ms: i64,
    author: String,
    author_id: String,
    content: String,
    /// The thread column, which is what the answer displays.
    thread_id: Option<String>,
    /// Every thread [`PLACED_THREADS`] puts the row in: its column
    /// alone, or its `extra` beside every record naming it as a root.
    placed: Vec<String>,
    /// Whether anything in the copy knows the row as a root
    /// ([`IS_PLACED_ROOT`]), its own flag or a record.
    is_root: i64,
    partial: i64,
}

/// A thread reference as the caller spelled it, kept beside its
/// candidates so an error can name the reference without knowing more
/// about the candidates than the caller may learn (`#3468`).
enum ThreadReference {
    Number(u64),
    Slug(String),
    Long(String),
}

impl ThreadReference {
    /// The refusal for candidates the caller may learn about, and only
    /// those: a hidden candidate never reaches this call, so it can name
    /// neither the count nor a channel, provider or thread id here.
    fn ambiguity(&self, candidates: &[(ChanKey, String)]) -> String {
        let named = candidates
            .iter()
            .map(|(chan, thread)| format!("{}/{}/{thread}", chan.provider_key, chan.channel_id))
            .collect::<Vec<_>>()
            .join(", ");
        match self {
            Self::Number(n) => format!(
                ":thread:{n} names {} threads; --channel settles it where their \
                 ids differ: {named}",
                candidates.len()
            ),
            Self::Slug(reference) => format!(
                "slug {reference:?} names {} threads; --channel settles it where \
                 their ids differ",
                candidates.len()
            ),
            Self::Long(reference) => format!(
                "{reference:?} is a thread in {} channels; --channel settles it \
                 where their ids differ: {}",
                candidates.len(),
                candidates
                    .iter()
                    .map(|(chan, _)| format!("{}/{}", chan.provider_key, chan.channel_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// What a reference naming hidden threads of more than one id
    /// answers. The notice is for an exact name, and this name wasn't
    /// one, so there's no thread id to put in it; the refusal still says
    /// no count and names no candidate, and the flag is what tells them
    /// apart.
    fn system_only(&self) -> String {
        match self {
            Self::Number(n) => {
                format!(":thread:{n} is a system thread: pass --include-system to open it")
            }
            Self::Slug(reference) => {
                format!("slug {reference:?} is a system thread: pass --include-system to open it")
            }
            // One long id is one id however many channels hold it, so
            // that reference always reaches the notice instead.
            Self::Long(reference) => {
                format!("{reference:?} is a system thread: pass --include-system to open it")
            }
        }
    }
}

/// What resolving a thread reference settled on (`#3468`).
enum ThreadResolution {
    /// A thread to open, in its channel.
    Open(ChanKey, String),
    /// A hidden system thread named exactly, by its thread id alone:
    /// the notice is the whole answer, so no channel travels with it.
    Notice(String),
}

/// The reader's working set, built once per command inside the cache
/// snapshot the command holds (`#3468`).
///
/// The connection is borrowed rather than owned because the transaction
/// isn't this reader's to open or close. The command begins it before
/// the reader exists — the slugs are a reading of the file too — and
/// rolls it back after the listing, so the connection lives in that
/// frame and everything here simply reads through it.
struct Reader<'c> {
    connection: &'c Connection,
    labels: HashMap<String, String>,
    slugs: HashMap<(ChanKey, String), String>,
    shorts: ShortRefsLite,
    channels: Option<Vec<String>>,
    owners: Vec<String>,
    /// `--include-system`, as asked.
    include_system: bool,
    /// One resolved classification per channel this run classes, keyed by
    /// provider and channel (`#3468`).
    classes: HashMap<ChanKey, Classification>,
    /// Whether this run classed anything at all. Separate from the map
    /// being empty, because a `--mine` run mustn't be mistaken for a run
    /// whose cache holds no channels: the first filters nothing on
    /// purpose, and the second has a row it can't answer for.
    classed: bool,
}

impl<'c> Reader<'c> {
    /// The working set for one run, over a cache connection its caller
    /// already holds a snapshot of. The slugs come from the cache, so
    /// they belong inside that snapshot beside the rows they'll label.
    fn new(config: &PromptsConfig, connection: &'c Connection, common: &Common) -> Self {
        let mut shorts = ShortRefsLite::load(&short_ref_files(config, common));
        let slugs = thread_slugs(connection);
        for ((channel, thread), slug) in &slugs {
            shorts
                .by_slug
                .entry(slug.clone())
                .or_default()
                .push((channel.clone(), thread.clone()));
        }
        Self {
            labels: channel_labels(config),
            slugs,
            shorts,
            channels: selected_channels(config, common.channel.as_deref()),
            owners: crate::prompts::owner_ids(config),
            include_system: common.include_system,
            classes: HashMap::new(),
            classed: false,
            connection,
        }
    }

    /// The channels the cache holds that this run may answer from, each
    /// with its provider: the `--channel` selection where one was named,
    /// and every channel in the file otherwise (`#3468`).
    ///
    /// A selection names channel ids, since that's what the configuration
    /// and the flag speak, so one id can select a channel from each of two
    /// providers and both get classed. A selected id the cache doesn't hold
    /// needs no classification, because no row can come from it.
    fn cache_channels(&self) -> anyhow::Result<Vec<ChanKey>> {
        let mut sql = String::from("SELECT provider_key, channel_id FROM channel");
        let mut params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(ids) = &self.channels {
            let marks = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            sql.push_str(&format!(" WHERE channel_id IN ({marks})"));
            params.extend(ids.iter().cloned().map(rusqlite::types::Value::from));
        }
        sql.push_str(" ORDER BY provider_key, channel_id");
        let mut statement = self
            .connection
            .prepare(&sql)
            .context("preparing the cache channel query")?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(ChanKey::new(
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                ))
            })
            .context("reading the cache's channels")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.context("reading a cached channel")?);
        }
        Ok(out)
    }

    /// Resolve one classification per channel in `chans`, offline
    /// (`#3468`): nearly the whole server resolver, run over the two files.
    ///
    /// The store's rows come first, read whole and read-only
    /// ([`crate::store::sqlite::read_offline_rows`]), and the copy's
    /// evidence follows in the server's own order
    /// ([`Classification::observe_copy_evidence`]). Surfacing runs after
    /// both, from the owner's held replies in every system thread that
    /// leaves standing, which is what brings back a thread the owner
    /// joined below the store's knowledge. Nothing here records a
    /// decision: every observe takes `record: false`, which never touches
    /// the store it's handed, so the disabled store below is a formality
    /// rather than a door. Each run therefore re-derives what the server
    /// would remember, exactly as a server with no store does.
    ///
    /// The caller owes this a snapshot of the cache that stays open
    /// through the listing it's classing for
    /// ([`crate::prompts::in_one_cache_snapshot_async`]). The evidence
    /// read joins a transaction that's already open and the held replies
    /// after it are a plain select, so the caller's snapshot is the only
    /// thing keeping them to one moment: without one around the run, a
    /// writer committing a weekly root between here and the listing
    /// would leave the listing holding a thread this classification has
    /// never seen, and nothing would stamp it. The store can't join it:
    /// it's another file, read in a snapshot of its own below, so a
    /// recording the server makes after that read belongs to the next
    /// run, the same limit the help already names for a thread the
    /// server surfaced from its own post.
    ///
    /// Who the owner is follows the server too. The synced identity choice
    /// comes from the store's settings, the configured owners and coding
    /// agents from the lenient configuration, and the accounts the server
    /// posts as from the cache's `account` table, where the sink recorded
    /// each provider's verified identity. Two things a file can't carry
    /// are worth naming rather than papering over. There's no pending-self
    /// gate here, because that gate waits for a provider to say which
    /// account it posts as and nothing offline is going to be told; a
    /// provider whose account the cache never recorded therefore leaves
    /// its bot unnamed, where the server would hold surfacing back for one
    /// read. And there are no notes about this process's own posts, so a
    /// thread the running server surfaced from a page reply can still read
    /// as system here until the server records it. The help says that last
    /// one where a caller will read it.
    ///
    /// An old cache refuses rather than degrades. Classing needs
    /// `thread.held_name`, and a reader that answered anyway would be
    /// quietly missing every forum name, which reads as a thread being
    /// ordinary instead of as a file being old. The check stands here and
    /// not at the open, so `--mine` and `prompts`, which class nothing,
    /// go on answering a cache from before that column existed. A store
    /// that exists and won't answer fails the command for the same reason;
    /// no `[storage]` at all, or a path with nothing at it, is the
    /// deployment having no store, and title plus cache classification is
    /// the honest answer there.
    async fn classify(&mut self, config: &PromptsConfig, chans: &[ChanKey]) -> anyhow::Result<()> {
        let version: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .context("reading the cache schema version")?;
        if version < crate::cache::CLASSIFICATION_SCHEMA {
            anyhow::bail!(
                "the message cache is at schema {version} and classing its threads needs \
                 schema {}, which added a thread's held name; this command opens the file \
                 read-only and can't migrate it, so start the server once and let it do the \
                 migration, then ask again",
                crate::cache::CLASSIFICATION_SCHEMA
            );
        }
        // The store, the settings and the posting accounts are each read
        // once for the whole run, however many channels it classes.
        let stored = match &config.storage_path {
            Some(path) => crate::store::sqlite::read_offline_rows(path)
                .with_context(|| format!("reading the state store {}", path.display()))?
                .unwrap_or_default(),
            None => crate::store::sqlite::OfflineRows::default(),
        };
        let choice = crate::own_read::Choice::from_settings(&stored.settings);
        let accounts = crate::own_read::Accounts {
            owners: config.owner_ids.iter().cloned().collect(),
            agents: config.coding_agent_user_ids.iter().cloned().collect(),
            selves: self.posting_accounts()?,
        };
        let store = crate::store::disabled::DisabledStore;
        for chan in chans {
            // The store keys its rows by channel id alone, as the server's
            // own classification does, so two providers holding a channel
            // of one id share the recorded rows while each keeps its own
            // copy's evidence.
            let channel = ChannelId(chan.channel_id.clone());
            let mut classification = Classification::from_rows(
                &channel,
                stored
                    .transcripts
                    .iter()
                    .filter(|row| row.channel == channel)
                    .cloned()
                    .collect(),
                stored
                    .system
                    .iter()
                    .filter(|row| row.channel == channel)
                    .cloned()
                    .collect(),
            );
            let known = classification.known_thread_ids();
            let evidence =
                crate::cache::offline_classification_evidence(self.connection, chan, &known)
                    .with_context(|| {
                        format!("reading classification evidence for {}", chan.channel_id)
                    })?;
            let held_names: Vec<_> = evidence
                .held_names
                .iter()
                .map(|held| (held.summary.clone(), held.root_id.clone()))
                .collect();
            let transcripts: Vec<_> = evidence
                .transcripts
                .iter()
                .map(|carried| (carried.thread_id.clone(), carried.class.clone()))
                .collect();
            classification
                .observe_copy_evidence(
                    &store,
                    &CopyEvidence {
                        candidates: &evidence.candidates,
                        held_names: &held_names,
                        transcripts: &transcripts,
                        joins: &evidence.joins,
                    },
                    false,
                )
                .await?;
            let mut system: Vec<String> = classification.system_thread_ids().into_iter().collect();
            system.sort();
            if !system.is_empty() {
                let held: Vec<(String, Vec<(MessageId, String)>)> =
                    crate::cache::offline_thread_facts(self.connection, chan, &system)
                        .with_context(|| format!("reading held replies for {}", chan.channel_id))?
                        .into_iter()
                        .map(|fact| {
                            (
                                fact.thread_id,
                                fact.replies
                                    .into_iter()
                                    .map(|reply| (reply.id, reply.author_id.as_str().to_owned()))
                                    .collect(),
                            )
                        })
                        .collect();
                classification
                    .surface_held_replies(
                        &store,
                        &held,
                        &choice,
                        &accounts,
                        // No notes about a running process's own posts
                        // reach a reader of the file.
                        &|_| false,
                        false,
                    )
                    .await?;
            }
            self.classes.insert(chan.clone(), classification);
        }
        self.classed = true;
        Ok(())
    }

    /// The accounts the server posts as, from the account the cache
    /// recorded for each provider (`#3468`). Every provider's, as the
    /// server collects its selves, since the inbound test excludes an
    /// account rather than asking whose channel it spoke in.
    fn posting_accounts(&self) -> anyhow::Result<std::collections::HashSet<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT account_id FROM account")
            .context("preparing the cache account query")?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .context("reading the cache's accounts")?;
        let mut out = std::collections::HashSet::new();
        for row in rows {
            let id = row.context("reading a cached account")?;
            if !id.is_empty() {
                out.insert(id);
            }
        }
        Ok(out)
    }

    /// The classification one channel earned this run, where this run
    /// classed anything (`#3468`).
    ///
    /// A run that classed nothing answers `None` for everything, which is
    /// the `--mine` exemption stated as code rather than as a condition
    /// each caller has to remember. A channel a classing run didn't class
    /// is an error instead, because treating its rows as ordinary would
    /// fail open over a bug in which channels this run asked for.
    fn classification(&self, chan: &ChanKey) -> anyhow::Result<Option<&Classification>> {
        if !self.classed {
            return Ok(None);
        }
        let Some(classification) = self.classes.get(chan) else {
            anyhow::bail!(
                "this run didn't class channel {} of provider {}, so it can't say whether \
                 its rows are infrastructure",
                chan.channel_id,
                chan.provider_key
            );
        };
        Ok(Some(classification))
    }

    /// The system stamp one held row earns from every thread it stands
    /// in: the one call the filter and the mark both take, so a shown row
    /// can't be marked by a different view from the one that let it
    /// through. Any placement classing it is enough, as the server's
    /// layout leaves a row out where any of its threads is excluded
    /// (`#3468` review).
    fn system_stamp(
        &self,
        chan: &ChanKey,
        threads: &[String],
        message_id: &str,
    ) -> anyhow::Result<Option<SystemThread>> {
        Ok(self
            .classification(chan)?
            .and_then(|view| view.system_stamp_placed(threads, message_id)))
    }

    /// The system stamp one thread carries in its own right, beside the
    /// roots it holds: what resolution and the thread list ask. A root
    /// hidden through another record mustn't notice or mark the ordinary
    /// thread beside it, since that thread's replies are still the
    /// caller's — the row goes, the thread stays.
    fn system_stamp_thread(
        &self,
        chan: &ChanKey,
        thread_id: &str,
        roots: &[String],
    ) -> anyhow::Result<Option<SystemThread>> {
        Ok(self
            .classification(chan)?
            .and_then(|view| view.system_stamp_thread(thread_id, roots)))
    }

    /// One row as the answer prints it. `named` is the thread the
    /// caller asked to open, where one was named: that command knows
    /// where it placed every row it's printing, so a bare root prints
    /// in its thread rather than threadless inside it (`#3468` review).
    /// A search names no thread, and its display keeps the column, as it
    /// always has — quietly giving every threadless root a thread there
    /// would change every answer rather than the hidden ones. The root
    /// flag follows what the copy knows either way, since a record
    /// naming the row is a fact about the row, not about the surface.
    fn hit(&self, row: &MessageRow, system: Option<SystemThread>, named: Option<&str>) -> Hit {
        let channel_id = &row.chan.channel_id;
        let shown_thread = named.map(str::to_owned).or_else(|| row.thread_id.clone());
        let (slug, short) = match &shown_thread {
            Some(thread) => (
                self.slugs.get(&(row.chan.clone(), thread.clone())).cloned(),
                self.shorts.label(channel_id, thread),
            ),
            None => (None, None),
        };
        Hit {
            channel: self.labels.get(channel_id).cloned(),
            channel_id: channel_id.clone(),
            message_id: row.message_id.clone(),
            created_ms: row.created_ms,
            et: crate::prompts::et_label(row.created_ms),
            author: row.author.clone(),
            author_id: row.author_id.clone(),
            content: row.content.clone(),
            thread_id: shown_thread,
            thread_slug: slug,
            thread_short: short,
            is_root: row.is_root != 0,
            content_partial: row.partial != 0,
            system,
        }
    }

    /// Messages in `[since_ms, until_ms)` matching every filter, in the
    /// order named (`newest_first`), capped at `limit` after matching.
    /// Matching happens in Rust over the whole message, so terms split
    /// across lines still hit: that is the message granularity.
    ///
    /// Hidden system rows go before the cap (`#3468`), and before the term
    /// test beside it, so infrastructure spends neither a place under
    /// `--limit` nor the answer's honesty: a window whose only rows past
    /// the cap were hidden isn't truncated, because nothing the caller
    /// asked for was left out. One stamp decides both halves, so a row
    /// `--include-system` let through carries the mark that let it
    /// through. Transcripts aren't asked about at all here, which is what
    /// keeps them in the answer in both states.
    ///
    /// A thread read names its channel and places its rows by
    /// [`PLACED_IN_THREAD`], so the weekly root appears in its own thread
    /// once somebody asks for it, a trace root beside it, and another
    /// provider's channel of the same id can't contribute its thread of
    /// the same name. The `--channel` selection doesn't apply again on
    /// top. Resolution already settled the channel, and a long id outside
    /// the selection resolves on purpose; filtering the listing by the
    /// selection anyway answered that thread empty when it was ordinary
    /// and with the system notice when it wasn't, since the notice never
    /// reaches the listing.
    fn messages(&self, query: &MessageQuery<'_>) -> anyhow::Result<(Vec<Hit>, bool)> {
        let (since_ms, until_ms, thread, terms, any, mine, newest_first, limit) = (
            query.since_ms,
            query.until_ms,
            query.thread,
            query.terms,
            query.any,
            query.mine,
            query.newest_first,
            query.limit,
        );
        if mine && self.owners.is_empty() {
            anyhow::bail!(
                "the configuration names no owner: set [owner] user_ids or a provider owner_user_id"
            );
        }
        let mut sql = format!(
            "SELECT c.provider_key, c.channel_id, m.message_id, m.created_ms, m.author, \
             m.author_id, m.content, m.thread_id, \
             {PLACED_THREADS}, {IS_PLACED_ROOT}, m.content_partial \
             FROM message m JOIN channel c ON c.chan = m.chan \
             WHERE m.created_ms >= ? AND m.created_ms < ?"
        );
        let mut params: Vec<rusqlite::types::Value> = vec![since_ms.into(), until_ms.into()];
        if let Some(ids) = self.channels.as_ref().filter(|_| thread.is_none()) {
            let marks = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            sql.push_str(&format!(" AND c.channel_id IN ({marks})"));
            params.extend(ids.iter().cloned().map(rusqlite::types::Value::from));
        }
        if mine {
            let marks = self
                .owners
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(",");
            sql.push_str(&format!(" AND m.author_id IN ({marks})"));
            params.extend(
                self.owners
                    .iter()
                    .cloned()
                    .map(rusqlite::types::Value::from),
            );
        }
        if let Some((chan, thread)) = thread {
            sql.push_str(&format!(
                " AND c.provider_key = ? AND c.channel_id = ? AND {PLACED_IN_THREAD}"
            ));
            params.push(chan.provider_key.clone().into());
            params.push(chan.channel_id.clone().into());
            params.extend(std::iter::repeat_n(thread.to_owned().into(), 3));
        }
        sql.push_str(if newest_first {
            " ORDER BY m.created_ms DESC, m.numeric_id DESC"
        } else {
            " ORDER BY m.created_ms, m.numeric_id"
        });
        let mut statement = self
            .connection
            .prepare(&sql)
            .context("preparing the cache query")?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(MessageRow {
                    chan: ChanKey::new(row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                    message_id: row.get(2)?,
                    created_ms: row.get(3)?,
                    author: row.get(4)?,
                    author_id: row.get(5)?,
                    content: row.get(6)?,
                    thread_id: row.get(7)?,
                    // The SQL builds the array, and an id of some other
                    // JSON type names no thread in it, so an old row
                    // shouldn't fail a `--mine` run that never wanted to
                    // class it.
                    placed: placed_threads(&row.get::<_, String>(8)?),
                    is_root: row.get(9)?,
                    partial: row.get(10)?,
                })
            })
            .context("reading the cache")?;
        let mut hits = Vec::new();
        let mut truncated = false;
        for row in rows {
            let row = row.context("reading a cached message")?;
            let system = self.system_stamp(&row.chan, &row.placed, &row.message_id)?;
            if system.is_some() && !self.include_system {
                continue;
            }
            if !message_matches(&row.author, &row.content, terms, any) {
                continue;
            }
            if hits.len() >= limit {
                truncated = true;
                break;
            }
            hits.push(self.hit(&row, system, thread.map(|(_, thread)| thread)));
        }
        Ok((hits, truncated))
    }

    /// Threads with a cached message in the window.
    ///
    /// Grouped by provider as well as channel (`#3468`), since grouping by
    /// the channel id alone merged one provider's thread into another's
    /// wherever two providers held a channel of that id, counts and all.
    /// Rows group by every thread [`PLACED_THREADS`] puts them in, so a
    /// root only its `extra` or a record joins counts and dates with its
    /// replies, and a root two records claim counts in both threads —
    /// the thread list the server builds joins each record to the root
    /// in turn, and opening either thread here returns it, so a count
    /// that picked one would disagree with an opening.
    ///
    /// Hidden rows go before anything counts them, by any thread they
    /// stand in, as the server's layout leaves a row out. A hidden thread
    /// therefore goes whole and spends no place under `--limit`, and a
    /// root hidden through one record doesn't stand in the ordinary
    /// thread beside it either, though that thread's replies still list
    /// it, unmarked. A shown thread counts and dates exactly as an
    /// ordinary thread does, because showing is not unclassing and the
    /// count is a row count. Counting happens here rather than in SQL
    /// because which rows stand is the classification's answer, and an
    /// aggregate taken before it can't subtract one root from one group
    /// and leave the rest honest; no content travels, as search's rows
    /// already don't bound the window this reads.
    ///
    /// A group lists where something proves the thread was answered
    /// (`#3468` review), which isn't the same as a column row falling in
    /// the window: that gate dropped an answered bare root whose replies
    /// fell after `--until`, or aren't held at all, while its
    /// column-carrying twin listed. The column proves it, since a reply
    /// always carries one and a root carries one only once a listing
    /// shows it answered. A held reply anywhere in the copy proves it
    /// too, under the same rescue the server's thread list spells. A
    /// record proves it where its count says so, under
    /// `COALESCE(reply_count, 1) > 0`, the thread list's own predicate:
    /// a reply-derived record carries no count, and a counted one carries
    /// the provider's.
    /// An `extra` membership alone proves nothing, though the reply
    /// count beside it does where it says some, and neither does a
    /// record counted at no replies. Slack names every top-level
    /// message the root of its own thread and Discord does the same
    /// until a reply creates one, so an `extra` membership is what an
    /// unanswered root looks like; a zero record is a name clock a clearing read left, a
    /// named forum thread nobody has answered, or an inventory state,
    /// and the server counts the last two in totals while listing none
    /// of them. The unanswered tests pin exactly that root — NULL
    /// column, `extra` naming its thread, no record — so it stays out by
    /// shape rather than by class.
    ///
    /// The root ids ride along for the stamp. A thread usually answers by
    /// its own id, and a root covers the root a classification knows only
    /// by that id; asking with the thread id standing in for a message
    /// id would instead match whatever root happened to share it.
    fn threads(
        &self,
        since_ms: i64,
        until_ms: i64,
        limit: usize,
    ) -> anyhow::Result<(Vec<ThreadRow>, bool)> {
        let mut sql = format!(
            "SELECT c.provider_key, c.channel_id, placed.value, m.message_id, \
                    m.created_ms, {PLACED_THREADS}, {IS_PLACED_ROOT}, \
                    (m.thread_id IS NOT NULL \
                     OR (json_extract(m.extra, '$.thread.id') = placed.value \
                         AND COALESCE(json_extract(m.extra, '$.thread.reply_count'), 0) > 0) \
                     OR EXISTS (SELECT 1 FROM message rm \
                                WHERE rm.chan = m.chan \
                                  AND rm.thread_id = placed.value \
                                  AND rm.is_root = 0) \
                     OR EXISTS (SELECT 1 FROM thread tr \
                                WHERE tr.chan = m.chan \
                                  AND tr.thread_id = placed.value \
                                  AND COALESCE(tr.reply_count, 1) > 0)) \
             FROM message m JOIN channel c ON c.chan = m.chan, \
                  json_each({PLACED_THREADS}) placed \
             WHERE m.created_ms >= ? AND m.created_ms < ?"
        );
        let mut params: Vec<rusqlite::types::Value> = vec![since_ms.into(), until_ms.into()];
        if let Some(ids) = &self.channels {
            let marks = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            sql.push_str(&format!(" AND c.channel_id IN ({marks})"));
            params.extend(ids.iter().cloned().map(rusqlite::types::Value::from));
        }
        let mut statement = self
            .connection
            .prepare(&sql)
            .context("preparing the thread query")?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok((
                    ChanKey::new(row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    placed_threads(&row.get::<_, String>(5)?),
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                ))
            })
            .context("reading the cache")?;
        /// One thread's visible rows in the window, as they gather.
        #[derive(Default)]
        struct Group {
            count: i64,
            last_ms: i64,
            roots: Vec<String>,
            answered: bool,
        }
        let mut groups: BTreeMap<(ChanKey, String), Group> = BTreeMap::new();
        for row in rows {
            let (chan, thread_id, message_id, created_ms, placed, root, answered) =
                row.context("reading a cached thread")?;
            if !self.include_system && self.system_stamp(&chan, &placed, &message_id)?.is_some() {
                continue;
            }
            let group = groups.entry((chan, thread_id)).or_default();
            group.count += 1;
            group.last_ms = group.last_ms.max(created_ms);
            group.answered |= answered != 0;
            if root != 0 && !group.roots.contains(&message_id) {
                group.roots.push(message_id);
            }
        }
        let mut listed: Vec<((ChanKey, String), Group)> = groups
            .into_iter()
            .filter(|(_, group)| group.answered)
            .collect();
        // Newest activity first, and the grouping's own order inside one
        // instant, so two runs over one file answer alike.
        listed.sort_by(|(left_key, left), (right_key, right)| {
            right
                .last_ms
                .cmp(&left.last_ms)
                .then_with(|| left_key.cmp(right_key))
        });
        let truncated = listed.len() > limit;
        listed.truncate(limit);
        let mut out = Vec::new();
        for ((chan, thread_id), group) in listed {
            let system = self.system_stamp_thread(&chan, &thread_id, &group.roots)?;
            let channel_id = chan.channel_id.clone();
            out.push(ThreadRow {
                channel: self.labels.get(&channel_id).cloned(),
                slug: self.slugs.get(&(chan, thread_id.clone())).cloned(),
                short_id: self.shorts.label(&channel_id, &thread_id),
                channel_id,
                thread_id,
                message_count: group.count,
                last_activity_ms: group.last_ms,
                last_et: crate::prompts::et_label(group.last_ms),
                system,
            });
        }
        Ok((out, truncated))
    }

    /// The channels whose copy holds a row of `thread_id`, narrowed to one
    /// channel id where the caller has one (`#3468`), placed by
    /// [`PLACED_IN_THREAD`] as the listing places it, so an unanswered
    /// thread is still a thread somebody can name and a record-only root
    /// holds its channel even where no reply stands beside it.
    fn chans_holding(
        &self,
        thread_id: &str,
        channel_id: Option<&str>,
    ) -> anyhow::Result<Vec<ChanKey>> {
        let mut sql = format!(
            "SELECT DISTINCT c.provider_key, c.channel_id \
             FROM message m JOIN channel c ON c.chan = m.chan \
             WHERE {PLACED_IN_THREAD}"
        );
        let mut params: Vec<rusqlite::types::Value> =
            std::iter::repeat_n(thread_id.to_owned().into(), 3).collect();
        if let Some(channel_id) = channel_id {
            sql.push_str(" AND c.channel_id = ?");
            params.push(channel_id.to_owned().into());
        }
        sql.push_str(" ORDER BY c.provider_key, c.channel_id");
        let mut statement = self
            .connection
            .prepare(&sql)
            .context("preparing the thread channel query")?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(ChanKey::new(
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                ))
            })
            .context("reading the thread's channel")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.context("reading the thread's channel")?);
        }
        Ok(out)
    }

    /// Every provider's channel a `(channel_id, thread_id)` a short ref
    /// named could stand in (`#3468`).
    ///
    /// Short refs speak channel ids alone, so the copy has to supply the
    /// provider. The channels holding the thread win, all of them: a
    /// channel id two providers both hold a thread of that name in is two
    /// candidates for resolution to class and then judge, not an error
    /// naming both providers before anything knows which of them the
    /// caller may learn about. A thread the copy no longer holds falls
    /// back to the channel rows of that id, and a channel the copy
    /// doesn't hold at all keeps an empty provider. That last case isn't a
    /// guess about anything. Its evidence reads empty, its listing
    /// matches no row, and the store's rows, which are keyed by channel
    /// id, can still say the thread was infrastructure — which is more
    /// than an empty answer would have.
    fn chans_for(&self, channel_id: &str, thread_id: &str) -> anyhow::Result<Vec<ChanKey>> {
        let holding = self.chans_holding(thread_id, Some(channel_id))?;
        if !holding.is_empty() {
            return Ok(holding);
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT provider_key FROM channel WHERE channel_id = ? \
                 ORDER BY provider_key",
            )
            .context("preparing the cache channel query")?;
        let rows = statement
            .query_map([channel_id], |row| row.get::<_, String>(0))
            .context("reading the cache's channels")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(ChanKey::new(
                row.context("reading a cached channel")?,
                channel_id,
            ));
        }
        if out.is_empty() {
            out.push(ChanKey::new("", channel_id));
        }
        Ok(out)
    }

    /// The root the copy holds for one thread, where it holds one: what a
    /// thread's own stamp asks beside its id (`#3468`), since a threadless
    /// root a classification knows only by its message id can't answer to
    /// the thread alone. A record-only root carries no root flag, so the
    /// record naming it counts here as it does in [`IS_PLACED_ROOT`],
    /// narrowed to this thread's own record.
    fn thread_root(&self, chan: &ChanKey, thread_id: &str) -> anyhow::Result<Option<String>> {
        use rusqlite::OptionalExtension as _;
        self.connection
            .query_row(
                &format!(
                    "SELECT m.message_id FROM message m JOIN channel c ON c.chan = m.chan \
                     WHERE c.provider_key = ? AND c.channel_id = ? AND {PLACED_IN_THREAD} \
                       AND (m.is_root = 1 \
                            OR EXISTS (SELECT 1 FROM thread tr \
                                       WHERE tr.chan = m.chan AND tr.thread_id = ? \
                                         AND tr.root_id = m.message_id)) \
                     ORDER BY m.created_ms, m.numeric_id LIMIT 1"
                ),
                rusqlite::params![
                    chan.provider_key,
                    chan.channel_id,
                    thread_id,
                    thread_id,
                    thread_id,
                    thread_id
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .context("reading the thread's root")
    }

    /// Every thread a reference could name, before anything decides
    /// which of them the caller may learn about (`#3468`): a
    /// `:thread:N`/`thread:N`/bare number through the short refs, else a
    /// slug, else a long id verbatim.
    ///
    /// The `--channel` selection narrows a number and a slug outright. A
    /// long id is the deliberate exception, as it always has been: the
    /// selection settles it where it can, and a thread outside the
    /// selection still resolves, because the caller named the thread
    /// itself rather than asking a channel what it holds. Nothing here
    /// refuses over a candidate, since a refusal is an answer and the
    /// classification hasn't said yet whose answer it may be.
    fn thread_candidates(
        &self,
        reference: &str,
    ) -> anyhow::Result<(ThreadReference, Vec<(ChanKey, String)>)> {
        let reference = reference.trim();
        let number: Option<u64> = reference
            .strip_prefix(":thread:")
            .or_else(|| reference.strip_prefix("thread:"))
            .and_then(|n| n.parse().ok())
            .or_else(|| reference.parse().ok());
        let (named, mut candidates) = if let Some(n) = number {
            let mut entries: Vec<(String, String)> =
                self.shorts.by_number.get(&n).cloned().unwrap_or_default();
            if let Some(ids) = &self.channels {
                entries.retain(|(channel, _)| ids.contains(channel));
            }
            if entries.is_empty() {
                anyhow::bail!("no thread is :thread:{n} in the short refs read");
            }
            let mut candidates = Vec::new();
            for (channel, thread) in entries {
                for chan in self.chans_for(&channel, &thread)? {
                    candidates.push((chan, thread.clone()));
                }
            }
            (ThreadReference::Number(n), candidates)
        } else if let Some(candidates) = self
            .shorts
            .by_slug
            .get(reference)
            .cloned()
            .map(|mut candidates| {
                if let Some(ids) = &self.channels {
                    candidates.retain(|(chan, _)| ids.contains(&chan.channel_id));
                }
                candidates
            })
            .filter(|candidates| !candidates.is_empty())
        {
            (ThreadReference::Slug(reference.to_owned()), candidates)
        } else {
            // A slug the selection removed every candidate for lands
            // here beside a name nothing knows (`#3468` review), and
            // the two answers have to be the same answer: wording of
            // its own would tell the caller the slug exists outside
            // the selection, hidden threads included. Falling through
            // rather than repeating the message is what keeps a name
            // that's also a long id resolving the way an unknown slug
            // of that spelling would.
            // A long id: it must exist as a thread in the windowless cache.
            let mut chans = self.chans_holding(reference, None)?;
            if chans.is_empty() {
                anyhow::bail!(
                    "{reference:?} is no thread long id, slug or :thread: number the cache and short refs know"
                );
            }
            if let Some(ids) = &self.channels {
                let chosen: Vec<ChanKey> = chans
                    .iter()
                    .filter(|chan| ids.contains(&chan.channel_id))
                    .cloned()
                    .collect();
                if !chosen.is_empty() {
                    chans = chosen;
                }
            }
            (
                ThreadReference::Long(reference.to_owned()),
                chans
                    .into_iter()
                    .map(|chan| (chan, reference.to_owned()))
                    .collect(),
            )
        };
        candidates.sort();
        candidates.dedup();
        Ok((named, candidates))
    }

    /// Resolve a thread reference, with the classification first
    /// (`#3468`).
    ///
    /// Finding the candidates is only reading the file; every decision an
    /// answer shows — opening one, refusing over several, noticing a
    /// hidden one — waits until their channels are classed, and then runs
    /// over what the caller may learn about. Resolving first named
    /// channels, providers and thread ids for every candidate in its
    /// ambiguity errors, hidden ones included, and a slug an ordinary
    /// thread shared with a weekly one revealed exactly the count the
    /// notice withholds. Now a hidden candidate spends no place in that
    /// count either, so the ordinary thread beside it simply opens.
    ///
    /// Naming a hidden system thread exactly still answers the notice
    /// rather than the thread, because that's the designed answer to an
    /// exact name: one hidden id left standing, in however many channels,
    /// notices by that id alone. A name standing for hidden threads of
    /// several ids wasn't exact, so it refuses without a count or a
    /// candidate and leaves the flag to tell them apart. Shown, every
    /// candidate is the caller's to learn about and the errors name them
    /// all.
    ///
    /// `--mine` classes nothing, as it never has, so its candidates stand
    /// unjudged and an old cache still answers it; the exemption is the
    /// shape of that run, and classing here to tidy its errors would take
    /// the exemption away. Only the candidate channels get classed in
    /// either case, since a thread read has no business paying for every
    /// channel's evidence.
    async fn resolve_thread(
        &mut self,
        config: &PromptsConfig,
        reference: &str,
        mine: bool,
    ) -> anyhow::Result<ThreadResolution> {
        let (named, candidates) = self.thread_candidates(reference)?;
        if !mine {
            let mut chans: Vec<ChanKey> = candidates.iter().map(|(chan, _)| chan.clone()).collect();
            chans.sort();
            chans.dedup();
            self.classify(config, &chans).await?;
        }
        if mine || self.include_system {
            return match candidates.len() {
                1 => {
                    let (chan, thread) = candidates.into_iter().next().expect("one candidate");
                    Ok(ThreadResolution::Open(chan, thread))
                }
                _ => anyhow::bail!("{}", named.ambiguity(&candidates)),
            };
        }
        let mut visible = Vec::new();
        let mut hidden: Vec<String> = Vec::new();
        for (chan, thread) in candidates {
            // The thread's own stamp, not its root's (`#3468` review): a
            // root two records claim can be hidden through the other
            // record, and asking the row would notice this ordinary
            // thread for its neighbour's class. The listing drops the
            // root either way, so opening here hands out the replies
            // alone.
            let roots: Vec<String> = self.thread_root(&chan, &thread)?.into_iter().collect();
            if self.system_stamp_thread(&chan, &thread, &roots)?.is_some() {
                hidden.push(thread);
            } else {
                visible.push((chan, thread));
            }
        }
        match visible.len() {
            1 => {
                let (chan, thread) = visible.into_iter().next().expect("one visible thread");
                Ok(ThreadResolution::Open(chan, thread))
            }
            0 => {
                hidden.sort();
                hidden.dedup();
                match hidden.len() {
                    1 => Ok(ThreadResolution::Notice(
                        hidden.into_iter().next().expect("one hidden id"),
                    )),
                    // Candidates never come back empty, so this is several
                    // hidden ids rather than none.
                    _ => anyhow::bail!("{}", named.system_only()),
                }
            }
            _ => anyhow::bail!("{}", named.ambiguity(&visible)),
        }
    }
}

/// The short-ref files a run reads: `--short-refs`, else the config's.
fn short_ref_files(config: &PromptsConfig, common: &Common) -> Vec<PathBuf> {
    if common.short_refs.is_empty() {
        config.short_refs_files.clone()
    } else {
        common.short_refs.clone()
    }
}

/// Load config + cache path the way `prompts` does (lenient, tokenless).
fn load(common: &Common) -> anyhow::Result<(PromptsConfig, PathBuf)> {
    let options = crate::prompts::Options {
        config: common.config.clone(),
        overlays: common.overlays.clone(),
        cache: common.cache.clone(),
        hours: None,
        since: None,
        channel: None,
        json: common.json,
    };
    let config = crate::prompts::discover_config(&options)?;
    let cache_file = crate::prompts::cache_file(&config, &options)?;
    Ok((config, cache_file))
}

/// One brief line for a hit.
fn brief_line(hit: &Hit) -> String {
    let channel = hit.channel.as_deref().unwrap_or(&hit.channel_id);
    let first = hit.content.lines().next().unwrap_or("").trim();
    let cut: String = first.chars().take(120).collect();
    let snippet = if first.chars().count() > 120 || hit.content.lines().count() > 1 {
        format!("{cut} …")
    } else {
        cut
    };
    format!(
        "{} · #{} · {} · {}{}{}",
        hit.et,
        channel,
        hit.author,
        snippet,
        // `#3468`: the one spelling every plain-text CLI line marks shown
        // infrastructure with, and empty for everything else.
        crate::system_threads::system_mark(hit.system.as_ref()),
        thread_note(hit)
    )
}

/// The ` · thread …` suffix naming a hit's thread, when it has one.
fn thread_note(hit: &Hit) -> String {
    let Some(thread) = &hit.thread_id else {
        return String::new();
    };
    let mut note = format!(" · thread {thread}");
    if let Some(slug) = &hit.thread_slug {
        note.push_str(&format!(" {slug}"));
    }
    if let Some(short) = &hit.thread_short {
        note.push_str(&format!(" {short}"));
    }
    if hit.is_root {
        note.push_str(" (root)");
    }
    note
}

/// Render hits alone (no window header): whole messages, or brief lines.
#[must_use]
pub fn render_hits(hits: &[Hit], brief: bool) -> String {
    let mut out = String::new();
    for hit in hits {
        if brief {
            out.push_str(&brief_line(hit));
            out.push('\n');
        } else {
            let channel = hit.channel.as_deref().unwrap_or(&hit.channel_id);
            let partial = if hit.content_partial {
                " [partial]"
            } else {
                ""
            };
            out.push_str(&format!(
                "- {} · #{} · {} · {}{}{}{}\n  {}\n",
                hit.et,
                channel,
                hit.author,
                hit.message_id,
                thread_note(hit),
                crate::system_threads::system_mark(hit.system.as_ref()),
                partial,
                hit.content.trim().replace('\n', "\n  "),
            ));
        }
    }
    out
}

/// Render search hits as text: a window header, then the hits.
#[must_use]
pub fn render_search(answer: &SearchAnswer, brief: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Window: {} to {} · {} hit(s){}\n",
        crate::prompts::et_label(answer.since_ms),
        crate::prompts::et_label(answer.until_ms),
        answer.hits.len(),
        if answer.truncated {
            " (more below; raise --limit)"
        } else {
            ""
        },
    ));
    out.push_str(&render_hits(&answer.hits, brief));
    out
}

/// Render a thread list as text.
#[must_use]
pub fn render_threads(rows: &[ThreadRow], truncated: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} thread(s){}\n",
        rows.len(),
        if truncated {
            " (more below; raise --limit)"
        } else {
            ""
        }
    ));
    for row in rows {
        let channel = row.channel.as_deref().unwrap_or(&row.channel_id);
        let mut line = format!(
            "- {} · #{} · {} message(s) · last {}",
            row.thread_id, channel, row.message_count, row.last_et
        );
        if let Some(slug) = &row.slug {
            line.push_str(&format!(" · {slug}"));
        }
        if let Some(short) = &row.short_id {
            line.push_str(&format!(" · {short}"));
        }
        line.push_str(&crate::system_threads::system_mark(row.system.as_ref()));
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// A test's chance to commit to one cache between the classification
/// and the listing, inside the command itself: the snapshot test's
/// writer, keyed by the cache it writes so a search running beside it
/// can't take the commit. Nothing in a shipped build carries this.
#[cfg(test)]
type MidRunWriter = Box<dyn FnOnce() + Send>;
#[cfg(test)]
static AFTER_CLASSIFY: std::sync::Mutex<Option<(PathBuf, MidRunWriter)>> =
    std::sync::Mutex::new(None);

/// Run `vibe-talk search` at `now_ms` and return what to print. Cache-only.
///
/// `prompts` equivalence: `--mine` with no terms, full (not `--brief`)
/// output is rendered by `prompts` itself, so the two agree line for line.
///
/// The exemption is structural rather than a filter condition (`#3468`).
/// A `--mine` run classes nothing at all, in every form — plain, `--json`,
/// `--brief` and with terms — so no form of the owner's own messages can
/// lose a reply in a definition thread to a class, none of them carries a
/// mark the others don't, and a cache too old to class still answers. A
/// blanket filter on `search` would have hidden exactly that reply from
/// three of the four forms while the plain one went on showing it through
/// `prompts`, which is the trap the shape of this code exists to close.
///
/// Async because the classification's observe calls are, and `main` is a
/// tokio runtime: blocking on them from inside one would panic rather than
/// wait. The SQLite work itself stays on the calling thread, as a command
/// with nothing else to do has no executor to protect.
///
/// # Errors
///
/// Discovery, cache, window or owner errors as in the prompts reader, plus
/// a cache too old to class or a state store that won't answer.
pub async fn search_at(options: SearchOptions, now_ms: i64) -> anyhow::Result<String> {
    let common = &options.common;
    if options.terms.is_empty() && !common.mine {
        anyhow::bail!("a query is required (or --mine for the owner's messages)\n\n{SEARCH_USAGE}");
    }
    let (config, cache_file) = load(common)?;
    let (since_ms, until_ms) = resolve_window(common, now_ms)?;
    if common.mine && options.terms.is_empty() && !common.brief && !common.json {
        let answer = crate::prompts::read_at(
            &config,
            &cache_file,
            common.channel.as_deref(),
            since_ms,
            until_ms,
        )?;
        return Ok(crate::prompts::render(&answer));
    }
    // One snapshot for everything the cache gives this run, rendering
    // left outside it: the slugs and the channel list are readings of
    // the file too, and a channel that arrived after the list would
    // otherwise leave the listing holding rows nobody classed.
    let connection = open_cache(&cache_file)?;
    let (hits, truncated) = crate::prompts::in_one_cache_snapshot_async(&connection, async {
        let mut reader = Reader::new(&config, &connection, common);
        if !common.mine {
            let chans = reader.cache_channels()?;
            reader.classify(&config, &chans).await?;
            // The snapshot test commits its weekly thread here, where a
            // live writer would: after the evidence, before the listing.
            #[cfg(test)]
            {
                let commit = AFTER_CLASSIFY.lock().ok().and_then(|mut hook| {
                    if hook.as_ref().is_some_and(|(cache, _)| *cache == cache_file) {
                        hook.take().map(|(_, commit)| commit)
                    } else {
                        None
                    }
                });
                if let Some(commit) = commit {
                    commit();
                }
            }
        }
        reader.messages(&MessageQuery {
            since_ms,
            until_ms,
            thread: None,
            terms: &options.terms,
            any: common.any,
            mine: common.mine,
            newest_first: true,
            limit: common.limit.unwrap_or(200),
        })
    })
    .await?;
    let answer = SearchAnswer {
        since_ms,
        until_ms,
        hits,
        truncated,
    };
    if common.json {
        return serde_json::to_string_pretty(&answer).context("rendering JSON");
    }
    Ok(render_search(&answer, common.brief))
}

/// Run `vibe-talk threads` at `now_ms` and return what to print.
///
/// This one classes whatever flags it was given (`#3468`). It accepts
/// `--mine` through the shared parse and ignores it, as it always has — a
/// thread list has no author to narrow by — so honouring the exemption
/// here would turn a flag that does nothing into a way to list
/// infrastructure unasked and unmarked.
///
/// # Errors
///
/// As [`search_at`].
pub async fn threads_at(common: Common, now_ms: i64) -> anyhow::Result<String> {
    let (config, cache_file) = load(&common)?;
    let (since_ms, until_ms) = resolve_window(&common, now_ms)?;
    let connection = open_cache(&cache_file)?;
    let (rows, truncated) = crate::prompts::in_one_cache_snapshot_async(&connection, async {
        let mut reader = Reader::new(&config, &connection, &common);
        let chans = reader.cache_channels()?;
        reader.classify(&config, &chans).await?;
        reader.threads(since_ms, until_ms, common.limit.unwrap_or(200))
    })
    .await?;
    if common.json {
        #[derive(Serialize)]
        struct Answer {
            since_ms: i64,
            until_ms: i64,
            threads: Vec<ThreadRow>,
            truncated: bool,
        }
        return serde_json::to_string_pretty(&Answer {
            since_ms,
            until_ms,
            threads: rows,
            truncated,
        })
        .context("rendering JSON");
    }
    Ok(render_threads(&rows, truncated))
}

/// Run `vibe-talk thread` at `now_ms` and return what to print. Without
/// time flags the whole cached thread is read; with them, that window.
///
/// Naming a thread isn't one of the explicit asks that stay explicit
/// (`#3468`), so this follows the raw thread detail: a hidden system
/// thread without `--include-system` answers a notice rather than the
/// thread, and the notice names neither a count, a window, a slug nor a
/// channel, since each of those is a fact about infrastructure the caller
/// didn't ask to see. A deep link gets a notice on the page for the same
/// reason. Transcripts open in both states, because only the system class
/// is filtered here, and `--mine` shows the owner's own messages in either
/// without classing anything, as [`search_at`] states the exemption.
///
/// The candidates' channels get classed before resolution decides
/// anything an answer shows, and only theirs. A thread read has no
/// business paying for every channel's evidence, while a candidate list
/// is what says which providers' channels the reference could stand in.
/// The whole of it stands inside the run's snapshot with the rest, since
/// a root arriving after the evidence would give the thread a class
/// nothing in the run had seen, and the notice would never be answered.
///
/// # Errors
///
/// As [`search_at`], plus an unknown or ambiguous thread reference.
pub async fn thread_at(options: ThreadOptions, now_ms: i64) -> anyhow::Result<String> {
    let common = &options.common;
    let (config, cache_file) = load(common)?;
    let windowed = common.hours.is_some()
        || common.since.is_some()
        || common.until.is_some()
        || common.range.is_some();
    let (since_ms, until_ms) = if windowed {
        resolve_window(common, now_ms)?
    } else {
        (i64::MIN, i64::MAX)
    };
    let connection = open_cache(&cache_file)?;
    let (thread_id, notice, hits, truncated) =
        crate::prompts::in_one_cache_snapshot_async(&connection, async {
            let mut reader = Reader::new(&config, &connection, common);
            match reader
                .resolve_thread(&config, &options.reference, common.mine)
                .await?
            {
                ThreadResolution::Notice(thread_id) => Ok((
                    thread_id.clone(),
                    Some(format!(
                        "Thread {thread_id} · system thread: pass --include-system to open it"
                    )),
                    Vec::new(),
                    false,
                )),
                ThreadResolution::Open(chan, thread_id) => {
                    let (hits, truncated) = reader.messages(&MessageQuery {
                        since_ms,
                        until_ms,
                        thread: Some((&chan, &thread_id)),
                        terms: &options.terms,
                        any: common.any,
                        mine: common.mine,
                        newest_first: false,
                        limit: common.limit.unwrap_or(1000),
                    })?;
                    Ok((thread_id, None, hits, truncated))
                }
            }
        })
        .await?;
    if common.json {
        #[derive(Serialize)]
        struct Answer {
            thread_id: String,
            hits: Vec<Hit>,
            truncated: bool,
            // `#3468`: the notice a hidden system thread answers with,
            // `null` where the thread opened, as the other absent fields in
            // this file read. A notice carries no hits and isn't truncated,
            // because nothing was cut short.
            notice: Option<String>,
        }
        return serde_json::to_string_pretty(&Answer {
            thread_id,
            hits,
            truncated,
            notice,
        })
        .context("rendering JSON");
    }
    if let Some(notice) = notice {
        return Ok(format!("{notice}\n"));
    }
    let header = if windowed {
        format!(
            "Thread {thread_id} · window {} to {} · {} message(s){}\n",
            crate::prompts::et_label(since_ms),
            crate::prompts::et_label(until_ms),
            hits.len(),
            if truncated {
                " (more below; raise --limit)"
            } else {
                ""
            },
        )
    } else {
        format!(
            "Thread {thread_id} (whole cached thread) · {} message(s){}\n",
            hits.len(),
            if truncated {
                " (more below; raise --limit)"
            } else {
                ""
            },
        )
    };
    Ok(format!("{header}{}", render_hits(&hits, common.brief)))
}

/// Run `vibe-talk search` at the current instant.
///
/// # Errors
///
/// As [`search_at`].
pub async fn search(options: SearchOptions) -> anyhow::Result<String> {
    search_at(options, crate::ops::now_ms()).await
}

/// Run `vibe-talk threads` at the current instant.
///
/// # Errors
///
/// As [`threads_at`].
pub async fn threads(common: Common) -> anyhow::Result<String> {
    threads_at(common, crate::ops::now_ms()).await
}

/// Run `vibe-talk thread` at the current instant.
///
/// # Errors
///
/// As [`thread_at`].
pub async fn thread(options: ThreadOptions) -> anyhow::Result<String> {
    thread_at(options, crate::ops::now_ms()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    fn extra(thread: Option<(&str, &str, bool)>) -> String {
        match thread {
            None => r#"{"timestamp":"2026-12-25T00:00:00Z"}"#.to_owned(),
            Some((id, root, is_root)) => format!(
                r#"{{"timestamp":"2026-12-25T00:00:00Z","thread":{{"id":"{id}","root_message_id":"{root}","is_root":{is_root},"reply_count":1,"reply_count_exact":true}}}}"#
            ),
        }
    }

    /// A real cache file at the current schema, with a store beside it:
    /// a title-only weekly thread whose root still has no thread column,
    /// a forum weekly thread only its held name classes, a thread only a
    /// store row classes, two weekly threads the owner joined (one as the
    /// configured owner, one only the synced choice names), a weekly root
    /// the owner posted by hand, a transcript, and ordinary work — plus a
    /// second provider holding a channel of the same id.
    struct Fixture {
        dir: crate::testing::TempDir,
        config: PathBuf,
        cache: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::at_schema(crate::cache::schema::STEPS)
        }

        fn at_schema(steps: &[crate::cache::schema::Step]) -> Self {
            let dir = crate::testing::TempDir::new("readcli-system");
            let cache = dir.path().join("cache.sqlite3");
            let connection = Connection::open(&cache).expect("cache");
            crate::cache::schema::migrate(&connection, steps).expect("cache schema");
            connection
                .execute_batch(
                    "INSERT INTO account (provider_key, account_id, verified_ms) \
                     VALUES ('slack', 'UBOT', 1);
                     INSERT INTO channel (chan, provider_key, channel_id) \
                     VALUES (1, 'slack', 'C1'), (2, 'discord', 'C1');",
                )
                .expect("channels");
            // (chan, id, hours, author id, content, thread column, is_root,
            //  extra thread)
            type Row<'a> = (
                i64,
                &'a str,
                i64,
                &'a str,
                String,
                Option<&'a str>,
                i64,
                Option<(&'a str, &'a str, bool)>,
            );
            let weekly = crate::system_threads::glossary_definition_title;
            let rows: Vec<Row<'_>> = vec![
                // Ordinary work, and the cap word's ordinary half.
                (
                    1,
                    "ord-root",
                    1,
                    "UOTHER",
                    "zebra kickoff capword".into(),
                    Some("ord"),
                    1,
                    Some(("ord", "ord-root", true)),
                ),
                (
                    1,
                    "ord-r1",
                    2,
                    "UOTHER",
                    "zebra reply".into(),
                    Some("ord"),
                    0,
                    Some(("ord", "ord-root", false)),
                ),
                // A transcript, root and entry.
                (
                    1,
                    "trace-root",
                    3,
                    "UAGENT",
                    "mu main session trace, 2026-12-25 ET".into(),
                    Some("trace"),
                    1,
                    Some(("trace", "trace-root", true)),
                ),
                (
                    1,
                    "trace-r1",
                    4,
                    "UAGENT",
                    "zebra trace entry".into(),
                    Some("trace"),
                    0,
                    Some(("trace", "trace-root", false)),
                ),
                // The title-only weekly thread: a NULL-column root, the
                // bot's answer and an agent's, both of them accounts the
                // synced choice calls "me".
                (
                    1,
                    "sys-root",
                    5,
                    "UBOT",
                    weekly("2026-12-21"),
                    None,
                    1,
                    Some(("sys", "sys-root", true)),
                ),
                (
                    1,
                    "sys-r1",
                    6,
                    "UBOT",
                    "glossary answer zebra".into(),
                    Some("sys"),
                    0,
                    Some(("sys", "sys-root", false)),
                ),
                (
                    1,
                    "sys-r2",
                    7,
                    "UAGENT",
                    "agent answer".into(),
                    Some("sys"),
                    0,
                    Some(("sys", "sys-root", false)),
                ),
                (
                    1,
                    "sys-cap",
                    20,
                    "UBOT",
                    "capword in infrastructure".into(),
                    Some("sys"),
                    0,
                    Some(("sys", "sys-root", false)),
                ),
                // A forum thread only its held name classes.
                (
                    1,
                    "forum-root",
                    8,
                    "UBOT",
                    "first forum message zebra".into(),
                    Some("forum"),
                    1,
                    Some(("forum", "forum-root", true)),
                ),
                (
                    1,
                    "forum-r1",
                    9,
                    "UBOT",
                    "forum answer".into(),
                    Some("forum"),
                    0,
                    Some(("forum", "forum-root", false)),
                ),
                // Ordinary-looking text a store row classes.
                (
                    1,
                    "stored-root",
                    10,
                    "UBOT",
                    "stored root zebra".into(),
                    Some("stored"),
                    1,
                    Some(("stored", "stored-root", true)),
                ),
                (
                    1,
                    "stored-r1",
                    11,
                    "UBOT",
                    "stored answer".into(),
                    Some("stored"),
                    0,
                    Some(("stored", "stored-root", false)),
                ),
                // Weekly threads the owner joined, below the store's
                // knowledge in both cases.
                (
                    1,
                    "joined-root",
                    12,
                    "UBOT",
                    weekly("2026-12-07"),
                    Some("joined"),
                    1,
                    Some(("joined", "joined-root", true)),
                ),
                (
                    1,
                    "joined-r1",
                    13,
                    "UOWNER",
                    "zebra joined by hand".into(),
                    Some("joined"),
                    0,
                    Some(("joined", "joined-root", false)),
                ),
                (
                    1,
                    "chosen-root",
                    14,
                    "UBOT",
                    weekly("2026-11-23"),
                    Some("chosen"),
                    1,
                    Some(("chosen", "chosen-root", true)),
                ),
                (
                    1,
                    "chosen-r1",
                    15,
                    "UME",
                    "zebra joined as me".into(),
                    Some("chosen"),
                    0,
                    Some(("chosen", "chosen-root", false)),
                ),
                // A weekly root the owner posted by hand: a root surfaces
                // nothing, so the thread stays system around his own words.
                (
                    1,
                    "hand-root",
                    16,
                    "UOWNER",
                    weekly("2026-12-14"),
                    Some("hand"),
                    1,
                    Some(("hand", "hand-root", true)),
                ),
                (
                    1,
                    "hand-r1",
                    17,
                    "UBOT",
                    "hand answer".into(),
                    Some("hand"),
                    0,
                    Some(("hand", "hand-root", false)),
                ),
                // Unanswered weekly roots, one naming its thread in its
                // extra and one a provider gave no thread to at all.
                (
                    1,
                    "alone-root",
                    18,
                    "UBOT",
                    weekly("2026-11-09"),
                    None,
                    1,
                    Some(("alone", "alone-root", true)),
                ),
                (
                    1,
                    "bare-root",
                    18,
                    "UBOT",
                    weekly("2026-11-02"),
                    None,
                    1,
                    None,
                ),
                // One thread name in two providers' channels of one id.
                (
                    1,
                    "shared-a",
                    18,
                    "UOTHER",
                    "shared slack".into(),
                    Some("shared"),
                    1,
                    Some(("shared", "shared-a", true)),
                ),
                (
                    2,
                    "shared-b",
                    19,
                    "UOTHER",
                    "shared discord".into(),
                    Some("shared"),
                    1,
                    Some(("shared", "shared-b", true)),
                ),
                (
                    2,
                    "shared-b1",
                    19,
                    "UOTHER",
                    "shared discord reply".into(),
                    Some("shared"),
                    0,
                    Some(("shared", "shared-b", false)),
                ),
            ];
            for (index, (chan, id, hours, author, content, thread, root, held)) in
                rows.iter().enumerate()
            {
                connection
                    .execute(
                        "INSERT INTO message (chan, message_id, numeric_id, created_ms, \
                         observed_ms, home_scope, thread_id, is_root, author_id, author, \
                         author_is_bot, content, content_hash, content_partial, search_text, \
                         extra) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?8, 0, ?9, 0, 0, \
                         ?10, ?11)",
                        rusqlite::params![
                            chan,
                            id,
                            i64::try_from(index).expect("a few rows") + 1,
                            BASE + hours * HOUR,
                            if *root == 1 { "main" } else { "thread" },
                            thread,
                            root,
                            author,
                            content,
                            content.to_lowercase(),
                            extra(*held),
                        ],
                    )
                    .expect("message");
            }
            connection
                .execute(
                    "INSERT INTO thread (chan, thread_id, root_id, reply_count, \
                     reply_count_exact, last_activity_ms, verified_ms, held_name) \
                     VALUES (1, 'forum', 'forum-root', 1, 1, ?1, ?1, ?2), \
                            (1, 'sys', 'sys-root', 3, 1, ?1, ?1, NULL)",
                    rusqlite::params![BASE + 9 * HOUR, weekly("2026-11-30")],
                )
                .expect("thread records");
            drop(connection);

            let store = dir.path().join("state.sqlite3");
            let connection = Connection::open(&store).expect("store");
            connection
                .execute_batch(
                    "CREATE TABLE system_thread (channel_id TEXT NOT NULL, \
                     thread_id TEXT NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, \
                     week TEXT, root_message_id TEXT, decided_ms INTEGER NOT NULL, \
                     surfaced_ms INTEGER, PRIMARY KEY (channel_id, thread_id));
                     CREATE TABLE client_settings (key TEXT PRIMARY KEY, \
                     value TEXT NOT NULL, updated_ms INTEGER NOT NULL);
                     INSERT INTO system_thread VALUES ('C1', 'stored', \
                     'glossary_definitions', 'own_record', '2026-11-16', 'stored-root', 1, NULL);",
                )
                .expect("store tables");
            // No `thread_class` table at all: an additive table a file
            // hasn't grown yet answers empty.
            connection
                .execute(
                    "INSERT INTO client_settings VALUES (?1, ?2, 1)",
                    rusqlite::params![
                        crate::own_read::IDENTITY_KEY,
                        r#"{"UME":"me","UBOT":"me","UAGENT":"me"}"#
                    ],
                )
                .expect("settings");
            drop(connection);

            let config = dir.path().join("app.toml");
            std::fs::write(
                &config,
                format!(
                    "[[channels]]\nid = \"C1\"\nlabel = \"lead\"\n\n\
                     [owner]\nuser_ids = [\"UOWNER\"]\n\n\
                     [[providers]]\nkey = \"slack\"\ncoding_agent_user_ids = [\"UAGENT\"]\n\n\
                     [storage]\npath = \"{}\"\n",
                    store.display()
                ),
            )
            .expect("config");
            Self { dir, config, cache }
        }

        fn args(&self, extra: &[&str]) -> Vec<String> {
            let mut out: Vec<String> = extra.iter().map(|arg| (*arg).to_owned()).collect();
            out.push("--config".to_owned());
            out.push(self.config.display().to_string());
            out.push("--cache".to_owned());
            out.push(self.cache.display().to_string());
            out
        }

        async fn search(&self, extra: &[&str]) -> String {
            let options = parse_search(self.args(extra))
                .expect("parse")
                .expect("options");
            search_at(options, BASE + 21 * HOUR).await.expect("search")
        }

        async fn threads(&self, extra: &[&str]) -> String {
            let common = parse_threads(self.args(extra))
                .expect("parse")
                .expect("options");
            threads_at(common, BASE + 21 * HOUR).await.expect("threads")
        }

        async fn thread(&self, extra: &[&str]) -> String {
            let options = parse_thread(self.args(extra))
                .expect("parse")
                .expect("options");
            thread_at(options, BASE + 21 * HOUR).await.expect("thread")
        }
    }

    #[tokio::test]
    async fn the_cache_commands_hide_infrastructure_until_it_is_asked_for() {
        let fixture = Fixture::new();
        let hidden = fixture.search(&["zebra"]).await;
        for gone in ["glossary answer", "first forum message", "stored root"] {
            assert!(!hidden.contains(gone), "{gone} leaked: {hidden}");
        }
        // Ordinary work, the transcript, and both threads the owner joined
        // — the configured owner and the account only the synced choice
        // names — are all ordinary here.
        for kept in [
            "zebra kickoff",
            "zebra trace entry",
            "zebra joined by hand",
            "zebra joined as me",
        ] {
            assert!(hidden.contains(kept), "{kept} went missing: {hidden}");
        }
        assert!(!hidden.contains("[system:"), "{hidden}");

        let shown = fixture.search(&["zebra", "--include-system"]).await;
        assert!(shown.contains("glossary answer zebra"), "{shown}");
        assert!(shown.contains("[system: glossary_definitions]"), "{shown}");
        let brief = fixture
            .search(&["zebra", "--include-system", "--brief"])
            .await;
        assert!(
            brief.lines().any(|line| line.contains("glossary answer")
                && line.contains("[system: glossary_definitions]")),
            "{brief}"
        );
        let json: serde_json::Value = serde_json::from_str(
            &fixture
                .search(&["zebra", "--include-system", "--json"])
                .await,
        )
        .expect("json");
        let hits = json["hits"].as_array().expect("hits");
        assert!(hits
            .iter()
            .any(|hit| hit["system"]["kind"] == "glossary_definitions"));
        assert!(
            hits.iter()
                .any(|hit| hit["content"] == "zebra trace entry" && hit["system"].is_null()),
            "a transcript isn't system: {json}"
        );

        // Hidden rows spend no place under the cap, and the answer doesn't
        // call itself truncated over one.
        let capped: serde_json::Value =
            serde_json::from_str(&fixture.search(&["capword", "--limit", "1", "--json"]).await)
                .expect("json");
        assert_eq!(capped["hits"].as_array().expect("hits").len(), 1);
        assert_eq!(capped["hits"][0]["message_id"], "ord-root");
        assert_eq!(capped["truncated"], false);

        // An unanswered weekly root hides by its extra, and one with no
        // thread record at all hides by its own id.
        let titles = fixture.search(&["glossary"]).await;
        assert!(!titles.contains("week of 2026-11-09"), "{titles}");
        assert!(!titles.contains("week of 2026-11-02"), "{titles}");
        let notice = fixture.thread(&["alone"]).await;
        assert!(notice.contains("system thread"), "{notice}");
    }

    #[tokio::test]
    async fn schema_eight_classes_whole_and_no_store_still_classes_titles() {
        // Schema 8 is the binding one: 9 only indexed the carried classes
        // and clocked the held name, and neither is named here.
        let fixture = Fixture::at_schema(&crate::cache::schema::STEPS[..8]);
        let hidden = fixture.search(&["zebra"]).await;
        assert!(!hidden.contains("glossary answer"), "{hidden}");
        assert!(!hidden.contains("first forum message"), "{hidden}");

        // No [storage] at all, and a storage path with nothing at it: the
        // title and the copy still class, and only the thread a store row
        // alone knew comes back ordinary.
        for storage in [
            String::new(),
            format!(
                "\n[storage]\npath = \"{}\"\n",
                fixture.dir.path().join("absent.sqlite3").display()
            ),
        ] {
            let config = fixture.dir.path().join("storeless.toml");
            std::fs::write(
                &config,
                format!(
                    "[[channels]]\nid = \"C1\"\nlabel = \"lead\"\n\n[owner]\nuser_ids = [\"UOWNER\"]\n{storage}"
                ),
            )
            .expect("config");
            let options = parse_search(vec![
                "zebra".to_owned(),
                "--config".to_owned(),
                config.display().to_string(),
                "--cache".to_owned(),
                fixture.cache.display().to_string(),
            ])
            .expect("parse")
            .expect("options");
            let answer = search_at(options, BASE + 21 * HOUR)
                .await
                .expect("a storeless search");
            assert!(!answer.contains("glossary answer"), "{answer}");
            assert!(answer.contains("stored root"), "{answer}");
        }
    }

    #[tokio::test]
    async fn mine_is_never_filtered_and_a_named_system_thread_notices() {
        let fixture = Fixture::new();
        // The owner's hand-posted weekly root, in every --mine form.
        for args in [
            vec!["glossary", "--mine"],
            vec!["glossary", "--mine", "--json"],
            vec!["glossary", "--mine", "--brief"],
            vec!["--mine"],
        ] {
            let answer = fixture.search(&args).await;
            assert!(
                answer.contains("week of 2026-12-14"),
                "{args:?} lost the owner's words: {answer}"
            );
            assert!(!answer.contains("[system:"), "{args:?}: {answer}");
        }
        let mine_json: serde_json::Value =
            serde_json::from_str(&fixture.search(&["glossary", "--mine", "--json"]).await)
                .expect("json");
        assert!(mine_json["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .all(|hit| hit["system"].is_null()));

        let notice = fixture.thread(&["sys"]).await;
        assert_eq!(
            notice,
            "Thread sys · system thread: pass --include-system to open it\n"
        );
        let json: serde_json::Value =
            serde_json::from_str(&fixture.thread(&["sys", "--json"]).await).expect("json");
        assert_eq!(json["thread_id"], "sys");
        assert_eq!(json["hits"].as_array().expect("hits").len(), 0);
        assert_eq!(json["truncated"], false);
        assert!(json["notice"]
            .as_str()
            .expect("notice")
            .contains("--include-system"));

        // Shown, the NULL-column root stands in its own thread; a trace
        // opens either way, and --mine shows the owner's own words.
        let opened = fixture.thread(&["sys", "--include-system"]).await;
        assert!(opened.contains("week of 2026-12-21"), "{opened}");
        assert!(opened.contains("glossary answer"), "{opened}");
        for args in [vec!["trace"], vec!["trace", "--include-system"]] {
            let trace = fixture.thread(&args).await;
            assert!(trace.contains("zebra trace entry"), "{args:?}: {trace}");
        }
        let hand = fixture.thread(&["hand", "--mine"]).await;
        assert!(hand.contains("week of 2026-12-14"), "{hand}");
        assert!(!hand.contains("hand answer"), "{hand}");
    }

    #[tokio::test]
    async fn threads_drop_a_hidden_thread_whole_and_keep_providers_apart() {
        let fixture = Fixture::new();
        let hidden = fixture.threads(&[]).await;
        for gone in ["- sys ·", "- forum ·", "- stored ·", "- hand ·"] {
            assert!(!hidden.contains(gone), "{gone} listed: {hidden}");
        }
        for kept in ["- ord ·", "- trace ·", "- joined ·", "- chosen ·"] {
            assert!(hidden.contains(kept), "{kept} went missing: {hidden}");
        }
        // One name, two providers, two rows with their own counts.
        assert_eq!(hidden.matches("- shared ·").count(), 2, "{hidden}");
        assert!(
            hidden.contains("- shared · #lead · 1 message(s)"),
            "{hidden}"
        );
        assert!(
            hidden.contains("- shared · #lead · 2 message(s)"),
            "{hidden}"
        );

        let shown = fixture.threads(&["--include-system"]).await;
        assert!(
            shown.lines().any(|line| line.starts_with("- sys ·")
                && line.contains("[system: glossary_definitions]")),
            "{shown}"
        );
        // --mine does nothing here, so it isn't a way in either.
        let mine = fixture.threads(&["--mine"]).await;
        assert!(!mine.contains("- sys ·"), "{mine}");
    }

    #[tokio::test]
    async fn an_old_cache_refuses_to_class_but_still_answers_mine() {
        let fixture = Fixture::new();
        // A schema 7 file: the same tables this command reads directly,
        // without the held name classing needs.
        let old = fixture.dir.path().join("old.sqlite3");
        let connection = Connection::open(&old).expect("old cache");
        crate::cache::schema::migrate(&connection, &crate::cache::schema::STEPS[..7])
            .expect("old schema");
        connection
            .execute_batch(
                "INSERT INTO channel (chan, provider_key, channel_id) \
                 VALUES (1, 'slack', 'C1');
                 INSERT INTO message (chan, message_id, numeric_id, created_ms, \
                 observed_ms, home_scope, thread_id, is_root, author_id, author, \
                 author_is_bot, content, content_hash, search_text, extra) \
                 VALUES (1, 'm1', 1, 1800003600000, 1800003600000, 'main', NULL, 0, \
                 'UOWNER', 'Owner', 0, 'old zebra', 0, 'old zebra', '{}');",
            )
            .expect("old rows");
        drop(connection);
        let args = |extra: &[&str]| -> Vec<String> {
            let mut out: Vec<String> = extra.iter().map(|arg| (*arg).to_owned()).collect();
            out.push("--config".to_owned());
            out.push(fixture.config.display().to_string());
            out.push("--cache".to_owned());
            out.push(old.display().to_string());
            out
        };
        let options = parse_search(args(&["zebra"]))
            .expect("parse")
            .expect("options");
        let error = search_at(options, BASE + 21 * HOUR)
            .await
            .expect_err("an old cache doesn't class");
        assert!(error.to_string().contains("schema 7"), "{error}");
        assert!(error.to_string().contains("migration"), "{error}");
        let options = parse_search(args(&["zebra", "--mine"]))
            .expect("parse")
            .expect("options");
        let mine = search_at(options, BASE + 21 * HOUR)
            .await
            .expect("--mine still answers");
        assert!(mine.contains("old zebra"), "{mine}");
    }

    #[tokio::test]
    async fn a_writer_committing_mid_run_cant_split_the_classification_from_the_answer() {
        // `#3468`: the live writer's batch is a title-only weekly root
        // standing well outside the window, its thread record and a reply
        // inside it, committed after the classification and before the
        // listing. That's the one ordering a snapshot has to survive, and
        // the root's place outside the window is why teaching the
        // classification the listed rows couldn't have fixed it.
        fn commit_weekly(
            cache: &std::path::Path,
            thread: &str,
            week: &str,
            word: &str,
            numeric: i64,
        ) {
            let writer = Connection::open(cache).expect("writer");
            writer.execute_batch("BEGIN IMMEDIATE").expect("batch");
            let root_id = format!("{thread}-root");
            let rows = [
                (
                    root_id.clone(),
                    numeric,
                    BASE - 10 * HOUR,
                    crate::system_threads::glossary_definition_title(week),
                    None,
                    1,
                    extra(Some((thread, &root_id, true))),
                ),
                (
                    format!("{thread}-r1"),
                    numeric + 1,
                    BASE + 20 * HOUR,
                    format!("{word} glossary answer"),
                    Some(thread),
                    0,
                    extra(Some((thread, &root_id, false))),
                ),
            ];
            for (id, numeric, created, content, column, root, held) in &rows {
                writer
                    .execute(
                        "INSERT INTO message (chan, message_id, numeric_id, created_ms, \
                         observed_ms, home_scope, thread_id, is_root, author_id, author, \
                         author_is_bot, content, content_hash, content_partial, search_text, \
                         extra) VALUES (1, ?1, ?2, ?3, ?3, ?4, ?5, ?6, 'UBOT', 'UBOT', 0, \
                         ?7, 0, 0, ?8, ?9)",
                        rusqlite::params![
                            id,
                            numeric,
                            created,
                            if *root == 1 { "main" } else { "thread" },
                            column,
                            root,
                            content,
                            content.to_lowercase(),
                            held,
                        ],
                    )
                    .expect("weekly row");
            }
            writer
                .execute(
                    "INSERT INTO thread (chan, thread_id, root_id, reply_count, \
                     reply_count_exact, last_activity_ms, verified_ms, held_name) \
                     VALUES (1, ?1, ?2, 1, 1, ?3, ?3, NULL)",
                    rusqlite::params![thread, root_id, BASE + 20 * HOUR],
                )
                .expect("thread record");
            writer.execute_batch("COMMIT").expect("commit");
        }
        fn search_word(reader: &Reader<'_>, word: &str) -> anyhow::Result<Vec<Hit>> {
            let terms = terms_from(&[word.to_owned()]);
            Ok(reader
                .messages(&MessageQuery {
                    since_ms: BASE,
                    until_ms: BASE + 21 * HOUR,
                    thread: None,
                    terms: &terms,
                    any: false,
                    mine: false,
                    newest_first: true,
                    limit: 200,
                })?
                .0)
        }

        let fixture = Fixture::new();
        // WAL, as a real cache is: the fixture migrates a bare file, and
        // in a rollback journal the writer would wait for the reader
        // rather than commit beside it, which isn't the live shape.
        let writer = Connection::open(&fixture.cache).expect("writer");
        let mode: String = writer
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .expect("wal");
        assert!(mode.eq_ignore_ascii_case("wal"), "{mode}");
        drop(writer);
        let options = parse_search(fixture.args(&["zebra"]))
            .expect("parse")
            .expect("options");
        let (config, cache_file) = load(&options.common).expect("load");

        // The control first, in the shape the commands had: the same
        // classify, the same commit, the same listing, and no snapshot
        // around them. It leaks the reply unmarked, so the run below
        // can't pass merely because the rows it commits are unclassable
        // or outside the window.
        let connection = open_cache(&cache_file).expect("cache");
        let mut reader = Reader::new(&config, &connection, &options.common);
        let chans = reader.cache_channels().expect("channels");
        reader.classify(&config, &chans).await.expect("classify");
        commit_weekly(&fixture.cache, "control", "2026-10-26", "controlword", 900);
        let leaked = search_word(&reader, "controlword").expect("listing");
        assert_eq!(leaked.len(), 1, "{leaked:?}");
        assert!(
            leaked[0].system.is_none(),
            "the classification never saw it: {leaked:?}"
        );
        drop(reader);
        drop(connection);

        // The command itself, with the writer committing where a live
        // one would: after the classification, before the listing, inside
        // `search_at` rather than inside a snapshot this test opens for
        // it. Calling the helper directly proved the helper and nothing
        // about the command, so dropping the snapshot from `search_at`
        // would have failed nothing here. The real evidence read joins
        // the command's transaction for each channel — a BEGIN of its own
        // would fail here outright — and the listing still answers from
        // before the commit.
        let cache = fixture.cache.clone();
        *AFTER_CLASSIFY.lock().expect("the hook") = Some((
            cache.clone(),
            Box::new(move || commit_weekly(&cache, "late", "2026-12-28", "lateword", 950)),
        ));
        let options = parse_search(fixture.args(&["lateword", "--json"]))
            .expect("parse")
            .expect("options");
        let answer = search_at(options, BASE + 21 * HOUR)
            .await
            .expect("the command under a mid-run commit");
        let answer: serde_json::Value = serde_json::from_str(&answer).expect("json");
        assert_eq!(
            answer["hits"].as_array().expect("hits").len(),
            0,
            "a late weekly reply leaked through the command: {answer}"
        );
        assert_eq!(answer["truncated"], false, "{answer}");

        // The commit landed all the same, and the next runs class it:
        // hidden unasked, marked where it's asked for, and a notice by
        // name. The root stands outside every window here too.
        let hidden = fixture.search(&["lateword"]).await;
        assert!(!hidden.contains("lateword"), "{hidden}");
        let shown = fixture.search(&["lateword", "--include-system"]).await;
        assert!(shown.contains("lateword glossary answer"), "{shown}");
        assert!(shown.contains("[system: glossary_definitions]"), "{shown}");
        let listed = fixture.threads(&[]).await;
        assert!(!listed.contains("- late ·"), "{listed}");
        let notice = fixture.thread(&["late"]).await;
        assert!(notice.contains("system thread"), "{notice}");
    }

    #[tokio::test]
    async fn a_store_that_wont_answer_fails_the_command() {
        let fixture = Fixture::new();
        let broken = fixture.dir.path().join("broken.sqlite3");
        std::fs::write(&broken, "this is not a database").expect("broken store");
        let config = fixture.dir.path().join("broken.toml");
        std::fs::write(
            &config,
            format!(
                "[[channels]]\nid = \"C1\"\nlabel = \"lead\"\n\n\
                 [owner]\nuser_ids = [\"UOWNER\"]\n\n[storage]\npath = \"{}\"\n",
                broken.display()
            ),
        )
        .expect("config");
        let options = parse_search(vec![
            "zebra".to_owned(),
            "--config".to_owned(),
            config.display().to_string(),
            "--cache".to_owned(),
            fixture.cache.display().to_string(),
        ])
        .expect("parse")
        .expect("options");
        assert!(search_at(options, BASE + 21 * HOUR).await.is_err());
    }
}
