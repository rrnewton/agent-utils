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
}
