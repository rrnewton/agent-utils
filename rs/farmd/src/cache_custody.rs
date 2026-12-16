//! Cache custody acceptance: prove the slot and the destination.
//!
//! `farmd accept-cache` is the accepting half of
//! `py/wrkslots/cache_custody.py` (#3114
//! distributed-dag-partitioning). The earlier chain accepted a
//! directory's existence, then a destination hash against the
//! journal, and neither could see the failure that mattered: a stale
//! journal over a recreated slot, where the old destination always
//! hashes correctly and the new contents still get deleted. So this
//! command proves both trees. It reads the journal strictly, checks
//! it against the slot and store the caller pinned on the command
//! line, re-hashes the current slot and the destination, and only
//! then prints an acceptance carrying the values it proved.
//!
//! Acceptance doesn't serve anything. No job mounts the copied tree,
//! no build points at it, and nothing here claims it's warm; the
//! store is an explicit custody store, never a live compiler-cache
//! store some daemon is serving.

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Tree-identity domain separator, shared byte for byte with Python.
const TREE_DOMAIN: &[u8] = b"farmd/cache-custody-tree/v1\0";
const JOURNAL_SCHEMA: &str = "wrkslots/cache-custody/v1";
const JOURNAL_CAP: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    slot: String,
    store: String,
    sha256: String,
    bytes: u64,
    state: String,
}

struct Entry {
    rel: Vec<u8>,
    path: PathBuf,
    kind: u8,
    mode: u32,
    mtime_ns: i64,
    size: u64,
    target: Vec<u8>,
    dev: u64,
    ino: u64,
}

fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec())
}

/// The exact identity of a tree, byte for byte as Python computes it:
/// raw path bytes, kinds, modes, modification times, lengths, file
/// contents and symlink targets, every field length-prefixed where it
/// varies. Unreadable entries and special files refuse rather than
/// vanishing, and symlinks are never followed, so a symlinked
/// directory cycle can't recurse anywhere.
fn tree_identity(root: &Path) -> Result<(String, u64), String> {
    let root_meta = fs::symlink_metadata(root)
        .map_err(|e| format!("cache-custody: {} can't be read: {e}", root.display()))?;
    if !root_meta.is_dir() {
        return Err(format!(
            "cache-custody: {} isn't a directory (symlinks included)",
            root.display()
        ));
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<u8>)> = vec![(root.to_path_buf(), Vec::new())];
    while let Some((directory, rel)) = stack.pop() {
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        let scan = fs::read_dir(&directory).map_err(|e| {
            format!(
                "cache-custody: {} can't be listed at {}: {e}",
                root.display(),
                directory.display()
            )
        })?;
        for child in scan {
            let child = child.map_err(|e| {
                format!(
                    "cache-custody: {} changed during the scan: {e}",
                    root.display()
                )
            })?;
            children.push((child.file_name(), child.path()));
        }
        children.sort();
        for (name, path) in children {
            let name = name.as_os_str().as_bytes();
            let child_rel = if rel.is_empty() {
                name.to_vec()
            } else {
                [rel.as_slice(), b"/", name].concat()
            };
            let meta = fs::symlink_metadata(&path).map_err(|e| {
                format!(
                    "cache-custody: {} changed during the scan: {e}",
                    root.display()
                )
            })?;
            let kind = meta.file_type();
            let mut entry = Entry {
                rel: child_rel.clone(),
                path: path.clone(),
                kind: b'?',
                mode: meta.mode() & 0o7777,
                mtime_ns: mtime_ns(&meta),
                size: 0,
                target: Vec::new(),
                dev: meta.dev(),
                ino: meta.ino(),
            };
            if kind.is_dir() {
                entry.kind = b'd';
                stack.push((path, child_rel));
            } else if kind.is_file() {
                entry.kind = b'f';
                entry.size = meta.len();
            } else if kind.is_symlink() {
                entry.kind = b'l';
                entry.target = fs::read_link(&path)
                    .map_err(|e| {
                        format!(
                            "cache-custody: {} changed during the scan: {e}",
                            root.display()
                        )
                    })?
                    .as_os_str()
                    .as_bytes()
                    .to_vec();
            } else {
                return Err(format!(
                    "cache-custody: {} holds a special file at {}; only directories, \
                     regular files and symlinks can move",
                    root.display(),
                    String::from_utf8_lossy(&child_rel)
                ));
            }
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    let mut digest = Sha256::new();
    digest.update(TREE_DOMAIN);
    digest.update(b"root");
    digest.update((root_meta.mode() & 0o7777).to_be_bytes());
    digest.update(mtime_ns(&root_meta).to_be_bytes());
    let mut total: u64 = 0;
    for entry in &entries {
        digest.update((entry.rel.len() as u64).to_be_bytes());
        digest.update(&entry.rel);
        digest.update([entry.kind]);
        digest.update(entry.mode.to_be_bytes());
        digest.update(entry.mtime_ns.to_be_bytes());
        match entry.kind {
            b'l' => {
                digest.update((entry.target.len() as u64).to_be_bytes());
                digest.update(&entry.target);
            }
            b'f' => {
                digest.update(entry.size.to_be_bytes());
                total = total
                    .checked_add(entry.size)
                    .ok_or("cache-custody: tree bytes overflow")?;
                hash_file(root, entry, &mut digest)?;
            }
            _ => {}
        }
    }
    Ok((
        digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        total,
    ))
}

fn hash_file(root: &Path, entry: &Entry, digest: &mut Sha256) -> Result<(), String> {
    let shown = String::from_utf8_lossy(&entry.rel);
    let mut file = fs::File::open(&entry.path).map_err(|e| {
        format!(
            "cache-custody: {} file {shown} can't be read: {e}",
            root.display()
        )
    })?;
    let mut read: u64 = 0;
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| {
            format!(
                "cache-custody: {} file {shown} can't be read: {e}",
                root.display()
            )
        })?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        read += count as u64;
    }
    let after = fs::symlink_metadata(&entry.path).map_err(|e| {
        format!(
            "cache-custody: {} file {shown} can't be read: {e}",
            root.display()
        )
    })?;
    if read != entry.size
        || after.len() != entry.size
        || mtime_ns(&after) != entry.mtime_ns
        || after.mode() & 0o7777 != entry.mode
        || (after.dev(), after.ino()) != (entry.dev, entry.ino)
    {
        return Err(format!(
            "cache-custody: {} file {shown} changed while it was hashed; \
             stop the slot's builds and retry",
            root.display()
        ));
    }
    Ok(())
}

fn canonical(path: &Path, what: &str) -> Result<PathBuf, String> {
    fs::canonicalize(path).map_err(|e| {
        format!(
            "cache-custody: {what} {} can't be resolved: {e}",
            path.display()
        )
    })
}

fn overlaps(left: &Path, right: &Path) -> bool {
    // starts_with works a component at a time and counts equality.
    left.starts_with(right) || right.starts_with(left)
}

/// Prove one custody journal against the pinned slot and store.
///
/// The journal can't redirect acceptance anywhere: its slot and store
/// have to equal the canonical paths the caller named, its hash has
/// to look like a hash before it becomes a path component, and the
/// byte count is recomputed rather than echoed. A journal in a later
/// state isn't accepted again here, since by then the slot was fenced
/// and there's no current slot left to prove.
pub(crate) fn accept(journal: &Path, slot: &Path, store: &Path) -> Result<Value, String> {
    let meta = fs::symlink_metadata(journal).map_err(|e| {
        format!(
            "cache-custody: journal {} can't be read: {e}",
            journal.display()
        )
    })?;
    if !meta.is_file() || meta.len() > JOURNAL_CAP {
        return Err(format!(
            "cache-custody: journal {} isn't a small regular file",
            journal.display()
        ));
    }
    let raw = fs::read(journal).map_err(|e| {
        format!(
            "cache-custody: journal {} can't be read: {e}",
            journal.display()
        )
    })?;
    let record: Journal = serde_json::from_slice(&raw).map_err(|e| {
        format!(
            "cache-custody: journal {} hasn't the v1 shape: {e}",
            journal.display()
        )
    })?;
    if record.schema != JOURNAL_SCHEMA {
        return Err("cache-custody: journal names an unknown schema".into());
    }
    if record.state != "staged" && record.state != "accepted" {
        return Err(format!(
            "cache-custody: journal state {} has no current slot to prove",
            record.state
        ));
    }
    if record.sha256.len() != 64
        || !record
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("cache-custody: journal hash isn't 64 lowercase hex".into());
    }
    let journal = canonical(journal, "journal")?;
    let slot = canonical(slot, "slot")?;
    let store = canonical(store, "store")?;
    let pinned = (
        slot.to_str()
            .ok_or("cache-custody: slot path isn't UTF-8")?,
        store
            .to_str()
            .ok_or("cache-custody: store path isn't UTF-8")?,
    );
    if (record.slot.as_str(), record.store.as_str()) != pinned {
        return Err("cache-custody: journal slot or store isn't the pinned slot or store".into());
    }
    for (left_name, left, right_name, right) in [
        ("slot", &slot, "store", &store),
        ("slot", &slot, "journal", &journal),
        ("store", &store, "journal", &journal),
    ] {
        if overlaps(left, right) {
            return Err(format!(
                "cache-custody: {left_name} {} overlaps the {right_name} {}",
                left.display(),
                right.display()
            ));
        }
    }
    // The slot first. When it's stale, the destination doesn't get to
    // look proved by comparison with the same old journal.
    let current = tree_identity(&slot)?;
    if current != (record.sha256.clone(), record.bytes) {
        return Err(format!(
            "cache-custody-stale-journal: the current slot {} hashes to {} \
             ({} bytes), and the journal names {} ({} bytes); nothing is accepted",
            slot.display(),
            current.0,
            current.1,
            record.sha256,
            record.bytes
        ));
    }
    let objects = store.join("objects");
    if fs::symlink_metadata(&objects).is_ok_and(|m| !m.is_dir()) {
        return Err(format!(
            "cache-custody: objects {} isn't a directory",
            objects.display()
        ));
    }
    let destination = objects.join(&record.sha256);
    let proved = tree_identity(&destination).map_err(|e| {
        format!(
            "cache-not-proved: destination {} doesn't prove: {e}",
            destination.display()
        )
    })?;
    if proved != (record.sha256.clone(), record.bytes) {
        return Err(format!(
            "cache-not-proved: destination {} hashes to {} ({} bytes), \
             and the journal names {} ({} bytes)",
            destination.display(),
            proved.0,
            proved.1,
            record.sha256,
            record.bytes
        ));
    }
    Ok(json!({
        "schema": "farmd/cache-custody-acceptance/v1",
        "accepted": true,
        "sha256": proved.0,
        "bytes": proved.1,
        "slot": record.slot,
        "store": record.store,
    }))
}
