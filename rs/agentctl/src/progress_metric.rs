//! A progress metric declared for an agent (`agentctl progress`, #570 agent-progress-monitoring).
//!
//! Activity is not progress. A lane can write a status line every hour, keep its screen moving,
//! and still not move its goal for a day; one did, and its own status file said so ("remain
//! ZERO") while every outside signal said it was busy. A dispatcher that knows what progress
//! looks like declares it: a file the lane updates, optionally narrowed to the lines that carry
//! the count, or a command whose output is the count. `agentctl watch-agents` reads it every
//! pass and tells the coordinator when it has not changed for the declared number of hours while
//! the agent is working.
//!
//! Declarations live in `REGISTRY/.progress/NAME.json` (schema `agentctl-progress/v1`), beside
//! the records and outside every agent's own directory.
//!
//! A file metric is the whole file, however large it grows (#3027 progress-metric). The pass
//! streams the length the file had when it was opened, in bounded memory, to a fingerprint of
//! the whole file or of its matching lines plus the newest line a notice quotes; it never takes
//! a head that an appended status file can outgrow, or a tail whose matching lines heartbeats
//! can push out until activity looks like progress. A pipe or another non-regular file where a
//! metric or a declaration belongs is refused rather than waited on, a declaration is judged on
//! load by the rules that wrote it, and a command's output past its limit is refused by name
//! instead of being truncated or left to a `SIGPIPE`.

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::AgentError;

/// Schema of a declaration.
pub const SCHEMA: &str = "agentctl-progress/v1";
/// Most bytes one declaration may hold. A declaration is a path or a shell
/// line and two numbers, so this is headroom for a long command and unknown
/// v1 fields, not a new policy on what may be declared: [`declare`] refuses
/// an encoded declaration past it, so it never writes one [`load`] refuses.
const MAX_DECLARATION_BYTES: u64 = 64 * 1024;
/// Bytes of a metric command's output kept; past this the output is refused.
const OUTPUT_LIMIT: u64 = 64 << 10;
/// Bytes of a metric file read at once. The file itself has no limit: no
/// writer bounds an appended status file, so the pass streams it.
const FILE_CHUNK_BYTES: usize = 8 * 1024;
/// Bytes kept of one metric line, from its first non-blank byte, for the line
/// a notice quotes. The rest of the line is still fingerprinted.
const QUOTED_LINE_BYTES: usize = 4 * 1024;
/// What opens a file metric's comparison value, before its fingerprint.
const FILE_VALUE_PREFIX: &str = "agentctl-progress-file/v1 sha256:";
/// How long a metric command may run.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// Characters of a metric value quoted in a notice.
const QUOTED_CHARS: usize = 120;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// What counts as progress for one agent.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Declaration {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// A file the agent updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// Only the file's lines containing this text count (default: the whole file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matching: Option<String>,
    /// A shell command whose standard output is the metric, run in the agent's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Hours the metric may stay unchanged while the agent works before the coordinator is told.
    pub hours: f64,
    /// Unix seconds the declaration was written.
    pub declared_at: f64,
}

/// One reading of a metric.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// The metric's current value, when it could be read, for comparison
    /// between passes: a command's trimmed output, or a file's fingerprint
    /// with the newest relevant line after it (see [`Reading::quoted`]).
    /// Nothing may read a file's value as the file.
    pub value: Option<String>,
    /// Why it could not be read.
    pub error: Option<String>,
    /// How long it may stay unchanged, in seconds.
    pub window_seconds: f64,
    /// What was read, for a notice: the file or the command.
    pub source: String,
}

impl Reading {
    /// The value bounded for a notice: its last non-blank relevant line,
    /// which for an appended status file is the newest. A file reading
    /// carries that line, already bounded, after its fingerprint, so the
    /// fingerprint is never quoted and a file with no such line quotes
    /// nothing; any other value is judged by its own lines.
    #[must_use]
    pub fn quoted(&self) -> String {
        let Some(value) = self.value.as_deref() else {
            return String::new();
        };
        let filed = value
            .strip_prefix(FILE_VALUE_PREFIX)
            .and_then(|rest| rest.split_once('\n'))
            .filter(|(digest, _)| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        if let Some((_, quoted)) = filed {
            return quoted.to_owned();
        }
        value
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().chars().take(QUOTED_CHARS).collect())
            .unwrap_or_default()
    }
}

/// Where `name`'s declaration lives in `registry`.
#[must_use]
pub fn path(registry: &Path, name: &str) -> PathBuf {
    registry.join(".progress").join(format!("{name}.json"))
}

/// The rules a declaration is written and read by: exactly one source,
/// `--matching` only on a file, and a window a pass can compare. A finite
/// number of hours whose seconds overflow is refused with the rest, because
/// an infinite window is a metric that can never be reported, and a window
/// at or under zero is one reported at once. Nothing else is judged: an
/// empty path, needle or command is what [`declare`] always took, and a
/// reader may not invent a stricter declaration than the writer's.
fn validate(
    file: Option<&Path>,
    matching: Option<&str>,
    command: Option<&str>,
    hours: f64,
) -> std::result::Result<(), String> {
    if file.is_some() == command.is_some() {
        return Err("declare exactly one of a file or a command".to_owned());
    }
    if matching.is_some() && file.is_none() {
        return Err("--matching narrows a --file metric".to_owned());
    }
    if !(hours.is_finite() && hours > 0.0 && (hours * 3600.0).is_finite()) {
        return Err("hours must be a positive number whose window in seconds is finite".to_owned());
    }
    Ok(())
}

/// [`validate`] for a whole declaration, with its schema and the time it
/// claims. A future `declared_at` is left alone: nothing judges a metric
/// by it, and a clock that jumped is not a corrupt declaration.
fn validate_declaration(declaration: &Declaration) -> std::result::Result<(), String> {
    if declaration.schema != SCHEMA {
        return Err(format!(
            "schema {:?}, expected {SCHEMA}",
            declaration.schema
        ));
    }
    validate(
        declaration.file.as_deref(),
        declaration.matching.as_deref(),
        declaration.command.as_deref(),
        declaration.hours,
    )?;
    if !(declaration.declared_at.is_finite() && declaration.declared_at >= 0.0) {
        return Err(format!(
            "declared_at {} is not a unix time",
            declaration.declared_at
        ));
    }
    Ok(())
}

/// `name`'s declaration, or `None` when it has none, as one bounded
/// private regular file. A missing file or directory is `None`; a dangling
/// link is not missing, because `O_NOFOLLOW` refuses it as it refuses a
/// link to a valid declaration, and `O_NONBLOCK` means a pipe where a
/// declaration belongs is rejected by the type check instead of holding a
/// watch pass for ever. Unknown fields stay ignored, so a newer v1 writer
/// still reads, and the file is left alone whatever is wrong with it.
pub fn load(registry: &Path, name: &str) -> Result<Option<Declaration>> {
    let path = path(registry, name);
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(format!("cannot read {}: {error}", path.display()))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    // No links left means a writer renamed a replacement over the file, or
    // removed it, after it was opened. Declarations are written whole and
    // renamed into place, so what was opened is a complete earlier copy.
    // More than one link is a hard link to the declaration, and is refused.
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() > 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(fail(format!(
            "{} is not a private owner-only regular file",
            path.display()
        )));
    }
    if metadata.len() > MAX_DECLARATION_BYTES {
        return Err(fail(format!(
            "{} is {} bytes, over the {MAX_DECLARATION_BYTES}-byte declaration limit",
            path.display(),
            metadata.len()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_DECLARATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(fail(format!(
            "{} changed while it was read",
            path.display()
        )));
    }
    let declaration: Declaration = serde_json::from_slice(&bytes).map_err(|error| {
        fail(format!(
            "{} is not a progress declaration: {error}",
            path.display()
        ))
    })?;
    validate_declaration(&declaration).map_err(|reason| {
        fail(format!(
            "{} is not a valid progress declaration: {reason}",
            path.display()
        ))
    })?;
    Ok(Some(declaration))
}

/// Write `name`'s declaration: a file or a command, and the hours it may stay unchanged.
pub fn declare(
    registry: &Path,
    name: &str,
    file: Option<PathBuf>,
    matching: Option<String>,
    command: Option<String>,
    hours: f64,
) -> Result<Declaration> {
    validate(
        file.as_deref(),
        matching.as_deref(),
        command.as_deref(),
        hours,
    )
    .map_err(fail)?;
    let declaration = Declaration {
        schema: SCHEMA.to_owned(),
        file,
        matching,
        command,
        hours,
        declared_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64()),
    };
    let value = serde_json::to_value(&declaration).map_err(|error| fail(error.to_string()))?;
    // What `atomic_json` writes: the pretty document and its newline.
    let encoded = serde_json::to_string_pretty(&value)
        .map_err(|error| fail(error.to_string()))?
        .len()
        + 1;
    if u64::try_from(encoded).unwrap_or(u64::MAX) > MAX_DECLARATION_BYTES {
        return Err(fail(format!(
            "the progress declaration is {encoded} bytes, over the \
             {MAX_DECLARATION_BYTES}-byte declaration limit"
        )));
    }
    let path = path(registry, name);
    let directory = path.parent().expect("declaration path has a directory");
    crate::agent::create_private_directory(directory, "progress declarations", false, false)?;
    crate::agent::atomic_json(&path, &value)?;
    Ok(declaration)
}

/// Remove `name`'s declaration; `true` when there was one.
pub fn clear(registry: &Path, name: &str) -> Result<bool> {
    let path = path(registry, name);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(fail(format!("cannot remove {}: {error}", path.display()))),
    }
}

/// One line of a metric file while it is streamed: its own fingerprint, so
/// a line counts only once the whole of it is known to match, the bytes a
/// needle could still be completed from, and the head a notice may quote.
/// A line of any length costs the same memory.
struct LineScan {
    hasher: Sha256,
    len: u64,
    matched: bool,
    overlap: Vec<u8>,
    quoted: Vec<u8>,
    started: bool,
}

impl LineScan {
    fn new(needle: Option<&[u8]>) -> Self {
        Self {
            hasher: Sha256::new(),
            len: 0,
            // An empty needle is in every line, as it was when the file was
            // read whole and its lines were filtered by it.
            matched: needle.is_some_and(<[u8]>::is_empty),
            overlap: Vec::new(),
            quoted: Vec::new(),
            started: false,
        }
    }

    fn feed(&mut self, bytes: &[u8], needle: Option<&[u8]>) {
        self.hasher.update(bytes);
        self.len += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if let Some(needle) = needle.filter(|needle| !needle.is_empty()) {
            if !self.matched {
                // The needle in these bytes, or completed across the join
                // with the bytes before them: a chunk boundary is not a
                // line boundary, and a count split by one still counts.
                let mut joined = self.overlap.clone();
                joined.extend_from_slice(&bytes[..bytes.len().min(needle.len() - 1)]);
                self.matched = contains(bytes, needle) || contains(&joined, needle);
            }
            let keep = needle.len() - 1;
            if bytes.len() >= keep {
                self.overlap = bytes[bytes.len() - keep..].to_vec();
            } else {
                self.overlap.extend_from_slice(bytes);
                let excess = self.overlap.len().saturating_sub(keep);
                self.overlap.drain(..excess);
            }
        }
        let mut rest = bytes;
        if !self.started {
            while rest.first().is_some_and(u8::is_ascii_whitespace) {
                rest = &rest[1..];
            }
            self.started = !rest.is_empty();
        }
        let room = QUOTED_LINE_BYTES.saturating_sub(self.quoted.len());
        self.quoted.extend_from_slice(&rest[..rest.len().min(room)]);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Fold one finished line into a file's fingerprint and quoted line. Lines
/// are split at a newline and fingerprinted without it, a carriage return
/// included, so an unterminated last line counts as the same line
/// terminated; each matching line goes in by its length and its own
/// fingerprint, so lines cannot be joined or split into the same metric.
fn finish_line(line: LineScan, matching: bool, fingerprint: &mut Sha256, quoted: &mut String) {
    if matching && !line.matched {
        return;
    }
    if matching {
        fingerprint.update(line.len.to_le_bytes());
        fingerprint.update(line.hasher.finalize());
    }
    if line.started {
        // Bytes, not text: one byte no encoding claims must not blind the
        // metric for ever, and the quote alone reads it lossily.
        let text = String::from_utf8_lossy(&line.quoted);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            *quoted = trimmed.chars().take(QUOTED_CHARS).collect();
        }
    }
}

/// A file metric's comparison value: a fingerprint of the whole file, or
/// of the needle and every line containing it, and the newest relevant
/// line. The link a dispatcher declared is followed and no owner, mode or
/// link count is asked, because the file is the agent's own status at its
/// umask's mode, not registry state; `O_NONBLOCK` and the type check
/// through the descriptor are what keep a pipe or a device from holding
/// the pass. Exactly the length opened is streamed, so an append during
/// the pass is the next pass's progress and a file cut short under the
/// pass is an error rather than a shorter metric.
fn read_file(path: &Path, matching: Option<&str>) -> std::result::Result<String, String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let needle = matching.map(str::as_bytes);
    let mut fingerprint = Sha256::new();
    fingerprint.update(b"agentctl-progress-file/v1\0");
    match needle {
        None => fingerprint.update([0]),
        Some(needle) => {
            fingerprint.update([1]);
            fingerprint.update(
                u64::try_from(needle.len())
                    .unwrap_or(u64::MAX)
                    .to_le_bytes(),
            );
            fingerprint.update(needle);
        }
    }
    let mut quoted = String::new();
    let mut line = LineScan::new(needle);
    let mut remaining = metadata.len();
    let mut buffer = [0_u8; FILE_CHUNK_BYTES];
    while remaining > 0 {
        let want = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(FILE_CHUNK_BYTES);
        let count = file
            .read(&mut buffer[..want])
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if count == 0 {
            return Err(format!("{} changed while it was read", path.display()));
        }
        remaining -= u64::try_from(count).unwrap_or(u64::MAX);
        let chunk = &buffer[..count];
        if needle.is_none() {
            fingerprint.update(chunk);
        }
        let mut rest = chunk;
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            line.feed(&rest[..end], needle);
            let finished = std::mem::replace(&mut line, LineScan::new(needle));
            finish_line(finished, needle.is_some(), &mut fingerprint, &mut quoted);
            rest = &rest[end + 1..];
        }
        line.feed(rest, needle);
    }
    if line.len > 0 {
        finish_line(line, needle.is_some(), &mut fingerprint, &mut quoted);
    }
    Ok(format!(
        "{FILE_VALUE_PREFIX}{:x}\n{quoted}",
        fingerprint.finalize()
    ))
}

/// Read the metric `declaration` describes; a command runs in `cwd`. A
/// declaration no writer could have written is an error with no window a
/// pass could report it by, never a reading of neither source, of the
/// first of two, or of a window at or under zero: [`load`] refuses one
/// already, and a declaration built in memory is judged the same.
#[must_use]
pub fn read(declaration: &Declaration, cwd: &Path) -> Reading {
    if let Err(reason) = validate_declaration(declaration) {
        return Reading {
            error: Some(format!("not a valid progress declaration: {reason}")),
            window_seconds: f64::INFINITY,
            ..Reading::default()
        };
    }
    let mut reading = Reading {
        window_seconds: declaration.hours * 3600.0,
        ..Reading::default()
    };
    if let Some(file) = &declaration.file {
        let file = if file.is_absolute() {
            file.clone()
        } else {
            cwd.join(file)
        };
        reading.source = file.display().to_string();
        match read_file(&file, declaration.matching.as_deref()) {
            Ok(value) => reading.value = Some(value),
            Err(error) => reading.error = Some(error),
        }
    } else if let Some(command) = &declaration.command {
        reading.source = format!("`{command}`");
        match run(command, cwd) {
            Ok(output) => reading.value = Some(output),
            Err(error) => reading.error = Some(error),
        }
    }
    reading
}

/// Run `command` with `sh -c` in `cwd`, bounded in time and output; its standard output, or why
/// it failed.
fn run(command: &str, cwd: &Path) -> std::result::Result<String, String> {
    use std::os::unix::process::CommandExt;
    // Its own process group, so a background child it leaves behind is stopped with it and
    // cannot hold its output open past the pass.
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot run the metric command: {error}"))?;
    let group = i32::try_from(child.id()).unwrap_or(0);
    let stop_group = || {
        if group > 0 {
            // SAFETY: kill has no memory-safety preconditions; the group is the one spawned here.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // One byte past the limit, so output past it is known to be past
        // it: taken at the limit alone it read as a value that had stopped
        // moving when the writer got its bytes into the pipe, and as a
        // `SIGPIPE` naming nothing when it did not.
        let mut bytes = Vec::new();
        let read = stdout
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(read);
    });
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                stop_group();
                let _ = child.wait();
                return Err(format!(
                    "the metric command ran past {} s and was stopped",
                    COMMAND_TIMEOUT.as_secs()
                ));
            }
            Err(error) => {
                stop_group();
                return Err(format!("cannot wait for the metric command: {error}"));
            }
        }
    };
    stop_group();
    let bytes = receiver
        .recv_timeout(Duration::from_secs(1))
        .map_err(|_| "the metric command's output stayed open after it exited".to_owned())?
        .map_err(|error| format!("cannot read the metric command's output: {error}"))?;
    // Before the status: a command stopped by the closed pipe its oversize
    // output met failed because of the limit, and that is what is named.
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > OUTPUT_LIMIT {
        return Err(format!(
            "the metric command's output is over the {OUTPUT_LIMIT}-byte limit"
        ));
    }
    if !status.success() {
        return Err(format!("the metric command failed ({status})"));
    }
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        crate::turn_state::tests::scratch()
    }

    fn file_declaration(matching: Option<&str>) -> Declaration {
        Declaration {
            schema: SCHEMA.to_owned(),
            file: Some(PathBuf::from("status.md")),
            matching: matching.map(str::to_owned),
            command: None,
            hours: 6.0,
            declared_at: 0.0,
        }
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// `work` on a thread, so a reader that waits on a pipe is a red test
    /// in five seconds instead of a hung suite.
    fn without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the reader did not wait")
    }

    #[test]
    fn a_declaration_round_trips_and_clears() {
        let registry = scratch();
        assert_eq!(load(&registry, "lane").unwrap(), None);
        let declared = declare(
            &registry,
            "lane",
            Some(PathBuf::from("status.md")),
            Some("crashes recorded".to_owned()),
            None,
            6.0,
        )
        .unwrap();
        assert_eq!(load(&registry, "lane").unwrap(), Some(declared));
        assert!(clear(&registry, "lane").unwrap());
        assert!(!clear(&registry, "lane").unwrap());
        assert!(declare(&registry, "lane", None, None, None, 1.0).is_err());
        assert!(declare(
            &registry,
            "lane",
            None,
            Some("x".into()),
            Some("true".into()),
            1.0
        )
        .is_err());
        assert!(declare(&registry, "lane", None, None, Some("true".into()), 0.0).is_err());
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn a_file_metric_counts_only_its_matching_lines() {
        let directory = scratch();
        fs::write(
            directory.join("status.md"),
            "09:00 heartbeat\ncrashes recorded: 0\n10:00 heartbeat\n",
        )
        .unwrap();
        let declaration = declare(
            &directory,
            "lane",
            Some(PathBuf::from("status.md")),
            Some("crashes recorded".to_owned()),
            None,
            6.0,
        )
        .unwrap();
        let first = read(&declaration, &directory);
        // An hourly heartbeat is activity, not progress: the metric does not move.
        fs::write(
            directory.join("status.md"),
            "09:00 heartbeat\ncrashes recorded: 0\n10:00 heartbeat\n11:00 heartbeat\n",
        )
        .unwrap();
        let second = read(&declaration, &directory);
        assert_eq!(first.value, second.value);
        assert_eq!(second.quoted(), "crashes recorded: 0");
        assert_eq!(second.window_seconds, 6.0 * 3600.0);
        fs::write(directory.join("status.md"), "crashes recorded: 1\n").unwrap();
        assert_ne!(read(&declaration, &directory).value, second.value);
        fs::remove_file(directory.join("status.md")).unwrap();
        assert!(read(&declaration, &directory).error.is_some());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_command_metric_is_its_output_and_a_failure_is_an_error() {
        let directory = scratch();
        let ok = Declaration {
            schema: SCHEMA.to_owned(),
            file: None,
            matching: None,
            command: Some("printf '3 replayed\\n'".to_owned()),
            hours: 1.0,
            declared_at: 0.0,
        };
        let reading = read(&ok, &directory);
        assert_eq!(reading.value.as_deref(), Some("3 replayed"));
        assert_eq!(reading.source, "`printf '3 replayed\\n'`");
        let failing = Declaration {
            command: Some("exit 3".to_owned()),
            ..ok
        };
        let reading = read(&failing, &directory);
        assert_eq!(reading.value, None);
        assert!(reading.error.unwrap().contains("failed"));
        // A background child left holding the output cannot hang the pass.
        let lingering = Declaration {
            command: Some("echo 7; sleep 60 &".to_owned()),
            ..failing
        };
        let started = Instant::now();
        assert_eq!(read(&lingering, &directory).value.as_deref(), Some("7"));
        assert!(started.elapsed() < Duration::from_secs(10));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn an_appended_file_past_the_old_head_moves_only_on_its_count() {
        use std::io::{Seek, SeekFrom, Write};
        let directory = scratch();
        let status = directory.join("status.md");
        let matching = file_declaration(Some("crashes recorded"));
        let heartbeat = "heartbeat: still busy, no count here\n";
        // The count first, then heartbeats past the megabyte the reader
        // used to take from the head and freeze at.
        let mut text = String::from("crashes recorded: 0\n");
        while text.len() <= (1 << 20) {
            text.push_str(heartbeat);
        }
        fs::write(&status, &text).unwrap();
        let first = read(&matching, &directory);
        assert_eq!(first.error, None);
        assert_eq!(first.quoted(), "crashes recorded: 0");

        let append = |bytes: &[u8]| {
            fs::OpenOptions::new()
                .append(true)
                .open(&status)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        };
        // Another megabyte of activity is not progress, and matching
        // lines no tail could still hold have not been pushed out of it.
        append(heartbeat.repeat((1 << 20) / heartbeat.len() + 1).as_bytes());
        let busy = read(&matching, &directory);
        assert_eq!(busy.value, first.value);
        assert_eq!(busy.quoted(), "crashes recorded: 0");

        append(b"crashes recorded: 1\n");
        let moved = read(&matching, &directory);
        assert_ne!(moved.value, first.value, "the appended count counts");
        assert_eq!(moved.quoted(), "crashes recorded: 1");
        append(heartbeat.repeat(1024).as_bytes());
        assert_eq!(read(&matching, &directory).value, moved.value);

        // The whole file is the whole file: a heartbeat moves it, and so
        // does a count rewritten where the file began.
        let whole = file_declaration(None);
        let before = read(&whole, &directory);
        append(heartbeat.as_bytes());
        assert_ne!(read(&whole, &directory).value, before.value);
        let matched_before = read(&matching, &directory);
        let mut file = fs::OpenOptions::new().write(true).open(&status).unwrap();
        file.seek(SeekFrom::Start(18)).unwrap();
        file.write_all(b"9").unwrap();
        drop(file);
        assert_ne!(
            read(&matching, &directory).value,
            matched_before.value,
            "an early matching line still counts"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_file_metric_is_its_bytes_across_chunks_and_lines() {
        let directory = scratch();
        let status = directory.join("status.md");
        let count = file_declaration(Some("count:"));
        let reading = |bytes: &[u8], declaration: &Declaration| {
            fs::write(&status, bytes).unwrap();
            read(declaration, &directory)
        };

        // Nothing to quote is nothing quoted, never the fingerprint.
        assert_eq!(reading(b"", &count).quoted(), "");
        assert_eq!(reading(b"heartbeat\n  \n", &count).quoted(), "");
        let newest = reading(b"count: 1\nheartbeat\n  count: 2  \n\n \n", &count);
        assert_eq!(newest.quoted(), "count: 2");
        // An unterminated last line is that line; the whole file still
        // knows its newline.
        assert_eq!(
            reading(b"count: 1", &count).value,
            reading(b"count: 1\n", &count).value
        );
        let whole = file_declaration(None);
        assert_ne!(
            reading(b"count: 1", &whole).value,
            reading(b"count: 1\n", &whole).value
        );
        // Lines cannot be joined into the same metric, a new needle is a
        // new metric over the same lines, and an empty needle is every line.
        assert_ne!(
            reading(b"count: 1 count: 2\n", &count).value,
            reading(b"count: 1\ncount: 2\n", &count).value
        );
        fs::write(&status, "count: 1\n").unwrap();
        assert_ne!(
            read(&count, &directory).value,
            read(&file_declaration(Some("count")), &directory).value
        );
        let every = file_declaration(Some(""));
        assert_ne!(
            reading(b"heartbeat\n", &every).value,
            reading(b"heartbeat\nheartbeat\n", &every).value
        );

        // A needle a chunk boundary splits still matches its line.
        let mut split = "h".repeat(FILE_CHUNK_BYTES - 4);
        split.push_str("\ncount: 7\n");
        let split = reading(split.as_bytes(), &count);
        assert_eq!(split.quoted(), "count: 7");
        // A line far past a chunk is fingerprinted whole and quoted in
        // part: its last byte moves the metric, not the quote.
        let long = |last: u8| {
            let mut line = b"count: ".to_vec();
            line.extend(std::iter::repeat_n(b'y', FILE_CHUNK_BYTES * 3));
            line.push(last);
            line.push(b'\n');
            reading(&line, &count)
        };
        let (one, two) = (long(b'1'), long(b'2'));
        assert_ne!(one.value, two.value);
        assert_eq!(one.quoted().chars().count(), QUOTED_CHARS);
        assert_eq!(one.quoted(), two.quoted());
        // Bytes no encoding claims neither blind the metric nor join two
        // counts into one replacement character.
        let bad = reading(b"count: \xff\n", &count);
        assert_eq!(bad.error, None);
        assert!(bad.quoted().contains('\u{fffd}'), "{:?}", bad.quoted());
        assert_ne!(bad.value, reading(b"count: \xfe\n", &count).value);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_pipe_or_directory_metric_is_refused_and_a_link_is_read() {
        let directory = scratch();
        let status = directory.join("status.md");
        let declaration = file_declaration(Some("count:"));
        make_fifo(&status);
        let (declared, root) = (declaration.clone(), directory.clone());
        let reading = without_hanging(move || read(&declared, &root));
        assert_eq!(reading.value, None);
        assert!(
            reading.error.as_deref().is_some_and(|error| {
                error.contains("not a regular file") && error.contains("status.md")
            }),
            "{reading:?}"
        );
        fs::remove_file(&status).unwrap();
        fs::create_dir(&status).unwrap();
        assert!(read(&declaration, &directory)
            .error
            .is_some_and(|error| error.contains("not a regular file")));
        fs::remove_dir(&status).unwrap();

        // The file is the agent's own, so a link to it at an ordinary mode
        // is read; only registry state is private and unfollowed.
        let real = directory.join("real.md");
        fs::write(&real, "count: 3\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&real, &status).unwrap();
        assert_eq!(read(&declaration, &directory).quoted(), "count: 3");
        fs::remove_file(&real).unwrap();
        assert!(read(&declaration, &directory).error.is_some());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_declaration_is_revalidated_by_the_rules_that_wrote_it() {
        let registry = scratch();
        let path = path(&registry, "lane");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let write = |text: &str| {
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        let valid = r#"{"schema":"agentctl-progress/v1","file":"status.md",
            "matching":"count:","hours":6.0,"declared_at":1.0}"#;
        for (text, why) in [
            (
                r#"{"schema":"agentctl-progress/v1","hours":6.0,"declared_at":1.0}"#,
                "neither source",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","command":"true","hours":6.0,"declared_at":1.0}"#,
                "both sources",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","matching":"c","command":"true","hours":6.0,"declared_at":1.0}"#,
                "a needle on a command",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":0.0,"declared_at":1.0}"#,
                "no window",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":-1.0,"declared_at":1.0}"#,
                "a window under zero",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":1e999,"declared_at":1.0}"#,
                "hours no number holds",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":1e308,"declared_at":1.0}"#,
                "a window that overflows",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":6.0,"declared_at":-1.0}"#,
                "a time before the epoch",
            ),
            (
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":6.0,"declared_at":1e999}"#,
                "a time no number holds",
            ),
            (
                r#"{"schema":"agentctl-progress/v2","file":"s","hours":6.0,"declared_at":1.0}"#,
                "another schema",
            ),
            ("{\"schema\":", "a truncated declaration"),
        ] {
            write(text);
            let error = load(&registry, "lane").unwrap_err().to_string();
            assert!(error.contains("lane.json"), "{why}: {error}");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                text,
                "{why}: left alone"
            );
        }

        // What the writer took, the reader takes: an unknown v1 field, an
        // empty needle, and a clock that jumped forward.
        write(
            r#"{"schema":"agentctl-progress/v1","file":"status.md","matching":"",
                "hours":6.0,"declared_at":9999999999.0,"newer":{"field":1}}"#,
        );
        assert_eq!(
            load(&registry, "lane")
                .unwrap()
                .unwrap()
                .matching
                .as_deref(),
            Some("")
        );
        // A declaration built in memory is judged the same, with no window
        // a pass could report it by and no source read.
        for mut declaration in [
            Declaration {
                file: None,
                matching: None,
                ..file_declaration(None)
            },
            Declaration {
                command: Some("true".to_owned()),
                ..file_declaration(None)
            },
            Declaration {
                hours: -1.0,
                ..file_declaration(None)
            },
        ] {
            declaration.declared_at = 1.0;
            let reading = read(&declaration, &registry);
            assert_eq!(reading.value, None);
            assert_eq!(reading.window_seconds, f64::INFINITY);
            assert!(reading
                .error
                .is_some_and(|error| error.contains("not a valid progress declaration")));
        }
        write(valid);
        assert!(load(&registry, "lane").unwrap().is_some());
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn a_declaration_is_one_bounded_private_regular_file() {
        let registry = scratch();
        let path = path(&registry, "lane");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let valid =
            r#"{"schema":"agentctl-progress/v1","file":"status.md","hours":6.0,"declared_at":1.0}"#;
        let write = |bytes: &[u8]| {
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };

        // At the limit in an unknown field it reads; one byte past it is
        // refused with the limit named, and the writer refuses its own.
        let padded = |bytes: usize| {
            let empty =
                r#"{"schema":"agentctl-progress/v1","file":"s","hours":6.0,"declared_at":1.0,"pad":""}"#
                    .to_owned();
            let mut text = empty.clone();
            text.insert_str(empty.len() - 2, &"x".repeat(bytes - empty.len()));
            text
        };
        let limit = usize::try_from(MAX_DECLARATION_BYTES).unwrap();
        write(padded(limit).as_bytes());
        assert!(load(&registry, "lane").unwrap().is_some());
        write(padded(limit + 1).as_bytes());
        let error = load(&registry, "lane").unwrap_err().to_string();
        assert!(
            error.contains(&MAX_DECLARATION_BYTES.to_string()),
            "{error}"
        );
        assert!(declare(&registry, "other", None, None, Some("x".repeat(limit)), 1.0).is_err());
        assert!(!super::path(&registry, "other").exists(), "nothing written");
        assert!(
            declare(&registry, "other", None, None, Some("true".into()), 1e308).is_err(),
            "a window that overflows is not written either"
        );

        write(valid.as_bytes());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&registry, "lane").is_err(), "a public declaration");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&path, registry.join("other.json")).unwrap();
        assert!(
            load(&registry, "lane").is_err(),
            "a hard-linked declaration"
        );
        fs::remove_file(registry.join("other.json")).unwrap();
        let real = registry.join("real.json");
        fs::rename(&path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert!(load(&registry, "lane").is_err(), "a linked declaration");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load(&registry, "lane").is_err(), "a directory");
        fs::remove_dir(&path).unwrap();
        make_fifo(&path);
        let root = registry.clone();
        let loaded =
            without_hanging(move || load(&root, "lane").map_err(|error| error.to_string()));
        assert!(loaded.is_err(), "a pipe is refused, not waited on");
        assert!(clear(&registry, "lane").unwrap(), "and can be cleared");
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn a_command_output_past_its_limit_is_refused_by_name() {
        let directory = scratch();
        let command = |bytes: u64| Declaration {
            schema: SCHEMA.to_owned(),
            file: None,
            matching: None,
            command: Some(format!(r"head -c {bytes} /dev/zero | tr '\0' a")),
            hours: 1.0,
            declared_at: 0.0,
        };
        let at = read(&command(OUTPUT_LIMIT), &directory);
        assert_eq!(
            at.value.as_deref().map(str::len),
            usize::try_from(OUTPUT_LIMIT).ok(),
            "{:?}",
            at.error
        );
        // One byte past it, which the pipe holds whole, and far past it,
        // where the writer meets the closed pipe: the limit either way.
        for bytes in [OUTPUT_LIMIT + 1, OUTPUT_LIMIT + 4096] {
            let reading = read(&command(bytes), &directory);
            assert_eq!(reading.value, None);
            let error = reading.error.expect("oversize output refused");
            assert!(error.contains(&OUTPUT_LIMIT.to_string()), "{error}");
        }
        fs::remove_dir_all(&directory).unwrap();
    }
}
