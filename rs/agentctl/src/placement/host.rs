//! What the reaper may do to the node besides read its contract files: freeze the lane, find
//! open files, measure and delete lane roots, and make the rescue. A real node implements this
//! with a cgroup and the filesystem; the fake keeps its process table in a file, so it too is
//! rebuilt from disk.

use super::census::Sized;
use super::outputs::{ExportObject, RescueRecord};
use std::collections::BTreeSet;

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
    /// Processes holding an open file under `root`, in or out of the cgroup.
    fn holders(&self, root: &str) -> BTreeSet<u32>;
    /// Bytes under `path`; a missing path is zero.
    fn measure(&self, path: &str) -> Result<u64, String>;
    /// Delete a lane root.
    fn remove_tree(&mut self, path: &str) -> Result<(), String>;
    /// Read the declared outputs under the slot root.
    fn read_declared(&self, slot_root: &str, declared: &[String]) -> Vec<ExportObject>;
    /// Undeclared bytes under the slot root, named with sizes.
    fn left_behind(&self, slot_root: &str, declared: &[String]) -> Vec<Sized>;
    /// The commit the lane produced, read once after quiesce.
    fn lane_commit(&self, slot_root: &str) -> String;
    /// Make the rescue after quiesce, touching no branch.
    fn make_rescue(&mut self, slot_root: &str) -> Result<RescueRecord, String>;
    /// Write a marker the lane can see (the warning).
    fn write_marker(&mut self, path: &str, content: &str);
}
