//! `dirsize`: total bytes and newest and oldest modification times per subtree.
//!
//! The counting rules are the contract, and they are deliberately narrow (see the user
//! guide for the prose version):
//!
//! * Bytes and times come only from regular files and symlinks, by `lstat`. A symlink is
//!   never followed: it contributes its own link size (the target path length) and its own
//!   modification time, so a loop or a broken link is an ordinary entry.
//! * Directories are traversed and counted in `dirs`, but contribute no bytes and no
//!   times, so touching a directory does not make a subtree look live. Other entries
//!   (fifos, sockets, devices) are counted in `others` and contribute nothing else.
//! * A regular file with more than one name is counted once per subtree, deduplicated by
//!   device and inode; further names appear in `duplicate_hardlinks`. Overlapping
//!   requested subtrees are independent and may each count it.
//! * Sizes are apparent sizes (`lstat` length), not allocated blocks, so a sparse file
//!   counts in full. Unreadable or vanished entries are named in `errors` and mark the
//!   row `incomplete`; they are never silently skipped. An empty tree has zero bytes and
//!   no times.
//!
//! The walker is `std` threads over a shared directory queue: no walker crate is in the
//! workspace lockfile, and none is needed for a queue of directories. The merge is
//! deterministic (sums, minima, maxima, errors sorted by path then message, hard links
//! deduplicated by key), so the thread count never changes the result.
//!
//! `--children DEPTH` ([`scan_with_children`]) nests a full row per immediate child,
//! recursing DEPTH levels. Each child row is exactly the scan of that child on its own,
//! so hard links are deduplicated within the child and again over the whole requested
//! subtree for the parent: the parent is authoritative, and child bytes can sum to more
//! than it when one file has names under two children. That reuses the one walker and
//! its rules rather than a second aggregation; children partition the tree, so it costs
//! up to one extra pass per depth level, not a rescan per child of the whole tree.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// A modification time: epoch seconds and nanoseconds, plus its UTC ISO 8601 rendering.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Mtime {
    /// Whole seconds since the Unix epoch (negative before it).
    pub epoch_seconds: i64,
    /// Nanoseconds within `epoch_seconds`, `0..1_000_000_000`.
    pub nanoseconds: u32,
    /// UTC ISO 8601, for example `2023-11-14T22:13:20Z`; a fractional part appears only
    /// when `nanoseconds` is nonzero.
    pub iso8601: String,
}

impl Mtime {
    /// Convert a `SystemTime`, flooring toward negative infinity before the epoch so
    /// `nanoseconds` stays non-negative.
    pub fn from_system_time(time: SystemTime) -> Self {
        let (epoch_seconds, nanoseconds) = match time.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                if d.subsec_nanos() == 0 {
                    (-(d.as_secs() as i64), 0)
                } else {
                    (-(d.as_secs() as i64) - 1, 1_000_000_000 - d.subsec_nanos())
                }
            }
        };
        Self::from_epoch(epoch_seconds, nanoseconds)
    }

    /// Build from epoch seconds and nanoseconds within that second.
    pub fn from_epoch(epoch_seconds: i64, nanoseconds: u32) -> Self {
        Self {
            epoch_seconds,
            nanoseconds,
            iso8601: iso8601(epoch_seconds, nanoseconds),
        }
    }
}

/// UTC ISO 8601 for epoch seconds (civil-from-days algorithm, after Howard Hinnant).
fn iso8601(epoch_seconds: i64, nanoseconds: u32) -> String {
    let days = epoch_seconds.div_euclid(86_400);
    let secs = epoch_seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let fraction = if nanoseconds == 0 {
        String::new()
    } else {
        format!(".{nanoseconds:09}")
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}Z",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

/// One unreadable or vanished entry, named by path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ReportError {
    /// The entry that could not be read, as walked.
    pub path: String,
    /// The operating-system error.
    pub error: String,
}

/// The result for one requested subtree.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    /// The requested path, as given.
    pub path: String,
    /// Apparent bytes of counted regular files and symlinks.
    pub bytes: u64,
    /// Newest counted modification time, or none for an empty tree.
    pub newest_mtime: Option<Mtime>,
    /// Oldest counted modification time, or none for an empty tree.
    pub oldest_mtime: Option<Mtime>,
    /// Distinct regular files counted (extra hard-link names excluded).
    pub files: u64,
    /// Symlinks counted by `lstat`, never followed.
    pub symlinks: u64,
    /// Directories seen, including the requested directory itself.
    pub dirs: u64,
    /// Fifos, sockets and devices: counted, contributing no bytes or times.
    pub others: u64,
    /// Extra names of already-counted multi-link regular files.
    pub duplicate_hardlinks: u64,
    /// True when `errors` is nonempty: the totals are a lower bound, not a clean total.
    pub incomplete: bool,
    /// Unreadable or vanished entries, sorted by path then message.
    pub errors: Vec<ReportError>,
    /// Immediate children, sorted by path, when children were requested for this row
    /// and it is a directory: one full row per child (directory, file, symlink or
    /// other), each expanded in turn while depth remains. The array is present even
    /// when empty (an empty or unreadable directory); it is absent (and omitted from
    /// JSON) when no children were requested, the depth is exhausted, or the row is
    /// not a directory. Absence therefore never means "empty".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Report>>,
}

/// The deepest `--children` the CLI accepts. Each level costs up to one more pass
/// over the tree and multiplies the rows by the branching factor, so an unbounded
/// depth is an accidental near-full listing; request a deeper subtree directly.
pub const MAX_CHILDREN_DEPTH: usize = 16;

#[derive(Default)]
struct Partial {
    bytes: u64,
    newest: Option<Mtime>,
    oldest: Option<Mtime>,
    files: u64,
    symlinks: u64,
    dirs: u64,
    others: u64,
    /// Multi-link regular files by (device, inode) is resolved at merge time as a list,
    /// because two names may be found by different workers.
    hardlinks: Vec<((u64, u64), u64, Mtime)>,
    errors: Vec<ReportError>,
}

impl Partial {
    fn error(&mut self, path: &Path, error: &std::io::Error) {
        self.errors.push(ReportError {
            path: path.to_string_lossy().into_owned(),
            error: error.to_string(),
        });
    }

    fn counted(&mut self, size: u64, mtime: Mtime) {
        self.bytes = self.bytes.saturating_add(size);
        if self.newest.as_ref().is_none_or(|n| mtime > *n) {
            self.newest = Some(mtime.clone());
        }
        if self.oldest.as_ref().is_none_or(|o| mtime < *o) {
            self.oldest = Some(mtime);
        }
    }

    /// A non-directory entry, by `lstat`.
    fn entry(&mut self, path: &Path, meta: &Metadata) {
        let kind = meta.file_type();
        let mtime = match meta.modified() {
            Ok(t) => Mtime::from_system_time(t),
            Err(e) => {
                self.error(path, &e);
                return;
            }
        };
        let mtime = || mtime.clone();
        if kind.is_symlink() {
            self.symlinks += 1;
            self.counted(meta.len(), mtime());
        } else if kind.is_file() {
            if meta.nlink() > 1 {
                self.hardlinks
                    .push(((meta.dev(), meta.ino()), meta.len(), mtime()));
            } else {
                self.files += 1;
                self.counted(meta.len(), mtime());
            }
        } else {
            self.others += 1;
        }
    }

    fn merge(&mut self, other: Partial) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        for t in [other.newest, other.oldest].into_iter().flatten() {
            // Re-apply times without bytes: counted(0, t) would also work, but say so.
            if self.newest.as_ref().is_none_or(|n| t > *n) {
                self.newest = Some(t.clone());
            }
            if self.oldest.as_ref().is_none_or(|o| t < *o) {
                self.oldest = Some(t);
            }
        }
        self.files += other.files;
        self.symlinks += other.symlinks;
        self.dirs += other.dirs;
        self.others += other.others;
        self.hardlinks.extend(other.hardlinks);
        self.errors.extend(other.errors);
    }
}

/// Scan one requested path with `threads` workers (at least one), with no child rows.
/// Subtrees are scanned one at a time by the caller, so rows stay in request order.
pub fn scan(path: &Path, threads: usize) -> Report {
    scan_with_children(path, threads, 0)
}

/// Scan one requested path, expanding child rows `children` levels deep (0 is
/// [`scan`]; the CLI caps it at [`MAX_CHILDREN_DEPTH`]).
///
/// A directory row with depth remaining gains [`Report::children`]: every immediate
/// child, sorted by path, scanned exactly as if requested on its own (in parallel,
/// one child at a time) and expanded with one less level. Files, symlinks, others
/// and missing paths gain no children. The parent row is scanned over the whole
/// subtree independently and is authoritative -- a multi-link file named under two
/// children counts once in the parent and once in each of those children, so child
/// bytes can sum to more than the parent. A listing failure while expanding is
/// merged into the row's `errors` (deduplicated against the walk's own), so a row
/// whose children could not be listed is incomplete, never clean and empty.
pub fn scan_with_children(path: &Path, threads: usize, children: usize) -> Report {
    let mut report = scan_one(path, threads);
    if children == 0 || !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return report;
    }
    let mut paths = Vec::new();
    let listing_error = |report: &mut Report, error: &std::io::Error| {
        report.errors.push(ReportError {
            path: path.to_string_lossy().into_owned(),
            error: error.to_string(),
        });
    };
    match std::fs::read_dir(path) {
        Err(e) => listing_error(&mut report, &e),
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => paths.push(entry.path()),
                    Err(e) => listing_error(&mut report, &e),
                }
            }
        }
    }
    report.errors.sort();
    report.errors.dedup();
    report.incomplete = !report.errors.is_empty();
    paths.sort();
    report.children = Some(
        paths
            .iter()
            .map(|child| scan_with_children(child, threads, children - 1))
            .collect(),
    );
    report
}

/// The scan of one path alone, without child rows.
fn scan_one(path: &Path, threads: usize) -> Report {
    let mut total = Partial::default();
    match std::fs::symlink_metadata(path) {
        Err(e) => total.error(path, &e),
        Ok(meta) if meta.is_dir() => {
            total.dirs += 1;
            total.merge(walk(path.to_path_buf(), threads.max(1)));
        }
        Ok(meta) => total.entry(path, &meta),
    }
    // Deduplicate hard links by device and inode. Names of one inode share size and
    // mtime, so which name a worker saw first cannot change the total.
    let mut seen: BTreeMap<(u64, u64), (u64, Mtime)> = BTreeMap::new();
    let mut duplicates = 0u64;
    for (key, size, mtime) in total.hardlinks.drain(..) {
        if seen.insert(key, (size, mtime)).is_some() {
            duplicates += 1;
        }
    }
    for (size, mtime) in seen.into_values() {
        total.files += 1;
        total.counted(size, mtime);
    }
    total.errors.sort();
    total.errors.dedup();
    Report {
        path: path.to_string_lossy().into_owned(),
        bytes: total.bytes,
        newest_mtime: total.newest,
        oldest_mtime: total.oldest,
        files: total.files,
        symlinks: total.symlinks,
        dirs: total.dirs,
        others: total.others,
        duplicate_hardlinks: duplicates,
        incomplete: !total.errors.is_empty(),
        errors: total.errors,
        children: None,
    }
}

struct Queue {
    stack: Vec<PathBuf>,
    active: usize,
}

/// Walk a directory tree: workers pop directories from one shared queue and push the
/// subdirectories they find, until the queue is empty and nobody is working.
fn walk(root: PathBuf, threads: usize) -> Partial {
    let queue = Mutex::new(Queue {
        stack: vec![root],
        active: 0,
    });
    let wake = Condvar::new();
    let partials: Vec<Partial> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut partial = Partial::default();
                    loop {
                        let dir = {
                            let mut q = queue.lock().unwrap();
                            loop {
                                if let Some(dir) = q.stack.pop() {
                                    q.active += 1;
                                    break dir;
                                }
                                if q.active == 0 {
                                    wake.notify_all();
                                    return partial;
                                }
                                q = wake.wait(q).unwrap();
                            }
                        };
                        let mut subdirs = Vec::new();
                        match std::fs::read_dir(&dir) {
                            Err(e) => partial.error(&dir, &e),
                            Ok(entries) => {
                                for entry in entries {
                                    match entry {
                                        Err(e) => partial.error(&dir, &e),
                                        Ok(entry) => match entry.metadata() {
                                            Err(e) => partial.error(&entry.path(), &e),
                                            Ok(meta) if meta.is_dir() => {
                                                partial.dirs += 1;
                                                subdirs.push(entry.path());
                                            }
                                            Ok(meta) => partial.entry(&entry.path(), &meta),
                                        },
                                    }
                                }
                            }
                        }
                        let mut q = queue.lock().unwrap();
                        q.stack.extend(subdirs);
                        q.active -= 1;
                        wake.notify_all();
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("dirsize worker panicked"))
            .collect()
    });
    let mut total = Partial::default();
    for partial in partials {
        total.merge(partial);
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_known_instants() {
        assert_eq!(Mtime::from_epoch(0, 0).iso8601, "1970-01-01T00:00:00Z");
        assert_eq!(
            Mtime::from_epoch(1_700_000_000, 0).iso8601,
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(Mtime::from_epoch(-1, 0).iso8601, "1969-12-31T23:59:59Z");
        assert_eq!(
            Mtime::from_epoch(951_782_400, 5).iso8601,
            "2000-02-29T00:00:00.000000005Z"
        );
        // Pre-epoch SystemTime floors, so nanoseconds stay non-negative.
        let t = Mtime::from_system_time(UNIX_EPOCH - std::time::Duration::new(0, 1));
        assert_eq!((t.epoch_seconds, t.nanoseconds), (-1, 999_999_999));
        assert_eq!(t.iso8601, "1969-12-31T23:59:59.999999999Z");
    }
}
