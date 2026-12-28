//! `vibe-talk search`: search the conversation the server holds and print linkable hits.
//! `#1338 vibe-talk-search-cli`.
//!
//! The client half of the server search (`#605 server-side-search`): it talks to a running
//! server's `GET /api/v1/search` (or one channel's `/search`) with the READ token and prints
//! one line per hit — ET time, author, snippet, the message's own permalink in its service
//! (`upstream_url`), and its vibe-talk deep link — newest first, so an agent asked to "find
//! where we discussed X" can answer with links instead of reconstructions. The scope lines
//! ride along: which channels were searched, how far back each reached, and which were not
//! searched and why, so "not in the cached window" is said out loud rather than implied by
//! an empty answer. Search covers only what the server's message cache holds; until the
//! retention decision lands, that is a recent window, and the footer says so whenever a
//! channel's reach is not its whole history.
//!
//! This server's own system messages stay out unless `--include-system`
//! asks for them (`#3468`): the routes already honoured the flag, and this
//! command was the door that couldn't ask. Shown infrastructure is marked
//! in the printed line, since a hit nobody can tell from ordinary work
//! isn't marked in any sense that matters. A server too old to report
//! `system_messages_supported` is refused before anything is asked of it,
//! here and in `recap` ([`require_system_messages_supported`]). The
//! capability is all-or-nothing: 0.32.0's search route did declare the
//! flag, but its classifier still leaked a blocked forum root and left
//! shown threadless roots unmarked, so declaring a parameter wasn't yet
//! honouring the claim.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context as _;
use serde::Deserialize;

use crate::config::Config;
use crate::model::{ChannelInfo, Message};

/// Help for `vibe-talk search --help`.
pub const USAGE: &str = "\
vibe-talk search — search the chat history the server holds, with links

USAGE:
    vibe-talk search \"<query>\" [--channel <id|label|alias>] [--since <date>]
                     [--limit N] [--include-system] [--json]
                     [--config PATH] [--config-overlay PATH]...
                     [--server URL] [--base-url URL] [--token-file PATH]

Searches what the running server's message cache holds, in the server search language
(the same terms, phrases, from:/in:/before:/after:/has: as the page's search; terms
match substrings, and a space at the edge of a quoted query, or just inside a phrase's
quotes, asks for a word boundary on that side, so \" fused\" excludes refused), and prints
one line per hit, newest first: ET time · author · snippet · the message's permalink in
its own service · its vibe-talk deep link. The token is the READ token: from --token-file
when given, else the server's own configuration (the file, then VIBE_TALK_READ_TOKEN,
which wins); it is never printed. The server is reached on the configuration's [server]
bind address; 0.0.0.0 and [::] are reached on loopback. Deep links are built on --base-url,
else the configuration's [server] public_url, else the address the server was reached at —
never a hard-coded host.

The server must report system_messages_supported in its client config. That
capability covers every door at once, so this command refuses a server without
it in both flag states and names the version gap, even where one route learned
the flag earlier, rather than printing infrastructure as ordinary hits, or
shown hits without their mark.

Only the cached window is searched: the lines after the hits say how far back each
channel was searched, name any channel that was not searched and why, and note when the
cache does not yet hold a channel's whole history. No hits means no match in that window,
not no match ever.

OPTIONS:
    --channel WHICH        only this channel: its id, label, or alias. Default: every
                           channel the read token sees
    --since WHEN           only messages on or after this day: YYYY-MM-DD, YYYY/MM/DD or
                           MM/DD/YYYY, an RFC 3339 instant, or \"YYYY-MM-DD HH:MM\" in ET.
                           Folded into the query as its after: term
    --limit N              hits at most (default: 50; the server allows 1 to 200)
    --include-system       also search vibe-talk's own system messages, such as the
                           weekly glossary definition thread. Hidden by default, and
                           hidden hits don't spend the limit; shown, each line is
                           marked [system: <kind>] and --json carries the class on
                           the message as \"system\". Agent transcript matches aren't
                           printed either way
    --json                 print the server's answer as structured JSON instead of lines
    --config PATH          the server's configuration file, found exactly as the server
                           finds it (default: $VIBE_TALK_CONFIG, else ./vibe-talk.toml;
                           with neither, the configuration comes from the environment
                           alone). Not needed when --server and --token-file are both given
    --config-overlay PATH  a TOML file laid over the configuration, as for the server.
                           Repeatable; VIBE_TALK_CONFIG_OVERLAY=PATH[:PATH...] is applied
                           after the flags
    --server URL           reach the server at this http(s) address instead of the
                           configuration's bind address (for a test server)
    --base-url URL         build deep links on this address instead of the configuration's
                           [server] public_url
    --token-file PATH      read the READ token from this file (its whole contents, trimmed)
                           instead of the configuration
    --help                 print this message and exit

EXAMPLES:
    vibe-talk search \"deploy freeze\"
    vibe-talk search \"runner offline\" --channel \"lead team\" --since 2026-10-30
    vibe-talk search \"from:ada has:link\" --limit 20 --json
";

/// What `search` was asked to do.
#[derive(Debug, Default)]
pub struct Options {
    /// The query, in the server search language.
    pub query: String,
    /// `--config`.
    pub config: Option<PathBuf>,
    /// `--config-overlay`, in order.
    pub overlays: Vec<PathBuf>,
    /// `--server`.
    pub server: Option<String>,
    /// `--base-url`.
    pub base_url: Option<String>,
    /// `--token-file`.
    pub token_file: Option<PathBuf>,
    /// `--channel`, as written.
    pub channel: Option<String>,
    /// `--since`, as written.
    pub since: Option<String>,
    /// `--limit`.
    pub limit: Option<usize>,
    /// `--json`.
    pub json: bool,
    /// `--include-system` (`#3468`): search this server's own system
    /// messages too. Absent hides them, as it does on every surface.
    pub include_system: bool,
}

/// Parse the arguments after `search`. `Ok(None)` means `--help` was printed.
///
/// # Errors
///
/// No query, an unknown argument, a flag without its value, or a `--limit` that does not
/// parse or is out of range.
pub fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Option<Options>> {
    let mut options = Options::default();
    let mut words: Vec<String> = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--config" => {
                options.config = Some(args.next().context("--config needs a path")?.into())
            }
            "--config-overlay" => options
                .overlays
                .push(args.next().context("--config-overlay needs a path")?.into()),
            "--server" => options.server = Some(args.next().context("--server needs a URL")?),
            "--base-url" => options.base_url = Some(args.next().context("--base-url needs a URL")?),
            "--token-file" => {
                options.token_file = Some(args.next().context("--token-file needs a path")?.into())
            }
            "--channel" => options.channel = Some(args.next().context("--channel needs a value")?),
            "--since" => options.since = Some(args.next().context("--since needs a value")?),
            "--limit" => {
                let value = args.next().context("--limit needs a number")?;
                let limit = value
                    .parse::<usize>()
                    .with_context(|| format!("--limit takes a hit count, not {value:?}"))?;
                if !(1..=200).contains(&limit) {
                    anyhow::bail!("--limit must be between 1 and 200, not {limit}");
                }
                options.limit = Some(limit);
            }
            "--json" => options.json = true,
            // `#3468`: standalone, as the hand-written commands spell it.
            // The word after it is the query, never a value this consumes.
            "--include-system" => options.include_system = true,
            other if other.starts_with("--") => {
                anyhow::bail!("unrecognized argument {other:?}\n\n{USAGE}")
            }
            other => words.push(other.to_owned()),
        }
    }
    // `#3364 search-spaces`: a quoted argument's edge spaces ask for word boundaries,
    // so the query isn't trimmed; spaces alone are still no query.
    options.query = words
        .iter()
        .filter(|w| !w.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if options.query.trim().is_empty() {
        anyhow::bail!("a query is required\n\n{USAGE}");
    }
    Ok(Some(options))
}

/// The query as sent: `--since` folded in as the language's `after:` term (ET day).
///
/// # Errors
///
/// `--since` names no day this command can read.
fn folded_query(options: &Options) -> anyhow::Result<String> {
    let Some(since) = &options.since else {
        return Ok(options.query.clone());
    };
    let day = since_day(since)
        .with_context(|| format!("--since {since:?} is not a date this command can read"))?;
    // `#3364`: the date goes inside the query's edge spaces, or a trailing space the
    // reader typed would turn into an internal one and lose its boundary. An unclosed
    // quote is closed first (its trailing space stays inside the phrase, where it was
    // typed), and a stray trailing OR/AND, which the parser ignores alone, is dropped
    // rather than making the date an alternative.
    let mut query = options.query.clone();
    if query.matches('"').count() % 2 == 1 {
        query.push('"');
    }
    let lead = if query.starts_with(crate::search_query::is_space) {
        " "
    } else {
        ""
    };
    let trail = if query.ends_with(crate::search_query::is_space) {
        " "
    } else {
        ""
    };
    let mut core = query.trim_matches(crate::search_query::is_space);
    for stray in [" OR", " AND"] {
        if let Some(shorter) = core.strip_suffix(stray) {
            core = shorter.trim_end_matches(crate::search_query::is_space);
        }
    }
    Ok(format!("{lead}{core} after:{day}{trail}"))
}

/// The ET calendar day `--since` names, as `YYYY-MM-DD`.
///
/// Accepts the search language's own day forms, an RFC 3339 instant, and `YYYY-MM-DD HH:MM`
/// in ET (its day). Instants are read in ET, the zone the hits are printed in.
fn since_day(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(day) = crate::search_query::Day::parse(raw) {
        return Some(day.to_string());
    }
    if let Some((date, _time)) = raw.split_once([' ', 'T']) {
        // `YYYY-MM-DD HH:MM` in ET names its own day; an RFC 3339 instant names one in ET.
        if raw.contains(['+', 'Z']) || raw.matches(':').count() >= 2 && !raw.contains(' ') {
            if let Ok(instant) = raw.parse::<jiff::Timestamp>() {
                let zone =
                    jiff::tz::TimeZone::get("America/New_York").unwrap_or(jiff::tz::TimeZone::UTC);
                return Some(instant.to_zoned(zone).strftime("%Y-%m-%d").to_string());
            }
        }
        if let Some(day) = crate::search_query::Day::parse(date) {
            return Some(day.to_string());
        }
    }
    if let Ok(instant) = raw.parse::<jiff::Timestamp>() {
        let zone = jiff::tz::TimeZone::get("America/New_York").unwrap_or(jiff::tz::TimeZone::UTC);
        return Some(instant.to_zoned(zone).strftime("%Y-%m-%d").to_string());
    }
    None
}

/// Percent-encode one URL part (a query value, or one part of a deep link's `m`).
pub(crate) fn encoded(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for byte in part.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A message's vibe-talk deep link (`#462 webapp-deep-links`): the page's address naming its
/// channel and focusing the message, `?c=<channel>&v=main&m=<provider>:<channel>:<message>`
/// with the thread appended for a reply. Built on `link_base`, the configured public base —
/// never a hard-coded host. Without a known provider the link names the channel only.
#[must_use]
pub fn deep_link(link_base: &str, channel: &ChannelInfo, message: &Message) -> String {
    let base = link_base.trim_end_matches('/');
    let channel_id = message.channel_id.as_str();
    let place = format!("{base}/?c={}&v=main", encoded(channel_id));
    let Some(provider) = channel.provider.as_deref().filter(|p| !p.is_empty()) else {
        return place;
    };
    let mut parts = vec![
        encoded(provider),
        encoded(channel_id),
        encoded(message.id.as_str()),
    ];
    if let Some(thread) = &message.thread {
        if !thread.is_root {
            parts.push(encoded(&thread.id));
        }
    }
    format!("{place}&m={}", encoded(&parts.join(":")))
}

/// One hit as one line: ET time, author, snippet, permalink, deep link. Shared with the
/// generated tool subcommands (`crate::tool_cli`), which print answers the same way, so
/// the system mark here is what marks their plain output too (`#3468`). The mark reads
/// [`Message::system`] rather than the thread's copy, because an unanswered weekly root
/// often has no thread record to carry one.
pub(crate) fn line_for(link_base: &str, channels: &[ChannelInfo], message: &Message) -> String {
    let channel = channels
        .iter()
        .find(|c| c.id == message.channel_id)
        .cloned()
        .unwrap_or_else(|| ChannelInfo {
            id: message.channel_id.clone(),
            label: message.channel_id.as_str().to_owned(),
            writable: false,
            alias: None,
            added: false,
            provider: None,
            write_source: None,
        });
    let when = message
        .created_ms()
        .map_or_else(|| message.timestamp.clone(), crate::recap::et_label);
    let snippet = {
        let first = message.content.lines().next().unwrap_or("").trim();
        let cut: String = first.chars().take(160).collect();
        if first.chars().count() > 160 || message.content.lines().count() > 1 {
            format!("{cut} …")
        } else {
            cut
        }
    };
    let permalink = message
        .upstream_url
        .as_deref()
        .map_or_else(|| format!("#{}", message.id.as_str()), str::to_owned);
    format!(
        "{when} · {}{} · {snippet} · {permalink} · {}",
        message.author,
        crate::system_threads::system_mark(message.system.as_ref()),
        deep_link(link_base, &channel, message)
    )
}

/// One channel's part of the answer, as the server sends it.
#[derive(Debug, Deserialize)]
struct ScopeAnswer {
    channel: ChannelInfo,
    state: String,
    reason: Option<String>,
    searched_back_to_ms: Option<i64>,
    held_from_ms: Option<i64>,
    whole: bool,
    expanding: bool,
    capped: u64,
    partial: u64,
    withheld: u64,
    // No `stale` here: the server counts that over both partitions it
    // hands out, while this command drops the transcript bucket below,
    // so the coverage line recounts the hits it actually prints.
    #[serde(default)]
    dropped_ms: Option<i64>,
}

/// The server's search answer, as this client reads it.
///
/// There's no `transcript_hits` here, so the bucket doesn't survive
/// deserialization and doesn't print under `--json` either. That's settled
/// for `#3468` rather than an oversight to fix in passing: a transcript is
/// work the owner asked an agent to do, held in its own view, and
/// `--include-system` isn't a back door into it.
#[derive(Debug, Deserialize)]
struct SearchAnswer {
    hits: Vec<Message>,
    scopes: Vec<ScopeAnswer>,
    resume_below_ms: Option<i64>,
}

/// What the search covered, as lines after the hits: per channel, how far back it reached or
/// why it was not searched; then the cached-window note whenever any reach is partial.
fn coverage_lines(answer: &SearchAnswer) -> Vec<String> {
    let mut lines = Vec::new();
    let mut partial_window = false;
    for scope in &answer.scopes {
        let name = scope.channel.display_name();
        if scope.state != "searched" {
            partial_window = true;
            lines.push(format!(
                "not searched: {name} ({})",
                scope.reason.as_deref().unwrap_or("not_searched")
            ));
            continue;
        }
        let back = scope
            .searched_back_to_ms
            .map_or_else(|| "the oldest held".to_owned(), crate::recap::et_label);
        let mut line = format!("searched: {name} back to {back}");
        if scope.whole {
            line.push_str(" (whole history held)");
        } else {
            partial_window = true;
            if scope.expanding {
                line.push_str(" (history still being gathered)");
            }
        }
        if scope.capped > 0 {
            line.push_str(&format!("; {} hit the text cap", scope.capped));
        }
        if scope.partial > 0 {
            // Examined rows held only as a pushed snippet, matched or
            // not (`cache::search`): the term was tested on the snippet,
            // so a match past it isn't in this answer. Calling them
            // withheld claimed they'd matched, which the counter doesn't
            // know.
            line.push_str(&format!(
                "; {} held only as snippets (tested on the snippet)",
                scope.partial
            ));
        }
        // Recounted from this client's own hits (`#3468` review): the
        // server's `stale` covers transcript hits too, and this command
        // never prints that bucket, so trusting the counter could name
        // rows above the line that aren't there.
        let stale = answer
            .hits
            .iter()
            .filter(|hit| {
                hit.channel_id == scope.channel.id
                    && scope
                        .dropped_ms
                        .is_some_and(|dropped| hit.observed_ms.is_some_and(|seen| seen <= dropped))
            })
            .count();
        if stale > 0 {
            // `#1533 vibe-talk-record-completeness`: name the real reason and its time; the
            // hits themselves are printed above, flagged by this line, never hidden.
            let when = scope
                .dropped_ms
                .map_or_else(|| "an unknown time".to_owned(), crate::recap::et_label);
            line.push_str(&format!(
                "; {stale} may be stale (channel had a dropped update at {when})"
            ));
        }
        if scope.withheld > 0 {
            // Matching rows a serve wouldn't hand out, for either of its
            // two reasons: a snippet-only text, or a reply in a thread in
            // doubt or being erased. Naming the second alone blamed a
            // thread for every snippet.
            line.push_str(&format!(
                "; {} matching withheld (snippet-only, or a reply in a thread in \
                 doubt or being erased)",
                scope.withheld
            ));
        }
        lines.push(line);
    }
    if answer.resume_below_ms.is_some() {
        partial_window = true;
        lines.push("more hits below; raise --limit or narrow the query".to_owned());
    }
    if partial_window {
        lines.push(
            "note: search covers only what the server's cache holds (a recent window until \
             full-history retention lands); absence here is not absence ever"
                .to_owned(),
        );
    }
    lines
}

/// Render the answer as printed lines: hits newest first, then the coverage lines. With no
/// hits, the coverage lines still print, headed by the window's own verdict.
#[must_use]
fn render(link_base: &str, answer: &SearchAnswer) -> String {
    let channels: Vec<ChannelInfo> = answer
        .scopes
        .iter()
        .map(|scope| scope.channel.clone())
        .collect();
    let mut out = String::new();
    if answer.hits.is_empty() {
        out.push_str("No hits in the window searched.\n");
    }
    for hit in &answer.hits {
        out.push_str(&line_for(link_base, &channels, hit));
        out.push('\n');
    }
    for line in coverage_lines(answer) {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// The server's address: `--server`, else the configuration's bind address on this host.
fn server_base(options: &Options, config: Option<&Config>) -> anyhow::Result<String> {
    if let Some(server) = &options.server {
        let parsed =
            url::Url::parse(server).with_context(|| format!("--server {server:?} is not a URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            anyhow::bail!("--server {server:?} must be an http:// or https:// address");
        }
        return Ok(server.trim_end_matches('/').to_owned());
    }
    let config = config.context(
        "no server address: give --server, or run with the server's --config so its bind \
         address can be read",
    )?;
    let local: SocketAddr = crate::pair_link::local_address(config.bind);
    if !crate::pair_link::is_this_host(local.ip()) {
        anyhow::bail!(
            "the configuration's bind address {} is not an address of this host, and the read \
             token is sent only to this host; run search where the server runs, or pass --server",
            local.ip()
        );
    }
    Ok(format!("http://{local}"))
}

/// One failed HTTP answer, in the server's own words where it gave them. A 401 or 403 names
/// the credential, so an agent can tell an auth failure from an empty result.
async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    what: &str,
) -> anyhow::Result<T> {
    let status = response.status();
    let body = response.bytes().await.context("reading the answer")?;
    if !status.is_success() {
        #[derive(serde::Deserialize)]
        struct Refusal {
            error: String,
            detail: String,
        }
        let detail = serde_json::from_slice::<Refusal>(&body)
            .map(|error| format!("{}: {}", error.error, error.detail))
            .unwrap_or_else(|_| "no detail".to_owned());
        if status.as_u16() == 401 || status.as_u16() == 403 {
            anyhow::bail!(
                "{what} refused ({status}): {detail} — check the READ token (config, \
                 VIBE_TALK_READ_TOKEN, or --token-file)"
            );
        }
        anyhow::bail!("{what} failed ({status}): {detail}");
    }
    serde_json::from_slice(&body).with_context(|| format!("{what} answered unexpectedly"))
}

/// The query parameters both search calls send, built once so one channel
/// and every channel can't drift apart (`#3468`). `include_system=true` is
/// sent only when it was asked for, in the routes' one spelling — a bool,
/// never `=1` — and omitted otherwise, because absent already means hidden, so
/// the ordinary path sends nothing the capability hasn't already covered.
fn search_params<'a>(
    query: &'a str,
    limit: &'a str,
    include_system: bool,
) -> Vec<(&'static str, &'a str)> {
    let mut params = vec![("q", query), ("limit", limit), ("tz", "America/New_York")];
    if include_system {
        params.push(("include_system", "true"));
    }
    params
}

/// What client-config says about system messages, and the version to
/// name where it says nothing. Absent means false, as the contract has
/// it: a server claiming the capability sends it, and one from before
/// the field can't.
#[derive(Debug, Deserialize)]
struct SystemMessages {
    #[serde(default)]
    system_messages_supported: bool,
    #[serde(default)]
    version: Option<String>,
}

/// Refuse a server that doesn't report `system_messages_supported`,
/// before `command` asks it for an answer (`#3468`).
///
/// No CLI command checked a `*_supported` capability before this one, so
/// the pattern follows the page's instead: the capability is read from
/// client-config, absent means false, and nothing probes the route
/// behind it to find out. There's deliberately no version check beside
/// it, because the capability is all-or-nothing and the routes learned
/// the flag at different times. Recap's route never declared it before
/// the capability, while 0.32.0's search did and `/page` had it earlier
/// still; that search nevertheless leaked a blocked forum root and left
/// shown threadless roots unmarked, and the page's classifier moved in
/// the same stack. A per-route history table would trust a declared
/// parameter for semantics it didn't yet have. Hidden, infrastructure
/// can therefore still arrive or count as ordinary work; shown, it can
/// arrive unmarked or carrying read state. There's no state worth
/// printing, so every caller fails closed and names the version gap.
///
/// # Errors
///
/// The server cannot be reached, it refuses the read token, or it
/// doesn't report the capability.
pub(crate) async fn require_system_messages_supported(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    command: &str,
    include_system: bool,
) -> anyhow::Result<()> {
    let described: SystemMessages = read_json(
        client
            .get(format!("{base}/api/v1/client-config"))
            .bearer_auth(token)
            .send()
            .await
            .context("could not reach the vibe-talk server; is it running?")?,
        "reading the server's client config",
    )
    .await?;
    if described.system_messages_supported {
        return Ok(());
    }
    let version = described
        .version
        .as_deref()
        .filter(|version| !version.is_empty())
        .map_or_else(String::new, |version| {
            format!(" (it reports version {version})")
        });
    let wrong = match (command, include_system) {
        ("recap", false) => "counts this server's own system messages as unread news",
        ("recap", true) => {
            "prints this server's own system messages as DONE or UNREAD \
             rather than tagged SYSTEM and counted apart"
        }
        ("search-server", false) => {
            "can return this server's own system messages as ordinary hits \
             and let them spend the limit"
        }
        ("search-server", true) => {
            "can return this server's own system messages unmarked, where \
             shown infrastructure carries a mark"
        }
        (_, false) => {
            "can return or count this server's own system messages as \
             ordinary work"
        }
        (_, true) => {
            "can return this server's own system messages unmarked or \
             carrying read state, where shown infrastructure is marked \
             and counted apart"
        }
    };
    anyhow::bail!(
        "the running server doesn't report system_messages_supported{version}. \
         That capability covers every door at once, so {command} won't print an \
         answer from it even where one route learned include_system earlier, \
         since a server without it {wrong}. Upgrade and restart the server, \
         then ask again"
    )
}

/// Run `vibe-talk search` and return what to print.
///
/// # Errors
///
/// The configuration cannot be loaded, the token file cannot be read, `--since` names no
/// readable day, the server cannot be reached, or it refuses (an auth refusal says so).
pub async fn run(options: Options) -> anyhow::Result<String> {
    let query = folded_query(&options)?;
    // The configuration is needed for the token and the addresses, unless the caller named
    // both the server and a token file.
    let need_config =
        options.server.is_none() || options.token_file.is_none() || options.base_url.is_none();
    let config = if need_config {
        Some(
            Config::discover(options.config.clone(), options.overlays.clone()).context(
                "search reads the server's configuration for its read token and addresses, as \
             the server does: run it with the server's --config and environment",
            )?,
        )
    } else {
        None
    };
    let token = match &options.token_file {
        Some(path) => std::fs::read_to_string(path)
            .with_context(|| format!("reading the token file {}", path.display()))?
            .trim()
            .to_owned(),
        None => config
            .as_ref()
            .context("no READ token: pass --token-file, or run with the server's --config")?
            .auth
            .read_token
            .expose()
            .to_owned(),
    };
    if token.is_empty() {
        anyhow::bail!("the READ token is empty; check the token file or configuration");
    }
    let base = server_base(&options, config.as_ref())?;
    let link_base = options
        .base_url
        .clone()
        .or_else(|| config.as_ref().and_then(|c| c.public_base_url.clone()))
        .unwrap_or_else(|| base.clone());
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .context("building the HTTP client")?;
    // The capability first (`#3468`), before the channel list or the
    // search: a server without the whole claim can't be trusted in
    // either flag state, and asking it anyway would leave this command
    // holding hits it then has to refuse to print.
    require_system_messages_supported(
        &client,
        &base,
        &token,
        "search-server",
        options.include_system,
    )
    .await?;
    // The channel list answers --channel and names each hit's provider for its deep link.
    let channels: Vec<ChannelInfo> = read_json(
        client
            .get(format!("{base}/api/v1/channels"))
            .bearer_auth(&token)
            .send()
            .await
            .context("could not reach the vibe-talk server; is it running?")?,
        "listing channels",
    )
    .await
    .and_then(|body: serde_json::Value| {
        serde_json::from_value(body["channels"].clone()).context("listing channels")
    })?;
    if channels.is_empty() {
        anyhow::bail!("the server lists no channels for this read token");
    }
    let limit = options.limit.unwrap_or(50).to_string();
    let params = search_params(&query, &limit, options.include_system);
    let answer: SearchAnswer = match &options.channel {
        Some(want) => {
            let channel = channels
                .iter()
                .find(|channel| crate::prompts::channel_matches(want, channel))
                .with_context(|| {
                    format!(
                        "no channel matches {want:?}; the read token sees: {}",
                        channels
                            .iter()
                            .map(|c| format!("{} ({})", c.display_name(), c.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            read_json(
                client
                    .get(format!("{base}/api/v1/channels/{}/search", channel.id))
                    .query(&params)
                    .bearer_auth(&token)
                    .send()
                    .await
                    .with_context(|| format!("searching {}", channel.display_name()))?,
                "the search",
            )
            .await?
        }
        None => {
            read_json(
                client
                    .get(format!("{base}/api/v1/search"))
                    .query(&params)
                    .bearer_auth(&token)
                    .send()
                    .await
                    .context("searching every channel")?,
                "the search",
            )
            .await?
        }
    };
    if options.json {
        // `hits` are whole messages, so a shown system hit carries its class
        // as `system` without this command rebuilding it (`#3468`); the
        // transcript bucket isn't here, as `SearchAnswer` says.
        return serde_json::to_string_pretty(&serde_json::json!({
            "hits": answer.hits,
            "scopes": answer.scopes.iter().map(|scope| serde_json::json!({
                "channel": scope.channel,
                "state": scope.state,
                "reason": scope.reason,
                "searched_back_to_ms": scope.searched_back_to_ms,
                "held_from_ms": scope.held_from_ms,
                "whole": scope.whole,
                "expanding": scope.expanding,
                "capped": scope.capped,
                "partial": scope.partial,
                "withheld": scope.withheld,
            })).collect::<Vec<_>>(),
            "resume_below_ms": answer.resume_below_ms,
        }))
        .context("rendering JSON");
    }
    Ok(render(&link_base, &answer))
}

/// Help for `vibe-talk file --help`.
pub const FILE_USAGE: &str = "\
vibe-talk file — download one shared file through the running server

USAGE:
    vibe-talk file --channel-id ID --file-id ID --output-path DIR
                   [--config PATH] [--config-overlay PATH]...
                   [--server URL] [--token-file PATH]

Asks the running server for one file shared in an allowlisted channel (the
server proves the share, caches the bytes in memory and serves authorised
readers; no provider credential or signed URL reaches this command's output),
saves it as DIR/<file id>-<file name>, creating DIR, and prints that path.
A thread-narrowed channel is refused. The binary is not assumed on PATH:
VT=\"${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}\"; \"$VT\" file ...

OPTIONS:
    --channel-id ID        the allowlisted channel (also --channel). Required
    --file-id ID           the provider file id (F...). Required
    --output-path DIR      directory to save in. Required; no default
    --config PATH          configuration file. Default: $VIBE_TALK_CONFIG, else
                           the prompts discovery candidates ($XDG_CONFIG_HOME or
                           ~/.config, vibe-talk then vibe-talk-slack, app.toml /
                           vibe-talk.toml / config.toml, then ./vibe-talk.toml),
                           with a *-overlay.toml beside the file found
    --config-overlay PATH  a TOML file laid over the configuration. Repeatable;
                           VIBE_TALK_CONFIG_OVERLAY is applied after the flags
    --server URL           server address (default: the configuration's bind,
                           loopback for a wildcard bind)
    --token-file PATH      READ token file (default: the configuration's)
    --help                 print this message and exit

EXAMPLE:
    VT=\"${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}\"; \"$VT\" file --file-id=F0123456789 --channel-id=C0123456789 --output-path=\"${TMPDIR:-/tmp}/agentctl-slack-files/\"
";

/// `vibe-talk file --channel ID --file-id ID --output-path DIR` (`#1697`):
/// one shared file through the server's cached endpoint, never Slack directly.
/// Server and READ token are found exactly as `search-server` finds them.
///
/// # Errors
///
/// A bad argument, an unreachable or refusing server (loud, in its words),
/// or an output path that cannot be written.
pub async fn run_file(args: impl IntoIterator<Item = String>) -> anyhow::Result<String> {
    let (mut channel, mut file_id, mut output) = (None, None, None);
    let mut options = Options::default();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_owned(), Some(value.to_owned()))
            }
            _ => (arg, None),
        };
        let value = |args: &mut std::iter::Peekable<_>| -> anyhow::Result<String> {
            inline
                .clone()
                .map(Ok)
                .unwrap_or_else(|| args.next().context("a flag needs its value"))
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(FILE_USAGE.to_owned()),
            "--channel" | "--channel-id" => channel = Some(value(&mut args)?),
            "--file-id" => file_id = Some(value(&mut args)?),
            "--output-path" => output = Some(PathBuf::from(value(&mut args)?)),
            "--config" => options.config = Some(PathBuf::from(value(&mut args)?)),
            "--config-overlay" => options.overlays.push(PathBuf::from(value(&mut args)?)),
            "--server" => options.server = Some(value(&mut args)?),
            "--token-file" => options.token_file = Some(PathBuf::from(value(&mut args)?)),
            other => anyhow::bail!("unrecognized argument {other:?}"),
        }
    }
    let channel = channel.context("--channel is required")?;
    let file_id = file_id.context("--file-id is required")?;
    let output = output.context("--output-path is required")?;
    let config = if options.server.is_none() || options.token_file.is_none() {
        Some({
            // The prompts candidates, not only ./vibe-talk.toml, so the
            // printed command works from any directory (`#1697` R4).
            let (path, overlays) =
                crate::prompts::locate_config(options.config.clone(), options.overlays.clone())?;
            Config::discover(Some(path), overlays)
                .context("file reads the server's configuration for its read token and address")?
        })
    } else {
        None
    };
    let token = match &options.token_file {
        Some(path) => std::fs::read_to_string(path)?.trim().to_owned(),
        None => config
            .as_ref()
            .context("no READ token")?
            .auth
            .read_token
            .expose()
            .to_owned(),
    };
    let base = server_base(&options, config.as_ref())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;
    let response = client
        .get(format!("{base}/api/v1/channels/{channel}/files/{file_id}"))
        .bearer_auth(&token)
        .send()
        .await
        .context("could not reach the vibe-talk server")?;
    let status = response.status();
    let name = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split("filename=\"").nth(1))
        .and_then(|v| v.split('\"').next())
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']))
        .unwrap_or(&file_id)
        .to_owned();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        anyhow::bail!(
            "the file read failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    std::fs::create_dir_all(&output)?;
    let path = output.join(format!("{file_id}-{name}"));
    std::fs::write(&path, &bytes)?;
    Ok(format!("{}\n", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChannelId, MessageId, UserId};

    fn message(id: &str, channel: &str, content: &str) -> Message {
        Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: MessageId(id.to_owned()),
            channel_id: ChannelId(channel.to_owned()),
            author: "Ada".to_owned(),
            author_id: UserId("U1".to_owned()),
            author_is_bot: false,
            timestamp: "2026-11-11T17:00:00Z".to_owned(),
            spoken_time: String::new(),
            reply_to: None,
            content: content.to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            reactions: None,
            heading: None,
            mentions: Vec::new(),
            upstream_url: Some("https://example.slack.com/archives/C1/p1".to_owned()),
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        }
    }

    fn channel(id: &str, provider: Option<&str>) -> ChannelInfo {
        ChannelInfo {
            id: ChannelId(id.to_owned()),
            label: id.to_owned(),
            writable: false,
            alias: None,
            added: false,
            provider: provider.map(str::to_owned),
            write_source: None,
        }
    }

    #[test]
    fn parse_joins_the_query_and_reads_the_flags() {
        let options = parse([
            "deploy".to_owned(),
            "freeze".to_owned(),
            "--channel".to_owned(),
            "lead team".to_owned(),
            "--since".to_owned(),
            "2026-10-30".to_owned(),
            "--limit".to_owned(),
            "20".to_owned(),
            "--json".to_owned(),
        ])
        .expect("parses")
        .expect("no --help");
        assert_eq!(options.query, "deploy freeze");
        assert_eq!(options.channel.as_deref(), Some("lead team"));
        assert_eq!(options.limit, Some(20));
        assert!(options.json);
        assert!(parse(["--limit".to_owned(), "0".to_owned(), "x".to_owned()]).is_err());
        assert!(parse(Vec::<String>::new()).is_err());
    }

    #[test]
    fn since_folds_to_an_et_day() {
        assert_eq!(since_day("2026-10-30").as_deref(), Some("2026-10-30"));
        assert_eq!(since_day("10/30/2026").as_deref(), Some("2026-10-30"));
        assert_eq!(since_day("2026-10-30 09:15").as_deref(), Some("2026-10-30"));
        assert_eq!(since_day("next friday"), None);
        let mut options = Options {
            query: "deploy".to_owned(),
            since: Some("2026-10-30".to_owned()),
            ..Options::default()
        };
        assert_eq!(
            folded_query(&options).expect("folds"),
            "deploy after:2026-10-30"
        );
        options.since = None;
        assert_eq!(folded_query(&options).expect("plain"), "deploy");
        // `#3364`: edge spaces survive the parse and stay at the edges under --since.
        let options = parse([
            "--since".to_owned(),
            "2026-10-30".to_owned(),
            " fused ".to_owned(),
        ])
        .expect("parses")
        .expect("no --help");
        assert_eq!(options.query, " fused ");
        assert_eq!(
            folded_query(&options).expect("folds"),
            " fused after:2026-10-30 "
        );
        assert!(parse(["   ".to_owned()]).is_err());
        // An unclosed quote keeps its trailing boundary inside the phrase, and a
        // stray OR doesn't make the date an alternative.
        for (typed, sent) in [
            ("\"fused ", "\"fused \" after:2026-10-30"),
            ("fused OR ", "fused after:2026-10-30 "),
        ] {
            let options = Options {
                query: typed.to_owned(),
                since: Some("2026-10-30".to_owned()),
                ..Options::default()
            };
            assert_eq!(folded_query(&options).expect("folds"), sent, "{typed:?}");
        }
    }

    #[test]
    fn deep_links_use_the_configured_base_and_name_the_message() {
        let hit = message("M 1", "C1", "deploy freeze notes");
        let link = deep_link("https://vibe.example/", &channel("C1", Some("slack")), &hit);
        assert_eq!(
            link,
            "https://vibe.example/?c=C1&v=main&m=slack%3AC1%3AM%25201"
        );
        // No provider known: the link still lands on the channel, never a guessed host part.
        let link = deep_link("https://vibe.example", &channel("C1", None), &hit);
        assert_eq!(link, "https://vibe.example/?c=C1&v=main");
    }

    #[test]
    fn render_says_the_window_when_nothing_hit() {
        let answer = SearchAnswer {
            hits: Vec::new(),
            scopes: vec![ScopeAnswer {
                channel: channel("C1", Some("slack")),
                state: "not_searched".to_owned(),
                reason: Some("serve_off".to_owned()),
                searched_back_to_ms: None,
                held_from_ms: None,
                whole: false,
                expanding: false,
                capped: 0,
                partial: 0,
                withheld: 0,
                dropped_ms: None,
            }],
            resume_below_ms: None,
        };
        let out = render("https://vibe.example", &answer);
        assert!(out.contains("No hits in the window searched."), "{out}");
        assert!(out.contains("not searched: C1 (serve_off)"), "{out}");
        assert!(out.contains("only what the server's cache holds"), "{out}");
    }

    #[test]
    fn render_flags_pre_drop_hits_with_the_drop_time_not_as_in_doubt() {
        // `#1533 vibe-talk-record-completeness`: a hit observed before a dropped update is
        // printed and flagged with the drop's time; "thread in doubt" is not said of it.
        let mut hit = message("M 1", "C1", "collapsable sections inside the summary");
        hit.timestamp = "1794503204.193669".to_owned();
        hit.observed_ms = Some(1_794_671_690_891);
        let answer = SearchAnswer {
            hits: vec![hit],
            scopes: vec![ScopeAnswer {
                channel: channel("C1", Some("slack")),
                state: "searched".to_owned(),
                reason: None,
                searched_back_to_ms: None,
                held_from_ms: None,
                whole: true,
                expanding: false,
                capped: 0,
                partial: 0,
                withheld: 0,
                dropped_ms: Some(1_794_671_690_891),
            }],
            resume_below_ms: None,
        };
        let out = render("https://vibe.example", &answer);
        assert!(out.contains("collapsable sections"), "{out}");
        assert!(
            out.contains("may be stale (channel had a dropped update at"),
            "{out}"
        );
        assert!(!out.contains("thread in doubt"), "{out}");
    }

    #[test]
    fn the_stale_line_counts_only_the_hits_this_command_prints() {
        // `#3468` review: the server's `stale` covers both partitions it
        // handed out, which is right for the page. This command drops the
        // transcript bucket while deserializing, so trusting that counter
        // would flag three rows above a line holding one of them. A hit
        // seen after the drop stands beside the stale one, so the recount
        // can't pass by counting every hit either.
        let dropped = 1_794_671_690_891;
        let mut stale_hit = message("M1", "C1", "seen before the drop");
        stale_hit.observed_ms = Some(dropped);
        let mut fresh = message("M2", "C1", "seen after the drop");
        fresh.observed_ms = Some(dropped + 1);
        let mut traces = vec![
            message("T1", "C1", "a trace"),
            message("T2", "C1", "another trace"),
        ];
        for trace in &mut traces {
            trace.observed_ms = Some(dropped);
        }
        let answer: SearchAnswer = serde_json::from_value(serde_json::json!({
            "hits": [stale_hit, fresh],
            "transcript_hits": traces,
            "scopes": [{
                "channel": {"id": "C1", "label": "lead", "writable": false},
                "state": "searched",
                "reason": null,
                "searched_back_to_ms": null,
                "held_from_ms": null,
                "whole": true,
                "expanding": false,
                "capped": 0,
                "partial": 0,
                "withheld": 0,
                "stale": 3,
                "dropped_ms": dropped,
            }],
            "resume_below_ms": null,
        }))
        .expect("the server's answer parses");
        let out = render("https://vibe.example", &answer);
        assert!(out.contains("; 1 may be stale"), "{out}");
        assert!(!out.contains("a trace"), "{out}");
    }

    #[test]
    fn include_system_is_standalone_and_travels_only_when_asked() {
        // `#3468`: the hand-written spelling stands alone, so the word after
        // it is the query. Both calls share `search_params`, which is what
        // keeps one channel and every channel asking the same question.
        let options = parse(["--include-system".to_owned(), "gate".to_owned()])
            .expect("parses")
            .expect("no --help");
        assert!(options.include_system);
        assert_eq!(options.query, "gate");
        assert!(
            !parse(["gate".to_owned()])
                .expect("parses")
                .expect("no --help")
                .include_system
        );
        assert_eq!(
            search_params("gate", "50", true),
            [
                ("q", "gate"),
                ("limit", "50"),
                ("tz", "America/New_York"),
                ("include_system", "true"),
            ]
        );
        assert!(
            !search_params("gate", "50", false)
                .iter()
                .any(|(key, _)| *key == "include_system"),
            "absent already means hidden, so the ordinary path sends nothing new"
        );
        assert!(USAGE.contains("--include-system"), "{USAGE}");
    }

    #[test]
    fn a_shown_system_hit_is_marked_in_the_line_and_classed_in_json() {
        // `#3468`: the root here has no thread record, which is exactly the
        // case `Message::system` exists for. `line_for` is shared, so this
        // marks the generated tool subcommands' plain output as well.
        let mut hit = message(
            "M1",
            "C1",
            &crate::system_threads::glossary_definition_title("2026-12-21"),
        );
        let plain = line_for(
            "https://vibe.example",
            &[channel("C1", Some("slack"))],
            &hit,
        );
        assert!(!plain.contains("[system:"), "{plain}");
        hit.system = Some(crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
        });
        let line = line_for(
            "https://vibe.example",
            &[channel("C1", Some("slack"))],
            &hit,
        );
        assert!(
            line.contains("Ada [system: glossary_definitions] ·"),
            "{line}"
        );
        // `--json` prints whole hits, so the class rides the message rather
        // than a field this command rebuilds and could forget.
        let json = serde_json::to_value(&hit).expect("a hit serializes");
        assert_eq!(json["system"]["kind"], "glossary_definitions");
        assert_eq!(json["system"]["source"], "own_record");
        // A server's answer carrying the transcript bucket still reads, and
        // the bucket doesn't come with it.
        let answer: SearchAnswer = serde_json::from_value(serde_json::json!({
            "hits": [json],
            "transcript_hits": [hit],
            "scopes": [],
            "resume_below_ms": null,
        }))
        .expect("an answer with a transcript bucket parses");
        assert_eq!(answer.hits.len(), 1);
        assert!(answer.hits[0].system.is_some());
    }

    #[test]
    fn render_says_what_the_partial_and_withheld_counters_count() {
        // `#3468` review, and the labels were already wrong before it.
        // `partial` counts examined rows held only as a snippet, matched
        // or not, while `withheld` counts matching rows a serve wouldn't
        // hand out for either of its two reasons. The old lines called
        // the first withheld and blamed the second on a thread alone.
        let answer = SearchAnswer {
            hits: Vec::new(),
            scopes: vec![ScopeAnswer {
                channel: channel("C1", Some("slack")),
                state: "searched".to_owned(),
                reason: None,
                searched_back_to_ms: None,
                held_from_ms: None,
                whole: true,
                expanding: false,
                capped: 0,
                partial: 4,
                withheld: 1,
                dropped_ms: None,
            }],
            resume_below_ms: None,
        };
        let out = render("https://vibe.example", &answer);
        assert!(
            out.contains("4 held only as snippets (tested on the snippet)"),
            "{out}"
        );
        assert!(
            out.contains(
                "1 matching withheld (snippet-only, or a reply in a thread in doubt or being erased)"
            ),
            "{out}"
        );
        assert!(!out.contains("snippet-only withheld"), "{out}");
        assert!(!out.contains("withheld (thread in doubt)"), "{out}");
    }

    /// A stub server whose client-config a test writes, recording every
    /// path it was asked for: the smallest thing that can show a check
    /// running before the answer it guards.
    #[derive(Clone)]
    struct Stub {
        config: serde_json::Value,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    async fn stub_answer(
        axum::extract::State(stub): axum::extract::State<Stub>,
        uri: axum::http::Uri,
    ) -> axum::Json<serde_json::Value> {
        stub.requests
            .lock()
            .expect("requests")
            .push(uri.to_string());
        axum::Json(match uri.path() {
            "/api/v1/client-config" => stub.config.clone(),
            "/api/v1/channels" => serde_json::json!({
                "channels": [{"id": "C1", "label": "lead", "writable": false}]
            }),
            "/api/v1/search" => serde_json::json!({
                "hits": [], "scopes": [], "resume_below_ms": null
            }),
            _ => serde_json::json!({}),
        })
    }

    #[tokio::test]
    async fn an_older_server_is_refused_before_the_search_in_both_flag_states() {
        // `#3468` review. Neither this command nor `recap` checked
        // `system_messages_supported`, so a new client against an older
        // server could print infrastructure as ordinary hits. 0.32.0's
        // route declared the flag, but its classifier didn't yet meet
        // the whole claim, so the capability rather than the version is
        // what this refuses on. Hidden is the plainer
        // lie, and shown isn't true either, since the rows arrive
        // unmarked where this command promises a mark.
        let dir = crate::testing::TempDir::new("search-cli-capability");
        let token = dir.path().join("token");
        std::fs::write(&token, "read-token\n").expect("token");
        let start = |config: serde_json::Value| async move {
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("a loopback port");
            let base = format!("http://{}", listener.local_addr().expect("an address"));
            let app = axum::Router::new().fallback(stub_answer).with_state(Stub {
                config,
                requests: std::sync::Arc::clone(&requests),
            });
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.expect("the stub serves");
            });
            (base, requests, task)
        };
        let options = |base: &str, include_system: bool| Options {
            query: "gate".to_owned(),
            server: Some(base.to_owned()),
            base_url: Some(base.to_owned()),
            token_file: Some(token.clone()),
            include_system,
            ..Options::default()
        };

        // Absent is what an older server really sends, since the contract
        // skips the field where it's false; an explicit false stands
        // beside it so neither spelling can slip through.
        for config in [
            serde_json::json!({"version": "0.32.0"}),
            serde_json::json!({"version": "0.32.0", "system_messages_supported": false}),
        ] {
            for include_system in [false, true] {
                let (base, requests, task) = start(config.clone()).await;
                let error = run(options(&base, include_system))
                    .await
                    .expect_err("an older server answered")
                    .to_string();
                assert!(error.contains("system_messages_supported"), "{error}");
                assert!(error.contains("version 0.32.0"), "{error}");
                assert!(error.contains("search-server"), "{error}");
                assert!(
                    error.contains(if include_system {
                        "unmarked"
                    } else {
                        "ordinary hits"
                    }),
                    "{error}"
                );
                // Before the search, not after it: client-config is the
                // only thing this server was ever asked for.
                assert_eq!(
                    requests.lock().expect("requests").as_slice(),
                    ["/api/v1/client-config"],
                    "{config} include_system={include_system}"
                );
                task.abort();
            }
        }

        // A server that reports it answers in both states, which is what
        // makes the refusals above a version gap rather than a command
        // that stopped working.
        for include_system in [false, true] {
            let (base, requests, task) = start(serde_json::json!({
                "version": "0.33.0", "system_messages_supported": true
            }))
            .await;
            let answer = run(options(&base, include_system))
                .await
                .expect("a current server answers");
            assert!(
                answer.contains("No hits in the window searched."),
                "{answer}"
            );
            let requests = requests.lock().expect("requests").clone();
            assert_eq!(requests[0], "/api/v1/client-config", "{requests:?}");
            let search = requests
                .iter()
                .find(|path| path.starts_with("/api/v1/search?"))
                .expect("the search ran");
            assert_eq!(
                search.contains("include_system=true"),
                include_system,
                "{search}"
            );
            task.abort();
        }
    }
}
