//! Checkout-plus-target custody: one exclusive lease over the pair.
//!
//! The #410 farm-ci-local-cross-host measurement (lane 2, 2026-12-16)
//! is the reason this module exists in this shape. Kache alone ran a
//! realistic 14-commit mix at 99.2% of plain, and a persistent target
//! under a fresh clone did no better, because a clone makes every
//! source newer than the target it was supposed to reuse. The shape
//! that worked kept the checkout's mtimes beside the target, so cargo
//! knew what was fresh and never asked a cache: about half the wall
//! time over the real commits. A target handed over without its
//! checkout is therefore not a smaller version of this design. It's
//! the rejected one, and the receipt in `manifest` refuses to record
//! it.
//!
//! > **Never `checkout -f` after a reflink.** A reflink changes every
//! > inode, so git's index trusts nothing, and `-f` rewrites the whole
//! > tree. Lane 2 made exactly that mistake first, and the failure
//! > looked like a cache that doesn't work rather than a flag that
//! > cost the whole benefit. Without `-f`, git rehashes the stat-dirty
//! > files, finds them clean, and touches only the files the commit
//! > actually changed — 14 of 20,063 in the measured transition.
//! > Nothing here passes `-f` or runs `git clean`, in place either:
//! > a dirty checkout is quarantined and named, never scrubbed into
//! > looking proved.
//!
//! The custody rules come from the cache custody slice beside this
//! one (`cache_custody`, #3114 distributed-dag-partitioning): locks
//! before judgement, a strict atomic journal, proof of the current
//! tree rather than trust in an old record, and a corrupt tree moved
//! to a named quarantine instead of deleted on a stale journal's
//! word. What doesn't carry over is the tree hash. Hashing a
//! multi-gigabyte target on every lease would spend the saving, and
//! the checkout has a better proof already — git itself, at the exact
//! commit and tree, with ignored files counted as dirt.
//!
//! Concurrency is a reserve pool, not a live snapshot. A leased
//! pair's checkout mounts read-only, but its target is being written,
//! so copying the pair mid-job would hand the next job cargo
//! fingerprints from no single moment. [`LeaseStore::snapshot_reserve`]
//! reflinks an *idle* pair into a free slot while holding both locks,
//! and wiring calls it between attempts to top the pool up to the
//! configured width. A second job then leases the reserve outright
//! and diverges from the first, which only works because the container
//! mounts every pair at the same `/checkout` and cache paths — cargo
//! fingerprints carry absolute paths, so a host profile, whose paths
//! differ per slot, gets no pair at all.
//!
//! Nothing is wired yet. No worker configuration names a lease root,
//! no executor mounts a pair, and no ledger row carries a receipt.
//! The design note beside this code sequences that wiring and the
//! proofs it still owes.

use crate::manifest::{ProfileManifest, TargetProvenance};
use crate::*;
use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;

/// Journal schema. The journal lives in the pair directory, outside
/// both mounts, so a job can't read or rewrite the record that says
/// what it was handed.
const JOURNAL_SCHEMA: &str = "farmd/checkout-target-lease/v1";
const JOURNAL_CAP: u64 = 64 * 1024;
/// Entries one walk will look at. A cargo target past this is foreign
/// damage or a runaway job, and the walk refuses by name rather than
/// spending the setup bound discovering that.
const WALK_CAP: u64 = 2_000_000;
/// Pairs one identity may hold. The width is worker configuration;
/// this is only the bound that keeps a typo from becoming a disk.
pub const MAX_PAIRS: u64 = 32;

/// What a pair is keyed to, derived from the profile manifest rather
/// than asserted field by field.
///
/// The profile fingerprint already carries the image digest, argv,
/// environment, sandbox recipe, target mount and ceiling, and the
/// kache store where there is one, so a toolchain or flags change is
/// a different pair instead of a stale target cargo has to notice.
/// Submitter and repository ride beside it for custody rather than
/// correctness: a target holds artifacts built from source, and the
/// checkout's `.git` accumulates bundles, so a pair never crosses
/// either boundary even where sharing would compile fine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairIdentity {
    submitter: String,
    repository: String,
    profile_fingerprint: String,
    marker_mode: String,
    target_mount: String,
    max_bytes: u64,
    key_sha256: String,
}

impl PairIdentity {
    /// The identity a cached profile with a persistent target implies.
    pub fn new(
        profile: &ProfileManifest,
        submitter: &str,
        repository: &str,
    ) -> Result<Self, String> {
        // Fingerprinting validates the whole profile, so a target
        // without a ceiling or a wrapper nobody declared refuses
        // here rather than becoming a pair.
        let profile_fingerprint = profile.fingerprint()?;
        let Some(target) = &profile.mode.target else {
            return Err(
                "checkout-target-lease: the profile allows no persistent target, \
                 so there is no pair to lease"
                    .into(),
            );
        };
        if profile.mode.kind != "cached" || !safe_id(submitter) || !safe_id(repository) {
            return Err(format!(
                "checkout-target-lease: mode {:?} submitter {submitter:?} repository {repository:?}",
                profile.mode.kind
            ));
        }
        let mut key = b"farmd/checkout-target-pair/v1\0".to_vec();
        for field in [submitter, repository, &profile_fingerprint] {
            key.extend((field.len() as u64).to_be_bytes());
            key.extend(field.as_bytes());
        }
        Ok(Self {
            submitter: submitter.into(),
            repository: repository.into(),
            profile_fingerprint,
            marker_mode: if profile.mode.kache.is_some() {
                "kache".into()
            } else {
                "plain".into()
            },
            target_mount: target.mount.clone(),
            max_bytes: target.max_bytes,
            key_sha256: sha256_hex(&key),
        })
    }
    /// Logical identity of one slot under this key.
    pub fn pair_id(&self, slot: u64) -> String {
        // Truncated for a readable ledger row; the journal carries
        // the full key and a lease checks it, so a slot directory
        // can't be borrowed by another identity that shares a prefix.
        format!("pair-{}-{slot}", &self.key_sha256[..32])
    }
}

/// One job's ask. The bundle is a path the caller already verified
/// against the job's declared hash — this module proves commit, tree,
/// and cleanliness, which is a different question from whether the
/// bytes were the submitted ones.
pub struct LeaseRequest {
    /// Verified git bundle holding `commit`.
    pub bundle: PathBuf,
    /// Exact commit the job declared.
    pub commit: String,
    /// Exact tree the job declared.
    pub tree: String,
    /// Job identity, for the lease id and journal.
    pub job_id: String,
    /// Attempt generation, unique per job.
    pub generation: u64,
    /// Worker identity that will own the pair for the job.
    pub worker: String,
    /// Pairs this identity may hold, 1..=[`MAX_PAIRS`].
    pub max_pairs: u64,
    /// Whether kache actually answered. A wrapped target whose store
    /// is down gets no lease, because building plain over wrapped
    /// fingerprints is the stale answer cargo can't detect.
    pub kache_running: bool,
    /// Setup bound every git call and walk answers to.
    pub deadline: Instant,
}

/// Setup phases, measured as far as they got. Zero means the phase
/// didn't run — a rerun fetches and checks out nothing, which is the
/// point rather than a missing measurement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaseSetup {
    /// Cold clone.
    pub clone_ms: u64,
    /// Fetching the bundle's commit into a retained checkout.
    pub fetch_ms: u64,
    /// The checkout delta itself.
    pub checkout_ms: u64,
    /// Every exact-commit verification setup made.
    pub verify_ms: u64,
}

/// What releasing a pair measured and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRelease {
    /// Pair that went back to idle.
    pub pair_id: String,
    /// Allocated target bytes, hardlinks counted once, after any discard.
    pub target_bytes: u64,
    /// Allocated checkout bytes, `.git` included.
    pub checkout_bytes: u64,
    /// The target passed its ceiling and was discarded whole. Cargo
    /// targets don't trim safely artifact by artifact, so the pair
    /// keeps its checkout and starts the next target empty.
    pub target_discarded: bool,
}

/// A reserve pair reflinked from an idle donor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reserve {
    /// New pair, idle and ready to lease.
    pub pair_id: String,
    /// Idle pair it was reflinked from, unchanged.
    pub source_pair: String,
    /// Commit both pairs held at the snapshot.
    pub commit: String,
    /// Reflink time for checkout and target together.
    pub reflink_ms: u64,
}

/// One pair as its journal describes it, for admission arithmetic.
/// Bytes are what release measured, so a leased pair's row is its
/// last idle measurement rather than a live walk under a running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairStatus {
    /// Logical pair identity.
    pub pair_id: String,
    /// `idle` or `leased`; a corrupt journal refuses the inventory.
    pub state: String,
    /// Commit the checkout was last proved at, or the leased want.
    pub commit: String,
    /// How the next lease would materialise it.
    pub materialisation: String,
    /// Allocated target bytes at last release.
    pub target_bytes: u64,
    /// Allocated checkout bytes at last release.
    pub checkout_bytes: u64,
    /// Last release, milliseconds since the epoch (0 if never).
    pub released_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    pair_id: String,
    key_sha256: String,
    submitter: String,
    repository: String,
    profile_fingerprint: String,
    marker_mode: String,
    target_mount: String,
    max_bytes: u64,
    state: String,
    materialisation: String,
    commit: String,
    tree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_pair: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lease_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_owner: Option<String>,
    released_ms: u64,
    target_bytes: u64,
    checkout_bytes: u64,
}

enum Slot {
    Absent,
    Journal(Box<Journal>),
    Corrupt(String),
}

/// A failure the lease recovered from by quarantining one pair,
/// against one the caller has to hear about. Broken custody in one
/// slot shouldn't fail a job another slot can serve, but the note
/// rides the lease so the recovery isn't silent.
enum Miss {
    Recovered(String),
    Fatal(String),
}

fn elapsed_ms(at: Instant) -> u64 {
    u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn check_deadline(deadline: Instant, what: &str) -> Result<(), String> {
    if Instant::now() >= deadline {
        Err(format!("setup-timeout: {what} past setup bound"))
    } else {
        Ok(())
    }
}

fn is_dir_not_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Prove a checkout at an exact commit: HEAD, tree, and cleanliness
/// with ignored files counted as dirt.
///
/// The fresh-clone verification in `worker` doesn't need the ignored
/// clause, since a clone has had no chance to accumulate anything.
/// A retained checkout has. Its `.gitignore` is submitter content, so
/// plain `--porcelain` would let an ignored tree ride from one job to
/// the next inside what the receipt calls proved.
fn verify_checkout(
    checkout: &Path,
    commit: &str,
    tree: &str,
    deadline: Instant,
) -> Result<(), String> {
    let c = checkout.to_string_lossy().into_owned();
    let head = worker::git(&["-C", &c, "rev-parse", "HEAD"], deadline)?;
    let proved_tree = worker::git(&["-C", &c, "rev-parse", "HEAD^{tree}"], deadline)?;
    let dirty = worker::git(
        &["-C", &c, "status", "--porcelain", "--ignored=matching"],
        deadline,
    )?;
    if head != commit || proved_tree != tree || !dirty.is_empty() {
        return Err(format!(
            "checkout-verification: HEAD {head} want {commit}, tree {proved_tree} want {tree}, dirty {:?}",
            truncate_str(&dirty, 500)
        ));
    }
    Ok(())
}

/// Delete a tree this module owns, never following a symlink. Only
/// staging this process just created and a target over its ceiling
/// go through here; anything a crash left behind is quarantined,
/// because an old journal isn't proof of what a tree holds now.
fn delete_tree(root: &Path) -> Result<(), String> {
    let meta =
        std::fs::symlink_metadata(root).map_err(|e| format!("delete {}: {e}", root.display()))?;
    if !meta.is_dir() {
        return std::fs::remove_file(root).map_err(|e| format!("delete {}: {e}", root.display()));
    }
    // A job may have left directories read-only; the pair is ours to
    // discard whole, so deletion widens what it walks.
    let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
    for child in std::fs::read_dir(root).map_err(|e| format!("delete {}: {e}", root.display()))? {
        delete_tree(&child.map_err(|e| e.to_string())?.path())?;
    }
    std::fs::remove_dir(root).map_err(|e| format!("delete {}: {e}", root.display()))
}

/// Allocated bytes under a root, hardlinked allocation once. Reflinked
/// extents still count in full for each pair, which is conservative
/// for a ceiling and honest about what admission can't know without
/// asking the filesystem which blocks pairs share.
fn tree_bytes(root: &Path, deadline: Instant) -> Result<u64, String> {
    let mut total: u64 = 0;
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut entries: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for child in
            std::fs::read_dir(&dir).map_err(|e| format!("measure {}: {e}", dir.display()))?
        {
            let path = child.map_err(|e| e.to_string())?.path();
            entries += 1;
            if entries > WALK_CAP {
                return Err(format!(
                    "checkout-target-lease: {} holds more than {WALK_CAP} entries",
                    root.display()
                ));
            }
            if entries % 1024 == 0 {
                check_deadline(deadline, "measuring a pair")?;
            }
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("measure {}: {e}", path.display()))?;
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && seen.insert((meta.dev(), meta.ino())) {
                total = total
                    .checked_add(meta.blocks().saturating_mul(512))
                    .ok_or("checkout-target-lease: pair bytes overflow")?;
            }
        }
    }
    Ok(total)
}

fn set_times(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("reflink: {} holds a NUL", path.display()))?;
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(format!(
            "reflink: times for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn clone_file(source: &Path, dest: &Path) -> Result<(), String> {
    let from = std::fs::File::open(source)
        .map_err(|e| format!("reflink: {} can't be read: {e}", source.display()))?;
    let to = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| format!("reflink: {} can't be created: {e}", dest.display()))?;
    if unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) } != 0 {
        let e = std::io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::EOPNOTSUPP | libc::EXDEV | libc::EINVAL | libc::ENOTTY | libc::ENOSYS) => {
                format!(
                    "reflink-unsupported: {} won't reflink ({e}); a reserve isn't \
                     silently copied, because a copied target spends the disk \
                     admission priced as shared",
                    source.display()
                )
            }
            _ => format!("reflink: {}: {e}", source.display()),
        });
    }
    Ok(())
}

/// Reflink one tree with its mtimes intact, which is the whole point:
/// a copy that restamps files hands cargo a fresh-looking checkout
/// and earns the rejected shape's timings.
///
/// Modes, symlink targets, and hardlinks inside the tree survive.
/// Hardlinks *between* checkout and target deliberately don't, since
/// each tree clones with its own map — a target file hardlinked to a
/// source file would otherwise let the writable mount rewrite the
/// read-only one. Special files refuse by name, unreadable entries
/// refuse rather than vanishing, and extended attributes aren't
/// carried, which the design note names as a wiring proof for
/// identity-mapped profiles rather than assuming away.
fn reflink_tree(source: &Path, dest: &Path, deadline: Instant) -> Result<(), String> {
    fn walk(
        source: &Path,
        dest: &Path,
        deadline: Instant,
        hardlinks: &mut HashMap<(u64, u64), PathBuf>,
        entries: &mut u64,
    ) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(source)
            .map_err(|e| format!("reflink: {} can't be read: {e}", source.display()))?;
        if meta.is_dir() {
            std::fs::create_dir(dest)
                .map_err(|e| format!("reflink: {} can't be created: {e}", dest.display()))?;
            let mut children: Vec<PathBuf> = Vec::new();
            for child in std::fs::read_dir(source)
                .map_err(|e| format!("reflink: {}: {e}", source.display()))?
            {
                children.push(child.map_err(|e| e.to_string())?.path());
            }
            children.sort();
            for child in children {
                *entries += 1;
                if *entries > WALK_CAP {
                    return Err("checkout-target-lease: reflink walk past its cap".into());
                }
                if *entries % 1024 == 0 {
                    check_deadline(deadline, "reflinking a pair")?;
                }
                let name = child.file_name().ok_or("reflink: entry with no name")?;
                walk(&child, &dest.join(name), deadline, hardlinks, entries)?;
            }
            std::fs::set_permissions(dest, std::fs::Permissions::from_mode(meta.mode() & 0o7777))
                .map_err(|e| format!("reflink: {} mode: {e}", dest.display()))?;
            return set_times(dest, &meta);
        }
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(source)
                .map_err(|e| format!("reflink: {}: {e}", source.display()))?;
            std::os::unix::fs::symlink(&target, dest)
                .map_err(|e| format!("reflink: {}: {e}", dest.display()))?;
            return set_times(dest, &meta);
        }
        if !meta.is_file() {
            return Err(format!(
                "reflink: {} is a special file; only directories, regular files \
                 and symlinks can move",
                source.display()
            ));
        }
        match hardlinks.get(&(meta.dev(), meta.ino())) {
            Some(first) => std::fs::hard_link(first, dest)
                .map_err(|e| format!("reflink: {} hardlink: {e}", dest.display()))?,
            None => {
                clone_file(source, dest)?;
                hardlinks.insert((meta.dev(), meta.ino()), dest.to_path_buf());
                // The clone carries the source's mode and times on
                // some filesystems and its own creation times on
                // others, so both are set rather than observed once.
                std::fs::set_permissions(
                    dest,
                    std::fs::Permissions::from_mode(meta.mode() & 0o7777),
                )
                .map_err(|e| format!("reflink: {} mode: {e}", dest.display()))?;
                set_times(dest, &meta)?;
            }
        }
        Ok(())
    }
    walk(source, dest, deadline, &mut HashMap::new(), &mut 0)
}

/// A leased pair. Dropping it without [`Self::finish`] releases the
/// lock and leaves the journal leased on purpose: the next acquire
/// quarantines the pair, because a target a killed job may still
/// have been writing isn't one cargo should trust again.
pub struct CheckoutTargetLease {
    /// Checkout to mount read-only at `/checkout`, proved clean at the
    /// job's exact commit and tree.
    pub checkout: PathBuf,
    /// Target to mount writable at the profile's cache mount.
    pub target: PathBuf,
    /// What the cache receipt records about this pair.
    pub provenance: TargetProvenance,
    /// How long setup took, phase by phase.
    pub setup: LeaseSetup,
    /// Pairs this acquire quarantined on its way to a usable one.
    pub recovered: Vec<String>,
    root: PathBuf,
    journal: Journal,
    _lock: std::fs::File,
}

impl CheckoutTargetLease {
    /// Return the pair to idle, once the caller has proved the job's
    /// container gone. Calling this while a payload may still write
    /// the target is the one misuse the types can't catch, so the
    /// journal stays leased until here and a crash in between costs
    /// the pair rather than the next job's correctness.
    pub fn finish(mut self, deadline: Instant) -> Result<LeaseRelease, String> {
        let store = LeaseStore {
            root: self.root.clone(),
        };
        let pair = store.pair_dir(&self.journal.pair_id);
        // The checkout mounted read-only, so dirt here means custody
        // broke somewhere the job shouldn't have been able to reach.
        // The pair is quarantined and the error is the caller's to
        // record beside the result, not a slow build to shrug at.
        if let Err(e) = verify_checkout(
            &self.checkout,
            &self.journal.commit,
            &self.journal.tree,
            deadline,
        ) {
            let at = store.quarantine(&pair, &self.journal.pair_id)?;
            return Err(format!(
                "checkout-target-lease-dirty: {} came back unproved ({e}); quarantined at {}",
                self.journal.pair_id,
                at.display()
            ));
        }
        let mut target_bytes = tree_bytes(&self.target, deadline)?;
        let checkout_bytes = tree_bytes(&self.checkout, deadline)?;
        let target_discarded = target_bytes > self.journal.max_bytes;
        if target_discarded {
            delete_tree(&self.target)?;
            std::fs::create_dir(&self.target).map_err(|e| e.to_string())?;
            target_bytes = 0;
        }
        self.journal.state = "idle".into();
        // However this lease materialised the pair, the next one
        // reuses it where it sits.
        self.journal.materialisation = "reused-in-place".into();
        self.journal.previous_commit = None;
        self.journal.lease_id = None;
        self.journal.job_id = None;
        self.journal.generation = None;
        self.journal.job_owner = None;
        self.journal.released_ms = now_ms();
        self.journal.target_bytes = target_bytes;
        self.journal.checkout_bytes = checkout_bytes;
        store.write_journal(&pair, &self.journal)?;
        Ok(LeaseRelease {
            pair_id: self.journal.pair_id.clone(),
            target_bytes,
            checkout_bytes,
            target_discarded,
        })
    }
}

/// The lease root on the host's central caching filesystem. Each
/// growing collection has its own subdirectory — `pairs/`, `locks/`,
/// `staging/`, `quarantine/` — so a few hundred pairs don't bury
/// anything and no scan has to tell kinds apart.
pub struct LeaseStore {
    root: PathBuf,
}

impl LeaseStore {
    /// A store at `root`, created mode 700 on first use.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn dirs(&self) -> Result<(), String> {
        secure_state_root(&self.root)?;
        for d in ["pairs", "locks", "staging", "quarantine"] {
            let at = self.root.join(d);
            std::fs::create_dir_all(&at).map_err(|e| format!("mkdir {}: {e}", at.display()))?;
            if !is_dir_not_link(&at) {
                return Err(format!(
                    "checkout-target-lease: {} isn't a directory",
                    at.display()
                ));
            }
        }
        Ok(())
    }
    fn pair_dir(&self, pair_id: &str) -> PathBuf {
        self.root.join("pairs").join(pair_id)
    }
    /// The pair's exclusive lock, or nothing where another job holds
    /// it. The lock file outlives every pair in the slot, since a
    /// lock on a directory that gets quarantined and recreated would
    /// be two locks wearing one name.
    fn try_lock(&self, pair_id: &str) -> Result<Option<std::fs::File>, String> {
        let at = self.root.join("locks").join(format!("{pair_id}.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            // Nothing exec'd from this worker inherits the lock.
            .custom_flags(libc::O_CLOEXEC)
            .open(&at)
            .map_err(|e| format!("lock {}: {e}", at.display()))?;
        // A short grace, because a child forked by another thread
        // holds every descriptor until it execs, close-on-exec
        // included. The tests caught exactly that: a released pair
        // looked leased for the length of a git spawn. A job holds
        // its pair for minutes, so half a second separates a real
        // lease from a fork window without a lock queue.
        let grace = Instant::now() + Duration::from_millis(500);
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Some(file));
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(format!("lock {}: {e}", at.display()));
            }
            if Instant::now() >= grace {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn write_journal(&self, pair: &Path, journal: &Journal) -> Result<(), String> {
        let bytes = serde_json::to_vec(journal).map_err(|e| e.to_string())?;
        atomic_write(&pair.join("journal.json"), &bytes)
    }
    fn read_slot(&self, pair_id: &str, identity: &PairIdentity) -> Slot {
        let pair = self.pair_dir(pair_id);
        if std::fs::symlink_metadata(&pair).is_err() {
            return Slot::Absent;
        }
        let bad = |why: String| Slot::Corrupt(format!("{pair_id}: {why}"));
        if !is_dir_not_link(&pair) {
            return bad("pair isn't a directory (symlinks included)".into());
        }
        let at = pair.join("journal.json");
        let meta = match std::fs::symlink_metadata(&at) {
            Ok(m) if m.is_file() && m.len() <= JOURNAL_CAP => m,
            _ => return bad("journal isn't a small regular file".into()),
        };
        let _ = meta;
        let raw = match std::fs::read(&at) {
            Ok(r) => r,
            Err(e) => return bad(format!("journal can't be read: {e}")),
        };
        let j: Journal = match serde_json::from_slice(&raw) {
            Ok(j) => j,
            Err(e) => return bad(format!("journal hasn't the v1 shape: {e}")),
        };
        let lease_fields = [
            j.lease_id.is_some(),
            j.job_id.is_some(),
            j.generation.is_some(),
            j.job_owner.is_some(),
        ];
        if j.schema != JOURNAL_SCHEMA
            || j.pair_id != pair_id
            || j.key_sha256 != identity.key_sha256
            || j.submitter != identity.submitter
            || j.repository != identity.repository
            || j.profile_fingerprint != identity.profile_fingerprint
            || j.marker_mode != identity.marker_mode
            || j.target_mount != identity.target_mount
            || j.max_bytes != identity.max_bytes
            || !["idle", "leased"].contains(&j.state.as_str())
            || !["cold-clone", "reused-in-place", "reflink-snapshot"]
                .contains(&j.materialisation.as_str())
            || !full_oid(&j.commit)
            || !full_oid(&j.tree)
            || j.previous_commit.as_deref().is_some_and(|c| !full_oid(c))
            || (j.state == "idle" && lease_fields.iter().any(|f| *f))
            || (j.state == "leased" && !lease_fields.iter().all(|f| *f))
            || !is_dir_not_link(&pair.join("checkout"))
            || !is_dir_not_link(&pair.join("target"))
        {
            return bad(
                "journal doesn't describe this pair, or its trees aren't directories".into(),
            );
        }
        Slot::Journal(Box::new(j))
    }
    /// Move a tree aside under a fresh name and say where it went.
    /// Quarantine is for an operator to inspect and evict; nothing
    /// here deletes a tree a crash or a corrupt journal left behind.
    fn quarantine(&self, at: &Path, pair_id: &str) -> Result<PathBuf, String> {
        for n in 0..1000u64 {
            let dest = self
                .root
                .join("quarantine")
                .join(format!("{pair_id}-{}-{n}", now_ms()));
            if std::fs::symlink_metadata(&dest).is_err() {
                std::fs::rename(at, &dest)
                    .map_err(|e| format!("quarantine {}: {e}", at.display()))?;
                return Ok(dest);
            }
        }
        Err(format!(
            "checkout-target-lease: quarantine names for {pair_id} are spent"
        ))
    }
    fn quarantine_note(&self, at: &Path, pair_id: &str, why: &str) -> Result<String, String> {
        let dest = self.quarantine(at, pair_id)?;
        Ok(format!("{why}; quarantined at {}", dest.display()))
    }

    fn lease_id(&self, pair_id: &str, req: &LeaseRequest) -> String {
        let mut seed = b"farmd/checkout-target-lease-id/v1\0".to_vec();
        for field in [pair_id, &req.job_id, &req.generation.to_string()] {
            seed.extend((field.len() as u64).to_be_bytes());
            seed.extend(field.as_bytes());
        }
        format!("lease-{}", &sha256_hex(&seed)[..32])
    }
    fn mark_leased(&self, journal: &mut Journal, req: &LeaseRequest, previous: Option<String>) {
        journal.state = "leased".into();
        journal.previous_commit = previous;
        journal.lease_id = Some(self.lease_id(&journal.pair_id, req));
        journal.job_id = Some(req.job_id.clone());
        journal.generation = Some(req.generation);
        journal.job_owner = Some(req.worker.clone());
        journal.commit = req.commit.clone();
        journal.tree = req.tree.clone();
    }
    fn provenance(&self, j: &Journal, target_state: &str) -> TargetProvenance {
        TargetProvenance {
            id: j.pair_id.clone(),
            origin: "farmd".into(),
            owner_before: "farmd".into(),
            job_owner: j.job_owner.clone().unwrap_or_default(),
            lease_id: j.lease_id.clone().unwrap_or_default(),
            handoff: if j.materialisation == "reflink-snapshot" {
                "reflink-snapshot".into()
            } else {
                "farmd-root".into()
            },
            marker_mode: j.marker_mode.clone(),
            repository: j.repository.clone(),
            checkout: j.materialisation.clone(),
            target_state: target_state.into(),
            commit: j.commit.clone(),
            previous_commit: j.previous_commit.clone(),
        }
    }

    /// Move an idle pair onto the job's commit, or say why it can't.
    ///
    /// The journal is judged against the current tree first, on the
    /// custody slice's terms: an idle record over a dirty or moved
    /// checkout quarantines the pair instead of letting the delta
    /// hide the dirt. A bundle that doesn't hold the commit, or holds
    /// it under another tree than the job declared, is the job's input
    /// being wrong rather than the pair's fault, so those refusals
    /// leave the pair idle exactly as it stood.
    fn lease_idle(
        &self,
        mut journal: Journal,
        req: &LeaseRequest,
        lock: std::fs::File,
        recovered: Vec<String>,
    ) -> Result<CheckoutTargetLease, Miss> {
        let pair = self.pair_dir(&journal.pair_id);
        let checkout = pair.join("checkout");
        let mut setup = LeaseSetup::default();
        let at = Instant::now();
        let proved = verify_checkout(&checkout, &journal.commit, &journal.tree, req.deadline);
        setup.verify_ms += elapsed_ms(at);
        if let Err(e) = proved {
            let note = self
                .quarantine_note(
                    &pair,
                    &journal.pair_id,
                    &format!(
                        "{} was idle in its journal and unproved in its tree ({e})",
                        journal.pair_id
                    ),
                )
                .map_err(Miss::Fatal)?;
            return Err(Miss::Recovered(note));
        }
        let previous = journal.commit.clone();
        let target_state = if journal.target_bytes == 0 {
            "empty"
        } else {
            "retained"
        };
        if previous != req.commit {
            let c = checkout.to_string_lossy().into_owned();
            let bundle = req.bundle.to_string_lossy().into_owned();
            let at = Instant::now();
            let fetched = worker::git(
                &[
                    "-C",
                    &c,
                    "-c",
                    "protocol.file.allow=always",
                    "fetch",
                    "-q",
                    &bundle,
                    &req.commit,
                ],
                req.deadline,
            );
            setup.fetch_ms = elapsed_ms(at);
            fetched.map_err(Miss::Fatal)?;
            // The declared tree is checked before anything moves, so a
            // wrong declaration costs the job its input and not the pair.
            let tree = worker::git(
                &["-C", &c, "rev-parse", &format!("{}^{{tree}}", req.commit)],
                req.deadline,
            )
            .map_err(Miss::Fatal)?;
            if tree != req.tree {
                return Err(Miss::Fatal(format!(
                    "checkout-verification: commit {} has tree {tree}, and the job declared {}",
                    req.commit, req.tree
                )));
            }
            // Leased on disk before the tree moves. A crash from here
            // leaves a journal that says so, which is what stops the
            // next job trusting a half-moved checkout.
            self.mark_leased(&mut journal, req, Some(previous.clone()));
            self.write_journal(&pair, &journal).map_err(Miss::Fatal)?;
            let at = Instant::now();
            // No `-f`, and no `git clean` after it. See the module
            // note: `-f` over a reflinked index rewrites every file,
            // and cleaning would delete dirt the verification exists
            // to catch.
            let moved = worker::git(
                &["-C", &c, "checkout", "--detach", &req.commit],
                req.deadline,
            );
            setup.checkout_ms = elapsed_ms(at);
            if let Err(e) = moved {
                let note = self
                    .quarantine_note(
                        &pair,
                        &journal.pair_id,
                        &format!("{} delta failed ({e})", journal.pair_id),
                    )
                    .map_err(Miss::Fatal)?;
                return Err(Miss::Fatal(format!("checkout-target-lease-delta: {note}")));
            }
        } else {
            // A rerun. The checkout already proved at the job's commit,
            // so fetching the bundle again would only prove the bundle.
            if journal.tree != req.tree {
                return Err(Miss::Fatal(format!(
                    "checkout-verification: commit {} has tree {}, and the job declared {}",
                    req.commit, journal.tree, req.tree
                )));
            }
            self.mark_leased(&mut journal, req, Some(previous));
            self.write_journal(&pair, &journal).map_err(Miss::Fatal)?;
        }
        let at = Instant::now();
        let proved = verify_checkout(&checkout, &req.commit, &req.tree, req.deadline);
        setup.verify_ms += elapsed_ms(at);
        if let Err(e) = proved {
            let note = self
                .quarantine_note(
                    &pair,
                    &journal.pair_id,
                    &format!("{} didn't prove after its delta ({e})", journal.pair_id),
                )
                .map_err(Miss::Fatal)?;
            return Err(Miss::Fatal(format!("checkout-target-lease-delta: {note}")));
        }
        Ok(CheckoutTargetLease {
            checkout,
            target: pair.join("target"),
            provenance: self.provenance(&journal, target_state),
            setup,
            recovered,
            root: self.root.clone(),
            journal,
            _lock: lock,
        })
    }

    /// A cold pair in staging, renamed into its slot only once the
    /// checkout proves. The target starts empty beside the clone, so
    /// the first job is a plain build that leaves a warm pair behind
    /// rather than a retained target looking for mtimes it can't have.
    fn lease_cold(
        &self,
        identity: &PairIdentity,
        pair_id: &str,
        req: &LeaseRequest,
        lock: std::fs::File,
        mut recovered: Vec<String>,
    ) -> Result<CheckoutTargetLease, String> {
        let staging = self.root.join("staging").join(pair_id);
        if std::fs::symlink_metadata(&staging).is_ok() {
            recovered.push(self.quarantine_note(
                &staging,
                pair_id,
                &format!("{pair_id} staging a crash left behind"),
            )?);
        }
        std::fs::create_dir(&staging).map_err(|e| e.to_string())?;
        let mut journal = Journal {
            schema: JOURNAL_SCHEMA.into(),
            pair_id: pair_id.into(),
            key_sha256: identity.key_sha256.clone(),
            submitter: identity.submitter.clone(),
            repository: identity.repository.clone(),
            profile_fingerprint: identity.profile_fingerprint.clone(),
            marker_mode: identity.marker_mode.clone(),
            target_mount: identity.target_mount.clone(),
            max_bytes: identity.max_bytes,
            state: "leased".into(),
            materialisation: "cold-clone".into(),
            commit: req.commit.clone(),
            tree: req.tree.clone(),
            previous_commit: None,
            source_pair: None,
            lease_id: None,
            job_id: None,
            generation: None,
            job_owner: None,
            released_ms: 0,
            target_bytes: 0,
            checkout_bytes: 0,
        };
        self.mark_leased(&mut journal, req, None);
        let made = (|| -> Result<LeaseSetup, String> {
            self.write_journal(&staging, &journal)?;
            let checkout = staging.join("checkout");
            let (b, c) = (
                req.bundle.to_string_lossy().into_owned(),
                checkout.to_string_lossy().into_owned(),
            );
            let mut setup = LeaseSetup::default();
            let at = Instant::now();
            let cloned = worker::git(
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "clone",
                    "--no-checkout",
                    &b,
                    &c,
                ],
                req.deadline,
            );
            setup.clone_ms = elapsed_ms(at);
            cloned?;
            let tree = worker::git(
                &["-C", &c, "rev-parse", &format!("{}^{{tree}}", req.commit)],
                req.deadline,
            )?;
            if tree != req.tree {
                return Err(format!(
                    "checkout-verification: commit {} has tree {tree}, and the job declared {}",
                    req.commit, req.tree
                ));
            }
            let at = Instant::now();
            let moved = worker::git(
                &["-C", &c, "checkout", "--detach", &req.commit],
                req.deadline,
            );
            setup.checkout_ms = elapsed_ms(at);
            moved?;
            let at = Instant::now();
            let proved = verify_checkout(&checkout, &req.commit, &req.tree, req.deadline);
            setup.verify_ms = elapsed_ms(at);
            proved?;
            std::fs::create_dir(staging.join("target")).map_err(|e| e.to_string())?;
            Ok(setup)
        })();
        let setup = match made {
            Ok(s) => s,
            Err(e) => {
                // Staging this process just made, under the slot lock,
                // with nothing retained in it. A bad bundle shouldn't
                // accumulate a quarantine entry per attempt.
                let _ = delete_tree(&staging);
                return Err(e);
            }
        };
        let pair = self.pair_dir(pair_id);
        std::fs::rename(&staging, &pair).map_err(|e| format!("publish {pair_id}: {e}"))?;
        Ok(CheckoutTargetLease {
            checkout: pair.join("checkout"),
            target: pair.join("target"),
            provenance: self.provenance(&journal, "empty"),
            setup,
            recovered,
            root: self.root.clone(),
            journal,
            _lock: lock,
        })
    }

    /// Lease one pair for a job: the idle pair already at its commit
    /// where there is one, then the most recently released idle pair,
    /// then a cold pair in a free slot.
    ///
    /// Every slot locked is `lease-unavailable`, which the receipt
    /// already names as a plain-fallback reason — a busy pool costs a
    /// job its warmth, not its run. A crashed or corrupt slot is
    /// quarantined and its slot reused cold, with the note riding the
    /// lease. Commit distance isn't judged beyond exact and recent:
    /// knowing which idle checkout is closest would mean fetching the
    /// bundle into each one to ask, and recent is what a stream of
    /// commits makes true anyway.
    pub fn acquire(
        &self,
        identity: &PairIdentity,
        req: &LeaseRequest,
    ) -> Result<CheckoutTargetLease, String> {
        if !(1..=MAX_PAIRS).contains(&req.max_pairs)
            || !full_oid(&req.commit)
            || !full_oid(&req.tree)
            || !safe_id(&req.job_id)
            || !safe_id(&req.worker)
            || !std::fs::symlink_metadata(&req.bundle).is_ok_and(|m| m.is_file())
        {
            return Err(format!(
                "checkout-target-lease: max_pairs {} commit {:?} tree {:?} job {:?} worker {:?} bundle {}",
                req.max_pairs, req.commit, req.tree, req.job_id, req.worker, req.bundle.display()
            ));
        }
        if req.kache_running != (identity.marker_mode == "kache") {
            return Err(if identity.marker_mode == "kache" {
                "wrapped-target-store-down: the target's marker says kache and the \
                 store isn't answering, so this attempt builds plain in its own work"
                    .into()
            } else {
                "checkout-target-lease: kache answered for a target-only profile, \
                 which no marker here can record honestly"
                    .into()
            });
        }
        self.dirs()?;
        check_deadline(req.deadline, "leasing a pair")?;
        let mut recovered: Vec<String> = Vec::new();
        // Idle candidates in preference order, read without locks and
        // re-read under each one, since a journal another worker is
        // moving describes a moment that may already have passed.
        let mut candidates: Vec<(bool, u64, u64)> = Vec::new();
        for slot in 0..req.max_pairs {
            if let Slot::Journal(j) = self.read_slot(&identity.pair_id(slot), identity) {
                if j.state == "idle" {
                    candidates.push((j.commit != req.commit, u64::MAX - j.released_ms, slot));
                }
            }
        }
        candidates.sort();
        for (_, _, slot) in candidates {
            let pair_id = identity.pair_id(slot);
            let Some(lock) = self.try_lock(&pair_id)? else {
                continue;
            };
            let Slot::Journal(journal) = self.read_slot(&pair_id, identity) else {
                continue;
            };
            if journal.state != "idle" {
                continue;
            }
            match self.lease_idle(*journal, req, lock, recovered.clone()) {
                Ok(lease) => return Ok(lease),
                Err(Miss::Recovered(note)) => recovered.push(note),
                Err(Miss::Fatal(e)) => return Err(e),
            }
        }
        for slot in 0..req.max_pairs {
            let pair_id = identity.pair_id(slot);
            let Some(lock) = self.try_lock(&pair_id)? else {
                continue;
            };
            match self.read_slot(&pair_id, identity) {
                Slot::Absent => return self.lease_cold(identity, &pair_id, req, lock, recovered),
                Slot::Journal(journal) if journal.state == "idle" => {
                    match self.lease_idle(*journal, req, lock, recovered.clone()) {
                        Ok(lease) => return Ok(lease),
                        Err(Miss::Recovered(note)) => {
                            recovered.push(note);
                            if let Some(lock) = self.try_lock(&pair_id)? {
                                return self.lease_cold(identity, &pair_id, req, lock, recovered);
                            }
                        }
                        Err(Miss::Fatal(e)) => return Err(e),
                    }
                }
                Slot::Journal(journal) => {
                    // Leased in its journal and free in its lock: the
                    // worker died, or the container's custody was
                    // never proved gone. Either way the target may
                    // hold half an attempt, so it isn't reused.
                    recovered.push(self.quarantine_note(
                        &self.pair_dir(&pair_id),
                        &pair_id,
                        &format!(
                            "{pair_id} was leased to {:?} generation {:?} and never released",
                            journal.job_id, journal.generation
                        ),
                    )?);
                    return self.lease_cold(identity, &pair_id, req, lock, recovered);
                }
                Slot::Corrupt(why) => {
                    recovered.push(self.quarantine_note(
                        &self.pair_dir(&pair_id),
                        &pair_id,
                        &why,
                    )?);
                    return self.lease_cold(identity, &pair_id, req, lock, recovered);
                }
            }
        }
        Err(format!(
            "lease-unavailable: all {} pairs for {} are leased{}",
            req.max_pairs,
            identity.repository,
            if recovered.is_empty() {
                String::new()
            } else {
                format!(" ({})", recovered.join("; "))
            }
        ))
    }

    /// Reflink an idle pair into a free slot, ready for a concurrent
    /// job. Nothing to do — no free slot, or no idle pair with a
    /// retained target — is `Ok(None)` rather than an error, since
    /// wiring calls this between attempts as housekeeping.
    ///
    /// Both locks are held for the whole copy. That's seconds where
    /// the donor can't be leased, and it's the honest price: the
    /// alternative is copying a target out from under a running job,
    /// or pretending a filesystem snapshot of a live target is a
    /// moment cargo ever saw. The donor proves clean first and isn't
    /// touched, the reserve's journal says `reflink-snapshot` until
    /// its first lease releases it, and a filesystem that won't
    /// reflink refuses by name instead of copying.
    pub fn snapshot_reserve(
        &self,
        identity: &PairIdentity,
        max_pairs: u64,
        deadline: Instant,
    ) -> Result<Option<Reserve>, String> {
        if !(1..=MAX_PAIRS).contains(&max_pairs) {
            return Err(format!("checkout-target-lease: max_pairs {max_pairs}"));
        }
        self.dirs()?;
        let mut free = None;
        for slot in 0..max_pairs {
            let pair_id = identity.pair_id(slot);
            if matches!(self.read_slot(&pair_id, identity), Slot::Absent) {
                if let Some(lock) = self.try_lock(&pair_id)? {
                    if matches!(self.read_slot(&pair_id, identity), Slot::Absent) {
                        free = Some((pair_id, lock));
                        break;
                    }
                }
            }
        }
        let Some((pair_id, _free_lock)) = free else {
            return Ok(None);
        };
        // The most recently released retained pair is the donor a
        // stream of commits would want copied.
        let mut donors: Vec<(u64, u64)> = Vec::new();
        for slot in 0..max_pairs {
            if let Slot::Journal(j) = self.read_slot(&identity.pair_id(slot), identity) {
                if j.state == "idle" && j.target_bytes > 0 {
                    donors.push((u64::MAX - j.released_ms, slot));
                }
            }
        }
        donors.sort();
        for (_, slot) in donors {
            let source_id = identity.pair_id(slot);
            let Some(_donor_lock) = self.try_lock(&source_id)? else {
                continue;
            };
            let Slot::Journal(donor) = self.read_slot(&source_id, identity) else {
                continue;
            };
            if donor.state != "idle" || donor.target_bytes == 0 {
                continue;
            }
            let source = self.pair_dir(&source_id);
            if let Err(e) = verify_checkout(
                &source.join("checkout"),
                &donor.commit,
                &donor.tree,
                deadline,
            ) {
                let note = self.quarantine_note(
                    &source,
                    &source_id,
                    &format!("{source_id} was idle in its journal and unproved in its tree ({e})"),
                )?;
                return Err(format!("checkout-target-lease-dirty: {note}"));
            }
            let staging = self.root.join("staging").join(&pair_id);
            if std::fs::symlink_metadata(&staging).is_ok() {
                self.quarantine_note(
                    &staging,
                    &pair_id,
                    &format!("{pair_id} staging a crash left behind"),
                )?;
            }
            std::fs::create_dir(&staging).map_err(|e| e.to_string())?;
            let at = Instant::now();
            let made = (|| -> Result<Journal, String> {
                reflink_tree(
                    &source.join("checkout"),
                    &staging.join("checkout"),
                    deadline,
                )?;
                reflink_tree(&source.join("target"), &staging.join("target"), deadline)?;
                let journal = Journal {
                    pair_id: pair_id.clone(),
                    materialisation: "reflink-snapshot".into(),
                    source_pair: Some(source_id.clone()),
                    ..(*donor).clone()
                };
                self.write_journal(&staging, &journal)?;
                Ok(journal)
            })();
            let journal = match made {
                Ok(j) => j,
                Err(e) => {
                    let _ = delete_tree(&staging);
                    return Err(e);
                }
            };
            std::fs::rename(&staging, self.pair_dir(&pair_id))
                .map_err(|e| format!("publish {pair_id}: {e}"))?;
            return Ok(Some(Reserve {
                pair_id,
                source_pair: source_id,
                commit: journal.commit,
                reflink_ms: elapsed_ms(at),
            }));
        }
        Ok(None)
    }

    /// Every pair this identity holds, for admission. Resident roots
    /// are what a worker has to count before it promises disk to
    /// attempts, so a corrupt journal refuses the inventory rather
    /// than quietly pricing the pool without it.
    pub fn pairs(
        &self,
        identity: &PairIdentity,
        max_pairs: u64,
    ) -> Result<Vec<PairStatus>, String> {
        if !(1..=MAX_PAIRS).contains(&max_pairs) {
            return Err(format!("checkout-target-lease: max_pairs {max_pairs}"));
        }
        self.dirs()?;
        let mut out = Vec::new();
        for slot in 0..max_pairs {
            match self.read_slot(&identity.pair_id(slot), identity) {
                Slot::Absent => {}
                Slot::Corrupt(why) => return Err(format!("checkout-target-lease: {why}")),
                Slot::Journal(j) => out.push(PairStatus {
                    pair_id: j.pair_id.clone(),
                    state: j.state.clone(),
                    commit: j.commit.clone(),
                    materialisation: j.materialisation.clone(),
                    target_bytes: j.target_bytes,
                    checkout_bytes: j.checkout_bytes,
                    released_ms: j.released_ms,
                }),
            }
        }
        Ok(out)
    }
}
