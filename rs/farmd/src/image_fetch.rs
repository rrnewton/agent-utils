//! Getting the image a waiting job needs onto this worker.
//!
//! The farm offers an image in its answer to a claim: a job this machine could
//! run is waiting, and only the image is missing. A background thread then
//! downloads it in pieces, checks it, and loads it into Podman. The next claim
//! names the image as present, and only then can the job arrive. A machine
//! that can't get an image therefore never holds up a job; it reports why, and
//! another machine takes the work.
//!
//! What fits is decided by free disk and one limit for the whole machine,
//! never by the kind of job. When room is needed, the images unused for the
//! longest time go first, and only images this module downloaded: it keeps its
//! own list and touches nothing else in the owner's Podman.

use crate::image_gc::{CachedImage, ImageRuntime};
use crate::image_store::{sha256_reader, IMAGE_CHUNK_MAX};
use crate::shared::ImageLimits;
use crate::*;
use std::collections::BTreeSet;
use std::io::Write as _;
use std::sync::{Arc, Mutex, MutexGuard};

/// Failed pieces in a row before a download is given up for now.
const PIECE_ATTEMPTS: u32 = 5;
/// How long an image can wait for the claim loop before it is kept after all.
const EVICT_WAIT: Duration = Duration::from_secs(120);

/// Podman, as far as this module needs it.
pub(crate) trait ImageStore: ImageRuntime {
    fn present(&mut self) -> Result<BTreeSet<String>, String>;
    fn load(&mut self, archive: &Path) -> Result<(), String>;
    /// Free bytes where images are unpacked.
    fn free_bytes(&mut self) -> Result<u64, String>;
}

/// An image this module downloaded.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Owned {
    unpacked_bytes: u64,
    last_used_ms: u64,
}

#[derive(Debug, Default)]
struct Shared {
    offer: Option<ImageOffer>,
    paused: bool,
    /// Turns of the claim loop, so a removal can wait out a claim in flight.
    rounds: u64,
    /// Images about to be removed: no longer named to the farm.
    withheld: BTreeSet<String>,
    in_use: BTreeMap<String, u32>,
    status: Option<ImageStatus>,
    /// Images that failed: when to try again, and how often it failed.
    failures: BTreeMap<String, (Instant, u32)>,
}

/// The claim loop's side of the download, shared with its thread.
#[derive(Debug)]
pub(crate) struct ImageFetcher {
    dir: PathBuf,
    limits: ImageLimits,
    pub(crate) min_piece_interval: Duration,
    shared: Mutex<Shared>,
}

/// A job is using an image; it can't be removed until this is dropped.
#[derive(Debug)]
pub(crate) struct ImageHold {
    fetcher: Arc<ImageFetcher>,
    digest: String,
}

impl Drop for ImageHold {
    fn drop(&mut self) {
        let mut s = self.fetcher.lock();
        if let Some(n) = s.in_use.get_mut(&self.digest) {
            *n -= 1;
            if *n == 0 {
                s.in_use.remove(&self.digest);
            }
        }
    }
}

impl ImageFetcher {
    pub(crate) fn new(state_dir: &Path, limits: ImageLimits) -> Self {
        ImageFetcher {
            dir: state_dir.join("images"),
            limits,
            min_piece_interval: Duration::ZERO,
            shared: Mutex::default(),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    // A local pause check between two web polls does not count as a
    // claim round for the eviction barrier.
    pub(crate) fn set_paused(&self, paused: bool) {
        self.lock().paused = paused;
    }

    /// One turn of the claim loop: everything the last claim granted is held.
    pub(crate) fn round(&self, paused: bool) {
        let mut s = self.lock();
        s.rounds += 1;
        s.paused = paused;
    }
    /// The image the farm would like here, from its answer to a claim.
    pub(crate) fn offered(&self, offer: Option<ImageOffer>) {
        self.lock().offer = offer.filter(ImageOffer::valid);
    }
    /// Take images that are about to be removed out of what the farm is told.
    pub(crate) fn hide_withheld(&self, digests: &mut Vec<String>) {
        let s = self.lock();
        digests.retain(|d| !s.withheld.contains(d));
    }
    pub(crate) fn status(&self) -> Option<ImageStatus> {
        self.lock().status.clone()
    }
    /// Keep `image` while a job runs from it.
    pub(crate) fn hold(self: &Arc<Self>, image: &str) -> Option<ImageHold> {
        let digest = oci_image_digest(image)?.to_string();
        *self.lock().in_use.entry(digest.clone()).or_default() += 1;
        let mut owned = self.owned();
        if let Some(o) = owned.get_mut(&digest) {
            o.last_used_ms = now_ms();
            let _ = self.save(&owned);
        }
        Some(ImageHold {
            fetcher: self.clone(),
            digest,
        })
    }

    fn owned(&self) -> BTreeMap<String, Owned> {
        std::fs::read(self.dir.join("downloaded.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    fn save(&self, owned: &BTreeMap<String, Owned>) -> Result<(), String> {
        atomic_write(
            &self.dir.join("downloaded.json"),
            serde_json::to_string_pretty(owned).unwrap().as_bytes(),
        )
    }
    /// The images this module downloaded that Podman still has.
    pub(crate) fn inventory(&self, present: &BTreeSet<String>) -> Vec<CachedImage> {
        let s = self.lock();
        self.owned()
            .into_iter()
            .filter(|(digest, _)| present.contains(digest))
            .map(|(digest, o)| CachedImage {
                size_bytes: o.unpacked_bytes,
                last_used_ms: o.last_used_ms,
                pinned: false,
                in_use: s.in_use.contains_key(&digest),
                digest,
            })
            .collect()
    }

    fn report(&self, offer: &ImageOffer, state: &str, done: u64, reason: Option<&str>) {
        self.lock().status = Some(ImageStatus {
            state: state.into(),
            done_bytes: done.min(offer.bytes),
            total_bytes: offer.bytes,
            reason: reason.map(|r| truncate_str(r, IMAGE_REASON_MAX)),
        });
    }
    /// Wait here for as long as the owner has paused this machine.
    fn wait_while_paused(&self, offer: &ImageOffer, done: u64) {
        while self.lock().paused {
            self.report(offer, "paused", done, None);
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Make room for `offer`, removing images nobody has used for longest.
    fn make_room(
        &self,
        offer: &ImageOffer,
        already: u64,
        store: &mut impl ImageStore,
    ) -> Result<(), String> {
        const GB: u64 = 1 << 30;
        let need = offer.unpacked_bytes;
        if need > self.limits.cache_bytes {
            return Err(format!(
                "This job's image needs {} GB, and this computer keeps at most {} GB of images.",
                need.div_ceil(GB),
                self.limits.cache_bytes / GB
            ));
        }
        // The archive and the unpacked image are both on disk for a moment.
        let disk = need + offer.bytes.saturating_sub(already) + self.limits.min_free_bytes;
        loop {
            let images = store.images()?;
            let kept: u64 = images.iter().map(|i| i.size_bytes).sum();
            let free = store.free_bytes()?;
            if kept + need <= self.limits.cache_bytes && free >= disk {
                return Ok(());
            }
            let idle: u64 = images
                .iter()
                .filter(|i| !i.in_use)
                .map(|i| i.size_bytes)
                .sum();
            // Removing everything idle wouldn't be enough: remove nothing.
            let oldest = images
                .iter()
                .filter(|i| !i.in_use)
                .min_by_key(|i| (i.last_used_ms, &i.digest))
                .filter(|_| kept - idle + need <= self.limits.cache_bytes && free + idle >= disk);
            let Some(oldest) = oldest else {
                return Err(if free + idle < disk {
                    format!(
                        "This job's image needs {} GB of free disk space, besides the {} GB that always stay free.",
                        (disk - self.limits.min_free_bytes).div_ceil(GB),
                        self.limits.min_free_bytes / GB
                    )
                } else {
                    "The images of the jobs running now leave no room for another one.".into()
                });
            };
            self.evict(&oldest.digest.clone(), store)?;
        }
    }

    /// Remove one image, once no claim in flight can still ask for it.
    fn evict(&self, digest: &str, store: &mut impl ImageStore) -> Result<(), String> {
        let target = {
            let mut s = self.lock();
            s.withheld.insert(digest.to_string());
            s.rounds + 2
        };
        let give_up = Instant::now() + EVICT_WAIT;
        let removed = loop {
            {
                let s = self.lock();
                if s.in_use.contains_key(digest) {
                    break Err("An image was needed again before it could be removed.".into());
                }
                if s.rounds >= target {
                    break Ok(());
                }
            }
            if Instant::now() >= give_up {
                break Err("The farm can't be reached.".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        .and_then(|()| store.remove(digest));
        if removed.is_ok() {
            let mut owned = self.owned();
            owned.remove(digest);
            self.save(&owned)?;
        }
        self.lock().withheld.remove(digest);
        removed
    }

    fn partial(&self, digest: &str) -> PathBuf {
        self.dir.join(format!("{digest}.part"))
    }

    /// Bring one offered image into the store.
    pub(crate) fn obtain(
        &self,
        offer: &ImageOffer,
        store: &mut impl ImageStore,
        piece: &impl Fn(&str, u64, u64) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        let digest = oci_image_digest(&offer.image).ok_or("bad-image-offer")?;
        // The owner's own copy will do, and stays the owner's.
        if store.present()?.contains(digest) {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("image folder: {e}"))?;
        let path = self.partial(digest);
        for entry in std::fs::read_dir(&self.dir)
            .map_err(|e| format!("image folder: {e}"))?
            .flatten()
        {
            // One download at a time: another one's leftover would stay forever.
            if entry.path() != path && entry.path().extension().is_some_and(|e| e == "part") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let mut done = std::fs::metadata(&path).map_or(0, |m| m.len());
        if done > offer.bytes {
            let _ = std::fs::remove_file(&path);
            done = 0;
        }
        self.wait_while_paused(offer, done);
        self.make_room(offer, done, store)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("image file: {e}"))?;
        let rate = self.limits.max_bytes_per_sec;
        // Keep the configured rate where possible even on slower poll schedules.
        let step =
            (rate * self.min_piece_interval.as_secs().max(2)).clamp(1 << 20, IMAGE_CHUNK_MAX);
        let mut failed = 0;
        while done < offer.bytes {
            self.wait_while_paused(offer, done);
            self.report(offer, "downloading", done, None);
            let started = Instant::now();
            let want = step.min(offer.bytes - done);
            match piece(digest, done, want) {
                Ok(b) if !b.is_empty() && b.len() as u64 <= want => {
                    file.write_all(&b).map_err(|e| format!("image file: {e}"))?;
                    done += b.len() as u64;
                    failed = 0;
                    let due = Duration::from_secs_f64(b.len() as f64 / rate as f64);
                    std::thread::sleep(
                        due.max(self.min_piece_interval)
                            .saturating_sub(started.elapsed()),
                    );
                }
                other => {
                    let why = other.map_or_else(|e| e, |b| format!("a piece of {} bytes", b.len()));
                    failed += 1;
                    eprintln!("farmd worker: image download: {}", truncate_str(&why, 300));
                    if failed >= PIECE_ATTEMPTS {
                        return Err(
                            "The download broke off. It continues from there on the next try."
                                .into(),
                        );
                    }
                    std::thread::sleep(self.limits.retry_base * (1 << (failed - 1)));
                }
            }
        }
        file.sync_all().map_err(|e| format!("image file: {e}"))?;
        drop(file);
        self.report(offer, "loading", done, None);
        let got = std::fs::File::open(&path)
            .map_err(|e| format!("image file: {e}"))
            .and_then(sha256_reader)?;
        if got != (offer.sha256.clone(), offer.bytes) {
            let _ = std::fs::remove_file(&path);
            return Err("The download was damaged and has been thrown away.".into());
        }
        // Recorded first: an image loaded just before a crash is still ours to remove.
        let mut owned = self.owned();
        owned.insert(
            digest.to_string(),
            Owned {
                unpacked_bytes: offer.unpacked_bytes,
                last_used_ms: now_ms(),
            },
        );
        self.save(&owned)?;
        let loaded = store.load(&path);
        let _ = std::fs::remove_file(&path);
        loaded?;
        if !store.present()?.contains(digest) {
            return Err("The image isn't the one the job names, so it isn't used. If this computer already holds the same image in another packing, remove that copy with `podman rmi`.".into());
        }
        eprintln!("farmd worker: image {} is ready", &digest[..12]);
        Ok(())
    }

    /// Take the current offer, unless it failed a short while ago. An offer made
    /// before the farm heard of the last download costs one look at the store.
    fn next(&self) -> Option<ImageOffer> {
        let mut s = self.lock();
        if s.paused {
            return None;
        }
        let offer = s.offer.take()?;
        let again = s.failures.get(oci_image_digest(&offer.image)?);
        again
            .is_none_or(|(at, _)| Instant::now() >= *at)
            .then_some(offer)
    }

    /// Serve offers for the life of the worker.
    pub(crate) fn run(
        &self,
        mut store: impl ImageStore,
        piece: impl Fn(&str, u64, u64) -> Result<Vec<u8>, String>,
        changed: impl Fn(),
    ) -> ! {
        loop {
            if let Some(offer) = self.next() {
                let result = self.obtain(&offer, &mut store, &piece);
                changed();
                self.finished(&offer, result);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn finished(&self, offer: &ImageOffer, result: Result<(), String>) {
        let digest = oci_image_digest(&offer.image)
            .unwrap_or_default()
            .to_string();
        match result {
            Ok(()) => {
                let mut s = self.lock();
                s.failures.remove(&digest);
                s.status = None;
            }
            Err(e) => {
                let done = std::fs::metadata(self.partial(&digest)).map_or(0, |m| m.len());
                self.report(offer, "failed", done, Some(&e));
                eprintln!("farmd worker: image {}: {e}", &digest[..12]);
                let mut s = self.lock();
                let times = s.failures.get(&digest).map_or(0, |(_, n)| *n) + 1;
                // One minute, then doubling, up to about an hour.
                let wait = Duration::from_secs(60 << (times - 1).min(6));
                s.failures.insert(digest, (Instant::now() + wait, times));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_store::tests::scratch;
    use crate::image_store::FARM_IMAGE;
    use std::cell::RefCell;

    struct FakePodman {
        fetcher: Arc<ImageFetcher>,
        have: BTreeSet<String>,
        disk: u64,
        sizes: BTreeMap<String, u64>,
        loads_as: Option<String>,
        removed: Vec<String>,
    }
    impl ImageRuntime for FakePodman {
        fn root(&self) -> &Path {
            Path::new("/")
        }
        fn images(&mut self) -> Result<Vec<CachedImage>, String> {
            Ok(self.fetcher.inventory(&self.have))
        }
        fn remove(&mut self, digest: &str) -> Result<(), String> {
            self.have.remove(digest);
            self.removed.push(digest.into());
            Ok(())
        }
    }
    impl ImageStore for FakePodman {
        fn present(&mut self) -> Result<BTreeSet<String>, String> {
            Ok(self.have.clone())
        }
        fn load(&mut self, _: &Path) -> Result<(), String> {
            self.have.extend(self.loads_as.clone());
            Ok(())
        }
        fn free_bytes(&mut self) -> Result<u64, String> {
            let used: u64 = self
                .have
                .iter()
                .map(|d| self.sizes.get(d).copied().unwrap_or(0))
                .sum();
            Ok(self.disk - used)
        }
    }

    const MB: u64 = 1 << 20;
    fn limits() -> ImageLimits {
        ImageLimits {
            cache_bytes: 100 * MB,
            min_free_bytes: 10 * MB,
            max_bytes_per_sec: 1 << 30,
            retry_base: Duration::from_millis(1),
        }
    }
    fn data(n: u64) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }
    fn offer(letter: &str, body: &[u8], unpacked: u64) -> ImageOffer {
        ImageOffer {
            image: format!("{FARM_IMAGE}@sha256:{}", letter.repeat(64)),
            sha256: sha256_hex(body),
            bytes: body.len() as u64,
            unpacked_bytes: unpacked,
        }
    }
    fn setup(name: &str, limits: ImageLimits) -> (PathBuf, Arc<ImageFetcher>, FakePodman) {
        let dir = scratch(name);
        let fetcher = Arc::new(ImageFetcher::new(&dir, limits));
        let podman = FakePodman {
            fetcher: fetcher.clone(),
            have: BTreeSet::new(),
            disk: 1000 * MB,
            sizes: BTreeMap::new(),
            loads_as: None,
            removed: vec![],
        };
        (dir, fetcher, podman)
    }
    /// Turn the claim loop until the test is over.
    fn with_rounds<T>(f: &Arc<ImageFetcher>, test: impl FnOnce() -> T) -> T {
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    f.round(false);
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            out.unwrap_or_else(|p| std::panic::resume_unwind(p))
        })
    }

    #[test]
    fn a_broken_download_goes_on_where_it_stopped() {
        let (dir, f, mut podman) = setup("fetch-resume", limits());
        let body = data(40 * MB);
        let o = offer("a", &body, 50 * MB);
        podman.loads_as = Some("a".repeat(64));
        let asked = RefCell::new(vec![]);
        let cut = RefCell::new(true);
        let piece = |_: &str, at: u64, len: u64| {
            asked.borrow_mut().push(at);
            if at >= 32 * MB && *cut.borrow() {
                return Err("connection lost".to_string());
            }
            Ok(body[at as usize..(at + len) as usize].to_vec())
        };
        assert!(f.obtain(&o, &mut podman, &piece).is_err());
        assert!(podman.have.is_empty());
        asked.borrow_mut().clear();
        *cut.borrow_mut() = false;
        f.obtain(&o, &mut podman, &piece).unwrap();
        assert_eq!(*asked.borrow(), [32 * MB]);
        assert!(podman.have.contains(&"a".repeat(64)));
        assert!(!f.partial(&"a".repeat(64)).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_wrong_image_is_never_used() {
        let (dir, f, mut podman) = setup("fetch-wrong", limits());
        let body = data(2 * MB);
        let o = offer("a", &body, 3 * MB);
        let mut bad = body.clone();
        bad[MB as usize] ^= 1;
        let e = f
            .obtain(&o, &mut podman, &|_, at, len| {
                Ok(bad[at as usize..(at + len) as usize].to_vec())
            })
            .unwrap_err();
        assert!(e.contains("damaged"), "{e}");
        assert!(!f.partial(&"a".repeat(64)).exists());
        // The right bytes that turn out to hold another image.
        podman.loads_as = Some("b".repeat(64));
        let e = f
            .obtain(&o, &mut podman, &|_, at, len| {
                Ok(body[at as usize..(at + len) as usize].to_vec())
            })
            .unwrap_err();
        assert!(e.contains("isn't the one"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn room_is_made_from_our_own_idle_images_only() {
        let (dir, f, mut podman) = setup("fetch-room", limits());
        let body = data(MB);
        let get = |_: &str, at: u64, len: u64| Ok(body[at as usize..(at + len) as usize].to_vec());
        // The owner's own image, which is never ours to remove.
        podman.have.insert("9".repeat(64));
        for letter in ["a", "b", "c"] {
            podman.loads_as = Some(letter.repeat(64));
            f.obtain(&offer(letter, &body, 30 * MB), &mut podman, &get)
                .unwrap();
            std::thread::sleep(Duration::from_millis(3));
        }
        // `a` is the oldest but busy, so `b` goes.
        let hold = f.hold(&offer("a", &body, 1).image);
        podman.loads_as = Some("d".repeat(64));
        with_rounds(&f, || {
            f.obtain(&offer("d", &body, 30 * MB), &mut podman, &get)
                .unwrap();
        });
        assert_eq!(podman.removed, ["b".repeat(64)]);
        // Something that can't fit even then removes nothing at all.
        let e = with_rounds(&f, || {
            f.obtain(&offer("e", &body, 80 * MB), &mut podman, &get)
                .unwrap_err()
        });
        assert!(e.contains("no room"), "{e}");
        let e = f
            .obtain(&offer("e", &body, 101 * MB), &mut podman, &get)
            .unwrap_err();
        assert!(e.contains("at most"), "{e}");
        assert_eq!(podman.removed.len(), 1);
        drop(hold);
        // Free disk counts on its own, with the cache limit far away.
        podman.sizes.insert("9".repeat(64), 985 * MB);
        let e = with_rounds(&f, || {
            f.obtain(&offer("e", &body, 10 * MB), &mut podman, &get)
                .err()
        });
        assert!(podman.have.contains(&"9".repeat(64)));
        assert!(e.is_none_or(|e| e.contains("free disk")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_image_about_to_go_is_no_longer_named_and_a_new_job_saves_it() {
        let (dir, f, mut podman) = setup("fetch-race", limits());
        let digest = "a".repeat(64);
        podman.have.insert(digest.clone());
        std::fs::create_dir_all(dir.join("images")).unwrap();
        f.save(&BTreeMap::from([(
            digest.clone(),
            Owned {
                unpacked_bytes: MB,
                last_used_ms: 0,
            },
        )]))
        .unwrap();
        std::thread::scope(|s| {
            let evicting = s.spawn(|| f.evict(&digest, &mut podman));
            let mut named = vec![digest.clone()];
            while !named.is_empty() {
                std::thread::sleep(Duration::from_millis(2));
                named = vec![digest.clone()];
                f.hide_withheld(&mut named);
            }
            // The claim that was already under way brought a job for it.
            let _hold = f.hold(&offer("a", b"", 1).image);
            f.round(false);
            f.round(false);
            assert!(evicting.join().unwrap().is_err());
        });
        assert!(podman.have.contains(&digest));
        let mut named = vec![digest.clone()];
        f.hide_withheld(&mut named);
        assert_eq!(named, [digest]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pausing_stops_a_download_and_the_speed_limit_holds() {
        let slow = ImageLimits {
            max_bytes_per_sec: 8 * MB,
            ..limits()
        };
        let (dir, f, mut podman) = setup("fetch-pause", slow);
        let body = data(4 * MB);
        podman.loads_as = Some("a".repeat(64));
        let pieces = std::sync::atomic::AtomicU32::new(0);
        let get = |_: &str, at: u64, len: u64| {
            pieces.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(body[at as usize..(at + len) as usize].to_vec())
        };
        f.round(true);
        std::thread::scope(|s| {
            let started = Instant::now();
            let run = s.spawn(|| f.obtain(&offer("a", &body, 5 * MB), &mut podman, &get));
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(pieces.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(f.status().unwrap().state, "paused");
            f.round(false);
            run.join().unwrap().unwrap();
            // 4 MB at 8 MB a second.
            assert!(started.elapsed() >= Duration::from_millis(750));
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_is_shown_and_waits_before_the_next_try() {
        let (dir, f, _) = setup("fetch-failure", limits());
        let o = offer("a", b"xy", 1);
        f.offered(Some(o.clone()));
        assert_eq!(f.next(), Some(o.clone()));
        f.finished(&o, Err("no space".into()));
        let status = f.status().unwrap();
        assert_eq!(
            (status.state.as_str(), status.reason.as_deref()),
            ("failed", Some("no space"))
        );
        f.offered(Some(o.clone()));
        assert_eq!(f.next(), None);
        f.finished(&o, Ok(()));
        assert_eq!(f.status(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
