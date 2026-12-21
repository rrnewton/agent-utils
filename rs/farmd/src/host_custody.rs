//! Successor custody for an ungoverned host attempt on the reference
//! worker. A parent-death signal binds only the group leader: it is
//! cleared by `fork`, so any payload whose argv[0] forks (a shell, a
//! launcher, a build tool) would orphan its tree when the worker is
//! killed, with nobody left who knows the process group. The
//! trampoline therefore records the group before it `exec`s, and a
//! successor on the same state directory reaps it before claiming —
//! the shape recorded containers and a governed scope already have.
//!
//! A pgid alone is not proof: in the usual case the leader is dead,
//! and a populated group with that number could be a reuse. The
//! record also carries the leader's start ticks and a random token
//! the trampoline puts in the payload environment, so a group is
//! signalled only when its leader matches the ticks or a live member
//! carries the token. The token is an identifier, not a credential:
//! it grants nothing, appears in no argv, and is read back only from
//! `/proc/<pid>/environ`, which the kernel exposes to the same uid
//! (an unreadable member simply proves nothing). This is the trusted
//! host profile's accident boundary, not a defence against the
//! payload itself, which runs as the worker's uid either way.
//! `setsid` descendants leave the recorded group and remain outside
//! it, as does everything during the window with no successor.

use crate::atomic_write;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Custody record file name inside an attempt directory.
pub(crate) const RECORD: &str = "host-group.json";
/// Payload environment variable carrying the record's token.
pub(crate) const TOKEN_ENV: &str = "FARMD_HOST_CUSTODY";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u64,
    boot_id: String,
    pgid: i32,
    leader_start_ticks: u64,
    token: String,
}

/// One `/proc` process, by incarnation: a pid plus its start ticks
/// names one process, where a pid alone names a reusable number.
#[derive(Clone, Copy, PartialEq)]
struct Member {
    pid: i32,
    pgrp: i32,
    state: char,
    start_ticks: u64,
}

impl Member {
    fn live(&self) -> bool {
        !matches!(self.state, 'Z' | 'X' | 'x')
    }
}

pub(crate) fn boot_id() -> Result<String, String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|e| format!("host-custody-unproven: boot_id: {e}"))?;
    let boot = boot.trim().to_string();
    if boot.is_empty()
        || boot.len() > 64
        || boot.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("host-custody-unproven: boot_id is not a boot identifier".into());
    }
    Ok(boot)
}

/// Parse `/proc/<pid>/stat`. The comm field may hold spaces and
/// parentheses, so fields count from the last `") "`: state (3),
/// ppid (4), pgrp (5), and start time in clock ticks (22).
fn parse_stat(text: &str, pid: i32) -> Option<Member> {
    let (head, rest) = text.rsplit_once(") ")?;
    if head.split(' ').next()?.parse::<i32>().ok()? != pid {
        return None;
    }
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some(Member {
        pid,
        pgrp: f.get(2)?.parse().ok()?,
        state: f.first()?.chars().next()?,
        start_ticks: f.get(19)?.parse().ok()?,
    })
}

fn read_member(pid: i32) -> Option<Member> {
    parse_stat(
        &std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
        pid,
    )
}

/// Every member of a group right now. A process vanishing mid-scan
/// is simply absent; an unreadable `/proc` proves nothing at all.
fn scan(pgid: i32) -> Result<Vec<Member>, String> {
    let entries =
        std::fs::read_dir("/proc").map_err(|e| format!("host-custody-unproven: /proc: {e}"))?;
    let mut members = vec![];
    for e in entries {
        let e = e.map_err(|e| format!("host-custody-unproven: /proc: {e}"))?;
        if let Some(m) = e
            .file_name()
            .to_string_lossy()
            .parse::<i32>()
            .ok()
            .filter(|p| *p > 0)
            .and_then(read_member)
            .filter(|m| m.pgrp == pgid)
        {
            members.push(m);
        }
    }
    Ok(members)
}

/// Whether a live member's initial environment carries the token,
/// as one whole `NAME=value` entry. The member is re-read after, so
/// the token binds to the incarnation scanned, not to a pid reused
/// between the two reads. Unreadable (another uid, not dumpable,
/// already gone) is no proof, never an error worth trusting either.
fn carries_token(m: &Member, token: &str) -> bool {
    if !m.live() {
        return false;
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(format!("/proc/{}/environ", m.pid))
        .and_then(|f| f.take(8 << 20).read_to_end(&mut bytes));
    if read.is_err() {
        return false;
    }
    let needle = format!("{TOKEN_ENV}={token}");
    // Only NUL-terminated entries: a truncated tail is not an entry.
    let found = bytes
        .split(|b| *b == 0)
        .take(bytes.iter().filter(|b| **b == 0).count())
        .any(|e| e == needle.as_bytes());
    found
        && read_member(m.pid)
            .is_some_and(|now| now.pgrp == m.pgrp && now.start_ticks == m.start_ticks && now.live())
}

/// Record this process's group and return its token, before the
/// payload exists. Written by the trampoline itself, fsynced by
/// `atomic_write`: recording in the worker after spawn would leave
/// a window where a killed worker leaves an unrecorded payload,
/// including a worker dying between the fork and the parent-death
/// signal being set. Any failure here means the payload never runs.
pub(crate) fn record_before_exec(path: &Path) -> Result<String, String> {
    let pid = std::process::id() as i32;
    if pid <= 1 || unsafe { libc::getpgrp() } != pid {
        return Err(format!(
            "host-custody-unproven: trampoline {pid} is not its own process group"
        ));
    }
    let me = read_member(pid)
        .filter(|m| m.pgrp == pid)
        .ok_or("host-custody-unproven: cannot read own /proc stat")?;
    let mut raw = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .map_err(|e| format!("host-custody-unproven: /dev/urandom: {e}"))?;
    let record = Record {
        version: 1,
        boot_id: boot_id()?,
        pgid: pid,
        leader_start_ticks: me.start_ticks,
        token: raw.iter().map(|b| format!("{b:02x}")).collect(),
    };
    let mut bytes = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)
        .map_err(|e| format!("host-custody-unproven: record {}: {e}", path.display()))?;
    Ok(record.token)
}

/// Whether a group is proven gone (`ESRCH`), present, or neither:
/// another error is not absence.
pub(crate) fn group_gone(pgid: i32) -> Result<bool, String> {
    if pgid <= 1 {
        return Err(format!("host-custody-unproven: group {pgid} is no group"));
    }
    if unsafe { libc::kill(-pgid, 0) } == 0 {
        return Ok(false);
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::ESRCH) {
        Ok(true)
    } else {
        Err(format!("host-custody-unproven: group {pgid}: {e}"))
    }
}

fn remove_record(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "host-custody-unproven: remove {}: {e}",
            path.display()
        )),
    }
}

/// The live worker's terminal step: a record is deleted only once
/// the group is proven gone, and a deletion that fails is unproven
/// custody (the slot stays held; a successor reaps the record),
/// never a silent success. Returns the proof and any note for the
/// attempt's reason.
pub(crate) fn clear_proven(path: Option<&Path>, proven: bool) -> (bool, Option<String>) {
    match (path, proven) {
        (Some(p), true) => match remove_record(p) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        },
        _ => (proven, None),
    }
}

enum Identity {
    Proven,
    /// The leader is present with other start ticks: this pgid was
    /// reused whole, so the record is moot and nothing is signalled.
    Reused,
    Ambiguous,
}

/// Whose populated group this is. A leader present (a zombie leader
/// still carries its ticks) decides by ticks; a dead leader's group
/// is proven by one token-bearing live member, which covers the
/// in-group members that scrubbed their environment. A token under
/// a mismatched leader contradicts itself, so it proves neither.
fn identity(members: &[Member], record: &Record) -> Identity {
    let leader = members.iter().find(|m| m.pid == record.pgid);
    if leader.is_some_and(|l| l.start_ticks == record.leader_start_ticks) {
        return Identity::Proven;
    }
    match (
        leader,
        members.iter().any(|m| carries_token(m, &record.token)),
    ) {
        (Some(_), true) | (None, false) => Identity::Ambiguous,
        (Some(_), false) => Identity::Reused,
        (None, true) => Identity::Proven,
    }
}

/// No live member, proven: zombies only, or nobody in `/proc` and
/// the kernel answering `ESRCH`. An empty scan of a group the kernel
/// still finds is members this uid cannot see, not an empty group.
fn proven_empty(path: &Path, pgid: i32, members: &[Member]) -> Result<bool, String> {
    if members.iter().any(|m| m.live()) {
        return Ok(false);
    }
    if members.is_empty() && !group_gone(pgid)? {
        return Err(format!(
            "host-custody-unproven: {}: group {pgid} exists but no member is visible; record retained",
            path.display()
        ));
    }
    Ok(true)
}

/// Kill a proven group and prove it empty: no non-zombie member,
/// rather than `ESRCH` alone, because a zombie reparented to a
/// subreaper that has not reaped it is dead but keeps the group
/// number. Each re-kill is earned again — the group still proves
/// itself, or a live incarnation from the last scan is still in
/// it, so it never emptied in between — and the whole wait is
/// bounded, so an unkillable task refuses by name.
fn kill_proven(path: &Path, record: &Record, first: Vec<Member>) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = first;
    loop {
        if unsafe { libc::kill(-record.pgid, libc::SIGKILL) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(format!(
                    "host-custody-unproven: {}: kill group {}: {e}",
                    path.display(),
                    record.pgid
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        let now = scan(record.pgid)?;
        if proven_empty(path, record.pgid, &now)? {
            return remove_record(path);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "host-custody-unproven: {}: group {} still populated after SIGKILL",
                path.display(),
                record.pgid
            ));
        }
        let continuous = now.iter().filter(|m| m.live()).any(|m| {
            seen.iter()
                .any(|s| s.pid == m.pid && s.start_ticks == m.start_ticks)
        });
        if !continuous && !matches!(identity(&now, record), Identity::Proven) {
            return Err(format!(
                "host-custody-unproven: {}: group {} changed identity while being reaped; not signalled again",
                path.display(),
                record.pgid
            ));
        }
        seen = now;
    }
}

fn reap_one(path: &Path, text: &str, boot: &str) -> Result<(), String> {
    let record: Record = serde_json::from_str(text)
        .ok()
        .filter(|r: &Record| {
            r.version == 1
                && r.pgid > 1
                && !r.boot_id.is_empty()
                && r.boot_id.len() <= 64
                && !r
                    .boot_id
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
                && r.token.len() == 32
                && r.token
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
        .ok_or_else(|| {
            format!(
                "corrupt-record: {}: unparsable or invalid {RECORD}, retained",
                path.display()
            )
        })?;
    if record.boot_id != boot {
        // Nothing survives a boot, and this boot's group with that
        // number is somebody else's: delete without signalling.
        return remove_record(path);
    }
    let members = scan(record.pgid)?;
    if proven_empty(path, record.pgid, &members)? {
        return remove_record(path);
    }
    match identity(&members, &record) {
        Identity::Proven => {
            eprintln!(
                "farmd worker: reaping recorded host group {} from {}",
                record.pgid,
                path.display()
            );
            kill_proven(path, &record, members)
        }
        Identity::Reused => remove_record(path),
        Identity::Ambiguous => Err(format!(
            "host-custody-unproven: {}: group {} is populated but neither its leader ticks nor a custody token prove it this attempt's; not signalled, record retained for a human",
            path.display(),
            record.pgid
        )),
    }
}

/// Reap host groups a dead worker recorded in its attempt
/// directories, by recorded and proven identity only. Called before
/// a worker claims anything, beside the recorded containers; one
/// worker owns a state directory, as attempt directories already
/// assumed, so a second live worker on the same directory would
/// reap a live job here exactly as it would a recorded container.
/// A corrupt, ambiguous, or unkillable record refuses the start by
/// name, because that tree may still be running unaccounted; the
/// other records are still reaped first.
pub(crate) fn reap_recorded(state_dir: &Path) -> Result<(), String> {
    let entries = match std::fs::read_dir(state_dir.join("attempts")) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("host-custody-unproven: attempts: {e}")),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for e in entries {
        let e = e.map_err(|e| format!("host-custody-unproven: attempts: {e}"))?;
        let path = e.path().join(RECORD);
        if std::fs::symlink_metadata(&path).is_ok() {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    // No boot identity, no verdict: a mismatch nobody can read is
    // not proof that a group is another boot's.
    let boot = boot_id()?;
    paths.sort();
    let mut bad = vec![];
    for path in &paths {
        if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
            // A fifo would block the open for ever, a directory or a
            // dangling link is no record: refuse, never read it.
            bad.push(format!(
                "corrupt-record: {}: not a regular file, retained",
                path.display()
            ));
            continue;
        }
        let mut bytes = Vec::new();
        let text = std::fs::File::open(path)
            .and_then(|f| f.take(4097).read_to_end(&mut bytes))
            .map_err(|e| format!("host-custody-unproven: {}: {e}", path.display()))
            .and_then(|_| {
                String::from_utf8(bytes)
                    .map_err(|_| format!("corrupt-record: {}: not UTF-8, retained", path.display()))
            });
        let done = text.and_then(|t| {
            if t.len() > 4096 {
                Err(format!(
                    "corrupt-record: {}: over 4096 bytes, retained",
                    path.display()
                ))
            } else {
                reap_one(path, &t, &boot)
            }
        });
        if let Err(e) = done {
            bad.push(e);
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "host-custody-unproven: refusing to claim while {} recorded host group(s) are not proven gone: {}",
            bad.len(),
            bad.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";
    static N: AtomicU64 = AtomicU64::new(0);

    /// A state directory with one attempt, removed on drop, and a
    /// group killed on drop so a failed assertion leaks no sleeper.
    struct Fixture {
        state: PathBuf,
        attempt: PathBuf,
        groups: Vec<i32>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for pgid in &self.groups {
                if *pgid > 1 {
                    unsafe { libc::kill(-pgid, libc::SIGKILL) };
                }
            }
            let _ = std::fs::remove_dir_all(&self.state);
        }
    }
    fn fixture(name: &str) -> Fixture {
        let state = std::env::temp_dir().join(format!(
            "farmd-custody-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&state);
        let attempt = state.join("attempts/job-g1");
        std::fs::create_dir_all(&attempt).unwrap();
        Fixture {
            state,
            attempt,
            groups: vec![],
        }
    }
    impl Fixture {
        fn record(&self, pgid: i32, ticks: u64, token: &str, boot: &str) -> PathBuf {
            let path = self.attempt.join(RECORD);
            std::fs::write(
                &path,
                serde_json::json!({"version": 1, "boot_id": boot, "pgid": pgid,
                    "leader_start_ticks": ticks, "token": token})
                .to_string(),
            )
            .unwrap();
            path
        }
        fn group(&mut self, script: &str, token: Option<&str>) -> Child {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .env_remove(TOKEN_ENV);
            if let Some(t) = token {
                c.env(TOKEN_ENV, t);
            }
            let child = c.spawn().unwrap();
            self.groups.push(child.id() as i32);
            child
        }
        /// A leader with the named background sleepers, pids in files.
        fn forking(&mut self, token: Option<&str>, scrubbed: bool) -> (Child, Vec<i32>) {
            let d = self.state.display();
            let extra = if scrubbed {
                format!("env -u {TOKEN_ENV} sleep 30 & echo $! > {d}/b.pid; ")
            } else {
                String::new()
            };
            let child = self.group(
                &format!("sleep 30 & echo $! > {d}/a.pid; {extra}wait"),
                token,
            );
            let mut pids = vec![wait_pid(&self.state.join("a.pid"))];
            if scrubbed {
                pids.push(wait_pid(&self.state.join("b.pid")));
            }
            (child, pids)
        }
    }
    fn wait_pid(path: &Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(Ok(p)) = std::fs::read_to_string(path).map(|t| t.trim().parse::<i32>()) {
                return p;
            }
            assert!(Instant::now() < deadline, "no pid in {}", path.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn alive(pid: i32) -> bool {
        read_member(pid).is_some_and(|m| m.live())
    }
    fn ticks(pid: i32) -> u64 {
        read_member(pid).unwrap().start_ticks
    }
    /// Kill only the leader and reap it here, as worker death does.
    fn orphan(child: &mut Child) {
        unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
        child.wait().unwrap();
    }

    #[test]
    fn stat_comm_may_hold_spaces_and_parens() {
        let m = parse_stat(
            "42 (we ) rd (name) S 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 777 0",
            42,
        )
        .unwrap();
        assert_eq!((m.pgrp, m.state, m.start_ticks), (42, 'S', 777));
        assert!(parse_stat("43 (x) S 1 42", 42).is_none());
    }

    #[test]
    fn corrupt_records_refuse_by_name_and_stay() {
        let f = fixture("corrupt");
        let path = f.attempt.join(RECORD);
        for bad in [
            "not json".to_string(),
            serde_json::json!({"version": 1, "boot_id": boot_id().unwrap(), "pgid": 1,
                "leader_start_ticks": 1, "token": TOKEN})
            .to_string(),
            serde_json::json!({"version": 2, "boot_id": boot_id().unwrap(), "pgid": 4242,
                "leader_start_ticks": 1, "token": TOKEN})
            .to_string(),
            serde_json::json!({"version": 1, "boot_id": boot_id().unwrap(), "pgid": 4242,
                "leader_start_ticks": 1, "token": "short"})
            .to_string(),
        ] {
            std::fs::write(&path, bad).unwrap();
            let e = reap_recorded(&f.state).unwrap_err();
            assert!(e.contains("host-custody-unproven"), "{e}");
            assert!(e.contains("corrupt-record"), "{e}");
            assert!(path.exists(), "corrupt record retained");
        }
        // A fifo where the record was refuses instead of blocking
        // the successor's start on an open nobody answers.
        std::fs::remove_file(&path).unwrap();
        assert!(Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let e = reap_recorded(&f.state).unwrap_err();
        assert!(e.contains("not a regular file"), "{e}");
    }

    #[test]
    fn empty_and_zombie_only_groups_are_gone() {
        let mut f = fixture("zombie");
        let path = f.record(2_000_000_000, 1, TOKEN, &boot_id().unwrap());
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists());
        // An exited leader nobody waited for: dead, but `kill(-pgid,
        // 0)` still finds the group, so existence alone is not life.
        let mut child = f.group("exit 0", None);
        let pid = child.id() as i32;
        let deadline = Instant::now() + Duration::from_secs(10);
        while read_member(pid).is_some_and(|m| m.live()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let path = f.record(pid, ticks(pid), TOKEN, &boot_id().unwrap());
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists());
        child.wait().unwrap();
    }

    #[test]
    fn another_boot_and_a_reused_leader_are_never_signalled() {
        let mut f = fixture("reused");
        let mut child = f.group("sleep 30", Some(TOKEN));
        let pid = child.id() as i32;
        // Another boot's record over this boot's live group.
        let path = f.record(pid, ticks(pid), TOKEN, "another-boot");
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists() && alive(pid), "boot mismatch deletes only");
        // Leader present, other ticks, no token the record knows:
        // the pgid was reused whole, so this group is somebody's.
        let path = f.record(pid, ticks(pid) + 1, OTHER, &boot_id().unwrap());
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists() && alive(pid), "reused leader deletes only");
        // Other ticks but the record's token in the group contradicts
        // itself: neither killed nor forgotten.
        let path = f.record(pid, ticks(pid) + 1, TOKEN, &boot_id().unwrap());
        let e = reap_recorded(&f.state).unwrap_err();
        assert!(e.contains("host-custody-unproven"), "{e}");
        assert!(
            path.exists() && alive(pid),
            "contradiction retained, unsignalled"
        );
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn leader_ticks_prove_a_group_no_token_survives_in() {
        let mut f = fixture("ticks");
        let (mut child, pids) = f.forking(None, false);
        let pid = child.id() as i32;
        let path = f.record(pid, ticks(pid), TOKEN, &boot_id().unwrap());
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists());
        assert!(pids.iter().all(|p| !alive(*p)), "members reaped");
        child.wait().unwrap(); // the zombie leader was ours to reap here
    }

    #[test]
    fn a_token_proves_the_orphan_and_its_scrubbed_member() {
        let mut f = fixture("orphan");
        let (mut child, pids) = f.forking(Some(TOKEN), true);
        let pid = child.id() as i32;
        let path = f.record(pid, ticks(pid), TOKEN, &boot_id().unwrap());
        orphan(&mut child);
        assert!(
            pids.iter().all(|p| alive(*p)),
            "the bug: tree outlives leader"
        );
        reap_recorded(&f.state).unwrap();
        assert!(!path.exists());
        assert!(
            pids.iter().all(|p| !alive(*p)),
            "scrubbed member reaped too"
        );
    }

    #[test]
    fn an_ambiguous_orphan_refuses_without_signalling() {
        let mut f = fixture("ambiguous");
        let (mut child, pids) = f.forking(None, false);
        let pid = child.id() as i32;
        let path = f.record(pid, ticks(pid), TOKEN, &boot_id().unwrap());
        orphan(&mut child);
        // Leader dead, member live, no token: our scrubbed tree and a
        // reused pgid look alike, and blind kill is the one refusal.
        let e = reap_recorded(&f.state).unwrap_err();
        assert!(e.contains("host-custody-unproven"), "{e}");
        assert!(e.contains(&path.display().to_string()), "{e}");
        assert!(path.exists() && pids.iter().all(|p| alive(*p)));
    }

    #[test]
    fn a_record_goes_only_on_proven_gone() {
        let f = fixture("clear");
        let path = f.record(4242, 1, TOKEN, &boot_id().unwrap());
        assert_eq!(clear_proven(Some(&path), false), (false, None));
        assert!(path.exists(), "unproven retains");
        assert_eq!(clear_proven(Some(&path), true), (true, None));
        assert!(!path.exists());
        // A deletion that fails (a directory where the record was)
        // is unproven custody, not a silent success.
        std::fs::create_dir(&path).unwrap();
        let (proven, note) = clear_proven(Some(&path), true);
        assert!(!proven && note.unwrap().contains("host-custody-unproven"));
        assert_eq!(clear_proven(None, true), (true, None));
    }
}
