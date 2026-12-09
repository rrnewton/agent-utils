//! Hold custody of a boxed run's orphaned step processes (#2759 test-orphan-signal-guard).
//!
//! When dagrun runs from its command line with per-step cgroups, it becomes a
//! child subreaper for the run, so an orphan a step leaves reparents to
//! dagrun instead of to the user service manager. The reaper thread peeks at
//! exited children with `waitid(WNOWAIT)` and reaps by pid only a child
//! positively identified as an adoptee: its cgroup is, or lies below, a step
//! cgroup of this run registered together with its leader pid, and it is not
//! that leader. dagrun's own helpers never live in a step cgroup and leaders
//! are excluded by pid, so the reaper can never take an exit status one of
//! dagrun's waiters expects. A step cgroup registered before its leader
//! spawns is *pending*: no child in it is reaped until the leader registers,
//! which closes the race where a fast-exiting leader could be mistaken for
//! an adoptee.
//!
//! An unboxed run never activates custody (without a step cgroup an adoptee
//! cannot be told from a helper), and neither does library or in-process
//! use: only the CLI starts it, and it restores the previous subreaper flag
//! when the run ends. The interpreted edition implements the same
//! registry, predicate and peek loop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(5);
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

#[derive(Clone)]
struct StepEntry {
    cgroup: Option<String>,
    leader: Option<u32>,
    pending: bool,
}

struct CustodyState {
    steps: Mutex<HashMap<String, StepEntry>>,
    stop: AtomicBool,
    active: AtomicBool,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    previous_subreaper: Mutex<Option<bool>>,
    reaped_adoptees: Mutex<Vec<u32>>,
}

fn state() -> &'static CustodyState {
    static STATE: OnceLock<CustodyState> = OnceLock::new();
    STATE.get_or_init(|| CustodyState {
        steps: Mutex::new(HashMap::new()),
        stop: AtomicBool::new(false),
        active: AtomicBool::new(false),
        thread: Mutex::new(None),
        previous_subreaper: Mutex::new(None),
        reaped_adoptees: Mutex::new(Vec::new()),
    })
}

fn get_child_subreaper() -> std::io::Result<bool> {
    let mut value: libc::c_int = 0;
    // SAFETY: prctl with PR_GET_CHILD_SUBREAPER writes one c_int through the
    // pointer argument; the remaining arguments are ignored scalars.
    let rc = unsafe {
        libc::prctl(
            libc::PR_GET_CHILD_SUBREAPER,
            &mut value as *mut libc::c_int as libc::c_ulong,
            0,
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(value != 0)
}

fn set_child_subreaper(enabled: bool) -> std::io::Result<bool> {
    let previous = get_child_subreaper()?;
    // SAFETY: prctl with PR_SET_CHILD_SUBREAPER takes scalar arguments only.
    let rc = unsafe {
        libc::prctl(
            libc::PR_SET_CHILD_SUBREAPER,
            if enabled { 1 } else { 0 },
            0,
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(previous)
}

/// Unified cgroup path of `pid` (readable on a zombie), or `None` if unknown.
fn proc_cgroup_path(pid: u32) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("0::") {
            return Some(rest.to_string());
        }
    }
    None
}

fn cgroup_is_within(child: &str, parent: &str) -> bool {
    let child_norm = if child.is_empty() || child == "/" {
        "/"
    } else {
        child.trim_end_matches('/')
    };
    let parent_norm = if parent.is_empty() || parent == "/" {
        "/"
    } else {
        parent.trim_end_matches('/')
    };
    if parent_norm == "/" {
        return child_norm.starts_with('/');
    }
    child_norm == parent_norm
        || child_norm
            .strip_prefix(parent_norm)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn unified_path(step_cgroup: &Path) -> Option<String> {
    let relative = step_cgroup.strip_prefix(CGROUP_ROOT).ok()?;
    Some(format!("/{}", relative.to_string_lossy()))
}

/// Whether custody is currently active for this process.
pub fn custody_active() -> bool {
    state().active.load(Ordering::SeqCst)
}

/// Become a subreaper for a boxed CLI run; `false` when unavailable.
pub fn start_custody() -> bool {
    let st = state();
    if st.active.load(Ordering::SeqCst) {
        return true;
    }
    #[cfg(not(target_os = "linux"))]
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let previous = match set_child_subreaper(true) {
            Ok(previous) => previous,
            Err(error) => {
                eprintln!(
                    "[dagrun] WARNING: could not become a child subreaper ({error}); \
                     orphans will reparent above this runner"
                );
                return false;
            }
        };
        *st.previous_subreaper.lock().unwrap() = Some(previous);
        st.stop.store(false, Ordering::SeqCst);
        let handle = std::thread::Builder::new()
            .name("dagrun-orphan-custody".to_string())
            .spawn(reap_loop)
            .ok();
        match handle {
            Some(handle) => {
                *st.thread.lock().unwrap() = Some(handle);
                st.active.store(true, Ordering::SeqCst);
                true
            }
            None => {
                let _ = set_child_subreaper(previous);
                false
            }
        }
    }
}

/// Stop the reaper, drain remaining adoptees, restore the subreaper flag.
pub fn stop_custody() {
    let st = state();
    if !st.active.load(Ordering::SeqCst) {
        return;
    }
    st.stop.store(true, Ordering::SeqCst);
    if let Some(handle) = st.thread.lock().unwrap().take() {
        let _ = handle.join();
    }
    drain_all(Duration::from_secs(2));
    st.steps.lock().unwrap().clear();
    st.active.store(false, Ordering::SeqCst);
    if let Some(previous) = st.previous_subreaper.lock().unwrap().take() {
        let _ = set_child_subreaper(previous);
    }
}

/// Register a step cgroup as pending, before its leader spawns.
pub fn register_step_pending(tag: &str, step_cgroup: Option<PathBuf>) {
    let st = state();
    if !st.active.load(Ordering::SeqCst) {
        return;
    }
    let unified = step_cgroup.as_deref().and_then(unified_path);
    st.steps.lock().unwrap().insert(
        tag.to_string(),
        StepEntry {
            cgroup: unified,
            leader: None,
            pending: true,
        },
    );
}

/// Register the step leader's pid; it is never reaped by custody.
pub fn register_step_leader(tag: &str, pid: u32) {
    let st = state();
    if !st.active.load(Ordering::SeqCst) {
        return;
    }
    let mut steps = st.steps.lock().unwrap();
    match steps.get_mut(tag) {
        Some(entry) => {
            entry.leader = Some(pid);
            entry.pending = false;
        }
        None => {
            steps.insert(
                tag.to_string(),
                StepEntry {
                    cgroup: None,
                    leader: Some(pid),
                    pending: false,
                },
            );
        }
    }
}

/// Drop a step's registration without draining (spawn-failure path).
pub fn unregister_step(tag: &str) {
    state().steps.lock().unwrap().remove(tag);
}

/// Positively an adoptee: in a registered step cgroup, not its leader.
///
/// `cgroup` overrides the `/proc` reading for tests. An unknown cgroup, a
/// pending step, and every registered leader are all *not* adoptees: the
/// reaper fails safe and leaves the zombie to whoever waits for it.
pub fn is_adoptee(pid: u32, cgroup: Option<&str>) -> bool {
    let resolved = match cgroup {
        Some(path) => Some(path.to_string()),
        None => proc_cgroup_path(pid),
    };
    let Some(resolved) = resolved else {
        return false;
    };
    let entries: Vec<StepEntry> = state().steps.lock().unwrap().values().cloned().collect();
    for entry in &entries {
        if entry.leader == Some(pid) {
            return false;
        }
    }
    for entry in &entries {
        let Some(step_cgroup) = &entry.cgroup else {
            continue;
        };
        if !cgroup_is_within(&resolved, step_cgroup) {
            continue;
        }
        if entry.pending {
            return false;
        }
        return true;
    }
    false
}

fn peek_exited_child() -> Option<u32> {
    // SAFETY: waitid with WNOWAIT only reports an exited child without
    // reaping it; siginfo is a writable out-parameter owned by this call.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let rc = libc::waitid(
            libc::P_ALL,
            0,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        );
        if rc != 0 {
            return None;
        }
        let pid = info.si_pid();
        if pid <= 0 {
            None
        } else {
            Some(pid as u32)
        }
    }
}

fn reap_pid(pid: u32) -> bool {
    let mut status: libc::c_int = 0;
    // SAFETY: waitpid by exact pid with WNOHANG reaps only that child, which
    // custody has positively identified as an adoptee before this call.
    let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
    if rc != pid as libc::pid_t {
        return false;
    }
    state().reaped_adoptees.lock().unwrap().push(pid);
    true
}

fn zombie_children() -> Vec<u32> {
    let own_pid = std::process::id();
    let mut zombies = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return zombies;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(close) = stat.windows(2).rposition(|window| window == b") ") else {
            continue;
        };
        let tail = &stat[close + 2..];
        let mut fields = tail.split(|byte| *byte == b' ');
        let state_field = fields.next();
        let ppid_field = fields.next();
        if state_field == Some(b"Z".as_slice())
            && ppid_field == Some(own_pid.to_string().as_bytes())
        {
            zombies.push(pid);
        }
    }
    zombies
}

fn reap_one_adoptee() -> bool {
    let Some(pid) = peek_exited_child() else {
        return false;
    };
    if is_adoptee(pid, None) {
        return reap_pid(pid);
    }
    // The peek returns one zombie; a leader or helper zombie ahead of an
    // adoptee must not starve adoptee reaping until its waiter runs. Fall
    // back to a /proc scan (only while blocked) and reap by pid.
    for candidate in zombie_children() {
        if candidate != pid && is_adoptee(candidate, None) {
            return reap_pid(candidate);
        }
    }
    false
}

fn reap_loop() {
    let st = state();
    while !st.stop.load(Ordering::SeqCst) {
        if !reap_one_adoptee() {
            std::thread::sleep(POLL);
        }
    }
}

fn drain_all(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if reap_one_adoptee() {
            continue;
        }
        if peek_exited_child().is_none() {
            return;
        }
        std::thread::sleep(POLL);
    }
}

fn step_has_adoptee_zombie(tag: &str) -> bool {
    let entry = state().steps.lock().unwrap().get(tag).cloned();
    let Some(entry) = entry else { return false };
    let Some(step_cgroup) = &entry.cgroup else {
        return false;
    };
    for pid in zombie_children() {
        let Some(cgroup) = proc_cgroup_path(pid) else {
            continue;
        };
        if cgroup_is_within(&cgroup, step_cgroup) && is_adoptee(pid, Some(&cgroup)) {
            return true;
        }
    }
    false
}

/// Reap this step's adoptees (bounded), then drop its registration.
///
/// Called after the step's teardown kill and leader wait, before the step
/// cgroup is removed, so adopted leftovers the kill ended do not linger as
/// zombies owned by a forgotten registration.
pub fn drain_and_unregister_step(tag: &str) {
    let st = state();
    if !st.active.load(Ordering::SeqCst) {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if reap_one_adoptee() {
            continue;
        }
        if peek_exited_child().is_none() || !step_has_adoptee_zombie(tag) {
            break;
        }
        std::thread::sleep(POLL);
    }
    unregister_step(tag);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_step(tag: &str, cgroup: &str, leader: Option<u32>, pending: bool) {
        state().steps.lock().unwrap().insert(
            tag.to_string(),
            StepEntry {
                cgroup: Some(cgroup.to_string()),
                leader,
                pending,
            },
        );
    }

    #[test]
    fn adoptee_predicate_requires_step_cgroup_and_leader_exclusion() {
        let tag = "custody-predicate";
        with_step(tag, "/scope/step-a", Some(4242), false);
        assert!(is_adoptee(7777, Some("/scope/step-a")));
        assert!(is_adoptee(7777, Some("/scope/step-a/supervisor")));
        assert!(is_adoptee(7777, Some("/scope/step-a/nested/step-b")));
        assert!(!is_adoptee(4242, Some("/scope/step-a")));
        assert!(!is_adoptee(7777, Some("/scope/step-ab")));
        assert!(!is_adoptee(7777, Some("/scope")));
        assert!(!is_adoptee(7777, Some("/other/step-a")));
        unregister_step(tag);
        assert!(!is_adoptee(7777, Some("/scope/step-a")));
    }

    #[test]
    fn pending_step_reaps_nothing_until_leader_registers() {
        let tag = "custody-pending";
        with_step(tag, "/scope/step-p", None, true);
        assert!(!is_adoptee(7777, Some("/scope/step-p")));
        // register_step_leader's registry effect, without activating custody
        // (and its subreaper flag) inside the test process.
        with_step(tag, "/scope/step-p", Some(4242), false);
        assert!(is_adoptee(7777, Some("/scope/step-p")));
        assert!(!is_adoptee(4242, Some("/scope/step-p")));
        unregister_step(tag);
    }

    #[test]
    fn unknown_cgroup_is_never_an_adoptee() {
        assert!(!is_adoptee(999_999, None));
    }

    #[test]
    fn cgroup_within_is_componentwise() {
        assert!(cgroup_is_within("/a/b", "/a/b"));
        assert!(cgroup_is_within("/a/b/c", "/a/b"));
        assert!(!cgroup_is_within("/a/bc", "/a/b"));
        assert!(!cgroup_is_within("/a", "/a/b"));
        assert!(cgroup_is_within("/a", "/"));
    }
}
