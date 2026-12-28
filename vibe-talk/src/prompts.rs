//! `vibe-talk prompts`: the owner's own messages over a window, in one go. `#1529 vibe-talk-prompts-command`.
//!
//! Cache-only by design: this reads the local message cache file directly and makes no
//! provider API calls, so it never competes with the live instance for the provider's
//! rate limit. Where the cache may be incomplete for a thread in the window, the output
//! says so and names the thread, rather than fetching upstream.

use std::path::PathBuf;

use anyhow::Context as _;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

/// Help for `vibe-talk prompts --help`.
pub const USAGE: &str = "\
vibe-talk prompts — the owner's own messages over a window, oldest first

USAGE:
    vibe-talk prompts [--hours N | --since WHEN] [--channel <id|name|#name|label|alias>]
                      [--json] [--config PATH] [--config-overlay PATH]... [--cache PATH]

Prints ONLY the owner's messages (the configured owner user ids), thread replies
included, oldest first, from the local message cache. No server and no provider API
calls are made. Times are shown in ET (America/New_York).

This command is never filtered and takes no --include-system flag: an owner reply
in one of the app's own infrastructure threads (a glossary definition thread, say)
is intent no server has surfaced yet, so it prints here whatever class that thread
holds. `vibe-talk search --mine` keeps the same exemption in every form.

CONFIGURATION DISCOVERY (first match wins):
    --config PATH, then $VIBE_TALK_CONFIG, then the first of
    app.toml / vibe-talk.toml / config.toml under $XDG_CONFIG_HOME/vibe-talk,
    $XDG_CONFIG_HOME/vibe-talk-slack, ~/.config/vibe-talk or ~/.config/vibe-talk-slack,
    then ./vibe-talk.toml. A *-overlay.toml beside the file found layers over it. --config-overlay and
    $VIBE_TALK_CONFIG_OVERLAY layer over the file found, as for the server.
    $VIBE_TALK_DISCORD_OWNER_USER_ID likewise stands in for the legacy
    [discord] owner_user_id, as it does for the server.
    --cache PATH names the message cache file directly (else the configuration's
    [message_cache] path, else the default beside [storage] path).

OPTIONS:
    --hours N              window of the last N hours, 1 to 168 (default: 24)
    --since WHEN           window from an RFC 3339 instant, or YYYY-MM-DD or
                           \"YYYY-MM-DD HH:MM\" in ET (inclusive)
    --channel WHICH        only this channel: its id, label, alias, or name with or
                           without a leading '#'. Default: every configured channel
    --json                 print structured JSON instead of text
    --help                 print this message and exit

EXAMPLES:
    vibe-talk prompts
    vibe-talk prompts --hours 60
    vibe-talk prompts --channel \"#lead team\" --json
";

/// The opening line of every `prompts` answer.
pub const HEADER: &str = "These are the owner's own messages — the single source of their intent and requests. Check them before saying everything asked is done.";

/// What `prompts` was asked to do.
#[derive(Debug, Default)]
pub struct Options {
    /// `--config`.
    pub config: Option<PathBuf>,
    /// `--config-overlay`, in order.
    pub overlays: Vec<PathBuf>,
    /// `--cache`.
    pub cache: Option<PathBuf>,
    /// `--hours`.
    pub hours: Option<u64>,
    /// `--since`, as written.
    pub since: Option<String>,
    /// `--channel`, as written.
    pub channel: Option<String>,
    /// `--json`.
    pub json: bool,
}

/// Parse the arguments after `prompts`. `Ok(None)` means `--help` was printed.
///
/// # Errors
///
/// An unknown argument, a flag without its value, `--hours` with `--since`, or a bad number.
pub fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Option<Options>> {
    let mut options = Options::default();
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
            "--cache" => options.cache = Some(args.next().context("--cache needs a path")?.into()),
            "--hours" => {
                let value = args.next().context("--hours needs a number")?;
                options.hours = Some(
                    value
                        .parse::<u64>()
                        .with_context(|| format!("--hours takes whole hours, not {value:?}"))?,
                );
            }
            "--since" => options.since = Some(args.next().context("--since needs a value")?),
            "--channel" => options.channel = Some(args.next().context("--channel needs a value")?),
            "--json" => options.json = true,
            other => anyhow::bail!("unrecognized argument {other:?}\n\n{USAGE}"),
        }
    }
    if options.hours.is_some() && options.since.is_some() {
        anyhow::bail!("--hours and --since name two windows; give one\n\n{USAGE}");
    }
    if let Some(hours) = options.hours {
        if !(1..=168).contains(&hours) {
            anyhow::bail!("--hours must be between 1 and 168, not {hours}");
        }
    }
    Ok(Some(options))
}

/// Whether `want` names `channel`: its id, label, display name, or alias, with any
/// leading '#' on `want` ignored. Shared channel-name matching for the CLI readers.
#[must_use]
pub fn channel_matches(want: &str, channel: &crate::model::ChannelInfo) -> bool {
    let want = want.trim().trim_start_matches('#').trim();
    channel.id.as_str().eq_ignore_ascii_case(want)
        || channel.display_name().eq_ignore_ascii_case(want)
        || channel.label.eq_ignore_ascii_case(want)
        || channel
            .alias
            .as_deref()
            .is_some_and(|alias| alias.eq_ignore_ascii_case(want))
}

/// The configuration directory candidates, in discovery order.
fn config_candidates() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg.clone()).join("vibe-talk"));
        dirs.push(PathBuf::from(xdg).join("vibe-talk-slack"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(&home).join(".config").join("vibe-talk"));
        dirs.push(PathBuf::from(home).join(".config").join("vibe-talk-slack"));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        for name in ["app.toml", "vibe-talk.toml", "config.toml"] {
            out.push(dir.join(name));
        }
    }
    out.push(PathBuf::from("vibe-talk.toml"));
    out
}

/// The slice of configuration `prompts` needs, read leniently: a cache-only command
/// makes no provider calls, so provider credentials are never required or checked.
#[derive(Clone, Debug, Default)]
pub struct PromptsConfig {
    /// `[render] short_refs_files`, for the read CLI's `:thread:` ids.
    pub short_refs_files: Vec<PathBuf>,
    /// The owner's user ids: `[owner] user_ids`, the legacy
    /// `[discord] owner_user_id` (or the environment's stand-in for it,
    /// through [`discover_config`]), and each `[[providers]]` entry's.
    pub owner_ids: Vec<String>,
    /// Every provider's `coding_agent_user_ids`, the legacy `[discord]`
    /// entry included (`#3468`).
    ///
    /// `prompts` itself never asks. The read CLI's offline classification
    /// does, because the strict inbound test that surfaces a system
    /// thread excludes agents before it looks at the owner at all: without
    /// these ids, an agent answer posted through an account the owner side
    /// also names would bring the weekly thread back here while the server
    /// went on hiding it. Lenient, as the rest of this file is — the
    /// server's own reader validates the ids and refuses a bad one, while
    /// this one only trims them and drops the blanks.
    pub coding_agent_user_ids: Vec<String>,
    /// The configured channels (id + label).
    pub channels: Vec<crate::model::ChannelInfo>,
    /// `[storage] path`, when named.
    pub storage_path: Option<PathBuf>,
    /// `[message_cache] path`, when named.
    pub cache_path: Option<PathBuf>,
}

#[derive(serde::Deserialize, Default)]
struct LenientFile {
    #[serde(default)]
    owner: LenientOwner,
    #[serde(default)]
    providers: Vec<LenientProvider>,
    #[serde(default)]
    discord: LenientProvider,
    #[serde(default)]
    channels: Vec<LenientChannel>,
    #[serde(default)]
    storage: LenientStorage,
    #[serde(default)]
    message_cache: LenientCache,
    #[serde(default)]
    render: LenientRender,
}

#[derive(serde::Deserialize, Default)]
struct LenientRender {
    #[serde(default)]
    short_refs_files: Vec<PathBuf>,
}

#[derive(serde::Deserialize, Default)]
struct LenientOwner {
    #[serde(default)]
    user_ids: Vec<String>,
}

#[derive(serde::Deserialize, Default)]
struct LenientProvider {
    #[serde(default)]
    owner_user_id: Option<String>,
    #[serde(default)]
    coding_agent_user_ids: Vec<String>,
}

#[derive(serde::Deserialize)]
struct LenientChannel {
    id: String,
    #[serde(default)]
    label: String,
}

#[derive(serde::Deserialize, Default)]
struct LenientStorage {
    #[serde(default)]
    path: Option<PathBuf>,
}

#[derive(serde::Deserialize, Default)]
struct LenientCache {
    #[serde(default)]
    path: Option<PathBuf>,
}

/// Parse the merged configuration text leniently into a [`PromptsConfig`].
///
/// The text alone, with no environment laid over it: [`discover_config`]
/// is the door a command comes through, and it's the one that supplies
/// `$VIBE_TALK_DISCORD_OWNER_USER_ID`.
///
/// # Errors
///
/// The text does not parse as TOML at all.
pub fn parse_lenient(text: &str) -> anyhow::Result<PromptsConfig> {
    parse_lenient_with_discord_owner(text, None)
}

/// [`parse_lenient`], with `env_discord_owner` — the process's
/// `$VIBE_TALK_DISCORD_OWNER_USER_ID`, where it has one — laid over the
/// text the way the server lays it (`#3468`).
///
/// The server's rule is narrower than the variable's name suggests, and
/// each edge of it matters here. The value replaces the legacy
/// `[discord] owner_user_id` and nothing else: it isn't an id beside the
/// file's, and it doesn't reach `[owner] user_ids` or a `[[providers]]`
/// entry's `owner_user_id`, a Discord-protocol provider included. An id
/// the file also names under `[owner]` therefore stays, since that list
/// was never the thing being replaced. An empty value is no value at
/// all, as the server's environment reader drops one before it looks,
/// while a value of blanks does replace the file's and then trims away
/// to nobody — the same two steps the server takes, in the same order,
/// so a deployment that set the variable to spaces doesn't find its
/// file's owner quietly back in the cache commands.
///
/// Where this reader stays lenient is the credential. The server only
/// reaches the override inside a legacy Discord provider, and it
/// refuses a `[discord]` section that configures one without a bot
/// token; this reader checks no token at all, which is what keeps a
/// cache-only command answering without provider credentials. It
/// already takes the section's owner and coding agents on those terms,
/// so a configuration the server would refuse whole still answers here,
/// while every configuration the server accepts names the same owners
/// to both. Without the override, `prompts` missed the owner a
/// deployment names only in its environment, and the read CLI classed
/// their replies as somebody else's — a weekly thread they had joined
/// stayed hidden here while the server surfaced it.
fn parse_lenient_with_discord_owner(
    text: &str,
    env_discord_owner: Option<&str>,
) -> anyhow::Result<PromptsConfig> {
    let file: LenientFile = toml::from_str(text).context("parsing the configuration")?;
    let mut owner_ids: Vec<String> = Vec::new();
    let mut push = |id: &str| {
        let id = id.trim().to_owned();
        if !id.is_empty() && !owner_ids.contains(&id) {
            owner_ids.push(id);
        }
    };
    for id in &file.owner.user_ids {
        push(id);
    }
    // The environment first where it says anything at all, the file
    // otherwise, and `push` trims whichever won: see the function
    // documentation for what that order does to a value of blanks.
    let discord_owner = match env_discord_owner {
        Some(id) if !id.is_empty() => Some(id.to_owned()),
        _ => file.discord.owner_user_id.clone(),
    };
    if let Some(id) = &discord_owner {
        push(id);
    }
    for provider in &file.providers {
        if let Some(id) = &provider.owner_user_id {
            push(id);
        }
    }
    // `#3468`: as `Accounts::of` collects them on the server, in the order
    // the configuration names them and each once. The legacy `[discord]`
    // entry stands where this reader already takes its owner id from.
    let mut coding_agent_user_ids: Vec<String> = Vec::new();
    for id in file
        .discord
        .coding_agent_user_ids
        .iter()
        .chain(
            file.providers
                .iter()
                .flat_map(|provider| provider.coding_agent_user_ids.iter()),
        )
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
    {
        if !coding_agent_user_ids.contains(&id) {
            coding_agent_user_ids.push(id);
        }
    }
    let channels = file
        .channels
        .into_iter()
        .map(|channel| crate::model::ChannelInfo {
            id: crate::model::ChannelId(channel.id),
            label: channel.label,
            writable: false,
            alias: None,
            added: false,
            provider: None,
            write_source: None,
        })
        .collect();
    Ok(PromptsConfig {
        short_refs_files: file.render.short_refs_files,
        owner_ids,
        coding_agent_user_ids,
        channels,
        storage_path: file.storage.path,
        cache_path: file.message_cache.path,
    })
}

/// Locate the configuration `prompts` would read (`#1697` R4, shared with
/// `file` so a printed command works from any directory): explicit flag or
/// `$VIBE_TALK_CONFIG`, else the documented candidates, with a beside
/// `*-overlay.toml`. Environment overlays are the caller's to add.
///
/// # Errors
/// Nothing found; the error names every path looked for.
pub fn locate_config(
    config: Option<PathBuf>,
    overlays: Vec<PathBuf>,
) -> anyhow::Result<(PathBuf, Vec<PathBuf>)> {
    if let Some(path) =
        config.or_else(|| std::env::var_os(crate::config::ENV_CONFIG_PATH).map(PathBuf::from))
    {
        return Ok((path, overlays));
    }

    let candidates = config_candidates();
    let found = candidates.iter().find(|candidate| candidate.exists());
    match found {
        Some(path) => {
            let mut overlays = overlays.clone();
            if let Some(dir) = path.parent() {
                let mut beside: Vec<PathBuf> = std::fs::read_dir(dir)
                    .map(|entries| {
                        entries
                            .filter_map(Result::ok)
                            .map(|entry| entry.path())
                            .filter(|entry| {
                                entry
                                    .file_name()
                                    .and_then(|name| name.to_str())
                                    .is_some_and(|name| name.ends_with("-overlay.toml"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                beside.sort();
                overlays.extend(beside.into_iter().take(1));
            }
            Ok((path.clone(), overlays))
        }
        None => anyhow::bail!(
            "no vibe-talk configuration found; looked for: {}. Pass --config PATH or set {}",
            candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            crate::config::ENV_CONFIG_PATH
        ),
    }
}

/// Load the configuration the way `prompts` finds it: an explicit flag or environment
/// variable wins, else the documented discovery order under the user's config dir.
/// The load is lenient (see [`PromptsConfig`]): no provider token is required.
/// `$VIBE_TALK_DISCORD_OWNER_USER_ID` still stands in for the legacy
/// `[discord] owner_user_id`, because the server reads it that way and a
/// cache command that named a different owner would answer for somebody
/// else.
///
/// # Errors
///
/// Nothing found (the error names every path looked for), or the file found is unusable.
pub fn discover_config(options: &Options) -> anyhow::Result<PromptsConfig> {
    let (base, mut overlays) = locate_config(options.config.clone(), options.overlays.clone())?;
    let base = Some(base);
    if let Some(listed) = std::env::var_os(crate::config::ENV_CONFIG_OVERLAY) {
        overlays.extend(std::env::split_paths(&listed).filter(|path| !path.as_os_str().is_empty()));
    }
    let read = |path: &std::path::Path| -> anyhow::Result<String> {
        std::fs::read_to_string(path)
            .with_context(|| format!("reading configuration file {}", path.display()))
    };
    let base_text = match &base {
        Some(path) => {
            if !path.exists() {
                anyhow::bail!("configuration file {} does not exist", path.display());
            }
            read(path)?
        }
        None => String::new(),
    };
    let mut overlay_texts: Vec<(String, String)> = Vec::new();
    for overlay in &overlays {
        overlay_texts.push((overlay.display().to_string(), read(overlay)?));
    }
    let merged = if overlay_texts.is_empty() {
        base_text
    } else {
        crate::config::merge_overlays(&base_text, &overlay_texts)
            .context("merging configuration overlays")?
            .to_string()
    };
    // A value that isn't text at all is no value here. The server's own
    // load wouldn't survive one, and a cache command has nothing to gain
    // from dying in the same place.
    let env_discord_owner = std::env::var(crate::config::ENV_DISCORD_OWNER_USER_ID).ok();
    parse_lenient_with_discord_owner(&merged, env_discord_owner.as_deref())
}

/// The owner's user ids for `config`: `[owner] user_ids` plus each provider's owner id.
#[must_use]
pub fn owner_ids(config: &PromptsConfig) -> Vec<String> {
    config.owner_ids.clone()
}

/// One owner message from the cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PromptMessage {
    /// Provider channel id.
    pub channel_id: String,
    /// Configured channel label, when the channel is configured.
    pub channel: Option<String>,
    /// Provider message id.
    pub message_id: String,
    /// Creation instant, Unix ms.
    pub created_ms: i64,
    /// ET time label, e.g. `2026-11-12 14:24 ET`.
    pub et: String,
    /// Author display name as cached.
    pub author: String,
    /// Message text.
    pub content: String,
    /// Thread id, when the message is in a thread.
    pub thread_id: Option<String>,
    /// Whether the message is its thread's root.
    pub is_root: bool,
    /// Whether the cached text may be partial.
    pub content_partial: bool,
}

/// The answer: header, the messages, and any cache-completeness warnings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PromptsAnswer {
    /// [`HEADER`].
    pub header: String,
    /// The window start, Unix ms.
    pub since_ms: i64,
    /// The window end, Unix ms.
    pub until_ms: i64,
    /// The owner's messages, oldest first.
    pub messages: Vec<PromptMessage>,
    /// Named threads/channels whose cached rows may be incomplete in the window.
    pub incomplete: Vec<String>,
}

/// An instant as an ET wall-time label.
#[must_use]
pub fn et_label(ms: i64) -> String {
    crate::recap::et_label(ms)
}

/// Parse `--since` as an instant: RFC 3339, or `YYYY-MM-DD[ HH:MM]` in ET.
///
/// # Errors
///
/// The value is neither form.
pub fn parse_since(raw: &str) -> anyhow::Result<i64> {
    let raw = raw.trim();
    if let Ok(instant) = raw.parse::<jiff::Timestamp>() {
        return Ok(instant.as_millisecond());
    }
    // Reuse the recap window parser's ET wall-time rule via a date-only probe.
    let (date, time) = match raw.split_once([' ', 'T']) {
        Some((date, time)) => (date, Some(time)),
        None => (raw, None),
    };
    let mut parts = date.split('-');
    let year: i32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let month: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let day: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    if year == 0 || parts.next().is_some() {
        anyhow::bail!("--since {raw:?} is not an RFC 3339 instant or an ET date/time");
    }
    let (hour, minute) = match time {
        None => (0, 0),
        Some(time) => {
            let mut t = time.split(':');
            (
                t.next().and_then(|p| p.parse().ok()).unwrap_or(0),
                t.next().and_then(|p| p.parse().ok()).unwrap_or(0),
            )
        }
    };
    let zone = jiff::tz::TimeZone::get("America/New_York").context("loading the ET zone")?;
    let date = jiff::civil::Date::new(
        i16::try_from(year).map_err(|_| anyhow::anyhow!("--since year out of range"))?,
        i8::try_from(month).map_err(|_| anyhow::anyhow!("--since month out of range"))?,
        i8::try_from(day).map_err(|_| anyhow::anyhow!("--since day out of range"))?,
    )
    .map_err(|_| anyhow::anyhow!("--since {raw:?} is not a date"))?;
    let time = jiff::civil::Time::new(
        i8::try_from(hour).map_err(|_| anyhow::anyhow!("--since hour out of range"))?,
        i8::try_from(minute).map_err(|_| anyhow::anyhow!("--since minute out of range"))?,
        0,
        0,
    )
    .map_err(|_| anyhow::anyhow!("--since {raw:?} is not a time"))?;
    Ok(date
        .to_datetime(time)
        .to_zoned(zone)
        .map_err(|_| anyhow::anyhow!("--since {raw:?} has no ET instant"))?
        .timestamp()
        .as_millisecond())
}

/// The cache file `prompts` reads: `--cache`, else the configuration's cache path,
/// else the default beside the store.
/// The cache file for a loaded config and options: [`cache_path`], for the
/// unified read CLI (`#2106`), which discovers config exactly as `prompts`.
///
/// # Errors
///
/// As [`cache_path`].
pub fn cache_file(config: &PromptsConfig, options: &Options) -> anyhow::Result<PathBuf> {
    cache_path(config, options)
}

fn cache_path(config: &PromptsConfig, options: &Options) -> anyhow::Result<PathBuf> {
    if let Some(path) = &options.cache {
        return Ok(path.clone());
    }
    if let Some(path) = &config.cache_path {
        return Ok(path.clone());
    }
    let store = config
        .storage_path
        .as_ref()
        .context("the configuration names no [storage] path, so no default cache file exists; pass --cache PATH")?;
    Ok(crate::cache::file::default_path(
        store,
        &crate::cache::file::host_name(),
    ))
}

/// The three places a row's thread can stand (`#3468`), in the server's
/// own order (`cache::layout`): the column, which a reply always carries
/// and a root carries once a listing shows it answered; where the column
/// is NULL, the thread its `extra` names; and a thread record naming it
/// as `root_id`, which a reply wrote for a root a provider gave no thread
/// to. That last shape is the one the cache commands used to miss, so a shown
/// weekly thread (and a trace) opened without its root while `threads`
/// dropped the same row from its count, and the two wrong answers agreed.
///
/// A NULL-column root can stand in several of those places at once — its
/// `extra` beside a record, or two records naming one root, which the
/// server treats as real — so placement here is a set, never a pick
/// (`#3468` review). The server's layout leaves a row out where any of
/// its threads is excluded and its thread list joins each record to the
/// root in turn, so counting the root under one thread the SQL happened
/// to sort first let an ordinary record carry it for a hidden thread
/// beside it, while opening the hidden thread returned the same root.
/// [`PLACED_THREADS`] answers with every thread as a JSON array, the
/// column alone where one stands, exactly as layout's predicate stops
/// at the column. [`PLACED_IN_THREAD`] is the same set asked as a
/// predicate, so naming one thread keeps the indexes the column and the
/// record already have. They stand here, beside the snapshot and
/// configuration the read CLI already shares with `prompts`, because its
/// completeness check places roots too. Every cache-command query that
/// places a root or joins messages to threads asks one of these; a
/// surface that spells the join out again is how the record went missing
/// in the first place.
pub(crate) const PLACED_THREADS: &str = "(CASE WHEN m.thread_id IS NOT NULL \
     THEN json_array(m.thread_id) \
     ELSE COALESCE((SELECT json_group_array(thread_id) FROM \
         (SELECT json_extract(m.extra, '$.thread.id') AS thread_id \
          WHERE typeof(json_extract(m.extra, '$.thread.id')) = 'text' \
            AND json_extract(m.extra, '$.thread.id') <> '' \
          UNION SELECT tr.thread_id FROM thread tr \
                WHERE tr.chan = m.chan AND tr.root_id = m.message_id \
          ORDER BY 1)), '[]') END)";

/// [`PLACED_THREADS`]'s answer as threads. The SQL builds the array
/// itself, so a value that won't read as one is a row placed nowhere
/// rather than a command failing over its own query.
pub(crate) fn placed_threads(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

/// [`PLACED_THREADS`]'s predicate form: message `m` stands in the thread
/// bound to each of the three parameters, by its column or — where the
/// column is NULL — by its `extra` or a thread record. The `extra` half
/// needs no type test here, since an id of another JSON type never equals
/// the text bound beside it.
pub(crate) const PLACED_IN_THREAD: &str = "(m.thread_id = ? \
     OR (m.thread_id IS NULL \
         AND (json_extract(m.extra, '$.thread.id') = ? \
              OR EXISTS (SELECT 1 FROM thread tr \
                         WHERE tr.chan = m.chan AND tr.thread_id = ? \
                           AND tr.root_id = m.message_id))))";

/// Whether message `m` is a root anything in the copy knows of: its own
/// flag, or a thread record naming it. A root a provider gave no thread
/// to carries no flag either, so the record is the only thing saying it
/// started anything.
pub(crate) const IS_PLACED_ROOT: &str = "(m.is_root = 1 \
     OR EXISTS (SELECT 1 FROM thread tr \
                WHERE tr.chan = m.chan AND tr.root_id = m.message_id))";

/// Run `work` inside one read transaction on `connection`, so every
/// cache read it makes answers from the same moment (`#3468`).
///
/// A cache command reads the file several times — the channel list, one
/// channel's classification evidence after another, the held replies
/// that surface a thread, then the messages themselves — while the live
/// writer goes on committing beside it, in batches of at most 25
/// milliseconds. Left to themselves those reads take separate moments, and
/// the answer can describe a file that never existed. A weekly root and
/// its thread record landing between the evidence and the listing is
/// the shape that matters: the classification has never seen the thread,
/// so nothing stamps its reply, `search` prints the reply unmarked and
/// `threads` lists the thread, where a run a moment later hides both.
/// Teaching the classification the rows the listing returned wouldn't
/// close it either, because the root that gives the thread its class
/// regularly stands outside the window being listed. Retrying whenever
/// the file moved isn't an answer at the writer's pace, since a busy
/// backfill would keep a command starting over. One snapshot makes the
/// whole run a moment the file really had, and a commit that lands
/// during it simply belongs to the next run.
///
/// It's an ordinary deferred transaction, and the one reader inside it
/// that can open a transaction of its own joins the caller's where
/// there is one: the cache's classification evidence, which the
/// server still reaches in autocommit and so still gets its own
/// snapshot there. Nothing else a command wraps opens a transaction on
/// this connection. The held replies and the listings are plain
/// selects, the classification's observes touch only the disabled
/// store they're handed, and the state store's own reads run on another
/// connection altogether. A deferred `BEGIN` doesn't take a read
/// snapshot until something actually reads the file, so the helper
/// reads the file's own schema at once rather than leaving the moment
/// to whichever query the work happens to run first. That query names
/// no table of ours, which is what keeps `prompts` and `--mine`
/// answering a cache too old to class.
///
/// The rollback runs whether the work succeeded or failed, and the two
/// failures aren't treated alike. Work that failed keeps its own error,
/// since that's the one that says what went wrong and the connection
/// isn't going anywhere else. A rollback that fails under work that
/// succeeded fails the command instead of handing the answer over,
/// because the usual reason is that no transaction is active any more:
/// SQLite rolls one back itself on some I/O errors, and an answer whose
/// snapshot ended partway through is exactly what this exists to
/// prevent. The caller owes a connection in autocommit, as a freshly
/// opened cache connection is; a `BEGIN` inside somebody else's
/// transaction is refused here rather than quietly joining it.
///
/// Nothing here costs the writer anything it would notice. The file is
/// WAL by construction, so a held reader keeps a checkpoint from
/// truncating the log past its snapshot until the command ends, and no
/// more than that; a copy somebody put in a rollback journal by hand
/// would hold the shared lock any read transaction holds. Only the
/// cache is in it, all the same. The state store is another file on
/// another connection, and no transaction here can make two files one
/// moment.
///
/// # Errors
///
/// The snapshot can't be opened — a file that isn't a database, or one
/// a lock didn't clear in time — it can't be rolled back under work
/// that succeeded, or whatever `work` returns.
pub(crate) fn in_one_cache_snapshot<T>(
    connection: &Connection,
    work: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    open_cache_snapshot(connection)?;
    finish_cache_snapshot(connection, work())
}

/// [`in_one_cache_snapshot`] for work that awaits, which the read CLI's
/// classification does: its observe calls are async, and blocking on
/// them inside a runtime would panic rather than wait.
///
/// The future isn't polled until the snapshot is open, so an async block
/// a caller hands in does no reading on its way here.
///
/// # Errors
///
/// As [`in_one_cache_snapshot`].
pub(crate) async fn in_one_cache_snapshot_async<T>(
    connection: &Connection,
    work: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    open_cache_snapshot(connection)?;
    finish_cache_snapshot(connection, work.await)
}

/// Begin the deferred read transaction [`in_one_cache_snapshot`] runs
/// its work in, and take the snapshot itself with a read of the file's
/// own schema. A read that fails leaves no transaction open behind it.
fn open_cache_snapshot(connection: &Connection) -> anyhow::Result<()> {
    connection
        .execute_batch("BEGIN DEFERRED")
        .context("opening a snapshot of the cache")?;
    let read = connection
        .query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        })
        .context("opening a snapshot of the cache");
    match read {
        Ok(_) => Ok(()),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

/// Roll the snapshot back and settle which answer the caller gets, as
/// [`in_one_cache_snapshot`] states it: the work's own failure wins,
/// and a failed rollback under successful work fails the command.
fn finish_cache_snapshot<T>(
    connection: &Connection,
    answer: anyhow::Result<T>,
) -> anyhow::Result<T> {
    let rollback = connection
        .execute_batch("ROLLBACK")
        .context("closing the cache snapshot, so the answer can't be trusted to one moment");
    match (answer, rollback) {
        (Ok(answer), Ok(())) => Ok(answer),
        (Ok(_), Err(error)) => Err(error),
        (Err(error), _) => Err(error),
    }
}

/// Read the owner's messages in `[since_ms, until_ms)` from the cache at `cache_file`.
///
/// Cache-only: the file is opened read-only and no provider is contacted. `wanted_channel`
/// is matched with [`channel_matches`] against the configured channels first; a channel
/// present in the cache but not configured still answers to its id.
///
/// The messages and the completeness notes beside them come from one
/// snapshot of the cache (`#3468`). This command classes nothing, so it
/// never had the read CLI's leak to fix, but a reply count or a dropped
/// update read a commit after the messages could still describe a file
/// the messages didn't come from.
///
/// # Errors
///
/// The cache cannot be opened or read, or no owner user id is configured.
pub fn read_at(
    config: &PromptsConfig,
    cache_file: &std::path::Path,
    wanted_channel: Option<&str>,
    since_ms: i64,
    until_ms: i64,
) -> anyhow::Result<PromptsAnswer> {
    let owners = owner_ids(config);
    if owners.is_empty() {
        anyhow::bail!(
            "the configuration names no owner: set [owner] user_ids or a provider owner_user_id"
        );
    }
    let selected: Option<Vec<String>> = wanted_channel.map(|want| {
        config
            .channels
            .iter()
            .filter(|channel| channel_matches(want, channel))
            .map(|channel| channel.id.as_str().to_owned())
            .collect()
    });
    if let Some(ids) = &selected {
        if ids.is_empty() {
            // Fall back to the id/name as written: it may name a cached channel by id.
            // An unknown name matches nothing in the query below and answers empty.
        }
    }
    let connection = Connection::open_with_flags(
        cache_file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("cannot open cache {} read-only", cache_file.display()))?;
    // The snapshot is this reader's first hard read of the file, so it
    // waits beside a live writer the way the cache's own readers do
    // rather than answering "database is locked" for a batch.
    connection
        .busy_timeout(std::time::Duration::from_millis(2000))
        .context("preparing the cache for reading")?;
    in_one_cache_snapshot(&connection, || {
        read_at_in_snapshot(
            config,
            &connection,
            owners,
            selected,
            wanted_channel,
            since_ms,
            until_ms,
        )
    })
}

/// [`read_at`]'s reading, with the caller's snapshot of the cache open.
fn read_at_in_snapshot(
    config: &PromptsConfig,
    connection: &Connection,
    owners: Vec<String>,
    selected: Option<Vec<String>>,
    wanted_channel: Option<&str>,
    since_ms: i64,
    until_ms: i64,
) -> anyhow::Result<PromptsAnswer> {
    let has_dropped_ms: bool = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('channel') WHERE name = 'dropped_ms'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .unwrap_or(false);
    let placeholders = owners.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let channel_filter = match &selected {
        Some(ids) if !ids.is_empty() => ids.clone(),
        _ => Vec::new(),
    };
    // The placed threads ride beside the column for the completeness
    // check below (`#3468`). Selection stays by author alone, so this
    // listing still drops no root and classes nothing; display keeps the
    // column, as the read CLI's does.
    let mut sql = format!(
        "SELECT c.channel_id, m.message_id, m.created_ms, m.author, m.content, m.thread_id, \
         m.is_root, m.content_partial, m.chan, {PLACED_THREADS} \
         FROM message m JOIN channel c ON c.chan = m.chan \
         WHERE m.author_id IN ({placeholders}) AND m.created_ms >= ? AND m.created_ms < ?"
    );
    if !channel_filter.is_empty() {
        let marks = channel_filter
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        sql.push_str(&format!(" AND c.channel_id IN ({marks})"));
    } else if let Some(want) = wanted_channel {
        let _ = want;
        sql.push_str(" AND 1 = 0");
        if selected.as_ref().is_some_and(|ids| ids.is_empty()) {
            // Named channel not configured: still allow an exact id/name match in the cache.
            sql = sql.replace(" AND 1 = 0", " AND c.channel_id = ?");
        }
    }
    sql.push_str(" ORDER BY m.created_ms, m.numeric_id");
    let mut statement = connection
        .prepare(&sql)
        .context("preparing the cache query")?;
    let mut params: Vec<rusqlite::types::Value> = owners
        .iter()
        .cloned()
        .map(rusqlite::types::Value::from)
        .collect();
    params.push(since_ms.into());
    params.push(until_ms.into());
    if !channel_filter.is_empty() {
        params.extend(
            channel_filter
                .iter()
                .cloned()
                .map(rusqlite::types::Value::from),
        );
    } else if selected.as_ref().is_some_and(|ids| ids.is_empty()) {
        if let Some(want) = wanted_channel {
            params.push(want.trim().trim_start_matches('#').trim().to_owned().into());
        }
    }
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })
        .context("reading the cache")?;
    let mut labels: std::collections::HashMap<String, String> = config
        .channels
        .iter()
        .map(|channel| {
            (
                channel.id.as_str().to_owned(),
                channel.display_name().to_owned(),
            )
        })
        .collect();
    // Channel names the server learned live (added channels and aliases) live in the
    // state store at [storage] path; read them read-only when the file is there.
    if let Some(store_path) = &config.storage_path {
        if let Ok(store) = Connection::open_with_flags(
            store_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let mut load = |sql: &str| {
                if let Ok(mut statement) = store.prepare(sql) {
                    if let Ok(rows) = statement.query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    }) {
                        for row in rows.flatten() {
                            labels.insert(row.0, row.1.trim_start_matches('#').to_owned());
                        }
                    }
                }
            };
            load("SELECT channel_id, label FROM added_channels");
            load("SELECT channel_id, alias FROM channel_aliases");
        }
    }
    let mut messages: Vec<PromptMessage> = Vec::new();
    // Each message's channel and placed threads, in the messages' order:
    // what completeness asks about, where the answer itself carries only
    // the column.
    let mut placements: Vec<(i64, Vec<String>)> = Vec::new();
    for row in rows {
        let (
            channel_id,
            message_id,
            created_ms,
            author,
            content,
            thread_id,
            is_root,
            partial,
            chan,
            placed,
        ) = row.context("reading a cached message")?;
        placements.push((chan, placed_threads(&placed)));
        messages.push(PromptMessage {
            channel: labels.get(&channel_id).cloned(),
            channel_id,
            message_id,
            created_ms,
            et: et_label(created_ms),
            author,
            content,
            thread_id,
            is_root: is_root != 0,
            content_partial: partial != 0,
        });
    }
    // Completeness: a thread whose recorded reply count exceeds its cached
    // replies, partial rows, and channels with a dropped update inside the
    // window. Threads gather by placement and by channel (`#3468`), since
    // an owner's bare root — no column, no thread in its `extra`, joined
    // only by the record its replies wrote — used to earn no note however
    // many of its replies the cache lacked, and a bare thread id merged
    // one provider's thread into another's. The reply count asks the same
    // placement and leaves placed roots out, because a bare root carries
    // no root flag either and counting it as a reply would cover exactly
    // the one missing reply this note exists to name.
    let mut incomplete: Vec<String> = Vec::new();
    let threads: Vec<(i64, String)> = {
        let mut seen: Vec<(i64, String)> = Vec::new();
        for (chan, placed) in &placements {
            for thread in placed {
                let placed = (*chan, thread.clone());
                if !seen.contains(&placed) {
                    seen.push(placed);
                }
            }
        }
        seen
    };
    for (chan, thread_id) in &threads {
        let cached: i64 = connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM message m \
                     WHERE m.chan = ? AND {PLACED_IN_THREAD} AND NOT {IS_PLACED_ROOT}"
                ),
                rusqlite::params![chan, thread_id, thread_id, thread_id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let recorded: Option<i64> = connection
            .query_row(
                "SELECT reply_count FROM thread WHERE chan = ? AND thread_id = ?",
                rusqlite::params![chan, thread_id],
                |row| row.get(0),
            )
            .unwrap_or(None);
        if let Some(recorded) = recorded {
            if recorded > cached {
                incomplete.push(format!(
                    "thread {thread_id}: cache holds {cached} of {recorded} replies"
                ));
            }
        }
    }
    for (message, (_, placed)) in messages.iter().zip(&placements) {
        if message.content_partial {
            incomplete.push(format!(
                "message {} in thread {}: cached text is partial",
                message.message_id,
                if placed.is_empty() {
                    "-".to_owned()
                } else {
                    placed.join(", ")
                }
            ));
        }
    }
    if has_dropped_ms {
        let dropped: Vec<(String, i64)> = connection
            .prepare(
                "SELECT channel_id, dropped_ms FROM channel WHERE dropped_ms IS NOT NULL \
                 AND dropped_ms >= ? AND dropped_ms < ?",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([since_ms], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                Ok(rows.filter_map(Result::ok).collect::<Vec<_>>())
            })
            .unwrap_or_default();
        for (channel_id, dropped_ms) in dropped {
            if dropped_ms < until_ms {
                incomplete.push(format!(
                    "channel {channel_id}: cache had a dropped update at {} (rows before it may be stale)",
                    et_label(dropped_ms)
                ));
            }
        }
    }
    incomplete.sort();
    incomplete.dedup();
    Ok(PromptsAnswer {
        header: HEADER.to_owned(),
        since_ms,
        until_ms,
        messages,
        incomplete,
    })
}

/// Render the answer as readable text.
#[must_use]
pub fn render(answer: &PromptsAnswer) -> String {
    let mut out = String::new();
    out.push_str(&answer.header);
    out.push_str(&format!(
        "\nWindow: {} to {} · {} owner message(s)\n",
        et_label(answer.since_ms),
        et_label(answer.until_ms),
        answer.messages.len()
    ));
    for message in &answer.messages {
        let channel = message.channel.as_deref().unwrap_or(&message.channel_id);
        let thread = match &message.thread_id {
            Some(thread) if message.is_root => format!(" · thread {thread} (root)"),
            Some(thread) => format!(" · thread {thread}"),
            None => String::new(),
        };
        let partial = if message.content_partial {
            " [partial]"
        } else {
            ""
        };
        out.push_str(&format!(
            "- {} · #{} · {} · {}{}{}\n  {}\n",
            message.et,
            channel,
            message.author,
            message.message_id,
            thread,
            partial,
            message.content.trim().replace('\n', "\n  ")
        ));
    }
    for note in &answer.incomplete {
        out.push_str(&format!("Cache may be incomplete: {note}.\n"));
    }
    out
}

/// Run `vibe-talk prompts` at instant `now_ms` and return what to print.
///
/// # Errors
///
/// Discovery, cache, or window errors as in [`discover_config`] and [`read_at`].
pub fn run_at(options: Options, now_ms: i64) -> anyhow::Result<String> {
    let config = discover_config(&options)?;
    let until_ms = now_ms;
    let since_ms = match &options.since {
        Some(raw) => parse_since(raw)?,
        None => {
            let hours = options.hours.unwrap_or(24);
            until_ms - i64::try_from(hours).unwrap_or(24) * 3_600_000
        }
    };
    if since_ms >= until_ms {
        anyhow::bail!("the window is empty: --since is not before now");
    }
    let cache_file = cache_path(&config, &options)?;
    let answer = read_at(
        &config,
        &cache_file,
        options.channel.as_deref(),
        since_ms,
        until_ms,
    )?;
    if options.json {
        return serde_json::to_string_pretty(&answer).context("rendering JSON");
    }
    Ok(render(&answer))
}

/// Run `vibe-talk prompts` and return what to print.
///
/// # Errors
///
/// As [`run_at`].
pub fn run(options: Options) -> anyhow::Result<String> {
    run_at(options, crate::ops::now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_matching_ignores_a_leading_hash() {
        let channel = crate::model::ChannelInfo {
            id: crate::model::ChannelId("C123".to_owned()),
            label: "lead team".to_owned(),
            writable: true,
            alias: None,
            added: false,
            provider: None,
            write_source: None,
        };
        assert!(channel_matches("#lead team", &channel));
        assert!(channel_matches("lead team", &channel));
        assert!(channel_matches("C123", &channel));
        assert!(!channel_matches("#other", &channel));
    }

    #[test]
    fn the_lenient_reader_collects_every_providers_coding_agents() {
        // `#3468`: the legacy [discord] entry beside [[providers]], trimmed,
        // blanks dropped and each id once, as the server collects them.
        let config = parse_lenient(
            "[discord]\ncoding_agent_user_ids = [\" UDISCORD \", \"\"]\n\n\
             [[providers]]\nkey = \"slack\"\ncoding_agent_user_ids = [\"USLACK\", \"UDISCORD\"]\n\n\
             [[providers]]\nkey = \"bridge\"\n",
        )
        .expect("lenient config");
        assert_eq!(config.coding_agent_user_ids, ["UDISCORD", "USLACK"]);
        // And `prompts` takes no flag: it's never filtered.
        assert!(parse(["--include-system".to_owned()]).is_err());
    }

    #[test]
    fn the_environment_owner_stands_in_for_the_legacy_discord_owner_alone() {
        // `#3468`: as the server reads it. The value replaces the legacy
        // [discord] id rather than joining it, and no other list hears
        // about it.
        let text = "[owner]\nuser_ids = [\"UOWNER\"]\n\n\
                    [discord]\nowner_user_id = \"UFILE\"\n\n\
                    [[providers]]\nkey = \"slack\"\nowner_user_id = \"USLACK\"\n\n\
                    [[providers]]\nkey = \"bridge\"\nowner_user_id = \"UBRIDGE\"\n";
        let owners = |env: Option<&str>| {
            parse_lenient_with_discord_owner(text, env)
                .expect("lenient config")
                .owner_ids
        };
        assert_eq!(owners(None), ["UOWNER", "UFILE", "USLACK", "UBRIDGE"]);
        assert_eq!(
            owners(Some(" UENV ")),
            ["UOWNER", "UENV", "USLACK", "UBRIDGE"],
            "the file's legacy id goes, and every provider keeps its own"
        );
        // An empty value is no value, where blanks replace the file's id
        // and then trim away to nobody. Both are the server's steps.
        assert_eq!(owners(Some("")), owners(None));
        assert_eq!(owners(Some("   ")), ["UOWNER", "USLACK", "UBRIDGE"]);

        // An id [owner] also names stays, since that list wasn't replaced,
        // and a deployment that names its owner only in the environment
        // still has one here. No bot token stands anywhere in either
        // text: this reader checks no credential.
        assert_eq!(
            parse_lenient_with_discord_owner(
                "[owner]\nuser_ids = [\"UFILE\"]\n\n[discord]\nowner_user_id = \"UFILE\"\n",
                Some("UENV"),
            )
            .expect("lenient config")
            .owner_ids,
            ["UFILE", "UENV"]
        );
        assert_eq!(
            parse_lenient_with_discord_owner("", Some("UENV"))
                .expect("lenient config")
                .owner_ids,
            ["UENV"]
        );
    }

    #[test]
    fn a_snapshot_holds_across_a_writer_and_the_evidence_read_joins_it() {
        // `#3468`: the shape the cache commands depend on, through the
        // real evidence read on a real cache. A writer commits a weekly
        // root after the snapshot opens, the evidence read joins the
        // transaction that's already open instead of failing on a BEGIN
        // of its own, and neither it nor a plain listing sees the commit
        // until the snapshot ends.
        let dir = crate::testing::TempDir::new("cache-snapshot");
        let file = dir.path().join("cache.sqlite3");
        let writer = Connection::open(&file).expect("writer");
        // WAL, as the cache is by construction: in a rollback journal the
        // writer below would simply wait for the reader instead.
        let mode: String = writer
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .expect("wal");
        assert!(mode.eq_ignore_ascii_case("wal"), "{mode}");
        crate::cache::schema::migrate(&writer, crate::cache::schema::STEPS).expect("schema");
        writer
            .execute(
                "INSERT INTO channel (chan, provider_key, channel_id) \
                 VALUES (1, 'slack', 'C1')",
                [],
            )
            .expect("channel");
        let connection = Connection::open_with_flags(
            &file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("reader");
        let chan = crate::cache::ChanKey::new("slack", "C1");
        let candidates = |connection: &Connection| -> anyhow::Result<usize> {
            Ok(
                crate::cache::offline_classification_evidence(connection, &chan, &[])?
                    .candidates
                    .len(),
            )
        };
        let messages = |connection: &Connection| -> anyhow::Result<i64> {
            Ok(connection.query_row("SELECT COUNT(*) FROM message", [], |row| row.get(0))?)
        };
        let (before, joined, listed) = in_one_cache_snapshot(&connection, || {
            let before = candidates(&connection)?;
            let title = crate::system_threads::glossary_definition_title("2026-12-28");
            writer.execute_batch("BEGIN IMMEDIATE")?;
            writer.execute(
                "INSERT INTO message (chan, message_id, numeric_id, created_ms, \
                 observed_ms, home_scope, thread_id, is_root, author_id, author, \
                 author_is_bot, content, content_hash, content_partial, search_text, \
                 extra) VALUES (1, 'late-root', 1, 1800000000000, 1800000000000, \
                 'main', NULL, 1, 'UBOT', 'UBOT', 0, ?1, 0, 0, ?2, ?3)",
                rusqlite::params![
                    title,
                    title.to_lowercase(),
                    r#"{"timestamp":"2026-12-25T00:00:00Z","thread":{"id":"late","root_message_id":"late-root","is_root":true,"reply_count":0,"reply_count_exact":true}}"#,
                ],
            )?;
            writer.execute(
                "INSERT INTO thread (chan, thread_id, root_id, reply_count, \
                 reply_count_exact, last_activity_ms, verified_ms, held_name) \
                 VALUES (1, 'late', 'late-root', 0, 1, 1800000000000, 1800000000000, NULL)",
                [],
            )?;
            writer.execute_batch("COMMIT")?;
            // A checkpoint can't truncate past a held reader, and trying
            // doesn't cost the reader its moment either.
            let _: (i64, i64, i64) =
                writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            Ok((before, candidates(&connection)?, messages(&connection)?))
        })
        .expect("snapshot");
        assert_eq!(before, 0);
        assert_eq!(joined, 0, "the evidence read saw the snapshot's moment");
        assert_eq!(listed, 0, "and so did the listing after it");
        assert!(connection.is_autocommit(), "the rollback ended it");
        // The commit really landed, so the assertions above aren't a
        // writer that quietly failed. In autocommit the evidence read
        // opens its own transaction again, as the server reaches it, and
        // this time it holds the root.
        assert_eq!(candidates(&connection).expect("after"), 1);
        assert_eq!(messages(&connection).expect("after"), 1);

        // The rollback runs under failed work too, and the work's own
        // error is the one that travels.
        let failed = in_one_cache_snapshot(&connection, || -> anyhow::Result<()> {
            anyhow::bail!("the work itself failed")
        })
        .expect_err("failed work");
        assert!(failed.to_string().contains("the work itself failed"));
        assert!(connection.is_autocommit());
        // A snapshot that ended partway through successful work fails
        // the command rather than handing over an answer that may have
        // taken two moments. Rolling back by hand stands in for the I/O
        // error SQLite does it for, since both leave no transaction
        // active for the helper's rollback to find.
        let ended = in_one_cache_snapshot(&connection, || {
            connection.execute_batch("ROLLBACK")?;
            Ok(())
        })
        .expect_err("a snapshot that ended early");
        assert!(
            ended.to_string().contains("closing the cache snapshot"),
            "{ended}"
        );
    }

    #[test]
    fn since_parses_et_wall_times() {
        // 2026-11-12 09:00 ET (EST, UTC-5) is 14:00 UTC.
        let ms = parse_since("2026-11-12 09:00").expect("since");
        assert_eq!(crate::clock::iso_from_ms(ms), "2026-11-12T14:00:00Z");
    }
}
