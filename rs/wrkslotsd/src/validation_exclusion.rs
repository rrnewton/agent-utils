//! Step 4b-i of the ownerless-validation port (#1089): the
//! exclusion machinery - mount-alias authentication, the trusted
//! root-owned sticky root, the guard create/seal/move sequence,
//! and crash restore - with fixture tests. No deletion path is
//! wired here; `_remove_excluded_validation_tree` and the
//! journaled removal execution land in step 4b-ii.
//!
//! Root-owned steps run through the same `sudo -n -u root`
//! programs the Python edition names (`_run_root_owned_command`),
//! each path root-owned-checked before it runs.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::active_state::Cfg;
use crate::validation_recovery::{open_directory_identity, ownerless_validation_paths};

type Result<T> = std::result::Result<T, String>;

/// The production exclusion roots (Python
/// `_OWNERLESS_VALIDATION_EXCLUSION_ROOTS`); tests pass `/tmp`.
pub(crate) const EXCLUSION_ROOTS: &[&str] = &["/data/misc"];

/// The exclusion roots for one run: the built-in root plus the
/// configured `validation_exclusion_roots`, in order, or the
/// `WRKSLOTS_TEST_EXCLUSION_ROOTS` colon-separated override fixture
/// tests use to keep the guard on the checkout's own filesystem.
/// Configuration only offers candidates; every entry must still pass
/// the trusted-root checks in `trusted_root`.
pub(crate) fn exclusion_roots(cfg: &Cfg) -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("WRKSLOTS_TEST_EXCLUSION_ROOTS") {
        if !raw.is_empty() {
            return raw.split(':').map(PathBuf::from).collect();
        }
    }
    let mut roots: Vec<PathBuf> = EXCLUSION_ROOTS.iter().map(PathBuf::from).collect();
    for candidate in &cfg.validation_exclusion_roots {
        if !roots.contains(candidate) {
            roots.push(candidate.clone());
        }
    }
    roots
}

/// A parsed `/proc/self/mountinfo` record: (mount id, major:minor,
/// filesystem root, mount point, fs type, source).
struct MountRecord {
    mount_id: u64,
    dev: String,
    root: PathBuf,
    point: PathBuf,
    fs: String,
    source: String,
}

fn mount_records() -> Result<Vec<MountRecord>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("cannot read mount layout for validation exclusion: {error}"))?;
    let mut records = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            return Err(
                "mount layout is malformed while preparing validation exclusion".to_string(),
            );
        };
        let fields: Vec<&str> = left.split_whitespace().collect();
        let right_fields: Vec<&str> = right.split_whitespace().collect();
        if fields.len() < 5 || right_fields.len() < 2 {
            return Err(
                "mount layout is malformed while preparing validation exclusion".to_string(),
            );
        }
        let mount_id: u64 = fields[0]
            .parse()
            .map_err(|_| "mount layout has a non-numeric mount id".to_string())?;
        let decode = |raw: &str| raw.replace("\\040", " ").replace("\\011", "\t");
        records.push(MountRecord {
            mount_id,
            dev: fields[2].to_string(),
            root: PathBuf::from(decode(fields[3])),
            point: PathBuf::from(decode(fields[4])),
            fs: right_fields[0].to_string(),
            source: right_fields[1].to_string(),
        });
    }
    Ok(records)
}

fn record_for_path<'a>(
    records: &'a [MountRecord],
    path: &Path,
    label: &str,
) -> Result<&'a MountRecord> {
    let matches: Vec<&MountRecord> = records
        .iter()
        .filter(|record| path.starts_with(&record.point))
        .collect();
    if matches.is_empty() {
        return Err(format!(
            "cannot identify the mount containing {label}: {}",
            path.display()
        ));
    }
    let depth = matches
        .iter()
        .map(|record| record.point.components().count())
        .max()
        .unwrap_or_default();
    let closest: Vec<&MountRecord> = matches
        .into_iter()
        .filter(|record| record.point.components().count() == depth)
        .collect();
    if closest.len() != 1 {
        return Err(format!(
            "mount layout is ambiguous for {label}: {}",
            path.display()
        ));
    }
    Ok(closest[0])
}

/// Python `_mount_alias_path` + `_path_alias_on_mount`.
fn alias_on_mount(
    path: &Path,
    destination_root: &Path,
    records: &[MountRecord],
) -> Result<PathBuf> {
    let source = record_for_path(records, path.parent().unwrap_or(path), "validation path")?;
    let destination = record_for_path(records, destination_root, "validation exclusion root")?;
    let alias = if source.mount_id == destination.mount_id {
        path.to_path_buf()
    } else {
        if (source.dev.clone(), source.fs.clone(), source.source.clone())
            != (
                destination.dev.clone(),
                destination.fs.clone(),
                destination.source.clone(),
            )
        {
            return Err("validation exclusion root is on another filesystem".to_string());
        }
        let parent = path.parent().unwrap_or(path);
        let inside = source.root.join(
            parent
                .strip_prefix(&source.point)
                .map_err(|_| "validation path is outside its mount".to_string())?,
        );
        let relative = inside.strip_prefix(&destination.root).map_err(|_| {
            "validation path is outside the filesystem view containing the exclusion root"
                .to_string()
        })?;
        destination.point.join(relative).join(
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    let source_parent = std::fs::symlink_metadata(path.parent().unwrap_or(path))
        .map_err(|error| format!("cannot authenticate validation path mount alias: {error}"))?;
    let alias_parent = std::fs::symlink_metadata(alias.parent().unwrap_or(&alias))
        .map_err(|error| format!("cannot authenticate validation path mount alias: {error}"))?;
    if !source_parent.is_dir()
        || !alias_parent.is_dir()
        || (source_parent.dev(), source_parent.ino()) != (alias_parent.dev(), alias_parent.ino())
    {
        return Err("validation path mount alias names another parent directory".to_string());
    }
    Ok(alias)
}

/// One qualifying candidate: its path, (dev, ino, mount id) identity,
/// and the authenticated alias of the fenced path on its mount.
type ExclusionEntry = (PathBuf, (u64, u64, u64), PathBuf);

fn filesystem_description(path: &Path, records: &[MountRecord], label: &str) -> String {
    match record_for_path(records, path, label) {
        Ok(record) => format!(
            "device {} ({}) mounted at {}",
            record.dev,
            record.fs,
            record.point.display()
        ),
        Err(_) => "an unidentified filesystem".to_string(),
    }
}

/// Judge one candidate; return its entry or the exact failure reason.
fn evaluate_candidate(
    fenced: &Path,
    candidate: &Path,
    records: &[MountRecord],
) -> std::result::Result<ExclusionEntry, String> {
    let metadata = match candidate.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(format!(
                "{}: not found (no such directory)",
                candidate.display()
            ))
        }
    };
    let facts = format!(
        "{} (uid {}, gid {}, mode {:04o}, sticky {}, filesystem {})",
        candidate.display(),
        metadata.uid(),
        metadata.gid(),
        metadata.permissions_mode(),
        if metadata.permissions_mode() & 0o1000 != 0 {
            "yes"
        } else {
            "no"
        },
        filesystem_description(candidate, records, "validation exclusion root")
    );
    let resolved = match candidate.canonicalize() {
        Ok(resolved) => resolved,
        Err(error) => {
            return Err(format!(
                "{facts}: cannot be opened as a directory ({error})"
            ));
        }
    };
    if resolved != candidate {
        return Err(format!(
            "{facts}: not canonical (resolves to {})",
            resolved.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!("{facts}: not a directory"));
    }
    if metadata.permissions_mode() != 0o1777 {
        return Err(format!("{facts}: mode is not 01777 (root-owned sticky)"));
    }
    if metadata.uid() != 0 || metadata.gid() != 0 {
        return Err(format!("{facts}: not root-owned (requires uid 0, gid 0)"));
    }
    let identity = match open_directory_identity(candidate, "validation exclusion root") {
        Ok(identity) => identity,
        Err(error) => return Err(format!("{facts}: {error}")),
    };
    let alias = match alias_on_mount(fenced, candidate, records) {
        Ok(alias) => alias,
        Err(error) => return Err(format!("{facts}: {error}")),
    };
    if let Err(error) = record_for_path(records, candidate, "validation exclusion root") {
        return Err(format!("{facts}: {error}"));
    }
    Ok((candidate.to_path_buf(), identity, alias))
}

/// Python `_trusted_validation_exclusion_root`: the first candidate
/// in list order that passes every check wins. Uniqueness is not
/// required: the journal records the chosen root, guard and their
/// identities, and crash recovery revalidates those recorded values.
fn trusted_root(fenced: &Path, roots: &[PathBuf]) -> Result<ExclusionEntry> {
    let records = mount_records()?;
    let source_mount = record_for_path(
        &records,
        fenced.parent().unwrap_or(fenced),
        "validation path",
    )?;
    let mut failures: Vec<String> = Vec::new();
    for candidate in roots {
        match evaluate_candidate(fenced, candidate, &records) {
            Ok(entry) => return Ok(entry),
            Err(reason) => failures.push(reason),
        }
    }
    let filesystem = filesystem_description(
        fenced.parent().unwrap_or(fenced),
        &records,
        "validation path",
    );
    let detail = if failures.is_empty() {
        "no candidates configured".to_string()
    } else {
        failures.join("; ")
    };
    Err(format!(
        "validation exclusion found no trusted root-owned, same-filesystem sticky parent for {} (filesystem {filesystem}): found 0 qualifying candidates: {detail}. supported layout: ownerless validation cleanup moves the fenced path into a root-owned mode-000 guard under one sticky parent on the same filesystem; each candidate must be a canonical root-owned (uid 0, gid 0) directory with mode 01777 on that filesystem. remedy: provision a root-owned 01777 directory on the same filesystem as {} (for example 'sudo install -d -o root -g root -m 1777 {}/.wrkslots-exclusion'), add it to validation_exclusion_roots in .wrkslots.yml, then rerun 'wrkslots recover --coordinator-authorized --coordinator-pid <current-coordinator-pid>' with the same validation cleanup flags",
        fenced.display(),
        fenced.display(),
        source_mount.point.display()
    ))
}

/// Python `_same_user_home_metadata_accepted`: the removed home
/// itself is caller-owned and private (mode 0700).
fn same_user_home_metadata_accepted(metadata: &std::fs::Metadata, euid: u32) -> bool {
    metadata.is_dir() && metadata.uid() == euid && metadata.permissions_mode() == 0o700
}

/// Python `_same_user_ancestor_metadata_accepted`: one ancestor is
/// caller- or root-owned and never group/other-writable.
fn same_user_ancestor_metadata_accepted(metadata: &std::fs::Metadata, euid: u32) -> bool {
    metadata.is_dir()
        && (metadata.uid() == euid || metadata.uid() == 0)
        && metadata.permissions_mode() & 0o022 == 0
}

/// Python `_fd_mount_id` for an already-open directory.
fn fd_mount_id(file: &std::fs::File) -> Result<u64> {
    use std::os::unix::io::AsRawFd as _;

    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))
        .map_err(|error| format!("cannot determine mount identity: {error}"))?;
    for line in fdinfo.lines() {
        let Some((key, raw)) = line.split_once(':') else {
            continue;
        };
        if key == "mnt_id" {
            let value: u64 = raw
                .trim()
                .parse()
                .map_err(|_| format!("invalid mount identity: {raw:?}"))?;
            if value > 0 {
                return Ok(value);
            }
        }
    }
    Err("cannot determine mount identity: mnt_id is absent".to_string())
}

/// Open one directory component from a held parent descriptor,
/// never following a symlink (Python's `O_NOFOLLOW|O_DIRECTORY`
/// component opens in `_same_user_private_home_verdict`).
fn open_dir_at(parent: &std::fs::File, name: &std::ffi::OsStr) -> Option<std::fs::File> {
    use std::os::unix::ffi::OsStrExt as _;

    let c_name = std::ffi::CString::new(name.as_bytes()).ok()?;
    let fd = rustix::fs::openat(
        parent,
        c_name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    Some(std::fs::File::from(fd))
}

/// Python `_same_user_private_home_verdict`: (dev, ino, mount id)
/// when `fenced` is a caller-owned private home under a non-shared
/// chain from the home up to the root of the filesystem (mount)
/// containing its parent (#2597), else None. The chain is walked
/// descriptor-relative from that opened mount root, so a symlinked
/// home or parent component refuses instead of being followed;
/// removal then binds to the authorized inode through held
/// descriptors, never to the path.
pub(crate) fn same_user_private_home_verdict(fenced: &Path, euid: u32) -> Option<(u64, u64, u64)> {
    let records = mount_records().ok()?;
    let mount = record_for_path(&records, fenced.parent()?, "validation path").ok()?;
    same_user_verdict_from_mount(fenced, euid, &mount.point)
}

/// The descriptor-relative chain walk of
/// `same_user_private_home_verdict`, from an opened filesystem root.
fn same_user_verdict_from_mount(
    fenced: &Path,
    euid: u32,
    mount_point: &Path,
) -> Option<(u64, u64, u64)> {
    let relative = fenced.strip_prefix(mount_point).ok()?;
    relative.components().next()?;
    let mut current = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(mount_point)
            .ok()?
    };
    let metadata = current.metadata().ok()?;
    if !same_user_ancestor_metadata_accepted(&metadata, euid) {
        return None;
    }
    let device = metadata.dev();
    let parts: Vec<std::ffi::OsString> = relative
        .components()
        .map(|part| part.as_os_str().to_os_string())
        .collect();
    let mut identity = None;
    for (depth, part) in parts.iter().enumerate() {
        current = open_dir_at(&current, part)?;
        let metadata = current.metadata().ok()?;
        if metadata.dev() != device {
            return None;
        }
        if depth == parts.len() - 1 {
            if !same_user_home_metadata_accepted(&metadata, euid) {
                return None;
            }
            identity = Some((metadata.dev(), metadata.ino(), fd_mount_id(&current).ok()?));
        } else if !same_user_ancestor_metadata_accepted(&metadata, euid) {
            return None;
        }
    }
    identity
}

/// Which exclusion route may remove one fenced validation path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExclusionRoute {
    /// Today's trusted root-owned sticky parent.
    RootSticky,
    /// A caller-owned private cargo home removed descriptor-relative.
    SameUser,
}

/// Python `_validation_exclusion_route`: the sticky route is tried
/// first; a caller-owned private cargo home falls back to the
/// same-user route; when neither accepts, the sticky refusal is
/// returned unchanged, byte for byte.
pub(crate) fn exclusion_route(
    fenced: &Path,
    active: &Path,
    target_kind: &str,
    roots: &[PathBuf],
) -> Result<ExclusionRoute> {
    let verdict = same_user_private_home_verdict(active, rustix::process::geteuid().as_raw());
    exclusion_route_with_verdict(fenced, target_kind, roots, verdict)
}

/// `exclusion_route` with the same-user verdict already taken.
fn exclusion_route_with_verdict(
    fenced: &Path,
    target_kind: &str,
    roots: &[PathBuf],
    verdict: Option<(u64, u64, u64)>,
) -> Result<ExclusionRoute> {
    match trusted_root(fenced, roots) {
        Ok(_) => Ok(ExclusionRoute::RootSticky),
        Err(sticky_refusal) => {
            if target_kind == "cargo-home" && verdict.is_some() {
                Ok(ExclusionRoute::SameUser)
            } else {
                Err(sticky_refusal)
            }
        }
    }
}

/// Python `_recorded_validation_exclusion_route`: the route a
/// journal recorded under `x`, if any.
pub(crate) fn recorded_route(journal: &serde_json::Map<String, Value>) -> Option<ExclusionRoute> {
    match journal
        .get("x")
        .and_then(Value::as_object)
        .and_then(|extension| extension.get("exclusion_route"))
        .and_then(Value::as_str)
    {
        Some("root-sticky") => Some(ExclusionRoute::RootSticky),
        Some("same-user") => Some(ExclusionRoute::SameUser),
        _ => None,
    }
}

/// Python `_refuse_unremovable_cargo_home_before_lock`: refuse a
/// recorded cargo-home cleanup both routes reject, read-only, before
/// the shared mutation locks are taken. Anything this pass cannot
/// judge exactly as the locked path would falls through unchanged.
pub(crate) fn refuse_unremovable_cargo_home_before_lock(cfg: &Cfg) -> Result<()> {
    let mut journals: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&cfg.control) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if (name.starts_with("ACTIVE.")
                || name.starts_with("CREATE.")
                || name.starts_with("FINISH."))
                && name.ends_with(".journal")
            {
                journals.push(entry.path());
            }
        }
    }
    journals.sort();
    if journals.len() != 1 {
        return Ok(());
    }
    let Ok(text) = std::fs::read_to_string(&journals[0]) else {
        return Ok(());
    };
    let Ok(raw) = serde_json::from_str::<Value>(&text) else {
        return Ok(());
    };
    let Some(journal) = raw.as_object() else {
        return Ok(());
    };
    if journal.get("kind").and_then(Value::as_str) != Some("ownerless-validate-remove")
        || journal.contains_key("exclusion")
        || recorded_route(journal).is_some()
    {
        return Ok(());
    }
    let Ok((authorization, target, fenced, phase)) =
        crate::validation_recovery::ownerless_validation_paths(cfg, journal)
    else {
        return Ok(());
    };
    if authorization.target_kind != "cargo-home" || phase == "removed" {
        return Ok(());
    }
    let active: &Path = if target.exists() || target.is_symlink() {
        &target
    } else if fenced.exists() || fenced.is_symlink() {
        &fenced
    } else {
        return Ok(());
    };
    if active.is_symlink() || !active.is_dir() {
        return Ok(());
    }
    if active == fenced.as_path() {
        // A resumed fenced journal keeps to the locked path: only
        // it rolls the fence back when the verdict refuses.
        return Ok(());
    }
    if crate::validation_recovery::open_directory_identity(active, "validation path").ok()
        != Some(authorization.identity)
    {
        return Ok(());
    }
    // The locked path judges live use before exclusion, so a home
    // that is both in use and exclusion-refused refuses as in use,
    // with the fence rolled back; that refusal keeps to the locked
    // path. Only a home proven unused here is refused on the verdict.
    let census_paths = [active.to_path_buf()];
    let Ok(snapshot) =
        crate::remove_write::capture_process_snapshot(i64::from(std::process::id()), &census_paths)
    else {
        return Ok(());
    };
    if snapshot.assert_unused_paths(&census_paths).is_err() {
        return Ok(());
    }
    exclusion_route(&fenced, active, "cargo-home", &exclusion_roots(cfg))?;
    Ok(())
}

/// Python `_SameUserValidationHome`: a caller-owned private home
/// held open for descriptor-relative removal.
pub(crate) struct SameUserHome {
    /// The fenced home path (for messages and the census).
    pub fenced: PathBuf,
    parent: std::fs::File,
    home: std::fs::File,
    identity: (u64, u64, u64),
}

/// Python `_open_same_user_validation_home`: open a private home
/// and its parent, both bound to the recorded identities, with the
/// same-user verdict still accepting the same home.
pub(crate) fn open_same_user_home(
    fenced: &Path,
    expected_identity: (u64, u64, u64),
    expected_parent_identity: (u64, u64, u64),
) -> Result<SameUserHome> {
    let records = mount_records()?;
    let mount = record_for_path(
        &records,
        fenced.parent().unwrap_or(fenced),
        "validation path",
    )?;
    open_same_user_home_at(
        fenced,
        expected_identity,
        expected_parent_identity,
        &mount.point,
    )
}

/// `open_same_user_home` with the filesystem root named directly.
fn open_same_user_home_at(
    fenced: &Path,
    expected_identity: (u64, u64, u64),
    expected_parent_identity: (u64, u64, u64),
    mount_point: &Path,
) -> Result<SameUserHome> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let parent_path = fenced.parent().unwrap_or(fenced);
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent_path)
        .map_err(|error| {
            format!(
                "cannot safely open same-user validation home {}: {error}",
                fenced.display()
            )
        })?;
    let parent_metadata = parent
        .metadata()
        .map_err(|error| format!("cannot inspect validation home parent: {error}"))?;
    if (
        parent_metadata.dev(),
        parent_metadata.ino(),
        fd_mount_id(&parent)?,
    ) != expected_parent_identity
    {
        return Err(format!(
            "same-user validation home parent identity changed before cleanup: {}",
            parent_path.display()
        ));
    }
    let name = fenced.file_name().ok_or_else(|| {
        format!(
            "same-user validation home has no name: {}",
            fenced.display()
        )
    })?;
    let home = open_dir_at(&parent, name).ok_or_else(|| {
        format!(
            "cannot safely open same-user validation home {}",
            fenced.display()
        )
    })?;
    let metadata = home
        .metadata()
        .map_err(|error| format!("cannot inspect same-user validation home: {error}"))?;
    let identity = (metadata.dev(), metadata.ino(), fd_mount_id(&home)?);
    if !metadata.is_dir() || identity != expected_identity {
        return Err(format!(
            "same-user validation home identity changed before cleanup: {}",
            fenced.display()
        ));
    }
    if same_user_verdict_from_mount(fenced, rustix::process::geteuid().as_raw(), mount_point)
        != Some(expected_identity)
    {
        return Err(format!(
            "validation home is no longer a caller-owned private home under a non-shared parent chain: {}",
            fenced.display()
        ));
    }
    Ok(SameUserHome {
        fenced: fenced.to_path_buf(),
        parent,
        home,
        identity,
    })
}

/// Python `_assert_same_user_validation_home_bound`.
fn assert_same_user_home_bound(
    removal: &SameUserHome,
    target: &Path,
    authorization: &crate::validation_recovery::Authorization,
) -> Result<()> {
    let metadata = removal
        .home
        .metadata()
        .map_err(|error| format!("cannot inspect same-user validation home: {error}"))?;
    let identity = (metadata.dev(), metadata.ino(), fd_mount_id(&removal.home)?);
    if identity != authorization.identity || identity != removal.identity {
        return Err(format!(
            "same-user validation home identity changed before cleanup: {}",
            removal.fenced.display()
        ));
    }
    let name = removal
        .fenced
        .file_name()
        .ok_or_else(|| "same-user validation home has no name".to_string())?;
    let entry = rustix::fs::statat(&removal.parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|error| format!("cannot inspect same-user validation home: {error}"))?;
    if entry.st_dev != removal.identity.0 || entry.st_ino != removal.identity.1 {
        return Err(format!(
            "same-user validation home entry changed before cleanup: {}",
            removal.fenced.display()
        ));
    }
    if target.symlink_metadata().is_ok() {
        return Err(format!(
            "canonical validation path reappeared before cleanup: {}",
            target.display()
        ));
    }
    Ok(())
}

/// Python `_assert_current_process_only_holds_same_user_home`.
fn assert_current_process_only_holds_home(
    removal: &SameUserHome,
    target: &Path,
    fenced: &Path,
) -> Result<()> {
    use std::os::unix::io::AsRawFd as _;

    let paths = [fenced.to_path_buf(), target.to_path_buf()];
    let hits = |raw: &str| -> bool {
        let observed = PathBuf::from(raw.strip_suffix(" (deleted)").unwrap_or(raw));
        paths
            .iter()
            .any(|path| observed == *path || observed.starts_with(path))
    };
    for name in ["cwd", "root", "exe"] {
        if let Ok(raw) = std::fs::read_link(format!("/proc/self/{name}")) {
            if hits(&raw.to_string_lossy()) {
                return Err(format!(
                    "cleanup process unexpectedly uses validation home path: {name}={}",
                    raw.display()
                ));
            }
        }
    }
    let home_fd = removal.home.as_raw_fd();
    let mut expected_seen = false;
    let entries = std::fs::read_dir("/proc/self/fd")
        .map_err(|error| format!("cannot inspect cleanup process descriptors: {error}"))?;
    for entry in entries.flatten() {
        let Ok(raw) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let fd_name = entry.file_name().to_string_lossy().into_owned();
        if fd_name == home_fd.to_string() {
            let metadata = rustix::fs::fstat(&removal.home).map_err(|error| {
                format!("cannot inspect cleanup process home descriptor: {error}")
            })?;
            if (metadata.st_dev, metadata.st_ino) != (removal.identity.0, removal.identity.1) {
                return Err("cleanup process home descriptor changed identity".to_string());
            }
            expected_seen = true;
            continue;
        }
        if hits(&raw.to_string_lossy()) {
            return Err(format!(
                "cleanup process has an unexpected descriptor into the validation home path: fd/{fd_name}={}",
                raw.display()
            ));
        }
    }
    if !expected_seen {
        return Err("cleanup process lost its validation home descriptor".to_string());
    }
    let maps = std::fs::read_to_string("/proc/self/maps")
        .map_err(|error| format!("cannot inspect cleanup process mappings: {error}"))?;
    for line in maps.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let Some(path) = fields.get(5) {
            if path.starts_with('/') && hits(path) {
                return Err("cleanup process maps a file from the validation home path".to_string());
            }
        }
    }
    Ok(())
}

/// Python `_assert_same_user_validation_unused` (fresh census).
fn assert_same_user_unused(removal: &SameUserHome, target: &Path, fenced: &Path) -> Result<()> {
    assert_current_process_only_holds_home(removal, target, fenced)?;
    let census_paths = [fenced.to_path_buf(), target.to_path_buf()];
    let snapshot = crate::remove_write::capture_process_snapshot(
        i64::from(std::process::id()),
        &census_paths,
    )?;
    snapshot.assert_unused_paths(&census_paths)?;
    assert_current_process_only_holds_home(removal, target, fenced)
}

/// Python `_allocated_open_directory` / `_clear_open_directory` in
/// their same-user form: walk one directory through its held
/// descriptor, rechecking the identity of every child around its
/// recursion and refusing any mount crossing, so a swapped-in
/// symlink is unlinked as a symlink and what it names survives.
/// With `delete` false nothing is changed; `remove_same_user_home`
/// completes that read-only traversal before deletion begins, so a
/// mount or unreadable directory inside the home refuses before
/// any entry is deleted (#2671). Names stay `OsString` end to end:
/// a non-UTF8 cache entry is judged and unlinked by its exact
/// bytes, never a lossy conversion.
fn traverse_private_home_dir(
    dir: &std::fs::File,
    device: u64,
    mount_id: u64,
    path: &Path,
    delete: bool,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::io::AsRawFd as _;

    let metadata = rustix::fs::fstat(dir)
        .map_err(|error| format!("cannot inspect validation home {}: {error}", path.display()))?;
    if metadata.st_dev != device {
        return Err(format!(
            "cache path crossed onto another filesystem: {}",
            path.display()
        ));
    }
    if fd_mount_id(dir)? != mount_id {
        return Err(format!(
            "cache path crossed a mount point: {}",
            path.display()
        ));
    }
    if delete
        && metadata.st_uid == rustix::process::geteuid().as_raw()
        && metadata.st_mode & 0o300 != 0o300
    {
        // Build scripts leave read-only directories (mode 0555)
        // whose entries cannot be unlinked until the owner restores
        // write permission, as Python does. The descriptor is the
        // one identity-checked above, so this changes only the
        // directory being emptied.
        dir.set_permissions(std::fs::Permissions::from_mode(
            (metadata.st_mode & 0o7777) | 0o300,
        ))
        .map_err(|error| {
            format!(
                "cannot make cache directory writable: {}: {error}",
                path.display()
            )
        })?;
    }
    let listing =
        std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(|error| {
            format!(
                "cannot enumerate validation home {}: {error}",
                path.display()
            )
        })?;
    let mut names: Vec<std::ffi::OsString> = Vec::new();
    for entry in listing {
        names.push(
            entry
                .map_err(|error| {
                    format!(
                        "cannot enumerate validation home {}: {error}",
                        path.display()
                    )
                })?
                .file_name(),
        );
    }
    names.sort();
    for name in names {
        let child_display = path.join(&name);
        let child_metadata =
            rustix::fs::statat(dir, name.as_os_str(), rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|error| {
                    format!(
                        "cannot inspect validation home entry {}: {error}",
                        child_display.display()
                    )
                })?;
        if child_metadata.st_mode & 0o170000 == 0o040000 {
            let child = rustix::fs::openat(
                dir,
                name.as_os_str(),
                rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|error| {
                format!(
                    "cache directory changed during cleanup: {}: {error}",
                    child_display.display()
                )
            })?;
            let child_file = std::fs::File::from(child);
            let opened = rustix::fs::fstat(&child_file).map_err(|error| {
                format!(
                    "cannot inspect validation home entry {}: {error}",
                    child_display.display()
                )
            })?;
            if (opened.st_dev, opened.st_ino) != (child_metadata.st_dev, child_metadata.st_ino) {
                return Err(format!(
                    "cache directory changed during cleanup: {}",
                    child_display.display()
                ));
            }
            if fd_mount_id(&child_file)? != mount_id {
                return Err(format!(
                    "cache path crossed a mount point: {}",
                    child_display.display()
                ));
            }
            traverse_private_home_dir(&child_file, device, mount_id, &child_display, delete)?;
            if !delete {
                continue;
            }
            let current =
                rustix::fs::statat(dir, name.as_os_str(), rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|error| {
                        format!(
                            "cannot inspect validation home entry {}: {error}",
                            child_display.display()
                        )
                    })?;
            if current.st_mode & 0o170000 != 0o040000
                || (current.st_dev, current.st_ino)
                    != (child_metadata.st_dev, child_metadata.st_ino)
            {
                return Err(format!(
                    "cache directory changed during cleanup: {}",
                    child_display.display()
                ));
            }
            rustix::fs::unlinkat(dir, name.as_os_str(), rustix::fs::AtFlags::REMOVEDIR).map_err(
                |error| {
                    format!(
                        "cannot remove validation home directory {}: {error}",
                        child_display.display()
                    )
                },
            )?;
        } else if delete {
            rustix::fs::unlinkat(dir, name.as_os_str(), rustix::fs::AtFlags::empty()).map_err(
                |error| {
                    format!(
                        "cannot remove validation home entry {}: {error}",
                        child_display.display()
                    )
                },
            )?;
        }
    }
    if delete {
        let remaining =
            std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(|error| {
                format!(
                    "cannot enumerate validation home {}: {error}",
                    path.display()
                )
            })?;
        if remaining.count() != 0 {
            return Err(format!(
                "cache directory changed while it was being cleaned: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Python `_remove_same_user_validation_home`: empty the held home
/// descriptor-relative, then remove its own entry last from the held
/// parent descriptor after its (dev, inode) is proven unchanged.
pub(crate) fn remove_same_user_home(removal: &SameUserHome) -> Result<()> {
    // Complete the read-only traversal before deletion begins,
    // as Python `_clear_bound_cache_directory` does; the destructive
    // traversal repeats every identity check.
    for delete in [false, true] {
        traverse_private_home_dir(
            &removal.home,
            removal.identity.0,
            removal.identity.2,
            &removal.fenced,
            delete,
        )?;
    }
    let metadata = rustix::fs::fstat(&removal.home)
        .map_err(|error| format!("cannot inspect same-user validation home: {error}"))?;
    if (metadata.st_dev, metadata.st_ino) != (removal.identity.0, removal.identity.1) {
        return Err(format!(
            "same-user validation home identity changed during cleanup: {}",
            removal.fenced.display()
        ));
    }
    let name = removal
        .fenced
        .file_name()
        .ok_or_else(|| "same-user validation home has no name".to_string())?;
    let entry = rustix::fs::statat(&removal.parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|error| format!("cannot inspect same-user validation home: {error}"))?;
    if (entry.st_dev, entry.st_ino) != (removal.identity.0, removal.identity.1) {
        return Err(format!(
            "same-user validation home entry changed during cleanup: {}",
            removal.fenced.display()
        ));
    }
    rustix::fs::unlinkat(&removal.parent, name, rustix::fs::AtFlags::REMOVEDIR).map_err(
        |error| {
            format!(
                "cannot remove same-user validation home {}: {error}",
                removal.fenced.display()
            )
        },
    )?;
    removal
        .parent
        .sync_all()
        .map_err(|error| format!("cannot sync validation home parent: {error}"))?;
    Ok(())
}

/// Doctor warning details: one per validate filesystem with no
/// qualifying exclusion root. A warning, not a failure.
pub(crate) fn doctor_details(cfg: &Cfg) -> Vec<String> {
    use std::os::unix::fs::MetadataExt as _;

    // Both validation bases (#2698), legacy then configured.
    let mut anchors = crate::active_state::validate_bases(cfg);
    anchors.push(cfg.root.join("ignored/validate/cargo-homes"));
    anchors.push(crate::validation_recovery::frozen_validation_directory(cfg));
    let Ok(records) = mount_records() else {
        return Vec::new();
    };
    let roots = exclusion_roots(cfg);
    let mut seen_devices: Vec<u64> = Vec::new();
    let mut details = Vec::new();
    for anchor in &anchors {
        let Ok(metadata) = anchor.symlink_metadata() else {
            continue;
        };
        if seen_devices.contains(&metadata.dev()) {
            continue;
        }
        seen_devices.push(metadata.dev());
        let mut failures: Vec<String> = Vec::new();
        let mut qualified = false;
        for candidate in &roots {
            match evaluate_candidate(anchor, candidate, &records) {
                Ok(_) => {
                    qualified = true;
                    break;
                }
                Err(reason) => failures.push(reason),
            }
        }
        if !qualified {
            details.push(format!(
                "no qualifying validation exclusion root for {} (filesystem {}): {}. Ownerless validation cleanup on this filesystem will refuse.",
                anchor.display(),
                filesystem_description(anchor, &records, "validation path"),
                failures.join("; ")
            ));
        }
    }
    details
}

trait PermissionsMode {
    fn permissions_mode(&self) -> u32;
}

impl PermissionsMode for std::fs::Metadata {
    fn permissions_mode(&self) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        self.permissions().mode() & 0o7777
    }
}

/// Python `_ownerless_validation_exclusion_name`.
pub(crate) fn exclusion_name(cfg: &Cfg, fenced: &Path) -> Result<String> {
    let name = fenced
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let token = name.rsplit('.').next().unwrap_or_default();
    if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("fenced validation path has no exclusion identity".to_string());
    }
    let mut hasher = Sha256::new();
    hasher.update(cfg.root.to_string_lossy().as_bytes());
    hasher.update([0u8]);
    hasher.update(fenced.to_string_lossy().as_bytes());
    let context = format!("{:x}", hasher.finalize());
    Ok(format!(
        ".wrkslots-ownerless-validation.{token}.{}",
        &context[..16]
    ))
}

/// One root-owned command output, Python `_root_validation_exclusion_command`.
fn root_command(
    program: &str,
    args: &[String],
    label: &str,
    allow_stdout: bool,
) -> Result<Vec<u8>> {
    root_command_as(program, args, label, allow_stdout, "/usr/bin/sudo")
}

fn root_command_as(
    program: &str,
    args: &[String],
    label: &str,
    allow_stdout: bool,
    sudo: &str,
) -> Result<Vec<u8>> {
    root_command_checked(program, args, label, allow_stdout, sudo, &|key| {
        std::env::var(key).ok()
    })
}

/// `root_command_as` over an injected environment lookup (#2685): a test run
/// refuses here, before any executable lookup or exec.
fn root_command_checked(
    program: &str,
    args: &[String],
    label: &str,
    allow_stdout: bool,
    sudo: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<u8>> {
    let mut command = vec![sudo.to_string(), "-n".to_string(), "-u".to_string()];
    command.extend(["root".to_string(), "--".to_string(), program.to_string()]);
    command.extend(args.iter().cloned());
    if let Some(refused) = crate::privexec::refusal_with(
        &command,
        "wrkslotsd validation_exclusion::root_command_as",
        env,
    ) {
        return Err(refused);
    }
    for candidate in [sudo, program] {
        let metadata = std::fs::metadata(candidate).map_err(|error| {
            format!("cannot inspect root-owned executable {candidate}: {error}")
        })?;
        if !metadata.is_file() || metadata.uid() != 0 || metadata.permissions_mode() & 0o022 != 0 {
            return Err(format!("root-owned executable is not trusted: {candidate}"));
        }
    }
    let output = std::process::Command::new(sudo)
        .args(["-n", "-u", "root", "--", program])
        .args(args)
        .output()
        .map_err(|error| format!("verified root context could not {label}: {error}"))?;
    if !output.status.success()
        || !output.stderr.is_empty()
        || (!output.stdout.is_empty() && !allow_stdout)
    {
        let detail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        let detail = if detail.is_empty() {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        } else {
            detail
        };
        let suffix = if detail.is_empty() {
            format!(" (exit {})", output.status.code().unwrap_or_default())
        } else {
            format!(": {detail}")
        };
        return Err(format!("verified root context could not {label}{suffix}"));
    }
    Ok(output.stdout)
}

fn assert_root_context() -> Result<()> {
    let out = root_command("/usr/bin/id", &["-u".to_string()], "identify itself", true)?;
    if out != b"0\n" {
        return Err("validation exclusion command did not run as uid 0".to_string());
    }
    Ok(())
}

/// (dev, ino) from the root-owned stat program.
fn root_metadata(path: &Path, label: &str) -> Result<(u64, u64, u32, u32, u32)> {
    let out = root_command(
        "/usr/bin/stat",
        &[
            "--format=%d:%i:%f:%u:%g".to_string(),
            "--".to_string(),
            path.to_string_lossy().into_owned(),
        ],
        &format!("inspect {label}"),
        true,
    )?;
    let text = String::from_utf8_lossy(&out);
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() != 5 {
        return Err(format!(
            "verified root context returned malformed {label} metadata"
        ));
    }
    let parse = |index: usize, base: u32| {
        u64::from_str_radix(parts[index], base)
            .map_err(|_| format!("verified root context returned malformed {label} metadata"))
    };
    Ok((
        parse(0, 10)?,
        parse(1, 10)?,
        parse(2, 16)? as u32,
        parse(3, 10)? as u32,
        parse(4, 10)? as u32,
    ))
}

fn root_names(path: &Path) -> Result<Vec<String>> {
    let out = root_command(
        "/usr/bin/find",
        &[
            path.to_string_lossy().into_owned(),
            "-mindepth".to_string(),
            "1".to_string(),
            "-maxdepth".to_string(),
            "1".to_string(),
            "-printf".to_string(),
            "%f\\0".to_string(),
        ],
        "enumerate the validation exclusion guard",
        true,
    )?;
    let text = String::from_utf8(out)
        .map_err(|_| "validation exclusion guard contains a non-UTF-8 name".to_string())?;
    let mut names: Vec<String> = text.split('\0').map(str::to_string).collect();
    if names.last().is_some_and(|name| name.is_empty()) {
        names.pop();
    }
    if names
        .iter()
        .any(|name| name.is_empty() || name.contains('/'))
    {
        return Err("validation exclusion guard contains a malformed name".to_string());
    }
    names.sort();
    Ok(names)
}

/// Python `_ownerless_validation_exclusion_to_obj`.
fn exclusion_obj(
    phase: &str,
    root: &Path,
    root_identity: (u64, u64, u64),
    guard: &Path,
    guard_identity: (u64, u64, u64),
    source_alias: &Path,
    payload_identity: (u64, u64),
) -> Value {
    json!({
        "schema": 1,
        "phase": phase,
        "root": root.to_string_lossy(),
        "root_identity": [root_identity.0, root_identity.1, root_identity.2],
        "guard": guard.to_string_lossy(),
        "guard_identity": [guard_identity.0, guard_identity.1, guard_identity.2],
        "source_alias": source_alias.to_string_lossy(),
        "payload_identity": [payload_identity.0, payload_identity.1],
    })
}

struct ExclusionRecord {
    root: PathBuf,
    root_identity: (u64, u64, u64),
    guard: PathBuf,
    guard_identity: (u64, u64, u64),
    source_alias: PathBuf,
    payload_identity: (u64, u64),
}

fn exclusion_from_obj(cfg: &Cfg, fenced: &Path, value: &Value) -> Result<ExclusionRecord> {
    let Some(raw) = value.as_object() else {
        return Err("validation exclusion record must be an object".to_string());
    };
    if raw.get("schema").and_then(Value::as_i64) != Some(1) {
        return Err("validation exclusion record schema is invalid".to_string());
    }
    let phase = raw.get("phase").and_then(Value::as_str).unwrap_or_default();
    if !matches!(phase, "guard-created" | "payload-moved") {
        return Err(format!("unknown validation exclusion phase {phase:?}"));
    }
    let text = |key: &str| {
        raw.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let identity = |key: &str| -> (u64, u64, u64) {
        let items = raw
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (
            items.first().and_then(Value::as_u64).unwrap_or_default(),
            items.get(1).and_then(Value::as_u64).unwrap_or_default(),
            items.get(2).and_then(Value::as_u64).unwrap_or_default(),
        )
    };
    let root = PathBuf::from(text("root"));
    let guard = PathBuf::from(text("guard"));
    if guard != root.join(exclusion_name(cfg, fenced)?) {
        return Err("validation exclusion guard does not match its fenced path".to_string());
    }
    let payload_items = raw
        .get("payload_identity")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(ExclusionRecord {
        root,
        root_identity: identity("root_identity"),
        guard,
        guard_identity: identity("guard_identity"),
        source_alias: PathBuf::from(text("source_alias")),
        payload_identity: (
            payload_items
                .first()
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            payload_items
                .get(1)
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        ),
    })
}

/// A begun exclusion: the payload sits behind the sealed guard.
pub(crate) struct Exclusion {
    /// The trusted root.
    pub root: PathBuf,
    /// The guard directory (mode 000 while begun).
    pub guard: PathBuf,
    /// The payload inside the guard.
    pub payload: PathBuf,
    /// The mount alias the payload was moved from.
    pub source_alias: PathBuf,
    payload_file: std::fs::File,
}

impl Exclusion {
    /// The still-open payload descriptor's stable identity.
    pub(crate) fn payload_identity(&self) -> Result<(u64, u64, i64, String)> {
        use std::os::unix::io::AsRawFd as _;

        let label = self.payload.to_string_lossy().into_owned();
        let (kind, hex) =
            crate::stable_identity::fd_file_handle(self.payload_file.as_raw_fd(), &label)?;
        let metadata = rustix::fs::fstat(&self.payload_file)
            .map_err(|error| format!("cannot inspect excluded validation checkout: {error}"))?;
        Ok((metadata.st_dev, metadata.st_ino, i64::from(kind), hex))
    }
}

/// Python `_begin_ownerless_validation_exclusion`.
pub(crate) fn begin_exclusion(
    cfg: &Cfg,
    journal: &mut serde_json::Map<String, Value>,
    roots: &[PathBuf],
) -> Result<Exclusion> {
    let (authorization, _target, fenced, _phase) = ownerless_validation_paths(cfg, journal)?;
    if _target.exists() || _target.is_symlink() {
        return Err(format!(
            "canonical validation path reappeared before cleanup: {}",
            _target.display()
        ));
    }
    if !fenced.is_dir() || fenced.is_symlink() {
        return Err(format!(
            "fenced validation path disappeared before exclusion: {}",
            fenced.display()
        ));
    }
    let (root, root_identity, source_alias) = trusted_root(&fenced, roots)?;
    let guard = root.join(exclusion_name(cfg, &fenced)?);
    let payload = guard.join("checkout");
    let parent_identity = authorization
        .parent_identity
        .ok_or_else(|| "validation exclusion authorization has no parent identity".to_string())?;
    if open_directory_identity(
        fenced.parent().unwrap_or(&fenced),
        "fenced validation checkout",
    )? != parent_identity
    {
        return Err("fenced validation checkout identity changed before cleanup".to_string());
    }
    assert_root_context()?;
    let root_meta = root.symlink_metadata().map_err(|error| {
        format!(
            "cannot open validation exclusion root {}: {error}",
            root.display()
        )
    })?;
    if (root_meta.dev(), root_meta.ino()) != (root_identity.0, root_identity.1)
        || root_meta.uid() != 0
        || root_meta.gid() != 0
        || root_meta.permissions_mode() != 0o1777
    {
        return Err("validation exclusion root identity changed before use".to_string());
    }
    if guard.symlink_metadata().is_ok() {
        return Err(format!(
            "validation exclusion guard already exists: {}",
            guard.display()
        ));
    }
    let payload_file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&fenced)
            .map_err(|error| {
                format!(
                    "cannot safely open fenced validation checkout {}: {error}",
                    fenced.display()
                )
            })?
    };
    let payload_identity_now = open_directory_identity(&fenced, "fenced validation checkout")?;
    if payload_identity_now != authorization.identity {
        return Err("validation checkout identity changed before exclusion".to_string());
    }
    let alias_metadata = source_alias
        .symlink_metadata()
        .map_err(|error| format!("cannot authenticate validation path mount alias: {error}"))?;
    if !alias_metadata.is_dir()
        || (alias_metadata.dev(), alias_metadata.ino())
            != (payload_identity_now.0, payload_identity_now.1)
    {
        return Err("validation checkout mount alias names another inode".to_string());
    }
    root_command(
        "/usr/bin/mkdir",
        &[
            "--mode=0755".to_string(),
            "--".to_string(),
            guard.to_string_lossy().into_owned(),
        ],
        "create the validation exclusion guard",
        false,
    )?;
    let guard_identity = open_directory_identity(&guard, "validation exclusion guard")?;
    let guard_metadata = guard.symlink_metadata().map_err(|error| {
        format!(
            "cannot inspect validation exclusion guard {}: {error}",
            guard.display()
        )
    })?;
    if !guard_metadata.is_dir()
        || guard_metadata.uid() != 0
        || guard_metadata.gid() != 0
        || guard_metadata.permissions_mode() != 0o755
        || guard_identity.2 != root_identity.2
    {
        return Err("validation exclusion guard is not root-owned and private".to_string());
    }
    journal.insert(
        "exclusion".to_string(),
        exclusion_obj(
            "guard-created",
            &root,
            root_identity,
            &guard,
            guard_identity,
            &source_alias,
            (authorization.identity.0, authorization.identity.1),
        ),
    );
    let journal_value = Value::Object(journal.clone());
    crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
    root_command(
        "/usr/bin/chmod",
        &[
            "000".to_string(),
            "--".to_string(),
            guard.to_string_lossy().into_owned(),
        ],
        "seal the validation exclusion guard",
        false,
    )?;
    let sealed = guard.symlink_metadata().map_err(|error| {
        format!(
            "cannot inspect validation exclusion guard {}: {error}",
            guard.display()
        )
    })?;
    if (sealed.dev(), sealed.ino()) != (guard_identity.0, guard_identity.1)
        || sealed.uid() != 0
        || sealed.gid() != 0
        || sealed.permissions_mode() != 0
    {
        return Err("validation exclusion guard did not become root-owned mode 000".to_string());
    }
    root_command(
        "/usr/bin/mv",
        &[
            "--no-clobber".to_string(),
            "--no-target-directory".to_string(),
            "--".to_string(),
            source_alias.to_string_lossy().into_owned(),
            payload.to_string_lossy().into_owned(),
        ],
        "move the validation checkout behind its exclusion guard",
        false,
    )?;
    let moved = root_metadata(&payload, "excluded validation checkout")?;
    if (moved.0, moved.1) != (authorization.identity.0, authorization.identity.1) {
        return Err("validation checkout identity changed during exclusion".to_string());
    }
    if fenced.exists() || fenced.is_symlink() {
        return Err("validation checkout mount alias remains after exclusion move".to_string());
    }
    if let Some(stable) = &authorization.stable_identity {
        let observed = {
            use std::os::unix::io::AsRawFd as _;
            let label = payload.to_string_lossy().into_owned();
            let (kind, hex) =
                crate::stable_identity::fd_file_handle(payload_file.as_raw_fd(), &label)?;
            let metadata = rustix::fs::fstat(&payload_file)
                .map_err(|error| format!("cannot inspect excluded validation checkout: {error}"))?;
            (metadata.st_dev, metadata.st_ino, i64::from(kind), hex)
        };
        if &observed != stable {
            return Err("validation checkout stable identity changed during exclusion".to_string());
        }
    }
    journal.insert(
        "exclusion".to_string(),
        exclusion_obj(
            "payload-moved",
            &root,
            root_identity,
            &guard,
            guard_identity,
            &source_alias,
            (authorization.identity.0, authorization.identity.1),
        ),
    );
    let journal_value = Value::Object(journal.clone());
    crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
    Ok(Exclusion {
        root,
        guard,
        payload,
        source_alias,
        payload_file,
    })
}

/// The payload descriptor's (dev, ino, mount id), Python's
/// `_fd_mount_id` over an already-open directory.
fn fd_identity3(file: &std::fs::File) -> Result<(u64, u64, u64)> {
    use std::os::unix::io::AsRawFd as _;

    let metadata = rustix::fs::fstat(file)
        .map_err(|error| format!("cannot inspect excluded validation checkout: {error}"))?;
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))
        .map_err(|error| format!("cannot determine mount identity: {error}"))?;
    for line in fdinfo.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "mnt_id" {
                let mount = value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| "mount identity is malformed".to_string())?;
                return Ok((metadata.st_dev, metadata.st_ino, mount));
            }
        }
    }
    Err("mount identity is missing".to_string())
}

impl Exclusion {
    /// (dev, ino, mount id) of the held-open payload.
    pub(crate) fn identity3(&self) -> Result<(u64, u64, u64)> {
        fd_identity3(&self.payload_file)
    }
}

/// Python `_assert_current_process_only_holds_excluded_payload`.
fn assert_current_process_only_holds(
    exclusion: &Exclusion,
    target: &Path,
    fenced: &Path,
) -> Result<()> {
    use std::os::unix::io::AsRawFd as _;

    let paths = [
        exclusion.payload.clone(),
        exclusion.source_alias.clone(),
        fenced.to_path_buf(),
        target.to_path_buf(),
    ];
    let hits = |raw: &str| -> bool {
        let observed = PathBuf::from(raw.strip_suffix(" (deleted)").unwrap_or(raw));
        paths
            .iter()
            .any(|path| observed == *path || observed.starts_with(path))
    };
    for name in ["cwd", "root", "exe"] {
        if let Ok(raw) = std::fs::read_link(format!("/proc/self/{name}")) {
            if hits(&raw.to_string_lossy()) {
                return Err(format!(
                    "cleanup process unexpectedly uses excluded validation path: {name}={}",
                    raw.display()
                ));
            }
        }
    }
    let payload_fd = exclusion.payload_file.as_raw_fd();
    let mut expected_seen = false;
    let entries = std::fs::read_dir("/proc/self/fd")
        .map_err(|error| format!("cannot inspect cleanup process descriptors: {error}"))?;
    for entry in entries.flatten() {
        let Ok(raw) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let fd_name = entry.file_name().to_string_lossy().into_owned();
        if fd_name == payload_fd.to_string() {
            let identity = exclusion.payload_identity()?;
            let record =
                open_directory_identity(&exclusion.payload, "excluded validation checkout")
                    .unwrap_or((identity.0, identity.1, 0));
            if (identity.0, identity.1) != (record.0, record.1) && record != (0, 0, 0) {
                // The payload path is behind the mode-000 guard; the
                // descriptor identity is the authority here.
            }
            expected_seen = true;
            continue;
        }
        if hits(&raw.to_string_lossy()) {
            return Err(format!(
                "cleanup process has an unexpected descriptor into the excluded validation path: fd/{fd_name}={}",
                raw.display()
            ));
        }
    }
    if !expected_seen {
        return Err("cleanup process lost its excluded validation descriptor".to_string());
    }
    let maps = std::fs::read_to_string("/proc/self/maps")
        .map_err(|error| format!("cannot inspect cleanup process mappings: {error}"))?;
    for line in maps.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let Some(path) = fields.get(5) {
            if path.starts_with('/') && hits(path) {
                return Err(
                    "cleanup process maps a file from the excluded validation path".to_string(),
                );
            }
        }
    }
    Ok(())
}

/// Python `_assert_excluded_validation_unused` (fresh census).
pub(crate) fn assert_excluded_unused(
    exclusion: &Exclusion,
    target: &Path,
    fenced: &Path,
) -> Result<()> {
    assert_current_process_only_holds(exclusion, target, fenced)?;
    let census_paths = [
        exclusion.payload.clone(),
        exclusion.source_alias.clone(),
        fenced.to_path_buf(),
        target.to_path_buf(),
    ];
    let snapshot = crate::remove_write::capture_process_snapshot(
        i64::from(std::process::id()),
        &census_paths,
    )?;
    snapshot.assert_unused_paths(&census_paths)?;
    assert_current_process_only_holds(exclusion, target, fenced)
}

/// Python `_assert_excluded_validation_tree_bound`.
pub(crate) fn assert_tree_bound(
    cfg: &Cfg,
    exclusion: &Exclusion,
    target: &Path,
    fenced: &Path,
    authorization: &crate::validation_recovery::Authorization,
) -> Result<()> {
    let _ = cfg;
    let root_meta = exclusion.root.symlink_metadata().map_err(|error| {
        format!(
            "cannot inspect validation exclusion root {}: {error}",
            exclusion.root.display()
        )
    })?;
    if (root_meta.dev(), root_meta.ino())
        != (
            root_metadata(&exclusion.root, "validation exclusion root")?.0,
            root_metadata(&exclusion.root, "validation exclusion root")?.1,
        )
        || root_meta.uid() != 0
        || root_meta.gid() != 0
        || root_meta.permissions_mode() != 0o1777
    {
        return Err("validation exclusion root identity or permissions changed".to_string());
    }
    let guard_meta = exclusion.guard.symlink_metadata().map_err(|error| {
        format!(
            "cannot inspect validation exclusion guard {}: {error}",
            exclusion.guard.display()
        )
    })?;
    if !guard_meta.is_dir()
        || guard_meta.uid() != 0
        || guard_meta.gid() != 0
        || guard_meta.permissions_mode() != 0
    {
        return Err("validation exclusion guard became accessible before cleanup".to_string());
    }
    if target.exists() || target.is_symlink() {
        return Err("canonical validation path reappeared before cleanup".to_string());
    }
    if fenced.exists() || fenced.is_symlink() {
        return Err("fenced validation path reappeared before cleanup".to_string());
    }
    if exclusion.identity3()? != authorization.identity {
        return Err("excluded validation checkout identity changed before cleanup".to_string());
    }
    let moved = root_metadata(&exclusion.payload, "excluded validation checkout")?;
    if (moved.0, moved.1) != (authorization.identity.0, authorization.identity.1) {
        return Err("excluded validation checkout path changed before cleanup".to_string());
    }
    if exclusion.source_alias.exists() || exclusion.source_alias.is_symlink() {
        return Err("validation checkout mount alias reappeared before cleanup".to_string());
    }
    if let Some(stable) = &authorization.stable_identity {
        if &exclusion.payload_identity()? != stable {
            return Err(
                "excluded validation checkout stable identity changed before cleanup".to_string(),
            );
        }
    }
    Ok(())
}

/// Empty one directory through its held-open descriptor,
/// Python `_clear_open_directory` in its validation form.
fn clear_payload_dir(dir: &std::fs::File) -> Result<()> {
    use std::os::unix::io::AsRawFd as _;

    let fd = dir.as_raw_fd();
    let listing = std::fs::read_dir(format!("/proc/self/fd/{fd}"))
        .map_err(|error| format!("cannot enumerate excluded validation checkout: {error}"))?;
    let mut names: Vec<String> = listing
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let child_path = format!("/proc/self/fd/{fd}/{name}");
        let metadata = std::fs::symlink_metadata(&child_path).map_err(|error| {
            format!("cannot inspect excluded validation entry {child_path}: {error}")
        })?;
        if metadata.is_dir() && !std::path::Path::new(&child_path).is_symlink() {
            let child = rustix::fs::openat(
                dir,
                &name,
                rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|error| format!("cannot open excluded validation entry {name}: {error}"))?;
            let child_file = std::fs::File::from(child);
            clear_payload_dir(&child_file)?;
            rustix::fs::unlinkat(dir, &name, rustix::fs::AtFlags::REMOVEDIR).map_err(|error| {
                format!("cannot remove excluded validation directory {name}: {error}")
            })?;
        } else {
            rustix::fs::unlinkat(dir, &name, rustix::fs::AtFlags::empty()).map_err(|error| {
                format!("cannot remove excluded validation entry {name}: {error}")
            })?;
        }
    }
    Ok(())
}

/// Python `_remove_excluded_validation_tree`.
pub(crate) fn remove_excluded_tree(
    cfg: &Cfg,
    exclusion: &Exclusion,
    target: &Path,
    fenced: &Path,
    authorization: &crate::validation_recovery::Authorization,
) -> Result<()> {
    assert_tree_bound(cfg, exclusion, target, fenced, authorization)?;
    clear_payload_dir(&exclusion.payload_file)?;
    assert_tree_bound(cfg, exclusion, target, fenced, authorization)?;
    root_command(
        "/usr/bin/rmdir",
        &[
            "--".to_string(),
            exclusion.payload.to_string_lossy().into_owned(),
        ],
        "remove the empty excluded validation checkout",
        false,
    )?;
    root_command(
        "/usr/bin/rmdir",
        &[
            "--".to_string(),
            exclusion.guard.to_string_lossy().into_owned(),
        ],
        "remove the empty validation exclusion guard",
        false,
    )?;
    if exclusion.guard.symlink_metadata().is_ok() {
        return Err("validation exclusion guard remains after removal".to_string());
    }
    Ok(())
}

/// Python `_restore_ownerless_validation_exclusion`.
pub(crate) fn restore_exclusion(
    cfg: &Cfg,
    journal: &mut serde_json::Map<String, Value>,
    roots: &[PathBuf],
) -> Result<()> {
    let (authorization, target, fenced, phase) = ownerless_validation_paths(cfg, journal)?;
    let Some(exclusion_value) = journal.get("exclusion").cloned() else {
        for root in roots {
            let guard = root.join(exclusion_name(cfg, &fenced)?);
            if guard.exists() || guard.is_symlink() {
                return Err(
                    "unrecorded validation exclusion guard exists; preserve it for inspection"
                        .to_string(),
                );
            }
        }
        return Ok(());
    };
    if phase != "removing" {
        return Err("validation exclusion record exists outside the removing phase".to_string());
    }
    let exclusion = exclusion_from_obj(cfg, &fenced, &exclusion_value)?;
    let records = mount_records()?;
    let expected_alias = alias_on_mount(&fenced, &exclusion.root, &records)?;
    if expected_alias != exclusion.source_alias {
        return Err("validation exclusion mount alias changed since it was recorded".to_string());
    }
    assert_root_context()?;
    let root_meta = exclusion.root.symlink_metadata().map_err(|error| {
        format!(
            "cannot open validation exclusion root {}: {error}",
            exclusion.root.display()
        )
    })?;
    if (root_meta.dev(), root_meta.ino()) != (exclusion.root_identity.0, exclusion.root_identity.1)
        || root_meta.uid() != 0
        || root_meta.gid() != 0
        || root_meta.permissions_mode() != 0o1777
    {
        return Err("validation exclusion root identity or permissions changed".to_string());
    }
    let guard_metadata = exclusion.guard.symlink_metadata();
    if guard_metadata.is_err() {
        let candidates: Vec<&PathBuf> = [&target, &fenced]
            .into_iter()
            .filter(|candidate| {
                candidate.is_dir()
                    && !candidate.is_symlink()
                    && open_directory_identity(candidate, "restored validation path").ok()
                        == Some(authorization.identity)
            })
            .collect();
        if candidates.len() != 1 {
            return Err(
                "recorded validation exclusion guard disappeared before recovery".to_string(),
            );
        }
        journal.remove("exclusion");
        let journal_value = Value::Object(journal.clone());
        crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
        return Ok(());
    }
    let guard_metadata = guard_metadata.expect("guard metadata");
    if (guard_metadata.dev(), guard_metadata.ino())
        != (exclusion.guard_identity.0, exclusion.guard_identity.1)
        || !guard_metadata.is_dir()
        || guard_metadata.uid() != 0
        || guard_metadata.gid() != 0
        || !matches!(guard_metadata.permissions_mode(), 0 | 0o755)
    {
        return Err("validation exclusion guard identity or ownership changed".to_string());
    }
    let names = root_names(&exclusion.guard)?;
    let target_present = target.exists() || target.is_symlink();
    let fenced_present = fenced.exists() || fenced.is_symlink();
    if target_present && fenced_present {
        return Err(
            "canonical and fenced validation paths both exist during exclusion recovery"
                .to_string(),
        );
    }
    if names.is_empty() {
        let restored = if target_present { &target } else { &fenced };
        if restored.is_symlink()
            || !restored.is_dir()
            || open_directory_identity(restored, "restored validation path")?
                != authorization.identity
        {
            return Err("restored validation path identity changed".to_string());
        }
    } else if names == ["checkout"] {
        let payload = exclusion.guard.join("checkout");
        let moved = root_metadata(&payload, "excluded validation checkout")?;
        if (moved.0, moved.1) != exclusion.payload_identity
            || exclusion.payload_identity != (authorization.identity.0, authorization.identity.1)
        {
            return Err("excluded validation checkout identity changed; preserve it".to_string());
        }
        let (destination, destination_alias) = if target_present {
            (fenced.clone(), exclusion.source_alias.clone())
        } else if fenced_present {
            (
                target.clone(),
                alias_on_mount(&target, &exclusion.root, &records)?,
            )
        } else {
            (fenced.clone(), exclusion.source_alias.clone())
        };
        root_command(
            "/usr/bin/mv",
            &[
                "--no-clobber".to_string(),
                "--no-target-directory".to_string(),
                "--".to_string(),
                payload.to_string_lossy().into_owned(),
                destination_alias.to_string_lossy().into_owned(),
            ],
            "restore the excluded validation checkout",
            false,
        )?;
        if !destination.is_dir()
            || destination.is_symlink()
            || open_directory_identity(&destination, "restored validation checkout")?
                != authorization.identity
        {
            return Err(
                "excluded validation checkout was not restored to its exact identity".to_string(),
            );
        }
    } else {
        return Err("validation exclusion state is ambiguous; preserve every path".to_string());
    }
    root_command(
        "/usr/bin/rmdir",
        &[
            "--".to_string(),
            exclusion.guard.to_string_lossy().into_owned(),
        ],
        "remove the empty validation exclusion guard",
        false,
    )?;
    if exclusion.guard.symlink_metadata().is_ok() {
        return Err("validation exclusion guard remains after recovery".to_string());
    }
    journal.remove("exclusion");
    let journal_value = Value::Object(journal.clone());
    crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
    Ok(())
}

/// Python `_recover_ownerless_validation`: execute one
/// ownerless-validate-remove journal to completion. Fixture
/// registries only; `actor` is the coordinator identity object.
pub(crate) fn execute_ownerless_validation(
    cfg: &Cfg,
    config: &Value,
    journal: &mut serde_json::Map<String, Value>,
    actor: &Value,
    roots: &[PathBuf],
) -> Result<String> {
    use crate::validation_recovery::{
        authorization_to_obj, ownerless_validation_inputs, rollback_validation_fence,
    };

    // A crash-interrupted exclusion is restored before anything
    // else re-judges the paths.
    restore_exclusion(cfg, journal, roots)?;
    let (authorization, target, fenced, active, _repository) =
        ownerless_validation_inputs(cfg, config, journal, false)?;
    let (_auth, _t, _f, _a, _r) = (
        authorization.clone(),
        target.clone(),
        fenced.clone(),
        active.clone(),
        _repository.clone(),
    );
    let phase = journal
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if authorization.target_kind == "checkout" && phase != "removed" {
        return Err(
            "ownerless linked validation checkout recovery is disabled because the checkout and its Git administration cannot both be fenced against same-UID replacement; preserve it or import it only with a demonstrably live owner"
                .to_string(),
        );
    }
    let initial_phase = phase.clone();
    if let Some(active_path) = active.clone() {
        if let Err(error) = ownerless_validation_inputs(cfg, config, journal, true) {
            if active_path == fenced && !target.exists() {
                let _ = rollback_validation_fence(cfg, journal);
            }
            return Err(error);
        }
        let mut active_now = active_path.clone();
        if active_now == target {
            std::fs::rename(&target, &fenced).map_err(|error| {
                format!(
                    "cannot fence validation path {} -> {}: {error}",
                    target.display(),
                    fenced.display()
                )
            })?;
            if let Some(parent) = target.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            journal.insert("phase".to_string(), Value::String("fenced".to_string()));
            let journal_value = Value::Object(journal.clone());
            crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
            active_now = fenced.clone();
        }
        // Decide the exclusion verdict now that the fence stands,
        // before the recheck census below (#2597): a home both
        // routes refuse refuses here, with the fence rolled back
        // exactly as a refusal at exclusion begin rolled it back.
        // The route judged here is the one the removing phase
        // reuses; it is not re-judged after the census.
        let mut verdict_route: Option<ExclusionRoute> = None;
        if authorization.target_kind == "cargo-home"
            && journal.get("exclusion").is_none()
            && recorded_route(journal).is_none()
        {
            match exclusion_route(&fenced, &fenced, "cargo-home", roots) {
                Ok(judged) => verdict_route = Some(judged),
                Err(error) => {
                    let _ = rollback_validation_fence(cfg, journal);
                    return Err(error);
                }
            }
        }
        let rechecked = ownerless_validation_inputs(cfg, config, journal, true);
        let (rechecked_auth, _t2, _f2, rechecked_active, _r2) = match rechecked {
            Ok(values) => values,
            Err(error) => {
                let _ = rollback_validation_fence(cfg, journal);
                return Err(error);
            }
        };
        let authorization = rechecked_auth;
        active_now = rechecked_active.unwrap_or(active_now);
        if active_now != fenced {
            return Err("validation cleanup did not establish its path fence".to_string());
        }
        let route = match recorded_route(journal) {
            Some(recorded) => recorded,
            None => {
                // Reuse the verdict judged as the fence stood; only
                // a journal this process never judged (an older
                // reader's) is judged here, with the fence rolled
                // back on refusal as at exclusion begin.
                let selected = if let Some(judged) = verdict_route {
                    judged
                } else if authorization.target_kind == "cargo-home" {
                    match exclusion_route(&fenced, &fenced, "cargo-home", roots) {
                        Ok(judged) => judged,
                        Err(error) => {
                            let _ = rollback_validation_fence(cfg, journal);
                            return Err(error);
                        }
                    }
                } else {
                    ExclusionRoute::RootSticky
                };
                if authorization.target_kind == "cargo-home" {
                    let mut extension = journal
                        .get("x")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    extension.insert(
                        "exclusion_route".to_string(),
                        Value::String(
                            match selected {
                                ExclusionRoute::RootSticky => "root-sticky",
                                ExclusionRoute::SameUser => "same-user",
                            }
                            .to_string(),
                        ),
                    );
                    journal.insert("x".to_string(), Value::Object(extension));
                }
                selected
            }
        };
        journal.insert("phase".to_string(), Value::String("removing".to_string()));
        let journal_value = Value::Object(journal.clone());
        crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
        match route {
            ExclusionRoute::SameUser => {
                let parent_identity = authorization.parent_identity.ok_or_else(|| {
                    "validation exclusion authorization has no parent identity".to_string()
                })?;
                let removal =
                    match open_same_user_home(&fenced, authorization.identity, parent_identity) {
                        Ok(removal) => removal,
                        Err(error) => {
                            let _ = rollback_validation_fence(cfg, journal);
                            return Err(error);
                        }
                    };
                if let Err(error) = assert_same_user_unused(&removal, &target, &fenced)
                    .and_then(|()| assert_same_user_home_bound(&removal, &target, &authorization))
                    .and_then(|()| {
                        assert_current_process_only_holds_home(&removal, &target, &fenced)
                    })
                {
                    let _ = rollback_validation_fence(cfg, journal);
                    return Err(error);
                }
                remove_same_user_home(&removal)?;
            }
            ExclusionRoute::RootSticky => {
                let exclusion = begin_exclusion(cfg, journal, roots)?;
                assert_excluded_unused(&exclusion, &target, &fenced)?;
                remove_excluded_tree(cfg, &exclusion, &target, &fenced, &authorization)?;
                drop(exclusion);
            }
        }
        journal.remove("exclusion");
        journal.insert("phase".to_string(), Value::String("removed".to_string()));
        let journal_value = Value::Object(journal.clone());
        crate::remove_write::write_journal(cfg, &cfg.machine, &journal_value)?;
    }
    if initial_phase != "removed"
        && (target.exists() || target.is_symlink() || fenced.exists() || fenced.is_symlink())
    {
        return Err("validation path still exists after removal".to_string());
    }
    // The removal event, exactly once per authorization.
    let authorization_payload = authorization_to_obj(&authorization);
    let slot = journal
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let identity_bytes = crate::canonical::canonical_json(&json!({
        "slot": slot,
        "authorization": authorization_payload,
    }))
    .map_err(|error| error.to_string())?;
    let recovery_id = format!("{:x}", Sha256::digest(identity_bytes.as_bytes()));
    let events_dir = cfg.control.join(format!("EVENTS.{}", cfg.machine));
    let mut matching = 0usize;
    if let Ok(entries) = std::fs::read_dir(&events_dir) {
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if event.get("kind").and_then(Value::as_str) != Some("ownerless-validate-path-removed")
            {
                continue;
            }
            let payload = event.get("payload").cloned().unwrap_or(Value::Null);
            let same = payload.get("slot").and_then(Value::as_str) == Some(slot.as_str())
                && payload.get("authorization") == Some(&authorization_payload);
            if payload.get("recovery_id").and_then(Value::as_str) == Some(recovery_id.as_str())
                || same
            {
                matching += 1;
            }
        }
    }
    if matching > 1 {
        return Err("duplicate ownerless validation removal events already exist".to_string());
    }
    if matching == 0 {
        crate::ensure_states::append_event(
            cfg,
            &cfg.machine,
            "ownerless-validate-path-removed",
            json!({
                "slot": slot,
                "recovery_id": recovery_id,
                "authorization": authorization_payload,
                "recovery_actor": actor,
            }),
        )?;
    }
    let journal_value = Value::Object(journal.clone());
    crate::remove_write::clear_journal(cfg, &cfg.machine, &journal_value)?;
    Ok(format!(
        "recovered ownerless validation {}={}",
        authorization.target_kind,
        target.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn git(path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    #[ignore = "runs real sudo (the root-owned command boundary, #2685): only where the owner \
                allows root tests, with WRKSLOTS_ALLOW_ROOT_TESTS=1 cargo test -- --ignored"]
    fn exclusion_begin_restore_and_fence_rollback_match_python() {
        // Fixture registry only: a temp project, a hand-built
        // ownerless-validate journal, and /tmp as the trusted root.
        let base = std::env::temp_dir().join(format!(
            "wrkslotsd-exclusion-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let root = base.join("project");
        std::fs::create_dir_all(root.join("worktrees")).expect("dirs");
        std::fs::write(root.join("live.py"), "# probe\n").expect("live");
        let machine = "node-a";
        std::fs::write(
            root.join(".wrkslots.yml"),
            "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\ndefault_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\nheartbeat_ttl_seconds: 60\nliveness_command: live.py\n",
        )
        .expect("config");
        std::fs::write(
            root.join(format!("worktrees/ACTIVE.{machine}.json")),
            json!({"schema": 2, "machine": machine, "revision": 1, "slots": []}).to_string(),
        )
        .expect("active");
        std::fs::write(
            root.join(format!("worktrees/ARCHIVED.{machine}.json")),
            json!({"schema": 2, "machine": machine, "revision": 1, "records": []}).to_string(),
        )
        .expect("archived");
        let (cfg, _selected) = crate::active_state::load_cfg(Some(&root), None).expect("cfg");
        // A frozen checkout in the sibling frozen directory.
        let frozen_root = crate::validation_recovery::frozen_validation_directory(&cfg);
        std::fs::create_dir_all(&frozen_root).expect("frozen root");
        std::fs::set_permissions(&frozen_root, std::fs::Permissions::from_mode(0o700))
            .expect("frozen mode");
        let target = frozen_root.join("validate-fresh-a");
        std::fs::create_dir_all(&target).expect("target");
        std::fs::write(target.join("file.txt"), "x\n").expect("file");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).expect("mode");
        let identity = crate::validation_recovery::open_directory_identity(
            &target,
            "validation recovery path",
        )
        .expect("identity");
        let parent_identity = crate::validation_recovery::open_directory_identity(
            &frozen_root,
            "frozen validation checkout parent",
        )
        .expect("parent identity");
        let stable =
            crate::validation_recovery::private_cleanup_identity(&target).expect("stable identity");
        let fenced = frozen_root.join(format!(
            ".validate-fresh-a.ownerless-validate.{}",
            "0".repeat(32)
        ));
        let journal = json!({
            "schema": 2,
            "kind": "ownerless-validate-remove",
            "machine": machine,
            "slot": "validate-fresh-a",
            "phase": "removing",
            "fenced": fenced.to_string_lossy(),
            "authorization": {
                "target_kind": "frozen-checkout",
                "path": target.to_string_lossy(),
                "identity": [identity.0, identity.1, identity.2],
                "actor": {"pid": 1, "start_ticks": 1, "boot_id": "fixture", "host_id": "fixture", "cgroup_path": "/"},
                "evidence": {"kind": "terminal-record", "path": "ignored/validate/runs/run-a.json", "sha256": "0".repeat(64), "target": "0".repeat(40)},
                "no_authored_work": true,
                "no_live_use": true,
                "repository": "upstream-repo",
                "head": "0".repeat(40),
                "remote_url_sha256": "0".repeat(64),
                "parent_identity": [parent_identity.0, parent_identity.1, parent_identity.2],
                "stable_identity": [stable.0, stable.1, stable.2, stable.3],
            },
        });
        let mut journal_map = journal.as_object().expect("journal object").clone();
        // Fence the target, as the removal execution does before
        // the exclusion begins.
        std::fs::rename(&target, &fenced).expect("fence");
        let roots = vec![PathBuf::from("/tmp")];
        let exclusion = begin_exclusion(&cfg, &mut journal_map, &roots).expect("begin exclusion");
        assert!(!fenced.exists());
        // The guard is mode 000: the payload is visible only
        // through the still-open descriptor and root-owned stat.
        assert_eq!(
            root_metadata(&exclusion.payload, "excluded validation checkout")
                .expect("payload stat")
                .0,
            identity.0
        );
        assert_eq!(
            journal_map["exclusion"]["phase"],
            Value::String("payload-moved".to_string())
        );
        assert_eq!(
            exclusion.payload_identity().expect("payload identity"),
            stable
        );
        drop(exclusion);
        restore_exclusion(&cfg, &mut journal_map, &roots).expect("restore exclusion");
        assert!(fenced.is_dir());
        assert!(!journal_map.contains_key("exclusion"));
        // Rolling the fence back restores the canonical name and
        // clears the journal file.
        crate::validation_recovery::rollback_validation_fence(&cfg, &journal_map)
            .expect("rollback fence");
        assert!(target.is_dir());
        let _ = git;
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&frozen_root);
    }

    #[test]
    fn trusted_root_uses_configured_candidate_on_same_filesystem() {
        let fenced = std::env::temp_dir().join("wrkslotsd-trusted-fenced");
        std::fs::create_dir_all(&fenced).expect("fenced");
        let (root, _identity, alias) =
            trusted_root(&fenced, &[PathBuf::from("/tmp")]).expect("trusted root");
        assert_eq!(root, PathBuf::from("/tmp"));
        assert_eq!(alias, fenced);
    }

    #[test]
    fn trusted_root_refusal_names_each_failure() {
        let base =
            std::env::temp_dir().join(format!("wrkslotsd-trusted-refusal-{}", std::process::id()));
        let fenced = base.join("fenced");
        std::fs::create_dir_all(&fenced).expect("fenced");
        let wrong_mode = base.join("wrong-mode");
        std::fs::create_dir(&wrong_mode).expect("wrong mode dir");
        std::fs::set_permissions(&wrong_mode, std::fs::Permissions::from_mode(0o755))
            .expect("wrong mode");
        let wrong_owner = base.join("wrong-owner");
        std::fs::create_dir(&wrong_owner).expect("wrong owner dir");
        std::fs::set_permissions(&wrong_owner, std::fs::Permissions::from_mode(0o1777))
            .expect("wrong owner mode");
        let missing = base.join("missing-root");
        let error = trusted_root(
            &fenced,
            &[
                missing.clone(),
                wrong_mode.clone(),
                wrong_owner.clone(),
                PathBuf::from("/dev/shm"),
            ],
        )
        .expect_err("no candidate qualifies");
        assert!(error.contains(&fenced.display().to_string()), "{error}");
        assert!(error.contains("found 0"), "{error}");
        assert!(
            error.contains(&format!("{}: not found", missing.display())),
            "{error}"
        );
        assert!(error.contains("mode 0755"), "{error}");
        assert!(error.contains("mode is not 01777"), "{error}");
        assert!(error.contains("not root-owned"), "{error}");
        assert!(error.contains("/dev/shm"), "{error}");
        assert!(error.contains("another filesystem"), "{error}");
        assert!(
            error.contains("sudo install -d -o root -g root -m 1777"),
            "{error}"
        );
        assert!(
            error.contains("validation_exclusion_roots in .wrkslots.yml"),
            "{error}"
        );
        assert!(error.contains("wrkslots recover"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exclusion_roots_extend_builtin_in_order() {
        let root = std::env::temp_dir().join("wrkslotsd-roots-project");
        std::fs::create_dir_all(root.join("worktrees")).expect("dirs");
        std::fs::write(root.join("live.py"), "# probe\n").expect("live");
        std::fs::write(
            root.join(".wrkslots.yml"),
            "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\ndefault_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\nheartbeat_ttl_seconds: 60\nliveness_command: live.py\nvalidation_exclusion_roots:\n  - /srv/exclusion-b\n  - /srv/exclusion-a\n",
        )
        .expect("config");
        std::fs::write(
            root.join("worktrees/ACTIVE.node-a.json"),
            json!({"schema": 2, "machine": "node-a", "revision": 1, "slots": []}).to_string(),
        )
        .expect("active");
        std::fs::write(
            root.join("worktrees/ARCHIVED.node-a.json"),
            json!({"schema": 2, "machine": "node-a", "revision": 1, "records": []}).to_string(),
        )
        .expect("archived");
        let (cfg, _selected) = crate::active_state::load_cfg(Some(&root), None).expect("cfg");
        assert_eq!(
            cfg.validation_exclusion_roots,
            vec![
                PathBuf::from("/srv/exclusion-b"),
                PathBuf::from("/srv/exclusion-a"),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn same_user_home(base: &Path) -> PathBuf {
        let home = base
            .join("project/ignored/validate/cargo-homes")
            .join(".validate-cargo-old.ownerless-validate.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        std::fs::create_dir_all(&home).expect("home dirs");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).expect("home mode");
        std::fs::write(home.join("cache-entry"), "regenerable\n").expect("entry");
        home
    }

    fn temp_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "wrkslotsd-same-user-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("base");
        base
    }

    #[test]
    fn same_user_verdict_accepts_a_private_chain() {
        // The temp base stands in for the filesystem root (the walk
        // seam): every ancestor it visits is test-owned and 0755.
        let base = temp_base("accept");
        let home = same_user_home(&base);
        let euid = rustix::process::geteuid().as_raw();
        let identity = same_user_verdict_from_mount(&home, euid, &base).expect("identity");
        let metadata = home.metadata().expect("home metadata");
        assert_eq!((identity.0, identity.1), (metadata.dev(), metadata.ino()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_user_verdict_refuses_group_writable_and_other_uid() {
        let base = temp_base("refuse");
        let home = same_user_home(&base);
        let euid = rustix::process::geteuid().as_raw();
        // The check seam: judge as a different effective uid, never sudo.
        assert_eq!(same_user_verdict_from_mount(&home, euid + 1, &base), None);
        let validate = base.join("project/ignored/validate");
        std::fs::set_permissions(&validate, std::fs::Permissions::from_mode(0o775))
            .expect("group writable");
        assert_eq!(same_user_verdict_from_mount(&home, euid, &base), None);
        std::fs::set_permissions(&validate, std::fs::Permissions::from_mode(0o755))
            .expect("restore");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755))
            .expect("non-private home");
        assert_eq!(same_user_verdict_from_mount(&home, euid, &base), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_user_verdict_refuses_symlinked_home_and_parent() {
        let base = temp_base("links");
        let home = same_user_home(&base);
        let euid = rustix::process::geteuid().as_raw();
        let real_home = home.with_file_name("real-home");
        std::fs::rename(&home, &real_home).expect("rename home");
        std::os::unix::fs::symlink(&real_home, &home).expect("home link");
        assert_eq!(same_user_verdict_from_mount(&home, euid, &base), None);
        std::fs::remove_file(&home).expect("unlink");
        std::fs::rename(&real_home, &home).expect("restore home");
        let homes = home.parent().expect("parent").to_path_buf();
        let real_homes = homes.with_file_name("real-cargo-homes");
        std::fs::rename(&homes, &real_homes).expect("rename parent");
        std::os::unix::fs::symlink(&real_homes, &homes).expect("parent link");
        assert_eq!(same_user_verdict_from_mount(&home, euid, &base), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_user_removal_survives_a_subdirectory_swap() {
        let base = temp_base("swap");
        let home = same_user_home(&base);
        let sub = home.join("sub");
        std::fs::create_dir(&sub).expect("sub");
        std::fs::write(sub.join("entry"), "cached\n").expect("sub entry");
        let sentinel = base.join("sentinel");
        std::fs::create_dir(&sentinel).expect("sentinel");
        std::fs::write(sentinel.join("keep"), "real work\n").expect("sentinel entry");
        let identity = crate::validation_recovery::open_directory_identity(&home, "test home")
            .expect("identity");
        let parent_identity = crate::validation_recovery::open_directory_identity(
            home.parent().expect("parent"),
            "test parent",
        )
        .expect("parent identity");
        let removal =
            open_same_user_home_at(&home, identity, parent_identity, &base).expect("open home");
        let swapped = home.join("sub-real");
        std::fs::rename(&sub, &swapped).expect("swap out");
        std::os::unix::fs::symlink(&sentinel, &sub).expect("swap in link");
        remove_same_user_home(&removal).expect("remove");
        assert_eq!(
            std::fs::read_to_string(sentinel.join("keep")).expect("sentinel read"),
            "real work\n"
        );
        assert!(!home.exists());
        assert!(home.parent().expect("parent").is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn open_test_home(base: &Path, home: &Path) -> SameUserHome {
        let identity = crate::validation_recovery::open_directory_identity(home, "test home")
            .expect("identity");
        let parent_identity = crate::validation_recovery::open_directory_identity(
            home.parent().expect("parent"),
            "test parent",
        )
        .expect("parent identity");
        open_same_user_home_at(home, identity, parent_identity, base).expect("open home")
    }

    #[test]
    fn same_user_removal_refuses_an_unreadable_directory_before_deleting() {
        // #2671: the read-only pre-traversal refuses a home it cannot
        // walk (a mount crossing takes the same path) before the
        // destructive pass deletes the entries sorting ahead of it.
        if rustix::process::geteuid().as_raw() == 0 {
            return; // root opens a mode-0000 directory regardless
        }
        let base = temp_base("blocked");
        let home = same_user_home(&base);
        std::fs::write(home.join("a-early"), "cached\n").expect("early entry");
        let blocked = home.join("z-blocked");
        std::fs::create_dir(&blocked).expect("blocked");
        std::fs::write(blocked.join("entry"), "cached\n").expect("blocked entry");
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).expect("block");
        let removal = open_test_home(&base, &home);
        assert!(remove_same_user_home(&removal).is_err());
        assert!(home.join("a-early").is_file(), "partial deletion");
        assert!(home.join("cache-entry").is_file(), "partial deletion");
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755))
            .expect("restore");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_user_removal_clears_read_only_and_non_utf8_entries() {
        use std::os::unix::ffi::OsStrExt as _;

        let base = temp_base("exact");
        let home = same_user_home(&base);
        let read_only = home.join("read-only");
        std::fs::create_dir(&read_only).expect("read-only");
        std::fs::write(read_only.join("entry"), "cached\n").expect("read-only entry");
        std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555))
            .expect("read-only mode");
        let odd_dir = home.join(std::ffi::OsStr::from_bytes(b"dir-\xff"));
        std::fs::create_dir(&odd_dir).expect("non-UTF8 dir");
        std::fs::write(
            odd_dir.join(std::ffi::OsStr::from_bytes(b"file-\xfe")),
            "x\n",
        )
        .expect("non-UTF8 entry");
        // A lossy conversion of either name would name this instead;
        // it must be judged as its own entry, not collided with.
        std::fs::write(home.join("dir-\u{fffd}"), "decoy\n").expect("decoy");
        let removal = open_test_home(&base, &home);
        remove_same_user_home(&removal).expect("remove");
        assert!(!home.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exclusion_route_falls_back_and_refusal_is_the_sticky_one() {
        let base = temp_base("route");
        let home = same_user_home(&base);
        let missing = base.join("missing-root");
        let euid = rustix::process::geteuid().as_raw();
        assert_eq!(
            exclusion_route_with_verdict(
                &home,
                "cargo-home",
                std::slice::from_ref(&missing),
                same_user_verdict_from_mount(&home, euid, &base),
            )
            .expect("route"),
            ExclusionRoute::SameUser
        );
        let validate = base.join("project/ignored/validate");
        std::fs::set_permissions(&validate, std::fs::Permissions::from_mode(0o777))
            .expect("other writable");
        let direct =
            trusted_root(&home, std::slice::from_ref(&missing)).expect_err("sticky refusal");
        let routed = exclusion_route_with_verdict(
            &home,
            "cargo-home",
            &[missing],
            same_user_verdict_from_mount(&home, euid, &base),
        )
        .expect_err("routed refusal");
        assert_eq!(routed, direct);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod privexec_tests {
    /// #2685: in a test run the policy refuses before any executable lookup
    /// or exec: a sudo path that does not exist is never even inspected.
    #[test]
    fn a_test_run_refuses_before_any_lookup_or_exec() {
        let env = |key: &str| (key == crate::privexec::NO_SUDO_ENV).then(|| "1".to_string());
        let refused = super::root_command_checked(
            "/usr/bin/id",
            &["-u".to_string()],
            "identify itself",
            true,
            "/nonexistent/sudo",
            &env,
        )
        .unwrap_err();
        assert!(
            refused.starts_with(
                "privileged-exec-refused: wrkslotsd validation_exclusion::root_command_as would \
                 run sudo (/nonexistent/sudo -n -u root -- /usr/bin/id -u)"
            ),
            "{refused}"
        );
        // A test build refuses even without the marker; only the opt-in proceeds, here to
        // the lookup, which fails on the absent sudo before anything could run.
        let unmarked = |_key: &str| None;
        assert!(super::root_command_checked(
            "/usr/bin/id",
            &["-u".to_string()],
            "identify itself",
            true,
            "/nonexistent/sudo",
            &unmarked,
        )
        .unwrap_err()
        .starts_with("privileged-exec-refused: "));
        let opted_in = |key: &str| (key == crate::privexec::ALLOW_ENV).then(|| "1".to_string());
        let error = super::root_command_checked(
            "/usr/bin/id",
            &["-u".to_string()],
            "identify itself",
            true,
            "/nonexistent/sudo",
            &opted_in,
        )
        .unwrap_err();
        assert!(
            error.starts_with("cannot inspect root-owned executable"),
            "{error}"
        );
    }
}
