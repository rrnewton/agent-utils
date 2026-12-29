//! What the reaper may do to the node besides read its contract files: freeze the lane, find
//! open files, measure and delete lane roots, and capture a window's evidence, rescue and
//! declared outputs. A real node implements this with a cgroup, `git` and the filesystem; the
//! fake keeps its process table in a file, so it too is rebuilt from disk.

use super::channel::{DeclaredOutput, FileFacts};
use super::types::Secs;
use std::collections::BTreeSet;

/// What a host step answers when it was abandoned at its limit: a real node kills the child it
/// ran, and the caller treats the step as not done.
pub(crate) const ABANDONED: &str = "abandoned at its limit";

/// Whether a host error is an abandonment at the limit rather than a failure of the step.
pub(crate) fn is_abandoned(error: &str) -> bool {
    error == ABANDONED
}

/// What `git` reads about the checkout after a quiesce.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitFacts {
    /// HEAD.
    pub(crate) head: String,
    /// The upstream compared against.
    pub(crate) upstream: String,
    /// Commits ahead of it.
    pub(crate) ahead: u32,
    /// Commits behind it.
    pub(crate) behind: u32,
    /// `git status --porcelain=v2` text; empty when clean.
    pub(crate) porcelain: String,
    /// Local refs whose commits the upstream lacks.
    pub(crate) unpushed_refs: Vec<String>,
    /// Stash entries.
    pub(crate) stash_entries: u32,
}

impl GitFacts {
    /// Nothing unpushed, nothing stashed, a clean status: the proof of an empty rescue can be
    /// made, and it covers exactly the set a bundle would.
    pub(crate) fn clean(&self) -> bool {
        self.ahead == 0
            && self.porcelain.is_empty()
            && self.unpushed_refs.is_empty()
            && self.stash_entries == 0
    }
}

/// The node as the reaper sees it.
pub(crate) trait NodeHost {
    /// The current boot id.
    fn boot_id(&self) -> String;
    /// Processes in the lane cgroup.
    fn lane_pids(&self) -> BTreeSet<u32>;
    /// Freeze the lane cgroup.
    fn freeze_lane(&mut self) -> Result<(), String>;
    /// Kill what is left in the frozen lane cgroup, after the export and before the delete: a
    /// process holding a deleted file keeps its bytes.
    fn kill_lane(&mut self) -> Result<(), String>;
    /// Kill the call scope `placement-export-<incarnation>`, so a reaper that died mid-call
    /// leaves no `mb` writing the store.
    fn kill_call_scope(&mut self);
    /// Processes holding an open file under `root`, in or out of the cgroup.
    fn holders(&self, root: &str) -> BTreeSet<u32>;
    /// Bytes under `path`; a missing path is zero.
    fn measure(&self, path: &str) -> Result<u64, String>;
    /// Delete a lane root.
    fn remove_tree(&mut self, path: &str) -> Result<(), String>;
    /// Whether a file exists at a node path.
    fn file_exists(&self, node_path: &str) -> bool;
    /// Write a text file at a node path, replacing it.
    fn write_text(&mut self, node_path: &str, text: &str) -> Result<(), String>;
    /// Remove a file at a node path; a file that is not there is already removed.
    fn remove_file(&mut self, node_path: &str) -> Result<(), String>;
    /// The commit the lane produced, read once per window after quiesce.
    fn lane_commit(&self, checkout: &str) -> String;
    /// What `git` says about the checkout; `None` when there is no checkout to read.
    fn git_facts(&self, checkout: &str) -> Option<GitFacts>;
    /// The sha256 over the SOURCE material of the rescue set (every local ref and its upstream,
    /// every stash entry, the diff, the untracked files, the status) and the declared outputs'
    /// (id, path, kind, sha256 or `absent`), with the rescue bundle excluded from both. It builds
    /// nothing.
    fn evidence(
        &self,
        checkout: &str,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
        bundle_rel: &str,
    ) -> String;
    /// Build the rescue bundle at `bundle_abs` from the checkout, touching no branch, and verify
    /// it. The digest it was built from is `evidence`.
    fn build_bundle(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
    ) -> Result<(), String>;
    /// The declared outputs' manifest: size and hash, or `None` when absent.
    fn read_outputs(
        &self,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
    ) -> Vec<(String, Option<FileFacts>)>;

    // The bounded forms. The reaper calls these with what is left of the step's budget on the
    // monotonic clock; a host that cannot finish inside `limit` abandons the step at the limit
    // (a real node kills the child), records that it did, and answers [`ABANDONED`]. A host
    // with no notion of duration may keep the defaults.

    /// [`NodeHost::freeze_lane`] within `limit` seconds.
    fn freeze_lane_within(&mut self, limit: Secs) -> Result<(), String> {
        let _ = limit;
        self.freeze_lane()
    }
    /// [`NodeHost::remove_tree`] within `limit` seconds.
    fn remove_tree_within(&mut self, path: &str, limit: Secs) -> Result<(), String> {
        let _ = limit;
        self.remove_tree(path)
    }
    /// [`NodeHost::measure`] within `limit` seconds.
    fn measure_within(&self, path: &str, limit: Secs) -> Result<u64, String> {
        let _ = limit;
        self.measure(path)
    }
    /// [`NodeHost::build_bundle`] within `limit` seconds.
    fn build_bundle_within(
        &mut self,
        checkout: &str,
        bundle_abs: &str,
        evidence: &str,
        limit: Secs,
    ) -> Result<(), String> {
        let _ = limit;
        self.build_bundle(checkout, bundle_abs, evidence)
    }
    /// [`NodeHost::read_outputs`] within `limit` seconds; `Err` when it was abandoned.
    fn read_outputs_within(
        &self,
        incarnation_root: &str,
        outputs: &[DeclaredOutput],
        limit: Secs,
    ) -> Result<Vec<(String, Option<FileFacts>)>, String> {
        let _ = limit;
        Ok(self.read_outputs(incarnation_root, outputs))
    }
}
