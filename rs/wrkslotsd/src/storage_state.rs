//! Registry storage inconsistency parity (filesystem scope).
//!
//! Reproduces the filesystem half of the existing storage diagnosis:
//! slot-directory presence and safety, nested checkout entries, and
//! managed-directory enumeration. Git worktree registration/identity
//! checks live in the git storage diagnosis. An image-backed slot
//! whose image is not mounted reports `image-not-mounted` and is not
//! inspected further. Read-only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{load_cfg, parse_state_ordered_unguarded, Cfg};
use crate::global_state::discover_machines;

type Result<T> = std::result::Result<T, String>;

#[allow(clippy::too_many_arguments)]
fn note(
    kind: &str,
    scope: &str,
    slot: Option<&str>,
    slot_type: Option<&str>,
    machine: Option<&str>,
    checkout: Option<&str>,
    detail: String,
    remedy: &str,
) -> Value {
    json!({
        "kind": kind,
        "scope": scope,
        "slot": slot,
        "slot_type": slot_type,
        "machine": machine,
        "checkout": checkout,
        "detail": detail,
        "remedy": remedy,
    })
}

/// Format a filesystem name the way Python's `!r` formats a string.
pub(crate) fn py_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut output = String::new();
    output.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            ch if ch == quote => {
                output.push('\\');
                output.push(ch);
            }
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if (ch as u32) < 0x20 || (ch as u32) == 0x7f => {
                output.push_str(&format!("\\x{:02x}", ch as u32));
            }
            ch => output.push(ch),
        }
    }
    output.push(quote);
    output
}

pub(crate) fn managed_root(cfg: &Cfg) -> PathBuf {
    if cfg
        .worktrees
        .file_name()
        .is_some_and(|name| name == "slots")
    {
        cfg.worktrees
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    } else {
        cfg.worktrees.clone()
    }
}

/// Python `_validate_slots_directory` (#2698): the configured root
/// when set, else `<managed worktrees root>/validate`.
pub(crate) fn validate_slots_directory_pub(cfg: &Cfg) -> PathBuf {
    if let Some(root) = &cfg.validate_root {
        return root.clone();
    }
    managed_root(cfg).join("validate")
}

/// Python `_legacy_validate_slots_directory` (#2698).
pub(crate) fn legacy_validate_slots_directory(cfg: &Cfg) -> PathBuf {
    managed_root(cfg).join("validate")
}

pub(crate) fn slot_root(cfg: &Cfg, slot_type: &str) -> PathBuf {
    if slot_type == "validate" {
        validate_slots_directory_pub(cfg)
    } else {
        cfg.worktrees.clone()
    }
}

/// Every root a slot census enumerates (#2698): agent, then legacy
/// validate, then the configured validate root when set and distinct.
/// Order is load-bearing where findings stable-sort without detail.
/// New-slot creation still uses `slot_root`.
pub(crate) fn slot_census_roots(cfg: &Cfg) -> Vec<(String, PathBuf)> {
    let legacy = legacy_validate_slots_directory(cfg);
    let mut roots = vec![
        ("agent".to_string(), cfg.worktrees.clone()),
        ("validate".to_string(), legacy.clone()),
    ];
    if let Some(root) = &cfg.validate_root {
        if *root != legacy {
            roots.push(("validate".to_string(), root.clone()));
        }
    }
    roots
}

/// Whether `path` is validation storage itself, never an agent slot
/// (#2698): any validate census root, or the in-image
/// `worktrees/validate` directory of the `worktrees/slots` layout.
pub(crate) fn is_validate_storage_entry(cfg: &Cfg, path: &Path) -> bool {
    path == cfg.worktrees.join("validate")
        || slot_census_roots(cfg)
            .iter()
            .any(|(slot_type, root)| slot_type == "validate" && root == path)
}

/// Why an image-backed slot's image is not mounted at `slot_path`, or None.
///
/// Mirrors the Python `_unmounted_slot_image` and `slotimage` record /
/// mount-state validation: a corrupt or misplaced image record refuses
/// (never silently "not image-backed"), and a mount counts only when it
/// provably holds this slot's own image file — an unrelated filesystem
/// or a bind of part of one at the slot path still refuses, because the
/// empty mount point resolves Git to the enclosing repository.
pub(crate) fn unmounted_image_detail(
    cfg: &Cfg,
    slot: &str,
    slot_type: &str,
    slot_path: &Path,
) -> Option<String> {
    let image_dir = cfg.control.join("slot-images").join(slot_type).join(slot);
    let record_path = image_dir.join("IMAGE.json");
    if record_path.symlink_metadata().is_err() {
        return None;
    }
    let (phase, location) = match load_image_record(cfg, &record_path, slot, slot_type) {
        Ok(record) => record,
        Err(message) => {
            return Some(format!(
                "cannot read the slot image record of {slot}: {message}"
            ));
        }
    };
    if phase != "ready" && phase != "discarding-stale-copy" {
        return None;
    }
    if Path::new(&location) != slot_path {
        return None;
    }
    let slot_image = image_dir.join("slot.img");
    let (state, detail) = mount_state(&slot_image, Path::new(&location));
    if state == "kernel" || state == "fuse" {
        return None;
    }
    if phase == "discarding-stale-copy" {
        let held = still_attached_labels(&slot_image);
        return Some(format!(
            "no Git check, salvage or repair runs against {}, which is an unmounted image's mount point: slot image {} was unmounted while a stale copy of it was being discarded{}; it is not mounted again: a mount would reuse a loop device that may hold the stale file system, and a stale copy released after the host's own file system may have written its old metadata into the image. remedy: stop the processes whose mount table holds that device; once no loop device holds the image, check the image file (e2fsck -fn) and run 'wrkslots image mount --coordinator-authorized', which mounts it from the file only",
            slot_path.display(),
            slot_image.display(),
            if held.is_empty() {
                String::new()
            } else {
                format!(", and {} still holds it", held.join(", "))
            },
        ));
    }
    Some(format!(
        "slot image {} is not mounted at {} ({detail}); no Git check, salvage or repair runs against an unmounted image's mount point. remedy: run 'wrkslots image mount' and resolve what it reports",
        slot_image.display(),
        slot_path.display()
    ))
}

/// Validate one IMAGE.json the way `slotimage.read_record` does,
/// returning (phase, location) or the oracle's refusal text.
fn load_image_record(
    cfg: &Cfg,
    record_path: &Path,
    slot: &str,
    slot_type: &str,
) -> std::result::Result<(String, String), String> {
    let text = std::fs::read_to_string(record_path)
        .map_err(|error| format!("cannot read slot image record {record_path:?}: {error}"))?;
    let image: Value = serde_json::from_str(&text)
        .map_err(|error| format!("cannot read slot image record {record_path:?}: {error}"))?;
    if !image.is_object() {
        return Err(format!(
            "slot image record {} is not an object",
            record_path.display()
        ));
    }
    let schema = image.get("schema").unwrap_or(&Value::Null);
    if schema.as_str() != Some("wrkslots-slot-image/v1") {
        let shown = match schema {
            Value::String(text) => format!("'{text}'"),
            Value::Null => "None".to_string(),
            other => other.to_string(),
        };
        return Err(format!(
            "slot image record {} has unsupported schema {shown}",
            record_path.display()
        ));
    }
    let field_str = |key: &str| -> std::result::Result<String, String> {
        image
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                format!(
                    "slot image record {} has an invalid '{key}'",
                    record_path.display()
                )
            })
    };
    let record_slot = field_str("slot")?;
    let record_type = field_str("slot_type")?;
    if record_slot != slot || record_type != slot_type {
        return Err(format!(
            "slot image record {} names another slot ({record_type}/{record_slot})",
            record_path.display()
        ));
    }
    for key in ["ceiling_bytes", "state_ceiling_bytes"] {
        if image.get(key).and_then(Value::as_i64).is_none() {
            return Err(format!(
                "slot image record {} has an invalid '{key}'",
                record_path.display()
            ));
        }
    }
    for key in ["backend", "created_at", "phase"] {
        field_str(key)?;
    }
    let location = field_str("location")?;
    if !Path::new(&location).is_absolute() {
        return Err(format!(
            "slot image record {} has a relative location",
            record_path.display()
        ));
    }
    // The oracle builds a Path (collapsing `.` and duplicate
    // separators at construction) and refuses when normpath still
    // differs — in practice a recorded `..` segment.
    if location.split('/').any(|segment| segment == "..") {
        return Err(format!(
            "slot image record {} has a non-canonical location {location}",
            record_path.display()
        ));
    }
    // Both validation bases (#2698), as Python's registered layout:
    // an image at the other root loads, then the caller compares it
    // with the row's own slot path.
    let candidates = crate::active_state::image_slot_candidates(cfg, slot_type, slot)?;
    if !crate::image_record::image_location_allowed(
        Path::new(&location),
        slot,
        &candidates,
        record_path.parent().and_then(Path::parent),
    ) {
        return Err(format!(
            "slot image record {} places slot {slot_type}/{slot} at {location}, not at {}; refusing to mount or remove anything there",
            record_path.display(),
            crate::image_record::image_candidates_text(&candidates)
        ));
    }
    Ok((field_str("phase")?, location))
}

fn normalize_absolute(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) struct MountEntry {
    mount_point: String,
    fstype: String,
    source: String,
    device: String,
    root: String,
}

fn mount_entries() -> std::result::Result<Vec<MountEntry>, String> {
    if in_coordinator_box() {
        // The host mount table is read through the user manager by the
        // Python edition; from inside the box this reader can only see
        // a box-private copy, so fail closed as unverifiable rather
        // than trust a stale mount.
        return Err(
            "the host mount table is not readable from inside a coordinator box".to_string(),
        );
    }
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("cannot read /proc/self/mountinfo: {error}"))?;
    Ok(parse_mountinfo(&text))
}

fn in_coordinator_box() -> bool {
    match std::env::var("WRKSLOTS_SANDBOX").as_deref() {
        Ok("userns") | Ok("root") => std::env::var_os("WRKSLOTS_BOX").is_some(),
        _ => false,
    }
}

fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left_fields: Vec<&str> = left.split_whitespace().collect();
        let right_fields: Vec<&str> = right.split_whitespace().collect();
        if left_fields.len() < 5 || right_fields.len() < 2 {
            continue;
        }
        entries.push(MountEntry {
            mount_point: unescape_mount_field(left_fields[4]),
            fstype: right_fields[0].to_string(),
            source: unescape_mount_field(right_fields[1]),
            device: left_fields[2].to_string(),
            root: unescape_mount_field(left_fields[3]),
        });
    }
    entries
}

fn unescape_mount_field(field: &str) -> String {
    field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// ENOTCONN (107) and EIO (5): a FUSE mount whose server is gone
/// (#1802). The entry stays in the mount table, but every lookup
/// through it fails; slave copies persist per mount namespace, so one
/// slot's dead Eden mount must not refuse other slots' commands.
pub(crate) fn is_dead_mount_errno(errno: Option<i32>) -> bool {
    matches!(errno, Some(107) | Some(5))
}

/// The deepest `fuse*` mount point in `entries` at or above `path`,
/// when the stat of `path` failed with a dead-mount errno; the pure
/// core of [`dead_mount_at`], testable on fixture tables.
pub(crate) fn dead_mount_point(
    path: &Path,
    entries: &[MountEntry],
    stat_errno: Option<i32>,
) -> Option<PathBuf> {
    if !is_dead_mount_errno(stat_errno) {
        return None;
    }
    entries
        .iter()
        .filter(|entry| entry.fstype.starts_with("fuse"))
        .map(|entry| PathBuf::from(&entry.mount_point))
        .filter(|point| path.starts_with(point))
        .max_by_key(|point| point.components().count())
}

/// Control-directory entries that hold wrkslots storage or locks rather
/// than being slots (Python's `_REPRESENTATION_DIRECTORIES`): the disk
/// images, the box's per-slot private state, the default local salvage
/// bundles, the removal proof mirrors (#2449), the writer-warming
/// permits (#2835), and the declared-output and warm-slot records
/// (#3341, #3343). In the nested layout they sit beside the slot
/// directories, so every slot-root scan must skip them.
pub(crate) const REPRESENTATION_DIRECTORIES: [&str; 8] = [
    "slot-images",
    "slot-state",
    "box-state",
    "wrkslots-salvage",
    "proof-mirrors",
    "warming-permits",
    "outputs",
    "warm",
];

/// Bound on one dead-mount probe. A live mount answers at once; a
/// hung FUSE server can hold a plain stat in the kernel
/// indefinitely, which no lifecycle command may wait on (#1802).
const DEAD_MOUNT_PROBE: std::time::Duration = std::time::Duration::from_secs(5);

/// Which probe child to run; the hang value is a test seam.
fn dead_mount_probe_command(path: &Path) -> std::process::Command {
    if std::env::var_os("WRKSLOTSD_TEST_DEAD_MOUNT_PROBE").is_some_and(|value| value == "hang") {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("3600");
        return command;
    }
    let mut command = std::process::Command::new("/usr/bin/stat");
    command
        .args(["--format=%d", "--"])
        .arg(path)
        .env("LC_ALL", "C");
    command
}

enum DeadMountProbe {
    /// The stat answered in time (Some errno on failure).
    Answered(Option<i32>),
    /// The probe child was abandoned at the bound.
    TimedOut,
    /// The probe could not run at all.
    Unavailable,
}

fn probe_dead_mount(path: &Path) -> DeadMountProbe {
    use std::io::Read as _;
    let spawned = dead_mount_probe_command(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(_) => return DeadMountProbe::Unavailable,
    };
    let deadline = std::time::Instant::now() + DEAD_MOUNT_PROBE;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => {
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                let errno = if stderr.contains("Transport endpoint is not connected") {
                    Some(107)
                } else if stderr.contains("Input/output error") {
                    Some(5)
                } else if child.id() > 0 && stderr.contains("No such file or directory") {
                    Some(2)
                } else {
                    None
                };
                // Exit 0 carries no stderr: the stat answered.
                return DeadMountProbe::Answered(if stderr.is_empty() { None } else { errno });
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    // Abandon, never wait: a child stuck in an
                    // uninterruptible stat ignores the kill until
                    // the kernel answers, and waiting would block.
                    let _ = child.kill();
                    return DeadMountProbe::TimedOut;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return DeadMountProbe::Unavailable,
        }
    }
}

/// The dead FUSE mount point responsible for a failed stat of
/// `path` in this process's mount table, or None. The stat runs in
/// a short-lived child process abandoned at the bound: no thread
/// of this process ever waits on a stat that may sit in the kernel
/// uninterruptibly, and the process still exits on time. A timeout
/// counts as dead, because a mount that cannot answer within the
/// bound is unusable storage either way.
pub(crate) fn dead_mount_at(path: &Path) -> Option<PathBuf> {
    let errno = match probe_dead_mount(path) {
        DeadMountProbe::Answered(errno) => {
            if !is_dead_mount_errno(errno) {
                return None;
            }
            errno
        }
        DeadMountProbe::TimedOut => Some(107),
        DeadMountProbe::Unavailable => return None,
    };
    let entries = mount_entries().ok()?;
    dead_mount_point(path, &entries, errno)
}

/// The finding text for one dead mount, naming its owning slot.
pub(crate) fn dead_mount_detail(point: &Path, slot: Option<&str>) -> String {
    format!(
        "dead FUSE entry at {}, owning slot {}",
        point.display(),
        slot.unwrap_or("unknown")
    )
}

pub(crate) fn dead_mount_remedy(point: &Path) -> String {
    format!(
        "unmount the dead FUSE entry at {} from this mount namespace (or restart the sandbox that holds the slave copy), then rerun; the entry belongs to its owning slot's lifecycle, so no other slot's command repairs or removes it",
        point.display()
    )
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

fn image_uuid(image_file: &Path) -> Option<[u8; 16]> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(image_file).ok()?;
    file.seek(SeekFrom::Start(1024)).ok()?;
    let mut block = [0_u8; 0x78];
    file.read_exact(&mut block).ok()?;
    if u16::from_le_bytes([block[0x38], block[0x39]]) != 0xEF53 {
        return None;
    }
    let mut uuid = [0_u8; 16];
    uuid.copy_from_slice(&block[0x68..0x78]);
    Some(uuid)
}

fn uuid_fsid(uuid: &[u8; 16]) -> u64 {
    let low = u64::from_le_bytes(uuid[0..8].try_into().expect("uuid low half"));
    let high = u64::from_le_bytes(uuid[8..16].try_into().expect("uuid high half"));
    low ^ high
}

fn uuid_text(uuid: &[u8; 16]) -> String {
    let hex: String = uuid.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn parse_device(text: &str) -> Option<u64> {
    let (major, minor) = text.split_once(':')?;
    if !major.chars().all(|ch| ch.is_ascii_digit()) || !minor.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    let major: u32 = major.parse().ok()?;
    let minor: u32 = minor.parse().ok()?;
    Some(make_device(major, minor))
}

/// Linux device-number encoding (the `makedev`/`major`/`minor`
/// macros) as pure arithmetic, so no unsafe libc calls are needed.
fn make_device(major: u32, minor: u32) -> u64 {
    let major = major as u64;
    let minor = minor as u64;
    ((major & 0xffff_f000) << 32)
        | ((major & 0xfff) << 8)
        | ((minor & 0xfff_ff00) << 12)
        | (minor & 0xff)
}

fn device_major(device: u64) -> u32 {
    (((device >> 32) & 0xffff_f000) | ((device >> 8) & 0xfff)) as u32
}

fn device_minor(device: u64) -> u32 {
    (((device >> 12) & 0xfff_ff00) | (device & 0xff)) as u32
}

fn mounted_fsid(path: &Path, device: u64) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).ok()?;
    if meta.dev() != device || meta.ino() != 2 {
        return None;
    }
    rustix::fs::statvfs(path).ok().map(|stat| stat.f_fsid)
}

struct LoopEvidence {
    name: String,
    backing: String,
    deleted: bool,
    file_identity: Option<(u64, u64)>,
    fsid: Option<u64>,
    udev_uuid: Option<String>,
}

fn loop_evidence(entries: &[MountEntry]) -> std::collections::BTreeMap<u64, LoopEvidence> {
    let mut places: std::collections::BTreeMap<u64, Vec<String>> =
        std::collections::BTreeMap::new();
    for entry in entries {
        if entry.root != "/" {
            continue;
        }
        if let Some(number) = parse_device(&entry.device) {
            if device_major(number) == 7 {
                places
                    .entry(number)
                    .or_default()
                    .push(entry.mount_point.clone());
            }
        }
    }
    let mut found = std::collections::BTreeMap::new();
    let Ok(blocks) = std::fs::read_dir("/sys/block") else {
        return found;
    };
    for entry in blocks.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(digits) = name.strip_prefix("loop") else {
            continue;
        };
        if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let base = entry.path();
        let Ok(backing_raw) = std::fs::read_to_string(base.join("loop/backing_file")) else {
            continue;
        };
        let backing = backing_raw
            .strip_suffix('\n')
            .unwrap_or(&backing_raw)
            .to_string();
        let Ok(dev_text) = std::fs::read_to_string(base.join("dev")) else {
            continue;
        };
        let Some(number) = parse_device(dev_text.trim()) else {
            continue;
        };
        let deleted = backing.ends_with(" (deleted)");
        let mut fsid = None;
        for place in places.get(&number).into_iter().flatten() {
            if let Some(value) = mounted_fsid(Path::new(place), number) {
                fsid = Some(value);
                break;
            }
        }
        found.insert(
            number,
            LoopEvidence {
                name: format!("/dev/{name}"),
                deleted,
                file_identity: if deleted {
                    None
                } else {
                    file_identity(Path::new(&backing))
                },
                fsid,
                udev_uuid: udev_uuid(number),
                backing,
            },
        );
    }
    found
}

fn udev_uuid(device: u64) -> Option<String> {
    let major = device_major(device);
    let minor = device_minor(device);
    let text = std::fs::read_to_string(format!("/run/udev/data/b{major}:{minor}")).ok()?;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("E:ID_FS_UUID=") {
            let cleaned: String = value
                .trim()
                .to_lowercase()
                .chars()
                .filter(|ch| *ch != '-')
                .collect();
            if cleaned.len() != 32 || !cleaned.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return None;
            }
            let mut bytes = [0_u8; 16];
            for index in 0..16 {
                bytes[index] = u8::from_str_radix(&cleaned[index * 2..index * 2 + 2], 16).ok()?;
            }
            return Some(uuid_text(&bytes));
        }
    }
    None
}

fn carries(
    evidence: &LoopEvidence,
    identity: Option<(u64, u64)>,
    uuid: Option<&[u8; 16]>,
) -> Option<bool> {
    if let (Some(fsid), Some(uuid)) = (evidence.fsid, uuid) {
        return Some(fsid == uuid_fsid(uuid));
    }
    if evidence.deleted {
        return Some(false);
    }
    if identity.is_some() && evidence.file_identity == identity {
        return Some(true);
    }
    if let (Some(udev), Some(uuid)) = (&evidence.udev_uuid, uuid) {
        return Some(*udev == uuid_text(uuid));
    }
    None
}

pub(crate) fn still_attached_labels(image_file: &Path) -> Vec<String> {
    let Ok(entries) = mount_entries() else {
        return Vec::new();
    };
    let identity = file_identity(image_file);
    let uuid = image_uuid(image_file);
    loop_evidence(&entries)
        .into_iter()
        .filter(|(_number, evidence)| carries(evidence, identity, uuid.as_ref()) == Some(true))
        .map(|(number, evidence)| {
            format!(
                "{} ({}:{})",
                evidence.name,
                device_major(number),
                device_minor(number)
            )
        })
        .collect()
}

/// `os.path.normpath` for a POSIX path string, as the Python image
/// reader applies it (a leading `//` is preserved, `///` is not).
pub(crate) fn py_normpath(text: &str) -> String {
    if text.is_empty() {
        return ".".to_string();
    }
    let prefix = if text.starts_with("///") && !text.starts_with("////") {
        "/"
    } else if text.starts_with("//") {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if joined.is_empty() {
        if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        }
    } else {
        format!("{prefix}{joined}")
    }
}

fn image_finding(
    kind: &str,
    scope: &str,
    slot: Option<&str>,
    slot_type: Option<&str>,
    machine: &str,
    detail: String,
    remedy: &str,
) -> Value {
    json!({
        "kind": kind,
        "scope": scope,
        "slot": slot,
        "slot_type": slot_type,
        "machine": machine,
        "checkout": Value::Null,
        "detail": detail,
        "remedy": remedy,
    })
}

struct DoctorImage {
    slot: String,
    slot_type: String,
    directory: PathBuf,
    location: PathBuf,
}

/// Read one `IMAGE.json` the way `slotimage.read_record` does, with the
/// Python edition's messages (the doctor reports them verbatim).
fn read_doctor_image(directory: &Path, cfg: &Cfg) -> std::result::Result<DoctorImage, String> {
    let path = directory.join("IMAGE.json");
    let shown = path.display().to_string();
    let raw: Value = (|| -> std::result::Result<Value, String> {
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read slot image record {shown}: {error}"))?;
        serde_json::from_str(&text)
            .map_err(|error| format!("cannot read slot image record {shown}: {error}"))
    })()?;
    if !raw.is_object() {
        return Err(format!("slot image record {shown} is not an object"));
    }
    if raw.get("schema").and_then(Value::as_str) != Some("wrkslots-slot-image/v1") {
        let schema = raw.get("schema").cloned().unwrap_or(Value::Null);
        let shown_schema = match &schema {
            Value::String(text) => py_repr(text),
            Value::Null => "None".to_string(),
            other => other.to_string(),
        };
        return Err(format!(
            "slot image record {shown} has unsupported schema {shown_schema}"
        ));
    }
    let field = |key: &str| -> std::result::Result<String, String> {
        raw.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("slot image record {shown} has an invalid '{key}'"))
    };
    let int_field = |key: &str| -> std::result::Result<i64, String> {
        raw.get(key)
            .and_then(Value::as_i64)
            .ok_or_else(|| format!("slot image record {shown} has an invalid '{key}'"))
    };
    // Validate in the Python reader's field order.
    let location_text = field("location")?;
    let location = PathBuf::from(&location_text);
    if !location.is_absolute() {
        return Err(format!("slot image record {shown} has a relative location"));
    }
    let slot_type = field("slot_type")?;
    let slot = field("slot")?;
    let dir_slot = directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir_type = directory
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if dir_slot != slot || dir_type != slot_type {
        return Err(format!(
            "slot image record {shown} names another slot ({slot_type}/{slot})"
        ));
    }
    if py_normpath(&location_text) != location_text {
        return Err(format!(
            "slot image record {shown} has a non-canonical location {location_text}"
        ));
    }
    let candidates = crate::active_state::image_slot_candidates(cfg, &slot_type, &slot)?;
    if !crate::image_record::image_location_allowed(
        &location,
        &slot,
        &candidates,
        directory.parent(),
    ) {
        return Err(format!(
            "slot image record {shown} places slot {slot_type}/{slot} at {location_text}, not at {}; refusing to mount or remove anything there",
            crate::image_record::image_candidates_text(&candidates)
        ));
    }
    let _ = int_field("ceiling_bytes")?;
    let _ = int_field("state_ceiling_bytes")?;
    let _ = field("backend")?;
    let _ = field("created_at")?;
    let _ = field("phase")?;
    Ok(DoctorImage {
        slot,
        slot_type,
        directory: directory.to_path_buf(),
        location,
    })
}

/// The doctor's slot-image findings, mirroring
/// `_image_attachment_findings`: an image held by more than one loop
/// device, or a mount whose image cannot be verified.
pub(crate) fn image_findings(cfg: &Cfg, machine: &str) -> Vec<Value> {
    const ATTACHED_REMEDY: &str = "do not mount, unmount, grow or copy this image; a stale copy held by another mount namespace writes its old metadata back when it is released. To retire the slot, remove it with --coordinator-authorized --discard-stale-image-copy after checking nothing uses the stale copy (an interrupted removal of it: recover --coordinator-authorized --discard-stale-image-copy)";
    const VERIFY_REMEDY: &str = "every command treats this mount as unknown and refuses to unmount, move or remove it; make udev or the mount itself readable, or unmount it by hand after checking what it is";
    const IDENTITY_REMEDY: &str = "repair the named record; diagnosis alone authorizes no mutation";
    let root = cfg.control.join("slot-images");
    if !root.exists() {
        return Vec::new();
    }
    let identity_error = |detail: String| {
        vec![image_finding(
            "image-identity-unverifiable",
            "operational",
            None,
            None,
            machine,
            detail,
            IDENTITY_REMEDY,
        )]
    };
    let mut type_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(read) = std::fs::read_dir(&root) {
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir()
                && !path
                    .symlink_metadata()
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false)
            {
                type_dirs.push(path);
            }
        }
    }
    type_dirs.sort();
    let mut images: Vec<DoctorImage> = Vec::new();
    for type_dir in &type_dirs {
        let mut slot_dirs: Vec<PathBuf> = Vec::new();
        if let Ok(read) = std::fs::read_dir(type_dir) {
            for entry in read.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("IMAGE.json").exists() {
                    slot_dirs.push(path);
                }
            }
        }
        slot_dirs.sort();
        for directory in &slot_dirs {
            match read_doctor_image(directory, cfg) {
                Ok(image) => images.push(image),
                Err(error) => {
                    return identity_error(format!(
                        "cannot read slot image records or the mount table: {error}"
                    ));
                }
            }
        }
    }
    let entries = match mount_entries() {
        Ok(entries) => entries,
        Err(error) => {
            return identity_error(format!(
                "cannot read slot image records or the mount table: {error}"
            ));
        }
    };
    let evidence = loop_evidence(&entries);
    let mut findings: Vec<Value> = Vec::new();
    for image in &images {
        let slot_image = image.directory.join("slot.img");
        let state_image = image.directory.join("state.img");
        let state_mount = image.directory.join("state");
        for (image_file, mount_point) in
            [(&slot_image, &image.location), (&state_image, &state_mount)]
        {
            let identity = file_identity(image_file);
            let uuid = image_uuid(image_file);
            // Python orders carriers by sorted sysfs device name
            // (`loop10` before `loop2`), not by device number.
            let mut carriers: Vec<(&String, String)> = evidence
                .iter()
                .filter(|(_number, item)| carries(item, identity, uuid.as_ref()) == Some(true))
                .map(|(number, item)| {
                    (
                        &item.name,
                        format!(
                            "{} ({}:{})",
                            item.name,
                            device_major(*number),
                            device_minor(*number)
                        ),
                    )
                })
                .collect();
            carriers.sort_by(|left, right| left.0.cmp(right.0));
            let devices: Vec<String> = carriers.into_iter().map(|(_name, label)| label).collect();
            // The host device is the loop device mounted at the mount
            // point itself, when it is one of the carriers.
            let target = normalize_absolute(mount_point);
            let host_device = entries
                .iter()
                .rev()
                .find(|entry| Path::new(&entry.mount_point) == target)
                .filter(|top| top.fstype == "ext4" && top.root == "/")
                .and_then(|top| parse_device(&top.device))
                .and_then(|number| {
                    let label = format!(
                        "{} ({}:{})",
                        evidence.get(&number)?.name,
                        device_major(number),
                        device_minor(number)
                    );
                    devices.iter().find(|item| *item == &label).map(|_| label)
                });
            if devices.len() > 1 {
                let host = match &host_device {
                    Some(label) => format!("; this host mounts {label}"),
                    None => String::new(),
                };
                findings.push(image_finding(
                    "image-attached-twice",
                    "row",
                    Some(&image.slot),
                    Some(&image.slot_type),
                    machine,
                    format!(
                        "{} is attached to {}: two independent file systems on one image file{}",
                        image_file.display(),
                        devices.join(", "),
                        host
                    ),
                    ATTACHED_REMEDY,
                ));
            }
            let (state, detail) = mount_state(image_file, mount_point);
            if state == "unverifiable" {
                findings.push(image_finding(
                    "image-identity-unverifiable",
                    "row",
                    Some(&image.slot),
                    Some(&image.slot_type),
                    machine,
                    format!("{}: {detail}", mount_point.display()),
                    VERIFY_REMEDY,
                ));
            }
        }
    }
    findings
}

/// What is mounted at `mount_point`, judged against `image_file`:
/// (state, detail) with state absent|kernel|fuse|other|unverifiable,
/// mirroring `slotimage.mount_state`.
pub(crate) fn mount_state(image_file: &Path, mount_point: &Path) -> (String, String) {
    let entries = match mount_entries() {
        Ok(entries) => entries,
        Err(message) => return ("unverifiable".to_string(), message),
    };
    let target = normalize_absolute(mount_point);
    // The oracle's `_top_entry` takes the last matching entry: with
    // stacked mounts, the topmost mount decides.
    let top = entries
        .iter()
        .rev()
        .find(|entry| Path::new(&entry.mount_point) == target);
    let Some(top) = top else {
        return ("absent".to_string(), "nothing is mounted there".to_string());
    };
    let what = format!(
        "{} {} ({}, root {})",
        top.fstype, top.source, top.device, top.root
    );
    if top.fstype.starts_with("fuse") {
        return if file_identity(Path::new(&top.source)) == file_identity(image_file)
            && file_identity(image_file).is_some()
        {
            ("fuse".to_string(), what)
        } else {
            ("other".to_string(), what)
        };
    }
    let number = parse_device(&top.device);
    if top.fstype != "ext4" || number.map(|value| device_major(value) != 7).unwrap_or(true) {
        return ("other".to_string(), what);
    }
    let number = number.expect("loop device checked above");
    if top.root != "/" {
        return (
            "other".to_string(),
            format!("{what}: a bind of part of a file system, not an image's own mount"),
        );
    }
    let uuid = image_uuid(image_file);
    if let Some(uuid) = &uuid {
        if let Some(fsid) = mounted_fsid(mount_point, number) {
            return if fsid == uuid_fsid(uuid) {
                ("kernel".to_string(), what)
            } else {
                ("other".to_string(), what)
            };
        }
    }
    let evidence = loop_evidence(&entries);
    let Some(item) = evidence.get(&number) else {
        return (
            "unverifiable".to_string(),
            format!("{what}: the loop device is not bound"),
        );
    };
    match carries(item, file_identity(image_file), uuid.as_ref()) {
        Some(true) => ("kernel".to_string(), what),
        Some(false) => ("other".to_string(), what),
        None => (
            "unverifiable".to_string(),
            format!(
                "{what}: cannot tell which image {} holds (its backing file renders as {:?}, which does not resolve here, and udev has no file system UUID for it)",
                item.name, item.backing
            ),
        ),
    }
}

pub(crate) fn storage_sort_key(value: &Value) -> (String, String, String, String, String, String) {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    (
        text("machine"),
        text("slot_type"),
        text("slot"),
        text("checkout"),
        text("kind"),
        // Same name in both validation roots: path order (#2698),
        // as the Python findings sort, not census order.
        text("detail"),
    )
}

/// Diagnose filesystem drift between the active rows and the managed
/// slot directories, printing the sorted findings.
pub(crate) fn parse_storage(root: Option<&Path>) -> Result<Value> {
    let (cfg, _selected) = load_cfg(root, None)?;
    let machines = discover_machines(&cfg.control)?;
    let mut findings: Vec<Value> = Vec::new();
    // Pre-seeded per census root so an empty legacy/scratch root is
    // still checked, and a row claims its name only under its own root.
    let mut expected: Vec<(String, PathBuf, BTreeSet<String>)> = slot_census_roots(&cfg)
        .into_iter()
        .map(|(slot_type, root)| (slot_type, root, BTreeSet::new()))
        .collect();
    let mut records: Vec<(String, String, String, Value)> = Vec::new();
    let mut actives: Vec<Value> = Vec::new();
    for machine in &machines {
        let (active, order) = parse_state_ordered_unguarded(root, Some(machine))?;
        let slots = active
            .get("slots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        actives.push(active);
        let by_slot: std::collections::HashMap<String, Value> = slots
            .into_iter()
            .filter_map(|slot| {
                let name = slot.get("slot")?.as_str()?.to_string();
                Some((name, slot))
            })
            .collect();
        for item in &order {
            let stored = by_slot.get(&item.slot).cloned().unwrap_or(Value::Null);
            records.push((
                machine.clone(),
                item.slot.clone(),
                item.slot_type.clone(),
                stored,
            ));
        }
    }
    // Every shard loaded first (#2698), then one root refusal.
    crate::active_state::assert_validate_root_config_matches_documents(&cfg, &actives)?;
    records.sort_by(|left, right| (&left.0, &left.1, &left.2).cmp(&(&right.0, &right.1, &right.2)));
    for (machine, slot, slot_type, stored) in &records {
        let slot_path =
            crate::active_state::record_value_slot_directory(&cfg, slot, slot_type, stored)
                .unwrap_or_else(|_| slot_root(&cfg, slot_type).join(slot));
        for (known_type, root, slots) in expected.iter_mut() {
            if known_type == slot_type && slot_path.parent() == Some(root.as_path()) {
                slots.insert(slot.clone());
            }
        }
        let present = slot_path.symlink_metadata().is_ok();
        let safe = slot_path.is_dir()
            && !slot_path
                .symlink_metadata()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
        if !safe {
            if let Some(point) = dead_mount_at(&slot_path) {
                // Row-scoped like every finding here (#1802): reported
                // for its owning slot, inspected no further.
                findings.push(note(
                    "dead-fuse-entry",
                    "row",
                    Some(slot),
                    Some(slot_type),
                    Some(machine),
                    None,
                    dead_mount_detail(&point, Some(slot)),
                    &dead_mount_remedy(&point),
                ));
                continue;
            }
            let (kind, detail) = if present {
                (
                    "unsafe-slot-directory",
                    format!(
                        "active row points at an unsafe slot path {}",
                        slot_path.display()
                    ),
                )
            } else {
                (
                    "row-without-directory",
                    format!(
                        "active row but no slot directory at {}",
                        slot_path.display()
                    ),
                )
            };
            findings.push(note(
                kind,
                "row",
                Some(slot),
                Some(slot_type),
                Some(machine),
                None,
                detail,
                "preserve the active row; restore its exact slot directory or use the supported recovery command after proving the storage is intentionally absent",
            ));
            continue;
        }
        if let Some(detail) = unmounted_image_detail(&cfg, slot, slot_type, &slot_path) {
            findings.push(note(
                "image-not-mounted",
                "row",
                Some(slot),
                Some(slot_type),
                Some(machine),
                None,
                detail,
                "run 'wrkslots image mount' and resolve what it reports; do not repair Git registrations while the image is not mounted",
            ));
            continue;
        }
        let layout = stored
            .get("layout")
            .and_then(Value::as_str)
            .unwrap_or(&cfg.layout);
        if layout == "nested" {
            let checkouts_value = stored
                .get("checkouts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let has_eden = checkouts_value
                .iter()
                .any(|item| item.get("vcs").and_then(Value::as_str) == Some("eden"));
            let wanted: BTreeSet<String> = checkouts_value
                .iter()
                .filter_map(|item| {
                    // An outside Eden mount (#1730) leaves no
                    // checkout entry in the slot directory.
                    if item.get("vcs").and_then(Value::as_str) == Some("eden") {
                        return None;
                    }
                    item.get("name").and_then(Value::as_str).map(str::to_string)
                })
                .collect();
            match std::fs::read_dir(&slot_path) {
                Err(error) => findings.push(note(
                    "slot-unreadable",
                    "row",
                    Some(slot),
                    Some(slot_type),
                    Some(machine),
                    None,
                    format!("cannot inspect {}: {error}", slot_path.display()),
                    "make the recorded slot directory readable, then rerun 'wrkslots status'",
                )),
                Ok(entries) => {
                    let mut actual: BTreeSet<String> = BTreeSet::new();
                    let mut entry_error: Option<std::io::Error> = None;
                    for entry in entries {
                        match entry {
                            Ok(entry) => {
                                actual.insert(entry.file_name().to_string_lossy().into_owned());
                            }
                            Err(error) => {
                                entry_error = Some(error);
                                break;
                            }
                        }
                    }
                    if let Some(error) = entry_error {
                        findings.push(note(
                            "slot-unreadable",
                            "row",
                            Some(slot),
                            Some(slot_type),
                            Some(machine),
                            None,
                            format!("cannot inspect {}: {error}", slot_path.display()),
                            "make the recorded slot directory readable, then rerun 'wrkslots status'",
                        ));
                        continue;
                    }
                    let mut allowed = wanted.clone();
                    if slot_type == "agent" {
                        allowed.insert("HANDOFF.md".to_string());
                        // The exact link strict provisioning made
                        // (#3333), judged as the contents check
                        // judges it. Finish and remove run this
                        // census first, so without it they refused
                        // every provisioned slot as an unexpected
                        // entry however exact the link was.
                        if crate::finish_write::exact_build_out_link(&cfg, slot, &slot_path) {
                            allowed.insert("build-out".to_string());
                        }
                    }
                    if slot_type == "validate" {
                        allowed.insert("cargo-home".to_string());
                    }
                    if has_eden {
                        allowed.insert(".eden-state".to_string());
                        allowed.extend(
                            actual
                                .iter()
                                .filter(|name| name.ends_with("-target"))
                                .cloned(),
                        );
                    }
                    for name in wanted.difference(&actual) {
                        findings.push(note(
                            "missing-checkout",
                            "row",
                            Some(slot),
                            Some(slot_type),
                            Some(machine),
                            Some(name),
                            format!(
                                "record names checkout {} but it is not in {}",
                                py_repr(name),
                                slot_path.display()
                            ),
                            "preserve the row and repair or recover the named checkout before mutation",
                        ));
                    }
                    for name in actual.difference(&allowed) {
                        findings.push(note(
                            "unexpected-entry",
                            "row",
                            Some(slot),
                            Some(slot_type),
                            Some(machine),
                            Some(name),
                            format!(
                                "slot holds {}, which its record does not name",
                                py_repr(name)
                            ),
                            "inspect the unexpected entry; if it is a linked worktree of another repository, declare it with 'wrkslots adopt-checkout SLOT --repo <name>=<path> --coordinator-pid PID --expected-generation N' or move it out of the slot with 'git worktree move'; do not delete it to make the registry look consistent",
                        ));
                    }
                }
            }
        }
    }
    for (slot_type, root_path, wanted) in &expected {
        let root_path = root_path.clone();
        if root_path.symlink_metadata().is_err() {
            continue;
        }
        let is_symlink = root_path
            .symlink_metadata()
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink || !root_path.is_dir() {
            findings.push(note(
                "unsafe-slots-directory",
                "directory",
                None,
                Some(slot_type),
                None,
                None,
                format!(
                    "managed {slot_type} slots directory is unsafe: {}",
                    root_path.display()
                ),
                "restore the configured managed directory as a real directory before mutation",
            ));
            continue;
        }
        let entries = match std::fs::read_dir(&root_path) {
            Ok(entries) => entries,
            Err(error) => {
                findings.push(note(
                    "slots-directory-unreadable",
                    "directory",
                    None,
                    Some(slot_type),
                    None,
                    None,
                    format!("cannot enumerate {}: {error}", root_path.display()),
                    "make the configured managed directory readable, then rerun 'wrkslots status'",
                ));
                continue;
            }
        };
        let mut actual: BTreeSet<String> = BTreeSet::new();
        let mut collected: Vec<std::fs::DirEntry> = Vec::new();
        let mut entry_error: Option<std::io::Error> = None;
        for entry in entries {
            match entry {
                Ok(entry) => collected.push(entry),
                Err(error) => {
                    entry_error = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = entry_error {
            findings.push(note(
                "slots-directory-unreadable",
                "directory",
                None,
                Some(slot_type),
                None,
                None,
                format!("cannot enumerate {}: {error}", root_path.display()),
                "make the configured managed directory readable, then rerun 'wrkslots status'",
            ));
            continue;
        }
        for entry in collected {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_entry = path.is_dir()
                || path
                    .symlink_metadata()
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false);
            if !is_entry || name.starts_with("EVENTS.") {
                continue;
            }
            if path == cfg.control.join("wrkslots") {
                continue;
            }
            if root_path == cfg.control && REPRESENTATION_DIRECTORIES.contains(&name.as_str()) {
                continue;
            }
            if slot_type == "agent" && is_validate_storage_entry(&cfg, &path) {
                continue;
            }
            actual.insert(name);
        }
        for slot in actual.difference(wanted) {
            let remedy = if slot_type == "agent" {
                format!(
                    "inspect the directory, then run 'wrkslots register {slot} --help' to record a live agent slot"
                )
            } else {
                "inspect the retained validation directory, then run 'wrkslots import-existing --help'".to_string()
            };
            findings.push(note(
                "directory-without-row",
                "directory",
                Some(slot),
                Some(slot_type),
                None,
                None,
                format!(
                    "{} exists but no active {slot_type} row claims it",
                    root_path.join(slot).display()
                ),
                &remedy,
            ));
        }
    }
    findings.sort_by_key(storage_sort_key);
    Ok(json!({
        "machines": machines,
        "findings": findings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(point: &str, fstype: &str) -> MountEntry {
        MountEntry {
            mount_point: point.to_string(),
            fstype: fstype.to_string(),
            source: "edenfs:".to_string(),
            device: "0:276".to_string(),
            root: "/".to_string(),
        }
    }

    fn table() -> Vec<MountEntry> {
        vec![
            entry("/", "ext4"),
            entry("/srv/slots/slot-b/repo", "fuse"),
            entry("/srv/slots/slot-b/repo/nested", "fuse.edenfs"),
            entry("/srv/slots/slot-a/repo", "ext4"),
        ]
    }

    #[test]
    fn dead_mount_point_matches_only_fuse_entries_on_dead_errnos() {
        let table = table();
        // ENOTCONN (107) and EIO (5) on or below a fuse mount point.
        for errno in [107, 5] {
            assert_eq!(
                dead_mount_point(
                    Path::new("/srv/slots/slot-b/repo/.git"),
                    &table,
                    Some(errno)
                ),
                Some(PathBuf::from("/srv/slots/slot-b/repo")),
                "errno {errno}"
            );
        }
        // The deepest fuse entry wins for paths below stacked mounts.
        assert_eq!(
            dead_mount_point(
                Path::new("/srv/slots/slot-b/repo/nested/file"),
                &table,
                Some(107)
            ),
            Some(PathBuf::from("/srv/slots/slot-b/repo/nested"))
        );
        // A live stat, another errno, or a non-FUSE mount proves nothing.
        assert_eq!(
            dead_mount_point(Path::new("/srv/slots/slot-b/repo"), &table, None),
            None
        );
        assert_eq!(
            dead_mount_point(Path::new("/srv/slots/slot-b/repo"), &table, Some(13)),
            None
        );
        assert_eq!(
            dead_mount_point(Path::new("/srv/slots/slot-a/repo"), &table, Some(107)),
            None
        );
        assert_eq!(
            dead_mount_point(Path::new("/elsewhere"), &table, Some(107)),
            None
        );
    }

    #[test]
    fn dead_mount_probe_abandons_a_hung_child_at_the_bound() {
        std::env::set_var("WRKSLOTSD_TEST_DEAD_MOUNT_PROBE", "hang");
        let started = std::time::Instant::now();
        let outcome = probe_dead_mount(Path::new("/srv/slots/slot-b/repo"));
        std::env::remove_var("WRKSLOTSD_TEST_DEAD_MOUNT_PROBE");
        assert!(matches!(outcome, DeadMountProbe::TimedOut));
        assert!(
            started.elapsed() < DEAD_MOUNT_PROBE + std::time::Duration::from_secs(5),
            "probe exceeded its bound: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn dead_mount_text_names_the_entry_and_its_slot() {
        let point = Path::new("/srv/slots/slot-b/repo");
        assert_eq!(
            dead_mount_detail(point, Some("slot-b")),
            "dead FUSE entry at /srv/slots/slot-b/repo, owning slot slot-b"
        );
        assert_eq!(
            dead_mount_detail(point, None),
            "dead FUSE entry at /srv/slots/slot-b/repo, owning slot unknown"
        );
        assert!(dead_mount_remedy(point).contains("/srv/slots/slot-b/repo"));
    }
    #[test]
    fn doctor_verifies_a_legacy_validate_image_under_a_configured_root() {
        let base =
            std::env::temp_dir().join(format!("wrkslotsd-doctor-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let scratch = base.join("scratch");
        let mut cfg = crate::active_state::test_cfg(project.clone());
        cfg.validate_root = Some(scratch.clone());
        let directory = cfg.control.join("slot-images/validate/v1");
        std::fs::create_dir_all(&directory).unwrap();
        let write = |location: &Path| {
            std::fs::write(
                directory.join("IMAGE.json"),
                json!({
                    "schema": "wrkslots-slot-image/v1", "slot": "v1",
                    "slot_type": "validate",
                    "location": location.to_string_lossy(),
                    "ceiling_bytes": 1, "state_ceiling_bytes": 1,
                    "backend": "fuse", "created_at": "2026-12-12T00:00:00Z",
                    "phase": "ready",
                })
                .to_string(),
            )
            .unwrap();
        };
        for location in [
            project.join("worktrees/validate/v1"),
            scratch.join("v1"),
            project.join("worktrees/validate/.v1.fenced.1"),
            directory.parent().unwrap().join(".v1.convert-0123abcd"),
        ] {
            write(&location);
            assert_eq!(
                read_doctor_image(&directory, &cfg)
                    .expect("candidate")
                    .location,
                location
            );
        }
        write(&base.join("elsewhere/v1"));
        let error = read_doctor_image(&directory, &cfg)
            .err()
            .expect("misplaced");
        assert!(
            error.contains(&format!(
                "not at {} or {};",
                project.join("worktrees/validate/v1").display(),
                scratch.join("v1").display()
            )),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
