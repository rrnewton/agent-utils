//! Report-only census of recorded and unrecorded Eden redirection
//! output for audit (#3487 antlir-output-routing, slice 1).
//!
//! The census keeps three claims apart. A provable row comes from a
//! slot's redirection record and may carry bytes once the record plus
//! the roots removal trusts prove the slot owns the target; an
//! inferred row is a visible host mount under a known Eden checkout
//! that no record names; an unattributed row is bounded to the
//! registry storage the census actually searches. Only the backing
//! target of a provable row is walked, through file descriptors, and
//! nothing inside an Eden mount is read. The tool stays generic: every
//! recorded redirection that isn't `buck-out` is priced, keyed by
//! repo path.
//!
//! Nothing in a row adds up to a chargeable or deletion-return total.
//! A leaf qgroup's exclusive bytes miss extents shared inside the
//! target, ordinary allocated blocks count hardlinks per name and
//! ignore compression and reflinks, and a target that's itself a
//! subvolume overlaps its own ordinary files. A whole-target return
//! needs set-aware accounting, so this census publishes no summed
//! subvolume totals at all.
//!
//! A gap always nulls the numbers it touches, since a zero here would
//! read as "nothing to reclaim". Verdicts and exit codes don't change:
//! audit cleans nothing here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::image_dispatch::SubprocessRunner;
use crate::image_ops::{BoxKind, CommandSpec, PrivilegedRunner};

/// Entries the census may list across every target in one audit.
pub(crate) const WORK_LIMIT: u64 = 100_000;
/// Wall seconds the census may spend in all, the host mount table and
/// its btrfs commands included. The clock starts before the table
/// read, each measurable slot gets a fair share of what's left, and
/// every debit and every entry about to be stat'ed checks the
/// share's deadline. The wall governs scheduled work: a single
/// in-process kernel call that won't return can still hold the
/// audit past it, which the guide says plainly.
pub(crate) const WALL_SECONDS: f64 = 30.0;
/// The most one btrfs command may run, when the share has it left.
const COMMAND_SECONDS: f64 = 10.0;
/// Cleanup one census command may spend past its deadline, as the
/// SIGTERM grace and then the reap bound. Census reads are
/// read-only, so they don't need the five seconds mount work gets,
/// and the whole cleanup is reserved inside the allowance that
/// granted the command. At 51 slots a share starts under 0.6
/// seconds, so an unreserved five-second grace let six slots eat
/// the wall and left 45 peers exhausted without a command (#3487).
const COMMAND_TERM_GRACE: Duration = Duration::from_millis(50);
const COMMAND_REAP: Duration = Duration::from_millis(50);
const COMMAND_CLEANUP_SECONDS: f64 = 0.1;
/// The bound both editions read the host mount table under.
const MOUNT_TABLE_BYTES: usize = 4 * 1024 * 1024;
/// The most of the census wall the host table may spend.
const TABLE_SECONDS: f64 = 5.0;
/// Gaps one row may carry before the last one names the truncation.
const GAP_LIMIT: usize = 20;
/// One redirection record's byte and entry caps.
const RECORD_BYTES: usize = 262_144;
const RECORD_ENTRIES: usize = 256;
/// Names one directory scan may read, per kind of scan.
const TARGET_SCAN_NAMES: usize = 1_024;
const BY_UUID_SCAN_NAMES: usize = 4_096;
const SYSFS_SCAN_NAMES: usize = 1_024;
/// Lines one btrfs list or qgroup table may carry.
const LINE_LIMIT: usize = 200_000;
/// Output caps the census passes its commands.
const LIST_BYTES: usize = 4 * 1024 * 1024;
const QGROUP_BYTES: usize = 16 * 1024 * 1024;
const ROOTID_BYTES: usize = 4_096;
const STDERR_BYTES: usize = 64 * 1024;
/// Why a slot box censuses nothing, worded once for both editions.
pub(crate) const SLOT_BOX_GAP: &str = "redirection census is unavailable in a slot box: its mounts are private to it, so run audit outside the box or from a coordinator box";
/// The gap a row carries when the registry moved under the audit.
const STALE_GAP: &str =
    "registry changed during audit; this row was measured against a stale snapshot";
/// Filesystems that aren't redirection storage, so a mount of one
/// under a checkout isn't an inferred or unattributed redirection.
const PSEUDO_FILESYSTEMS: &[&str] = &[
    "tmpfs",
    "ramfs",
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "mqueue",
    "debugfs",
    "tracefs",
    "securityfs",
    "pstore",
    "bpf",
    "configfs",
    "fusectl",
    "hugetlbfs",
    "autofs",
    "binfmt_misc",
    "nsfs",
    "rpc_pipefs",
    "selinuxfs",
    "squashfs",
];

/// One local-shard slot record, as audit glue hands it to the census.
/// A record with no surviving Eden checkout still censuses its
/// recorded targets, since the record plus removal's roots prove them.
pub(crate) struct CensusRecord {
    /// Slot name.
    pub(crate) slot: String,
    /// Machine that owns the record.
    pub(crate) machine: String,
    /// `agent` or `validate`.
    pub(crate) slot_type: String,
    /// The slot directory this record names.
    pub(crate) slot_path: PathBuf,
    /// The slot's buck-out root, derived from the slot directory's
    /// name as removal derives it. Cargo and the cache root beside
    /// it aren't owned roots.
    pub(crate) buck_out_root: Option<PathBuf>,
    /// Every local checkout whatever its VCS, plus `<slot>/checkout`
    /// for a legacy Eden row. A target at or under one isn't walked.
    pub(crate) known_checkouts: Vec<PathBuf>,
    /// Eden checkout paths, kept separate for inferred rows.
    pub(crate) eden_checkouts: Vec<PathBuf>,
    /// The snapshot generation, when the ACTIVE file held the record.
    pub(crate) generation: Option<i64>,
    /// The ACTIVE-file snapshot digest of the record.
    pub(crate) record_sha256: Option<String>,
    /// (machine, slot, generation) for stale revalidation.
    pub(crate) record_key: (String, String, i64),
}

/// One mount-table line, as the census reads it. The census keeps
/// its own shape rather than the image module's, because a malformed
/// device field and an empty source are unknown pool facts here, not
/// strings a row could publish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mount {
    /// The kernel's mount id, so the table can be judged by parent.
    pub(crate) mount_id: u64,
    /// The mount this one sits on, as the table spells it.
    pub(crate) parent_id: u64,
    /// Where the kernel mounted it, as the table spells it.
    pub(crate) point: PathBuf,
    /// The directory of the filesystem shown there.
    pub(crate) root: String,
    /// `major:minor`, when the table's field held one.
    pub(crate) device: Option<String>,
    /// The filesystem type, subtype included.
    pub(crate) fstype: String,
    /// The mount source, when the table named one.
    pub(crate) source: Option<String>,
}

/// One subvolume the btrfs reader found under a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubvolumeRecord {
    /// Absolute path of the subvolume root.
    pub(crate) path: PathBuf,
    /// Root id, when the list or `inspect-internal rootid` named it.
    pub(crate) root_id: Option<i64>,
    /// Qgroup referenced bytes, when the qgroup table named it.
    pub(crate) referenced_bytes: Option<i64>,
    /// Qgroup exclusive bytes, when the qgroup table named it.
    pub(crate) exclusive_bytes: Option<i64>,
}

/// What one btrfs read of a target learned. `complete` means the
/// subvolume list succeeded and was understood whole, so it covers
/// unreadable directories; it never covers a mount gap.
pub(crate) struct BtrfsRead {
    /// Subvolumes at or under the target.
    pub(crate) records: Vec<SubvolumeRecord>,
    /// Named gaps, in the order the reader hit them.
    pub(crate) gaps: Vec<String>,
    /// Whether the subvolume list proved the whole list.
    pub(crate) complete: bool,
}

/// The seconds one btrfs command may run, from the census budget.
/// `wall_gap` is set when the census wall, rather than the usual ten
/// seconds, is what bounds the command: a command that times out on
/// such an allowance spent the census, so its row carries the
/// wall-exhaustion gap instead of a command timeout nobody could
/// word the same way twice.
pub(crate) struct CommandAllowance {
    /// Seconds the command may run.
    pub(crate) seconds: f64,
    /// The wall-share gap, when the share clipped the allowance.
    pub(crate) wall_gap: Option<String>,
}

/// Hands the reader one command's allowance, or the wall gap when
/// nothing remains. The core owns the budget, so a reader can't run
/// a command the wall hasn't paid for.
pub(crate) type CommandBudget<'a> = &'a mut dyn FnMut() -> Result<CommandAllowance, String>;

/// The privileged half of the census, injected so tests never run
/// btrfs: given a target, its pool mount, the subvolume roots the
/// walk discovered, whether quota accounting may price qgroups, and
/// the command budget, it returns the subvolume records and its
/// gaps, or the wall-share gap when the slot ran out of time inside
/// it. A reader that may not price doesn't run the qgroup command.
pub(crate) trait BtrfsReader {
    /// Read the subvolume list and, when allowed, qgroups.
    fn read(
        &self,
        target: &Path,
        pool_mount: &Mount,
        discovered: &[PathBuf],
        price_qgroups: bool,
        budget: CommandBudget,
    ) -> Result<BtrfsRead, String>;
}

impl<F> BtrfsReader for F
where
    F: Fn(&Path, &Mount, &[PathBuf], bool, CommandBudget) -> Result<BtrfsRead, String>,
{
    fn read(
        &self,
        target: &Path,
        pool_mount: &Mount,
        discovered: &[PathBuf],
        price_qgroups: bool,
        budget: CommandBudget,
    ) -> Result<BtrfsRead, String> {
        self(target, pool_mount, discovered, price_qgroups, budget)
    }
}

/// Everything the core needs, supplied by audit glue in production
/// and by fixtures in tests. There's no environment seam.
pub(crate) struct CensusInputs<'a> {
    /// Local-shard records only, in registry order.
    pub(crate) records: &'a [CensusRecord],
    /// On-disk slot directories no local record claims, as
    /// (slot type, slot, path), the audit's own directory identity.
    pub(crate) unregistered: &'a [(String, String, PathBuf)],
    /// Where Eden checkouts mount on this host.
    pub(crate) eden_mount_root: &'a Path,
    /// The parsed host mount table in table order, or the top-level
    /// gap when a needed table couldn't be read or parsed. Audit
    /// passes an empty table when nothing could produce a row.
    pub(crate) mounts: &'a Result<Vec<Mount>, String>,
    /// The btrfs reader for subvolume lists and qgroups.
    pub(crate) reader: &'a dyn BtrfsReader,
    /// Whether a directory (path, inode) is a subvolume root. The
    /// core asks only on a btrfs pool; production tests inode 256.
    pub(crate) is_subvolume: &'a dyn Fn(&Path, u64) -> bool,
    /// The by-uuid directory pool UUIDs come from.
    pub(crate) by_uuid: &'a Path,
    /// Shared entry limit across the census.
    pub(crate) work_limit: u64,
    /// Shared wall limit across the census, in seconds.
    pub(crate) wall_seconds: f64,
    /// The btrfs sysfs root quota flags come from.
    pub(crate) sysfs_root: &'a Path,
    /// Whether this process provably sits in the host mount
    /// namespace. Derived symlinks are judged locally only then.
    pub(crate) host_namespace: bool,
    /// When the census wall started, on `clock`. Audit starts it
    /// before the host table read, so the table spends census wall.
    pub(crate) started: f64,
    /// A monotonic clock in seconds.
    pub(crate) clock: &'a dyn Fn() -> f64,
    /// A UTC clock for `measured_at`, injected so tests can fix it.
    pub(crate) utc_clock: &'a dyn Fn() -> String,
}

/// What a row was measured against, kept for audit's stale
/// revalidation and never serialized.
#[derive(Clone, Default)]
pub(crate) struct Provenance {
    /// (machine, slot, generation) of the owning record, for a
    /// provable or inferred row.
    pub(crate) record_key: Option<(String, String, i64)>,
    /// The unregistered directory a directory row came from, as the
    /// audit's (slot type, slot, path) identity.
    pub(crate) origin_directory: Option<(String, String, PathBuf)>,
    /// The redirection record the row read, when it read one.
    pub(crate) redirection_record: Option<PathBuf>,
    /// The digest of the bounded bytes that record held, mirroring
    /// the row's `redirection_record_sha256`.
    pub(crate) redirection_record_sha256: Option<String>,
    /// The host mount a mount row names.
    pub(crate) mount: Option<Mount>,
}

/// One published row beside the provenance audit revalidates it by.
pub(crate) struct CensusRow {
    /// The payload's JSON for the row.
    pub(crate) json: Value,
    /// What the row was measured against.
    pub(crate) provenance: Provenance,
}

impl CensusRow {
    /// Mark the row stale: it keeps its identity and `measured_at`
    /// but loses its bytes, subvolumes, and list completeness, since
    /// none of those describes the registry audit is publishing.
    pub(crate) fn mark_stale(&mut self) {
        let Some(object) = self.json.as_object_mut() else {
            return;
        };
        object.insert("ordinary_allocated_bytes".to_string(), Value::Null);
        object.insert("subvolumes".to_string(), json!([]));
        object.insert("subvolume_list_complete".to_string(), Value::Null);
        let mut gaps: Vec<String> = object
            .get("gaps")
            .and_then(Value::as_array)
            .map(|gaps| {
                gaps.iter()
                    .filter_map(|gap| gap.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !gaps.iter().any(|gap| gap == STALE_GAP) {
            gaps.push(STALE_GAP.to_string());
        }
        // No recap: a row already at the gap limit would lose the
        // stale gap itself, as Python's append never does.
        object.insert("gaps".to_string(), json!(gaps));
    }
}

/// The census's answer: rows, or no rows and the top-level gap that
/// says why nothing was censused.
pub(crate) struct CensusResult {
    /// Rows in payload order; empty when `gap` is set.
    pub(crate) rows: Vec<CensusRow>,
    /// `redirection_output_gap`, always published, null on a census
    /// that ran.
    pub(crate) gap: Option<String>,
}

impl CensusResult {
    /// A census that didn't run, such as one in a slot box.
    pub(crate) fn unavailable(gap: String) -> Self {
        Self {
            rows: Vec::new(),
            gap: Some(gap),
        }
    }
}

/// The storage pool one row names, by device and filesystem UUID.
#[derive(Clone, Default)]
struct Pool {
    device: Option<String>,
    source: Option<String>,
    filesystem: Option<String>,
    uuid: Option<String>,
    /// `none`, `simple`, or `full` from sysfs; null off btrfs and
    /// whenever sysfs didn't prove one.
    quota_mode: Option<String>,
    quota_inconsistent: Option<bool>,
}

/// One census row before it becomes the payload's JSON.
struct Row {
    classification: &'static str,
    repo_path: Option<String>,
    slot: Option<String>,
    machine: Option<String>,
    slot_type: Option<String>,
    path: String,
    derived_path: Option<String>,
    form: Option<String>,
    pool: Pool,
    generation: Option<i64>,
    record_sha256: Option<String>,
    redirection_record_sha256: Option<String>,
    /// Measurement start for a measured provable row, discovery time
    /// otherwise. It's the claim for a mount that moved on its own.
    measured_at: String,
    resolved_path: Option<String>,
    derived_state: Option<String>,
    target_is_subvolume: Option<bool>,
    overlaps_other_provable_target: bool,
    ordinary_allocated_bytes: Option<i64>,
    subvolumes: Vec<SubvolumeRecord>,
    subvolume_list_complete: Option<bool>,
    gaps: Vec<String>,
    provenance: Provenance,
}

impl Row {
    fn new(classification: &'static str, path: String) -> Self {
        Self {
            classification,
            repo_path: None,
            slot: None,
            machine: None,
            slot_type: None,
            path,
            derived_path: None,
            form: None,
            pool: Pool::default(),
            generation: None,
            record_sha256: None,
            redirection_record_sha256: None,
            measured_at: String::new(),
            resolved_path: None,
            derived_state: None,
            target_is_subvolume: None,
            overlaps_other_provable_target: false,
            ordinary_allocated_bytes: None,
            subvolumes: Vec::new(),
            subvolume_list_complete: None,
            gaps: Vec::new(),
            provenance: Provenance::default(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "classification": self.classification,
            "repo_path": self.repo_path,
            "slot": self.slot,
            "machine": self.machine,
            "slot_type": self.slot_type,
            "path": self.path,
            "derived_path": self.derived_path,
            "form": self.form,
            "pool": {
                "device": self.pool.device,
                "source": self.pool.source,
                "filesystem": self.pool.filesystem,
                "uuid": self.pool.uuid,
                "quota_mode": self.pool.quota_mode,
                "quota_inconsistent": self.pool.quota_inconsistent,
            },
            "ordinary_allocated_bytes": self.ordinary_allocated_bytes,
            "subvolumes": self.subvolumes.iter().map(|record| json!({
                "path": record.path.to_string_lossy(),
                "root_id": record.root_id,
                "referenced_bytes": record.referenced_bytes,
                "exclusive_bytes": record.exclusive_bytes,
            })).collect::<Vec<_>>(),
            "gaps": self.gaps,
            "generation": self.generation,
            "record_sha256": self.record_sha256,
            "redirection_record_sha256": self.redirection_record_sha256,
            "measured_at": self.measured_at,
            "resolved_path": self.resolved_path,
            "derived_state": self.derived_state,
            "target_is_subvolume": self.target_is_subvolume,
            "overlaps_other_provable_target": self.overlaps_other_provable_target,
            "subvolume_list_complete": self.subvolume_list_complete,
        })
    }
}

/// `buck-out` and anything under it never produces a row, in any class.
fn is_buck_out(repo_path: &str) -> bool {
    repo_path == "buck-out" || repo_path.starts_with("buck-out/")
}

/// A repo path the census can trust as spelled: relative, with no
/// empty, `.`, or `..` component.
fn sane_repo_path(repo_path: &str) -> bool {
    !repo_path.is_empty()
        && !repo_path.contains('\0')
        && repo_path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// An absolute path string as recorded. A NUL makes it insane
/// rather than a path either edition may hand to the kernel.
fn absolute_string(text: &str) -> bool {
    text.starts_with('/') && !text.contains('\0')
}

/// An absolute path with repeated slashes and `.` components gone,
/// which is the one lexical spelling every comparison here uses.
/// Python's path type keeps a leading `//` where components don't,
/// so both editions rebuild the spelling rather than letting a
/// recorded target change its pool or ownership for that. A `..`
/// component stays, since only resolution says where it lands.
fn lexical(path: &Path) -> PathBuf {
    path.components().collect()
}

fn at_or_under_repo(repo_path: &str, recorded: &str) -> bool {
    repo_path == recorded
        || repo_path
            .strip_prefix(recorded)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The ordinary components of `path` below `root`, when it lies
/// strictly below it and every component is a plain name.
fn components_below(path: &Path, root: &Path) -> Option<Vec<String>> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    (!parts.is_empty()).then_some(parts)
}

fn realpath(path: &Path) -> PathBuf {
    crate::config_validate::resolve_existing_prefix(path)
}

fn errno_of(error: &std::io::Error) -> i32 {
    error.raw_os_error().unwrap_or(0)
}

/// Dedupe gaps (first seen wins) and cap them, since an unreadable
/// tree can produce thousands.
fn capped_gaps(gaps: Vec<String>) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut unique: Vec<String> = Vec::new();
    for gap in gaps {
        if seen.insert(gap.clone()) {
            unique.push(gap);
        }
    }
    if unique.len() > GAP_LIMIT {
        unique.truncate(GAP_LIMIT - 1);
        unique.push("and more gaps were truncated".to_string());
    }
    unique
}

fn has_parent_component(path: &Path) -> bool {
    path.components().any(|part| part == Component::ParentDir)
}

/// Lines in command output, split on `\n` in both editions.
fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.split('\n').count() - usize::from(text.ends_with('\n'))
    }
}

/// One capped directory scan, names sorted by their bytes. Reading
/// past the cap is its own answer, since each caller words it (or
/// leaves the fact unknown) on its own.
enum Scan {
    Names(Vec<(Vec<u8>, PathBuf)>),
    OverCap,
    Unreadable,
}

fn scan_names(directory: &Path, limit: usize) -> Scan {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(listing) = std::fs::read_dir(directory) else {
        return Scan::Unreadable;
    };
    let mut entries: Vec<(Vec<u8>, PathBuf)> = Vec::new();
    for entry in listing {
        // A scan that fails partway has no names, the way Python's
        // scandir raising leaves none; one name past the cap is
        // enough to stop.
        let Ok(entry) = entry else {
            return Scan::Unreadable;
        };
        entries.push((entry.file_name().as_bytes().to_vec(), entry.path()));
        if entries.len() > limit {
            return Scan::OverCap;
        }
    }
    entries.sort();
    Scan::Names(entries)
}

/// Trim the explicit ASCII whitespace set both editions use; the
/// languages' own trimming disagrees about a non-breaking space.
fn ascii_trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
}

/// Python's `os.path.basename` of a slash-stripped path, when it's
/// a plain name: `.` and `..` name no device.
fn plain_basename(path: &str) -> Option<String> {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_string())
}

/// Read at most `limit` bytes of a small file, as trimmed text.
fn read_small(path: &Path, limit: usize) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > limit {
        return None;
    }
    Some(ascii_trim(&String::from_utf8(bytes).ok()?).to_string())
}

/// Which mount of the host table path lookup reaches, following
/// mounts by parent as cli's `_MountLookup` does. The deepest mount
/// point isn't the answer: a mount made over a directory above an
/// earlier mount hides that one, and only the parent chain says so.
struct MountLookup {
    /// The table in table order, points in the lexical spelling.
    entries: Vec<Mount>,
    /// Mounts listed on each mount (None: on the unlisted mount
    /// above the table) at each point, in table order.
    on: BTreeMap<(Option<u64>, PathBuf), Vec<usize>>,
    /// Entries path lookup reaches at their own point.
    visible: Vec<usize>,
}

impl MountLookup {
    /// None when the table is malformed: a duplicate mount id makes
    /// the parent key ambiguous, and a parent cycle has no lookup.
    /// A mount that's its own parent sits on the unlisted mount, as
    /// in Python.
    fn new(entries: &[Mount]) -> Option<Self> {
        let mut entries: Vec<Mount> = entries.to_vec();
        for entry in &mut entries {
            entry.point = lexical(&entry.point);
        }
        let known: BTreeSet<u64> = entries.iter().map(|entry| entry.mount_id).collect();
        if known.len() != entries.len() {
            return None;
        }
        let parent_of = |entry: &Mount| {
            (known.contains(&entry.parent_id) && entry.parent_id != entry.mount_id)
                .then_some(entry.parent_id)
        };
        let by_id: BTreeMap<u64, &Mount> = entries
            .iter()
            .map(|entry| (entry.mount_id, entry))
            .collect();
        for entry in &entries {
            let mut visited: BTreeSet<u64> = BTreeSet::new();
            let mut current = Some(entry);
            while let Some(mount) = current {
                if !visited.insert(mount.mount_id) {
                    return None;
                }
                current = parent_of(mount).and_then(|id| by_id.get(&id).copied());
            }
        }
        let mut on: BTreeMap<(Option<u64>, PathBuf), Vec<usize>> = BTreeMap::new();
        for (index, entry) in entries.iter().enumerate() {
            on.entry((parent_of(entry), entry.point.clone()))
                .or_default()
                .push(index);
        }
        let mut lookup = Self {
            entries,
            on,
            visible: Vec::new(),
        };
        lookup.visible = (0..lookup.entries.len())
            .filter(|index| {
                lookup.reach_index(&lookup.entries[*index].point.clone()) == Some(*index)
            })
            .collect();
        Some(lookup)
    }

    fn stacked(&self, mut current: Option<usize>, point: &Path) -> Option<usize> {
        let mut visited: BTreeSet<usize> = BTreeSet::new();
        loop {
            let owner = current.map(|index| self.entries[index].mount_id);
            let above = self
                .on
                .get(&(owner, point.to_path_buf()))
                .and_then(|indexes| {
                    indexes
                        .iter()
                        .rev()
                        .find(|index| Some(self.entries[**index].mount_id) != owner)
                });
            let Some(index) = above else {
                return current;
            };
            if !visited.insert(*index) {
                return current;
            }
            current = Some(*index);
        }
    }

    fn reach_index(&self, path: &Path) -> Option<usize> {
        if !path.is_absolute() {
            return None;
        }
        let mut current = None;
        let mut prefix = PathBuf::from("/");
        current = self.stacked(current, &prefix);
        for part in path.components() {
            if let Component::Normal(name) = part {
                prefix.push(name);
                current = self.stacked(current, &prefix);
            } else if part == Component::ParentDir {
                prefix.push("..");
                current = self.stacked(current, &prefix);
            }
        }
        current
    }

    /// The mount holding an absolute path, or None when no listed
    /// mount holds it.
    fn reach(&self, path: &Path) -> Option<&Mount> {
        self.reach_index(&lexical(path))
            .map(|index| &self.entries[index])
    }

    fn visible_mounts(&self) -> Vec<&Mount> {
        self.visible
            .iter()
            .map(|index| &self.entries[*index])
            .collect()
    }
}

/// Whether a mount is fuse, subtype included.
fn is_fuse(mount: &Mount) -> bool {
    mount.fstype.starts_with("fuse")
}

/// Whether a mount could be redirection storage at all.
fn storage_mount(mount: &Mount) -> bool {
    !is_fuse(mount) && !PSEUDO_FILESYSTEMS.contains(&mount.fstype.as_str())
}

/// Pool UUIDs from one scan of the by-uuid directory. An unreadable
/// or over-cap directory leaves every UUID null with no gap, since
/// the device still names the pool.
#[derive(Default)]
struct Uuids {
    /// By the realpath of each link, so `/dev/md0` matches a link
    /// that resolves there however it's spelled.
    exact: BTreeMap<String, String>,
    /// By the `/dev/` form of each link target's basename. The maps
    /// stay apart so an exact resolution always wins over a basename
    /// another link happened to carry first.
    basename: BTreeMap<String, String>,
}

impl Uuids {
    fn scan(by_uuid: &Path) -> Self {
        let mut uuids = Self::default();
        let Scan::Names(names) = scan_names(by_uuid, BY_UUID_SCAN_NAMES) else {
            return uuids;
        };
        let entries: Vec<(Vec<u8>, String, PathBuf)> = names
            .into_iter()
            .map(|(name, path)| {
                let uuid = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (name, uuid, path)
            })
            .collect();
        for (_name, uuid, link) in entries {
            let Ok(target) = std::fs::read_link(&link) else {
                continue;
            };
            uuids
                .exact
                .entry(realpath(&link).to_string_lossy().into_owned())
                .or_insert_with(|| uuid.clone());
            if let Some(name) = plain_basename(&target.to_string_lossy()) {
                uuids.basename.entry(format!("/dev/{name}")).or_insert(uuid);
            }
        }
        uuids
    }

    fn lookup(&self, source: &str) -> Option<String> {
        self.exact
            .get(source)
            .or_else(|| self.basename.get(source))
            .cloned()
    }
}

/// Quota mode and inconsistency, either of which sysfs may not prove.
type QuotaFlags = (Option<String>, Option<bool>);

/// One pool's qgroup table, or the detail its read failed with.
type QgroupTable = Result<BTreeMap<String, (i64, i64)>, String>;

/// One pool's cache key: device where present, else source, else
/// mount point. The quota flags and the qgroup table share it.
fn pool_key(mount: &Mount) -> String {
    match (&mount.device, &mount.source) {
        (Some(device), _) => format!("device:{device}"),
        (None, Some(source)) => format!("source:{source}"),
        (None, None) => format!("point:{}", mount.point.display()),
    }
}

/// Quota mode and inconsistency for one btrfs pool, from sysfs.
/// Status callers learn quota by running a qgroup command and
/// failing open, which is exactly how a pool comes to read as
/// quotas-off when a read timed out; the census reads the flags.
fn quota_flags(
    sysfs: &Path,
    uuid: Option<&str>,
    source: Option<&str>,
) -> (Option<String>, Option<bool>) {
    let single =
        |name: &str| !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0']);
    // A known UUID names the directory when sysfs still holds it;
    // a stale by-uuid link falls back to the devices scan, as in
    // Python, rather than leaving the pool unknown.
    let named = uuid.filter(|uuid| single(uuid)).and_then(|uuid| {
        let directory = sysfs.join(uuid);
        directory.is_dir().then_some(directory)
    });
    let directory = match named {
        Some(directory) => Some(directory),
        None => {
            // Exactly one filesystem whose devices/ names the source
            // basename will do. The one name's existence is the
            // question, as in Python; scanning every devices/
            // directory would let an unrelated over-cap one invent
            // a refusal.
            let basename = source.and_then(plain_basename);
            let (Some(basename), Scan::Names(names)) =
                (basename, scan_names(sysfs, SYSFS_SCAN_NAMES))
            else {
                return (None, None);
            };
            let mut found: Vec<PathBuf> = Vec::new();
            for (name, directory) in names {
                if name != b"features"
                    && std::fs::symlink_metadata(directory.join("devices").join(&basename)).is_ok()
                {
                    found.push(directory);
                }
            }
            (found.len() == 1).then(|| found.remove(0))
        }
    };
    let Some(directory) = directory else {
        return (None, None);
    };
    let qgroups = directory.join("qgroups");
    let flag = |name: &str| match read_small(&qgroups.join(name), 128).as_deref() {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    };
    let inconsistent = flag("inconsistent");
    let mode = match flag("enabled") {
        Some(false) => Some("none".to_string()),
        Some(true) => match read_small(&qgroups.join("mode"), 128).as_deref() {
            Some("squota") => Some("simple".to_string()),
            Some("qgroup") => Some("full".to_string()),
            _ => None,
        },
        None => None,
    };
    (mode, inconsistent)
}

/// One measurable slot's fair share of the census budget. Targets
/// in the slot share it, and whatever the slot doesn't spend rolls
/// forward to its peers.
struct Share {
    work: u64,
    work_used: u64,
    deadline: f64,
    exhausted: Option<String>,
}

/// Shared state for one census: the host mount lookup, pool UUIDs
/// and quota flags, and the budget subjects divide fairly.
struct Census<'a> {
    inputs: &'a CensusInputs<'a>,
    /// Records in measuring order, and the unregistered directories
    /// beside them. Both orders are sorted rather than registry
    /// order, since a divided budget makes the order visible in
    /// which rows exhaust.
    records: Vec<&'a CensusRecord>,
    unregistered: Vec<(String, String, PathBuf)>,
    /// The host table judged by parent, or None when it couldn't be
    /// read or wasn't a table at all.
    lookup: Option<MountLookup>,
    mount_error: Option<String>,
    uuids: Uuids,
    /// Every record's known checkouts (Eden ones when a record
    /// names no known set), expanded under either spelling of that
    /// record's roots. A checkout another slot knows still refuses
    /// a target, since the danger doesn't care whose record named it.
    known_checkouts: Vec<PathBuf>,
    /// Quota flags once per pool, keyed as the qgroup cache is.
    quotas: RefCell<BTreeMap<String, QuotaFlags>>,
    work_used: u64,
    /// The subject being measured, while one is.
    share: Option<Share>,
}

impl<'a> Census<'a> {
    fn new(inputs: &'a CensusInputs<'a>) -> Self {
        let mut records: Vec<&CensusRecord> = inputs.records.iter().collect();
        records.sort_by(|a, b| {
            (
                &a.slot,
                &a.slot_type,
                &a.machine,
                lexical(&a.slot_path).to_string_lossy(),
            )
                .cmp(&(
                    &b.slot,
                    &b.slot_type,
                    &b.machine,
                    lexical(&b.slot_path).to_string_lossy(),
                ))
        });
        let mut unregistered = inputs.unregistered.to_vec();
        // Type and path, as in Python: the slot name doesn't order
        // the dedupe when names and paths disagree.
        unregistered.sort_by(|a, b| {
            (&a.0, lexical(&a.2).to_string_lossy()).cmp(&(&b.0, lexical(&b.2).to_string_lossy()))
        });
        let (lookup, mount_error) = match inputs.mounts {
            // A duplicate id or a parent cycle is a malformed table:
            // the top-level gap, never a crash and never partial rows.
            Ok(entries) => match MountLookup::new(entries) {
                Some(lookup) => (Some(lookup), None),
                None => (None, Some(mount_table_gap("malformed"))),
            },
            Err(error) => (None, Some(error.clone())),
        };
        // A census with no mount table has no pool to name, so it
        // doesn't scan by-uuid either.
        let uuids = if lookup
            .as_ref()
            .is_some_and(|lookup| !lookup.visible.is_empty())
        {
            Uuids::scan(inputs.by_uuid)
        } else {
            Uuids::default()
        };
        // A census with no table touches nothing. Otherwise every
        // record's checkouts join one set, each under either spelling
        // of that record's roots, without inspecting a checkout.
        let known_checkouts = if mount_error.is_some() {
            Vec::new()
        } else {
            // Every checkout expands under every record's roots:
            // another slot's checkout spelled through this slot's
            // link still claims its targets and its derived links.
            let mut roots: Vec<OwnedRoot> = Vec::new();
            for record in &records {
                roots.push(owned_root(&record.slot_path));
                if let Some(buck_out) = &record.buck_out_root {
                    roots.push(owned_root(buck_out));
                }
            }
            let mut points: Vec<PathBuf> = Vec::new();
            for record in &records {
                let checkouts = if record.known_checkouts.is_empty() {
                    &record.eden_checkouts
                } else {
                    &record.known_checkouts
                };
                for checkout in checkouts {
                    for spelling in spellings(checkout, &roots) {
                        if !points.contains(&spelling) {
                            points.push(spelling);
                        }
                    }
                }
            }
            points
        };
        Self {
            inputs,
            records,
            unregistered,
            lookup,
            mount_error,
            uuids,
            known_checkouts,
            quotas: RefCell::new(BTreeMap::new()),
            work_used: 0,
            share: None,
        }
    }

    /// A fresh row stamped with its discovery time.
    fn row(&self, classification: &'static str, path: String) -> Row {
        let mut row = Row::new(classification, path);
        row.measured_at = (self.inputs.utc_clock)();
        row
    }

    fn pool_of_mount(&self, mount: &Mount) -> Pool {
        let uuid = mount
            .source
            .as_deref()
            .filter(|source| !source.is_empty())
            .and_then(|source| self.uuids.lookup(source));
        // Quota flags once per pool; a pool that isn't btrfs has
        // neither fact, not a mode of none.
        let (quota_mode, quota_inconsistent) = if mount.fstype == "btrfs" {
            let key = pool_key(mount);
            // Cloned out first: a borrow in the `if let` scrutinee
            // lives across the else, where the insert needs it mutably.
            let cached = self.quotas.borrow().get(&key).cloned();
            if let Some(flags) = cached {
                flags
            } else {
                let flags = quota_flags(
                    self.inputs.sysfs_root,
                    uuid.as_deref(),
                    mount.source.as_deref(),
                );
                self.quotas.borrow_mut().insert(key, flags.clone());
                flags
            }
        } else {
            (None, None)
        };
        Pool {
            device: mount.device.clone(),
            source: mount.source.clone(),
            filesystem: Some(mount.fstype.clone()),
            uuid,
            quota_mode,
            quota_inconsistent,
        }
    }

    /// The visible mount holding `path`, by parent. No covering
    /// mount means no pool, never a measured non-btrfs one.
    fn covering_mount(&self, path: &Path) -> Option<Mount> {
        if !path.is_absolute() {
            return None;
        }
        self.lookup.as_ref()?.reach(path).cloned()
    }

    fn visible_mounts(&self) -> Vec<Mount> {
        self.lookup
            .as_ref()
            .map(|lookup| lookup.visible_mounts().into_iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The pool for a path as spelled. Callers resolve a proven
    /// target themselves; nothing here stats through a path the
    /// census hasn't proven, since that path could be a checkout.
    fn pool_of_path(&self, path: &Path) -> (Pool, Option<Mount>) {
        use std::os::unix::ffi::OsStrExt as _;
        if !path.is_absolute() || path.as_os_str().as_bytes().contains(&0) {
            return (Pool::default(), None);
        }
        match self.covering_mount(&lexical(path)) {
            Some(mount) => (self.pool_of_mount(&mount), Some(mount)),
            None => (Pool::default(), None),
        }
    }

    /// Start one measurable slot's share: the remaining work divided
    /// by the remaining subjects, and a wall deadline the same way
    /// from what's left of the census wall. First-come spending would
    /// starve the same alphabetical slots on every audit, so an
    /// exhausted slot stops only itself and its unused share rolls
    /// forward.
    fn begin_subject(&mut self, remaining_subjects: usize) {
        let subjects = remaining_subjects.max(1) as u64;
        let now = (self.inputs.clock)();
        let wall_left = self.inputs.wall_seconds - (now - self.inputs.started);
        self.share = Some(Share {
            work: self.inputs.work_limit.saturating_sub(self.work_used) / subjects,
            work_used: 0,
            deadline: if wall_left <= 0.0 {
                now
            } else {
                now + wall_left / subjects as f64
            },
            exhausted: None,
        });
    }

    fn exhausted(&self) -> Option<String> {
        self.share
            .as_ref()
            .and_then(|share| share.exhausted.clone())
    }

    fn wall_gap() -> String {
        "redirection census wall share for this slot is exhausted".to_string()
    }

    /// Check the slot's wall deadline. Every debit checks it and
    /// the walk checks it again before every entry, since listing a
    /// flat directory and then stat'ing its names are two costs and
    /// only the first one debits. It's checked once more after the
    /// walk, so bytes a last slow stat bought don't publish.
    fn check_wall(&mut self) -> bool {
        let Some(share) = &mut self.share else {
            return true;
        };
        if share.exhausted.is_some() {
            return false;
        }
        if (self.inputs.clock)() >= share.deadline {
            share.exhausted = Some(Self::wall_gap());
            return false;
        }
        true
    }

    /// Spend one entry of the slot's work share. Exactly the share
    /// is a complete walk; the next entry exhausts it.
    fn spend_entry(&mut self) -> bool {
        if !self.check_wall() {
            return false;
        }
        let Some(share) = &mut self.share else {
            return true;
        };
        if share.work_used >= share.work {
            share.exhausted = Some(format!(
                "redirection census work share of {} entries for this slot is exhausted",
                share.work
            ));
            return false;
        }
        share.work_used += 1;
        self.work_used += 1;
        true
    }

    /// One btrfs command's seconds: ten, or the slot's remaining
    /// share, whichever is less. Nothing left stops the slot before
    /// the command runs, and so does a remainder the cleanup alone
    /// would spend. The cleanup a timeout or an output cap needs is
    /// reserved here rather than spent from peers afterwards, so a
    /// clipped command's deadline plus its whole cleanup lands on
    /// the share's own deadline. An allowance the share clipped
    /// carries the wall-share gap, so a command that spends it all
    /// reports the share rather than a timeout measured to when it
    /// started.
    fn command_allowance(&self) -> Result<CommandAllowance, String> {
        let deadline = self
            .share
            .as_ref()
            .map(|share| share.deadline)
            .unwrap_or(self.inputs.started + self.inputs.wall_seconds);
        let remaining = deadline - (self.inputs.clock)();
        if remaining <= COMMAND_CLEANUP_SECONDS {
            return Err(Self::wall_gap());
        }
        if remaining <= COMMAND_SECONDS + COMMAND_CLEANUP_SECONDS {
            return Ok(CommandAllowance {
                seconds: remaining - COMMAND_CLEANUP_SECONDS,
                wall_gap: Some(Self::wall_gap()),
            });
        }
        Ok(CommandAllowance {
            seconds: COMMAND_SECONDS,
            wall_gap: None,
        })
    }
}

/// One slot's redirection record, read without parser detail: the
/// editions' JSON parsers word a failure differently, so the row
/// names only the file.
enum RecordFile {
    Absent,
    Unreadable(i32),
    Malformed,
    /// Over the byte or entry cap, so the slot gets one row rather
    /// than thousands.
    OverLimits,
    /// Entries sorted by repo path.
    Entries(Vec<(String, Value)>),
}

/// A redirection record and the digest of the bounded bytes the
/// census actually read: null when the record was absent,
/// unreadable, or over a cap, present even when it didn't parse.
struct LoadedRecord {
    file: RecordFile,
    sha256: Option<String>,
}

/// The bounded digest audit revalidates a redirection record by.
/// Over a cap reads as no digest, exactly as the census left it.
pub(crate) fn redirection_record_sha256(path: &Path) -> Option<String> {
    load_record(path).sha256
}

fn record_path(slot_path: &Path) -> PathBuf {
    slot_path
        .join(".eden-state")
        .join("wrkslots-redirections.json")
}

fn load_record(path: &Path) -> LoadedRecord {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    let loaded = |file, sha256| LoadedRecord { file, sha256 };
    let mut contents = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| {
        file.take(RECORD_BYTES as u64 + 1)
            .read_to_end(&mut contents)
    });
    match read {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return loaded(RecordFile::Absent, None);
        }
        Err(error) => return loaded(RecordFile::Unreadable(errno_of(&error)), None),
    }
    if contents.len() > RECORD_BYTES {
        return loaded(RecordFile::OverLimits, None);
    }
    let sha256 = Some(format!("{:x}", Sha256::digest(&contents)));
    let Ok(raw) = serde_json::from_slice::<Value>(&contents) else {
        return loaded(RecordFile::Malformed, sha256);
    };
    let Some(object) = raw.as_object() else {
        return loaded(RecordFile::Malformed, sha256);
    };
    // A schema that's present must be the integer 1 exactly; a
    // float or a boolean isn't the schema the writer emits.
    if object
        .get("schema")
        .is_some_and(|schema| schema.as_i64() != Some(1))
    {
        return loaded(RecordFile::Malformed, sha256);
    }
    let Some(redirections) = object.get("redirections").and_then(Value::as_object) else {
        return loaded(RecordFile::Malformed, sha256);
    };
    if redirections.len() > RECORD_ENTRIES {
        return loaded(RecordFile::OverLimits, None);
    }
    let mut entries: Vec<(String, Value)> = redirections
        .iter()
        .map(|(repo_path, entry)| (repo_path.clone(), entry.clone()))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    loaded(RecordFile::Entries(entries), sha256)
}

/// A sane form or derived path from one recorded entry, for the row
/// to carry even when the entry as a whole is malformed.
fn sane_form(entry: &Value) -> Option<String> {
    entry
        .get("form")
        .and_then(Value::as_str)
        .filter(|form| matches!(*form, "bind" | "symlink"))
        .map(str::to_string)
}

fn sane_derived(entry: &Value) -> Option<String> {
    entry
        .get("derived")
        .and_then(Value::as_str)
        .filter(|derived| absolute_string(derived))
        .map(str::to_string)
}

/// One root the slot owns, as spelled and as resolved. Resolution
/// stops at the root: a target's resolved path is the resolved root
/// plus the part below it, so resolution never walks through a link
/// into somewhere else.
struct OwnedRoot {
    spelled: PathBuf,
    resolved: PathBuf,
}

fn owned_root(path: &Path) -> OwnedRoot {
    OwnedRoot {
        spelled: lexical(path),
        resolved: realpath(path),
    }
}

/// A path under either spelling of the roots it sits in, so a
/// checkout spelled through the slot still claims a target spelled
/// through the slot's realpath.
fn spellings(path: &Path, roots: &[OwnedRoot]) -> Vec<PathBuf> {
    // To a closure, as in Python: two roots that resolve alike
    // name the path through either spelling, which one pass from
    // the original spelling can't always reach.
    let mut answer: Vec<PathBuf> = Vec::new();
    let mut pending = vec![lexical(path)];
    while let Some(path) = pending.pop() {
        if answer.contains(&path) {
            continue;
        }
        answer.push(path.clone());
        for root in roots {
            for (from, to) in [
                (&root.spelled, &root.resolved),
                (&root.resolved, &root.spelled),
            ] {
                if from != to {
                    if let Ok(below) = path.strip_prefix(from) {
                        pending.push(to.join(below));
                    }
                }
            }
        }
    }
    answer
}

/// Why a recorded target isn't proven storage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetRefusal {
    Checkout,
    State,
    Symlink,
    Outside,
    Absent,
    NotDirectory,
}

struct ProvenTarget {
    resolved: PathBuf,
    root_resolved: PathBuf,
    identity: (u64, u64),
}

/// Prove a target against owned roots, in the order that keeps the
/// census from touching storage it may not: a `..` component, a
/// known checkout, and `.eden-state` refuse before anything resolves
/// or stats through the target. What survives lies strictly below a
/// root under either spelling, crosses no symlink below that root,
/// and ends at a real directory.
fn prove_target(
    target: &Path,
    roots: &[OwnedRoot],
    checkouts: &[PathBuf],
    state: &[PathBuf],
) -> Result<ProvenTarget, TargetRefusal> {
    use std::os::unix::fs::MetadataExt as _;
    let target = lexical(target);
    if has_parent_component(&target) {
        return Err(TargetRefusal::Outside);
    }
    let claims = |paths: &[PathBuf]| {
        paths.iter().any(|path| {
            !has_parent_component(path)
                && spellings(path, roots)
                    .iter()
                    .any(|spelling| target.starts_with(spelling))
        })
    };
    if claims(checkouts) {
        return Err(TargetRefusal::Checkout);
    }
    if claims(state) {
        return Err(TargetRefusal::State);
    }
    let mut best: Option<(&OwnedRoot, PathBuf, Vec<String>)> = None;
    for root in roots {
        for spelling in [&root.spelled, &root.resolved] {
            if let Some(below) = components_below(&target, spelling) {
                let deeper = best.as_ref().is_none_or(|(_, kept, _)| {
                    spelling.components().count() > kept.components().count()
                });
                if deeper {
                    best = Some((root, spelling.clone(), below));
                }
            }
        }
    }
    let Some((root, spelling, below)) = best else {
        return Err(TargetRefusal::Outside);
    };
    let mut current = spelling;
    let mut identity = (0, 0);
    for part in &below {
        current.push(part);
        let meta = match std::fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(TargetRefusal::Absent);
            }
            Err(_) => return Err(TargetRefusal::NotDirectory),
        };
        if meta.file_type().is_symlink() {
            return Err(TargetRefusal::Symlink);
        }
        if !meta.is_dir() {
            return Err(TargetRefusal::NotDirectory);
        }
        identity = (meta.dev(), meta.ino());
    }
    let mut resolved = root.resolved.clone();
    resolved.extend(&below);
    Ok(ProvenTarget {
        resolved,
        root_resolved: root.resolved.clone(),
        identity,
    })
}

/// One target inventory proved and measurement may price.
#[derive(Clone)]
struct Measurable {
    row: usize,
    resolved: PathBuf,
    /// The covering host mount, when the table has one. Its absence
    /// refuses at measurement time, not inventory, so overlap and
    /// fair shares divide the same targets in both editions.
    mount: Option<Mount>,
    root_resolved: PathBuf,
    identity: (u64, u64),
}

/// What inventory learned about one record, before any measurement.
struct SlotInventory {
    rows: Vec<Row>,
    recorded: BTreeSet<String>,
    measurable: Vec<Measurable>,
    redirection_record: PathBuf,
    redirection_record_sha256: Option<String>,
}

impl Census<'_> {
    fn slot_row(
        &self,
        record: &CensusRecord,
        path: String,
        file: &Path,
        sha256: &Option<String>,
    ) -> Row {
        let mut row = self.row("provable", path);
        row.slot = Some(record.slot.clone());
        row.machine = Some(record.machine.clone());
        row.slot_type = Some(record.slot_type.clone());
        row.generation = record.generation;
        row.record_sha256 = record.record_sha256.clone();
        row.redirection_record_sha256 = sha256.clone();
        row.provenance.record_key = Some(record.record_key.clone());
        row.provenance.redirection_record = Some(file.to_path_buf());
        row.provenance.redirection_record_sha256 = sha256.clone();
        row
    }

    /// Whether the derived path still names the target. Liveness
    /// never gates bytes: a bind that's gone after a reboot erases
    /// nothing the record already proves, so this is a separate fact
    /// on the row. A bind is judged from the host table alone and its
    /// derived path is never stated; a symlink is judged locally
    /// only in the proven host namespace, outside a checkout or a
    /// fuse mount.
    fn derived_state(
        &self,
        form: &str,
        derived_text: &str,
        target: &Path,
        resolved: &Path,
        covering: Option<&Mount>,
    ) -> String {
        let derived = lexical(Path::new(derived_text));
        if form == "bind" {
            if derived == resolved || derived == lexical(target) {
                return "mismatch".to_string();
            }
            let Some(mount) = self
                .visible_mounts()
                .into_iter()
                .find(|mount| mount.point == derived)
            else {
                return "absent".to_string();
            };
            // A device neither mount names proves nothing: two
            // absent devices aren't one filesystem, whatever the
            // roots say.
            let live = covering.is_some_and(|covering| {
                mount.device.is_some()
                    && mount.device == covering.device
                    && resolved.strip_prefix(&covering.point).is_ok_and(|below| {
                        let implied = if below.as_os_str().is_empty() {
                            covering.root.clone()
                        } else {
                            format!(
                                "{}/{}",
                                covering.root.trim_end_matches('/'),
                                below.display()
                            )
                        };
                        lexical(Path::new(&mount.root)) == lexical(Path::new(&implied))
                    })
            });
            return if live { "live" } else { "mismatch" }.to_string();
        }
        if has_parent_component(&derived)
            || self
                .known_checkouts
                .iter()
                .any(|checkout| derived.starts_with(checkout))
            || self
                .visible_mounts()
                .iter()
                .any(|mount| is_fuse(mount) && derived.starts_with(&mount.point))
            || !self.inputs.host_namespace
        {
            return "unchecked".to_string();
        }
        // The recorded spelling, trailing slash included: Linux
        // reports the directory for `link/`, not the link, in both.
        match std::fs::symlink_metadata(derived_text) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "absent".to_string(),
            Ok(meta)
                if meta.file_type().is_symlink()
                    && realpath(Path::new(derived_text)) == resolved =>
            {
                "live".to_string()
            }
            _ => "mismatch".to_string(),
        }
    }

    /// The provable rows of one slot, plus the repo paths its record
    /// names sanely. A mount at a recorded place is that redirection,
    /// however broken its record, so inferred rows need the set even
    /// for entries that didn't earn bytes.
    fn provable_rows(&self, record: &CensusRecord) -> SlotInventory {
        let file = record_path(&record.slot_path);
        let shown = file.to_string_lossy().into_owned();
        let loaded = load_record(&file);
        let sha256 = loaded.sha256;
        let mut inventory = SlotInventory {
            rows: Vec::new(),
            recorded: BTreeSet::new(),
            measurable: Vec::new(),
            redirection_record: file.clone(),
            redirection_record_sha256: sha256.clone(),
        };
        let entries = match loaded.file {
            RecordFile::Absent => return inventory,
            RecordFile::Unreadable(errno) => {
                let mut row = self.slot_row(record, shown.clone(), &file, &sha256);
                row.pool = self.pool_of_path(&file).0;
                row.gaps = vec![format!(
                    "redirection record is unreadable: {shown} (errno {errno})"
                )];
                inventory.rows.push(row);
                return inventory;
            }
            RecordFile::Malformed => {
                let mut row = self.slot_row(record, shown.clone(), &file, &sha256);
                row.pool = self.pool_of_path(&file).0;
                row.gaps = vec![format!("redirection record is malformed: {shown}")];
                inventory.rows.push(row);
                return inventory;
            }
            RecordFile::OverLimits => {
                let mut row = self.slot_row(record, shown.clone(), &file, &sha256);
                row.pool = self.pool_of_path(&file).0;
                row.gaps = vec![format!(
                    "redirection record exceeds the census limits: {shown}"
                )];
                inventory.rows.push(row);
                return inventory;
            }
            RecordFile::Entries(entries) => entries,
        };
        inventory.recorded = entries
            .iter()
            .map(|(repo_path, _)| repo_path.clone())
            .filter(|repo_path| sane_repo_path(repo_path))
            .collect();
        for (repo_path, entry) in &entries {
            if is_buck_out(repo_path) {
                continue;
            }
            let (row, measurable) = self.provable_entry(record, &file, &sha256, repo_path, entry);
            if let Some(measurable) = measurable {
                inventory.measurable.push(Measurable {
                    row: inventory.rows.len(),
                    ..measurable
                });
            }
            inventory.rows.push(row);
        }
        inventory
    }

    /// One recorded entry at inventory time, judged in the order
    /// that keeps the census from touching a target it can't prove:
    /// spelling, checkouts, removal's roots, a real directory, and
    /// the host mount covering it. Liveness is recorded beside the
    /// proof, never as part of it, and measurement waits until
    /// every slot's inventory is finished.
    fn provable_entry(
        &self,
        record: &CensusRecord,
        file: &Path,
        sha256: &Option<String>,
        repo_path: &str,
        entry: &Value,
    ) -> (Row, Option<Measurable>) {
        let target_text = entry.get("target").and_then(Value::as_str);
        let mut row = self.slot_row(
            record,
            target_text
                .map(str::to_string)
                .unwrap_or_else(|| file.to_string_lossy().into_owned()),
            file,
            sha256,
        );
        row.repo_path = Some(repo_path.to_string());
        row.form = sane_form(entry);
        row.derived_path = sane_derived(entry);
        let (Some(form), Some(derived_text), Some(target_text)) = (
            row.form.clone(),
            row.derived_path.clone(),
            target_text.filter(|target| absolute_string(target)),
        ) else {
            row.pool = self.pool_of_path(Path::new(&row.path)).0;
            row.gaps = vec![format!(
                "recorded redirection {repo_path} is malformed in {}",
                file.display()
            )];
            return (row, None);
        };
        if !sane_repo_path(repo_path) {
            row.pool = self.pool_of_path(Path::new(&row.path)).0;
            row.gaps = vec![format!(
                "recorded redirection {repo_path} is malformed in {}",
                file.display()
            )];
            return (row, None);
        }
        let target = PathBuf::from(target_text);
        // The pool as spelled, until the target is proven: resolving
        // it now could walk into a checkout the census may not read.
        row.pool = self.pool_of_path(&target).0;
        // Removal's roots: the slot plus its buck-out root. Cargo,
        // the cache root, and the roots themselves stay outside, and
        // a flat Git checkout equals the slot, so its targets refuse
        // as checkout targets, which is correct.
        let mut roots = vec![owned_root(&record.slot_path)];
        if let Some(buck_out) = &record.buck_out_root {
            roots.push(owned_root(buck_out));
        }
        let state = vec![record.slot_path.join(".eden-state")];
        let proven = match prove_target(&target, &roots, &self.known_checkouts, &state) {
            Ok(proven) => proven,
            Err(refusal) => {
                row.gaps = vec![match refusal {
                    TargetRefusal::Checkout => format!(
                        "recorded redirection {repo_path} target {target_text} is at or under a known checkout, so it is not walked"
                    ),
                    TargetRefusal::State => format!(
                        "recorded redirection {repo_path} target {target_text} is at or under the slot's Eden state, so it is not walked"
                    ),
                    TargetRefusal::Symlink => format!(
                        "recorded redirection {repo_path} target {target_text} crosses a symlink below the storage this slot owns"
                    ),
                    TargetRefusal::Outside => format!(
                        "recorded redirection {repo_path} target {target_text} is outside the storage this slot owns"
                    ),
                    TargetRefusal::Absent => format!(
                        "recorded redirection {repo_path} target {target_text} is absent"
                    ),
                    TargetRefusal::NotDirectory => format!(
                        "recorded redirection {repo_path} target {target_text} is not a real directory"
                    ),
                }];
                return (row, None);
            }
        };
        let resolved = proven.resolved;
        row.resolved_path = Some(resolved.to_string_lossy().into_owned());
        let covering = self.covering_mount(&resolved);
        row.derived_state =
            Some(self.derived_state(&form, &derived_text, &target, &resolved, covering.as_ref()));
        // Every proven target stays in inventory, covering mount or
        // not. The covering refusals wait for measurement, so
        // overlaps are judged across all of them and a slot whose
        // only target has no pool still owns a share.
        row.pool = covering
            .as_ref()
            .map(|mount| self.pool_of_mount(mount))
            .unwrap_or_default();
        row.provenance.mount = covering.clone();
        (
            row,
            Some(Measurable {
                row: 0,
                resolved,
                mount: covering,
                root_resolved: proven.root_resolved,
                identity: proven.identity,
            }),
        )
    }
}

/// What measuring one target learned, gaps in walk order and then
/// the btrfs reader's.
struct Measurement {
    ordinary: Option<i64>,
    subvolumes: Vec<SubvolumeRecord>,
    list_complete: Option<bool>,
    target_is_subvolume: Option<bool>,
    gaps: Vec<String>,
}

/// One directory the walk is inside, with the entries it hasn't
/// priced yet. Holding a descriptor per depth, rather than per
/// sibling, is what keeps a wide tree from exhausting descriptors.
struct Frame {
    file: std::fs::File,
    path: PathBuf,
    entries: VecDeque<std::ffi::OsString>,
}

/// `fstatat` without following a symlink, so a link is a leaf.
fn stat_at(dir: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<rustix::fs::Stat> {
    rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .map_err(std::io::Error::from)
}

/// The sorted entry names of one open directory, or None when the
/// work limit ran out partway through listing it. Every entry listed
/// spends one unit as it's listed, not as the walk visits it, so a
/// listing nobody could afford names no walk gaps in either edition.
/// A listing that fails partway prices nothing from that directory,
/// the way Python's `os.scandir` raising leaves no partial list.
fn list_directory(
    file: &std::fs::File,
    spend: &mut dyn FnMut() -> bool,
) -> std::io::Result<Option<VecDeque<std::ffi::OsString>>> {
    use std::os::unix::ffi::OsStringExt as _;
    let duplicate = rustix::io::dup(file).map_err(std::io::Error::from)?;
    let mut stream = rustix::fs::Dir::new(duplicate).map_err(std::io::Error::from)?;
    let mut names: Vec<Vec<u8>> = Vec::new();
    while let Some(entry) = stream.read() {
        let entry = entry.map_err(std::io::Error::from)?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            if !spend() {
                return Ok(None);
            }
            names.push(name.to_vec());
        }
    }
    names.sort();
    Ok(Some(
        names
            .into_iter()
            .map(std::ffi::OsString::from_vec)
            .collect(),
    ))
}

fn open_target(path: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{openat, OFlags, CWD};
    let fd = openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    Ok(std::fs::File::from(fd))
}

impl Census<'_> {
    /// Measure one proven target. Ordinary entries count allocated
    /// blocks, hardlinked files per name as the cache traversal
    /// counts them; a subvolume root stops the walk and the qgroup
    /// prices it; a mount someone planted inside the target is a gap
    /// rather than slot output. The target itself may be a subvolume
    /// root, and then the walk continues inside it, so its ordinary
    /// files and its qgroup overlap instead of adding up.
    fn measure(&mut self, target: &Path, pool_mount: &Mount) -> Measurement {
        use std::os::unix::fs::MetadataExt as _;
        // The target here is the resolved one. The walk, its gaps,
        // the subvolume records, and the mount-inside-target check
        // all use that spelling beside table points as spelled, since
        // a same-device bind planted under a symlinked spelling is
        // exactly what the check exists to catch; the row keeps the
        // recorded path.
        let mut gaps: Vec<String> = Vec::new();
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut ordinary: i64 = 0;
        // Whether the walk hit a gap a subvolume could hide under,
        // which is what earns a privileged list read on a btrfs pool.
        // A mount gap stays apart from an unreadable directory: a
        // complete same-filesystem list covers the second and never
        // the first, since the list can't see a different filesystem
        // planted inside.
        let mut hidden = false;
        let mut mount_gap = false;
        // The target spends its entry first: a slot with no share
        // left doesn't even stat it. Exhaustion inside the walk is
        // still a measured row with an incomplete list, unlike a
        // later target the spent share never reaches.
        if !self.spend_entry() {
            if let Some(gap) = self.exhausted() {
                gaps.push(gap);
            }
            return Measurement {
                ordinary: None,
                subvolumes: Vec::new(),
                list_complete: Some(false),
                target_is_subvolume: None,
                gaps,
            };
        }
        let btrfs = pool_mount.fstype == "btrfs";
        let target_meta = match std::fs::symlink_metadata(target) {
            Ok(meta) => meta,
            Err(error) => {
                gaps.push(format!(
                    "cannot read directory {} (errno {})",
                    target.display(),
                    errno_of(&error)
                ));
                // The post-walk wall check runs on this path too: a
                // non-btrfs row must not publish past its share.
                if !self.check_wall() {
                    if let Some(gap) = self.exhausted() {
                        gaps.push(gap);
                    }
                    return Measurement {
                        ordinary: None,
                        subvolumes: Vec::new(),
                        list_complete: Some(false),
                        target_is_subvolume: None,
                        gaps,
                    };
                }
                return self.finish_measurement(
                    target, pool_mount, ordinary, gaps, roots, true, false, None,
                );
            }
        };
        let target_dev = target_meta.dev();
        let target_is_subvolume =
            Some(btrfs && (self.inputs.is_subvolume)(target, target_meta.ino()));
        if target_is_subvolume == Some(true) {
            roots.push(target.to_path_buf());
        } else {
            ordinary = ordinary.saturating_add((target_meta.blocks() as i64).saturating_mul(512));
        }
        let points: BTreeSet<PathBuf> = self
            .visible_mounts()
            .into_iter()
            .map(|mount| mount.point)
            .collect();
        let mut frames: Vec<Frame> = Vec::new();
        let mut exhausted_here = false;
        match open_target(target) {
            Ok(file) => match list_directory(&file, &mut || self.spend_entry()) {
                Ok(Some(entries)) => frames.push(Frame {
                    file,
                    path: target.to_path_buf(),
                    entries,
                }),
                Ok(None) => exhausted_here = true,
                Err(error) => {
                    hidden = true;
                    gaps.push(format!(
                        "cannot read directory {} (errno {})",
                        target.display(),
                        errno_of(&error)
                    ));
                }
            },
            Err(error) => {
                hidden = true;
                gaps.push(format!(
                    "cannot read directory {} (errno {})",
                    target.display(),
                    errno_of(&error)
                ));
            }
        }
        while !frames.is_empty() && !exhausted_here {
            let Some(name) = frames
                .last_mut()
                .and_then(|frame| frame.entries.pop_front())
            else {
                frames.pop();
                continue;
            };
            // Before every entry, not only at a directory: the names
            // were debited as they were listed, and the stats of a
            // flat directory are the wall's other half. One stat can
            // still overrun the share, since it runs in this process;
            // the check after the walk keeps its bytes from publishing.
            if !self.check_wall() {
                exhausted_here = true;
                break;
            }
            let path = frames
                .last()
                .expect("a frame the entry came from")
                .path
                .join(&name);
            // Host mount points first, before any stat, so a bound
            // subvolume is a mount gap rather than a layer and the
            // census doesn't touch the filesystem standing there.
            if points.contains(&path) {
                hidden = true;
                mount_gap = true;
                gaps.push(format!("mount point inside the target: {}", path.display()));
                continue;
            }
            let stat = {
                let frame = frames.last().expect("a frame the entry came from");
                stat_at(&frame.file, &name)
            };
            let stat = match stat {
                Ok(stat) => stat,
                // A vanished entry is skipped, as the cache traversal
                // skips one; anything else is a named gap.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    // A subvolume could hide under an entry nobody
                    // could inspect, so the list is earned.
                    hidden = true;
                    gaps.push(format!(
                        "cannot inspect entry {} (errno {})",
                        path.display(),
                        errno_of(&error)
                    ));
                    continue;
                }
            };
            if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
                ordinary = ordinary.saturating_add((stat.st_blocks as i64).saturating_mul(512));
                continue;
            }
            // The device crossing stays after the subvolume test,
            // since a genuine root carries an anonymous device.
            if btrfs && (self.inputs.is_subvolume)(&path, stat.st_ino as u64) {
                roots.push(path);
                continue;
            }
            if stat.st_dev as u64 != target_dev {
                hidden = true;
                mount_gap = true;
                gaps.push(format!("mount point inside the target: {}", path.display()));
                continue;
            }
            ordinary = ordinary.saturating_add((stat.st_blocks as i64).saturating_mul(512));
            // Per directory, before it's opened: a tree of unreadable
            // directories still meets the wall.
            if !self.check_wall() {
                exhausted_here = true;
                break;
            }
            let opened = {
                let frame = frames.last().expect("a frame the entry came from");
                crate::audit_state::open_dir_component(&frame.file, &name)
            };
            match opened {
                Ok(file) => match list_directory(&file, &mut || self.spend_entry()) {
                    Ok(Some(entries)) => frames.push(Frame {
                        file,
                        path,
                        entries,
                    }),
                    Ok(None) => {
                        exhausted_here = true;
                        break;
                    }
                    Err(error) => {
                        hidden = true;
                        gaps.push(format!(
                            "cannot read directory {} (errno {})",
                            path.display(),
                            errno_of(&error)
                        ));
                    }
                },
                Err(error) => {
                    hidden = true;
                    gaps.push(format!(
                        "cannot read directory {} (errno {})",
                        path.display(),
                        errno_of(&error)
                    ));
                }
            }
        }
        // The wall is checked after the walk too, before anything
        // publishes: a walk that spent the share on its last flat
        // directory hasn't earned its numbers.
        if !exhausted_here && !self.check_wall() {
            exhausted_here = true;
        }
        if exhausted_here {
            // Exhaustion nulls the bytes and publishes no partial
            // subvolume list, but the gaps the walk already named
            // stay ahead of it.
            if let Some(gap) = self.exhausted() {
                gaps.push(gap);
            }
            return Measurement {
                ordinary: None,
                subvolumes: Vec::new(),
                list_complete: Some(false),
                target_is_subvolume,
                gaps,
            };
        }
        self.finish_measurement(
            target,
            pool_mount,
            ordinary,
            gaps,
            roots,
            hidden,
            mount_gap,
            target_is_subvolume,
        )
    }

    /// Join the walk to the btrfs reader. A complete walk with no
    /// roots needs no privileged read and proves its own list; a
    /// complete list covers unreadable directories; a mount gap
    /// forces the list incomplete and the ordinary bytes null,
    /// whatever the list says, while per-subvolume numbers the list
    /// did prove may stay beside that false.
    #[allow(clippy::too_many_arguments)]
    fn finish_measurement(
        &mut self,
        target: &Path,
        pool_mount: &Mount,
        ordinary: i64,
        mut gaps: Vec<String>,
        roots: Vec<PathBuf>,
        hidden: bool,
        mount_gap: bool,
        target_is_subvolume: Option<bool>,
    ) -> Measurement {
        let walk_complete = gaps.is_empty();
        let ordinary = walk_complete.then_some(ordinary);
        if pool_mount.fstype != "btrfs" || (roots.is_empty() && !hidden) {
            // No reader was asked. A complete walk proves there are
            // no subvolumes to list, on btrfs or off it; a gapped one
            // proves neither the list nor the bytes.
            return Measurement {
                ordinary,
                subvolumes: Vec::new(),
                list_complete: Some(walk_complete),
                target_is_subvolume,
                gaps,
            };
        }
        let mount = pool_mount;
        // Quota accounting decides pricing before the reader runs:
        // an unknown mode, quotas off, or an inconsistent flag still
        // lists subvolumes, and the row says why nobody priced them.
        let pool = self.pool_of_mount(mount);
        let point = mount.point.display();
        let quota_gap = if pool.quota_inconsistent == Some(true) {
            Some(format!(
                "quota accounting for {point} is inconsistent, so qgroup bytes are not reported"
            ))
        } else if pool.quota_mode.as_deref() == Some("none") {
            Some(format!(
                "quotas are off for {point}, so qgroup bytes are not reported"
            ))
        } else if pool.quota_mode.is_none() {
            Some(format!(
                "quota mode for {point} is unknown, so qgroup bytes are not reported"
            ))
        } else if pool.quota_inconsistent.is_none() {
            // Sysfs named a mode but not whether the accounting
            // holds together, which prices no better than an
            // unknown mode.
            Some(format!(
                "quota inconsistency for {point} is unknown, so qgroup bytes are not reported"
            ))
        } else {
            None
        };
        let price_qgroups = quota_gap.is_none();
        // The wall bounds the reader too, and it's judged before the
        // probe: a walk that spent it earns the wall gap, not a
        // privileged-exec refusal. Exhaustion inside the reader
        // stops this slot, so no partial numbers or subvolume list
        // stand for it, while its peers keep their shares.
        let read = if self.check_wall() {
            let reader = self.inputs.reader;
            let mut budget = || self.command_allowance();
            reader.read(target, mount, &roots, price_qgroups, &mut budget)
        } else {
            Err(self.exhausted().unwrap_or_default())
        };
        let read = match read {
            Ok(read) => read,
            Err(gap) => {
                if let Some(share) = &mut self.share {
                    share.exhausted = Some(gap.clone());
                }
                gaps.push(gap);
                return Measurement {
                    ordinary: None,
                    subvolumes: Vec::new(),
                    list_complete: Some(false),
                    target_is_subvolume,
                    gaps,
                };
            }
        };
        gaps.extend(read.gaps);
        // The quota gap explains unpriced subvolumes, so a read that
        // returned none doesn't carry it, and it follows the
        // reader's own gaps either way.
        if let Some(gap) = quota_gap.filter(|_| !read.records.is_empty()) {
            gaps.push(gap);
        }
        let mut subvolumes = read.records;
        subvolumes.sort_by(|a, b| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()));
        Measurement {
            ordinary: if mount_gap { None } else { ordinary },
            subvolumes,
            list_complete: Some(read.complete && !mount_gap),
            target_is_subvolume,
            gaps,
        }
    }
}

/// Only the topmost candidates count: one under another candidate is
/// mount residue inside a redirection, not a second redirection.
fn topmost<T>(candidates: Vec<T>, point: impl Fn(&T) -> &Path) -> Vec<T> {
    let points: Vec<PathBuf> = candidates
        .iter()
        .map(|candidate| point(candidate).to_path_buf())
        .collect();
    candidates
        .into_iter()
        .filter(|candidate| {
            let own = point(candidate);
            !points
                .iter()
                .any(|other| other != own && own.starts_with(other))
        })
        .collect()
}

impl Census<'_> {
    /// Visible host mounts under a known Eden checkout that no
    /// record names. Nothing under a mount point is read here, not
    /// even a stat: the row claims the likely slot and the pool, and
    /// no bytes. Fuse and the pseudo filesystems aren't storage.
    fn inferred_rows(&self, inventories: &[SlotInventory]) -> Vec<Row> {
        let mounts = self.visible_mounts();
        let checkouts: Vec<(usize, &Path)> = self
            .records
            .iter()
            .enumerate()
            .flat_map(|(index, record)| {
                record
                    .eden_checkouts
                    .iter()
                    .filter(|checkout| !has_parent_component(checkout))
                    .map(move |checkout| (index, checkout.as_path()))
            })
            .collect();
        let mut candidates: Vec<(Mount, usize, String, Pool, String)> = Vec::new();
        for mount in &mounts {
            if !storage_mount(mount) {
                continue;
            }
            // The deepest checkout holding the mount owns it, and the
            // sorted record order settles a checkout two records name,
            // so an overlapping checkout can't produce a second row.
            let mut best: Option<(usize, Vec<String>)> = None;
            for (index, checkout) in &checkouts {
                let Some(parts) = components_below(&mount.point, checkout) else {
                    continue;
                };
                let longer = best
                    .as_ref()
                    .is_none_or(|(_, kept)| parts.len() < kept.len());
                if longer {
                    best = Some((*index, parts));
                }
            }
            let Some((index, parts)) = best else { continue };
            let repo_path = parts.join("/");
            if is_buck_out(&repo_path)
                || inventories[index]
                    .recorded
                    .iter()
                    .any(|known| at_or_under_repo(&repo_path, known))
            {
                continue;
            }
            // Pool and discovery stamp at candidate time, before
            // topmost discards nested mounts, as in Python.
            let pool = self.pool_of_mount(mount);
            candidates.push((
                mount.clone(),
                index,
                repo_path,
                pool,
                (self.inputs.utc_clock)(),
            ));
        }
        topmost(candidates, |(mount, _, _, _, _)| &mount.point)
            .into_iter()
            .map(|(mount, index, repo_path, pool, measured_at)| {
                let record = self.records[index];
                let mut row = Row::new("inferred", mount.point.to_string_lossy().into_owned());
                row.measured_at = measured_at;
                row.repo_path = Some(repo_path);
                row.slot = Some(record.slot.clone());
                row.machine = Some(record.machine.clone());
                row.slot_type = Some(record.slot_type.clone());
                row.pool = pool;
                row.generation = record.generation;
                row.record_sha256 = record.record_sha256.clone();
                row.redirection_record_sha256 =
                    inventories[index].redirection_record_sha256.clone();
                row.provenance.record_key = Some(record.record_key.clone());
                row.provenance.redirection_record =
                    Some(inventories[index].redirection_record.clone());
                row.provenance.redirection_record_sha256 =
                    inventories[index].redirection_record_sha256.clone();
                row.provenance.mount = Some(mount);
                row
            })
            .collect()
    }

    /// Mounts under the Eden mount root that no known checkout
    /// contains, bounded to `<root>/<type>/<name>/<rest>`. A mount
    /// exactly at `<root>/<type>/<name>` is a checkout mount, not a
    /// redirection, whatever its filesystem.
    fn unattributed_mount_rows(&self) -> Vec<Row> {
        let mounts = self.visible_mounts();
        let checkouts: Vec<&Path> = self
            .records
            .iter()
            .flat_map(|record| {
                record
                    .eden_checkouts
                    .iter()
                    .filter(|checkout| !has_parent_component(checkout))
                    .map(PathBuf::as_path)
            })
            .collect();
        let mut candidates: Vec<(Mount, String, String, Pool, String)> = Vec::new();
        for mount in &mounts {
            if !storage_mount(mount)
                || checkouts
                    .iter()
                    .any(|checkout| mount.point.starts_with(checkout))
            {
                continue;
            }
            let Some(parts) = components_below(&mount.point, self.inputs.eden_mount_root) else {
                continue;
            };
            if parts.len() < 3 || !matches!(parts[0].as_str(), "agent" | "validate") {
                continue;
            }
            let repo_path = parts[2..].join("/");
            if is_buck_out(&repo_path) {
                continue;
            }
            let pool = self.pool_of_mount(mount);
            candidates.push((
                mount.clone(),
                parts[0].clone(),
                repo_path,
                pool,
                (self.inputs.utc_clock)(),
            ));
        }
        topmost(candidates, |(mount, _, _, _, _)| &mount.point)
            .into_iter()
            .map(|(mount, slot_type, repo_path, pool, measured_at)| {
                let mut row = Row::new("unattributed", mount.point.to_string_lossy().into_owned());
                row.measured_at = measured_at;
                row.repo_path = Some(repo_path);
                row.slot_type = Some(slot_type);
                row.pool = pool;
                row.provenance.mount = Some(mount);
                row
            })
            .collect()
    }

    /// Derived targets in unregistered slot directories: what a
    /// readable record there names inside that directory, plus the
    /// real `*-target` directories beside it. Nobody claims the
    /// directory, so a malformed, unreadable, or over-cap record
    /// produces no record row and the directory scan still runs.
    /// That's the whole unattributed claim for directories: host
    /// scratch, removed build caches, fenced removal trees, and
    /// unrecorded targets in registered slots aren't inventoried.
    fn unattributed_target_rows(&self) -> Vec<Row> {
        let mut by_path: BTreeMap<String, Row> = BTreeMap::new();
        let mut extra: Vec<Row> = Vec::new();
        let loaded: Vec<LoadedRecord> = self
            .unregistered
            .iter()
            .map(|(_, _, directory)| load_record(&record_path(directory)))
            .collect();
        let directory_row = |census: &Self,
                             origin: &(String, String, PathBuf),
                             sha256: &Option<String>,
                             path: String| {
            let mut row = census.row("unattributed", path);
            row.slot_type = Some(origin.0.clone());
            row.redirection_record_sha256 = sha256.clone();
            row.provenance.origin_directory = Some(origin.clone());
            row.provenance.redirection_record = Some(record_path(&origin.2));
            row.provenance.redirection_record_sha256 = sha256.clone();
            row
        };
        // Recorded form wins over the directory scan, across every
        // directory: the scan only adds what no record named.
        for (origin, loaded) in self.unregistered.iter().zip(&loaded) {
            let directory = &origin.2;
            let RecordFile::Entries(entries) = &loaded.file else {
                continue;
            };
            let roots = vec![owned_root(directory)];
            let checkout = vec![directory.join("checkout")];
            let state = vec![directory.join(".eden-state")];
            for (repo_path, entry) in entries {
                // A sane repo path and a real directory strictly
                // below this directory, outside checkout and
                // .eden-state: /etc, a missing path, and a ../evil
                // key produce no row at all.
                if is_buck_out(repo_path) || !sane_repo_path(repo_path) {
                    continue;
                }
                let Some(target) = entry
                    .get("target")
                    .and_then(Value::as_str)
                    .filter(|target| absolute_string(target))
                else {
                    continue;
                };
                let Ok(proven) = prove_target(Path::new(target), &roots, &checkout, &state) else {
                    continue;
                };
                by_path
                    .entry(proven.resolved.to_string_lossy().into_owned())
                    .or_insert_with(|| {
                        let mut row =
                            directory_row(self, origin, &loaded.sha256, target.to_string());
                        row.repo_path = Some(repo_path.clone());
                        row.form = sane_form(entry);
                        row.derived_path = sane_derived(entry);
                        // Nobody proved ownership, so the row claims
                        // no resolved path or derived state, and its
                        // pool comes from the path as spelled. Only
                        // dedupe uses the resolved spelling.
                        row.pool = self.pool_of_path(Path::new(target)).0;
                        row
                    });
            }
        }
        for (origin, loaded) in self.unregistered.iter().zip(&loaded) {
            let directory = &origin.2;
            let entries = match scan_names(directory, TARGET_SCAN_NAMES) {
                Scan::Names(entries) => entries,
                Scan::Unreadable => continue,
                Scan::OverCap => {
                    let mut row = directory_row(
                        self,
                        origin,
                        &loaded.sha256,
                        directory.to_string_lossy().into_owned(),
                    );
                    row.pool = self.pool_of_path(directory).0;
                    row.gaps = vec![format!(
                        "directory scan exceeds the census limits: {}",
                        directory.display()
                    )];
                    // Each over-cap directory keeps its own row, duplicates included, as in Python.
                    extra.push(row);
                    continue;
                }
            };
            let resolved_directory = realpath(directory);
            for (_name, path) in entries {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let Some(repo_path) = name.strip_suffix("-target") else {
                    continue;
                };
                if is_buck_out(repo_path)
                    || !std::fs::symlink_metadata(&path)
                        .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
                {
                    continue;
                }
                // Dedupe is by resolved path, so a recorded target
                // spelled through `.` or the directory's realpath
                // still wins over the scan that finds the same place.
                let resolved = resolved_directory.join(&name);
                by_path
                    .entry(resolved.to_string_lossy().into_owned())
                    .or_insert_with(|| {
                        let mut row = directory_row(
                            self,
                            origin,
                            &loaded.sha256,
                            path.to_string_lossy().into_owned(),
                        );
                        // The directory is there whatever its name
                        // can't say, so a bare `-target` keeps its row
                        // with a null repo path.
                        row.repo_path = sane_repo_path(repo_path).then(|| repo_path.to_string());
                        row.pool = self.pool_of_path(&path).0;
                        row
                    });
            }
        }
        let mut rows: Vec<Row> = by_path.into_values().collect();
        rows.extend(extra);
        rows
    }
}

/// Whether audit needs the mount table at all. A Git-only audit with
/// no Eden storage on disk passes an empty table and pays nothing
/// for the census.
pub(crate) fn mounts_needed(
    records: &[CensusRecord],
    unregistered: &[(String, String, PathBuf)],
    eden_mount_root: &Path,
) -> bool {
    records.iter().any(|record| {
        !record.eden_checkouts.is_empty()
            // Any error but absence is reason to read the table: a
            // record nobody could stat may still hold targets.
            || !matches!(
                std::fs::symlink_metadata(record_path(&record.slot_path)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            )
    }) || eden_mount_root.is_dir()
        || unregistered.iter().any(|(_, _, directory)| {
            match scan_names(directory, TARGET_SCAN_NAMES) {
                Scan::OverCap => true,
                Scan::Unreadable => false,
                Scan::Names(names) => names.iter().any(|(name, _)| {
                    let name = String::from_utf8_lossy(name);
                    name == ".eden-state" || name.ends_with("-target")
                }),
            }
        })
}

/// The census for audit, sorted provable first and then by slot,
/// repo path, path, and slot type. A needed host table that couldn't
/// be read or parsed publishes no rows and the gap, since partial
/// rows would imply searches that never ran.
pub(crate) fn census(inputs: &CensusInputs) -> CensusResult {
    let mut census = Census::new(inputs);
    if let Some(gap) = census.mount_error.clone() {
        return CensusResult::unavailable(gap);
    }
    // Inventory finishes before measurement, for every slot, so
    // overlapping targets are known before anyone prices one and
    // the budget divides among the slots that can actually spend it.
    let mut inventories: Vec<SlotInventory> = census
        .records
        .clone()
        .iter()
        .map(|record| census.provable_rows(record))
        .collect();
    // Otherwise-provable targets that are identical or nested after
    // resolution all lose their bytes. Identical device and inode
    // under different paths counts too, since a bind can do that.
    let mut by_resolved: BTreeMap<PathBuf, Vec<(usize, usize)>> = BTreeMap::new();
    let mut by_identity: BTreeMap<(u64, u64), Vec<(usize, usize)>> = BTreeMap::new();
    for (slot, inventory) in inventories.iter().enumerate() {
        for (index, measurable) in inventory.measurable.iter().enumerate() {
            by_resolved
                .entry(measurable.resolved.clone())
                .or_default()
                .push((slot, index));
            by_identity
                .entry(measurable.identity)
                .or_default()
                .push((slot, index));
        }
    }
    let mut overlapped: BTreeSet<(usize, usize)> = BTreeSet::new();
    for group in by_identity.values() {
        if group.len() > 1 {
            overlapped.extend(group.iter().copied());
        }
    }
    for (slot, inventory) in inventories.iter().enumerate() {
        for (index, measurable) in inventory.measurable.iter().enumerate() {
            let mut ancestor = Some(measurable.resolved.as_path());
            while let Some(path) = ancestor {
                if let Some(group) = by_resolved.get(path) {
                    for other in group {
                        if *other != (slot, index) {
                            overlapped.insert((slot, index));
                            overlapped.insert(*other);
                        }
                    }
                }
                ancestor = path.parent();
            }
        }
    }
    for (slot, inventory) in inventories.iter_mut().enumerate() {
        let mut kept = Vec::new();
        for (index, measurable) in inventory.measurable.drain(..).enumerate() {
            if overlapped.contains(&(slot, index)) {
                let row = &mut inventory.rows[measurable.row];
                row.overlaps_other_provable_target = true;
                row.gaps = vec![
                    "target overlaps another recorded redirection target, so neither is priced"
                        .to_string(),
                ];
            } else {
                kept.push(measurable);
            }
        }
        inventory.measurable = kept;
    }
    let subjects: Vec<usize> = inventories
        .iter()
        .enumerate()
        .filter(|(_, inventory)| !inventory.measurable.is_empty())
        .map(|(index, _)| index)
        .collect();
    for (position, slot) in subjects.iter().enumerate() {
        census.begin_subject(subjects.len() - position);
        for measurable in inventories[*slot].measurable.clone() {
            // A share an earlier target spent doesn't reach this one:
            // the row keeps its discovery time and a null list, and
            // carries only the exhaustion gap.
            if let Some(gap) = census.exhausted() {
                inventories[*slot].rows[measurable.row].gaps = vec![gap];
                continue;
            }
            // Targets go in repo-path order and share the slot's
            // shares; the row's time is the measurement's start,
            // stamped before the covering refusals below.
            inventories[*slot].rows[measurable.row].measured_at = (inputs.utc_clock)();
            let Some(mount) = &measurable.mount else {
                // No pool, not a measured non-btrfs one: no walk, no
                // bytes, and nothing that claims a list.
                inventories[*slot].rows[measurable.row].gaps = vec![format!(
                    "no mount in the host table covers {}, so the pool is unknown",
                    measurable.resolved.display()
                )];
                continue;
            };
            // A fuse mount, or a mount strictly below the owned root
            // that the root didn't imply, refuses the walk the same
            // way. The walk runs in this namespace while the table is
            // the host's, so host mount points keep it honest.
            if is_fuse(mount)
                || (mount.point != measurable.root_resolved
                    && mount.point.starts_with(&measurable.root_resolved))
            {
                inventories[*slot].rows[measurable.row].gaps = vec![format!(
                    "mount point {} covers the target, so it is not walked",
                    mount.point.display()
                )];
                continue;
            }
            let measured = census.measure(&measurable.resolved, mount);
            let row = &mut inventories[*slot].rows[measurable.row];
            row.ordinary_allocated_bytes = measured.ordinary;
            row.subvolumes = measured.subvolumes;
            row.subvolume_list_complete = measured.list_complete;
            row.target_is_subvolume = measured.target_is_subvolume;
            row.gaps = capped_gaps(measured.gaps);
        }
    }
    let inferred = census.inferred_rows(&inventories);
    let mut rows: Vec<Row> = Vec::new();
    for inventory in inventories {
        rows.extend(inventory.rows);
    }
    rows.extend(inferred);
    rows.extend(census.unattributed_mount_rows());
    rows.extend(census.unattributed_target_rows());
    let rank = |classification: &str| match classification {
        "provable" => 0,
        "inferred" => 1,
        _ => 2,
    };
    rows.sort_by(|a, b| {
        (
            rank(a.classification),
            a.slot.as_deref().unwrap_or(""),
            a.repo_path.as_deref().unwrap_or(""),
            &a.path,
            a.slot_type.as_deref().unwrap_or(""),
        )
            .cmp(&(
                rank(b.classification),
                b.slot.as_deref().unwrap_or(""),
                b.repo_path.as_deref().unwrap_or(""),
                &b.path,
                b.slot_type.as_deref().unwrap_or(""),
            ))
    });
    CensusResult {
        rows: rows
            .into_iter()
            .map(|row| CensusRow {
                json: row.to_json(),
                provenance: row.provenance,
            })
            .collect(),
        gap: None,
    }
}

/// The human section for the payload's rows, header included, or no
/// lines when there are none. Audit glue only prints these.
pub(crate) fn human_lines(rows: &[Value], gap: Option<&str>) -> Vec<String> {
    if let Some(gap) = gap {
        return vec![format!("redirection output: {gap}")];
    }
    if rows.is_empty() {
        return Vec::new();
    }
    let mut lines =
        vec!["redirection output (report only; audit cleans nothing here):".to_string()];
    for row in rows {
        let text = |key: &str| row.get(key).and_then(Value::as_str);
        let classification = text("classification").unwrap_or_default();
        let mut line = format!(
            "  {classification} {} {}: {}",
            text("slot").filter(|text| !text.is_empty()).unwrap_or("-"),
            text("repo_path")
                .filter(|text| !text.is_empty())
                .unwrap_or("-"),
            text("path").unwrap_or_default(),
        );
        if classification == "provable" {
            let bytes = |key: &str| {
                row.get(key)
                    .and_then(Value::as_i64)
                    .map_or_else(|| "unknown".to_string(), |value| value.to_string())
            };
            // No summed subvolume bytes here either: the count and
            // the list's completeness are the honest summary.
            let complete = match row.get("subvolume_list_complete") {
                Some(Value::Bool(true)) => "yes",
                Some(Value::Bool(false)) => "no",
                _ => "unknown",
            };
            line.push_str(&format!(
                " ordinary_allocated={} subvolumes={} subvolume_list_complete={complete} derived={}",
                bytes("ordinary_allocated_bytes"),
                row.get("subvolumes")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
                text("derived_state")
                    .filter(|text| !text.is_empty())
                    .unwrap_or("-"),
            ));
        }
        let pool = row.get("pool").cloned().unwrap_or(Value::Null);
        let field = |key: &str| {
            pool.get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or("-")
        };
        line.push_str(&format!(
            " pool={} {} {} uuid={} quota={}{}",
            field("source"),
            field("filesystem"),
            field("device"),
            field("uuid"),
            field("quota_mode"),
            if pool.get("quota_inconsistent") == Some(&Value::Bool(true)) {
                " inconsistent"
            } else {
                ""
            },
        ));
        lines.push(line);
        if let Some(gaps) = row.get("gaps").and_then(Value::as_array) {
            for gap in gaps.iter().filter_map(Value::as_str) {
                lines.push(format!("    gap: {gap}"));
            }
        }
    }
    lines
}

/// Why the host mount table couldn't be read, from a small shared
/// set of causes. Parser detail and each language's own error
/// wording stay out, since they'd name one table differently, and
/// the label stays `/proc/1/mountinfo` on both routes: it's the
/// host table either way.
fn mount_table_gap(cause: &str) -> String {
    format!("host mount table is unreadable: /proc/1/mountinfo ({cause})")
}

fn mount_table_errno(errno: Option<i32>) -> String {
    match errno {
        Some(errno) if errno != 0 => mount_table_gap(&format!("errno {errno}")),
        _ => mount_table_gap("errno unknown"),
    }
}

/// The errno opening the table gives, when it gives one. The open
/// is nonblocking and nothing is read from it, so learning why
/// `head` failed can't hang the census the way a read could.
fn table_open_gap(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(_) => None,
        Err(error) => Some(mount_table_errno(error.raw_os_error())),
    }
}

/// Decode the backslash and three octal digits the kernel writes for
/// some bytes of a mount-table field, leaving every other backslash
/// as it stands.
fn unescape_mount_field(raw: &[u8]) -> Vec<u8> {
    let octal = |bytes: &[u8]| -> Option<u8> {
        if bytes.len() == 3
            && (b'0'..=b'3').contains(&bytes[0])
            && bytes[1..].iter().all(|byte| (b'0'..=b'7').contains(byte))
        {
            Some((bytes[0] - b'0') * 64 + (bytes[1] - b'0') * 8 + (bytes[2] - b'0'))
        } else {
            None
        }
    };
    let mut answer = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\\' {
            if let Some(byte) = raw.get(index + 1..index + 4).and_then(octal) {
                answer.push(byte);
                index += 4;
                continue;
            }
        }
        answer.push(raw[index]);
        index += 1;
    }
    answer
}

/// One mount table, parsed exactly as Python's `_mount_entries`
/// parses it, or None when a line isn't the shape proc(5) promises.
/// The image module's lenient parser skips malformed rows, which is
/// right for finding one mount and wrong here: a row the census
/// silently dropped could be the bind inside a target, and the two
/// editions would price different storage from one table.
fn parse_mount_table(table: &[u8]) -> Option<Vec<Mount>> {
    use std::os::unix::ffi::OsStringExt as _;
    let table = table.strip_suffix(b"\n")?;
    let mut entries = Vec::new();
    for line in table.split(|byte| *byte == b'\n') {
        let fields: Vec<&[u8]> = line.split(|byte| *byte == b' ').collect();
        let separator = fields
            .iter()
            .enumerate()
            .skip(6)
            .find(|(_index, field)| **field == b"-".as_slice())
            .map(|(index, _field)| index)?;
        if fields.len() < separator + 4 || fields[..separator].iter().any(|f| f.is_empty()) {
            return None;
        }
        let raw = fields[4];
        // Only the source, after the separator, may be empty, and a
        // mount point carries no backslash the kernel wouldn't write.
        let stray = raw.iter().enumerate().any(|(index, byte)| {
            *byte == b'\\'
                && raw.get(index + 1..index + 4).is_none_or(|digits| {
                    digits.len() != 3
                        || !(b'0'..=b'3').contains(&digits[0])
                        || !digits[1..].iter().all(|d| (b'0'..=b'7').contains(d))
                })
        });
        let digits =
            |field: &[u8]| !field.is_empty() && field.iter().all(|byte| byte.is_ascii_digit());
        if !raw.starts_with(b"/") || stray || !digits(fields[0]) || !digits(fields[1]) {
            return None;
        }
        // The ids reach the core, since covering mounts are judged
        // by parent. An id no 64-bit word holds is malformed here,
        // whatever Python's integers could have carried.
        let id = |field: &[u8]| {
            let text = std::str::from_utf8(field).ok()?;
            let significant = text.trim_start_matches('0');
            if significant.is_empty() {
                Some(0)
            } else {
                significant.parse::<u64>().ok()
            }
        };
        let mount_id = id(fields[0])?;
        let parent_id = id(fields[1])?;
        let device = fields[2]
            .iter()
            .position(|byte| *byte == b':')
            .and_then(|at| {
                let (major, rest) = fields[2].split_at(at);
                let minor = &rest[1..];
                (digits(major) && digits(minor)).then(|| {
                    // Python reads these as integers, so leading zeros
                    // don't survive into a row.
                    let shown = |field: &[u8]| {
                        let text = String::from_utf8_lossy(field);
                        let trimmed = text.trim_start_matches('0');
                        if trimmed.is_empty() {
                            "0".to_string()
                        } else {
                            trimmed.to_string()
                        }
                    };
                    format!("{}:{}", shown(major), shown(minor))
                })
            });
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let source = text(&unescape_mount_field(fields[separator + 2]));
        entries.push(Mount {
            mount_id,
            parent_id,
            point: PathBuf::from(std::ffi::OsString::from_vec(unescape_mount_field(raw))),
            root: text(&unescape_mount_field(fields[3])),
            device,
            fstype: text(fields[separator + 1]),
            source: (!source.is_empty()).then_some(source),
        });
    }
    // A duplicate id or a parent cycle isn't a table either.
    MountLookup::new(&entries)?;
    Some(entries)
}

/// Table bytes judged whole: over the bound or malformed is the
/// top-level gap, never a partly believed table.
fn classify_mount_table(table: &[u8]) -> Result<Vec<Mount>, String> {
    if table.len() > MOUNT_TABLE_BYTES {
        return Err(mount_table_gap(&format!(
            "exceeds {MOUNT_TABLE_BYTES} bytes"
        )));
    }
    parse_mount_table(table).ok_or_else(|| mount_table_gap("malformed"))
}

/// The argv that reads the host table as bytes, or None when a
/// coordinator box has no `systemd-run` to ask. A coordinator box
/// reads `/proc/self/mountinfo` through the user manager, where
/// self is a host-namespace process; everyone else reads pid 1's
/// table, which is the host's whether this process shares it or not.
/// `head -c limit+1` is the bound, so an oversized table refuses
/// instead of arriving short.
fn host_table_argv(kind: BoxKind) -> Option<Vec<String>> {
    let head = crate::image_dispatch::which("head").unwrap_or_else(|| "/usr/bin/head".to_string());
    let read = |path: &str| {
        vec![
            head.clone(),
            "-c".to_string(),
            (MOUNT_TABLE_BYTES + 1).to_string(),
            path.to_string(),
        ]
    };
    match kind {
        BoxKind::Coordinator => crate::image_dispatch::which("systemd-run").map(|systemd_run| {
            crate::image_ops::user_manager_argv(&systemd_run, &read("/proc/self/mountinfo"))
        }),
        _ => Some(read("/proc/1/mountinfo")),
    }
}

/// The host mount table in a killable bounded child, spending at
/// most five seconds of the census wall the caller has left. The
/// walk still runs in this process's namespace, so a stale local
/// view can gap or age ordinary files; binds, covering mounts, and
/// mount points inside a target are judged from this table.
pub(crate) fn read_host_mount_table(kind: BoxKind, wall_left: f64) -> Result<Vec<Mount>, String> {
    use crate::image_dispatch::BoundedError;
    if kind == BoxKind::Slot {
        return Err(SLOT_BOX_GAP.to_string());
    }
    // Five seconds of what's left, the cleanup included: the read
    // is read-only and reserves the census cleanup inside that
    // budget the way a btrfs command reserves it inside a share,
    // and a remainder the cleanup alone would spend is the
    // timed-out gap without a child.
    if wall_left <= COMMAND_CLEANUP_SECONDS {
        return Err(mount_table_gap("timed out"));
    }
    let Some(argv) = host_table_argv(kind) else {
        return Err(mount_table_gap("command failed"));
    };
    let timeout = Duration::from_secs_f64(wall_left.min(TABLE_SECONDS) - COMMAND_CLEANUP_SECONDS);
    // The runner caps stdout at limit+1 too, as in Python: a real
    // head makes it moot, and a head from PATH doesn't.
    match crate::image_dispatch::run_bounded_bytes_with(
        &argv,
        timeout,
        Some(MOUNT_TABLE_BYTES + 1),
        Some(STDERR_BYTES),
        COMMAND_TERM_GRACE,
        COMMAND_REAP,
    ) {
        Ok(output) if output.returncode == 0 => classify_mount_table(&output.stdout),
        // Outside a box the child was reading this host's file, so
        // a nonzero head usually means the open failed. Recover
        // only that errno, as Python's child reports it; a
        // coordinator box can't open the host's table from here.
        Ok(_) if kind == BoxKind::None => Err(table_open_gap(Path::new("/proc/1/mountinfo"))
            .unwrap_or_else(|| mount_table_gap("command failed"))),
        Ok(_) => Err(mount_table_gap("command failed")),
        Err(BoundedError::Timeout) => Err(mount_table_gap("timed out")),
        Err(BoundedError::OverCap { .. }) => Err(mount_table_gap("command failed")),
        Err(BoundedError::Spawn { errno, .. }) | Err(BoundedError::Io { errno, .. }) => {
            Err(mount_table_errno(errno))
        }
        Err(BoundedError::Refused(_)) => Err(mount_table_gap("command failed")),
    }
}

/// One number btrfs prints: plain non-negative decimal, in row
/// range. The census reads every btrfs field this way in both
/// editions, so a sign, an underscore, a digit from another script,
/// or a magnitude no 64-bit row holds is a line that didn't parse
/// rather than a number one language's parser happened to accept.
fn btrfs_number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // Judge the significant digits rather than the width, since a
    // long field of leading zeros still names a small number.
    let significant = text.trim_start_matches('0');
    let significant = if significant.is_empty() {
        "0"
    } else {
        significant
    };
    if significant.len() > 19 {
        return None;
    }
    significant.parse::<i64>().ok()
}

/// One line of `btrfs subvolume list -o`, as (root id,
/// filesystem-relative path), in exactly the shape btrfs prints:
/// single spaces, plain decimal fields, and the path as the rest of
/// the line, since a layer name may carry spaces and may even end in
/// one. Anything looser would let one edition price a list the other
/// calls unparsable.
fn parse_subvolume_line(line: &str) -> Option<(i64, String)> {
    let fields: Vec<&str> = line.splitn(9, ' ').collect();
    if fields.len() != 9
        || fields[0] != "ID"
        || fields[2] != "gen"
        || fields[4] != "top"
        || fields[5] != "level"
        || fields[7] != "path"
        || fields[8].is_empty()
    {
        return None;
    }
    let digits = |field: &str| !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit());
    if !digits(fields[3]) || !digits(fields[6]) {
        return None;
    }
    Some((btrfs_number(fields[1])?, fields[8].to_string()))
}

/// The subvolumes `btrfs subvolume list -o` named at or under a
/// target, mapped back to absolute paths, with whether the list was
/// understood whole. List paths are filesystem-relative, so the
/// target's prefix is the pool mount's root plus the target below the
/// mount point; a root of `/` adds nothing, and `<FS_TREE>/` strips
/// once, as the agent-scratch helper already does. An entry outside
/// the prefix in a `-o` list, a duplicate path, an unparsable line,
/// or too many lines makes the list incomplete, since a list that
/// matched nothing must never count as complete.
fn parse_subvolume_list(
    text: &str,
    target: &Path,
    mount: &Mount,
) -> (BTreeMap<PathBuf, i64>, bool) {
    let mut prefix: Vec<String> = mount
        .root
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_string)
        .collect();
    if let Ok(below) = target.strip_prefix(&mount.point) {
        prefix.extend(below.components().filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_string()),
            _ => None,
        }));
    }
    let prefix = prefix.join("/");
    let mut records: BTreeMap<PathBuf, i64> = BTreeMap::new();
    if line_count(text) > LINE_LIMIT {
        return (records, false);
    }
    let mut whole = true;
    for line in text.split('\n') {
        if ascii_trim(line).is_empty() {
            continue;
        }
        let Some((root_id, path)) = parse_subvolume_line(line) else {
            whole = false;
            continue;
        };
        let path = path.strip_prefix("<FS_TREE>/").unwrap_or(&path).to_string();
        if path.starts_with('/') || !sane_repo_path(&path) {
            whole = false;
            continue;
        }
        let below = if prefix.is_empty() {
            Some(path.as_str())
        } else if path == prefix {
            Some("")
        } else {
            path.strip_prefix(&prefix)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        match below {
            Some(below) => {
                let absolute = if below.is_empty() {
                    target.to_path_buf()
                } else {
                    target.join(below)
                };
                if let std::collections::btree_map::Entry::Vacant(entry) = records.entry(absolute) {
                    entry.insert(root_id);
                } else {
                    whole = false;
                }
            }
            None => whole = false,
        }
    }
    (records, whole)
}

/// Referenced and exclusive bytes by qgroup id, from raw `btrfs
/// qgroup show -re --raw` output. This is the one place in this
/// edition that knows the columns: qgroupid, rfer, excl, and the
/// limits behind them. A row with no exclusive field, or with a field
/// that isn't a plain btrfs number, isn't in the answer, and the
/// first line for an id wins even when it's the malformed one, since
/// a repeated id means the table can't be trusted to price that
/// subvolume.
fn parse_qgroups(text: &str) -> BTreeMap<String, (i64, i64)> {
    let mut rows: BTreeMap<String, Option<(i64, i64)>> = BTreeMap::new();
    for line in text.split('\n') {
        // An explicit ASCII whitespace set in both editions, since
        // Python's split and Rust's split_whitespace disagree about
        // separators like \x1c.
        let fields: Vec<&str> = line
            .split([' ', '\t', '\r', '\x0b', '\x0c'])
            .filter(|field| !field.is_empty())
            .collect();
        if fields.len() < 2 {
            continue;
        }
        rows.entry(fields[0].to_string()).or_insert_with(|| {
            if fields.len() < 3 {
                return None;
            }
            Some((btrfs_number(fields[1])?, btrfs_number(fields[2])?))
        });
    }
    rows.into_iter()
        .filter_map(|(id, numbers)| numbers.map(|numbers| (id, numbers)))
        .collect()
}

/// The privileged-exec probe, answering the refusal for one argv.
type Probe = Box<dyn Fn(&[String]) -> Option<String>>;

/// Why one btrfs command produced nothing: the command failed, which
/// is a gap on this row, or the census wall ran out, which stops the
/// census altogether.
enum CommandFailure {
    Failed(String),
    Exhausted(String),
}

/// The unprivileged `btrfs` program, resolved as Python's
/// `admin_program` resolves it: PATH first, then `/usr/sbin`, then
/// `/sbin`, since a service unit's PATH may lack the sbin directories.
/// A privileged command keeps the bare name instead, because sudo
/// resolves it through its own secure path.
fn unprivileged_btrfs() -> Option<String> {
    use std::os::unix::fs::PermissionsExt as _;
    let executable = |path: &Path| {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    std::env::split_paths(&path)
        .map(|dir| dir.join("btrfs"))
        .chain([
            PathBuf::from("/usr/sbin/btrfs"),
            PathBuf::from("/sbin/btrfs"),
        ])
        .find(|candidate| executable(candidate))
        .map(|candidate| candidate.to_string_lossy().into_owned())
}

/// The production btrfs reader: commands through a
/// `PrivilegedRunner`, after a privileged-exec probe that records no
/// canary. Tests inject the runner and the probe, since the probe
/// rightly refuses every sudo in a unit-test build.
///
/// The slot's share bounds the reader as it bounds the walk, since a
/// report-only census must not add a tail of privileged reads to an
/// audit. Each command asks the budget first and gets ten seconds or
/// what remains, whichever is less; a slot with nothing left runs no
/// command at all. The qgroup table, and its failure, are read once
/// per pool: lists and rootids stay per target, but three targets on
/// one filesystem don't buy three whole-filesystem reads.
pub(crate) struct ProductionBtrfsReader {
    runner: Box<dyn PrivilegedRunner>,
    probe: Probe,
    /// The resolved unprivileged program, when this host has one.
    btrfs: Option<String>,
    qgroups: RefCell<BTreeMap<String, QgroupTable>>,
}

impl ProductionBtrfsReader {
    /// The reader audit uses, on subprocesses and the process
    /// environment's privileged-exec policy.
    pub(crate) fn new() -> Self {
        Self {
            runner: Box::new(SubprocessRunner),
            probe: Box::new(|argv| {
                crate::privexec::refusal_probe_with(argv, "redirection census qgroup", &|key| {
                    std::env::var(key).ok()
                })
            }),
            btrfs: unprivileged_btrfs(),
            qgroups: RefCell::new(BTreeMap::new()),
        }
    }

    #[cfg(test)]
    fn with(
        runner: impl PrivilegedRunner + 'static,
        probe: impl Fn(&[String]) -> Option<String> + 'static,
    ) -> Self {
        Self {
            runner: Box::new(runner),
            probe: Box::new(probe),
            btrfs: Some("btrfs".to_string()),
            qgroups: RefCell::new(BTreeMap::new()),
        }
    }

    /// One command's stdout, or why it produced nothing. The budget
    /// is asked before anything runs. Failure detail is normalized
    /// in both editions, since it reaches a row: the runner's strict
    /// UTF-8, cap, and spawn words, a timeout the share clipped as
    /// the share running out, and for a nonzero exit the first
    /// non-empty stderr line, else stdout's, trimmed and capped.
    fn command(
        &self,
        argv: Vec<String>,
        stdout_cap: usize,
        budget: CommandBudget,
    ) -> Result<String, CommandFailure> {
        let allowance = budget().map_err(CommandFailure::Exhausted)?;
        let timeout = Duration::from_secs_f64(allowance.seconds);
        // `SubprocessRunner` words its bound after the whole command,
        // with the bound truncated to whole seconds; the census names
        // the timeout itself, so it recognizes exactly that answer.
        let timed_out = format!(
            "{} exceeded its {}-second bound",
            argv.join(" "),
            timeout.as_secs()
        );
        let spec = CommandSpec::new(argv, timeout)
            .with_output_caps(stdout_cap, STDERR_BYTES)
            .with_cleanup(COMMAND_TERM_GRACE, COMMAND_REAP);
        match self.runner.run(&spec) {
            Ok(outcome) if outcome.returncode == 0 => Ok(outcome.stdout),
            Ok(outcome) => {
                let detail = [&outcome.stderr, &outcome.stdout]
                    .into_iter()
                    .flat_map(|stream| stream.split('\n'))
                    .map(ascii_trim)
                    .find(|line| !line.is_empty());
                Err(CommandFailure::Failed(match detail {
                    Some(line) => line.chars().take(512).collect(),
                    None => format!("exited {}", outcome.returncode),
                }))
            }
            Err(error) if error == timed_out => match allowance.wall_gap {
                Some(gap) => Err(CommandFailure::Exhausted(gap)),
                None => Err(CommandFailure::Failed(format!(
                    "timed out after {} seconds",
                    crate::audit_state::fmt_g(allowance.seconds)
                ))),
            },
            Err(error) => Err(CommandFailure::Failed(error)),
        }
    }
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

impl BtrfsReader for ProductionBtrfsReader {
    fn read(
        &self,
        target: &Path,
        pool_mount: &Mount,
        discovered: &[PathBuf],
        price_qgroups: bool,
        budget: CommandBudget,
    ) -> Result<BtrfsRead, String> {
        let point = pool_mount.point.to_string_lossy().into_owned();
        let qgroup_argv = words(&[
            "sudo", "-n", "btrfs", "qgroup", "show", "-re", "--raw", &point,
        ]);
        if let Some(refusal) = (self.probe)(&qgroup_argv) {
            let mut discovered = discovered.to_vec();
            discovered.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
            return Ok(BtrfsRead {
                records: discovered
                    .into_iter()
                    .map(|path| SubvolumeRecord {
                        path,
                        root_id: None,
                        referenced_bytes: None,
                        exclusive_bytes: None,
                    })
                    .collect(),
                gaps: vec![format!("qgroup read is unavailable: {refusal}")],
                complete: false,
            });
        }
        let mut gaps: Vec<String> = Vec::new();
        let mut complete = false;
        let mut known: BTreeMap<PathBuf, Option<i64>> = BTreeMap::new();
        let shown = target.to_string_lossy().into_owned();
        let list_argv = words(&["sudo", "-n", "btrfs", "subvolume", "list", "-o", &shown]);
        match self.command(list_argv, LIST_BYTES, budget) {
            Ok(text) => {
                let (listed, whole) = parse_subvolume_list(&text, target, pool_mount);
                complete = whole;
                if !whole {
                    gaps.push(format!("btrfs subvolume list for {shown} is unparsable"));
                }
                known.extend(
                    listed
                        .into_iter()
                        .map(|(path, root_id)| (path, Some(root_id))),
                );
            }
            Err(CommandFailure::Failed(detail)) => {
                gaps.push(format!("btrfs subvolume list for {shown} failed: {detail}"));
            }
            Err(CommandFailure::Exhausted(gap)) => return Err(gap),
        }
        // The roots the list didn't name: the target itself, which
        // `-o` output doesn't carry, or everything when the list
        // failed. Their root ids come from the unprivileged command,
        // in sorted order like every other order a shared budget can
        // show, and a failure there leaves the id null for the qgroup
        // step to name.
        let mut missing: Vec<PathBuf> = discovered
            .iter()
            .filter(|path| !known.contains_key(*path))
            .cloned()
            .collect();
        missing.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
        missing.dedup();
        for path in missing {
            let shown = path.to_string_lossy().into_owned();
            let root_id = match &self.btrfs {
                Some(program) => {
                    let argv = words(&[program, "inspect-internal", "rootid", &shown]);
                    match self.command(argv, ROOTID_BYTES, budget) {
                        Ok(text) => btrfs_number(ascii_trim(&text)),
                        Err(CommandFailure::Failed(_detail)) => None,
                        Err(CommandFailure::Exhausted(gap)) => return Err(gap),
                    }
                }
                None => {
                    // The budget is still asked, as Python asks it
                    // before its runner reports the tool missing.
                    let _allowance = budget()?;
                    None
                }
            };
            known.insert(path, root_id);
        }
        // Quota accounting that may not price, or nothing with a
        // root id, means the qgroup table isn't read at all: no
        // privileged command runs just to price nobody. A pool's
        // table and its failure are both cached, but a wall share
        // running out isn't a property of the pool, so it isn't.
        let qgroups = if price_qgroups && known.values().any(Option::is_some) {
            let key = pool_key(pool_mount);
            let cached = self.qgroups.borrow().get(&key).cloned();
            let table = match cached {
                Some(table) => table,
                None => {
                    let table = match self.command(qgroup_argv, QGROUP_BYTES, budget) {
                        Ok(text) if line_count(&text) > LINE_LIMIT => {
                            Err(format!("output exceeds {LINE_LIMIT} lines"))
                        }
                        Ok(text) => Ok(parse_qgroups(&text)),
                        Err(CommandFailure::Failed(detail)) => Err(detail),
                        Err(CommandFailure::Exhausted(gap)) => return Err(gap),
                    };
                    self.qgroups.borrow_mut().insert(key, table.clone());
                    table
                }
            };
            match table {
                Ok(table) => Some(table),
                Err(detail) => {
                    gaps.push(format!("btrfs qgroup read for {point} failed: {detail}"));
                    None
                }
            }
        } else {
            None
        };
        let mut known: Vec<(PathBuf, Option<i64>)> = known.into_iter().collect();
        known.sort_by(|a, b| a.0.to_string_lossy().cmp(&b.0.to_string_lossy()));
        let mut records: Vec<SubvolumeRecord> = Vec::new();
        for (path, root_id) in known {
            let mut record = SubvolumeRecord {
                path,
                root_id,
                referenced_bytes: None,
                exclusive_bytes: None,
            };
            match root_id {
                None => gaps.push(format!(
                    "cannot read the root id of subvolume {}",
                    record.path.display()
                )),
                Some(root_id) => {
                    // A failed qgroup read already named itself, so it
                    // doesn't also name every subvolume it couldn't price.
                    if let Some(qgroups) = &qgroups {
                        match qgroups.get(&format!("0/{root_id}")) {
                            Some((referenced, exclusive)) => {
                                record.referenced_bytes = Some(*referenced);
                                record.exclusive_bytes = Some(*exclusive);
                            }
                            None => gaps.push(format!(
                                "no qgroup for subvolume {} (root id {root_id})",
                                record.path.display()
                            )),
                        }
                    }
                }
            }
            records.push(record);
        }
        records.sort_by(|a, b| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()));
        Ok(BtrfsRead {
            records,
            gaps,
            complete,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_ops::RunOutcome;
    use std::cell::RefCell;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A temp tree with the fixture names both editions use, so a
    /// reviewer can diff the intent against the Python tests.
    struct Fixture {
        base: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "wrkslots-redirection-census-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            Self {
                base: std::fs::canonicalize(&base).unwrap(),
            }
        }

        fn mkdir(&self, rest: &str) -> PathBuf {
            let path = self.base.join(rest);
            std::fs::create_dir_all(&path).unwrap();
            path
        }

        fn file(&self, rest: &str) -> PathBuf {
            let path = self.base.join(rest);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![b'x'; 8192]).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn mount(point: &Path, fstype: &str, source: &str, device: &str) -> Mount {
        Mount {
            mount_id: 0,
            parent_id: 0,
            point: point.to_path_buf(),
            fstype: fstype.to_string(),
            source: Some(source.to_string()),
            device: Some(device.to_string()),
            root: "/".to_string(),
        }
    }

    /// Give placeholder mounts the ids and parents normal mounting
    /// would: each sits on the deepest earlier mount at or above
    /// it. A test about hidden mounts or cycles spells its own ids,
    /// and a table with any spelled id is left alone.
    fn linked(mounts: &Result<Vec<Mount>, String>) -> Result<Vec<Mount>, String> {
        let Ok(mounts) = mounts else {
            return mounts.clone();
        };
        if mounts.iter().any(|mount| mount.mount_id != 0) {
            return Ok(mounts.clone());
        }
        let mut answer: Vec<Mount> = Vec::new();
        for mount in mounts {
            let mut mount = mount.clone();
            mount.mount_id = answer.len() as u64 + 1;
            mount.parent_id = answer
                .iter()
                .filter(|earlier| mount.point.starts_with(&earlier.point))
                .max_by_key(|earlier| (earlier.point.components().count(), earlier.mount_id))
                .map_or(0, |earlier| earlier.mount_id);
            answer.push(mount);
        }
        Ok(answer)
    }

    fn census_record(slot: &str, slot_path: PathBuf, eden: Vec<PathBuf>) -> CensusRecord {
        CensusRecord {
            slot: slot.to_string(),
            machine: "node-a".to_string(),
            slot_type: "agent".to_string(),
            slot_path,
            buck_out_root: None,
            known_checkouts: eden.clone(),
            eden_checkouts: eden,
            generation: Some(7),
            record_sha256: Some("record-digest".to_string()),
            record_key: ("node-a".to_string(), slot.to_string(), 7),
        }
    }

    /// Sysfs quota flags for the fixture pool, full by default.
    fn write_quota(fixture: &Fixture, enabled: &str, mode: &str, inconsistent: &str) {
        let qgroups = fixture.mkdir("sysfs/pool-uuid/qgroups");
        fixture.mkdir("sysfs/pool-uuid/devices/md0");
        std::fs::write(qgroups.join("enabled"), enabled).unwrap();
        std::fs::write(qgroups.join("mode"), mode).unwrap();
        std::fs::write(qgroups.join("inconsistent"), inconsistent).unwrap();
    }

    fn entry(form: &str, derived: &Path, target: &Path) -> Value {
        json!({
            "form": form,
            "derived": derived.to_string_lossy(),
            "target": target.to_string_lossy(),
        })
    }

    fn write_record(slot_path: &Path, redirections: Value) {
        let state = slot_path.join(".eden-state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("wrkslots-redirections.json"),
            json!({"schema": 1, "redirections": redirections}).to_string(),
        )
        .unwrap();
    }

    fn allocated(paths: &[PathBuf]) -> i64 {
        paths
            .iter()
            .map(|path| std::fs::symlink_metadata(path).unwrap().blocks() as i64 * 512)
            .sum()
    }

    /// One Eden slot whose record names `layer-out` through a symlink,
    /// returning the record, its target, and its checkout.
    fn recorded_slot(fixture: &Fixture) -> (CensusRecord, PathBuf, PathBuf) {
        let slot_path = fixture.mkdir("slots/eden-a");
        let target = fixture.mkdir("slots/eden-a/layer-out-target");
        let checkout = fixture.mkdir("eden-mounts/agent/eden-a");
        fixture.mkdir("derived");
        let derived = fixture.base.join("derived/layer-out");
        std::os::unix::fs::symlink(&target, &derived).unwrap();
        write_record(
            &slot_path,
            json!({"layer-out": entry("symlink", &derived, &target)}),
        );
        (
            census_record("eden-a", slot_path, vec![checkout.clone()]),
            target,
            checkout,
        )
    }

    /// Census inputs a fixture can adjust one field at a time. The
    /// clock stands still unless a test moves it, and the subvolume
    /// test names directories rather than inode 256.
    struct Run {
        records: Vec<CensusRecord>,
        unregistered: Vec<(String, String, PathBuf)>,
        mount_root: PathBuf,
        mounts: Result<Vec<Mount>, String>,
        by_uuid: PathBuf,
        sysfs: PathBuf,
        host_namespace: bool,
        subvolumes: BTreeSet<PathBuf>,
        work_limit: u64,
        wall_seconds: f64,
        /// Fixed by default; a test about discovery versus
        /// measurement times swaps in a ticking one.
        utc: std::rc::Rc<dyn Fn() -> String>,
    }

    impl Run {
        fn new(fixture: &Fixture) -> Self {
            write_quota(fixture, "1\n", "qgroup\n", "0\n");
            Self {
                records: Vec::new(),
                unregistered: Vec::new(),
                mount_root: fixture.base.join("eden-mounts"),
                mounts: Ok(Vec::new()),
                by_uuid: fixture.base.join("by-uuid"),
                sysfs: fixture.base.join("sysfs"),
                host_namespace: true,
                subvolumes: BTreeSet::new(),
                work_limit: WORK_LIMIT,
                wall_seconds: WALL_SECONDS,
                utc: std::rc::Rc::new(|| "2026-12-28T12:00:00+00:00".to_string()),
            }
        }

        fn run(&self) -> Vec<Value> {
            let reader = |_: &Path,
                          _: &Mount,
                          _: &[PathBuf],
                          _: bool,
                          _: CommandBudget|
             -> Result<BtrfsRead, String> {
                panic!("no privileged read was expected")
            };
            self.run_with(&reader)
        }

        fn run_with(&self, reader: &dyn BtrfsReader) -> Vec<Value> {
            self.run_clock(reader, &|| 0.0)
        }

        fn run_clock(&self, reader: &dyn BtrfsReader, clock: &dyn Fn() -> f64) -> Vec<Value> {
            let result = self.run_result(reader, clock);
            assert_eq!(result.gap, None);
            result.rows.into_iter().map(|row| row.json).collect()
        }

        fn run_result(&self, reader: &dyn BtrfsReader, clock: &dyn Fn() -> f64) -> CensusResult {
            let subvolumes = self.subvolumes.clone();
            let mounts = linked(&self.mounts);
            census(&CensusInputs {
                records: &self.records,
                unregistered: &self.unregistered,
                eden_mount_root: &self.mount_root,
                mounts: &mounts,
                reader,
                is_subvolume: &move |path, _inode| subvolumes.contains(path),
                by_uuid: &self.by_uuid,
                work_limit: self.work_limit,
                wall_seconds: self.wall_seconds,
                sysfs_root: &self.sysfs,
                host_namespace: self.host_namespace,
                started: 0.0,
                clock,
                utc_clock: &*self.utc,
            })
        }
    }

    fn subvolume(path: &Path, root_id: i64, referenced: i64, exclusive: i64) -> SubvolumeRecord {
        SubvolumeRecord {
            path: path.to_path_buf(),
            root_id: Some(root_id),
            referenced_bytes: Some(referenced),
            exclusive_bytes: Some(exclusive),
        }
    }

    fn unregistered(slot: &str, path: PathBuf) -> (String, String, PathBuf) {
        ("agent".to_string(), slot.to_string(), path)
    }

    /// One record naming `targets` through absent symlinks outside
    /// its checkout (`repo`, absolute target). An absent derived link
    /// keeps proven bytes, so fixtures that care about something else
    /// don't have to plant links.
    fn slot_record(fixture: &Fixture, slot: &str, targets: &[(&str, &Path)]) -> CensusRecord {
        let slot_path = fixture.mkdir(&format!("slots/{slot}"));
        let checkout = fixture.mkdir(&format!("eden-mounts/agent/{slot}"));
        fixture.mkdir("derived");
        let mut redirections = serde_json::Map::new();
        for (repo, target) in targets {
            redirections.insert(
                (*repo).to_string(),
                entry(
                    "symlink",
                    &fixture
                        .base
                        .join(format!("derived/{slot}-{}", repo.replace('/', "-"))),
                    target,
                ),
            );
        }
        write_record(&slot_path, Value::Object(redirections));
        census_record(slot, slot_path, vec![checkout])
    }

    fn row_for<'a>(rows: &'a [Value], repo: &str) -> &'a Value {
        rows.iter()
            .find(|row| row["repo_path"] == repo)
            .unwrap_or_else(|| panic!("no row for {repo}: {rows:#?}"))
    }

    fn no_totals(row: &Value) {
        assert!(row.get("subvolume_referenced_bytes").is_none(), "{row:#?}");
        assert!(row.get("subvolume_exclusive_bytes").is_none(), "{row:#?}");
    }

    /// A mount with the ids a test about hidden mounts spells itself.
    fn with_ids(mut mount: Mount, mount_id: u64, parent_id: u64) -> Mount {
        mount.mount_id = mount_id;
        mount.parent_id = parent_id;
        mount
    }

    #[test]
    fn recorded_target_with_nested_subvolumes_and_pool_uuid() {
        let fixture = Fixture::new("recorded");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let data = fixture.file("slots/eden-a/layer-out-target/data.bin");
        let plain = fixture.mkdir("slots/eden-a/layer-out-target/plain");
        let inside = fixture.file("slots/eden-a/layer-out-target/plain/inside.bin");
        let layer_a = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        fixture.file("slots/eden-a/layer-out-target/layer-a/hidden.bin");
        let nested = fixture.mkdir("slots/eden-a/layer-out-target/layer-a/nested");
        // A buck-out entry beside it produces no row at all.
        let buck_target = fixture.mkdir("slots/eden-a/buck-out-target");
        write_record(
            &record.slot_path,
            json!({
                "buck-out": entry("symlink", &fixture.base.join("derived/buck-out"), &buck_target),
                "buck-out/nested": entry("symlink", &fixture.base.join("derived/x"), &buck_target),
                "layer-out": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &target,
                ),
            }),
        );
        fixture.mkdir("by-uuid");
        std::os::unix::fs::symlink("/dev/md0", fixture.base.join("by-uuid/pool-uuid")).unwrap();
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer_a.clone());
        // The list names a nested root the walk never entered.
        let reader = |_: &Path,
                      _: &Mount,
                      discovered: &[PathBuf],
                      price: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert!(price, "full quotas may price qgroups");
            assert_eq!(discovered, std::slice::from_ref(&layer_a));
            Ok(BtrfsRead {
                records: vec![
                    subvolume(&nested, 257, 32768, 16384),
                    subvolume(&layer_a, 256, 16384, 8192),
                ],
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(rows.len(), 1, "{rows:#?}");
        let row = &rows[0];
        assert_eq!(row["classification"], "provable");
        assert_eq!(row["repo_path"], "layer-out");
        assert_eq!(row["slot"], "eden-a");
        assert_eq!(row["machine"], "node-a");
        assert_eq!(row["slot_type"], "agent");
        assert_eq!(row["form"], "symlink");
        assert_eq!(
            row["pool"],
            json!({
                "device": "0:44",
                "source": "/dev/md0",
                "filesystem": "btrfs",
                "uuid": "pool-uuid",
                "quota_mode": "full",
                "quota_inconsistent": false,
            })
        );
        assert_eq!(
            row["ordinary_allocated_bytes"],
            allocated(&[target.clone(), data, plain, inside])
        );
        // Shared layers publish no summed total: no sum of leaf
        // qgroups is a chargeable or deletion-return number, so the
        // per-subvolume fields are all there is.
        no_totals(row);
        assert_eq!(row["subvolumes"][0]["root_id"], 256);
        assert_eq!(row["subvolumes"][0]["referenced_bytes"], 16384);
        assert_eq!(row["subvolumes"][0]["exclusive_bytes"], 8192);
        assert_eq!(row["subvolumes"][1]["root_id"], 257);
        assert_eq!(row["subvolumes"][1]["referenced_bytes"], 32768);
        assert_eq!(row["subvolume_list_complete"], true);
        assert_eq!(row["target_is_subvolume"], false);
        assert_eq!(row["overlaps_other_provable_target"], false);
        assert_eq!(row["derived_state"], "live");
        assert_eq!(row["resolved_path"], target.to_string_lossy().as_ref());
        // Identity: the snapshot glue handed in, the digest of the
        // record bytes actually read, and the fixed injected clock.
        assert_eq!(row["generation"], 7);
        assert_eq!(row["record_sha256"], "record-digest");
        assert_eq!(row["measured_at"], "2026-12-28T12:00:00+00:00");
        {
            use sha2::{Digest as _, Sha256};
            let bytes = std::fs::read(record_path(&fixture.base.join("slots/eden-a"))).unwrap();
            assert_eq!(
                row["redirection_record_sha256"],
                format!("{:x}", Sha256::digest(&bytes))
            );
        }
        assert_eq!(row["gaps"], json!([]));
    }

    #[test]
    fn inferred_tool_added_mount_under_a_known_checkout() {
        let fixture = Fixture::new("inferred");
        let (record, _target, checkout) = recorded_slot(&fixture);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&checkout, "fuse.eden", "eden", "0:50"),
            // Stacked at one point: the last row wins.
            mount(&checkout.join("other-out"), "ext4", "/dev/old", "8:2"),
            mount(&checkout.join("other-out"), "btrfs", "/dev/md0", "0:44"),
            // Residue inside the inferred redirection.
            mount(
                &checkout.join("other-out/inner"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
            mount(&checkout.join("fuse-out"), "fuse", "x", "0:51"),
            // Pseudo filesystems aren't redirection storage either.
            mount(&checkout.join("tmpfs-out"), "tmpfs", "tmpfs", "0:52"),
            mount(&checkout.join("proc-out"), "proc", "proc", "0:53"),
            // At and under the recorded place.
            mount(&checkout.join("layer-out"), "btrfs", "/dev/md0", "0:44"),
            mount(
                &checkout.join("layer-out/nested"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
            mount(&checkout.join("buck-out"), "btrfs", "/dev/md0", "0:44"),
            mount(&checkout.join("buck-out/x"), "btrfs", "/dev/md0", "0:44"),
        ]);
        let rows = run.run();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        assert_eq!(rows[0]["classification"], "provable");
        let row = &rows[1];
        assert_eq!(row["classification"], "inferred");
        assert_eq!(row["repo_path"], "other-out");
        assert_eq!(row["slot"], "eden-a");
        assert_eq!(row["machine"], "node-a");
        assert_eq!(
            row["path"],
            checkout.join("other-out").to_string_lossy().as_ref()
        );
        assert_eq!(row["derived_path"], Value::Null);
        assert_eq!(row["form"], Value::Null);
        assert_eq!(row["pool"]["source"], "/dev/md0");
        assert_eq!(row["pool"]["quota_mode"], "full");
        assert_eq!(row["pool"]["quota_inconsistent"], false);
        assert_eq!(row["ordinary_allocated_bytes"], Value::Null);
        no_totals(row);
        assert_eq!(row["subvolumes"], json!([]));
        assert_eq!(row["subvolume_list_complete"], Value::Null);
        assert_eq!(row["derived_state"], Value::Null);
        assert_eq!(row["resolved_path"], Value::Null);
        assert_eq!(row["generation"], 7);
        assert_eq!(row["record_sha256"], "record-digest");
        assert_eq!(row["measured_at"], "2026-12-28T12:00:00+00:00");
        assert_eq!(row["gaps"], json!([]));
    }

    #[test]
    fn unattributed_mount_and_unregistered_targets() {
        let fixture = Fixture::new("unattributed");
        let orphan = fixture.mkdir("slots/orphan");
        let recorded = fixture.mkdir("slots/orphan/layer-out-target");
        let stray = fixture.mkdir("slots/orphan/other-target");
        fixture.mkdir("slots/orphan/buck-out-target");
        fixture.file("slots/orphan/file-target");
        let derived = fixture.base.join("eden-mounts/agent/orphan/layer-out");
        write_record(
            &orphan,
            json!({
                "buck-out": entry(
                    "bind",
                    &fixture.base.join("x"),
                    &fixture.base.join("slots/orphan/buck-out-target"),
                ),
                "layer-out": entry("bind", &derived, &recorded),
                "relative": {"form": "bind", "derived": "/x", "target": "relative"},
            }),
        );
        let gone = fixture.base.join("eden-mounts/agent/gone/layer-out");
        let mut run = Run::new(&fixture);
        run.unregistered = vec![unregistered("orphan", orphan)];
        run.mounts = Ok(vec![
            mount(&fixture.base, "btrfs", "/dev/md0", "0:44"),
            // A checkout mount, whatever its filesystem.
            mount(
                &fixture.base.join("eden-mounts/agent/gone"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
            mount(&gone, "btrfs", "/dev/md0", "0:44"),
            mount(&gone.join("inner"), "btrfs", "/dev/md0", "0:44"),
            mount(
                &fixture.base.join("eden-mounts/validate/gone/buck-out"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
            mount(
                &fixture.base.join("elsewhere/agent/gone/layer-out"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
        ]);
        let rows = run.run();
        assert_eq!(rows.len(), 3, "{rows:#?}");
        let summary: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|row| {
                (
                    row["classification"].as_str().unwrap(),
                    row["repo_path"].as_str().unwrap_or("-"),
                    row["path"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(summary.contains(&("unattributed", "layer-out", gone.to_string_lossy().as_ref())));
        assert!(summary.contains(&("unattributed", "other", stray.to_string_lossy().as_ref())));
        // The recorded form won over the directory scan for one path.
        let recorded_row = rows
            .iter()
            .find(|row| row["path"] == recorded.to_string_lossy().as_ref())
            .unwrap();
        assert_eq!(recorded_row["form"], "bind");
        assert_eq!(recorded_row["slot"], Value::Null);
        assert_eq!(recorded_row["machine"], Value::Null);
        assert_eq!(recorded_row["slot_type"], "agent");
        assert_eq!(recorded_row["pool"]["source"], "/dev/md0");
        assert_eq!(recorded_row["ordinary_allocated_bytes"], Value::Null);
        // Nobody proved ownership: no resolved path, no derived
        // state, and no record identity.
        assert_eq!(recorded_row["resolved_path"], Value::Null);
        assert_eq!(recorded_row["derived_state"], Value::Null);
        assert_eq!(recorded_row["generation"], Value::Null);
        assert_eq!(recorded_row["record_sha256"], Value::Null);
        assert_eq!(recorded_row["gaps"], json!([]));
    }

    #[test]
    fn unreadable_tree_nulls_ordinary_bytes_and_names_the_gap() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let fixture = Fixture::new("unreadable");
        let (record, target, _checkout) = recorded_slot(&fixture);
        fixture.file("slots/eden-a/layer-out-target/data.bin");
        let locked = fixture.mkdir("slots/eden-a/layer-out-target/locked");
        fixture.file("slots/eden-a/layer-out-target/locked/hidden.bin");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        // A subvolume could hide under the locked directory, so the
        // walk earns the list read; a complete same-filesystem list
        // covers an unreadable directory, unlike a mount gap.
        let reader = |_: &Path,
                      _: &Mount,
                      discovered: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert!(discovered.is_empty());
            Ok(BtrfsRead {
                records: Vec::new(),
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0]["path"], target.to_string_lossy().as_ref());
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        no_totals(&rows[0]);
        assert_eq!(rows[0]["subvolume_list_complete"], true);
        assert_eq!(rows[0]["target_is_subvolume"], false);
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "cannot read directory {} (errno 13)",
                locked.display()
            )])
        );
    }

    #[test]
    fn failed_qgroup_read_keeps_ordinary_and_unpriced_subvolumes() {
        let fixture = Fixture::new("qgroup");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let data = fixture.file("slots/eden-a/layer-out-target/data.bin");
        let layer_a = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer_a.clone());
        let gap = format!(
            "btrfs qgroup read for {} failed: quotas are not enabled",
            fixture.base.display()
        );
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            Ok(BtrfsRead {
                records: vec![SubvolumeRecord {
                    path: layer_a.clone(),
                    root_id: Some(256),
                    referenced_bytes: None,
                    exclusive_bytes: None,
                }],
                gaps: vec![gap.clone()],
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(
            rows[0]["ordinary_allocated_bytes"],
            allocated(&[target, data])
        );
        no_totals(&rows[0]);
        assert_eq!(rows[0]["subvolumes"][0]["referenced_bytes"], Value::Null);
        assert_eq!(rows[0]["subvolumes"][0]["exclusive_bytes"], Value::Null);
        assert_eq!(rows[0]["subvolume_list_complete"], true);
        assert_eq!(rows[0]["subvolumes"][0]["root_id"], 256);
        assert_eq!(rows[0]["gaps"], json!([gap]));
    }

    #[test]
    fn dead_bind_absent_symlink_and_mismatch_keep_their_bytes() {
        let fixture = Fixture::new("identity");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let data = fixture.file("slots/eden-a/layer-out-target/data.bin");
        let other = fixture.mkdir("slots/eden-a/other-target");
        let third = fixture.mkdir("slots/eden-a/third-target");
        let elsewhere = fixture.mkdir("slots/eden-a/elsewhere");
        // The derived link now names another directory the slot owns.
        std::fs::remove_file(fixture.base.join("derived/layer-out")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fixture.base.join("derived/layer-out")).unwrap();
        write_record(
            &record.slot_path,
            json!({
                "layer-out": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &target,
                ),
                "other": entry(
                    "bind",
                    &fixture.base.join("derived/other"),
                    &other,
                ),
                "z-third": entry(
                    "symlink",
                    &fixture.base.join("derived/third"),
                    &third,
                ),
            }),
        );
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        let rows = run.run();
        assert_eq!(rows.len(), 3, "{rows:#?}");
        // Ownership comes from the record plus removal's roots, so
        // liveness is a separate fact: a repointed link, a bind the
        // table doesn't hold (a reboot took it), and a link that's
        // gone all keep the bytes the record already proves.
        assert_eq!(rows[0]["derived_state"], "mismatch");
        assert_eq!(
            rows[0]["ordinary_allocated_bytes"],
            allocated(&[target, data])
        );
        assert_eq!(rows[1]["derived_state"], "absent");
        assert_eq!(rows[1]["ordinary_allocated_bytes"], allocated(&[other]));
        assert_eq!(rows[2]["derived_state"], "absent");
        assert_eq!(rows[2]["ordinary_allocated_bytes"], allocated(&[third]));
        for row in &rows {
            assert_eq!(row["gaps"], json!([]), "{row:#?}");
            assert_eq!(row["subvolume_list_complete"], true);
        }
    }

    #[test]
    fn a_spent_work_share_stops_the_slot_and_its_later_targets() {
        let fixture = Fixture::new("work");
        let (record, target, _checkout) = recorded_slot(&fixture);
        for name in ["a.bin", "b.bin", "c.bin"] {
            fixture.file(&format!("slots/eden-a/layer-out-target/{name}"));
        }
        let other = fixture.mkdir("slots/eden-a/other-target");
        std::os::unix::fs::symlink(&other, fixture.base.join("derived/other")).unwrap();
        write_record(
            &record.slot_path,
            json!({
                "layer-out": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &target,
                ),
                "other": entry(
                    "symlink",
                    &fixture.base.join("derived/other"),
                    &other,
                ),
            }),
        );
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        // One subject, so its share is the whole limit: the target
        // itself plus two of its files.
        run.work_limit = 3;
        let rows = run.run();
        let gap = "redirection census work share of 3 entries for this slot is exhausted";
        assert_eq!(rows.len(), 2, "{rows:#?}");
        for row in &rows {
            assert_eq!(row["ordinary_allocated_bytes"], Value::Null);
            no_totals(row);
            assert_eq!(row["subvolumes"], json!([]));
            assert_eq!(row["gaps"], json!([gap]));
        }
        // The walk that ran out has an incomplete list; the later
        // target the spent share never reached wasn't measured at all.
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[1]["subvolume_list_complete"], Value::Null);
        assert_eq!(rows[1]["target_is_subvolume"], Value::Null);
        // Exactly the share is a complete walk, not an exhausted one.
        run.work_limit = 5;
        let rows = run.run();
        assert!(rows.iter().all(|row| row["gaps"] == json!([])), "{rows:#?}");
    }

    #[test]
    fn wall_share_exhaustion_names_the_share_like_python() {
        let fixture = Fixture::new("wall");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        run.wall_seconds = 2.5;
        let ticks = RefCell::new(0.0);
        let clock = || {
            let mut now = ticks.borrow_mut();
            *now += 2.5;
            *now
        };
        let reader =
            |_: &Path,
             _: &Mount,
             _: &[PathBuf],
             _: bool,
             _: CommandBudget|
             -> Result<BtrfsRead, String> { panic!("no privileged read was expected") };
        let rows = run.run_clock(&reader, &clock);
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census wall share for this slot is exhausted"])
        );
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        // Exhaustion before the target stat is still a measured row
        // with an incomplete list.
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[0]["target_is_subvolume"], Value::Null);
    }

    #[test]
    fn malformed_record_and_target_outside_owned_storage() {
        let fixture = Fixture::new("malformed");
        let (record, target, checkout) = recorded_slot(&fixture);
        let file = record_path(&record.slot_path);
        std::fs::write(&file, "{not json").unwrap();
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0]["repo_path"], Value::Null);
        assert_eq!(rows[0]["path"], file.to_string_lossy().as_ref());
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "redirection record is malformed: {}",
                file.display()
            )])
        );

        // A target outside the slot refuses as outside storage, and
        // one a symlink component moves out of it says so by name,
        // because resolution never walks through a link.
        let outside = fixture.mkdir("outside-target");
        let escape = fixture.base.join("slots/eden-a/escape");
        std::os::unix::fs::symlink(&fixture.base, &escape).unwrap();
        write_record(
            &run.records[0].slot_path,
            json!({
                "escaped": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &escape.join("outside-target"),
                ),
                "layer-out": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &outside,
                ),
                "odd": {"form": "hardlink", "derived": "/x", "target": "/y"},
            }),
        );
        let rows = run.run();
        assert_eq!(rows.len(), 3, "{rows:#?}");
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "recorded redirection escaped target {} crosses a symlink below the storage this slot owns",
                escape.join("outside-target").display()
            )])
        );
        assert_eq!(rows[0]["resolved_path"], Value::Null);
        assert_eq!(
            rows[1]["gaps"],
            json!([format!(
                "recorded redirection layer-out target {} is outside the storage this slot owns",
                outside.display()
            )])
        );
        assert_eq!(
            rows[2]["gaps"],
            json!([format!(
                "recorded redirection odd is malformed in {}",
                file.display()
            )])
        );
        let _ = (target, checkout);
    }

    #[test]
    fn empty_inputs_and_a_git_only_audit_reads_no_mounts() {
        let fixture = Fixture::new("empty");
        let run = Run::new(&fixture);
        assert_eq!(run.run(), Vec::<Value>::new());
        assert_eq!(human_lines(&[], None), Vec::<String>::new());

        // A Git record, a plain unregistered directory, and no Eden
        // mount root: audit doesn't read the mount table.
        let slot_path = fixture.mkdir("slots/git-a");
        let plain = fixture.mkdir("slots/plain");
        let records = vec![census_record("git-a", slot_path.clone(), Vec::new())];
        let unregistered_dirs = vec![unregistered("plain", plain.clone())];
        let mount_root = fixture.base.join("eden-mounts");
        assert!(!mounts_needed(&records, &unregistered_dirs, &mount_root));
        fixture.mkdir("slots/plain/other-target");
        assert!(mounts_needed(&records, &unregistered_dirs, &mount_root));
        assert!(mounts_needed(&records, &[], &fixture.mkdir("eden-mounts")));
        // No record file and no checkout contributes nothing.
        let mut run = Run::new(&fixture);
        run.records = records;
        assert_eq!(run.run(), Vec::<Value>::new());
        // A stray valid record file is different now: the record plus
        // removal's roots prove its entries, so this one censuses its
        // slot and refuses a target outside them. Audit needs the
        // table for the file alone, too.
        write_record(
            &slot_path,
            json!({"layer-out": {"form": "bind", "derived": "/x", "target": "/y"}}),
        );
        assert!(mounts_needed(
            &run.records,
            &[],
            &fixture.base.join("no-eden")
        ));
        let rows = run.run();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(
            rows[0]["gaps"],
            json!([
                "recorded redirection layer-out target /y is outside the storage this slot owns"
            ])
        );
    }

    #[test]
    fn qgroup_and_subvolume_list_parsers() {
        let mut pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        pool.root = "/users/test".to_string();
        let target = Path::new("/data/slots/eden-a/layer-out-target");
        let text = "\
ID 256 gen 10 top level 5 path users/test/slots/eden-a/layer-out-target/layer-a
ID 257 gen 11 top level 256 path users/test/slots/eden-a/layer-out-target/layer-a/nested
ID 258 gen 12 top level 5 path users/test/slots/eden-a/layer-out-target2/evil
ID 259 gen 13 top level 5 path users/test/other
ID 260 gen 14 top level 5 path users/test/slots/eden-a/layer-out-target/layer b

";
        let (records, whole) = parse_subvolume_list(text, target, &pool);
        // An entry outside the computed prefix in a `-o` list means
        // the list wasn't understood whole, however clean the rest
        // is; the entries that did map still count.
        assert!(!whole);
        assert_eq!(records.len(), 3, "{records:?}");
        assert_eq!(records[&target.join("layer-a")], 256);
        assert_eq!(records[&target.join("layer-a/nested")], 257);
        assert_eq!(records[&target.join("layer b")], 260);
        // One unparsable line makes the list incomplete; the lines
        // that parsed still count as records.
        let (records, whole) =
            parse_subvolume_list(&format!("{text}not a subvolume line\n"), target, &pool);
        assert!(!whole);
        assert_eq!(records.len(), 3);
        // A root mount adds no prefix.
        pool.root = "/".to_string();
        let (records, whole) = parse_subvolume_list(
            "ID 256 gen 10 top level 5 path slots/eden-a/layer-out-target/layer-a\n",
            target,
            &pool,
        );
        assert!(whole);
        assert_eq!(records[&target.join("layer-a")], 256);

        let qgroups = parse_qgroups(
            "qgroupid         rfer         excl     max_rfer     max_excl  groupid\n\
             0/256        16384         8192        none         none     ---\n\
             0/257      1048576       999424        none         none     ---\n\
             0/258\x1c16384\x1c8192\n\
             garbage line\n",
        );
        assert_eq!(qgroups["0/256"], (16384, 8192));
        assert_eq!(qgroups["0/257"], (1048576, 999424));
        // Fields split on an explicit ASCII whitespace set in both
        // editions, so \x1c separates nothing here.
        assert_eq!(qgroups.len(), 2);
    }

    /// Every command a fake runner was asked, with its allowance, its
    /// stdout and stderr caps, and its cleanup bounds.
    type Calls = std::rc::Rc<
        RefCell<
            Vec<(
                Vec<String>,
                Duration,
                Option<usize>,
                Option<usize>,
                Option<(Duration, Duration)>,
            )>,
        >,
    >;

    /// A runner that answers btrfs commands from fixture text and
    /// records every argv, so no test runs btrfs or sudo.
    struct FakeRunner {
        list: Result<RunOutcome, String>,
        qgroup: Result<RunOutcome, String>,
        rootids: BTreeMap<String, String>,
        calls: Calls,
        /// A shared clock and what the list reading spends of it.
        spend: Option<(std::rc::Rc<RefCell<f64>>, f64)>,
    }

    fn full_allowance() -> impl FnMut() -> Result<CommandAllowance, String> {
        || {
            Ok(CommandAllowance {
                seconds: 10.0,
                wall_gap: None,
            })
        }
    }

    fn outcome(stdout: &str) -> RunOutcome {
        RunOutcome {
            returncode: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn fake_runner(
        list: Result<RunOutcome, String>,
        qgroup: Result<RunOutcome, String>,
        calls: Calls,
    ) -> FakeRunner {
        FakeRunner {
            list,
            qgroup,
            rootids: BTreeMap::new(),
            calls,
            spend: None,
        }
    }

    fn new_calls() -> Calls {
        std::rc::Rc::new(RefCell::new(Vec::new()))
    }

    impl PrivilegedRunner for FakeRunner {
        fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
            self.calls.borrow_mut().push((
                spec.argv.clone(),
                spec.timeout,
                spec.stdout_cap,
                spec.stderr_cap,
                spec.cleanup,
            ));
            if spec.argv.iter().any(|word| word == "list") {
                if let Some((now, seconds)) = &self.spend {
                    *now.borrow_mut() += seconds;
                }
                self.list.clone()
            } else if spec.argv.iter().any(|word| word == "qgroup") {
                self.qgroup.clone()
            } else if spec.argv.iter().any(|word| word == "rootid") {
                match self.rootids.get(spec.argv.last().unwrap()) {
                    Some(root_id) => Ok(outcome(root_id)),
                    None => Ok(RunOutcome {
                        returncode: 1,
                        stdout: String::new(),
                        stderr: "no such subvolume".to_string(),
                    }),
                }
            } else {
                panic!("unexpected command {:?}", spec.argv)
            }
        }
    }

    #[test]
    fn production_reader_lists_rootids_and_qgroups() {
        let pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        let target = PathBuf::from("/data/slots/eden-a/layer-out-target");
        let layer_a = target.join("layer-a");
        let runner = FakeRunner {
            // `-o` doesn't carry the target itself.
            list: Ok(outcome(
                "ID 256 gen 10 top level 5 path slots/eden-a/layer-out-target/layer-a\n\
                 ID 257 gen 11 top level 256 path slots/eden-a/layer-out-target/layer-a/nested\n",
            )),
            qgroup: Ok(outcome(
                "qgroupid rfer excl max_rfer max_excl groupid\n\
                 0/255 65536 32768 none none ---\n\
                 0/256 16384 8192 none none ---\n",
            )),
            rootids: [(target.to_string_lossy().into_owned(), "255\n".to_string())]
                .into_iter()
                .collect(),
            calls: std::rc::Rc::new(RefCell::new(Vec::new())),
            spend: None,
        };
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let read = reader
            .read(
                &target,
                &pool,
                &[target.clone(), layer_a],
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert!(read.complete);
        // The nested root has no qgroup line, and only it is named.
        assert_eq!(
            read.gaps,
            vec![format!(
                "no qgroup for subvolume {} (root id 257)",
                target.join("layer-a/nested").display()
            )]
        );
        assert_eq!(read.records.len(), 3);
        assert_eq!(read.records[0].path, target);
        assert_eq!(read.records[0].root_id, Some(255));
        assert_eq!(read.records[0].referenced_bytes, Some(65536));
        assert_eq!(read.records[1].exclusive_bytes, Some(8192));
        assert_eq!(read.records[2].referenced_bytes, None);
    }

    #[test]
    fn production_reader_probe_refusal_and_command_failures() {
        let pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        let target = PathBuf::from("/data/slots/eden-a/layer-out-target");
        let layer_a = target.join("layer-a");
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let runner = FakeRunner {
            list: Ok(outcome("")),
            qgroup: Ok(outcome("")),
            rootids: BTreeMap::new(),
            calls: calls.clone(),
            spend: None,
        };
        let reader = ProductionBtrfsReader::with(runner, |argv| {
            assert_eq!(argv.join(" "), "sudo -n btrfs qgroup show -re --raw /data");
            Some("privileged-exec-refused: test".to_string())
        });
        let read = reader
            .read(
                &target,
                &pool,
                std::slice::from_ref(&layer_a),
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert!(!read.complete);
        assert_eq!(
            read.gaps,
            vec!["qgroup read is unavailable: privileged-exec-refused: test"]
        );
        assert_eq!(read.records[0].root_id, None);
        assert!(calls.borrow().is_empty(), "a probe runs no command");

        // A failed list falls back to the discovered roots, whose ids
        // the unprivileged command names, and a timed out qgroup says
        // so in the census's words.
        let runner = FakeRunner {
            list: Ok(RunOutcome {
                returncode: 1,
                stdout: String::new(),
                stderr: "  ERROR: not a subvolume\n".to_string(),
            }),
            qgroup: Err(
                "sudo -n btrfs qgroup show -re --raw /data exceeded its 10-second bound"
                    .to_string(),
            ),
            rootids: [(layer_a.to_string_lossy().into_owned(), "256\n".to_string())]
                .into_iter()
                .collect(),
            calls: std::rc::Rc::new(RefCell::new(Vec::new())),
            spend: None,
        };
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let read = reader
            .read(
                &target,
                &pool,
                std::slice::from_ref(&layer_a),
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert!(!read.complete);
        assert_eq!(
            read.gaps,
            vec![
                format!(
                    "btrfs subvolume list for {} failed: ERROR: not a subvolume",
                    target.display()
                ),
                "btrfs qgroup read for /data failed: timed out after 10 seconds".to_string(),
            ]
        );
        assert_eq!(read.records.len(), 1);

        // Nothing has a root id, so the qgroup table isn't read at
        // all, however it would have answered.
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let runner = FakeRunner {
            list: Ok(RunOutcome {
                returncode: 1,
                stdout: String::new(),
                stderr: "ERROR: not a subvolume\n".to_string(),
            }),
            qgroup: Err("the qgroup command must not run".to_string()),
            rootids: BTreeMap::new(),
            calls: calls.clone(),
            spend: None,
        };
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let read = reader
            .read(
                &target,
                &pool,
                std::slice::from_ref(&layer_a),
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert_eq!(
            read.gaps,
            vec![
                format!(
                    "btrfs subvolume list for {} failed: ERROR: not a subvolume",
                    target.display()
                ),
                format!("cannot read the root id of subvolume {}", layer_a.display()),
            ]
        );
        assert!(
            calls
                .borrow()
                .iter()
                .all(|(argv, ..)| !argv.iter().any(|word| word == "qgroup")),
            "{:?}",
            calls.borrow()
        );
    }

    #[test]
    fn mount_inside_the_target_unreadable_table_and_target_subvolume() {
        let fixture = Fixture::new("inside");
        let (record, target, _checkout) = recorded_slot(&fixture);
        fixture.file("slots/eden-a/layer-out-target/data.bin");
        let planted = fixture.mkdir("slots/eden-a/layer-out-target/planted");
        fixture.file("slots/eden-a/layer-out-target/planted/not-ours.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&planted, "ext4", "/dev/sda1", "8:1"),
        ]);
        let rows = run.run();
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        no_totals(&rows[0]);
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "mount point inside the target: {}",
                planted.display()
            )])
        );

        // An unreadable table censuses nothing at all: partial rows
        // would imply searches that never ran, so the gap stands
        // alone at the top level.
        run.mounts = Err(mount_table_errno(Some(13)));
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> { panic!("no read without a table") };
        let result = run.run_result(&reader, &|| 0.0);
        assert!(result.rows.is_empty());
        assert_eq!(
            result.gap.as_deref(),
            Some("host mount table is unreadable: /proc/1/mountinfo (errno 13)")
        );
        assert_eq!(
            human_lines(&[], result.gap.as_deref()),
            vec![
                "redirection output: host mount table is unreadable: /proc/1/mountinfo (errno 13)"
            ]
        );

        // The target itself is a subvolume root: its own blocks don't
        // count as ordinary, and the walk continues inside it.
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(target.clone());
        let data = fixture.base.join("slots/eden-a/layer-out-target/data.bin");
        let reader = |_: &Path,
                      _: &Mount,
                      discovered: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert_eq!(discovered, std::slice::from_ref(&target));
            Ok(BtrfsRead {
                records: vec![subvolume(&target, 255, 65536, 32768)],
                gaps: Vec::new(),
                complete: true,
            })
        };
        // The planted mount left the table, so its files are ordinary.
        let rows = run.run_with(&reader);
        let planted_file = fixture
            .base
            .join("slots/eden-a/layer-out-target/planted/not-ours.bin");
        assert_eq!(
            rows[0]["ordinary_allocated_bytes"],
            allocated(&[data, planted, planted_file])
        );
        assert_eq!(rows[0]["target_is_subvolume"], true);
        assert_eq!(rows[0]["subvolumes"][0]["exclusive_bytes"], 32768);
        assert_eq!(rows[0]["subvolume_list_complete"], true);
        no_totals(&rows[0]);
    }

    #[test]
    fn bind_target_under_the_buck_out_root_and_malformed_unregistered_record() {
        let fixture = Fixture::new("cache");
        let (mut record, _target, _checkout) = recorded_slot(&fixture);
        // Removal's second root is the buck-out root itself, not the
        // cache root beside its cargo tree, so a priced target lies
        // strictly below that root.
        let buck_out = fixture.mkdir("targets/eden-a/buck-out");
        let target = fixture.mkdir("targets/eden-a/buck-out/layer-out-target");
        let data = fixture.file("targets/eden-a/buck-out/layer-out-target/data.bin");
        record.buck_out_root = Some(buck_out);
        // The derived path naming the target itself is a mismatch,
        // and a mismatch doesn't erase proven bytes.
        write_record(
            &record.slot_path,
            json!({"layer-out": entry("bind", &target, &target)}),
        );
        let orphan = fixture.mkdir("slots/orphan");
        fixture.mkdir("slots/orphan/.eden-state");
        std::fs::write(record_path(&orphan), "{not json").unwrap();
        let stray = fixture.mkdir("slots/orphan/other-target");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.unregistered = vec![unregistered("orphan", orphan)];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        assert_eq!(
            rows[0]["ordinary_allocated_bytes"],
            allocated(&[target, data])
        );
        assert_eq!(rows[0]["derived_state"], "mismatch");
        assert_eq!(rows[0]["subvolume_list_complete"], true);
        assert_eq!(rows[0]["target_is_subvolume"], false);
        assert_eq!(rows[0]["pool"]["quota_mode"], Value::Null);
        assert_eq!(rows[0]["pool"]["quota_inconsistent"], Value::Null);
        no_totals(&rows[0]);
        assert_eq!(rows[1]["path"], stray.to_string_lossy().as_ref());
        assert_eq!(rows[1]["gaps"], json!([]));
    }

    #[test]
    fn the_wall_share_bounds_the_btrfs_reader_and_later_targets() {
        let fixture = Fixture::new("reader-wall");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let layer_a = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let later = fixture.mkdir("slots/eden-a/z-out-target");
        std::os::unix::fs::symlink(&later, fixture.base.join("derived/z-out")).unwrap();
        write_record(
            &record.slot_path,
            json!({
                "layer-out": entry(
                    "symlink",
                    &fixture.base.join("derived/layer-out"),
                    &target,
                ),
                "z-out": entry("symlink", &fixture.base.join("derived/z-out"), &later),
            }),
        );
        let below = target
            .strip_prefix(&fixture.base)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let now = std::rc::Rc::new(RefCell::new(0.0));
        let run_reader = |wall: f64, runner: FakeRunner| {
            let mut run = Run::new(&fixture);
            run.records = vec![census_record(
                &record.slot,
                record.slot_path.clone(),
                record.eden_checkouts.clone(),
            )];
            run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
            run.subvolumes.insert(layer_a.clone());
            run.wall_seconds = wall;
            let reader = ProductionBtrfsReader::with(runner, |_| None);
            let clock_now = now.clone();
            run.run_clock(&reader, &move || *clock_now.borrow())
        };
        let fake = |spend: Option<f64>, list: Result<RunOutcome, String>, calls| FakeRunner {
            list,
            qgroup: Ok(outcome("0/300 10000 4000 none none ---\n")),
            rootids: BTreeMap::new(),
            calls,
            spend: spend.map(|seconds| (now.clone(), seconds)),
        };
        let listed = Ok(outcome(&format!(
            "ID 300 gen 10 top level 5 path {below}/layer-a\n"
        )));

        // A list reading that spends most of the wall leaves the
        // qgroup reading only what remains, not a fresh ten seconds,
        // and the cleanup a timeout or cap would need is reserved
        // inside that remainder instead of spent from peers.
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let rows = run_reader(20.0, fake(Some(18.0), listed.clone(), calls.clone()));
        assert_eq!(
            calls
                .borrow()
                .iter()
                .map(|(argv, timeout, ..)| (argv[3].clone(), *timeout))
                .collect::<Vec<_>>(),
            vec![
                ("subvolume".to_string(), Duration::from_secs(10)),
                ("qgroup".to_string(), Duration::from_secs_f64(1.9)),
            ]
        );
        assert_eq!(rows[0]["subvolumes"][0]["referenced_bytes"], 10000);
        assert_eq!(rows[0]["gaps"], json!([]));
        // Every census command names the short cleanup it reserved,
        // never the runner's mount defaults.
        assert!(
            calls
                .borrow()
                .iter()
                .all(|call| call.4 == Some((Duration::from_millis(50), Duration::from_millis(50)))),
            "{:?}",
            calls.borrow()
        );

        // Nothing left after the list means no qgroup command at all,
        // no partial numbers, and the same gap on the later target.
        *now.borrow_mut() = 0.0;
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let rows = run_reader(20.0, fake(Some(20.0), listed, calls.clone()));
        let gap = "redirection census wall share for this slot is exhausted";
        assert_eq!(calls.borrow().len(), 1, "{:?}", calls.borrow());
        assert!(
            rows.iter().all(|row| row["gaps"] == json!([gap])),
            "{rows:#?}"
        );
        assert!(rows
            .iter()
            .all(|row| row["ordinary_allocated_bytes"] == Value::Null));
        assert!(rows.iter().all(|row| row["subvolumes"] == json!([])));
        // The slot that ran out inside its reader has an incomplete
        // list; its later target keeps a null one.
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[1]["subvolume_list_complete"], Value::Null);

        // A command that times out on an allowance the wall clipped
        // spent the census, so the row names the wall.
        *now.borrow_mut() = 0.0;
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let timed_out = Err(format!(
            "sudo -n btrfs subvolume list -o {} exceeded its 4-second bound",
            target.display()
        ));
        let rows = run_reader(5.0, fake(None, timed_out, calls.clone()));
        let gap = "redirection census wall share for this slot is exhausted";
        assert_eq!(calls.borrow()[0].1, Duration::from_secs_f64(4.9));
        assert!(
            rows.iter().all(|row| row["gaps"] == json!([gap])),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_symlinked_target_refuses_and_shares_follow_sorted_order() {
        let fixture = Fixture::new("resolved");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        // The target stands behind a symlink inside the slot, so the
        // recorded spelling isn't the one the mount table knows.
        let real = fixture.mkdir("slots/eden-a/real/layer-out-target");
        let planted = fixture.mkdir("slots/eden-a/real/layer-out-target/planted");
        fixture.file("slots/eden-a/real/layer-out-target/planted/hidden.bin");
        std::os::unix::fs::symlink(
            fixture.base.join("slots/eden-a/real"),
            fixture.base.join("slots/eden-a/alias"),
        )
        .unwrap();
        let target = fixture.base.join("slots/eden-a/alias/layer-out-target");
        std::fs::remove_file(fixture.base.join("derived/layer-out")).unwrap();
        std::os::unix::fs::symlink(&target, fixture.base.join("derived/layer-out")).unwrap();
        write_record(
            &record.slot_path,
            json!({"layer-out": entry(
                "symlink",
                &fixture.base.join("derived/layer-out"),
                &target,
            )}),
        );
        let mut run = Run::new(&fixture);
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&planted, "ext4", "/dev/sda1", "8:1"),
        ]);
        run.records = vec![record];
        let rows = run.run();
        // Resolution stops at the owned root, so a target crossing a
        // symlink below the slot refuses by name instead of walking
        // wherever the link lands. The mount planted at the real
        // spelling is never reached, and the row keeps the path the
        // record recorded.
        assert_eq!(rows[0]["path"], target.to_string_lossy().as_ref());
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "recorded redirection layer-out target {} crosses a symlink below the storage this slot owns",
                target.display()
            )])
        );
        assert_eq!(rows[0]["resolved_path"], Value::Null);
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        let _ = real;

        // Records supplied in registry order still measure in sorted
        // order, and each slot gets a fair share of what's left.
        let other_path = fixture.mkdir("slots/eden-b");
        let other_checkout = fixture.mkdir("eden-mounts/agent/eden-b");
        for (slot_path, slot, files) in [
            (run.records[0].slot_path.clone(), "eden-a", 7),
            (other_path.clone(), "eden-b", 1),
        ] {
            let plain = fixture.mkdir(&format!("slots/{slot}/plain-out-target"));
            for index in 0..files {
                fixture.file(&format!("slots/{slot}/plain-out-target/f{index}"));
            }
            let derived = fixture.base.join(format!("derived/{slot}-plain"));
            std::os::unix::fs::symlink(&plain, &derived).unwrap();
            write_record(
                &slot_path,
                json!({"plain-out": entry("symlink", &derived, &plain)}),
            );
        }
        let first = run.records.remove(0);
        run.records = vec![
            census_record("eden-b", other_path, vec![other_checkout]),
            first,
        ];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        // Eight entries, two subjects: the expensive first slot gets
        // a share of four and stops there, so the cheap peer still
        // measures whole. First-come spending would have let eden-a
        // take all eight and starved eden-b on every audit.
        run.work_limit = 8;
        let rows = run.run();
        assert_eq!(rows[0]["slot"], "eden-a");
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census work share of 4 entries for this slot is exhausted"])
        );
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[1]["slot"], "eden-b");
        assert_eq!(rows[1]["gaps"], json!([]), "{rows:#?}");
        assert!(rows[1]["ordinary_allocated_bytes"].as_i64().unwrap() > 0);

        // Work is spent as a directory is listed, not as its entries
        // are visited, so an unaffordable listing names no walk gaps.
        run.records.retain(|record| record.slot == "eden-a");
        let planted = fixture.mkdir("slots/eden-a/plain-out-target/a-planted");
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&planted, "ext4", "/dev/sda1", "8:1"),
        ]);
        run.work_limit = 3;
        let rows = run.run();
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census work share of 3 entries for this slot is exhausted"])
        );
    }

    #[test]
    fn mount_table_parsing_and_bare_targets_match_python() {
        let table = b"36 25 0:44 /sub /data rw,relatime shared:1 - btrfs /dev/md0 rw\n\
            37 36 bad / /data/empty rw - ext4  rw\n\
            38 36 000:044 / /data/a\\040b rw - btrfs /dev/md0 rw\n";
        let entries = parse_mount_table(table).unwrap();
        assert_eq!(entries.len(), 3);
        // The ids reach the core, since covering mounts are judged
        // by parent rather than by point.
        assert_eq!((entries[0].mount_id, entries[0].parent_id), (36, 25));
        assert_eq!((entries[1].mount_id, entries[1].parent_id), (37, 36));
        assert_eq!(entries[0].root, "/sub");
        assert_eq!(entries[0].device.as_deref(), Some("0:44"));
        // A malformed device and an empty source are unknown facts,
        // not strings a row could publish.
        assert_eq!(entries[1].device, None);
        assert_eq!(entries[1].source, None);
        assert_eq!(entries[2].device.as_deref(), Some("0:44"));
        assert_eq!(entries[2].point, PathBuf::from("/data/a b"));
        // One malformed line makes the whole table unreadable.
        for bad in [
            &b"36 25 0:44 / /data rw - btrfs /dev/md0 rw"[..],
            &b"garbage\n"[..],
            &b"36 25 0:44 / /data/a\\b rw - btrfs /dev/md0 rw\n"[..],
            &b"36 25 0:44  /data rw - btrfs /dev/md0 rw\n"[..],
            &b"\n"[..],
        ] {
            assert_eq!(parse_mount_table(bad), None, "{bad:?}");
        }
        // One small shared set of causes, labelled with the host
        // table on both routes.
        assert_eq!(
            mount_table_errno(Some(13)),
            "host mount table is unreadable: /proc/1/mountinfo (errno 13)"
        );
        assert_eq!(
            mount_table_errno(None),
            "host mount table is unreadable: /proc/1/mountinfo (errno unknown)"
        );
        assert_eq!(
            classify_mount_table(b"garbage\n").unwrap_err(),
            "host mount table is unreadable: /proc/1/mountinfo (malformed)"
        );
        assert_eq!(
            classify_mount_table(&vec![b'x'; MOUNT_TABLE_BYTES + 1]).unwrap_err(),
            "host mount table is unreadable: /proc/1/mountinfo (exceeds 4194304 bytes)"
        );
        assert_eq!(classify_mount_table(table).unwrap().len(), 3);

        let fixture = Fixture::new("bare");
        // The open errno a failed non-box child recovers, with
        // nothing read from the file.
        assert_eq!(
            table_open_gap(&fixture.base.join("gone")).as_deref(),
            Some("host mount table is unreadable: /proc/1/mountinfo (errno 2)")
        );
        assert_eq!(table_open_gap(&fixture.base), None);
        // A bare `-target` keeps its row, and a bind the table holds
        // no mount for is absent, whatever sits at the derived path
        // in this namespace.
        let (record, target, _checkout) = recorded_slot(&fixture);
        write_record(
            &record.slot_path,
            json!({"layer-out": entry(
                "bind",
                &fixture.base.join("derived/layer-out"),
                &target,
            )}),
        );
        let gone = fixture.mkdir("slots/gone");
        fixture.mkdir("slots/gone/-target");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.unregistered = vec![unregistered("gone", gone.clone())];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        assert_eq!(rows[0]["derived_state"], "absent");
        assert_eq!(rows[0]["gaps"], json!([]));
        assert_eq!(rows[0]["ordinary_allocated_bytes"], allocated(&[target]));
        assert_eq!(rows[1]["repo_path"], Value::Null);
        assert_eq!(
            rows[1]["path"],
            gone.join("-target").to_string_lossy().as_ref()
        );
        // Only plain decimal is a btrfs number, wherever it appears.
        assert!(parse_qgroups(
            "0/256 +16384 8192\n0/257 1_0 1\n0/258 nope 1\n0/258 10 1\n\
             0/259 9223372036854775808 1\n"
        )
        .is_empty());
        let pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        for line in [
            "ID  300 gen 10 top level 5 path users/x/layer-a\n",
            "ID -300 gen 10 top level 5 path users/x/layer-a\n",
            "ID 300 gen 10 top level 5 path users/../layer-a\n",
            "ID 300 gen 10 top level 5 path /users/x/layer-a\n",
        ] {
            let (records, whole) = parse_subvolume_list(line, Path::new("/data"), &pool);
            assert!(!whole && records.is_empty(), "{line}");
        }
        let (records, whole) = parse_subvolume_list(
            "ID 300 gen 10 top level 5 path users/x/layer-a \n",
            Path::new("/data"),
            &pool,
        );
        assert!(whole);
        assert_eq!(records[&PathBuf::from("/data/users/x/layer-a ")], 300);
    }

    #[test]
    fn human_lines_for_the_three_classes() {
        let rows = vec![
            json!({
                "classification": "provable",
                "repo_path": "layer-out",
                "slot": "eden-a",
                "machine": "node-a",
                "slot_type": "agent",
                "path": "/data/slots/eden-a/layer-out-target",
                "derived_path": "/data/eden-mounts/agent/eden-a/layer-out",
                "form": "bind",
                "pool": {
                    "device": "0:44",
                    "source": "/dev/md0",
                    "filesystem": "btrfs",
                    "uuid": "pool-uuid",
                    "quota_mode": "full",
                    "quota_inconsistent": false,
                },
                "ordinary_allocated_bytes": 4096,
                "derived_state": "absent",
                "subvolumes": [{"path": "/x/a"}, {"path": "/x/b"}],
                "subvolume_list_complete": false,
                "gaps": ["cannot read directory /x (errno 13)"],
            }),
            json!({
                "classification": "inferred",
                "repo_path": "other-out",
                "slot": "eden-a",
                "machine": "node-a",
                "slot_type": "agent",
                "path": "/data/eden-mounts/agent/eden-a/other-out",
                "derived_path": null,
                "form": null,
                "pool": {
                    "device": "0:44",
                    "source": "/dev/md0",
                    "filesystem": "btrfs",
                    "uuid": "pool-uuid",
                    "quota_mode": "simple",
                    "quota_inconsistent": true,
                },
                "ordinary_allocated_bytes": null,
                "subvolumes": [],
                "gaps": [],
            }),
            json!({
                "classification": "unattributed",
                "repo_path": "layer-out",
                "slot": null,
                "machine": null,
                "slot_type": "agent",
                "path": "/data/slots/orphan/layer-out-target",
                "derived_path": null,
                "form": null,
                "pool": {
                    "device": null,
                    "source": null,
                    "filesystem": null,
                    "uuid": null,
                    "quota_mode": null,
                    "quota_inconsistent": null,
                },
                "ordinary_allocated_bytes": null,
                "subvolumes": [],
                "gaps": [],
            }),
        ];
        assert_eq!(
            human_lines(&rows, None),
            vec![
                "redirection output (report only; audit cleans nothing here):",
                // A count and the list's completeness, never summed bytes.
                "  provable eden-a layer-out: /data/slots/eden-a/layer-out-target ordinary_allocated=4096 subvolumes=2 subvolume_list_complete=no derived=absent pool=/dev/md0 btrfs 0:44 uuid=pool-uuid quota=full",
                "    gap: cannot read directory /x (errno 13)",
                "  inferred eden-a other-out: /data/eden-mounts/agent/eden-a/other-out pool=/dev/md0 btrfs 0:44 uuid=pool-uuid quota=simple inconsistent",
                "  unattributed - layer-out: /data/slots/orphan/layer-out-target pool=- - - uuid=- quota=-",
            ]
        );
        // Nothing measured reads as unknown, not as a complete list,
        // and the top-level gap replaces the section entirely.
        let mut unmeasured = rows[0].clone();
        unmeasured["subvolume_list_complete"] = Value::Null;
        unmeasured["derived_state"] = Value::Null;
        unmeasured["ordinary_allocated_bytes"] = Value::Null;
        assert!(human_lines(&[unmeasured], None)[1].contains(
            "ordinary_allocated=unknown subvolumes=2 subvolume_list_complete=unknown derived=- "
        ));
        assert_eq!(
            human_lines(&rows, Some(SLOT_BOX_GAP)),
            vec![format!("redirection output: {SLOT_BOX_GAP}")]
        );
    }

    #[test]
    fn fs_tree_wrong_prefix_duplicates_and_line_caps_make_lists_incomplete() {
        let mut pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        pool.root = "/users/test".to_string();
        let target = Path::new("/data/slots/eden-a/layer-out-target");
        let line = |id: i64, path: &str| format!("ID {id} gen 10 top level 5 path {path}\n");
        let below = "users/test/slots/eden-a/layer-out-target";
        // `<FS_TREE>/` strips once, so a clean list maps whole.
        let (records, whole) = parse_subvolume_list(
            &line(256, &format!("<FS_TREE>/{below}/layer-a")),
            target,
            &pool,
        );
        assert!(whole);
        assert_eq!(records[&target.join("layer-a")], 256);
        // Twice isn't a spelling btrfs prints; it stays outside.
        let (records, whole) = parse_subvolume_list(
            &line(256, &format!("<FS_TREE>/<FS_TREE>/{below}/layer-a")),
            target,
            &pool,
        );
        assert!(!whole && records.is_empty());
        // A list that matched nothing must never count as complete,
        // which is what a wrong prefix used to publish.
        let (records, whole) =
            parse_subvolume_list(&line(256, "users/other/layer-a"), target, &pool);
        assert!(!whole && records.is_empty());
        // A duplicate path keeps the first root id and loses wholeness.
        let text = format!(
            "{}{}",
            line(256, &format!("{below}/layer-a")),
            line(999, &format!("{below}/layer-a"))
        );
        let (records, whole) = parse_subvolume_list(&text, target, &pool);
        assert!(!whole);
        assert_eq!(records[&target.join("layer-a")], 256);
        // Over the line cap the list isn't believed at all.
        let (records, whole) = parse_subvolume_list(&"x\n".repeat(LINE_LIMIT + 1), target, &pool);
        assert!(!whole && records.is_empty());

        // Per-field range checks stay, and nothing sums the fields,
        // so i64-max qgroups can't overflow anything.
        let qgroups = parse_qgroups(
            "0/256 9223372036854775807 9223372036854775807\n\
             0/257 9223372036854775807 1\n\
             0/258 1 9223372036854775808\n",
        );
        assert_eq!(qgroups["0/256"], (i64::MAX, i64::MAX));
        assert_eq!(qgroups["0/257"], (i64::MAX, 1));
        assert_eq!(qgroups.len(), 2);
    }

    #[test]
    fn shared_layers_at_i64_max_publish_per_subvolume_bytes_only() {
        let fixture = Fixture::new("i64max");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let layer_a = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let layer_b = fixture.mkdir("slots/eden-a/layer-out-target/layer-b");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer_a.clone());
        run.subvolumes.insert(layer_b.clone());
        // Two layers sharing nearly every extent, each at the top of
        // the range: a summed referenced total would overflow and a
        // summed exclusive one would still be a lie.
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            Ok(BtrfsRead {
                records: vec![
                    subvolume(&layer_a, 256, i64::MAX, i64::MAX),
                    subvolume(&layer_b, 257, i64::MAX, i64::MAX),
                ],
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(rows[0]["ordinary_allocated_bytes"], allocated(&[target]));
        assert_eq!(rows[0]["subvolumes"][0]["referenced_bytes"], i64::MAX);
        assert_eq!(rows[0]["subvolumes"][1]["exclusive_bytes"], i64::MAX);
        no_totals(&rows[0]);
    }

    #[test]
    fn quota_modes_decide_pricing_before_the_reader_runs() {
        // (name, enabled, mode, inconsistent, row mode, priced, gap)
        type Case<'a> = (
            &'a str,
            &'a str,
            &'a str,
            &'a str,
            Value,
            bool,
            Option<&'a str>,
        );
        let cases: &[Case] = &[
            ("simple", "1", "squota", "0", json!("simple"), true, None),
            ("full", "1", "qgroup", "0", json!("full"), true, None),
            (
                "off",
                "0",
                "qgroup",
                "0",
                json!("none"),
                false,
                Some("quotas are off for {point}, so qgroup bytes are not reported"),
            ),
            (
                "inconsistent",
                "1",
                "qgroup",
                "1",
                json!("full"),
                false,
                Some(
                    "quota accounting for {point} is inconsistent, so qgroup bytes are not reported",
                ),
            ),
            (
                "unknown",
                "1",
                "bogus",
                "0",
                Value::Null,
                false,
                Some("quota mode for {point} is unknown, so qgroup bytes are not reported"),
            ),
        ];
        // A flag sysfs doesn't spell as 0 or 1 is unknown, beside the
        // missing file Python's fixture removes outright.
        for (name, enabled, mode, inconsistent, shown, priced, gap) in cases {
            let fixture = Fixture::new(&format!("quota-{name}"));
            let (record, _target, _checkout) = recorded_slot(&fixture);
            let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
            let mut run = Run::new(&fixture);
            write_quota(&fixture, enabled, mode, inconsistent);
            run.records = vec![record];
            run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
            run.subvolumes.insert(layer.clone());
            let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
            let observed = seen.clone();
            let reader = move |_: &Path,
                               _: &Mount,
                               _: &[PathBuf],
                               price: bool,
                               _: CommandBudget|
                  -> Result<BtrfsRead, String> {
                observed.borrow_mut().push(price);
                Ok(BtrfsRead {
                    records: vec![SubvolumeRecord {
                        path: layer.clone(),
                        root_id: Some(256),
                        referenced_bytes: price.then_some(16384),
                        exclusive_bytes: price.then_some(8192),
                    }],
                    // The quota gap follows the reader's own gaps.
                    gaps: vec!["reader gap".to_string()],
                    complete: true,
                })
            };
            let rows = run.run_with(&reader);
            assert_eq!(*seen.borrow(), vec![*priced], "{name}");
            assert_eq!(rows[0]["pool"]["quota_mode"], *shown, "{name}");
            assert_eq!(
                rows[0]["pool"]["quota_inconsistent"],
                *inconsistent == "1",
                "{name}"
            );
            let mut gaps = vec!["reader gap".to_string()];
            if let Some(gap) = gap {
                gaps.push(gap.replace("{point}", &fixture.base.to_string_lossy()));
            }
            assert_eq!(rows[0]["gaps"], json!(gaps), "{name}: {rows:#?}");
            assert_eq!(
                rows[0]["subvolumes"][0]["referenced_bytes"],
                if *priced { json!(16384) } else { Value::Null },
                "{name}"
            );
            assert_eq!(rows[0]["subvolume_list_complete"], true, "{name}");
        }

        // Sysfs naming a mode but not whether the accounting holds
        // together prices no better than an unknown mode. The flag
        // file is missing here, the way the reviewer's probe left it.
        let fixture = Fixture::new("quota-unknown-inconsistency");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let mut run = Run::new(&fixture);
        write_quota(&fixture, "1", "squota", "0");
        std::fs::remove_file(fixture.base.join("sysfs/pool-uuid/qgroups/inconsistent")).unwrap();
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer.clone());
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        let observed = seen.clone();
        let reader = move |_: &Path,
                           _: &Mount,
                           _: &[PathBuf],
                           price: bool,
                           _: CommandBudget|
              -> Result<BtrfsRead, String> {
            observed.borrow_mut().push(price);
            Ok(BtrfsRead {
                records: vec![SubvolumeRecord {
                    path: layer.clone(),
                    root_id: Some(256),
                    referenced_bytes: price.then_some(16384),
                    exclusive_bytes: price.then_some(8192),
                }],
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(*seen.borrow(), vec![false]);
        assert_eq!(rows[0]["pool"]["quota_mode"], "simple");
        assert_eq!(rows[0]["pool"]["quota_inconsistent"], Value::Null);
        assert_eq!(rows[0]["subvolumes"][0]["referenced_bytes"], Value::Null);
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "quota inconsistency for {} is unknown, so qgroup bytes are not reported",
                fixture.base.display()
            )]),
            "{rows:#?}"
        );

        // A quota gap explains unpriced subvolumes, so a read that
        // returned none doesn't carry it. A sysfs flag over its small
        // cap is unknown rather than believed.
        let fixture = Fixture::new("quota-empty");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let mut run = Run::new(&fixture);
        write_quota(&fixture, "0", "qgroup", "0");
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer);
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      price: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert!(!price);
            Ok(BtrfsRead {
                records: Vec::new(),
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(rows[0]["gaps"], json!([]), "{rows:#?}");
        write_quota(&fixture, "1", &"q".repeat(129), "0");
        let rows = run.run_with(&reader);
        assert_eq!(rows[0]["pool"]["quota_mode"], Value::Null);
        // A stale by-uuid link doesn't leave the pool unknown: the
        // devices scan still finds the one filesystem naming md0.
        write_quota(&fixture, "1", "qgroup", "0");
        fixture.mkdir("by-uuid");
        std::os::unix::fs::symlink("/dev/md0", fixture.base.join("by-uuid/stale-uuid")).unwrap();
        let pricing = |_: &Path,
                       _: &Mount,
                       _: &[PathBuf],
                       price: bool,
                       _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert!(price);
            Ok(BtrfsRead {
                records: Vec::new(),
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&pricing);
        assert_eq!(rows[0]["pool"]["uuid"], "stale-uuid");
        assert_eq!(rows[0]["pool"]["quota_mode"], "full");
    }

    #[test]
    fn overlaps_lose_every_byte_and_cache_neighbours_stay_outside() {
        let fixture = Fixture::new("overlap");
        // Two slots sharing a buck-out root can name one target, which
        // is how a duplicate crosses records.
        let buck_out = fixture.mkdir("targets/shared/buck-out");
        let shared = fixture.mkdir("targets/shared/buck-out/one-target");
        let slot_a = fixture.mkdir("slots/eden-a");
        let slot_b = fixture.mkdir("slots/eden-b");
        let parent = fixture.mkdir("slots/eden-a/parent-target");
        let child = fixture.mkdir("slots/eden-a/parent-target/child");
        let own = fixture.mkdir("slots/eden-a/own-target");
        let cargo = fixture.mkdir("targets/shared/cargo/tree");
        let cache_root = fixture.base.join("targets/shared");
        let derived = |name: &str| fixture.base.join(format!("derived/{name}"));
        fixture.mkdir("derived");
        write_record(
            &slot_a,
            json!({
                "a-dup": entry("symlink", &derived("a-dup"), &shared),
                "b-nested": entry("symlink", &derived("b"), &parent),
                "c-nested-child": entry("symlink", &derived("c"), &child),
                "d-cargo": entry("symlink", &derived("d"), &cargo),
                "e-cache-root": entry("symlink", &derived("e"), &cache_root),
                "f-slot-root": entry("symlink", &derived("f"), &slot_a),
                "g-buck-root": entry("symlink", &derived("g"), &buck_out),
                "h-self": entry("bind", &own, &own),
            }),
        );
        write_record(
            &slot_b,
            json!({"a-dup": entry("symlink", &derived("b-dup"), &shared)}),
        );
        let mut a = census_record(
            "eden-a",
            slot_a,
            vec![fixture.mkdir("eden-mounts/agent/eden-a")],
        );
        let mut b = census_record(
            "eden-b",
            slot_b,
            vec![fixture.mkdir("eden-mounts/agent/eden-b")],
        );
        a.buck_out_root = Some(buck_out.clone());
        b.buck_out_root = Some(buck_out);
        let mut run = Run::new(&fixture);
        run.records = vec![a, b];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        assert_eq!(rows.len(), 9, "{rows:#?}");
        let overlap = "target overlaps another recorded redirection target, so neither is priced";
        for row in rows.iter().filter(|row| {
            ["a-dup", "b-nested", "c-nested-child"].contains(&row["repo_path"].as_str().unwrap())
        }) {
            assert_eq!(row["overlaps_other_provable_target"], true, "{row:#?}");
            assert_eq!(row["gaps"], json!([overlap]), "{row:#?}");
            assert_eq!(row["ordinary_allocated_bytes"], Value::Null);
            assert_eq!(row["subvolume_list_complete"], Value::Null);
            assert!(row["resolved_path"].is_string(), "{row:#?}");
        }
        assert_eq!(
            rows.iter()
                .filter(|r| r["overlaps_other_provable_target"] == true)
                .count(),
            4
        );
        // Cargo, the cache root, and the owned roots themselves are
        // outside: removal proves only what's strictly below a root.
        for repo in ["d-cargo", "e-cache-root", "f-slot-root", "g-buck-root"] {
            let row = row_for(&rows, repo);
            assert!(
                row["gaps"][0]
                    .as_str()
                    .unwrap()
                    .ends_with("is outside the storage this slot owns"),
                "{row:#?}"
            );
            assert_eq!(row["overlaps_other_provable_target"], false);
        }
        let row = row_for(&rows, "h-self");
        assert_eq!(row["derived_state"], "mismatch");
        assert_eq!(row["ordinary_allocated_bytes"], allocated(&[own]));
    }

    #[test]
    fn checkouts_state_and_parent_components_refuse_before_any_walk() {
        let fixture = Fixture::new("checkout");
        let slot_a = fixture.mkdir("slots/eden-a");
        let in_slot = fixture.mkdir("slots/eden-a/checkout");
        let peer = fixture.mkdir("slots/eden-a/peer-checkout");
        let legit = fixture.mkdir("slots/eden-a/legit-target");
        let fused = fixture.mkdir("slots/eden-a/fused-target");
        fixture.mkdir("slots/eden-a/checkout/out");
        fixture.mkdir("slots/eden-a/peer-checkout/out");
        fixture.mkdir("slots/eden-a/.eden-state/out");
        fixture.mkdir("derived");
        fixture.mkdir("fused/inner");
        write_record(
            &slot_a,
            json!({
                "a-checkout": entry("symlink", &fixture.base.join("derived/a"), &in_slot.join("out")),
                "b-peer": entry("symlink", &fixture.base.join("derived/b"), &peer.join("out")),
                "c-state": entry("symlink", &fixture.base.join("derived/c"), &slot_a.join(".eden-state/out")),
                "d-parent": entry("symlink", &fixture.base.join("derived/d"), &slot_a.join("../eden-a/legit-target")),
                // A derived link inside a checkout isn't judged locally.
                "e-legit": entry("symlink", &in_slot.join("legit"), &legit),
                // Nor is one under any fuse mount, even when a plainer
                // mount below the fuse one covers the link itself.
                "f-fused-link": entry("symlink", &fixture.base.join("fused/inner/link"), &fused),
            }),
        );
        let mut a = census_record(
            "eden-a",
            slot_a.clone(),
            vec![fixture.mkdir("eden-mounts/agent/eden-a")],
        );
        a.known_checkouts.push(in_slot.clone());
        let slot_b = fixture.mkdir("slots/eden-b");
        let mut b = census_record(
            "eden-b",
            slot_b,
            vec![fixture.mkdir("eden-mounts/agent/eden-b")],
        );
        // Known checkouts are global: a checkout eden-b knows still
        // refuses a target eden-a recorded.
        b.known_checkouts.push(peer);
        // A flat Git checkout equals its slot, so its targets refuse
        // as checkout targets, which is correct.
        let flat = fixture.mkdir("slots/flat");
        let flat_target = fixture.mkdir("slots/flat/out-target");
        write_record(
            &flat,
            json!({"out": entry("symlink", &fixture.base.join("derived/flat"), &flat_target)}),
        );
        let mut flat_record = census_record("flat", flat.clone(), Vec::new());
        flat_record.known_checkouts = vec![flat];
        let mut run = Run::new(&fixture);
        run.records = vec![a, b, flat_record];
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&fixture.base.join("fused"), "fuse.eden", "eden", "0:50"),
            mount(
                &fixture.base.join("fused/inner"),
                "ext4",
                "/dev/sda1",
                "8:1",
            ),
        ]);
        let rows = run.run();
        for repo in ["a-checkout", "b-peer"] {
            assert!(
                row_for(&rows, repo)["gaps"][0]
                    .as_str()
                    .unwrap()
                    .ends_with("is at or under a known checkout, so it is not walked"),
                "{rows:#?}"
            );
        }
        assert_eq!(
            row_for(&rows, "c-state")["gaps"],
            json!([format!(
                "recorded redirection c-state target {} is at or under the slot's Eden state, so it is not walked",
                slot_a.join(".eden-state/out").display()
            )])
        );
        assert!(row_for(&rows, "d-parent")["gaps"][0]
            .as_str()
            .unwrap()
            .ends_with("is outside the storage this slot owns"));
        assert!(row_for(&rows, "out")["gaps"][0]
            .as_str()
            .unwrap()
            .contains("known checkout"));
        for (repo, target) in [("e-legit", legit), ("f-fused-link", fused)] {
            let row = row_for(&rows, repo);
            assert_eq!(row["derived_state"], "unchecked", "{row:#?}");
            assert_eq!(row["ordinary_allocated_bytes"], allocated(&[target]));
            assert_eq!(row["gaps"], json!([]));
        }
    }

    #[test]
    fn a_record_with_no_checkout_still_censuses_and_binds_read_the_table() {
        let fixture = Fixture::new("liveness");
        let slot_path = fixture.mkdir("slots/gone-checkout");
        let target = fixture.mkdir("slots/gone-checkout/layer-out-target");
        let bound = fixture.mkdir("slots/gone-checkout/bound-target");
        let wrong = fixture.mkdir("slots/gone-checkout/wrong-target");
        fixture.mkdir("derived");
        write_record(
            &slot_path,
            json!({
                "a-link": entry("symlink", &fixture.base.join("derived/link"), &target),
                "b-bound": entry("bind", &fixture.base.join("derived/bound"), &bound),
                "c-wrong": entry("bind", &fixture.base.join("derived/wrong"), &wrong),
            }),
        );
        // No surviving checkout at all: the record plus removal's
        // roots prove these targets.
        let mut run = Run::new(&fixture);
        run.records = vec![census_record("gone-checkout", slot_path, Vec::new())];
        run.host_namespace = false;
        let mut pool = mount(&fixture.base, "btrfs", "/dev/md0", "0:44");
        pool.root = "/sub".to_string();
        let mut live = mount(
            &fixture.base.join("derived/bound"),
            "btrfs",
            "/dev/md0",
            "0:44",
        );
        live.root = "/sub/slots/gone-checkout/bound-target".to_string();
        let mut mismatch = mount(
            &fixture.base.join("derived/wrong"),
            "btrfs",
            "/dev/md0",
            "0:44",
        );
        mismatch.root = "/sub/slots/someone-else".to_string();
        run.mounts = Ok(vec![pool.clone(), live.clone(), mismatch.clone()]);
        let rows = run.run();
        assert_eq!(rows.len(), 3, "{rows:#?}");
        // A symlink outside the proven host namespace is unchecked;
        // binds are judged from the host table either way.
        assert_eq!(rows[0]["derived_state"], "unchecked");
        assert_eq!(rows[1]["derived_state"], "live");
        assert_eq!(rows[2]["derived_state"], "mismatch");
        for (row, path) in rows.iter().zip([&target, &bound, &wrong]) {
            assert_eq!(
                row["ordinary_allocated_bytes"],
                allocated(std::slice::from_ref(path))
            );
            assert_eq!(row["gaps"], json!([]));
        }
        // Two absent devices aren't one filesystem, however neatly
        // the root lines up: the same bind reads as a mismatch once
        // neither mount names a device, and its proven bytes stay.
        let mut mounts = vec![pool, live, mismatch];
        for mount in &mut mounts {
            mount.device = None;
            mount.source = Some("/dev/other".to_string());
        }
        run.mounts = Ok(mounts);
        let rows = run.run();
        assert_eq!(rows[1]["derived_state"], "mismatch", "{rows:#?}");
        assert_eq!(
            rows[1]["ordinary_allocated_bytes"],
            allocated(std::slice::from_ref(&bound))
        );
    }

    #[test]
    fn covering_refusals_wait_for_measurement() {
        let fixture = Fixture::new("covering");
        let (record, target, _checkout) = recorded_slot(&fixture);
        fixture.file("slots/eden-a/layer-out-target/data.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![record];

        // No covering mount is no pool, never a measured non-btrfs one.
        run.mounts = Ok(vec![mount(
            &fixture.base.join("elsewhere"),
            "ext4",
            "/dev/sda1",
            "8:1",
        )]);
        let rows = run.run();
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "no mount in the host table covers {}, so the pool is unknown",
                target.display()
            )])
        );
        assert_eq!(rows[0]["pool"]["source"], Value::Null);
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        assert_eq!(rows[0]["subvolume_list_complete"], Value::Null);
        assert_eq!(rows[0]["resolved_path"], target.to_string_lossy().as_ref());

        // A fuse covering mount and a mount the owned root didn't
        // imply refuse the same way, in the same words.
        run.mounts = Ok(vec![mount(&fixture.base, "fuse.eden", "eden", "0:50")]);
        let rows = run.run();
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "mount point {} covers the target, so it is not walked",
                fixture.base.display()
            )])
        );
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&target, "ext4", "/dev/sdb1", "8:17"),
        ]);
        let rows = run.run();
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "mount point {} covers the target, so it is not walked",
                target.display()
            )])
        );
        assert_eq!(rows[0]["subvolume_list_complete"], Value::Null);
        // A mount at the owned root itself is the slot's storage.
        let slot_path = fixture.base.join("slots/eden-a");
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&slot_path, "ext4", "/dev/sdb1", "8:17"),
        ]);
        let rows = run.run();
        assert_eq!(rows[0]["gaps"], json!([]), "{rows:#?}");
        assert_eq!(rows[0]["pool"]["source"], "/dev/sdb1");

        // Inventory keeps uncovered targets, so duplicates among them
        // still overlap rather than reaching the covering refusal,
        // and a spent share outranks that refusal for a later target.
        let fixture = Fixture::new("covering-shares");
        let slot_path = fixture.mkdir("slots/eden-a");
        let expensive = fixture.mkdir("slots/eden-a/expensive-target");
        for index in 0..6 {
            fixture.file(&format!("slots/eden-a/expensive-target/f{index}"));
        }
        let buck_out = fixture.mkdir("targets/eden-a/buck-out");
        let uncovered = fixture.mkdir("targets/eden-a/buck-out/one-target");
        fixture.mkdir("derived");
        write_record(
            &slot_path,
            json!({
                "a-expensive": entry("symlink", &fixture.base.join("derived/a"), &expensive),
                "z-uncovered": entry("symlink", &fixture.base.join("derived/z"), &uncovered),
            }),
        );
        let mut record = census_record("eden-a", slot_path.clone(), Vec::new());
        record.buck_out_root = Some(buck_out);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        // Only the slot is covered, at its own root.
        run.mounts = Ok(vec![mount(&slot_path, "ext4", "/dev/sda1", "8:1")]);
        run.work_limit = 3;
        let ticks = RefCell::new(0);
        run.utc = std::rc::Rc::new(move || {
            let mut ticks = ticks.borrow_mut();
            let now = format!("t{}", *ticks);
            *ticks += 1;
            now
        });
        let rows = run.run();
        let gap = "redirection census work share of 3 entries for this slot is exhausted";
        assert_eq!(rows[0]["gaps"], json!([gap]));
        assert_eq!(rows[1]["gaps"], json!([gap]), "{rows:#?}");
        // Discovery stamped both rows (t0, t1); measurement restamped
        // only the target it reached, and the other keeps a null list.
        assert_eq!(rows[0]["measured_at"], "t2");
        assert_eq!(rows[1]["measured_at"], "t1");
        assert_eq!(rows[1]["subvolume_list_complete"], Value::Null);
        // With work to spare the uncovered target gets its own refusal
        // at measurement time.
        run.work_limit = WORK_LIMIT;
        let rows = run.run();
        assert!(
            rows[1]["gaps"][0]
                .as_str()
                .unwrap()
                .starts_with("no mount in the host table covers"),
            "{rows:#?}"
        );
        // Two repo paths naming that uncovered target overlap instead.
        write_record(
            &slot_path,
            json!({
                "a-one": entry("symlink", &fixture.base.join("derived/a"), &uncovered),
                "b-two": entry("symlink", &fixture.base.join("derived/b"), &uncovered),
            }),
        );
        let rows = run.run();
        assert!(rows
            .iter()
            .all(|row| row["overlaps_other_provable_target"] == true));
    }

    #[test]
    fn hidden_mounts_cycles_and_duplicate_ids() {
        let fixture = Fixture::new("hidden");
        let (record, _target, checkout) = recorded_slot(&fixture);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        let base = with_ids(mount(&fixture.base, "ext4", "/dev/sda1", "8:1"), 1, 0);
        let eden = with_ids(mount(&checkout, "fuse.eden", "eden", "0:50"), 2, 1);
        let other = with_ids(
            mount(&checkout.join("other-out"), "btrfs", "/dev/md0", "0:44"),
            3,
            2,
        );
        run.mounts = Ok(vec![base.clone(), eden.clone(), other.clone()]);
        assert_eq!(run.run().len(), 2, "the inferred mount shows first");
        // A fresh mount over the checkout hides everything mounted on
        // the older one, however deep their points are. Only the
        // parent chain says so; points alone would keep other-out.
        let fresh = with_ids(mount(&checkout, "ext4", "/dev/sdb1", "8:17"), 4, 1);
        run.mounts = Ok(vec![base, eden, other, fresh]);
        let rows = run.run();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0]["classification"], "provable");

        // The same hiding frees a target: a mount planted inside it
        // on the old slot mount isn't visible once a fresh root covers
        // the slot, and the pool is the fresh one.
        let fixture = Fixture::new("hidden-target");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let slot_path = record.slot_path.clone();
        let planted = fixture.mkdir("slots/eden-a/layer-out-target/planted");
        let inside = fixture.file("slots/eden-a/layer-out-target/planted/data.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![
            with_ids(mount(&fixture.base, "ext4", "/dev/sda1", "8:1"), 1, 0),
            with_ids(mount(&slot_path, "ext4", "/dev/old", "8:2"), 2, 1),
            with_ids(mount(&planted, "ext4", "/dev/old", "8:2"), 3, 2),
            with_ids(mount(&slot_path, "ext4", "/dev/new", "8:17"), 4, 1),
        ]);
        let rows = run.run();
        assert_eq!(rows[0]["gaps"], json!([]), "{rows:#?}");
        assert_eq!(rows[0]["pool"]["source"], "/dev/new");
        assert_eq!(
            rows[0]["ordinary_allocated_bytes"],
            allocated(&[target, planted, inside])
        );

        // A parent cycle or a duplicate id isn't a table: the
        // top-level gap, never a crash and never partial rows.
        let reader =
            |_: &Path,
             _: &Mount,
             _: &[PathBuf],
             _: bool,
             _: CommandBudget|
             -> Result<BtrfsRead, String> { panic!("no read from a malformed table") };
        for mounts in [
            vec![
                with_ids(mount(&fixture.base, "ext4", "/dev/sda1", "8:1"), 1, 2),
                with_ids(mount(&slot_path, "ext4", "/dev/sda1", "8:1"), 2, 1),
            ],
            vec![
                with_ids(mount(&fixture.base, "ext4", "/dev/sda1", "8:1"), 1, 0),
                with_ids(mount(&slot_path, "ext4", "/dev/sda1", "8:1"), 1, 0),
            ],
        ] {
            run.mounts = Ok(mounts);
            let result = run.run_result(&reader, &|| 0.0);
            assert!(result.rows.is_empty());
            assert_eq!(
                result.gap.as_deref(),
                Some("host mount table is unreadable: /proc/1/mountinfo (malformed)")
            );
        }
        // The strict parser refuses the same shapes in bytes.
        for bad in [
            &b"1 2 8:1 / /data rw - ext4 /dev/sda1 rw\n2 1 8:1 / /data/x rw - ext4 /dev/sda1 rw\n"
                [..],
            &b"1 0 8:1 / /data rw - ext4 /dev/sda1 rw\n1 0 8:1 / /data/x rw - ext4 /dev/sda1 rw\n"
                [..],
        ] {
            assert_eq!(parse_mount_table(bad), None);
        }
    }

    #[test]
    fn a_bound_subvolume_is_a_mount_gap_no_list_covers() {
        let fixture = Fixture::new("bound");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let bound = fixture.mkdir("slots/eden-a/layer-out-target/bound");
        fixture.file("slots/eden-a/layer-out-target/bound/hidden.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![
            mount(&fixture.base, "btrfs", "/dev/md0", "0:44"),
            mount(&bound, "btrfs", "/dev/md0", "0:44"),
        ]);
        // Both are subvolume roots by inode; mount points are checked
        // first, so the bound one is a mount gap rather than a layer.
        run.subvolumes.insert(layer.clone());
        run.subvolumes.insert(bound.clone());
        let reader = |_: &Path,
                      _: &Mount,
                      discovered: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert_eq!(discovered, std::slice::from_ref(&layer));
            Ok(BtrfsRead {
                records: vec![subvolume(&layer, 256, 16384, 8192)],
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        // A complete same-filesystem list never covers a mount gap:
        // the list can't see a different filesystem planted inside.
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "mount point inside the target: {}",
                bound.display()
            )])
        );
        // Per-subvolume numbers the list did prove may stay.
        assert_eq!(rows[0]["subvolumes"][0]["exclusive_bytes"], 8192);
    }

    #[test]
    fn flat_directories_meet_the_wall_and_unused_shares_roll_forward() {
        // Twenty files and no subdirectory: the wall is checked on
        // every debit, so listing alone can run into it.
        let fixture = Fixture::new("flat-wall");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        for index in 0..20 {
            fixture.file(&format!("slots/eden-a/layer-out-target/f{index:02}"));
        }
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let calls = RefCell::new(0);
        let clock = || {
            let mut calls = calls.borrow_mut();
            *calls += 1;
            if *calls > 6 {
                31.0
            } else {
                0.0
            }
        };
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> { panic!("ext4 earns no reader") };
        let rows = run.run_clock(&reader, &clock);
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census wall share for this slot is exhausted"])
        );
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);
        assert_eq!(rows[0]["subvolume_list_complete"], false);

        // Listing isn't the whole cost, though. Twenty names debit
        // cleanly here and the clock then runs out among the stats,
        // with a mount point sorted last: a walk that checked the
        // wall only at directories would stat the whole directory and
        // publish that mount gap before noticing. Twenty-three clock
        // reads cover the subject, the target, and the listing, and
        // the share ends seven entries into the stat loop.
        let fixture = Fixture::new("flat-stats");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        for index in 0..20 {
            fixture.file(&format!("slots/eden-a/layer-out-target/f{index:02}"));
        }
        let planted = fixture.mkdir("slots/eden-a/layer-out-target/zzz");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&planted, "ext4", "/dev/sda2", "8:2"),
        ]);
        let calls = RefCell::new(0);
        let clock = || {
            let mut calls = calls.borrow_mut();
            *calls += 1;
            if *calls > 30 {
                31.0
            } else {
                0.0
            }
        };
        let rows = run.run_clock(&reader, &clock);
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census wall share for this slot is exhausted"]),
            "{rows:#?}"
        );
        assert_eq!(rows[0]["ordinary_allocated_bytes"], Value::Null);

        // A walk that spends the share on its last flat directory
        // hasn't earned its numbers either: the wall is checked again
        // after the walk, before anything publishes. Four clock reads
        // cover the subject, the target, its one file's debit, and the
        // entry check before that file is stat'ed.
        let fixture = Fixture::new("after-walk");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        fixture.file("slots/eden-a/layer-out-target/only.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let calls = RefCell::new(0);
        let clock = || {
            let mut calls = calls.borrow_mut();
            *calls += 1;
            if *calls > 4 {
                31.0
            } else {
                0.0
            }
        };
        let rows = run.run_clock(&reader, &clock);
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census wall share for this slot is exhausted"])
        );

        // The delta review's arithmetic, as a fixture: 51 slots share
        // 30 seconds, every privileged read times out, and cleanup
        // spends its whole bound each time. Reserving that cleanup in
        // the allowance is what lets every peer attempt a command on
        // an equal share; the five-second mount grace let six slots
        // eat the wall and left the rest exhausted without one.
        let fixture = Fixture::new("fifty-one");
        let mut run = Run::new(&fixture);
        for index in 0..51 {
            let slot = format!("eden-{index:02}");
            let target = fixture.mkdir(&format!("slots/{slot}/out-target"));
            let layer = fixture.mkdir(&format!("slots/{slot}/out-target/layer"));
            run.subvolumes.insert(layer);
            run.records
                .push(slot_record(&fixture, &slot, &[("out", &target)]));
        }
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.wall_seconds = 30.0;
        let now = std::rc::Rc::new(RefCell::new(0.0));
        let timeouts = std::rc::Rc::new(RefCell::new(Vec::new()));
        let spent = now.clone();
        let observed = timeouts.clone();
        let reader = move |_: &Path,
                           _: &Mount,
                           _: &[PathBuf],
                           _: bool,
                           budget: CommandBudget|
              -> Result<BtrfsRead, String> {
            let allowance = budget().expect("a peer was left without a command");
            observed.borrow_mut().push(allowance.seconds);
            // The production runner's whole cost: its deadline, then
            // the cleanup bounds the census named.
            *spent.borrow_mut() += allowance.seconds + COMMAND_CLEANUP_SECONDS;
            Err(allowance.wall_gap.expect("the share clipped it"))
        };
        let clock_now = now.clone();
        let rows = run.run_clock(&reader, &move || *clock_now.borrow());
        let share = 30.0 / 51.0 - COMMAND_CLEANUP_SECONDS;
        assert_eq!(timeouts.borrow().len(), 51, "{:?}", timeouts.borrow());
        assert!(
            timeouts
                .borrow()
                .iter()
                .all(|timeout| (timeout - share).abs() < 1e-9),
            "{:?}",
            timeouts.borrow()
        );
        assert!(*now.borrow() <= 30.0 + 1e-9, "{}", now.borrow());
        assert_eq!(rows.len(), 51, "{rows:#?}");
        assert!(rows.iter().all(|row| row["gaps"]
            == json!(["redirection census wall share for this slot is exhausted"])));

        // An exhausted reader stops only its own slot. The first slot
        // spends its half of the wall inside the reader; its peer gets
        // what's left of the census and measures whole.
        let fixture = Fixture::new("wall-shares");
        let a_target = fixture.mkdir("slots/eden-a/out-target");
        let a_layer = fixture.mkdir("slots/eden-a/out-target/layer");
        let b_target = fixture.mkdir("slots/eden-b/out-target");
        fixture.file("slots/eden-b/out-target/data.bin");
        let mut run = Run::new(&fixture);
        run.records = vec![
            slot_record(&fixture, "eden-a", &[("out", &a_target)]),
            slot_record(&fixture, "eden-b", &[("out", &b_target)]),
        ];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(a_layer);
        run.wall_seconds = 30.0;
        let now = std::rc::Rc::new(RefCell::new(0.0));
        let spent = now.clone();
        let reader = move |_: &Path,
                           _: &Mount,
                           _: &[PathBuf],
                           _: bool,
                           budget: CommandBudget|
              -> Result<BtrfsRead, String> {
            // Half the census wall is this slot's whole share.
            assert_eq!(budget().unwrap().seconds, 10.0);
            *spent.borrow_mut() = 15.0;
            Err(budget().err().expect("the share is spent"))
        };
        let clock_now = now.clone();
        let rows = run.run_clock(&reader, &move || *clock_now.borrow());
        assert_eq!(
            rows[0]["gaps"],
            json!(["redirection census wall share for this slot is exhausted"])
        );
        assert_eq!(rows[0]["subvolume_list_complete"], false);
        assert_eq!(rows[1]["gaps"], json!([]), "{rows:#?}");
        assert!(rows[1]["ordinary_allocated_bytes"].as_i64().unwrap() > 0);
    }

    #[test]
    fn record_caps_scan_caps_and_unattributed_confinement() {
        let fixture = Fixture::new("caps");
        let byte_slot = fixture.mkdir("slots/bytes");
        fixture.mkdir("slots/bytes/.eden-state");
        std::fs::write(
            record_path(&byte_slot),
            json!({"schema": 1, "redirections": {}, "pad": "x".repeat(RECORD_BYTES)}).to_string(),
        )
        .unwrap();
        let entry_slot = fixture.mkdir("slots/entries");
        let many: serde_json::Map<String, Value> = (0..=RECORD_ENTRIES)
            .map(|index| {
                (
                    format!("out{index}"),
                    json!({"form": "bind", "derived": "/x", "target": "/y"}),
                )
            })
            .collect();
        write_record(&entry_slot, Value::Object(many));
        let broken = fixture.mkdir("slots/broken");
        fixture.mkdir("slots/broken/.eden-state");
        std::fs::write(record_path(&broken), "{not json").unwrap();
        let mut run = Run::new(&fixture);
        run.records = vec![
            census_record("bytes", byte_slot.clone(), Vec::new()),
            census_record("entries", entry_slot.clone(), Vec::new()),
            census_record("broken", broken, Vec::new()),
        ];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        // Over either cap is one row for the slot, never thousands,
        // and the digest is null because the bytes weren't read whole.
        assert_eq!(rows.len(), 3, "{rows:#?}");
        for (slot, slot_path) in [("bytes", &byte_slot), ("entries", &entry_slot)] {
            let row = rows.iter().find(|row| row["slot"] == slot).unwrap();
            assert_eq!(
                row["gaps"],
                json!([format!(
                    "redirection record exceeds the census limits: {}",
                    record_path(slot_path).display()
                )])
            );
            assert_eq!(row["redirection_record_sha256"], Value::Null);
            assert_eq!(row["repo_path"], Value::Null);
        }
        // A malformed record inside the caps still digests what was read.
        {
            use sha2::{Digest as _, Sha256};
            let broken = rows.iter().find(|row| row["slot"] == "broken").unwrap();
            assert_eq!(
                broken["redirection_record_sha256"],
                format!("{:x}", Sha256::digest(b"{not json"))
            );
        }

        // An unregistered record may not name any absolute path at all.
        let fixture = Fixture::new("confinement");
        let orphan = fixture.mkdir("slots/orphan");
        let real = fixture.mkdir("slots/orphan/real-target");
        fixture.mkdir("slots/orphan/checkout/inside");
        fixture.mkdir("slots/orphan/.eden-state/inside");
        let link = fixture.base.join("slots/orphan/link");
        std::os::unix::fs::symlink(&fixture.base, &link).unwrap();
        let mut redirections = serde_json::Map::new();
        for (repo, target) in [
            ("a-etc", PathBuf::from("/etc")),
            ("b-usr", PathBuf::from("/usr")),
            ("c-missing", orphan.join("gone-target")),
            ("../evil", real.clone()),
            ("d-checkout", orphan.join("checkout/inside")),
            ("e-state", orphan.join(".eden-state/inside")),
            ("f-link", link.join("slots/orphan/real-target")),
            ("g-real", real.clone()),
        ] {
            redirections.insert(
                repo.to_string(),
                entry("bind", &fixture.base.join("derived/x"), &target),
            );
        }
        // An over-cap unregistered record beside it produces no record
        // rows, and its directory scan still runs.
        write_record(&orphan, Value::Object(redirections));
        let capped = fixture.mkdir("slots/capped");
        let stray = fixture.mkdir("slots/capped/stray-target");
        let many: serde_json::Map<String, Value> = (0..=RECORD_ENTRIES)
            .map(|index| {
                (
                    format!("out{index}"),
                    json!({"form": "bind", "derived": "/x", "target": stray.to_string_lossy()}),
                )
            })
            .collect();
        write_record(&capped, Value::Object(many));
        let mut run = Run::new(&fixture);
        run.unregistered = vec![
            unregistered("orphan", orphan),
            unregistered("capped", capped),
        ];
        run.mounts = Ok(vec![
            mount(&fixture.base, "btrfs", "/dev/md0", "0:44"),
            // Unattributed mounts exclude pseudo filesystems too.
            mount(
                &fixture.base.join("eden-mounts/agent/gone/tmp-out"),
                "tmpfs",
                "tmpfs",
                "0:52",
            ),
            mount(
                &fixture.base.join("eden-mounts/agent/gone/layer-out"),
                "btrfs",
                "/dev/md0",
                "0:44",
            ),
        ]);
        let rows = run.run();
        let paths: Vec<&str> = rows
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(rows.len(), 3, "{rows:#?}");
        assert!(paths.contains(&real.to_string_lossy().as_ref()));
        assert!(paths.contains(&stray.to_string_lossy().as_ref()));
        assert!(!paths.iter().any(|path| path.contains("tmp-out")));
        assert_eq!(row_for(&rows, "g-real")["form"], "bind");

        // A directory scan over its cap adds one gap row for that
        // directory, and the recorded target beside it still stands.
        let fixture = Fixture::new("scan-cap");
        let orphan = fixture.mkdir("slots/orphan");
        let real = fixture.mkdir("slots/orphan/real-target");
        write_record(
            &orphan,
            json!({"real": entry("bind", &fixture.base.join("derived/x"), &real)}),
        );
        for index in 0..TARGET_SCAN_NAMES {
            std::fs::write(orphan.join(format!("f{index}")), "").unwrap();
        }
        let mut run = Run::new(&fixture);
        run.unregistered = vec![unregistered("orphan", orphan.clone())];
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        let rows = run.run();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        let gap = rows.iter().find(|row| row["repo_path"].is_null()).unwrap();
        assert_eq!(gap["path"], orphan.to_string_lossy().as_ref());
        assert_eq!(
            gap["gaps"],
            json!([format!(
                "directory scan exceeds the census limits: {}",
                orphan.display()
            )])
        );
        assert_eq!(row_for(&rows, "real")["gaps"], json!([]));

        // An unattributed pool comes from the path as spelled, since
        // nobody proved the resolved one.
        let fixture = Fixture::new("spelled-pool");
        let orphan = fixture.mkdir("slots/orphan");
        fixture.mkdir("slots/orphan/real-target");
        let alias = fixture.base.join("alias");
        std::os::unix::fs::symlink(&orphan, &alias).unwrap();
        write_record(
            &orphan,
            json!({"real": entry(
                "bind",
                &fixture.base.join("derived/x"),
                &alias.join("real-target"),
            )}),
        );
        let mut run = Run::new(&fixture);
        run.unregistered = vec![unregistered("orphan", alias.clone())];
        run.mounts = Ok(vec![
            mount(&fixture.base, "ext4", "/dev/sda1", "8:1"),
            mount(&alias, "ext4", "/dev/sdb1", "8:17"),
        ]);
        let rows = run.run();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0]["pool"]["source"], "/dev/sdb1");
        assert_eq!(rows[0]["resolved_path"], Value::Null);
    }

    #[test]
    fn three_targets_one_qgroup_read_caps_and_no_pricing() {
        let pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        let targets: Vec<PathBuf> = ["a", "b", "c"]
            .iter()
            .map(|name| PathBuf::from(format!("/data/slots/{name}/out-target")))
            .collect();
        let calls = new_calls();
        let mut runner = fake_runner(
            Ok(outcome("")),
            Ok(outcome("0/256 1000 100\n0/257 2000 200\n0/258 3000 300\n")),
            calls.clone(),
        );
        runner.rootids = targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                (
                    target.join("layer").to_string_lossy().into_owned(),
                    format!("{}\n", 256 + index),
                )
            })
            .collect();
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        for (index, target) in targets.iter().enumerate() {
            let layer = target.join("layer");
            let read = reader
                .read(
                    target,
                    &pool,
                    std::slice::from_ref(&layer),
                    true,
                    &mut full_allowance(),
                )
                .unwrap();
            assert_eq!(
                read.records[0].referenced_bytes,
                Some(1000 * (index as i64 + 1))
            );
        }
        let count = |word: &str| {
            calls
                .borrow()
                .iter()
                .filter(|(argv, ..)| argv.iter().any(|part| part == word))
                .count()
        };
        // Lists and rootids stay per target; the whole-filesystem
        // qgroup table is read once per pool.
        assert_eq!((count("list"), count("rootid"), count("qgroup")), (3, 3, 1));
        // Every command carries its cap, stderr included.
        for (argv, _timeout, stdout, stderr, _cleanup) in calls.borrow().iter() {
            assert_eq!(*stderr, Some(STDERR_BYTES), "{argv:?}");
            let expected = if argv.iter().any(|w| w == "list") {
                LIST_BYTES
            } else if argv.iter().any(|w| w == "qgroup") {
                QGROUP_BYTES
            } else {
                ROOTID_BYTES
            };
            assert_eq!(*stdout, Some(expected), "{argv:?}");
        }
        assert_eq!(
            (LIST_BYTES, QGROUP_BYTES, ROOTID_BYTES, STDERR_BYTES),
            (4 << 20, 16 << 20, 4096, 64 << 10)
        );

        // A reader that may not price doesn't run the qgroup command.
        let calls = new_calls();
        let mut runner = fake_runner(
            Ok(outcome("")),
            Err("the qgroup command must not run".to_string()),
            calls.clone(),
        );
        runner.rootids = [(
            targets[0].join("layer").to_string_lossy().into_owned(),
            "256\n".to_string(),
        )]
        .into_iter()
        .collect();
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let layer = targets[0].join("layer");
        let read = reader
            .read(
                &targets[0],
                &pool,
                std::slice::from_ref(&layer),
                false,
                &mut full_allowance(),
            )
            .unwrap();
        assert_eq!(read.records[0].root_id, Some(256));
        assert_eq!(read.records[0].referenced_bytes, None);
        assert!(read.gaps.is_empty(), "{:?}", read.gaps);
        assert!(
            calls
                .borrow()
                .iter()
                .all(|(argv, ..)| !argv.iter().any(|w| w == "qgroup")),
            "{:?}",
            calls.borrow()
        );

        // A failed table is cached too: two targets, one attempt, and
        // the same normalized failure reaches both.
        let calls = new_calls();
        let mut runner = fake_runner(
            Ok(outcome("")),
            Err("output is not UTF-8".to_string()),
            calls.clone(),
        );
        runner.rootids = targets[..2]
            .iter()
            .map(|target| {
                (
                    target.join("layer").to_string_lossy().into_owned(),
                    "256\n".to_string(),
                )
            })
            .collect();
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        for target in &targets[..2] {
            let layer = target.join("layer");
            let read = reader
                .read(
                    target,
                    &pool,
                    std::slice::from_ref(&layer),
                    true,
                    &mut full_allowance(),
                )
                .unwrap();
            assert_eq!(
                read.gaps,
                vec!["btrfs qgroup read for /data failed: output is not UTF-8"]
            );
        }
        assert_eq!(
            calls
                .borrow()
                .iter()
                .filter(|(argv, ..)| argv.iter().any(|w| w == "qgroup"))
                .count(),
            1
        );
    }

    #[test]
    fn command_failure_detail_is_normalized_and_line_caps_name_themselves() {
        let pool = mount(Path::new("/data"), "btrfs", "/dev/md0", "0:44");
        let target = PathBuf::from("/data/slots/a/out-target");
        let layer = target.join("layer");
        let failed = |code: i32, stdout: &str, stderr: &str| {
            Ok(RunOutcome {
                returncode: code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            })
        };
        let read_list = |list: Result<RunOutcome, String>| {
            let reader = ProductionBtrfsReader::with(
                fake_runner(list, Ok(outcome("")), new_calls()),
                |_| None,
            );
            reader
                .read(&target, &pool, &[], true, &mut full_allowance())
                .unwrap()
        };
        // First non-empty stderr line, else stdout's, trimmed; nothing
        // at all reads as the exit code.
        let read = read_list(failed(1, "stdout words\n", "\n  first failure  \nsecond\n"));
        assert_eq!(
            read.gaps,
            vec![format!(
                "btrfs subvolume list for {} failed: first failure",
                target.display()
            )]
        );
        let read = read_list(failed(1, "\n stdout words \n", " \n"));
        assert!(
            read.gaps[0].ends_with("failed: stdout words"),
            "{:?}",
            read.gaps
        );
        let read = read_list(failed(7, "", ""));
        assert!(
            read.gaps[0].ends_with("failed: exited 7"),
            "{:?}",
            read.gaps
        );
        // Detail caps at 512 characters, not bytes.
        let read = read_list(failed(1, "", &format!("{}\n", "é".repeat(600))));
        let detail = read.gaps[0].rsplit("failed: ").next().unwrap();
        assert_eq!(detail.chars().count(), 512);
        // Runner words pass through as they stand.
        for detail in [
            "output is not UTF-8",
            "output exceeds 4194304 bytes",
            "cannot run sudo (errno 2)",
        ] {
            let read = read_list(Err(detail.to_string()));
            assert!(
                read.gaps[0].ends_with(&format!("failed: {detail}")),
                "{:?}",
                read.gaps
            );
            assert!(!read.complete);
        }
        // A list over its line cap is unparsable, and discovered roots
        // still get their root ids.
        let calls = new_calls();
        let mut runner = fake_runner(
            Ok(outcome(&"x\n".repeat(LINE_LIMIT + 1))),
            Ok(outcome("0/256 1000 100\n")),
            calls,
        );
        runner.rootids = [(layer.to_string_lossy().into_owned(), "256\n".to_string())]
            .into_iter()
            .collect();
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let read = reader
            .read(
                &target,
                &pool,
                std::slice::from_ref(&layer),
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert!(!read.complete);
        assert_eq!(
            read.gaps,
            vec![format!(
                "btrfs subvolume list for {} is unparsable",
                target.display()
            )]
        );
        assert_eq!(read.records[0].referenced_bytes, Some(1000));
        // The qgroup line cap names itself.
        let mut runner = fake_runner(
            Ok(outcome("")),
            Ok(outcome(&"0/256 1 1\n".repeat(LINE_LIMIT + 1))),
            new_calls(),
        );
        runner.rootids = [(layer.to_string_lossy().into_owned(), "256\n".to_string())]
            .into_iter()
            .collect();
        let reader = ProductionBtrfsReader::with(runner, |_| None);
        let read = reader
            .read(
                &target,
                &pool,
                std::slice::from_ref(&layer),
                true,
                &mut full_allowance(),
            )
            .unwrap();
        assert_eq!(
            read.gaps,
            vec!["btrfs qgroup read for /data failed: output exceeds 200000 lines"]
        );

        // The same words reach a census row, not just the reader.
        let fixture = Fixture::new("row-failures");
        let (record, target, _checkout) = recorded_slot(&fixture);
        let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer");
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer);
        for detail in ["output is not UTF-8", "cannot run sudo (errno 2)"] {
            let reader = ProductionBtrfsReader::with(
                fake_runner(Err(detail.to_string()), Ok(outcome("")), new_calls()),
                |_| None,
            );
            let rows = run.run_with(&reader);
            assert_eq!(
                rows[0]["gaps"][0],
                format!(
                    "btrfs subvolume list for {} failed: {detail}",
                    target.display()
                )
            );
            assert_eq!(rows[0]["subvolume_list_complete"], false);
        }
    }

    #[test]
    fn host_table_routes_and_shared_causes() {
        // Outside a box the child reads pid 1's table under the bound.
        let argv = host_table_argv(BoxKind::None).unwrap();
        assert!(argv[0].ends_with("head"), "{argv:?}");
        assert_eq!(argv[1..], ["-c", "4194305", "/proc/1/mountinfo"]);
        // A coordinator box asks the user manager for a host-namespace
        // self. A host without systemd-run has no argv at all, which
        // the reader words as a failed command.
        if let Some(argv) = host_table_argv(BoxKind::Coordinator) {
            assert!(argv[0].ends_with("systemd-run"), "{argv:?}");
            assert!(argv.iter().any(|word| word == "--user"), "{argv:?}");
            assert_eq!(argv.last().unwrap(), "/proc/self/mountinfo");
            assert!(argv.iter().any(|word| word == "4194305"), "{argv:?}");
            assert!(
                !argv.iter().any(|word| word == "/proc/1/mountinfo"),
                "{argv:?}"
            );
        }
        // A slot box censuses nothing, before the wall is even judged.
        assert_eq!(
            read_host_mount_table(BoxKind::Slot, 10.0).unwrap_err(),
            SLOT_BOX_GAP
        );
        assert_eq!(
            read_host_mount_table(BoxKind::Slot, 0.0).unwrap_err(),
            SLOT_BOX_GAP
        );
        for kind in [BoxKind::None, BoxKind::Coordinator] {
            // A remainder the cleanup alone would spend starts no
            // child, since the five seconds include that cleanup.
            for wall in [0.0, -1.0, COMMAND_CLEANUP_SECONDS] {
                assert_eq!(
                    read_host_mount_table(kind, wall).unwrap_err(),
                    "host mount table is unreadable: /proc/1/mountinfo (timed out)"
                );
            }
        }
        assert_eq!(
            mount_table_gap("command failed"),
            "host mount table is unreadable: /proc/1/mountinfo (command failed)"
        );
        // The census itself publishes the slot-box gap alone.
        let fixture = Fixture::new("slot-box");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        run.mounts = Err(SLOT_BOX_GAP.to_string());
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      _: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> { panic!("a slot box reads nothing") };
        let result = run.run_result(&reader, &|| 0.0);
        assert!(result.rows.is_empty());
        assert_eq!(result.gap.as_deref(), Some(SLOT_BOX_GAP));
    }

    #[test]
    fn parity_edges_hidden_inferred_quota_rolled_shares_and_stale_cap() {
        // #3487 harmonization probes, mirrored in Python.
        let fixture = Fixture::new("parity-hidden");
        let slot_path = fixture.mkdir("slots/eden-a");
        let checkout = fixture.mkdir("eden-mounts/agent/eden-a");
        let record = census_record("eden-a", slot_path, vec![checkout.clone()]);
        let mut run = Run::new(&fixture);
        run.records = vec![record];
        let table = |tool_parent: u64| {
            Ok(vec![
                with_ids(mount(&fixture.base, "ext4", "/dev/sda1", "8:1"), 1, 0),
                with_ids(
                    mount(&checkout.join("tool"), "ext4", "/dev/sda2", "8:2"),
                    2,
                    tool_parent,
                ),
                with_ids(mount(&checkout, "ext4", "/dev/sda1", "8:1"), 3, 1),
            ])
        };
        run.mounts = table(1);
        assert_eq!(run.run(), Vec::<Value>::new());
        run.mounts = table(3);
        let rows = run.run();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0]["classification"], "inferred");
        assert_eq!(rows[0]["repo_path"], "tool");

        // An unrelated filesystem's huge devices/ can't make the pool
        // unknown, and inconsistency beats quotas-off in the gap.
        let fixture = Fixture::new("parity-quota");
        let (record, _target, _checkout) = recorded_slot(&fixture);
        let layer = fixture.mkdir("slots/eden-a/layer-out-target/layer-a");
        let mut run = Run::new(&fixture);
        write_quota(&fixture, "0", "qgroup", "1");
        for index in 0..1025 {
            fixture.mkdir(&format!("sysfs/other/devices/device-{index}"));
        }
        run.records = vec![record];
        run.mounts = Ok(vec![mount(&fixture.base, "btrfs", "/dev/md0", "0:44")]);
        run.subvolumes.insert(layer.clone());
        let reader = |_: &Path,
                      _: &Mount,
                      _: &[PathBuf],
                      price: bool,
                      _: CommandBudget|
         -> Result<BtrfsRead, String> {
            assert!(!price);
            Ok(BtrfsRead {
                records: vec![SubvolumeRecord {
                    path: layer.clone(),
                    root_id: Some(256),
                    referenced_bytes: None,
                    exclusive_bytes: None,
                }],
                gaps: Vec::new(),
                complete: true,
            })
        };
        let rows = run.run_with(&reader);
        assert_eq!(rows[0]["pool"]["quota_mode"], "none", "{rows:#?}");
        assert_eq!(rows[0]["pool"]["quota_inconsistent"], true);
        assert_eq!(
            rows[0]["gaps"],
            json!([format!(
                "quota accounting for {} is inconsistent, so qgroup bytes are not reported",
                fixture.base.display()
            )])
        );

        // Eden-a spent 2 of its 4, so eden-b gets (12-2)/2.
        let fixture = Fixture::new("parity-fair");
        let mut records = Vec::new();
        for (slot, files) in [("eden-a", 1), ("eden-b", 30), ("eden-c", 1)] {
            let target = fixture.mkdir(&format!("slots/{slot}/layer-out-target"));
            for index in 0..files {
                std::fs::write(target.join(format!("file-{index:02}")), b"x").unwrap();
            }
            records.push(slot_record(&fixture, slot, &[("layer-out", &target)]));
        }
        let mut run = Run::new(&fixture);
        run.records = records;
        run.mounts = Ok(vec![mount(&fixture.base, "ext4", "/dev/sda1", "8:1")]);
        run.work_limit = 12;
        let rows = run.run();
        assert_eq!(rows[0]["gaps"], json!([]), "{rows:#?}");
        assert_eq!(rows[2]["gaps"], json!([]));
        assert_eq!(
            rows[1]["gaps"],
            json!(["redirection census work share of 5 entries for this slot is exhausted"])
        );

        // A row at the gap limit keeps the stale gap itself.
        let mut row = CensusRow {
            json: json!({
                "ordinary_allocated_bytes": 4096,
                "subvolumes": [1],
                "subvolume_list_complete": true,
                "derived_state": "live",
                "target_is_subvolume": true,
                "gaps": (0..20).map(|index| format!("gap {index}")).collect::<Vec<_>>(),
            }),
            provenance: Provenance::default(),
        };
        row.mark_stale();
        assert_eq!(row.json["gaps"].as_array().unwrap().len(), 21);
        assert_eq!(row.json["gaps"][20], STALE_GAP);
        assert_eq!(row.json["derived_state"], "live");
        assert_eq!(row.json["target_is_subvolume"], true);

        // The JSON nesting boundary Python spells out: 126 nested
        // lists under the record object parse, 127 don't.
        let fixture = Fixture::new("parity-depth");
        let path = fixture.base.join("record.json");
        for (lists, ok) in [(126, true), (127, false)] {
            std::fs::write(
                &path,
                format!(
                    "{{\"schema\":1,\"redirections\":{{}},\"x\":{}{}}}",
                    "[".repeat(lists),
                    "]".repeat(lists)
                ),
            )
            .unwrap();
            assert_eq!(
                matches!(load_record(&path).file, RecordFile::Entries(_)),
                ok,
                "{lists}"
            );
        }
    }
}
