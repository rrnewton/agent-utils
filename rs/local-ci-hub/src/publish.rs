//! Spool and git publication for ledger events.
//!
//! Three properties, mirroring the authority's publisher:
//!
//! 1. **A local event is never lost.** Every event lands in its local
//!    spool before any git operation, and its batch leaves the spool
//!    only after the commit carrying it is confirmed an ancestor of
//!    the freshly fetched branch. A push exit code is never that
//!    confirmation.
//! 2. **A concurrent publisher never costs a row.** A
//!    non-fast-forward push triggers an append-aware re-merge:
//!    published lines stay in place, only missing events append.
//!    Nothing is ever force-pushed or whole-file replaced.
//! 3. **No row is ever rewritten.** Every proposed shard is checked
//!    line-for-line against the published text before commit; a
//!    non-extension refuses.
//!
//! Published batches move to a `published/` retained subdirectory
//! instead of being deleted, so the producing checkout keeps seeing
//! its own rows until its next sync; a later publish reaps retained
//! batches the fetched authority already carries. Journal-recovery
//! split publication (the authority's lock plus durable journal) is
//! deliberately out of scope here: the local spool plus flock
//! achieves the same never-lost property for this store's events.

use crate::event::RawEvent;
use crate::pyjson::dumps_sorted;
use crate::store::{
    parse_shard_part_path, shard_part_path, RefusalClass, StoreRefusal, SHARD_CEILING_BYTES,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Publication refusal (spool always retained).
pub type PublishResult<T> = std::result::Result<T, StoreRefusal>;

/// The stored line for one logical event: canonical dict-view bytes.
fn canonical_line_text(value: &crate::pyjson::PyValue) -> String {
    String::from_utf8_lossy(&crate::digest::canonical_event_bytes(value)).into_owned()
}

fn refused(message: impl Into<String>) -> StoreRefusal {
    StoreRefusal::new(RefusalClass::BadRequest, message)
}

fn unavailable(message: impl Into<String>) -> StoreRefusal {
    StoreRefusal::new(RefusalClass::Unavailable, message)
}

/// Canonical spool batch file name.
pub fn spool_file_name(team: &str, host: &str, month: &str, batch_id: &str) -> String {
    format!("{team}__{host}__{month}__{batch_id}.jsonl")
}

fn new_batch_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}", std::process::id(), nanos)
}

/// The one canonical event-id key: the id must be a JSON string.
/// Anything else (a number, an object, an absent id) refuses by
/// name — two different non-string ids must never collapse onto
/// one key and hide each other.
pub fn event_id_key(event: &RawEvent) -> PublishResult<String> {
    match event.get("event_id") {
        Some(crate::pyjson::PyValue::Str(id)) if !id.is_empty() => Ok(id.clone()),
        _ => Err(refused(
            "event_id must be a non-empty string; spool retained",
        )),
    }
}

/// Whether one path component (team/host) is usable for shard
/// routing and spool batch names. A leading or trailing `_` is
/// refused as well as `__`: batch names join components with
/// `__`, so `a_` + `h` would write `a___h__...`, which a reader
/// splitting on `__` mis-parses as team `a`, host `_h` — the
/// wrong shard. Refusing edge underscores makes the encoding
/// unambiguous.
pub(crate) fn valid_route_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(['/', '\\'])
        && !value.contains("__")
        && !value.starts_with('_')
        && !value.ends_with('_')
        && value != ".."
        && value != "."
}

/// Whether `value` is exactly a `YYYY-MM` month.
pub(crate) fn valid_month(value: &str) -> bool {
    value.len() == 7
        && value.as_bytes()[4] == b'-'
        && value
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 4 || b.is_ascii_digit())
}

/// Validate one path component (team/host) for shard routing.
fn route_component(event: &RawEvent, key: &str) -> PublishResult<String> {
    match event.get_str(key) {
        Some(value) if valid_route_component(value) => Ok(value.to_owned()),
        _ => Err(refused(format!(
            "event has no usable {key} for shard routing; spool retained"
        ))),
    }
}

/// (team, host, month) routing for one event, fully validated:
/// path components are single safe segments and the month is the
/// `YYYY-MM` prefix of a well-formed `emitted_at`.
pub fn route_key(event: &RawEvent) -> PublishResult<GroupKey> {
    let team = route_component(event, "team")?;
    let host = route_component(event, "host")?;
    let emitted = event.get_str("emitted_at").unwrap_or("");
    let month = emitted.get(..7).filter(|m| valid_month(m));
    match month {
        Some(month) => Ok((team, host, month.to_owned())),
        None => Err(refused(
            "event has no usable emitted_at month for shard routing; spool retained",
        )),
    }
}

fn sync_dir(dir: &Path) -> PublishResult<()> {
    let file =
        std::fs::File::open(dir).map_err(|e| unavailable(format!("spool dir sync failed: {e}")))?;
    file.sync_all()
        .map_err(|e| unavailable(format!("spool dir sync failed: {e}")))
}

/// Durably record events in the spool before any git work, grouped
/// by validated (team, host, month): one immutable batch per group
/// (written as `.tmp`, fsynced, renamed into view, directory
/// fsynced). A bad envelope, a non-string event id, or an unusable
/// routing field refuses the whole call before anything is written.
/// Returns the batch paths in key order.
pub fn spool(spool_dir: &Path, events: &[RawEvent]) -> PublishResult<Vec<PathBuf>> {
    if events.is_empty() {
        return Err(refused("refusing to spool an empty batch"));
    }
    let mut groups: BTreeMap<GroupKey, Vec<&RawEvent>> = BTreeMap::new();
    for event in events {
        crate::event::parse_line(&event.line).map_err(|r| refused(format!("{r}")))?;
        event_id_key(event)?;
        groups.entry(route_key(event)?).or_default().push(event);
    }
    std::fs::create_dir_all(spool_dir)
        .map_err(|e| unavailable(format!("spool dir {} unusable: {e}", spool_dir.display())))?;
    let mut written: Vec<PathBuf> = Vec::new();
    for ((team, host, month), group) in &groups {
        let target = spool_dir.join(spool_file_name(team, host, month, &new_batch_id()));
        let temporary = target.with_extension("tmp");
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|e| unavailable(format!("spool write failed: {e}")))?;
            for event in group {
                let line = canonical_line_text(&event.value);
                file.write_all(line.as_bytes())
                    .and_then(|()| file.write_all(b"\n"))
                    .map_err(|e| unavailable(format!("spool write failed: {e}")))?;
            }
            file.sync_all()
                .map_err(|e| unavailable(format!("spool sync failed: {e}")))?;
        }
        std::fs::rename(&temporary, &target)
            .map_err(|e| unavailable(format!("spool rename failed: {e}")))?;
        written.push(target);
    }
    sync_dir(spool_dir)?;
    Ok(written)
}

/// Retained (published, awaiting producer durability) batch dir.
pub fn retained_dir(spool_dir: &Path) -> PathBuf {
    spool_dir.join("published")
}

type GroupKey = (String, String, String);

/// Byte lines of one shard (terminators kept).
type ByteLines = Vec<Vec<u8>>;

/// One planned part write: (path, published bytes, merged bytes).
type PlannedPart = (String, Vec<u8>, Vec<u8>);

/// One spool snapshot: pending events by shard key, batch files.
type SpoolSnapshot = (BTreeMap<GroupKey, Vec<RawEvent>>, Vec<PathBuf>);

fn snapshot_dir(dir: &Path) -> PublishResult<SpoolSnapshot> {
    let mut pending: BTreeMap<GroupKey, Vec<RawEvent>> = BTreeMap::new();
    let mut files: Vec<PathBuf> = Vec::new();
    if !dir.is_dir() {
        return Ok((pending, files));
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| unavailable(format!("spool unreadable: {e}")))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = name.strip_suffix(".jsonl").unwrap_or(&name);
        let parts: Vec<&str> = stem.split("__").collect();
        // Validate the parsed key with the same rules spool()
        // writes under: a name whose components could only have
        // come from an ambiguous join (for example `a___h__...`,
        // which splits to team `a`, host `_h`) refuses here
        // instead of routing its events to the wrong shard.
        if (parts.len() != 4 && parts.len() != 3)
            || !valid_route_component(parts[0])
            || !valid_route_component(parts[1])
            || !valid_month(parts[2])
            || (parts.len() == 4 && (parts[3].is_empty() || parts[3].contains(['/', '\\'])))
        {
            return Err(refused(format!("unrecognised spool batch name: {name}")));
        }
        let key = (
            parts[0].to_owned(),
            parts[1].to_owned(),
            parts[2].to_owned(),
        );
        let text = std::fs::read_to_string(&path)
            .map_err(|e| unavailable(format!("spool batch {name} unreadable: {e}")))?;
        let mut events = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            events
                .push(crate::event::parse_line(line).map_err(|r| refused(format!("{name}: {r}")))?);
        }
        pending.entry(key).or_default().extend(events);
        files.push(path);
    }
    for events in pending.values_mut() {
        let unioned =
            crate::event::union(std::mem::take(events)).map_err(|r| refused(format!("{r}")))?;
        *events = unioned;
    }
    Ok((pending, files))
}

/// Every pending event keyed by (team, host, month), unioned.
pub fn spooled(spool_dir: &Path) -> PublishResult<BTreeMap<GroupKey, Vec<RawEvent>>> {
    Ok(snapshot_dir(spool_dir)?.0)
}

/// Retained (published but not yet durable for the producer) events.
pub fn retained(spool_dir: &Path) -> PublishResult<BTreeMap<GroupKey, Vec<RawEvent>>> {
    Ok(snapshot_dir(&retained_dir(spool_dir))?.0)
}

/// Append-only check: violations as codes; empty means `new_text`
/// is `old_text`'s lines untouched followed by new ones.
pub fn verify_append_only(old: &[u8], new: &[u8]) -> Vec<&'static str> {
    fn lines(bytes: &[u8]) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
        if out.last().is_some_and(|last| last.is_empty()) {
            out.pop();
        }
        out
    }
    let old_lines = lines(old);
    let new_lines = lines(new);
    let mut codes: Vec<&'static str> = Vec::new();
    if new_lines.len() < old_lines.len() {
        codes.push("deleted-line");
    }
    for (index, old_line) in old_lines.iter().enumerate() {
        if index >= new_lines.len() {
            if !codes.contains(&"deleted-line") {
                codes.push("deleted-line");
            }
            break;
        }
        if new_lines[index] != *old_line {
            codes.push("rewritten-line");
            break;
        }
    }
    codes
}

fn split_keep(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0_usize;
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' {
            out.push(&bytes[start..=i]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        out.push(&bytes[start..]);
    }
    out
}

fn line_body(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

/// Append-aware merge: published lines stay put, new events go
/// after them. An event already present (same canonical body) is
/// not re-appended; the same id with a different body refuses.
/// Returns (published lines, new lines).
pub fn merge_lines(remote: &[u8], events: &[RawEvent]) -> PublishResult<(ByteLines, ByteLines)> {
    if !remote.is_empty() && !remote.ends_with(b"\n") {
        return Err(refused(
            "remote shard's final line is truncated; refusing to append",
        ));
    }
    let remote_lines: Vec<Vec<u8>> = split_keep(remote)
        .into_iter()
        .filter(|l| !line_body(l).iter().all(|b| b.is_ascii_whitespace()))
        .map(<[u8]>::to_vec)
        .collect();
    let mut have: std::collections::BTreeSet<Vec<u8>> =
        remote_lines.iter().map(|l| line_body(l).to_vec()).collect();
    let mut have_by_id: BTreeMap<String, String> = BTreeMap::new();
    for line in &remote_lines {
        let text = String::from_utf8_lossy(line_body(line));
        let parsed = crate::expand::expand_line(&text, &crate::expand::NoEvidence)
            .map_err(|r| refused(format!("{r}")))?;
        have_by_id.insert(
            parsed.get_str("event_id").unwrap_or("").to_owned(),
            dumps_sorted(&parsed.value),
        );
    }
    let mut additions: Vec<Vec<u8>> = Vec::new();
    for event in events {
        let canonical = dumps_sorted(&event.value);
        let event_id = event_id_key(event)?;
        if let Some(prior) = have_by_id.get(&event_id) {
            if *prior != canonical {
                return Err(refused(format!(
                    "event_id {event_id:?} is already published with a different body"
                )));
            }
            continue;
        }
        let mut line = canonical_line_text(&event.value).into_bytes();
        if have.contains(&line) {
            continue;
        }
        have.insert(line.clone());
        have_by_id.insert(event_id, canonical);
        line.push(b'\n');
        additions.push(line);
    }
    Ok((remote_lines, additions))
}

/// Full merged shard bytes for `events` over `remote`.
pub fn merge_shard(remote: &[u8], events: &[RawEvent]) -> PublishResult<Vec<u8>> {
    let (remote_lines, additions) = merge_lines(remote, events)?;
    let mut out: Vec<u8> = Vec::new();
    for line in remote_lines.iter().chain(additions.iter()) {
        out.extend_from_slice(line);
    }
    Ok(out)
}

struct GitOut {
    status: std::process::ExitStatus,
    /// Raw stdout bytes: shard contents must never pass through a
    /// lossy text decode before byte comparison or merge.
    stdout: Vec<u8>,
    stderr: String,
}

impl GitOut {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

fn git(
    repo: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    input: Option<&str>,
) -> PublishResult<GitOut> {
    use std::io::Write;
    let mut command = Command::new("git");
    crate::store::clear_git_env(&mut command);
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| unavailable(format!("git unavailable: {e}")))?;
    if let Some(input) = input {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| unavailable(format!("git failed: {e}")))?;
    Ok(GitOut {
        status: output.status,
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn git_ok(
    repo: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    input: Option<&str>,
) -> PublishResult<GitOut> {
    let out = git(repo, args, env, input)?;
    if !out.status.success() {
        let detail = if !out.stderr.trim().is_empty() {
            out.stderr.trim().to_owned()
        } else {
            out.text().trim().to_owned()
        };
        return Err(unavailable(format!(
            "git {} failed: {detail}",
            args.first().copied().unwrap_or("")
        )));
    }
    Ok(out)
}

struct CheckoutLock {
    // Held for its flock only; dropping closes the descriptor and
    // releases the lock.
    _file: std::fs::File,
}

fn checkout_lock(repo: &Path, lock_wait: std::time::Duration) -> PublishResult<CheckoutLock> {
    let git_dir_out = git_ok(repo, &["rev-parse", "--absolute-git-dir"], &[], None)?;
    let git_dir = PathBuf::from(git_dir_out.text().trim().to_owned());
    let path = git_dir.join("ci-hub-ledger-publisher.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| unavailable(format!("publisher lock unusable: {e}")))?;
    // Backstop only, not a progress budget: a live holder is
    // doing real publish work (a dead holder's flock is released
    // by the kernel). The wait is configurable because how long
    // a publisher may legitimately run is a deployment choice;
    // hot-host tests pass a large one rather than production
    // silently inheriting a test-driven default.
    let Some(deadline) = std::time::Instant::now().checked_add(lock_wait) else {
        return Err(refused(
            "publisher checkout lock wait is too large; spool retained",
        ));
    };
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(CheckoutLock { _file: file }),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(refused(
                        "publisher checkout transaction lock timed out; spool retained",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => {
                return Err(unavailable(format!("publisher lock failed: {error}")));
            }
        }
    }
}

fn root_commits(repo: &Path, refs: &[String]) -> std::collections::BTreeSet<String> {
    for reference in refs {
        if let Ok(out) = git(repo, &["rev-list", "--max-parents=0", reference], &[], None) {
            if out.status.success() && !out.text().trim().to_owned().is_empty() {
                return out.text().split_whitespace().map(str::to_owned).collect();
            }
        }
    }
    std::collections::BTreeSet::new()
}

fn require_source_repository(
    repo: &Path,
    source_root: Option<&Path>,
    remote: &str,
    branch: &str,
) -> PublishResult<()> {
    let Some(source_root) = source_root else {
        return Ok(());
    };
    let source_root = source_root
        .canonicalize()
        .map_err(|e| unavailable(format!("source root unusable: {e}")))?;
    let top_of = |dir: &Path| -> Option<PathBuf> {
        git(dir, &["rev-parse", "--show-toplevel"], &[], None)
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(o.text().trim().to_owned()))
            .and_then(|p| p.canonicalize().ok())
    };
    if let (Some(repo_top), Some(source_top)) = (top_of(repo), top_of(&source_root)) {
        if repo_top == source_top || repo_top.starts_with(&source_top) {
            return Err(refused(
                "publisher checkout is the shared producer parent; use a dedicated clone or slot",
            ));
        }
    }
    if repo == source_root {
        return Err(refused(
            "publisher checkout is the shared producer parent; use a dedicated clone or slot",
        ));
    }
    let branch_ref = format!("refs/remotes/{remote}/{branch}");
    let theirs = root_commits(repo, &[branch_ref.clone(), "HEAD".into()]);
    let ours = root_commits(&source_root, &["HEAD".into(), branch_ref]);
    if ours.is_empty() || theirs.is_empty() || ours.is_disjoint(&theirs) {
        return Err(refused(format!(
            "publisher checkout {} shares no root commit with the ledger source {}; \
             it is a DIFFERENT repository",
            repo.display(),
            source_root.display()
        )));
    }
    Ok(())
}

/// How the push half of publication happens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Plain `git push <remote> HEAD:refs/heads/<branch>`.
    Direct,
    /// A serialized-writer command run as `<argv...> publish <commit>`
    /// in the checkout (the authority's parent-main writer shape).
    SerializedWriter(Vec<String>),
}

/// One publication's configuration.
#[derive(Clone, Debug)]
pub struct PublishConfig {
    /// Dedicated clean checkout of the ledger repository.
    pub repo: PathBuf,
    /// Local spool directory.
    pub spool_dir: PathBuf,
    /// Producing source root the checkout must not be (and must
    /// share history with), when known.
    pub source_root: Option<PathBuf>,
    /// Remote name.
    pub remote: String,
    /// Branch name.
    pub branch: String,
    /// Publish attempts before giving up with the spool intact.
    pub attempts: usize,
    /// Push transport.
    pub transport: Transport,
    /// How long to wait for the publisher checkout flock before
    /// refusing with the spool retained (default 60 s).
    pub lock_wait: std::time::Duration,
    /// Committer/author identity (never inherited from config).
    pub identity_name: String,
    /// Committer/author email.
    pub identity_email: String,
    /// One final commit-message attribution line, when required.
    pub attribution: Option<String>,
}

impl Default for PublishConfig {
    fn default() -> Self {
        Self {
            repo: PathBuf::new(),
            spool_dir: PathBuf::new(),
            source_root: None,
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
            attempts: 5,
            transport: Transport::Direct,
            lock_wait: std::time::Duration::from_secs(60),
            identity_name: "local-ci-hub".to_owned(),
            identity_email: "local-ci-hub@localhost".to_owned(),
            attribution: None,
        }
    }
}

/// The publish evidence report (never a bare boolean).
#[derive(Clone, Debug, PartialEq)]
pub struct PublishReport {
    /// Events newly published.
    pub published: usize,
    /// The commit written, when any.
    pub commit: Option<String>,
    /// Attempts the push needed.
    pub attempts: usize,
    /// Shard paths written.
    pub shards: Vec<String>,
    /// Nothing-new explanation, when nothing published.
    pub note: Option<String>,
    /// Batches retained (published, awaiting producer durability).
    pub retained: usize,
    /// Retained batches reaped at the start of this run.
    pub reaped_retained: usize,
    /// Batch names left spooled (changed while publishing).
    pub left_spooled: Vec<String>,
}

fn read_remote_shard(repo: &Path, ref_: &str, rel: &str) -> PublishResult<Vec<u8>> {
    let out = git(repo, &["show", &format!("{ref_}:{rel}")], &[], None)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    // A missing path at the ref is an empty shard; a present path
    // whose read failed refuses.
    let probe = git(
        repo,
        &["cat-file", "-e", &format!("{ref_}:{rel}")],
        &[],
        None,
    )?;
    if !probe.status.success() {
        Ok(Vec::new())
    } else {
        Err(unavailable(format!(
            "{rel}: cannot read the published shard at {ref_}: {}",
            out.stderr.trim()
        )))
    }
}

fn month_parts_at(
    repo: &Path,
    ref_: &str,
    team: &str,
    host: &str,
    month: &str,
) -> PublishResult<Vec<String>> {
    let dir = format!("ledger/{team}/{host}");
    let out = git_ok(
        repo,
        &[
            "ls-tree",
            "-r",
            "--full-tree",
            "--name-only",
            "-z",
            ref_,
            "--",
            &format!("{dir}/"),
        ],
        &[],
        None,
    )?;
    let mut files: Vec<String> = out
        .text()
        .split('\0')
        .filter(|name| !name.is_empty())
        .filter(|name| {
            parse_shard_part_path(name)
                .is_some_and(|(t, h, m, _)| t == team && h == host && m == month)
        })
        .map(str::to_owned)
        .collect();
    files.sort();
    Ok(files)
}

/// Plan one month: returns `(path, published bytes, merged bytes)`
/// per touched part, rolling at the ceiling.
fn plan_month(
    repo: &Path,
    ref_: &str,
    team: &str,
    host: &str,
    month: &str,
    events: &[RawEvent],
) -> PublishResult<Vec<PlannedPart>> {
    let month_files = month_parts_at(repo, ref_, team, host, month)?;
    let mut part = month_files
        .iter()
        .filter_map(|f| parse_shard_part_path(f).map(|(_, _, _, p)| p))
        .max()
        .unwrap_or(0);
    let mut published: Vec<u8> = Vec::new();
    let mut skip_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut want: BTreeMap<String, String> = BTreeMap::new();
    for e in events {
        want.insert(event_id_key(e)?, dumps_sorted(&e.value));
    }
    for name in &month_files {
        let bytes = read_remote_shard(repo, ref_, name)?;
        let parsed_part = parse_shard_part_path(name)
            .map(|(_, _, _, p)| p)
            .unwrap_or(0);
        if parsed_part == part {
            published = bytes.clone();
        }
        if bytes.is_empty() {
            continue;
        }
        if !bytes.ends_with(b"\n") {
            return Err(refused(format!(
                "{name}: final line is truncated; spool retained"
            )));
        }
        for raw in bytes.split(|b| *b == b'\n') {
            if raw.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            let line = String::from_utf8_lossy(raw);
            let event = crate::expand::expand_line(&line, &crate::expand::NoEvidence)
                .map_err(|r| refused(format!("{r}")))?;
            let event_id = event.get_str("event_id").unwrap_or("").to_owned();
            if let Some(body) = want.get(&event_id) {
                if *body == dumps_sorted(&event.value) {
                    skip_ids.insert(event_id);
                } else {
                    return Err(refused(format!(
                        "{name}: event_id {event_id:?} is already published with a different body; spool retained"
                    )));
                }
            }
        }
    }
    let fresh_owned: Vec<RawEvent> = events
        .iter()
        .filter(|e| !skip_ids.contains(e.get_str("event_id").unwrap_or("")))
        .cloned()
        .collect();
    let (remote_lines, additions) = merge_lines(&published, &fresh_owned)?;
    let mut path = shard_part_path(team, host, month, part);
    let mut size: u64 = remote_lines.iter().map(|l| l.len() as u64).sum();
    let mut planned: Vec<(String, Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    let mut lines = remote_lines;
    let mut current = published;
    for line in additions {
        let width = line.len() as u64;
        if width > SHARD_CEILING_BYTES {
            return Err(refused(format!(
                "{path}: one row is {width} bytes, over the shard ceiling; spool retained"
            )));
        }
        if size + width > SHARD_CEILING_BYTES {
            planned.push((path, current, std::mem::take(&mut lines)));
            part += 1;
            if part > 9999 {
                return Err(refused(
                    "ledger shard part namespace exhausted; spool retained",
                ));
            }
            path = shard_part_path(team, host, month, part);
            current = Vec::new();
            lines = Vec::new();
            size = 0;
        }
        lines.push(line);
        size += width;
    }
    planned.push((path, current, lines));
    Ok(planned
        .into_iter()
        .map(|(path, old, body)| {
            let mut merged: Vec<u8> = Vec::new();
            for line in &body {
                merged.extend_from_slice(line);
            }
            (path, old, merged)
        })
        .collect())
}

/// Restore the publisher checkout to the fetched branch tip after
/// a refusal partway through an attempt. Without this, written or
/// staged files (or an unpushed commit) stay behind and every
/// later run refuses as "not clean" instead of for the real
/// reason. Best-effort: the caller still reports the refusal and
/// the spool is retained either way.
fn reset_checkout(repo: &Path, branch_ref: &str, env: &[(&str, &str)]) {
    let _ = git(repo, &["checkout", "-f", "--detach", branch_ref], env, None);
    let _ = git(repo, &["clean", "-fd", "--", "ledger"], env, None);
}

/// Publish the spool: drain only once ancestry proves it.
pub fn publish(config: &PublishConfig) -> PublishResult<PublishReport> {
    let repo = config
        .repo
        .canonicalize()
        .map_err(|e| unavailable(format!("publisher checkout unusable: {e}")))?;
    let spool_dir = config.spool_dir.clone();
    require_source_repository(
        &repo,
        config.source_root.as_deref(),
        &config.remote,
        &config.branch,
    )?;
    if let Transport::SerializedWriter(_) = &config.transport {
        if config.remote != "origin" || config.branch != "main" {
            return Err(refused("serialized publication requires origin/main"));
        }
        match &config.attribution {
            Some(line) if !line.is_empty() && !line.contains('\n') => {}
            _ => {
                return Err(refused(
                    "serialized publication requires one final attribution line",
                ))
            }
        }
    }
    let identity_env: Vec<(&str, &str)> = vec![
        ("GIT_AUTHOR_NAME", config.identity_name.as_str()),
        ("GIT_AUTHOR_EMAIL", config.identity_email.as_str()),
        ("GIT_COMMITTER_NAME", config.identity_name.as_str()),
        ("GIT_COMMITTER_EMAIL", config.identity_email.as_str()),
    ];
    let _lock = checkout_lock(&repo, config.lock_wait)?;
    require_source_repository(
        &repo,
        config.source_root.as_deref(),
        &config.remote,
        &config.branch,
    )?;
    let status = git_ok(&repo, &["status", "--porcelain"], &[], None)?;
    if !status.text().trim().to_owned().is_empty() {
        return Err(refused("publisher checkout is not clean"));
    }
    let reaped = reap_retained(&spool_dir, &repo, &config.remote, &config.branch).unwrap_or(0);
    let (pending, snapshot_files) = snapshot_dir(&spool_dir)?;
    let read_bytes: BTreeMap<PathBuf, Option<Vec<u8>>> = snapshot_files
        .iter()
        .map(|p| (p.clone(), std::fs::read(p).ok()))
        .collect();
    if pending.is_empty() {
        return Ok(PublishReport {
            published: 0,
            commit: None,
            attempts: 0,
            shards: Vec::new(),
            note: Some("nothing spooled".to_owned()),
            retained: 0,
            reaped_retained: reaped,
            left_spooled: Vec::new(),
        });
    }
    // Validate envelopes before touching git state beyond reads.
    for events in pending.values() {
        for event in events {
            crate::event::parse_line(&event.line).map_err(|r| refused(format!("{r}")))?;
        }
    }
    let branch_ref = format!("refs/remotes/{}/{}", config.remote, config.branch);
    let mut last_error = String::new();
    for attempt in 1..=config.attempts.max(1) {
        git_ok(
            &repo,
            &["fetch", &config.remote, &config.branch],
            &identity_env,
            None,
        )
        .map_err(|mut e| {
            e.message = format!(
                "cannot prepare published branch; spool retained: {}",
                e.message
            );
            e
        })?;
        git_ok(
            &repo,
            &[
                "checkout",
                "--no-recurse-submodules",
                "--detach",
                &branch_ref,
            ],
            &identity_env,
            None,
        )
        .map_err(|mut e| {
            e.message = format!(
                "cannot prepare published branch; spool retained: {}",
                e.message
            );
            e
        })?;
        let mut writes: Vec<(String, Vec<u8>)> = Vec::new();
        let mut planned_all: Vec<(String, Vec<u8>, Vec<u8>)> = Vec::new();
        let mut primary_count = 0_usize;
        for ((team, host, month), events) in &pending {
            primary_count += events.len();
            for (rel, remote_text, merged) in
                plan_month(&repo, &branch_ref, team, host, month, events)?
            {
                let violations = verify_append_only(&remote_text, &merged);
                if !violations.is_empty() {
                    return Err(refused(format!(
                        "{rel}: merge would violate append-only {violations:?}"
                    )));
                }
                if merged.len() as u64 > SHARD_CEILING_BYTES && merged != remote_text {
                    return Err(refused(format!(
                        "{rel}: part would be {} bytes, over the shard ceiling; spool retained",
                        merged.len()
                    )));
                }
                if merged != remote_text {
                    planned_all.push((rel.clone(), remote_text, merged.clone()));
                    writes.push((rel, merged));
                }
            }
        }
        if writes.is_empty() {
            let left = drain(&spool_dir, &snapshot_files, &read_bytes)?;
            return Ok(PublishReport {
                published: 0,
                commit: None,
                attempts: attempt,
                shards: Vec::new(),
                note: Some("all events already published".to_owned()),
                retained: snapshot_files.len() - left.len(),
                reaped_retained: reaped,
                left_spooled: left,
            });
        }
        let mut rels: Vec<String> = Vec::new();
        for (rel, text) in &writes {
            let target = repo.join(rel);
            let write_result = target
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&target, text));
            if let Err(e) = write_result {
                reset_checkout(&repo, &branch_ref, &identity_env);
                return Err(unavailable(format!("publisher write failed: {e}")));
            }
            rels.push(rel.clone());
        }
        let pathspec = rels
            .iter()
            .map(|rel| format!("{rel}\0"))
            .collect::<String>();
        if let Err(e) = git_ok(
            &repo,
            &["add", "--pathspec-from-file=-", "--pathspec-file-nul"],
            &identity_env,
            Some(&pathspec),
        ) {
            reset_checkout(&repo, &branch_ref, &identity_env);
            return Err(e);
        }
        // Verify the STAGED blobs (git show :path), not in-memory
        // text: eol attributes or clean filters must not sneak a
        // rewrite past the append-only check. A refusal here must
        // not wedge the checkout: reset it first, or every later
        // run refuses as "not clean".
        let staged_check = (|| -> PublishResult<()> {
            for (rel, remote_bytes, merged) in &planned_all {
                let staged = git(&repo, &["show", &format!(":{rel}")], &[], None)?;
                if !staged.status.success() {
                    return Err(refused(format!(
                        "{rel}: cannot read the staged blob to verify it; spool retained"
                    )));
                }
                let staged_ref: &[u8] = staged.stdout.as_slice();
                let violations = verify_append_only(remote_bytes, staged_ref);
                if !violations.is_empty() || staged_ref != merged.as_slice() {
                    return Err(refused(format!(
                        "{rel}: staged blob would violate append-only {violations:?}"
                    )));
                }
            }
            Ok(())
        })();
        if let Err(error) = staged_check {
            reset_checkout(&repo, &branch_ref, &identity_env);
            return Err(error);
        }
        let subject = format!("ledger: append {primary_count} event(s)");
        let message = match &config.attribution {
            Some(line) => format!("{subject}\n\n{line}"),
            None => subject,
        };
        if let Err(e) = git_ok(
            &repo,
            &[
                "commit",
                "-q",
                "-m",
                &message,
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &identity_env,
            Some(&pathspec),
        ) {
            reset_checkout(&repo, &branch_ref, &identity_env);
            return Err(e);
        }
        let commit = match git_ok(&repo, &["rev-parse", "HEAD"], &[], None) {
            Ok(out) => out.text().trim().to_owned(),
            Err(e) => {
                reset_checkout(&repo, &branch_ref, &identity_env);
                return Err(e);
            }
        };
        // Verify the COMMITTED blobs, not only the index: commit
        // hooks/filters could still rewrite bytes after staging.
        let committed_check = (|| -> PublishResult<()> {
            for (rel, remote_bytes, merged) in &planned_all {
                let committed = git(&repo, &["show", &format!("HEAD:{rel}")], &[], None)?;
                if !committed.status.success() {
                    return Err(refused(format!(
                        "{rel}: cannot read the committed blob to verify it; spool retained"
                    )));
                }
                let violations = verify_append_only(remote_bytes, &committed.stdout);
                if !violations.is_empty() || committed.stdout != *merged {
                    return Err(refused(format!(
                        "{rel}: committed blob would violate append-only {violations:?}; spool retained"
                    )));
                }
            }
            Ok(())
        })();
        if let Err(error) = committed_check {
            reset_checkout(&repo, &branch_ref, &identity_env);
            return Err(error);
        }
        let pushed = match &config.transport {
            Transport::Direct => git(
                &repo,
                &[
                    "push",
                    &config.remote,
                    &format!("HEAD:refs/heads/{}", config.branch),
                ],
                &identity_env,
                None,
            )?,
            Transport::SerializedWriter(argv) => {
                let (program, rest) = argv
                    .split_first()
                    .ok_or_else(|| refused("serialized writer command is empty"))?;
                let mut command = Command::new(program);
                // Same GIT_* hygiene as git(): an inherited GIT_DIR
                // would redirect the writer's own git work.
                crate::store::clear_git_env(&mut command);
                let output = command
                    .args(rest)
                    .args(["publish", &commit])
                    .current_dir(&repo)
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| unavailable(format!("serialized writer unavailable: {e}")))?;
                GitOut {
                    status: output.status,
                    stdout: output.stdout,
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                }
            }
        };
        if pushed.status.success() {
            git_ok(
                &repo,
                &["fetch", &config.remote, &config.branch],
                &identity_env,
                None,
            )
            .map_err(|e| {
                refused(format!(
                    "cannot confirm publication; spool retained: {}",
                    e.message
                ))
            })?;
            let ancestry = git(
                &repo,
                &["merge-base", "--is-ancestor", &commit, &branch_ref],
                &[],
                None,
            )?;
            if ancestry.status.success() {
                let left = drain(&spool_dir, &snapshot_files, &read_bytes)?;
                return Ok(PublishReport {
                    published: primary_count,
                    commit: Some(commit),
                    attempts: attempt,
                    shards: rels,
                    note: None,
                    retained: snapshot_files.len() - left.len(),
                    reaped_retained: reaped,
                    left_spooled: left,
                });
            }
            last_error =
                "push reported success but the commit is not an ancestor of the branch".to_owned();
            continue;
        }
        last_error = {
            let detail = pushed.stderr.trim();
            if detail.is_empty() {
                pushed.text().trim().to_owned().to_owned()
            } else {
                detail.to_owned()
            }
        };
        // Non-fast-forward: loop re-reads and re-merges, preserving
        // every remote line. Restore the checkout first.
        reset_checkout(&repo, &branch_ref, &identity_env);
    }
    Err(refused(format!(
        "gave up after {} attempts; spool retained. last error: {last_error}",
        config.attempts.max(1)
    )))
}

/// Move proven batches to retained/ (changed batches stay).
fn drain(
    spool_dir: &Path,
    paths: &[PathBuf],
    read_bytes: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> PublishResult<Vec<String>> {
    let retained = retained_dir(spool_dir);
    std::fs::create_dir_all(&retained)
        .map_err(|e| unavailable(format!("retained dir unusable: {e}")))?;
    let mut left: Vec<String> = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let current = std::fs::read(path).ok();
        let unchanged =
            read_bytes.get(path).cloned().flatten().is_some() && current == read_bytes[path];
        if !unchanged {
            left.push(name);
            continue;
        }
        match std::fs::rename(path, retained.join(&name)) {
            Ok(()) => {}
            Err(_) => {
                // A same-named retained batch already holds these bytes.
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(left)
}

/// Drop retained batches whose events are all in the fetched
/// authority. Best-effort: retention cleanup never fails a publish.
fn reap_retained(
    spool_dir: &Path,
    repo: &Path,
    remote: &str,
    branch: &str,
) -> PublishResult<usize> {
    let dir = retained_dir(spool_dir);
    if !dir.is_dir() {
        return Ok(0);
    }
    let branch_ref = format!("refs/remotes/{remote}/{branch}");
    let mut published_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let out = git(
        repo,
        &["ls-tree", "-r", "--name-only", &branch_ref, "--", "ledger/"],
        &[],
        None,
    )?;
    if out.status.success() {
        for rel in out
            .text()
            .lines()
            .filter(|l| crate::store::is_shard_path(l))
        {
            if let Ok(bytes) = read_remote_shard(repo, &branch_ref, rel) {
                let text = String::from_utf8_lossy(&bytes);
                for line in text.lines() {
                    if let Some(id) = crate::store::event_id_of_line(line) {
                        published_ids.insert(id);
                    }
                }
            }
        }
    }
    let mut reaped = 0_usize;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let ids: Vec<String> = text
                .lines()
                .filter_map(crate::store::event_id_of_line)
                .collect();
            if !ids.is_empty()
                && ids.iter().all(|id| published_ids.contains(id))
                && std::fs::remove_file(&path).is_ok()
            {
                reaped += 1;
            }
        }
    }
    Ok(reaped)
}

#[cfg(test)]
mod tests {
    use super::*;

    // process::id() alone collides across the PID namespaces of
    // concurrent gate boxes sharing /tmp; add nanosecond entropy
    // like the integration fixtures do.
    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "local-ci-hub-{tag}-{}",
            std::process::id()
                ^ (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u32)
                    .unwrap_or(0))
        ))
    }

    fn event(id: &str, emitted: &str) -> RawEvent {
        let line = format!(
            "{{\"event_id\":\"{id}\",\"event_type\":\"run.result\",\"schema\":\"validate-ledger/v1\",\
             \"emitted_at\":\"{emitted}\",\"team\":\"team-a\",\"host\":\"host-1\",\
             \"producer\":{{\"source\":\"observed\"}},\"commit\":\"{}\",\"outcome\":\"pass\"}}",
            "a".repeat(40)
        );
        crate::event::parse_line(&line).expect("valid event")
    }

    #[test]
    fn verify_append_only_is_pure_prefix() {
        assert!(verify_append_only(b"a\nb\n", b"a\nb\nc\n").is_empty());
        assert_eq!(verify_append_only(b"a\nb\n", b"a\n"), vec!["deleted-line"]);
        assert_eq!(
            verify_append_only(b"a\nb\n", b"a\nx\nb\n"),
            vec!["rewritten-line"]
        );
    }

    #[test]
    fn non_string_event_id_refuses_before_any_write() {
        let dir = temp_dir("spool-id");
        let _ = std::fs::remove_dir_all(&dir);
        // Build the numeric-id event by mutation so the refusal
        // under test is spool's, whatever the envelope parser does
        // with such a line.
        let numeric_id = |id: &str| {
            let mut event = event(id, "2026-11-01T00:00:00Z");
            if let crate::pyjson::PyValue::Object(pairs) = &mut event.value {
                for (key, value) in pairs.iter_mut() {
                    if key == "event_id" {
                        *value = crate::pyjson::PyValue::Int(id.to_owned());
                    }
                }
            }
            event
        };
        let bad = numeric_id("123");
        let refused = event_id_key(&bad).expect_err("numeric id refuses by name");
        assert!(refused.message.contains("non-empty string"), "{refused}");
        assert!(spool(&dir, std::slice::from_ref(&bad)).is_err());
        assert!(!dir.exists(), "nothing was written");
        // The first review's loss scenario, at merge level: the
        // authority holds numeric 124, the spool holds 123 — the
        // merge refuses instead of keying both to one id and
        // draining 123 as if it were already published.
        let on_remote = numeric_id("124");
        let remote = canonical_line_text(&on_remote.value).into_bytes();
        let mut remote_line = remote.clone();
        remote_line.push(b'\n');
        assert!(
            merge_lines(&remote_line, std::slice::from_ref(&bad)).is_err(),
            "numeric-id events refuse at merge, never collapse onto one key"
        );
    }

    #[test]
    fn crlf_shard_bytes_survive_and_rewrite_detects() {
        // A CRLF authority line is preserved byte-for-byte, and
        // normalising it to LF reads as a rewrite, never an append.
        assert!(verify_append_only(b"a\r\nb\r\n", b"a\r\nb\r\nc\n").is_empty());
        assert_eq!(
            verify_append_only(b"a\r\nb\r\n", b"a\nb\nc\n"),
            vec!["rewritten-line"]
        );
        let stored = event("e1", "2026-11-01T00:00:00Z");
        let mut remote = canonical_line_text(&stored.value).into_bytes();
        remote.extend_from_slice(b"\r\n");
        let (lines, additions) = merge_lines(&remote, &[]).unwrap();
        assert_eq!(lines, vec![remote]);
        assert!(additions.is_empty());
    }

    #[test]
    fn route_refuses_traversal_and_missing_month() {
        let dir = temp_dir("route");
        let _ = std::fs::remove_dir_all(&dir);
        let mut traversal = event("e1", "2026-11-01T00:00:00Z");
        if let crate::pyjson::PyValue::Object(pairs) = &mut traversal.value {
            for (key, value) in pairs.iter_mut() {
                if key == "team" {
                    *value = crate::pyjson::PyValue::Str("../escape".into());
                }
            }
        }
        assert!(spool(&dir, std::slice::from_ref(&traversal)).is_err());
        assert!(!dir.exists());
        let mut no_month = event("e2", "2026-11-01T00:00:00Z");
        if let crate::pyjson::PyValue::Object(pairs) = &mut no_month.value {
            pairs.retain(|(key, _)| key != "emitted_at");
        }
        assert!(route_key(&no_month).is_err());
        assert!(spool(&dir, std::slice::from_ref(&no_month)).is_err());
        // A double-underscore team would make batch names ambiguous.
        let mut underscored = event("e3", "2026-11-01T00:00:00Z");
        if let crate::pyjson::PyValue::Object(pairs) = &mut underscored.value {
            for (key, value) in pairs.iter_mut() {
                if key == "team" {
                    *value = crate::pyjson::PyValue::Str("a__b".into());
                }
            }
        }
        assert!(route_key(&underscored).is_err());
        // Edge underscores are ambiguous in the __-joined batch
        // name even without a literal "__": team "a_" + host "h"
        // writes "a___h__...", which splits back as team "a",
        // host "_h". Every edge placement refuses.
        let with_field = |key: &str, value: &str| {
            let mut ev = event("e4", "2026-11-01T00:00:00Z");
            if let crate::pyjson::PyValue::Object(pairs) = &mut ev.value {
                for (k, v) in pairs.iter_mut() {
                    if k == key {
                        *v = crate::pyjson::PyValue::Str(value.into());
                    }
                }
            }
            ev
        };
        for (key, value) in [
            ("team", "a_"),
            ("team", "_a"),
            ("host", "_h"),
            ("host", "h_"),
        ] {
            assert!(
                route_key(&with_field(key, value)).is_err(),
                "{key}={value:?} must refuse"
            );
        }
        assert!(!dir.exists(), "nothing was written for any refused route");
    }

    #[test]
    fn snapshot_refuses_an_ambiguous_batch_name() {
        // A pre-existing batch literally named for team "a_",
        // host "h" must refuse by name instead of being read back
        // as team "a", host "_h" and routed to the wrong shard.
        let dir = temp_dir("ambig");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stored = event("e1", "2026-11-01T00:00:00Z");
        std::fs::write(
            dir.join("a___h__2026-11__batch.jsonl"),
            format!("{}\n", canonical_line_text(&stored.value)),
        )
        .unwrap();
        let refused = spooled(&dir).expect_err("ambiguous batch name must refuse");
        assert!(
            refused.message.contains("unrecognised spool batch name"),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spool_mixed_groups_split_per_event() {
        let dir = temp_dir("spool-mixed");
        let _ = std::fs::remove_dir_all(&dir);
        let november = event("e1", "2026-11-01T00:00:00Z");
        let december = event("e2", "2026-12-01T00:00:00Z");
        let paths = spool(&dir, &[november, december]).expect("spools grouped");
        assert_eq!(paths.len(), 2, "one batch per (team, host, month)");
        let groups = spooled(&dir).expect("reads back");
        assert_eq!(groups.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spool_round_trips_and_groups() {
        let dir = temp_dir("spool");
        let _ = std::fs::remove_dir_all(&dir);
        let events = vec![
            event("e1", "2026-11-01T00:00:00Z"),
            event("e2", "2026-11-02T00:00:00Z"),
        ];
        let path = spool(&dir, &events).expect("spools");
        assert_eq!(path.len(), 1);
        assert!(path[0].is_file());
        let pending = spooled(&dir).expect("reads");
        let key = (
            "team-a".to_owned(),
            "host-1".to_owned(),
            "2026-11".to_owned(),
        );
        assert_eq!(pending[&key].len(), 2);
        // Duplicate spool of the same events unions to the same two.
        spool(&dir, &events).expect("spools again");
        assert_eq!(spooled(&dir).unwrap()[&key].len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_refuses_conflict_and_skips_duplicates() {
        let stored = event("e1", "2026-11-01T00:00:00Z");
        let remote = format!("{}\n", canonical_line_text(&stored.value));
        let (lines, additions) =
            merge_lines(remote.as_bytes(), std::slice::from_ref(&stored)).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(additions.is_empty());
        let mut conflict = stored.clone();
        conflict.value = {
            let mut v = stored.value.clone();
            if let crate::pyjson::PyValue::Object(pairs) = &mut v {
                pairs.push((
                    "note".into(),
                    crate::pyjson::PyValue::Str("different".into()),
                ));
            }
            v
        };
        assert!(merge_lines(remote.as_bytes(), &[conflict]).is_err());
        assert!(merge_lines(b"truncated-without-newline", &[]).is_err());
    }
}
