//! Short references in message text: `:thread:NNNN`, `:email:NNNN`, `:msg:NNNN`,
//! `:issue:NNNN`.
//! `#1565 vibe-talk-short-ref-links`, from the design note
//! `ai_docs/plans/2026-11-15-thread-and-message-short-refs.md` (owner 093);
//! `#1796 vibe-talk-bare-short-refs-render` adds the `:msg:` alias and the
//! filed-name slug a resolved thread link draws ([`thread_slug`]).
//!
//! The chat bridge assigns every thread a reply-alias number and every admitted
//! message a short number, and publishes them in `short-refs.json`
//! (`agentctl-short-refs/v1`) in its own state directory. This server only reads
//! that file: the paths are configuration (`[render] short_refs_files`), never
//! hard-coded, the file is re-read when its mtime changes, and a missing or
//! stale file simply resolves nothing — a reference then stays plain text,
//! never a wrong link. No network on either side.
//!
//! Resolution happens at display time in [`crate::render`]: a resolved
//! `:thread:` becomes a thread link and a resolved `:email:` a message link,
//! both carried by the same `data-msg` marking as `#543 in-app-message-links`
//! (plus a `data-shortref` kind for the page's short-ref view rules); a
//! resolved `:issue:` links through the configured `issue_url_template`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::SystemTime;

/// The schema the bridge writes; anything else is not read.
pub const SCHEMA: &str = "agentctl-short-refs/v1";

/// One thread entry, as the bridge writes it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
struct ThreadEntry {
    n: u64,
    channel: String,
    root_ts: String,
    root_message: String,
}

/// One message entry, as the bridge writes it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
struct MessageEntry {
    n: u64,
    channel: String,
    message: String,
    #[serde(default)]
    thread_root_ts: Option<String>,
}

/// The file's shape.
#[derive(Clone, Debug, serde::Deserialize)]
struct ShortRefsFile {
    schema: String,
    #[serde(default)]
    threads: Vec<ThreadEntry>,
    #[serde(default)]
    messages: Vec<MessageEntry>,
}

/// What a `:thread:NNNN` or `:email:NNNN` resolves to, in this server's ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The channel, as this server names it.
    pub channel: String,
    /// The message's id here; `None` for a thread link.
    pub message: Option<String>,
    /// The thread's root `ts`; `None` for a message on the channel's timeline.
    pub thread: Option<String>,
}

/// The resolved references from every configured file, merged. A later file
/// wins on a duplicate `(channel, number)` only within its own kind; numbers
/// are only meaningful beside the bridge and channel that assigned them, and
/// deployments name the files of the bridges whose channels this server reads.
/// `#1915 vibe-talk-short-refs-per-channel`.
#[derive(Clone, Debug, Default)]
pub struct ShortRefs {
    threads: HashMap<(String, u64), ThreadEntry>,
    messages: HashMap<(String, u64), MessageEntry>,
}

/// The entry `n` names in `map`: the one in `render_channel` when it
/// holds that number, else the only entry with that number across every
/// channel, else nothing — an ambiguous number never guesses. `#1915`.
fn pick<'a, T>(
    map: &'a HashMap<(String, u64), T>,
    render_channel: Option<&str>,
    n: u64,
) -> Option<&'a T> {
    if let Some(channel) = render_channel {
        if let Some(entry) = map.get(&(channel.to_owned(), n)) {
            return Some(entry);
        }
    }
    let mut found = None;
    for ((_, number), entry) in map {
        if *number == n {
            if found.is_some() {
                return None;
            }
            found = Some(entry);
        }
    }
    found
}

/// The chat service whose bridge numbered `channel`'s messages, from the shape of its id: Discord's
/// are snowflakes, and Slack's, which begin with a letter, never are. `#694`.
#[must_use]
pub fn service_of(channel: &str) -> crate::message_links::Service {
    if crate::upstream_url::is_snowflake(channel) {
        crate::message_links::Service::Discord
    } else {
        crate::message_links::Service::Slack
    }
}

/// A provider message id as this server names it: a Slack `ts` becomes its
/// snowflake-shaped id; anything else is taken verbatim.
fn server_message_id(provider_id: &str) -> String {
    crate::slack::ids::message_id_from_ts(provider_id)
        .map(|id| id.as_str().to_owned())
        .unwrap_or_else(|| provider_id.to_owned())
}

impl ShortRefs {
    /// Parse one `short-refs.json` body; `None` when it is not the v1 schema.
    #[must_use]
    pub fn parse(body: &str) -> Option<Self> {
        let file: ShortRefsFile = serde_json::from_str(body).ok()?;
        if file.schema != SCHEMA {
            return None;
        }
        Some(Self {
            threads: file
                .threads
                .into_iter()
                .map(|entry| ((entry.channel.clone(), entry.n), entry))
                .collect(),
            messages: file
                .messages
                .into_iter()
                .map(|entry| ((entry.channel.clone(), entry.n), entry))
                .collect(),
        })
    }

    /// Merge `other` into this, its entries winning on a duplicate
    /// `(channel, number)`.
    pub(crate) fn merge(&mut self, other: Self) {
        self.threads.extend(other.threads);
        self.messages.extend(other.messages);
    }

    /// The thread `n` names in `render_channel` (the channel the reference
    /// is drawn in), drilled into at its root. Without a channel match, the
    /// number resolves only when exactly one channel holds it; an ambiguous
    /// number resolves to nothing, never a wrong link. `#1915`.
    #[must_use]
    pub fn thread(&self, render_channel: Option<&str>, n: u64) -> Option<Resolved> {
        let entry = pick(&self.threads, render_channel, n)?;
        Some(Resolved {
            channel: entry.channel.clone(),
            message: None,
            thread: Some(entry.root_ts.clone()),
        })
    }

    /// The message `n` names in `render_channel`, in Main; a reply also
    /// names its thread's root. Resolution as [`ShortRefs::thread`]. `#1915`.
    #[must_use]
    pub fn message(&self, render_channel: Option<&str>, n: u64) -> Option<Resolved> {
        let entry = pick(&self.messages, render_channel, n)?;
        let thread = entry
            .thread_root_ts
            .clone()
            .filter(|root| root != &entry.message);
        Some(Resolved {
            channel: entry.channel.clone(),
            message: Some(server_message_id(&entry.message)),
            thread,
        })
    }

    /// The thread `n` names in `channel` exactly, or nothing: the strict
    /// lookup a typed number gets (`#2927 goto-message`). No fallback across
    /// channels: a number typed into one channel must never borrow another
    /// channel's numbering, however unambiguous it would be.
    #[must_use]
    pub fn thread_in(&self, channel: &str, n: u64) -> Option<Resolved> {
        let entry = self.threads.get(&(channel.to_owned(), n))?;
        Some(Resolved {
            channel: entry.channel.clone(),
            message: None,
            thread: Some(entry.root_ts.clone()),
        })
    }

    /// The message `n` names in `channel` exactly: [`ShortRefs::thread_in`]'s
    /// strict rule for messages. `#2927 goto-message`.
    #[must_use]
    pub fn message_in(&self, channel: &str, n: u64) -> Option<Resolved> {
        let entry = self.messages.get(&(channel.to_owned(), n))?;
        let thread = entry
            .thread_root_ts
            .clone()
            .filter(|root| root != &entry.message);
        Some(Resolved {
            channel: entry.channel.clone(),
            message: Some(server_message_id(&entry.message)),
            thread,
        })
    }

    /// Reverse lookup of a message permalink (`channel_or_thread`, `message_id`) to its
    /// short-ref number and resolved in-app target. For Discord messages inside a thread,
    /// the permalink's channel segment is the thread snowflake (`thread_root_ts`), while
    /// `entry.channel` is the parent channel Vibe Talk serves.
    #[must_use]
    pub fn find_message(
        &self,
        channel_or_thread: &str,
        message_id: &str,
    ) -> Option<(u64, Resolved)> {
        let mut fallback: Option<&MessageEntry> = None;
        for entry in self.messages.values() {
            let entry_msg = server_message_id(&entry.message);
            if entry_msg != message_id && entry.message != message_id {
                continue;
            }
            if entry.channel == channel_or_thread {
                let thread = entry
                    .thread_root_ts
                    .clone()
                    .filter(|root| root != &entry.message);
                return Some((
                    entry.n,
                    Resolved {
                        channel: entry.channel.clone(),
                        message: Some(entry_msg),
                        thread,
                    },
                ));
            }
            if entry.thread_root_ts.as_deref() == Some(channel_or_thread) {
                fallback = Some(entry);
            }
        }
        let entry = fallback?;
        let thread = entry
            .thread_root_ts
            .clone()
            .filter(|root| root != &entry.message);
        Some((
            entry.n,
            Resolved {
                channel: entry.channel.clone(),
                message: Some(server_message_id(&entry.message)),
                thread,
            },
        ))
    }

    /// Reverse lookup of a thread id (`root_ts` or `root_message`) to its short-ref number
    /// and resolved in-app target (carrying its parent channel).
    #[must_use]
    pub fn find_thread(&self, thread_id: &str) -> Option<(u64, Resolved)> {
        let entry = self
            .threads
            .values()
            .find(|entry| entry.root_ts == thread_id || entry.root_message == thread_id)?;
        Some((
            entry.n,
            Resolved {
                channel: entry.channel.clone(),
                message: None,
                thread: Some(entry.root_ts.clone()),
            },
        ))
    }

    /// Whether this document holds any entry of `channel` (`#3196`): a local
    /// file covering a channel means no snapshot may also cover it.
    #[must_use]
    pub fn covers(&self, channel: &str) -> bool {
        self.threads
            .keys()
            .chain(self.messages.keys())
            .any(|(held, _)| held == channel)
    }

    /// Whether nothing is resolved (no files, or none readable).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.threads.is_empty() && self.messages.is_empty()
    }
}

/// The configured reader: file paths plus the issue template, and the cache.
struct Reader {
    files: Vec<PathBuf>,
    issue_url_template: Option<String>,
    stamps: Vec<Option<(SystemTime, u64)>>,
    refs: Arc<ShortRefs>,
}

static READER: LazyLock<RwLock<Reader>> = LazyLock::new(|| {
    RwLock::new(Reader {
        files: Vec::new(),
        issue_url_template: None,
        stamps: Vec::new(),
        refs: Arc::new(ShortRefs::default()),
    })
});

/// Configure the reader once at startup: the `short-refs.json` paths and the
/// `issue_url_template` (`{n}` where the number goes), as `[render]` names them.
pub fn set_short_refs(files: Vec<PathBuf>, issue_url_template: Option<String>) {
    let mut reader = READER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reader.files = files;
    reader.issue_url_template = issue_url_template;
    reader.stamps = Vec::new();
    reader.refs = Arc::new(ShortRefs::default());
}

/// The configured issue address for `n`, or `None` when no usable template is
/// configured. The template was checked at load: exactly one `{n}`, https.
#[must_use]
pub fn issue_url(n: u64) -> Option<String> {
    let reader = READER
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reader
        .issue_url_template
        .as_ref()
        .map(|template| template.replace("{n}", &n.to_string()))
}

/// Whether an `issue_url_template` can be used: an https address holding
/// exactly one `{n}` and no other brace. `None` when it can.
#[must_use]
pub fn issue_template_problem(template: &str) -> Option<String> {
    if !template.starts_with("https://") || template.len() <= "https://".len() {
        return Some("issue_url_template must be an https URL".to_owned());
    }
    if template.matches("{n}").count() != 1
        || template.matches('{').count() != 1
        || template.matches('}').count() != 1
    {
        return Some(
            "issue_url_template must hold exactly one {n} placeholder and no other brace"
                .to_owned(),
        );
    }
    None
}

/// The current references, re-reading any configured file whose mtime or size
/// changed since it was last read. A file that vanishes or stops parsing
/// resolves nothing from itself, never a wrong link.
#[must_use]
pub fn short_refs() -> Arc<ShortRefs> {
    #[cfg(test)]
    if let Some(refs) = TEST_REFS.with(|cell| cell.borrow().clone()) {
        return refs;
    }
    let mut reader = READER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stamps: Vec<Option<(SystemTime, u64)>> = reader
        .files
        .iter()
        .map(|path| {
            std::fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok().map(|mtime| (mtime, meta.len())))
        })
        .collect();
    if stamps != reader.stamps {
        let mut merged = ShortRefs::default();
        for path in &reader.files {
            if let Ok(body) = std::fs::read_to_string(path) {
                if let Some(parsed) = ShortRefs::parse(&body) {
                    merged.merge(parsed);
                }
            }
        }
        reader.refs = Arc::new(merged);
        reader.stamps = stamps;
    }
    Arc::clone(&reader.refs)
}

/// Compute the FNV-1a 64-bit hash of the configured `short-refs.json` files' paths,
/// mtimes, sizes, and `issue_url_template`. Returns `None` when nothing is configured.
fn configured_hash() -> Option<u64> {
    let reader = READER
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reader.files.is_empty() && reader.issue_url_template.is_none() {
        return None;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for path in &reader.files {
        mix(path.to_string_lossy().as_bytes());
        mix(&[0]);
        let stamp = std::fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok().map(|mtime| (mtime, meta.len())));
        match stamp {
            Some((mtime, len)) => {
                let dur = mtime
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default();
                mix(&dur.as_secs().to_le_bytes());
                mix(&dur.subsec_nanos().to_le_bytes());
                mix(&len.to_le_bytes());
            }
            None => mix(b"missing"),
        }
        mix(&[0]);
    }
    if let Some(template) = &reader.issue_url_template {
        mix(template.as_bytes());
    }
    Some(hash)
}

/// Numeric stamp of the current short-references state, for [`crate::render`]'s cache key:
/// changes whenever a configured `short-refs.json` file changes on disk (or a test swaps
/// [`ShortRefsGuard`]), so a body rendered before a number was known re-renders automatically.
#[must_use]
pub fn stamp() -> u64 {
    #[cfg(test)]
    if TEST_REFS.with(|cell| cell.borrow().is_some())
        || TEST_ISSUE.with(|cell| cell.borrow().is_some())
    {
        return TEST_REFS_STAMP.with(|cell| cell.get());
    }
    configured_hash().unwrap_or(0)
}

/// What names the current references in a render version, so a body or index
/// drawn under other references is drawn again: a stable hash of each
/// configured file's path, mtime and size, and of the issue template.
#[must_use]
pub fn fingerprint() -> Option<String> {
    #[cfg(test)]
    if TEST_REFS.with(|cell| cell.borrow().is_some()) {
        return Some("test".to_owned());
    }
    configured_hash().map(|hash| format!("{hash:016x}"))
}

#[cfg(test)]
thread_local! {
    /// A test's own references, on its own thread.
    static TEST_REFS: std::cell::RefCell<Option<Arc<ShortRefs>>> = const { std::cell::RefCell::new(None) };
    /// A test's own issue template, on its own thread.
    static TEST_ISSUE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Monotonic per-thread stamp bumped whenever [`ShortRefsGuard`] changes the test references.
    static TEST_REFS_STAMP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A test's own references and issue template until the guard is dropped.
#[cfg(test)]
pub struct ShortRefsGuard(Option<Arc<ShortRefs>>, Option<String>);

#[cfg(test)]
impl ShortRefsGuard {
    /// Install `refs` and the issue template on this thread until the guard drops.
    pub fn set(refs: ShortRefs, issue_url_template: Option<String>) -> Self {
        TEST_REFS_STAMP.with(|cell| cell.set(cell.get().wrapping_add(1).max(1)));
        Self(
            TEST_REFS.with(|cell| cell.replace(Some(Arc::new(refs)))),
            TEST_ISSUE.with(|cell| cell.replace(issue_url_template)),
        )
    }
}

#[cfg(test)]
impl Drop for ShortRefsGuard {
    fn drop(&mut self) {
        TEST_REFS_STAMP.with(|cell| cell.set(cell.get().wrapping_add(1).max(1)));
        TEST_REFS.with(|cell| *cell.borrow_mut() = self.0.take());
        TEST_ISSUE.with(|cell| *cell.borrow_mut() = self.1.take());
    }
}

/// Where a resolved thread's slug comes from: this server's own filed
/// thread names (`#1796 vibe-talk-bare-short-refs-render`, coordb
/// 2026-11-17). `short-refs.json` names a thread by its channel and root
/// `ts`; the name this server filed for that thread is its slug. The
/// lookup is a memory read that never waits and queues nothing, exactly
/// as [`crate::pr_names`] reaches the renderer.
pub trait ThreadSlugs: Send + Sync {
    /// The name held for the thread `channel`/`thread` (a root `ts`), or
    /// `None` when none is held. The name is NOT yet held to slug shape;
    /// [`thread_slug`] does that.
    fn slug(&self, channel: &str, thread: &str) -> Option<String>;
    /// Reverse lookup of a thread id across all channels: returns `(channel, name)` when held.
    fn thread_by_id(&self, thread: &str) -> Option<(String, String)> {
        let _ = thread;
        None
    }
    /// A stamp that changes when a held name is filed, so a body drawn
    /// before it is drawn again after: the render cache's key holds it
    /// beside the PR-names stamp.
    fn stamp(&self) -> u64;
}

static SLUGS: LazyLock<RwLock<Option<Arc<dyn ThreadSlugs>>>> = LazyLock::new(|| RwLock::new(None));

/// Install the thread-name source [`thread_slug`] reads. Called once at
/// startup with the server's `ThreadNames`; never called in tests, which
/// install their own through [`SlugsGuard`].
pub fn set_thread_slugs(slugs: Arc<dyn ThreadSlugs>) {
    *SLUGS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(slugs);
}

/// The installed thread-name source, or a test's own on this thread.
fn slugs() -> Option<Arc<dyn ThreadSlugs>> {
    #[cfg(test)]
    if let Some(slugs) = TEST_SLUGS.with(|cell| cell.borrow().clone()) {
        return Some(slugs);
    }
    SLUGS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The slug of the thread `channel`/`thread` names, when this server
/// holds a name for it and that name is a valid thread slug
/// ([`crate::summarize::threads::valid_thread_slug`]). A name that is
/// not a slug is no slug: the reference draws without one rather than
/// carrying words it cannot vouch for.
#[must_use]
pub fn thread_slug(channel: &str, thread: &str) -> Option<String> {
    slugs()?
        .slug(channel, thread)
        .filter(|name| crate::summarize::threads::valid_thread_slug(name))
}

/// The installed source's stamp (0 when none is installed).
#[must_use]
pub fn thread_slugs_stamp() -> u64 {
    slugs().map_or(0, |slugs| slugs.stamp())
}

#[cfg(test)]
thread_local! {
    /// A test's own thread-name source, on its own thread.
    static TEST_SLUGS: std::cell::RefCell<Option<Arc<dyn ThreadSlugs>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's own thread names, from `(channel, thread)` pairs, until the
/// guard is dropped. The stamp hashes the entries, so a test that files
/// another name mid-draw changes it as a filing does, and two tests'
/// maps never share a stamp.
#[cfg(test)]
pub struct SlugsGuard(Option<Arc<dyn ThreadSlugs>>);

#[cfg(test)]
impl SlugsGuard {
    /// Install `names` (channel, thread, name) on this thread until drop.
    pub fn set(names: Vec<(String, String, String)>) -> Self {
        struct Map(std::collections::HashMap<(String, String), String>);
        impl ThreadSlugs for Map {
            fn slug(&self, channel: &str, thread: &str) -> Option<String> {
                self.0
                    .get(&(channel.to_owned(), thread.to_owned()))
                    .cloned()
            }
            fn thread_by_id(&self, thread: &str) -> Option<(String, String)> {
                self.0
                    .iter()
                    .find(|((_, held_thread), _)| held_thread == thread)
                    .map(|((channel, _), name)| (channel.clone(), name.clone()))
            }
            fn stamp(&self) -> u64 {
                // A hash of the entries, so two tests' different maps never
                // share the render cache's stamp by counting alike.
                let mut entries: Vec<String> = self
                    .0
                    .iter()
                    .map(|((channel, thread), name)| format!("{channel}\0{thread}\0{name}"))
                    .collect();
                entries.sort();
                let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                for entry in entries {
                    for byte in entry.bytes() {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(0x0100_0000_01b3);
                    }
                    hash ^= 0xff;
                    hash = hash.wrapping_mul(0x0100_0000_01b3);
                }
                hash
            }
        }
        let map: std::collections::HashMap<(String, String), String> = names
            .into_iter()
            .map(|(channel, thread, name)| ((channel, thread), name))
            .collect();
        Self(TEST_SLUGS.with(|cell| cell.replace(Some(Arc::new(Map(map))))))
    }
}

#[cfg(test)]
impl Drop for SlugsGuard {
    fn drop(&mut self) {
        TEST_SLUGS.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// The issue address under a test's own template, when one is set.
#[cfg(test)]
fn test_issue_url(n: u64) -> Option<String> {
    TEST_ISSUE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|template| template.replace("{n}", &n.to_string()))
    })
}

/// The issue address for `n` under test configuration, else the configured one.
#[must_use]
pub fn issue_url_configured(n: u64) -> Option<String> {
    #[cfg(test)]
    if TEST_ISSUE.with(|cell| cell.borrow().is_some()) {
        return test_issue_url(n);
    }
    issue_url(n)
}

/// Zero-wait directory of channel display names for resolving `<#channel_id>` mentions.
pub trait ChannelNames: Send + Sync {
    /// The display name for `channel`, or `None` when `channel` is not one this server serves.
    fn channel_name(&self, channel: &str) -> Option<String>;
    /// A stamp that changes when channels or their names change.
    fn stamp(&self) -> u64;
}

static CHANNEL_NAMES: LazyLock<RwLock<Option<Arc<dyn ChannelNames>>>> =
    LazyLock::new(|| RwLock::new(None));

/// Install the channel-name directory read by `<#id>` mention rendering.
pub fn set_channel_names(names: Arc<dyn ChannelNames>) {
    *CHANNEL_NAMES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(names);
}

fn channel_names_source() -> Option<Arc<dyn ChannelNames>> {
    #[cfg(test)]
    if let Some(names) = TEST_CHANNEL_NAMES.with(|cell| cell.borrow().clone()) {
        return Some(names);
    }
    CHANNEL_NAMES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The display name of a known channel, if this server serves it.
#[must_use]
pub fn channel_name(channel: &str) -> Option<String> {
    channel_names_source()?.channel_name(channel)
}

/// Stamp of the installed channel-name directory (0 when none is installed).
#[must_use]
pub fn channel_names_stamp() -> u64 {
    channel_names_source().map_or(0, |names| names.stamp())
}

#[cfg(test)]
thread_local! {
    static TEST_CHANNEL_NAMES: std::cell::RefCell<Option<Arc<dyn ChannelNames>>> =
        const { std::cell::RefCell::new(None) };
    static TEST_OBSERVED_THREADS: std::cell::RefCell<Option<HashMap<String, (String, String)>>> =
        const { std::cell::RefCell::new(None) };
    static TEST_OBSERVED_STAMP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A test's own channel names until the guard is dropped.
#[cfg(test)]
pub struct ChannelNamesGuard(Option<Arc<dyn ChannelNames>>);

#[cfg(test)]
impl ChannelNamesGuard {
    /// Install `(channel_id, display_name)` pairs on this thread until drop.
    pub fn set(names: Vec<(String, String)>) -> Self {
        struct Map(HashMap<String, String>);
        impl ChannelNames for Map {
            fn channel_name(&self, channel: &str) -> Option<String> {
                self.0.get(channel).cloned()
            }
            fn stamp(&self) -> u64 {
                let mut entries: Vec<String> = self
                    .0
                    .iter()
                    .map(|(id, name)| format!("{id}\0{name}"))
                    .collect();
                entries.sort();
                let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                for entry in entries {
                    for byte in entry.bytes() {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(0x0100_0000_01b3);
                    }
                    hash ^= 0xff;
                    hash = hash.wrapping_mul(0x0100_0000_01b3);
                }
                hash
            }
        }
        let map: HashMap<String, String> = names.into_iter().collect();
        Self(TEST_CHANNEL_NAMES.with(|cell| cell.replace(Some(Arc::new(Map(map))))))
    }
}

#[cfg(test)]
impl Drop for ChannelNamesGuard {
    fn drop(&mut self) {
        TEST_CHANNEL_NAMES.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Maximum number of observed Discord thread titles held in memory for `<#thread_id>` links.
const MAX_OBSERVED_THREADS: usize = 4096;

static OBSERVED_THREADS: LazyLock<RwLock<HashMap<String, (String, String)>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static OBSERVED_THREADS_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Record an observed Discord thread's `(parent_channel, title)` so `<#thread_id>` mentions
/// and thread permalinks can name and open it in-app.
pub fn note_thread_title(parent_channel: &str, thread_id: &str, title: &str) {
    let title = title.trim();
    if parent_channel.is_empty() || thread_id.is_empty() || title.is_empty() {
        return;
    }
    let mut map = OBSERVED_THREADS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((existing_parent, existing_title)) = map.get(thread_id) {
        if existing_parent == parent_channel && existing_title == title {
            return;
        }
        if title == "Thread" && existing_title != "Thread" {
            return;
        }
    } else if map.len() >= MAX_OBSERVED_THREADS {
        return;
    }
    map.insert(
        thread_id.to_owned(),
        (parent_channel.to_owned(), title.to_owned()),
    );
    OBSERVED_THREADS_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Look up an observed Discord thread's `(parent_channel, title)`.
#[must_use]
pub fn observed_thread(thread_id: &str) -> Option<(String, String)> {
    #[cfg(test)]
    if let Some(found) = TEST_OBSERVED_THREADS.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|map| map.get(thread_id).cloned())
    }) {
        return found;
    }
    OBSERVED_THREADS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(thread_id)
        .cloned()
}

/// Stamp of the observed Discord threads table.
#[must_use]
pub fn observed_threads_stamp() -> u64 {
    #[cfg(test)]
    if TEST_OBSERVED_THREADS.with(|cell| cell.borrow().is_some()) {
        return TEST_OBSERVED_STAMP.with(|cell| cell.get());
    }
    OBSERVED_THREADS_STAMP.load(std::sync::atomic::Ordering::Relaxed)
}

/// A test's own observed Discord threads until drop.
#[cfg(test)]
pub struct ObservedThreadsGuard(Option<HashMap<String, (String, String)>>);

#[cfg(test)]
impl ObservedThreadsGuard {
    /// Install `(thread_id, parent_channel, title)` triples on this thread until drop.
    pub fn set(threads: Vec<(String, String, String)>) -> Self {
        TEST_OBSERVED_STAMP.with(|cell| cell.set(cell.get().wrapping_add(1).max(1)));
        let map: HashMap<String, (String, String)> = threads
            .into_iter()
            .map(|(id, parent, title)| (id, (parent, title)))
            .collect();
        Self(TEST_OBSERVED_THREADS.with(|cell| cell.replace(Some(map))))
    }
}

#[cfg(test)]
impl Drop for ObservedThreadsGuard {
    fn drop(&mut self) {
        TEST_OBSERVED_STAMP.with(|cell| cell.set(cell.get().wrapping_add(1).max(1)));
        TEST_OBSERVED_THREADS.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// What a `<#id>` Discord mention resolves to, when this server knows the channel or thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MentionTarget {
    /// A configured/served channel.
    Channel {
        /// The served channel id.
        channel: String,
        /// The channel's display name (without a leading `#`).
        name: String,
    },
    /// A thread belonging to a served parent channel.
    Thread {
        /// The served parent channel id.
        channel: String,
        /// The thread's root/snowflake id.
        thread: String,
        /// The rendered mention label (e.g. `#thread-name` or `🧵1133`).
        label: String,
    },
}

/// Resolve a `<#id>` mention to a known channel or thread, returning its in-app target and
/// human-readable label. Returns `None` when `id` is unknown (so it stays plain text).
#[must_use]
pub fn resolve_channel_mention(id: &str) -> Option<MentionTarget> {
    if let Some(name) = channel_name(id) {
        let name = name.trim();
        if !name.is_empty() {
            return Some(MentionTarget::Channel {
                channel: id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
    let refs = short_refs();
    let short_thread = refs.find_thread(id);
    let slug_thread = slugs().and_then(|s| s.thread_by_id(id));
    let observed = observed_thread(id);

    let parent = short_thread
        .as_ref()
        .map(|(_, resolved)| resolved.channel.clone())
        .or_else(|| slug_thread.as_ref().map(|(channel, _)| channel.clone()))
        .or_else(|| observed.as_ref().map(|(channel, _)| channel.clone()))?;

    let name = slugs()
        .and_then(|s| s.slug(&parent, id))
        .or_else(|| slug_thread.map(|(_, name)| name))
        .or_else(|| observed.map(|(_, title)| title))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());

    let label = match name {
        Some(name) => format!("#{name}"),
        None => match short_thread {
            Some((n, _)) => format!("🧵{n}"),
            None => format!("#{id}"),
        },
    };
    Some(MentionTarget::Thread {
        channel: parent,
        thread: id.to_owned(),
        label,
    })
}

#[cfg(test)]
mod tests {
    use super::{issue_template_problem, ShortRefs};

    const FIXTURE: &str = r#"{"schema":"agentctl-short-refs/v1","threads":[{"n":60,"channel":"C0123ABCD","root_ts":"1700000000.000100","root_message":"1700000000.000100"},{"n":61,"channel":"C0123ABCD","root_ts":"1700000100.000200","root_message":"1700000100.000200"}],"messages":[{"n":1846,"channel":"C0123ABCD","message":"1700000000.000100","thread_root_ts":"1700000000.000100"},{"n":1847,"channel":"C0123ABCD","message":"1700000050.000300","thread_root_ts":"1700000000.000100"},{"n":1848,"channel":"C0123ABCD","message":"1700000100.000200","thread_root_ts":"1700000100.000200"}]}"#;

    #[test]
    fn the_fixture_resolves_threads_and_messages() {
        let refs = ShortRefs::parse(FIXTURE).expect("the fixture parses");
        let thread = refs.thread(None, 60).expect("thread 60");
        assert_eq!(thread.channel, "C0123ABCD");
        assert_eq!(thread.message, None);
        assert_eq!(thread.thread.as_deref(), Some("1700000000.000100"));
        // A root message names no thread over itself; a reply names its root.
        let root = refs.message(None, 1846).expect("message 1846");
        assert_eq!(root.thread, None);
        assert!(root
            .message
            .is_some_and(|id| !id.is_empty() && id != "1700000000.000100"));
        let reply = refs.message(None, 1847).expect("message 1847");
        assert_eq!(reply.thread.as_deref(), Some("1700000000.000100"));
        assert_eq!(refs.thread(None, 999), None);
        assert_eq!(refs.message(None, 999), None);
    }

    #[test]
    fn a_strict_lookup_never_borrows_another_channel() {
        // `#2927 goto-message`: the typed-number lookup answers only in its
        // own channel, where `thread`/`message` would fall back to a unique
        // number elsewhere.
        let refs = ShortRefs::parse(FIXTURE).expect("the fixture parses");
        assert!(refs.thread_in("C0123ABCD", 60).is_some());
        assert!(refs.message_in("C0123ABCD", 1847).is_some());
        assert_eq!(refs.thread_in("C9999ZZZZ", 60), None);
        assert_eq!(refs.message_in("C9999ZZZZ", 1847), None);
        // The rendering lookup still falls back, as `#1915` has it.
        assert!(refs.thread(Some("C9999ZZZZ"), 60).is_some());
    }

    #[test]
    fn overlapping_numbers_resolve_in_their_own_channel() {
        // `#1915`: two bridges assign the same numbers in different
        // channels; each resolves in the channel where it is rendered.
        const OTHER: &str = r#"{"schema":"agentctl-short-refs/v1","threads":[{"n":60,"channel":"C9999ZZZZ","root_ts":"1700000200.000400","root_message":"1700000200.000400"}],"messages":[{"n":1847,"channel":"C9999ZZZZ","message":"1700000200.000400","thread_root_ts":"1700000200.000400"}]}"#;
        let mut refs = ShortRefs::parse(FIXTURE).expect("the fixture parses");
        refs.merge(ShortRefs::parse(OTHER).expect("the other fixture parses"));
        let own = refs.thread(Some("C0123ABCD"), 60).expect("own thread 60");
        assert_eq!(own.thread.as_deref(), Some("1700000000.000100"));
        let other = refs.thread(Some("C9999ZZZZ"), 60).expect("other thread 60");
        assert_eq!(other.thread.as_deref(), Some("1700000200.000400"));
        let own_msg = refs.message(Some("C0123ABCD"), 1847).expect("own message");
        assert_eq!(own_msg.channel, "C0123ABCD");
        let other_msg = refs
            .message(Some("C9999ZZZZ"), 1847)
            .expect("other message");
        assert_eq!(other_msg.channel, "C9999ZZZZ");
        // Ambiguous with no channel match: nothing, never a wrong link.
        assert_eq!(refs.thread(None, 60), None);
        assert_eq!(refs.message(None, 1847), None);
        assert_eq!(refs.thread(Some("C0000NONE"), 60), None);
        // A unique number resolves from any channel.
        let unique = refs
            .thread(Some("C9999ZZZZ"), 61)
            .expect("unique thread 61");
        assert_eq!(unique.channel, "C0123ABCD");
    }

    #[test]
    fn a_thread_only_number_never_resolves_as_a_message() {
        // The two counters are independent: a number that names only a
        // thread is no message, in either channel. `#1915` (coordb).
        let refs = ShortRefs::parse(FIXTURE).expect("the fixture parses");
        assert_eq!(refs.message(Some("C0123ABCD"), 60), None);
        assert_eq!(refs.message(None, 60), None);
        assert_eq!(refs.thread(Some("C0123ABCD"), 1847), None);
    }

    #[test]
    fn other_schemas_and_bad_json_resolve_nothing() {
        assert!(ShortRefs::parse(r#"{"schema":"other/v9","threads":[],"messages":[]}"#).is_none());
        assert!(ShortRefs::parse("not json").is_none());
    }

    #[test]
    fn issue_templates_are_checked() {
        assert_eq!(
            issue_template_problem("https://tracker.example.invalid/issues/{n}"),
            None
        );
        assert!(issue_template_problem("http://tracker.example.invalid/{n}").is_some());
        assert!(issue_template_problem("https://tracker.example.invalid/issues/").is_some());
        assert!(issue_template_problem("https://tracker.example.invalid/{n}/{n}").is_some());
    }
}
