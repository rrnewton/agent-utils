//! Lifecycle tests (`#2846 serve-off-upstream-first`): startup honouring,
//! trouble degradation, erase durability, and sibling discovery. Every
//! assertion is on state (files, inodes, status), never on elapsed time.

use super::*;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

fn parse_config(extra: &str) -> Config {
    let text = format!("{}\n{extra}", crate::testing::config_toml());
    Config::from_toml_and_env(&text, &std::collections::BTreeMap::new()).expect("config parses")
}

fn config_with_store(dir: &Path) -> Config {
    parse_config(&format!(
        "[storage]\npath = \"{}\"\n",
        dir.join("store.sqlite3").display()
    ))
}

fn config_explicit(cache: &Path) -> Config {
    parse_config(&format!(
        "[message_cache]\npath = \"{}\"\n",
        cache.display()
    ))
}

fn config_memory() -> Config {
    parse_config("")
}

/// A private (0700) directory under the scratch root: the cache refuses
/// to open in a directory others can read.
fn priv_dir(scratch: &crate::testing::TempDir) -> PathBuf {
    let dir = scratch.path().join("d");
    file::ensure_private_dir(&dir).expect("private dir");
    dir
}

fn inode(path: &Path) -> u64 {
    std::fs::metadata(path).expect("metadata").ino()
}

/// The file's inode, with the file itself held open so the number stays
/// that file's for as long as the caller keeps the handle. A bare number
/// can't tell a replacement from the original, because ext4 hands a
/// freed inode straight to the next file made in its place — an erased
/// cache came back under exactly the number the test had recorded, and
/// the case read a correct erase as one that never ran. The kernel
/// doesn't free an inode while a descriptor holds it, so the fresh file
/// has to take another number, and a file that stands untouched keeps
/// its own. A plain open takes no lock, so the erase under test isn't
/// impeded by the handle that watches it.
fn pinned_inode(path: &Path) -> (u64, std::fs::File) {
    let file = std::fs::File::open(path).expect("pin the cache file");
    (file.metadata().expect("metadata").ino(), file)
}

fn registered_cache_path(config: &Config) -> PathBuf {
    let store = config.storage.path.clone().expect("store");
    let sidecar = marker::load(&marker::sidecar_path(&store)).expect("sidecar loads");
    sidecar.paths.first().expect("a registered path").clone()
}

#[tokio::test]
async fn start_opens_the_file_beside_the_store_and_registers_it() {
    let scratch = crate::testing::TempDir::new("lifecycle-open");
    let config = config_with_store(&priv_dir(&scratch));
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Opened);
    let status = lifecycle.status(&sink).await;
    assert!(status.available);
    assert!(!status.ephemeral);
    assert_eq!(status.reason, None);
    assert!(!status.erase_pending);
    let cache_path = registered_cache_path(&config);
    assert!(cache_path.exists());
    assert!(sink.cache().is_some_and(|cache| !cache.is_ephemeral()));
}

#[tokio::test]
async fn no_store_and_no_path_opens_memory_and_erase_reopens_it() {
    let config = config_memory();
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Ephemeral);
    let status = lifecycle.status(&sink).await;
    assert!(status.available && status.ephemeral);
    assert_eq!(
        status.reason, None,
        "ephemeral by configuration is not trouble"
    );
    assert!(!status.erase_pending);
    let status = lifecycle.erase_now(&sink).await.expect("erase reopens");
    assert!(status.available && status.ephemeral);
    assert!(!status.erase_pending);
}

#[tokio::test]
async fn an_explicit_path_without_a_store_opens_a_file_with_its_sidecar_beside_it() {
    let scratch = crate::testing::TempDir::new("lifecycle-explicit");
    let cache_path = priv_dir(&scratch).join("c.sqlite3");
    let config = config_explicit(&cache_path);
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Opened);
    assert!(cache_path.exists());
    let sidecar = marker::load(&marker::sidecar_path(&cache_path)).expect("sidecar beside cache");
    assert_eq!(sidecar.paths, vec![cache_path.clone()]);
    assert!(!lifecycle.erase_pending());
}

#[tokio::test]
async fn a_pending_erase_survives_a_crash_and_erases_at_the_next_start() {
    let scratch = crate::testing::TempDir::new("lifecycle-crash");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (started, _lifecycle) = Lifecycle::start(&config, &sink);
        assert_eq!(started, Started::Opened);
        let cache_path = registered_cache_path(&config);
        // The erase is recorded, then the process dies before the unlink.
        let store = config.storage.path.clone().expect("store");
        marker::write_pending(&marker::sidecar_path(&store), &cache_path, 7).expect("pending");
        cache_path
    };
    let (before, _pin) = pinned_inode(&cache_path);
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Opened);
    assert_ne!(inode(&cache_path), before, "the pending erase was honoured");
    assert!(
        !lifecycle.erase_pending(),
        "the record cleared after honouring"
    );
}

#[tokio::test]
async fn the_legacy_off_switch_is_honoured_as_an_erase() {
    let scratch = crate::testing::TempDir::new("lifecycle-legacy-off");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config, &sink);
        let cache_path = registered_cache_path(&config);
        let store = config.storage.path.clone().expect("store");
        let mut sidecar = marker::Sidecar {
            off: true,
            off_at_ms: Some(3),
            ..marker::Sidecar::default()
        };
        sidecar.register(&cache_path);
        marker::store(&marker::sidecar_path(&store), &sidecar).expect("legacy sidecar");
        cache_path
    };
    let (before, _pin) = pinned_inode(&cache_path);
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Opened);
    assert_ne!(inode(&cache_path), before, "the legacy off erased the copy");
    assert!(!lifecycle.erase_pending());
    let store = config.storage.path.clone().expect("store");
    assert!(
        !marker::load(&marker::sidecar_path(&store))
            .expect("load")
            .off
    );
}

#[tokio::test]
async fn a_damaged_sidecar_erases_preserves_aside_and_writes_fresh() {
    let scratch = crate::testing::TempDir::new("lifecycle-damaged");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config, &sink);
        registered_cache_path(&config)
    };
    let store = config.storage.path.clone().expect("store");
    std::fs::write(marker::sidecar_path(&store), b"{damaged").expect("damage sidecar");
    let (before, _pin) = pinned_inode(&cache_path);
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Opened);
    assert_ne!(
        inode(&cache_path),
        before,
        "damage keeps the safe reading: erased"
    );
    let aside = std::fs::read_dir(store.parent().expect("store dir"))
        .expect("dir")
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains(".damaged-"));
    assert!(aside, "the damaged sidecar was preserved aside");
    assert!(!lifecycle.erase_pending());
    assert!(
        marker::load(&marker::sidecar_path(&store)).is_ok(),
        "a fresh sidecar stands"
    );
}

#[tokio::test]
async fn a_locked_file_stays_cacheless_until_the_lock_is_released() {
    let scratch = crate::testing::TempDir::new("lifecycle-locked");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config, &sink);
        registered_cache_path(&config)
    };
    let holder = MessageCache::open(CacheOptions::new(&cache_path)).expect("holder opens");
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Failed);
    let status = lifecycle.status(&sink).await;
    assert!(!status.available);
    assert_eq!(status.reason, Some("locked"));
    assert!(sink.cache().is_none_or(|cache| !cache.is_open()));
    drop(holder);
    let status = lifecycle.switch_on(&sink).await.expect("switch on");
    assert!(status.available && !status.ephemeral);
    assert_eq!(status.reason, None);
}

#[tokio::test]
async fn an_erase_while_locked_records_pending_touches_nothing_and_is_honoured_on_retry() {
    let scratch = crate::testing::TempDir::new("lifecycle-locked-erase");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config, &sink);
        registered_cache_path(&config)
    };
    let holder = MessageCache::open(CacheOptions::new(&cache_path)).expect("holder opens");
    let (held_inode, _pin) = pinned_inode(&cache_path);
    let sink = Sink::off();
    let (_started, lifecycle) = Lifecycle::start(&config, &sink);
    let status = lifecycle.erase_now(&sink).await.expect("erase answers");
    assert!(status.erase_pending, "the locked erase stays pending");
    assert_eq!(
        inode(&cache_path),
        held_inode,
        "the locked file was not touched"
    );
    drop(holder);
    let status = lifecycle.switch_on(&sink).await.expect("retry honours");
    assert!(status.available);
    assert!(!status.erase_pending);
    assert_ne!(
        inode(&cache_path),
        held_inode,
        "the pending erase ran before serving"
    );
}

#[tokio::test]
async fn a_foreign_file_degrades_to_ephemeral_and_is_left_alone() {
    let scratch = crate::testing::TempDir::new("lifecycle-foreign");
    let config = config_with_store(&priv_dir(&scratch));
    let cache_path = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config, &sink);
        registered_cache_path(&config)
    };
    std::fs::write(&cache_path, b"someone else's file, not a cache").expect("foreign");
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Ephemeral);
    let status = lifecycle.status(&sink).await;
    assert!(status.available && status.ephemeral);
    assert_eq!(status.reason, Some("ephemeral_trouble"));
    assert_eq!(
        std::fs::read(&cache_path).expect("kept"),
        b"someone else's file, not a cache"
    );
    let status = lifecycle.erase_now(&sink).await.expect("erase answers");
    assert!(
        !status.erase_pending,
        "a foreign file is done, never pending"
    );
    assert_eq!(
        std::fs::read(&cache_path).expect("kept"),
        b"someone else's file, not a cache"
    );
    std::fs::remove_file(&cache_path).expect("remove foreign");
    let status = lifecycle.switch_on(&sink).await.expect("switch on opens");
    assert!(status.available && !status.ephemeral);
}

#[tokio::test]
async fn an_unwritable_sidecar_erase_is_unsaved_and_a_retry_after_chmod_honours_it() {
    let scratch = crate::testing::TempDir::new("lifecycle-unwritable");
    let dir = scratch.path().join("d");
    std::fs::create_dir(&dir).expect("dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let config = config_with_store(&dir);
    let store = config.storage.path.clone().expect("store");
    let cache_path = file::default_path(&store, &file::host_name());
    // The directory accepts no writes from the first start: the sidecar
    // cannot be written and the lock file cannot be made, so the file
    // side stays unopened and the copy is ephemeral.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod ro");
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Ephemeral);
    assert!(
        !cache_path.exists(),
        "a file was made in a read-only directory"
    );
    // An erase cannot write its record: unsaved, held in memory.
    let refused = lifecycle.erase_now(&sink).await;
    assert_eq!(refused, Err(SwitchError::EraseUnsaved));
    let status = lifecycle.status(&sink).await;
    assert!(status.erase_pending, "the unsaved erase is held in memory");
    assert_eq!(status.reason, Some("switch_unwritable"));
    // A restart while still unwritable resurrects nothing: the file
    // side stays unopened.
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config, &sink);
    assert_eq!(started, Started::Ephemeral);
    assert!(!cache_path.exists());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod rw");
    let status = lifecycle.switch_on(&sink).await.expect("retry opens");
    assert!(status.available && !status.ephemeral);
    assert!(!status.erase_pending);
    assert!(cache_path.exists());
}

#[tokio::test]
async fn discovery_adopts_an_orphaned_pending_erase_at_a_changed_path() {
    let scratch = crate::testing::TempDir::new("lifecycle-adopt");
    let dir = priv_dir(&scratch);
    let path_a = dir.join("a.sqlite3");
    let path_b = dir.join("b.sqlite3");
    {
        let sink = Sink::off();
        let (started, _lifecycle) = Lifecycle::start(&config_explicit(&path_a), &sink);
        assert_eq!(started, Started::Opened);
        marker::write_pending(&marker::sidecar_path(&path_a), &path_a, 11).expect("pending at A");
    }
    assert!(path_a.exists());
    let sink = Sink::off();
    let (started, lifecycle) = Lifecycle::start(&config_explicit(&path_b), &sink);
    assert_eq!(started, Started::Opened);
    assert!(!path_a.exists(), "the orphaned pending erase was honoured");
    assert!(
        !marker::sidecar_path(&path_a).exists(),
        "the adopted sidecar was removed"
    );
    assert!(path_b.exists());
    let sidecar = marker::load(&marker::sidecar_path(&path_b)).expect("B sidecar");
    assert!(sidecar.paths.contains(&path_a) && sidecar.paths.contains(&path_b));
    assert!(!lifecycle.erase_pending());
}

#[tokio::test]
async fn discovery_with_two_candidates_adopts_none() {
    let scratch = crate::testing::TempDir::new("lifecycle-adopt-none");
    let dir = priv_dir(&scratch);
    let path_b = dir.join("b.sqlite3");
    // Orphans made directly, not through a lifecycle: a lifecycle start
    // at A2 would itself discover and adopt A1.
    for name in ["a1.sqlite3", "a2.sqlite3"] {
        let orphan = dir.join(name);
        drop(MessageCache::open(CacheOptions::new(&orphan)).expect("orphan file"));
        marker::write_pending(&marker::sidecar_path(&orphan), &orphan, 11).expect("pending");
    }
    let sink = Sink::off();
    let (started, _lifecycle) = Lifecycle::start(&config_explicit(&path_b), &sink);
    assert_eq!(started, Started::Opened);
    assert!(
        dir.join("a1.sqlite3").exists(),
        "one of two orphans was adopted"
    );
    assert!(
        dir.join("a2.sqlite3").exists(),
        "one of two orphans was adopted"
    );
}

#[tokio::test]
async fn discovery_never_claims_a_live_neighbours_sidecar() {
    let scratch = crate::testing::TempDir::new("lifecycle-adopt-live");
    let dir = priv_dir(&scratch);
    let path_a = dir.join("a.sqlite3");
    let path_b = dir.join("b.sqlite3");
    let sink_a = Sink::off();
    let (_started, _lifecycle_a) = Lifecycle::start(&config_explicit(&path_a), &sink_a);
    let (a_inode, _pin) = pinned_inode(&path_a);
    let sink_b = Sink::off();
    let (started, _lifecycle_b) = Lifecycle::start(&config_explicit(&path_b), &sink_b);
    assert_eq!(started, Started::Opened);
    assert_eq!(
        inode(&path_a),
        a_inode,
        "the live neighbour's file was touched"
    );
    assert!(
        marker::sidecar_path(&path_a).exists(),
        "the live sidecar was claimed"
    );
}

#[tokio::test]
async fn discovery_honours_a_damaged_sibling_as_pending() {
    let scratch = crate::testing::TempDir::new("lifecycle-adopt-damaged");
    let dir = priv_dir(&scratch);
    let path_a = dir.join("a.sqlite3");
    let path_b = dir.join("b.sqlite3");
    {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&config_explicit(&path_a), &sink);
    }
    std::fs::write(marker::sidecar_path(&path_a), b"{damaged").expect("damage sibling");
    let sink = Sink::off();
    let (started, _lifecycle) = Lifecycle::start(&config_explicit(&path_b), &sink);
    assert_eq!(started, Started::Opened);
    assert!(!path_a.exists(), "the damaged sibling's file was erased");
    let aside = std::fs::read_dir(&dir)
        .expect("dir")
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains(".damaged-"));
    assert!(aside, "the damaged sibling was preserved aside");
}

#[tokio::test]
async fn discovery_ignores_a_store_anchored_sidecar() {
    let scratch = crate::testing::TempDir::new("lifecycle-adopt-store");
    let dir = priv_dir(&scratch);
    let store_config = config_with_store(&dir);
    let store_cache = {
        let sink = Sink::off();
        let (_started, _lifecycle) = Lifecycle::start(&store_config, &sink);
        let cache = registered_cache_path(&store_config);
        let store = store_config.storage.path.clone().expect("store");
        marker::write_pending(&marker::sidecar_path(&store), &cache, 13).expect("store pending");
        cache
    };
    let (store_inode, _pin) = pinned_inode(&store_cache);
    let path_b = dir.join("b.sqlite3");
    let sink = Sink::off();
    let (started, _lifecycle) = Lifecycle::start(&config_explicit(&path_b), &sink);
    assert_eq!(started, Started::Opened);
    assert_eq!(
        inode(&store_cache),
        store_inode,
        "the store deployment's copy was claimed"
    );
}

#[tokio::test]
async fn purge_erases_and_reopens_fresh() {
    let scratch = crate::testing::TempDir::new("lifecycle-purge");
    let config = config_with_store(&priv_dir(&scratch));
    let sink = Sink::off();
    let (_started, lifecycle) = Lifecycle::start(&config, &sink);
    let cache_path = registered_cache_path(&config);
    let (before, _pin) = pinned_inode(&cache_path);
    let erased = lifecycle.purge(&sink).await;
    assert!(erased > 0);
    assert_ne!(inode(&cache_path), before);
    assert!(!lifecycle.erase_pending());
    let status = lifecycle.status(&sink).await;
    assert!(status.available && !status.ephemeral);
}

#[test]
fn the_reason_mapping_covers_every_state() {
    assert_eq!(reason_for(true, false, None), None);
    assert_eq!(
        reason_for(true, false, Some(Trouble::SwitchUnwritable)),
        Some("switch_unwritable")
    );
    assert_eq!(reason_for(true, false, Some(Trouble::Locked)), None);
    assert_eq!(reason_for(true, true, None), None);
    assert_eq!(
        reason_for(true, true, Some(Trouble::Locked)),
        Some("ephemeral_trouble")
    );
    assert_eq!(
        reason_for(true, true, Some(Trouble::SwitchUnwritable)),
        Some("switch_unwritable")
    );
    assert_eq!(reason_for(false, false, None), Some("not_open"));
    assert_eq!(
        reason_for(false, false, Some(Trouble::Locked)),
        Some("locked")
    );
    assert_eq!(
        reason_for(false, false, Some(Trouble::SqliteUnsupported)),
        Some("sqlite_unsupported")
    );
    assert_eq!(
        reason_for(false, false, Some(Trouble::Sqlite)),
        Some("sqlite")
    );
}
