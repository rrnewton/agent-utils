//! Kubelet-style image garbage collection over a bounded cache
//! filesystem (#3008 job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-image-gc.md`).
//!
//! The filesystem is the meter and the bound, never farmd's own
//! arithmetic. A count of images is not bytes, image sizes double-count
//! shared layers, and a sum farmd keeps cannot see a partial pull, a
//! runtime's own metadata, or bytes another writer landed. So the image
//! store lives on a dedicated filesystem sized to an operator quota,
//! [`CacheFilesystem::verify`] proves that from the mount itself (a
//! quota in configuration is a claim, not a bound), and collection is
//! driven by `statvfs` usage with hysteresis: nothing happens until
//! usage passes the high threshold, then least-recently-used images go
//! one at a time, usage re-read after each removal, until usage is at
//! or under the low threshold or no candidate remains. Reported image
//! sizes are carried for records and never decide when to stop, which
//! is what makes shared layers a non-problem here: whatever a removal
//! actually reclaimed is what the next `statvfs` says.
//!
//! Pinned and in-use images are never candidates, an image used inside
//! the minimum age is never a candidate (a just-pulled image must not
//! be collected by the pressure its own pull created), and an optional
//! maximum age sweeps long-unused images even without pressure. When
//! candidates run out above the low threshold the report says so by
//! name and a cold pull refuses; warm starts are unaffected, and the
//! dedicated filesystem contains an `ENOSPC` to the cache either way.
//!
//! One authority per store. This is for a farmd-owned store: a store a
//! scheduler manages with its own eviction must not also be collected
//! here, or two policies delete against each other's records. Nothing
//! is wired yet — no runtime adapter, pull path, or worker pass calls
//! this — and the inventory a runtime adapter reports must be only
//! digests farmd recorded, with in-use covering live attempts and
//! claims in flight, failing closed when it cannot say.

use crate::*;
use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

/// Most images one inventory may name. A cache that large is a
/// configuration error, and an unbounded list is an unbounded pass.
pub const IMAGE_INVENTORY_CAP: usize = 4096;

/// Collection policy. Defaults are kubelet's shape and numbers: collect
/// above 85% of the cache filesystem, stop at 80%, and never collect an
/// image used within two minutes. The gap between the thresholds is
/// the point — one threshold would collect a little on every pull.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageGcPolicy {
    /// Usage percent above which a pass collects.
    pub high_percent: u64,
    /// Usage percent at or under which a pass stops.
    pub low_percent: u64,
    /// Minimum time since last use before an image may be collected.
    pub min_age_ms: u64,
    /// Optional age past which an unused image goes even without
    /// pressure. Must exceed `min_age_ms`.
    #[serde(default)]
    pub max_age_ms: Option<u64>,
}

impl Default for ImageGcPolicy {
    fn default() -> Self {
        ImageGcPolicy {
            high_percent: 85,
            low_percent: 80,
            min_age_ms: 120_000,
            max_age_ms: None,
        }
    }
}

impl ImageGcPolicy {
    /// Validate thresholds and ages by name.
    pub fn validate(&self) -> Result<(), String> {
        if self.low_percent == 0
            || self.low_percent >= self.high_percent
            // Usage is never over 100%, so a high of 100 is a pass and a
            // cold-pull refusal that silently never fire.
            || self.high_percent >= 100
            || self.max_age_ms.is_some_and(|m| m <= self.min_age_ms)
        {
            return Err(format!(
                "bad-image-gc-policy: low {}% high {}% min-age {}ms max-age {:?}ms (want 0 < low < high < 100 and max-age over min-age)",
                self.low_percent, self.high_percent, self.min_age_ms, self.max_age_ms
            ));
        }
        Ok(())
    }
}

/// One `statvfs` reading of a filesystem. `used` is capacity less
/// free blocks, so reserved blocks count as used; `available` is
/// what an unprivileged writer may actually write, which is the
/// number admission and doctor price.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilesystemUsage {
    capacity_bytes: u64,
    used_bytes: u64,
    available_bytes: u64,
}

impl FilesystemUsage {
    /// A reading, refused if it contradicts itself.
    pub fn new(capacity_bytes: u64, used_bytes: u64, available_bytes: u64) -> Result<Self, String> {
        if capacity_bytes == 0
            || capacity_bytes > 1 << 60
            || used_bytes > capacity_bytes
            || available_bytes > capacity_bytes - used_bytes
        {
            return Err(format!(
                "bad-filesystem-usage: capacity {capacity_bytes} used {used_bytes} available {available_bytes}"
            ));
        }
        Ok(FilesystemUsage {
            capacity_bytes,
            used_bytes,
            available_bytes,
        })
    }
    /// Filesystem capacity, bytes.
    pub fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }
    /// Bytes in use, reserved blocks included.
    pub fn used_bytes(&self) -> u64 {
        self.used_bytes
    }
    /// Bytes an unprivileged writer may still write.
    pub fn available_bytes(&self) -> u64 {
        self.available_bytes
    }
    /// Whether usage is strictly over `percent`, in exact integer
    /// arithmetic: a float percent of a large filesystem rounds at
    /// exactly the boundary the thresholds name.
    pub fn over(&self, percent: u64) -> bool {
        self.used_bytes as u128 * 100 > self.capacity_bytes as u128 * percent as u128
    }
}

/// One `statvfs` reading of `root`'s filesystem, shared with doctor's
/// storage lines so the tree carries one wrapper, not two.
pub(crate) fn statvfs(root: &Path) -> Result<FilesystemUsage, String> {
    let c = std::ffi::CString::new(root.as_os_str().as_bytes())
        .map_err(|_| format!("filesystem-path: {} carries a NUL", root.display()))?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return Err(format!(
            "filesystem-statvfs: {}: {}",
            root.display(),
            std::io::Error::last_os_error()
        ));
    }
    let bytes = |blocks: libc::fsblkcnt_t| {
        (blocks as u128 * s.f_frsize as u128).min(u64::MAX as u128) as u64
    };
    let capacity = bytes(s.f_blocks);
    FilesystemUsage::new(
        capacity,
        capacity.saturating_sub(bytes(s.f_bfree)),
        bytes(s.f_bavail).min(bytes(s.f_bfree)),
    )
    .map_err(|e| format!("filesystem-statvfs: {}: {e}", root.display()))
}

/// A dedicated cache filesystem, proved rather than configured: the
/// store root is a mountpoint in its own right and the filesystem
/// mounted there is no larger than the operator quota, so the bound
/// holds against a runaway pull, a runtime bug, and farmd itself. A
/// project quota on a shared filesystem is deliberately not credited
/// here — configuration saying one exists is not proof, and `statvfs`
/// does not report one portably; a slice that proves it with
/// `quotactl` adds that bound beside this one.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheFilesystem {
    root: PathBuf,
    device: u64,
    inode: u64,
    quota_bytes: u64,
    capacity_bytes: u64,
}

/// The root is farmd's alone, as a state root is: its own uid, mode
/// 0700. A world-writable mount within quota is a cache any local user
/// can fill, or plant content in for the runtime to run.
fn owned(m: &std::fs::Metadata) -> bool {
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o777 == 0o700
}

impl CacheFilesystem {
    /// Prove `root` is a dedicated filesystem within `quota_bytes`.
    /// A plain directory on the host filesystem, a symlink, the host
    /// root, and a filesystem larger than the quota all refuse by
    /// name: each is a cache that can fill a disk farmd does not own.
    pub fn verify(root: &Path, quota_bytes: u64) -> Result<Self, String> {
        if !root.is_absolute()
            || root.parent().is_none()
            || quota_bytes == 0
            || quota_bytes > 1 << 60
        {
            return Err(format!(
                "image-cache-unbounded: root {} quota {quota_bytes} (want an absolute mountpoint under a parent and a nonzero quota)",
                root.display()
            ));
        }
        let m = std::fs::symlink_metadata(root)
            .map_err(|e| format!("image-cache-root: {}: {e}", root.display()))?;
        if !m.file_type().is_dir() {
            return Err(format!(
                "image-cache-root: {} is not a directory in its own right (a symlink proves nothing about its target)",
                root.display()
            ));
        }
        let parent = root.parent().expect("checked above");
        let p = std::fs::metadata(parent)
            .map_err(|e| format!("image-cache-root: {}: {e}", parent.display()))?;
        if m.dev() == p.dev() {
            return Err(format!(
                "image-cache-unbounded: {} shares device {} with {}; provision a dedicated filesystem sized to the {quota_bytes}-byte quota and mount it there",
                root.display(),
                m.dev(),
                parent.display()
            ));
        }
        if !owned(&m) {
            return Err(format!(
                "image-cache-permissions: {} is uid {} mode {:03o}, must be farmd's own uid at 700",
                root.display(),
                m.uid(),
                m.mode() & 0o777
            ));
        }
        let usage = statvfs(root)?;
        if usage.capacity_bytes() > quota_bytes {
            return Err(format!(
                "image-cache-over-quota: {} is a {}-byte filesystem under a {quota_bytes}-byte quota; the filesystem, not the configuration, is the bound",
                root.display(),
                usage.capacity_bytes()
            ));
        }
        Ok(CacheFilesystem {
            root: root.to_path_buf(),
            device: m.dev(),
            inode: m.ino(),
            quota_bytes,
            capacity_bytes: usage.capacity_bytes(),
        })
    }
    /// The mountpoint the store lives on.
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// The operator quota the filesystem was proved within, bytes.
    pub fn quota_bytes(&self) -> u64 {
        self.quota_bytes
    }
    /// Fresh usage, refused if the mount is no longer the one proved:
    /// an unmounted cache leaves an empty directory on the host
    /// filesystem, and collecting or pulling into that is exactly the
    /// unbounded store this type exists to prevent.
    pub fn usage(&self) -> Result<FilesystemUsage, String> {
        let m = std::fs::symlink_metadata(&self.root)
            .map_err(|e| format!("image-cache-root: {}: {e}", self.root.display()))?;
        // Device and inode together, and ownership again: a device
        // number is reused after a remount, and a mount widened since
        // the proof is no longer farmd's alone.
        if !m.file_type().is_dir() || m.dev() != self.device || m.ino() != self.inode || !owned(&m)
        {
            return Err(format!(
                "image-cache-mount-changed: {} is device {} inode {} uid {} mode {:03o}, proved as device {} inode {} at 700; re-verify before collecting or pulling",
                self.root.display(),
                m.dev(),
                m.ino(),
                m.uid(),
                m.mode() & 0o777,
                self.device,
                self.inode
            ));
        }
        let usage = statvfs(&self.root)?;
        if usage.capacity_bytes() != self.capacity_bytes {
            return Err(format!(
                "image-cache-mount-changed: {} capacity {} bytes, proved as {}; re-verify before collecting or pulling",
                self.root.display(),
                usage.capacity_bytes(),
                self.capacity_bytes
            ));
        }
        Ok(usage)
    }
}

/// One farmd-recorded image in the store, as a runtime adapter reports
/// it. `pinned` is an operator pin (merely being a configured profile
/// image is not a pin, or a superseded profile could never be
/// collected); `in_use` covers live attempt containers and claims in
/// flight, and an adapter that cannot tell must fail the inventory
/// rather than guess `false`. `size_bytes` is the runtime's reported
/// size for records only — shared layers mean it is not what a removal
/// reclaims, so no decision reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedImage {
    /// Image digest, 64 lowercase hex, no name or tag.
    pub digest: String,
    /// Runtime-reported size, bytes. Records only, never arithmetic.
    pub size_bytes: u64,
    /// Last use (pull or start), farmd-recorded milliseconds.
    pub last_used_ms: u64,
    /// Operator-pinned: never a candidate.
    pub pinned: bool,
    /// A live attempt or claim in flight holds it: never a candidate.
    pub in_use: bool,
}

/// The runtime half of a store. Usage is deliberately not here: it
/// comes from the proved [`CacheFilesystem`], so an adapter cannot
/// report its way around the bound. `images` names only digests farmd
/// recorded in this store — never a runtime-wide listing, which would
/// make collection a sweep of images farmd does not own — and `remove`
/// removes exactly one digest, never a prune; the runtime refusing an
/// in-use image is a second check behind the inventory, not a failure
/// of the pass.
pub trait ImageRuntime {
    /// The store root this adapter lists and removes in, as configured
    /// into the runtime itself. [`BoundedImageStore::new`] refuses a
    /// runtime whose root is not the proved filesystem's, so metering
    /// one store while deleting from another cannot be assembled.
    fn root(&self) -> &Path;
    /// Farmd-recorded images present now, fresh on every call: a pass
    /// re-asks before each removal so an image that came into use
    /// mid-pass is seen.
    fn images(&mut self) -> Result<Vec<CachedImage>, String>;
    /// Remove exactly this digest, never a prune and never forced: no
    /// `--force` or equivalent, an image any container — live, stopped,
    /// or about to start — still references is refused, and a runtime
    /// that cannot tell fails closed. A claim landing between inventory
    /// and removal is the normal case, so this refusal is contract, not
    /// a hope about a runtime's defaults.
    fn remove(&mut self, digest: &str) -> Result<(), String>;
}

/// What one pass did. `refusal` names why usage is still over the low
/// threshold when it is — the pass itself succeeded, the cache is
/// wedged, and conflating those would lose the removals already made.
#[derive(Debug, Clone, PartialEq)]
pub struct GcReport {
    /// Digests removed, in removal order.
    pub removed: Vec<String>,
    /// Per-image removal failures, named; the pass went on past each.
    pub failures: Vec<String>,
    /// Usage before the pass.
    pub before: FilesystemUsage,
    /// Usage re-read after the last removal (or `before`).
    pub after: FilesystemUsage,
    /// Why the cache is still over the low threshold, when it is.
    pub refusal: Option<String>,
}

/// A pass that failed, with the removals it had already made. An error
/// after a removal — a corrupt or churning inventory, a runtime or
/// `statvfs` failure — must not lose them, or farmd's recorded digests
/// diverge from the store. `report` is `None` only where the pass never
/// started (a bad policy, or no first usage reading).
#[derive(Debug, Clone, PartialEq)]
pub struct GcError {
    /// Why the pass failed, by name.
    pub error: String,
    /// What it did before failing, when it started.
    pub report: Option<Box<GcReport>>,
}

impl std::fmt::Display for GcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}
impl std::error::Error for GcError {}

/// A farmd-owned image store: a proved cache filesystem plus the
/// runtime that keeps images on it. The only constructor takes the
/// proof and refuses a runtime rooted elsewhere, so there is no store
/// to collect or pull into without one, or against another.
///
/// One owner, one lock: wiring keeps exactly one of these per store and
/// serialises claim, pull, and collect through it. Collection and pull
/// admission take `&mut`, and an admitted pull holds that borrow (see
/// [`PullAdmission`]) until the pull is recorded, so no pass runs
/// against a pull in flight and no two pulls each admit under the high
/// threshold. A claim is recorded in-use in the adapter's inventory
/// under the same lock, before it is released — an inventory that
/// cannot yet see a claim is the race [`ImageRuntime::remove`]'s
/// no-force refusal then has to catch alone.
#[derive(Debug)]
pub struct BoundedImageStore<R: ImageRuntime> {
    fs: CacheFilesystem,
    runtime: R,
}

impl<R: ImageRuntime> BoundedImageStore<R> {
    /// Bind a runtime to a proved cache filesystem, refusing one rooted
    /// anywhere else — exactly, not canonically: the adapter is
    /// configured with the root that was proved.
    pub fn new(fs: CacheFilesystem, runtime: R) -> Result<Self, String> {
        if runtime.root() != fs.root() {
            return Err(format!(
                "image-store-root-mismatch: runtime rooted at {}, proved filesystem at {}; metering one store while deleting from another is refused",
                runtime.root().display(),
                fs.root().display()
            ));
        }
        Ok(BoundedImageStore { fs, runtime })
    }
    /// The proved filesystem.
    pub fn filesystem(&self) -> &CacheFilesystem {
        &self.fs
    }
    /// One collection pass at `now_ms`, metered by the filesystem.
    pub fn collect(&mut self, policy: &ImageGcPolicy, now_ms: u64) -> Result<GcReport, GcError> {
        let fs = self.fs.clone();
        collect_with(|| fs.usage(), &mut self.runtime, policy, now_ms)
    }
    /// Admit a cold pull, or refuse it by name. Over the high
    /// threshold a pull refuses until a pass has made room — that is
    /// the disk-budget guard's answer at the bound, and it refuses the
    /// pull, never a warm start. A declared unpacked size larger than
    /// what is available refuses before the transfer; an undeclared
    /// size is admitted under the threshold, because the dedicated
    /// filesystem contains the `ENOSPC` a lying or unknown size earns.
    pub fn admit_pull(
        &mut self,
        policy: &ImageGcPolicy,
        needed_bytes: Option<u64>,
    ) -> Result<PullAdmission<'_, R>, String> {
        policy.validate()?;
        let usage = self.fs.usage()?;
        pull_admission(policy, usage, needed_bytes)?;
        Ok(PullAdmission { store: self, usage })
    }
}

/// One admitted cold pull, holding the store's `&mut` until it is
/// dropped. Wiring pulls and records the digest in-use while holding
/// it, so collection and a second admission are excluded in-process by
/// the borrow, not by a lock someone must remember to take.
#[derive(Debug)]
pub struct PullAdmission<'a, R: ImageRuntime> {
    store: &'a mut BoundedImageStore<R>,
    usage: FilesystemUsage,
}

impl<R: ImageRuntime> PullAdmission<'_, R> {
    /// Usage the pull was admitted under.
    pub fn usage(&self) -> FilesystemUsage {
        self.usage
    }
    /// The proved filesystem the pull lands on.
    pub fn filesystem(&self) -> &CacheFilesystem {
        &self.store.fs
    }
}

fn pull_admission(
    policy: &ImageGcPolicy,
    usage: FilesystemUsage,
    needed: Option<u64>,
) -> Result<(), String> {
    if needed == Some(0) {
        return Err("bad-image-pull: a declared unpacked size of 0 bytes".into());
    }
    if usage.over(policy.high_percent) {
        return Err(format!(
            "image-cache-over-high: {} of {} bytes used, over {}%; collect first, warm starts are unaffected",
            usage.used_bytes(), usage.capacity_bytes(), policy.high_percent
        ));
    }
    if let Some(n) = needed.filter(|n| *n > usage.available_bytes()) {
        return Err(format!(
            "image-cache-no-room: pull declares {n} unpacked bytes, {} available of {}",
            usage.available_bytes(),
            usage.capacity_bytes()
        ));
    }
    Ok(())
}

fn collect_with<R: ImageRuntime>(
    mut usage: impl FnMut() -> Result<FilesystemUsage, String>,
    runtime: &mut R,
    policy: &ImageGcPolicy,
    now_ms: u64,
) -> Result<GcReport, GcError> {
    let unstarted = |error| GcError {
        error,
        report: None,
    };
    policy.validate().map_err(unstarted)?;
    let before = usage().map_err(unstarted)?;
    let mut report = GcReport {
        removed: vec![],
        failures: vec![],
        before,
        after: before,
        refusal: None,
    };
    // Hysteresis state: pressure starts only over the high threshold
    // and then runs to the low one, whenever in the pass it starts.
    let mut pressure = before.over(policy.high_percent);
    let mut attempted: BTreeSet<String> = BTreeSet::new();
    loop {
        if attempted.len() >= IMAGE_INVENTORY_CAP {
            return Err(GcError {
                error: format!(
                    "image-gc-inventory-churning: {IMAGE_INVENTORY_CAP} removals attempted in one pass and candidates still appear"
                ),
                report: Some(Box::new(report)),
            });
        }
        if !pressure && policy.max_age_ms.is_none() {
            return Ok(report);
        }
        let images = match runtime.images() {
            Ok(i) => i,
            Err(error) => {
                return Err(GcError {
                    error,
                    report: Some(Box::new(report)),
                })
            }
        };
        let digests: BTreeSet<&str> = images.iter().map(|i| i.digest.as_str()).collect();
        if images.len() > IMAGE_INVENTORY_CAP
            || digests.len() != images.len()
            || images.iter().any(|i| !sha256_id(&i.digest))
        {
            return Err(GcError {
                error: format!(
                    "image-inventory-corrupt: {} image(s), {} distinct digest(s), cap {IMAGE_INVENTORY_CAP}; collecting nothing more on an inventory farmd cannot read",
                    images.len(), digests.len()
                ),
                report: Some(Box::new(report)),
            });
        }
        let age = |i: &CachedImage| now_ms.saturating_sub(i.last_used_ms);
        let collecting = pressure && report.after.over(policy.low_percent);
        let candidate = images
            .iter()
            .filter(|i| {
                !i.pinned
                    && !i.in_use
                    && !attempted.contains(&i.digest)
                    && age(i) >= policy.min_age_ms
                    && (collecting || policy.max_age_ms.is_some_and(|m| age(i) >= m))
            })
            .min_by(|a, b| (a.last_used_ms, &a.digest).cmp(&(b.last_used_ms, &b.digest)));
        let Some(image) = candidate else {
            if collecting {
                let count =
                    |f: &dyn Fn(&CachedImage) -> bool| images.iter().filter(|i| f(i)).count();
                report.refusal = Some(format!(
                    "image-gc-still-over-low: {} of {} bytes used, over {}% with no candidate left ({} pinned, {} in use, {} inside the {}ms minimum age, {} removal failure(s), {} already attempted); a cold pull refuses, warm starts continue",
                    report.after.used_bytes(), report.after.capacity_bytes(), policy.low_percent,
                    count(&|i| i.pinned), count(&|i| i.in_use),
                    count(&|i| !i.pinned && !i.in_use && age(i) < policy.min_age_ms),
                    policy.min_age_ms, report.failures.len(), attempted.len()
                ));
            }
            return Ok(report);
        };
        let digest = image.digest.clone();
        attempted.insert(digest.clone());
        match runtime.remove(&digest) {
            Ok(()) => report.removed.push(digest),
            // An image that came into use between inventory and removal
            // is the runtime's second check working; go on past it.
            Err(e) => report.failures.push(format!("{digest}: {e}")),
        }
        // The filesystem, re-read, decides whether that was enough.
        // A removal the runtime claims but the inventory keeps naming
        // is in `attempted`, so the pass cannot loop on it.
        report.after = match usage() {
            Ok(u) => u,
            Err(error) => {
                return Err(GcError {
                    error,
                    report: Some(Box::new(report)),
                })
            }
        };
        pressure |= report.after.over(policy.high_percent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn d(n: u64) -> String {
        format!("{n:064x}")
    }
    fn img(n: u64, last_used_ms: u64) -> CachedImage {
        CachedImage {
            digest: d(n),
            size_bytes: 10,
            last_used_ms,
            pinned: false,
            in_use: false,
        }
    }
    /// A runtime that can fail a removal, claim one it did not do, or
    /// put an image into use mid-pass.
    #[derive(Default)]
    struct Fake {
        images: Vec<CachedImage>,
        fail: BTreeSet<String>,
        keep: BTreeSet<String>,
        busy_after_remove: Option<String>,
        inventories: usize,
        fail_inventory_from: Option<usize>,
    }
    impl ImageRuntime for Fake {
        fn root(&self) -> &Path {
            Path::new("/cache")
        }
        fn images(&mut self) -> Result<Vec<CachedImage>, String> {
            self.inventories += 1;
            if self
                .fail_inventory_from
                .is_some_and(|n| self.inventories >= n)
            {
                return Err("runtime inventory unavailable".into());
            }
            Ok(self.images.clone())
        }
        fn remove(&mut self, digest: &str) -> Result<(), String> {
            if let Some(b) = self.busy_after_remove.take() {
                self.images
                    .iter_mut()
                    .filter(|i| i.digest == b)
                    .for_each(|i| i.in_use = true);
            }
            if self.fail.contains(digest) {
                return Err("image is in use by a container".into());
            }
            if !self.keep.contains(digest) {
                self.images.retain(|i| i.digest != digest);
            }
            Ok(())
        }
    }
    /// Usage readings over a 1000-byte filesystem, the last repeating:
    /// what a removal reclaimed is whatever the next reading says,
    /// however the reported image sizes lie.
    fn run(used: &[u64], fake: &mut Fake, policy: &ImageGcPolicy) -> Result<GcReport, GcError> {
        let mut readings: VecDeque<u64> = used.iter().copied().collect();
        let mut last = *used.last().expect("a reading");
        collect_with(
            || {
                last = readings.pop_front().unwrap_or(last);
                FilesystemUsage::new(1000, last, 1000 - last)
            },
            fake,
            policy,
            1_000_000,
        )
    }
    fn policy() -> ImageGcPolicy {
        ImageGcPolicy::default() // 85/80, two-minute minimum age
    }

    #[test]
    fn filesystem_meters_and_sizes_do_not() {
        let mut pinned = img(1, 0);
        pinned.pinned = true;
        let mut busy = img(2, 0);
        busy.in_use = true;
        let mut huge = img(3, 100_000); // shared layers: reclaims little
        huge.size_bytes = 900;
        let mut tiny = img(4, 200_000); // unique layers: reclaims plenty
        tiny.size_bytes = 1;
        let mut f = Fake {
            images: vec![
                pinned,
                busy,
                huge,
                tiny,
                img(5, 300_000),
                img(6, 999_000),
                img(7, 2_000_000),
            ],
            ..Default::default()
        };
        // 90% -> the huge image goes and usage barely moves, so the
        // pass goes on; the tiny one lands exactly on the low
        // threshold and it stops, the rest untouched. Size arithmetic
        // would have stopped after the first and never reached 80%.
        let r = run(&[900, 880, 800], &mut f, &policy()).unwrap();
        assert_eq!(r.removed, vec![d(3), d(4)], "{r:?}");
        assert_eq!(r.refusal, None);
        assert_eq!(f.images.len(), 5); // pinned, in use, spare, young, future-dated
                                       // At the high threshold exactly, and below it, nothing is even
                                       // inventoried without a maximum age.
        let mut f = Fake {
            images: vec![img(1, 0)],
            ..Default::default()
        };
        assert!(run(&[850], &mut f, &policy()).unwrap().removed.is_empty());
        assert_eq!(f.inventories, 0);
    }

    #[test]
    fn ages_bound_the_candidates() {
        // Exactly the minimum age is eligible; a millisecond inside is not.
        let mut f = Fake {
            images: vec![img(1, 880_001), img(2, 880_000)],
            ..Default::default()
        };
        let r = run(&[900, 700], &mut f, &policy()).unwrap();
        assert_eq!(r.removed, vec![d(2)], "{r:?}");
        // A maximum age sweeps the long-unused without pressure, and
        // only them: pinned and merely-old images stay.
        let p = ImageGcPolicy {
            max_age_ms: Some(500_000),
            ..policy()
        };
        let mut pinned = img(1, 0);
        pinned.pinned = true;
        let mut f = Fake {
            images: vec![pinned, img(2, 400_000), img(3, 600_000)],
            ..Default::default()
        };
        let r = run(&[100], &mut f, &p).unwrap();
        assert_eq!(r.removed, vec![d(2)], "{r:?}");
        assert_eq!(r.refusal, None);
    }

    #[test]
    fn failures_and_races_do_not_wedge_or_delete_wrong() {
        // The oldest removal fails (the runtime's in-use check), the
        // next is claimed removed but still listed, and a third comes
        // into use mid-pass: the pass goes past all three, once each.
        let mut f = Fake {
            images: vec![img(1, 0), img(2, 100_000), img(3, 200_000), img(4, 300_000)],
            fail: [d(1)].into(),
            keep: [d(2)].into(),
            busy_after_remove: Some(d(3)),
            ..Default::default()
        };
        let r = run(&[900, 900, 900, 750], &mut f, &policy()).unwrap();
        assert_eq!(r.removed, vec![d(2), d(4)], "{r:?}");
        assert!(r.failures[0].contains("in use"), "{r:?}");
        assert!(f.images.iter().any(|i| i.digest == d(3) && i.in_use));
        // A corrupt inventory collects nothing at all.
        let mut f = Fake {
            images: vec![img(1, 0), img(1, 0)],
            ..Default::default()
        };
        let e = run(&[900], &mut f, &policy()).unwrap_err();
        assert!(e.error.starts_with("image-inventory-corrupt"), "{e}");
        assert_eq!(f.images.len(), 2);
        // A failure after a removal carries the removal: the inventory
        // dying mid-pass, and usage dying right after one.
        let mut f = Fake {
            images: vec![img(1, 0), img(2, 100_000)],
            fail_inventory_from: Some(2),
            ..Default::default()
        };
        let e = run(&[900], &mut f, &policy()).unwrap_err();
        assert_eq!(e.report.expect("partial report").removed, vec![d(1)]);
        let mut f = Fake {
            images: vec![img(1, 0)],
            ..Default::default()
        };
        let mut readings = 0;
        let e = collect_with(
            || {
                readings += 1;
                if readings == 1 {
                    FilesystemUsage::new(1000, 900, 100)
                } else {
                    Err("filesystem-statvfs: gone".into())
                }
            },
            &mut f,
            &policy(),
            1_000_000,
        )
        .unwrap_err();
        assert_eq!(e.report.expect("partial report").removed, vec![d(1)]);
    }

    #[test]
    fn wedged_cache_refuses_by_name_and_refuses_pulls() {
        let mut pinned = img(1, 0);
        pinned.pinned = true;
        let mut f = Fake {
            images: vec![pinned, img(2, 0)],
            ..Default::default()
        };
        let r = run(&[950, 940], &mut f, &policy()).unwrap();
        assert_eq!(r.removed, vec![d(2)]); // the removals made are not lost
        let refusal = r.refusal.expect("still over low");
        assert!(
            refusal.starts_with("image-gc-still-over-low: 940 of 1000"),
            "{refusal}"
        );
        assert!(refusal.contains("1 pinned"), "{refusal}");

        let u = |used| FilesystemUsage::new(1000, used, 1000 - used).unwrap();
        assert!(pull_admission(&policy(), u(851), None)
            .unwrap_err()
            .starts_with("image-cache-over-high"));
        assert!(pull_admission(&policy(), u(500), Some(501))
            .unwrap_err()
            .starts_with("image-cache-no-room"));
        assert!(pull_admission(&policy(), u(500), Some(0))
            .unwrap_err()
            .starts_with("bad-image-pull"));
        // Unknown size under the threshold: the dedicated filesystem,
        // not an estimate, is what contains it.
        assert!(pull_admission(&policy(), u(850), None).is_ok());
        assert!(pull_admission(&policy(), u(500), Some(500)).is_ok());
    }

    #[test]
    fn policy_and_usage_refuse_contradictions() {
        for p in [
            ImageGcPolicy {
                low_percent: 85,
                ..policy()
            },
            ImageGcPolicy {
                // Never over 100%, so this pass would never fire.
                high_percent: 100,
                ..policy()
            },
            ImageGcPolicy {
                low_percent: 0,
                ..policy()
            },
            ImageGcPolicy {
                max_age_ms: Some(120_000),
                ..policy()
            },
        ] {
            assert!(
                p.validate().unwrap_err().starts_with("bad-image-gc-policy"),
                "{p:?}"
            );
        }
        assert!(FilesystemUsage::new(0, 0, 0).is_err());
        assert!(FilesystemUsage::new(100, 101, 0).is_err());
        assert!(FilesystemUsage::new(100, 60, 41).is_err());
        // Exact at a size where a float percent would round.
        let cap = 1u64 << 60;
        let u = FilesystemUsage::new(cap, cap / 100 * 85, cap - cap / 100 * 85).unwrap();
        assert!(!u.over(85) && u.over(84));
    }
}
