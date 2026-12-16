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
//! word. What doesn't carry over is the content hash. Hashing a
//! multi-gigabyte target on every lease would spend the saving, and
//! the checkout has a better proof already — git itself, at the exact
//! commit and tree, with ignored files counted as dirt. The target
//! gets the cheaper half of that proof: a fingerprint of every
//! entry's path, kind, mode, mtime, size, and symlink target,
//! measured at release and measured again before the next lease
//! calls the target anything. An operator who emptied a target
//! between attempts therefore costs the pair its warmth, loudly,
//! instead of earning a warm receipt for a cold build. What that
//! fingerprint can't see, it shouldn't be read as claiming: a file
//! rewritten in place with its size and mtime restored looks
//! untouched, and only reading the bytes would tell.
//!
//! The checkout's `.git` is canonicalised to the job's own bundle at
//! every lease, cold pairs included. The manifest keys a bundle by
//! its bytes precisely because refs and history are observable, so a
//! reused checkout still naming the first bundle's branches would
//! answer a validation-shaped job from the pool's history rather
//! than its input. A leased checkout carries a detached HEAD and
//! exactly the bundle's branch and tag refs — no origin, no
//! `FETCH_HEAD`, no reflogs, no other namespaces — and the lease
//! proves that set before handing the pair out. The object store is
//! the stated boundary: it keeps unreachable objects from earlier
//! bundles of the same submitter and repository, so a job may rely
//! on what its refs reach and on nothing about what else is lying
//! around. Pruning that store per lease would spend the saving the
//! pair exists for.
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
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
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
/// Branch and tag refs one bundle may carry into a checkout. A farm
/// bundle names a commit and perhaps its base; thousands of refs is
/// a repository export wearing a job's clothes, and the lease refuses
/// it by name rather than spending setup on it.
const REF_CAP: usize = 4096;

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
    /// Cold materialisation: init plus the bundle fetch.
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
    /// Pairs this snapshot quarantined on its way to a donor it could
    /// prove, so housekeeping doesn't tidy broken custody away
    /// without saying so.
    pub recovered: Vec<String>,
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
    /// Fingerprint of the target's entries as release (or the cold
    /// start, or the donor) measured them. The next lease measures
    /// the tree again and quarantines on any difference, which is
    /// what keeps `target_state` a statement about the current tree.
    target_fingerprint: String,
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

/// Evidence a proof gathered, judged only while its bound stands.
///
/// Nothing that gathers it returns inside the bound by construction:
/// a file read doesn't know about the bound at all, and `worker::git`
/// takes a child that has exited over a deadline that has passed,
/// then joins its pipe readers without one. An answer that arrives
/// late therefore reads exactly like an answer that arrived in time,
/// and so does a failure. Evidence past the bound says nothing about
/// custody, so the bound decides first and the evidence speaks only
/// where it's still standing. A timeout the gathering itself named
/// keeps its own detail, which names the command that ran long.
fn evidence_in_time<T>(
    deadline: Instant,
    what: &str,
    evidence: Result<T, String>,
) -> Result<T, String> {
    if matches!(&evidence, Err(e) if e.starts_with("setup-timeout")) {
        return evidence;
    }
    check_deadline(deadline, what)?;
    evidence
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
    // Detached, and detached at this commit. A HEAD naming a branch
    // that happens to stand here would let the fetch refuse its own
    // checked-out branch, and no lease here ever leaves one.
    let head_file = std::fs::read_to_string(checkout.join(".git/HEAD"));
    // The read carries no bound of its own, so the deadline speaks
    // before either answer does: a HEAD that stalls past the bound and
    // then mismatches, or fails to read at all, is a spent bound
    // rather than broken custody.
    check_deadline(deadline, "verifying a checkout")?;
    let head_file =
        head_file.map_err(|e| format!("checkout-verification: HEAD can't be read: {e}"))?;
    if head_file.trim() != commit {
        return Err(format!(
            "checkout-verification: HEAD {:?} isn't detached at {commit}",
            head_file.trim()
        ));
    }
    let c = checkout.to_string_lossy().into_owned();
    let (head, proved_tree, dirty) = evidence_in_time(
        deadline,
        "verifying a checkout",
        (|| {
            let head = worker::git(&["-C", &c, "rev-parse", "HEAD"], deadline)?;
            let proved_tree = worker::git(&["-C", &c, "rev-parse", "HEAD^{tree}"], deadline)?;
            let dirty = worker::git(
                &["-C", &c, "status", "--porcelain", "--ignored=matching"],
                deadline,
            )?;
            Ok((head, proved_tree, dirty))
        })(),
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

/// One target as it currently stands: allocated bytes for the ceiling
/// and admission, entries for the empty/retained call, and a
/// fingerprint the journal can be judged against.
struct TargetMeasure {
    bytes: u64,
    entries: u64,
    fingerprint: String,
}

/// Measure a target's shape without reading its bytes.
///
/// Every entry contributes its relative path, kind, mode, and mtime,
/// plus a regular file's size and a symlink's destination; the root
/// contributes its own mode and mtime, so emptying the directory
/// shows even where nothing else would. Allocated blocks are
/// deliberately not part of the identity, since a filesystem can
/// compress or defragment a tree nobody touched, and inodes aren't
/// either, since a reflink reserve has to prove as the donor it was
/// copied from. Special files refuse by name, on the reflink's
/// terms, rather than vanishing from the fingerprint.
fn measure_target(root: &Path, deadline: Instant) -> Result<TargetMeasure, String> {
    let root_meta =
        std::fs::symlink_metadata(root).map_err(|e| format!("measure {}: {e}", root.display()))?;
    if !root_meta.is_dir() {
        return Err(format!(
            "checkout-target-lease: {} isn't a directory",
            root.display()
        ));
    }
    let mtime_ns = |m: &std::fs::Metadata| m.mtime() * 1_000_000_000 + m.mtime_nsec();
    struct Entry {
        rel: Vec<u8>,
        kind: u8,
        mode: u32,
        mtime_ns: i64,
        /// A file's size in big-endian bytes, or a symlink's destination.
        extra: Vec<u8>,
    }
    let mut found: Vec<Entry> = Vec::new();
    let mut bytes: u64 = 0;
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut stack = vec![(root.to_path_buf(), Vec::<u8>::new())];
    while let Some((dir, rel)) = stack.pop() {
        for child in
            std::fs::read_dir(&dir).map_err(|e| format!("measure {}: {e}", dir.display()))?
        {
            let path = child.map_err(|e| e.to_string())?.path();
            if found.len() as u64 >= WALK_CAP {
                return Err(format!(
                    "checkout-target-lease: {} holds more than {WALK_CAP} entries",
                    root.display()
                ));
            }
            if found.len() % 1024 == 0 {
                check_deadline(deadline, "measuring a target")?;
            }
            let name = path
                .file_name()
                .ok_or("checkout-target-lease: target entry with no name")?
                .as_bytes();
            let child_rel = if rel.is_empty() {
                name.to_vec()
            } else {
                [rel.as_slice(), b"/", name].concat()
            };
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("measure {}: {e}", path.display()))?;
            let (kind, extra) = if meta.is_dir() {
                stack.push((path.clone(), child_rel.clone()));
                (b'd', Vec::new())
            } else if meta.is_file() {
                if seen.insert((meta.dev(), meta.ino())) {
                    bytes = bytes
                        .checked_add(meta.blocks().saturating_mul(512))
                        .ok_or("checkout-target-lease: pair bytes overflow")?;
                }
                (b'f', meta.len().to_be_bytes().to_vec())
            } else if meta.file_type().is_symlink() {
                let dest = std::fs::read_link(&path)
                    .map_err(|e| format!("measure {}: {e}", path.display()))?;
                (b'l', dest.as_os_str().as_bytes().to_vec())
            } else {
                return Err(format!(
                    "checkout-target-lease: {} is a special file; only directories, \
                     regular files and symlinks can be proved",
                    path.display()
                ));
            };
            found.push(Entry {
                rel: child_rel,
                kind,
                mode: meta.mode() & 0o7777,
                mtime_ns: mtime_ns(&meta),
                extra,
            });
        }
    }
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    let mut digest = Sha256::new();
    digest.update(b"farmd/checkout-target-fingerprint/v1\0");
    digest.update((root_meta.mode() & 0o7777).to_be_bytes());
    digest.update(mtime_ns(&root_meta).to_be_bytes());
    for entry in &found {
        digest.update((entry.rel.len() as u64).to_be_bytes());
        digest.update(&entry.rel);
        digest.update([entry.kind]);
        digest.update(entry.mode.to_be_bytes());
        digest.update(entry.mtime_ns.to_be_bytes());
        digest.update((entry.extra.len() as u64).to_be_bytes());
        digest.update(&entry.extra);
    }
    Ok(TargetMeasure {
        bytes,
        entries: found.len() as u64,
        fingerprint: digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    })
}

/// The branch and tag refs a bundle carries, as the bundle itself
/// advertises them.
///
/// Only `refs/heads/*` and `refs/tags/*` come across, which is what a
/// clone would have brought: replace refs, notes, and another
/// repository's remotes stay out however the bundle was made, and
/// `HEAD` is the job's declared commit rather than the bundle's
/// opinion about it. Ref names are submitter content, so the shape
/// is judged here even though git will judge it again at the fetch.
fn bundle_refs(bundle: &Path, deadline: Instant) -> Result<BTreeMap<String, String>, String> {
    let raw = worker::git(
        &["bundle", "list-heads", &bundle.to_string_lossy()],
        deadline,
    )?;
    // The git helper caps output at a megabyte; a list near the cap
    // may be a longer one cut short, and a cut ref set must not pass
    // as canonical.
    if raw.len() >= (1 << 20) - 4096 {
        return Err("checkout-target-lease: the bundle's ref list is too large to prove".into());
    }
    let mut refs = BTreeMap::new();
    for line in raw.lines() {
        let Some((oid, name)) = line.split_once(' ') else {
            return Err(format!(
                "checkout-target-lease: the bundle advertises {line:?}, which isn't a ref"
            ));
        };
        if !(name.starts_with("refs/heads/") || name.starts_with("refs/tags/")) {
            continue;
        }
        let bad = !full_oid(oid)
            || name.len() > 512
            || name.contains("..")
            || name.contains("//")
            || name.ends_with('/')
            || name.ends_with(".lock")
            || name
                .split('/')
                .any(|c| c.starts_with('.') || c.ends_with(".lock"))
            || name
                .chars()
                .any(|c| c.is_control() || " ~^:?*[\\".contains(c));
        if bad || refs.insert(name.to_string(), oid.to_string()).is_some() {
            return Err(format!(
                "checkout-target-lease: the bundle advertises {name:?} at {oid:?}, \
                 which isn't a ref a checkout can carry once"
            ));
        }
        if refs.len() > REF_CAP {
            return Err(format!(
                "checkout-target-lease: the bundle carries more than {REF_CAP} \
                 branch and tag refs"
            ));
        }
    }
    Ok(refs)
}

/// Every ref a checkout currently carries, symbolic ones named as
/// such so they can't pass as the direct refs a bundle advertises.
fn current_refs(checkout: &Path, deadline: Instant) -> Result<BTreeMap<String, String>, String> {
    let c = checkout.to_string_lossy().into_owned();
    let raw = worker::git(
        &[
            "-C",
            &c,
            "for-each-ref",
            "--format=%(refname) %(objectname) %(symref)",
        ],
        deadline,
    )?;
    let mut refs = BTreeMap::new();
    for line in raw.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[..] {
            [name, oid] => {
                refs.insert(name.to_string(), oid.to_string());
            }
            [name, _, symref] => {
                refs.insert(name.to_string(), format!("ref: {symref}"));
            }
            _ => {
                return Err(format!(
                    "checkout-target-lease: for-each-ref answered {line:?}"
                ))
            }
        }
    }
    Ok(refs)
}

/// Fetch the job's commit and exactly its bundle's refs into a
/// checkout, whatever refs the pair carried before.
///
/// The old ref store goes first, loose and packed together, because
/// pruning one refspec at a time leaves the namespaces nobody named
/// — an origin, notes, a stash — still answering for the pool's
/// history. Deleting farmd's own `.git/refs` under the slot lock is
/// the smaller claim: objects all stay, the detached HEAD still
/// names its commit, and a fetch that then fails leaves an idle pair
/// with no refs, which the next lease canonicalises like any other.
fn fetch_bundle(
    checkout: &Path,
    bundle: &Path,
    commit: &str,
    deadline: Instant,
) -> Result<(), String> {
    let git_dir = checkout.join(".git");
    if !is_dir_not_link(&git_dir) {
        return Err(format!(
            "checkout-target-lease: {} isn't a git directory",
            git_dir.display()
        ));
    }
    for name in ["refs", "packed-refs"] {
        let at = git_dir.join(name);
        if std::fs::symlink_metadata(&at).is_ok() {
            delete_tree(&at)?;
        }
    }
    for name in ["heads", "tags"] {
        std::fs::create_dir_all(git_dir.join("refs").join(name)).map_err(|e| e.to_string())?;
    }
    let (c, b) = (
        checkout.to_string_lossy().into_owned(),
        bundle.to_string_lossy().into_owned(),
    );
    worker::git(
        &[
            "-C",
            &c,
            "-c",
            "protocol.file.allow=always",
            "fetch",
            "-q",
            "--no-tags",
            &b,
            "+refs/heads/*:refs/heads/*",
            "+refs/tags/*:refs/tags/*",
            commit,
        ],
        deadline,
    )?;
    Ok(())
}

/// Take the pool's history out of a checkout's `.git`: no fetch or
/// merge leftovers, no reflogs, no remote or branch configuration.
///
/// A cold pair is initialised rather than cloned, so it never earns
/// an origin in the first place; this scrub is what makes that a
/// property of every lease instead of a property of how the pair
/// happened to be made, reflogs a checkout delta wrote included.
fn scrub_git(checkout: &Path, deadline: Instant) -> Result<(), String> {
    let git_dir = checkout.join(".git");
    if !is_dir_not_link(&git_dir) {
        return Err(format!(
            "checkout-target-lease: {} isn't a git directory",
            git_dir.display()
        ));
    }
    for name in [
        "FETCH_HEAD",
        "ORIG_HEAD",
        "MERGE_HEAD",
        "MERGE_MSG",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "logs",
    ] {
        let at = git_dir.join(name);
        if std::fs::symlink_metadata(&at).is_ok() {
            delete_tree(&at)?;
        }
    }
    let c = checkout.to_string_lossy().into_owned();
    let keys = worker::git(
        &["-C", &c, "config", "--local", "--name-only", "--list"],
        deadline,
    )?;
    let mut done: HashSet<&str> = HashSet::new();
    for key in keys.lines() {
        if (key.starts_with("remote.") || key.starts_with("branch.")) && done.insert(key) {
            worker::git(
                &["-C", &c, "config", "--local", "--unset-all", key],
                deadline,
            )?;
        }
    }
    worker::git(
        &[
            "-C",
            &c,
            "config",
            "--local",
            "core.logAllRefUpdates",
            "false",
        ],
        deadline,
    )?;
    Ok(())
}

/// Prove a leased checkout names only its job's input: a detached
/// HEAD at the declared commit, and the bundle's branch and tag refs
/// with nothing beside them.
fn verify_refs(
    checkout: &Path,
    commit: &str,
    wanted: &BTreeMap<String, String>,
    deadline: Instant,
) -> Result<(), String> {
    let (head, current) = evidence_in_time(
        deadline,
        "verifying a checkout's refs",
        (|| {
            let head = std::fs::read_to_string(checkout.join(".git/HEAD"))
                .map_err(|e| format!("checkout-verification: HEAD can't be read: {e}"))?;
            let current = current_refs(checkout, deadline)?;
            Ok((head, current))
        })(),
    )?;
    if head.trim() != commit || &current != wanted {
        return Err(format!(
            "checkout-verification: HEAD {:?} want detached {commit}, refs {:?} want the bundle's {:?}",
            head.trim(),
            current.keys().collect::<Vec<_>>(),
            wanted.keys().collect::<Vec<_>>()
        ));
    }
    Ok(())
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
        // record beside the result, not a slow build to shrug at. A
        // timeout isn't dirt, on `custody_miss`'s terms: the error
        // names the timeout, the journal stays leased, and the next
        // acquire disposes of the pair through the crash path instead
        // of trusting a checkout nobody proved.
        if let Err(e) = verify_checkout(
            &self.checkout,
            &self.journal.commit,
            &self.journal.tree,
            deadline,
        ) {
            if e.starts_with("setup-timeout") {
                return Err(e);
            }
            let at = store.quarantine(&pair, &self.journal.pair_id)?;
            return Err(format!(
                "checkout-target-lease-dirty: {} came back unproved ({e}); quarantined at {}",
                self.journal.pair_id,
                at.display()
            ));
        }
        let mut measured = measure_target(&self.target, deadline)?;
        let checkout_bytes = tree_bytes(&self.checkout, deadline)?;
        let target_discarded = measured.bytes > self.journal.max_bytes;
        if target_discarded {
            delete_tree(&self.target)?;
            std::fs::create_dir(&self.target).map_err(|e| e.to_string())?;
            // The fingerprint names the empty directory that actually
            // stands there, so anything repopulating it between
            // attempts is a mismatch rather than a free warm target.
            measured = measure_target(&self.target, deadline)?;
        }
        let target_bytes = measured.bytes;
        self.journal.state = "idle".into();
        // However this lease materialised the pair, the next one
        // reuses it where it sits.
        self.journal.materialisation = "reused-in-place".into();
        self.journal.previous_commit = None;
        // The reserve has diverged under a job of its own now; the
        // donor belongs to the lease that snapshot it, not to every
        // journal the pair writes afterwards.
        self.journal.source_pair = None;
        self.journal.lease_id = None;
        self.journal.job_id = None;
        self.journal.generation = None;
        self.journal.job_owner = None;
        self.journal.released_ms = now_ms();
        self.journal.target_bytes = target_bytes;
        self.journal.target_fingerprint = measured.fingerprint;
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
    fn try_lock(&self, pair_id: &str, deadline: Instant) -> Result<Option<std::fs::File>, String> {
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
        // lease from a fork window without a lock queue. The setup
        // deadline caps the grace, since a busy pool shouldn't spend
        // longer saying so than the attempt had for all of setup.
        let grace = (Instant::now() + Duration::from_millis(500)).min(deadline);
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
            || !sha256_id(&j.target_fingerprint)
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

    /// One pair's custody failure, classified in one place so every
    /// proof in `lease_idle` judges it the same way.
    ///
    /// Broken custody quarantines the pair and lets the caller keep
    /// looking. A setup timeout doesn't, because it says nothing
    /// about the pair: bounds exist because hosts run hot, and a tight
    /// one that a loaded `git status` misses shouldn't cost the pool a
    /// healthy pair or park a multi-gigabyte tree in quarantine for an
    /// operator. Repeated tight attempts used to drain the pool one
    /// pair at a time that way, each one loudly, none of them broken.
    /// The caller hears the timeout instead, which is also the honest
    /// name for a scan whose bound is already spent.
    ///
    /// The journal is what keeps that safe in both positions. Before
    /// the delta it still says `idle`, so the next attempt re-proves
    /// the pair from scratch and can reuse it. After `mark_leased` it
    /// says `leased` with the lock free, and the next acquire
    /// quarantines the pair through the crash path rather than
    /// trusting a checkout a killed delta may have half-moved.
    fn custody_miss(&self, pair: &Path, pair_id: &str, cause: String, why: &str) -> Miss {
        if cause.starts_with("setup-timeout") {
            return Miss::Fatal(cause);
        }
        match self.quarantine_note(pair, pair_id, why) {
            Ok(note) => Miss::Recovered(note),
            Err(e) => Miss::Fatal(e),
        }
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
    /// The journal is judged against both current trees first, on the
    /// custody slice's terms: an idle record over a dirty or moved
    /// checkout, or over a target whose fingerprint isn't the one
    /// release measured, quarantines the pair instead of letting the
    /// delta hide the dirt or the receipt call an emptied target warm.
    /// `target_state` comes from that fresh measurement and from
    /// nowhere else. A bundle that doesn't hold the commit, or holds
    /// it under another tree than the job declared, is the job's input
    /// being wrong rather than the pair's fault, so those refusals
    /// leave the pair idle — its refs may already name that bundle,
    /// which is safe only because no lease ever trusts the refs it
    /// finds: every lease canonicalises them to its own bundle and
    /// proves the set before handing the pair out.
    ///
    /// A delta or a final proof that fails is broken custody in this
    /// slot, not a failed job. The pair quarantines and the caller
    /// keeps looking, with the note riding whatever lease recovers. A
    /// setup timeout is none of that, at any of these proofs, and
    /// `custody_miss` says why.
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
            let why = format!(
                "{} was idle in its journal and unproved in its tree ({e})",
                journal.pair_id
            );
            return Err(self.custody_miss(&pair, &journal.pair_id, e, &why));
        }
        // The target, measured now rather than remembered. The walk
        // isn't free, but `git status` above already rehashed the
        // checkout in this same call, so this isn't a new order of
        // cost — and it's the only thing standing between an operator
        // reclaiming build output and a warm receipt for a cold build.
        let at = Instant::now();
        let measured = measure_target(&pair.join("target"), req.deadline);
        setup.verify_ms += elapsed_ms(at);
        let measured = match measured {
            Ok(m) if m.fingerprint == journal.target_fingerprint => m,
            Ok(m) => {
                let note = self
                    .quarantine_note(
                        &pair,
                        &journal.pair_id,
                        &format!(
                            "{} was idle in its journal and unproved in its target \
                             (release measured {} bytes at {}, the tree now holds {} \
                             entries and {} bytes at {}); a target emptied or \
                             repopulated between attempts isn't one cargo should trust",
                            journal.pair_id,
                            journal.target_bytes,
                            &journal.target_fingerprint[..12],
                            m.entries,
                            m.bytes,
                            &m.fingerprint[..12]
                        ),
                    )
                    .map_err(Miss::Fatal)?;
                return Err(Miss::Recovered(note));
            }
            Err(e) => {
                let why = format!("{} target couldn't be measured ({e})", journal.pair_id);
                return Err(self.custody_miss(&pair, &journal.pair_id, e, &why));
            }
        };
        let previous = journal.commit.clone();
        let target_state = if measured.entries == 0 {
            "empty"
        } else {
            "retained"
        };
        journal.target_bytes = measured.bytes;
        let wanted = bundle_refs(&req.bundle, req.deadline).map_err(Miss::Fatal)?;
        if previous != req.commit {
            let c = checkout.to_string_lossy().into_owned();
            let at = Instant::now();
            let fetched = fetch_bundle(&checkout, &req.bundle, &req.commit, req.deadline);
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
                let why = format!(
                    "checkout-target-lease-delta: {} delta failed ({e})",
                    journal.pair_id
                );
                return Err(self.custody_miss(&pair, &journal.pair_id, e, &why));
            }
        } else {
            // A rerun of the commit, which isn't necessarily a rerun of
            // the bundle: the same commit can arrive with a moved base
            // branch or a new tag, and the manifest keys those as
            // different inputs. The checkout already proved at the
            // job's commit, so an identical ref set fetches nothing,
            // while any difference — a corrupt ref store included —
            // fetches this bundle's refs before the pair goes out.
            if journal.tree != req.tree {
                return Err(Miss::Fatal(format!(
                    "checkout-verification: commit {} has tree {}, and the job declared {}",
                    req.commit, journal.tree, req.tree
                )));
            }
            if current_refs(&checkout, req.deadline).ok().as_ref() != Some(&wanted) {
                let at = Instant::now();
                let fetched = fetch_bundle(&checkout, &req.bundle, &req.commit, req.deadline);
                setup.fetch_ms = elapsed_ms(at);
                fetched.map_err(Miss::Fatal)?;
            }
            self.mark_leased(&mut journal, req, Some(previous));
            self.write_journal(&pair, &journal).map_err(Miss::Fatal)?;
        }
        let at = Instant::now();
        let proved = scrub_git(&checkout, req.deadline)
            .and_then(|()| verify_checkout(&checkout, &req.commit, &req.tree, req.deadline))
            .and_then(|()| verify_refs(&checkout, &req.commit, &wanted, req.deadline));
        setup.verify_ms += elapsed_ms(at);
        if let Err(e) = proved {
            let why = format!(
                "checkout-target-lease-delta: {} didn't prove after its delta ({e})",
                journal.pair_id
            );
            return Err(self.custody_miss(&pair, &journal.pair_id, e, &why));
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
    /// checkout proves. The target starts empty beside it, so the
    /// first job is a plain build that leaves a warm pair behind
    /// rather than a retained target looking for mtimes it can't have.
    ///
    /// The checkout is initialised and fetched rather than cloned,
    /// because a clone brings an origin pointing at the bundle's path,
    /// a local branch git picked by guessing at `HEAD`, and remote
    /// refs — a shape no reused pair could be canonicalised to
    /// honestly. Init plus the same fetch every lease makes means cold
    /// and reused checkouts differ in their object stores and in
    /// nothing a job may rely on.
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
            // Set from the empty target below, before the journal is
            // written anywhere.
            target_fingerprint: String::new(),
            checkout_bytes: 0,
        };
        self.mark_leased(&mut journal, req, None);
        let made = (|| -> Result<LeaseSetup, String> {
            std::fs::create_dir(staging.join("target")).map_err(|e| e.to_string())?;
            journal.target_fingerprint =
                measure_target(&staging.join("target"), req.deadline)?.fingerprint;
            self.write_journal(&staging, &journal)?;
            let checkout = staging.join("checkout");
            let c = checkout.to_string_lossy().into_owned();
            let mut setup = LeaseSetup::default();
            let wanted = bundle_refs(&req.bundle, req.deadline)?;
            let at = Instant::now();
            let made = worker::git(&["init", "-q", &c], req.deadline).and_then(|_| {
                // Detached before the fetch, by writing farmd's own
                // HEAD: git refuses to fetch into the branch init
                // guessed at, and the bundle may well carry that name.
                std::fs::write(checkout.join(".git/HEAD"), format!("{}\n", req.commit))
                    .map_err(|e| e.to_string())?;
                fetch_bundle(&checkout, &req.bundle, &req.commit, req.deadline)
            });
            setup.clone_ms = elapsed_ms(at);
            made?;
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
            let proved = scrub_git(&checkout, req.deadline)
                .and_then(|()| verify_checkout(&checkout, &req.commit, &req.tree, req.deadline))
                .and_then(|()| verify_refs(&checkout, &req.commit, &wanted, req.deadline));
            setup.verify_ms = elapsed_ms(at);
            proved?;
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
                "wrapped-target-store-down: the profile fingerprint this pair is \
                 keyed to carries the kache wrapper and the store isn't \
                 answering, so this attempt builds plain in its own work"
                    .into()
            } else {
                "checkout-target-lease: kache answered for a target-only profile, \
                 whose fingerprint records no wrapper"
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
        // A slot found busy stays busy for this scan. Walking the
        // candidates and then every slot again would otherwise pay
        // the lock grace twice per busy pair, and a full pool at
        // MAX_PAIRS would spend well past any setup bound before it
        // said lease-unavailable; the deadline is checked between
        // slots besides, and caps each grace.
        let mut busy: HashSet<u64> = HashSet::new();
        for (_, _, slot) in candidates {
            check_deadline(req.deadline, "leasing a pair")?;
            let pair_id = identity.pair_id(slot);
            let Some(lock) = self.try_lock(&pair_id, req.deadline)? else {
                busy.insert(slot);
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
            if busy.contains(&slot) {
                continue;
            }
            check_deadline(req.deadline, "leasing a pair")?;
            let pair_id = identity.pair_id(slot);
            let Some(lock) = self.try_lock(&pair_id, req.deadline)? else {
                continue;
            };
            match self.read_slot(&pair_id, identity) {
                Slot::Absent => return self.lease_cold(identity, &pair_id, req, lock, recovered),
                Slot::Journal(journal) if journal.state == "idle" => {
                    match self.lease_idle(*journal, req, lock, recovered.clone()) {
                        Ok(lease) => return Ok(lease),
                        Err(Miss::Recovered(note)) => {
                            recovered.push(note);
                            if let Some(lock) = self.try_lock(&pair_id, req.deadline)? {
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
        check_deadline(deadline, "snapshotting a reserve")?;
        let mut recovered: Vec<String> = Vec::new();
        let mut free = None;
        for slot in 0..max_pairs {
            check_deadline(deadline, "snapshotting a reserve")?;
            let pair_id = identity.pair_id(slot);
            if matches!(self.read_slot(&pair_id, identity), Slot::Absent) {
                if let Some(lock) = self.try_lock(&pair_id, deadline)? {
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
            check_deadline(deadline, "snapshotting a reserve")?;
            let source_id = identity.pair_id(slot);
            let Some(_donor_lock) = self.try_lock(&source_id, deadline)? else {
                continue;
            };
            let Slot::Journal(donor) = self.read_slot(&source_id, identity) else {
                continue;
            };
            if donor.state != "idle" || donor.target_bytes == 0 {
                continue;
            }
            let source = self.pair_dir(&source_id);
            // Both trees, on the lease's terms: a donor whose target
            // was emptied between attempts would otherwise reflink an
            // empty reserve wearing a retained journal. A bad donor
            // quarantines and the next one gets its chance, with the
            // note riding the reserve — or the error, where no donor
            // proved at all.
            let proved = verify_checkout(
                &source.join("checkout"),
                &donor.commit,
                &donor.tree,
                deadline,
            )
            .and_then(|()| measure_target(&source.join("target"), deadline))
            .and_then(|m| {
                if m.fingerprint == donor.target_fingerprint && m.entries > 0 {
                    Ok(())
                } else {
                    Err(format!(
                        "target holds {} entries and {} bytes at {}, and release \
                         measured {} bytes at {}",
                        m.entries,
                        m.bytes,
                        &m.fingerprint[..12],
                        donor.target_bytes,
                        &donor.target_fingerprint[..12]
                    ))
                }
            });
            if let Err(e) = proved {
                if e.starts_with("setup-timeout") {
                    return Err(e);
                }
                recovered.push(self.quarantine_note(
                    &source,
                    &source_id,
                    &format!(
                        "checkout-target-lease-dirty: {source_id} was idle in its \
                         journal and unproved in its trees ({e})"
                    ),
                )?);
                continue;
            }
            let staging = self.root.join("staging").join(&pair_id);
            if std::fs::symlink_metadata(&staging).is_ok() {
                recovered.push(self.quarantine_note(
                    &staging,
                    &pair_id,
                    &format!("{pair_id} staging a crash left behind"),
                )?);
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
                // The reserve's journal will carry the donor's
                // fingerprint, so the copy earns it here rather than
                // the first lease discovering a reflink that dropped
                // or restamped something.
                let copied = measure_target(&staging.join("target"), deadline)?;
                if copied.fingerprint != donor.target_fingerprint {
                    return Err(format!(
                        "checkout-target-lease: the reflinked target holds {} \
                         entries at {}, and the donor proved at {}",
                        copied.entries,
                        &copied.fingerprint[..12],
                        &donor.target_fingerprint[..12]
                    ));
                }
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
                recovered,
            }));
        }
        if recovered.is_empty() {
            Ok(None)
        } else {
            Err(recovered.join("; "))
        }
    }

    /// Every pair this identity holds, for admission. Resident roots
    /// are what a worker has to count before it promises disk to
    /// attempts, so a corrupt journal refuses the inventory rather
    /// than quietly pricing the pool without it. Every slot is
    /// scanned, not only the caller's current width: shrinking
    /// `max_pairs` in configuration doesn't free the disk a pair in a
    /// higher slot is holding, and admission that can't see it would
    /// promise that disk twice.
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
        let _ = max_pairs;
        for slot in 0..MAX_PAIRS {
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
