//! The landing queue (`agentctl hold`): which agent lands after which.
//!
//! A coordinator that serializes landings tells a ready child to hold until another child has
//! landed. `agentctl hold NAME --after OTHER` writes that down in `REGISTRY/landing-queue.json`,
//! and `agentctl watch-agents` reads it when OTHER finishes its turn with a verdict: the notice
//! that reports the finish also says NAME is next, and the hold is marked released by that turn.
//! A chain (B after A, C after B) advances one step per finish. The watcher still types only
//! into the coordinator; giving NAME the go stays the coordinator's decision.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::AgentError;

/// Schema of `landing-queue.json`.
pub const SCHEMA: &str = "agentctl-landing-queue/v1";
/// Seconds a released hold stays listed before a later write prunes it.
const RELEASED_KEEP_SECONDS: f64 = 24.0 * 3600.0;
/// Largest queue file read or written: one bound, so a write can never
/// leave a queue the reader truncates (#3028).
const MAX_BYTES: u64 = 1 << 20;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// One holder: `name` lands after `after` has finished.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Hold {
    /// The agent that waits.
    pub name: String,
    /// The agent whose finish releases it.
    pub after: String,
    /// Free text repeated in the release notice, such as what the holder is ready to land.
    #[serde(default)]
    pub note: String,
    /// Seconds since the Unix epoch when the hold was recorded.
    pub since: f64,
    /// The finished turn that released the hold (`AGENT:TURN`), once released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_by: Option<String>,
    /// Seconds since the Unix epoch when the hold was released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<f64>,
}

/// The whole queue file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LandingQueue {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Holds in the order they were recorded.
    pub holds: Vec<Hold>,
}

impl Default for LandingQueue {
    fn default() -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            holds: Vec::new(),
        }
    }
}

/// The queue file of `registry`.
#[must_use]
pub fn path(registry: &Path) -> PathBuf {
    registry.join("landing-queue.json")
}

/// Whether `value` is a registered-agent name: 1-32 lowercase letters, digits, and hyphens,
/// starting with a letter.
#[must_use]
pub fn valid_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// Whether `queue` is one this tool could have written (#3028): the
/// schema exactly, one hold per name, both names real agent names and
/// different, a finite non-negative `since`, and a release that is
/// whole or absent. [`load`] and [`update`] share it, so the closure a
/// caller hands `update` cannot write what the reader refuses.
///
/// There is deliberately no order between `released_at` and `since`: a
/// clock that steps backwards between a hold and its finish is a queue
/// this tool wrote, and it must still load. A cycle is legal too,
/// because the watcher only announces a finish, so a cycle advances
/// one step per finish like a chain and deadlocks nothing. A note is
/// the coordinator's own free text, newlines and controls included,
/// bounded only by the whole file, and a missing note stays legal.
fn validate(path: &Path, queue: &LandingQueue) -> Result<()> {
    if queue.schema != SCHEMA {
        return Err(fail(format!(
            "{} has schema {:?}, expected {SCHEMA}",
            path.display(),
            queue.schema
        )));
    }
    let mut names = HashSet::new();
    for hold in &queue.holds {
        for value in [&hold.name, &hold.after] {
            if !valid_name(value) {
                return Err(fail(format!(
                    "{} names {value:?}, which is not an agent name",
                    path.display()
                )));
            }
        }
        if hold.name == hold.after {
            return Err(fail(format!(
                "{} holds {} for itself",
                path.display(),
                hold.name
            )));
        }
        if !names.insert(hold.name.as_str()) {
            return Err(fail(format!(
                "{} holds {} more than once",
                path.display(),
                hold.name
            )));
        }
        if !hold.since.is_finite() || hold.since < 0.0 {
            return Err(fail(format!(
                "{} gives {} a since that is not a finite, non-negative time",
                path.display(),
                hold.name
            )));
        }
        match (&hold.released_by, hold.released_at) {
            (None, None) => {}
            (Some(by), Some(at)) => {
                if by.is_empty() {
                    return Err(fail(format!(
                        "{} releases {} with an empty released_by",
                        path.display(),
                        hold.name
                    )));
                }
                if !at.is_finite() || at < 0.0 {
                    return Err(fail(format!(
                        "{} gives {} a released_at that is not a finite, \
                         non-negative time",
                        path.display(),
                        hold.name
                    )));
                }
            }
            _ => {
                return Err(fail(format!(
                    "{} gives {} half of a release: released_by and \
                     released_at come together",
                    path.display(),
                    hold.name
                )));
            }
        }
    }
    Ok(())
}

/// Read the queue; a missing file alone is an empty queue.
///
/// A present queue is one bounded private regular file (#3028). No
/// link is followed, and `O_NONBLOCK` means a pipe where the queue
/// belongs is refused by its type instead of holding the watcher's
/// finish pass, or a writer under the queue lock, for ever; it
/// changes nothing for a regular file. Private mode is the writer's
/// own contract, because the temporary has always been created
/// `0o600`. No links left means a writer renamed a replacement over
/// the file after it was opened, so what was opened is a complete
/// earlier copy; more than one link is a hard link to the queue, and
/// is refused. The cap is refused from the opened length, naming the
/// size and the cap, before any byte is read, and a file that changes
/// length while it is read is refused rather than returned in part.
/// Duplicate JSON keys are refused instead of last-wins, the queue is
/// revalidated whole, and its bytes are left alone whatever is wrong.
pub fn load(path: &Path) -> Result<LandingQueue> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LandingQueue::default());
        }
        Err(error) => return Err(fail(format!("cannot read {}: {error}", path.display()))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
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
    if metadata.len() > MAX_BYTES {
        return Err(fail(format!(
            "{} is {} bytes, over the {MAX_BYTES}-byte landing queue limit",
            path.display(),
            metadata.len()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(fail(format!(
            "{} changed while it was read",
            path.display()
        )));
    }
    let queue: LandingQueue =
        chat_subscription_plugin::decode_strict_json(&bytes).map_err(|error| {
            fail(format!(
                "{} is not a landing queue: {error}",
                path.display()
            ))
        })?;
    validate(path, &queue)?;
    Ok(queue)
}

/// Change the queue under its lock and write it back atomically; returns what `change` returns.
/// Released holds older than a day are pruned before the change, so a
/// queue `change` clones is the queue written (#3028); the changes
/// in this module add no expired released hold, because a release
/// stamps `now`.
///
/// The lock and the write are the queue library's. The lock is opened
/// read-write, so a pipe there is refused by its type instead of
/// waited on, with no link followed and a private regular file of
/// this account required; the flock stays the unranked `fs2`
/// exclusive lock it was, so no lock rank or order moves. Once it is
/// held, the path must still name that file, with its one link, or
/// the write is refused by name instead of excluding nobody who
/// opens the replacement. The changed queue is revalidated, and the
/// exact document to be written is refused past the reader's cap,
/// naming the size and the cap and leaving the file alone, before a
/// unique create-new private temporary is synced, renamed into
/// place and its directory synced. Same schema and fields; the key
/// order is the JSON value's, not the old struct encoding's.
pub fn update<T>(
    path: &Path,
    now: f64,
    change: impl FnOnce(&mut LandingQueue) -> Result<T>,
) -> Result<T> {
    use fs2::FileExt;
    if !now.is_finite() || now < 0.0 {
        return Err(fail(format!(
            "landing queue time {now} is not a finite, non-negative time"
        )));
    }
    let directory = path
        .parent()
        .ok_or_else(|| fail("landing queue path has no directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| fail(format!("cannot create {}: {error}", directory.display())))?;
    let lock_path = directory.join("landing-queue.lock");
    let lock = agent_queue::fsio::open_private_lock(&lock_path, "landing queue lock")?;
    lock.lock_exclusive()
        .map_err(|error| fail(format!("cannot lock {}: {error}", lock_path.display())))?;
    let replaced = || {
        fail(format!(
            "the landing queue lock {} was replaced or linked while it \
             was waited on; refusing to write under it",
            lock_path.display()
        ))
    };
    let held = lock
        .metadata()
        .map_err(|error| fail(format!("cannot inspect {}: {error}", lock_path.display())))?;
    let current = match fs::symlink_metadata(&lock_path) {
        Ok(current) => current,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(replaced()),
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect {}: {error}",
                lock_path.display()
            )));
        }
    };
    if held.nlink() != 1 || current.dev() != held.dev() || current.ino() != held.ino() {
        return Err(replaced());
    }
    let mut queue = load(path)?;
    queue.holds.retain(|hold| {
        hold.released_at
            .is_none_or(|at| now - at < RELEASED_KEEP_SECONDS)
    });
    let result = change(&mut queue)?;
    validate(path, &queue)?;
    let value = serde_json::to_value(&queue).map_err(|error| fail(error.to_string()))?;
    // What `atomic_json` writes: the pretty document and its newline.
    let encoded = serde_json::to_vec_pretty(&value)
        .map_err(|error| fail(error.to_string()))?
        .len()
        + 1;
    if u64::try_from(encoded).unwrap_or(u64::MAX) > MAX_BYTES {
        return Err(fail(format!(
            "{} would be {encoded} bytes, over the {MAX_BYTES}-byte \
             landing queue limit",
            path.display()
        )));
    }
    agent_queue::fsio::atomic_json(path, &value)?;
    Ok(result)
}

/// Refuse a name no hold could carry, as [`hold`] always has.
fn require_name(value: &str) -> Result<()> {
    if valid_name(value) {
        Ok(())
    } else {
        Err(fail(format!(
            "{value:?} is not an agent name (1-32 lowercase letters, digits, and hyphens)"
        )))
    }
}

/// Record that `name` lands after `after`, replacing any hold `name` already had.
pub fn hold(path: &Path, name: &str, after: &str, note: &str, now: f64) -> Result<LandingQueue> {
    require_name(name)?;
    require_name(after)?;
    if name == after {
        return Err(fail(format!("{name} cannot hold for itself")));
    }
    update(path, now, |queue| {
        queue.holds.retain(|hold| hold.name != name);
        queue.holds.push(Hold {
            name: name.to_owned(),
            after: after.to_owned(),
            note: note.to_owned(),
            since: now,
            released_by: None,
            released_at: None,
        });
        Ok(queue.clone())
    })
}

/// Drop `name`'s hold, released or not; returns whether there was one, and the queue after.
///
/// The name is judged as [`hold`] judges it, and a queue that is not
/// there is not found without a directory, lock or file being made,
/// as [`release_after`] already behaves (#3028). Presence is by
/// `symlink_metadata`, never `exists()`, so a dangling link is a
/// present queue the reader refuses, not an absent one. A present
/// queue still goes through [`update`], so a corrupt one is refused
/// with its bytes alone and an expired released hold, pruned before
/// the change, is reported not found.
pub fn drop_hold(path: &Path, name: &str, now: f64) -> Result<(bool, LandingQueue)> {
    require_name(name)?;
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((false, LandingQueue::default()));
        }
        Err(error) => {
            return Err(fail(format!("cannot inspect {}: {error}", path.display())));
        }
    }
    update(path, now, |queue| {
        let before = queue.holds.len();
        queue.holds.retain(|hold| hold.name != name);
        Ok((queue.holds.len() != before, queue.clone()))
    })
}

/// The holds still waiting on `after`, unreleased, in the order they were recorded. Reads only.
pub fn waiting_on(path: &Path, after: &str) -> Result<Vec<Hold>> {
    Ok(load(path)?
        .holds
        .into_iter()
        .filter(|hold| hold.after == after && hold.released_by.is_none())
        .collect())
}

/// Mark every hold still waiting on `after` released by `by` (the notice that announced it)
/// and return them. A missing queue file is not created.
pub fn release_after(path: &Path, after: &str, by: &str, now: f64) -> Result<Vec<Hold>> {
    if waiting_on(path, after)?.is_empty() {
        return Ok(Vec::new());
    }
    update(path, now, |queue| {
        let mut released = Vec::new();
        for hold in &mut queue.holds {
            if hold.after == after && hold.released_by.is_none() {
                hold.released_by = Some(by.to_owned());
                hold.released_at = Some(now);
                released.push(hold.clone());
            }
        }
        Ok(released)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileTypeExt;
    use std::time::Duration;

    /// A queue path in a fresh scratch directory, removed again when the guard drops.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn queue_path(name: &str) -> (Scratch, PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-landing-queue-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        let path = path(&directory);
        (Scratch(directory), path)
    }

    /// `text` as the private file the writer would have left, so a
    /// case pins what it names and not a mode under the usual umask.
    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::remove_file(path);
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn queue_text(holds: &str) -> String {
        format!(r#"{{"schema":"{SCHEMA}","holds":[{holds}]}}"#)
    }

    fn names(queue: &LandingQueue) -> Vec<&str> {
        queue.holds.iter().map(|hold| hold.name.as_str()).collect()
    }

    fn make_fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// `work` on a thread, so an open that waits on a pipe is a red
    /// test in five seconds instead of a hung suite.
    fn without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the queue did not wait on a pipe")
    }

    #[test]
    fn a_finish_releases_its_holders_once_and_a_chain_advances() {
        let (_directory, path) = queue_path("chain");
        hold(&path, "second", "first", "gate green", 10.0).unwrap();
        hold(&path, "third", "second", "", 20.0).unwrap();
        assert!(release_after(&path, "nobody", "nobody:1", 30.0)
            .unwrap()
            .is_empty());
        let waiting = waiting_on(&path, "first").unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].note, "gate green");
        assert_eq!(
            waiting_on(&path, "first").unwrap(),
            waiting,
            "reading releases nothing"
        );
        let released = release_after(&path, "first", "first:aa", 30.0).unwrap();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].name, "second");
        assert_eq!(released[0].released_by.as_deref(), Some("first:aa"));
        // A later finish of the same agent names nobody again.
        assert!(waiting_on(&path, "first").unwrap().is_empty());
        assert!(release_after(&path, "first", "first:bb", 50.0)
            .unwrap()
            .is_empty());
        // The chain moves on when the released holder finishes.
        let next = release_after(&path, "second", "second:cc", 60.0).unwrap();
        assert_eq!(next[0].name, "third");
    }

    #[test]
    fn a_new_hold_replaces_the_old_and_released_holds_are_pruned_after_a_day() {
        let (_directory, path) = queue_path("replace");
        hold(&path, "second", "first", "", 10.0).unwrap();
        let queue = hold(&path, "second", "other", "rebased", 20.0).unwrap();
        assert_eq!(queue.holds.len(), 1);
        assert_eq!(queue.holds[0].after, "other");
        release_after(&path, "other", "other:1", 30.0).unwrap();
        hold(&path, "fourth", "third", "", 31.0).unwrap();
        assert_eq!(load(&path).unwrap().holds.len(), 2);
        hold(&path, "fifth", "third", "", 30.0 + RELEASED_KEEP_SECONDS).unwrap();
        let names: Vec<String> = load(&path)
            .unwrap()
            .holds
            .into_iter()
            .map(|hold| hold.name)
            .collect();
        assert_eq!(names, ["fourth", "fifth"]);
        let (dropped, queue) = drop_hold(&path, "fourth", 40.0).unwrap();
        assert!(dropped);
        assert_eq!(queue.holds.len(), 1);
        assert!(!drop_hold(&path, "fourth", 41.0).unwrap().0);
    }

    #[test]
    fn bad_names_and_self_holds_are_refused_and_nothing_is_written() {
        let (_directory, path) = queue_path("refused");
        assert!(hold(&path, "Bad Name", "first", "", 1.0).is_err());
        assert!(hold(&path, "same", "same", "", 1.0).is_err());
        assert!(!path.exists());
        // Releasing from a queue that was never written creates nothing.
        assert!(release_after(&path, "first", "first:1", 2.0)
            .unwrap()
            .is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn a_foreign_file_is_refused_rather_than_overwritten() {
        let (_directory, path) = queue_path("foreign");
        // Private, so this still pins the schema and not the mode.
        put(&path, "{\"schema\": \"other/v1\", \"holds\": []}");
        assert!(hold(&path, "second", "first", "", 1.0).is_err());
        assert!(fs::read_to_string(&path).unwrap().contains("other/v1"));
    }

    #[test]
    fn the_writer_refuses_a_queue_its_reader_would_truncate() {
        // #3028: no corruption is needed, because ordinary holds
        // accumulate. One note stops near an argument's 128 KiB, so
        // this is the probed shape: nine 120,000-byte notes.
        let (_directory, path) = queue_path("cap");
        let note = "n".repeat(120_000);
        for index in 1..=8 {
            hold(&path, &format!("holder{index}"), "first", &note, 10.0).unwrap();
        }
        assert_eq!(load(&path).unwrap().holds.len(), 8);
        let before = fs::read(&path).unwrap();
        let error = hold(&path, "holder9", "first", &note, 11.0)
            .map(|queue| queue.holds.len())
            .expect_err("the hold that passes the cap is refused")
            .to_string();
        assert!(error.contains(&MAX_BYTES.to_string()), "{error}");
        assert!(
            error
                .split_whitespace()
                .filter_map(|word| word.parse::<u64>().ok())
                .any(|size| size > MAX_BYTES),
            "the size it would be is named: {error}"
        );
        assert_eq!(fs::read(&path).unwrap(), before, "the file is left alone");
        // The boundary itself, in the exact document the writer
        // writes: the pretty JSON value and its newline.
        let mut trial = load(&path).unwrap();
        trial.holds.push(Hold {
            name: "holder9".to_owned(),
            after: "first".to_owned(),
            note: String::new(),
            since: 11.0,
            released_by: None,
            released_at: None,
        });
        let base = serde_json::to_vec_pretty(&serde_json::to_value(&trial).unwrap())
            .unwrap()
            .len()
            + 1;
        let filler = "n".repeat(usize::try_from(MAX_BYTES).unwrap() - base);
        let error = hold(&path, "holder9", "first", &format!("{filler}n"), 11.0)
            .map(|queue| queue.holds.len())
            .expect_err("one byte over the cap is refused")
            .to_string();
        assert!(error.contains(&(MAX_BYTES + 1).to_string()), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        hold(&path, "holder9", "first", &filler, 11.0).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_BYTES);
        assert_eq!(load(&path).unwrap().holds.len(), 9);

        // And the reader's own boundary: a queue padded in a note to
        // exactly the cap loads, one byte over is refused by name.
        let (_directory, path) = queue_path("cap-reader");
        let text = |note: &str| {
            queue_text(&format!(
                r#"{{"name":"second","after":"first","note":"{note}","since":1.0}}"#
            ))
        };
        let base = text("").len();
        let exact = text(&"n".repeat(usize::try_from(MAX_BYTES).unwrap() - base));
        put(&path, &exact);
        assert_eq!(load(&path).unwrap().holds.len(), 1);
        let over = text(&"n".repeat(usize::try_from(MAX_BYTES + 1).unwrap() - base));
        put(&path, &over);
        let error = load(&path)
            .map(|queue| queue.holds.len())
            .expect_err("over the cap")
            .to_string();
        assert!(error.contains(&(MAX_BYTES + 1).to_string()), "{error}");
        assert!(error.contains(&MAX_BYTES.to_string()), "{error}");
        assert_eq!(fs::read(&path).unwrap(), over.as_bytes());
    }

    #[test]
    fn a_present_queue_that_is_not_one_hold_per_valid_agent_is_refused() {
        let one = r#"{"name":"second","after":"first","since":1.0}"#;
        let cases: Vec<(&str, String)> = vec![
            (
                "a duplicate holds key",
                format!(r#"{{"schema":"{SCHEMA}","holds":[],"holds":[{one}]}}"#),
            ),
            (
                "a duplicate name key",
                queue_text(r#"{"name":"second","name":"third","after":"first","since":1.0}"#),
            ),
            (
                "two holds for one name",
                queue_text(&format!("{one},{one}")),
            ),
            (
                "an invalid name",
                queue_text(r#"{"name":"Bad Name","after":"first","since":1.0}"#),
            ),
            (
                "an invalid after",
                queue_text(r#"{"name":"second","after":"1first","since":1.0}"#),
            ),
            (
                "a self-hold",
                queue_text(r#"{"name":"second","after":"second","since":1.0}"#),
            ),
            (
                "a negative since",
                queue_text(r#"{"name":"second","after":"first","since":-1.0}"#),
            ),
            (
                "a non-finite since",
                queue_text(r#"{"name":"second","after":"first","since":1e999}"#),
            ),
            (
                "released_by alone",
                queue_text(
                    r#"{"name":"second","after":"first","since":1.0,"released_by":"first:1"}"#,
                ),
            ),
            (
                "released_at alone",
                queue_text(r#"{"name":"second","after":"first","since":1.0,"released_at":2.0}"#),
            ),
            (
                "an empty released_by",
                queue_text(
                    r#"{"name":"second","after":"first","since":1.0,"released_by":"","released_at":2.0}"#,
                ),
            ),
            (
                "a negative released_at",
                queue_text(
                    r#"{"name":"second","after":"first","since":1.0,"released_by":"first:1","released_at":-2.0}"#,
                ),
            ),
            (
                "a non-finite released_at",
                queue_text(
                    r#"{"name":"second","after":"first","since":1.0,"released_by":"first:1","released_at":1e999}"#,
                ),
            ),
        ];
        for (index, (case, text)) in cases.iter().enumerate() {
            let (_directory, path) = queue_path(&format!("invalid-{index}"));
            put(&path, text);
            assert!(load(&path).is_err(), "{case} loads");
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes(), "{case}");
            assert!(
                hold(&path, "new-holder", "first", "", 3.0).is_err(),
                "{case} is written over"
            );
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes(), "{case}");
        }

        // What the writer could have written still loads: a release
        // stamped before its since by a clock that stepped backwards,
        // a cycle, a hold with no note, and a note that is free text.
        let (_directory, path) = queue_path("legal");
        put(
            &path,
            &queue_text(
                r#"{"name":"second","after":"first","since":100.0,"released_by":"first:1","released_at":50.0}"#,
            ),
        );
        assert_eq!(load(&path).unwrap().holds[0].released_at, Some(50.0));
        put(
            &path,
            &queue_text(
                r#"{"name":"a","after":"b","since":1.0},{"name":"b","after":"a","since":2.0}"#,
            ),
        );
        let queue = load(&path).unwrap();
        assert_eq!(names(&queue), ["a", "b"]);
        assert_eq!(queue.holds[0].note, "");
        put(
            &path,
            &queue_text(
                r#"{"name":"second","after":"first","note":"one\ntwo\u0001three","since":1.0}"#,
            ),
        );
        assert_eq!(load(&path).unwrap().holds[0].note, "one\ntwo\u{1}three");
    }

    #[test]
    fn a_pipe_a_link_or_a_public_file_never_becomes_the_queue_or_its_lock() {
        let valid = queue_text(r#"{"name":"second","after":"first","since":1.0}"#);
        // A pipe where the queue belongs: the watcher's read and a
        // writer under the lock are both refused, not held.
        let (_directory, path) = queue_path("fifo-queue");
        make_fifo(&path);
        let worker = path.clone();
        assert!(without_hanging(move || load(&worker)).is_err());
        let worker = path.clone();
        assert!(without_hanging(move || hold(&worker, "second", "first", "", 1.0)).is_err());
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());

        // A pipe at the lock hangs no hold, and writes no queue.
        let (directory, path) = queue_path("fifo-lock");
        let lock = directory.0.join("landing-queue.lock");
        make_fifo(&lock);
        let worker = path.clone();
        assert!(without_hanging(move || hold(&worker, "second", "first", "", 1.0)).is_err());
        assert!(!path.exists());
        assert!(fs::symlink_metadata(&lock).unwrap().file_type().is_fifo());

        // A link, a directory, a public mode and a hard link where
        // the queue belongs, each with its bytes left alone.
        let (directory, path) = queue_path("linked-queue");
        let target = directory.0.join("elsewhere.json");
        put(&target, &valid);
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(load(&path).is_err());
        assert!(hold(&path, "third", "first", "", 2.0).is_err());
        assert_eq!(fs::read(&target).unwrap(), valid.as_bytes());
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());

        let (_directory, path) = queue_path("directory-queue");
        fs::create_dir_all(&path).unwrap();
        assert!(load(&path).is_err());
        assert!(hold(&path, "second", "first", "", 1.0).is_err());

        let (_directory, path) = queue_path("public-queue");
        put(&path, &valid);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&path).is_err());
        assert!(hold(&path, "third", "first", "", 2.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), valid.as_bytes());

        let (directory, path) = queue_path("hard-linked-queue");
        put(&path, &valid);
        fs::hard_link(&path, directory.0.join("another-name.json")).unwrap();
        assert!(load(&path).is_err());
        assert!(hold(&path, "third", "first", "", 2.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), valid.as_bytes());

        // The same refusals at the lock: a link, a public mode and a
        // second name for the locked file.
        for (index, case) in ["link", "public", "hard"].iter().enumerate() {
            let (directory, path) = queue_path(&format!("bad-lock-{index}"));
            let lock = directory.0.join("landing-queue.lock");
            match *case {
                "link" => {
                    let target = directory.0.join("elsewhere.lock");
                    put(&target, "");
                    std::os::unix::fs::symlink(&target, &lock).unwrap();
                }
                "public" => {
                    put(&lock, "");
                    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
                }
                _ => {
                    put(&lock, "");
                    fs::hard_link(&lock, directory.0.join("another.lock")).unwrap();
                }
            }
            assert!(hold(&path, "second", "first", "", 1.0).is_err(), "{case}");
            assert!(!path.exists(), "{case}");
        }
    }

    #[test]
    fn the_old_predictable_temporary_changes_nothing() {
        // The writer no longer uses `.landing-queue.json.<pid>.tmp`,
        // so a link there has no target truncated and a pipe there
        // hangs no write under the lock (#3028).
        let (directory, path) = queue_path("old-temporary-link");
        let temporary = directory
            .0
            .join(format!(".landing-queue.json.{}.tmp", std::process::id()));
        let victim = directory.0.join("victim.txt");
        put(&victim, "keep me\n");
        std::os::unix::fs::symlink(&victim, &temporary).unwrap();
        hold(&path, "second", "first", "gate green", 1.0).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"keep me\n");
        assert!(fs::symlink_metadata(&temporary)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(names(&load(&path).unwrap()), ["second"]);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let (directory, path) = queue_path("old-temporary-pipe");
        let temporary = directory
            .0
            .join(format!(".landing-queue.json.{}.tmp", std::process::id()));
        make_fifo(&temporary);
        let worker = path.clone();
        without_hanging(move || hold(&worker, "second", "first", "", 1.0)).unwrap();
        assert_eq!(names(&load(&path).unwrap()), ["second"]);
        assert!(fs::symlink_metadata(&temporary)
            .unwrap()
            .file_type()
            .is_fifo());
    }

    #[test]
    fn a_write_returns_the_queue_written_and_a_drop_creates_nothing() {
        // The prune is before the change, so a hold lists the same
        // queue the file holds and an expired hold is not found.
        let (_directory, path) = queue_path("returned");
        hold(&path, "second", "first", "", 10.0).unwrap();
        release_after(&path, "first", "first:1", 30.0).unwrap();
        let returned = hold(&path, "fourth", "third", "", 30.0 + RELEASED_KEEP_SECONDS).unwrap();
        assert_eq!(names(&returned), ["fourth"]);
        assert_eq!(returned.holds, load(&path).unwrap().holds);

        let (_directory, path) = queue_path("expired-drop");
        hold(&path, "second", "first", "", 10.0).unwrap();
        release_after(&path, "first", "first:1", 30.0).unwrap();
        hold(&path, "fourth", "third", "", 31.0).unwrap();
        let (found, returned) = drop_hold(&path, "second", 30.0 + RELEASED_KEEP_SECONDS).unwrap();
        assert!(!found, "an expired released hold is not reported found");
        assert_eq!(names(&returned), ["fourth"]);
        assert_eq!(returned.holds, load(&path).unwrap().holds);

        // A drop names a real agent, and a queue that is not there
        // creates no directory, lock or file.
        let (directory, path) = queue_path("drop-nothing");
        assert!(drop_hold(&path, "Bad Name", 1.0).is_err());
        assert!(!directory.0.exists());
        let (found, queue) = drop_hold(&path, "second", 1.0).unwrap();
        assert!(!found);
        assert!(queue.holds.is_empty());
        assert!(!directory.0.exists());
        fs::create_dir_all(&directory.0).unwrap();
        assert!(!drop_hold(&path, "second", 1.0).unwrap().0);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);

        // A present corrupt queue is still refused, bytes alone, and
        // a dangling link is present rather than absent.
        put(&path, "{truncated");
        assert!(drop_hold(&path, "second", 1.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{truncated");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(directory.0.join("gone.json"), &path).unwrap();
        assert!(drop_hold(&path, "second", 1.0).is_err());
    }

    #[test]
    fn the_public_update_cannot_write_what_the_reader_refuses() {
        let (_directory, path) = queue_path("writer-validates");
        hold(&path, "second", "first", "", 10.0).unwrap();
        let before = fs::read(&path).unwrap();
        let bad = |name: &str, after: &str, since: f64| Hold {
            name: name.to_owned(),
            after: after.to_owned(),
            note: String::new(),
            since,
            released_by: None,
            released_at: None,
        };
        // A duplicate, an invalid name, a self-hold and a time no
        // JSON number carries, each through the public closure.
        for hold in [
            bad("second", "first", 11.0),
            bad("Bad Name", "first", 11.0),
            bad("third", "third", 11.0),
            bad("third", "first", f64::INFINITY),
            bad("third", "first", f64::NAN),
            bad("third", "first", -1.0),
            Hold {
                released_by: Some("first:1".to_owned()),
                ..bad("third", "first", 11.0)
            },
            Hold {
                released_at: Some(12.0),
                ..bad("third", "first", 11.0)
            },
        ] {
            let result = update(&path, 11.0, |queue| {
                queue.holds.push(hold);
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        assert!(update(&path, 11.0, |queue| {
            queue.schema = "other/v1".to_owned();
            Ok(())
        })
        .is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        // A release by nobody is the same refusal on a real path.
        assert!(release_after(&path, "first", "", 12.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        // A non-finite or negative now writes nothing at all, and
        // leaves a present queue alone: it would serialize as null.
        let (directory, fresh) = queue_path("bad-now");
        for now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            assert!(hold(&fresh, "second", "first", "", now).is_err(), "{now}");
            assert!(!directory.0.exists(), "{now}");
            assert!(hold(&path, "third", "first", "", now).is_err(), "{now}");
            assert_eq!(fs::read(&path).unwrap(), before, "{now}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_replaced_while_a_writer_waits_is_refused() {
        // No sleep: this test holds the flock, and the writer has
        // opened the old lock exactly when a second descriptor in
        // this process names that device and inode. Only then is the
        // path replaced and the old lock let go, so the writer locks
        // a file no other writer can open (#3028).
        use fs2::FileExt;
        let (directory, path) = queue_path("replaced-lock");
        hold(&path, "second", "first", "", 10.0).unwrap();
        let before = fs::read(&path).unwrap();
        let lock_path = directory.0.join("landing-queue.lock");
        let held =
            agent_queue::fsio::open_private_lock(&lock_path, "test landing queue lock").unwrap();
        held.lock_exclusive().unwrap();
        let metadata = held.metadata().unwrap();
        let identity = (metadata.dev(), metadata.ino());
        let open_copies = || {
            fs::read_dir("/proc/self/fd").map_or(0, |entries| {
                entries
                    .filter_map(std::result::Result::ok)
                    .filter_map(|entry| fs::metadata(entry.path()).ok())
                    .filter(|metadata| (metadata.dev(), metadata.ino()) == identity)
                    .count()
            })
        };
        assert_eq!(open_copies(), 1);
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = path.clone();
        std::thread::spawn(move || {
            let _ = sender.send(hold(&worker, "third", "first", "", 11.0));
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while open_copies() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never opened the lock it waits on"
            );
            if let Ok(result) = receiver.try_recv() {
                panic!("the writer finished while the lock was held: {result:?}");
            }
            std::thread::yield_now();
        }
        fs::remove_file(&lock_path).unwrap();
        put(&lock_path, "");
        drop(held);
        let error = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the writer answers")
            .map(|queue| queue.holds.len())
            .expect_err("locking the old inode is refused")
            .to_string();
        assert!(error.contains("landing-queue.lock"), "{error}");
        assert!(error.contains("replaced"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        // The replacement is the lock now, and a fresh writer uses it.
        hold(&path, "third", "first", "", 11.0).unwrap();
        assert_eq!(names(&load(&path).unwrap()), ["second", "third"]);
    }
}
