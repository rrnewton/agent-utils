//! The typed event log of a headless agent (`#565 headless-coordinator`, milestone M1).
//!
//! A headless agent has no screen to read, so its wrapper describes what the harness does as
//! one JSON object per line. Events **describe**; they never **act**: replies and messages keep
//! going through `agentctl chat reply` and `agentctl send`, so re-reading a log cannot repeat an
//! effect.
//!
//! ```text
//! <registry>/<agent>/events/<generation>.jsonl      first segment of a generation
//! <registry>/<agent>/events/<generation>.<n>.jsonl  later segments (n = 1, 2, ...)
//! <registry>/<agent>/events/index.json              written only by the wrapper
//! ```
//!
//! Files are 0600 in a 0700 directory and append-only. A generation's current segment is
//! closed once it reaches [`SEGMENT_BYTES`] and the next one opened, so a wrapper that runs for
//! months never grows one file without bound; retention prunes whole segments, oldest first.
//! Segments sort by `(generation, n)`, and that order is the order of `seq`.
//!
//! Each event is written with a single `write(2)`. `seq` grows by one per event for the agent,
//! across generations, so `events#<seq>` is a stable address. A starting writer takes the larger
//! of `index.json`'s `last_seq` and the last complete line of the newest generation file, after
//! truncating a partial final line a crash left behind. Readers skip lines they cannot parse and
//! ignore fields and event types they do not know. Only the canonical segment names the writer
//! itself mints are segments, each read through a checked regular-file descriptor, so a pipe or
//! a link at a segment name is a refusal by name rather than a hang or another file's events;
//! and a write that fails or lands short ends that writer, so no later event can be concatenated
//! onto a partial line or reuse its `seq` (#3031 headless-event-state-failures).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Envelope version written in every event's `v` field.
pub const VERSION: u64 = 1;
/// Schema of `index.json`.
pub const INDEX_SCHEMA: &str = "agentctl-events-index/v1";
/// Directory name of the log inside an agent's registry directory.
pub const EVENTS_DIR: &str = "events";
/// File name of the index inside the log directory.
pub const INDEX_FILE: &str = "index.json";
/// Generations older than this are pruned when a writer starts.
pub const RETENTION: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Total size above which the oldest generations are pruned when a writer starts.
pub const RETENTION_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Size at which the writer closes the current segment and opens the next.
pub const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Longest excerpt of an input or a cited text kept in an event.
pub const EXCERPT_BYTES: usize = 600;
/// Longest tool summary kept in an event.
pub const SUMMARY_BYTES: usize = 200;

/// One event, as written on one line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Envelope version ([`VERSION`]).
    pub v: u64,
    /// Position in the agent's log, one more than the previous event's.
    pub seq: u64,
    /// Unique identifier: `evt-<generation>-<seq>`.
    pub id: String,
    /// Unix time in milliseconds.
    pub ts: u64,
    /// Agent name.
    pub agent: String,
    /// Wrapper generation that wrote the event.
    pub generation: u64,
    /// Harness session identifier, when known.
    #[serde(default)]
    pub session: Option<String>,
    /// Turn number within the agent's log; 0 before the first turn.
    #[serde(default)]
    pub turn: u64,
    /// The queue item that caused the event, when one did.
    #[serde(default)]
    pub causation: Option<String>,
    /// Event type, such as `turn.started` or `tool.completed`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Type-specific data.
    #[serde(default)]
    pub data: Value,
}

/// Unix time now, in milliseconds.
#[must_use]
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// The log directory of the agent whose registry directory is `agent_directory`.
#[must_use]
pub fn directory(agent_directory: &Path) -> PathBuf {
    agent_directory.join(EVENTS_DIR)
}

/// `text` cut to at most `limit` bytes at a character boundary, with `…` appended when cut.
#[must_use]
pub fn excerpt(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// One file of the log: a segment of one wrapper generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Segment {
    /// Wrapper generation.
    pub generation: u64,
    /// Segment within the generation, from 0.
    pub segment: u64,
    /// The file.
    pub path: PathBuf,
}

impl Segment {
    /// The sort key: the order of the events the segments hold.
    #[must_use]
    pub fn key(&self) -> (u64, u64) {
        (self.generation, self.segment)
    }
}

/// `error` naming `path`, its kind kept: callers skip a segment pruned
/// meanwhile by kind, and an operator is owed the file either way.
fn named(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// `path` is there, but no writer minted it as a file.
fn not_regular(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} is not a regular file", path.display()),
    )
}

/// One log file as a checked descriptor. `O_NOFOLLOW` refuses a link, so
/// its target is never read as this agent's log or truncated as its tail,
/// and `O_NONBLOCK` means a pipe at a segment or index name is rejected by
/// the type check instead of holding the wrapper, a tail or a watch for
/// ever. Mode and owner are not judged: the directory is already private,
/// and fixtures and restores write ordinary modes.
fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| named(path, error))?;
    let metadata = file.metadata().map_err(|error| named(path, error))?;
    if !metadata.file_type().is_file() {
        return Err(not_regular(path));
    }
    Ok(file)
}

fn digits(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The file name of segment `segment` of `generation`.
#[must_use]
pub fn segment_name(generation: u64, segment: u64) -> String {
    if segment == 0 {
        format!("{generation}.jsonl")
    } else {
        format!("{generation}.{segment}.jsonl")
    }
}

/// Every segment in `dir`, in event order. A name counts only when it is
/// exactly the one the writer mints for a generation above zero, so
/// `0.jsonl`, `001.jsonl` and `1.01.jsonl` are no segment at all instead
/// of a second file under one key, chosen by readdir's order; and a
/// canonical name that is not a regular file is an error naming it, where
/// one that vanished meanwhile was pruned and is skipped.
pub fn segments(dir: &Path) -> io::Result<Vec<Segment>> {
    let mut files = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let parsed = match stem.split_once('.') {
            None => digits(stem).map(|generation| (generation, 0)),
            Some((generation, segment)) => digits(generation)
                .zip(digits(segment))
                .filter(|(_, segment)| *segment > 0),
        };
        let Some((generation, segment)) = parsed.filter(|(generation, segment)| {
            *generation > 0 && segment_name(*generation, *segment) == name
        }) else {
            continue;
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => return Err(not_regular(&path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(named(&path, error)),
        }
        files.push(Segment {
            generation,
            segment,
            path,
        });
    }
    files.sort_by_key(Segment::key);
    Ok(files)
}

/// The generations in `dir`, each with the path of its last segment, in ascending order.
pub fn generation_files(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut files: Vec<(u64, PathBuf)> = Vec::new();
    for segment in segments(dir)? {
        match files.last_mut() {
            Some((generation, path)) if *generation == segment.generation => {
                *path = segment.path;
            }
            _ => files.push((segment.generation, segment.path)),
        }
    }
    Ok(files)
}

/// The `seq` of the first complete event in `path`, reading only its first line.
pub fn first_seq(path: &Path) -> io::Result<Option<u64>> {
    use std::io::BufRead;
    let mut reader = io::BufReader::new(open_regular(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            return Ok(None);
        }
        if let Ok(event) = serde_json::from_slice::<Event>(&line) {
            return Ok(Some(event.seq));
        }
    }
}

/// The events of one generation file from byte `offset`: the parsed events, the offset just
/// past the last complete line, and the number of complete lines that did not parse. An
/// `offset` past the file's length is an error naming all three, so a follower whose segment
/// shrank under it says so instead of polling empty until the file regrows past it, silently
/// skipping what replaced it; honest repair removes only a partial tail after a follower's
/// complete offset, so it never puts one there.
pub fn read_from(path: &Path, offset: u64) -> io::Result<(Vec<Event>, u64, usize)> {
    let mut file = open_regular(path)?;
    let length = file.metadata().map_err(|error| named(path, error))?.len();
    if offset > length {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is {length} bytes, before the offset {offset} read from it",
                path.display()
            ),
        ));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let mut events = Vec::new();
    let mut unreadable = 0;
    for line in bytes[..complete].split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => events.push(event),
            Err(_) => unreadable += 1,
        }
    }
    let end = u64::try_from(complete)
        .ok()
        .and_then(|complete| offset.checked_add(complete))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} runs past the offsets a reader can name", path.display()),
            )
        })?;
    Ok((events, end, unreadable))
}

/// Every readable event in `dir`, oldest first.
pub fn read_all(dir: &Path) -> io::Result<Vec<Event>> {
    read_segments(&segments(dir)?)
}

/// The readable events of `segments`, in order; a segment pruned meanwhile is skipped.
pub fn read_segments(segments: &[Segment]) -> io::Result<Vec<Event>> {
    let mut events = Vec::new();
    for segment in segments {
        match read_from(&segment.path, 0) {
            Ok((read, _, _)) => events.extend(read),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(events)
}

/// The readable events in the last `budget` bytes of the log, across segment boundaries, oldest
/// first. A line cut by the window's start is skipped, and so is a partial final line, but a
/// window that starts exactly at an event keeps it: the byte before the window, when there is
/// one, is read too, and only a start that byte shows is mid-line loses its first line. At most
/// the bytes the budget bought from the length each segment was sized at are read, so a segment
/// that grows meanwhile is left to the follower or the next caller.
pub fn read_recent(dir: &Path, budget: u64) -> io::Result<Vec<Event>> {
    let mut chunks: Vec<Vec<Event>> = Vec::new();
    let mut left = budget;
    for segment in segments(dir)?.iter().rev() {
        if left == 0 {
            break;
        }
        let mut file = match open_regular(&segment.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let length = file
            .metadata()
            .map_err(|error| named(&segment.path, error))?
            .len();
        let start = length.saturating_sub(left);
        let window = length - start;
        left -= window;
        // The one byte before the window, when there is one, says whether
        // the window cuts a line or starts at one.
        let prefix = usize::from(start > 0);
        let before = u64::try_from(prefix).unwrap_or(0);
        file.seek(SeekFrom::Start(start - before))?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(window + before)
            .read_to_end(&mut bytes)?;
        if bytes.len() <= prefix {
            continue;
        }
        let cut = start > 0 && bytes[0] != b'\n';
        let bytes = &bytes[prefix..];
        let first = if cut {
            bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |index| index + 1)
        } else {
            0
        };
        let end = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1)
            .max(first);
        chunks.push(
            bytes[first..end]
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .filter_map(|line| serde_json::from_slice::<Event>(line).ok())
                .collect(),
        );
    }
    chunks.reverse();
    Ok(chunks.into_iter().flatten().collect())
}

/// The index into `segments` of the one holding `seq`: the newest whose first event is at or
/// before it (0 when none is). Searches from the newest segment back, reading one line of each,
/// so a recent `seq` never opens old segments.
pub fn segment_holding(segments: &[Segment], seq: u64) -> io::Result<usize> {
    for (index, segment) in segments.iter().enumerate().rev() {
        match first_seq(&segment.path) {
            Ok(Some(first)) if first <= seq => return Ok(index),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(0)
}

/// Read `index.json`, or `None` when it is absent or unreadable: a pipe,
/// a link or a directory at its name is unreadable, never a hang, so the
/// segments recover the sequence, a pipe or link is renamed over by the
/// next index write, and a directory is that write's named failure until
/// an operator removes it. No size cap: the index lists every segment, empty
/// segments are not pruned by bytes, and there are honest states where
/// only the index knows the sequence, so an invented cap that read a
/// large index as absent would reuse `seq`.
#[must_use]
pub fn read_index(dir: &Path) -> Option<Value> {
    let mut bytes = Vec::new();
    open_regular(&dir.join(INDEX_FILE))
        .ok()?
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice(&bytes)
        .ok()
        .filter(|value: &Value| value["schema"] == INDEX_SCHEMA)
}

/// A read-only follower of one agent's log across generations and their segments. It takes no
/// lock; any number may run beside the writer.
#[derive(Debug)]
pub struct Follower {
    dir: PathBuf,
    key: (u64, u64),
    offset: u64,
}

impl Follower {
    /// A follower that starts at the beginning of the oldest segment in `dir`.
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            key: (0, 0),
            offset: 0,
        }
    }

    /// A follower that starts at the beginning of `segment`.
    #[must_use]
    pub fn at(dir: &Path, segment: &Segment) -> Self {
        Self {
            dir: dir.to_path_buf(),
            key: segment.key(),
            offset: 0,
        }
    }

    /// A follower that starts after everything now in `dir`: past the end of its newest segment.
    pub fn at_end(dir: &Path) -> io::Result<Self> {
        let mut follower = Self::new(dir);
        if let Some(last) = segments(dir)?.last() {
            follower.key = last.key();
            follower.offset = complete_length(&last.path)?;
        }
        Ok(follower)
    }

    /// The generation the follower's cursor sits in.
    #[must_use]
    pub fn cursor_generation(&self) -> u64 {
        self.key.0
    }

    /// Restart from the beginning of `dir`'s current log (a replaced record's
    /// fresh log, #1221).
    pub fn reset(&mut self, dir: &Path) {
        self.dir = dir.to_path_buf();
        self.key = (0, 0);
        self.offset = 0;
    }

    /// The events written since the previous call, oldest first. A segment is finished once a
    /// newer one exists, since only one writer runs at a time and it writes in order; one
    /// pruned before it was read is skipped (the reader sees the hole in `seq`).
    pub fn poll(&mut self) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        let current = segments(&self.dir)?;
        // A replaced record's fresh log can sit entirely before the cursor
        // (generation 1 after generation 2): restart from its start (#1221).
        if !current.is_empty()
            && current.iter().all(|segment| segment.key() < self.key)
            && self.key != (0, 0)
        {
            self.key = (0, 0);
            self.offset = 0;
        }
        for segment in current {
            if segment.key() < self.key {
                continue;
            }
            if segment.key() > self.key {
                self.key = segment.key();
                self.offset = 0;
            }
            match read_from(&segment.path, self.offset) {
                Ok((read, offset, _)) => {
                    self.offset = offset;
                    events.extend(read);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(events)
    }
}

/// Bytes of `path` up to and including its last newline.
fn complete_length(path: &Path) -> io::Result<u64> {
    let mut file = open_regular(path)?;
    let length = file.metadata().map_err(|error| named(path, error))?.len();
    // Look back a little at a time for the last newline; a partial line is not yet an event.
    let mut end = length;
    let mut buffer = vec![0u8; 64 * 1024];
    while end > 0 {
        let start = end.saturating_sub(buffer.len() as u64);
        let chunk = &mut buffer[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        if let Some(index) = chunk.iter().rposition(|byte| *byte == b'\n') {
            return Ok(start + index as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(dir)?;
            if !metadata.is_dir() {
                return Err(io::Error::other(format!(
                    "event log path is not a directory: {}",
                    dir.display()
                )));
            }
            if metadata.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Truncate a partial final line of `path` and return the `seq` of its last complete event.
/// The read is the checked descriptor every reader takes, and only a tail
/// that must actually go is reopened, no-follow, for writing, with device
/// and inode required to be the file that was read: a complete read-only
/// segment still starts a new generation, and a link, or a file swapped
/// in between, is never the thing truncated.
fn repair_tail(path: &Path) -> io::Result<Option<u64>> {
    let mut read = open_regular(path)?;
    let read_metadata = read.metadata().map_err(|error| named(path, error))?;
    let mut bytes = Vec::new();
    read.read_to_end(&mut bytes)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    if complete < bytes.len() {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|error| named(path, error))?;
        let metadata = file.metadata().map_err(|error| named(path, error))?;
        if !metadata.file_type().is_file()
            || metadata.dev() != read_metadata.dev()
            || metadata.ino() != read_metadata.ino()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} changed while its tail was read", path.display()),
            ));
        }
        file.set_len(u64::try_from(complete).unwrap_or(u64::MAX))?;
        file.sync_all()?;
    }
    Ok(bytes[..complete]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice::<Event>(line).ok())
        .map(|event| event.seq)
        .max())
}

/// Delete segments older than `retention`, then the oldest while the total exceeds `cap`, never
/// touching `keep` (the segment being written). Returns the generations of which a segment was
/// removed, each once.
fn prune(dir: &Path, retention: Duration, cap: u64, keep: Option<&Path>) -> io::Result<Vec<u64>> {
    let now = SystemTime::now();
    let mut files: Vec<(Segment, u64, SystemTime)> = Vec::new();
    for segment in segments(dir)? {
        // Sized without following a link swapped in since the listing,
        // and refused if it is no longer the regular file that was listed.
        let metadata = match fs::symlink_metadata(&segment.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(named(&segment.path, error)),
        };
        if !metadata.file_type().is_file() {
            return Err(not_regular(&segment.path));
        }
        let modified = metadata.modified().unwrap_or(now);
        files.push((segment, metadata.len(), modified));
    }
    let mut removed: Vec<u64> = Vec::new();
    // Wider than any one segment, so sizes no honest log holds total
    // instead of panicking or wrapping under the cap.
    let mut total: u128 = files.iter().map(|file| u128::from(file.1)).sum();
    for (segment, size, modified) in &files {
        if keep == Some(segment.path.as_path()) {
            continue;
        }
        let old = now.duration_since(*modified).unwrap_or_default() > retention;
        if old || total > u128::from(cap) {
            match fs::remove_file(&segment.path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            total = total.saturating_sub(u128::from(*size));
            if removed.last() != Some(&segment.generation) {
                removed.push(segment.generation);
            }
        }
    }
    Ok(removed)
}

/// The only writer of one agent's log for one wrapper generation.
#[derive(Debug)]
pub struct EventWriter {
    dir: PathBuf,
    file: File,
    agent: String,
    generation: u64,
    session: Option<String>,
    turn: u64,
    next_seq: u64,
    first_seq: u64,
    pruned: Vec<u64>,
    segment: u64,
    segment_bytes: u64,
    segment_limit: u64,
    retention: Duration,
    cap: u64,
    /// The write failure that ended this writer, when one did.
    write_failure: Option<String>,
}

impl EventWriter {
    /// Start a new generation of the log in `dir` for `agent`. The caller must hold the agent's
    /// headless lock, which makes this the only writer.
    pub fn open(dir: &Path, agent: &str) -> io::Result<Self> {
        Self::open_with_retention(dir, agent, RETENTION, RETENTION_BYTES)
    }

    /// [`Self::open`] with explicit retention bounds.
    pub fn open_with_retention(
        dir: &Path,
        agent: &str,
        retention: Duration,
        cap: u64,
    ) -> io::Result<Self> {
        create_private_dir(dir)?;
        let index = read_index(dir);
        let mut last_seq = index
            .as_ref()
            .and_then(|index| index["last_seq"].as_u64())
            .unwrap_or(0);
        let mut last_generation = index
            .as_ref()
            .and_then(|index| index["last_generation"].as_u64())
            .unwrap_or(0);
        let mut turn = index
            .as_ref()
            .and_then(|index| index["last_turn"].as_u64())
            .unwrap_or(0);
        let files = segments(dir)?;
        if let Some(last) = files.last() {
            last_generation = last_generation.max(last.generation);
            repair_tail(&last.path)?;
        }
        // The newest segment may hold no event yet (a crash right after a rotation opened it,
        // before the index was rewritten), so look back to the newest segment that has one.
        for segment in files.iter().rev() {
            let (events, _, _) = read_from(&segment.path, 0)?;
            if let Some(seq) = events.iter().map(|event| event.seq).max() {
                last_seq = last_seq.max(seq);
                if let Some(max_turn) = events.iter().map(|event| event.turn).max() {
                    turn = turn.max(max_turn);
                }
                break;
            }
        }
        // Judged before anything is pruned or created: a counter at the
        // limit panicked in debug and wrapped to a reused generation or
        // `seq` in release, and a refusal here prunes and creates nothing.
        let generation = last_generation.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} records generation {last_generation}, after which there is no generation",
                    dir.display()
                ),
            )
        })?;
        let next_seq = last_seq.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} records seq {last_seq}, after which there is no seq",
                    dir.display()
                ),
            )
        })?;
        let pruned = prune(dir, retention, cap, None)?;
        let path = dir.join(segment_name(generation, 0));
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        let writer = Self {
            dir: dir.to_path_buf(),
            file,
            agent: agent.to_owned(),
            generation,
            session: None,
            turn,
            next_seq,
            first_seq: next_seq,
            pruned,
            segment: 0,
            segment_bytes: 0,
            segment_limit: SEGMENT_BYTES,
            retention,
            cap,
            write_failure: None,
        };
        writer.write_index()?;
        Ok(writer)
    }

    /// This writer's generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Close the current segment once it reaches `bytes` (default [`SEGMENT_BYTES`]).
    pub fn set_segment_limit(&mut self, bytes: u64) {
        self.segment_limit = bytes.max(1);
    }

    /// The segment being written within this generation.
    #[must_use]
    pub fn segment(&self) -> u64 {
        self.segment
    }

    /// Generations pruned when this writer started.
    #[must_use]
    pub fn pruned(&self) -> &[u64] {
        &self.pruned
    }

    /// The current turn number.
    #[must_use]
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// The `seq` the next event gets.
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Record the harness session for later events.
    pub fn set_session(&mut self, session: Option<String>) {
        self.session = session;
    }

    /// Start the next turn and return its number. A turn at the limit
    /// repeats: this signature cannot refuse, and a repeated turn is the
    /// honest remainder where a panic or a wrap to turn zero is not.
    pub fn begin_turn(&mut self) -> u64 {
        self.turn = self.turn.saturating_add(1);
        self.turn
    }

    /// Append one event and return its `seq`. Input, turn and lifecycle events are synced to
    /// disk, and turn and lifecycle events also rewrite the index. A write
    /// that fails or lands short ends this writer: every later append
    /// refuses without writing, whatever the caller did with the first
    /// error, so an ignored emit cannot concatenate the next event onto a
    /// partial line and reuse its `seq`. A complete line whose sync,
    /// prune or index write then fails is no failed writer: the event and
    /// its newline are in the file and `seq` has moved.
    pub fn append(&mut self, kind: &str, causation: Option<&str>, data: Value) -> io::Result<u64> {
        if let Some(failure) = &self.write_failure {
            return Err(io::Error::other(format!(
                "the event writer for {} in {} already failed ({failure}); \
                 refusing to append seq {}",
                self.agent,
                self.dir.display(),
                self.next_seq
            )));
        }
        let seq = self.next_seq;
        // Before a byte is written, so the last representable `seq` is
        // never in the file with no successor to record after it.
        let following = seq.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is at seq {seq}, after which there is no seq",
                    self.dir.display()
                ),
            )
        })?;
        let event = Event {
            v: VERSION,
            seq,
            id: format!("evt-{}-{seq}", self.generation),
            ts: now_millis(),
            agent: self.agent.clone(),
            generation: self.generation,
            session: self.session.clone(),
            turn: self.turn,
            causation: causation.map(str::to_owned),
            kind: kind.to_owned(),
            data,
        };
        let mut line = serde_json::to_vec(&event).map_err(io::Error::other)?;
        line.push(b'\n');
        // One write(2) on an O_APPEND file: a reader never sees two events interleaved.
        let written = match self.file.write(&line) {
            Ok(written) => written,
            Err(error) => {
                self.write_failure = Some(error.to_string());
                return Err(error);
            }
        };
        if written != line.len() {
            let failure = format!("short event write: {written} of {} bytes", line.len());
            self.write_failure = Some(failure.clone());
            return Err(io::Error::new(io::ErrorKind::WriteZero, failure));
        }
        self.next_seq = following;
        self.segment_bytes = self
            .segment_bytes
            .saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX));
        let durable = ["input.", "turn.", "lifecycle."]
            .iter()
            .any(|prefix| kind.starts_with(prefix));
        if durable {
            self.file.sync_data()?;
        }
        if self.segment_bytes >= self.segment_limit {
            self.rotate()?;
        } else if kind.starts_with("turn.") || kind.starts_with("lifecycle.") {
            self.write_index()?;
        }
        Ok(seq)
    }

    /// Close the current segment and continue in the next one, pruning old segments so a
    /// long-running generation stays within retention.
    fn rotate(&mut self) -> io::Result<()> {
        let segment = self.segment.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is at segment {}, after which there is no segment",
                    self.dir.display(),
                    self.segment
                ),
            )
        })?;
        self.file.sync_all()?;
        let path = self.dir.join(segment_name(self.generation, segment));
        // The new file exists before the index names it, and the old one is complete before
        // the new one exists, so a reader that sees the new segment has the old one whole.
        // A failed create leaves the old segment held, to retry at the next
        // append; once the new segment exists, file, segment and zero
        // bytes are recorded together, before the directory sync, prune
        // and index, so a failure in any of those leaves a writer that
        // continues in the segment it actually holds instead of trying to
        // create it again after every later event, for ever.
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        self.file = file;
        self.segment = segment;
        self.segment_bytes = 0;
        File::open(&self.dir)?.sync_all()?;
        for generation in prune(&self.dir, self.retention, self.cap, Some(&path))? {
            if !self.pruned.contains(&generation) {
                self.pruned.push(generation);
            }
        }
        self.write_index()
    }

    /// Rewrite `index.json` atomically, through the shared writer: a
    /// unique create-new private temporary, synced and renamed over the
    /// index with the directory synced after it, the same pretty JSON and
    /// final newline. One predictable create-and-truncate name per process
    /// hung every turn and lifecycle write on a pipe left there, and
    /// overwrote a link's target and left the index itself that link.
    pub fn write_index(&self) -> io::Result<()> {
        let all = segments(&self.dir)?;
        let name = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        };
        let generations: Vec<Value> = generation_files(&self.dir)?
            .into_iter()
            .map(|(generation, path)| json!({"generation": generation, "file": name(&path)}))
            .collect();
        let segment_list: Vec<Value> = all
            .iter()
            .map(|segment| {
                json!({"generation": segment.generation, "segment": segment.segment,
                       "file": name(&segment.path)})
            })
            .collect();
        let index = json!({
            "schema": INDEX_SCHEMA,
            "agent": self.agent,
            "last_seq": self.next_seq.saturating_sub(1),
            "last_generation": self.generation,
            "last_turn": self.turn,
            "current_first_seq": self.first_seq,
            "current_segment": self.segment,
            "generations": generations,
            "segments": segment_list,
            "updated_at": now_millis(),
        });
        agent_queue::fsio::atomic_json(&self.dir.join(INDEX_FILE), &index).map_err(io::Error::other)
    }

    /// Sync the current generation file.
    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "agentctl-events-{label}-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn seqs(events: &[Event]) -> Vec<u64> {
        events.iter().map(|event| event.seq).collect()
    }

    fn make_fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// On a thread, so a pipe regression fails a test in five seconds
    /// instead of hanging the suite in the open.
    fn without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the log must not wait on a pipe")
    }

    /// The error `result` refuses with, required to name `path`.
    fn refuses<T>(result: io::Result<T>, path: &Path) -> String {
        match result {
            Ok(_) => panic!("{} must be refused", path.display()),
            Err(error) => {
                let error = error.to_string();
                assert!(error.contains(&path.display().to_string()), "{error}");
                error
            }
        }
    }

    /// One complete event line, for a name or a target no writer wrote.
    fn event_line(seq: u64) -> Vec<u8> {
        let mut line = serde_json::to_vec(&json!({
            "v": VERSION, "seq": seq, "id": format!("evt-1-{seq}"), "ts": 1,
            "agent": "a", "generation": 1, "type": "status", "data": {},
        }))
        .unwrap();
        line.push(b'\n');
        line
    }

    fn line_lengths(path: &Path) -> Vec<u64> {
        fs::read(path)
            .unwrap()
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| u64::try_from(line.len()).unwrap())
            .collect()
    }

    fn put_index(dir: &Path, value: Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(INDEX_FILE), serde_json::to_vec(&value).unwrap()).unwrap();
    }

    #[test]
    fn seq_continues_across_generations_and_index_is_written() {
        let root = scratch("seq");
        let dir = root.join(EVENTS_DIR);
        let mut first = EventWriter::open(&dir, "coordinator").unwrap();
        assert_eq!(first.generation(), 1);
        first.append("lifecycle.started", None, json!({})).unwrap();
        first.begin_turn();
        first.append("turn.started", Some("q1"), json!({})).unwrap();
        drop(first);
        let mut second = EventWriter::open(&dir, "coordinator").unwrap();
        assert_eq!(second.generation(), 2);
        assert_eq!(second.turn(), 1);
        let seq = second.append("lifecycle.started", None, json!({})).unwrap();
        assert_eq!(seq, 3);
        let events = read_all(&dir).unwrap();
        let seqs: Vec<u64> = events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(events[1].causation.as_deref(), Some("q1"));
        assert_eq!(events[2].id, "evt-2-3");
        let index = read_index(&dir).unwrap();
        assert_eq!(index["last_seq"], 3);
        assert_eq!(index["last_generation"], 2);
        let mode = fs::metadata(dir.join("2.jsonl"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_final_line_is_truncated_and_stale_index_is_overruled() {
        let root = scratch("partial");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        for _ in 0..3 {
            writer
                .append("assistant.text", None, json!({"text": "x"}))
                .unwrap();
        }
        drop(writer);
        // A crash: the index lags behind and the last line is half written.
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        file.write_all(b"{\"v\":1,\"seq\":4,\"id\":").unwrap();
        fs::write(
            dir.join(INDEX_FILE),
            serde_json::to_vec(
                &json!({"schema": INDEX_SCHEMA, "last_seq": 1, "last_generation": 1}),
            )
            .unwrap(),
        )
        .unwrap();
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(writer.next_seq(), 4);
        writer
            .append("status", None, json!({"status": "idle"}))
            .unwrap();
        let first = fs::read(dir.join("1.jsonl")).unwrap();
        assert_eq!(first.last(), Some(&b'\n'));
        let seqs: Vec<u64> = read_all(&dir).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn follower_sees_new_lines_and_new_generations_but_not_partial_lines() {
        let root = scratch("follow");
        let dir = root.join(EVENTS_DIR);
        let mut follower = Follower::new(&dir);
        assert!(follower.poll().unwrap().is_empty());
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        assert_eq!(follower.poll().unwrap().len(), 1);
        assert!(follower.poll().unwrap().is_empty());
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        file.write_all(b"{\"partial\":").unwrap();
        assert!(follower.poll().unwrap().is_empty());
        drop(writer);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        let events = follower.poll().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].generation, 2);
        assert_eq!(events[0].seq, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_prunes_oldest_generations_over_the_cap() {
        let root = scratch("prune");
        let dir = root.join(EVENTS_DIR);
        for _ in 0..3 {
            let mut writer = EventWriter::open(&dir, "a").unwrap();
            writer
                .append("assistant.text", None, json!({"text": "y".repeat(100)}))
                .unwrap();
        }
        // Every generation holds one event of the same size: a cap of one file keeps one.
        let cap = fs::metadata(dir.join("3.jsonl")).unwrap().len();
        let writer = EventWriter::open_with_retention(&dir, "a", RETENTION, cap).unwrap();
        assert_eq!(writer.pruned(), &[1, 2]);
        let generations: Vec<u64> = generation_files(&dir)
            .unwrap()
            .into_iter()
            .map(|(generation, _)| generation)
            .collect();
        assert_eq!(generations, vec![3, 4]);
        assert_eq!(writer.next_seq(), 4);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn excerpt_cuts_at_character_boundaries() {
        assert_eq!(excerpt("short", 10), "short");
        assert_eq!(excerpt("ééé", 3), "é…");
    }

    fn segment_names(dir: &Path) -> Vec<String> {
        segments(dir)
            .unwrap()
            .iter()
            .map(|segment| {
                segment
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn a_long_generation_rotates_into_segments_with_continuous_seq() {
        let root = scratch("rotate");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.set_segment_limit(600);
        let mut follower = Follower::new(&dir);
        let mut followed = Vec::new();
        for n in 0..20 {
            writer
                .append(
                    "assistant.text",
                    None,
                    json!({"text": format!("event {n} {}", "x".repeat(100))}),
                )
                .unwrap();
            if n % 3 == 0 {
                followed.extend(follower.poll().unwrap().into_iter().map(|event| event.seq));
            }
        }
        followed.extend(follower.poll().unwrap().into_iter().map(|event| event.seq));
        let names = segment_names(&dir);
        assert!(names.len() >= 4, "{names:?}");
        assert_eq!(names[0], "1.jsonl");
        assert_eq!(names[1], "1.1.jsonl");
        assert!(writer.segment() >= 3);
        // Every file but the newest reached the limit before it was closed.
        for segment in &segments(&dir).unwrap()[..names.len() - 1] {
            assert!(fs::metadata(&segment.path).unwrap().len() >= 600);
        }
        let seqs: Vec<u64> = read_all(&dir).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=20).collect::<Vec<u64>>());
        assert_eq!(
            followed, seqs,
            "the follower lost or repeated events across rotations"
        );
        let index = read_index(&dir).unwrap();
        assert_eq!(index["current_segment"], writer.segment());
        assert_eq!(index["segments"].as_array().unwrap().len(), names.len());
        // The generation list names each generation once, by its newest segment.
        assert_eq!(generation_files(&dir).unwrap().len(), 1);
        // A new generation starts at segment 0 and continues seq.
        drop(writer);
        let mut next = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(next.append("status", None, json!({})).unwrap(), 21);
        assert!(segment_names(&dir).contains(&"2.jsonl".to_owned()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crash_right_after_rotation_keeps_seq() {
        let root = scratch("rotcrash");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        for _ in 0..5 {
            writer
                .append("assistant.text", None, json!({"text": "y"}))
                .unwrap();
        }
        drop(writer);
        // The crash: the next segment was created (empty but for a torn line) and the index
        // still says seq 1.
        fs::write(dir.join("1.1.jsonl"), b"{\"v\":1,\"seq\":6,").unwrap();
        fs::write(
            dir.join(INDEX_FILE),
            serde_json::to_vec(
                &json!({"schema": INDEX_SCHEMA, "last_seq": 1, "last_generation": 1}),
            )
            .unwrap(),
        )
        .unwrap();
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(writer.generation(), 2);
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 6);
        assert_eq!(fs::metadata(dir.join("1.1.jsonl")).unwrap().len(), 0);
        let seqs: Vec<u64> = read_all(&dir).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rotation_prunes_old_segments_but_never_the_current_one() {
        let root = scratch("rotprune");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open_with_retention(&dir, "a", RETENTION, 2000).unwrap();
        writer.set_segment_limit(500);
        for _ in 0..40 {
            writer
                .append("assistant.text", None, json!({"text": "z".repeat(120)}))
                .unwrap();
        }
        let all = segments(&dir).unwrap();
        let total: u64 = all
            .iter()
            .map(|s| fs::metadata(&s.path).unwrap().len())
            .sum();
        assert!(total <= 2000 + 500, "{total}");
        assert_eq!(all.last().unwrap().segment, writer.segment());
        assert_eq!(writer.pruned(), &[1]);
        // What is left is the newest stretch of the log, still in order and contiguous.
        let seqs: Vec<u64> = read_all(&dir).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(*seqs.last().unwrap(), 40);
        assert!(
            seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{seqs:?}"
        );
        assert!(seqs[0] > 1);
        // A follower that was on a pruned segment moves on without an error.
        let mut follower = Follower::at(
            &dir,
            &Segment {
                generation: 1,
                segment: 0,
                path: dir.join("1.jsonl"),
            },
        );
        assert_eq!(follower.poll().unwrap().len(), seqs.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn segment_names_parse_and_sort_in_event_order() {
        let root = scratch("names");
        let dir = root.join(EVENTS_DIR);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "10.jsonl",
            "2.jsonl",
            "2.10.jsonl",
            "2.2.jsonl",
            "2.0.jsonl",
            "x.jsonl",
            "3.a.jsonl",
            "index.json",
        ] {
            fs::write(dir.join(name), b"").unwrap();
        }
        assert_eq!(
            segment_names(&dir),
            vec!["2.jsonl", "2.2.jsonl", "2.10.jsonl", "10.jsonl"]
        );
        assert_eq!(segment_name(4, 0), "4.jsonl");
        assert_eq!(segment_name(4, 3), "4.3.jsonl");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recent_window_keeps_the_whole_events_it_bought() {
        // #3031: a nonzero window start was assumed to cut a line, so a
        // budget of exactly the last event read nothing at all.
        let root = scratch("window");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        for _ in 0..3 {
            writer.append("status", None, json!({})).unwrap();
        }
        drop(writer);
        let lengths = line_lengths(&dir.join("1.jsonl"));
        let (first, second, third) = (lengths[0], lengths[1], lengths[2]);
        let recent = |budget| seqs(&read_recent(&dir, budget).unwrap());
        assert_eq!(recent(0), Vec::<u64>::new());
        assert_eq!(recent(third), vec![3], "exactly the last event");
        assert_eq!(recent(second + third), vec![2, 3], "exactly the last two");
        assert_eq!(recent(second + third + 1), vec![2, 3], "one byte more");
        assert_eq!(recent(third - 1), Vec::<u64>::new(), "one byte less");
        assert_eq!(recent(second + third - 1), vec![3], "a cut line skipped");
        assert_eq!(recent(first + second + third), vec![1, 2, 3]);
        assert_eq!(recent(first + second + third + 9999), vec![1, 2, 3]);
        // A partial final line is still no event, at every boundary.
        let partial = b"{\"v\":1,\"seq\":99,";
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        file.write_all(partial).unwrap();
        drop(file);
        let partial = u64::try_from(partial.len()).unwrap();
        assert_eq!(recent(partial), Vec::<u64>::new());
        assert_eq!(recent(third + partial), vec![3]);
        assert_eq!(recent(third + partial - 1), Vec::<u64>::new());
        fs::remove_dir_all(root).unwrap();

        // Across a segment boundary, with an empty newest segment the
        // budget passes through without spending anything on it.
        let root = scratch("window-segments");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        for _ in 0..3 {
            writer.append("status", None, json!({})).unwrap();
        }
        drop(writer);
        let bytes = fs::read(dir.join("1.jsonl")).unwrap();
        let lengths = line_lengths(&dir.join("1.jsonl"));
        let split = usize::try_from(lengths[0] + lengths[1]).unwrap();
        fs::write(dir.join("1.jsonl"), &bytes[..split]).unwrap();
        fs::write(dir.join("1.1.jsonl"), &bytes[split..]).unwrap();
        fs::write(dir.join("1.2.jsonl"), b"").unwrap();
        let (second, third) = (lengths[1], lengths[2]);
        let recent = |budget| seqs(&read_recent(&dir, budget).unwrap());
        assert_eq!(recent(third), vec![3]);
        assert_eq!(recent(third + second), vec![2, 3], "exact across the seam");
        assert_eq!(recent(third + second - 1), vec![3]);
        assert_eq!(recent(third + 1), vec![3]);
        assert_eq!(recent(u64::MAX), vec![1, 2, 3]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_names_the_writer_mints_are_segments() {
        // #3031: digits were digits, so one key could hold two files and
        // a follower carried the first one's offset into the second.
        let root = scratch("canonical");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        drop(writer);
        for (name, seq) in [("0.jsonl", 50), ("001.jsonl", 99), ("1.01.jsonl", 98)] {
            fs::write(dir.join(name), event_line(seq)).unwrap();
        }
        make_fifo(&dir.join("0002.jsonl"));
        assert_eq!(segment_names(&dir), vec!["1.jsonl"]);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1]);
        let mut follower = Follower::new(&dir);
        assert_eq!(seqs(&follower.poll().unwrap()), vec![1]);
        // What readers tolerate is unmoved: a corrupt complete line is
        // skipped, and an unknown version, type and field still read.
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        file.write_all(b"not json at all\n").unwrap();
        let mut future = serde_json::to_vec(&json!({
            "v": 999, "seq": 2, "id": "evt-9-2", "ts": 1, "agent": "a",
            "generation": 9, "type": "future.kind", "data": {"x": 1},
            "a_field_this_build_does_not_know": [1, 2, 3],
        }))
        .unwrap();
        future.push(b'\n');
        file.write_all(&future).unwrap();
        drop(file);
        let events = read_all(&dir).unwrap();
        assert_eq!(seqs(&events), vec![1, 2]);
        assert_eq!(events[1].kind, "future.kind");
        let (_, _, unreadable) = read_from(&dir.join("1.jsonl"), 0).unwrap();
        assert_eq!(unreadable, 1);
        // A complete read-only segment needs no repair, so it still
        // starts a new generation at the sequence it left.
        fs::set_permissions(dir.join("1.jsonl"), fs::Permissions::from_mode(0o400)).unwrap();
        let mut next = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(next.generation(), 2);
        assert_eq!(next.append("status", None, json!({})).unwrap(), 3);
        drop(next);
        fs::set_permissions(dir.join("1.jsonl"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_pipe_link_or_directory_segment_is_refused_by_name() {
        // #3031: a FIFO held writer open for ever, and a linked segment
        // had its outside target truncated to its last newline and its
        // `seq` adopted.
        for label in ["pipe", "link", "dangling", "directory"] {
            let root = scratch(&format!("segment-{label}"));
            let dir = root.join(EVENTS_DIR);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("1.jsonl");
            let victim = root.join("victim");
            let mut target = event_line(77);
            target.extend_from_slice(b"{\"partial\":");
            fs::write(&victim, &target).unwrap();
            match label {
                "pipe" => make_fifo(&path),
                "link" => std::os::unix::fs::symlink(&victim, &path).unwrap(),
                "dangling" => std::os::unix::fs::symlink(root.join("absent"), &path).unwrap(),
                _ => fs::create_dir_all(&path).unwrap(),
            }
            let (shown, named) = (dir.clone(), path.clone());
            let errors = without_hanging(move || {
                vec![
                    refuses(segments(&shown), &named),
                    refuses(read_all(&shown), &named),
                    refuses(read_recent(&shown, 9999), &named),
                    refuses(read_from(&named, 0), &named),
                    refuses(first_seq(&named), &named),
                    refuses(complete_length(&named), &named),
                    refuses(repair_tail(&named), &named),
                    refuses(Follower::at_end(&shown), &named),
                    refuses(EventWriter::open(&shown, "a"), &named),
                ]
            });
            assert_eq!(errors.len(), 9, "{label}");
            assert_eq!(fs::read(&victim).unwrap(), target, "{label}: target whole");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_pipe_or_link_index_recovers_from_the_segments() {
        // #3031: `fs::read` held writer open on a FIFO index, and one
        // predictable temporary hung or overwrote a target on every turn.
        for label in ["pipe", "link", "directory"] {
            let root = scratch(&format!("index-{label}"));
            let dir = root.join(EVENTS_DIR);
            let mut writer = EventWriter::open(&dir, "a").unwrap();
            writer.append("status", None, json!({})).unwrap();
            writer.append("status", None, json!({})).unwrap();
            drop(writer);
            let victim = root.join("victim");
            // An index this log must never adopt through a link.
            let target = serde_json::to_vec(&json!({
                "schema": INDEX_SCHEMA, "last_seq": 99, "last_generation": 9,
            }))
            .unwrap();
            fs::write(&victim, &target).unwrap();
            fs::remove_file(dir.join(INDEX_FILE)).unwrap();
            match label {
                "pipe" => make_fifo(&dir.join(INDEX_FILE)),
                "link" => std::os::unix::fs::symlink(&victim, dir.join(INDEX_FILE)).unwrap(),
                _ => fs::create_dir_all(dir.join(INDEX_FILE)).unwrap(),
            }
            let shown = dir.clone();
            assert_eq!(without_hanging(move || read_index(&shown)), None, "{label}");
            if label == "directory" {
                // Read as no index, and the rename that cannot replace a
                // directory is a named failure, not a hang or a deletion.
                refuses(EventWriter::open(&dir, "a"), &dir.join(INDEX_FILE));
                fs::remove_dir_all(root).unwrap();
                continue;
            }
            let shown = dir.clone();
            let mut writer = without_hanging(move || EventWriter::open(&shown, "a").unwrap());
            assert_eq!(writer.generation(), 2, "{label}");
            assert_eq!(
                writer.append("status", None, json!({})).unwrap(),
                3,
                "{label}"
            );
            writer.write_index().unwrap();
            assert!(
                fs::symlink_metadata(dir.join(INDEX_FILE))
                    .unwrap()
                    .file_type()
                    .is_file(),
                "{label}: a whole index renamed into place"
            );
            assert_eq!(read_index(&dir).unwrap()["last_seq"], 3, "{label}");
            assert_eq!(fs::read(&victim).unwrap(), target, "{label}");
            drop(writer);
            fs::remove_dir_all(root).unwrap();
        }

        // A pipe or a link at the old predictable temporary name is not
        // opened, truncated or followed by an index write at all.
        let root = scratch("index-temporary");
        let dir = root.join(EVENTS_DIR);
        let writer = EventWriter::open(&dir, "a").unwrap();
        let temporary = dir.join(format!(".index.{}.tmp", std::process::id()));
        make_fifo(&temporary);
        let writer = without_hanging(move || {
            writer.write_index().unwrap();
            writer
        });
        assert!(!fs::symlink_metadata(&temporary)
            .unwrap()
            .file_type()
            .is_file());
        fs::remove_file(&temporary).unwrap();
        let victim = root.join("victim");
        fs::write(&victim, b"the target, whole\n").unwrap();
        std::os::unix::fs::symlink(&victim, &temporary).unwrap();
        writer.write_index().unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"the target, whole\n");
        assert!(fs::symlink_metadata(&temporary)
            .unwrap()
            .file_type()
            .is_symlink());
        let bytes = fs::read(dir.join(INDEX_FILE)).unwrap();
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert!(String::from_utf8(bytes).unwrap().contains("\n  \""));
        assert_eq!(
            fs::metadata(dir.join(INDEX_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(writer);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_or_short_write_ends_the_writer_not_the_next_event() {
        // #3031: a short write left the partial line, `next_seq` and the
        // writer all usable, so an emit the wrapper ignores was followed
        // by the same `seq` concatenated onto it, and both events were
        // lost to every reader.
        use std::os::fd::{AsRawFd, FromRawFd};
        let root = scratch("short-write");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        // A nearly full nonblocking pipe in place of the file: one
        // `write(2)` of a long event lands the space there is, and no
        // more, which is the shape of a disk-full short write.
        let mut descriptors = [0; 2];
        // SAFETY: pipe fills two descriptors this test owns.
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0, "pipe");
        // SAFETY: each descriptor was just made by pipe and is owned here.
        let mut reader = unsafe { File::from_raw_fd(descriptors[0]) };
        // SAFETY: as above, for the writing end.
        let mut pipe = unsafe { File::from_raw_fd(descriptors[1]) };
        // SAFETY: fcntl on this test's own descriptor.
        let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        // SAFETY: the flags just read, plus O_NONBLOCK, on the same file.
        assert_eq!(
            unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        let mut filled = 0;
        loop {
            match pipe.write(&[b'x'; 4096]) {
                Ok(written) => {
                    assert_eq!(written, 4096);
                    filled += written;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("filling the pipe: {error}"),
            }
        }
        reader.read_exact(&mut [0; 4096]).unwrap();
        writer.file = pipe;
        let error = writer
            .append("assistant.text", None, json!({"text": "y".repeat(10_000)}))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero, "{error}");
        assert!(error.to_string().contains("short event write"), "{error}");
        assert_eq!(writer.next_seq(), 2, "the seq the partial line carried");
        // Room again, so a writer that went on would land this event.
        reader.read_exact(&mut [0; 4096]).unwrap();
        let error = writer.append("status", None, json!({})).unwrap_err();
        assert!(error.to_string().contains("already failed"), "{error}");
        assert_eq!(writer.next_seq(), 2);
        drop(writer);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len(), filled - 4096, "nothing more was written");
        assert!(!bytes.contains(&b'\n'), "no event after the partial one");
        fs::remove_dir_all(root).unwrap();

        // A write error ends the writer the same way, and a fresh writer
        // repairs the partial tail a short real write leaves.
        let root = scratch("failed-write");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        let before = fs::read(dir.join("1.jsonl")).unwrap();
        writer.file = File::open(dir.join("1.jsonl")).unwrap();
        assert!(writer.append("status", None, json!({})).is_err());
        assert_eq!(writer.next_seq(), 2);
        // A writable file again: the refusal is the writer's, not the
        // descriptor's, and it writes nothing.
        writer.file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        let error = writer.append("status", None, json!({})).unwrap_err();
        assert!(error.to_string().contains("already failed"), "{error}");
        assert_eq!(fs::read(dir.join("1.jsonl")).unwrap(), before);
        drop(writer);
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.join("1.jsonl"))
            .unwrap();
        file.write_all(b"{\"v\":1,\"seq\":2,").unwrap();
        drop(file);
        let mut fresh = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(fresh.generation(), 2);
        assert_eq!(fresh.next_seq(), 2);
        assert_eq!(fresh.append("status", None, json!({})).unwrap(), 2);
        assert_eq!(fs::read(dir.join("1.jsonl")).unwrap(), before);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1, 2]);
        drop(fresh);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn counters_at_the_limit_refuse_or_saturate_never_wrap() {
        // #3031: each of these panicked in debug and wrapped to a reused
        // generation, `seq` or segment in release.
        for (label, index) in [
            (
                "max-seq",
                json!({"schema": INDEX_SCHEMA, "last_seq": u64::MAX}),
            ),
            (
                "max-generation",
                json!({"schema": INDEX_SCHEMA, "last_generation": u64::MAX}),
            ),
        ] {
            let root = scratch(label);
            let dir = root.join(EVENTS_DIR);
            put_index(&dir, index);
            let error = refuses(EventWriter::open(&dir, "a"), &dir);
            assert!(error.contains(&u64::MAX.to_string()), "{error}");
            assert!(
                segments(&dir).unwrap().is_empty(),
                "{label}: nothing created"
            );
            fs::remove_dir_all(root).unwrap();
        }
        // The same values reached through the segments, not the index.
        let root = scratch("max-segment-names");
        let dir = root.join(EVENTS_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{}.jsonl", u64::MAX)), b"").unwrap();
        let error = refuses(EventWriter::open(&dir, "a"), &dir);
        assert!(error.contains(&u64::MAX.to_string()), "{error}");
        fs::remove_file(dir.join(format!("{}.jsonl", u64::MAX))).unwrap();
        fs::write(dir.join("1.jsonl"), event_line(u64::MAX)).unwrap();
        let error = refuses(EventWriter::open(&dir, "a"), &dir);
        assert!(error.contains(&u64::MAX.to_string()), "{error}");
        assert_eq!(segment_names(&dir), vec!["1.jsonl"], "nothing created");
        fs::remove_dir_all(root).unwrap();

        // A representable `next_seq` with no successor refuses before a
        // byte, where the event used to be written and the increment
        // after it overflowed.
        let root = scratch("max-next-seq");
        let dir = root.join(EVENTS_DIR);
        put_index(
            &dir,
            json!({"schema": INDEX_SCHEMA, "last_seq": u64::MAX - 1}),
        );
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(writer.next_seq(), u64::MAX);
        for _ in 0..2 {
            let error = writer.append("status", None, json!({})).unwrap_err();
            assert!(error.to_string().contains(&u64::MAX.to_string()), "{error}");
            assert_eq!(writer.next_seq(), u64::MAX);
            assert_eq!(fs::metadata(dir.join("1.jsonl")).unwrap().len(), 0);
        }
        drop(writer);
        fs::remove_dir_all(root).unwrap();

        let root = scratch("max-turn-segment");
        let dir = root.join(EVENTS_DIR);
        put_index(&dir, json!({"schema": INDEX_SCHEMA, "last_turn": u64::MAX}));
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        assert_eq!(writer.begin_turn(), u64::MAX, "a turn repeats");
        assert_eq!(writer.begin_turn(), u64::MAX);
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 1);
        assert_eq!(read_all(&dir).unwrap()[0].turn, u64::MAX);
        writer.segment = u64::MAX;
        let error = writer.rotate().unwrap_err();
        assert!(error.to_string().contains(&u64::MAX.to_string()), "{error}");
        assert_eq!(writer.segment(), u64::MAX);
        drop(writer);
        fs::remove_dir_all(root).unwrap();

        // The byte count saturates into a rotation instead of wrapping
        // back under the limit.
        let root = scratch("max-segment-bytes");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.segment_bytes = u64::MAX;
        writer.set_segment_limit(u64::MAX);
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 1);
        assert_eq!(writer.segment(), 1);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1]);
        drop(writer);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_offset_past_the_end_says_so_and_a_pruned_segment_is_skipped() {
        // #3031: seeking past the end read nothing and returned the same
        // offset, so a shrunken segment polled quiet for ever.
        let root = scratch("offset");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.append("status", None, json!({})).unwrap();
        writer.append("status", None, json!({})).unwrap();
        drop(writer);
        let path = dir.join("1.jsonl");
        let length = fs::metadata(&path).unwrap().len();
        let (events, offset, unreadable) = read_from(&path, length).unwrap();
        assert!(events.is_empty());
        assert_eq!((offset, unreadable), (length, 0), "the end itself reads");
        let error = refuses(read_from(&path, 9999), &path);
        assert!(error.contains("9999"), "{error}");
        assert!(error.contains(&length.to_string()), "{error}");
        // The follower over a segment truncated under its complete offset
        // says so through its callers' existing error path.
        let mut follower = Follower::new(&dir);
        assert_eq!(seqs(&follower.poll().unwrap()), vec![1, 2]);
        let first = line_lengths(&path)[0];
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(first)
            .unwrap();
        refuses(follower.poll(), &path);
        // A segment pruned meanwhile keeps its kind, so every caller that
        // skipped one still does.
        let listed = segments(&dir).unwrap();
        fs::remove_file(&path).unwrap();
        let error = read_from(&path, 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "{error}"
        );
        assert!(read_segments(&listed).unwrap().is_empty());
        assert_eq!(segment_holding(&listed, 2).unwrap(), 0);
        assert!(read_recent(&dir, 9999).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failure_after_a_whole_event_leaves_a_writer_that_continues() {
        // #3031: rotation held the new file under the old segment number
        // until its directory sync, so a failure after the create branded
        // every later append `AlreadyExists` after writing, for ever. A
        // prune failure stands in for that sync here, at the same seam.
        let root = scratch("rotate-prune");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.set_segment_limit(250);
        make_fifo(&dir.join("9.jsonl"));
        refuses(
            writer.append("assistant.text", None, json!({"text": "x".repeat(300)})),
            &dir.join("9.jsonl"),
        );
        assert_eq!(writer.segment(), 1, "the segment it actually holds");
        assert_eq!(writer.next_seq(), 2);
        fs::remove_file(dir.join("9.jsonl")).unwrap();
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 2);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1, 2]);
        assert_eq!(
            seqs(&read_from(&dir.join("1.1.jsonl"), 0).unwrap().0),
            vec![2]
        );
        drop(writer);
        fs::remove_dir_all(root).unwrap();

        // A failed create is the other side: the old segment stays held,
        // the crossing event is whole, and the next append retries.
        let root = scratch("rotate-exists");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        writer.set_segment_limit(250);
        fs::write(dir.join("1.1.jsonl"), b"").unwrap();
        let error = writer
            .append("assistant.text", None, json!({"text": "x".repeat(300)}))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
        assert_eq!((writer.segment(), writer.next_seq()), (0, 2));
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1]);
        fs::remove_file(dir.join("1.1.jsonl")).unwrap();
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 2);
        assert_eq!(writer.segment(), 1, "the next append rotated");
        assert_eq!(writer.append("status", None, json!({})).unwrap(), 3);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1, 2, 3]);
        assert_eq!(
            seqs(&read_from(&dir.join("1.1.jsonl"), 0).unwrap().0),
            vec![3]
        );
        drop(writer);
        fs::remove_dir_all(root).unwrap();

        // And an index write that fails after a complete, synced line.
        let root = scratch("index-failure");
        let dir = root.join(EVENTS_DIR);
        let mut writer = EventWriter::open(&dir, "a").unwrap();
        fs::remove_file(dir.join(INDEX_FILE)).unwrap();
        fs::create_dir_all(dir.join(INDEX_FILE)).unwrap();
        refuses(
            writer.append("turn.started", None, json!({})),
            &dir.join(INDEX_FILE),
        );
        assert_eq!(writer.next_seq(), 2);
        assert_eq!(seqs(&read_all(&dir).unwrap()), vec![1]);
        fs::remove_dir(dir.join(INDEX_FILE)).unwrap();
        assert_eq!(writer.append("turn.ended", None, json!({})).unwrap(), 2);
        assert_eq!(read_index(&dir).unwrap()["last_seq"], 2);
        drop(writer);
        fs::remove_dir_all(root).unwrap();
    }
}
