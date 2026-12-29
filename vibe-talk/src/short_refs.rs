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

    /// Whether this document holds any entry of `channel` (`#3196`): a local
    /// file covering a channel means no snapshot may also cover it.
    #[must_use]
    pub fn covers(&self, channel: &str) -> bool {
        self.threads
            .keys()
            .chain(self.messages.keys())
            .any(|(held, _)| held == channel)
    }

    /// The number this document gives `message` (a server message id) in
    /// `channel`, or `None` (`#3510 discord-short-links`). The
    /// reverse of [`ShortRefs::message_in`], for a full permalink whose
    /// message the bridge already numbered. A message numbered twice in one
    /// channel answers nothing rather than guessing.
    #[must_use]
    pub fn message_number(&self, channel: &str, message: &str) -> Option<u64> {
        let mut found = None;
        for entry in self.messages.values() {
            if entry.channel == channel && server_message_id(&entry.message) == message {
                if found.is_some() {
                    return None;
                }
                found = Some(entry.n);
            }
        }
        found
    }

    /// The number this document gives the thread `root` in `channel`.
    #[must_use]
    pub fn thread_number(&self, channel: &str, root: &str) -> Option<u64> {
        let mut found = None;
        for entry in self.threads.values() {
            if entry.channel == channel && entry.root_ts == root {
                if found.is_some() {
                    return None;
                }
                found = Some(entry.n);
            }
        }
        found
    }

    /// The one channel this document places the thread `root` in, or `None`
    /// (`#3510`). A thread entry names it outright, and a numbered reply
    /// names its root, so either places the thread. Two channels claiming
    /// one root answer nothing: a Discord snowflake is unique, so that
    /// shape is damaged state, never a choice to make here.
    #[must_use]
    pub fn thread_parent(&self, root: &str) -> Option<String> {
        let mut found: Option<String> = None;
        let mut place = |channel: &str| -> bool {
            match &found {
                None => {
                    found = Some(channel.to_owned());
                    true
                }
                Some(held) => held == channel,
            }
        };
        for entry in self.threads.values() {
            if entry.root_ts == root && !place(&entry.channel) {
                return None;
            }
        }
        for entry in self.messages.values() {
            if entry.thread_root_ts.as_deref() == Some(root) && !place(&entry.channel) {
                return None;
            }
        }
        found
    }

    /// A hash of every entry, in key order: what a test's own
    /// references stand at, where production hashes the files
    /// themselves ([`stamp`]).
    #[cfg(test)]
    fn content_stamp(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut threads: Vec<&ThreadEntry> = self.threads.values().collect();
        threads.sort_by(|a, b| (&a.channel, a.n).cmp(&(&b.channel, b.n)));
        for entry in threads {
            hash = mix(hash, entry.channel.as_bytes());
            hash = mix(hash, &entry.n.to_le_bytes());
            hash = mix(hash, entry.root_ts.as_bytes());
            hash = mix(hash, entry.root_message.as_bytes());
            hash = mix(hash, &[0]);
        }
        let mut messages: Vec<&MessageEntry> = self.messages.values().collect();
        messages.sort_by(|a, b| (&a.channel, a.n).cmp(&(&b.channel, b.n)));
        for entry in messages {
            hash = mix(hash, entry.channel.as_bytes());
            hash = mix(hash, &entry.n.to_le_bytes());
            hash = mix(hash, entry.message.as_bytes());
            hash = mix(
                hash,
                entry.thread_root_ts.as_deref().unwrap_or("").as_bytes(),
            );
            hash = mix(hash, &[0]);
        }
        hash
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
    /// Where pushed snapshots land (`#3196`), scanned on each read so a
    /// snapshot for a channel added in the app joins the reader too
    /// (`#3510`): the route always accepted one, while a startup list of
    /// configured channels never read it.
    received_dir: Option<PathBuf>,
    issue_url_template: Option<String>,
    stamps: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    refs: Arc<ShortRefs>,
}

impl Reader {
    /// Every file to read now: the configured paths, then each received
    /// snapshot in name order. Only `.json` files count, so a snapshot's
    /// temporary neighbour is never half-read.
    fn files_now(&self) -> Vec<PathBuf> {
        let mut files = self.files.clone();
        if let Some(dir) = &self.received_dir {
            let mut received: Vec<PathBuf> = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect();
            received.sort();
            files.extend(received);
        }
        files
    }

    /// Re-read whatever changed since the last look: a file whose mtime
    /// or size moved, one that arrived, and one that went. The stamps
    /// the reader holds afterwards are the files as they stand, which
    /// is what [`Reader::stamp`] hashes.
    fn refresh(&mut self) {
        let files = self.files_now();
        let stamps: Vec<(PathBuf, Option<(SystemTime, u64)>)> = files
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    std::fs::metadata(path)
                        .ok()
                        .and_then(|meta| meta.modified().ok().map(|mtime| (mtime, meta.len()))),
                )
            })
            .collect();
        if stamps != self.stamps {
            let mut merged = ShortRefs::default();
            for path in &files {
                if let Ok(body) = std::fs::read_to_string(path) {
                    if let Some(parsed) = ShortRefs::parse(&body) {
                        merged.merge(parsed);
                    }
                }
            }
            self.refs = Arc::new(merged);
            self.stamps = stamps;
        }
    }

    /// What the references stand at now (`#3510 discord-short-links`):
    /// a hash of each file's path, mtime to the nanosecond and size,
    /// and of the issue template, taken after a refresh.
    ///
    /// The render cache keys a body on this, so a snapshot arriving —
    /// or a removed channel's document going — redraws what was
    /// cached under the old references. A counter wouldn't do: the
    /// reader is reconfigured in tests and a body cached under one
    /// configuration must never read as current under another that
    /// happens to count alike, while the same files always hash the
    /// same. An unchanged heartbeat isn't rewritten by the consumer,
    /// so the stamp stands still between real changes.
    fn stamp(&mut self) -> u64 {
        self.refresh();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for (path, stamp) in &self.stamps {
            hash = mix(hash, path.to_string_lossy().as_bytes());
            hash = mix(hash, &[0]);
            match stamp {
                Some((mtime, len)) => {
                    let (past, held) = match mtime.duration_since(SystemTime::UNIX_EPOCH) {
                        Ok(held) => (1_u8, held),
                        Err(error) => (0_u8, error.duration()),
                    };
                    hash = mix(hash, &[past]);
                    hash = mix(hash, &held.as_secs().to_le_bytes());
                    hash = mix(hash, &held.subsec_nanos().to_le_bytes());
                    hash = mix(hash, &len.to_le_bytes());
                }
                None => hash = mix(hash, b"missing"),
            }
            hash = mix(hash, &[0]);
        }
        if let Some(template) = &self.issue_url_template {
            hash = mix(hash, template.as_bytes());
        }
        hash
    }
}

/// One FNV-1a step over `bytes`, as every stamp in this module hashes.
fn mix(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

static READER: LazyLock<RwLock<Reader>> = LazyLock::new(|| {
    RwLock::new(Reader {
        files: Vec::new(),
        received_dir: None,
        issue_url_template: None,
        stamps: Vec::new(),
        refs: Arc::new(ShortRefs::default()),
    })
});

/// Configure the reader once at startup: the `short-refs.json` paths and the
/// `issue_url_template` (`{n}` where the number goes), as `[render]` names them.
pub fn set_short_refs(
    files: Vec<PathBuf>,
    received_dir: Option<PathBuf>,
    issue_url_template: Option<String>,
) {
    let mut reader = READER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reader.files = files;
    reader.received_dir = received_dir;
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
    reader.refresh();
    Arc::clone(&reader.refs)
}

/// What names the current references in a render version, so a body or index
/// drawn under other references is drawn again: [`stamp`], or `None` where
/// no file and no issue template is configured.
#[must_use]
pub fn fingerprint() -> Option<String> {
    #[cfg(test)]
    if TEST_REFS.with(|cell| cell.borrow().is_some()) {
        return Some("test".to_owned());
    }
    let mut reader = READER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reader.files_now().is_empty() && reader.issue_url_template.is_none() {
        return None;
    }
    Some(format!("{:016x}", reader.stamp()))
}

/// What the references stand at now, for the render cache's key
/// (`#3510 discord-short-links`): [`Reader::stamp`], so a body cached
/// before a snapshot arrived is drawn again after it, and one cached
/// while a removed channel's numbers stood is drawn again without
/// them. The look is the one [`short_refs`] already makes on every
/// draw — a small directory scan and a metadata read per file — and
/// it's what lets a cache hit know the files moved at all.
#[must_use]
pub fn stamp() -> u64 {
    #[cfg(test)]
    if let Some(refs) = TEST_REFS.with(|cell| cell.borrow().clone()) {
        let mut hash = refs.content_stamp();
        if let Some(template) = TEST_ISSUE.with(|cell| cell.borrow().clone()) {
            hash = mix(hash, template.as_bytes());
        }
        return hash;
    }
    READER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .stamp()
}

/// Clear the snapshot this server received for `channel`, if any
/// (`#3510 discord-short-links`).
///
/// The received directory is scanned as it stands, which is what lets
/// a channel added in the app join the reader — and what would keep a
/// removed channel's numbers alive for ever, since the route refuses
/// fresh snapshots for a channel off the list. Taking the channel
/// off therefore takes its received document too, as it takes its
/// summaries; a channel put back gets a fresh whole document at the
/// bridge's next change or heartbeat. A configured local file is the
/// operator's and is never touched here.
pub fn forget_received(channel: &str) {
    let dir = READER
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .received_dir
        .clone();
    if let Some(dir) = dir {
        let path = crate::short_refs_snapshot::path_for(&dir, channel);
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    "a removed channel's received short references couldn't be cleared"
                );
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// A test's own references, on its own thread.
    static TEST_REFS: std::cell::RefCell<Option<Arc<ShortRefs>>> = const { std::cell::RefCell::new(None) };
    /// A test's own issue template, on its own thread.
    static TEST_ISSUE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// A test's own references and issue template until the guard is dropped.
#[cfg(test)]
pub struct ShortRefsGuard(Option<Arc<ShortRefs>>, Option<String>);

#[cfg(test)]
impl ShortRefsGuard {
    /// Install `refs` and the issue template on this thread until the guard drops.
    pub fn set(refs: ShortRefs, issue_url_template: Option<String>) -> Self {
        Self(
            TEST_REFS.with(|cell| cell.replace(Some(Arc::new(refs)))),
            TEST_ISSUE.with(|cell| cell.replace(issue_url_template)),
        )
    }
}

#[cfg(test)]
impl Drop for ShortRefsGuard {
    fn drop(&mut self) {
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
    /// The one channel this source holds the thread `thread` in, or `None`
    /// (`#3510`). The threads this run has read and the names filed
    /// before the restart are the other place this server already
    /// knows a Discord thread's parent, beside a bridge snapshot.
    fn parent(&self, _thread: &str) -> Option<String> {
        None
    }
    /// A stamp that changes whenever what a body can learn here does —
    /// a name filed, a thread key learned or dropped, the filed names
    /// loaded (`#3510`) — so a body drawn before is drawn again after:
    /// the render cache's key holds it beside the PR-names stamp.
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

/// The parent channel the filed thread names place `thread` in (`#3510`).
#[must_use]
pub fn thread_parent(thread: &str) -> Option<String> {
    slugs()?.parent(thread)
}

/// One recognized chat link, placed as this server holds it (`#3510`).
pub struct Linked {
    /// The target to mark: a Discord thread segment becomes its parent
    /// channel and thread where either a bridge snapshot or this server's
    /// filed thread names place it, and stays as written where neither does.
    pub target: crate::message_links::Target,
    /// The short reference the link is, `(kind, number)` with kind `email`
    /// or `thread`, where a snapshot numbered its message or thread.
    pub short: Option<(&'static str, u64)>,
}

/// Place `target` (`#3510 discord-short-links`).
///
/// Discord writes a thread reply's permalink with the THREAD as the channel
/// segment, exactly as this server's own copy-link does, while the page only
/// keeps a link whose channel it serves. Reading the segment back as a
/// channel therefore left every full Discord thread link external and whole,
/// however well the server knew the thread. A snapshot places it first,
/// because it also carries the number; a thread this run has read, or
/// one whose name the store held at startup, places it where no
/// snapshot reached this server. Neither source invents a parent, so a
/// thread no bridge numbered, this server hasn't read and the store
/// held no name for stays external rather than jumping to a guess. A top-level link needs no placing, and it
/// still earns its short number where a snapshot has one.
#[must_use]
pub fn linked(mut target: crate::message_links::Target) -> Linked {
    let refs = short_refs();
    if target.service == crate::message_links::Service::Discord && target.thread.is_none() {
        let segment = target.channel.clone();
        let parent = refs
            .thread_parent(&segment)
            .or_else(|| thread_parent(&segment))
            .filter(|parent| parent != &segment);
        if let Some(parent) = parent {
            target.channel = parent;
            // The root itself stands in the parent channel; a reply names
            // its thread, and a bare thread link opens the thread.
            target.thread =
                (target.message.as_deref() != Some(segment.as_str())).then_some(segment);
        }
    }
    let short = match (&target.message, &target.thread) {
        (Some(message), _) => refs
            .message_number(&target.channel, message)
            .map(|n| ("email", n)),
        (None, Some(thread)) => refs
            .thread_number(&target.channel, thread)
            .map(|n| ("thread", n)),
        _ => None,
    };
    Linked { target, short }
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
            fn parent(&self, thread: &str) -> Option<String> {
                let mut found = None;
                for (channel, held) in self.0.keys() {
                    if held == thread {
                        if found.as_ref().is_some_and(|held| held != channel) {
                            return None;
                        }
                        found = Some(channel.clone());
                    }
                }
                found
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

    /// Install a real source on this thread until drop (`#3510`): the
    /// map above hashes its entries into its stamp, which is exactly
    /// what would mask a production stamp that doesn't move, so a
    /// redraw test drives `ThreadNames` itself.
    pub fn install(source: Arc<dyn ThreadSlugs>) -> Self {
        Self(TEST_SLUGS.with(|cell| cell.replace(Some(source))))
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

#[cfg(test)]
mod tests {
    use super::{issue_template_problem, Reader, ShortRefs};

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
    #[test]
    fn a_received_snapshot_for_an_added_channel_joins_the_reader() {
        // `#3510`: the directory is scanned as it stands, so a file the
        // route wrote after startup counts, and its temporary neighbour
        // never does.
        let dir = std::env::temp_dir().join(format!("vt-received-3510-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("added.json"), FIXTURE).expect("snapshot");
        std::fs::write(dir.join("added.json.123"), "half").expect("neighbour");
        let reader = Reader {
            files: Vec::new(),
            received_dir: Some(dir.clone()),
            issue_url_template: None,
            stamps: Vec::new(),
            refs: std::sync::Arc::new(ShortRefs::default()),
        };
        assert_eq!(reader.files_now(), vec![dir.join("added.json")]);
        let refs = ShortRefs::parse(FIXTURE).expect("fixture");
        assert_eq!(
            refs.thread_parent("1700000000.000100").as_deref(),
            Some("C0123ABCD")
        );
        assert_eq!(
            refs.thread_number("C0123ABCD", "1700000000.000100"),
            Some(60)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
