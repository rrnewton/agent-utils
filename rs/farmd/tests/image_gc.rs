//! The cache bound is proved from the mount, not the configuration:
//! a plain directory, a symlink, and an over-quota filesystem refuse,
//! and a real mount meters a pass through `statvfs`. Collection
//! policy itself is unit-tested beside the controller, where usage
//! readings can be scripted.

use farmd::image_gc::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn scratch() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "farmd-image-gc-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Empty;
impl ImageRuntime for Empty {
    fn images(&mut self) -> Result<Vec<CachedImage>, String> {
        Ok(vec![])
    }
    fn remove(&mut self, digest: &str) -> Result<(), String> {
        Err(format!("no such image {digest}"))
    }
}

#[test]
fn an_unbounded_store_refuses_by_name() {
    let dir = scratch();
    // A directory on a filesystem farmd does not own, however small
    // the configured quota says the cache is.
    let e = CacheFilesystem::verify(&dir, 1 << 30).unwrap_err();
    assert!(e.starts_with("image-cache-unbounded"), "{e}");
    let link = dir.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(CacheFilesystem::verify(&link, 1 << 30)
        .unwrap_err()
        .starts_with("image-cache-root"));
    assert!(CacheFilesystem::verify(Path::new("/"), 1 << 60)
        .unwrap_err()
        .starts_with("image-cache-unbounded"));
    assert!(CacheFilesystem::verify(Path::new("relative"), 1 << 30).is_err());
    assert!(CacheFilesystem::verify(&dir, 0).is_err());
    assert!(CacheFilesystem::verify(&dir.join("absent"), 1 << 30)
        .unwrap_err()
        .starts_with("image-cache-root"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_real_mount_is_the_meter_and_the_bound() {
    // A tmpfs the box already mounts stands in for a provisioned
    // cache filesystem; where none is a mountpoint of its own, the
    // refusals above are the whole proof and this says so.
    let Some(fs) = ["/dev/shm"]
        .iter()
        .find_map(|p| CacheFilesystem::verify(Path::new(p), 1 << 60).ok())
    else {
        eprintln!("skip: no real mountpoint available to stand in for a cache filesystem");
        return;
    };
    let usage = fs.usage().unwrap();
    assert!(usage.capacity_bytes() > 0 && usage.used_bytes() <= usage.capacity_bytes());
    // The same mount under a quota smaller than itself refuses: the
    // filesystem is the bound, so provisioning must size it, not the
    // configuration merely wish it smaller.
    let e = CacheFilesystem::verify(fs.root(), usage.capacity_bytes() - 1).unwrap_err();
    assert!(e.starts_with("image-cache-over-quota"), "{e}");

    let mut store = BoundedImageStore::new(fs, Empty);
    let calm = ImageGcPolicy {
        high_percent: 100,
        low_percent: 99,
        ..Default::default()
    };
    let report = store.collect(&calm, 0).unwrap();
    assert!(
        report.removed.is_empty() && report.refusal.is_none(),
        "{report:?}"
    );
    assert_eq!(report.before.capacity_bytes(), usage.capacity_bytes());
    let e = store
        .admit_pull(&calm, Some(usage.capacity_bytes() + 1))
        .unwrap_err();
    assert!(e.starts_with("image-cache-no-room"), "{e}");
}
