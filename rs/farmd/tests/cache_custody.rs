//! `accept-cache` through the real binary, centered on the stale
//! journal.
//!
//! The custody review's sequence is the one that has to refuse here:
//! the old destination hashes correctly against the old journal,
//! while the slot holds new contents nobody copied. The tree is the
//! vector `py/wrkslots/tests/test_cache_custody.py` pins, so a green
//! acceptance also shows the two hash implementations agree byte for
//! byte, non-UTF-8 names and symlink targets included.

// Not on Windows: `accept-cache` and the custody it proves are the Linux worker's.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
const MTIME: i64 = 1_700_000_000_123_456_789;
const VECTOR: &str = "6cb6becf5490c1d7e5801a61155a901f87dadf4f6dfc33560b6c3c7b590c7cc7";

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("farmd-cache-custody-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn set_time(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let shown = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let time = libc::timespec {
        tv_sec: MTIME / 1_000_000_000,
        tv_nsec: MTIME % 1_000_000_000,
    };
    let times = [time, time];
    let done = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            shown.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(done, 0, "utimensat {}", path.display());
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The shared vector tree; Python's test builds the same bytes.
fn build_vector(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("a.txt"), b"warm\n").unwrap();
    mode(&root.join("a.txt"), 0o644);
    fs::create_dir(root.join("bin")).unwrap();
    fs::write(root.join("bin/run"), b"#!/bin/sh\nexit 0\n").unwrap();
    mode(&root.join("bin/run"), 0o755);
    mode(&root.join("bin"), 0o755);
    fs::create_dir(root.join("empty")).unwrap();
    mode(&root.join("empty"), 0o750);
    std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
    let bad = root.join(OsString::from_vec(b"bad-\xff".to_vec()));
    fs::write(&bad, [0u8, 0xff]).unwrap();
    mode(&bad, 0o600);
    mode(root, 0o755);
    for path in [
        root.join("a.txt"),
        root.join("bin/run"),
        bad,
        root.join("link"),
        root.join("bin"),
        root.join("empty"),
        root.to_path_buf(),
    ] {
        set_time(&path);
    }
}

fn journal(dir: &Path, slot: &Path, store: &Path, patch: Value) -> PathBuf {
    let mut record = json!({
        "schema": "wrkslots/cache-custody/v1",
        "slot": slot,
        "store": store,
        "sha256": VECTOR,
        "bytes": 24,
        "state": "staged",
    });
    if let (Some(record), Some(patch)) = (record.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            record.insert(key.clone(), value.clone());
        }
    }
    let path = dir.join("j.json");
    fs::write(&path, record.to_string()).unwrap();
    path
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn accept(journal: &Path, slot: &Path, store: &Path) -> (bool, String, String) {
    run(&[
        "accept-cache",
        "--journal",
        journal.to_str().unwrap(),
        "--slot",
        slot.to_str().unwrap(),
        "--store",
        store.to_str().unwrap(),
    ])
}

fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = scratch(name);
    let (slot, store) = (dir.join("slot"), dir.join("store"));
    build_vector(&slot);
    build_vector(&store.join("objects").join(VECTOR));
    let record = journal(&dir, &slot, &store, json!({}));
    (dir, slot, store, record)
}

#[test]
fn acceptance_proves_the_shared_vector_and_help_names_it() {
    let (dir, slot, store, record) = setup("happy");
    let (ok, stdout, stderr) = accept(&record, &slot, &store);
    assert!(ok, "{stdout}{stderr}");
    let data: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        data,
        json!({
            "schema": "farmd/cache-custody-acceptance/v1",
            "accepted": true,
            "sha256": VECTOR,
            "bytes": 24,
            "slot": slot,
            "store": store,
        })
    );
    let (ok, stdout, _) = run(&["accept-cache", "--help"]);
    assert!(
        ok && stdout.contains("cache-custody-stale-journal"),
        "{stdout}"
    );
    let (ok, stdout, _) = run(&["--help"]);
    assert!(ok && stdout.contains("accept-cache"), "{stdout}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_stale_journal_refuses_even_though_the_destination_hashes() {
    let (dir, slot, store, record) = setup("stale");
    // Recreated under the same name. The destination still matches
    // the journal exactly, which is why it can't be the whole proof.
    fs::remove_dir_all(&slot).unwrap();
    fs::create_dir(&slot).unwrap();
    fs::write(slot.join("new-work"), b"nobody copied this").unwrap();
    let (ok, stdout, stderr) = accept(&record, &slot, &store);
    assert!(!ok && stdout.is_empty(), "{stdout}{stderr}");
    assert!(stderr.contains("cache-custody-stale-journal"), "{stderr}");
    assert_eq!(
        fs::read(slot.join("new-work")).unwrap(),
        b"nobody copied this"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crafted_journals_and_unproved_destinations_refuse() {
    let (dir, slot, store, record) = setup("crafted");
    for patch in [
        json!({"sha256": "../../etc"}),
        json!({"bytes": 999}),
        json!({"state": "fenced"}),
        json!({"store": dir.join("elsewhere")}),
        json!({"assumptions": ["trusted, honestly"]}),
    ] {
        journal(&dir, &slot, &store, patch.clone());
        let (ok, _, stderr) = accept(&record, &slot, &store);
        assert!(!ok, "{patch} accepted: {stderr}");
    }
    journal(&dir, &slot, &store, json!({}));
    let destination = store.join("objects").join(VECTOR);
    fs::write(destination.join("a.txt"), b"torn").unwrap();
    let (ok, _, stderr) = accept(&record, &slot, &store);
    assert!(!ok && stderr.contains("cache-not-proved"), "{stderr}");

    // A symlinked destination isn't a destination, wherever it points.
    fs::remove_dir_all(&destination).unwrap();
    std::os::unix::fs::symlink(&slot, &destination).unwrap();
    let (ok, _, stderr) = accept(&record, &slot, &store);
    assert!(!ok && stderr.contains("cache-not-proved"), "{stderr}");

    // The journal can't live inside the store it describes.
    let inside = store.join("j.json");
    fs::copy(&record, &inside).unwrap();
    let (ok, _, stderr) = accept(&inside, &slot, &store);
    assert!(!ok && stderr.contains("overlaps"), "{stderr}");
    let _ = fs::remove_dir_all(&dir);
}
