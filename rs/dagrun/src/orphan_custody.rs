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
//! One pass reaps every adoptee it can see (#3002 orphan-reaper-latency).
//! `WNOWAIT` reports one zombie and, while that zombie stays, reports it
//! again, so peeking alone can neither enumerate nor skip past a leader or
//! helper zombie whose waiter is slow. A pass therefore drains the adoptees
//! the peek yields -- reaping one is what lets the next peek move on -- and,
//! when the peek blocks on a non-adoptee, takes one `/proc` snapshot and
//! reaps every positively identified adoptee in it. Reaping one adoptee per
//! scan, as this did before, cost a read of every process's `stat` per
//! adoptee, so under load a batch of adoptee zombies outlived the liveness
//! probes waiting for them to be gone. Scans are also paced: the peek path
//! stays at the poll cadence, but a pass that scanned does not scan again
//! until a short pause has elapsed, so a lingering non-adoptee zombie with
//! no adoptees behind it cannot keep a core reading `/proc`. That bound is
//! process-wide: the snapshot a pass takes is the only scan custody ever
//! runs, the pause starts only once its reaping is done, and a teardown
//! drain stops from that shared snapshot's report rather than probing
//! `/proc` itself.
//!
//! An unboxed run never activates custody (without a step cgroup an adoptee
//! cannot be told from a helper), and neither does library or in-process
//! use: only the CLI starts it, and it restores the previous subreaper flag
//! when the run ends. The interpreted edition implements the same
//! registry, predicate and peek loop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(5);
/// Pause after a `/proc` snapshot before the reaper may take another.
/// Reading every process's `stat` is the one expensive step a pass can take;
/// without the pause a non-adoptee zombie that lingers while its waiter is
/// descheduled would be rescanned at the poll cadence. Only the scan is
/// paced -- adoptees the peek itself yields are still reaped at once -- and
/// the pause is short against the seconds a probe waits for a zombie to be
/// gone, while freeing the core for the waiter that unblocks the peek.
const PROC_SCAN_PAUSE: Duration = Duration::from_millis(50);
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
    /// `/proc` snapshots taken. Diagnostic, like `reaped_adoptees`: one
    /// blocked pass must cost one snapshot however many adoptees it reaps,
    /// which is the #3002 regression test's whole assertion.
    proc_scans: AtomicUsize,
    /// Whole reaping passes, serialized, with the scan pause and report
    /// inside the same lock: the reaper thread and a step thread draining
    /// at teardown both run passes, and two passes interleaving between a
    /// snapshot and its waitpids could each claim the other's zombies.
    /// Registration never takes this lock, so a pass holding it can still
    /// read the registry. The snapshot in a pass is the only `/proc` scan,
    /// so neither can be raced by a probe outside it.
    reap_lock: Mutex<ReapState>,
}

/// What the latest `/proc` snapshot saw, for drains that did not take it.
///
/// `started_at` is when the snapshot began: a drain may stop on this scan
/// only if it began no earlier than the moment the drain last knew it still
/// had work, exactly as it would have stopped on a probe of its own taken
/// then. `unreaped` is every positively identified adoptee in the snapshot
/// whose `waitpid` failed, so a drain whose own adoptee is among them waits
/// for a later scan to retry it instead of reading the scan as clean.
/// `finished_at` -- after the snapshot's reaping, when the pause is armed
/// -- is the earliest `started_at` that later scan can carry, passes being
/// serialized.
#[derive(Clone)]
struct Scan {
    started_at: Instant,
    finished_at: Instant,
    unreaped: Vec<u32>,
}

#[derive(Default)]
struct ReapState {
    next_scan_at: Option<Instant>,
    last_scan: Option<Scan>,
}

struct PassOutcome {
    reaped: bool,
    last_scan: Option<Scan>,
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
        proc_scans: AtomicUsize::new(0),
        reap_lock: Mutex::new(ReapState::default()),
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
    // Cloned under the lock, so a leader registering between the two loops
    // below is in both or neither: seen only by the cgroup check, no longer
    // pending, a fast-exiting leader would be reaped as an adoptee.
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
    state().proc_scans.fetch_add(1, Ordering::SeqCst);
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

/// One pass (see `reap_pass`); `true` when any adoptee went.
fn reap_adoptees() -> bool {
    reap_pass(None).reaped
}

/// Reap every adoptee zombie one pass can see, and report the last scan.
///
/// The peek is drained first: `WNOWAIT` leaves the zombie it reports in
/// place and reports that same zombie again, so the only way past one is to
/// reap it, and a non-adoptee is never reaped. A leader or helper zombie
/// ahead of adoptees therefore blocks the peek until its own waiter runs,
/// and must not starve them meanwhile: the pass then takes one `/proc`
/// snapshot -- at most one per pause interval, process-wide, this being
/// the only scan custody runs -- and reaps every positively identified
/// adoptee in it, never the blocker, a leader, a helper, or a child whose
/// cgroup is unknown. Adoptees that exit after the snapshot are the next
/// pass's work. The pause is armed only once that reaping is done, so a
/// reap phase longer than the pause cannot license an immediate rescan.
///
/// `scan_since` is a teardown drain's need: a snapshot that began at or
/// after it already answers the drain, whoever took it, so the pass does
/// not scan again for that drain even if the pause has lapsed -- the
/// reaper thread, which passes no such need, is what keeps looking for
/// adoptees that arrive later.
///
/// A snapshotted zombie's pid cannot be reused under the pass: the zombie
/// pins it until its parent reaps it, this process is that parent, the only
/// waiters for adoptees are these serialized passes, and every other waiter
/// waits for its own exact pid, which positive identification excludes.
/// `waitpid` is by exact pid regardless, so a candidate already gone answers
/// `ECHILD` and is skipped, never a reason to abandon the rest of the
/// snapshot. No start-time recheck could do better: it would only shrink a
/// window the pinned zombie already closes.
fn reap_pass(scan_since: Option<Instant>) -> PassOutcome {
    let st = state();
    let mut passes = st.reap_lock.lock().unwrap();
    let mut reaped = false;
    let blocker = loop {
        let Some(pid) = peek_exited_child() else {
            return PassOutcome {
                reaped,
                last_scan: passes.last_scan.clone(),
            };
        };
        if !is_adoptee(pid, None) {
            break pid;
        }
        if !reap_pid(pid) {
            // Gone already, or interrupted: the peek would report the same
            // zombie again, so end the pass instead of spinning on it. The
            // caller's poll is the retry.
            return PassOutcome {
                reaped,
                last_scan: passes.last_scan.clone(),
            };
        }
        reaped = true;
    };
    if scan_since.is_some_and(|since| {
        passes
            .last_scan
            .as_ref()
            .is_some_and(|scan| scan.started_at >= since)
    }) || passes.next_scan_at.is_some_and(|at| Instant::now() < at)
    {
        return PassOutcome {
            reaped,
            last_scan: passes.last_scan.clone(),
        };
    }
    let started_at = Instant::now();
    let snapshot = zombie_children();
    let (snapshot_reaped, unreaped) = reap_from_snapshot(&snapshot, blocker);
    let finished_at = Instant::now();
    passes.next_scan_at = Some(finished_at + PROC_SCAN_PAUSE);
    passes.last_scan = Some(Scan {
        started_at,
        finished_at,
        unreaped,
    });
    PassOutcome {
        reaped: snapshot_reaped || reaped,
        last_scan: passes.last_scan.clone(),
    }
}

/// Reap every adoptee in one snapshot, except its blocker.
///
/// Also returns the identified adoptees whose `waitpid` failed, so the
/// scan report never reads as clean while one is still standing.
fn reap_from_snapshot(candidates: &[u32], blocker: u32) -> (bool, Vec<u32>) {
    let mut reaped = false;
    let mut unreaped = Vec::new();
    for &candidate in candidates {
        if candidate != blocker && is_adoptee(candidate, None) {
            if reap_pid(candidate) {
                reaped = true;
            } else {
                unreaped.push(candidate);
            }
        }
    }
    (reaped, unreaped)
}

fn reap_loop() {
    let st = state();
    while !st.stop.load(Ordering::SeqCst) {
        if !reap_adoptees() {
            std::thread::sleep(POLL);
        }
    }
}

fn drain_all(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if reap_adoptees() {
            continue;
        }
        if peek_exited_child().is_none() {
            return;
        }
        std::thread::sleep(POLL);
    }
}

/// `tag`'s cgroup if it can have adoptees at all, else `None`.
fn step_adoptee_cgroup(tag: &str) -> Option<String> {
    let steps = state().steps.lock().unwrap();
    let entry = steps.get(tag)?;
    if entry.pending {
        return None;
    }
    entry.cgroup.clone()
}

/// Whether `pid` is still a positively identified adoptee of `tag`.
fn is_step_adoptee(tag: &str, pid: u32) -> bool {
    let Some(step_cgroup) = step_adoptee_cgroup(tag) else {
        return false;
    };
    let Some(cgroup) = proc_cgroup_path(pid) else {
        return false;
    };
    cgroup_is_within(&cgroup, &step_cgroup) && is_adoptee(pid, Some(&cgroup))
}

/// Reap this step's adoptees (bounded), then drop its registration.
///
/// Called after the step's teardown kill and leader wait, before the step
/// cgroup is removed, so adopted leftovers the kill ended do not linger as
/// zombies owned by a forgotten registration.
pub fn drain_and_unregister_step(tag: &str) {
    drain_and_unregister(tag, Instant::now(), Duration::from_secs(2));
}

/// [`drain_and_unregister_step`] from a stated start, so a case can give
/// concurrent drains the one start they would share if the scheduler ran
/// them together, instead of asserting a scan count against thread timing.
fn drain_and_unregister(tag: &str, started_at: Instant, timeout: Duration) {
    let st = state();
    if !st.active.load(Ordering::SeqCst) {
        return;
    }
    // No probe of its own: the peek returns a single zombie, so a leader
    // or helper ahead of this step's adoptee must not end the drain, but a
    // /proc scan per draining step per poll is exactly the core-burning
    // the scan pause exists to stop. The pass reports the shared scan
    // instead. This drain may stop on a snapshot that began at or after
    // `scan_since` -- its start, advanced whenever it learns of work a
    // snapshot cannot have answered -- and left none of this step's
    // adoptees unreaped, whoever took that snapshot. Concurrent drains
    // behind one blocker therefore share one paced scan, not one each; a
    // drain the pause makes wait simply polls until some pass scans.
    let mut scan_since = started_at;
    let deadline = scan_since + timeout;
    while Instant::now() < deadline {
        let outcome = reap_pass(Some(scan_since));
        if step_adoptee_cgroup(tag).is_none() {
            break;
        }
        let Some(pid) = peek_exited_child() else {
            break;
        };
        if is_step_adoptee(tag, pid) {
            // Standing where the peek can see it, so it arrived after the
            // reported scan or its waitpid failed: never stop on that
            // scan, and let the next pass take it by peek.
            scan_since = Instant::now();
        } else if let Some(scan) = outcome
            .last_scan
            .filter(|scan| scan.started_at >= scan_since)
        {
            if !scan
                .unreaped
                .iter()
                .any(|&candidate| is_step_adoptee(tag, candidate))
            {
                break;
            }
            // Its own adoptee's waitpid failed in that scan; only a later
            // scan retries one the peek cannot reach.
            scan_since = scan.finished_at;
        }
        if !outcome.reaped {
            std::thread::sleep(POLL);
        }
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
    // One reaping pass over real zombies (#3002 orphan-reaper-latency),
    // driven in a re-executed copy of this test binary: custody state is
    // process-global and the pass reads every zombie child this process
    // has, so in the shared test process a step cgroup that matches our
    // own children would also match a sibling test's. The children are
    // forked directly rather than adopted -- adoption itself is the boxed
    // end-to-end case's subject, and identification here is the real one:
    // this process's own cgroup registered as the step, its leaders
    // excluded by pid. A helper or unknown-cgroup child cannot be made
    // without a cgroup to put it in; the predicate cases above cover both,
    // and the interpreted edition's scenario leaves both in the snapshot.
    // Waiting is on observed /proc state, never a duration: deadlines only
    // bound a failure, and the scan pause is exercised through deadlines
    // the scenario sets itself.

    #[cfg(target_os = "linux")]
    fn stat_of(pid: u32) -> Option<(u8, u32)> {
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        let close = stat.windows(2).rposition(|window| window == b") ")?;
        let mut fields = stat[close + 2..].split(|byte| *byte == b' ');
        let state = *fields.next()?.first()?;
        let ppid = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        Some((state, ppid))
    }

    #[cfg(target_os = "linux")]
    fn wait_zombie(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while stat_of(pid) != Some((b'Z', std::process::id())) {
            assert!(Instant::now() < deadline, "{pid} never became our zombie");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(target_os = "linux")]
    fn fork_exit(code: libc::c_int) -> u32 {
        // SAFETY: the child calls only _exit and never returns into the
        // test harness; the parent keeps the pid.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe { libc::_exit(code) };
        }
        pid as u32
    }

    #[cfg(target_os = "linux")]
    fn wait_exact(pid: u32, code: libc::c_int) {
        let mut status: libc::c_int = 0;
        // SAFETY: waitpid by exact pid for a child this scenario forked.
        let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        assert_eq!(waited, pid as libc::pid_t);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == code);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_pass_reaps_every_adoptee_behind_a_leader_zombie() {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "orphan_custody::tests::one_pass_reaps_every_adoptee_inner",
                "--nocapture",
            ])
            .env("DAGRUN_ORPHAN_REAPER_INNER", "1")
            .output()
            .expect("re-execute the inner case");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "inner case failed:\n{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains("orphan-reaper-inner: done")
                || text.contains("orphan-reaper-inner: skipped"),
            "inner case did not run:\n{text}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_pass_reaps_every_adoptee_inner() {
        if std::env::var("DAGRUN_ORPHAN_REAPER_INNER").as_deref() != Ok("1") {
            return;
        }
        let Some(own_cgroup) = proc_cgroup_path(std::process::id()) else {
            println!("orphan-reaper-inner: skipped (no unified cgroup)");
            return;
        };
        let leader = fork_exit(7);
        let second_leader = fork_exit(8);
        with_step("reaper-step-a", &own_cgroup, Some(leader), false);
        with_step("reaper-step-b", &own_cgroup, Some(second_leader), false);
        wait_zombie(leader);
        wait_zombie(second_leader);
        let scans = || state().proc_scans.load(Ordering::SeqCst);

        // The snapshot itself: a candidate already gone opens it and a
        // second leader sits in it, and every adoptee still goes. Which
        // zombie waitid reports first is the kernel's choice, not a
        // contract, so the snapshot is driven directly here and the whole
        // pass below; between them no order can hide a one-per-scan pass.
        // The gone candidate's cgroup is unreadable, so identification
        // already refuses it; reap_pid is where its ECHILD is answered.
        let gone = fork_exit(3);
        wait_exact(gone, 3);
        assert!(!reap_pid(gone), "ECHILD must read as not reaped");
        let snapshotted: Vec<u32> = (0..8).map(|_| fork_exit(3)).collect();
        snapshotted.iter().for_each(|&pid| wait_zombie(pid));
        let mut snapshot = vec![gone, second_leader];
        snapshot.extend(&snapshotted);
        let (snapshot_reaped, unreaped) = reap_from_snapshot(&snapshot, leader);
        assert!(snapshot_reaped && unreaped.is_empty());
        assert!(snapshotted.iter().all(|&pid| stat_of(pid).is_none()));
        assert_eq!(scans(), 0);

        // The whole pass with both leaders still zombies: in whatever
        // order the peek yields them, one pass reaps every adoptee and
        // costs exactly one scan -- the count is the regression, because
        // one adoptee per scan would need a scan per zombie it could not
        // peek past a leader to reach.
        let adoptees: Vec<u32> = (0..12).map(|_| fork_exit(3)).collect();
        adoptees.iter().for_each(|&pid| wait_zombie(pid));
        let pass_started = Instant::now();
        assert!(reap_adoptees(), "the pass reaped nothing");
        assert_eq!(scans(), 1, "one pass took {} scans", scans());
        assert!(
            state()
                .reap_lock
                .lock()
                .unwrap()
                .next_scan_at
                .is_some_and(|at| at > pass_started),
            "the scan armed no pause"
        );
        assert!(adoptees.iter().all(|&pid| stat_of(pid).is_none()));
        assert_eq!(stat_of(leader), Some((b'Z', std::process::id())));
        assert_eq!(stat_of(second_leader), Some((b'Z', std::process::id())));

        // No adoptees behind the lingering leaders: passes inside the
        // pause never scan, and the first pass after it scans exactly
        // once and finds nothing.
        state().reap_lock.lock().unwrap().next_scan_at =
            Some(Instant::now() + Duration::from_secs(3600));
        for _ in 0..20 {
            assert!(!reap_adoptees());
        }
        assert_eq!(scans(), 1, "paused passes scanned");
        state().reap_lock.lock().unwrap().next_scan_at = None;
        assert!(!reap_adoptees());
        assert_eq!(scans(), 2, "the due pass must scan exactly once");

        // Every leader status is still its own waiter's to take, intact.
        wait_exact(leader, 7);
        wait_exact(second_leader, 8);

        // The peek path is not paced: with the scan pause far in the
        // future and nothing blocking the peek, one pass drains every
        // adoptee it yields and scans not at all.
        state().reap_lock.lock().unwrap().next_scan_at =
            Some(Instant::now() + Duration::from_secs(3600));
        let peeked: Vec<u32> = (0..3).map(|_| fork_exit(3)).collect();
        peeked.iter().for_each(|&pid| wait_zombie(pid));
        assert!(reap_adoptees());
        assert_eq!(scans(), 2, "the peek path scanned");
        assert!(peeked.iter().all(|&pid| stat_of(pid).is_none()));

        unregister_step("reaper-step-a");
        unregister_step("reaper-step-b");

        // Concurrent teardown drains behind one blocker share one paced
        // scan, not one probe each per poll. Every step carries this
        // process's own cgroup -- there is no other cgroup to put a child
        // in -- so identification is the real one and the tags differ only
        // in being drained at once, which is the subject. The blocker and
        // adoptees are forked first, pinning their pids; the draining
        // steps' leaders are then waited exactly as teardown waits them.
        // No seam stubs the peek here, so in whatever order the kernel
        // yields the zombies the count is the same: adoptees it yields go
        // by peek, the blocker ends a pass in the one scan every drain
        // then stops on. The drains are given the one start they share, so
        // the count asserts the bound, not thread timing.
        let blocker = fork_exit(7);
        let tags: Vec<String> = (0..8).map(|index| format!("drain-step-{index}")).collect();
        let drained: Vec<u32> = (0..24).map(|_| fork_exit(3)).collect();
        with_step("drain-blocker", &own_cgroup, Some(blocker), false);
        for tag in &tags {
            let step_leader = fork_exit(0);
            wait_exact(step_leader, 0);
            with_step(tag, &own_cgroup, Some(step_leader), false);
        }
        wait_zombie(blocker);
        drained.iter().for_each(|&pid| wait_zombie(pid));
        state().active.store(true, Ordering::SeqCst);
        state().reap_lock.lock().unwrap().next_scan_at = None;
        let scans_before = scans();
        let started_at = Instant::now();
        let threads: Vec<_> = tags
            .iter()
            .cloned()
            .map(|tag| {
                std::thread::spawn(move || {
                    drain_and_unregister(&tag, started_at, Duration::from_secs(60));
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("a teardown drain panicked");
        }
        assert_eq!(
            scans(),
            scans_before + 1,
            "eight drains took {} scans",
            scans() - scans_before
        );
        assert!(drained.iter().all(|&pid| stat_of(pid).is_none()));
        assert!(tags
            .iter()
            .all(|tag| !state().steps.lock().unwrap().contains_key(tag)));
        assert_eq!(stat_of(blocker), Some((b'Z', std::process::id())));

        // A drain that begins after that scan may not stop on it: an
        // adoptee arriving behind the blocker afterwards costs exactly
        // the one new scan that answers for it.
        let late = fork_exit(3);
        let late_leader = fork_exit(0);
        wait_exact(late_leader, 0);
        with_step("drain-late", &own_cgroup, Some(late_leader), false);
        wait_zombie(late);
        state().reap_lock.lock().unwrap().next_scan_at = None;
        drain_and_unregister("drain-late", Instant::now(), Duration::from_secs(60));
        assert_eq!(scans(), scans_before + 2, "the late drain rescanned");
        assert!(
            stat_of(late).is_none(),
            "the late adoptee was left standing"
        );
        state().active.store(false, Ordering::SeqCst);
        wait_exact(blocker, 7);
        unregister_step("drain-blocker");
        println!("orphan-reaper-inner: done");
    }
}
