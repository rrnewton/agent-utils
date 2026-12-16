//! Read-only storage lines for `doctor --config` (#3065
//! passive-worker-tiers, slice 1): the tiers the loaded config names,
//! resolved to a filesystem each, plus the worst-case arithmetic
//! stated once. Nothing here creates, walks, or refuses. A missing
//! path is named and its filesystem read from the nearest existing
//! ancestor, said as such; available bytes under the bounded worst
//! case are a named finding, never a doctor failure, because the
//! filesystem may be shared, the cache empty, or the operator's
//! budget deliberately larger than today's free space, and doctor
//! cannot tell. Present-bytes accounting would need a bounded walk
//! of an unbounded tree, so none is attempted: one metadata read
//! and one `statvfs` per configured path. There is no compiler-cache
//! line (farmd has no store in version 1) and no environment line
//! (doctor's environment is not the unit's).
//!
//! These lines print before the governed quota probe, which is the
//! part of doctor that may create an absent `state_dir` mode 700 as
//! the worker would; a `missing` here is the state as found.
//!
//! `storage audit` (#3107 farmd-capped-storage-images, first slice)
//! is the bounded walk the doctor lines deliberately are not. It is
//! a separate command because a governed doctor mounts a probe image
//! under `state_dir`, so doctor as a whole is not a read-only way to
//! size a live farm. The audit creates, mounts, locks, and contacts
//! nothing: present bytes by tier, apparent beside allocated (a
//! sparse `work.ext4` is its declaration in one and its use in the
//! other), and whether each tier's bound is physical, accounting,
//! or absent. Token and identity contents are never opened, the
//! Podman store is never walked, and a walk past its entry cap says
//! `partial` rather than presenting a truncated count as whole. The
//! cap charges enumeration as well as visits — attempts share one
//! budget across the root listing, every attempt listing, and every
//! entry they produce — and a named tier root that's a symlink is
//! followed and named as such, while nothing inside a tier is. What
//! the audit couldn't read stays visible on the line it spoils, so an
//! unreadable attempt is custody-unknown and a broken blob split says
//! `incomplete` rather than looking clean. `--state` understands the
//! reference server only; HTCondor coordinator state isn't priced.

use crate::image_gc::FilesystemUsage;
use crate::worker::WorkerConfig;
use crate::*;
use std::os::unix::fs::MetadataExt;

/// One configured path as found: the words for its line, and the
/// filesystem identity and usage the arithmetic needs, when either
/// could be read.
struct Probe {
    text: String,
    /// The same finding as a closed code, for the dashboard: the
    /// line's words carry paths, and a web surface may not.
    status: &'static str,
    /// `path`, `nearest-existing-ancestor`, or `none`.
    filesystem_source: &'static str,
    dev: Option<u64>,
    usage: Option<FilesystemUsage>,
}

/// A path's presence, `st_dev`, and `statvfs` capacity and available
/// bytes. `usage` is injected so fixture tests price the arithmetic
/// without depending on the host filesystem's free space.
fn probe(path: &Path, usage: &dyn Fn(&Path) -> Result<FilesystemUsage, String>) -> Probe {
    let (status, code, source, read_from, meta) = match std::fs::metadata(path) {
        Ok(m) => (
            if m.is_dir() {
                "present".to_string()
            } else {
                "present (not a directory)".to_string()
            },
            if m.is_dir() {
                "present"
            } else {
                "present-not-a-directory"
            },
            "path",
            path.to_path_buf(),
            m,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let dangling = std::fs::symlink_metadata(path).is_ok();
            let missing = if dangling {
                "missing (dangling symlink)"
            } else {
                "missing"
            };
            let code = if dangling {
                "missing-dangling-symlink"
            } else {
                "missing"
            };
            // The nearest existing ancestor: a mount under the state
            // tree can still split the tiers, and an absent tier
            // would be created on this ancestor's filesystem. An
            // empty ancestor is the current directory a relative
            // path is read against.
            let ancestor = path.ancestors().skip(1).find_map(|a| {
                let a = if a.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    a
                };
                std::fs::metadata(a).ok().map(|m| (a.to_path_buf(), m))
            });
            match ancestor {
                Some((a, m)) => (
                    format!("{missing} (filesystem of nearest existing ancestor {a:?})"),
                    code,
                    "nearest-existing-ancestor",
                    a,
                    m,
                ),
                None => {
                    return Probe {
                        text: format!("{missing}; no existing ancestor, filesystem not read"),
                        status: code,
                        filesystem_source: "none",
                        dev: None,
                        usage: None,
                    }
                }
            }
        }
        Err(e) => {
            return Probe {
                text: format!("unreadable: {e}; filesystem not read"),
                status: "unreadable",
                filesystem_source: "none",
                dev: None,
                usage: None,
            }
        }
    };
    let dev = meta.dev();
    match usage(&read_from) {
        Ok(u) => Probe {
            text: format!(
                "{status} st_dev={dev} capacity_bytes={} available_bytes={}",
                u.capacity_bytes(),
                u.available_bytes()
            ),
            status: code,
            filesystem_source: source,
            dev: Some(dev),
            usage: Some(u),
        },
        Err(e) => Probe {
            text: format!(
                "{status} st_dev={dev} capacity/available unreadable: {}",
                clean_text(&e)
            ),
            status: code,
            filesystem_source: source,
            dev: Some(dev),
            usage: None,
        },
    }
}

/// One worst-case finding as a closed code and numbers, shared by
/// doctor's lines and the dashboard (#3105 farmd-tray-dashboard):
/// the dashboard must not show the bounded sum without the finding
/// doctor would raise beside it, and two derivations would drift.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StorageFinding {
    /// `storage-available-under-worst-case|storage-available-unknown`.
    pub(crate) code: String,
    /// `attempts|bundles|attempts-and-bundles`: the filesystem the
    /// need was priced against. A sum is priced only where one
    /// device was proven.
    pub(crate) filesystem: String,
    /// `null` where the available bytes couldn't be read.
    pub(crate) available_bytes: Option<u64>,
    pub(crate) need_bytes: u64,
}

/// A named finding when `need` bounded bytes do not fit the
/// available bytes read, or when those bytes could not be read.
/// Nothing is owed for a zero need (the bundle cache off).
fn finding(filesystem: &str, probe: &Probe, need: u64) -> Option<StorageFinding> {
    if need == 0 {
        return None;
    }
    let make = |code: &str, available_bytes| StorageFinding {
        code: code.into(),
        filesystem: filesystem.into(),
        available_bytes,
        need_bytes: need,
    };
    match probe.usage {
        Some(u) if u.available_bytes() < need => Some(make(
            "storage-available-under-worst-case",
            Some(u.available_bytes()),
        )),
        Some(_) => None,
        None => Some(make("storage-available-unknown", None)),
    }
}

/// Doctor's words for one finding. A finding, never a failure,
/// because the filesystem may be shared, the cache empty, or the
/// budget deliberately larger than today's free space.
fn finding_line(f: &StorageFinding) -> String {
    let label = match f.filesystem.as_str() {
        "bundles" => "the bundles filesystem",
        "attempts-and-bundles" => "the attempts and bundles filesystem",
        _ => "the attempts filesystem",
    };
    match f.available_bytes {
        Some(n) => format!(
            "{}: {label} has {n} bytes available under the {}-byte bounded worst case (a finding, not a failure: the filesystem may be shared, the cache empty, or the budget deliberately larger than today's free space)",
            f.code, f.need_bytes
        ),
        None => format!(
            "{}: {label} available bytes could not be read against the {}-byte bounded worst case (a finding, not a failure)",
            f.code, f.need_bytes
        ),
    }
}

/// What sits outside the bounded sum, as closed codes, and the
/// findings priced against it. Ungoverned there is no sum to price:
/// declarations are accounting and retention is 20 directories of
/// any size, which the caller says beside these codes.
fn worst_case_facts(
    cfg: &WorkerConfig,
    bundles: &Probe,
    attempts: &Probe,
) -> (Option<u64>, Vec<StorageFinding>, Vec<&'static str>) {
    if cfg.governor.is_none() {
        return (
            None,
            Vec::new(),
            vec!["checkout", "setup", "log", "image-store"],
        );
    }
    let bounded = cfg.disk_bytes.saturating_add(cfg.bundle_cache_bytes);
    // Need-aware: a zero cache owes nothing, so attempts alone is
    // priced even where bundles could not be read. Otherwise only
    // a proven shared device earns the sum; a split mount and an
    // unreadable identity alike price the two parts, so a readable
    // part under its own need is still named and only the unreadable
    // part reads unknown, never a known reading discarded.
    let findings = if cfg.bundle_cache_bytes == 0 {
        finding("attempts", attempts, cfg.disk_bytes)
            .into_iter()
            .collect()
    } else {
        match (attempts.dev, bundles.dev) {
            (Some(a), Some(b)) if a == b => {
                // One filesystem, one reading owed: the attempts read,
                // falling back to the bundles read of the same device.
                let probe = if attempts.usage.is_some() {
                    attempts
                } else {
                    bundles
                };
                finding("attempts-and-bundles", probe, bounded)
                    .into_iter()
                    .collect()
            }
            _ => [
                finding("attempts", attempts, cfg.disk_bytes),
                finding("bundles", bundles, cfg.bundle_cache_bytes),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    };
    (
        Some(bounded),
        findings,
        vec![
            "running-checkout",
            "setup",
            "log",
            "image-store",
            "attempt-custody-not-proven-removed",
        ],
    )
}

/// The arithmetic, stated once. Governed, the bounded bytes are the
/// attempt images admission and retention hold inside `disk_bytes`
/// beside a bundle cache admission does not reserve, so the worst
/// case is the sum — checked as a sum where attempts and bundles
/// share a filesystem, and as its two parts where a mount splits
/// them, since a sum priced against either filesystem alone would
/// be a number no disk owes.
fn worst_case_line(cfg: &WorkerConfig, bundles: &Probe, attempts: &Probe) -> String {
    if cfg.governor.is_none() {
        let cache = if cfg.bundle_cache_bytes == 0 {
            String::new()
        } else {
            format!(
                "; the bundle cache evicts to its {}-byte quota, which admission does not reserve",
                cfg.bundle_cache_bytes
            )
        };
        return format!(
            "storage worst-case: ungoverned, no hard disk quota: declarations are accounting, retention is 20 directories of any size; checkout, setup, log, and the image store are outside every declaration{cache}"
        );
    }
    let bounded = cfg.disk_bytes.saturating_add(cfg.bundle_cache_bytes);
    let mut line = format!(
        "storage worst-case: governed bounded worst case {bounded} bytes (disk_bytes {} + bundle_cache_bytes {}); running checkout, setup, and log, the image store, and an attempt whose custody was never proven removed are outside it",
        cfg.disk_bytes, cfg.bundle_cache_bytes
    );
    let (_bounded, findings, _outside) = worst_case_facts(cfg, bundles, attempts);
    for f in &findings {
        line.push_str("; ");
        line.push_str(&finding_line(f));
    }
    line
}

/// The storage lines for one loaded worker config, read from the
/// real filesystems. Returns lines only, never a verdict: nothing
/// found here can make doctor fail.
pub(crate) fn storage_lines(cfg: &WorkerConfig) -> Vec<String> {
    storage_lines_with(cfg, &crate::image_gc::statvfs)
}

fn storage_lines_with(
    cfg: &WorkerConfig,
    usage: &dyn Fn(&Path) -> Result<FilesystemUsage, String>,
) -> Vec<String> {
    let bundles_path = cfg.state_dir.join("bundles");
    let attempts_path = cfg.state_dir.join("attempts");
    let state = probe(&cfg.state_dir, usage);
    let bundles = probe(&bundles_path, usage);
    let attempts = probe(&attempts_path, usage);
    // A relative state_dir is resolved by the worker against its own
    // current directory at start, which need not be doctor's.
    let relative = if cfg.state_dir.is_absolute() {
        ""
    } else {
        "; relative, read against doctor's current directory (the worker resolves it against its own)"
    };
    let mut lines = vec![
        format!(
            "storage state_dir: {:?} {}{relative}",
            cfg.state_dir, state.text
        ),
        format!(
            "storage bundles: {bundles_path:?} {}; {}",
            bundles.text,
            if cfg.bundle_cache_bytes == 0 {
                "off (bundle_cache_bytes 0)".to_string()
            } else {
                format!("quota_bytes={}", cfg.bundle_cache_bytes)
            }
        ),
        format!("storage attempts: {attempts_path:?} {}", attempts.text),
    ];
    // One line per distinct storage_root as configured, naming the
    // profiles that share it. Without one, podman and docker get the
    // runtime's own store, which this report does not re-resolve
    // behind the profile report's back; an oci-runner (storage_root
    // is podman only, so it never has one) has no store farmd
    // configures or resolves at all, and its profile report names
    // none either.
    let (roots, unrooted) = image_stores(cfg);
    for (root, profiles) in roots {
        lines.push(format!(
            "storage image-store: storage_root {root:?} (profiles {}) {}; unbounded by farmd (it never pulls or prunes)",
            profiles.join(", "),
            probe(root, usage).text
        ));
    }
    for (name, kind) in unrooted {
        lines.push(if kind == "oci-runner" {
            format!(
                "storage image-store: profile {name} (oci-runner) has no storage_root (storage_root is podman only): its store is not configured and farmd does not resolve it, unbounded by farmd; jobs refuse anyway (oci-runner-unenforced-limits); no filesystem is read here"
            )
        } else {
            format!(
                "storage image-store: profile {name} ({kind}) has no storage_root: the runtime's resolved store (that profile's doctor report names it when the runtime answers), shared and unbounded by farmd; no path is configured, so no filesystem is read here"
            )
        });
    }
    lines.push(worst_case_line(cfg, &bundles, &attempts));
    lines
}

/// Distinct configured image stores with the profiles sharing each,
/// and the container profiles with no configured store. One grouping
/// for the lines and the typed snapshot, so they cannot disagree
/// about how many stores a config names.
type ImageStores<'a> = (
    BTreeMap<&'a PathBuf, Vec<&'a str>>,
    Vec<(&'a String, &'a String)>,
);

fn image_stores(cfg: &WorkerConfig) -> ImageStores<'_> {
    let mut roots: BTreeMap<&PathBuf, Vec<&str>> = BTreeMap::new();
    let mut unrooted = Vec::new();
    for (name, p) in &cfg.profiles {
        match &p.executor.storage_root {
            Some(root) => roots.entry(root).or_default().push(name),
            None if matches!(p.executor.kind.as_str(), "podman" | "docker" | "oci-runner") => {
                unrooted.push((name, &p.executor.kind))
            }
            None => {}
        }
    }
    (roots, unrooted)
}

/// One storage tier as the dashboard may see it (#3105
/// farmd-tray-dashboard): closed codes and numbers only, because
/// the lines above carry paths and profile names and a web surface
/// may not. `st_dev` is opaque when a disk fills; `doctor`, in a
/// terminal the operator already owns, is where the path lives.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StorageTier {
    /// `state-dir|bundles|attempts|image-store`.
    pub(crate) tier: String,
    /// The probe's closed status, or `runtime-resolved` /
    /// `not-configured` for a store farmd does not name.
    pub(crate) status: String,
    /// `path|nearest-existing-ancestor|none`: where the filesystem
    /// reading came from, said rather than implied.
    pub(crate) filesystem_source: String,
    pub(crate) st_dev: Option<u64>,
    pub(crate) capacity_bytes: Option<u64>,
    pub(crate) used_bytes: Option<u64>,
    pub(crate) available_bytes: Option<u64>,
    /// What bounds this tier where anything does: the bundle
    /// cache's quota, or governed attempts' declared `disk_bytes`.
    /// `null` is unbounded by farmd or off, and `bound_reason`
    /// says which.
    pub(crate) bound_bytes: Option<u64>,
    pub(crate) bound_reason: Option<String>,
    /// Profiles sharing this tier; names stay in `doctor`.
    pub(crate) profiles: u64,
}

fn tier(
    tier: &str,
    probe: &Probe,
    bound: Option<u64>,
    reason: Option<&str>,
    profiles: u64,
) -> StorageTier {
    StorageTier {
        tier: tier.into(),
        status: probe.status.into(),
        filesystem_source: probe.filesystem_source.into(),
        st_dev: probe.dev,
        capacity_bytes: probe.usage.map(|u| u.capacity_bytes()),
        used_bytes: probe.usage.map(|u| u.used_bytes()),
        available_bytes: probe.usage.map(|u| u.available_bytes()),
        bound_bytes: bound,
        bound_reason: reason.map(str::to_string),
        profiles,
    }
}

/// The tiers, the bounded worst case, and every caveat doctor
/// would state beside it. The findings ride along because a donor
/// reading "bounded worst case" beside plenty of available bytes
/// shouldn't get more reassurance than doctor gives.
pub(crate) struct StorageSnapshot {
    pub(crate) tiers: Vec<StorageTier>,
    pub(crate) worst_case_bytes: Option<u64>,
    pub(crate) findings: Vec<StorageFinding>,
    /// Closed codes for what the sum (or, ungoverned, every
    /// declaration) leaves outside it.
    pub(crate) worst_case_outside: Vec<String>,
    /// `state-dir|veto-file|image-store`, for the paths this config
    /// states relatively. The worker resolves them against its own
    /// working directory, which needn't be the reader's, so a reader
    /// that doesn't say so may quietly describe another directory.
    pub(crate) relative_paths: Vec<String>,
}

fn relative_paths(cfg: &WorkerConfig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |code: &str, relative: bool| {
        if relative && !out.iter().any(|c| c == code) {
            out.push(code.into());
        }
    };
    add("state-dir", !cfg.state_dir.is_absolute());
    add(
        "veto-file",
        cfg.veto_file.as_ref().is_some_and(|p| !p.is_absolute()),
    );
    add(
        "image-store",
        cfg.profiles.values().any(|p| {
            p.executor
                .storage_root
                .as_ref()
                .is_some_and(|p| !p.is_absolute())
        }),
    );
    out
}

/// The configured tiers with no filesystem read at all, for the
/// dashboard's storage deadline: the config's arithmetic and bounds
/// are still facts, while every probed tier says `timeout` rather
/// than carrying a reading nobody took. Governed, the unknown
/// available bytes are the same finding doctor raises for a probe
/// it couldn't read.
pub(crate) fn storage_timeout(cfg: &WorkerConfig) -> StorageSnapshot {
    let blank = Probe {
        text: String::new(),
        status: "timeout",
        filesystem_source: "none",
        dev: None,
        usage: None,
    };
    snapshot_from(cfg, &blank, &blank, &blank, &|_| Probe {
        text: String::new(),
        status: "timeout",
        filesystem_source: "none",
        dev: None,
        usage: None,
    })
}

/// Assemble one snapshot from probes already taken. Split from the
/// probing so the timeout skeleton groups stores and prices needs
/// exactly as a read snapshot does.
fn snapshot_from(
    cfg: &WorkerConfig,
    state: &Probe,
    bundles: &Probe,
    attempts: &Probe,
    store: &dyn Fn(&PathBuf) -> Probe,
) -> StorageSnapshot {
    let cache = cfg.bundle_cache_bytes;
    let mut tiers = vec![
        tier("state-dir", state, None, Some("unbounded"), 0),
        tier(
            "bundles",
            bundles,
            (cache > 0).then_some(cache),
            (cache == 0).then_some("off"),
            0,
        ),
        tier(
            "attempts",
            attempts,
            cfg.governor.as_ref().map(|_| cfg.disk_bytes),
            cfg.governor
                .is_none()
                .then_some("no-hard-disk-quota-ungoverned"),
            0,
        ),
    ];
    let (roots, unrooted) = image_stores(cfg);
    for (root, profiles) in roots {
        tiers.push(tier(
            "image-store",
            &store(root),
            None,
            Some("unbounded-farmd-never-pulls-or-prunes"),
            profiles.len() as u64,
        ));
    }
    for (_name, kind) in unrooted {
        // No configured path, so no filesystem is read here, exactly
        // as the lines have it.
        tiers.push(StorageTier {
            tier: "image-store".into(),
            status: if kind == "oci-runner" {
                "not-configured"
            } else {
                "runtime-resolved"
            }
            .into(),
            filesystem_source: "none".into(),
            st_dev: None,
            capacity_bytes: None,
            used_bytes: None,
            available_bytes: None,
            bound_bytes: None,
            bound_reason: Some("unbounded-farmd-never-pulls-or-prunes".into()),
            profiles: 1,
        });
    }
    let (worst, findings, outside) = worst_case_facts(cfg, bundles, attempts);
    StorageSnapshot {
        tiers,
        worst_case_bytes: worst,
        findings,
        worst_case_outside: outside.into_iter().map(str::to_string).collect(),
        relative_paths: relative_paths(cfg),
    }
}

/// The tiers and the bounded worst case for one loaded config, from
/// the same probe the lines use. Nothing walks a tier to price
/// present bytes, for the reason at the top of this file. The worst
/// case is `Some` only where a governor bounds one; ungoverned,
/// declarations are accounting and a number here would lie.
///
/// This reads filesystems with no deadline of its own, because a
/// metadata read on a hung mount can't be cancelled in process.
/// The dashboard runs it on a thread it can stop waiting for;
/// doctor, in a terminal, is the caller that may wait.
pub(crate) fn storage_snapshot(cfg: &WorkerConfig) -> StorageSnapshot {
    storage_snapshot_with(cfg, &crate::image_gc::statvfs)
}

fn storage_snapshot_with(
    cfg: &WorkerConfig,
    usage: &dyn Fn(&Path) -> Result<FilesystemUsage, String>,
) -> StorageSnapshot {
    snapshot_from(
        cfg,
        &probe(&cfg.state_dir, usage),
        &probe(&cfg.state_dir.join("bundles"), usage),
        &probe(&cfg.state_dir.join("attempts"), usage),
        &|root| probe(root, usage),
    )
}

/// Entries one audit tier may visit. The same order as retention's
/// per-attempt walk: a checkout tree far past it is named partial,
/// not priced from a sample.
const AUDIT_ENTRY_CAP: u64 = 200_000;

/// A job record larger than this is not read as one. Every field the
/// loader validates is bounded well under it, so the cap refuses
/// damage, never a record farmd wrote.
const AUDIT_JOB_CAP: u64 = 1 << 20;

/// Job-record bytes one audit may read and parse in total. The entry
/// cap alone would allow 200,000 records at the per-record cap, which
/// is not bounded work in any useful sense; the reference server's
/// default queue and retention hold a few thousand small records, so
/// this is generous for a real farm and says `partial` past it.
const AUDIT_JOB_BYTES_CAP: u64 = 64 << 20;

/// Names the `other` line prints before it counts the rest. The line
/// is one line whatever the directory holds, so names are escaped and
/// clipped as well as counted.
const AUDIT_OTHER_NAMES: usize = 32;

#[derive(Default, Clone, Copy)]
struct Walk {
    files: u64,
    dirs: u64,
    apparent: u64,
    allocated: u64,
    errors: u64,
    truncated: bool,
}

impl Walk {
    fn add(&mut self, other: Walk) {
        self.files += other.files;
        self.dirs += other.dirs;
        self.apparent = self.apparent.saturating_add(other.apparent);
        self.allocated = self.allocated.saturating_add(other.allocated);
        self.errors += other.errors;
        self.truncated |= other.truncated;
    }
    fn text(&self) -> String {
        format!(
            "files={} dirs={} apparent_bytes={} allocated_bytes={} errors={}{}{}",
            self.files,
            self.dirs,
            self.apparent,
            self.allocated,
            self.errors,
            if self.truncated {
                " partial (entry cap reached; this is not the whole tier)"
            } else {
                ""
            },
            if self.errors > 0 {
                " incomplete (unreadable entries; these counts are a floor)"
            } else {
                ""
            }
        )
    }
}

/// One tier's entry budget. Enumeration charges against it exactly as
/// a visit does — an entry is charged when a directory listing produces
/// it, and never charged again when the walk prices it — so the cap
/// bounds the work a tier can cost, not only the entries it reports.
/// Hardlinked allocation is remembered here too, since one inode has
/// one allocation however many names this tier holds for it.
struct Budget {
    remaining: u64,
    hardlinks: std::collections::BTreeSet<(u64, u64)>,
}

impl Budget {
    fn new(cap: u64) -> Self {
        Budget {
            remaining: cap,
            hardlinks: std::collections::BTreeSet::new(),
        }
    }
    fn take(&mut self) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        true
    }
    fn allocated(&mut self, m: &std::fs::Metadata) -> u64 {
        if m.is_file() && m.nlink() > 1 && !self.hardlinks.insert((m.dev(), m.ino())) {
            0
        } else {
            m.blocks().saturating_mul(512)
        }
    }
}

/// The words for a named tier root that is a symlink. The audit follows
/// a named root deliberately — `attempts/` symlinked to a separate
/// scratch tree is a layout the config loader explicitly keeps, and
/// pricing that link as one small file would call a supported farm
/// nearly empty — and every line it does that for says so, with where
/// the link lands. A link that lands nowhere readable is named as
/// such rather than priced as its own few bytes.
fn root_note(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => match std::fs::canonicalize(path) {
            Ok(target) => format!("; symlink root followed to {target:?}"),
            Err(e) => format!("; symlink root not readable ({:?}; not walked)", e.kind()),
        },
        _ => String::new(),
    }
}

/// One bounded walk of an entry the caller already charged to
/// `budget`, so enumeration and visiting share one cap. A named tier
/// root is followed when it's a symlink (`root_note` says so on its
/// line); nothing the walk meets inside is followed, so a link in a
/// checkout prices as the link. Anything that cannot be read — a file
/// a live retention unlinked between listing and stat included — is an
/// error count and an `incomplete` line, because an audit of a running
/// farm races its writers by design and must not fail, or look clean,
/// for winning that race the wrong way.
fn walk_charged(root: &Path, budget: &mut Budget, follow_root: bool) -> Walk {
    let mut w = Walk::default();
    let mut stack = vec![(root.to_path_buf(), follow_root)];
    while let Some((p, follow)) = stack.pop() {
        let meta = if follow {
            std::fs::metadata(&p)
        } else {
            std::fs::symlink_metadata(&p)
        };
        let m = match meta {
            Ok(m) => m,
            Err(_) => {
                w.errors += 1;
                continue;
            }
        };
        w.allocated = w.allocated.saturating_add(budget.allocated(&m));
        if m.is_dir() {
            w.dirs += 1;
            match std::fs::read_dir(&p) {
                Ok(es) => {
                    for e in es {
                        // The listing charges the budget, which also
                        // bounds memory: a directory with millions of
                        // children is not collected before the budget can
                        // refuse it. One entry past the cap is looked at
                        // only to learn that the tier is partial.
                        if !budget.take() {
                            w.truncated = true;
                            break;
                        }
                        match e {
                            Ok(e) => stack.push((e.path(), false)),
                            Err(_) => w.errors += 1,
                        }
                    }
                }
                Err(_) => w.errors += 1,
            }
        } else {
            w.files += 1;
            w.apparent = w.apparent.saturating_add(m.len());
        }
    }
    w
}

/// One named tier under its own cap. `None` is a missing root; a
/// dangling symlink is present and unreadable, never missing.
fn walk(root: &Path, cap: u64) -> Option<Walk> {
    if std::fs::symlink_metadata(root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return None;
    }
    let mut budget = Budget::new(cap);
    if !budget.take() {
        return Some(Walk {
            truncated: true,
            ..Walk::default()
        });
    }
    Some(walk_charged(root, &mut budget, true))
}

fn audit_line(label: &str, path: &Path, w: Option<Walk>, bound: &str) -> String {
    match w {
        Some(w) => format!(
            "audit {label}: {path:?} {}{}; bound={bound}",
            w.text(),
            root_note(path)
        ),
        None => format!("audit {label}: {path:?} missing; bound={bound}"),
    }
}

/// Top-level entries of `root` outside `named`, one level only: the
/// governor records beside a worker's tiers, the identity and locks
/// beside a server's. A directory nobody named is counted as a
/// directory and not walked, so residue cannot make the audit a
/// scan of a tree it does not own.
fn other_entries(root: &Path, named: &[&str], cap: u64) -> String {
    let es = match std::fs::read_dir(root) {
        Ok(es) => es,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(root).is_err() =>
        {
            return "missing".into()
        }
        // Present and unreadable is an error, never an empty list.
        Err(_) => {
            return Walk {
                errors: 1,
                ..Walk::default()
            }
            .text()
        }
    };
    let (mut names, mut w) = (Vec::new(), Walk::default());
    let mut budget = Budget::new(cap);
    // The root itself, as every tier charges it.
    let _ = budget.take();
    for e in es {
        if !budget.take() {
            w.truncated = true;
            break;
        }
        let e = match e {
            Ok(e) => e,
            Err(_) => {
                w.errors += 1;
                continue;
            }
        };
        let name = e.file_name().to_string_lossy().into_owned();
        if named.contains(&name.as_str()) {
            continue;
        }
        match std::fs::symlink_metadata(e.path()) {
            Ok(m) if m.is_dir() => {
                w.dirs += 1;
                w.allocated = w.allocated.saturating_add(budget.allocated(&m));
                names.push(format!("{name}/"));
            }
            Ok(m) => {
                w.files += 1;
                w.apparent = w.apparent.saturating_add(m.len());
                w.allocated = w.allocated.saturating_add(budget.allocated(&m));
                names.push(name);
            }
            Err(_) => w.errors += 1,
        }
    }
    names.sort();
    // One printed line whatever the directory holds: the first names,
    // clipped and escaped — a filename may carry newlines and terminal
    // escapes, and the audit doesn't print either raw — and the rest as
    // a count.
    let mut shown: Vec<String> = names
        .iter()
        .take(AUDIT_OTHER_NAMES)
        .map(|n| format!("{:?}", truncate_str(n, 64)))
        .collect();
    if names.len() > AUDIT_OTHER_NAMES {
        shown.push(format!("+{} more", names.len() - AUDIT_OTHER_NAMES));
    }
    format!("{} [{}]", w.text(), shown.join(", "))
}

/// One tier directory listed under its cap, the root charged first and
/// every entry charged next, whatever its name or extension: filtering
/// before counting would let a huge `jobs/` of non-records scan without
/// limit. The survivors are sorted, so the record byte budget spends
/// in name order rather than listing order.
struct Listed {
    paths: Vec<PathBuf>,
    truncated: bool,
    errors: u64,
    missing: bool,
}

fn list_tier(dir: &Path, cap: u64) -> Listed {
    let mut listed = Listed {
        paths: Vec::new(),
        truncated: false,
        errors: 0,
        missing: false,
    };
    // `read_dir` follows a symlinked root, as the tier line says.
    let es = match std::fs::read_dir(dir) {
        Ok(es) => es,
        // A dangling symlink root is present and unreadable here too,
        // not the missing tier its `NotFound` alone would suggest.
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(dir).is_err() =>
        {
            listed.missing = true;
            return listed;
        }
        Err(_) => {
            listed.errors = 1;
            return listed;
        }
    };
    let mut budget = Budget::new(cap);
    let _ = budget.take();
    for e in es {
        if !budget.take() {
            listed.truncated = true;
            break;
        }
        match e {
            Ok(e) => listed.paths.push(e.path()),
            Err(_) => listed.errors += 1,
        }
    }
    listed.paths.sort();
    listed
}

enum Record {
    Job(Box<Job>),
    Rejected,
    ByteCap,
}

/// One job record, read through the caps rather than after them: the
/// file is opened without following a nested symlink and the read
/// itself stops a byte past the smaller of the per-record cap and the
/// total budget left, so a record that grows or is swapped between the
/// stat and the read is still held. A readable record also has to be
/// filed under its own id, as the loader requires, not merely parse.
fn read_job_record(path: &Path, remaining: &mut u64) -> Record {
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return Record::Rejected;
    };
    if !m.is_file() || m.len() > AUDIT_JOB_CAP {
        return Record::Rejected;
    }
    if m.len() > *remaining {
        return Record::ByteCap;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    else {
        return Record::Rejected;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Record::Rejected;
    }
    let left = *remaining;
    let limit = AUDIT_JOB_CAP.min(left);
    let mut bytes = Vec::new();
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return Record::Rejected;
    }
    if bytes.len() as u64 > limit {
        *remaining = 0;
        return if left <= AUDIT_JOB_CAP {
            Record::ByteCap
        } else {
            Record::Rejected
        };
    }
    *remaining -= bytes.len() as u64;
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    match serde_json::from_slice::<Job>(&bytes) {
        Ok(j) if validate_job(&j).is_ok() && stem == j.id => Record::Job(Box::new(j)),
        _ => Record::Rejected,
    }
}

/// Inputs, outputs, and the rest of one blob store, from the job
/// records that pass the loader's job checks. One content-addressed
/// tree holds all three today, which is exactly what a per-tier image
/// design has to know before it promises separate input and output
/// caps: a blob both roles reference, and a blob no readable record
/// references, are each named rather than assigned to a role. Records
/// past the caps or failing those checks are a finding count, and
/// nothing here takes the transaction lock, so a job saved mid-audit
/// is simply in or out of the snapshot. The audit's own caps and its
/// refusal to follow a nested symlink can reject a record the loader
/// would read, which is why the line claims the checks, not that the
/// state would load.
fn blob_roles(state: &Path, cap: u64) -> String {
    blob_roles_capped(state, cap, AUDIT_JOB_BYTES_CAP)
}

fn blob_roles_capped(state: &Path, cap: u64, job_bytes: u64) -> String {
    let blobs_listed = list_tier(&state.join("blobs"), cap);
    let jobs_listed = list_tier(&state.join("jobs"), cap);
    let mut errors = blobs_listed.errors + jobs_listed.errors;
    let mut blobs: BTreeMap<String, u64> = BTreeMap::new();
    for path in &blobs_listed.paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !sha256_id(&name) {
            continue;
        }
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => {
                blobs.insert(name, m.len());
            }
            // A nested symlink or directory under a blob name is not a
            // blob the audit follows or prices; a name it cannot even
            // stat is an error, so the split doesn't look clean.
            Ok(_) => {}
            Err(_) => errors += 1,
        }
    }
    // Candidates first, then the loader's cross-record checks: a
    // duplicate id, sequence, or submitter-and-idempotency-key makes
    // the loader refuse the whole job state, so no party to a duplicate
    // counts as readable here either.
    let (mut candidates, mut rejected, mut byte_cap) = (Vec::new(), 0u64, false);
    let mut remaining = job_bytes;
    for path in &jobs_listed.paths {
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        match read_job_record(path, &mut remaining) {
            Record::Job(j) => candidates.push(*j),
            Record::Rejected => rejected += 1,
            Record::ByteCap => {
                byte_cap = true;
                break;
            }
        }
    }
    let (mut ids, mut sequences, mut keys) = (
        BTreeMap::<String, usize>::new(),
        BTreeMap::<u64, usize>::new(),
        BTreeMap::<(String, String), usize>::new(),
    );
    for j in &candidates {
        *ids.entry(j.id.clone()).or_default() += 1;
        *sequences.entry(j.sequence).or_default() += 1;
        *keys
            .entry((j.submitter.clone(), j.spec.idempotency_key.clone()))
            .or_default() += 1;
    }
    let (mut inputs, mut outputs) = (
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    );
    let mut readable = 0u64;
    for j in candidates {
        if ids[&j.id] > 1
            || sequences[&j.sequence] > 1
            || keys[&(j.submitter.clone(), j.spec.idempotency_key.clone())] > 1
        {
            rejected += 1;
            continue;
        }
        readable += 1;
        if let Some(sha) = j.spec.input.blob_sha256 {
            inputs.insert(sha);
        }
        for a in j.artifacts {
            outputs.insert(a.sha256);
        }
    }
    // Every count prices the same thing: inputs, outputs, and both are
    // present blobs, and missing is distinct referenced hashes, so a
    // blob both roles want and neither has counts once.
    let present = |shas: &std::collections::BTreeSet<String>| {
        shas.iter()
            .filter_map(|sha| blobs.get(sha))
            .fold((0u64, 0u64), |(n, bytes), b| {
                (n + 1, bytes.saturating_add(*b))
            })
    };
    let (input, output) = (present(&inputs), present(&outputs));
    let both = inputs
        .intersection(&outputs)
        .filter(|sha| blobs.contains_key(*sha))
        .count();
    let missing = inputs
        .union(&outputs)
        .filter(|sha| !blobs.contains_key(*sha))
        .count();
    let mut unreferenced = (0u64, 0u64);
    for (sha, n) in &blobs {
        if !inputs.contains(sha) && !outputs.contains(sha) {
            unreferenced.0 += 1;
            unreferenced.1 = unreferenced.1.saturating_add(*n);
        }
    }
    // The split carries its own health. An unreadable `jobs/` would
    // otherwise make every blob unreferenced and an unreadable `blobs/`
    // every reference missing, with a neighbouring line as the only
    // hint that neither reading is real.
    let mut partial = Vec::new();
    if jobs_listed.truncated {
        partial.push("jobs entry cap reached".to_string());
    }
    if blobs_listed.truncated {
        partial.push("blobs entry cap reached".to_string());
    }
    if byte_cap {
        partial.push("job-record byte cap reached".to_string());
    }
    let mut incomplete = Vec::new();
    if jobs_listed.missing {
        incomplete.push("jobs missing".to_string());
    }
    if blobs_listed.missing {
        incomplete.push("blobs missing".to_string());
    }
    if errors > 0 {
        incomplete.push(format!("{errors} unreadable entries"));
    }
    let suffix = format!(
        "{}{}",
        if partial.is_empty() {
            String::new()
        } else {
            format!(" partial ({})", partial.join("; "))
        },
        if incomplete.is_empty() {
            String::new()
        } else {
            format!(
                " incomplete ({}; this split is a floor)",
                incomplete.join("; ")
            )
        }
    );
    format!(
        "audit server blob-roles: inputs-present={} ({} bytes) outputs-present={} ({} bytes) both-present={both} unreferenced-by-readable-records={} ({} bytes) referenced-but-missing={missing} readable-jobs={readable} rejected-jobs={rejected} errors={errors}{suffix}; readable records pass the loader's job checks, misfiled and duplicate records included in the rejected count, and one content-addressed tree means separate input and output caps are a state change, not a mount",
        input.0, input.1, output.0, output.1, unreferenced.0, unreferenced.1,
    )
}

fn server_audit(state: &Path, cap: u64) -> Vec<String> {
    let relative = if state.is_absolute() {
        ""
    } else {
        "; relative, read against the audit's current directory"
    };
    let mut lines = vec![format!(
        "audit server state: {state:?} {}{}{relative}",
        probe(state, &crate::image_gc::statvfs).text,
        root_note(state)
    )];
    // `--state` understands the reference server only. Pointed at an
    // HTCondor coordinator it would price that coordinator's `logs/`
    // and drop `records/`, `cas/`, and `spool/` into an unwalked
    // "other", which reads like a total it isn't, so the scope is a
    // line of its own and the markers are named when they're there.
    let markers: Vec<&str> = ["records", "cas", "spool"]
        .into_iter()
        .filter(|d| std::fs::symlink_metadata(state.join(d)).is_ok())
        .collect();
    lines.push(format!(
        "audit server scope: reference server only{}; an HTCondor coordinator's records/, cas/, and spool/ are not walked or priced here, and a logs/ below is not a coordinator total (that state is left for a later slice)",
        if markers.is_empty() {
            String::new()
        } else {
            format!("; HTCondor coordinator markers present: {}", markers.join(", "))
        }
    ));
    // The bulk quota and the log and artifact caps are `serve`
    // arguments, not state, so the audit names the shape and does
    // not guess the numbers a unit chose.
    for (dir, bound) in [
        (
            "jobs",
            "accounting (queue and terminal-retention counts; no physical bound)",
        ),
        (
            "workers",
            "accounting (one record per authenticated worker id; no physical bound)",
        ),
        (
            "tokens",
            "plain (hashes only, content not read; no physical bound)",
        ),
        (
            "blobs",
            "accounting (shared with logs under --max-state-bytes, a serve argument this audit does not guess; uploads refuse over it, nothing stops another writer)",
        ),
        (
            "logs",
            "accounting (the shared bulk quota above, plus a per-job log cap; no physical bound)",
        ),
        (
            "staging",
            "unbounded by quota (a blob is staged before the transaction prices it; concurrency pools bound how many, no filesystem bounds the bytes)",
        ),
    ] {
        lines.push(audit_line(
            &format!("server {dir}"),
            &state.join(dir),
            walk(&state.join(dir), cap),
            bound,
        ));
    }
    lines.push(blob_roles(state, cap));
    // Publishing a staged blob is a rename, so any image layout
    // keeps staging and blobs on one filesystem or changes the
    // publish. The audit says which one stands today.
    let dev = |d: &str| std::fs::metadata(state.join(d)).ok().map(|m| m.dev());
    lines.push(match (dev("staging"), dev("blobs")) {
        (Some(a), Some(b)) if a == b => format!(
            "audit server rename: staging and blobs share st_dev={a}, as the rename that publishes a staged blob needs"
        ),
        (Some(a), Some(b)) => format!(
            "audit server rename: storage-rename-split: staging st_dev={a} and blobs st_dev={b} differ, and publishing a staged blob is a rename between them (a finding, not a failure)"
        ),
        _ => "audit server rename: staging or blobs missing or unreadable, so the rename's filesystem is not read"
            .into(),
    });
    lines.push(format!(
        "audit server other: {}; identity and lock contents are not read, and the transaction lock is a flock any image layout has to prove or keep plain",
        other_entries(
            state,
            &["jobs", "blobs", "logs", "workers", "tokens", "staging"],
            cap,
        )
    ));
    lines
}

/// Attempts by component under one shared entry cap, because the
/// components are the design question: a governed `work.ext4` is
/// already a physical per-attempt bound, while the checkout cloned
/// from a capped bundle can expand past every number in the config.
/// Custody-bearing attempts are counted apart, since retention never
/// prunes one and no image may be reaped or reformatted over it.
fn attempts_audit(cfg: &WorkerConfig, cap: u64) -> Vec<String> {
    let root = cfg.state_dir.join("attempts");
    let governed = cfg.governor.is_some();
    let bound = if governed {
        "mixed (each governed /work is an ext4 image of its declaration; checkout, input, log, and records have no physical bound, and retention prices finished attempts by apparent bytes)"
    } else {
        "none (ungoverned: declarations are accounting and retention is 20 directories of any size)"
    };
    if std::fs::symlink_metadata(&root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return vec![audit_line("worker attempts", &root, None, bound)];
    }
    // One budget for the whole tier: the root, its listing, every
    // attempt's listing, and every entry those listings produce. A
    // residue tree of many attempts therefore costs the cap, rather
    // than the cap in attempts times the cap inside each one.
    let mut budget = Budget::new(cap);
    if !budget.take() {
        return vec![audit_line(
            "worker attempts",
            &root,
            Some(Walk {
                truncated: true,
                ..Walk::default()
            }),
            bound,
        )];
    }
    // The named root is followed when it's a symlink, as its line says.
    let root_meta = match std::fs::metadata(&root) {
        Ok(m) => m,
        // Present and unreadable is an error count, never "missing".
        Err(_) => {
            return vec![audit_line(
                "worker attempts",
                &root,
                Some(Walk {
                    errors: 1,
                    ..Walk::default()
                }),
                bound,
            )];
        }
    };
    if !root_meta.is_dir() {
        return vec![audit_line(
            "worker attempts",
            &root,
            Some(walk_charged(&root, &mut budget, true)),
            bound,
        )];
    }
    // The root and attempt directories themselves, which hold allocated
    // bytes no component can claim. The total is this plus the parts.
    let mut skeleton = Walk {
        dirs: 1,
        allocated: budget.allocated(&root_meta),
        ..Walk::default()
    };
    let es = match std::fs::read_dir(&root) {
        Ok(es) => es,
        Err(_) => {
            skeleton.errors = 1;
            return vec![audit_line("worker attempts", &root, Some(skeleton), bound)];
        }
    };
    let mut children: Vec<PathBuf> = Vec::new();
    for e in es {
        if !budget.take() {
            skeleton.truncated = true;
            break;
        }
        match e {
            Ok(e) => children.push(e.path()),
            Err(_) => skeleton.errors += 1,
        }
    }
    children.sort();
    const PARTS: [&str; 7] = [
        "work.ext4",
        "work",
        "checkout",
        "input.bundle",
        "job.log",
        "custody-records",
        "other",
    ];
    let mut parts = [Walk::default(); 7];
    let (mut attempts, mut custody, mut custody_unknown) = (0u64, 0u64, 0u64);
    for child in &children {
        let child_meta = match std::fs::symlink_metadata(child) {
            Ok(m) => m,
            Err(_) => {
                parts[6].errors += 1;
                continue;
            }
        };
        if !child_meta.is_dir() {
            // Charged by the root listing, and not followed: a symlinked
            // child is residue, not an attempt the worker would retain.
            parts[6].add(walk_charged(child, &mut budget, false));
            continue;
        }
        attempts += 1;
        skeleton.dirs += 1;
        skeleton.allocated = skeleton
            .allocated
            .saturating_add(budget.allocated(&child_meta));
        // Custody is judged from a finished listing or not at all. An
        // attempt the audit couldn't list, or listed only as far as the
        // budget went, is custody-unknown unless a custody record was
        // already in hand; it never reads as ordinary by default.
        if budget.remaining == 0 {
            skeleton.truncated = true;
            custody_unknown += 1;
            continue;
        }
        let es = match std::fs::read_dir(child) {
            Ok(es) => es,
            Err(_) => {
                skeleton.errors += 1;
                custody_unknown += 1;
                continue;
            }
        };
        let (mut entries, mut complete) = (Vec::new(), true);
        for e in es {
            if !budget.take() {
                skeleton.truncated = true;
                complete = false;
                break;
            }
            match e {
                Ok(e) => entries.push(e.path()),
                Err(_) => {
                    skeleton.errors += 1;
                    complete = false;
                }
            }
        }
        entries.sort();
        let mut held = false;
        for entry in entries {
            let name = entry
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let i = match name.as_str() {
                "work.ext4" => 0,
                "work" => 1,
                "checkout" => 2,
                "input.bundle" => 3,
                "job.log" => 4,
                "container.json" | "container.id" => {
                    held |= name == "container.json";
                    5
                }
                n if n == crate::host_custody::RECORD => {
                    held = true;
                    5
                }
                _ => 6,
            };
            parts[i].add(walk_charged(&entry, &mut budget, false));
        }
        if held {
            custody += 1;
        } else if !complete {
            custody_unknown += 1;
        }
    }
    let mut total = skeleton;
    for p in parts {
        total.add(p);
    }
    // A tier that didn't finish makes every component a floor, including
    // the ones whose own walks happened to complete.
    let floor = if total.truncated || total.errors > 0 {
        " (a floor: the attempts audit didn't finish this tier)"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "audit worker attempts: {root:?} attempts={attempts} custody-bearing={custody} custody-unknown={custody_unknown} {}{}; bound={bound} (the total includes the root and attempt directories)",
        total.text(),
        root_note(&root)
    )];
    for (name, w) in PARTS.into_iter().zip(parts) {
        let note = match name {
            "work.ext4" if governed => {
                "apparent is the declarations retained, allocated what the host paid; deleted blocks inside an image return only when the image file goes, since nothing trims it"
            }
            "work" => "an empty mountpoint governed, the ungoverned work tree itself otherwise",
            "checkout" => "outside every declaration on every shape",
            "job.log" => "capped in code at the server log cap plus one byte, per attempt",
            "custody-records" => {
                "never pruned unproven, so a successor must reach them before it claims"
            }
            _ => "as found",
        };
        lines.push(format!(
            "audit worker attempts/{name}: {}{floor}; {note}",
            w.text()
        ));
    }
    lines
}

fn worker_audit(cfg: &WorkerConfig, cap: u64) -> Vec<String> {
    // As doctor warns: a relative state_dir belongs to the worker's
    // current directory, and an audit launched elsewhere would size a
    // different tree without saying so.
    let relative = if cfg.state_dir.is_absolute() {
        ""
    } else {
        "; relative, read against the audit's current directory (the worker resolves it against its own)"
    };
    let mut lines = vec![format!(
        "audit worker state_dir: {:?} {}{}{relative}; disk_bytes={} slots={} governed={}",
        cfg.state_dir,
        probe(&cfg.state_dir, &crate::image_gc::statvfs).text,
        root_note(&cfg.state_dir),
        cfg.disk_bytes,
        cfg.slots,
        cfg.governor.is_some()
    )];
    lines.extend(attempts_audit(cfg, cap));
    let bundles = cfg.state_dir.join("bundles");
    lines.push(audit_line(
        "worker bundles",
        &bundles,
        walk(&bundles, cap),
        &if cfg.bundle_cache_bytes == 0 {
            "off (bundle_cache_bytes 0; a tree here is residue no attempt reads)".to_string()
        } else {
            format!(
                "accounting (evicts to {} bytes, admission does not reserve it, and a bypass writes the attempt file instead; no physical bound)",
                cfg.bundle_cache_bytes
            )
        },
    ));
    lines.push(format!(
        "audit worker other: {}; the worker credential is a unit argument, not in this config, so its content is never read — a token file an operator kept inside state_dir can still appear here by name, like any other entry",
        other_entries(&cfg.state_dir, &["attempts", "bundles"], cap)
    ));
    // The store stays aside in the image design and aside here: its
    // layer files belong to subuids, so a host walk would price what
    // it could stat and call it the store. Identity and capacity
    // only, as doctor's lines read them.
    // One grouping with doctor's lines and the dashboard snapshot,
    // so the surfaces can't disagree about how many stores a config
    // names.
    let (roots, unrooted) = image_stores(cfg);
    for (root, profiles) in roots {
        lines.push(format!(
            "audit worker image-store: storage_root {root:?} (profiles {}) {}{}; not walked (subuid layer files), bound=none by farmd (it never pulls or prunes, and the tested LRU contract is unwired)",
            profiles.join(", "),
            probe(root, &crate::image_gc::statvfs).text,
            root_note(root)
        ));
    }
    if !unrooted.is_empty() {
        lines.push(format!(
            "audit worker image-store: profiles {} have no storage_root; the runtime's own store is shared, unbounded by farmd, and no path is read here",
            unrooted
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines
}

/// The audit lines for whichever roles were named. Lines only, like
/// doctor's storage lines: a missing tier, a corrupt job record, and
/// a partial walk are findings an operator sizes from, never a
/// verdict that hides the rest of the report.
pub(crate) fn audit_lines(cfg: Option<&WorkerConfig>, state: Option<&Path>) -> Vec<String> {
    audit_lines_capped(cfg, state, AUDIT_ENTRY_CAP)
}

fn audit_lines_capped(cfg: Option<&WorkerConfig>, state: Option<&Path>, cap: u64) -> Vec<String> {
    let mut lines = vec![format!(
        "storage audit: read-only, nothing created, mounted, locked, or contacted; {cap} entries per tier including enumeration (the blob split lists jobs/ and blobs/ again under the same cap), job records capped at {AUDIT_JOB_CAP} bytes each and {AUDIT_JOB_BYTES_CAP} in total, a named tier root followed when it's a symlink and named as such on its line, nested symlinks never followed, allocated_bytes is st_blocks with hardlinked allocation counted once per tier, and no token, identity, or credential content is read"
    )];
    if let Some(state) = state {
        lines.extend(server_audit(state, cap));
    }
    if let Some(cfg) = cfg {
        lines.extend(worker_audit(cfg, cap));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "farmd-doctor-storage-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One config through the real loader, so a fixture the worker
    /// would refuse cannot price the arithmetic here.
    fn config(
        dir: &Path,
        state: &Path,
        disk: u64,
        cache: u64,
        governed: bool,
        profiles: Value,
    ) -> WorkerConfig {
        let mut cfg = json!({
            "state_dir": state, "slots": 1, "cpus": 4,
            "memory_bytes": 512 * 1024 * 1024u64, "disk_bytes": disk,
            "bundle_cache_bytes": cache, "profiles": profiles});
        if governed {
            cfg["governor"] = json!({"profile": "desktop", "disk_quota": "ext4-image"});
        }
        let file = dir.join(format!("w-{}.json", N.fetch_add(1, Ordering::SeqCst)));
        std::fs::write(&file, cfg.to_string()).unwrap();
        worker::load_config(&file).unwrap()
    }

    fn host() -> Value {
        json!({"h": {"argv": ["/bin/true"], "classes": ["ci"]}})
    }

    fn boxed(kind: &str, root: Option<&Path>) -> Value {
        let mut ex = json!({"kind": kind,
            "image": format!("x/y@sha256:{}", "a".repeat(64))});
        if let Some(root) = root {
            ex["storage_root"] = json!(root);
        }
        json!({"argv": ["/bin/true"], "classes": ["ci"], "executor": ex})
    }

    /// Lines with every filesystem read as `capacity`/`available`, so
    /// the finding boundary is the fixture's, not the host's.
    fn lines(cfg: &WorkerConfig, capacity: u64, available: u64) -> Vec<String> {
        storage_lines_with(cfg, &|_| {
            FilesystemUsage::new(capacity, capacity - available, available)
        })
    }

    fn line<'a>(lines: &'a [String], prefix: &str) -> &'a str {
        lines
            .iter()
            .map(String::as_str)
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix:?} in {lines:#?}"))
    }

    #[test]
    fn governed_cache_on_prices_the_sum_and_names_the_finding() {
        let dir = scratch("governed");
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("bundles")).unwrap();
        std::fs::create_dir_all(state.join("attempts")).unwrap();
        let cfg = config(&dir, &state, 1000, 400, true, host());

        let roomy = lines(&cfg, 10_000, 1_400);
        let dev = std::fs::metadata(&state).unwrap().dev();
        assert!(
            line(&roomy, "storage state_dir:").contains(&format!(
                "present st_dev={dev} capacity_bytes=10000 available_bytes=1400"
            )),
            "{roomy:#?}"
        );
        assert!(
            line(&roomy, "storage bundles:").contains("quota_bytes=400"),
            "{roomy:#?}"
        );
        assert!(
            line(&roomy, "storage attempts:").contains("present"),
            "{roomy:#?}"
        );
        // Exactly the sum available is not under it, and the host
        // profile earns no image-store line.
        let worst = line(&roomy, "storage worst-case:");
        assert!(
            worst.contains(
                "governed bounded worst case 1400 bytes (disk_bytes 1000 + bundle_cache_bytes 400)"
            ) && !worst.contains("storage-available-"),
            "{worst}"
        );
        assert!(
            !roomy.iter().any(|l| l.contains("image-store")),
            "{roomy:#?}"
        );
        // No store in version 1, and doctor's environment is not the
        // unit's.
        let all = roomy.join("\n");
        assert!(
            !all.contains("kache") && !all.contains("RUSTC_WRAPPER"),
            "{all}"
        );

        // One byte under the sum is a named finding on the arithmetic
        // line. The API returns lines only, so it cannot fail doctor.
        let tight = lines(&cfg, 10_000, 1_399);
        let worst = line(&tight, "storage worst-case:");
        assert!(
            worst.contains("storage-available-under-worst-case: the attempts and bundles filesystem has 1399 bytes available under the 1400-byte bounded worst case")
                && worst.contains("a finding, not a failure"),
            "{worst}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_off_and_ungoverned_wording() {
        let dir = scratch("off");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let cfg = config(&dir, &state, 1000, 0, true, host());
        let got = lines(&cfg, 10_000, 1_000);
        assert!(
            line(&got, "storage bundles:").contains("off (bundle_cache_bytes 0)"),
            "{got:#?}"
        );
        assert!(
            line(&got, "storage worst-case:").contains(
                "governed bounded worst case 1000 bytes (disk_bytes 1000 + bundle_cache_bytes 0)"
            ),
            "{got:#?}"
        );

        // Ungoverned there is no bounded number to be under, however
        // little is available; the cache quota is still named.
        let cfg = config(&dir, &state, 1000, 400, false, host());
        let got = lines(&cfg, 10_000, 1);
        let worst = line(&got, "storage worst-case:");
        assert!(
            worst.contains("ungoverned, no hard disk quota: declarations are accounting, retention is 20 directories of any size")
                && worst.contains("evicts to its 400-byte quota, which admission does not reserve")
                && !worst.contains("storage-available-"),
            "{worst}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_state_is_named_from_its_ancestor_and_never_created() {
        let dir = scratch("missing");
        let state = dir.join("no").join("such").join("state");
        let cfg = config(&dir, &state, 1000, 400, true, host());
        let got = lines(&cfg, 10_000, 10_000);
        for prefix in [
            "storage state_dir:",
            "storage bundles:",
            "storage attempts:",
        ] {
            let l = line(&got, prefix);
            assert!(
                l.contains(&format!(
                    "missing (filesystem of nearest existing ancestor {dir:?}) st_dev="
                )),
                "{l}"
            );
        }
        assert!(!dir.join("no").exists(), "storage lines created a tier");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_and_distinct_storage_roots_and_a_profile_without_one() {
        let dir = scratch("roots");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let shared = dir.join("shared-store");
        let distinct = dir.join("other-store");
        std::fs::create_dir_all(&shared).unwrap();
        // `distinct` stays absent: a missing store is named too.
        // An oci-runner needs an explicit binary and can never set
        // storage_root (podman only), so it is always unrooted.
        let mut oci = boxed("oci-runner", None);
        oci["executor"]["binary"] = json!("/bin/true");
        let profiles = json!({
            "a": boxed("podman", Some(&shared)),
            "b": boxed("podman", Some(&shared)),
            "c": boxed("podman", Some(&distinct)),
            "d": boxed("podman", None),
            "e": boxed("docker", None),
            "f": oci,
            "h": {"argv": ["/bin/true"], "classes": ["ci"]}});
        let cfg = config(&dir, &state, 1000, 0, false, profiles);
        let got = lines(&cfg, 10_000, 10_000);
        let stores: Vec<&str> = got
            .iter()
            .map(String::as_str)
            .filter(|l| l.starts_with("storage image-store:"))
            .collect();
        assert_eq!(stores.len(), 5, "{got:#?}");
        assert!(
            stores.iter().any(|l| l.contains(&format!(
                "storage_root {shared:?} (profiles a, b) present st_dev="
            )) && l.contains("unbounded by farmd")),
            "{stores:#?}"
        );
        assert!(
            stores.iter().any(|l| l.contains(&format!(
                "storage_root {distinct:?} (profiles c) missing (filesystem of nearest existing ancestor {dir:?})"
            ))),
            "{stores:#?}"
        );
        for (name, kind) in [("d", "podman"), ("e", "docker")] {
            assert!(
                stores.iter().any(|l| l.contains(&format!(
                    "profile {name} ({kind}) has no storage_root: the runtime's resolved store"
                )) && l.contains("names it when the runtime answers")
                    && l.contains("shared and unbounded by farmd")),
                "{stores:#?}"
            );
        }
        // No resolved store is read or named for an oci-runner, in
        // this line or its profile report, so none is promised.
        assert!(
            stores.iter().any(|l| l.contains(
                "profile f (oci-runner) has no storage_root (storage_root is podman only): its store is not configured and farmd does not resolve it, unbounded by farmd; jobs refuse anyway (oci-runner-unenforced-limits)"
            ) && !l.contains("resolved store")),
            "{stores:#?}"
        );
        assert!(!distinct.exists(), "storage lines created a store");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mount_between_the_tiers_prices_each_part_and_unreadable_is_named() {
        let dir = scratch("split");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let cfg = config(&dir, &state, 1000, 400, true, host());
        let probe = |dev: u64, available: u64| Probe {
            text: String::new(),
            status: "present",
            filesystem_source: "path",
            dev: Some(dev),
            usage: Some(FilesystemUsage::new(10_000, 10_000 - available, available).unwrap()),
        };
        // Attempts roomy, bundles one byte under their own quota: the
        // sum fits neither filesystem's question, so only the
        // bundles part is named.
        let worst = worst_case_line(&cfg, &probe(2, 399), &probe(1, 10_000));
        assert!(
            worst.contains("the bundles filesystem has 399 bytes available under the 400-byte")
                && !worst.contains("the attempts filesystem has"),
            "{worst}"
        );
        // An unreadable statvfs is a named finding on the tier and on
        // the arithmetic, still not a failure.
        let got = storage_lines_with(&cfg, &|p| {
            Err(format!("filesystem-statvfs: {}: gone", p.display()))
        });
        assert!(
            line(&got, "storage state_dir:")
                .contains("capacity/available unreadable: filesystem-statvfs:"),
            "{got:#?}"
        );
        assert!(
            line(&got, "storage worst-case:").contains("storage-available-unknown:"),
            "{got:#?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_off_prices_attempts_alone_and_a_readable_part_survives() {
        let dir = scratch("unreadable-bundles");
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("attempts")).unwrap();
        // A symlink loop: metadata refuses (not NotFound), so bundles
        // has no device and no usage, whatever the host holds.
        std::os::unix::fs::symlink(state.join("bundles"), state.join("bundles")).unwrap();

        // Cache off, nothing is owed for bundles: ample attempts earn
        // no unknown finding, and tight attempts are named alone.
        let cfg = config(&dir, &state, 1000, 0, true, host());
        let ample = lines(&cfg, 10_000, 1_000);
        assert!(
            line(&ample, "storage bundles:").contains("unreadable:"),
            "{ample:#?}"
        );
        assert!(
            !line(&ample, "storage worst-case:").contains("storage-available-"),
            "{ample:#?}"
        );
        let tight = lines(&cfg, 10_000, 999);
        let worst = line(&tight, "storage worst-case:");
        assert!(
            worst.contains("storage-available-under-worst-case: the attempts filesystem has 999 bytes available under the 1000-byte bounded worst case")
                && !worst.contains("storage-available-unknown"),
            "{worst}"
        );

        // Cache on with the identity unreadable, the parts are priced:
        // the known under-need attempts reading is kept beside the
        // bundles unknown, not discarded into one unknown sum.
        let cfg = config(&dir, &state, 1000, 400, true, host());
        let got = lines(&cfg, 10_000, 999);
        let worst = line(&got, "storage worst-case:");
        assert!(
            worst.contains("storage-available-under-worst-case: the attempts filesystem has 999 bytes available under the 1000-byte")
                && worst.contains("storage-available-unknown: the bundles filesystem available bytes could not be read against the 400-byte"),
            "{worst}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_typed_snapshot_carries_codes_and_numbers_never_paths() {
        let dir = scratch("typed");
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("attempts")).unwrap();
        let profiles = json!({
            "h": {"argv": ["/bin/true"], "classes": ["ci"]},
            "a": boxed("podman", Some(&dir.join("store"))),
            "b": boxed("podman", Some(&dir.join("store"))),
            "c": boxed("podman", None),
        });
        let cfg = config(&dir, &state, 1000, 400, true, profiles);
        let snap = storage_snapshot_with(&cfg, &|_| FilesystemUsage::new(10_000, 6_000, 3_500));
        let (tiers, worst) = (&snap.tiers, snap.worst_case_bytes);
        assert_eq!(worst, Some(1400));
        assert!(snap.findings.is_empty(), "3,500 available fits 1,400");
        assert_eq!(
            snap.worst_case_outside,
            [
                "running-checkout",
                "setup",
                "log",
                "image-store",
                "attempt-custody-not-proven-removed"
            ],
            "the caveats doctor states beside the sum"
        );
        assert!(snap.relative_paths.is_empty());
        let names: Vec<&str> = tiers.iter().map(|t| t.tier.as_str()).collect();
        assert_eq!(
            names,
            [
                "state-dir",
                "bundles",
                "attempts",
                "image-store",
                "image-store"
            ]
        );
        // Bundles doesn't exist yet, and its filesystem is said to be
        // the ancestor's rather than implied to be its own.
        assert_eq!(tiers[1].status, "missing");
        assert_eq!(tiers[1].filesystem_source, "nearest-existing-ancestor");
        assert_eq!(tiers[1].bound_bytes, Some(400));
        assert_eq!(tiers[2].status, "present");
        assert_eq!(tiers[2].available_bytes, Some(3_500));
        assert_eq!(tiers[3].profiles, 2, "a shared store counts its profiles");
        assert_eq!(tiers[4].status, "runtime-resolved");
        assert_eq!(tiers[4].capacity_bytes, None);
        let json = serde_json::to_string(tiers).unwrap();
        assert!(
            !json.contains(dir.to_str().unwrap()),
            "a path crossed: {json}"
        );

        // Ungoverned, no worst case and no hard quota to name.
        let cfg = config(&dir, &state, 1000, 0, false, host());
        let snap = storage_snapshot_with(&cfg, &|_| FilesystemUsage::new(10_000, 6_000, 3_500));
        let (tiers, worst) = (&snap.tiers, snap.worst_case_bytes);
        assert_eq!(worst, None);
        assert_eq!(
            snap.worst_case_outside,
            ["checkout", "setup", "log", "image-store"]
        );
        assert_eq!(tiers[1].bound_reason.as_deref(), Some("off"));
        assert_eq!(
            tiers[2].bound_reason.as_deref(),
            Some("no-hard-disk-quota-ungoverned")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_typed_finding_is_doctors_and_relative_and_timeout_say_so() {
        let dir = scratch("finding");
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("attempts")).unwrap();
        let cfg = config(&dir, &state, 1000, 400, true, host());
        // One byte under the sum on the shared device: the typed
        // finding and doctor's line name the same filesystem, the
        // same available bytes, and the same need, because both come
        // from the one derivation.
        let snap = storage_snapshot_with(&cfg, &|_| FilesystemUsage::new(10_000, 8_601, 1_399));
        assert_eq!(snap.findings.len(), 1);
        let f = &snap.findings[0];
        assert_eq!(f.code, "storage-available-under-worst-case");
        assert_eq!(f.filesystem, "attempts-and-bundles");
        assert_eq!(f.available_bytes, Some(1_399));
        assert_eq!(f.need_bytes, 1_400);
        assert!(
            line(&lines(&cfg, 10_000, 1_399), "storage worst-case:").contains(
                "the attempts and bundles filesystem has 1399 bytes available under the 1400-byte"
            )
        );
        // An unreadable probe prices as unknown, never as roomy.
        let snap = storage_snapshot_with(&cfg, &|_| Err("gone".to_string()));
        assert!(
            snap.findings
                .iter()
                .all(|f| f.code == "storage-available-unknown" && f.available_bytes.is_none()),
            "{:?}",
            snap.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
        );
        assert!(!snap.findings.is_empty());

        // The timeout skeleton reads no filesystem, keeps the
        // config's arithmetic and store grouping, and raises the
        // unknown finding rather than implying the sum fits.
        let snap = storage_timeout(&cfg);
        assert!(snap
            .tiers
            .iter()
            .all(|t| t.status == "timeout" && t.capacity_bytes.is_none() && t.st_dev.is_none()));
        assert_eq!(snap.worst_case_bytes, Some(1_400));
        assert_eq!(snap.tiers[1].bound_bytes, Some(400));
        assert!(snap
            .findings
            .iter()
            .all(|f| f.code == "storage-available-unknown"));

        // Paths the config states relatively are named by kind, with
        // no path crossing: the worker resolves them elsewhere.
        let mut cfg = cfg;
        cfg.state_dir = PathBuf::from("relative-state");
        cfg.veto_file = Some(PathBuf::from("veto"));
        cfg.profiles
            .values_mut()
            .next()
            .unwrap()
            .executor
            .storage_root = Some(PathBuf::from("store"));
        let snap = storage_timeout(&cfg);
        assert_eq!(
            snap.relative_paths,
            ["state-dir", "veto-file", "image-store"]
        );
        assert!(!serde_json::to_string(&snap.tiers)
            .unwrap()
            .contains("relative-state"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn field(line: &str, name: &str) -> u64 {
        line.split(name)
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no {name} in {line}"))
    }

    fn audit_job(id: &str, seq: u64, input: &str, artifact: &str) -> Value {
        json!({
            "schema": "farmd/job/v1", "id": id, "sequence": seq, "submitter": "me",
            "body_sha256": "0".repeat(64), "state": "queued", "submitted_ms": 0,
            "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false,
            "artifacts": [{"path": "out.bin", "sha256": artifact, "bytes": 50}],
            "missing_outputs": [], "stale_rejections": [], "result_reason": null,
            "exit_code": null, "progress": null,
            "spec": {"idempotency_key": id, "label": id, "class": "ci", "profile": "h",
                "input": {"kind": "git-bundle", "blob_sha256": input,
                    "commit": "1".repeat(40), "tree": "2".repeat(40)},
                "resources": {"cpus": 1, "cpu_millicores": 1000,
                    "memory_bytes": 67_108_864u64, "disk_bytes": 0, "exclusive": false},
                "requirements": [], "timeout_secs": 60, "max_attempts": 1,
                "outputs": ["out.bin"]}})
    }

    #[test]
    fn audit_sizes_both_roles_without_reading_secrets_or_following_links() {
        let dir = scratch("audit");
        let state = dir.join("server");
        for d in ["jobs", "blobs", "logs", "workers", "tokens", "staging"] {
            std::fs::create_dir_all(state.join(d)).unwrap();
        }
        let (a, b, c, d) = (
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64),
            "d".repeat(64),
        );
        for (sha, n) in [(&a, 100), (&b, 50), (&d, 7)] {
            std::fs::write(state.join("blobs").join(sha), vec![1u8; n]).unwrap();
        }
        std::fs::write(
            state.join("jobs/job-000001.json"),
            audit_job("job-000001", 1, &a, &b).to_string(),
        )
        .unwrap();
        // b is the first job's output and the second's input; c is
        // referenced and absent, d present and unreferenced.
        std::fs::write(
            state.join("jobs/job-000002.json"),
            audit_job("job-000002", 2, &b, &c).to_string(),
        )
        .unwrap();
        std::fs::write(state.join("jobs/job-000003.json"), "{not a job").unwrap();
        std::fs::write(state.join("tokens/w1.json"), "SECRET-TOKEN-CONTENT").unwrap();
        std::fs::write(state.join("identity.key"), "SECRET-IDENTITY-CONTENT").unwrap();
        std::fs::write(state.join("transaction.lock"), "").unwrap();

        let worker = dir.join("worker");
        let attempt = worker.join("attempts/job-000001-g1");
        std::fs::create_dir_all(attempt.join("checkout")).unwrap();
        std::fs::create_dir_all(attempt.join("work")).unwrap();
        std::fs::create_dir_all(worker.join("bundles")).unwrap();
        let image = std::fs::File::create(attempt.join("work.ext4")).unwrap();
        image.set_len(2_000_000_000).unwrap();
        drop(image);
        std::fs::write(attempt.join("checkout/src"), vec![1u8; 10]).unwrap();
        // A link out of the checkout prices as the link, never its
        // megabyte target.
        std::fs::write(dir.join("big"), vec![1u8; 1_000_000]).unwrap();
        std::os::unix::fs::symlink(dir.join("big"), attempt.join("checkout/link")).unwrap();
        std::fs::write(attempt.join("input.bundle"), vec![1u8; 100]).unwrap();
        std::fs::write(attempt.join("job.log"), vec![1u8; 5]).unwrap();
        let held = worker.join("attempts/job-000002-g1");
        std::fs::create_dir_all(&held).unwrap();
        std::fs::write(held.join("container.json"), "{}").unwrap();
        std::fs::write(worker.join("governor.json"), "{}").unwrap();
        let cfg = config(&dir, &worker, 12_000_000_000, 400, true, host());

        let got = audit_lines(Some(&cfg), Some(&state));
        let roles = line(&got, "audit server blob-roles:");
        assert!(
            roles.contains("inputs-present=2 (150 bytes) outputs-present=1 (50 bytes) both-present=1 unreferenced-by-readable-records=1 (7 bytes) referenced-but-missing=1 readable-jobs=2 rejected-jobs=1 errors=0;"),
            "{roles}"
        );
        assert!(
            line(&got, "audit server staging:").contains("bound=unbounded by quota"),
            "{got:#?}"
        );
        assert!(
            line(&got, "audit server rename:").contains("share st_dev="),
            "{got:#?}"
        );
        let attempts = line(&got, "audit worker attempts:");
        assert!(
            attempts.contains("attempts=2 custody-bearing=1") && attempts.contains("bound=mixed"),
            "{attempts}"
        );
        let ext4 = line(&got, "audit worker attempts/work.ext4:");
        assert_eq!(field(ext4, "apparent_bytes="), 2_000_000_000, "{ext4}");
        assert!(field(ext4, "allocated_bytes=") < 2_000_000_000, "{ext4}");
        let checkout = line(&got, "audit worker attempts/checkout:");
        assert_eq!(field(checkout, "files="), 2, "{checkout}");
        assert!(field(checkout, "apparent_bytes=") < 1000, "{checkout}");
        assert!(
            line(&got, "audit worker bundles:").contains("evicts to 400 bytes"),
            "{got:#?}"
        );
        let all = got.join("\n");
        assert!(!all.contains("SECRET"), "{all}");
        assert!(all.contains("identity.key"), "{all}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_names_a_partial_walk_and_a_missing_farm() {
        let dir = scratch("audit-partial");
        let worker = dir.join("worker");
        let checkout = worker.join("attempts/job-000001-g1/checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        for i in 0..10 {
            std::fs::write(checkout.join(format!("f{i}")), b"x").unwrap();
        }
        let cfg = config(&dir, &worker, 1000, 0, false, host());
        let got = audit_lines_capped(Some(&cfg), Some(&dir.join("absent")), 3);
        assert!(
            line(&got, "audit worker attempts:").contains("partial (entry cap reached")
                && line(&got, "audit worker attempts:").contains("bound=none (ungoverned"),
            "{got:#?}"
        );
        assert!(
            line(&got, "audit server blobs:").contains("missing"),
            "{got:#?}"
        );
        // The role split carries the missing farm itself, rather than
        // presenting zeros that look like an empty store.
        assert!(
            line(&got, "audit server blob-roles:")
                .contains("incomplete (jobs missing; blobs missing"),
            "{got:#?}"
        );
        assert!(
            line(&got, "audit worker bundles:").contains("bound=off"),
            "{got:#?}"
        );
        // Naming a farm that does not exist yet creates none of it.
        assert!(!dir.join("absent").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_follows_a_named_symlink_root_and_says_so() {
        let dir = scratch("audit-links");
        // Every named root is a link: server jobs and blobs, and the
        // worker layout 0.13.0 explicitly kept, attempts on a separate
        // scratch tree with bundles beside it.
        let state = dir.join("server");
        for d in ["logs", "workers", "tokens", "staging"] {
            std::fs::create_dir_all(state.join(d)).unwrap();
        }
        let (jobs, blobs) = (dir.join("real-jobs"), dir.join("real-blobs"));
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::create_dir_all(&blobs).unwrap();
        let a = "a".repeat(64);
        std::fs::write(blobs.join(&a), vec![1u8; 100]).unwrap();
        std::fs::write(
            jobs.join("job-000001.json"),
            audit_job("job-000001", 1, &a, &a).to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&jobs, state.join("jobs")).unwrap();
        std::os::unix::fs::symlink(&blobs, state.join("blobs")).unwrap();

        let worker = dir.join("worker");
        std::fs::create_dir_all(&worker).unwrap();
        let checkout = dir.join("real-attempts/job-000001-g1/checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("src"), vec![1u8; 10]).unwrap();
        let bundles = dir.join("real-bundles");
        std::fs::create_dir_all(&bundles).unwrap();
        std::fs::write(bundles.join("one"), vec![1u8; 4096]).unwrap();
        // One inode under two names has one allocation.
        std::fs::hard_link(bundles.join("one"), bundles.join("two")).unwrap();
        std::os::unix::fs::symlink(dir.join("real-attempts"), worker.join("attempts")).unwrap();
        std::os::unix::fs::symlink(&bundles, worker.join("bundles")).unwrap();
        let cfg = config(&dir, &worker, 1000, 400, false, host());

        let got = audit_lines(Some(&cfg), Some(&state));
        for prefix in [
            "audit server jobs:",
            "audit server blobs:",
            "audit worker attempts:",
            "audit worker bundles:",
        ] {
            assert!(
                line(&got, prefix).contains("symlink root followed to"),
                "{prefix} doesn't name its link: {got:#?}"
            );
        }
        // Following the roots is what prices them: no tier reads as the
        // few bytes of the link itself.
        let bundle = line(&got, "audit worker bundles:");
        assert_eq!(field(bundle, "files="), 2, "{bundle}");
        assert_eq!(field(bundle, "apparent_bytes="), 8192, "{bundle}");
        let expected = (std::fs::metadata(&bundles).unwrap().blocks()
            + std::fs::metadata(bundles.join("one")).unwrap().blocks())
            * 512;
        assert_eq!(field(bundle, "allocated_bytes="), expected, "{bundle}");
        assert_eq!(
            field(
                line(&got, "audit worker attempts/checkout:"),
                "apparent_bytes="
            ),
            10,
            "{got:#?}"
        );
        assert!(
            line(&got, "audit server blob-roles:").contains(
                "inputs-present=1 (100 bytes) outputs-present=1 (100 bytes) both-present=1"
            ),
            "{got:#?}"
        );
        assert!(
            line(&got, "storage audit:").contains("nested symlinks never followed"),
            "{got:#?}"
        );

        // A dangling root is present and unreadable, never missing and
        // never priced as its own small file.
        let dangling = dir.join("dangling");
        std::fs::create_dir_all(&dangling).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), dangling.join("bundles")).unwrap();
        let cfg = config(&dir, &dangling, 1000, 400, false, host());
        let got = audit_lines(Some(&cfg), None);
        let bundle = line(&got, "audit worker bundles:");
        assert!(
            bundle.contains("errors=1")
                && bundle.contains("incomplete")
                && bundle.contains("symlink root not readable")
                && !bundle.contains("missing;"),
            "{bundle}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_caps_bound_the_enumeration_around_the_walk() {
        let dir = scratch("audit-caps");
        // Five attempts of ten files each, under a cap of ten: the root,
        // the five attempts its listing produced, and four entries from
        // the first attempt's listing. The old shape enumerated every
        // attempt and every name inside each one, budget or no budget.
        let worker = dir.join("worker");
        for a in 0..5 {
            let attempt = worker.join(format!("attempts/a{a}"));
            std::fs::create_dir_all(&attempt).unwrap();
            for f in 0..10 {
                std::fs::write(attempt.join(format!("f{f}")), b"x").unwrap();
            }
        }
        let cfg = config(&dir, &worker, 1000, 0, false, host());
        let got = audit_lines_capped(Some(&cfg), None, 10);
        let attempts = line(&got, "audit worker attempts:");
        assert!(
            attempts.contains("attempts=5 custody-bearing=0 custody-unknown=5")
                && attempts.contains("partial (entry cap reached"),
            "{attempts}"
        );
        assert_eq!(
            field(attempts, "files=") + field(attempts, "dirs="),
            10,
            "{attempts}"
        );
        assert!(
            line(&got, "audit worker attempts/checkout:").contains("a floor"),
            "{got:#?}"
        );

        // Non-records charge the jobs listing too, so a huge `jobs/` of
        // them can't scan without limit or a partial note.
        let state = dir.join("server");
        std::fs::create_dir_all(state.join("jobs")).unwrap();
        std::fs::create_dir_all(state.join("blobs")).unwrap();
        for i in 0..10 {
            std::fs::write(state.join(format!("jobs/note{i}.txt")), b"x").unwrap();
        }
        let roles = blob_roles_capped(&state, 3, AUDIT_JOB_BYTES_CAP);
        assert!(
            roles.contains("partial (jobs entry cap reached)"),
            "{roles}"
        );

        // The record byte budget stops the second record, in name order.
        let a = "a".repeat(64);
        std::fs::write(state.join("blobs").join(&a), b"x").unwrap();
        let mut first = 0;
        for (id, seq) in [("job-000001", 1), ("job-000002", 2)] {
            let text = audit_job(id, seq, &a, &a).to_string();
            if seq == 1 {
                first = text.len() as u64;
            }
            std::fs::write(state.join(format!("jobs/{id}.json")), text).unwrap();
        }
        let roles = blob_roles_capped(&state, 100, first);
        assert!(
            roles.contains("readable-jobs=1")
                && roles.contains("partial (job-record byte cap reached)"),
            "{roles}"
        );
        // An oversize record and a nested symlink are rejected outright;
        // the read itself is capped, so growing past the stat can't help.
        std::fs::write(state.join("jobs/big.json"), vec![b' '; (1 << 20) + 1]).unwrap();
        std::os::unix::fs::symlink(
            state.join("jobs/job-000001.json"),
            state.join("jobs/link.json"),
        )
        .unwrap();
        for name in ["big.json", "link.json"] {
            let mut remaining = AUDIT_JOB_BYTES_CAP;
            assert!(
                matches!(
                    read_job_record(&state.join("jobs").join(name), &mut remaining),
                    Record::Rejected
                ),
                "{name} wasn't rejected"
            );
            assert_eq!(remaining, AUDIT_JOB_BYTES_CAP, "{name} spent budget");
        }

        // The other line stays one line: escaped names, then a count.
        let messy = dir.join("messy");
        std::fs::create_dir_all(&messy).unwrap();
        for i in 0..38 {
            std::fs::write(messy.join(format!("n{i:02}")), b"x").unwrap();
        }
        std::fs::write(messy.join("a\nb"), b"x").unwrap();
        std::fs::write(messy.join("a\u{1b}[31mc"), b"x").unwrap();
        let other = other_entries(&messy, &[], 200_000);
        assert!(
            !other.contains('\n')
                && !other.contains('\u{1b}')
                && other.contains("\\n")
                && other.contains("+8 more"),
            "{other}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_doesnt_call_unreadable_or_corrupt_state_clean() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("audit-corrupt");
        let state = dir.join("server");
        std::fs::create_dir_all(state.join("jobs")).unwrap();
        std::fs::create_dir_all(state.join("blobs")).unwrap();
        let (a, d, m) = ("a".repeat(64), "d".repeat(64), "e".repeat(64));
        std::fs::write(state.join("blobs").join(&a), vec![1u8; 10]).unwrap();
        std::fs::write(state.join("blobs").join(&d), vec![1u8; 7]).unwrap();
        // `m` is wanted by both roles and present in neither, which is
        // one missing blob; `a` is both, and present.
        let write = |file: &str, job: Value| {
            std::fs::write(state.join("jobs").join(file), job.to_string()).unwrap()
        };
        write("job-000001.json", audit_job("job-000001", 1, &a, &m));
        write("job-000002.json", audit_job("job-000002", 2, &m, &a));
        // Misfiled, a duplicate sequence, and a duplicate idempotency
        // key: the loader refuses the whole job state for any of them,
        // so none of the five counts as readable and `d` stays
        // unreferenced however often they name it.
        write("job-000009.json", audit_job("job-000003", 3, &d, &d));
        write("job-000004.json", audit_job("job-000004", 4, &d, &d));
        write("job-000005.json", audit_job("job-000005", 4, &d, &d));
        for (id, seq) in [("job-000006", 6), ("job-000007", 7)] {
            let mut job = audit_job(id, seq, &d, &d);
            job["spec"]["idempotency_key"] = json!("shared-key");
            write(&format!("{id}.json"), job);
        }
        let roles = blob_roles(&state, AUDIT_ENTRY_CAP);
        assert!(
            roles.contains(
                "inputs-present=1 (10 bytes) outputs-present=1 (10 bytes) both-present=1 unreferenced-by-readable-records=1 (7 bytes) referenced-but-missing=1 readable-jobs=2 rejected-jobs=5 errors=0;"
            ),
            "{roles}"
        );

        // SAFETY: geteuid has no preconditions and cannot fail. Root
        // reads through mode 000, so the unreadable shapes need a
        // ordinary user.
        if unsafe { libc::geteuid() } != 0 {
            for name in ["jobs", "blobs"] {
                let tier = state.join(name);
                std::fs::set_permissions(&tier, std::fs::Permissions::from_mode(0o000)).unwrap();
                let roles = blob_roles(&state, AUDIT_ENTRY_CAP);
                std::fs::set_permissions(&tier, std::fs::Permissions::from_mode(0o755)).unwrap();
                assert!(
                    roles.contains("errors=1")
                        && roles.contains("incomplete (1 unreadable entries"),
                    "unreadable {name} looked clean: {roles}"
                );
            }
            let worker = dir.join("worker");
            let held = worker.join("attempts/held");
            let locked = worker.join("attempts/locked");
            std::fs::create_dir_all(&held).unwrap();
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::write(held.join("container.json"), "{}").unwrap();
            std::fs::write(locked.join("container.json"), "{}").unwrap();
            let cfg = config(&dir, &worker, 1000, 0, false, host());
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let got = audit_lines(Some(&cfg), None);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            let attempts = line(&got, "audit worker attempts:");
            assert!(
                attempts.contains("attempts=2 custody-bearing=1 custody-unknown=1")
                    && attempts.contains("errors=1")
                    && attempts.contains("incomplete"),
                "{attempts}"
            );
            assert!(
                line(&got, "audit worker attempts/custody-records:").contains("a floor"),
                "{got:#?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_names_its_scope_relative_paths_and_a_token_by_name_only() {
        let dir = scratch("audit-scope");
        let state = dir.join("coordinator");
        for d in ["records", "cas/objects", "spool", "logs"] {
            std::fs::create_dir_all(state.join(d)).unwrap();
        }
        let got = audit_lines(None, Some(&state));
        let scope = line(&got, "audit server scope:");
        assert!(
            scope.contains("reference server only")
                && scope.contains("HTCondor coordinator markers present: records, cas, spool")
                && scope.contains("not walked or priced"),
            "{scope}"
        );

        // A token kept inside state_dir is named by the other line, as
        // any entry is; its content still isn't read.
        let worker = dir.join("worker");
        std::fs::create_dir_all(&worker).unwrap();
        std::fs::write(worker.join("worker.token"), "SECRET-TOKEN-CONTENT").unwrap();
        let cfg = config(&dir, &worker, 1000, 0, false, host());
        let got = audit_lines(Some(&cfg), None);
        let other = line(&got, "audit worker other:");
        assert!(
            other.contains("worker.token")
                && other.contains("appear here by name")
                && !got.join("\n").contains("SECRET"),
            "{other}"
        );

        // Relative paths warn in both roles, the way doctor warns.
        let cfg = config(
            &dir,
            Path::new("farmd-audit-relative-no-such-state"),
            1000,
            0,
            false,
            host(),
        );
        let got = audit_lines(
            Some(&cfg),
            Some(Path::new("farmd-audit-relative-no-such-server")),
        );
        assert!(
            line(&got, "audit worker state_dir:")
                .contains("relative, read against the audit's current directory (the worker resolves it against its own)"),
            "{got:#?}"
        );
        assert!(
            line(&got, "audit server state:")
                .contains("relative, read against the audit's current directory"),
            "{got:#?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
