//! The fake node's machine: a directory tree under a test root, with its processes, boot id and
//! lane freeze kept in one file, so it too is rebuilt from disk before every tick. A node path
//! such as `/lane/slot` lives at `<root>/world/lane/slot`. Nothing here spawns a process or
//! touches the network.

use super::channel::{DeclaredOutput, FileFacts, OutputFiles, OutputKind};
use super::host::{GitFacts, NodeHost};
use super::types::Secs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const STATE: &str = "host.json";
/// Synthetic git state of a checkout: what a real node would read with `git`.
const GIT_STATE: &str = ".fake-git.json";

/// One process on the fake node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct FakeProc {
    /// Its id.
    pub(crate) pid: u32,
    /// Whether it is in the lane cgroup.
    pub(crate) in_lane: bool,
    /// Node paths it holds open.
    pub(crate) holds: Vec<String>,
}

/// Synthetic git state of the slot's checkout.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct GitState {
    /// HEAD.
    pub(crate) head: String,
    /// The upstream compared against.
    pub(crate) upstream: String,
    /// Commits not on the upstream.
    pub(crate) unpushed: u32,
    /// Uncommitted tracked changes.
    pub(crate) dirty: bool,
    /// Untracked bytes.
    pub(crate) untracked_bytes: u64,
    /// Stash entries.
    #[serde(default)]
    pub(crate) stash: u32,
    /// Local refs the upstream lacks; derived from `unpushed` when empty.
    #[serde(default)]
    pub(crate) refs: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct HostFile {
    boot: u32,
    frozen: bool,
    procs: Vec<FakeProc>,
    /// Paths whose delete leaves bytes behind (a held mount, a busy file).
    stuck: Vec<String>,
    /// A cap on bytes under the lane roots, when the pool is bounded.
    pool_cap: Option<u64>,
    /// How many rescues were made.
    rescue_made: u32,
    /// How many times the call scope was killed.
    #[serde(default)]
    scope_kills: u32,
    /// How many times the lane was frozen.
    #[serde(default)]
    freezes: u32,
    /// Node paths a write refuses.
    #[serde(default)]
    unwritable: Vec<String>,
    /// Building the rescue bundle fails.
    #[serde(default)]
    bundle_fails: bool,
    /// Building the rescue bundle dies part-way: a half-written file stands at the bundle path
    /// and the build answers an error. `Some(true)` also leaves that file one the node cannot
    /// remove.
    #[serde(default)]
    bundle_part_way: Option<bool>,
    /// Removing a file fails.
    #[serde(default)]
    removal_stuck: bool,
    /// Freezing the lane cgroup is refused.
    #[serde(default)]
    freeze_fails: bool,
    /// How many steps were abandoned at their limit (a real node kills the child each time).
    #[serde(default)]
    abandoned: u32,
    /// How many times the declared outputs were captured.
    #[serde(default)]
    captures: u32,
    /// What the reaper asked of this node, in order: a freeze, a write (with whether the lane
    /// was frozen when it happened), a digest of the evidence.
    #[serde(default)]
    events: Vec<String>,
}

/// The fake node.
#[derive(Clone, Debug)]
pub(crate) struct FakeHost {
    root: PathBuf,
}

impl FakeHost {
    /// A fresh node under `root`.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        let host = Self { root: root.into() };
        fs::create_dir_all(host.root.join("world")).expect("the test root is writable");
        if !host.root.join(STATE).exists() {
            host.save(&HostFile::default());
        }
        host
    }

    /// The directory holding the node's contract files, kept apart from lane roots.
    pub(crate) fn contract_dir(&self) -> PathBuf {
        self.root.join("contract")
    }

    /// Where a node path lives on the test disk.
    pub(crate) fn disk(&self, node_path: &str) -> PathBuf {
        self.root
            .join("world")
            .join(node_path.trim_start_matches('/'))
    }

    fn load(&self) -> HostFile {
        fs::read_to_string(self.root.join(STATE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, file: &HostFile) {
        let text = serde_json::to_string(file).expect("host state serializes");
        fs::write(self.root.join(STATE), text).expect("the test root is writable");
    }

    fn edit(&self, change: impl FnOnce(&mut HostFile)) {
        let mut file = self.load();
        change(&mut file);
        self.save(&file);
    }

    /// Start a process.
    pub(crate) fn spawn(&self, pid: u32, in_lane: bool, holds: &[&str]) {
        self.edit(|file| {
            file.procs.push(FakeProc {
                pid,
                in_lane,
                holds: holds.iter().map(|path| (*path).to_owned()).collect(),
            });
        });
    }

    /// End a process.
    pub(crate) fn kill(&self, pid: u32) {
        self.edit(|file| file.procs.retain(|proc| proc.pid != pid));
    }

    /// Reboot: a new boot id, the lane unfrozen, the process table empty.
    pub(crate) fn reboot(&self) {
        self.edit(|file| {
            file.boot += 1;
            file.frozen = false;
            file.procs.clear();
        });
    }

    /// Make a delete of `path` leave its bytes behind.
    pub(crate) fn make_delete_stick(&self, path: &str) {
        self.edit(|file| file.stuck.push(path.to_owned()));
    }

    /// Whether the lane is frozen.
    pub(crate) fn frozen(&self) -> bool {
        self.load().frozen
    }

    /// Bound the lane pool: writes that would take it past `bytes` fail, as on a full disk.
    pub(crate) fn set_pool_cap(&self, bytes: u64) {
        self.edit(|file| file.pool_cap = Some(bytes));
    }

    /// Write a file under a node path, as the lane (or an escaped process) would.
    pub(crate) fn try_write_file(&self, node_path: &str, bytes: usize) -> Result<(), String> {
        if let Some(cap) = self.load().pool_cap {
            if dir_bytes(&self.root.join("world")) + bytes as u64 > cap {
                return Err("no space left on the pool".to_owned());
            }
        }
        let path = self.disk(node_path);
        fs::create_dir_all(path.parent().expect("a file has a parent"))
            .map_err(|e| e.to_string())?;
        fs::write(path, vec![b'x'; bytes]).map_err(|e| e.to_string())
    }

    /// Whether any component of `node_path`, from the root down, is a symbolic link: the lane
    /// handle follows none, so a link the lane planted inside a lane root cannot lead out of it.
    pub(crate) fn link_on_the_way(&self, node_path: &str) -> bool {
        let mut prefix = String::new();
        for part in node_path.split('/').filter(|part| !part.is_empty()) {
            prefix.push('/');
            prefix.push_str(part);
            let physical = self.disk(&prefix);
            if fs::symlink_metadata(&physical).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return true;
            }
        }
        false
    }

    /// Write a file that must succeed.
    pub(crate) fn write_file(&self, node_path: &str, bytes: usize) {
        self.try_write_file(node_path, bytes).expect("writable");
    }

    /// Set the checkout's synthetic git state.
    pub(crate) fn set_git(&self, slot_root: &str, state: &GitState) {
        let path = self.disk(slot_root).join(GIT_STATE);
        fs::create_dir_all(path.parent().expect("a file has a parent")).expect("writable");
        fs::write(path, serde_json::to_string(state).expect("serializes")).expect("writable");
    }

    /// Whether a file lies in the checkout that git would call untracked. The fake's tracked
    /// tree is `src/` (what the platform adopted); the file holding the fake's own git state is
    /// not content. Anything else in the checkout, such as a stand-in the reaper wrote there, is
    /// dirt.
    fn checkout_holds_files(&self, checkout: &str) -> bool {
        fn any_file(dir: &Path, skip_top: &[&str], top: bool) -> bool {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if top && skip_top.contains(&name.as_str()) {
                        return false;
                    }
                    let path = entry.path();
                    if path.is_dir() {
                        any_file(&path, skip_top, false)
                    } else {
                        true
                    }
                })
        }
        any_file(&self.disk(checkout), &["src", GIT_STATE], true)
    }

    fn git(&self, slot_root: &str) -> Option<GitState> {
        let text = fs::read_to_string(self.disk(slot_root).join(GIT_STATE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// How many rescues were made.
    pub(crate) fn rescues_made(&self) -> u32 {
        self.load().rescue_made
    }

    /// Record that a step was abandoned at its limit and its child killed.
    pub(crate) fn note_abandoned(&self) {
        self.edit(|file| file.abandoned += 1);
    }

    /// How many steps were abandoned at their limit.
    pub(crate) fn abandoned(&self) -> u32 {
        self.load().abandoned
    }

    /// Record that the declared outputs were captured (read for an export).
    pub(crate) fn note_capture(&self) {
        self.edit(|file| file.captures += 1);
    }

    /// How many times the declared outputs were captured.
    pub(crate) fn captures(&self) -> u32 {
        self.load().captures
    }

    /// Make freezing the lane cgroup fail.
    pub(crate) fn make_freeze_fail(&self, fails: bool) {
        self.edit(|file| file.freeze_fails = fails);
    }

    /// What the reaper asked of this node, in order.
    pub(crate) fn events(&self) -> Vec<String> {
        self.load().events
    }

    /// How many times the lane was frozen.
    pub(crate) fn freezes(&self) -> u32 {
        self.load().freezes
    }

    /// How many times a reaper killed the call scope.
    pub(crate) fn scope_kills(&self) -> u32 {
        self.load().scope_kills
    }

    /// Make a write to `node_path` fail, as a full or read-only disk would.
    pub(crate) fn make_unwritable(&self, node_path: &str) {
        self.edit(|file| file.unwritable.push(node_path.to_owned()));
    }

    /// Make building the rescue bundle fail.
    pub(crate) fn make_bundle_fail(&self, fails: bool) {
        self.edit(|file| file.bundle_fails = fails);
    }

    /// Make building the rescue bundle die part-way, leaving a half-written file at its path;
    /// with `stuck` the file also cannot be removed.
    pub(crate) fn make_bundle_fail_part_way(&self, stuck: bool) {
        self.edit(|file| file.bundle_part_way = Some(stuck));
    }

    /// The bundle builds whole again and files can be removed.
    pub(crate) fn heal_bundle(&self) {
        self.edit(|file| {
            file.bundle_part_way = None;
            file.removal_stuck = false;
        });
    }

    /// What the door sees of `rel` under `root`. A link anywhere on the way is a link out: the
    /// door does not follow links, and says so by name rather than reading through it.
    fn facts_under(&self, root: &Path, rel: &str) -> Option<FileFacts> {
        let mut walk = root.to_path_buf();
        for part in rel.split('/') {
            walk.push(part);
            let linked =
                fs::symlink_metadata(&walk).is_ok_and(|meta| meta.file_type().is_symlink());
            if linked || part == ".." {
                return Some(FileFacts {
                    bytes: 0,
                    sha256: String::new(),
                    malformed: false,
                    escapes: true,
                });
            }
        }
        self.facts_of(&root.join(rel))
    }

    fn facts_of(&self, path: &Path) -> Option<FileFacts> {
        let bytes = fs::read(path).ok()?;
        let marker = format!("{}.malformed", path.display());
        Some(FileFacts {
            bytes: bytes.len() as u64,
            sha256: hex(&Sha256::digest(&bytes)),
            malformed: Path::new(&marker).exists(),
            escapes: false,
        })
    }
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| dir_bytes(&entry.path()))
        .sum()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl NodeHost for FakeHost {
    fn boot_id(&self) -> String {
        format!("boot-{}", self.load().boot)
    }

    fn lane_pids(&self) -> BTreeSet<u32> {
        self.load()
            .procs
            .iter()
            .filter(|proc| proc.in_lane)
            .map(|proc| proc.pid)
            .collect()
    }

    fn freeze_lane(&mut self) -> Result<(), String> {
        if self.load().freeze_fails {
            return Err("cgroup.freeze was refused".to_owned());
        }
        self.edit(|file| {
            file.frozen = true;
            file.freezes += 1;
            file.events.push("freeze".to_owned());
        });
        Ok(())
    }

    fn kill_lane(&mut self) -> Result<(), String> {
        self.edit(|file| file.procs.retain(|proc| !proc.in_lane));
        Ok(())
    }

    fn holders(&self, root: &str) -> BTreeSet<u32> {
        self.load()
            .procs
            .iter()
            .filter(|proc| proc.holds.iter().any(|held| held.starts_with(root)))
            .map(|proc| proc.pid)
            .collect()
    }

    fn measure(&self, path: &str) -> Result<u64, String> {
        Ok(dir_bytes(&self.disk(path)))
    }

    fn remove_tree(&mut self, path: &str) -> Result<(), String> {
        if self.load().stuck.iter().any(|stuck| stuck == path) {
            return Ok(()); // the delete "succeeded" and left bytes: verify must catch it
        }
        let disk = self.disk(path);
        if disk.exists() {
            fs::remove_dir_all(&disk).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn kill_call_scope(&mut self) {
        self.edit(|file| file.scope_kills += 1);
    }

    fn file_exists(&self, node_path: &str) -> bool {
        self.disk(node_path).exists()
    }

    fn remove_file(&mut self, node_path: &str) -> Result<(), String> {
        if self.load().removal_stuck {
            return Err("the node would not remove the file".to_owned());
        }
        match fs::remove_file(self.disk(node_path)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn write_text(&mut self, node_path: &str, text: &str) -> Result<(), String> {
        if self.load().unwritable.iter().any(|path| path == node_path) {
            return Err("read-only file system".to_owned());
        }
        let disk = self.disk(node_path);
        if let Some(parent) = disk.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(disk, text).map_err(|error| error.to_string())?;
        self.edit(|file| {
            let frozen = file.frozen;
            file.events
                .push(format!("write {node_path} frozen={frozen}"));
        });
        Ok(())
    }

    fn lane_commit(&self, checkout: &str) -> String {
        self.git(checkout)
            .map_or_else(|| "no-checkout".to_owned(), |state| state.head)
    }

    fn git_facts(&self, checkout: &str) -> Option<GitFacts> {
        let state = self.git(checkout)?;
        let mut porcelain = String::new();
        if state.dirty {
            porcelain.push_str("1 .M N... tracked-change\n");
        }
        if state.untracked_bytes > 0 || self.checkout_holds_files(checkout) {
            porcelain.push_str("? untracked-file\n");
        }
        let unpushed_refs = if state.refs.is_empty() && state.unpushed > 0 {
            vec!["refs/heads/lane".to_owned()]
        } else {
            state.refs.clone()
        };
        Some(GitFacts {
            head: state.head,
            upstream: state.upstream,
            ahead: state.unpushed,
            behind: 0,
            porcelain,
            unpushed_refs,
            stash_entries: state.stash,
        })
    }

    fn evidence(
        &self,
        checkout: &str,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
        bundle_rel: &str,
    ) -> String {
        self.edit(|file| file.events.push("evidence".to_owned()));
        let mut hasher = Sha256::new();
        if let Some(facts) = self.git_facts(checkout) {
            let state = self.git(checkout).expect("facts came from a state");
            hasher.update(format!(
                "{}|{}|{}|{}|{:?}|{}|{}|{}",
                facts.head,
                facts.upstream,
                facts.ahead,
                facts.porcelain,
                facts.unpushed_refs,
                facts.stash_entries,
                state.untracked_bytes,
                state.dirty
            ));
        }
        for output in outputs {
            if output.kind == OutputKind::RescueBundle || output.path == bundle_rel {
                continue; // the bundle is built from this set; it can never be part of it
            }
            let facts = self.facts_of(&self.disk(incarnation_root).join(&output.path));
            hasher.update(format!(
                "|{}|{}|{:?}|{}",
                output.output_id,
                output.path,
                output.kind,
                facts.map_or_else(|| "absent".to_owned(), |facts| facts.sha256)
            ));
        }
        hex(&hasher.finalize())
    }

    // The fake's own work takes no time: the bounded forms answer what the unbounded ones do and
    // say so here, in the open. `TimedHost` is what gives a step a duration and abandons it at
    // its limit.
    fn freeze_lane_within(&mut self, _limit: Secs) -> Result<(), String> {
        self.freeze_lane()
    }
    fn remove_tree_within(&mut self, path: &str, _limit: Secs) -> Result<(), String> {
        self.remove_tree(path)
    }
    fn measure_within(&self, path: &str, _limit: Secs) -> Result<u64, String> {
        self.measure(path)
    }
    fn build_bundle_within(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
        _limit: Secs,
    ) -> Result<(), String> {
        self.build_bundle(checkout, bundle_abs, evidence)
    }
    fn read_outputs_within(
        &self,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
        _limit: Secs,
    ) -> Result<Vec<(String, Option<FileFacts>)>, String> {
        Ok(self.read_outputs(incarnation_root, outputs))
    }

    fn build_bundle(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
    ) -> Result<(), String> {
        let Some(state) = self.git(checkout) else {
            return Err("no checkout to bundle".to_owned());
        };
        if self.load().bundle_fails {
            return Err("git bundle failed".to_owned());
        }
        if let Some(stuck) = self.load().bundle_part_way {
            let disk = self.disk(bundle_abs);
            if let Some(parent) = disk.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::write(disk, "a bundle that was never finished").map_err(|e| e.to_string())?;
            self.edit(|file| file.removal_stuck = stuck);
            return Err("git bundle died part-way".to_owned());
        }
        self.edit(|file| file.rescue_made += 1);
        let disk = self.disk(bundle_abs);
        if let Some(parent) = disk.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(disk, format!("bundle:{}:{evidence}", state.head)).map_err(|e| e.to_string())
    }

    fn read_outputs(
        &self,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
    ) -> Vec<(String, Option<FileFacts>)> {
        outputs
            .iter()
            .map(|output| {
                let root = self.disk(incarnation_root);
                (
                    output.output_id.clone(),
                    self.facts_under(&root, &output.path),
                )
            })
            .collect()
    }
}

impl OutputFiles for FakeHost {
    fn root_exists(&self, slot_root: &str) -> bool {
        self.disk(slot_root).is_dir()
    }

    fn facts(&self, slot_root: &str, rel: &str) -> Option<FileFacts> {
        self.facts_under(&self.disk(slot_root), rel)
    }
}
